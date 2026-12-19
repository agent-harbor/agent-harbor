// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent start command implementation

use crate::agent::launch_prompt_recorder::{
    hand_launch_prompt_to_recorder, report_agent_start_to_recorder,
};
use crate::agent::launch_wait::LaunchWait;
use crate::agent::launch_worktree::{GitWorktreeRemovedOnReturn, is_launch_owned_git_worktree};
use ah_process_output::ReliableOutput;
use clap::Args;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use tracing::info;
use uuid;

use anyhow::Context;
use base64::Engine as _;
use reqwest::Client;

use ah_executor_control_proto::{AgentCredentialEnv, AgentCredentialFile, AgentOutputFile};
use ah_vm::{VmCreateOptions, VmOrchestrator, VmState};

// Legacy-Retirement-Integration LR4: the live `ah agent start --sandbox
// vm` flow uses the M9–M15 + BI1–BI5 mint+enroll+dispatch pipeline in
// `vm_provisioning`. The pre-LR2 SSH-R + cred-mount transport from
// M4–M6 has been retired and deleted.
use crate::agent::vm_provisioning;

// Import account resolution
use super::account_resolution::{
    AccountResolutionConfig, ResolvedCredentials, effective_agent_for_account,
    resolve_account_with_notice,
};
// Import snapshot types from parent and traits
use crate::tui::FsSnapshotsType;
use ah_agents::{
    AgentExecutor, AgentLaunchConfig,
    mcp_config::load_mcp_config_file,
    traits::{AuthMode as AgentAuthMode, CredentialInfo as AgentCredentialInfo},
};
use ah_config_types::sandbox::SandboxConfig;
use ah_core::agent_executor::ah_full_path;
use ah_core::starting_point_selector::encode_starting_point_mode_selector;
use ah_credentials::provider_headers::ProviderKind as ProxyProviderKind;
use ah_domain_types::AcpLaunchCommand;
use ah_domain_types::starting_point::{
    StartingPointArtifactKind, StartingPointExecutionEnvironmentKind, StartingPointMode,
};
use ah_domain_types::{
    AgentChoice, AgentOutputConfig, AgentSoftware, AgentSoftwareBuild, AgentUiStyle,
    NodejsInterpreter, OutputFormat, TaskExecutorConfig, TaskExecutorEngine,
    WorkspacePrepareOutput,
};
use ah_fs_snapshots::{PreparedWorkspace, WorkingCopyMode};
use ah_local_db::starting_point_selection::{
    StartingPointImageSelectionMode, StartingPointRuntimeSelector, StartingPointSourceSelector,
    provider_native_artifact_ref, select_image_backed_layer4_record,
    validate_exact_image_backed_layer4_record,
};
use ah_local_db::{Database, StartingPointRecord, StartingPointStore, TenantContext};
use ah_repo::VcsRepo;
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig as RestOutputConfig, OutputFlavorConfig,
    OutputFormatConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    StartingPointBuildMetadata, StartingPointBuildStatus, StartingPointSelection,
    TaskExecutorRequest,
};

/// The placeholder this command hands a session pinned at a custom `--llm-api`
/// endpoint for which nothing configured a credential.
///
/// Defined in [`ah_agents::llm_credentials`], which owns the whole placeholder
/// registry, and re-exported here so the literal has exactly one home.
use ah_agents::llm_credentials::CUSTOM_LLM_API_PLACEHOLDER_KEY;
/// Internal handoff used by orchestrators that isolate `AH_HOME` but still need
/// account resolution to use a narrowly projected credential registry.
///
/// This is deliberately not a public CLI option: callers should normally use
/// `AH_HOME`. Review execution uses it to expose exactly one selected account
/// without making the recording daemon's private state directory share the
/// caller's complete credential store.
pub(crate) const CREDENTIALS_STORAGE_OVERRIDE_ENV: &str = "_AH_INTERNAL_CREDENTIALS_STORAGE_PATH";
const RAW_CONNECT_REDIRECT_SHIM_ENV: &str = "AH_CMDTRACE_CONNECT_REDIRECT_SHIM";
/// The wrapper-hop count the raw MITM launcher sets; a connect-redirect
/// launch no longer forwards it (`propagate_raw_connect_redirect_env`).
#[cfg(test)]
const RAW_CONNECT_HIDE_PRELOAD_SKIP_COUNT_ENV: &str = "AH_CMDTRACE_HIDE_PRELOAD_SKIP_COUNT";
const VM_SESSION_GUEST_CWD_ENV: &str = "AH_VM_SESSION_GUEST_CWD";
const RECORD_TASK_PROMPT_ENV: &str = "AH_RECORD_TASK_PROMPT";
/// How long a launch spends refreshing stale account limit readings before it
/// chooses an account (`refresh_stale_readings_before_selection`): long enough
/// for a quota-free usage read, short enough that a launch shows its agent
/// within seconds when the daemon or a provider does not answer.
const SELECTION_REFRESH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(6);
const PRESERVE_NATIVE_SESSION_FILES_ENV: &str = "AH_PRESERVE_NATIVE_SESSION_FILES";
const MAX_REMOTE_CREDENTIAL_FILE_BYTES: u64 = 1024 * 1024;
/// The refusal of a base-URL proxy launch whose subscription login would need
/// cloaking while it is off (`specs/3rd-Party-Agents/Credential-Switching.md`
/// § Configuration flags (ACS-M2)). The proxy refuses with the same code.
const LLM_PROXY_CLOAKING_DISABLED: &str = "llm_proxy_cloaking_disabled";
/// Printed once by a launch that cloaks (decision Q3).
const BASE_URL_CLOAKING_DISCLAIMER: &str = "warning: cloaking is on for this session: the LLM API \
     proxy sends its subscription login under another client's identity. A provider can tell an \
     impersonated client by behaviour other than its headers, so cloaked requests may be refused \
     or the account restricted. [credentials.interventions] cloaking-risk-acknowledged = true \
     accepts that risk for the accounts this session uses.";
const VM_SESSION_DAEMON_PUBLICATION_GRACE: std::time::Duration = std::time::Duration::from_secs(2);
const VM_SESSION_DAEMON_RESTART_GRACE: std::time::Duration = std::time::Duration::from_secs(5);
const REMOTE_STARTING_POINT_TOOL_ID: &str = "ah-remote-starting-point";
const TASK_MANAGER_SOCKET_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const TASK_MANAGER_SOCKET_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const TERMINAL_STATUS_PUBLICATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const ACP_PROMPT_DISPATCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const ACP_PROMPT_QUEUE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const ACP_PROMPT_QUEUE_CAPACITY: usize = 8;

struct DirectSocketPrompt {
    operation_id: String,
    text: String,
    completed: tokio::sync::oneshot::Sender<Result<(), String>>,
}
const CLAUDE_PROJECTED_CREDENTIAL_PATH_ENV: &str = "AH_CLAUDE_CREDENTIALS_JSON_FILE";
const CLAUDE_CREDENTIAL_PREFLIGHT_ERROR: &str = "The selected Claude credential is unavailable, invalid, expired, or could not be refreshed before launch. Re-authenticate Claude and re-import the credential, or select another Agent Harbor account, then retry.";

/// Root of Agent Harbor's own on-disk state — `$AH_HOME`, or `~/.agent-harbor`.
///
/// This is a **write** root: AH-managed agent HOMEs hang off it
/// ([`AgentStartArgs::managed_agent_home_path`]), and launching an agent
/// materializes seeded configuration and projected credentials underneath —
/// including `.claude.json`, `.codex/auth.json` and the agent's other native
/// credential files.
///
/// The home therefore has to come from [`ah_core::resolve_effective_user_home`]
/// and not from `dirs::home_dir()`. On Windows `dirs::home_dir()` is
/// `SHGetKnownFolderPath(FOLDERID_Profile)`, which ignores `HOME` and
/// `USERPROFILE`: a test that isolated itself by exporting those two variables
/// would still have this function hand it the developer's real profile, and the
/// launch would write agent state into it. That asymmetry is invisible on Linux,
/// where `dirs::home_dir()` reads `$HOME` and the same test is genuinely
/// isolated. See `ah_core::user_home` for the measured behavior, and
/// `AgentStartArgs::build_agent_config` for the sibling `--home-isolation host`
/// path that was fixed for the same reason after the 2026-07-17 incident.
///
/// An unresolvable home is an error rather than a `/tmp` guess: `/tmp` is not a
/// real location on Windows, and quietly writing an agent HOME (with projected
/// credentials in it) somewhere other than where the operator will look for it
/// is worse than refusing to launch.
pub(crate) fn ah_managed_state_root() -> anyhow::Result<PathBuf> {
    if let Some(ah_home) = std::env::var_os("AH_HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(ah_home));
    }

    let home = ah_core::resolve_effective_user_home().ok_or_else(|| {
        anyhow::anyhow!(
            "Could not determine a home directory for Agent Harbor state. Set AH_HOME to an \
             explicit directory, or ensure HOME/USERPROFILE names an existing path."
        )
    })?;
    Ok(home.join(".agent-harbor"))
}

/// The executor that runs `agent` on this host, or `None` for the cloud agents,
/// which are launched through ACP adapters rather than by `ah agent start`.
pub(crate) fn local_agent_executor(agent: AgentSoftware) -> Option<Box<dyn AgentExecutor>> {
    Some(match agent {
        AgentSoftware::Claude => Box::new(ah_agents::claude()),
        AgentSoftware::Codex => Box::new(ah_agents::codex()),
        AgentSoftware::Copilot => Box::new(ah_agents::copilot_cli()),
        AgentSoftware::CursorCli => Box::new(ah_agents::cursor_cli()),
        AgentSoftware::Cursor => Box::new(ah_agents::cursor()),
        AgentSoftware::Gemini => Box::new(ah_agents::gemini()),
        AgentSoftware::Acp => Box::new(ah_agents::acp()),
        AgentSoftware::Amp => Box::new(ah_agents::amp()),
        AgentSoftware::Muse => Box::new(ah_agents::muse()),
        AgentSoftware::Zcode => Box::new(ah_agents::zcode()),
        AgentSoftware::MinimaxCode => Box::new(ah_agents::minimax_code()),
        AgentSoftware::CloudCodex | AgentSoftware::CloudCopilot | AgentSoftware::CloudCursor => {
            return None;
        }
        AgentSoftware::Opencode => Box::new(ah_agents::opencode()),
        AgentSoftware::Qwen => Box::new(ah_agents::qwen()),
        AgentSoftware::Goose => Box::new(ah_agents::goose()),
        AgentSoftware::Grok => Box::new(ah_agents::grok()),
        AgentSoftware::AntiGravity => Box::new(ah_agents::antigravity()),
        AgentSoftware::Antigravity => Box::new(ah_agents::antigravity_gui()),
    })
}

/// The notification-hook launch for `agent` (agent notification channel M4,
/// `native-hook`; `specs/Agent-Notification-Channel.md` § "Tiers"), or `None`
/// for an agent `ah agent start` launches without a hook contract.
///
/// The hook command runs `ah_binary` (this `ah`); with none there is nothing
/// to install. The agent's version is detected here because the adapter
/// installs the hook only for a version the contract was verified against: a
/// failed or timed-out probe ([`probe_agent_version`]) passes `None`, which
/// the adapter treats as unverified and degrades rather than assuming the
/// contract holds. The probed version travels in the launch config
/// ([`AgentLaunchConfig::notification_hook`]), and the request-capture path
/// reuses it instead of probing a second time.
///
/// `binding` ([`notification_hook_binding`]) fixes the session the installed
/// hook drains; `None` leaves the hook to its environment fallback.
pub(crate) async fn notification_hook_launch(
    agent: AgentSoftware,
    executor: &dyn AgentExecutor,
    ah_binary: Option<PathBuf>,
    binding: Option<ah_agents::notification_capability::HookBinding>,
) -> Option<ah_agents::notification_capability::NotificationHookLaunch> {
    if !matches!(agent, AgentSoftware::Codex | AgentSoftware::Gemini) {
        return None;
    }
    let ah_binary = ah_binary?;
    let version = probe_agent_version(executor, AGENT_VERSION_PROBE_TIMEOUT).await;
    let launch =
        ah_agents::notification_capability::NotificationHookLaunch::new(ah_binary, version);
    Some(match binding {
        Some(binding) => launch.bound_to(binding),
        None => launch,
    })
}

/// The session binding for this launch's notification hook: `session_id` and
/// the daemon database holding its queue (`database`, as
/// `agent::monitor::session_database_path` resolved it), made absolute, and
/// the organization `tenant` the launch runs in. The organization reaches only
/// the environment form of the binding (Gemini CLI, whose strict hook-env
/// sanitization redacts `AH_TENANT_ID`), never a hook command line.
///
/// It must be computed **before** [`scrub_internal_env_vars`]: the database is
/// named by `AH_DAEMON_DB_PATH` / `AH_HOME`, which the scrub removes — and
/// whose removal from the agent is exactly why the hook cannot find its queue
/// on its own (`ah_agents::notification_capability::hook`, "Binding the hook
/// to its session").
///
/// `None` — no session, no database path, or a value that cannot be bound
/// (logged) — installs the unbound hook, which falls back to the environment.
pub(crate) fn notification_hook_binding(
    session_id: Option<&str>,
    database: anyhow::Result<PathBuf>,
    tenant: &str,
) -> Option<ah_agents::notification_capability::HookBinding> {
    let session_id = session_id?;
    let database = match database.and_then(|path| Ok(std::path::absolute(path)?)) {
        Ok(database) => database,
        Err(error) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "notification_hook_install",
                session_id,
                "no daemon database to bind the notification hook to; it falls back to its \
                 environment: {error:#}"
            );
            return None;
        }
    };
    match ah_agents::notification_capability::HookBinding::new(session_id, database)
        .and_then(|binding| binding.with_tenant(tenant))
    {
        Ok(binding) => Some(binding),
        Err(error) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "notification_hook_install",
                "not binding the notification hook; it falls back to its environment: {error}"
            );
            None
        }
    }
}

/// Bind the hook to the drain endpoint an enclosing launcher hosts for its
/// session (`socket`, from [`crate::notification_drain::inherited_endpoint`],
/// which already checked the session matches). A socket the binding cannot
/// carry is logged and leaves the binding as it was.
pub(crate) fn reuse_inherited_drain_endpoint(
    binding: Option<ah_agents::notification_capability::HookBinding>,
    socket: &Path,
) -> Option<ah_agents::notification_capability::HookBinding> {
    let binding = binding?;
    match binding.clone().with_endpoint(socket) {
        Ok(bound) => {
            tracing::info!(
                component = "ah-cli",
                operation = "notification_hook_install",
                session_id = binding.session_id(),
                socket = %socket.display(),
                "binding the notification hook to the drain endpoint its enclosing launcher hosts"
            );
            Some(bound)
        }
        Err(error) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "notification_hook_install",
                session_id = binding.session_id(),
                "not reusing the inherited drain endpoint; the hook keeps the database route: \
                 {error}"
            );
            Some(binding)
        }
    }
}

/// Bind the session-scoped notification drain endpoint for `binding`'s
/// session (`crate::notification_drain`) and add its socket to the binding.
///
/// The endpoint's scope is taken from the binding itself — its session, its
/// organization (else [`super::monitor::authenticated_org`]) and its database —
/// so the hook and its endpoint cannot disagree about which queue they drain.
/// A failure to bind is logged and leaves the binding as it was: the hook then
/// keeps the direct database route, and the launch proceeds, because the
/// agent's work is not the notification.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn bind_notification_drain_endpoint(
    binding: Option<ah_agents::notification_capability::HookBinding>,
) -> (
    Option<ah_agents::notification_capability::HookBinding>,
    Option<crate::notification_drain::NotificationDrainEndpoint>,
) {
    use crate::notification_drain::{
        DrainReader, NotificationDrainEndpoint, NotificationDrainScope,
    };

    let Some(binding) = binding else {
        return (None, None);
    };
    let scope = NotificationDrainScope::new(
        binding.session_id(),
        binding.tenant().map_or_else(super::monitor::authenticated_org, str::to_string),
        binding.database(),
        DrainReader::Hook,
    );
    let endpoint = match NotificationDrainEndpoint::bind(scope) {
        Ok(endpoint) => endpoint,
        Err(error) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "notification_hook_install",
                session_id = binding.session_id(),
                "could not bind the notification drain endpoint; the hook keeps the database \
                 route, which a static sandbox denies: {error:#}"
            );
            return (Some(binding), None);
        }
    };
    match binding.clone().with_endpoint(endpoint.socket_path()) {
        Ok(bound) => (Some(bound), Some(endpoint)),
        Err(error) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "notification_hook_install",
                session_id = binding.session_id(),
                "not binding the hook to its drain endpoint; it keeps the database route: {error}"
            );
            (Some(binding), None)
        }
    }
}

/// Bind a `proxy-inject` drain endpoint for the session's Active Proxy note
/// (Agent Notification Channel M5) and point the note's spec at it.
///
/// The transparent-capture proxy runs inside the agent's sandbox, where the
/// daemon database is read-only, so it cannot advance its reader cursor; the
/// endpoint, bound here outside the sandbox and scoped to the spec's session
/// and the `proxy-inject` reader, claims each note's events for it
/// (`crate::notification_drain`). The scope — session, organization,
/// database — is taken from the spec, so the note and its endpoint cannot
/// disagree about which queue they drain. A failure to bind is logged and leaves the spec on the
/// database route: the launch proceeds, because the agent's work is not the
/// notification.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn bind_proxy_note_drain_endpoint(
    spec: &mut ah_domain_types::proxy_note::ProxyNoteSpec,
) -> Option<crate::notification_drain::NotificationDrainEndpoint> {
    use crate::notification_drain::{
        DrainReader, NotificationDrainEndpoint, NotificationDrainScope,
    };
    let scope = NotificationDrainScope::new(
        spec.session_id.clone(),
        spec.org_id.clone(),
        spec.database.clone(),
        DrainReader::ProxyInject,
    );
    match NotificationDrainEndpoint::bind(scope) {
        Ok(endpoint) => {
            spec.endpoint = Some(endpoint.socket_path().to_path_buf());
            Some(endpoint)
        }
        Err(error) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "proxy_note",
                session_id = %spec.session_id,
                "could not bind the proxy note's drain endpoint; the proxy keeps the database \
                 route, which the sandbox denies: {error:#}"
            );
            None
        }
    }
}

/// Bind a monitor drain endpoint (Agent Notification Channel M5) for
/// `binding`'s session: the session's own `ah agent notifications`, inside the
/// agent's sandbox, records its presence and its deliveries through it, so
/// the Active Proxy note and the monitor bootstrap see it
/// (`crate::notification_drain`, `DrainReader::Monitor`). The scope —
/// session, organization, database — is taken from the binding, as the note's
/// spec takes it, so the note and the monitor's record cannot disagree about
/// the queue. A failure to bind is logged and answered with `None`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn bind_monitor_drain_endpoint(
    binding: &ah_agents::notification_capability::HookBinding,
) -> Option<crate::notification_drain::NotificationDrainEndpoint> {
    use crate::notification_drain::{
        DrainReader, NotificationDrainEndpoint, NotificationDrainScope,
    };
    let scope = NotificationDrainScope::new(
        binding.session_id(),
        binding.tenant().map_or_else(super::monitor::authenticated_org, str::to_string),
        binding.database(),
        DrainReader::Monitor,
    );
    match NotificationDrainEndpoint::bind(scope) {
        Ok(endpoint) => {
            tracing::info!(
                component = "ah-cli",
                operation = "proxy_note",
                session_id = binding.session_id(),
                socket = %endpoint.socket_path().display(),
                "bound the session's monitor endpoint; its own ah agent notifications records its \
                 presence and deliveries through it"
            );
            Some(endpoint)
        }
        Err(error) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "proxy_note",
                session_id = binding.session_id(),
                "could not bind the session's monitor endpoint: {error:#}"
            );
            None
        }
    }
}

/// Whether the session's own `ah agent notifications` can record its presence and
/// deliveries in `database` without a monitor endpoint: never inside this
/// launch's own Linux local sandbox (`agent_in_local_sandbox`), which may deny
/// the write, and otherwise only when this process — whose privileges the agent
/// and its monitor inherit — can write the database
/// ([`crate::notification_drain::database_accepts_writes`]): inside an
/// enclosing sandbox that declared no session it cannot.
pub(crate) async fn own_monitor_can_record(agent_in_local_sandbox: bool, database: &Path) -> bool {
    !agent_in_local_sandbox
        && !crate::daemon::direct_db_open::skip_monitor_write_probe()
        && crate::notification_drain::database_accepts_writes(database).await
}

/// The longest `ah agent start` waits for an agent's `--version` probe. A
/// native binary answers in milliseconds and a Node-based one (Gemini CLI) in
/// one or two seconds on a cold cache; past this bound the binary is treated
/// as having reported nothing, so a hung wrapper delays the launch by at most
/// this much instead of blocking it.
pub(crate) const AGENT_VERSION_PROBE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(15);

/// Ask the agent binary for its version, bounded by `timeout`, and never fail
/// the launch over it: an error or a timeout is logged and answered with
/// `None`, which every consumer treats as "unknown" (the notification hook
/// degrades; request capture stamps no version).
///
/// The probe runs `<agent> --version` in the launcher's own environment,
/// before the session's sandbox or interposition is applied — as `ah health`
/// does — because it runs before the session exists. The adapters bound the
/// probe themselves and kill it, with its process group, when it does not
/// answer (`ah_agents::installed_version`), so a probe abandoned here does not
/// leave the binary running.
pub(crate) async fn probe_agent_version(
    executor: &dyn AgentExecutor,
    timeout: std::time::Duration,
) -> Option<String> {
    match tokio::time::timeout(timeout, executor.detect_version()).await {
        Ok(Ok(version)) => Some(version.version),
        Ok(Err(error)) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "agent_version_probe",
                agent = executor.name(),
                "could not detect the agent's version; treating it as unknown: {error}"
            );
            None
        }
        Err(_) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "agent_version_probe",
                agent = executor.name(),
                timeout_secs = timeout.as_secs_f64(),
                "the agent's --version probe did not answer in time; treating the version as \
                 unknown"
            );
            None
        }
    }
}

/// The capability-record agent type of `agent`, for the agents that have one.
/// Whether a built launch configuration is one-shot: not interactive, or
/// [`ah_agents::one_shot::is_one_shot_launch`] for its arguments after `--`.
pub(crate) fn launch_config_is_one_shot(agent: AgentSoftware, config: &AgentLaunchConfig) -> bool {
    !config.interactive
        || ah_agents::one_shot::is_one_shot_launch(
            agent,
            config.output_config.non_interactive,
            &config.passthrough_args,
        )
}

pub(crate) fn notification_agent_type(agent: AgentSoftware) -> Option<ah_core::AgentType> {
    use ah_core::AgentType;
    // Cloud Codex runs the Codex agent, whose capability rows it shares.
    let software = match agent {
        AgentSoftware::CloudCodex => AgentSoftware::Codex,
        other => other,
    };
    // The canonical conversion. No capability row verifies Muse yet (its
    // question and stream tiers are campaign M8/M9 work), so every lookup
    // degrades to "unverified"; the arm keys those lookups by the agent's own
    // name. The Cursor store has no capability rows.
    AgentType::from_software(software).filter(|agent_type| *agent_type != AgentType::Cursor)
}

/// Why the `ah agent notifications` a bootstrap would start for `binding` could not
/// read its session, when this process can tell it could not; `None` when it
/// can, and when this process cannot tell
/// (`specs/Agent-Notification-Channel.md` § "Proxy first-response monitor
/// bootstrap", "The session resolves").
///
/// The bound command reads the session's record in the binding's database
/// inside the binding's organization, as every in-session reader does
/// ([`super::monitor::resolve_target`]), and a session it does not find there
/// is refused. A bootstrap for such a session puts a monitor into the
/// agent's conversation that fails at once, and the agent then reports the
/// failure and re-arms it (issue
/// `2026-10-22-on-macos-a-default-sandboxed-ah-claude-fails-with-eperm-and-the-event-monitor-cannot-read-its-session`:
/// a recorded launch that registered no session row). So the same lookup is
/// made here, before the bootstrap is armed: a database that does not exist,
/// or one that holds no such session in that organization, declines it.
///
/// A database this process cannot read (one an enclosing sandbox hides, a
/// read that fails) proves nothing, and leaves the bootstrap armed: the
/// monitor may read through the endpoint its launch binds outside the
/// sandbox.
pub(crate) async fn bootstrapped_monitor_cannot_resolve(
    binding: &ah_agents::notification_capability::HookBinding,
) -> Option<String> {
    use ah_notification_routing::{AgentSessionRecords as _, SqliteAgentSessionRecords};
    let database = binding.database();
    match std::fs::metadata(database) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some(format!(
                "there is no daemon database at {}",
                database.display()
            ));
        }
        Ok(metadata) if metadata.is_file() => {}
        // Hidden here (a Linux sandbox's `/dev/null`, a Seatbelt deny), or
        // unreadable for another reason.
        _ => return None,
    }
    if crate::daemon::direct_db_open::skip_monitor_bootstrap_check() {
        return None;
    }
    let org = binding.tenant().map_or_else(super::monitor::authenticated_org, str::to_string);
    let unknown = |error: &dyn std::fmt::Display| {
        tracing::debug!(
            component = "ah-cli",
            operation = "monitor_bootstrap",
            session_id = binding.session_id(),
            "could not check the session record before the monitor bootstrap; arming it: {error}"
        );
        None
    };
    let pool = match super::monitor::open_session_pool(database).await {
        Ok(pool) => pool,
        Err(error) => return unknown(&format!("{error:#}")),
    };
    let resolved = SqliteAgentSessionRecords::new(pool.clone())
        .resolve_within_org(&org, binding.session_id())
        .await;
    pool.close().await;
    match resolved {
        Ok(Some(_)) => None,
        Ok(None) => Some(format!(
            "{} holds no session `{}` in organization `{org}`",
            database.display(),
            binding.session_id()
        )),
        Err(error) => unknown(&error),
    }
}

/// The conversation a launch runs under by its own passthrough arguments,
/// which the launcher pins instead of a new one: the Claude Code session it
/// resumes in place (a live agent upgrade, `specs/Live-Upgrades.md` § Stop and
/// resume), the one a fork names for itself with `--session-id <uuid>` beside
/// `--fork-session` (the Manager's proxy-fed baseline forks, whose recorder
/// follows that id's transcript: `specs/AHR-Event-Fusion.md` rule 4, the fork
/// exception), or the one it starts with `--session-id <uuid>` (the Manager's
/// proxy-fed baseline, `specs/Manager-Agent.md` § "the proxy-fed baseline
/// host"). `None` for every other launch and agent: the launcher then pins a
/// new id.
pub(crate) fn launch_own_conversation(
    agent: AgentSoftware,
    passthrough: &[String],
) -> Option<String> {
    (agent == AgentSoftware::Claude)
        .then(|| ah_agents::passthrough_args::claude_own_conversation_id(passthrough))
        .flatten()
}

/// The Manager's feed stage (FM-AREQ36) answers Anthropic Messages turns in the
/// capture proxy of a launch on this host, so a launch that names one is
/// refused for any other agent, for a launch handed to a server (its task
/// carries no feed spec) and for one run in a devcontainer or VM (it never
/// reaches the capture wrapper).
///
/// Roles `baseline` and `fork` are Claude Code's own launches (`--agent
/// claude`). Role `host` is the long-lived ACP host's claude-code-acp process
/// (`specs/Manager-Agent.md` § "The long-lived ACP agent host"): `--agent
/// acp` whose `--acp-agent-cmd` is a Claude adapter
/// ([`egress_agent_software`]), and nothing else.
pub(crate) fn manager_feed_launch_check(
    agent: AgentSoftware,
    acp_agent_cmd: Option<&str>,
    spec: Option<&ah_domain_types::manager_feed::ManagerFeedSpec>,
    handed_to_server: bool,
    in_container: bool,
) -> anyhow::Result<()> {
    let Some(spec) = spec else {
        return Ok(());
    };
    if spec.role == ah_domain_types::manager_feed::ManagerFeedRole::Host {
        if agent != AgentSoftware::Acp
            || egress_agent_software(agent, acp_agent_cmd) != AgentSoftware::Claude
        {
            anyhow::bail!(
                "--manager-feed role host is for claude-code-acp launches only (--agent acp with \
                 a Claude Code ACP adapter as --acp-agent-cmd): the host's sessions are \
                 claude-code-acp's, and this launch is {}",
                agent.display_name()
            );
        }
    } else if agent != AgentSoftware::Claude {
        anyhow::bail!(
            "--manager-feed is for Claude Code launches only: the Manager's feed stage answers \
             Anthropic Messages turns, and this launch is {}",
            agent.display_name()
        );
    }
    if handed_to_server {
        anyhow::bail!(
            "--manager-feed is not carried to a server (--server, --api-base-url): the task it \
             creates would run its baseline without the feed stage"
        );
    }
    if in_container {
        anyhow::bail!(
            "--manager-feed is not carried into a devcontainer or VM sandbox: the baseline would \
             run without the feed stage"
        );
    }
    Ok(())
}

/// A Manager feed spec of role `fork` that names the fork's own conversation
/// F (`fork_conversation`) must be a launch whose Claude Code arguments fork
/// under that same F (`--resume S --fork-session --session-id F`,
/// [`ah_agents::passthrough_args::claude_fork_session_id`]). The recorder
/// follows the transcript the arguments name and the proxy's feed stage reads
/// the spec, so the two must not disagree; a launch where they do is refused
/// before anything starts. A spec that names no F (a host from before forks
/// named theirs) and every other launch pass.
pub(crate) fn manager_feed_fork_check(
    spec: Option<&ah_domain_types::manager_feed::ManagerFeedSpec>,
    passthrough: &[String],
) -> anyhow::Result<()> {
    let Some(fork) = spec.and_then(|spec| spec.fork_conversation.as_deref()) else {
        return Ok(());
    };
    let named = ah_agents::passthrough_args::claude_fork_session_id(passthrough);
    if named.as_deref() != Some(fork) {
        anyhow::bail!(
            "--manager-feed names the fork's conversation {fork}, but the agent's arguments \
             {}: the fork must be launched with `--fork-session --session-id {fork}`",
            named.map_or_else(
                || "fork under no id of their own".to_string(),
                |named| format!("fork under {named}")
            )
        );
    }
    Ok(())
}

/// Put the armed broker's preambles in front of the launch's prompt: the
/// privileged-commands one (sudo) and the network-access one (domain), each
/// present only when its vertical is armed. The domain preamble ends up
/// first, as it is prepended last.
///
/// Not under `--acp-stdio` (`acp_stdio`): that launch has no prompt of its
/// own (the caller is the agent's ACP client and sends its prompts), and a
/// prompt would be refused next to `ah tui acp-client --stdio-bridge`. The
/// broker stays armed; telling the agent about it is left to the client.
#[cfg(unix)]
pub(crate) fn apply_broker_preambles(
    prompt: &mut Option<String>,
    sudo: Option<String>,
    domain: Option<String>,
    acp_stdio: bool,
) {
    if acp_stdio {
        if sudo.is_some() || domain.is_some() {
            tracing::info!(
                "--acp-stdio: the broker is armed, but its prompt preamble is left to the ACP \
                 client"
            );
        }
        return;
    }
    for preamble in [sudo, domain].into_iter().flatten() {
        *prompt = Some(match prompt.take() {
            Some(existing) if !existing.is_empty() => format!("{preamble}\n{existing}"),
            _ => preamble,
        });
    }
}

/// `--acp-stdio` hands the agent's stdio to the caller (`specs/Manager-Agent.md`
/// § "The long-lived ACP agent host", "Start"), so it needs an ACP agent to
/// hand over, has no prompt of its own to send nor a model to select (the
/// caller opens the sessions and chooses their models), and must run where its
/// caller's pipes are: not handed to a server, not in a devcontainer or VM.
/// A `--manager-feed` of role `host` (`feed_host`) is the long-lived ACP
/// host's launch, whose stdio the host must be handed, so it needs
/// `--acp-stdio`.
#[allow(clippy::too_many_arguments)] // one flag per refusal, as the call site reads them
pub(crate) fn acp_stdio_launch_check(
    acp_stdio: bool,
    feed_host: bool,
    agent: AgentSoftware,
    acp_agent_cmd: Option<&str>,
    has_prompt: bool,
    has_model: bool,
    handed_to_server: bool,
    in_container: bool,
) -> anyhow::Result<()> {
    if feed_host && !acp_stdio {
        anyhow::bail!(
            "--manager-feed role host is the Manager's long-lived ACP host's launch, which is \
             handed the agent's stdio: it needs --acp-stdio"
        );
    }
    if !acp_stdio {
        return Ok(());
    }
    if agent != AgentSoftware::Acp || acp_agent_cmd.is_none() {
        anyhow::bail!(
            "--acp-stdio hands an ACP agent's stdio to the caller: it needs --agent acp and \
             --acp-agent-cmd"
        );
    }
    if has_prompt {
        anyhow::bail!(
            "--acp-stdio takes no --prompt: the caller is the agent's ACP client and sends its \
             own prompts"
        );
    }
    if has_model {
        // The bridge opens no ACP session, so a model would be dropped in
        // silence: the caller chooses each session's model with
        // `session/set_model` (specs/CLI/server.md, "ACP stdio").
        anyhow::bail!(
            "--acp-stdio takes no --model: the caller is the agent's ACP client and chooses each \
             session's model itself (session/set_model)"
        );
    }
    if handed_to_server {
        anyhow::bail!(
            "--acp-stdio is not carried to a server (--server, --api-base-url): the agent's stdio \
             must reach this launch's caller"
        );
    }
    if in_container {
        anyhow::bail!(
            "--acp-stdio is not carried into a devcontainer or VM sandbox: the agent's stdio must \
             reach this launch's caller"
        );
    }
    Ok(())
}

/// The Manager's prefix-normalization stage (FM-AREQ37) rewrites agy's
/// requests in the capture proxy of a launch on this host: its rules are agy's,
/// so a launch that names one is refused for any other agent, for a launch
/// handed to a server (its task carries no spec) and for one run in a
/// devcontainer or VM (it never reaches the capture wrapper). agy is a native
/// `--agent agy` launch, or `--agent acp` whose `--acp-agent-cmd` runs `agy`
/// (the long-lived ACP host's), by [`egress_agent_software`].
pub(crate) fn prefix_normalization_launch_check(
    agent: AgentSoftware,
    acp_agent_cmd: Option<&str>,
    spec: Option<&ah_domain_types::prefix_normalization::PrefixNormalizationSpec>,
    handed_to_server: bool,
    in_container: bool,
) -> anyhow::Result<()> {
    if spec.is_none() {
        return Ok(());
    }
    if egress_agent_software(agent, acp_agent_cmd) != AgentSoftware::AntiGravity {
        anyhow::bail!(
            "--prefix-normalization is for agy launches only: its rules rewrite agy's requests, \
             and this launch is {}",
            agent.display_name()
        );
    }
    if handed_to_server {
        anyhow::bail!(
            "--prefix-normalization is not carried to a server (--server, --api-base-url): the \
             task it creates would run without the stage"
        );
    }
    if in_container {
        anyhow::bail!(
            "--prefix-normalization is not carried into a devcontainer or VM sandbox: the agent \
             would run without the stage"
        );
    }
    Ok(())
}

/// The first-response `ah agent notifications` bootstrap for this launch (Agent
/// Notification Channel M9, `native-stream`;
/// `specs/Agent-Notification-Channel.md` § "Proxy first-response monitor
/// bootstrap"): the spec the LLM API proxy is handed, and what the agent must
/// be launched with for it to work
/// ([`ah_agents::notification_capability::MonitorBootstrapLaunch`]) — or
/// `None` when the session will not get one.
///
/// It needs all of: an LLM API proxy in the session's path (`proxied` — the
/// bootstrap is the proxy's), an agent whose capability record verifies a
/// background stream-watching tool for the version it reports, the session
/// binding (`binding`, from [`notification_hook_binding`]: the session id, the
/// absolute daemon database the environment scrub would otherwise hide from
/// the monitor, and the organization the session belongs to, which the proxy
/// reads the session's monitor presence in), and this `ah` (`ah_binary`) for
/// the command.
///
/// For an agent whose requests name their conversation (Claude Code's
/// `X-Claude-Code-Session-Id`), a fresh conversation id is minted here: the
/// adapter starts the agent under it (`--session-id`) and the proxy bootstraps
/// only that conversation — never a sub-agent's, nor a nested agent process's
/// that inherited the proxy's environment.
///
/// The agent's `--version` is probed only for an agent that has a verified
/// row at all and only when proxied, so a launch the bootstrap cannot apply to
/// pays nothing. A failed or timed-out probe reports no version, and an
/// unreported version degrades — logged with the record's reason — rather than
/// assuming the contract holds. `probed_version` lets a caller that already
/// probed (the notification hook) skip the second run.
pub(crate) async fn monitor_bootstrap_for_launch(
    agent: AgentSoftware,
    executor: &dyn AgentExecutor,
    ah_binary: Option<PathBuf>,
    binding: Option<&ah_agents::notification_capability::HookBinding>,
    proxied: bool,
    probed_version: Option<Option<String>>,
    resumed_conversation: Option<String>,
) -> Option<(
    ah_domain_types::monitor_bootstrap::MonitorBootstrapSpec,
    ah_agents::notification_capability::MonitorBootstrapLaunch,
)> {
    use ah_agents::notification_capability::{
        MonitorBootstrapLaunch, StreamTier, VERIFIED_STREAM_WATCH_TOOLS, monitor_bootstrap_spec,
        notification_capability,
    };
    if !proxied {
        return None;
    }
    let agent_type = notification_agent_type(agent)?;
    let key = ah_agents::agent_compaction::capability::agent_key(&agent_type);
    if !VERIFIED_STREAM_WATCH_TOOLS.iter().any(|row| row.agent == key) {
        return None;
    }
    let (Some(binding), Some(ah_binary)) = (binding, ah_binary) else {
        tracing::info!(
            component = "ah-cli",
            operation = "monitor_bootstrap",
            agent = executor.name(),
            "no session binding or ah binary for the ah agent notifications bootstrap; the session \
             is not bootstrapped"
        );
        return None;
    };
    if let Some(reason) = bootstrapped_monitor_cannot_resolve(binding).await {
        tracing::warn!(
            component = "ah-cli",
            operation = "monitor_bootstrap",
            agent = executor.name(),
            session_id = binding.session_id(),
            "the session is not bootstrapped: the ah agent notifications it would start could not \
             read it ({reason})"
        );
        return None;
    }
    let version = match probed_version {
        Some(version) => version,
        None => probe_agent_version(executor, AGENT_VERSION_PROBE_TIMEOUT).await,
    };
    let capability = notification_capability(&agent_type, version.as_deref());
    let ledger = crate::agent_launchers::request_capture_out_dir(agent, binding.session_id())
        .join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE);
    let conversation_id = matches!(
        &capability.stream,
        StreamTier::Verified {
            conversation: Some(_),
            ..
        }
    )
    // A launch that resumes a conversation in place (a live agent upgrade)
    // keeps that conversation's id: the proxy tells the session's own
    // conversation by it, and the launcher pins no new one over it.
    .then(|| resumed_conversation.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()));
    let Some(spec) = monitor_bootstrap_spec(
        &capability,
        &ah_binary,
        binding,
        Some(ledger),
        conversation_id,
    ) else {
        tracing::info!(
            component = "ah-cli",
            operation = "monitor_bootstrap",
            agent = executor.name(),
            reason = capability
                .stream_degradation()
                .unwrap_or_else(|| "the session binding names no organization".to_string()),
            "the agent's background stream-watching tool is not verified for this version, or \
             the session cannot be bound to it; the session is not bootstrapped"
        );
        return None;
    };
    let launch = MonitorBootstrapLaunch::for_spec(&capability, &spec);
    Some((spec, launch))
}

/// `[notifications] monitor-rearm-min-interval`: set in the file layers only
/// (no flag or environment variable maps it).
const MONITOR_REARM_MIN_INTERVAL_SETTING: crate::layered_setting::LayeredSetting =
    crate::layered_setting::LayeredSetting::file_only(
        ah_config_types::notifications::MONITOR_REARM_MIN_INTERVAL_KEY,
        "[notifications] monitor-rearm-min-interval",
        "a duration such as 5m, or a whole number of seconds",
    );

/// `[notifications] monitor-rearm-max`: set in the file layers only.
const MONITOR_REARM_MAX_SETTING: crate::layered_setting::LayeredSetting =
    crate::layered_setting::LayeredSetting::file_only(
        ah_config_types::notifications::MONITOR_REARM_MAX_KEY,
        "[notifications] monitor-rearm-max",
        "a whole number of re-arms",
    );

/// The bounds on the LLM API proxy's re-arm of this session's monitor
/// (`[notifications] monitor-rearm-min-interval` and `monitor-rearm-max`;
/// `specs/Agent-Notification-Channel.md` § "Keeping the monitor armed: proxy
/// re-arm after expiry"), resolved through the merged configuration of the
/// session's repository, with the defaults for the keys no layer sets.
///
/// A malformed value follows the `slow-threshold` rule
/// (`specs/Configuration.md` § "`[notifications]` Section"): it is reported
/// against the layer that set it rather than silently replaced, so this is an
/// error naming the key and that layer, and the launch is refused; a typo in a
/// repository's file cannot restore the default while the file says otherwise.
/// Every layer's value is checked, including one a higher layer overrides
/// ([`crate::layered_setting::LayeredSetting::effective`]), and so is a value
/// of a type the schema rejects, which drops its whole layer. When the root key
/// holds `ah task`'s scalar toggle instead of the table, or the configuration
/// does not load at all, both keys keep their defaults.
fn configured_monitor_rearm_bounds(
    repo_root: Option<&str>,
) -> anyhow::Result<ah_domain_types::monitor_bootstrap::MonitorRearmBounds> {
    use ah_config_types::notifications::{MonitorRearmMax, MonitorRearmMinInterval};
    let mut bounds = ah_domain_types::monitor_bootstrap::MonitorRearmBounds::default();
    // A configuration that does not load at all is not a malformed re-arm
    // value: what fails to load is reported by the commands that need it, and
    // the re-arm keeps its defaults rather than refusing the launch over it.
    // (A file setting `ah task`'s toggle as a string fails ah-cli's typed
    // configuration today; see the issue on the shared `notifications` key.)
    let config = match crate::config::load_config(repo_root, None, None) {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "monitor_bootstrap",
                "cannot load the configuration; the monitor re-arm keeps its default bounds: \
                 {error:#}"
            );
            return Ok(bounds);
        }
    };
    // A value of a type the schema rejects (`monitor-rearm-max = -3`, `= true`,
    // `= 1.5`) never reaches the provenance: config-core drops the whole layer
    // and records it in `layer_errors`, so the merged document would silently
    // give the defaults. The layer's fault on a re-arm key is refused here as a
    // malformed value, naming the key and the layer.
    for layer in &config.layer_errors {
        for fault in &layer.faults {
            let config_core::LayerFault::Key { key, problem } = fault else {
                continue;
            };
            let setting = if key == ah_config_types::notifications::MONITOR_REARM_MIN_INTERVAL_KEY {
                &MONITOR_REARM_MIN_INTERVAL_SETTING
            } else if key == ah_config_types::notifications::MONITOR_REARM_MAX_KEY {
                &MONITOR_REARM_MAX_SETTING
            } else {
                continue;
            };
            anyhow::bail!(
                "invalid {} in {} ({}): {problem}; expected {}",
                setting.file_label,
                setting.layer_label(layer.scope),
                layer.path.display(),
                setting.expected
            );
        }
    }
    if !config
        .resolved_json
        .get("notifications")
        .is_some_and(serde_json::Value::is_object)
    {
        return Ok(bounds);
    }
    if let Some((_, MonitorRearmMinInterval(interval))) =
        MONITOR_REARM_MIN_INTERVAL_SETTING.effective_count(&config.provenance)?
    {
        bounds.min_interval_secs = interval.as_secs();
    }
    if let Some((_, MonitorRearmMax(max))) =
        MONITOR_REARM_MAX_SETTING.effective_count(&config.provenance)?
    {
        bounds.max = max;
    }
    Ok(bounds)
}

/// The Active Proxy response note for this launch (Agent Notification Channel
/// M5, `proxy-inject`; `specs/Agent-Notification-Channel.md` § "Active Proxy
/// delivery (`proxy-inject`)"), or `None` when the session is delivered to
/// some other way, or not at all.
///
/// The tier is the agent capability record's answer
/// (`NotificationCapability::delivery_tier`):
///
/// - `proxy-inject` — no verified stream tool and no verified hook — gets the
///   note as its delivery. An agent the record does not know falls back here,
///   as the spec requires.
/// - `native-stream` gets the note as its **fallback**: the monitor bootstrap
///   only starts `ah agent notifications` on a request that offers the stream tool,
///   which the provider can withhold (Claude Code's `Monitor` is gated
///   server-side and deferred behind tool search). Until the session's own
///   monitor is attached, the note delivers; once it is, the note's claims
///   are refused, and the monitor starts after what the note delivered — the
///   two readers share positions, so no event reaches the agent twice.
/// - `native-hook` gets none: its hook reader delivers at the next tool call.
///
/// It needs an LLM API proxy in the session's path (`proxied`) and It needs an LLM API proxy in the session's path (`proxied`) and
/// the session binding (`binding`: the session id and the absolute daemon
/// database, resolved before the environment scrub).
///
/// The agent's `--version` decides the tier only for an agent with a
/// verified row, so it is probed only for one, and only when no caller
/// already probed it (`probed_version`). A failed probe reports no version,
/// which degrades a verified row — and so selects `proxy-inject`, the
/// fallback the record names for an unverified agent.
pub(crate) async fn proxy_note_for_launch(
    agent: AgentSoftware,
    executor: &dyn AgentExecutor,
    binding: Option<&ah_agents::notification_capability::HookBinding>,
    proxied: bool,
    probed_version: Option<Option<String>>,
) -> Option<ah_domain_types::proxy_note::ProxyNoteSpec> {
    use ah_agents::notification_capability::{
        NotificationTier, VERIFIED_STREAM_WATCH_TOOLS, VERIFIED_VERSIONS,
        notification_capability_for_key,
    };
    if !proxied {
        return None;
    }
    let key = match notification_agent_type(agent) {
        Some(agent_type) => ah_agents::agent_compaction::capability::agent_key(&agent_type),
        None => agent.to_string(),
    };
    let has_verified_row = VERIFIED_VERSIONS.iter().any(|row| row.agent == key)
        || VERIFIED_STREAM_WATCH_TOOLS.iter().any(|row| row.agent == key);
    let version = match probed_version {
        Some(version) => version,
        None if has_verified_row => {
            probe_agent_version(executor, AGENT_VERSION_PROBE_TIMEOUT).await
        }
        None => None,
    };
    let capability = notification_capability_for_key(&key, version.as_deref());
    let tier = capability.delivery_tier(true);
    if !matches!(
        tier,
        NotificationTier::ProxyInject | NotificationTier::NativeStream
    ) {
        return None;
    }
    let Some(binding) = binding else {
        tracing::info!(
            component = "ah-cli",
            operation = "proxy_note",
            agent = executor.name(),
            "no session binding for the Active Proxy note; queued events stay queued"
        );
        return None;
    };
    let ledger = crate::agent_launchers::request_capture_out_dir(agent, binding.session_id())
        .join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE);
    tracing::info!(
        component = "ah-cli",
        operation = "proxy_note",
        agent = executor.name(),
        reported_version = version.as_deref().unwrap_or_default(),
        hook = capability.hook_degradation().unwrap_or_default(),
        stream = capability.stream_degradation().unwrap_or_default(),
        tier = tier.as_str(),
        "the session gets the Active Proxy note (as its delivery for proxy-inject, as the \
         fallback until its own monitor attaches for native-stream)"
    );
    Some(ah_domain_types::proxy_note::ProxyNoteSpec {
        agent: key,
        agent_version: version,
        session_id: binding.session_id().to_string(),
        // The organization the launch authenticated, as for the hook's
        // binding and the monitor bootstrap, never the proxy's environment.
        org_id: binding.tenant().map_or_else(super::monitor::authenticated_org, str::to_string),
        database: binding.database().to_path_buf(),
        ledger: Some(ledger),
        endpoint: None,
    })
}

/// Whether the notification hook `hook` describes is one the adapter installs:
/// the agent's reported version is inside the hook contract's verified range
/// (`NotificationCapability::verified_hook`). A hook launch is configured for
/// every Codex and Gemini CLI launch; the adapter installs it only then.
pub(crate) fn notification_hook_is_verified(
    agent: AgentSoftware,
    hook: &ah_agents::notification_capability::NotificationHookLaunch,
) -> bool {
    let key = match notification_agent_type(agent) {
        Some(agent_type) => ah_agents::agent_compaction::capability::agent_key(&agent_type),
        None => agent.to_string(),
    };
    ah_agents::notification_capability::notification_capability_for_key(
        &key,
        hook.agent_version.as_deref(),
    )
    .verified_hook()
    .is_some()
}

/// The TUI-injection decision for this launch (Agent Notification Channel M6,
/// `inject-next-turn` / `inject-mid-turn`; `specs/Agent-Notification-Channel.md`
/// § "TUI injection"), which `ah agent start` hands the recorder that owns the
/// agent's PTY ([`send_tui_inject_decision`]). `None` only when the launch has
/// no session binding, so there is no session to decide for.
///
/// The tier is the capability record's answer for a session **without** a
/// proxy (`NotificationCapability::delivery_tier(false)`): TUI injection types
/// into the operator's own input surface, so it serves only a session that
/// nothing else reaches. A proxied session is declined — its note (or its
/// monitor bootstrap) delivers — as is a verified hook's (the hook delivers at
/// the next tool call), a non-interactive launch (no prompt to type into) and
/// an agent whose TUI contract is not verified for the version it reports.
/// Declining is a decision too: it is sent all the same, so the recorder,
/// which accepts one decision per recording, never takes one from the agent.
///
/// The agent's `--version` decides the tier only for an agent with a verified
/// TUI row, so it is probed only for one, and only when no caller already
/// probed it (`probed_version`).
pub(crate) async fn tui_inject_for_launch(
    agent: AgentSoftware,
    executor: &dyn AgentExecutor,
    binding: Option<&ah_agents::notification_capability::HookBinding>,
    proxied: bool,
    interactive: bool,
    isolated_home: bool,
    probed_version: Option<Option<String>>,
) -> Option<ah_domain_types::tui_inject::TuiInjectDecision> {
    use ah_agents::notification_capability::{
        NotificationTier, VERIFIED_TUI_INJECTION, notification_capability_for_key,
    };
    use ah_domain_types::tui_inject::{DECISION_PROTOCOL, InjectionBoundary, TuiInjectDecision};
    let binding = binding?;
    let key = match notification_agent_type(agent) {
        Some(agent_type) => ah_agents::agent_compaction::capability::agent_key(&agent_type),
        None => agent.to_string(),
    };
    let decline = |agent_version: Option<String>, reason: String| {
        tracing::info!(
            component = "ah-cli",
            operation = "tui_inject",
            agent = executor.name(),
            session_id = binding.session_id(),
            reason = %reason,
            "the session is not served by TUI injection"
        );
        Some(TuiInjectDecision {
            protocol: DECISION_PROTOCOL,
            session_id: binding.session_id().to_string(),
            agent: key.clone(),
            agent_version,
            boundary: None,
            reason: Some(reason),
            idle_backstop: None,
        })
    };
    if proxied {
        return decline(
            None,
            "the session's model traffic passes an Agent Harbor proxy, which delivers its \
             events (the Active Proxy note, or the monitor bootstrap)"
                .to_string(),
        );
    }
    if !interactive {
        return decline(
            None,
            "a non-interactive launch shows no prompt to type into".to_string(),
        );
    }
    let has_tui_row = VERIFIED_TUI_INJECTION.iter().any(|row| row.agent == key);
    if !has_tui_row {
        return decline(
            None,
            format!("no TUI-injection contract is verified for {key}"),
        );
    }
    let version = match probed_version {
        Some(version) => version,
        None => probe_agent_version(executor, AGENT_VERSION_PROBE_TIMEOUT).await,
    };
    let capability = notification_capability_for_key(&key, version.as_deref());
    let boundary = match capability.delivery_tier(false) {
        NotificationTier::InjectNextTurn => InjectionBoundary::NextTurn,
        NotificationTier::InjectMidTurn => InjectionBoundary::MidTurnSteer,
        NotificationTier::NativeHook => {
            return decline(
                version,
                "the agent's verified notification hook delivers at its next tool call".to_string(),
            );
        }
        _ => {
            return decline(
                version,
                capability
                    .tui_degradation()
                    .unwrap_or_else(|| "the capability record names no TUI tier".to_string()),
            );
        }
    };
    // A next-turn agent other than Claude Code learns its turn boundaries from
    // hooks the launcher installs into its managed home; on the operator's
    // real home nothing is installed, so the recorder would never see a turn
    // end — decline rather than arm an injector that cannot fire.
    if !isolated_home
        && matches!(
            ah_agents::notification_capability::tui_injection_row(&key).map(|row| row.hooks),
            Some(ah_agents::notification_capability::TuiTurnSignal::Install(
                _
            ))
        )
    {
        return decline(
            version,
            "the turn-boundary hooks are installed only into an Agent-Harbor-managed home, and \
             this launch uses the operator's own"
                .to_string(),
        );
    }
    tracing::info!(
        component = "ah-cli",
        operation = "tui_inject",
        agent = executor.name(),
        session_id = binding.session_id(),
        reported_version = version.as_deref().unwrap_or_default(),
        tier = boundary.tier_name(),
        "the session is served by TUI injection: its recorder types queued events into the \
         agent's input at the boundary the capability record names"
    );
    Some(TuiInjectDecision {
        protocol: DECISION_PROTOCOL,
        session_id: binding.session_id().to_string(),
        agent: key,
        agent_version: version,
        boundary: Some(boundary),
        reason: None,
        idle_backstop: None,
    })
}

/// How long `ah agent start` waits for its recorder to acknowledge the TUI
/// injection decision. The recorder answers from its event loop at once; a
/// recorder that does not answer within this bound has not armed injection,
/// and the launch goes on.
pub(crate) const TUI_INJECT_DECISION_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(5);

/// Hand `decision` to the recorder that owns this launch's PTY — the
/// `ah agent record` whose IPC socket (`AH_RECORDER_IPC_SOCKET`) this process
/// inherited — before the agent starts, so the recorder's one decision per
/// recording is this launch's and never one the agent sends later.
///
/// Returns whether the recorder accepted it. A launch with no recorder (the
/// agent runs under `--no-record`) has no injector: the decision is logged
/// and queued events stay queued for another reader.
pub(crate) async fn send_tui_inject_decision(
    decision: &ah_domain_types::tui_inject::TuiInjectDecision,
    recorder_socket: Option<PathBuf>,
) -> bool {
    let Some(socket) = recorder_socket else {
        if decision.boundary.is_some() {
            tracing::info!(
                component = "ah-cli",
                operation = "tui_inject",
                session_id = %decision.session_id,
                "no recorder owns this session's terminal (AH_RECORDER_IPC_SOCKET is unset), so \
                 nothing can type its queued events into the agent; they stay queued"
            );
        }
        return false;
    };
    let client = ah_recorder::ipc::IpcClient::new(socket.clone());
    match tokio::time::timeout(
        TUI_INJECT_DECISION_TIMEOUT,
        client.notify_tui_injection(decision.to_bytes()),
    )
    .await
    {
        Ok(Ok(response)) if response.is_success() => {
            tracing::info!(
                component = "ah-cli",
                operation = "tui_inject",
                session_id = %decision.session_id,
                armed = decision.boundary.is_some(),
                "the recorder accepted the TUI injection decision"
            );
            true
        }
        Ok(Ok(response)) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "tui_inject",
                session_id = %decision.session_id,
                socket = %socket.display(),
                "the recorder refused the TUI injection decision: {}",
                response.error_message().unwrap_or_default()
            );
            false
        }
        Ok(Err(error)) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "tui_inject",
                session_id = %decision.session_id,
                socket = %socket.display(),
                "could not hand the TUI injection decision to the recorder: {error}"
            );
            false
        }
        Err(_) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "tui_inject",
                session_id = %decision.session_id,
                socket = %socket.display(),
                "the recorder did not acknowledge the TUI injection decision within {:?}",
                TUI_INJECT_DECISION_TIMEOUT
            );
            false
        }
    }
}

/// How the recorder that owns the agent's terminal learns the end of the
/// agent's first turn, so the launch prompt can be typed after it
/// (`specs/Configuration.md` § "The launch prompt of an `assembly` launch").
///
/// The answer is the agent's verified TUI-injection contract
/// (`specs/Agent-Notification-Channel.md` § "TUI injection"): the recorder
/// types the launch prompt through the same gate it types a notice or a
/// delivered message through, which needs the agent's turn boundary, its
/// bracketed paste and its submit key, and the contract is what verifies
/// those for the version the agent reports. Unlike TUI injection itself, the
/// launch prompt does not depend on the session's notification tier: a
/// proxied session, or one a verified hook serves, still has its launch
/// prompt typed.
///
/// `Err` says why the prompt cannot be typed: no contract for the agent, a
/// reported version outside the verified range, or turn-boundary hooks that
/// only an Agent-Harbor-managed home receives on a launch that runs on the
/// operator's own home. The launch then keeps the prompt in the agent's first
/// turn, behind the preamble, as before.
pub(crate) fn launch_prompt_turn_signal(
    agent: AgentSoftware,
    reported_version: Option<&str>,
    isolated_home: bool,
) -> Result<ah_agents::notification_capability::TuiTurnSignal, String> {
    use ah_agents::notification_capability::{
        TuiTier, TuiTurnSignal, notification_capability_for_key, tui_injection_row,
    };
    let key = match notification_agent_type(agent) {
        Some(agent_type) => ah_agents::agent_compaction::capability::agent_key(&agent_type),
        None => agent.to_string(),
    };
    let row = tui_injection_row(&key)
        .ok_or_else(|| format!("no TUI-injection contract is verified for {key}"))?;
    match notification_capability_for_key(&key, reported_version).tui {
        TuiTier::Verified { .. } => {}
        TuiTier::Unverified { reason, .. } | TuiTier::Absent { reason } => return Err(reason),
    }
    if matches!(row.hooks, TuiTurnSignal::Install(_)) && !isolated_home {
        return Err(
            "the turn-boundary hooks are installed only into an Agent-Harbor-managed home, and \
             this launch uses the operator's own"
                .to_string(),
        );
    }
    Ok(row.hooks)
}

/// The first user turn of a launch whose prompt is typed later: `composed`,
/// the turn the launch built by putting the session preamble (and any other
/// launch-time text) in front of `typed`, without `typed`. `None` when
/// `composed` does not end with `typed` on a line of its own (something
/// rewrote the prompt), when nothing is in front of it (the turn already is
/// the prompt alone), or when `typed` is blank.
///
/// Every step that composes the first turn only prepends: the prompt
/// snapshot's preamble and the sub-session reporting fragment (`"\n\n"`),
/// the notification section (placed after the system text, which is in
/// front), and the request broker's preambles (`"\n"`).
pub(crate) fn first_turn_without_launch_prompt(composed: &str, typed: &str) -> Option<String> {
    if typed.trim().is_empty() {
        return None;
    }
    let front = composed.strip_suffix(typed)?.strip_suffix('\n')?.trim();
    (!front.is_empty()).then(|| front.to_string())
}

/// Every agent `ah agent start` can run locally — for the questions that are
/// about all of them at once, such as which configuration directories hold
/// credentials a branch view must leave live
/// (`crate::branch_context::launcher_live_paths`).
pub(crate) fn every_local_agent_executor() -> Vec<Box<dyn AgentExecutor>> {
    <AgentSoftware as clap::ValueEnum>::value_variants()
        .iter()
        .filter_map(|agent| local_agent_executor(*agent))
        .collect()
}

/// Make the launched agent's configuration directory and the directories
/// holding its credential files exist on the host, before a branch view is
/// built around them.
///
/// The view carries these directories across its bind with their host content
/// (`crate::branch_context::launcher_live_paths`), but only directories that
/// exist can be carried: a missing `~/.codex` was simply covered, so the
/// agent's first login inside the branch wrote its tokens into the clone,
/// where they were lost with the branch — and a refresh-token rotation left
/// the host's token stale. `specs/CLI/snapshot.md` promises these "must be
/// written where the host reads them". Created `0700`, the way the agents
/// themselves create them. A failure is logged, not fatal: the launch still
/// works, and the directory just is not carried.
pub(crate) fn ensure_agent_live_directories(executor: &dyn AgentExecutor) {
    let Some(home) = ah_core::resolve_real_user_home() else {
        return;
    };
    let mut directories = vec![executor.config_dir(&home)];
    directories.extend(
        executor
            .credential_paths()
            .into_iter()
            .filter_map(|credential| home.join(credential).parent().map(Path::to_path_buf))
            .filter(|parent| parent != &home),
    );
    for directory in directories {
        if directory.exists() || !directory.starts_with(&home) {
            continue;
        }
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        match builder.create(&directory) {
            Ok(()) => tracing::info!(
                path = %directory.display(),
                "created the agent's directory on the host so the branch view keeps it live"
            ),
            Err(error) => tracing::warn!(
                path = %directory.display(),
                %error,
                "cannot create the agent's directory on the host; a branch view will not \
                 carry it"
            ),
        }
    }
}

/// The arguments a launch re-run inside a branch view is given: this
/// launch's own, with an absolute `--cwd` supplied even when it was implicit.
///
/// The re-run starts at the workspace root, not where this launch started,
/// so a relative `--cwd` would name a different directory there (`repo/repo`),
/// the re-run would not recognise itself as inside the branch, and it would
/// prepare a workspace of its own. Only the option's first occurrence before a
/// `--` is the option (clap rejects a repeated `--cwd`, and anything after
/// `--` is an operand); both `--cwd <DIR>` and `--cwd=<DIR>` are recognised.
pub(crate) fn rerun_arguments(args: Vec<OsString>, cwd: Option<&Path>) -> Vec<OsString> {
    let Some(cwd) = cwd else {
        return args;
    };
    let mut rewritten = Vec::with_capacity(args.len());
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            rewritten.extend([OsString::from("--cwd"), cwd.as_os_str().to_os_string()]);
            rewritten.push(arg);
            rewritten.extend(iter);
            return rewritten;
        }
        if arg == "--cwd" {
            rewritten.push(arg);
            if iter.next().is_some() {
                rewritten.push(cwd.as_os_str().to_os_string());
            }
            rewritten.extend(iter);
            return rewritten;
        }
        if arg.as_encoded_bytes().starts_with(b"--cwd=") {
            let mut replaced = OsString::from("--cwd=");
            replaced.push(cwd.as_os_str());
            rewritten.push(replaced);
            rewritten.extend(iter);
            return rewritten;
        }
        rewritten.push(arg);
    }
    rewritten.extend([OsString::from("--cwd"), cwd.as_os_str().to_os_string()]);
    rewritten
}

/// The variable that hands a prepared workspace's description to a launch
/// re-run inside its view (see [`hand_prepared_workspace_to_rerun`]).
const RERUN_PREPARED_WORKSPACE_ENV: &str = "AH_INTERNAL_RERUN_PREPARED_WORKSPACE";

/// Tell the launch re-run inside a freshly prepared clone's view which
/// workspace it is running in.
///
/// The re-run sees a branch it did not prepare, so it gets no
/// `PreparedWorkspace` of its own, and everything gated on one was skipped —
/// in particular the ACP arm's `SessionEvent::WorkspacePrepared`, which is how
/// the REST executor and the test harness learn the branch path. The
/// description travels in a private variable the re-run consumes
/// ([`take_handed_over_workspace`]); ownership does not — the preparing
/// process removes the clone after the re-run ends.
fn hand_prepared_workspace_to_rerun(workspace: &PreparedWorkspace) {
    let description = serde_json::json!({
        "exec_path": workspace.exec_path,
        "working_copy": workspace.working_copy,
        "provider": workspace.provider,
    });
    // Safety: the launcher is about to re-run itself and has not spawned the
    // threads or children that read the environment.
    unsafe { std::env::set_var(RERUN_PREPARED_WORKSPACE_ENV, description.to_string()) };
}

/// Consume the description an outer launch handed to this re-run
/// ([`hand_prepared_workspace_to_rerun`]), so it never reaches the agent or a
/// deeper launch, whatever this launch goes on to do.
fn take_handed_over_workspace_description() -> Option<String> {
    let value = std::env::var(RERUN_PREPARED_WORKSPACE_ENV).ok();
    // Safety: read and cleared before the launch spawns anything.
    unsafe { std::env::remove_var(RERUN_PREPARED_WORKSPACE_ENV) };
    value
}

/// The handed-over cwd within `provider_path`, the root view this re-run
/// confirmed it is inside. Reject parent traversal out of that view.
fn parse_handed_over_workspace(value: &str, provider_path: &Path) -> Option<PreparedWorkspace> {
    #[derive(serde::Deserialize)]
    struct Description {
        exec_path: PathBuf,
        working_copy: WorkingCopyMode,
        provider: ah_fs_snapshots::SnapshotProviderKind,
    }
    let description: Description = serde_json::from_str(value).ok()?;
    let inside = description.exec_path.strip_prefix(provider_path).is_ok_and(|relative| {
        relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
    });
    inside.then(|| PreparedWorkspace {
        exec_path: description.exec_path,
        working_copy: description.working_copy,
        provider: description.provider,
        // Not this process's to clean up.
        cleanup_token: String::new(),
    })
}

#[derive(Clone, Debug)]
struct RecorderLifecycleSink {
    enabled: bool,
    task_manager_socket: Option<PathBuf>,
    session_id: Option<String>,
}

/// Bound task-manager writes so a disconnected or non-reading peer cannot
/// strand an ACP launcher during startup, event forwarding, or shutdown.
async fn write_task_manager_message_bounded<W>(
    writer: &mut W,
    message: &ah_core::task_manager_wire::TaskManagerMessage,
) -> std::io::Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    tokio::time::timeout(TASK_MANAGER_SOCKET_WRITE_TIMEOUT, message.write_to(writer))
        .await
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "task-manager socket write timed out after {} seconds",
                    TASK_MANAGER_SOCKET_WRITE_TIMEOUT.as_secs()
                ),
            )
        })?
}

async fn await_terminal_status_publication<R>(reader: &mut R) -> std::io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
{
    tokio::time::timeout(TERMINAL_STATUS_PUBLICATION_TIMEOUT, async {
        let mut capability_advertised = false;
        loop {
            match ah_core::task_manager_wire::TaskManagerMessage::read_from(reader).await {
                Ok(ah_core::task_manager_wire::TaskManagerMessage::TerminalStatusPublished(0)) => {
                    capability_advertised = true;
                }
                Ok(ah_core::task_manager_wire::TaskManagerMessage::TerminalStatusPublished(1)) => {
                    return Ok(());
                }
                Ok(ah_core::task_manager_wire::TaskManagerMessage::TerminalStatusPublished(
                    version,
                )) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("unsupported terminal-status publication version {version}"),
                    ));
                }
                Ok(other) => {
                    tracing::trace!(
                        ?other,
                        "Ignoring non-terminal-publication frame during ACP socket shutdown"
                    );
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::UnexpectedEof
                        && !capability_advertised =>
                {
                    tracing::debug!(
                        "Task manager predates terminal-publication acknowledgements; using legacy shutdown ordering"
                    );
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        }
    })
    .await
    .map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!(
                "terminal status publication timed out after {} seconds",
                TERMINAL_STATUS_PUBLICATION_TIMEOUT.as_secs()
            ),
        )
    })?
}

async fn abort_prompt_socket_reader(
    socket_reader_task: tokio::task::JoinHandle<()>,
) -> anyhow::Result<()> {
    socket_reader_task.abort();
    match socket_reader_task.await {
        Ok(()) => Ok(()),
        Err(error) if error.is_cancelled() => Ok(()),
        Err(error) => Err(error).context("structured-prompt socket reader task failed"),
    }
}

async fn revoke_prompt_subscriber_after_terminal_publication<R>(
    reader: &mut R,
    socket_reader_task: tokio::task::JoinHandle<()>,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let publication = await_terminal_status_publication(reader)
        .await
        .context("wait for authoritative terminal session status");
    let revoke = abort_prompt_socket_reader(socket_reader_task).await;
    match (publication, revoke) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(error)) => Err(error),
        (Err(error), Err(revoke_error)) => Err(error.context(format!(
            "structured-prompt subscriber revocation also failed: {revoke_error:#}"
        ))),
    }
}

impl RecorderLifecycleSink {
    fn from_agent_args(args: &AgentStartArgs, enabled: bool) -> Self {
        Self {
            enabled,
            task_manager_socket: args.task_manager_socket.clone(),
            session_id: args.session_id.clone(),
        }
    }

    async fn log_remote_starting_point(&self, message: impl Into<String>) {
        if !self.enabled {
            return;
        }
        let (Some(socket_path), Some(session_id)) = (
            self.task_manager_socket.as_deref(),
            self.session_id.as_deref(),
        ) else {
            return;
        };

        let message = message.into();
        if let Err(err) = emit_session_log_to_task_manager_socket(
            socket_path,
            session_id,
            message,
            Some(REMOTE_STARTING_POINT_TOOL_ID),
        )
        .await
        {
            tracing::warn!(
                socket_path = %socket_path.display(),
                session_id,
                error = %err,
                "failed to emit remote starting-point lifecycle event"
            );
        }
    }
}

pub(crate) async fn emit_session_log_to_task_manager_socket(
    socket_path: &Path,
    session_id: &str,
    message: String,
    tool_execution_id: Option<&str>,
) -> anyhow::Result<()> {
    use ah_core::task_manager_wire::{
        RUNNER_PROTOCOL_VERSION_CURRENT, RegisterRunnerPayload, TaskManagerMessage,
    };
    use ah_rest_api_contract::types::{SessionEvent, SessionLogLevel};

    let mut stream = ah_ipc::connect(socket_path).await.with_context(|| {
        format!(
            "connecting to task manager socket {}",
            socket_path.display()
        )
    })?;
    write_task_manager_message_bounded(
        &mut stream,
        &TaskManagerMessage::RegisterRunner(RegisterRunnerPayload {
            session_id: session_id.as_bytes().to_vec(),
            runner_protocol_version: RUNNER_PROTOCOL_VERSION_CURRENT,
            last_event_seq: 0,
        }),
    )
    .await
    .context("sending task manager RegisterRunner frame")?;

    let timestamp = chrono::Utc::now().timestamp_millis() as u64;
    let event = SessionEvent::log(
        SessionLogLevel::Info,
        message,
        tool_execution_id.map(str::to_string),
        timestamp,
    );
    write_task_manager_message_bounded(&mut stream, &TaskManagerMessage::SessionEvent(event))
        .await
        .context("sending task manager lifecycle log event")?;
    Ok(())
}

/// Identify one socket as a structured-prompt consumer without registering it
/// as the session's event recorder. The dedicated typed opener prevents an
/// ordinary recorder session id from being mistaken for this reverse channel.
async fn write_prompt_subscriber_registration<W>(
    writer: &mut W,
    session_id: &str,
) -> anyhow::Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    write_task_manager_message_bounded(
        writer,
        &ah_core::task_manager_wire::TaskManagerMessage::RegisterPromptSubscriber(
            session_id.as_bytes().to_vec(),
        ),
    )
    .await
    .context("writing structured-prompt registration")?;
    Ok(())
}

/// A one-turn direct ACP launch has no follow-up phase after its terminal
/// status. Only interactive launches may advertise the reverse prompt channel
/// that the dispatch loop below consumes.
fn direct_acp_structured_prompt_enabled(non_interactive: bool, has_initial_prompt: bool) -> bool {
    // An **empty start** is the second case, and M8's whole point: a
    // `--non-interactive` launch with no prompt has no first turn to be
    // terminal after, and its only turns are follow-ups. Refusing it the
    // reverse channel would leave `ah session prompt <id>` answering "no live
    // prompt subscriber" for exactly the session shape that exists to be
    // prompted.
    !non_interactive || !has_initial_prompt
}

/// Bound the launcher's second-stage write into ACP stdio. The task manager's
/// acknowledgement covers the reverse socket frame; if the agent process then
/// stops reading stdin, the launcher must revoke readiness instead of hanging
/// forever while continuing to look like a live consumer.
async fn await_acp_prompt_dispatch<F>(dispatch: F) -> anyhow::Result<()>
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    tokio::time::timeout(ACP_PROMPT_DISPATCH_TIMEOUT, dispatch).await.map_err(|_| {
        anyhow::anyhow!(
            "ACP prompt dispatch timed out after {} seconds",
            ACP_PROMPT_DISPATCH_TIMEOUT.as_secs()
        )
    })?
}

async fn dispatch_direct_socket_prompt(
    session: &mut ah_agents::AcpAgentSession,
    prompt: DirectSocketPrompt,
) -> anyhow::Result<()> {
    tracing::debug!(
        operation_id = %prompt.operation_id,
        "Dispatching durable structured-prompt operation into ACP"
    );
    let result = await_acp_prompt_dispatch(session.send_prompt(&prompt.text))
        .await
        .map_err(|error| error.to_string());
    let failure = result.as_ref().err().cloned();
    let _ = prompt.completed.send(result);
    match failure {
        Some(error) => Err(anyhow::anyhow!(error)).context("dispatch structured follow-up prompt"),
        None => Ok(()),
    }
}

fn clean_guest_cwd(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty() || trimmed == "<no value>" {
        return None;
    }
    Some(trimmed.to_string())
}

fn non_blank_str(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Keep the persisted task relationship distinct from the foreground session
/// that orchestrated a remote launch. `AH_SESSION_ID` is independently
/// authorized by the server as `parent_session_id`; only an explicit
/// `AH_TASK_ID` may claim that the new VM session belongs to a persisted task.
fn vm_session_owner_ids<'a>(
    task_id: Option<&'a str>,
    parent_session_id: Option<&'a str>,
) -> (Option<&'a str>, Option<&'a str>) {
    (
        task_id.and_then(non_blank_str),
        parent_session_id.and_then(non_blank_str),
    )
}

fn remote_session_task_label_from_env() -> Option<String> {
    std::env::var(RECORD_TASK_PROMPT_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn remote_session_prompt<'a>(
    config: &'a AgentLaunchConfig,
    args: &'a AgentStartArgs,
) -> Option<&'a str> {
    config.prompt.as_deref().or(args.prompt.as_deref())
}

/// Whether this process's caller requested the direct task-manager route
/// (`AH_TASK_MANAGER_DIRECT_SOCKET=1`, as the REST executor and
/// `LocalTaskHarness` do).
fn direct_task_manager_route_requested() -> bool {
    std::env::var("AH_TASK_MANAGER_DIRECT_SOCKET")
        .ok()
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

fn should_use_acp_socket_forwarding(
    agent_software: AgentSoftware,
    has_task_manager_socket: bool,
    sandbox_enabled: bool,
) -> bool {
    agent_software == AgentSoftware::Acp
        && has_task_manager_socket
        && !sandbox_enabled
        && direct_task_manager_route_requested()
}

/// Whether a recorded ACP launch should hand the Harbor ACP wrapper
/// (`ah tui acp-client`) the direct route to the recorder's task-manager
/// socket (`AH_TASK_MANAGER_DIRECT_SOCKET=1`).
///
/// The direct route sends the wrapper's structured events — notably the
/// `model_selected` orchestration event the daemon persists as the session's
/// model — as unsequenced frames on that socket, because the outer recorder
/// already owns the daemon's per-session sequence counter and a second
/// sequenced producer would have its events dropped as replays. That is only
/// correct for a socket owned by the long-lived daemon, which is also where the
/// recorder streams its own events:
///
/// * the daemon's socket may not exist **yet** (a cold
///   `ah agent record --task-manager-socket <daemon socket>` spawns the daemon
///   concurrently); the wrapper therefore waits for it to appear
///   (`ah_tui::acp_client`'s direct forwarder) instead of failing;
/// * any other socket — e.g. the ephemeral `tm-<pid>-<n>.sock` a local
///   `ah task create` owns and removes when it exits right after opening the
///   task window — is not the daemon's, may already be **gone**, and will
///   never come back. Waiting for it would only delay a doomed connect, so
///   such launches are handed the daemon's own socket instead while a daemon
///   is running or being started to serve it
///   ([`RecordedAcpEventRoute::DirectToDaemonSocket`]), and otherwise keep the
///   daemon-client route; before that they always kept the daemon-client
///   route, a second sequenced producer the daemon dropped as replays.
///
/// An explicit `AH_TASK_MANAGER_DIRECT_SOCKET` set by the caller (the REST
/// executor or a harness that owns its socket) is not affected: this only
/// decides whether to *add* the route.
fn recorded_acp_requests_direct_route(
    agent_software: AgentSoftware,
    socket_from_recorder_env: bool,
    recorder_socket: Option<&Path>,
    daemon_sockets: &[PathBuf],
) -> bool {
    agent_software == AgentSoftware::Acp
        && socket_from_recorder_env
        && recorder_socket.is_some_and(|socket| {
            daemon_sockets
                .iter()
                .any(|daemon| ah_core::task_manager_wire::same_socket_path(daemon, socket))
        })
}

/// The PID file of the daemon this launch's recorder reports to — the one the
/// recorder discovers or spawns (`ah_tui::record`'s
/// `daemon_pid_file_path_for_recording`). Read from this process's
/// environment, so callers must run it before the daemon coordinates are
/// scrubbed.
fn recording_daemon_pid_file() -> PathBuf {
    std::env::var_os("AH_DAEMON_PID_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(ah_server::paths::default_pid_file_path)
}

/// The control socket of that daemon (`ah_tui::record`'s
/// `daemon_control_socket_path_for_recording`), under the same rule: read
/// before the daemon coordinates are scrubbed.
fn recording_daemon_control_socket() -> PathBuf {
    std::env::var_os("AH_DAEMON_CONTROL_SOCK")
        .map(PathBuf::from)
        .unwrap_or_else(ah_server::paths::default_control_socket_path)
}

/// What `ah agent start` sees, before its scrub, of the task-manager sockets
/// of the daemon a recorded ACP launch reports to
/// ([`daemon_task_manager_sockets`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct DaemonTaskManagerSockets {
    /// The sockets the daemon owns or is about to own: a recorder handed one
    /// of these is reporting over the daemon's own socket
    /// ([`recorded_acp_requests_direct_route`]).
    candidates: Vec<PathBuf>,
    /// The daemon's own socket a wrapper whose recorder holds another one can
    /// be handed in its place ([`RecordedAcpEventRoute::DirectToDaemonSocket`]):
    /// only while a daemon is running or being started, since only then will
    /// something serve it.
    own_socket: Option<PathBuf>,
    /// Whether the daemon's state was observable from this process: its lock
    /// files or a live process at its PID file
    /// ([`ah_server::client::DaemonStartState::Unobservable`] otherwise).
    /// Handed to the wrapper on a direct route, so it can tell a view of the
    /// daemon its sandbox hides from a daemon that was never started.
    observed: bool,
}

/// The task-manager sockets of the daemon whose start state is `state`, given
/// `cold_start_sockets`, the sockets of a daemon the recorder spawns cold,
/// the one it spawns it with first (`ah_tui::record::daemon_spawn_args_for_recording`;
/// production passes
/// [`ah_core::task_manager_wire::task_manager_socket_candidates`]: for an
/// `AH_HOME` daemon `$AH_HOME/run/task-manager/task-manager.sock` and the transition path
/// it also serves, `specs/Auto-Daemonization.md` AD-AREQ10. It reads this
/// process's environment, so callers must compute it before the daemon
/// coordinates are scrubbed).
///
/// The daemon's own socket, the one a wrapper is handed in place of its
/// recorder's, is the first: `run/` for an `AH_HOME` daemon, whose directory
/// the sandbox can carry without carrying `$AH_HOME`.
///
/// * A daemon that is running and has published its PID file owns exactly the
///   sockets that file advertises (`task_manager_run_sock` first, then
///   `task_manager_sock`) — possibly a custom `--task-manager-sock` — or
///   none. The recorder talks to that daemon instead of spawning one, so
///   the cold-start socket is not the daemon's: a recorder handed it does not
///   get a direct route to it, as a socket nobody will bind.
/// * A daemon running that has not published yet, or one a client is
///   starting, binds `cold_start_socket`; that is its own socket.
/// * With no daemon running or being started — none ever, or a stale PID
///   file, whose socket is not a candidate: its daemon is gone — a recorder
///   that reports to this daemon will spawn one binding `cold_start_socket`,
///   so a recorder handed that socket is reporting over the daemon's own.
///   But nothing serves it yet and nothing may: a recorder handed another
///   socket may report to no daemon at all (a harness that owns the socket),
///   so `cold_start_socket` is not offered as the daemon's own socket. Before
///   this distinction such a launch's wrapper was handed it and waited for it
///   until its watchdog (`specs/ACP.md` § "Which daemon a recorded launch
///   reports to").
///
/// One race remains: a daemon started by someone else with a custom socket
/// that holds its instance lock but has not published its PID file yet is
/// taken to bind the cold-start socket. The wrapper's wait then reports that
/// the daemon "serves task-manager socket … instead" as soon as the PID file
/// appears, so the launch fails promptly and says why rather than hanging.
fn daemon_task_manager_sockets(
    state: &ah_server::client::DaemonStartState,
    cold_start_sockets: Vec<PathBuf>,
) -> DaemonTaskManagerSockets {
    use ah_server::client::DaemonStartState;
    let observed = !matches!(state, DaemonStartState::Unobservable);
    match state {
        DaemonStartState::Running {
            published: Some(published),
        } => {
            let candidates: Vec<PathBuf> = published.task_manager_socks();
            DaemonTaskManagerSockets {
                own_socket: candidates.first().cloned(),
                candidates,
                observed,
            }
        }
        DaemonStartState::Running { published: None } | DaemonStartState::Starting => {
            DaemonTaskManagerSockets {
                own_socket: cold_start_sockets.first().cloned(),
                candidates: cold_start_sockets,
                observed,
            }
        }
        DaemonStartState::Absent | DaemonStartState::Unobservable => DaemonTaskManagerSockets {
            candidates: cold_start_sockets,
            own_socket: None,
            observed,
        },
    }
}

/// [`daemon_task_manager_sockets`] of the daemon recorded in `pid_file`, as
/// it is now.
fn observe_daemon_task_manager_sockets(
    pid_file: &Path,
    cold_start_sockets: Vec<PathBuf>,
) -> DaemonTaskManagerSockets {
    daemon_task_manager_sockets(
        &ah_server::client::observe_daemon_start(pid_file),
        cold_start_sockets,
    )
}

/// The event route a recorded ACP launch hands the Harbor ACP wrapper, as
/// [`AgentStartArgs::run`] applies and logs it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordedAcpEventRoute {
    /// The caller already requested the direct route to a socket it owns
    /// (`AH_TASK_MANAGER_DIRECT_SOCKET` set by the REST executor or a
    /// harness); left exactly as requested.
    DirectAsRequested,
    /// This launch adds the direct route to the daemon's own socket, and
    /// names the daemon (its PID file) so the wrapper can wait for a socket
    /// the daemon is still binding and stop waiting once the daemon is gone.
    /// `daemon_observed` is [`DaemonTaskManagerSockets::observed`].
    DirectToDaemon {
        daemon_pid_file: PathBuf,
        daemon_observed: bool,
    },
    /// The recorder's socket is not the daemon's (a local `ah task create`'s
    /// short-lived one) and a daemon is running or being started: the
    /// wrapper is handed the direct route to that daemon's own socket instead
    /// of the recorder's, naming the daemon as [`Self::DirectToDaemon`] does.
    /// Its events then join the recording the recorder streams to that daemon
    /// as unsequenced frames. The daemon-client route would make the wrapper a
    /// second sequenced producer of the session beside the recorder, whose
    /// frames the daemon drops as replays of the recorder's (`specs/ACP.md` §
    /// "Which daemon a recorded launch reports to").
    DirectToDaemonSocket {
        daemon_pid_file: PathBuf,
        daemon_socket: PathBuf,
        daemon_observed: bool,
    },
    /// No socket of the daemon's can serve the wrapper: the daemon runs and
    /// advertises no task-manager socket, or the recorder's socket is not the
    /// daemon's and no daemon is running or being started, so nothing would
    /// bind the daemon's socket for a direct route. Keep the daemon-client
    /// route, to the daemon this launch's recorder reports to. Its coordinates
    /// are handed to the wrapper explicitly
    /// ([`ah_core::task_manager_wire::AcpClientDaemon`]): the wrapper runs
    /// after the `AH_HOME` scrub, and its own discovery would name the default
    /// daemon of whatever `HOME` it has.
    DaemonClient {
        daemon: ah_core::task_manager_wire::AcpClientDaemon,
    },
}

/// `daemon` is what this launch sees of the daemon's task-manager sockets
/// ([`daemon_task_manager_sockets`]).
fn recorded_acp_event_route(
    caller_requested_direct: bool,
    adds_direct_route: bool,
    daemon_pid_file: PathBuf,
    daemon_control_sock: PathBuf,
    daemon: &DaemonTaskManagerSockets,
) -> RecordedAcpEventRoute {
    if caller_requested_direct {
        RecordedAcpEventRoute::DirectAsRequested
    } else if adds_direct_route {
        RecordedAcpEventRoute::DirectToDaemon {
            daemon_pid_file,
            daemon_observed: daemon.observed,
        }
    } else if let Some(daemon_socket) = daemon.own_socket.clone() {
        RecordedAcpEventRoute::DirectToDaemonSocket {
            daemon_pid_file,
            daemon_socket,
            daemon_observed: daemon.observed,
        }
    } else {
        RecordedAcpEventRoute::DaemonClient {
            daemon: ah_core::task_manager_wire::AcpClientDaemon {
                pid_file: daemon_pid_file,
                control_sock: daemon_control_sock,
            },
        }
    }
}

/// Name, in the wrapper's environment, the daemon that owns its direct route
/// (`ah_core::task_manager_wire`'s
/// `TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV` and
/// `TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED_ENV`).
fn name_direct_route_daemon(daemon_pid_file: &Path, daemon_observed: bool) {
    std::env::set_var("AH_TASK_MANAGER_DIRECT_SOCKET", "1");
    std::env::set_var(
        ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV,
        daemon_pid_file,
    );
    if daemon_observed {
        std::env::set_var(
            ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED_ENV,
            "1",
        );
    }
}

/// The directories of the task-manager sockets a sandboxed launch hands its
/// workload, which the Linux sandbox carries across read-only
/// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1, "Agent Harbor
/// endpoint directories are read-only"), each once and only when it exists:
///
/// * `recorder_socket`, the recorder's socket, which the workload is handed as
///   `AH_TASK_MANAGER_SOCKET`;
/// * `agent_socket`, the agent's own `--task-manager-socket`
///   ([`ah_agents::AgentLaunchConfig::task_manager_socket`]). It is the
///   recorder's, except on the "Direct to the daemon's own socket" route
///   ([`RecordedAcpEventRoute::DirectToDaemonSocket`]), where the Harbor ACP
///   wrapper is handed the daemon's own socket in its place. That socket's
///   directory is the daemon's (a dev-mode worktree's `ah-dev/<checkout>/`,
///   or `$AH_HOME`), not the recorder's (a local `ah task create`'s socket
///   directory). Before both were carried, only the recorder's was, so the
///   wrapper could not reach the socket it was handed and waited its whole
///   connect budget for it (`specs/ACP.md` § "Which daemon a recorded launch
///   reports to").
///
/// Requesting a directory does not guarantee it is carried: the sandbox
/// refuses one that contains a path it keeps writable or hidden. `$AH_HOME`
/// is such a directory, since it holds the agent's managed home
/// (`$AH_HOME/agents/<agent>`), so a daemon under `AH_HOME` stays unreachable
/// from the sandbox; the sandbox logs "endpoint directory not carried".
///
/// Nothing else of the daemon's state directory is carried: inside a carried
/// endpoint directory the sandbox hides the subdirectories that are not this
/// launch's own, and the daemon's sensitive entries stay hidden on their own.
#[cfg(any(target_os = "linux", test))]
fn sandbox_task_manager_socket_dirs(
    recorder_socket: Option<&Path>,
    agent_socket: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for socket in [recorder_socket, agent_socket].into_iter().flatten() {
        if let Some(dir) = socket.parent().filter(|dir| dir.exists()) {
            if !dirs.iter().any(|known| known == dir) {
                dirs.push(dir.to_path_buf());
            }
        }
    }
    dirs
}

/// File names of the daemon sockets no sandboxed workload may connect to,
/// whatever directory they are in: the control socket (`daemon.sock`,
/// [`ah_server::paths::default_control_socket_path`]) and the ACP socket
/// (`acp.sock`). [`macos_sandbox_task_manager_sockets`] refuses to admit a
/// handed "task-manager socket" by either name.
#[cfg(target_os = "macos")]
const DAEMON_PRIVATE_SOCKET_NAMES: &[&str] = &["daemon.sock", "acp.sock"];

/// The sockets of the daemon this launch's recorder reports to that a
/// sandboxed workload must never reach: its control socket
/// ([`recording_daemon_control_socket`]) and the control and ACP sockets its
/// PID file publishes. Read from this process's environment, so callers must
/// run it before the daemon coordinates are scrubbed.
#[cfg(target_os = "macos")]
fn recording_daemon_private_sockets() -> Vec<PathBuf> {
    let mut sockets = vec![recording_daemon_control_socket()];
    let pid_file = recording_daemon_pid_file();
    match ah_server::pidfile::read_pid_file_opt(&pid_file) {
        Ok(Some(published)) => {
            sockets.push(published.control_sock);
            sockets.extend(published.acp_sock);
        }
        Ok(None) => {}
        // An unreadable PID file publishes nothing; the sockets it would have
        // named stay refused by name ([`DAEMON_PRIVATE_SOCKET_NAMES`]) unless
        // the daemon was started with custom ones, which the launch then
        // cannot tell apart from a task-manager socket.
        Err(err) => tracing::warn!(
            pid_file = %pid_file.display(),
            error = %err,
            "macOS sandbox: cannot read the daemon's PID file for the sockets it publishes"
        ),
    }
    sockets
}

/// The paths a macOS-sandboxed launch admits a connect to, and carries
/// read-only, for the task-manager sockets it hands its workload:
///
/// * `recorder_socket`, the recorder's (`--task-manager-socket` or
///   `AH_TASK_MANAGER_SOCKET`);
/// * `agent_socket`, the agent's own `--task-manager-socket`
///   ([`ah_agents::AgentLaunchConfig::task_manager_socket`]), the daemon's own
///   socket on the "Direct to the daemon's own socket" route
///   ([`RecordedAcpEventRoute::DirectToDaemonSocket`]).
///
/// With the network denied, Seatbelt admits a Unix-socket connect only to a
/// path the profile names, so a socket left out here is refused with `EPERM`:
/// before this, neither was named and the Harbor ACP wrapper failed with
/// "connect direct task-manager socket …: Operation not permitted"
/// (`specs/Sandboxing/Local-Sandboxing-on-macOS.md` §5.2; `specs/ACP.md` §
/// "Which daemon a recorded launch reports to").
///
/// Each socket is admitted once, as given and as resolved
/// ([`crate::sandbox::seatbelt_path_forms`]: Seatbelt matches the resolved
/// path, `/private/var/…` for `/var/…`). Exact paths only: never a directory,
/// and never a socket in `never_admitted` (the daemon's control and ACP
/// sockets, [`recording_daemon_private_sockets`]) or named like one
/// ([`DAEMON_PRIVATE_SOCKET_NAMES`]), even if a caller hands one as its
/// task-manager socket, directly or through a symbolic link: every form is
/// checked.
#[cfg(target_os = "macos")]
fn macos_sandbox_task_manager_sockets(
    recorder_socket: Option<&Path>,
    agent_socket: Option<&Path>,
    never_admitted: &[PathBuf],
) -> Vec<PathBuf> {
    let is_private = |path: &Path| {
        let private_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| DAEMON_PRIVATE_SOCKET_NAMES.contains(&name));
        private_name
            || never_admitted
                .iter()
                .any(|private| ah_core::task_manager_wire::same_socket_path(private, path))
    };
    let mut forms: Vec<PathBuf> = Vec::new();
    for socket in [recorder_socket, agent_socket].into_iter().flatten() {
        // Every form is checked, not only the path as handed: the resolved
        // form follows a symbolic link at the socket itself, so a handed
        // `tm.sock` linking to `daemon.sock` resolves to the control socket.
        let socket_forms = crate::sandbox::seatbelt_path_forms(socket);
        if !socket.is_absolute() || socket_forms.iter().any(|form| is_private(form)) {
            tracing::warn!(
                socket = %socket.display(),
                "macOS sandbox: not admitting a connect to a handed task-manager socket that is \
                 (or resolves to) the daemon's control or ACP socket, or not an absolute path"
            );
            continue;
        }
        for form in socket_forms {
            if !forms.contains(&form) {
                forms.push(form);
            }
        }
    }
    forms
}

async fn resolve_devcontainer_starting_point_image_with<T, S, SFut, E, EFut, V, VFut, M, MFut>(
    from_snapshot: Option<&str>,
    starting_point: Option<&StartingPointMode>,
    select_existing_image: S,
    select_exact_image: E,
    image_exists: V,
    materialize_starting_point: M,
) -> anyhow::Result<T>
where
    T: StartingPointImageRef,
    S: FnOnce(StartingPointImageSelectionMode) -> SFut,
    SFut: std::future::Future<Output = anyhow::Result<Option<T>>>,
    E: FnOnce(&str) -> EFut,
    EFut: std::future::Future<Output = anyhow::Result<T>>,
    V: Fn(String) -> VFut,
    VFut: std::future::Future<Output = anyhow::Result<bool>>,
    M: FnOnce() -> MFut,
    MFut: std::future::Future<Output = anyhow::Result<T>>,
{
    if let Some(snapshot) = from_snapshot {
        anyhow::bail!(
            "remote devcontainer --from-snapshot '{snapshot}' is not wired to \
             in-container starting-point restoration yet; use --starting-point clean \
             to materialize a Layer-4 devcontainer image"
        );
    }

    match starting_point {
        None | Some(StartingPointMode::Auto) => {
            if let Some(existing_image) = available_starting_point_image(
                select_existing_image(StartingPointImageSelectionMode::Auto).await?,
                &image_exists,
            )
            .await?
            {
                return Ok(existing_image);
            }
            materialize_starting_point().await
        }
        Some(StartingPointMode::Clean) => {
            if let Some(existing_image) = available_starting_point_image(
                select_existing_image(StartingPointImageSelectionMode::Clean).await?,
                &image_exists,
            )
            .await?
            {
                return Ok(existing_image);
            }
            materialize_starting_point().await
        }
        Some(StartingPointMode::Dirty) => {
            info!(
                "materializing or validating dirty devcontainer starting point against the current workspace source state"
            );
            materialize_starting_point().await
        }
        Some(StartingPointMode::Specific(id)) => {
            let image_ref = select_exact_image(id.as_str()).await?;
            require_available_starting_point_image(image_ref, &image_exists).await
        }
    }
}

fn materialize_devcontainer_starting_point_image(
    start_dir: &Path,
    dirty: bool,
) -> anyhow::Result<RemoteStartingPointImage> {
    let recipe_path = discover_devcontainer_recipe(start_dir)?;
    let orch = ah_vm::backends::docker::DockerOrchestrator::detect().ok_or_else(|| {
        anyhow::anyhow!(
            "remote devcontainer --starting-point clean requires docker, podman, or nerdctl on PATH"
        )
    })?;
    if !orch.is_available() {
        anyhow::bail!(
            "remote devcontainer --starting-point clean requires a reachable {} daemon",
            orch.runtime_bin()
        );
    }

    let args = crate::vm::recipe::VmStartingPointArgs {
        from_recipe: Some(recipe_path),
        clean: !dirty,
        dirty,
        r#ref: None,
        backend: Some(orch.runtime_bin().to_string()),
        rebuild: false,
        dry_run: false,
    };
    let output =
        crate::vm::recipe::run_vm_starting_point(Arc::new(orch), &args, Some(start_dir), true)?;
    parse_materialized_remote_starting_point_image(&output)
}

async fn resolve_vm_starting_point_image_with<T, S, SFut, E, EFut, V, VFut, M, MFut>(
    from_snapshot: Option<&str>,
    starting_point: Option<&StartingPointMode>,
    vm_name: Option<&str>,
    select_existing_image: S,
    select_exact_image: E,
    image_exists: V,
    materialize_starting_point: M,
) -> anyhow::Result<Option<T>>
where
    T: StartingPointImageRef,
    S: FnOnce(StartingPointImageSelectionMode) -> SFut,
    SFut: std::future::Future<Output = anyhow::Result<Option<T>>>,
    E: FnOnce(&str) -> EFut,
    EFut: std::future::Future<Output = anyhow::Result<T>>,
    V: Fn(String) -> VFut,
    VFut: std::future::Future<Output = anyhow::Result<bool>>,
    M: FnOnce() -> MFut,
    MFut: std::future::Future<Output = anyhow::Result<T>>,
{
    if let Some(snapshot) = from_snapshot {
        anyhow::bail!(
            "remote VM --from-snapshot '{snapshot}' is not wired to in-VM \
             starting-point restoration yet; use --starting-point clean to \
             materialize a Layer-4 Linux VM image"
        );
    }

    match starting_point {
        None | Some(StartingPointMode::Auto) => {
            if vm_name.is_none() {
                if let Some(existing_image) = available_starting_point_image(
                    select_existing_image(StartingPointImageSelectionMode::Auto).await?,
                    &image_exists,
                )
                .await?
                {
                    return Ok(Some(existing_image));
                }
                return materialize_starting_point().await.map(Some);
            }
            Ok(None)
        }
        Some(StartingPointMode::Clean) => {
            if let Some(name) = vm_name {
                anyhow::bail!(
                    "remote VM --starting-point clean/dirty cannot be combined with \
                     --vm-name '{name}' yet, because --vm-name selects an existing \
                     VM rather than a base image. Omit --vm-name so Agent Harbor \
                     can create a temporary VM from the materialized Layer-4 image."
                );
            }
            if let Some(existing_image) = available_starting_point_image(
                select_existing_image(StartingPointImageSelectionMode::Clean).await?,
                &image_exists,
            )
            .await?
            {
                return Ok(Some(existing_image));
            }
            materialize_starting_point().await.map(Some)
        }
        Some(StartingPointMode::Dirty) => {
            if let Some(name) = vm_name {
                anyhow::bail!(
                    "remote VM --starting-point clean/dirty cannot be combined with \
                     --vm-name '{name}' yet, because --vm-name selects an existing \
                     VM rather than a base image. Omit --vm-name so Agent Harbor \
                     can create a temporary VM from the materialized Layer-4 image."
                );
            }
            info!(
                "materializing or validating dirty VM starting point against the current workspace source state"
            );
            materialize_starting_point().await.map(Some)
        }
        Some(StartingPointMode::Specific(id)) => {
            if let Some(name) = vm_name {
                anyhow::bail!(
                    "remote VM --starting-point {id} cannot be combined with \
                     --vm-name '{name}' yet, because --vm-name selects an existing \
                     VM rather than a base image. Omit --vm-name so Agent Harbor \
                     can create a temporary VM from the selected Layer-4 image."
                );
            }
            let image_ref = select_exact_image(id.as_str()).await?;
            require_available_starting_point_image(image_ref, &image_exists).await.map(Some)
        }
    }
}

async fn available_starting_point_image<T, V, VFut>(
    selected_image: Option<T>,
    image_exists: &V,
) -> anyhow::Result<Option<T>>
where
    T: StartingPointImageRef,
    V: Fn(String) -> VFut,
    VFut: std::future::Future<Output = anyhow::Result<bool>>,
{
    let Some(image_ref) = selected_image else {
        return Ok(None);
    };
    if image_exists(image_ref.starting_point_image_ref().to_string()).await? {
        Ok(Some(image_ref))
    } else {
        Ok(None)
    }
}

async fn require_available_starting_point_image<T, V, VFut>(
    image_ref: T,
    image_exists: &V,
) -> anyhow::Result<T>
where
    T: StartingPointImageRef,
    V: Fn(String) -> VFut,
    VFut: std::future::Future<Output = anyhow::Result<bool>>,
{
    if image_exists(image_ref.starting_point_image_ref().to_string()).await? {
        Ok(image_ref)
    } else {
        anyhow::bail!(
            "starting-point image artifact '{}' is not available in the selected runtime backend",
            image_ref.starting_point_image_ref()
        )
    }
}

trait StartingPointImageRef {
    fn starting_point_image_ref(&self) -> &str;
}

impl StartingPointImageRef for String {
    fn starting_point_image_ref(&self) -> &str {
        self
    }
}

fn materialize_vm_starting_point_image(
    start_dir: &Path,
    orch: Arc<dyn VmOrchestrator>,
    backend: Option<String>,
    dirty: bool,
) -> anyhow::Result<RemoteStartingPointImage> {
    let recipe_path = discover_linux_vm_recipe(start_dir)?;
    let args = crate::vm::recipe::VmStartingPointArgs {
        from_recipe: Some(recipe_path),
        clean: !dirty,
        dirty,
        r#ref: None,
        backend,
        rebuild: false,
        dry_run: false,
    };
    let output = crate::vm::recipe::run_vm_starting_point(orch, &args, Some(start_dir), true)?;
    parse_materialized_remote_starting_point_image(&output)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RemoteStartingPointImage {
    image_ref: String,
    selection: StartingPointSelection,
}

#[derive(Clone, Copy, Debug, Default)]
struct VmStartingPointLaunch<'a> {
    base_image: Option<&'a str>,
    selection: Option<&'a StartingPointSelection>,
}

impl StartingPointImageRef for RemoteStartingPointImage {
    fn starting_point_image_ref(&self) -> &str {
        &self.image_ref
    }
}

fn remote_starting_point_image_from_record(
    record: &StartingPointRecord,
    accepted_providers: &[&str],
) -> anyhow::Result<RemoteStartingPointImage> {
    let provider_ref = provider_native_artifact_ref(record).with_context(|| {
        format!(
            "starting point '{}' is missing a provider-native image reference",
            record.id
        )
    })?;
    anyhow::ensure!(
        accepted_providers.contains(&provider_ref.provider.as_str()),
        "starting point '{}' uses provider '{}', but this launch requires one of: {}",
        record.id,
        provider_ref.provider,
        accepted_providers.join(", ")
    );
    let image_ref = non_blank_str(&provider_ref.reference)
        .filter(|reference| *reference == provider_ref.reference.as_str())
        .map(str::to_string)
        .with_context(|| {
            format!(
                "starting point '{}' has a non-canonical provider-native image reference",
                record.id
            )
        })?;
    let artifact_identity =
        record.artifact_identity.as_deref().and_then(non_blank_str).with_context(|| {
            format!(
                "starting point '{}' is missing its immutable artifact identity",
                record.id
            )
        })?;
    Ok(RemoteStartingPointImage {
        image_ref,
        selection: StartingPointSelection::image_backed(record.id.clone(), artifact_identity, None),
    })
}

fn parse_materialized_remote_starting_point_image(
    output: &str,
) -> anyhow::Result<RemoteStartingPointImage> {
    let parsed: serde_json::Value = serde_json::from_str(output.trim())
        .context("parse `ah vm starting-point --json` output")?;
    let required = |pointer: &str| {
        parsed
            .pointer(pointer)
            .and_then(|value| value.as_str())
            .and_then(non_blank_str)
            .with_context(|| {
                format!(
                    "`ah vm starting-point --json` did not include a non-empty {pointer} field: {output}"
                )
            })
    };
    let image_ref = required("/build/image")?.to_string();
    let starting_point_id = required("/artifact/id")?;
    let artifact_identity = required("/artifact/artifact_identity")?;
    let status = match required("/build/status")? {
        "built" => StartingPointBuildStatus::Built,
        "cache-hit" => StartingPointBuildStatus::CacheHit,
        status => anyhow::bail!(
            "`ah vm starting-point --json` returned unsupported build.status '{status}'"
        ),
    };
    let materialization_key = Some(required("/materialization_key")?.to_string());
    Ok(RemoteStartingPointImage {
        image_ref,
        selection: StartingPointSelection::image_backed(starting_point_id, artifact_identity, None)
            .with_build(StartingPointBuildMetadata {
                status,
                materialization_key,
            }),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RemoteStartingPointImageSource {
    repo_url: String,
    commit: Option<String>,
    branch: Option<String>,
}

fn remote_starting_point_image_source(
    working_dir: &Path,
) -> Option<RemoteStartingPointImageSource> {
    let repo = VcsRepo::new(working_dir).ok()?;
    let repo_root = repo.root().to_path_buf();
    let repo_url =
        git_stdout_for_starting_point(&repo_root, &["config", "--get", "remote.origin.url"])
            .unwrap_or_else(|| repo_root.display().to_string());
    Some(RemoteStartingPointImageSource {
        repo_url,
        commit: repo.tip_commit("HEAD").ok(),
        branch: repo.current_branch().ok(),
    })
}

fn git_stdout_for_starting_point(workdir: &Path, args: &[&str]) -> Option<String> {
    Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(args)
        .reliable_output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

async fn select_remote_starting_point_image(
    working_dir: &Path,
    mode: StartingPointImageSelectionMode,
    runtime: StartingPointRuntimeSelector,
    accepted_providers: &[&str],
) -> anyhow::Result<Option<RemoteStartingPointImage>> {
    let db = crate::vm::recipe::open_starting_point_database().await?;
    select_remote_starting_point_record_from_database(
        &db,
        working_dir,
        mode,
        runtime,
        accepted_providers,
    )
    .await?
    .as_ref()
    .map(|record| remote_starting_point_image_from_record(record, accepted_providers))
    .transpose()
}

pub(crate) async fn select_remote_starting_point_record_from_database(
    db: &Database,
    working_dir: &Path,
    mode: StartingPointImageSelectionMode,
    runtime: StartingPointRuntimeSelector,
    accepted_providers: &[&str],
) -> anyhow::Result<Option<StartingPointRecord>> {
    let Some(source) = remote_starting_point_image_source(working_dir) else {
        return Ok(None);
    };
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let mut records = store.list_by_repo(&source.repo_url).await.with_context(|| {
        format!(
            "query starting-point image artifacts for repository '{}'",
            source.repo_url
        )
    })?;
    records.retain(|record| {
        provider_native_artifact_ref(record).is_some_and(|provider_ref| {
            accepted_providers.contains(&provider_ref.provider.as_str())
        })
    });
    let source_selector = StartingPointSourceSelector::new(
        Some(source.repo_url.as_str()),
        source.commit.as_deref(),
        source.branch.as_deref(),
    );
    let selected = select_image_backed_layer4_record(&records, mode, &source_selector, &runtime);
    if let Some(record) = selected {
        remote_starting_point_image_from_record(record, accepted_providers)?;
    }
    Ok(selected.cloned())
}

async fn select_exact_remote_starting_point_image(
    id: &str,
    runtime: StartingPointRuntimeSelector,
    accepted_providers: &[&str],
) -> anyhow::Result<RemoteStartingPointImage> {
    let db = crate::vm::recipe::open_starting_point_database().await?;
    let record = select_exact_remote_starting_point_record_from_database(
        &db,
        id,
        runtime,
        accepted_providers,
    )
    .await?;
    remote_starting_point_image_from_record(&record, accepted_providers)
}

pub(crate) async fn select_exact_remote_starting_point_record_from_database(
    db: &Database,
    id: &str,
    runtime: StartingPointRuntimeSelector,
    accepted_providers: &[&str],
) -> anyhow::Result<StartingPointRecord> {
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let record = store.get_including_tombstoned(id).await.with_context(|| {
        format!("query starting-point image artifact '{id}' from the local artifact database")
    })?;
    validate_exact_image_backed_layer4_record(record.as_ref(), id, &runtime)?;
    let record = record.context("validated exact starting-point record disappeared")?;
    remote_starting_point_image_from_record(&record, accepted_providers)?;
    Ok(record)
}

#[cfg(test)]
fn select_remote_starting_point_image_reference_from_records(
    records: &[StartingPointRecord],
    source: &RemoteStartingPointImageSource,
    mode: StartingPointImageSelectionMode,
    runtime: &StartingPointRuntimeSelector,
) -> Option<String> {
    let source = StartingPointSourceSelector::new(
        Some(source.repo_url.as_str()),
        source.commit.as_deref(),
        source.branch.as_deref(),
    );
    select_image_backed_layer4_record(records, mode, &source, runtime)
        .and_then(provider_native_artifact_ref)
        .map(|provider_ref| provider_ref.reference)
}

fn starting_point_image_selection_mode_label(
    mode: StartingPointImageSelectionMode,
) -> &'static str {
    match mode {
        StartingPointImageSelectionMode::Auto => "auto",
        StartingPointImageSelectionMode::Clean => "clean",
        StartingPointImageSelectionMode::Dirty => "dirty",
    }
}

pub(crate) fn supports_legacy_linux_vm_starting_points(
    vm_orchestrator: &str,
    vm_guest_os: &str,
) -> bool {
    match vm_orchestrator {
        "qemu" if cfg!(target_os = "linux") => vm_guest_os != "macos",
        "tart" if cfg!(target_os = "macos") => vm_guest_os == "linux",
        "auto" if cfg!(target_os = "linux") => vm_guest_os != "macos",
        _ => false,
    }
}

pub(crate) fn legacy_linux_vm_starting_point_providers(
    vm_orchestrator: &str,
) -> &'static [&'static str] {
    match vm_orchestrator {
        "qemu" | "auto" if cfg!(target_os = "linux") => {
            &["qemu", "qemu-linux", "qemu-kvm", "qemu-default"]
        }
        "tart" if cfg!(target_os = "macos") => &["tart", "tart-linux-arm"],
        _ => &[],
    }
}

fn discover_linux_vm_recipe(start_dir: &Path) -> anyhow::Result<PathBuf> {
    let mut cur = if start_dir.as_os_str().is_empty() {
        std::env::current_dir().context("get cwd")?
    } else if start_dir.is_file() {
        start_dir.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
    } else {
        start_dir.to_path_buf()
    };

    loop {
        let linux_candidate = cur.join(".ah").join("vm-recipe-linux.toml");
        if linux_candidate.is_file() {
            return Ok(linux_candidate);
        }

        let vm_candidate = cur.join(".ah").join("vm-recipe.toml");
        if vm_candidate.is_file() {
            let text = fs::read_to_string(&vm_candidate)
                .with_context(|| format!("read recipe {}", vm_candidate.display()))?;
            let recipe = ah_vm_recipe::Recipe::from_str(&text)
                .with_context(|| format!("parse recipe {}", vm_candidate.display()))?;
            if recipe.base.family.starts_with("linux-") {
                return Ok(vm_candidate);
            }
        }

        if cur.join(".git").exists() || cur.join(".hg").exists() || cur.join(".jj").exists() {
            anyhow::bail!(
                "no .ah/vm-recipe-linux.toml or Linux .ah/vm-recipe.toml found between cwd \
                 and the nearest VCS root ({})",
                cur.display()
            );
        }
        match cur.parent() {
            Some(parent) => cur = parent.to_path_buf(),
            None => anyhow::bail!(
                "no .ah/vm-recipe-linux.toml or Linux .ah/vm-recipe.toml found above {}",
                start_dir.display()
            ),
        }
    }
}

fn discover_devcontainer_recipe(start_dir: &Path) -> anyhow::Result<PathBuf> {
    let mut cur = if start_dir.as_os_str().is_empty() {
        std::env::current_dir().context("get cwd")?
    } else if start_dir.is_file() {
        start_dir.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
    } else {
        start_dir.to_path_buf()
    };

    loop {
        let candidate = cur.join(".ah").join("devcontainer-recipe.toml");
        if candidate.is_file() {
            return Ok(candidate);
        }
        if cur.join(".git").exists() || cur.join(".hg").exists() || cur.join(".jj").exists() {
            anyhow::bail!(
                "no .ah/devcontainer-recipe.toml found between cwd and the nearest VCS root ({})",
                cur.display()
            );
        }
        match cur.parent() {
            Some(parent) => cur = parent.to_path_buf(),
            None => anyhow::bail!(
                "no .ah/devcontainer-recipe.toml found above {}",
                start_dir.display()
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct VmSessionDaemonEndpoints {
    base_url: String,
    fleet_url: Option<String>,
    fleet_required: bool,
}

#[derive(Debug, Clone)]
struct VmSessionDaemonContext {
    pid_file_path: PathBuf,
    control_sock_path: PathBuf,
    spawn_env: Vec<(OsString, OsString)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteApiKeyMaterial {
    None,
    PlaceholderOnly,
    Usable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaudeCredentialPreflightContext {
    DirectRemoteLaunch,
    ManagedProxyProviderCapture,
}

#[derive(Debug, Clone)]
struct ProxyCredentialMaterial {
    account_name: String,
    provider_kind: ProxyProviderKind,
    credential_info: AgentCredentialInfo,
}

/// The base-URL environment variables the per-agent launchers inject to point an
/// agent at a non-default LLM endpoint. Scanned by [`llm_endpoint_egress_hosts`]
/// so a provider override (e.g. an OpenRouter account, a self-hosted gateway)
/// lands on the base egress allowlist accurately, not just the agent default.
// The egress helpers below are consumed from the Linux sandbox arm
// (nftables in-netns filtering, EG3) and the macOS one (the Seatbelt loopback
// carve-outs and the host-side model egress relay, MACSB-AREQ2). On other
// platforms nothing calls them.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const LLM_BASE_URL_ENV_NAMES: [&str; 6] = [
    "ANTHROPIC_BASE_URL",
    "OPENAI_BASE_URL",
    "OPENAI_API_BASE",
    "CODEX_API_BASE",
    "GEMINI_BASE_URL",
    "GOOGLE_GEMINI_BASE_URL",
];

/// Push the bare host of `url` onto `hosts` (case-insensitively deduplicated),
/// skipping URLs without an authority component.
#[cfg(target_os = "linux")]
fn push_egress_host(hosts: &mut Vec<String>, url: &str) {
    if let Some(host) = crate::agent::extensions_launch::egress_host_from_url(url) {
        if !hosts.iter().any(|existing| existing.eq_ignore_ascii_case(&host)) {
            hosts.push(host);
        }
    }
}

/// EG3: the DNS host(s) the launched agent's own LLM traffic will reach.
///
/// The deny-by-default egress firewall (a third-party-Extension clamp, or
/// `--allow-dynamic-domains`, which forces deny-by-default even with an empty
/// Extension host list) must ALWAYS admit these so the sandboxed agent can actually
/// talk to its model — otherwise the feature breaks the agent it is meant to
/// protect. Everything ELSE stays gated behind an Extension declaration or a runtime
/// domain grant.
///
/// Resolution order (first authoritative source wins):
/// 1. An explicit endpoint override on the launch config (`--llm-api`,
///    `--llm-api-proxy-url`, or an account whose provider sets `api_server`):
///    the override is exactly where the agent connects.
/// 2. Otherwise a base-URL env var the launcher injected for a non-default
///    provider (e.g. `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL`).
/// 3. Otherwise the agent's default provider endpoint
///    (`api.anthropic.com` for Claude, `api.openai.com` for Codex, ...).
///
/// Returns bare hosts (no scheme/port/path), matching how the in-netns
/// filtering resolver's allowlist matches DNS QNAMEs.
#[cfg(target_os = "linux")]
fn llm_endpoint_egress_hosts(
    api_server: Option<&str>,
    launch_env: &[(String, String)],
    agent_software: AgentSoftware,
) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for url in llm_endpoint_urls(api_server, launch_env, agent_software) {
        push_egress_host(&mut hosts, &url);
    }
    hosts
}

/// The base URL(s) of the launched agent's own LLM endpoint, by the source
/// order [`llm_endpoint_egress_hosts`] documents (EG3): an explicit endpoint
/// override alone; otherwise every base-URL variable the launch sets that
/// names a host; otherwise the agent's default provider endpoint. Shared by
/// the Linux egress firewall (which keeps only the hosts) and the macOS
/// sandbox (which also needs the ports, MACSB-AREQ2).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn llm_endpoint_urls(
    api_server: Option<&str>,
    launch_env: &[(String, String)],
    agent_software: AgentSoftware,
) -> Vec<String> {
    // 1. Explicit override is authoritative — it is literally the endpoint the
    // agent is pointed at (the proxy URL in tests, a custom LLM URL in prod).
    if let Some(api) = api_server.map(str::trim).filter(|s| !s.is_empty()) {
        return vec![api.to_string()];
    }

    // 2. No explicit override: honour any base-URL env the launcher injected for
    // a non-default provider before falling back to the agent default.
    let mut urls: Vec<String> = launch_env
        .iter()
        .filter(|(key, _)| LLM_BASE_URL_ENV_NAMES.contains(&key.as_str()))
        .map(|(_, value)| value.trim())
        .filter(|value| crate::agent::extensions_launch::egress_host_from_url(value).is_some())
        .map(str::to_string)
        .collect();

    // 3. Fall back to the agent's default provider endpoint.
    if urls.is_empty() {
        urls.push(ProxyProviderKind::default_for_agent(agent_software).base_url().to_string());
    }
    urls
}

/// The host loopback ports the launched agent's own LLM endpoint needs.
///
/// slirp4netns gives a sandbox the host's `127.0.0.1` at
/// [`sandbox_core::SLIRP_HOST_ADDR`] only for the ports a launch names, and a
/// launch names exactly these: the port of an LLM endpoint the agent is
/// pointed at through that address (a local LLM proxy on the host, or the
/// mock in tests), from the same sources, in the same order, as
/// [`llm_endpoint_egress_hosts`]. Everything else on the host's loopback
/// stays out of reach.
#[cfg(target_os = "linux")]
fn llm_endpoint_host_loopback_ports(
    api_server: Option<&str>,
    launch_env: &[(String, String)],
) -> Vec<u16> {
    let explicit = api_server.map(str::trim).filter(|s| !s.is_empty());
    let urls: Vec<&str> = match explicit {
        Some(api) => vec![api],
        None => launch_env
            .iter()
            .filter(|(key, _)| LLM_BASE_URL_ENV_NAMES.contains(&key.as_str()))
            .map(|(_, value)| value.trim())
            .collect(),
    };
    let host = sandbox_core::SLIRP_HOST_ADDR.to_string();
    let mut ports = Vec::new();
    for url in urls {
        let Ok(url) = url::Url::parse(url) else {
            continue;
        };
        if url.host_str() == Some(host.as_str()) {
            if let Some(port) = url.port_or_known_default().filter(|p| !ports.contains(p)) {
                ports.push(port);
            }
        }
    }
    ports
}

/// The `--llm-api` endpoint as a sandboxed agent must dial it.
///
/// Inside the sandbox's network namespace `127.0.0.1` is the sandbox's own
/// loopback, so a provider on the HOST's loopback (the REST server's own LLM
/// API proxy for a task's `llmProvider`, or a local provider) is reachable only
/// at [`sandbox_core::SLIRP_HOST_ADDR`], and only for a port the launch names
/// as a host-loopback exception ([`llm_endpoint_host_loopback_ports`], which
/// reads the endpoint this returns). A loopback `http`/`https` URL with an
/// explicit port is rewritten to that address; any other URL is returned
/// unchanged. Before this a sandboxed task with a local `llmProvider` dialled
/// its own empty loopback and never reached its model (measured at
/// agent-harbor f9d303ac3).
#[cfg(target_os = "linux")]
fn sandbox_reachable_llm_api(api: &str) -> String {
    let Ok(mut url) = url::Url::parse(api.trim()) else {
        return api.to_string();
    };
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    if !loopback || url.port().is_none() || !matches!(url.scheme(), "http" | "https") {
        return api.to_string();
    }
    if url.set_host(Some(&sandbox_core::SLIRP_HOST_ADDR.to_string())).is_err() {
        return api.to_string();
    }
    url.to_string()
}

/// Off Linux the sandbox has no separate network namespace to cross.
#[cfg(not(target_os = "linux"))]
fn sandbox_reachable_llm_api(api: &str) -> String {
    api.to_string()
}

/// The session's connector egress broker, when one runs (Department SaaS
/// Connectors M7d). The broker is Unix-only.
#[cfg(unix)]
type ConnectorBrokerSlot = Option<crate::agent::connector_broker_launch::SessionConnectorBroker>;
#[cfg(not(unix))]
type ConnectorBrokerSlot = Option<NoConnectorBroker>;

/// No platform without the broker ever has one ([`ConnectorBrokerSlot`]).
#[cfg(not(unix))]
enum NoConnectorBroker {}

#[cfg(not(unix))]
impl NoConnectorBroker {
    fn access(&self) -> &crate::agent::extensions_launch::ConnectorBrokerAccess {
        match *self {}
    }

    fn port(&self) -> u16 {
        match *self {}
    }
}

/// How a sandboxed session reaches the daemon with its capability token
/// (SDS5, `specs/Sensitive-Data-Sources.md` § "Daemon authentication as
/// implemented").
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SandboxDaemonSessionAccess {
    /// Entries to set in the sandboxed process's environment.
    pub env: Vec<(String, String)>,
    /// The session listener's host port, to name as a per-port exception.
    pub host_loopback_port: Option<u16>,
}

/// The daemon access a sandboxed session gets: its capability token
/// (`AH_SESSION_TOKEN`) always, and the daemon's token-only session listener
/// (`AH_DAEMON_SESSION_URL`) only when the sandbox has a slirp uplink. Then
/// the listener's port becomes the launch's per-port exception and the URL is
/// rewritten to the slirp host address. Only a loopback listener URL is ever
/// opened this way; anything else is not passed. Without an uplink the
/// session reaches the daemon only through its Unix sockets.
#[cfg(target_os = "linux")]
pub fn sandbox_daemon_session_access(
    session_token: Option<&str>,
    session_url: Option<&str>,
    slirp_uplink: bool,
) -> SandboxDaemonSessionAccess {
    use ah_rest_server::data_auth::{SESSION_TOKEN_ENV, SESSION_URL_ENV};
    let mut access = SandboxDaemonSessionAccess::default();
    let Some(token) = session_token.map(str::trim).filter(|token| !token.is_empty()) else {
        return access;
    };
    access.env.push((SESSION_TOKEN_ENV.to_string(), token.to_string()));
    if !slirp_uplink {
        return access;
    }
    let Some(mut url) = session_url.and_then(|url| url::Url::parse(url.trim()).ok()) else {
        return access;
    };
    let Some(port) = url.port() else {
        return access;
    };
    if !url_names_loopback(&url) || url.scheme() != "http" {
        return access;
    }
    if url.set_host(Some(&sandbox_core::SLIRP_HOST_ADDR.to_string())).is_err() {
        return access;
    }
    access.env.push((SESSION_URL_ENV.to_string(), url.to_string()));
    access.host_loopback_port = Some(port);
    access
}

#[cfg(target_os = "linux")]
use super::necessary_services::url_names_loopback;
/// The necessary services of a sandboxed session (§7), kept in their own
/// module; re-exported here beside [`sandbox_daemon_session_access`].
#[cfg(target_os = "linux")]
pub use super::necessary_services::{sandbox_capture_route_access, sandbox_sdk_base_url};

/// How long a launch waits for the daemon to start its agent's browser
/// session ([`AgentStartArgs::start_direct_browser_session`]), the daemon's
/// start included.
const BROWSER_SESSION_START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The control connection a direct launch's browser session lives on
/// (`ah_rest_server::direct_sessions`): the daemon ends the session when it
/// closes, so the launch holds it until its agent is gone; if the launcher
/// dies, the kernel closes it. Nothing is sent on it again.
pub(crate) struct DirectBrowserSession {
    #[allow(
        dead_code,
        reason = "held open, never used: its closing ends the session"
    )]
    stream: ah_ipc::BoxedIpcStream,
}

impl std::fmt::Debug for DirectBrowserSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DirectBrowserSession")
    }
}

/// Whether a direct launch's browser session gets the network
/// (`ah_rest_server::direct_sessions`): its browser's network is the public
/// one or none, so a sandbox with the network restricted to an egress
/// allowlist (Linux EX8b, `egress_allowlist_hosts`) gets none, never more
/// than the sandbox reaches.
pub(crate) fn direct_browser_session_network(
    sandbox_allows_network: bool,
    egress_allowlist_hosts: &[String],
) -> bool {
    sandbox_allows_network && egress_allowlist_hosts.is_empty()
}

/// Whether a sandboxed launch must tell the daemon its session's browser has
/// no network (`ah_rest_server::browser_network`): its sandbox gives the
/// browser none ([`direct_browser_session_network`]: no network, an Extensions
/// clamp, a Linux egress allowlist), and the session is not the direct one
/// this launch itself started with that network
/// (`started_direct_session`). The report is made whatever the launch
/// asked for: the daemon reads a stored session's network from its stored
/// request, which this launch cannot see, so a launch whose `--allow-network`
/// does not match it (a request without a `sandbox` the launch still runs
/// sandboxed, a flag lost on the way) must still leave the browser with no
/// more than its sandbox. A launch holding no session token has nothing to
/// report ([`AgentStartArgs::narrow_executor_session_browser_network`]).
pub(crate) fn executor_session_must_narrow_browser_network(
    browser_allow_network: bool,
    started_direct_session: bool,
) -> bool {
    !browser_allow_network && !started_direct_session
}

/// The `browser-profile:<name>` sources of a launch's grant (`--data-source`
/// and the daemon's `AH_DATA_SOURCE_GRANT`).
pub(crate) fn granted_browser_profiles(grant: &[String]) -> Vec<String> {
    grant
        .iter()
        .filter(|source| {
            ah_config_types::data_sources::DataSourceName::parse(source)
                .is_ok_and(|name| name.is_browser_profile())
        })
        .cloned()
        .collect()
}

/// How long a launch waits for the daemon to mint its capture wrapper's
/// limit-ingest capability (milestone AL2c), the daemon's start included. A
/// launch that waits longer records no limits; it never fails over them.
const LIMIT_INGEST_MINT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The control connection on which the daemon minted a connection-bound
/// limit-ingest token (milestone AL2c). The daemon revokes the token when
/// this connection closes, so the launch holds it until its sandboxed agent
/// (and with it the capture wrapper, which flushes before it exits) is gone;
/// if the launcher dies, the kernel closes it. Nothing is ever sent on it
/// again. Clones share the one connection, which closes with the last.
#[derive(Clone)]
pub struct LimitIngestLeaseConnection(
    #[allow(
        dead_code,
        reason = "held open, never used: its closing is the revocation"
    )]
    std::sync::Arc<std::sync::Mutex<ah_ipc::BoxedIpcStream>>,
);

impl std::fmt::Debug for LimitIngestLeaseConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LimitIngestLeaseConnection")
    }
}

/// Whether the limit-ingest token of a launch on this platform is bound to
/// the launcher's control connection. The Linux namespace arm spawns its
/// sandbox and waits for it, so it holds the connection for the session;
/// the macOS Seatbelt arm `exec`s into its sandbox, which closes the
/// connection (`O_CLOEXEC`) — and must: an inherited connection would hand
/// the sandboxed agent a control channel the daemon attested as
/// unsandboxed — so it takes a token that expires instead.
const LIMIT_INGEST_BIND_TO_CONNECTION: bool = cfg!(target_os = "linux");

/// Ask the local daemon (starting it, as the session's recorder would) for
/// the limit-ingest capability of `session_id`'s capture wrapper, naming
/// `account` (`<agent>:<name>`), over the control socket (milestone AL2c).
/// With `bind_to_connection`, also the connection the token lives on, which
/// the caller must hold for the session. `None`, with a debug line saying
/// why, when the daemon cannot be reached in time or refuses.
async fn mint_limit_ingest_capability(
    session_id: String,
    account: String,
    bind_to_connection: bool,
) -> LimitIngestMint {
    use ah_server::rpc::client::MintFailure;
    let mint = async {
        let options = crate::rest_cli::observer_local_daemon_ensure_options()
            .map_err(|error| MintFailure::Unavailable(format!("{error:#}")))?;
        let mut stream = crate::daemon::launchd_start::ensure_daemon_running(options)
            .await
            .map_err(|error| MintFailure::Unavailable(format!("{error:#}")))?;
        let capability = ah_server::rpc::client::request_session_capability_typed(
            &mut stream,
            &session_id,
            std::slice::from_ref(&account),
            bind_to_connection,
        )
        .await?;
        let lease = bind_to_connection.then(|| {
            LimitIngestLeaseConnection(std::sync::Arc::new(std::sync::Mutex::new(stream)))
        });
        Ok::<_, MintFailure>((capability, lease))
    };
    match tokio::time::timeout(LIMIT_INGEST_MINT_TIMEOUT, mint).await {
        Ok(Ok((capability, lease))) => LimitIngestMint::Minted(capability, lease),
        Ok(Err(MintFailure::Unavailable(reason))) => {
            tracing::debug!(
                %account,
                %reason,
                "account limits: the daemon was not reached for a limit-ingest capability"
            );
            LimitIngestMint::NotReached
        }
        Ok(Err(MintFailure::Refused(reason))) => {
            tracing::debug!(
                %account,
                %reason,
                "account limits: the daemon refused a limit-ingest capability"
            );
            LimitIngestMint::Refused
        }
        Err(_) => {
            tracing::debug!(
                %account,
                "account limits: the daemon did not answer in time for a limit-ingest capability"
            );
            LimitIngestMint::NotReached
        }
    }
}

/// How the daemon answered a request for a limit-ingest capability
/// ([`mint_limit_ingest_capability`]): it minted one, it was not reached (none
/// runs, or it did not answer in time), or it answered and refused. A launch on
/// the host writes the database itself only in the second case (RA-M1b S4a: a
/// refusal is not a daemon to go around).
enum LimitIngestMint {
    Minted(
        ah_server::rpc::client::SessionIngestCapability,
        Option<LimitIngestLeaseConnection>,
    ),
    NotReached,
    Refused,
}

/// The ingest coordinates a sandboxed capture wrapper gets on Linux
/// (milestone AL2c), carried as the session listener is for
/// `AH_DAEMON_SESSION_URL` ([`sandbox_daemon_session_access`], SDS5): with a
/// slirp uplink, a loopback `http` listener URL is rewritten to the slirp
/// host address and its port becomes a per-port exception. Otherwise
/// (no uplink, or a URL that is not a loopback `http` URL with a port) both
/// variables are dropped, and the wrapper records nothing. `env` is the
/// sandboxed process's environment; the returned port, if any, is the
/// exception to add.
#[cfg(target_os = "linux")]
fn carry_limit_ingest_into_sandbox(
    env: &mut Vec<(String, String)>,
    slirp_uplink: bool,
) -> Option<u16> {
    use ah_rest_api_contract::{ACCOUNT_LIMITS_INGEST_TOKEN_ENV, ACCOUNT_LIMITS_INGEST_URL_ENV};
    let url = env
        .iter()
        .find(|(key, _)| key == ACCOUNT_LIMITS_INGEST_URL_ENV)
        .map(|(_, value)| value.clone());
    let url = url?;
    let carried = (|| {
        if !slirp_uplink {
            return None;
        }
        let mut parsed = url::Url::parse(url.trim()).ok()?;
        let loopback = match parsed.host()? {
            url::Host::Ipv4(ip) => ip.is_loopback(),
            url::Host::Ipv6(ip) => ip.is_loopback(),
            url::Host::Domain(domain) => domain == "localhost",
        };
        let port = parsed.port()?;
        if !loopback || parsed.scheme() != "http" {
            return None;
        }
        parsed.set_host(Some(&sandbox_core::SLIRP_HOST_ADDR.to_string())).ok()?;
        Some((parsed.to_string(), port))
    })();
    match carried {
        Some((rewritten, port)) => {
            for (key, value) in env.iter_mut() {
                if key == ACCOUNT_LIMITS_INGEST_URL_ENV {
                    *value = rewritten.clone();
                }
            }
            Some(port)
        }
        None => {
            tracing::debug!(
                slirp_uplink,
                "account limits: the sandbox cannot reach the daemon's session listener, so the \
                 capture wrapper records no limits"
            );
            env.retain(|(key, _)| {
                key != ACCOUNT_LIMITS_INGEST_URL_ENV && key != ACCOUNT_LIMITS_INGEST_TOKEN_ENV
            });
            None
        }
    }
}

/// The agent whose provider endpoint a launch's egress allowlist must admit.
///
/// For `--agent acp` (and every native agent driven through its ACP adapter,
/// such as an empty-start `--agent claude`, which runs `claude-code-acp`), the
/// concrete agent is named by the adapter command; mapping it back keeps the
/// default endpoint correct. An unrecognised adapter keeps `agent_software`.
/// The Manager's stage checks ([`manager_feed_launch_check`],
/// [`prefix_normalization_launch_check`]) name the agent behind an ACP
/// launch the same way.
fn egress_agent_software(
    agent_software: AgentSoftware,
    acp_agent_cmd: Option<&str>,
) -> AgentSoftware {
    if agent_software != AgentSoftware::Acp {
        return agent_software;
    }
    acp_agent_cmd
        .and_then(crate::agent_launchers::acp_adapter_agent_software)
        .unwrap_or(agent_software)
}

#[cfg(target_os = "linux")]
use super::necessary_services::{SandboxEgressPlan, sandbox_egress_plan};

#[derive(Debug, Clone)]
struct ProxyCredentialSessionMaterials {
    primary_account_name: String,
    provider_kind: ProxyProviderKind,
    credential_info: AgentCredentialInfo,
    alternate_credentials: Vec<ProxyCredentialMaterial>,
    dynamic_credential_source: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
enum StoredAccountCredentialOrigin {
    Registry,
    AgentHome(PathBuf),
    HostHome(PathBuf),
}

#[derive(Debug, Clone)]
struct StoredAccountCredentialMaterial {
    credentials: serde_json::Value,
    origin: StoredAccountCredentialOrigin,
    credential_path: PathBuf,
}

#[derive(Debug, Clone)]
struct StoredAccountProjection {
    credential_path: PathBuf,
    credentials: serde_json::Value,
}

struct AgentHomeCredentialCandidate<'a> {
    registry_credentials: &'a serde_json::Value,
    agent_home_credentials: &'a serde_json::Value,
    agent_home: &'a Path,
    agent_home_credential_path: &'a Path,
    registry_credential_path: &'a Path,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct AgentHomeCredentialProjection {
    schema_version: u8,
    agent: AgentSoftware,
    account_name: String,
    credential_path: PathBuf,
    projected_at: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct AgentHomeSessionPruneReport {
    removed_paths: usize,
    failed_paths: usize,
}

/// Agent Harbor isolation directory path patterns.
///
/// These patterns identify paths that are already within an Agent Harbor
/// isolated workspace. When a path contains any of these patterns, workspace
/// preparation should be skipped to prevent double-isolation.
///
/// The patterns correspond to different snapshot providers:
/// - `git-worktrees/` - Git worktree-based isolation
/// - `agentharborfs/` - AgentHarborFS FUSE-based isolation
/// - `zfs/` - ZFS snapshot-based isolation (cache path)
/// - `btrfs/` - Btrfs snapshot-based isolation
/// - `ah-zfs-clones/` - ZFS clone mountpoints (see `zfs.rs` mount_root at `/tmp/ah-zfs-clones/`)
const ISOLATION_PATH_PATTERNS: &[&str] = &[
    "/.cache/ah/git-worktrees/",
    "/.cache/ah/agentharborfs/",
    "/.cache/ah/zfs/",
    "/.cache/ah/btrfs/",
    "/tmp/ah-zfs-clones/",
];

/// Whether `path` lies inside the branch working copy this process was launched
/// into.
///
/// Path *patterns* cannot answer this. `ah branch exec` / `ah branch enter`
/// establish a branch view at whatever path the branch's working copy occupies —
/// an AgentHarborFS view under `$XDG_RUNTIME_DIR`, or, for a path-preserving
/// view, the original repository path itself, which matches no isolation pattern
/// by construction. An agent launched in such a branch would then prepare a
/// SECOND workspace nested inside the first: two live clones, two cleanup
/// obligations, and writes landing somewhere the caller is not looking. The
/// branch context is the authoritative answer, so it is consulted first.
///
/// Canonicalized on both sides where possible, because the two paths routinely
/// reach us through different routes (`$PWD`, a `--cwd` flag, an exported
/// variable) and a symlinked repository would otherwise compare unequal to
/// itself.
fn path_is_inside_entered_branch(path: &Path, branch_path: &Path) -> bool {
    let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    canonical(path).starts_with(canonical(branch_path))
}

/// Checks if a path is already within an Agent Harbor isolated workspace.
///
/// This function detects whether the given path is under one of the Agent Harbor
/// isolation directories (e.g., `~/.cache/ah/git-worktrees/`, `~/.cache/ah/agentharborfs/`).
/// When running inside an already-isolated workspace, additional workspace preparation
/// should be skipped to prevent double-isolation and ensure nested agent invocations
/// work correctly.
///
/// # Arguments
///
/// * `path` - The path to check for isolation status
///
/// # Returns
///
/// Returns `true` if the path is within an isolated workspace, `false` otherwise.
///
/// # Example
///
/// ```ignore
/// use std::path::Path;
///
/// // Path inside an isolated workspace
/// let isolated = Path::new("/home/user/.cache/ah/git-worktrees/abc123/my-repo");
/// assert!(is_already_isolated_workspace(isolated));
///
/// // Regular path - not isolated
/// let regular = Path::new("/home/user/projects/my-repo");
/// assert!(!is_already_isolated_workspace(regular));
/// ```
pub fn is_already_isolated_workspace(path: &Path) -> bool {
    // The branch context is only a claim: it is inherited by every descendant,
    // including one that runs outside the branch's view, where the same path is
    // the source tree. It counts only when the path really is the branch's
    // working copy here.
    if let Some(view) = crate::branch_context::inherited_branch_view() {
        if path_is_inside_entered_branch(path, view.visible_path())
            && crate::branch_context::claim_presence(&view)
                == crate::branch_context::ViewPresence::Inside
        {
            return true;
        }
    }
    let path_str = path.to_string_lossy();
    ISOLATION_PATH_PATTERNS.iter().any(|pattern| path_str.contains(pattern))
}

/// Whether an isolated-working-copy launch is about to run with no isolated
/// workspace, which would execute the agent in place in the operator's source
/// tree.
///
/// `settle_launch_workspace` yields no prepared (and no handed-over) workspace
/// only for launches that legitimately run where they are: an explicit
/// `--working-copy in-place`, a remote sandbox that prepares its own workspace,
/// a launch that entered an inherited branch view, or a cwd that is itself an
/// Agent Harbor isolated workspace. When none of those hold but an isolated
/// working copy was requested, running here would silently fall back to
/// in-place in the canonical checkout — which the `--working-copy` contract
/// forbids ("isolated / cow-overlay / worktree never fall back to in-place").
/// This is the last-moment invariant that turns that into a refusal instead.
fn isolated_launch_lacks_its_workspace(
    has_prepared_workspace: bool,
    has_handed_over_workspace: bool,
    working_copy: WorkingCopyMode,
    skips_host_prep_for_remote: bool,
    cwd_is_isolated: bool,
    cwd_in_entered_branch: bool,
) -> bool {
    !has_prepared_workspace
        && !has_handed_over_workspace
        && working_copy != WorkingCopyMode::InPlace
        && !skips_host_prep_for_remote
        && !cwd_is_isolated
        && !cwd_in_entered_branch
}

/// Controls whether Agent Harbor runs third-party agents with an isolated HOME.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum HomeIsolationMode {
    /// Use an Agent Harbor managed HOME under AH_HOME.
    Isolated,
    /// Use the caller's own HOME and the agent's own login there; a stored
    /// account is projected without writing that HOME.
    Host,
}

impl HomeIsolationMode {
    pub fn enabled(self) -> bool {
        matches!(self, Self::Isolated)
    }
}

/// What a launch knows about its session's durable account affinity
/// (`RAR4`; see [`crate::agent::session_affinity`]).
#[derive(Clone, Debug, Default)]
pub struct LaunchAffinityState {
    /// The agent of an `--account <agent>:<name>` label, which `run` reduced
    /// to the bare name in `account`: it narrows the local lookup to that
    /// agent's account, and a remote proxy launch refuses it unless its
    /// account can serve the launched agent. `None` for a bare name.
    pub explicit_account_agent: Option<AgentSoftware>,
    /// Whether the launch's agent was named by the command line (every
    /// `ah <agent>` launcher, `ah agent start --agent <agent>`) rather than
    /// defaulted. A named agent is the agent that runs: an `--account` of
    /// another agent is refused, never followed. Only an `ah agent start`
    /// with no `--agent` lets its account decide the agent
    /// ([`effective_agent_for_account`]).
    pub agent_pinned: bool,
    /// Live AH-managed sessions per account, for scored selection.
    pub live_session_counts: ah_credentials::LiveSessionCounts,
    /// The accounts' usage windows from the daemon database's account limits
    /// store (Account Limits Dashboard AL9), for scored selection.
    pub limit_snapshots: std::sync::Arc<ah_credentials::StoreLimitSnapshots>,
    /// A continuation's persisted affinity: its cumulative repository LLM
    /// policy narrows the account resolution, the proxy's permitted accounts
    /// and its switching alternates.
    pub persisted: Option<ah_domain_types::SessionAccountAffinity>,
    /// The account a continuation re-bound (its persisted account, or the
    /// permitted fallback), resolved as if passed with `--account`.
    pub rebound_account: Option<String>,
    /// What the refresh of stale readings before selection did
    /// (`refresh_stale_readings_before_selection`), for the account notice;
    /// `None` when no reading was stale or no refresh was made.
    pub refresh_summary: Option<String>,
    /// The daemon session registry row this launch runs (`RAR5`): the LLM API
    /// proxy re-binds its `associated_account` on a runtime switch, records
    /// the wait-out events and parks it until a rate-limit reset.
    pub registry: Option<SessionRegistryRef>,
    /// The daemon database this launch resolved, whether or not it holds a
    /// row for this session. A launch without a row (`registry` is `None`)
    /// still binds its proxy session to it, so the wait-out's cached reset
    /// fallback reads the account limits store (Account Limits Dashboard AL9).
    pub daemon_database: Option<PathBuf>,
    /// What the transparent-capture wrapper's limit recorder is handed
    /// (Account Limits Dashboard AL2b;
    /// [`AgentStartArgs::account_limits_recording_for_launch`]): the daemon
    /// database above, this device's id and the stored account the launch
    /// runs on. Filled by `run` once the account's credential is projected;
    /// `None` records nothing.
    pub account_limits_recording: Option<crate::agent_launchers::AccountLimitsRecording>,
    /// The control connection a sandboxed launch's connection-bound
    /// limit-ingest token lives on (milestone AL2c,
    /// [`LimitIngestLeaseConnection`]): held with the launch, so the daemon
    /// revokes the token when the launch ends.
    pub account_limits_ingest_lease: Option<LimitIngestLeaseConnection>,
    /// The breakage outbox coordinates of a launch whose capture wrapper runs
    /// on the host (Account Limits Dashboard AL22): set only while reporting
    /// is on and a daemon runs, and held with the launch, so the daemon
    /// revokes the token when the launch ends. A sandboxed capture wrapper
    /// is never handed it. From AL26 a launch through a long-running proxy
    /// on this host holds one too, for its prepared session
    /// (`proxy_session_account_binding_for`); the token stays in this
    /// process and that proxy's memory, never in the agent's environment.
    pub breakage_outbox_lease: Option<crate::breakage_reports_cmd::BreakageOutboxLease>,
    /// Whether the launch's stored account was chosen rather than named with
    /// `--account` (selection, a configured default, a task hint, or a
    /// continuation's affinity): only such a launch is moved to the next
    /// account when its agent meets a usage limit at start
    /// ([`crate::agent::limit_rollover`], FC10).
    pub account_chosen: bool,
    /// How many times this launch was already moved to another account
    /// ([`crate::agent::limit_rollover::take_rollover_attempt`]).
    pub limit_rollover_attempt: u32,
    /// This process's environment as the launch started with it, before the
    /// [`INTERNAL_ENV_VARS`] scrub and before the launch set anything on
    /// itself: a re-made launch gets exactly this
    /// ([`crate::agent::limit_rollover::LimitRolloverWatch::launch_env`]).
    pub launch_env: crate::agent::limit_rollover::LaunchEnvironment,
}

/// Where a launched session's durable row lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRegistryRef {
    /// The daemon database.
    pub database: PathBuf,
    /// The session's id.
    pub session_id: String,
}

/// What [`AgentStartArgs::select_launch_account`] chose for a launch, and what
/// the rest of the launch needs from the choice.
pub(super) struct LaunchAccountSelection {
    /// The session registry the choice was recorded in (`RAR4`).
    pub(super) launch_affinity: crate::agent::session_affinity::LaunchAccountAffinity,
    /// The session's row, when the launch has one.
    pub(super) session_record: Option<ah_local_db::SessionRecord>,
    /// The governed repositories' LLM policy the local choice stayed within.
    /// `None` in remote mode, where the proxy host applies it.
    pub(super) repo_llm_policy: Option<ah_credentials::config::EffectiveRepoLlmPolicy>,
    /// The local stored account, or the environment fallback (remote mode, a
    /// launch that keeps the agent's own login).
    pub(super) resolved_credentials: ResolvedCredentials,
}

/// Agent start command arguments
#[derive(Args, Clone)]
pub struct AgentStartArgs {
    /// Agent type to start (includes `acp` to wrap an external ACP-compliant binary)
    #[arg(long, default_value_t = AgentSoftware::Codex)]
    pub agent: AgentSoftware,

    /// Credential account to use for authentication
    ///
    /// Specifies which stored credential account to use when starting the agent:
    /// its name or alias, or the `<agent>:<name>` label `ah accounts list` prints,
    /// which names only that agent's account. The account implies the agent type
    /// (e.g., an account stored for Claude will automatically select the Claude
    /// agent unless --agent is explicitly specified). Through a remote LLM proxy
    /// or on a server, whose side resolves the bare name for the launched agent,
    /// a label must be the launched agent's (pass --agent).
    ///
    /// Account resolution follows this priority chain:
    /// 1. Explicit --account flag (this option)
    /// 2. Config defaults (credentials.defaults.<agent>)
    /// 3. Most-recent active account for the agent type
    /// 4. Interactive prompt if multiple accounts exist with no default
    /// 5. Fallback to environment variables (existing behavior)
    #[arg(long, value_name = "NAME")]
    pub account: Option<String>,

    /// A preferred credential account: the launch takes it only if, when it
    /// binds, the account is below its concurrency cap and not refused by
    /// the admission gate, and otherwise selects as without it
    /// (`specs/Credentials-Management.md` § Five-hour admission, "Every
    /// binding path"). Unlike `--account` it overrides nothing. Internal
    /// surface of the sub-session launch envelope: `ah review codebase` hands
    /// each reviewer the account it planned for it this way, so a reviewer
    /// that starts after others re-checks it at its own bind.
    #[arg(
        long = "account-hint",
        value_name = "NAME",
        conflicts_with = "account",
        hide = true
    )]
    pub account_hint: Option<String>,

    /// Strategy for selecting an account when multiple are available
    /// and `--account` is not given. Overrides `accounts.toml` for this
    /// invocation. One of: `default` | `round-robin` | `highest-limit`
    /// | `auto`. Has no effect when `--account` pins a single account.
    #[arg(long = "accounts-strategy", value_name = "STRATEGY")]
    pub accounts_strategy: Option<ah_credentials::SelectionStrategy>,

    /// Output format: text (default), basic-text, json, or stream-json
    ///
    /// - text: Full animated TUI with human-readable text output
    /// - basic-text: Simple stdout appending without cursor movement or animations
    /// - json: Single JSON object at completion
    /// - stream-json: Newline-delimited JSON events streamed in real-time
    #[arg(long, default_value = "text")]
    pub output_format: OutputFormat,

    /// Non-interactive mode: agent executes a single turn and exits.
    ///
    /// When enabled, the agent will not wait for follow-up prompts after
    /// completing its first turn. This is equivalent to `codex exec`,
    /// `claude -p`, `cursor-agent -p`, etc. for third-party agents.
    ///
    /// **With no prompt this is an empty start** rather than an error: the
    /// session is live, has an id and has run no turn. See
    /// [`crate::common_agent_flags::empty_start_refusal`] for the combinations
    /// that cannot wait for one.
    #[arg(long)]
    pub non_interactive: bool,

    /// Attach to an existing branch created by `ah branch create` instead of
    /// provisioning a workspace of this launch's own
    /// (`crate::common_agent_flags::CommonAgentFlags::branch`).
    #[arg(long = "branch", value_name = "BRANCH")]
    pub branch: Option<String>,

    /// Run on the named executor instead of this machine
    /// (`crate::common_agent_flags::CommonAgentFlags::executor`).
    #[arg(long = "executor", value_name = "ID")]
    pub executor: Option<String>,

    /// Run on an executor advertising this feature
    /// (`crate::common_agent_flags::CommonAgentFlags::requires`). Repeatable.
    #[arg(long = "requires", value_name = "FEATURE[@VERSION_REQ]")]
    pub requires: Vec<String>,

    /// Start the session on this server instead of this machine: a
    /// `[servers.<name>]` catalog name or an http(s) URL, resolved as
    /// `ah login --server` resolves it and authenticated with the session
    /// `ah login` stored for it (renewed when expired) or the catalog entry's
    /// API key (Self-Hosted-Fleet.md §3.5). Like `--api-base-url`, which wins
    /// when both are given, it makes this launch a thin REST client of that
    /// server.
    #[arg(long = "server", value_name = "NAME|URL")]
    pub server: Option<String>,

    /// Attach to the session once the server has created it: in this
    /// terminal, or with `--split` through the terminal multiplexer, exactly
    /// as `ah session attach [--split <MODE>]` (Self-Hosted-Fleet.md §3.5).
    /// Needs a server target (`--server` or `--api-base-url`): a local launch
    /// already runs in this terminal.
    #[arg(long = "attach", default_value_t = false)]
    pub attach: bool,

    /// With `--attach`: place the attachment in the multiplexer (`none` = a
    /// new window, else a split of the current window).
    #[arg(long = "split", value_enum, value_name = "MODE")]
    pub attach_split: Option<crate::session_attach_placement::AttachSplit>,

    /// Select this role's system prompt from the registry
    /// ([`ah_prompt_assembly::role`]); the session's prompt is assembled from
    /// the base prompt, the role prompt and the prompt fragments of its
    /// enabled Extensions ([`ah_prompt_assembly::assemble`]).
    #[arg(long = "role", value_name = "NAME")]
    pub role: Option<String>,

    /// Labels (`k=v`) for the task a Direct API launch creates. Set by the
    /// launchers' `--label` ([`crate::common_agent_flags::CommonAgentFlags`]);
    /// `ah agent start` itself takes none.
    #[arg(skip)]
    pub labels: Vec<String>,

    /// A prompt snapshot the launching server already assembled for this
    /// session (`specs/Enabled-Practices.md` § "Prompt assembly"). Its system
    /// text and task-turn text are delivered verbatim and nothing is
    /// re-assembled. Internal surface of the REST server's task executor.
    #[arg(long = "prompt-snapshot", value_name = "PATH", hide = true)]
    pub prompt_snapshot: Option<PathBuf>,

    /// The session's prompt once resolved: assembled (or read) once per launch
    /// and shared by every reader (`super::prompt_assembly`). Not a CLI flag.
    #[arg(skip)]
    pub resolved_prompt: super::prompt_assembly::ResolvedPrompt,

    /// Agent UI style: native (default) or ah
    ///
    /// - native: Use the agent's native TUI and output schema
    /// - ah: Use Agent Harbor's unified TUI and schema. Aliases: "agent-harbor"
    ///   When combined with agents that support ACP, this enables the Agent Activity TUI.
    #[arg(long, value_name = "native|ah", default_value = "native")]
    pub agent_ui_style: AgentUiStyle,

    /// Strict output specification mode
    ///
    /// When enabled, the agent will fail immediately if the requested output
    /// configuration is not supported by the agent. Without this flag, the
    /// system will fallback to the closest supported mode.
    #[arg(long)]
    pub strict_output_spec: bool,

    /// Custom LLM API URI for agent backend
    #[arg(long, value_name = "URI")]
    pub llm_api: Option<String>,

    /// API key for custom LLM API
    #[arg(long, value_name = "KEY")]
    pub llm_api_key: Option<String>,

    /// LLM API proxy URL to use for routing requests
    #[arg(long, value_name = "URL")]
    pub llm_api_proxy_url: Option<String>,

    /// Wait out a rate/usage limit (5-hour session or weekly) on the session's
    /// account when its reset is at most this far away, instead of switching
    /// accounts: integer minutes or a duration (`15m`, `1h30m`, `90s`); `0`
    /// always switches when a permitted alternate exists. Overrides
    /// `AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO` and
    /// `[credentials.switching] wait-out-session-limit-up-to` (default 15m).
    #[arg(long, value_name = "DURATION")]
    pub wait_out_session_limit_up_to: Option<String>,

    /// Working copy mode
    #[arg(long, value_enum, default_value = "isolated")]
    pub working_copy: WorkingCopyMode,

    /// Filesystem snapshot provider.
    ///
    /// Selects the provider that prepares an isolated working copy (`auto`,
    /// the default, picks the best one). Naming a provider (`zfs`, `btrfs`,
    /// `git`, `agentharborfs`, …) also turns on continuous snapshots — one after
    /// every file-changing tool call — which are otherwise off; `auto` does
    /// not, and `disable` turns all snapshotting off. The `fs-snapshots`
    /// configuration key opts in the same way when this flag is `auto`.
    #[arg(long, value_enum, default_value = "auto")]
    pub fs_snapshots: FsSnapshotsType,

    /// Orchestrator override of the continuous-snapshot decision (`on`/`off`),
    /// for callers that pass `--fs-snapshots` only to choose how a workspace is
    /// prepared (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous
    /// snapshots are opt-in").
    #[arg(
        long = "continuous-snapshots",
        value_parser = clap::builder::BoolishValueParser::new(),
        hide = true
    )]
    pub continuous_snapshots: Option<bool>,

    /// Controls whether third-party agents run with an Agent Harbor managed HOME.
    ///
    /// `isolated` copies/projects credentials into an AH-owned HOME and may
    /// write agent setup files there. `host` preserves the caller's HOME and
    /// skips isolated-home preparation; requested MCP/skill configuration may
    /// still be applied to the native agent configuration. A stored account
    /// with `host` is projected without writing that HOME, in unsandboxed
    /// launches only.
    #[arg(long = "home-isolation", value_enum, default_value = "isolated")]
    pub home_isolation: HomeIsolationMode,

    /// Working directory for agent execution
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Relative output files to collect from a VM/devcontainer session after
    /// the agent exits. Internal coordinator surface used by `ah review`.
    #[arg(long = "collect-output-file", value_name = "REL_PATH", hide = true)]
    pub collect_output_files: Vec<PathBuf>,

    /// The seeded native session a resumed launch continues: the session file
    /// the session forker wrote into the fork's workspace. The launcher
    /// carries it into the home and working directory it runs the agent with
    /// before the agent starts, where the agent's resume arguments (after
    /// `--`) find it. Internal surface of the REST server's resumed launches
    /// (a dormant session's relaunch, a session branch's child).
    #[arg(long = "resume-session-file", value_name = "PATH", hide = true)]
    pub resume_session_file: Option<PathBuf>,

    /// The working directory of the execution a relaunch continues: the
    /// workspace the session's lost process ran in. The launcher resumes that
    /// execution's own transcript, kept in the agent's home under this
    /// directory's project key, when it holds more of the conversation than
    /// the seeded session (`ah_agents::resumed_session::recover_lost_claude_session`).
    /// Internal surface of the REST server's dormant-session relaunch.
    #[arg(long = "resume-recover-cwd", value_name = "PATH", hide = true)]
    pub resume_recover_cwd: Option<PathBuf>,

    /// `ah session new --seed-from`: the `.ah-seed-<uuid>` directory holding
    /// the seed [`Self::resume_session_file`] names (`crate::session_seed`).
    /// A seeded launch is a new session, not a continuation: its role and
    /// task are composed into its first turn as a fresh launch's are, and the
    /// directory is removed once the agent's adapter has carried the seed
    /// into the agent's home. Set by the launcher, never parsed.
    #[arg(skip)]
    pub seed_dir: Option<PathBuf>,

    /// Command to launch an external ACP-compliant agent (used when --agent acp)
    /// Examples: `mock-agent --scenario path.yaml`, `opencode-local acp`
    #[arg(long = "acp-agent-cmd", value_name = "CMD", env = "AH_ACP_AGENT_CMD")]
    pub acp_agent_cmd: Option<String>,

    /// Hand the ACP agent's stdio to this launch's caller instead of driving
    /// it: this process's stdin and stdout become the agent's, and the
    /// caller is its ACP client, for as long as the agent runs. The launch
    /// still selects the account, isolates the home and wraps the agent in
    /// request capture. Used by the Manager's long-lived ACP host
    /// (`specs/Manager-Agent.md` § "The long-lived ACP agent host"). Needs
    /// `--agent acp` and `--acp-agent-cmd`, takes no `--prompt`, and runs
    /// on this host only.
    #[arg(long = "acp-stdio")]
    pub acp_stdio: bool,

    /// Restore workspace from filesystem snapshot (enables fast task launch).
    ///
    /// This is a shorthand for `--starting-point <ID>`. Cannot be combined
    /// with `--starting-point`.
    #[arg(long, conflicts_with = "starting_point")]
    pub from_snapshot: Option<String>,

    /// Starting point mode for workspace provisioning.
    ///
    /// Controls which starting point is used when provisioning the agent workspace:
    /// - `auto`: Explicitly let the system choose the best starting point
    /// - `clean`: Use a clean-build starting point
    /// - `dirty`: Use a dirty capture of the current working copy
    /// - `<id>`: Use a specific starting point by its ID
    ///
    /// See the Session Starting Points specification for full details:
    /// `specs/Session-Starting-Points.md`
    #[arg(long = "starting-point", value_name = "MODE|ID")]
    pub starting_point: Option<StartingPointMode>,

    /// The sandbox selection flags every launching command shares
    /// (`crate::sandbox_selection`, `specs/CLI/sandbox.md` § Sandbox Profile
    /// Selection). With no selection the launch runs under the built-in
    /// `local` profile; `--no-sandbox` runs it unsandboxed.
    #[command(flatten)]
    pub sandbox_selection: crate::sandbox_selection::SandboxSelectionArgs,

    /// The sandbox override flags every launching command shares (`--mode`,
    /// `--allow-network`, `--mount-rw`, `--pids-max`, …). `--mode` keeps the
    /// `--sandbox-mode` spelling the REST server's launch surface uses.
    #[command(flatten)]
    pub sandbox_overrides: crate::sandbox_selection::SandboxOverrideArgs,

    /// The spec this launch runs under, once [`Self::resolve_sandbox`] reduced
    /// the flags above (or read the parent's `--resolved-sandbox-spec`). Every
    /// sandbox decision of the launch reads it, never the flags.
    #[arg(skip)]
    pub resolved_sandbox: Option<crate::sandbox_selection::ResolvedSandbox>,

    /// The `[sandbox]` settings the resolved spec lowers to
    /// (`crate::sandbox_selection::lower_to_sandbox_config`): what the local
    /// sandbox, the VM and devcontainer launches and the egress planner read.
    /// Default (all unset) until [`Self::resolve_sandbox`] runs.
    #[arg(skip)]
    pub sandbox_settings: ah_config_types::sandbox::SandboxConfig,

    /// The configuration layers the sandbox resolves against, when the caller
    /// already loaded them (a direct launcher); otherwise `run` loads them for
    /// `--cwd`.
    #[arg(skip)]
    pub sandbox_config: Option<std::sync::Arc<ah_config_types::sandbox_profiles::EffectiveConfig>>,

    /// Where this session's safety measurements live
    /// (`specs/Agent-Safety-Prompts.md`).
    ///
    /// The recorder one level up chooses it and exports it as
    /// `AH_SESSION_STATE_DIR`, because the party that BUILDS the sandbox is
    /// this launcher and it is the only one that can measure the sandbox from
    /// inside it. It is deliberately NOT forwarded into the sandbox's own
    /// environment (`sandbox_parent_env_is_allowed` admits no `AH_SESSION_*`):
    /// the gate's § "Who may write the evidence" rests on the sandboxed agent
    /// never learning this path.
    #[arg(
        long = "session-state-dir",
        value_name = "DIR",
        hide = true,
        env = "AH_SESSION_STATE_DIR"
    )]
    pub session_state_dir: Option<PathBuf>,

    /// VM orchestrator backend to use when --sandbox-type vm is specified.
    ///
    /// Controls which hypervisor or VM management tool is used for VM-based
    /// sandboxing. Supported values:
    /// - `auto`: Auto-detect the best available backend (default). On macOS,
    ///   prefers Tart for macOS guests (per Dev-VM-Sessions.md) and falls back
    ///   to Lima for Linux guests. On Linux, QEMU is preferred; on Windows,
    ///   Hyper-V.
    /// - `tart`: Use Tart (macOS only, requires `tart` and `sshpass` in PATH).
    ///   Supports both macOS and Linux-ARM guests; the guest is selected via
    ///   `--vm-guest-os`.
    /// - `lima`: Use Lima (macOS only, requires `limactl` in PATH). Linux
    ///   guests only.
    /// - `qemu`: Use QEMU/KVM for Linux guests on Linux hosts.
    /// - `hyperv`: Use Hyper-V (Windows; not yet implemented).
    /// - `virtualbox`: Use VirtualBox (cross-platform; not yet implemented).
    ///
    /// See the [VM Orchestration spec] for details on each backend.
    ///
    /// [VM Orchestration spec]: https://github.com/agent-harbor/agent-harbor/blob/main/specs/VM-Orchestration/VM-Orchestration-Overview.md
    #[arg(long, default_value = "auto")]
    pub vm_orchestrator: String,

    /// Guest operating system to target when selecting a VM orchestrator.
    ///
    /// Influences auto-detection and the Tart backend's golden-image choice:
    /// - `auto` (default): pick the natural guest for the host — `macos` on
    ///   macOS hosts (so `--vm-orchestrator auto` prefers Tart), `linux`
    ///   elsewhere.
    /// - `macos`: macOS guest. Only Tart supports this today.
    /// - `linux`: Linux guest. Lima (macOS), QEMU (Linux), or Tart's Linux-ARM
    ///   variant.
    ///
    /// When `--vm-orchestrator` names a backend explicitly the orchestrator
    /// honours this flag to pick its guest-specific variant where it has one
    /// (e.g. Tart-macOS vs. Tart-Linux-ARM).
    #[arg(long, default_value = "auto")]
    pub vm_guest_os: String,

    #[command(flatten)]
    pub aws_doctor: crate::cloud::aws::AwsStartFlags,

    /// Name of an existing VM to use for VM-based sandboxing.
    ///
    /// When specified, uses the named VM instead of creating a temporary one.
    /// The VM must already exist in the selected orchestrator backend. If the VM
    /// is stopped, it will be started automatically before agent execution.
    ///
    /// When omitted, a temporary VM is created for the agent session and
    /// cleaned up after execution completes.
    #[arg(long)]
    pub vm_name: Option<String>,

    /// Enable seccomp filtering
    #[arg(long, value_parser = parse_bool)]
    pub seccomp: Option<bool>,

    /// Enable seccomp debugging
    #[arg(long, value_parser = parse_bool)]
    pub seccomp_debug: Option<bool>,

    /// Allow web search capabilities for agents that support it
    #[arg(long)]
    pub allow_web_search: bool,

    /// Run the agent CLI with exactly these tools, as a JSON array of the
    /// CLI's own tool names and permission rules (`'["Read","Grep"]'`).
    ///
    /// The agent's permission prompts are then NOT bypassed: a call the list
    /// does not allow is refused without asking. `[]` allows no tool. Only an
    /// agent whose launcher enforces the list accepts it (today `claude`);
    /// any other agent refuses to start. The REST server passes a task's
    /// `allowedTools` here (`specs/REST-Service/API.md`).
    #[arg(long = "allowed-tools", value_name = "JSON", value_parser = parse_allowed_tools)]
    pub allowed_tools: Option<AllowedToolsArg>,

    /// Model to use for the agent (can be overridden by agent-specific flags)
    #[arg(long)]
    pub model: Option<String>,

    /// Model to use specifically for Codex agent (overrides --model)
    #[arg(long)]
    pub codex_model: Option<String>,

    /// Model to use specifically for Copilot agent (overrides --model)
    #[arg(long)]
    pub copilot_model: Option<String>,

    /// Model to use specifically for Claude agent (overrides --model)
    #[arg(long)]
    pub claude_model: Option<String>,

    /// Model to use specifically for Gemini agent (overrides --model)
    #[arg(long)]
    pub gemini_model: Option<String>,

    /// Model to use specifically for Grok agent (overrides --model)
    #[arg(long)]
    pub grok_model: Option<String>,

    /// Model to use specifically for Muse Code agent (overrides --model)
    #[arg(long)]
    pub muse_model: Option<String>,

    /// Model to use specifically for ZCode (Z.ai) agent (overrides --model).
    /// ZCode has no model flag; Agent Harbor selects it in the provider file
    /// it writes for an `--llm-api` endpoint.
    #[arg(long)]
    pub zcode_model: Option<String>,

    /// Model to use specifically for MiniMax Code agent, as `provider/model`
    /// or a bare MiniMax model id (overrides --model)
    #[arg(long)]
    pub minimax_code_model: Option<String>,

    /// Mount the workspace read-only inside the sandbox (bound read-only onto
    /// itself after the writable areas are opened), so the agent changes
    /// nothing in it; `--mount-rw` paths outside it stay writable. Needs
    /// `--sandbox`. The REST server passes a task's
    /// `sandbox.read-only-workspace` here.
    #[arg(long = "read-only-workspace")]
    pub read_only_workspace: bool,

    /// Bind a path read-only onto itself inside the sandbox (repeatable),
    /// sealed after the writable areas are opened; below a `--blacklist` path
    /// it stays readable while its siblings are hidden. Needs the Linux
    /// sandbox (`--sandbox`). The REST server passes a task's
    /// `sandbox.ro-paths` here.
    #[arg(long = "mount-ro", value_name = "PATH")]
    pub mount_ro: Vec<PathBuf>,

    /// Custom prompt text to pass to the agent (overrides task/session prompt)
    #[arg(long, value_name = "TEXT")]
    pub prompt: Option<String>,

    /// Additional flags to pass to the agent (space-separated)
    #[arg(long, value_name = "FLAGS")]
    pub agent_flags: Option<String>,

    /// Path to MCP configuration file (JSON format compatible with Claude Code)
    /// Servers from this file are merged with --mcp-server flags
    #[arg(long = "mcp-config", value_name = "PATH")]
    pub mcp_config: Option<PathBuf>,

    /// Path to task manager socket for direct event forwarding
    ///
    /// When specified, ACP-compliant agents will forward SessionEvents directly
    /// to the task manager socket, enabling structured event streaming without
    /// relying on PTY output parsing. This can also be set via the
    /// AH_TASK_MANAGER_SOCKET environment variable.
    #[arg(
        long = "task-manager-socket",
        value_name = "PATH",
        env = "AH_TASK_MANAGER_SOCKET"
    )]
    pub task_manager_socket: Option<PathBuf>,

    /// Session ID for task manager socket forwarding
    ///
    /// Used when `ah agent start` is launched by `ah agent record` to correlate events.
    /// This session ID will be sent to the task manager socket for event identification.
    /// This can also be set via the AH_SESSION_ID environment variable.
    #[arg(long = "session-id", value_name = "ID", env = "AH_SESSION_ID")]
    pub session_id: Option<String>,

    /// Task execution engine selection
    ///
    /// Controls how agent tasks are executed:
    /// - native: Direct agent execution (default). The agent runs with its native
    ///   behavior, executing commands and editing files directly.
    /// - agent-harbor: Orchestrated execution via Agent Harbor's long-horizon loop
    ///   driver. Uses a Start-Up Agent for planning and coordinates implementation
    ///   and review cycles.
    ///
    /// The agent-harbor executor is designed for complex, multi-step tasks that
    /// benefit from structured planning and iterative refinement.
    #[arg(
        long = "task-executor",
        value_enum,
        default_value = "native",
        value_name = "ENGINE"
    )]
    pub task_executor: TaskExecutorEngine,

    /// Categories Agent Harbor may answer automatically (via the Manager)
    /// instead of asking a human. Comma-separated set of
    /// `questions,permissions,feedback,product-decisions` (or `all` / `none`),
    /// plus `safety-prompts`, which `all` does not cover and so must be named.
    /// Precedence-participating (`Option<Vec<_>>`, no clap default); the default
    /// is engine-derived and applied after config merge — `native` → `none`,
    /// `agent-harbor`/`manager-harness` → `all`.
    #[arg(
        long = "auto-answer",
        value_enum,
        value_delimiter = ',',
        value_name = "SET"
    )]
    pub auto_answer: Option<Vec<ah_domain_types::AutoAnswerCategory>>,

    /// When the Manager evaluates this session's waiting items: `elapsed`,
    /// `cache-deadline` or `earliest`, as for `ah task`. Sent with the
    /// session's Manager block, so it applies only when `--auto-answer` grants
    /// something. Precedence-participating (no clap default):
    /// `--auto-answer-timing` > `AH_AUTO_ANSWER_TIMING` > `[manager]
    /// auto-answer-timing`; `elapsed` when none is set.
    #[arg(long = "auto-answer-timing", value_enum, value_name = "MODE")]
    pub auto_answer_timing: Option<ah_domain_types::AutoAnswerTiming>,

    /// Priority of the session this launch creates: urgent, high, normal or
    /// low. Precedence-participating (no clap default): `--priority` >
    /// `AH_PRIORITY` > `[inbox] default-priority`; `normal` when none is set.
    /// See `specs/Inbox-Prioritization.md`.
    #[arg(long = "priority", value_enum, value_name = "LEVEL")]
    pub priority: Option<ah_domain_types::SessionPriority>,

    /// Node.js interpreter for the TypeScript loop driver
    ///
    /// When using the agent-harbor task executor, a Node.js runtime is required
    /// to execute the TypeScript loop driver. This option controls which
    /// interpreter is used:
    /// - auto: The node on PATH (default). The GUI app's Electron is never
    ///   chosen automatically: its RunAsNode fuse is off.
    /// - electron: Use the Electron binary bundled with the GUI application.
    ///   Sets ELECTRON_RUN_AS_NODE=1 environment variable.
    /// - <path>: Use a specific Node.js executable at the given path.
    ///
    /// This option is only relevant when --task-executor is set to agent-harbor.
    /// When using native execution, this option is ignored.
    #[arg(
        long = "nodejs-interpreter",
        default_value = "auto",
        value_name = "INTERPRETER"
    )]
    pub nodejs_interpreter: String,

    /// Request a desktop session. Use without a value for auto-allocation,
    /// or specify a session name to target.
    #[arg(long, value_name = "NAME", num_args = 0..=1, default_missing_value = "auto")]
    pub with_desktop: Option<String>,

    /// Allow sharing the desktop session with another agent.
    #[arg(long)]
    pub allow_desktop_sharing: bool,

    /// Additionally install a desktop automation skill file alongside the
    /// MCP server (for agents that support skills, e.g., Claude). Provides
    /// best-practice usage guidelines for the desktop tools.
    #[arg(long)]
    pub use_desktop_skill: bool,

    /// Add an Extension (by `name` or `name@version`) to the effective set for this
    /// launch. Repeatable. Resolved AFTER the config layers merge, mirroring
    /// `--auto-answer`: `effective = (layered [extensions] default ∪ --with) \
    /// --without`. See `specs/Extensions.md`.
    #[arg(long = "with", value_name = "EXTRA")]
    pub with_extras: Vec<String>,

    /// Print what this launch would need handed to it, as JSON, and exit. A server
    /// asks before it launches (`ah_proc_contain::launch_secrets`).
    #[arg(long, hide = true)]
    pub print_launch_secret_needs: bool,

    /// Print the `[agent-config]` launch report before the agent starts
    /// (`specs/CLI/agent-config.md`).
    #[arg(long = "show-agent-config")]
    pub show_agent_config: bool,

    /// Remove an Extension (by name, version-agnostic) from the effective set for
    /// this launch. Repeatable. Removals always win. See `--with`.
    #[arg(long = "without", value_name = "EXTRA")]
    pub without_extras: Vec<String>,

    /// **EX14** — attach a session-affecting Extension to a specific ROLE (a
    /// session-loop sub-agent `planning`/`implementation`/`reviewer`/… or a review
    /// role) for this launch. Format `ROLE:EXTRA[:key=value]`; repeatable. The
    /// role's effective set is `UNION(task session-affecting set, role set)`; only
    /// `affects_sessions = true` Extensions are eligible per-role. See
    /// `specs/Extensions.md` §"Per-Role & Sub-Agent Extensions".
    #[arg(long = "role-with", value_name = "ROLE:EXTRA")]
    pub role_with_extras: Vec<String>,

    /// **EX14** — remove a named Extension from a ROLE's set for this launch. Format
    /// `ROLE:EXTRA`; repeatable. Removes from that role's union. See `--role-with`.
    #[arg(long = "role-without", value_name = "ROLE:EXTRA")]
    pub role_without_extras: Vec<String>,

    /// SDS7: grant this session a sensitive data source (repeatable):
    /// `llm-chat-history`, `email:<mailbox>`, `directory:<name>`, … A source
    /// is readable only when the configuration also offers it to agents
    /// (`[data-sources.<source>] agent-access = "granted"`). A granted
    /// directory is exposed read-only inside the local sandbox and every
    /// other configured directory is hidden; it also restricts the session's
    /// LLM account to those the source allows. Added to the grant the daemon
    /// passes in `AH_DATA_SOURCE_GRANT`. See
    /// `specs/Sensitive-Data-Sources.md` § "Directory sources".
    #[arg(long = "data-source", value_name = "SOURCE")]
    pub data_sources: Vec<String>,

    /// SDS7: expose a granted directory source read-write (repeatable; the
    /// source must be `writable = true` and also given to `--data-source`).
    #[arg(long = "data-source-write", value_name = "SOURCE")]
    pub data_sources_write: Vec<String>,

    /// SDS7: what the launch's data-source grant makes of the configured
    /// directory sources, resolved by `run` (not a flag).
    #[arg(skip)]
    pub directory_exposure: crate::agent::data_source_grant::DirectoryExposure,

    /// The ah-lib loader (set by the CLI dispatcher, not a CLI flag).
    #[arg(skip)]
    pub ah_lib: ah_lib_loader::AhLib,

    /// Extra MCP servers injected programmatically (not from CLI flags).
    ///
    /// Used by convenience commands (`ah codex --github`, etc.) to inject
    /// well-known MCP servers without writing a temporary config file.
    #[arg(skip)]
    pub extra_mcp_servers: Vec<ah_domain_types::mcp::McpServerConfig>,

    /// The first-response `ah agent notifications` bootstrap resolved for this
    /// launch (Agent Notification Channel M9; [`monitor_bootstrap_for_launch`]),
    /// handed to the LLM API proxy the session's traffic passes: the
    /// transparent-capture wrapper's `--monitor-bootstrap`, or a managed proxy
    /// session's `monitor_bootstrap`. Resolved by `run` before the environment
    /// scrub, not a flag.
    #[arg(skip)]
    pub monitor_bootstrap: Option<ah_domain_types::monitor_bootstrap::MonitorBootstrapSpec>,

    /// The Manager's proxy-fed baseline feed stage for this launch
    /// (`specs/Manager-Agent.md` FM-AREQ36): the JSON of a `ManagerFeedSpec`.
    /// Only Claude Code takes it, and only behind a capture proxy that runs
    /// the stage: a launch that cannot give it one fails rather than make
    /// model turns on a baseline.
    #[arg(
        long = "manager-feed",
        value_name = "JSON",
        hide = true,
        value_parser = ah_domain_types::manager_feed::ManagerFeedSpec::from_json
    )]
    pub manager_feed: Option<ah_domain_types::manager_feed::ManagerFeedSpec>,

    /// The Manager's prefix-normalization stage for this launch
    /// (`specs/Manager-Agent.md` FM-AREQ37, `specs/Active-Proxy.md`
    /// § "Prefix normalization"): the JSON of a `PrefixNormalizationSpec`,
    /// e.g. `{"rules":["agy_conversation_id","agy_fork_notice"]}`. Only agy
    /// takes it, and only behind a capture proxy that runs the stage: like
    /// `--manager-feed`, a launch that cannot give it one fails.
    #[arg(
        long = "prefix-normalization",
        value_name = "JSON",
        hide = true,
        value_parser = ah_domain_types::prefix_normalization::PrefixNormalizationSpec::from_json
    )]
    pub prefix_normalization:
        Option<ah_domain_types::prefix_normalization::PrefixNormalizationSpec>,

    /// The launch's durable account affinity (`RAR4`), filled by `run` from the
    /// daemon session registry before credentials are resolved (not a CLI
    /// flag).
    #[arg(skip)]
    pub launch_affinity: LaunchAffinityState,

    /// The Active Proxy response note resolved for this launch (Agent
    /// Notification Channel M5, `proxy-inject`; [`proxy_note_for_launch`]),
    /// handed to the LLM API proxy the session's traffic passes: the
    /// transparent-capture wrapper's `--proxy-note`, or a managed proxy
    /// session's `proxy_note`. Resolved by `run` before the environment
    /// scrub, not a flag.
    #[arg(skip)]
    pub proxy_note: Option<ah_domain_types::proxy_note::ProxyNoteSpec>,

    /// The agent's version as Shared Agent Configuration probed it for this
    /// launch (`crate::agent_config_launch`), so request capture reuses it
    /// instead of running the agent's `--version` a second time. Not a flag.
    #[arg(skip)]
    pub agent_config_probed_version: std::sync::OnceLock<Option<String>>,

    /// The report keys of the values for which the proxy turns agy's rule
    /// flag on (SAC-M16), for [`Self::agent_config_delivery_spec`]. Not a flag.
    #[arg(skip)]
    pub agent_config_experiment_flag: std::sync::OnceLock<Vec<String>>,

    /// The recorder that holds this launch's prompt, to type after the
    /// agent's first turn ([`hand_launch_prompt_to_recorder`]): its IPC
    /// socket and the token it handed this launch. Set by `run` when the
    /// recorder took the prompt, and read when the agent is started
    /// ([`Self::prepare_agent_command_with_optional_request_capture`]) to
    /// tell the recorder the prompt's hold starts. Not a flag.
    #[arg(skip)]
    pub launch_prompt_recorder: Option<(PathBuf, String)>,

    /// The session prompt's notification section (ANC-AREQ4;
    /// [`super::notification_prompt`]) when it could not be delivered at
    /// launch because the launch had no initial turn: it rides the first
    /// follow-up with the rest of the system text
    /// ([`Self::role_preamble_for_first_follow_up`]). Set by `run`, not a flag.
    #[arg(skip)]
    pub notification_section_follow_up: Option<String>,

    /// The session row this launch registered for itself and must settle when
    /// its agent exits: under a bare recorder that reports to the local daemon,
    /// an unrecorded launch registers the row with its level
    /// (`crate::session_priority::settle_unrecorded_launch_priority`). Set by
    /// the dispatcher, not a CLI flag.
    ///
    /// While it is set the agent is spawned and waited for instead of
    /// `exec`ed, and the row is settled before this process exits: a process
    /// the agent replaced, or one that `process::exit`s, never returns to the
    /// caller that would otherwise settle it, and the row stayed `running`
    /// (read back as `stopped` by the next daemon's startup sweep).
    #[arg(skip)]
    pub adopted_session_row: Option<crate::session_priority::AdoptedRowLocation>,

    /// The stop-signal handling a launch about to register its own session
    /// row installed before the registration (`crate::agent::launch_wait::
    /// AdoptedStopSignals`) — set whether or not the registration then
    /// succeeded, by the dispatcher, not a CLI flag
    /// (`crate::session_priority::LaunchAdoption::hand_to`).
    ///
    /// Until it is taken over, the handling acts on a stop signal by itself
    /// and ends this process by it. A launch that re-runs itself — into a
    /// delegated scope (`--sandbox`) or inside a branch view — takes it over
    /// first ([`Self::take_launch_stop_signals`]), row or no row, so that its
    /// own handling stops the scope or tears down the view instead.
    #[arg(skip)]
    pub(crate) launch_stop_signals: Option<crate::agent::launch_wait::AdoptedStopSignals>,

    /// The remote LLM proxy this launch routes its agent through
    /// (`specs/Remote-LLM-Proxy.md`, milestone M5), decided by `run` through
    /// [`crate::agent::remote_llm_proxy::resolve_for_launch`]. Not a flag.
    #[arg(skip)]
    pub remote_llm_proxy: Option<crate::agent::remote_llm_proxy::RemoteLlmProxyLaunch>,

    /// The launch's `--description` (`specs/CLI/session.md`, "Which
    /// description"), from the launcher that built these arguments
    /// (`ah code`, `ah acp client`, an unrecorded `ah <agent>`), for the
    /// session row this launch registers itself
    /// ([`Self::settle_local_session_priority`]). Not an `ah agent start` flag.
    #[arg(skip)]
    pub description: Option<String>,

    /// The arguments a direct launcher received after `--`
    /// (`ah <agent> … -- AGENT_ARGS…`), forwarded to the agent CLI verbatim
    /// and in order (`specs/CLI/direct-launchers.md`).
    ///
    /// Set programmatically by the launchers, not a CLI flag: `ah agent start`
    /// keeps its own `--agent-flags`, whose `KEY=VALUE` tokens become agent
    /// environment variables. A list rather than a joined string so that no
    /// argument is ever re-split on whitespace or read as `KEY=VALUE`.
    #[arg(skip)]
    pub passthrough_args: Vec<String>,

    /// Disable AHR session recording (recording is ON by default for launcher commands).
    ///
    /// When set, the agent runs directly without being wrapped in an `ah agent record`
    /// session. This flag is also used internally to prevent infinite recursion when the
    /// launcher command re-invokes itself as a child of the recorder.
    #[arg(long)]
    pub no_record: bool,

    /// Disable Agent Harbor monitoring features while preserving basic launch/recording.
    ///
    /// This is a degraded capability mode: traffic capture, request-derived
    /// token usage, command-trace snapshots, and request-derived snapshot
    /// indicators are unavailable unless another explicit source provides them.
    #[arg(long = "no-monitoring")]
    pub no_monitoring: bool,

    /// Disable the session viewer overlay (viewer is ON by default).
    ///
    /// When recording is active, this flag puts the recorder in headless mode so
    /// the agent's native TUI renders directly without the session viewer overlay.
    #[arg(long)]
    pub no_viewer: bool,

    /// Comma-separated allowlist of privileged commands that may run with `sudo`
    /// without prompting (still audited). Supplying this ARMS the sudo broker.
    ///
    /// Patterns are shell-style globs over the canonical command string, e.g.
    /// `--allowed-sudo-commands 'apt-get *, npm i -g *'`. See
    /// `specs/Sandboxing/Sudo-Broker.md`.
    ///
    /// CLI: `--allowed-sudo-commands` · Config: `sudo.allowed-commands` ·
    /// Env: `AH_SUDO_ALLOWED_COMMANDS`
    #[arg(long = "allowed-sudo-commands", value_name = "PATTERNS")]
    pub allowed_sudo_commands: Option<String>,

    /// Permit the agent to request additional privileged commands at runtime via
    /// `ah agent request-sudo` (each request blocks until a human approves).
    /// Supplying this ARMS the sudo broker.
    ///
    /// CLI: `--allow-dynamic-sudo` · Config: `sudo.allow-dynamic` ·
    /// Env: `AH_SUDO_ALLOW_DYNAMIC`
    #[arg(long = "allow-dynamic-sudo")]
    pub allow_dynamic_sudo: bool,

    /// Default elevation identity for approved sudo commands (default `root`).
    ///
    /// CLI: `--sudo-run-as` · Config: `sudo.run-as` · Env: `AH_SUDO_RUN_AS`
    #[arg(long = "sudo-run-as", value_name = "USER")]
    pub sudo_run_as: Option<String>,

    /// Force the per-session `sudo -v` backend even if a privileged daemon
    /// exists (sets `sudo.use-daemon = false`).
    ///
    /// CLI: `--no-sudo-daemon` · Config: `sudo.use-daemon` ·
    /// Env: `AH_SUDO_USE_DAEMON`
    #[arg(long = "no-sudo-daemon")]
    pub no_sudo_daemon: bool,

    /// Permit the agent to request runtime access to a network domain via
    /// `ah agent request-domain` (each request blocks until a human approves).
    /// Supplying this ARMS the egress broker. Security-critical: participates in
    /// the monotonic policy floor. See `specs/Sandboxing/Egress-Broker.md`.
    ///
    /// CLI: `--allow-dynamic-domains` · Config: `network.allow-dynamic-domains` ·
    /// Env: `AH_NET_ALLOW_DYNAMIC_DOMAINS`
    #[arg(long = "allow-dynamic-domains")]
    pub allow_dynamic_domains: bool,
}

/// AH-internal control-plane env vars that must not leak to agent-spawned
/// child processes.
///
/// The recorder/REST server needs these values while launching `ah agent
/// start`, but the final third-party agent process should not inherit them.
/// Leaving them in the environment causes interference when agents run test
/// suites or other tools that spawn `ah` binaries: those children read the env
/// fallbacks and attach to the real dashboard daemon, task-manager socket, REST
/// port, or tmux socket instead of creating isolated test infrastructure.
///
/// See: DS-159 — agent crash caused by env var leakage to `just test-rust`.
/// See: DS-162 — agent SIGHUP caused by AH_TMUX_SOCKET leaking to test children.
/// See: DS-167 — nested daemon tests hijacked a dogfood campaign REST server.
pub(crate) const INTERNAL_ENV_VARS: &[&str] = &[
    "AH_DAEMON_CONTROL_SOCK",
    "AH_DAEMON_DB_PATH",
    "AH_DAEMON_PID_FILE",
    "AH_HOME",
    PRESERVE_NATIVE_SESSION_FILES_ENV,
    "AH_REST_HOST",
    "AH_REST_PORT",
    "AH_SERVER_PORT",
    "AH_SOCKET_DIR",
    "AH_SESSION_ID",
    "AH_LAUNCH_REPORTING_CONTEXT",
    "AH_SESSION_ARTIFACTS_DIR",
    "AH_SESSION_REPORT_FILE",
    // A supervisor notification endpoint belongs to the launch that bound it
    // and to the sub-session it was scoped to. An inherited one belongs to
    // somebody else, and `ah agent issue` prefers an endpoint over the
    // database route without falling back — so a stale name does not merely go
    // unused, it makes a nested launch's confirmation be *refused* by an
    // endpoint scoped to its parent. The Linux sandbox arm re-adds the
    // endpoint it bound after the allowlist, exactly as it re-adds
    // `AH_SESSION_ID`; every other arm `exec`s or spawns the agent with this
    // process's own environment, which is why the name has to be scrubbed
    // here rather than only there.
    crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET,
    "AH_TASK_MANAGER_PIPE",
    "AH_TASK_MANAGER_SOCKET",
    // Says the launch that re-exec'd this process registered its session row
    // (so its priority is stored); true of this hop only, never of a launch
    // the agent makes of its own.
    crate::session_priority::LAUNCH_SESSION_REGISTERED_ENV,
    // The session a detached launcher pinned this child to. Like the variable
    // above, it says this process's launcher registered the session, which
    // lets a connector launch have the daemon match it to a catalog
    // workspace (`crate::session_priority::registered_by_launcher`); a launch
    // the agent makes of its own must not inherit that claim. Read before the
    // scrub (`crate::detach::LaunchSettlement::for_this_process`).
    crate::detach::DETACHED_SESSION_ID_ENV,
    // The record of the tree-wide stops of the command supervisor that
    // started this launch, named to it on macOS so that a stop the supervisor
    // sent the whole tree is not forwarded to the agent a second time
    // (`ah_proc_contain::tree_stops`). Read once, at this scrub, and kept for
    // the launch's own stop-signal handling and its capture wrapper
    // (`launch_tree_stop_record`); true of this hop only — an agent's own
    // launches run under no such supervisor. Spelled out because the
    // constant's module is Unix-only; a test pins the two.
    "AH_TREE_STOP_RECORD",
    // Consumed by the re-run they were meant for; never the agent's.
    RERUN_PREPARED_WORKSPACE_ENV,
    // The token the recorder of this launch handed it for the launch prompt
    // (`specs/Configuration.md` § "The launch prompt of an `assembly`
    // launch"): the agent, and a launch it makes of its own, must never have
    // the recorder type into the agent.
    ah_recorder::ipc::LAUNCH_PROMPT_TOKEN_ENV,
    // SDS7: the daemon's data-source grant for this launch, read before the
    // scrub. A nested launch takes its own grant from the daemon or its own
    // flags, never the enclosing session's.
    crate::agent::data_source_grant::DATA_SOURCE_GRANT_ENV,
    ah_agents::launcher_lifecycle::DIE_WITH_LAUNCHER_ENV,
    // AH_TMUX_SOCKET is set by the dashboard launcher to direct tmux operations to
    // the correct named socket. If leaked to agent children (e.g. `just test-rust`),
    // test code calling `best_effort_kill_all_ah_tmux_sessions()` or
    // `take_exit_request()` would kill live agent panes on the production socket.
    "AH_TMUX_SOCKET",
    // A notification hook's session binding, carried in an agent process's
    // environment (Gemini CLI): an inherited one names the ENCLOSING
    // session, and the hook honours it before `AH_SESSION_ID`, so a nested
    // agent would drain its parent's queue. The adapter sets this launch's
    // own binding on the agent command.
    ah_agents::notification_capability::BOUND_SESSION_ENV,
    ah_agents::notification_capability::BOUND_DATABASE_ENV,
    ah_agents::notification_capability::BOUND_TENANT_ENV,
    // An inherited drain endpoint is scoped to the enclosing session; the
    // hook honours it only with the bound session above, which is scrubbed
    // too, but a stale name must not reach a nested agent at all.
    ah_agents::notification_capability::BOUND_ENDPOINT_ENV,
    // The drain endpoint an enclosing `ah sandbox` hands this launch. It is
    // read (and reused for a matching session) before the scrub; the agent
    // reaches it only through its hook binding.
    crate::notification_drain::ENV_NOTIFICATION_DRAIN_SOCKET,
    crate::notification_drain::ENV_NOTIFICATION_PROXY_DRAIN_SOCKET,
    // The task configuration inputs the daemon resolved this launch from
    // (CKS-M2): read once before the scrub and kept for the launch's own
    // resolutions (`config::launch_task_configuration`). A nested launch
    // resolves its own task's configuration, never the enclosing one's.
    ah_rest_server::task_config::TASK_CONFIG_ENV,
    // The monitor's: read before the scrub too; the launch sets its own on the
    // agent (`AgentLaunchConfig::env`), together with the session it is scoped
    // to, so an inherited one never reaches a nested agent's monitor.
    crate::notification_drain::ENV_NOTIFICATION_MONITOR_SOCKET,
    // TUI injection's (M6): the recorder that hosts the injector reads it
    // from its own environment; the agent never uses it.
    crate::notification_drain::ENV_NOTIFICATION_TUI_DRAIN_SOCKET,
    crate::notification_drain::ENV_NOTIFICATION_DRAIN_SESSION_ID,
    // A session declaration for `ah sandbox`: inherited by the agent, it would
    // make every `ah sandbox` the agent runs host a drain endpoint for that
    // session without the agent having declared one.
    crate::notification_drain::ENV_SANDBOX_SESSION_ID,
];

/// Scrub AH-internal env vars so they don't leak to agent-spawned child processes.
///
/// Called in [`AgentStartArgs::run`] after Agent Harbor has resolved launch-time
/// paths from the environment, but before the third-party agent process is
/// spawned or exec'd.
#[allow(unused_unsafe)] // remove_var is unsafe in Rust 2024
fn scrub_internal_env_vars() {
    // Read before it goes: the launch still needs it after the scrub.
    #[cfg(unix)]
    let _ = launch_tree_stop_record();
    let _ = crate::config::launch_task_configuration();
    crate::agent_launchers::withhold_shield_values_from_the_environment();
    crate::telemetry::withhold_vendor_credentials_from_the_environment();
    for var in INTERNAL_ENV_VARS {
        std::env::remove_var(var);
    }
}

/// Run `resolve` against this process's environment as it is, then
/// [`scrub_internal_env_vars`], and answer what `resolve` produced.
///
/// Whatever is derived from a scrubbed variable (`AH_HOME`,
/// `AH_DAEMON_DB_PATH`) has to be resolved inside `resolve`: afterwards the
/// variables are gone and the resolution would silently fall back to the
/// defaults. Taking the resolution as an argument makes that ordering part of
/// the call rather than of the order of two statements a later edit could
/// separate or swap. The macOS sandbox arm's
/// hidden Agent Harbor state is the case this exists for: resolved after the
/// scrub, an isolated `AH_HOME`'s databases and keys would not be hidden.
fn scrub_internal_env_vars_after<T>(resolve: impl FnOnce() -> T) -> T {
    let resolved = resolve();
    scrub_internal_env_vars();
    resolved
}

/// The record of the tree-wide stops of the command supervisor this launch
/// runs under, as it named it in `AH_TREE_STOP_RECORD` (macOS;
/// `ah_proc_contain::tree_stops::tree_stop_record`), read once:
/// [`scrub_internal_env_vars`] takes the variable out of this process's
/// environment, and the launch still needs it afterwards, to tell the
/// supervisor's tree-wide stop from one addressed to it alone.
#[cfg(unix)]
pub(crate) fn launch_tree_stop_record() -> Option<&'static std::path::Path> {
    static RECORD: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    RECORD.get_or_init(ah_proc_contain::tree_stops::tree_stop_record).as_deref()
}

/// Name `record`, the record of the tree-wide stops of the command supervisor
/// this launch runs under, to the request-capture wrapper `command` starts
/// (`llm-api-proxy raw-tls-mitm-launch`), which forwards stops to the agent as
/// this launch forwards them to it, and must tell the supervisor's tree-wide
/// stop apart as well (specs/LLM-Request-Capture.md, "When capture runs").
/// The wrapper reads the name and does not pass it to the agent. A command
/// that is the agent itself is not given it: the agent's own launches run
/// under no such supervisor ([`INTERNAL_ENV_VARS`]).
#[cfg(unix)]
pub(crate) fn name_tree_stop_record_to_capture_wrapper(
    command: &mut std::process::Command,
    record: Option<&std::path::Path>,
) {
    let Some(record) = record else {
        return;
    };
    // The subcommand `agent_launchers` builds the wrapper with.
    if command.get_args().any(|arg| arg == "raw-tls-mitm-launch") {
        command.env(ah_proc_contain::tree_stops::TREE_STOP_RECORD_ENV, record);
    }
}

/// Parent variables that are runtime inputs rather than build-shell state or
/// ambient credentials.
///
/// A Nix development shell can exceed 250 KiB because variables such as
/// `DIRENV_DIFF`, `NIX_CFLAGS_COMPILE`, and `buildInputs` encode the complete
/// dependency graph. Passing that environment to an agent both exposes
/// unrelated supervisor state and can exceed third-party command transports'
/// single-write limits. `PATH` remains intentionally inherited: it points at
/// pinned project tools, whose launchers can enter the complete development
/// environment before evaluating build commands. Agent Harbor's own
/// `dev-bin/just` launcher follows that contract.
#[cfg(target_os = "linux")]
const SANDBOX_RUNTIME_PARENT_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LANGUAGE",
    "TZ",
    "TERM",
    "COLORTERM",
    "TERMINFO",
    "TERMINFO_DIRS",
    "NO_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "FORCE_COLOR",
    "RUST_LOG",
    "RUST_BACKTRACE",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_DATA_DIRS",
    "XDG_CONFIG_DIRS",
    "XDG_RUNTIME_DIR",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "NIX_PROFILES",
    // NixOS shells source the system environment again when this marker is
    // absent, replacing the deliberately inherited dev-shell PATH. Preserve
    // the marker, but not the bulk Nix build metadata surrounding it. See:
    // https://github.com/NixOS/nixpkgs/blob/master/nixos/modules/programs/zsh/zsh.nix
    "__NIXOS_SET_ENVIRONMENT_DONE",
    "NIX_SSL_CERT_FILE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SYSTEM_CERTIFICATE_PATH",
    "LOCALE_ARCHIVE",
    "LOCALE_ARCHIVE_2_27",
    "LD_LIBRARY_PATH",
    "LIBEXEC_PATH",
    "FONTCONFIG_FILE",
    "FONTCONFIG_PATH",
    "GIO_EXTRA_MODULES",
    "GI_TYPELIB_PATH",
    "GTK_PATH",
    "GSETTINGS_SCHEMAS_PATH",
    "GDK_PIXBUF_MODULE_FILE",
    "QT_PLUGIN_PATH",
    "QML2_IMPORT_PATH",
    "XCURSOR_PATH",
    "AH_SESSION_ARTIFACTS_DIR",
    "AH_SESSION_REPORT_FILE",
    "AH_MONITORING",
    "AH_MONITORING_CAPABILITIES",
    "AH_NOTIFICATION_SOCKET",
    // The recorder's declaration that it reads the capture's usage-timing
    // frames (`ah_core::expected_events_client::NOTIFICATION_USAGE_TIMING_ENV`):
    // the capture inside the sandbox sends them only where it is declared.
    "AH_NOTIFICATION_USAGE_TIMING",
    // The same for the capture's overload notices (HD-AREQ6,
    // `ah_core::expected_events_client::NOTIFICATION_OVERLOAD_HOLD_ENV`).
    "AH_NOTIFICATION_OVERLOAD_HOLD",
    // Its cap on one turn's total overload hold, read by the capture
    // (HD-AREQ7, `ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV`).
    "AH_OVERLOAD_MAX_TURN_HOLD_MS",
    // The same declaration for the capture's absorbed-hold reason frames
    // (`ah_core::expected_events_client::NOTIFICATION_HOLD_REASON_ENV`).
    "AH_NOTIFICATION_HOLD_REASON",
    // The same declaration for the capture's login refusals (NI-AREQ3,
    // `ah_core::expected_events_client::NOTIFICATION_LOGIN_REJECTED_ENV`).
    "AH_NOTIFICATION_LOGIN_REJECTED",
    // The organization the session was bootstrapped for. Not a control-plane
    // secret — it names the session's own tenant — and the in-session readers
    // of the notification queue (`ah agent notifications`, the notification hook)
    // and its producers resolve the session within it, so dropping it would
    // make a non-default-tenant session invisible to its own agent.
    "AH_TENANT_ID",
    "AH_STATIC_INTERCEPT",
    "AH_STATIC_SYSCALL_INTERCEPTION_METHOD",
];

// ---------------------------------------------------------------------------
// The launcher-side safety preflight (milestone S4 of
// specs/Agent-Safety-Prompts.md, deliverables (a) and (b))
// ---------------------------------------------------------------------------

/// Decide what sandbox verdict to record, given both measurements.
///
/// This is the one rule the S3 review demanded land together with the probe,
/// and it is a pure function so it can be driven in both directions without
/// building a sandbox: **a positive sandbox record must never coexist with a
/// veto that is inert inside the sandbox.**
///
/// The recorder measures the veto from its own process, outside the sandbox.
/// That proves the veto is live on the agent's *environment* — the shim is
/// loaded, the socket answers, the policy refuses — and not that it is live in
/// the agent's mount namespace, where the socket is reached across a
/// read-only bind. If those two came apart, a session could be recorded as
/// sandboxed while every destructive command the gate accepted ran with the
/// sandbox as its only check. So when the in-sandbox measurement says the
/// veto is not live, the probe's verdict is overridden to NEGATIVE with that
/// reason, and the gate parks — which is the correct answer for a session
/// whose veto does not reach inside it.
///
/// The override goes through `judge`'s own `launch_error` channel rather than
/// through a second code path, so a negative recorded this way is
/// indistinguishable, to every reader, from a probe that failed outright.
#[cfg(target_os = "linux")]
pub(crate) fn sandbox_verdict_to_record(
    probe: &ah_recorder::filesystem_sandbox::FilesystemSandboxProbe,
    report: &str,
    timed_out: bool,
    launch_error: Option<&str>,
    veto: &ah_recorder::enforcement_self_test::SelfTestOutcome,
) -> ah_recorder::filesystem_sandbox::SandboxProbeOutcome {
    if veto.veto_live {
        return probe.judge(report, timed_out, launch_error);
    }
    let reason = format!(
        "the exec-time veto is NOT live inside this sandbox ({}), so a positive sandbox \
         measurement must not be recorded: a safety prompt the gate accepted on it would run \
         with the sandbox as its only check",
        veto.reason
    );
    probe.judge(report, timed_out, Some(&reason))
}

/// Run the safety preflight **inside** `sandbox`, before the agent's own
/// process configuration is installed, and record both verdicts on the
/// session (milestone S4 of `specs/Agent-Safety-Prompts.md`, deliverables (a)
/// and (b)).
///
/// Two measurements, one sandbox exec, because they have to be about the same
/// sandbox:
///
/// 1. `ah_recorder::filesystem_sandbox`'s probe — the gate's third condition.
///    It is run by whoever BUILDS the sandbox, which is this function and
///    nobody else: `ah agent record` owns the PTY and the sockets the
///    sandboxed agent connects back to, so it runs outside and cannot launch
///    a command inside.
/// 2. `ah_recorder::enforcement_self_test`'s canary, in the agent's own mount
///    namespace. The recorder runs the same canary from its own process,
///    which proves the veto is live on the agent's *environment*; this proves
///    it is live where the agent will actually run, across the read-only bind
///    the socket is reached over.
///
/// [`sandbox_verdict_to_record`] is what ties them together: a positive
/// sandbox record is never written for a session whose veto is inert inside
/// the sandbox.
///
/// Returns the sandbox, so the caller carries on with the agent's own launch.
/// Nothing here is fatal: a preflight that could not run leaves no record,
/// and a session with no record is not sandboxed as far as the gate is
/// concerned — which is the same answer it gives today.
#[cfg(target_os = "linux")]
async fn record_safety_preflight(
    mut sandbox: sandbox_core::Sandbox,
    agent_process: &sandbox_core::ProcessConfig,
    state_dir: &Path,
    scratch: &Path,
    host_home: &Path,
    shell: &Path,
) -> sandbox_core::Sandbox {
    use ah_recorder::enforcement_self_test::EnforcementSelfTest;
    use ah_recorder::filesystem_sandbox::FilesystemSandboxProbe;

    if let Err(e) = fs::create_dir_all(scratch) {
        tracing::warn!(
            scratch = %scratch.display(),
            error = %e,
            "safety preflight: cannot create its scratch directory; no sandbox record will be \
             written and every destructive-command prompt will park"
        );
        return sandbox;
    }
    let probe = match FilesystemSandboxProbe::prepare(scratch, host_home, shell) {
        Ok(probe) => probe,
        Err(e) => {
            tracing::warn!(error = %e, "safety preflight: cannot prepare the sandbox probe");
            return sandbox;
        }
    };
    let canary = match EnforcementSelfTest::prepare(scratch, shell) {
        Ok(canary) => canary,
        Err(e) => {
            tracing::warn!(error = %e, "safety preflight: cannot prepare the veto canary");
            probe.clean_up();
            return sandbox;
        }
    };
    let canary_stderr = scratch.join("veto-canary.stderr");
    let canary_status = scratch.join("veto-canary.status");
    let _ = fs::remove_file(&canary_stderr);
    let _ = fs::remove_file(&canary_status);
    let (probe_script, canary_script) = match (probe.script(), canary.script()) {
        (Ok(probe_script), Ok(canary_script)) => (probe_script, canary_script),
        (probe_script, canary_script) => {
            tracing::warn!(
                probe = ?probe_script.err(),
                canary = ?canary_script.err(),
                "safety preflight: its own paths cannot be spelled in a shell script"
            );
            probe.clean_up();
            return sandbox;
        }
    };
    // The canary's stderr is captured to a file because this process execs the
    // preflight as the sandbox's PID 1 with the launcher's own stdio: the
    // refusal line has to be read back, not printed on the agent's terminal.
    let script = format!(
        "{probe_script}\n{{ {canary_script}; }} 2> '{stderr}'\nprintf '%s\\n' \"$?\" > \
         '{status}'\n",
        stderr = canary_stderr.display(),
        status = canary_status.display(),
    );

    let mut preflight_process = agent_process.clone();
    preflight_process.command = vec![
        shell.to_string_lossy().into_owned(),
        "-c".to_string(),
        script,
    ];
    sandbox = sandbox
        .with_process_config(preflight_process)
        .with_process_environment_policy(sandbox_core::ProcessEnvironmentPolicy::Clear);
    let launch_error = match sandbox.exec_process_status().await {
        Ok(status) => {
            tracing::debug!(?status, "safety preflight: the in-sandbox run finished");
            None
        }
        Err(e) => Some(e.to_string()),
    };

    let report = fs::read_to_string(probe.report_path()).unwrap_or_default();
    let stderr = fs::read_to_string(&canary_stderr).unwrap_or_default();
    let exit_code = fs::read_to_string(&canary_status)
        .ok()
        .and_then(|text| text.trim().parse::<i32>().ok());
    // `judge` is given `timed_out = false`: the sandbox exec has no bound of
    // its own here, and a launch that failed is reported through
    // `launch_error` instead, which `judge` already treats as "not
    // sandboxed".
    let veto = canary.judge(&stderr, exit_code, false);
    let outcome = sandbox_verdict_to_record(&probe, &report, false, launch_error.as_deref(), &veto);
    tracing::info!(
        sandbox = %outcome.summary(),
        veto = %veto.summary(),
        state_dir = %state_dir.display(),
        "safety preflight: measured this sandbox from inside it"
    );
    if let Err(e) = FilesystemSandboxProbe::record_on_session(state_dir, &outcome) {
        tracing::warn!(error = %e, "safety preflight: cannot record the sandbox verdict");
    }
    if let Err(e) = EnforcementSelfTest::record_on_session(state_dir, &veto) {
        tracing::warn!(error = %e, "safety preflight: cannot record the in-sandbox veto verdict");
    }
    probe.clean_up();
    let _ = fs::remove_file(&canary_stderr);
    let _ = fs::remove_file(&canary_status);
    sandbox
}

/// The safety path's own variables that a sandboxed agent must be given, and
/// the complete set of them (milestone S4 of
/// `specs/Agent-Safety-Prompts.md`).
///
/// Two are what the command-trace shim inside the sandbox arms itself from;
/// two are the headless surface's, and they cost nothing inside because the
/// relay they point at holds no authority. Every other `AH_SAFETY_` variable
/// in this repository belongs to the daemon's safety-action controller, not to
/// this path, and one of those is a fleet secret — see
/// [`sandbox_parent_env_is_allowed`] for why that makes this a list.
#[cfg(target_os = "linux")]
const SANDBOX_SAFETY_PATH_ENV_VARS: &[&str] = &[
    ah_command_trace_proto::exec_veto::EXEC_VETO_ENV,
    ah_command_trace_proto::exec_veto::EXEC_VETO_TIMEOUT_ENV,
    ah_agents::safety_permission_prompt::PERMISSION_PROMPT_SOCKET_ENV,
    ah_agents::safety_permission_prompt::PERMISSION_PROMPT_RELAY_BIN_ENV,
];

#[cfg(target_os = "linux")]
fn sandbox_parent_env_is_allowed(key: &str) -> bool {
    SANDBOX_RUNTIME_PARENT_ENV_VARS.contains(&key)
        // The developer's tool-cache locations (`CARGO_HOME`, `RUSTUP_HOME`,
        // `GOPATH`, `XDG_CACHE_HOME`): see
        // specs/Credentials-Management.md § "Developer Caches In An AH-Managed Home".
        || crate::agent::managed_home_env::is_tool_cache_env_var(key)
        // `CARGO_TARGET_DIR` is the build-output location, not a tool-cache
        // directory (it is not in `DEFAULT_TOOL_CACHE_DIRS`), so it is listed
        // separately. A path-preserving branch build MUST inherit the dev
        // shell's value so it reuses the CoW-inherited warm target instead of a
        // cold per-directory default; the directory itself already crosses,
        // since the dev shell keys it under
        // `${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<id>`, inside the
        // cache root `XDG_CACHE_HOME` already admits. See
        // specs/FS-Snapshots/FS-Snapshots-Overview.md § "Build-Cache Warmth in
        // Isolated Branches" (FSS-AREQ-WARM5).
        || key == "CARGO_TARGET_DIR"
        || key.starts_with("LC_")
        || key.starts_with("AH_CMDTRACE_")
        // The exec-time veto's own switches (`AH_SAFETY_EXEC_VETO` and its
        // timeout), so the command-trace shim inside the sandbox asks at all.
        //
        // Milestone S4 of specs/Agent-Safety-Prompts.md added this, and it had
        // to be measured before it could be added rather than guessed at. The
        // shim arms itself from `AH_SAFETY_EXEC_VETO` alone and fails CLOSED
        // when it cannot get a verdict, so letting the variable cross while
        // the socket was unreachable from inside would have refused every
        // destructive-class command in every opt-in session — safe, and
        // useless. The socket is reachable: its directory already crosses as
        // one of the sandbox's IPC endpoint directories, and `connect(2)` to a
        // socket inode is not turned into `EROFS` by a read-only mount, which
        // `the_vetos_socket_is_reachable_from_inside_a_read_only_mount`
        // (crates/ah-command-trace-shim/tests/exec_check.rs) measures with the
        // real shim, the real server and a control write that IS refused.
        //
        // `AH_SESSION_STATE_DIR` is deliberately NOT here and must not be
        // added: the gate's § "Who may write the evidence" rests on the
        // sandboxed agent never learning that path.
        //
        // This is a LIST and not an `AH_SAFETY_` prefix rule, which is what it
        // first was. The prefix is not this initiative's alone: the daemon's
        // safety-action controller reads `AH_SAFETY_ACTION_STORE_DIR` and
        // `AH_SAFETY_DESCRIPTOR_KEY` from its own environment
        // (`crate::daemon::runtime`), and the second is a fleet secret — the
        // descriptor sealing root. A prefix rule would hand it to any agent
        // launched from a process that has it, and an agent can read its own
        // environment. So the safety path names the four variables it needs.
        || SANDBOX_SAFETY_PATH_ENV_VARS.contains(&key)
        || key.starts_with("AH_H5_FS_INTERPOSE_")
        || key.starts_with("AGENTHARBORFS_INTERPOSE_")
}

/// Build the complete environment for an untrusted local-sandbox agent.
///
/// Command-specific entries are deliberate settings produced by the selected
/// agent adapter, so they override the runtime allowlist and may introduce new
/// keys. A command-level removal wins over both sources. No telemetry vendor
/// credential gets in by either route: every variable the parent's
/// `[telemetry.otel]` table names and the presets' defaults
/// (`ah_otel::vendor::credential_env_names_in`) are removed last, as the other
/// launch arms withhold them (specs/OpenTelemetry-Observability-Export.md
/// § "Exporter Lifecycle").
#[cfg(target_os = "linux")]
fn build_sandbox_process_environment<I, J>(parent: I, command_entries: J) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (String, String)>,
    J: IntoIterator<Item = (String, Option<String>)>,
{
    let mut environment = BTreeMap::new();
    let parent: Vec<(String, String)> = parent.into_iter().collect();
    let telemetry_credentials = ah_otel::vendor::credential_env_names_in(&|name| {
        parent.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
    });

    for (key, value) in parent {
        if sandbox_parent_env_is_allowed(&key) {
            environment.insert(key, value);
        }
    }

    environment
        .entry("PATH".to_string())
        .or_insert_with(|| "/run/current-system/sw/bin:/usr/bin:/bin".to_string());
    // The sandbox mounts a fresh /tmp. A host dev-shell TMPDIR generally points
    // at a directory that does not exist in the private mount tree.
    environment.insert("TMPDIR".to_string(), "/tmp".to_string());
    environment.insert("TMP".to_string(), "/tmp".to_string());
    environment.insert("TEMP".to_string(), "/tmp".to_string());

    for (key, value) in command_entries {
        match value {
            Some(value) => {
                environment.insert(key, value);
            }
            None => {
                environment.remove(&key);
            }
        }
    }
    for name in &telemetry_credentials {
        environment.remove(name);
    }

    environment.into_iter().collect()
}

/// Return the output directory selected by the prepared transparent-capture
/// wrapper and materialize it before a sandbox profile is constructed.
// The two LIB call sites are `#[cfg(target_os = "macos")]` and
// `#[cfg(target_os = "linux")]`, so on Windows nothing in the lib reaches
// this — but `prepared_capture_output_dir_is_materialized_for_sandbox_mounts`
// is a plain `#[test]` that runs on EVERY platform and does call it.
// Silence the lib-build lint instead of `#[cfg]`-gating: gating would delete
// the function from the Windows test build and break that test.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
fn prepared_request_capture_output_dir(
    command: &tokio::process::Command,
    capture_wrapped: bool,
) -> anyhow::Result<Option<PathBuf>> {
    if !capture_wrapped {
        return Ok(None);
    }

    let args: Vec<&OsStr> = command.as_std().get_args().collect();
    let out_dir = args
        .windows(2)
        .find(|pair| pair[0] == OsStr::new("--out-dir"))
        .map(|pair| PathBuf::from(pair[1]))
        .filter(|path| !path.as_os_str().is_empty())
        .context("transparent request-capture wrapper has no non-empty --out-dir")?;
    fs::create_dir_all(&out_dir).with_context(|| {
        format!(
            "create request-capture output directory {}",
            out_dir.display()
        )
    })?;
    Ok(Some(out_dir))
}

/// The parsed `--allowed-tools` list. A newtype because clap reads an
/// `Option<Vec<T>>` field as a repeatable option of `T`; this is ONE value, a
/// JSON array.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedToolsArg(pub Vec<String>);

/// Parse `--allowed-tools`: a JSON array of non-empty strings.
///
/// A malformed list is a usage error, never "no list": treating it as absent
/// would launch the agent with every tool of its CLI.
pub fn parse_allowed_tools(s: &str) -> Result<AllowedToolsArg, String> {
    let tools: Vec<String> = serde_json::from_str(s)
        .map_err(|error| format!("--allowed-tools must be a JSON array of tool names: {error}"))?;
    if let Some(blank) = tools.iter().find(|tool| tool.trim().is_empty()) {
        return Err(format!(
            "--allowed-tools entries must be non-empty tool names (got {blank:?})"
        ));
    }
    Ok(AllowedToolsArg(tools))
}

/// Parse boolean values from command line (true/false, yes/no, 1/0, y/n)
pub fn parse_bool(s: &str) -> Result<bool, String> {
    match s.to_lowercase().as_str() {
        "true" | "yes" | "1" | "y" => Ok(true),
        "false" | "no" | "0" | "n" => Ok(false),
        _ => Err(format!(
            "Invalid boolean value: {}. Use true/false, yes/no, 1/0, or y/n",
            s
        )),
    }
}

/// The headline a failed Linux sandbox launch is reported under.
///
/// It is built from the [`SandboxEgressPlan`] the sandbox was actually
/// configured with, not from the `--allow-network` flag. The two differ for
/// the ordinary launch: with the flag off, the planner still gives the
/// namespace an uplink restricted to the agent's own LLM endpoint (EG3), so a
/// headline keyed on the flag said "network egress is disabled" for a sandbox
/// that had egress — and said it for *every* failure, including a missing
/// `slirp4netns` and a missing agent binary, sending the reader to a
/// `--allow-network true` that fixes neither
/// (issue `2026-10-07-sandbox-failures-are-all-blamed-on-disabled-network-egress`, closed in `2ef5b1a7f4`).
///
/// So the headline names the failure only, and the egress note is added when
/// the sandbox really had no egress — worded as a fact about the sandbox the
/// reader may need, not as the cause, because the cause is in the error chain
/// beneath it.
#[cfg(target_os = "linux")]
fn sandbox_agent_execution_context(egress: &SandboxEgressPlan) -> String {
    const HEADLINE: &str = "Failed to execute agent in sandbox";
    if egress.allow_internet {
        HEADLINE.to_string()
    } else {
        format!(
            "{HEADLINE} (note: this sandbox had no network egress, so an agent that must \
             reach an LLM provider cannot work in it; retry with --allow-network true when it \
             must, or use --no-sandbox only when host-level access is acceptable)"
        )
    }
}

/// Resolve the effective starting point from `ah agent start` CLI flags.
///
/// This is the `agent start` counterpart of [`crate::task::resolve_starting_point_from_args`].
/// The resolved value, when `Some`, is forwarded as `--from-snapshot <selector>`
/// to the `ah agent workspace prepare` subprocess so workspace provisioning can
/// restore from the requested snapshot or preserve an explicit starting-point
/// selector for downstream resolution.
///
/// Resolution priority:
/// 1. `--from-snapshot <id>` -- pass-through as-is.
/// 2. `--starting-point <mode|id>`:
///    - `Auto` => `Some("auto:<repo>")`.
///    - `Clean` => `Some("clean:<repo>")`.
///    - `Dirty` => `Some("dirty:<repo>")`.
///    - `Specific(id)` => `Some(id)` (verbatim starting-point ID).
/// 3. Neither flag => `None` (legacy default workspace preparation).
pub(crate) fn resolve_agent_starting_point(
    from_snapshot: &Option<String>,
    starting_point: &Option<StartingPointMode>,
    repository: &str,
) -> Option<String> {
    // --from-snapshot takes highest priority.
    if let Some(id) = from_snapshot {
        return Some(id.clone());
    }

    // --starting-point <mode|id>
    if let Some(mode) = starting_point {
        return Some(encode_starting_point_mode_selector(mode, repository));
    }

    // Default: preserve the existing workspace-prepare default.
    None
}

// ---------------------------------------------------------------------------
// Execution-target selectors (fail-closed dispatch guard)
// ---------------------------------------------------------------------------

/// Where an agent session will actually execute.
///
/// This is the single source of truth for the dispatch in
/// [`AgentStartArgs::run`]: the devcontainer and VM branches are taken exactly
/// when this resolves to [`ExecutionTarget::Devcontainer`] /
/// [`ExecutionTarget::Vm`], and everything else falls through to the
/// host-local sandbox (Linux namespaces / macOS Seatbelt) or to a bare host
/// exec. Validation and dispatch therefore cannot drift apart, which is what
/// allowed VM-only flags to be accepted and then silently dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecutionTarget {
    /// No sandbox at all: the agent is exec'd directly on the host.
    Host,
    /// Host-local sandbox. Isolated, but still this host's kernel and network
    /// namespace tree — not a VM and not a container image.
    LocalSandbox,
    /// Container executor driven by the devcontainer session launcher.
    Devcontainer,
    /// Virtual-machine executor driven by the VM session launcher.
    Vm,
}

impl ExecutionTarget {
    /// The execution target of a resolved sandbox kind.
    pub(crate) fn resolve(kind: ah_domain_types::sandbox::SandboxKind) -> Self {
        match kind {
            ah_domain_types::sandbox::SandboxKind::Disabled => Self::Host,
            ah_domain_types::sandbox::SandboxKind::Local => Self::LocalSandbox,
            ah_domain_types::sandbox::SandboxKind::Devcontainer => Self::Devcontainer,
            ah_domain_types::sandbox::SandboxKind::Vm => Self::Vm,
        }
    }

    /// Human-readable description of the resolved target, naming the
    /// selection that produced it (`flag` is the command's selection flag,
    /// `--sandbox-profile`, or `ah review`'s `--sandbox-type`), for the refusal
    /// message.
    fn describe(self, flag: &str, profile: &str) -> String {
        match self {
            Self::Host => "the host itself (no sandbox is enabled)".to_string(),
            Self::LocalSandbox => format!("the host-local sandbox ({flag} {profile})"),
            Self::Devcontainer => format!("a devcontainer executor ({flag} {profile})"),
            Self::Vm => format!("a VM executor ({flag} {profile})"),
        }
    }

    /// Where the agent's code would actually run on this target.
    fn execution_locus(self) -> &'static str {
        match self {
            Self::Host | Self::LocalSandbox => "on this host",
            Self::Devcontainer => "inside a container",
            Self::Vm => "inside a VM",
        }
    }
}

/// True when a starting-point id names an image-backed artifact rather than a
/// filesystem snapshot, and therefore requires a VM or devcontainer executor.
///
/// Only the two image-artifact recorders in `ah-local-db`
/// (`record_layer3_project_image_artifact` and
/// `record_layer4_branch_starting_point_artifact`) insert a starting-point row
/// whose **id** is the deterministic artifact identity minted by
/// `StartingPointArtifact::compute_identity` (`sp-artifact-sha256-<sha256>`),
/// and both write `storage_json` of `{"type":"image-artifact", …}`.
/// Filesystem-snapshot starting points — the only kind the host-local
/// `ah agent workspace prepare` path can restore, via
/// `snapshot_ref_from_record`'s `StorageBackend::FsSnapshot` — are stored under
/// provider-generated ids (`sp-host-…`, `sp-<n>`, …) and never take this shape.
///
/// An id in this shape is therefore an unambiguous request for a
/// VM/devcontainer image, while every other `--starting-point <ID>` stays a
/// legitimate local filesystem-snapshot restore (the long form of
/// `--from-snapshot <ID>`) and is left alone.
pub(crate) fn is_image_artifact_starting_point_id(id: &str) -> bool {
    const IMAGE_ARTIFACT_ID_PREFIX: &str = "sp-artifact-sha256-";
    const SHA256_HEX_LEN: usize = 64;

    id.strip_prefix(IMAGE_ARTIFACT_ID_PREFIX).is_some_and(|digest| {
        digest.len() == SHA256_HEX_LEN && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// The launch flags whose meaning depends on the execution target.
///
/// Flags that configure the *host-local* sandbox policy (`--allow-network`,
/// `--allow-containers`, `--allow-vms`, `--allow-kvm`, `--seccomp`, …) are
/// deliberately absent: they are consumed by
/// `crate::sandbox::create_sandbox_from_args_with_cgroup_root` on the local
/// path, so they are meaningful wherever the agent runs.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ExecutionTargetSelectors<'a> {
    /// `--vm-orchestrator`; `"auto"` (or empty) means "not selected".
    pub vm_orchestrator: &'a str,
    /// `--vm-guest-os`; `"auto"` (or empty) means "not selected".
    pub vm_guest_os: &'a str,
    /// `--vm-name`.
    pub vm_name: Option<&'a str>,
    /// `--starting-point`; only the image-artifact id form is target-specific.
    pub starting_point: Option<&'a StartingPointMode>,
}

/// Refuse a launch whose execution-target-specific selectors the resolved
/// execution target cannot honour.
///
/// Without this check `--vm-orchestrator`, `--vm-guest-os`, `--vm-name` and an
/// image-artifact `--starting-point` are parsed, ignored, and the agent runs on
/// the host anyway — a fail-open that makes an operator believe a reviewer or
/// agent is isolated in a VM while it executes with host privileges. The
/// request is refused rather than coerced, because silently upgrading an
/// invocation to a VM would be just as surprising as silently downgrading it.
pub(crate) fn ensure_execution_target_honors_selectors(
    kind: ah_domain_types::sandbox::SandboxKind,
    flag: &str,
    profile: &str,
    selectors: ExecutionTargetSelectors<'_>,
) -> anyhow::Result<()> {
    let target = ExecutionTarget::resolve(kind);
    let sandbox_enabled = kind != ah_domain_types::sandbox::SandboxKind::Disabled;

    // Selectors only the VM executor reads. Evidence: `--vm-orchestrator` and
    // `--vm-guest-os` are read by `validate_args` (under the `vm` kind),
    // `resolve_vm_starting_point_image`, and `create_vm_orchestrator`;
    // `--vm-name` by `resolve_vm_starting_point_image` and `run_in_vm`. None of
    // them is read on the devcontainer or host-local paths.
    let mut vm_only: Vec<String> = Vec::new();
    // Selectors either image-backed executor can honour.
    let mut image_only: Vec<String> = Vec::new();

    if !matches!(selectors.vm_orchestrator, "" | "auto") {
        vm_only.push(format!("--vm-orchestrator {}", selectors.vm_orchestrator));
    }
    if !matches!(selectors.vm_guest_os, "" | "auto") {
        vm_only.push(format!("--vm-guest-os {}", selectors.vm_guest_os));
    }
    if let Some(vm_name) = selectors.vm_name {
        vm_only.push(format!("--vm-name {vm_name}"));
    }
    if let Some(StartingPointMode::Specific(id)) = selectors.starting_point {
        if is_image_artifact_starting_point_id(id.as_str()) {
            image_only.push(format!("--starting-point {}", id.as_str()));
        }
    }

    match target {
        ExecutionTarget::Vm => {
            vm_only.clear();
            image_only.clear();
        }
        ExecutionTarget::Devcontainer => image_only.clear(),
        ExecutionTarget::Host | ExecutionTarget::LocalSandbox => {}
    }

    if vm_only.is_empty() && image_only.is_empty() {
        return Ok(());
    }

    let mut requirements: Vec<String> = Vec::new();
    if !vm_only.is_empty() {
        requirements.push(format!(
            "{} {} a VM execution target",
            vm_only.join(", "),
            if vm_only.len() == 1 {
                "requires"
            } else {
                "require"
            }
        ));
    }
    if !image_only.is_empty() {
        requirements.push(format!(
            "{} {} a VM or devcontainer execution target",
            image_only.join(", "),
            if image_only.len() == 1 {
                "requires"
            } else {
                "require"
            }
        ));
    }

    // When any VM-only selector is present only `vm` will do; otherwise either
    // image-backed executor satisfies the request.
    let needed = if vm_only.is_empty() {
        format!("{flag} vm (or {flag} devcontainer)")
    } else {
        format!("{flag} vm")
    };
    let remedy = if sandbox_enabled {
        format!("Pass {needed} to run there")
    } else {
        format!("Enable the sandbox and pass {needed} to run there (drop --no-sandbox)")
    };

    let offending_flags: Vec<&str> = vm_only
        .iter()
        .chain(image_only.iter())
        .map(|rendered| rendered.split_whitespace().next().unwrap_or(rendered.as_str()))
        .collect();

    anyhow::bail!(
        "refusing to launch: {}, but this session resolves to {}. \
         Agent Harbor will not silently drop an execution-target request: the agent \
         would run {} while the requested executor was ignored. \
         {}, or drop {} to run on the resolved target on purpose.",
        requirements.join("; "),
        target.describe(flag, profile),
        target.execution_locus(),
        remedy,
        offending_flags.join(", ")
    );
}

fn agent_starting_point_repository(cwd: Option<&Path>) -> String {
    cwd.map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
        .to_string_lossy()
        .into_owned()
}

/// Whether `agent` needs a credential to run non-interactively on a remote
/// executor (a VM or devcontainer): an LLM key or a login of its own. A
/// remote launch of such an agent without one is refused before anything
/// boots, by `ah agent start` and by the REST `cloud-vm-image` route
/// (`crate::agent::cloud_image_task_backend`).
pub(crate) fn agent_needs_scoped_credentials(agent: AgentSoftware) -> bool {
    matches!(
        agent,
        AgentSoftware::Claude
            | AgentSoftware::Codex
            | AgentSoftware::Gemini
            | AgentSoftware::Qwen
            | AgentSoftware::Goose
            | AgentSoftware::Opencode
            | AgentSoftware::Grok
            | AgentSoftware::Muse
            | AgentSoftware::MinimaxCode
            | AgentSoftware::AntiGravity
            | AgentSoftware::Copilot
            | AgentSoftware::CursorCli
            | AgentSoftware::Cursor
    )
}

/// Why `--blacklist` / `--mount-ro` cannot be applied to this launch, or `None`.
///
/// Both are enforced by the Linux sandbox's mount plan alone, and a hidden
/// path only by its static posture (`sandbox_fs::policy`: the dynamic posture
/// hides nothing it is given). A launch that could not enforce them is refused
/// rather than started without them, because the caller asked for a path to be
/// hidden or unwritable and would otherwise believe it was. Each path must name
/// one absolute directory (`ah_config_types::sandbox::sandbox_path_entry_problem`).
pub(crate) fn sandbox_path_classes_problem(
    linux_sandbox: bool,
    mode: crate::sandbox::SandboxModeArg,
    blacklist: &[PathBuf],
    mount_ro: &[PathBuf],
) -> Option<String> {
    if blacklist.is_empty() && mount_ro.is_empty() {
        return None;
    }
    if !linux_sandbox {
        return Some(
            "--blacklist and --mount-ro need the Linux sandbox (--sandbox); without it the \
             paths would stay readable and writable"
                .to_string(),
        );
    }
    if !blacklist.is_empty() && mode != crate::sandbox::SandboxModeArg::Static {
        return Some(
            "--blacklist needs the static posture (--sandbox-mode static): the dynamic \
             posture hides nothing"
                .to_string(),
        );
    }
    let entries = blacklist
        .iter()
        .map(|path| ("blacklist-paths", path))
        .chain(mount_ro.iter().map(|path| ("ro-paths", path)));
    for (key, path) in entries {
        let Some(text) = path.to_str() else {
            return Some(format!("sandbox.{key}: {path:?} is not valid UTF-8"));
        };
        if let Some(problem) = ah_config_types::sandbox::sandbox_path_entry_problem(key, text) {
            return Some(problem);
        }
    }
    None
}

/// The paths `ah agent start`'s Linux sandbox binds read-only onto themselves
/// (`sandbox_fs::FilesystemConfig::readonly_bind_mounts`), sealed after the
/// writable areas are re-opened: the granted directory data sources (SDS7), the
/// workspace when `--read-only-workspace` names it (so its own read-write bind
/// does not re-open it, while `--mount-rw` paths outside it stay writable), and
/// each `--mount-ro` path. A read-only bind is carried into a `--blacklist`
/// ancestor and stays readable there (`sandbox_core::fs_policy`,
/// `hide_carrying`), which is how a task's `ro-paths` shows one directory of a
/// hidden root.
///
/// Gated to where it is used: only the Linux sandbox path calls it, and its
/// tests (which are pure path arithmetic, worth running everywhere) call it
/// under `cfg(test)`. Without the gate a macOS build sees a function with no
/// caller outside the tests, and `-D warnings` makes that dead_code an error.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn sandbox_read_only_paths(
    data_sources: &[PathBuf],
    read_only_workspace: Option<&std::path::Path>,
    mount_ro: &[PathBuf],
) -> Vec<PathBuf> {
    let mut paths = data_sources.to_vec();
    paths.extend(read_only_workspace.map(std::path::Path::to_path_buf));
    paths.extend(mount_ro.iter().cloned());
    paths
}

impl AgentStartArgs {
    /// AQ6 (`specs/Browser-Automation/Browser-Command.md` § "From inside a
    /// sandbox"): start the browser session of a sandboxed launch granted a
    /// browser profile, unless the launch already has a session token (the
    /// daemon's executor launched it). The local daemon (started as for the
    /// session's recorder) records the session for as long as the returned
    /// connection is open and answers the agent's environment, which this
    /// process takes on (`AH_SESSION_TOKEN`, `AH_DAEMON_SESSION_URL`,
    /// `AH_DATA_SOURCE_GRANT`, `AH_SESSION_ID`), so both sandbox arms pass it
    /// to the agent as they pass an executor's. `allow_network` is the
    /// sandbox's: without it the session's browser has no network either.
    /// A daemon that cannot be reached or refuses is not a failed launch: the
    /// agent's `ah browser` then has no session, and the reason is printed.
    /// The browser profiles a launch asks the daemon a browser session for
    /// ([`Self::start_direct_browser_session`]): those its grant names, when
    /// it is sandboxed and has no session token of its own; `None` otherwise.
    fn direct_browser_profiles(&self) -> Option<Vec<String>> {
        use ah_rest_server::data_auth::SESSION_TOKEN_ENV;
        if !self.sandboxed()
            || ah_proc_contain::server_secrets::var(SESSION_TOKEN_ENV)
                .is_ok_and(|token| !token.trim().is_empty())
        {
            return None;
        }
        let grant = crate::agent::data_source_grant::launch_grant(&self.data_sources, None).ok()?;
        Some(granted_browser_profiles(&grant)).filter(|profiles| !profiles.is_empty())
    }

    /// Report to the daemon that this launch's sandbox has no network for
    /// the session's browser ([`executor_session_must_narrow_browser_network`]).
    /// A launch without a session token (no daemon session) has nothing to
    /// narrow. Any failure stops the launch: starting the agent un-narrowed
    /// would let its browser reach a network its sandbox does not.
    async fn narrow_executor_session_browser_network(&self) -> anyhow::Result<()> {
        let Some(client) = crate::browser_session::SessionBrowserClient::from_env()? else {
            return Ok(());
        };
        client.narrow_network().await.map_err(|failure| {
            anyhow::anyhow!(
                "this launch's sandbox gives its session's browser no network, and the daemon \
                 could not be told so its browser gets none: {failure}"
            )
        })?;
        tracing::info!(
            target: "ah_audit",
            event = "browser_network_narrowed",
            session_id = ?self.session_id,
            "told the daemon this session's browser has no network"
        );
        Ok(())
    }

    /// `options` locate the local daemon, resolved before the launch's
    /// environment scrub ([`Self::direct_browser_profiles`]).
    #[allow(clippy::disallowed_methods)] // a one-line notice for the person
    async fn start_direct_browser_session(
        &mut self,
        options: anyhow::Result<ah_server::client::EnsureDaemonOptions>,
        allow_network: bool,
    ) -> Option<DirectBrowserSession> {
        let profiles = self.direct_browser_profiles()?;
        let requested = self.session_id.clone().unwrap_or_default();
        let start = async {
            let options = options.map_err(|error| format!("{error:#}"))?;
            let mut stream = crate::daemon::launchd_start::ensure_daemon_running(options)
                .await
                .map_err(|error| format!("{error:#}"))?;
            let grant = ah_server::rpc::client::request_browser_session_on_stream(
                &mut stream,
                &requested,
                &profiles,
                allow_network,
            )
            .await?;
            Ok::<_, String>((grant, stream))
        };
        let outcome = match tokio::time::timeout(BROWSER_SESSION_START_TIMEOUT, start).await {
            Ok(outcome) => outcome,
            Err(_) => Err("the local daemon did not answer in time".to_string()),
        };
        match outcome {
            Ok((grant, stream)) => {
                for (key, value) in &grant.env {
                    std::env::set_var(key, value);
                }
                if self.session_id.is_none() {
                    self.session_id = Some(grant.session_id.clone());
                }
                tracing::info!(
                    session_id = %grant.session_id,
                    profiles = ?profiles,
                    allow_network,
                    "the local daemon started this launch's browser session"
                );
                Some(DirectBrowserSession { stream })
            }
            Err(reason) => {
                tracing::warn!(%reason, profiles = ?profiles, "no browser session for this launch");
                eprintln!(
                    "ah: the agent's `ah browser` has no session of the local daemon \
                     ({}): {reason}",
                    profiles.join(", ")
                );
                None
            }
        }
    }

    /// The provider this launch snapshots continuously with (one snapshot after
    /// every file-changing tool call), or `None` — the default — when it does
    /// not ([`crate::continuous_snapshots::launch_continuous_provider`]).
    pub(crate) fn continuous_snapshot_provider(&self) -> Option<FsSnapshotsType> {
        crate::continuous_snapshots::launch_continuous_provider(
            self.fs_snapshots,
            crate::continuous_snapshots::configured_fs_snapshots(),
            self.continuous_snapshots,
        )
    }

    fn custom_llm_api_capture_backend(&self, agent_software: AgentSoftware) -> Option<&str> {
        matches!(agent_software, AgentSoftware::AntiGravity)
            .then_some(self.llm_api.as_deref())
            .flatten()
            .map(str::trim)
            .filter(|backend| !backend.is_empty())
    }

    /// The flag of a Manager proxy stage this launch names (`--manager-feed`,
    /// FM-AREQ36; `--prefix-normalization`, FM-AREQ37), which it must not run
    /// without: the refusals of a launch that cannot carry the stage name it.
    /// `None` when the launch names neither.
    fn required_proxy_stage_flag(&self) -> Option<&'static str> {
        if self.manager_feed.is_some() {
            Some("--manager-feed")
        } else if self.prefix_normalization.is_some() {
            Some("--prefix-normalization")
        } else {
            None
        }
    }

    /// Whether this launch's LLM traffic passes through the session's
    /// shielding proxy, the transparent-capture wrapper (Department SaaS
    /// Connectors M7f): not behind the remote LLM proxy's device relay, which
    /// does not shield, and not when capture is off for the launch.
    fn llm_traffic_route(
        &self,
        agent_software: AgentSoftware,
    ) -> crate::agent::extensions_launch::LlmTrafficRoute {
        use crate::agent::extensions_launch::LlmTrafficRoute;
        if self.remote_llm_proxy.is_some() {
            return LlmTrafficRoute::Unshielded {
                why: "the agent's LLM traffic goes through the remote LLM proxy's device relay, \
                      which applies no shield patterns"
                    .to_string(),
            };
        }
        if !self.request_capture_should_wrap_agent(agent_software) {
            return LlmTrafficRoute::Unshielded {
                why: "transparent request capture is off for this launch, so the agent is not \
                      wrapped in the session's llm-api-proxy"
                    .to_string(),
            };
        }
        LlmTrafficRoute::ShieldingProxy
    }

    /// Whether an LLM API proxy of this host relays the agent's model
    /// traffic: a managed proxy (`--llm-api-proxy-url`) or transparent request
    /// capture, and no remote-mode proxy (which has no local MITM). The
    /// monitor bootstrap, the proxy note and Shared Agent Configuration's
    /// `agents-md` chain (`crate::agent_config_launch`) all decide from it.
    pub(crate) fn launch_is_proxied(&self, agent_software: AgentSoftware) -> bool {
        self.remote_llm_proxy.is_none()
            && (self.llm_api_proxy_url.is_some()
                || self.request_capture_should_wrap_agent(agent_software))
    }

    /// Whether this launch wraps the agent with transparent request capture.
    ///
    /// Capture is on by default; the decision, its opt-outs and the launches
    /// that keep an endpoint of their own are the shared predicate's
    /// ([`ah_agents::request_capture::transparent_request_capture_enabled`],
    /// `specs/LLM-Request-Capture.md` § "When capture runs"). This only
    /// supplies the launch's own facts. AntiGravity's `--llm-api` backend is
    /// reached through the wrapper, so for it the flag is the capture route
    /// rather than an endpoint of its own.
    fn request_capture_should_wrap_agent(&self, agent_software: AgentSoftware) -> bool {
        use ah_agents::request_capture::{
            CaptureLaunch, transparent_request_capture_enabled_in_process_env,
        };
        let capture_is_the_route = self.custom_llm_api_capture_backend(agent_software).is_some();
        let flag_is_set =
            |value: &Option<String>| value.as_deref().is_some_and(|value| !value.trim().is_empty());
        // An endpoint of the launch's own (`--llm-api`, a base-URL variable)
        // is captured and forwarded to (HL24); only an Agent Harbor proxy,
        // which captures itself, leaves the launch unwrapped.
        transparent_request_capture_enabled_in_process_env(CaptureLaunch {
            monitoring_enabled: !self.no_monitoring,
            capture_is_the_route,
            endpoint_is_agent_harbor_proxy: flag_is_set(&self.llm_api_proxy_url),
        })
    }

    /// How a captured Codex launch authenticates.
    ///
    /// Only a hermetic test's scenario key (`AH_REQUEST_CAPTURE_CODEX_API_KEY`)
    /// takes the pinned-key route. Every other launch keeps whatever it has:
    /// its own credential, or nothing, in which case capture adds only the
    /// proxy environment and the CA (`specs/LLM-Request-Capture.md` § "Codex
    /// keeps its own authentication"). A placeholder key used to fill that
    /// gap and reached OpenAI as a 401 in the first fleet matrix (HL11); a
    /// one-shot launch with nothing is refused before it starts instead
    /// ([`Self::one_shot_prelaunch_checks`]).
    /// Whether this launch is one-shot
    /// ([`ah_agents::one_shot::is_one_shot_launch`]): `--non-interactive`, or
    /// arguments after `--` that select the agent's one-shot mode.
    pub(crate) fn launch_is_one_shot(&self, agent_software: AgentSoftware) -> bool {
        ah_agents::one_shot::is_one_shot_launch(
            agent_software,
            self.non_interactive,
            &self.passthrough_args,
        )
    }

    /// The checks a one-shot launch gets before its agent starts
    /// (`specs/CLI/direct-launchers.md` § "One-shot launches fail fast"). They
    /// run here, at the one point every local launch passes through, only for
    /// a one-shot launch ([`ah_agents::one_shot::is_one_shot_launch`]): an
    /// interactive agent can show its own login to the person at it.
    ///
    /// A launch with nothing to log in with is refused with a message naming
    /// what was checked and how to log in, instead of being sent to the
    /// provider (a 401) or left at a login prompt nobody answers until the
    /// caller's timeout, which is what the first fleet matrix measured (HL11).
    async fn one_shot_prelaunch_checks(
        &self,
        agent_software: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<()> {
        if !launch_config_is_one_shot(agent_software, config) {
            return Ok(());
        }
        // A hermetic test's scenario key is the test's own capture route.
        if matches!(
            agent_software,
            AgentSoftware::Codex | AgentSoftware::CloudCodex
        ) && crate::agent_launchers::request_capture_codex_api_key().is_none()
        {
            if let Some(refusal) = ah_agents::codex::one_shot_login_refusal(config).await {
                anyhow::bail!(refusal);
            }
        }
        // agy keeps its host login with the host HOME (it has no carrier; an
        // isolated launch reads its managed home instead). It is refused only
        // when it definitively has none: a keyring that is locked, slow or not
        // Agent Harbor's to read may hold it, and a keyring-only login is
        // never refused. Its own `--llm-api` backend is not checked.
        if agent_software == AgentSoftware::AntiGravity
            && !config.uses_isolated_home()
            && config.api_server.is_none()
        {
            use ah_agents::antigravity::{
                AgyCredentialLocations, AgyCredentialResolver, AgyLoginPresence,
            };
            // agy's CLI stack reads its token file from the data root its
            // `--app_data_dir` selects (`ai` passes `antigravity`), not always
            // from `antigravity-cli`.
            let data_root = ah_agents::antigravity::selected_data_root(&config.passthrough_args);
            // A projected stored account gives agy a HOME of its own, kept off
            // the keyring: its token files there are the whole login.
            let projected_home = config
                .env_vars
                .iter()
                .rev()
                .find(|(key, _)| key == "HOME")
                .map(|(_, home)| PathBuf::from(home));
            if projected_home.is_some()
                && !ah_agents::antigravity::data_root_is_projected(&data_root)
            {
                anyhow::bail!(
                    ah_agents::antigravity::one_shot_unprojected_data_root_refusal(
                        ah_agents::antigravity::app_data_dir_values(&config.passthrough_args)
                            .last()
                            .map(String::as_str)
                            .unwrap_or_default()
                    )
                );
            }
            let presence = match projected_home {
                Some(home) => {
                    AgyCredentialResolver::new(
                        None,
                        AgyCredentialLocations::under_home(&home).with_data_root(&data_root),
                    )
                    .login_presence()
                    .await
                }
                None => {
                    AgyCredentialResolver::new(
                        Some(&ah_agents::os_keyring::SystemKeyring),
                        AgyCredentialLocations::from_process_env().with_data_root(&data_root),
                    )
                    .login_presence()
                    .await
                }
            };
            match presence {
                AgyLoginPresence::Absent(not_found) => {
                    anyhow::bail!(ah_agents::antigravity::one_shot_no_login_refusal(
                        &not_found
                    ));
                }
                AgyLoginPresence::Unknown(reason) => tracing::info!(
                    %reason,
                    "agy login presence is unknown; launching (the output watch covers a login \
                     prompt)"
                ),
                AgyLoginPresence::Present(location) => {
                    tracing::debug!(%location, "agy login found")
                }
            }
        }
        // OpenCode without a provider credential is a valid setup (OpenCode
        // Zen's free models), so it is only said, not refused.
        if agent_software == AgentSoftware::Opencode
            && !ah_agents::opencode::launch_has_provider_credential(config)
        {
            // The user's notice, not log noise: the "CLI user interface
            // output" escape hatch of `specs/Logging-Guidelines.md`.
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("{}", ah_agents::opencode::NO_PROVIDER_CREDENTIAL_WARNING);
            }
        }
        Ok(())
    }

    fn codex_capture_auth() -> crate::agent_launchers::CodexCaptureAuth {
        use crate::agent_launchers::CodexCaptureAuth;
        let auth = if crate::agent_launchers::request_capture_codex_api_key().is_some() {
            CodexCaptureAuth::ScenarioKey
        } else {
            CodexCaptureAuth::Native
        };
        tracing::info!(
            ?auth,
            "Selected Codex authentication for transparent request capture"
        );
        auth
    }

    /// The fresh, AH-owned `CODEX_HOME` of a captured Codex launch on a test's
    /// scenario key ([`crate::agent_launchers::CodexCaptureAuth::ScenarioKey`]).
    fn request_capture_codex_home(session_id: &str) -> anyhow::Result<PathBuf> {
        let sanitized_session_id: String = session_id
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let base = dirs::cache_dir()
            .map(|cache| cache.join("agent-harbor"))
            .filter(|candidate| {
                let temp_dir =
                    std::env::temp_dir().canonicalize().unwrap_or_else(|_| std::env::temp_dir());
                let canonical =
                    candidate.canonicalize().unwrap_or_else(|_| candidate.to_path_buf());
                !canonical.starts_with(temp_dir)
            })
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join("target")
                    .join("agent-harbor")
            });
        let codex_home = base.join("request-capture-codex-homes").join(sanitized_session_id);
        fs::create_dir_all(&codex_home).with_context(|| {
            format!("create Codex request-capture home {}", codex_home.display())
        })?;
        Ok(codex_home)
    }

    // Each argument is something this launch owns until the command has exited
    // and must settle before `process::exit`; bundling them would add a type for
    // this one caller without removing any of them.
    #[allow(clippy::too_many_arguments)]
    async fn run_prepared_command_and_exit(
        mut cmd: tokio::process::Command,
        context: &'static str,
        agent_home_cleanup: Option<(AgentSoftware, PathBuf)>,
        mut extras_teardown_guard: Option<crate::agent::extensions_launch::ExtensionsTeardownGuard>,
        adopted_session_row: Option<&crate::session_priority::AdoptedRowLocation>,
        git_worktree: Option<PreparedWorkspace>,
        limit_rollover: Option<crate::agent::limit_rollover::LimitRolloverWatch>,
        shield_secrets_file: Option<crate::agent_launchers::ShieldSecretsFile>,
    ) -> anyhow::Result<()> {
        if let Some(log_path) = ah_logging::get_current_log_file_path() {
            cmd.env(ah_logging::AH_LOG_FILE_ENV, log_path);
        }
        cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        #[cfg(unix)]
        name_tree_stop_record_to_capture_wrapper(cmd.as_std_mut(), launch_tree_stop_record());
        // Stdin is the one stream that must NOT be blindly inherited: agents that
        // take their prompt on stdin (Claude Code / Codex in `--print` mode) have
        // a redirect to a prompt file, and an unconditional `Stdio::inherit()`
        // here overwrites it — the agent then starts with this process's stdin
        // and dies with "Input must be provided either through stdin or as a
        // prompt argument when using --print".
        //
        // On Unix the redirect is an `sh -c '… < $file'` argv wrapper, so it is
        // immune to this and the marker env is never set. On Windows it is a
        // `Stdio::from(File)` on the `Command`, which both the request-capture
        // wrapper rebuild and this call would drop; `ah_agents::prompt_stdin`
        // records the prompt file in the child env so it can be re-established
        // here, at the single point where the command is finally spawned.
        let command_envs: Vec<(std::ffi::OsString, Option<std::ffi::OsString>)> = cmd
            .as_std()
            .get_envs()
            .map(|(key, value)| (key.to_os_string(), value.map(|v| v.to_os_string())))
            .collect();
        if !ah_agents::prompt_stdin::inherit_prompt_stdin_redirect(
            &mut cmd,
            command_envs.iter().map(|(key, value)| (key.as_os_str(), value.as_deref())),
        ) {
            cmd.stdin(Stdio::inherit());
        }
        // A launch with an adopted row waits through `LaunchWait`, prepared
        // before the spawn: no stop signal may be lost (or end this process)
        // while the agent starts, and it forwards the launch's stop signals to
        // the agent itself and makes the agent die with it. Any other launch
        // runs the command as its stand-in (below).
        let started_at_ms = chrono::Utc::now().timestamp_millis(); // FC10, below
        let waited = if adopted_session_row.is_some() {
            let mut wait = LaunchWait::prepare(adopted_session_row)
                .await
                .with_context(|| format!("Failed to prepare to wait for {context}"))?;
            let mut child = wait
                .spawn(&mut cmd)
                .await
                .with_context(|| format!("Failed to execute {context}"))?;
            Some(
                wait.wait(&mut child)
                    .await
                    .with_context(|| format!("Failed to wait for {context}"))?,
            )
        } else {
            None
        };
        // This process is the launcher its callers know: a session stop, a
        // closed terminal or a killed launcher addresses its PID. On Linux and
        // macOS the command runs as its stand-in, so those signals reach the command
        // (the request-capture wrapper, which passes them on to the agent),
        // the command dies with this process, and the exit code is the
        // command's, as it would have been had the agent replaced this
        // process. See `ah_proc_contain::forward_signals`.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let code = match &waited {
            Some(waited) => waited.exit_code(),
            None => {
                let mut std_cmd = cmd.into_std();
                let tree_stops = launch_tree_stop_record();
                let status = tokio::task::spawn_blocking(move || {
                    ah_proc_contain::forward_signals::run_as_stand_in_under(
                        &mut std_cmd,
                        tree_stops,
                    )
                })
                .await
                .context("the launch thread panicked")?
                .with_context(|| format!("Failed to execute {context}"))?;
                ah_proc_contain::forward_signals::stand_in_exit_code(status)
            }
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let code = match &waited {
            Some(waited) => waited.exit_code(),
            None => cmd
                .status()
                .await
                .with_context(|| format!("Failed to execute {context}"))?
                .code()
                .unwrap_or(1),
        };
        // The command has exited, and `process::exit` below skips every `Drop`:
        // remove the shield's secrets file now if the proxy did not take it (it
        // ended before it could). An error returned above drops the guard,
        // which removes it as well.
        crate::agent_launchers::remove_before_exit(shield_secrets_file);
        if let Some((agent, home_dir)) = agent_home_cleanup {
            Self::prune_agent_home_session_artifacts(agent, &home_dir).await;
        }
        // Re-import a refresh the agent wrote into a host-home projection and
        // release it (a no-op for any other launch).
        Self::release_host_home_projections_of_this_process().await;
        // The child has exited; this process is about to `process::exit`, which
        // bypasses the Extensions teardown guard's `Drop`. Run teardown explicitly
        // now — mirroring the agent-home cleanup above — so the foreground
        // spawn-wait-exit launch leaves no materialized Extension artifacts behind.
        if let Some(guard) = extras_teardown_guard.as_mut() {
            guard.teardown_now();
        }
        // The Git worktree this launch prepared ends with the session
        // (specs/FS-Snapshots/Git-Based-Snapshots.md § "Cleanup"), however the
        // agent exited. `process::exit` skips the guard in `run`.
        let worktree_removed = match git_worktree {
            Some(workspace) => match cleanup_prepared_workspace(&workspace).await {
                Ok(()) => true,
                Err(error) => {
                    tracing::error!(error = %format!("{error:#}"), "workspace cleanup remains retryable");
                    false
                }
            },
            None => true,
        };
        if let Some(waited) = waited {
            // The row this launch registered is settled here because nothing
            // after `process::exit` runs (see `Self::adopted_session_row`).
            waited.settle(adopted_session_row).await;
            if !worktree_removed {
                std::process::exit(1);
            }
            waited.exit()
        }
        // FC10: an agent that met a usage limit at start on an account the
        // launch chose is not the launch's answer: the launch is made again,
        // and the account, now known to be at its limit, is not chosen again.
        // Only once this launch's own worktree is gone: the re-made launch
        // prepares its own.
        if worktree_removed {
            if let Some(watch) = limit_rollover {
                if let Some(limit) = watch.limit_to_roll_over(code, started_at_ms).await {
                    std::process::exit(Self::rerun_after_limit_at_start(&watch, &limit).await?);
                }
            }
        }
        std::process::exit(if worktree_removed || code != 0 {
            code
        } else {
            1
        });
    }

    /// Make the launch again after its agent met `limit` at start
    /// ([`crate::agent::limit_rollover`]), saying so on stderr, and return the
    /// re-made launch's exit code. On Linux and macOS the re-made launch runs
    /// as this process's stand-in, as the agent did (signals reach it, it dies
    /// with this process).
    #[allow(clippy::disallowed_methods)] // a one-line notice for the caller
    async fn rerun_after_limit_at_start(
        watch: &crate::agent::limit_rollover::LimitRolloverWatch,
        limit: &ah_account_limits::WindowValues,
    ) -> anyhow::Result<i32> {
        let resets = limit
            .reset_at_ms
            .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
            .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
            .unwrap_or_else(|| "an unknown time".to_string());
        eprintln!(
            "ah: {} account '{}' is at its {} usage limit (resets {resets}); \
             starting again on the next account",
            watch.agent.cli_arg(),
            watch.account,
            limit.window_kind.as_str(),
        );
        tracing::warn!(
            agent = %watch.agent.cli_arg(),
            account = %watch.account,
            window = %limit.window_kind.as_str(),
            attempt = watch.attempt + 1,
            "The agent met a usage limit at start; re-making the launch on the next account"
        );
        // Only the Unix launches borrow it mutably.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut command = watch.rerun_command()?;
        // The re-run is this launch again, under the same supervisor: it
        // reads the name and takes it out of its environment as this one did.
        #[cfg(unix)]
        if let Some(record) = launch_tree_stop_record() {
            command.env(ah_proc_contain::tree_stops::TREE_STOP_RECORD_ENV, record);
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let tree_stops = launch_tree_stop_record();
            let status = tokio::task::spawn_blocking(move || {
                ah_proc_contain::forward_signals::run_as_stand_in_under(&mut command, tree_stops)
            })
            .await
            .context("the launch thread panicked")?
            .context("Failed to re-make the launch")?;
            Ok(ah_proc_contain::forward_signals::stand_in_exit_code(status))
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let status = tokio::process::Command::from(command)
                .status()
                .await
                .context("Failed to re-make the launch")?;
            Ok(status.code().unwrap_or(1))
        }
    }

    /// The scoped credential payload of a devcontainer or VM guest session,
    /// and what the launch needs next (`next_phase`, the starting-point
    /// image).
    ///
    /// In remote mode (RLP-AREQ5, decisions Q63-Q66) the host's credentials
    /// are not read at all: a guest relay is started on this host for the
    /// session, and the payload is the one it builds (the proxy URL with the
    /// session's guest key, the public CA and placeholders). The relay is
    /// returned so the caller keeps it serving until the session ends and
    /// then shuts it down. Otherwise the payload is the host's scoped
    /// credentials ([`Self::prepare_remote_launch_with`]).
    async fn prepare_guest_launch<N, NFut, T>(
        &self,
        agent_software: AgentSoftware,
        config: &AgentLaunchConfig,
        next_phase: N,
    ) -> anyhow::Result<(
        (Vec<AgentCredentialFile>, Vec<AgentCredentialEnv>),
        T,
        Option<super::remote_llm_proxy::guest::GuestRelay>,
    )>
    where
        N: FnOnce() -> NFut,
        NFut: Future<Output = anyhow::Result<T>>,
    {
        let Some(remote) = &self.remote_llm_proxy else {
            let (credentials, next) = Self::prepare_remote_launch_with(
                agent_software,
                config,
                |path| async move { ah_agents::claude::refresh_oauth_token_if_expired(&path).await },
                next_phase,
            )
            .await?;
            return Ok((credentials, next, None));
        };
        let network = self.guest_network().context(
            "remote LLM proxy mode reached a guest launch without a devcontainer or VM target",
        )?;
        let next = next_phase().await?;
        let relay = super::remote_llm_proxy::guest::start_guest_relay(
            remote,
            agent_software,
            &network,
            self.session_id.as_deref(),
            self.account.as_deref(),
        )
        .await?;
        let credentials = (relay.credential_files.clone(), relay.credential_env.clone());
        Ok((credentials, next, Some(relay)))
    }

    /// Prepare the final agent command, wrapping it with transparent request
    /// capture when requested and supported.
    ///
    /// All execution substrates must call this before launching a local agent.
    /// Keeping wrapper assembly separate from process execution prevents the
    /// namespace/Seatbelt/Job Object paths from silently bypassing capture.
    async fn prepare_agent_command_with_optional_request_capture(
        &self,
        agent: &dyn AgentExecutor,
        agent_software: AgentSoftware,
        config: AgentLaunchConfig,
    ) -> anyhow::Result<PreparedAgentCommand> {
        // Every local launch starts the agent's command once this returns:
        // the recorder holding the launch prompt starts its hold now.
        report_agent_start_to_recorder(self.launch_prompt_recorder.as_ref()).await;
        // Remote LLM proxy (milestone M5): the agent runs behind the device
        // relay instead, whatever `--no-monitoring` says. The relay is a
        // wrapper with an `--out-dir` like the capture wrapper, which the
        // sandbox arms make visible to it.
        // Department SaaS Connectors M7f: patterns this launch's connectors
        // declared (exported by `apply_launch_extras`) must reach a shielding
        // proxy. Every route below that does not build the capture wrapper
        // with them refuses the launch instead of running it unshielded.
        let department_shield_patterns =
            crate::agent::extensions_launch::exported_department_shield_patterns();
        let refuse_unshielded = |why: &str| -> anyhow::Error {
            anyhow::anyhow!(
                "refusing to launch: this launch's connectors declare shield_patterns {:?}, \
                 which run in the session's LLM proxy, but {why}; the connectors' data would \
                 reach the provider untokenized",
                department_shield_patterns
            )
        };
        if let Some(remote) = &self.remote_llm_proxy {
            if !department_shield_patterns.is_empty() {
                Self::release_host_home_projections_of_this_process().await;
                return Err(refuse_unshielded(
                    "the agent runs behind the remote LLM proxy's device relay, which applies \
                     no shield patterns",
                ));
            }
            // Boxed: this future is inlined into every caller of this function
            // and from there into `ah`'s entry future, whose debug-build frame
            // sits within a few kilobytes of the entrypoint stack
            // (`ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES`).
            let command = Box::pin(super::remote_llm_proxy::prepare_agent_command(
                remote,
                agent,
                agent_software,
                config,
                self.session_id.as_deref(),
                self.account.as_deref(),
                // The Linux sandbox arm runs this command (the relay) inside
                // the namespace sandbox; the macOS and Windows sandbox arms
                // run it inside theirs, where no credential shim runs
                // (Credential-Switching-Shim.md Q2), nor on a Windows host
                // without a sandbox (decision Q97).
                super::remote_llm_proxy::RelayPlacement::for_launch(
                    self.sandboxed(),
                    cfg!(target_os = "linux") && self.sandboxed_locally(),
                    cfg!(windows),
                ),
            ))
            .await?;
            return Ok((command, true, None));
        }
        // Behind the remote proxy (above) the credential is the proxy's, so
        // only a launch that authenticates locally is checked.
        if let Err(refusal) = self.one_shot_prelaunch_checks(agent_software, &config).await {
            // No agent starts, so nothing else would release a host-home
            // projection made for it before the next host-home launch.
            Self::release_host_home_projections_of_this_process().await;
            return Err(refusal);
        }
        let capture_requested = self.request_capture_should_wrap_agent(agent_software);
        // FM-AREQ36, FM-AREQ37: a baseline without its feed stage would make
        // model turns, and a fork without its prefix normalization pays its
        // prefix on every event, so a launch that names either stage and is
        // not captured fails, whatever `--no-monitoring` says.
        if let (Some(flag), false) = (self.required_proxy_stage_flag(), capture_requested) {
            Self::release_host_home_projections_of_this_process().await;
            anyhow::bail!(
                "{flag} needs the capture proxy that runs the Manager's stage, and this launch \
                 does not request request capture"
            );
        }
        // Decision Q108: the local proxy's device CA is read now, before
        // anything is prepared for the agent. A launch of an agent that needs
        // it and cannot have it (agy, after an upgrade nobody approved yet)
        // is refused at once with the cause and the repair, instead of
        // failing TLS against a per-session CA after it started.
        let device_ca = if capture_requested {
            match crate::agent_launchers::DeviceCaHandoff::read_for_launch(agent_software) {
                Ok(device_ca) => device_ca,
                Err(refusal) => {
                    Self::release_host_home_projections_of_this_process().await;
                    return Err(refusal);
                }
            }
        } else {
            None
        };
        let codex_capture = capture_requested
            && matches!(
                agent_software,
                AgentSoftware::Codex | AgentSoftware::CloudCodex
            );
        let codex_auth = if codex_capture {
            Self::codex_capture_auth()
        } else {
            crate::agent_launchers::CodexCaptureAuth::Native
        };
        // A Codex launch keeps its own credential (or none), its
        // `CODEX_HOME` and its provider origin; the wrapper only routes it
        // through the MITM's `HTTPS_PROXY` interface. Only a hermetic test's
        // scenario key is pinned.
        let codex_scenario_key = (codex_capture
            && codex_auth == crate::agent_launchers::CodexCaptureAuth::ScenarioKey)
            .then(crate::agent_launchers::request_capture_codex_api_key)
            .flatten();
        let codex_placeholder_capture = codex_scenario_key.is_some();
        if let Some(codex_api_key) = &codex_scenario_key {
            // Prepare Codex for the OpenAI-compatible provider origin before
            // building the command so transparent capture can route traffic to
            // the test's capture backend. Do not disable WebSockets here: the
            // MITM records upgraded Responses streams as semantic
            // request-capture events.
            for (key, value) in [
                ("OPENAI_BASE_URL", "https://api.openai.com/v1"),
                ("OPENAI_API_BASE", "https://api.openai.com/v1"),
                ("CODEX_API_BASE", "https://api.openai.com/v1"),
            ] {
                std::env::set_var(key, value);
            }
            std::env::set_var("OPENAI_API_KEY", codex_api_key);
            std::env::set_var("CODEX_API_KEY", codex_api_key);
        }

        let session_id = self
            .session_id
            .clone()
            .unwrap_or_else(|| format!("agent-start-{}", uuid::Uuid::new_v4()));
        // The version `notification_hook_launch` already probed for this
        // launch, if it did; request capture reuses it below rather than
        // running the agent's `--version` a second time.
        let probed_version = config
            .notification_hook
            .as_ref()
            .map(|hook| hook.agent_version.clone())
            .or_else(|| {
                self.monitor_bootstrap.as_ref().map(|spec| Some(spec.agent_version.clone()))
            })
            .or_else(|| self.agent_config_probed_version.get().cloned());
        let mut prepared = agent.prepare_launch(config).await?;
        // The adapter has carried a seeded session into the agent's home: its
        // seed directory leaves the working directory before the agent runs.
        self.remove_carried_seed();
        if self.acp_stdio {
            // `ah tui acp-client` hands the agent its own stdin and stdout
            // instead of driving it (`acp_stdio_launch_check` made sure this
            // is an ACP launch with no prompt).
            prepared.arg("--stdio-bridge");
        }
        // This process starts what `prepared` runs (the agent, or its launch
        // wrapper) — directly, or through the request-capture wrapper below,
        // which copies the environment and marks its own child: never a
        // command of the agent's (`ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV`).
        ah_agents::prompt_stdin::mark_agent_launch(prepared.as_std_mut());
        if !capture_requested {
            if !department_shield_patterns.is_empty() {
                Self::release_host_home_projections_of_this_process().await;
                return Err(refuse_unshielded(
                    "transparent request capture is off for this launch, so no llm-api-proxy \
                     wraps the agent",
                ));
            }
            return Ok((prepared, false, None));
        }
        if codex_placeholder_capture {
            let codex_home = Self::request_capture_codex_home(&session_id)
                .with_context(|| "Failed to prepare Codex home for transparent request capture")?;
            prepared.as_std_mut().env("CODEX_HOME", &codex_home);
        }
        let child_program = prepared.as_std().get_program().to_string_lossy().to_string();
        let child_args: Vec<String> = prepared
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect();

        // Outbound Secret Shielding activation for `ah agent start`: resolve the
        // EFFECTIVE config (the layered `[secret-shielding]` manifest; `ah agent
        // start` carries no per-invocation shield CLI flags so the CLI override
        // is `None`) into `AH_SECRET_SHIELD_*` env. These are read back by
        // `wrap_command_with_transparent_request_capture` →
        // `secret_shielding_launch_args` to emit the proxy `--secret-shield-*`
        // flags, so a user who declares secrets in config gets shielding here too
        // — without an operator hand-setting the env. Set on the current process
        // env before the wrap call so the proxy flags are baked into `proxy_args`,
        // and re-applied to the wrapper command below.
        let secret_shield_exports =
            crate::agent_launchers::secret_shielding_env_exports_for_launch(
                None,
                self.cwd.as_ref().map(|cwd| cwd.to_string_lossy().to_string()).as_deref(),
            )
            .unwrap_or_default();
        for (key, value) in &secret_shield_exports {
            if crate::agent_launchers::SHIELD_VALUE_VARS.contains(&key.as_str()) {
                crate::agent_launchers::withhold_shield_value(key, value.clone());
            } else {
                std::env::set_var(key, value);
            }
        }
        crate::agent_launchers::withhold_shield_values_from_the_environment();

        // Resolve the running agent's version so the transparent request-capture
        // tee can stamp `--agent-version` onto every recorded request (feeding
        // `capture-agent-request-fixtures from-log`). Best-effort: a failed or
        // slow probe simply omits the version (recorded as empty) rather than
        // aborting the launch.
        let agent_version = match probed_version {
            Some(version) => version,
            None => probe_agent_version(agent, AGENT_VERSION_PROBE_TIMEOUT).await,
        };
        // HL24: the capture forwards to the launch's own endpoint.
        let own_endpoint =
            crate::agent_launchers::launch_own_endpoint(agent_software, prepared.as_std());
        let wrapped = crate::agent_launchers::wrap_command_with_transparent_request_capture_backend(
            agent_software,
            child_program,
            child_args,
            &session_id,
            agent_version.as_deref(),
            self.custom_llm_api_capture_backend(agent_software),
            own_endpoint.as_deref(),
            codex_auth,
            // The Linux sandbox arm runs this command (the wrapper) inside the
            // namespace sandbox, as it does the remote relay above, and the
            // macOS one inside the Seatbelt profile.
            crate::agent_launchers::WrapperSandbox::for_local_launch(self.sandboxed_locally()),
        );
        let Some(crate::agent_launchers::TransparentCaptureWrapper {
            program: proxy_program,
            args: proxy_args,
            notification_endpoint,
            shield_secrets_file,
        }) = wrapped
        else {
            // M7f: not with connector data to shield, though.
            if !department_shield_patterns.is_empty() {
                Self::release_host_home_projections_of_this_process().await;
                return Err(refuse_unshielded(
                    "no transparent capture wrapper (the session's llm-api-proxy) could be built \
                     on this host for this agent",
                ));
            }
            if let Some(flag) = self.required_proxy_stage_flag() {
                Self::release_host_home_projections_of_this_process().await;
                anyhow::bail!(
                    "no transparent capture wrapper was available for this launch, and {flag} \
                     will not run the agent without its stage"
                );
            }
            // Fail open: a trusted session still launches, without capture.
            // The agent's `AH_MONITORING_CAPABILITIES` keeps the uncaptured
            // profile `build_agent_config` gave it, and the recorder reports
            // the degraded capability because no capture proxy ever binds
            // the notification socket (`specs/LLM-Request-Capture.md`).
            tracing::warn!(
                agent = %agent.name(),
                "Request capture was requested but no transparent capture wrapper was available; \
                 the session runs without request capture"
            );
            return Ok((prepared, false, None));
        };
        // M7f: the wrapper's command line must carry every pattern; a wrapper
        // built without them would run the session unshielded.
        // Only the wrapper's own options count, not the agent's arguments
        // after `--`.
        let wrapper_options: Vec<&String> =
            proxy_args.iter().take_while(|arg| arg.as_str() != "--").collect();
        let carried: Vec<&str> = wrapper_options
            .windows(2)
            .filter(|pair| pair[0] == "--shield-department-pattern")
            .map(|pair| pair[1].as_str())
            .collect();
        if department_shield_patterns.iter().any(|name| !carried.contains(&name.as_str())) {
            Self::release_host_home_projections_of_this_process().await;
            return Err(refuse_unshielded(
                "the capture wrapper's command line does not carry them",
            ));
        }
        // RLP-AREQ2 and decision Q108: the device CA read above, its key
        // handed to the wrapper on a pipe in the wrapper's output directory.
        let proxy_args = match &device_ca {
            Some(device_ca) => crate::agent_launchers::with_device_ca_args(
                proxy_args,
                device_ca.wrapper_args(&crate::agent_launchers::request_capture_out_dir(
                    agent_software,
                    &session_id,
                ))?,
            ),
            None => proxy_args,
        };
        // FM-AREQ36: and the Manager's feed stage, which fails the launch when
        // the wrapper has nowhere to carry it.
        let proxy_args = match &self.manager_feed {
            Some(spec) => match crate::agent_launchers::with_manager_feed_args(proxy_args, spec) {
                Ok(args) => args,
                Err(refusal) => {
                    Self::release_host_home_projections_of_this_process().await;
                    return Err(refusal);
                }
            },
            None => proxy_args,
        };
        // FM-AREQ37: and the prefix-normalization stage, failing the launch
        // the same way.
        let proxy_args = match &self.prefix_normalization {
            Some(spec) => {
                match crate::agent_launchers::with_prefix_normalization_args(proxy_args, spec) {
                    Ok(args) => args,
                    Err(refusal) => {
                        Self::release_host_home_projections_of_this_process().await;
                        return Err(refusal);
                    }
                }
            }
            None => proxy_args,
        };
        // Agent Notification Channel M9: the wrapper's MITM is the proxy this
        // session's traffic passes, so it carries the monitor bootstrap.
        let proxy_args = match &self.monitor_bootstrap {
            Some(spec) => crate::agent_launchers::with_monitor_bootstrap_args(proxy_args, spec),
            None => proxy_args,
        };
        // Agent Notification Channel M5: and the Active Proxy note, for a
        // session whose tier is `proxy-inject`.
        let proxy_args = match &self.proxy_note {
            Some(spec) => crate::agent_launchers::with_proxy_note_args(proxy_args, spec),
            None => proxy_args,
        };
        // SAC-M16 (Proxy-Delivery.md § Start and lifecycle): and Shared Agent
        // Configuration's proxy delivery, which the agent-config plan asked
        // for (Antigravity CLI's rule flag).
        let proxy_args = match self.agent_config_delivery_spec(&session_id) {
            Some(spec) => {
                crate::agent_launchers::with_agent_config_delivery_args(proxy_args, &spec)
            }
            None => proxy_args,
        };
        // Account Limits Dashboard AL2b: and the limit recorder, which writes
        // the limit headers and usage-call bodies of the session's responses
        // to the daemon database, attributed to the launch's stored account.
        let proxy_args = crate::agent_launchers::with_account_limits_args(
            proxy_args,
            self.launch_affinity.account_limits_recording.as_ref(),
        );
        // AL2c: a sandboxed launch's recorder gets its ingest coordinates in
        // the wrapper's environment, set after the agent's own below.
        let mut account_limits_env = crate::agent_launchers::with_account_limits_env(
            self.launch_affinity.account_limits_recording.as_ref(),
        );
        // AL22: a wrapper on the host (sink (a)) gets the breakage outbox
        // coordinates too, while reporting is on; a sandboxed one never does.
        if let (
            Some(lease),
            Some(
                crate::agent_launchers::AccountLimitsSink::Database(_)
                | crate::agent_launchers::AccountLimitsSink::HostViaDaemon { .. },
            ),
        ) = (
            self.launch_affinity.breakage_outbox_lease.as_ref(),
            self.launch_affinity
                .account_limits_recording
                .as_ref()
                .map(|recording| &recording.sink),
        ) {
            account_limits_env.extend(lease.wrapper_env());
        }

        let mut wrapper = tokio::process::Command::new(proxy_program);
        wrapper.args(proxy_args);
        if let Some(cwd) = prepared.as_std().get_current_dir() {
            wrapper.current_dir(cwd);
        }
        // The wrapper exports, so it gets the telemetry vendors' credentials the
        // launch withheld from its own environment, and removes them from the
        // agent it starts (`llm_api_proxy::otel`).
        wrapper.envs(crate::telemetry::withheld_vendor_credentials());
        for (key, value) in prepared.as_std().get_envs() {
            if let Some(value) = value {
                wrapper.env(key, value);
            } else {
                wrapper.env_remove(key);
            }
        }
        // NOTE: the env copy above is load-bearing beyond plain environment
        // propagation. A `Command` exposes getters for program/args/cwd/env but
        // NOT for its stdio, so rebuilding the command here silently drops any
        // stdin redirect the agent installed. Claude Code and Codex feed their
        // prompt on stdin in `--print`/non-interactive mode; on Unix that
        // redirect lives in an `sh -c '… < $file'` argv wrapper and survives the
        // rebuild, but on Windows it is a `Stdio::from(File)` on the command
        // itself and is lost. `ah_agents::prompt_stdin` therefore also records
        // the prompt file in the child ENV, which the copy above carries onto the
        // wrapper, and `run_prepared_command_and_exit` re-establishes the
        // redirect from it just before spawning.
        // @spec specs/LLM-Request-Capture.md
        if let Some(log_path) = ah_logging::get_current_log_file_path() {
            wrapper.env(ah_logging::AH_LOG_FILE_ENV, log_path);
        }
        // Carry the resolved secret-shielding env onto the wrapper so the proxy
        // subprocess sees the same `AH_SECRET_SHIELD_*` values used to build its
        // launch flags, even if the parent env was scrubbed in between.
        for (key, value) in &secret_shield_exports {
            if !crate::agent_launchers::SHIELD_VALUE_VARS.contains(&key.as_str()) {
                wrapper.env(key, value);
            }
        }
        for (key, value) in account_limits_env {
            wrapper.env(key, value);
        }
        wrapper.env("AH_REQUEST_CAPTURE_ACTIVE", "1");
        // Only now is it true that the agent's traffic is captured. (Capture
        // is never requested under `--no-monitoring`.)
        wrapper.env(
            "AH_MONITORING_CAPABILITIES",
            monitoring_capabilities_json(MonitoringProfile::Captured),
        );

        tracing::info!(
            agent = %agent.name(),
            notification_endpoint,
            "Executing agent through transparent request-capture wrapper"
        );

        Ok((wrapper, true, shield_secrets_file))
    }

    async fn exec_agent_with_optional_request_capture(
        &self,
        agent: &dyn AgentExecutor,
        agent_software: AgentSoftware,
        config: AgentLaunchConfig,
        extras_teardown_guard: Option<crate::agent::extensions_launch::ExtensionsTeardownGuard>,
        git_worktree: Option<PreparedWorkspace>,
    ) -> anyhow::Result<()> {
        let agent_home_cleanup = self
            .agent_home_session_cleanup_target(agent_software, &config.home_dir)
            .map(|home_dir| (agent_software, home_dir));
        // A host-home launch with a projected account must outlive its agent:
        // the agent's token refreshes are re-imported and the projection
        // home released once it exits (`host_home_projection`), so it never
        // takes the `exec` path below. Nor does a launch that registered its
        // own session row: it must outlive the agent to settle it.
        let holds_host_home_projection =
            !host_home_projection::homes_held_by_this_process().is_empty();
        // Nor does a launch in a Git worktree it prepared: it removes the
        // worktree once the agent has exited. Nor a Manager-feed launch
        // (FM-AREQ36): the capture check that refuses one without its feed
        // stage is in `prepare_agent_command_with_optional_request_capture`,
        // and a baseline exec'd past it would send its feed turns to the
        // model. Nor, for the same reason, a prefix-normalization launch
        // (FM-AREQ37). Nor one whose agent-config delivery ends with the agent.
        if !self.request_capture_should_wrap_agent(agent_software)
            && !extras_teardown_guard.as_ref().is_some_and(|g| g.must_outlive_agent())
            && self.remote_llm_proxy.is_none()
            && !holds_host_home_projection
            && self.adopted_session_row.is_none()
            && git_worktree.is_none()
            && self.required_proxy_stage_flag().is_none()
            // `--acp-stdio` adds its bridge flag to the prepared command.
            && !self.acp_stdio
        {
            // Raw `exec` replaces the process image, so the materialized Extension
            // artifacts must remain on disk for the agent to read them for the
            // whole session; there is no post-child point at which to tear them
            // down (this process becomes the agent). Teardown here is therefore
            // impossible without breaking the running session — the artifacts
            // live under the isolated home until it is reclaimed, matching the
            // agent-home cleanup which likewise does not run on the raw-exec
            // path. The spawn-wait-exit branch below DOES tear down explicitly.
            // On a successful `exec` the guard's `Drop` is bypassed (the process
            // is replaced), leaving the artifacts in place; only if `exec` errors
            // does the guard fall out of scope and tear down (a failed launch
            // should leave a clean tree).
            agent.exec(config).await?;
            unreachable!("exec() should replace the current process")
        }

        let (command, capture_wrapped, shield_secrets_file) = self
            .prepare_agent_command_with_optional_request_capture(agent, agent_software, config)
            .await?;
        // Not for `--acp-stdio`: its stdin is the caller's ACP stream, which
        // a re-made launch on another account cannot replay.
        let limit_rollover = if capture_wrapped && !self.acp_stdio {
            self.limit_rollover_watch(agent_software)?
        } else {
            None
        };

        Self::run_prepared_command_and_exit(
            command,
            if capture_wrapped {
                "transparent request-capture wrapper"
            } else {
                "agent command"
            },
            agent_home_cleanup,
            extras_teardown_guard,
            self.adopted_session_row.as_ref(),
            git_worktree,
            limit_rollover,
            shield_secrets_file,
        )
        .await
    }

    /// What this launch needs to be moved to the next account when its agent
    /// meets a usage limit at start (FC10, [`crate::agent::limit_rollover`]),
    /// or `None` when it is not moved: an account named with `--account` or
    /// no stored account, a remote-mode launch (the proxy host rolls over), an
    /// interactive launch, a launch that registered its own session row, one
    /// whose stdin the agent may have read (a pipe or a file, which a re-made
    /// launch could not give it again), or one whose capture wrapper records
    /// no limits (nothing would tell it).
    fn limit_rollover_watch(
        &self,
        agent_software: AgentSoftware,
    ) -> anyhow::Result<Option<crate::agent::limit_rollover::LimitRolloverWatch>> {
        if !self.launch_affinity.account_chosen
            || self.remote_llm_proxy.is_some()
            || self.adopted_session_row.is_some()
            || !self.launch_is_one_shot(agent_software)
            || !crate::agent::limit_rollover::stdin_can_be_replayed()
        {
            return Ok(None);
        }
        let (Some(recording), Some(database)) = (
            self.launch_affinity.account_limits_recording.as_ref(),
            self.launch_affinity.daemon_database.clone(),
        ) else {
            return Ok(None);
        };
        Ok(Some(crate::agent::limit_rollover::LimitRolloverWatch {
            agent: recording.agent,
            account: recording.account.clone(),
            database,
            attempt: self.launch_affinity.limit_rollover_attempt,
            launch_env: self.launch_affinity.launch_env.clone(),
            prompt_handoff: self.prompt_snapshot_handoff()?,
        }))
    }

    /// Resolve a usable Python interpreter name.
    /// Prefer `python`, fall back to `python3`. Honor `PYTHON` if set.
    #[allow(dead_code)] // Reserved for future use
    fn resolve_python_interpreter() -> anyhow::Result<String> {
        if let Ok(py) = std::env::var("PYTHON") {
            if !py.trim().is_empty() {
                return Ok(py);
            }
        }

        for candidate in ["python", "python3"] {
            let mut probe = std::process::Command::new(candidate);
            probe.arg("--version");
            if crate::tool_probe::probe_tool_succeeds(probe) {
                return Ok(candidate.to_string());
            }
        }

        Err(anyhow::anyhow!(
            "No Python interpreter found. Install Python or set $PYTHON"
        ))
    }

    /// Prepare an isolated workspace using the configured snapshot provider
    ///
    /// If the cwd is already in an isolated workspace (detected by path patterns like
    /// ~/.cache/ah/git-worktrees/), this function skips preparation and returns None.
    ///
    /// Returns the workspace together with the branch id `ah branch create`
    /// minted for it, which a path-preserving view of it is entered under.
    async fn prepare_isolated_workspace(
        &self,
    ) -> anyhow::Result<Option<(PreparedWorkspace, Option<String>)>> {
        let repo_path = if let Some(ref cwd) = self.cwd {
            cwd.clone()
        } else {
            std::env::current_dir().context("Failed to get current directory")?
        };

        if is_already_isolated_workspace(&repo_path) {
            tracing::info!(
                "Already in isolated workspace at {}, skipping workspace preparation",
                repo_path.display()
            );
            return Ok(None);
        }

        tracing::debug!(
            "Preparing isolated workspace for {:?} with mode {:?}",
            repo_path,
            self.working_copy
        );

        // Build the `ah branch create` command arguments (M17: supersedes the
        // removed `ah agent workspace prepare`).
        let ah_path =
            ah_full_path().map_err(|e| anyhow::anyhow!("Failed to get ah binary path: {}", e))?;
        let starting_point_repository = agent_starting_point_repository(self.cwd.as_deref());
        let create = cli_launcher_branch_create(
            self.working_copy,
            self.fs_snapshots,
            self.cwd.clone(),
            resolve_agent_starting_point(
                &self.from_snapshot,
                &self.starting_point,
                &starting_point_repository,
            ),
        );
        let mut cmd = Command::new(ah_path);
        cmd.args(create.args()).envs(create.env());

        tracing::debug!("Executing `ah branch create` command: {:?}", cmd);

        // Execute the command and capture output
        let output =
            cmd.reliable_output().context("Failed to execute `ah branch create` command")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow::anyhow!(
                "`ah branch create` command failed: {}",
                stderr.trim()
            ));
        }

        // Parse the JSON output
        let stdout = String::from_utf8(output.stdout)
            .context("Failed to parse `ah branch create` command output as UTF-8")?;

        let workspace_output: WorkspacePrepareOutput = serde_json::from_str(&stdout)
            .context("Failed to parse `ah branch create` JSON output")?;

        tracing::info!(
            "Successfully prepared workspace at: {} (mode: {}, provider: {})",
            workspace_output.exec_path.display(),
            workspace_output.working_copy,
            workspace_output.provider
        );

        // Convert the output back to PreparedWorkspace struct
        // Note: working_copy field uses kebab-case strings to match WorkingCopyMode::as_str()
        let working_copy = match workspace_output.working_copy.as_str() {
            "isolated" => WorkingCopyMode::Isolated,
            "cow-overlay" => WorkingCopyMode::CowOverlay,
            "worktree" => WorkingCopyMode::Worktree,
            "in-place" => WorkingCopyMode::InPlace,
            _ => {
                tracing::warn!(
                    "Unknown working copy mode '{}', defaulting to Isolated",
                    workspace_output.working_copy
                );
                WorkingCopyMode::Isolated
            }
        };

        let provider = match workspace_output.provider.as_str() {
            "auto" => ah_fs_snapshots::SnapshotProviderKind::Auto,
            "git" => ah_fs_snapshots::SnapshotProviderKind::Git,
            "zfs" => ah_fs_snapshots::SnapshotProviderKind::Zfs,
            "btrfs" => ah_fs_snapshots::SnapshotProviderKind::Btrfs,
            "agentharborfs" => ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs,
            "disable" => ah_fs_snapshots::SnapshotProviderKind::Disable,
            _ => {
                tracing::warn!(
                    "Unknown provider '{}', defaulting to Auto",
                    workspace_output.provider
                );
                ah_fs_snapshots::SnapshotProviderKind::Auto
            }
        };

        let workspace = PreparedWorkspace {
            exec_path: workspace_output.exec_path,
            working_copy,
            provider,
            cleanup_token: workspace_output.cleanup_token.unwrap_or_default(),
        };

        Ok(Some((workspace, workspace_output.branch_id)))
    }

    /// Settle where this launch runs, and return the workspace it prepared and
    /// therefore owns (and cleans up), if any.
    ///
    /// Three cases, in order:
    ///
    /// 1. **A branch** — `--branch`, or the branch an outer launcher already put
    ///    this process in (`AH_BRANCH_PATH`, when the working directory is inside
    ///    it). Nothing is prepared: `specs/CLI/snapshot.md` says a nested launch
    ///    "runs inside the same branch, and does **not** prepare a second nested
    ///    workspace". A clone is presented at the repository path, so the launch
    ///    enters that view first ([`Self::enter_branch_view`]).
    /// 2. **No workspace of its own** — `--working-copy in-place`, or a VM or
    ///    devcontainer whose guest prepares its own.
    /// 3. **A fresh workspace.** When the provider made a ZFS or Btrfs clone,
    ///    or on Linux an AgentHarborFS branch through the kernel transport
    ///    (FUSE), the launch re-runs itself inside the working copy's
    ///    path-preserving view — `specs/FS-Snapshots/FS-Snapshots-Overview.md`:
    ///    "Cow‑overlay: mount/bind so the agent sees the workspace at the
    ///    original repo path", and "Adaptations vs the legacy plan" for
    ///    AgentHarborFS — then settles a session row it registered from how
    ///    the re-run ended, removes the clone or branch and exits with the
    ///    re-run's status. Other workspaces (a Git worktree, an AgentHarborFS
    ///    interpose branch, any AgentHarborFS branch off Linux) are returned
    ///    and used where they are; an AgentHarborFS one is recorded first.
    ///
    /// The second value is a workspace an *outer* launch prepared and re-ran
    /// this one inside ([`hand_prepared_workspace_to_rerun`]): reported (the
    /// ACP `WorkspacePrepared` event), never cleaned up, and not used as the
    /// working directory — the re-run works at the repository path.
    async fn settle_launch_workspace(
        &mut self,
        attached: Option<crate::rest_branch_cmd::AttachedBranch>,
        delegated_scope: Option<&Path>,
    ) -> anyhow::Result<(Option<PreparedWorkspace>, Option<PreparedWorkspace>)> {
        use crate::branch_context::{BranchContext, BranchView, ENV_BRANCH_ID};

        let handed_over = take_handed_over_workspace_description();

        let repo_path = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir().context("Failed to get current directory")?,
        };

        let claimed = match attached {
            Some(attached) => Some((attached.branch_id, attached.view)),
            None => crate::branch_context::inherited_branch_view()
                .filter(|view| path_is_inside_entered_branch(&repo_path, view.visible_path()))
                .map(|view| {
                    let id = std::env::var(ENV_BRANCH_ID).unwrap_or_else(|_| "inherited".into());
                    (id, view)
                }),
        };
        if let Some((branch_id, view)) = claimed {
            self.enter_branch_view(&branch_id, &view, delegated_scope).await?;
            let handed_over = handed_over
                .and_then(|value| parse_handed_over_workspace(&value, view.provider_path()));
            return Ok((None, handed_over));
        }

        if self.working_copy == WorkingCopyMode::InPlace
            || self.skips_host_workspace_prep_for_remote_sandbox()
        {
            return Ok((None, None));
        }
        let Some((workspace, branch_id)) = self.prepare_isolated_workspace().await? else {
            return Ok((None, None));
        };
        // The transport an AgentHarborFS branch was made through, which
        // decides whether it is bound like a clone; `None` for every other
        // provider.
        let agentharborfs_transport = (workspace.provider
            == ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs)
            .then(|| self.agentharborfs_transport_of(&workspace));
        let provider = match workspace.provider {
            ah_fs_snapshots::SnapshotProviderKind::Zfs => "zfs",
            ah_fs_snapshots::SnapshotProviderKind::Btrfs => "btrfs",
            // On Linux a branch of the kernel transport's mount (FUSE) is a
            // working copy at another path, bound over the source path as a
            // clone is (`specs/FS-Snapshots/FS-Snapshots-Overview.md`,
            // "Adaptations vs the legacy plan").
            ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs
                if agentharborfs_transport.is_some_and(|transport| {
                    crate::run_sessions::agentharborfs_branch_is_bound_over_source(
                        transport,
                        std::env::consts::OS,
                    )
                }) =>
            {
                "agentharborfs"
            }
            // Any other AgentHarborFS branch (interpose, or any transport off
            // Linux) presents its own host-visible branch directory (the
            // daemon's interpose branch view, the FSKit, WinFsp or FUSE-T
            // mount), and the agent runs there; it is recorded so the
            // session's workspace tools run there too.
            ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs => {
                self.record_launch_workspace(
                    "agentharborfs",
                    &workspace,
                    branch_id.as_deref(),
                    None,
                )
                .await;
                return Ok((Some(workspace), None));
            }
            // Git worktrees are never bound; they keep running where they
            // were prepared.
            _ => return Ok((Some(workspace), None)),
        };
        let view = match crate::branch_context::plan_workspace_branch_view(
            &workspace.exec_path,
            &repo_path,
            provider,
        ) {
            Ok(view) => view,
            Err(error) => {
                cleanup_prepared_workspace_after_session(&workspace)
                    .await
                    .with_context(|| format!("{error:#}; failed to clean up the unusable view"))?;
                return Err(error);
            }
        };
        // The re-run enters the root view, but the agent starts where the user
        // launched it. This also covers launches without an explicit --cwd.
        self.cwd = Some(repo_path.clone());
        let BranchView::BoundOverSourcePath {
            exec_path,
            source_path,
        } = &view
        else {
            if agentharborfs_transport.is_some() {
                // Not bindable after all: the agent runs in the branch
                // directory, recorded as an unbound AgentHarborFS branch is.
                self.record_launch_workspace(provider, &workspace, branch_id.as_deref(), None)
                    .await;
            }
            return Ok((Some(workspace), None));
        };

        // The `ah branch` id, recorded as an AgentHarborFS branch's provider
        // metadata; the view's id falls back to the cleanup token.
        let recorded_branch_id = branch_id.clone();
        let branch_id = branch_id.unwrap_or_else(|| workspace.cleanup_token.clone());
        crate::branch_context::export_branch_env(&BranchContext {
            branch_id: &branch_id,
            branch_path: Some(source_path),
            provider_exec_path: Some(exec_path),
            provider,
            task_id: None,
        });
        tracing::info!(
            branch_id = %branch_id,
            clone = %exec_path.display(),
            repository = %source_path.display(),
            "running the agent launch inside the working copy's path-preserving view"
        );
        // Recorded before the agent starts (`specs/CLI/README.md` § "Session
        // Workspace Recording"): the row the launcher registered names the
        // source checkout and no provider, and the re-run, which only finds
        // itself inside a branch, prepares nothing it could record.
        self.record_launch_workspace(
            provider,
            &workspace,
            recorded_branch_id.as_deref(),
            Some((exec_path, source_path)),
        )
        .await;
        // The re-run sees a branch it did not prepare, and so would not know
        // the workspace exists; what it reports about it (the ACP
        // `WorkspacePrepared` event) is handed to it. Ownership is not: this
        // process removes the clone.
        hand_prepared_workspace_to_rerun(&workspace);
        // Held until this process exits: a second termination signal while the
        // leftovers are stopped or the clone is removed must not kill it
        // halfway (which would leave the clone held, or half removed). The
        // hold, not the stop-signal handling installed for a session row this
        // launch registers, acts on them — so that handling is taken over
        // first, whether or not the row was registered.
        let _launch_stop_signals = self.take_launch_stop_signals().await;
        let hold = crate::branch_context::hold_termination_signals();
        let rerun = self
            .rerun_in_bound_view(&branch_id, exec_path, source_path, delegated_scope, &hold)
            .await;
        // The re-run finds the row this launch registered already written and
        // adopts nothing, and this process ends below without returning to the
        // dispatch that would settle it: settled here, as soon as the run is
        // over. A re-run that never produced a status is an error the dispatch
        // settles `failed`.
        if let Ok(outcome) = &rerun {
            outcome.settle(self.adopted_session_row.as_ref()).await;
        }
        // This process prepared the clone (or AgentHarborFS branch), so it
        // removes it, however the re-run ended — a launch that could not
        // start must not leave a dataset or branch behind.
        // The re-run has returned only once nothing is left running in the
        // view, so the clone is no longer held by it.
        let cleanup = cleanup_prepared_workspace_after_session(&workspace).await;
        let ended =
            launch_status_after_workspace_cleanup(rerun.map(|outcome| outcome.status), cleanup)?;
        if let Some(cleanup_error) = &ended.unremoved_workspace {
            // The clone's ZFS intent was moved to `terminating` before the
            // delete was attempted, which is the resource reaper's authority
            // to retry it.
            tracing::warn!(
                error = %cleanup_error,
                clone = %workspace.exec_path.display(),
                "the launch's workspace could not be removed; left to the resource reaper"
            );
            // The user's report of the problem, not log noise: the
            // "CLI user interface output" escape hatch of
            // `specs/Logging-Guidelines.md`.
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!(
                    "warning: the workspace this launch prepared could not be removed and is \
                     left to the resource reaper: {cleanup_error}"
                );
            }
        }
        crate::agent::launch_wait::exit_like(ended.status)
    }

    /// The session row registered for this very launch, opened for writing:
    /// the recording launcher's (`AH_LAUNCH_SESSION_REGISTERED`), a detached
    /// launch's, or the one this launch adopted. An inherited `AH_SESSION_ID`
    /// may name an enclosing session, whose workspace this is not. `None`
    /// without such a row (a bare `--no-record` launch): `workspace` is then
    /// not recorded.
    async fn launch_registered_runs(
        &self,
        workspace: &Path,
    ) -> Option<crate::run_sessions::RunSessions> {
        let session_id = self
            .adopted_session_row
            .as_ref()
            .map(|row| row.session_id.clone())
            .or_else(crate::detach::detached_child_session_id)
            .or_else(crate::session_priority::launch_registered_session_id);
        let Some(session_id) = session_id else {
            tracing::debug!(
                workspace = %workspace.display(),
                "no session row was registered for this launch; its workspace is not recorded"
            );
            return None;
        };
        crate::run_sessions::RunSessions::open(&session_id).await
    }

    /// Make sure this process runs inside `view`, re-running the launch inside
    /// it when it does not — and then ending as the re-run did, with the
    /// session row this launch registered settled from how it ended
    /// ([`crate::agent::launch_wait::RerunOutcome`]).
    ///
    /// Whether this process is inside is decided by
    /// `crate::branch_context::claim_presence` — the repository path and the
    /// clone are the same directory, or they are not; a branch at its provider
    /// path is the directory its launcher fingerprinted, or it is not — never
    /// by the branch variables alone, which a process outside the view
    /// inherits too. A launch that cannot tell refuses: running with workspace
    /// preparation skipped on what may be the source tree is exactly the hole
    /// this check closes.
    async fn enter_branch_view(
        &self,
        branch_id: &str,
        view: &crate::branch_context::BranchView,
        delegated_scope: Option<&Path>,
    ) -> anyhow::Result<()> {
        use crate::branch_context::{BranchView, ViewPresence};

        match crate::branch_context::claim_presence(view) {
            ViewPresence::Inside => {
                tracing::info!(
                    branch_id,
                    path = %view.visible_path().display(),
                    "running inside the branch's working copy"
                );
                Ok(())
            }
            ViewPresence::Outside => {
                let BranchView::BoundOverSourcePath {
                    exec_path,
                    source_path,
                } = view
                else {
                    unreachable!("a branch at its provider path is never reported outside");
                };
                let _launch_stop_signals = self.take_launch_stop_signals().await;
                let hold = crate::branch_context::hold_termination_signals();
                let outcome = self
                    .rerun_in_bound_view(branch_id, exec_path, source_path, delegated_scope, &hold)
                    .await?;
                // The re-run finds the row already written and adopts nothing.
                outcome.settle(self.adopted_session_row.as_ref()).await;
                crate::agent::launch_wait::exit_like(outcome.status)
            }
            ViewPresence::Unverifiable(reason) => anyhow::bail!(
                "refusing to launch in branch {branch_id}: cannot confirm that {} is the \
                 branch's working copy {} and not the source tree it was cloned from ({reason}). \
                 Launch from the branch's view (`ah branch exec {branch_id} -- …`) or from \
                 outside any sandbox",
                view.visible_path().display(),
                view.provider_path().display()
            ),
        }
    }

    /// Re-run this launch inside the branch's path-preserving view and
    /// return how the re-run ended
    /// (`crate::branch_context::reexec_in_bound_view`).
    ///
    /// Three things are settled for the re-run first:
    ///
    /// - the delegated cgroup scope this process already holds is handed over,
    ///   so the re-run does not relaunch into a second one;
    /// - a relative `--cwd` is passed on absolute ([`rerun_arguments`]): the
    ///   re-run starts at the repository path, where the relative name would
    ///   resolve somewhere else, and the re-run would not see itself inside
    ///   the branch;
    /// - the launched agent's configuration and credential directories exist
    ///   on the host ([`ensure_agent_live_directories`]), so that the view
    ///   carries them and a first login inside the branch writes where the
    ///   host reads it.
    async fn rerun_in_bound_view(
        &self,
        branch_id: &str,
        exec_path: &Path,
        source_path: &Path,
        delegated_scope: Option<&Path>,
        hold: &crate::branch_context::TerminationHold,
    ) -> anyhow::Result<crate::agent::launch_wait::RerunOutcome> {
        #[cfg(target_os = "linux")]
        if let Some(root) = delegated_scope {
            crate::sandbox::hand_delegated_scope_to_rerun(root)?;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = delegated_scope;
        if let Some(executor) = local_agent_executor(self.agent) {
            ensure_agent_live_directories(executor.as_ref());
        }
        // The re-run delivers the prompt this launch already assembled
        // (`super::prompt_assembly::PROMPT_SNAPSHOT_HANDOFF_ENV`), which it
        // consumes before it starts anything; set here, as
        // `reexec_in_bound_view` sets its own context, because this process
        // starts nothing else before it exits with the re-run's status.
        if let Some((key, value)) = self.prompt_snapshot_handoff()? {
            std::env::set_var(key, value);
        }
        let args = rerun_arguments(std::env::args_os().skip(1).collect(), self.cwd.as_deref());
        crate::branch_context::reexec_in_bound_view(branch_id, exec_path, source_path, args, hold)
            .await
    }

    fn skips_host_workspace_prep_for_remote_sandbox(&self) -> bool {
        self.sandboxed_in_guest()
    }

    /// Take over the stop-signal handling this launch installed before it
    /// registered its own session row ([`Self::launch_stop_signals`]), whether
    /// or not the registration succeeded, before this process re-runs itself:
    /// the re-run's handling (a branch view's termination hold, the sandbox
    /// relaunch's scope stop) acts on stop signals from then on. Held, the
    /// handling only keeps this process from dying by them. `None` when there
    /// is none, or it was taken already.
    pub(crate) async fn take_launch_stop_signals(
        &self,
    ) -> Option<crate::agent::launch_wait::TakenStopSignals> {
        match self.launch_stop_signals.as_ref() {
            Some(stop_signals) => stop_signals.take().await,
            None => None,
        }
    }

    /// Take over the stop-signal handling of a row this launch registered
    /// ([`Self::take_launch_stop_signals`]) and release it as the launch
    /// hands execution to its agent: from then on the launcher responds to a
    /// stop signal as the arm does without that handling
    /// (`crate::agent::launch_wait::HandedOver::release`). `restore_prior`
    /// gives each signal back the default action it had before the handling
    /// was installed; an arm that registers stop signals through
    /// `signal-hook-registry` afterwards must pass `false` (see the hazard
    /// there). A stop signal that reached the launch before the release and
    /// was not acted on ends the launch as one before the spawn does, with
    /// the row settled as the signal reads
    /// (`crate::agent::launch_wait::stop_before_spawn`).
    pub(crate) async fn release_launch_stop_signals(&self, restore_prior: bool) {
        let taken = self.take_launch_stop_signals().await;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(received) = taken.and_then(|taken| taken.release(restore_prior)) {
            crate::agent::launch_wait::stop_before_spawn(
                self.adopted_session_row.as_ref(),
                received,
            )
            .await;
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = (taken, restore_prior);
    }

    /// The delegated cgroup root a local sandbox runs under
    /// (`crate::sandbox::acquire_delegated_scope`). Outside a delegated scope
    /// this process relaunches itself into one and ends as the relaunch did
    /// — so a launch that registered its own session row settles it here
    /// first: the relaunched process finds the row already written and does
    /// not adopt it, and nothing after this process's exit would settle it
    /// (it used to be left `running`). The launch's stop signals, handled
    /// since before the row was written, are taken over for the relaunch
    /// (row or no row: [`Self::take_launch_stop_signals`]): one stops the
    /// whole scope and settles the row `stopped`.
    #[cfg(target_os = "linux")]
    async fn acquire_delegated_cgroup_root(&self) -> anyhow::Result<PathBuf> {
        let mut taken = if crate::sandbox::relaunches_into_delegated_scope() {
            self.take_launch_stop_signals().await
        } else {
            None
        };
        // A relaunch into the scope re-runs this launch from its argv; the
        // prompt assembled in `validate_args` is handed to it, so the re-run
        // delivers that one assembly instead of running every prompt program
        // a second time.
        let handoff = self.prompt_snapshot_handoff()?;
        match crate::sandbox::acquire_delegated_scope(
            taken.as_mut().map(|taken| &mut taken.signals),
            handoff.as_slice(),
        )? {
            crate::sandbox::DelegatedScope::Entered(root) => Ok(root),
            crate::sandbox::DelegatedScope::Relaunched(end) => {
                tracing::info!(ended = ?end.ended, "the launch relaunched into a delegated scope ended");
                end.outcome().settle(self.adopted_session_row.as_ref()).await;
                end.exit()
            }
        }
    }

    /// The execution target this invocation dispatches to.
    ///
    /// `run()` branches on exactly this value, so a test that pins this pins
    /// the real dispatch decision without booting anything.
    pub(crate) fn execution_target(&self) -> ExecutionTarget {
        ExecutionTarget::resolve(self.sandbox_kind())
    }

    /// How the devcontainer or VM guest this launch runs the agent in
    /// reaches this host's loopback, where a remote-mode launch's guest relay
    /// listens (RLP-AREQ5, decision Q63); `None` for an agent on this host.
    pub(crate) fn guest_network(&self) -> Option<super::remote_llm_proxy::guest::GuestNetwork> {
        guest_network_for(self.execution_target(), &self.vm_orchestrator)
    }

    /// The execution-target-specific selectors carried by this invocation.
    fn execution_target_selectors(&self) -> ExecutionTargetSelectors<'_> {
        ExecutionTargetSelectors {
            vm_orchestrator: self.vm_orchestrator.as_str(),
            vm_guest_os: self.vm_guest_os.as_str(),
            vm_name: self.vm_name.as_deref(),
            starting_point: self.starting_point.as_ref(),
        }
    }

    fn cwd_for_vm_session_rest(&self, image_workdir: Option<&str>) -> Option<String> {
        self.cwd_for_vm_session_rest_with_sources(
            std::env::var(VM_SESSION_GUEST_CWD_ENV).ok().as_deref(),
            image_workdir,
        )
    }

    fn cwd_for_vm_session_rest_with_sources(
        &self,
        guest_cwd_override: Option<&str>,
        image_workdir: Option<&str>,
    ) -> Option<String> {
        if self.skips_host_workspace_prep_for_remote_sandbox() {
            // The host path may be from a different OS/filesystem than the
            // guest. VM/devcontainer provisioning owns the workspace path
            // inside the guest, so the REST launch request uses an explicit
            // guest path when one is known and otherwise lets the guest pick
            // its own default.
            return clean_guest_cwd(guest_cwd_override).or_else(|| clean_guest_cwd(image_workdir));
        }
        self.cwd.as_ref().map(|p| p.display().to_string())
    }

    fn vm_recipe_guest_workdir(&self, start_dir: &Path) -> Option<String> {
        if self.sandbox_kind() != ah_domain_types::sandbox::SandboxKind::Vm {
            return None;
        }
        let recipe_path = match discover_linux_vm_recipe(start_dir) {
            Ok(path) => path,
            Err(error) => {
                tracing::debug!(
                    error = %error,
                    start_dir = %start_dir.display(),
                    "VM session guest cwd: no Linux VM recipe available"
                );
                return None;
            }
        };
        match Self::vm_recipe_guest_workdir_from_recipe(&recipe_path) {
            Ok(workdir) => workdir,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    recipe = %recipe_path.display(),
                    "VM session guest cwd: failed to read Linux VM recipe"
                );
                None
            }
        }
    }

    fn vm_recipe_guest_workdir_from_recipe(recipe_path: &Path) -> anyhow::Result<Option<String>> {
        let text = fs::read_to_string(recipe_path)
            .with_context(|| format!("read recipe {}", recipe_path.display()))?;
        let recipe = ah_vm_recipe::Recipe::from_str(&text)
            .with_context(|| format!("parse recipe {}", recipe_path.display()))?;
        let stage_build_root = recipe
            .execution_stages()
            .into_iter()
            .find_map(|stage| stage.env.0.get("AH_PROJECT_BUILD_ROOT"));
        let output_build_root = recipe.output.env.0.get("AH_PROJECT_BUILD_ROOT");
        Ok(stage_build_root
            .or(output_build_root)
            .and_then(|value| clean_guest_cwd(Some(value))))
    }

    fn vm_session_runtime_env(&self, start_dir: &Path) -> BTreeMap<String, String> {
        let recipe_path = match self.sandbox_kind() {
            ah_domain_types::sandbox::SandboxKind::Vm => discover_linux_vm_recipe(start_dir),
            ah_domain_types::sandbox::SandboxKind::Devcontainer => {
                discover_devcontainer_recipe(start_dir)
            }
            ah_domain_types::sandbox::SandboxKind::Disabled
            | ah_domain_types::sandbox::SandboxKind::Local => return BTreeMap::new(),
        };
        let Ok(recipe_path) = recipe_path else {
            return BTreeMap::new();
        };
        match Self::vm_session_runtime_env_from_recipe(&recipe_path) {
            Ok(env) => env,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    recipe = %recipe_path.display(),
                    "VM session runtime env: failed to read project recipe"
                );
                BTreeMap::new()
            }
        }
    }

    fn vm_session_runtime_env_from_recipe(
        recipe_path: &Path,
    ) -> anyhow::Result<BTreeMap<String, String>> {
        let text = fs::read_to_string(recipe_path)
            .with_context(|| format!("read recipe {}", recipe_path.display()))?;
        let recipe = ah_vm_recipe::Recipe::from_str(&text)
            .with_context(|| format!("parse recipe {}", recipe_path.display()))?;
        Ok(recipe.output.env.0)
    }

    fn devcontainer_image_workdir(&self, image_ref: &str) -> Option<String> {
        if self.sandbox_kind() != ah_domain_types::sandbox::SandboxKind::Devcontainer {
            return None;
        }
        let runtime = if which::which("docker").is_ok() {
            "docker"
        } else if which::which("podman").is_ok() {
            "podman"
        } else {
            return None;
        };
        let output = Command::new(runtime)
            .args([
                "image",
                "inspect",
                "--format",
                "{{.Config.WorkingDir}}",
                image_ref,
            ])
            .reliable_output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let workdir = String::from_utf8_lossy(&output.stdout);
        clean_guest_cwd(Some(workdir.as_ref()))
    }

    fn collect_output_file_wire_path(path: &Path) -> anyhow::Result<String> {
        if path.as_os_str().is_empty() || path.is_absolute() {
            anyhow::bail!(
                "collected output file path '{}' must be a non-empty relative path",
                path.display()
            );
        }

        let mut parts = Vec::new();
        for component in path.components() {
            match component {
                Component::Normal(part) => {
                    let part = part.to_str().ok_or_else(|| {
                        anyhow::anyhow!(
                            "collected output file path '{}' must be valid UTF-8",
                            path.display()
                        )
                    })?;
                    if part.contains('\0') || part.contains('\\') {
                        anyhow::bail!(
                            "collected output file path '{}' must be a relative POSIX path",
                            path.display()
                        );
                    }
                    parts.push(part.to_string());
                }
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    anyhow::bail!(
                        "collected output file path '{}' must stay inside the agent workspace",
                        path.display()
                    );
                }
            }
        }

        if parts.is_empty() {
            anyhow::bail!("collected output file path must name a file");
        }

        Ok(parts.join("/"))
    }

    pub(crate) fn collect_output_files_as_wire_paths(&self) -> anyhow::Result<Vec<String>> {
        self.collect_output_files
            .iter()
            .map(|path| Self::collect_output_file_wire_path(path))
            .collect()
    }

    async fn persist_collected_output_files(
        &self,
        output_files: &[AgentOutputFile],
    ) -> anyhow::Result<()> {
        if output_files.is_empty() {
            return Ok(());
        }

        let base = match self.cwd.as_ref() {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir().context("failed to resolve current directory")?,
        };
        let base = tokio::fs::canonicalize(&base)
            .await
            .with_context(|| format!("failed to canonicalize cwd '{}'", base.display()))?;

        for output_file in output_files {
            let relative = match Self::collect_output_file_wire_path(Path::new(&output_file.path)) {
                Ok(relative) => PathBuf::from(relative),
                Err(err) => {
                    tracing::warn!(
                        path = %output_file.path,
                        error = %err,
                        "SC33: remote executor returned invalid collected output file path"
                    );
                    continue;
                }
            };
            if let Some(error) = output_file.error.as_deref() {
                tracing::warn!(
                    path = %relative.display(),
                    error = %error,
                    "SC33: remote executor could not collect output file"
                );
                continue;
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(output_file.content_base64.as_bytes())
                .with_context(|| {
                    format!(
                        "remote executor returned invalid base64 for output file '{}'",
                        output_file.path
                    )
                })?;
            let target = base.join(&relative);
            Self::ensure_collected_output_parent_dir(&base, &relative).await?;
            Self::write_collected_output_file(target.clone(), bytes).await?;
            tracing::info!(
                path = %target.display(),
                "SC33: persisted collected remote output file"
            );
        }

        Ok(())
    }

    async fn ensure_collected_output_parent_dir(
        base: &Path,
        relative: &Path,
    ) -> anyhow::Result<()> {
        let parent = relative.parent().unwrap_or_else(|| Path::new(""));
        let mut current = base.to_path_buf();

        for component in parent.components() {
            let Component::Normal(part) = component else {
                anyhow::bail!(
                    "collected output parent '{}' must stay inside '{}'",
                    relative.display(),
                    base.display()
                );
            };
            current.push(part);

            match tokio::fs::symlink_metadata(&current).await {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink() {
                        anyhow::bail!(
                            "refusing to write collected output through symlinked directory '{}'",
                            current.display()
                        );
                    }
                    if !metadata.is_dir() {
                        anyhow::bail!(
                            "collected output parent '{}' is not a directory",
                            current.display()
                        );
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    match tokio::fs::create_dir(&current).await {
                        Ok(()) => {}
                        Err(create_err)
                            if create_err.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(create_err) => {
                            return Err(create_err).with_context(|| {
                                format!(
                                    "failed to create collected output directory '{}'",
                                    current.display()
                                )
                            });
                        }
                    }
                    let metadata =
                        tokio::fs::symlink_metadata(&current).await.with_context(|| {
                            format!(
                                "failed to inspect collected output directory '{}'",
                                current.display()
                            )
                        })?;
                    if metadata.file_type().is_symlink() || !metadata.is_dir() {
                        anyhow::bail!(
                            "refusing to write collected output through non-directory '{}'",
                            current.display()
                        );
                    }
                }
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!(
                            "failed to inspect collected output directory '{}'",
                            current.display()
                        )
                    });
                }
            }

            let canonical = tokio::fs::canonicalize(&current).await.with_context(|| {
                format!(
                    "failed to canonicalize collected output directory '{}'",
                    current.display()
                )
            })?;
            if !canonical.starts_with(base) {
                anyhow::bail!(
                    "refusing to write collected output outside cwd: '{}' resolved to '{}'",
                    current.display(),
                    canonical.display()
                );
            }
        }

        Ok(())
    }

    async fn write_collected_output_file(target: PathBuf, bytes: Vec<u8>) -> anyhow::Result<()> {
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            if let Ok(metadata) = fs::symlink_metadata(&target) {
                if metadata.file_type().is_symlink() {
                    anyhow::bail!(
                        "refusing to overwrite symlinked collected output '{}'",
                        target.display()
                    );
                }
                if metadata.is_dir() {
                    anyhow::bail!(
                        "refusing to overwrite collected output directory '{}'",
                        target.display()
                    );
                }
            }

            #[cfg(unix)]
            use std::os::unix::fs::OpenOptionsExt as _;

            let mut options = fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                options.custom_flags(libc::O_NOFOLLOW);
            }

            let mut file = options.open(&target).with_context(|| {
                format!("failed to open collected output '{}'", target.display())
            })?;
            use std::io::Write as _;
            file.write_all(&bytes).with_context(|| {
                format!("failed to write collected output '{}'", target.display())
            })?;
            Ok(())
        })
        .await
        .context("collected output writer task panicked")?
    }

    async fn persist_vm_session_launch_output_files(
        &self,
        response: &vm_provisioning::VmSessionLaunchRestResponse,
    ) -> anyhow::Result<()> {
        self.persist_collected_output_files(&response.output_files).await
    }

    // ---------------------------------------------------------------------
    // Remote Mode M1: Direct API Server dispatch (`--api-base-url`).
    //
    // When the operator names a Direct API base URL, `ah agent start` is a thin
    // REST client (`specs/Remote-Mode.md` §4): it creates the task/session on
    // that remote server and returns, WITHOUT preparing a local workspace,
    // launching a local/VM executor, or auto-daemonizing. This reuses the exact
    // M1 endpoint-selection plumbing (`rest_cli::direct_api_base_url_for` — the
    // same source `resolve_target_endpoint`'s `DirectRemote` arm reads) that
    // `ah session attach` and the REST list commands use, rather than a parallel
    // mechanism.
    // ---------------------------------------------------------------------

    /// The Direct API base URL for this invocation, if one is selected.
    ///
    /// Reuses [`crate::rest_cli::direct_api_base_url_for`], which honours the
    /// same precedence as the M1 resolver's [`TargetEndpoint::DirectRemote`]
    /// arm: the `--api-base-url` flag (re-exported to `AH_API_BASE_URL` at
    /// startup in `main.rs`) wins, then the `AH_API_BASE_URL` environment
    /// variable. `None` means this is an ordinary local/VM launch.
    pub(crate) fn direct_remote_base_url(&self) -> Option<String> {
        // `--api-base-url` wins over every other target source
        // (Remote-Mode.md §4); `--server <NAME|URL>` (Self-Hosted-Fleet.md
        // §3.5) names the server otherwise. Either way this launch is a thin
        // REST client of that server. The launchers decide by the same rule,
        // which keeps a recorded launch here.
        crate::common_agent_flags::launch_server_target(self.no_record, self.server.as_deref())
    }

    /// `--priority` for the **`ah agent start` command** run locally: resolve
    /// and validate the level (`--priority` > `AH_PRIORITY` >
    /// `[inbox] default-priority`), store it where this launch's session record
    /// is, and say so when nothing can store it.
    ///
    /// Called by the command's dispatch, not by [`Self::run`], because `run` is
    /// also how the launchers (`ah <agent>`, `ah session new`) run their agent
    /// in-process, and they resolve the level — and register the session row
    /// that stores it — themselves (`crate::agent_launchers`).
    ///
    /// * A Direct API launch resolves and sends the level on its request
    ///   ([`Self::build_direct_remote_task_request`]); nothing to do here.
    /// * Otherwise the launch acts on the same answer the launchers' unrecorded
    ///   launches do (`crate::session_priority::settle_unrecorded_launch_priority`):
    ///   with a task-manager socket the record belongs to the socket's owner (a
    ///   local task manager, the daemon's executor), except that under a bare
    ///   `ah agent record` reporting to the local daemon, with no row yet, this
    ///   launch registers the row with its level; without a socket nothing can
    ///   list the session and a level some layer set is reported as not stored.
    ///
    /// Returns the row this launch registered, for the dispatch to settle when
    /// the launch returns, with the stop-signal handling installed for it
    /// ([`crate::session_priority::LaunchAdoption::hand_to`]). An invalid
    /// level in any layer is an error either way, before any side effect.
    pub async fn settle_local_session_priority(
        &self,
    ) -> anyhow::Result<crate::session_priority::LaunchAdoption> {
        if self.direct_remote_base_url().is_some() {
            return Ok(crate::session_priority::LaunchAdoption::default());
        }
        let config =
            crate::config::load_config(self.cwd.as_ref().and_then(|cwd| cwd.to_str()), None, None)?;
        let resolved = crate::session_priority::resolve_session_priority_with_source_from_config(
            self.priority,
            &config,
        )?;
        // The session's consent to the Manager (FM-AREQ8), recorded on the
        // row this launch registers when nothing registered one for it.
        let manager = crate::auto_answer::resolve_launch_manager_request(
            self.auto_answer.clone(),
            self.auto_answer_timing,
            self.task_executor,
            &config,
        )?;
        let launch = || crate::detach::LaunchSession {
            unit: "agent start",
            summary: crate::agent_launchers::detach_summary(
                self.prompt.as_deref(),
                None,
                self.agent.cli_arg(),
            ),
            repo_root: self.cwd.clone().or_else(|| std::env::current_dir().ok()),
            agent: Some(self.agent),
            branch: self.branch.clone(),
            continuous_snapshots: self.recorded_continuous_snapshots(),
            priority: resolved.level,
            description: self.description.clone(),
            // `ah agent start` takes no `--name`. A launcher's name travels on
            // the `LaunchSession` it registers itself
            // (`crate::agent_launchers::AgentLaunch`), never through these
            // arguments.
            name: None,
            manager: manager.clone(),
        };
        crate::session_priority::settle_unrecorded_launch_priority(
            &resolved,
            self.task_manager_socket.as_deref(),
            launch,
            "`ah agent start` without a task manager creates no session record that a session \
             list, the inbox or `ah session priority` can see; launch with `ah session new`, \
             `ah <agent>` or `ah task` to give the session a priority",
        )
        .await
    }

    // ---------------------------------------------------------------------
    // `--role <name>` (M8) and prompt assembly (Enabled-Practices EP2):
    // `super::prompt_assembly` resolves the session's `PromptSnapshot`.
    // ---------------------------------------------------------------------

    /// Prepend a pending role preamble to `text`, **taking** it so the role is
    /// stated once rather than on every turn.
    ///
    /// A free-standing rule rather than two lines inside the ACP dispatch loop,
    /// because that loop is three hundred lines of `tokio::select!` inside a
    /// method that needs a live agent to reach: mutating the prepend there, and
    /// mutating the `take()` to a `clone()`, each killed nothing. Here both are
    /// one assertion.
    pub(crate) fn prepend_role_preamble(preamble: &mut Option<String>, text: &str) -> String {
        match preamble.take() {
            Some(preamble) => format!("{preamble}\n\n{text}"),
            None => text.to_string(),
        }
    }

    /// The role prompt an **empty start** has to deliver with its first
    /// follow-up, because it had no initial turn to prepend to and its agent
    /// has no system-prompt channel.
    ///
    /// `None` whenever the role was already delivered at launch (an appended or
    /// replaced system prompt), whenever there was an initial prompt to prepend
    /// to, or whenever no role was selected. So the preamble rides exactly the
    /// turn the specification calls "the initial user turn" — which for a
    /// session started empty is the first thing anybody says to it.
    /// Whether the launch's prompt is composed into a first turn with the
    /// session's role and task fragments: a fresh launch and a seeded one
    /// (`--seed-from`, whose seed carries only the parent's history), not a
    /// continuation, whose restored session already holds its first turn.
    pub(crate) fn composes_first_turn(&self) -> bool {
        self.resume_session_file.is_none() || self.seed_dir.is_some()
    }

    /// The first user turn of this launch when its prompt is to be typed
    /// into the agent later, as a user message of its own
    /// (`specs/Configuration.md` § "The launch prompt of an `assembly`
    /// launch"): the turn `config` composed, without the prompt. `Some` only
    /// for an interactive launch (not `one_shot`: a headless run has no
    /// session to type into) that composes a first turn from a prompt the
    /// user gave (a fresh or seeded launch; not a continuation, and not an
    /// empty start, whose preamble rides its first follow-up), of an agent
    /// the session's system text has no channel on (`assembly`), with text
    /// in front of the prompt. Whether the agent's turn boundary can be
    /// observed, and whether a recorder takes the prompt, is decided by the
    /// caller.
    ///
    /// # Errors
    ///
    /// A prompt snapshot whose recorded delivery is unknown.
    pub(crate) fn first_turn_before_typed_launch_prompt(
        &self,
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        one_shot: bool,
    ) -> anyhow::Result<Option<String>> {
        if one_shot || !self.composes_first_turn() {
            return Ok(None);
        }
        let (Some(typed), Some(composed)) = (self.prompt.as_deref(), config.prompt.as_deref())
        else {
            return Ok(None);
        };
        let has_channel = match self.resolve_prompt_snapshot()? {
            Some(snapshot) => {
                snapshot.delivery_for(agent)?
                    != ah_prompt_assembly::role::RolePromptDelivery::Assembly
            }
            None => agent.supports_append_system_prompt() || agent.supports_replace_system_prompt(),
        };
        if has_channel {
            return Ok(None);
        }
        Ok(first_turn_without_launch_prompt(composed, typed))
    }

    /// Remove a seeded launch's seed directory ([`Self::seed_dir`]) once its
    /// adapter has carried the seed: the directory is in the working
    /// directory the agent works in, and the agent's own session is now in
    /// its home. A failure is logged; the launcher removes it again when the
    /// launch ends.
    fn remove_carried_seed(&self) {
        let Some(dir) = self.seed_dir.as_deref().filter(|dir| dir.exists()) else {
            return;
        };
        if let Err(error) = std::fs::remove_dir_all(dir) {
            tracing::warn!(dir = %dir.display(), "could not remove the carried seed: {error}");
        }
    }

    pub(crate) fn role_preamble_for_first_follow_up(&self) -> anyhow::Result<Option<String>> {
        if self.prompt.is_some() || self.resume_session_file.is_some() {
            return Ok(None);
        }
        let snapshot = self.resolve_prompt_snapshot()?;
        let preamble = match &snapshot {
            Some(snapshot) => snapshot.first_turn_preamble_for(self.agent)?,
            None => None,
        };
        // The notification section rides with the system text it belongs
        // after (ANC-AREQ4), when the launch had no initial turn to carry it.
        Ok(match (&self.notification_section_follow_up, preamble) {
            (Some(section), Some(preamble)) => {
                Some(super::notification_prompt::insert_after_system_text(
                    &preamble,
                    snapshot.as_ref().map_or("", |snapshot| snapshot.system_text.as_str()),
                    section,
                ))
            }
            (Some(section), None) => Some(section.clone()),
            (None, preamble) => preamble,
        })
    }

    /// Deliver the session prompt's notification section for `tier`
    /// (ANC-AREQ4; [`super::notification_prompt`]) on the channel the
    /// session's system text travels on. A `none` session gets none.
    ///
    /// # Errors
    ///
    /// A section that cannot be loaded, and a prompt snapshot whose recorded
    /// delivery is unknown.
    pub(crate) fn deliver_notification_section(
        &mut self,
        config: &mut AgentLaunchConfig,
        tier: ah_agents::notification_capability::NotificationTier,
    ) -> anyhow::Result<()> {
        use super::notification_prompt::{SectionDelivery, deliver_section, load_section};
        // A provider-session adapter's agent cannot reach Agent Harbor's
        // notification readers: no section (Claude-Code-Web.md § "Prompts
        // and the sandbox").
        if self.provider_session_adapter() {
            return Ok(());
        }
        let Some(section) = load_section(&self.ah_lib, tier)? else {
            tracing::info!(
                component = "ah-cli",
                operation = "notification_prompt",
                tier = tier.as_str(),
                "no notification reader reaches the session, so its prompt has no notification \
                 section"
            );
            return Ok(());
        };
        let snapshot = self.resolve_prompt_snapshot()?;
        let delivery = deliver_section(
            config,
            self.agent,
            snapshot.as_ref(),
            self.resume_session_file.is_some(),
            &section,
        )?;
        if delivery == SectionDelivery::FirstFollowUp {
            self.notification_section_follow_up = Some(section);
        }
        tracing::info!(
            component = "ah-cli",
            operation = "notification_prompt",
            tier = tier.as_str(),
            delivery = ?delivery,
            "the session prompt carries the notification section of its tier"
        );
        Ok(())
    }

    /// Resolve the model string for the remote `AgentChoice`.
    ///
    /// Mirrors the agent-specific model precedence used on the local launch
    /// path in [`Self::build_agent_config`] (`--<agent>-model` beats `--model`);
    /// falls back to the sentinel `"default"` the REST contract expects when no
    /// model flag is supplied, so the remote server keeps the agent's own
    /// default rather than being pinned to an invented model.
    fn direct_remote_model(&self, agent_software: AgentSoftware) -> String {
        let model = match agent_software {
            AgentSoftware::Codex => self.codex_model.clone().or_else(|| self.model.clone()),
            AgentSoftware::Claude => self.claude_model.clone().or_else(|| self.model.clone()),
            AgentSoftware::Copilot => self.copilot_model.clone().or_else(|| self.model.clone()),
            AgentSoftware::Gemini => self.gemini_model.clone().or_else(|| self.model.clone()),
            AgentSoftware::Grok => self.grok_model.clone().or_else(|| self.model.clone()),
            AgentSoftware::Muse => self.muse_model.clone().or_else(|| self.model.clone()),
            AgentSoftware::Zcode => self.zcode_model.clone().or_else(|| self.model.clone()),
            AgentSoftware::MinimaxCode => {
                self.minimax_code_model.clone().or_else(|| self.model.clone())
            }
            _ => self.model.clone(),
        };
        model.unwrap_or_else(|| "default".to_string())
    }

    /// `--label k=v` values as the request's label map.
    ///
    /// Strict: a value without `=`, an empty key, a key with whitespace or
    /// control characters, and one key given two different values are refused
    /// with the syntax. Keys in a namespace the server writes or polices are
    /// refused here too (`ah.manager.*`, `ah.workspace.*`, `ah.launch.*`,
    /// `agentHarbor*`, any case): the server would refuse them, and a worker
    /// launch is the wrong place to learn that late. The dedicated flags
    /// (`--executor`, `--role`, ...) set the labels those namespaces mean.
    pub(crate) fn parse_launch_labels(
        labels: &[String],
    ) -> anyhow::Result<std::collections::HashMap<String, String>> {
        let mut parsed = std::collections::HashMap::new();
        for label in labels {
            let Some((key, value)) = label.split_once('=') else {
                anyhow::bail!("Invalid label '{label}'. Use k=v syntax.");
            };
            if key.is_empty() || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
                anyhow::bail!(
                    "Invalid label '{label}'. Use k=v syntax: the key is non-empty and has no \
                     whitespace."
                );
            }
            let lower = key.to_ascii_lowercase();
            if lower.starts_with("ah.manager.")
                || lower.starts_with("ah.workspace.")
                || lower.starts_with("ah.launch.")
                || lower.starts_with("agentharbor")
            {
                anyhow::bail!(
                    "label '{key}' is in a namespace the server owns (ah.manager.*, \
                     ah.workspace.*, ah.launch.*, agentHarbor*) and cannot be set with --label; \
                     use the launch flag that means it (--executor, --role, ...)"
                );
            }
            if let Some(previous) = parsed.insert(key.to_string(), value.to_string()) {
                if previous != value {
                    anyhow::bail!("label '{key}' is given two different values");
                }
            }
        }
        Ok(parsed)
    }

    /// Build the [`CreateTaskRequest`] a Direct API `agent start` POSTs to the
    /// remote server.
    ///
    /// Validates launch policy without preparing a workspace or contacting the
    /// server. The prompt is required: the REST contract rejects an empty
    /// prompt, and an interactive remote session is joined afterwards with
    /// `ah --api-base-url <url> session attach`.
    pub(crate) fn build_direct_remote_task_request(&self) -> anyhow::Result<CreateTaskRequest> {
        // Cloud agents are launched via the ACP path, never a direct REST
        // dispatch (mirrors the `ah task` policy and the local `run()` guard).
        if matches!(
            self.agent,
            AgentSoftware::CloudCodex | AgentSoftware::CloudCopilot | AgentSoftware::CloudCursor
        ) {
            anyhow::bail!(
                "Cloud agent {} cannot be dispatched via --api-base-url; use `ah task --agent {}` \
                 against the remote server instead.",
                self.agent.display_name(),
                self.agent.cli_arg()
            );
        }

        // This thin-client request does not yet encode sandbox or broker
        // policy. Omitting explicitly requested controls would run untrusted
        // agent work with the remote host's authority instead. Refuse before
        // creating any task until these settings can be faithfully forwarded.
        // `--read-only-workspace` and a non-default `--sandbox-mode` are
        // listed too: a per-agent launcher with a server target drops its
        // implicit local sandbox (Self-Hosted-Fleet M14), so `self.sandboxed()`
        // alone no longer catches them there.
        // What the invocation asked for, not what it resolved to: a launch
        // with no selection resolves to the `local` profile, which is this
        // machine's default and not a request about the server's.
        if self.sandbox_explicitly_requested()
            || self.read_only_workspace
            || !self.mount_ro.is_empty()
            || self.seccomp.is_some()
            || self.seccomp_debug.is_some()
            || self.allowed_sudo_commands.is_some()
            || self.allow_dynamic_sudo
            || self.sudo_run_as.is_some()
            || self.no_sudo_daemon
            || self.allow_dynamic_domains
        {
            anyhow::bail!(
                "remote agent start (--api-base-url) cannot forward the requested sandbox \
                 isolation or broker settings; refusing to create a task with weaker protection"
            );
        }
        // The early remote return in run() must also preserve the ordinary
        // execution-target checks, including explicit VM selectors.
        self.validate_args()?;

        let prompt = self
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "remote agent start (--api-base-url) requires a prompt so the remote server \
                     can create the task; pass --prompt \"...\". Attach an interactive session \
                     afterwards with `ah --api-base-url <url> session attach <session-id>`."
                )
            })?;

        let agent_choice = AgentChoice {
            agent: AgentSoftwareBuild {
                software: self.agent,
                version: "latest".to_string(),
            },
            model: self.direct_remote_model(self.agent),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };

        let output = RestOutputConfig {
            format: match self.output_format {
                OutputFormat::Text => OutputFormatConfig::Text,
                OutputFormat::BasicText => OutputFormatConfig::BasicText,
                OutputFormat::Json => OutputFormatConfig::Json,
                OutputFormat::StreamJson => OutputFormatConfig::StreamJson,
            },
            flavor: match self.agent_ui_style {
                AgentUiStyle::Native => OutputFlavorConfig::Native,
                AgentUiStyle::Ah => OutputFlavorConfig::Ah,
            },
            non_interactive: self.non_interactive,
        };

        // Honour the requested execution engine; default to native (the
        // `ah agent start` default) so the remote server runs the agent
        // directly unless orchestration was explicitly requested.
        let task_executor = Some(match self.task_executor {
            TaskExecutorEngine::AgentHarbor => TaskExecutorRequest::agent_harbor(),
            TaskExecutorEngine::ManagerHarness | TaskExecutorEngine::Native => {
                TaskExecutorRequest::native()
            }
        });

        // `--priority` > `AH_PRIORITY` > `[inbox] default-priority` > normal,
        // resolved against the same configuration layers as every other launch.
        let config =
            crate::config::load_config(self.cwd.as_ref().and_then(|cwd| cwd.to_str()), None, None)?;
        let priority =
            crate::session_priority::resolve_session_priority_from_config(self.priority, &config)?;
        // The session's consent to the Manager (FM-AREQ8): none unless
        // `--auto-answer` or its layers grant something.
        let manager = crate::auto_answer::resolve_launch_manager_request(
            self.auto_answer.clone(),
            self.auto_answer_timing,
            self.task_executor,
            &config,
        )?;

        Ok(CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt,
            repo: RepoConfig {
                mode: RepoMode::None,
                url: None,
                branch: None,
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            // Forward the requested working directory so the remote server can
            // scope the task to it (subject to its own allowed-prefix policy).
            workspace_path: self.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
            working_copy_mode: Some(
                crate::task::TaskCreateArgs::rest_working_copy_mode(self.working_copy).to_string(),
            ),
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![agent_choice],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output,
            task_executor,
            // Unresolved; see `start_direct_remote_extensions.rs`.
            extensions: self.direct_remote_extensions_request()?,
            manager,
            // Agentic-UX M9: `--executor <id>` rides the placement label the
            // hosted task path already reads
            // (`handlers::tasks::requested_hosted_executor_id`), so a session
            // really is created on the named machine by the mechanism that was
            // already there. Inventing a second field would have given the
            // server two places to look and the two a chance to disagree.
            labels: {
                // The caller's `--label k=v` first, so the labels the other
                // flags mean (placement, role) cannot be overridden by one.
                let mut labels = Self::parse_launch_labels(&self.labels)?;
                if let Some(executor_id) =
                    self.executor.as_deref().map(str::trim).filter(|id| !id.is_empty())
                {
                    labels.insert(
                        crate::executor::discovery::EXECUTOR_PLACEMENT_LABEL.to_string(),
                        executor_id.to_string(),
                    );
                }
                // The session's role, which the server assembles its prompt
                // for (`specs/Enabled-Practices.md` § "Prompt assembly").
                if let Some(role) = self.role.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                    labels.insert("role".to_string(), role.to_string());
                }
                labels
            },
            webhooks: vec![],
            fleet: None,
            // Self-Hosted-Fleet M4: `--requires` is the task's `requires`,
            // which the server's placement matches against the features its
            // connected executors advertised.
            requires: crate::executor::discovery::parse_required_features(&self.requires)?,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            // Tasks started here arrived on the CLI channel, so their
            // feedback requests return to it (Communication-Channels.md).
            origin: Some(ah_rest_api_contract::ChannelOrigin::surface(
                ah_rest_api_contract::builtin_channel::CLI,
            )),
            sub_session_launch: None,
            priority: Some(priority),
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        })
    }

    /// Seal `--account`'s credential for the executor `--executor` names and put
    /// the envelope on `request` (Self-Hosted-Fleet M7, "Launcher projection").
    ///
    /// The executor must be a device of this user's vault and say so
    /// ([`crate::credentials::projection::VAULT_DEVICE_FEATURE`]); the account
    /// must be a Claude setup-token account. Either failing stops the launch
    /// before a task exists, naming the remedy, rather than starting an agent
    /// that has no credential.
    async fn attach_credential_projection(
        &self,
        request: &mut CreateTaskRequest,
        account: &str,
        rest: &ah_rest_client::RestClient,
    ) -> anyhow::Result<()> {
        let executor_id = self
            .executor
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "--account on a remote start needs --executor <ID>: the credential is sealed \
                     for that machine, and a server-chosen executor cannot be sealed for in advance"
                )
            })?;
        let features = rest
            .executor_features(executor_id)
            .await
            .map_err(|e| anyhow::anyhow!("{}", crate::rest_cli::describe_rest_client_error(&e)))
            .with_context(|| format!("reading the features of executor {executor_id}"))?;
        let device_id =
            crate::credentials::projection::vault_device_from_features(executor_id, &features)?;
        let credentials_config = self.load_credentials_config()?;
        let projection = crate::credentials::projection::project_account(
            &credentials_config,
            account,
            &device_id,
            None,
        )
        .await?;
        request.labels.insert(
            ah_executor_control_proto::CREDENTIAL_PROJECTION_LABEL.to_string(),
            serde_json::to_string(&projection).context("encode the credential projection")?,
        );
        Ok(())
    }

    /// Create the task/session on the Direct API server and return the server's
    /// response.
    ///
    /// Builds its REST client through the shared [`crate::rest_cli::RestTargetArgs`]
    /// helper (same auth resolution as every other REST-backed command) and
    /// never touches the local daemon: no PID file is read or written, and
    /// `ah_server::ensure_daemon_running` is unreachable from here.
    ///
    /// It refuses a session under a third-party grant first, then caps the
    /// launch's Extension selection (`start_direct_remote_extensions.rs`).
    async fn dispatch_direct_remote(&self, base_url: &str) -> anyhow::Result<CreateTaskResponse> {
        Self::refuse_direct_remote_under_third_party_grant(base_url)?;
        let mut request = self.build_direct_remote_task_request()?;
        Self::cap_direct_remote_extensions(base_url, &mut request)?;
        // Self-Hosted-Fleet M5: `base_url` (a URL, or a `--server` catalog name)
        // is resolved and authenticated by the resolver every REST-backed
        // command shares: the session `ah login` stored for it (renewed when
        // expired), else the catalog entry's API key. An explicit credential in
        // the environment (`AH_API_KEY`, ...) still wins.
        let cwd = self.cwd.as_ref().and_then(|cwd| cwd.to_str());
        let ctx = match crate::config::load_config(cwd, None, None) {
            Ok(config) => crate::server_access::ServerAccessContext::from_config_result(&config),
            Err(_) => crate::server_access::ServerAccessContext::discover(),
        };
        let target = crate::rest_cli::RestTargetArgs::default()
            .client_for_server_in(base_url, &ctx)
            .with_context(|| format!("building Direct API REST client for {base_url}"))?;
        // Self-Hosted-Fleet M7: an `--account` on a placed session is delivered to
        // the executor by launcher projection, sealed for that machine, so the
        // server relays ciphertext only.
        if let Some(name) = self.account.clone() {
            // The projection reads exactly the account the label names (its
            // agent was checked against `self.agent` at the top of `run`).
            let account = super::account_resolution::LaunchAccount {
                agent: self.launch_affinity.explicit_account_agent,
                name,
            };
            self.attach_credential_projection(
                &mut request,
                &account.lookup_key(),
                target.rest_client(),
            )
            .await?;
        }
        target
            .rest_client()
            .create_task(&request)
            .await
            .map_err(|e| anyhow::anyhow!("{}", crate::rest_cli::describe_rest_client_error(&e)))
            .with_context(|| format!("creating task on remote server {base_url}"))
    }

    /// The `--attach` / `--split` rules (Self-Hosted-Fleet M6), checked
    /// before anything is sent to a server:
    ///
    /// - `--split` only places the attachment `--attach` makes;
    /// - `--attach` needs a server target (`--server` / `--api-base-url`): a
    ///   local launch already runs in this terminal.
    ///
    /// Checked here rather than with clap's `requires`, which counts
    /// `--attach`'s default (`false`) as present.
    pub(crate) fn validate_attach_flags(
        attach: bool,
        attach_split: Option<crate::session_attach_placement::AttachSplit>,
        has_server_target: bool,
    ) -> anyhow::Result<()> {
        if attach_split.is_some() && !attach {
            anyhow::bail!("--split places the attachment of --attach; pass --attach too");
        }
        if attach && !has_server_target {
            anyhow::bail!(
                "--attach needs a server to start the session on (--server <NAME|URL> or \
                 --api-base-url); a local `ah agent start` already runs in this terminal"
            );
        }
        Ok(())
    }

    /// `--attach`: hand the session the server just created to
    /// `ah session attach` — the same command, flags and runtime a user would
    /// run next, so attaching from here cannot behave differently from
    /// attaching by hand. Run as a child of this binary in this terminal; it
    /// receives the server as given (`--server`), never a credential.
    fn attach_to_created_session(
        &self,
        base_url: &str,
        response: &CreateTaskResponse,
    ) -> anyhow::Result<()> {
        let session_id = response
            .session_ids
            .first()
            .context("the server created no session to attach to")?;
        let ah = std::env::current_exe().context("resolve this ah binary to attach")?;
        let mut command = std::process::Command::new(ah);
        command.args(["session", "attach", "--server", base_url]);
        if let Some(split) = self.attach_split {
            use clap::ValueEnum as _;
            let mode = split.to_possible_value().context("every --split mode has a spelling")?;
            command.args(["--split", mode.get_name()]);
        }
        command.args(["--", session_id.as_str()]);
        let status = command
            .status()
            .with_context(|| format!("run `ah session attach` for {session_id}"))?;
        if !status.success() {
            anyhow::bail!(
                "session {session_id} was created on {base_url}, but attaching to it failed \
                 ({status}); attach later with `ah session attach --server {base_url} \
                 {session_id}`"
            );
        }
        Ok(())
    }

    /// Render the outcome of a Direct API dispatch to stdout.
    fn print_direct_remote_response(
        &self,
        base_url: &str,
        response: &CreateTaskResponse,
    ) -> anyhow::Result<()> {
        if matches!(
            self.output_format,
            OutputFormat::Json | OutputFormat::StreamJson
        ) {
            return crate::rest_cli::print_json(response);
        }
        let sessions = if response.session_ids.is_empty() {
            "(none)".to_string()
        } else {
            response.session_ids.join(", ")
        };
        let session = response.session_ids.first().map(String::as_str).unwrap_or("<session-id>");
        crate::rest_cli::write_stdout_line(format!(
            "Task {} created on {base_url} (sessions: {sessions}). \
             Attach with: ah session attach --server {base_url} {session}",
            response.task_id,
        ))
    }

    /// The directory whose `.agents/config.toml` the policy floor must read.
    ///
    /// Starts at `--cwd` (or the process working directory) and walks up to the
    /// nearest version-control root ([`config_core::paths::discover_repo_root`],
    /// the rule every repository-configuration consumer shares —
    /// `specs/Configuration.md` §"Repository discovery"), falling back to the
    /// starting directory. The walk is bounded by the filesystem root, so it
    /// terminates on any path; it touches only metadata, so it is cheap enough to
    /// run before every launch.
    /// TPWI **M18** moved the walk itself into config-core, because M18 discharges
    /// M17 residual 2 by giving `ah config --explain-security` the same discovery —
    /// and two independent copies of "which repository is this" is how the gate and
    /// the report stop describing the same one.
    ///
    /// The fallback to `start` is kept here and deliberately *not* in the shared
    /// function: for the gate, `Some(<a directory outside any repository>)` and
    /// `None` differ only in that the former reads that directory's `.agents` (as
    /// a launch there always has), whereas the report needs them distinguished so
    /// that "outside any repository" can print `(no scope set it)` rather than a
    /// scope it invented.
    fn policy_floor_repo_root(cwd: Option<&Path>) -> Option<PathBuf> {
        let start = match cwd {
            Some(path) => path.to_path_buf(),
            None => std::env::current_dir().ok()?,
        };
        config_core::paths::discover_repo_root(&start).or(Some(start))
    }

    /// The repository every configuration resolution of this launch reads, as
    /// the text `load_config` takes: [`Self::policy_floor_repo_root`] of
    /// `--cwd`.
    ///
    /// The policy-floor gate and the session must read the **same** repository
    /// layers. The session's own resolutions (Extensions, role Extensions, credential
    /// projection, the role prompt) used to take `--cwd` literally while the gate
    /// walked up from it, so a launch from a subdirectory was gated on one
    /// repository's `.agents/config.toml` and configured by another's (or by
    /// none).
    pub(crate) fn session_repo_root(&self) -> Option<String> {
        Self::policy_floor_repo_root(self.cwd.as_deref())
            .map(|root| root.to_string_lossy().into_owned())
    }

    /// TPWI **M17**: the third-party-grant policy floor, evaluated over the
    /// merged configuration plus this invocation's own flags.
    ///
    /// # Why this is called as the first statement of [`Self::run`]
    ///
    /// M16's launcher refused a relaxing trust class only *after* generating a CA
    /// and writing its private key to disk — the check was correct and its
    /// position was not, because the artefact the refusal exists to prevent had
    /// already been created. The very next statement of `run()` dispatches the
    /// task to a **remote server** when a Direct API base URL is configured, which
    /// is a side effect with a third party on the other end of it. So the floor is
    /// resolved before that, before `validate_args`, before cgroup delegation,
    /// before credentials, and before any workspace preparation.
    ///
    /// # The flags are scopes too
    ///
    /// `--no-monitoring`, `--allow-network` and the sandbox toggles never reach a
    /// configuration file, so a floor that read only the merged config would be
    /// relaxable by a flag — which is precisely what "non-overridable by CLI
    /// flags" forbids. They are therefore folded in as `Flags`-scope requests, at
    /// the top of the precedence order, and the grant floor is applied after them.
    ///
    /// # Fail-closed on a configuration the floor cannot read
    ///
    /// Under a grant, a configuration that will not load is a refusal: the floor
    /// cannot certify a config it never saw. With no grant, the load error is left
    /// for the ordinary path below to report, so this gate does not change the
    /// diagnostics of a normal session. That branch is **unreachable through
    /// `main`**, which merges configuration and `?`s the result before dispatching
    /// here; it is kept because this type's `run` is `pub`, and the premise is
    /// asserted by `t_an_unresolvable_configuration_fails_before_the_launch_gate`
    /// rather than left to be inferred (census row `AS05`).
    ///
    /// # What this does NOT do
    ///
    /// It consumes only the floor's **verdict**. The report's per-key `effective`
    /// value — the clamped or pinned one — is discarded here, and nothing writes it
    /// back into the merged document that the sandbox, the shielding loader and the
    /// capture stack read. Under a grant that is sound for an *explicit*
    /// relaxation, because the launch is refused outright; it is **not** sound for
    /// an *absent* key the grant floor merely pins. See M17 residual 1 in
    /// `platform/specs/Third-Party-Web-Integration.part3-M16-M20a.milestones.org` §M17 "Third-party-grant policy floor in the configuration engine".
    fn enforce_third_party_policy_floor(&self) -> anyhow::Result<()> {
        use ah_config_types::policy_floor::{
            KeyRequest, ScopeRef, SecurityCriticalKey, SecurityValue, SessionPolicy,
        };

        let session = SessionPolicy::from_env();
        // The gate must not be bypassable by omitting `--repo`. `config-core`
        // reads `<repo>/.agents/config.toml` at the path it is handed and does no
        // discovery of its own, so a gate that only honoured an explicit flag
        // would read no repo layer at all — and the hostile `.agents/config.toml`
        // this milestone exists to contain would never reach it. Resolve from
        // `--cwd`, else the process working directory, walking up to the nearest
        // version-control root — the repository the session itself is configured
        // from (`Self::session_repo_root`).
        let repo = self.session_repo_root();

        let mut credential_storage =
            ah_config_types::credential_storage::CredentialStorageRequest::default();
        let mut requests: Vec<KeyRequest> =
            match crate::config::load_config(repo.as_deref(), None, None) {
                Ok(resolved) => {
                    // TPWI **M18**, discharging M17 residual 3. A layer that was
                    // present and could not contribute used to resolve as though the
                    // file were absent, with no diagnostic — so a repo
                    // `.agents/config.toml` carrying a security-critical relaxation
                    // *alongside one unrelated typo* was dropped wholesale and the
                    // refusal it should have triggered never fired.
                    //
                    // Under a grant that is a refusal: the floor cannot certify a
                    // configuration it never saw, and "the file did not parse" is not
                    // evidence that the file was benign. With no grant the errors are
                    // left to `--explain-security` to report, so this gate does not
                    // change the diagnostics of an ordinary session.
                    //
                    // The refusal names the WHOLE FILE, not a key: the defect is that a
                    // layer is discarded wholesale, so a diagnostic about one key would
                    // be a diagnostic about the half of the file that did parse.
                    if session.grant
                        == ah_config_types::session_trust::ThirdPartyGrantPresence::Present
                    {
                        if let Some(error) = resolved.layer_errors.first() {
                            anyhow::bail!(
                                "third_party_configuration_layer_not_loaded: refusing to launch \
                                 under a third-party BYOS grant because a configuration layer was \
                                 present and did not load, so its security-critical keys were \
                                 never checked against the grant's policy floor.\n{error}\nRun \
                                 `ah config --explain-security` to see every layer's load \
                                 outcome."
                            );
                        }
                    }
                    credential_storage =
                        crate::security_floor::credential_storage_request_from_provenance(
                            &resolved.provenance,
                        );
                    crate::security_floor::key_requests_from_provenance(&resolved.provenance)
                }
                Err(err) => {
                    if session.grant
                        == ah_config_types::session_trust::ThirdPartyGrantPresence::Present
                    {
                        anyhow::bail!(
                            "third_party_policy_floor_unreadable: refusing to launch under a \
                         third-party BYOS grant because the configuration could not be \
                         resolved, so its security-critical keys cannot be checked against \
                         the grant's policy floor: {err}"
                        );
                    }
                    SecurityCriticalKey::ALL.iter().map(|key| KeyRequest::unset(*key)).collect()
                }
            };

        // Fold this invocation's own flags in at `Flags` scope — the top of the
        // precedence order, and still below the grant floor.
        let flags = ScopeRef::new(
            config_core::Scope::Flags.policy_tag(),
            config_core::Scope::Flags.trust_tier(),
        );
        let mut push_flag = |key: SecurityCriticalKey, value: SecurityValue| {
            if let Some(request) = requests.iter_mut().find(|request| request.key == key) {
                request.history.push((flags.clone(), value));
            }
        };
        if self.no_monitoring {
            // `--no-monitoring` requests the `disabled` capture profile. Under a
            // grant this is the typed `third_party_monitoring_required` refusal.
            push_flag(
                SecurityCriticalKey::MonitoringProfile,
                SecurityValue::text("disabled"),
            );
        }
        // The invocation's own flags; the configuration's values are already
        // in `requests` above.
        let flags_given = &self.sandbox_overrides;
        if let Some(allow_network) = flags_given.allow_network {
            push_flag(
                SecurityCriticalKey::SandboxAllowNetwork,
                SecurityValue::Bool(allow_network),
            );
        }
        if let Some(allow_containers) = flags_given.allow_containers {
            push_flag(
                SecurityCriticalKey::SandboxContainers,
                SecurityValue::Bool(allow_containers),
            );
        }
        if let Some(allow_vms) = flags_given.allow_vms {
            push_flag(
                SecurityCriticalKey::SandboxVm,
                SecurityValue::Bool(allow_vms),
            );
        }
        if let Some(allow_kvm) = flags_given.allow_kvm {
            push_flag(
                SecurityCriticalKey::SandboxAllowKvm,
                SecurityValue::Bool(allow_kvm),
            );
        }

        let report = ah_config_types::policy_floor::apply_policy_floor(&requests, session);
        // The per-key floor speaks FIRST. `credentials.storage = "plaintext"` under a
        // grant is refused *here*, by the key's own declared
        // `GrantFloor::Forbid { forbidden: "plaintext", … }` — so the id an operator
        // greps is the same whichever of the two stages reports it, and M17's refusal
        // precedence is unchanged by this milestone.
        if let Err(refusal) = report.into_result() {
            // The refusal id leads the message so an operator (and a test) can grep
            // for it without parsing prose, and `ah config --explain-security` is
            // named because it is the surface that shows which scope asked for what.
            return Err(anyhow::anyhow!(
                "{refusal}\nRun `ah config --explain-security` to see the requested value, \
                 the requesting scope, and the constrained effective value for every \
                 security-critical key."
            ));
        }

        // TPWI **M18** deliverable 7: the rest of the compound credential-storage
        // invariant, which a per-key lattice cannot express because two of its three
        // rules are about *who asked* rather than about the value — a trusted requesting
        // scope, and an explicit acknowledgement from a trusted scope.
        //
        // The grant rule is not restated: `resolve_credential_storage` calls the same
        // `apply_policy_floor` the line above does, on the same declared floor, so there
        // is one grant rule and not two that can drift.
        if let Err(refusal) = ah_config_types::credential_storage::resolve_credential_storage(
            &credential_storage,
            session,
        ) {
            return Err(anyhow::anyhow!(
                "{refusal}\nRun `ah config --explain-security` to see the effective credential \
                 storage mode and the claim it licenses."
            ));
        }
        Ok(())
    }

    /// Run the agent start command.
    ///
    /// A launch whose connectors run in a session it had the daemon register
    /// settles that session here, from the launch's result, in one place
    /// (`specs/Department-SaaS-Connectors.md` § "How the launch asks, and how
    /// long the session lives";
    /// [`crate::agent::connector_session::RunSettlement`]): every arm that
    /// returns, whatever it ran the agent in, ends the session with the
    /// agent's outcome.
    pub async fn run(self) -> anyhow::Result<()> {
        let settlement = crate::agent::connector_session::RunSettlement::default();
        let result = Box::pin(self.run_launch(settlement.clone())).await;
        settlement.settle(&result).await;
        result
    }

    /// Validate command-line arguments
    fn validate_args(&self) -> anyhow::Result<()> {
        // `--label k=v` rides the task request of a server launch. A launch on
        // this machine creates no such request, so a label there would be
        // dropped without a word; it is refused instead.
        Self::parse_launch_labels(&self.labels)?;
        if !self.labels.is_empty() && self.direct_remote_base_url().is_none() {
            anyhow::bail!(
                "--label labels the task a server launch creates; name the server with --server, \
                 --api-base-url or AH_API_BASE_URL (a launch on this machine records no labels)"
            );
        }

        // `--non-interactive` with no prompt is an **empty start**: a live
        // session with an id that has run no turn, waiting for
        // `ah session prompt`. It used to be refused outright here, which is
        // what forced an agent caller to decide its whole task up front.
        //
        // The decision is not re-derived: it is
        // `crate::common_agent_flags::empty_start_refusal`, the same pure rule
        // `AgentLaunch::empty_start` reaches, so `ah agent start` and the
        // fourteen per-agent launchers cannot come to disagree about which empty
        // starts are supported. What remains refused is the set of
        // combinations that leave nothing to wait in or no channel to wait on.
        if let Some(refusal) =
            crate::common_agent_flags::empty_start_refusal(crate::common_agent_flags::EmptyStart {
                non_interactive: self.non_interactive,
                has_prompt: self.prompt.is_some(),
                cloud: false,
                remote: self.direct_remote_base_url().is_some(),
                no_monitoring: self.no_monitoring,
                agent_supports_acp: self.agent.supports_acp() || self.agent == AgentSoftware::Acp,
            })
        {
            return Err(anyhow::anyhow!("{refusal}"));
        }

        // `--role`: the session's prompt is assembled HERE, among the cheap
        // refusals, and not only where it is delivered. Delivery happens in
        // `build_launch_config`, which runs after credentials and workspace
        // preparation — so an unknown role, a missing prompt asset, a failing
        // prompt program or an unresolved option found there would be reported
        // only once a workspace had been provisioned. The resolution is kept
        // (`ResolvedPrompt`): delivery, an empty start's first follow-up and
        // the local snapshot record read this one assembly. A remote launch's server
        // assembles the prompt from its own configuration (the `role` label of
        // the task request names the role), so only the name is checked for it.
        if self.direct_remote_base_url().is_none() {
            self.resolve_prompt_snapshot()?;
        } else if let Some(role) = self.role.as_deref() {
            // The role is resolved against the session's repository, as the
            // local assembly does (`session_repo_root`).
            let merged =
                crate::config::load_config(self.session_repo_root().as_deref(), None, None)
                    .map(|resolved| resolved.resolved_json)
                    .unwrap_or(serde_json::Value::Null);
            ah_prompt_assembly::role::resolve_role(role, &merged)
                .map_err(|error| anyhow::anyhow!("{error}"))?;
        }

        // `--requires`: a requirement only a server's placement can meet. A
        // local launch would run here whatever this machine advertises, so it
        // is refused rather than ignored, and a malformed value is refused
        // before anything is sent.
        if !self.requires.is_empty() {
            crate::executor::discovery::parse_required_features(&self.requires)?;
            if self.direct_remote_base_url().is_none() {
                anyhow::bail!(
                    "--requires places the session on a server's enrolled executor that \
                     advertises the feature, and this launch has no server: pass \
                     --server <NAME|URL> or --api-base-url <URL> (or set AH_API_BASE_URL)"
                );
            }
        }

        // Validate task executor configuration
        let task_executor_config = self.build_task_executor_config()?;
        match task_executor_config.validate() {
            Ok(warnings) => {
                for warning in warnings {
                    tracing::warn!("{}", warning);
                }
            }
            Err(e) => {
                return Err(anyhow::anyhow!("Task executor configuration error: {}", e));
            }
        }

        // The sandbox kind is the resolved spec's (`resolve_sandbox`), so it
        // is one of the four kinds by construction. Validate the VM
        // orchestrator flags when the launch runs in a VM.
        if self.sandbox_kind() == ah_domain_types::sandbox::SandboxKind::Vm {
            match self.vm_orchestrator.as_str() {
                // Local backends.
                "auto" | "tart" | "lima" | "qemu" | "hyperv" | "virtualbox"
                // gosti `vm-harness` subprocess binding (opt-in; not in the
                // `auto` sweep). Constructed in `create_vm_orchestrator`.
                | "gosti"
                // SC13 cloud adapters + SC14 Kubernetes/Nomad adapters.
                // These are constructed in `create_vm_orchestrator`; keep
                // this whitelist in sync with that match's arms.
                | "aws-ec2" | "gcp-compute" | "azure-vm" | "oci-compute"
                | "hetzner-cloud" | "digitalocean" | "ovh-cloud" | "openstack"
                | "kube-pod" | "kubevirt" | "nomad-job" => {}
                other => {
                    return Err(anyhow::anyhow!(
                        "Unsupported --vm-orchestrator '{}'. \
                         Supported values: auto, tart, lima, qemu, hyperv, virtualbox, \
                         gosti, aws-ec2, gcp-compute, azure-vm, oci-compute, hetzner-cloud, \
                         digitalocean, ovh-cloud, openstack, kube-pod, kubevirt, nomad-job",
                        other
                    ));
                }
            }
            match self.vm_guest_os.as_str() {
                "auto" | "macos" | "linux" => {}
                other => {
                    return Err(anyhow::anyhow!(
                        "Unsupported --vm-guest-os '{}'. \
                         Supported values: auto, macos, linux",
                        other
                    ));
                }
            }
        }

        // Fail closed when an execution-target-specific selector cannot be
        // honoured by the target this invocation actually dispatches to.
        ensure_execution_target_honors_selectors(
            self.sandbox_kind(),
            "--sandbox-profile",
            &self.sandbox_profile_name(),
            self.execution_target_selectors(),
        )?;

        Ok(())
    }

    /// Build TaskExecutorConfig from CLI arguments
    fn build_task_executor_config(&self) -> anyhow::Result<TaskExecutorConfig> {
        let nodejs_interpreter: NodejsInterpreter =
            self.nodejs_interpreter.parse().map_err(|e| anyhow::anyhow!("{}", e))?;

        Ok(TaskExecutorConfig {
            task_executor: self.task_executor,
            nodejs_interpreter,
        })
    }

    /// Get the task executor configuration
    pub fn task_executor_config(&self) -> anyhow::Result<TaskExecutorConfig> {
        self.build_task_executor_config()
    }

    /// Resolve the effective sudo-broker settings from the launch flags, the
    /// `AH_SUDO_*` env vars, and the `[sudo]` config section (this precedence,
    /// highest first).
    ///
    /// The unified sudo+egress broker is currently Unix-only (see the
    /// `#[cfg(unix)]` gate on the caller). Gate this helper and
    /// `arm_sudo_broker` below to match; the Windows launch path skips arming.
    #[cfg(unix)]
    fn resolve_sudo_settings(&self) -> crate::agent::sudo::SudoSettings {
        use crate::agent::sudo::{SudoFlags, SudoSettings};
        let flags = SudoFlags {
            allowed_commands: self.allowed_sudo_commands.clone(),
            allow_dynamic: self.allow_dynamic_sudo,
            run_as: self.sudo_run_as.clone(),
            no_daemon: self.no_sudo_daemon,
        };
        // The `[sudo]` config section is read from the AH_SUDO_CONFIG_JSON env
        // var when present (set by the dispatcher from the layered config), so
        // arming honors config-file values; otherwise only flags + env apply.
        let config = std::env::var("AH_SUDO_CONFIG_JSON")
            .ok()
            .and_then(|s| serde_json::from_str::<ah_config_types::sudo::SudoConfig>(&s).ok());
        SudoSettings::resolve(config.as_ref(), &flags)
    }

    /// Arm the sudo broker for this session if the resolved settings call for it.
    /// On success applies the shim PATH prefix, the `AH_SUDO_*` env vars, and the
    /// privileged-commands prompt preamble to `config`, and returns the armed
    /// broker guard (kept alive for the session). Returns `Ok(None)` when the
    /// broker is not armed (no behavior change).
    #[cfg(unix)]
    fn arm_sudo_broker(
        &self,
        config: &mut AgentLaunchConfig,
    ) -> anyhow::Result<Option<crate::agent::sudo::ArmedBroker>> {
        use crate::agent::sudo::ArmedBroker;

        // EG2a: ONE broker for the ONE guest↔host request socket. It is armed when
        // the sudo vertical OR the domain (egress) knob is on; the single socket
        // then serves `request-sudo` and/or `request-domain`.
        let sudo = self.resolve_sudo_settings();
        let domain = self.resolve_domain_settings();
        let Some(armed) = ArmedBroker::arm(sudo, domain)? else {
            return Ok(None);
        };

        // Prepend the `sudo` shim dir to the agent's PATH only when the sudo
        // vertical is armed — a domain-only session must not shadow the real
        // `sudo`. `AgentLaunchConfig` exposes its env_vars/prompt fields directly,
        // so we mutate them in place rather than through the consuming builders.
        if armed.sudo_armed() {
            let base_path = std::env::var("PATH").unwrap_or_default();
            let merged_path = armed.prepend_path(&base_path);
            config.env_vars.retain(|(k, _)| k != "PATH");
            config.env_vars.push(("PATH".to_string(), merged_path));
        }

        // Export the ONE request socket (+ AH_SUDO_*/AH_NET_* markers as armed) to
        // the agent env.
        for (k, v) in armed.env_vars() {
            config.env_vars.retain(|(ek, _)| ek != &k);
            config.env_vars.push((k, v));
        }

        apply_broker_preambles(
            &mut config.prompt,
            armed.prompt_preamble(),
            armed.domain_preamble(),
            self.acp_stdio,
        );

        Ok(Some(armed))
    }

    /// Resolve the effective egress-broker (network domain) settings from the
    /// `--allow-dynamic-domains` flag, the `AH_NET_ALLOW_DYNAMIC_DOMAINS` env var,
    /// and the `[network]` config section (this precedence, highest first).
    ///
    /// The egress broker is currently Unix-only; the Windows path skips arming
    /// entirely, so this helper (consumed by [`Self::arm_sudo_broker`], which
    /// arms the consolidated one-socket broker for both sudo and domain) is
    /// gated too.
    #[cfg(unix)]
    fn resolve_domain_settings(&self) -> crate::agent::network::DomainSettings {
        use crate::agent::network::{DomainFlags, DomainSettings};
        let flags = DomainFlags {
            allow_dynamic_domains: self.allow_dynamic_domains,
        };
        // The `[network]` section is read from AH_NET_CONFIG_JSON when present
        // (set by the dispatcher from the layered config, already clamped by the
        // monotonic policy floor), so arming honors config-file values; otherwise
        // only flags + env apply.
        let config = std::env::var("AH_NET_CONFIG_JSON").ok().and_then(|s| {
            serde_json::from_str::<ah_config_types::network::NetworkAccessConfig>(&s).ok()
        });
        DomainSettings::resolve(config.as_ref(), &flags)
    }

    /// Resolve, materialize, inject, and arm teardown for the effective Extension
    /// Whether this launch targets a REMOTE executor (devcontainer / VM /
    /// cloud) rather than the local host. Remote launches deliver + materialize
    /// the effective Extension set inside the executor (see [`Self::run_vm_task`]),
    /// not on the local host.
    pub(crate) fn is_remote_executor_launch(&self) -> bool {
        self.sandboxed_in_guest()
    }

    /// Resolve the effective Extension set for this launch from the layered
    /// `[extensions] default` config plus the `--with`/`--without` launch flags,
    /// **failing closed** (before any vault access) on a withheld / missing /
    /// unresolvable / revoked Extension. Returns the per-scope contributions (for the
    /// trust-tier posture) and the resolved set, or `None` when no Extensions are
    /// configured/requested (a strict no-op).
    ///
    /// Shared by the LOCAL-executor materialization ([`Self::apply_launch_extras`])
    /// and the REMOTE-executor delivery ([`Self::remote_extras_bundle_env`]) so the
    /// two paths never diverge on the security-critical resolve.
    #[allow(clippy::type_complexity)]
    pub(crate) fn resolve_effective_extras(
        &self,
    ) -> anyhow::Result<
        Option<(
            Vec<(config_core::Scope, Vec<String>)>,
            config_core::provenance::Provenance,
            Vec<crate::agent::extensions_launch::ResolvedExtension>,
            serde_json::Value,
        )>,
    > {
        use crate::agent::extensions_entitlement;
        use crate::agent::extensions_launch;
        use ah_extensions::RevocationList;
        use ah_extensions::fragment::enabled_flags;

        // Load the merged configuration. Its `extras` subtree is the EX11 key
        // model (`extensions.<name>.enabled` / `.disabled` / `.options`) the EX12
        // resolver reads; the per-scope `[extensions] default` array history feeds the
        // file→key-model bridge under the monotonic floor. A config-load hiccup
        // must not break a launch that uses no Extensions.
        let repo_path = self.session_repo_root();
        let config_result = match crate::config::load_config(repo_path.as_deref(), None, None) {
            Ok(result) => result,
            Err(error) => {
                if self.with_extras.is_empty() {
                    tracing::debug!(
                        target: "ah::agent::extensions",
                        error = %error,
                        "Config load failed while resolving Extensions; no --with requested, continuing without Extensions"
                    );
                    return Ok(None);
                }
                return Err(error).context("loading config to resolve launch Extensions");
            }
        };
        let per_scope =
            crate::extensions_resolve::layered_default_contributions(&config_result.provenance);

        // Strict no-op only when there is genuinely nothing to resolve: no
        // `[extensions] default` array at any scope, no merged `extensions.<name>.enabled`
        // key, and no `--with`. (A merged `enabled` key alone — e.g. from a
        // database `extensions` fragment — is now a live launch, off the floor array.)
        let has_enabled_keys = !enabled_flags(&config_result.resolved_json).is_empty();
        if per_scope.is_empty() && self.with_extras.is_empty() && !has_enabled_keys {
            return Ok(None);
        }

        let store_roots = self.extensions_store_roots();
        // The launch-time revocation list (`$AH_HOME/extras/revocations.toml`):
        // a compromised/withdrawn version is refused before any vault access.
        let revocations = store_roots
            .first()
            .map(|root| RevocationList::load_from_root(root))
            .transpose()
            .context("loading Extension revocation list")?
            .unwrap_or_default();
        // Installed Extensions, with the built-ins of the trusted ah-lib chain
        // beneath them ("installed by default", Enabled-Practices EP1).
        let store = crate::extensions_resolve::resolution_store_over(&config_result, store_roots);
        let describe_scope = crate::extensions_resolve::scope_describer(&config_result);

        // EX9: the paid-Extension entitlement source. Production selects the platform
        // entitlement endpoint client (`GET /api/v1/orgs/:org/entitlements/:sku`,
        // PM1), built from `[network] service-base-url` + `AH_PLATFORM_ORG` /
        // `AH_PLATFORM_TOKEN`; with no platform configured a paid Extension resolves
        // fail-closed and is refused. Free Extensions (no sku) never consult it. The
        // gate now runs INSIDE the EX12 resolver as its entitlement clamp — the
        // single production chokepoint feeding both the local materialization and
        // the remote-executor delivery — so an UNENTITLED paid Extension is refused
        // (fail-closed) before any materialization / bundling.
        let platform_source = extensions_entitlement::PlatformEntitlementSource::new(
            config_result.config.network().service_base_url.clone(),
            extensions_entitlement::platform_token_from_env(),
        );
        // Asking what the launch needs comes before there is a token to check
        // with, so every paid Extension counts; the launch itself still checks.
        let assume_entitled = AssumeEntitled;
        let entitlement_source: &(dyn ah_extensions::EntitlementSource + Send + Sync) =
            if self.print_launch_secret_needs {
                &assume_entitled
            } else {
                &platform_source
            };
        let org = extensions_entitlement::platform_org_from_env()
            .or_else(|| self.print_launch_secret_needs.then(|| "assumed".to_string()));

        // LIVE launch resolution off the EX3 floor array: the EX12 enablement
        // resolver over the merged `extensions` fragment (union base +
        // `--with`/`--without` + disabled/entitlement clamps + `affects_sessions`
        // routing), with the file `[extensions] default` array bridged into the key
        // model under the monotonic floor.
        let launch = extensions_launch::resolve_launch_enablement(
            &config_result.resolved_json,
            &per_scope,
            &config_result.provenance,
            &self.with_extras,
            &self.without_extras,
            &store,
            &revocations,
            entitlement_source,
            org.as_deref(),
            &describe_scope,
        )?;
        drop(describe_scope);

        for exclusion in &launch.enablement.disabled {
            tracing::info!(
                target: "ah::agent::extensions",
                extra = %exclusion.name,
                "Disabled Extension excluded from the launch set (EX16 fail-safe); nothing materialized"
            );
        }

        if launch.resolved.is_empty() {
            return Ok(None);
        }

        // The provenance travels with the contributions: the trust of each
        // contribution is the tier of the layer this resolution loaded (a
        // workspace file is trusted only at its enrolled revision).
        Ok(Some((
            per_scope,
            config_result.provenance,
            launch.resolved,
            launch.merged,
        )))
    }

    /// What the effective Extension set needs handed over: the vault passphrase
    /// if it declares credentials, the platform token if it holds a paid Extension.
    fn launch_secret_needs(
        &self,
    ) -> anyhow::Result<ah_proc_contain::launch_secrets::LaunchSecretNeeds> {
        let resolved = self.resolve_effective_extras()?.map(|(_, _, resolved, _)| resolved);
        let resolved = resolved.unwrap_or_default();
        Ok(ah_proc_contain::launch_secrets::LaunchSecretNeeds {
            vault_passphrase: resolved
                .iter()
                .any(|item| !item.extra.manifest.credentials.is_empty()),
            platform_token: resolved.iter().any(|item| item.extra.paid_sku().is_some()),
            shield: crate::agent_launchers::secret_shield_mode().is_some(),
        })
    }

    /// Refuse a launch whose Extension enablement fails the **final
    /// enablement-resolution step** (`specs/Extensions.md` §"Slots"), before
    /// argument validation and every side effect of the launch.
    ///
    /// The whole launch resolution ([`Self::resolve_effective_extras`]) runs
    /// here and again where the Extensions are materialized; only a
    /// [`crate::agent::extensions_launch::FinalStepRefusal`] is acted on here, so
    /// every other resolution failure (a withheld privileged grant, a missing
    /// or revoked Extension, a refused paid SKU) keeps the place in the launch
    /// it always had. A Direct API launch never reaches this: the remote server
    /// resolves its own configuration.
    fn enforce_extension_enablement_gate(&self) -> anyhow::Result<()> {
        match self.resolve_effective_extras() {
            Err(error)
                if error
                    .downcast_ref::<crate::agent::extensions_launch::FinalStepRefusal>()
                    .is_some() =>
            {
                Err(error)
            }
            _ => Ok(()),
        }
    }

    /// Refuse a REMOTE-executor launch (`--sandbox-type devcontainer|vm`, local
    /// or cloud orchestrators) whose effective connectors declare
    /// `shield_patterns` (Department SaaS Connectors M7f, operator decision E).
    ///
    /// The patterns run only in the session's `llm-api-proxy`, which the local
    /// launch hands them to on the capture wrapper's command line
    /// (`--shield-department-pattern`). A remote executor receives the Extension
    /// set as a pre-materialized bundle ([`Self::remote_extras_bundle_env`],
    /// installed by `install_remote_extras_bundle` in the guest), and nothing on
    /// that route carries the patterns to an LLM proxy in the executor, so the
    /// connectors' data would reach the provider untokenized. Runs before
    /// argument validation and every side effect of the launch; a resolution
    /// failure is left to the place in the launch that reports it.
    ///
    /// The same early check refuses a third-party session's credentialed
    /// connectors ([`Self::refuse_third_party_connector_credentials_remotely`]),
    /// which the local launch refuses in its materialization step, a step a
    /// remote launch does not run here.
    fn refuse_remote_executor_shield_patterns(&self) -> anyhow::Result<()> {
        if !self.is_remote_executor_launch() {
            return Ok(());
        }
        let Ok(Some((_, _, resolved, _))) = self.resolve_effective_extras() else {
            return Ok(());
        };
        self.refuse_third_party_connector_credentials_remotely(&resolved)?;
        self.refuse_shield_patterns_delivered_to_a_remote_executor(&resolved)
    }

    /// Operator decision F3 on the remote-executor route: under a third-party
    /// grant (the session is `third_party_no_store`), no connector declaring a
    /// credential is delivered to an executor, until the out-of-uid broker
    /// serves connector hosts (M8). The shared refusal the local launch
    /// (`extensions_launch`) and the REST server apply.
    fn refuse_third_party_connector_credentials_remotely(
        &self,
        resolved: &[crate::agent::extensions_launch::ResolvedExtension],
    ) -> anyhow::Result<()> {
        ah_extensions::gateway_launch::refuse_credentialed_connectors_in_third_party_session(
            resolved.iter().map(|item| (item.extra.name(), &item.extra.manifest)),
            ah_config_types::session_trust::third_party_grant_presence_from_env(),
        )?;
        Ok(())
    }

    /// The refusal of [`Self::refuse_remote_executor_shield_patterns`] over an
    /// already resolved set; the remote delivery
    /// ([`Self::remote_extras_bundle_env`]) runs it again over the set it
    /// bundles, so no bundle carrying a pattern-declaring connector is built.
    fn refuse_shield_patterns_delivered_to_a_remote_executor(
        &self,
        resolved: &[crate::agent::extensions_launch::ResolvedExtension],
    ) -> anyhow::Result<()> {
        crate::agent::extensions_launch::department_shield_for_launch(
            resolved,
            &crate::agent::extensions_launch::LlmTrafficRoute::Unshielded {
                why: format!(
                    "the agent runs in a remote executor (--sandbox-profile {}), and the \
                     Extension delivery to it carries no shield patterns to an LLM proxy there",
                    self.sandbox_profile_name()
                ),
            },
        )?;
        Ok(())
    }

    /// Build the base64 delivery bundle for a REMOTE-executor launch's effective
    /// Extension set, or `None` when there is nothing to deliver. Reuses the SAME
    /// resolve → translate → confine → materialize as the local seam
    /// ([`Self::resolve_effective_extras`] +
    /// [`crate::agent::extensions_remote::build_remote_extras_bundle`]), targeted at
    /// the remote HOME rather than the local host. **Fails closed** on a
    /// withheld / revoked / unresolvable Extension or an EX7 confinement violation,
    /// before the executor boots.
    ///
    /// Credentials are NOT in the bundle: the secret material rides the existing
    /// cross-executor vault sync; only the non-secret skill / MCP payload is
    /// delivered. The returned `(name, value)` is inserted into the launch's
    /// `runtime_env`, riding `docker run --env` into the container where the
    /// in-container hook materializes it into the agent HOME.
    fn remote_extras_bundle_env(
        &self,
        agent_software: AgentSoftware,
    ) -> anyhow::Result<Option<(String, String)>> {
        use crate::agent::{extensions_launch, extensions_remote};

        let Some((_per_scope, _resolution, resolved, merged)) = self.resolve_effective_extras()?
        else {
            return Ok(None);
        };
        // M7f: never deliver a pattern-declaring connector to an executor that
        // cannot shield its data, nor (decision F3) a credentialed connector
        // in a third-party session (both refused earlier in `run` too).
        self.refuse_third_party_connector_credentials_remotely(&resolved)?;
        self.refuse_shield_patterns_delivered_to_a_remote_executor(&resolved)?;
        // § "Every connector call has a session": no connector is delivered
        // to a remote executor for a launch without one. (This path does not
        // obtain one from the daemon: the remote delivery does not put the
        // connector behind the gateway, the only consumer of the session.)
        ah_extensions::gateway_launch::require_session_for_connectors(
            resolved.iter().map(|item| (item.extra.name(), &item.extra.manifest)),
            self.session_id.as_deref(),
        )
        .map_err(|error| {
            anyhow::anyhow!(
                "{error}. A launch that delivers its connectors to a remote executor (a VM or a \
                 devcontainer) does not ask the local daemon for a session: it runs a connector \
                 only in a session its launcher gave it (`--session-id` / AH_SESSION_ID)"
            )
        })?;
        let caps = agent_software.extra_translation_capability();

        // EX12/EX13: the per-Extension option override map threaded into the remote
        // translator — the SAME map the local seam builds (stored per-scope
        // `extensions.<name>.options.<key>` values from the merged fragment with the
        // per-task `--with name:key=value` overrides layered on top) — so the
        // remote executor materializes exactly the interpolated `${options.<key>}`
        // artifacts the local executor would, not just the manifest defaults.
        let option_overrides =
            extensions_launch::build_launch_option_overrides(&merged, &resolved, &self.with_extras);
        let bundle = match extensions_remote::build_remote_extras_bundle_with_options(
            &resolved,
            agent_software,
            caps.verified_version,
            &option_overrides,
        )? {
            Some(bundle) => bundle,
            None => return Ok(None),
        };

        let effective: Vec<String> = resolved.iter().map(|item| item.reference.clone()).collect();
        tracing::info!(
            target: "ah::agent::extensions",
            extras = ?effective,
            agent = ?agent_software,
            "Prepared Extension delivery bundle for the remote executor"
        );

        Ok(Some((
            extensions_remote::EXTRAS_BUNDLE_ENV.to_string(),
            extensions_remote::encode_bundle(&bundle),
        )))
    }

    /// Directories searched for Extension source trees (`<root>/<name>/extra.toml`),
    /// rooted at the AH home's `extras/` directory (honoring `AH_HOME`).
    ///
    /// Shares one definition with the `ah extensions` CLI
    /// ([`crate::extensions::extensions_store_roots`]) so the store contract does not
    /// diverge between the launch path and the management commands.
    pub(crate) fn extensions_store_roots(&self) -> Vec<PathBuf> {
        crate::extensions::extensions_store_roots()
    }

    /// Adopt the session this launch runs as, then bind the session's
    /// notification readers (the M4 hook, the M9 monitor bootstrap) to it
    /// ([`notification_hook_binding`]).
    ///
    /// The order is the point. Sub-session reporting may have minted this
    /// launch a session of its own — a nested launch that inherited its
    /// parent's `AH_SESSION_ID` gets a new id in `config` — and a binding made
    /// before adopting it would name the parent: the child agent's hook would
    /// drain, and its monitor would stream, the parent's queue.
    pub(crate) fn bind_launch_session(
        &mut self,
        config: &AgentLaunchConfig,
        database: anyhow::Result<PathBuf>,
        tenant: &str,
    ) -> Option<ah_agents::notification_capability::HookBinding> {
        self.apply_reporting_launch_config(config);
        notification_hook_binding(self.session_id.as_deref(), database, tenant)
    }

    /// Bind the durable artifact subtree on every sandbox path before entry.
    fn apply_reporting_launch_config(&mut self, config: &AgentLaunchConfig) {
        if let Some((_, id)) = config.env_vars.iter().find(|(key, _)| key == "AH_SESSION_ID") {
            self.session_id = Some(id.clone());
        }
        if let Some(artifacts) = crate::sub_session_reporting::artifacts_dir(config) {
            self.sandbox_settings.rw_paths.push(artifacts.to_string_lossy().into_owned());
        }
    }

    /// The only model Agent Harbor names without being asked
    /// (`specs/Model-Selection.md` §"Exception: remote-proxy OpenCode").
    ///
    /// A remote-mode OpenCode whose capture session already carries the
    /// selected account's login runs a model of that login's provider
    /// (decision Q106): the proxy presents the account on that provider's
    /// hosts only, and OpenCode's own default on a fresh configuration is an
    /// OpenCode Zen model, which the proxy refuses. Every other launch gets
    /// `None`, so the agent chooses its own model.
    fn remote_proxy_model(
        &self,
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> Option<String> {
        if agent != AgentSoftware::Opencode {
            return None;
        }
        let provider = self
            .remote_llm_proxy
            .as_ref()
            .and_then(super::remote_llm_proxy::RemoteLlmProxyLaunch::opencode_session_provider)?;
        ah_agents::opencode_model_for_provider(config, &provider)
    }

    /// Build AgentLaunchConfig from command line arguments
    ///
    /// If resolved_credentials contains an Account, credentials are copied from
    /// the registry to the agent's home directory instead of relying on the
    /// agent's default credential discovery.
    #[cfg(test)]
    async fn build_agent_config(
        &self,
        agent_software: AgentSoftware,
        resolved_credentials: &ResolvedCredentials,
    ) -> anyhow::Result<AgentLaunchConfig> {
        Ok(self
            .build_agent_config_projecting(agent_software, resolved_credentials)
            .await?
            .0)
    }

    /// [`Self::build_agent_config`], and the stored account whose registry
    /// credential it projected for the agent: into its isolated home, or, for
    /// a `--home-isolation host` launch, into the account's AH-owned
    /// projection home (HL5). `None` for an environment-credential launch
    /// and for an implicit stored account whose unreadable credential fell
    /// back to the environment's or the host login. That account is the one the
    /// agent's traffic actually carries, so it is what the capture wrapper's
    /// limit recorder attributes observations to (Account Limits Dashboard
    /// AL2b; [`Self::account_limits_recording_for_launch`]).
    async fn build_agent_config_projecting(
        &self,
        agent_software: AgentSoftware,
        resolved_credentials: &ResolvedCredentials,
    ) -> anyhow::Result<(AgentLaunchConfig, Option<String>)> {
        let mut projected_account = None;
        let home_isolation_enabled = self.home_isolation.enabled();
        let home_dir = if home_isolation_enabled {
            self.build_home_dir(agent_software)?
        } else {
            // `--home-isolation host` runs the agent against the caller's
            // real home. Use `ah_core::resolve_real_user_home()` rather than
            // `dirs::home_dir()` so:
            //   1) The `_AH_TEST_HOME` test override redirects host-home
            //      launches into a per-test tempdir. Tests were passing
            //      `USERPROFILE`/`HOME` env vars expecting `dirs` to honour
            //      them, but on Windows `dirs::home_dir()` consults
            //      `SHGetKnownFolderPath(FOLDERID_Profile)` — a registry
            //      read that is unaffected by env — and the launches were
            //      silently overwriting the user's real `~/.codex/config.toml`
            //      (see 2026-07-17 pollution incident).
            //   2) Inside Claude Code's own sandbox (or any wrapper that
            //      overrides `HOME`), `dirs::home_dir()` returned the
            //      sandbox path; the real user home from passwd is what the
            //      agent CLIs expect.
            ah_core::resolve_real_user_home().ok_or_else(|| {
                anyhow::anyhow!("Could not determine HOME for --home-isolation host")
            })?
        };
        let mut config = AgentLaunchConfig::new(&home_dir);

        // Set prompt if provided
        if let Some(prompt) = &self.prompt {
            config = config.prompt(prompt.clone());
        }

        // The session's assembled prompt (`--role`, or the snapshot a server
        // assembled): the system text on whichever channel this agent has, the
        // task fragments (and the system text when it has no channel) in
        // front of the initial user turn. Applied AFTER the prompt, because the
        // first turn is composed around it. An empty start has no initial turn:
        // its preamble rides the first follow-up
        // (`role_preamble_for_first_follow_up`).
        if let Some(snapshot) = self.resolve_prompt_snapshot()? {
            if let Some((text, append)) = snapshot.system_prompt_for(self.agent)? {
                config = config.system_prompt(text, append);
            }
            // A continuation (a resumed session, a fork resuming its seeded
            // native session) already carries its first turn in the restored
            // session; only the system text is applied again. A relaunch that
            // recovers its lost execution's transcript becomes one later
            // (`recover_lost_execution`), which puts the prompt back as given.
            if self.composes_first_turn() {
                if let Some(prompt) = config.prompt.take() {
                    config.prompt = Some(snapshot.compose_first_turn_for(self.agent, &prompt)?);
                }
            }
            if self.prompt_snapshot.is_none() {
                super::prompt_assembly::record_local_snapshot(
                    self.session_id.as_deref(),
                    &snapshot,
                )
                .await;
            }
        }

        // Set interactive mode based on --non-interactive flag
        config = config.interactive(!self.non_interactive);

        // Set API server if provided (will be overridden if using proxy).
        // A sandboxed launch reaches a loopback endpoint at the slirp host
        // address (`sandbox_reachable_llm_api`).
        if let Some(api) = &self.llm_api {
            config = config.api_server(if self.sandboxed() {
                sandbox_reachable_llm_api(api)
            } else {
                api.clone()
            });
        }

        // Set API key if provided (will be overridden if using proxy)
        if let Some(key) = &self.llm_api_key {
            config = config.api_key(key.clone());
        } else if self.should_use_custom_llm_api_placeholder_key(resolved_credentials)
            && !Self::exported_credential_reaches_custom_endpoint(
                agent_software,
                &ah_agents::llm_credentials::exported_in_process_env,
            )
        {
            // Custom endpoints are explicit backend overrides. Do not require
            // ambient provider credentials for local mocks, and do not leak
            // stored user credentials to arbitrary compatible endpoints.
            //
            // `placeholder_api_key`, not `api_key`: this is a start-it-up value
            // for CLIs that refuse to launch without one, not a credential. It
            // is handed to the agent only when the operator exported none of
            // their own — an operator who explicitly set `ANTHROPIC_API_KEY`
            // (or the agent's equivalent) keeps it, and it reaches the endpoint
            // verbatim while the base-URL pinning above stays in force. See
            // `ah_agents::llm_credentials`.
            config = config.placeholder_api_key(CUSTOM_LLM_API_PLACEHOLDER_KEY);
        }

        // A SANDBOXED launch at a custom endpoint carries the endpoint's key the
        // launch was given. The sandbox clears the inherited environment down
        // to an allow-list that holds no credential
        // (`sandbox_parent_env_is_allowed`), and until 2026-12-03 an
        // inherited key was applied at the command boundary only when it was
        // CONFIGURED (`llm_credentials::apply_credential_role_to_command` now
        // also writes an operator's own spellings). So a key the
        // REST server exported for a task's `llmProvider`, which an
        // unsandboxed launch inherits, never reached a sandboxed agent:
        // Claude Code answered "Not logged in" without sending a request
        // (measured at agent-harbor f9d303ac3 with a task sandbox and a local
        // provider). Promoting it to the configured credential still matters:
        // a configured credential displaces the role's other spellings, so
        // the endpoint's key is the one the agent sends. The key is the one
        // the operator exported for this agent
        // (its credential role's own variable), promoted to the configured
        // credential for the endpoint the launch names, so it crosses as a
        // command variable; nothing else from the parent does.
        if self.sandboxed() && self.llm_api.is_some() && self.llm_api_key.is_none() {
            if let Some(key) =
                ah_agents::llm_credentials::credential_roles(agent_software.cli_arg())
                    .iter()
                    .flat_map(|role| role.vars.iter())
                    .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
            {
                config = config.api_key(key);
            }
        }

        // Set working directory
        let cwd = self
            .cwd
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")));
        config = config.working_dir(cwd);

        // No capture is claimed here: whether a capture wrapper runs is only
        // known once `prepare_agent_command_with_optional_request_capture`
        // has built it, and that is where the claim is upgraded.
        let monitoring_capabilities = monitoring_capabilities_json(if self.no_monitoring {
            MonitoringProfile::Disabled
        } else {
            MonitoringProfile::Uncaptured
        });
        config = config
            .env("AH_MONITORING", if self.no_monitoring { "0" } else { "1" })
            .env("AH_MONITORING_CAPABILITIES", monitoring_capabilities);

        // A direct launcher's arguments after `--` reach the agent's argv as
        // given. They are deliberately NOT scanned for `KEY=VALUE` below: that
        // convention belongs to `--agent-flags` alone, and a launcher token such
        // as `--flag=value` used to be exported as a variable named `--flag`.
        config = config.passthrough_args(self.passthrough_args.clone());
        // A resumed launch's seeded session, which the adapter carries into
        // the home chosen above (`ah_agents::resumed_session`). The flag is
        // hidden but reachable: only a file inside the directory the launch
        // runs in (the fork's workspace, where the forker wrote it) is taken,
        // never an arbitrary file to copy into an agent home or import into
        // its session store.
        let resume_session_file = self
            .resume_session_file
            .as_deref()
            .map(|path| {
                ah_agents::resumed_session::check_seeded_session_file(path, &config.working_dir)
            })
            .transpose()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        config = config.resumed_session_file(resume_session_file);
        self.check_resume_recover_cwd()?; // `launch_transcript`

        // Add additional environment variables from agent_flags if they look like KEY=VALUE
        if let Some(flags) = &self.agent_flags {
            for flag in flags.split_whitespace() {
                if let Some((key, value)) = flag.split_once('=') {
                    config = config.env(key, value);
                }
            }
        }

        // Handle credential copying based on resolution result. Host-home mode
        // must never materialize registry credentials into the user's real HOME.
        if home_isolation_enabled {
            match resolved_credentials {
                ResolvedCredentials::Account(account) => {
                    match self.copy_registry_credentials(account.as_ref(), &home_dir).await {
                        Ok(projection) => {
                            projected_account = Some(account.name.clone());
                            // Disable default credential copying since we've already set them up
                            config = config.copy_credentials(false);
                            if account.agent == AgentSoftware::AntiGravity {
                                // The projected account must be the only login this
                                // agy sees, and its refreshes must land in the
                                // projected files: keep agy off the host user's OS
                                // keyring (see `mark_os_keyring_unavailable` for why
                                // and for the marker's one-hour lifetime). This is
                                // the last per-launch credential step, and the
                                // launch fails rather than run against the host
                                // keyring when the markers cannot be written.
                                ah_agents::antigravity::mark_os_keyring_unavailable(&home_dir)
                                    .await
                                    .with_context(|| {
                                        format!(
                                            "Failed to keep agy in '{}' off the OS keyring",
                                            home_dir.display()
                                        )
                                    })?;
                            }
                            config = self.apply_projected_account_env(
                                config,
                                account.as_ref(),
                                &projection,
                                None,
                            );

                            tracing::info!(
                                account = %account.name,
                                agent = ?account.agent,
                                "Using stored credential account"
                            );
                        }
                        Err(error)
                            if self.account.is_none()
                                && Self::is_unreadable_registry_credential_error(&error) =>
                        {
                            tracing::warn!(
                                account = %account.name,
                                agent = ?account.agent,
                                error = %error,
                                "Ignoring unreadable implicit stored credential account and falling back to environment credentials"
                            );
                            config = config.copy_credentials(self.llm_api.is_none());
                        }
                        Err(error) => return Err(error),
                    }
                }
                ResolvedCredentials::EnvironmentFallback => {
                    // Enable default credential copying (fallback to env vars / system credentials)
                    config = config.copy_credentials(self.llm_api.is_none());
                }
            }
        } else {
            // Host-home mode never materializes a credential in the real
            // HOME ([`Self::project_host_home_credentials`]).
            let (projected, account) =
                self.project_host_home_credentials(config, resolved_credentials).await?;
            config = projected;
            projected_account = account;
        }

        // ---- TPWI M19 (M18 residual 2): the floor's clamped verdict is the LAST word ----
        //
        // Five branches above decide `copy_credentials`, and none of them consults the
        // policy floor. Under a third-party grant `credentials.native-projection` is
        // pinned to `false` even when the configuration does not mention the key — the
        // key's `GrantFloor` is `PinBool { required: false }` — so M17 could show the floor
        // DERIVED the pin and nothing APPLIED it. This is the application.
        //
        // It sits here, after every branch, rather than inside them: a clamp placed in one
        // arm is a clamp the other four do not get, and the arm a given session takes
        // depends on `--home-isolation`, `--account` and whether a registry credential was
        // readable. One choke point is the only shape that cannot be routed around.
        //
        // The verdict is resolved through `ah_config_types::policy_floor` rather than read
        // off the merged document, which is the whole of the residual. A config-load
        // failure yields no verdict and leaves the decision as it was: refusing a launch
        // here on a load hiccup would turn an unrelated configuration typo into a
        // credential-projection failure, and the launch gate
        // (`enforce_third_party_policy_floor`) has already run and is the place that
        // refuses an unreadable layer under a grant.
        {
            let repo_path = self.session_repo_root();
            if let Ok(result) = crate::config::load_config(repo_path.as_deref(), None, None) {
                // `permits(true)`: the consumer's own documented default when the floor has
                // no opinion is "project, unless an LLM proxy is supplying the credential",
                // which is what the five branches above already computed. So a `NoOpinion`
                // verdict must leave their answer untouched — passing `false` here would
                // silently disable credential projection for every non-grant session,
                // which is the documented feature and not a security improvement.
                let verdict = result.clamped_keys.native_credential_projection();
                if !verdict.permits(true) {
                    if config.copy_credentials {
                        tracing::info!(
                            target: "ah::agent::credentials",
                            verdict = ?verdict,
                            "credentials.native-projection is pinned off by the policy floor; \
                             not projecting a native credential file"
                        );
                    }
                    config = config.copy_credentials(false);
                }
            }
        }

        // Set unrestricted mode when running in sandbox
        // TODO: Remove this once sandbox is properly integrated
        //if self.sandboxed() {
        config = config.unrestricted(true);
        //}

        // The per-task tool allow-list. Applied after `unrestricted`, which the
        // agent launchers ignore when a list is set, and refused for an agent
        // whose launcher does not map it: a list that reached an agent which
        // ignores it would leave the agent holding every tool of its CLI while
        // the caller believed it bounded (`AgentSoftware::supports_tool_allow_list`).
        // `--read-only-workspace` is enforced by the Linux sandbox alone; a
        // launch that has none would run with a writable workspace.
        if self.read_only_workspace && (!self.sandboxed() || !cfg!(target_os = "linux")) {
            anyhow::bail!(
                "--read-only-workspace needs the Linux sandbox (--sandbox); without it the \
                 workspace would stay writable"
            );
        }
        sandbox_path_classes_problem(
            self.sandboxed() && cfg!(target_os = "linux"),
            self.sandbox_mode(),
            &self.sandbox_blacklist(),
            &self.mount_ro,
        )
        .map_or(Ok(()), |problem| Err(anyhow::anyhow!(problem)))?;
        if let Some(AllowedToolsArg(tools)) = &self.allowed_tools {
            if !agent_software.supports_tool_allow_list() {
                anyhow::bail!(
                    "--allowed-tools is not supported for agent '{}': its launcher cannot \
                     enforce a tool allow-list, and running it with every tool would ignore \
                     the list ({} tool(s) requested)",
                    agent_software.cli_arg(),
                    tools.len()
                );
            }
            config = config.allowed_tools(Some(tools.clone()));
        }

        // Enable web search if requested
        if self.allow_web_search {
            config = config.web_search(true);
        }

        // Propagate command-trace passthrough env (shim) if available so agent
        // launches get rewritten under the recorder automatically. When a session
        // socket is present we also inject the shim into LD_PRELOAD/DYLD so
        // exec/posix_spawn calls are transparently wrapped.
        if let Ok(session_sock) = std::env::var("AH_CMDTRACE_SESSION_SOCKET") {
            config = config.env("AH_CMDTRACE_SESSION_SOCKET", &session_sock);

            if let Ok(ah_path) = ah_full_path() {
                config = config.env("AH_CMDTRACE_AH_PATH", ah_path);
            }
            if let Ok(parent_sock) = std::env::var("AH_CMDTRACE_PARENT_SOCKET") {
                config = config.env("AH_CMDTRACE_PARENT_SOCKET", parent_sock);
            }

            // Single-source the native command-redirection env (the passthrough
            // marker + `AH_REMOTE_COMMAND_EXEC_SOCKET` selection hook + the
            // command-trace shim `LD_PRELOAD`/`DYLD` merge) through the SAME
            // builder that `PtyRunningAgent::spawn` uses. This makes the native
            // `ah ssh --agent <native>` redirect DECISION + injection defined on
            // top of the `CommandRedirect`/`RunningAgent` seam rather than
            // hand-built here.
            //
            // NOTE ON PROCESS MECHANICS: this live native path stays
            // exec-replace (see `AgentExecutor::exec`) instead of constructing a
            // spawn-owning `PtyRunningAgent`. `ah agent start` runs INSIDE
            // `ah agent record` (the `PassthroughRecorder`), which already OWNS
            // the one-and-only PTY and spawned `ah agent start` as its child;
            // exec-replace puts the agent into THAT PTY. A `PtyRunningAgent::spawn`
            // here would open a SECOND, nested PTY inside the recorder's PTY
            // (double raw-mode/echo/resize hazard), regressing interactivity and
            // the working native-TUI redirection. So we single-source the ENV
            // build (via `command_redirect_agent_env`) while keeping the safe
            // exec-replace process model for this non-nested interactive case.
            //
            // The redirect DECISION is reconstructed from the socket already
            // pending on the agent config (set from `remote_agent_env` →
            // `CommandRedirect::agent_env` via `--agent-flags`, or from the
            // process env for a local passthrough session).
            let preload_var = if cfg!(target_os = "macos") {
                "DYLD_INSERT_LIBRARIES"
            } else {
                "LD_PRELOAD"
            };
            let command_redirect = command_redirect_from_config(&config);
            // Seed the shim merge from the value ALREADY pending on the agent
            // config (NOT `ah`'s process env): for a remote session
            // `remote_agent_env` has set `LD_PRELOAD=<agentharborfs-interpose-shim>` on
            // the config, and the agent must carry BOTH the FS-interpose and
            // command-trace shims. Seeding from the process env (empty) would
            // overwrite the FS shim and the agent's file edits would leak to the
            // local disk.
            let base_preload = config
                .env_vars
                .iter()
                .rev()
                .find(|(k, _)| k == preload_var)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| std::env::var(preload_var).unwrap_or_default());
            let shim_found = find_command_trace_shim().is_some();
            for (k, v) in ah_agents::pty_running_agent::command_redirect_agent_env(
                &command_redirect,
                &base_preload,
            ) {
                config = config.env(k, v);
            }
            if !shim_found {
                tracing::warn!(
                    "AH_CMDTRACE_SESSION_SOCKET set but command-trace shim not found; \
                     passthrough rewrite will be skipped"
                );
            }

            // ACP launch (`--agent acp` / `--acp-agent-cmd`) execs an
            // intermediate `ah tui acp-client` that SPAWNS the real agent.
            // That wrapper would otherwise consume the one-shot passthrough
            // rewrite on ITS launch of the agent (wrapping the agent itself
            // in `ah agent record --passthrough` and clearing the flag), so
            // the agent's OWN launched commands would never be rewritten and
            // would not forward to the remote command-exec service. Arm the
            // skip-guard on the wrapper so it does not rewrite/consume its
            // agent launch; `spawn_and_initialize` strips the guard from the
            // agent's env so the agent's command children ARE rewritten.
            // @spec specs/SSH-Remote-Sessions.md §4.5
            //
            // NATIVE-TUI request capture (`ah agent start --agent <native>`,
            // NO `--acp-agent-cmd`) has the SAME wrapper hazard: when
            // transparent request capture is armed, the agent command is
            // launched INSIDE the `llm-api-proxy raw-tls-mitm-launch` wrapper
            // (`exec_agent_with_optional_request_capture`), which sets up the
            // loopback MITM + connect-redirect (native LD_PRELOAD rule for Rust
            // agents; NODE_OPTIONS + `AH_NODE_CONNECT_REDIRECTS` for Node agents
            // like qwen) and THEN launches the agent. Without the skip-guard the
            // command-trace shim (still LD_PRELOAD-active inside the proxy)
            // rewrites the proxy's launch of the AGENT ITSELF to `ah agent record
            // --passthrough` and routes it to the remote command-exec service —
            // which strips the proxy's connect-redirect env, so a Node agent's
            // connect escapes to the real provider (qwen → aliyun 401). Arm the
            // skip-guard so the proxy's launch of the agent is NOT re-routed (the
            // agent runs LOCALLY under the MITM redirect); `raw-tls-mitm-launch`
            // strips the guard from the agent child env so the agent's OWN tool
            // commands ARE still rewritten and forwarded to the remote.
            // @spec specs/SSH-Remote-Sessions.md §4.5
            if shim_found
                && (self.acp_agent_cmd.is_some()
                    || self.request_capture_should_wrap_agent(agent_software))
            {
                config = config.env("AH_CMDTRACE_SKIP_REWRITE", "1");
            }
        }
        if let Ok(ah_path) = std::env::var("AH_CMDTRACE_AH_PATH") {
            config = config.env("AH_CMDTRACE_AH_PATH", ah_path);
        }

        config = propagate_raw_connect_redirect_env(config);

        if let Some(cmd) = &self.acp_agent_cmd {
            let launch = AcpLaunchCommand::from_command_string(cmd)
                .map_err(|e| anyhow::anyhow!("invalid --acp-agent-cmd: {e}"))?;
            config = config.acp_stdio_command(launch);
        }

        // Configure output settings (format, UI style, and non-interactive mode)
        let output_config = AgentOutputConfig {
            output_format: self.output_format,
            agent_ui_style: self.agent_ui_style,
            non_interactive: self.non_interactive,
        };
        config = config.output_config(output_config);

        // Set task manager socket path if provided
        if let Some(socket_path) = &self.task_manager_socket {
            config = config.task_manager_socket(socket_path.clone());
        }

        // Explicit AH choices win, followed by native configuration, then policy.
        let model = match agent_software {
            AgentSoftware::Codex => {
                // codex-model takes precedence over model.
                self.codex_model.clone().or_else(|| self.model.clone())
            }
            AgentSoftware::Claude => {
                // claude-model takes precedence over model
                self.claude_model.clone().or_else(|| self.model.clone())
            }
            AgentSoftware::Copilot => {
                // copilot-model takes precedence over model
                self.copilot_model.clone().or_else(|| self.model.clone())
            }

            AgentSoftware::Gemini => {
                // gemini-model takes precedence over model
                self.gemini_model.clone().or_else(|| self.model.clone())
            }
            AgentSoftware::Grok => {
                // grok-model takes precedence over model
                self.grok_model.clone().or_else(|| self.model.clone())
            }
            AgentSoftware::Muse => {
                // muse-model takes precedence over model
                self.muse_model.clone().or_else(|| self.model.clone())
            }
            AgentSoftware::Zcode => {
                // zcode-model takes precedence over model
                self.zcode_model.clone().or_else(|| self.model.clone())
            }
            AgentSoftware::MinimaxCode => {
                // minimax-code-model takes precedence over model
                self.minimax_code_model.clone().or_else(|| self.model.clone())
            }
            AgentSoftware::AntiGravity => self.model.clone(),
            AgentSoftware::Acp => self.model.clone(),
            // For other agents, use the general model flag or None
            _ => self.model.clone(),
        };

        let explicit_model = model.filter(|model| !model.trim().is_empty() && model != "default");
        if config.passthrough_selects_model(agent_software) {
            // A model chosen after `--` is the operator's word to the agent
            // itself, so Agent Harbor adds no `--model` of its own, which would
            // put two conflicting model arguments on one argv.
            if let Some(explicit) = explicit_model {
                tracing::warn!(
                    agent = ?agent_software,
                    ignored_model = %explicit,
                    "the arguments after `--` choose the model; not passing Agent Harbor's \
                     --model to the agent"
                );
            }
        } else if let Some(model) =
            explicit_model.or_else(|| self.remote_proxy_model(agent_software, &config))
        {
            // Without an explicit request no `--model` is added and the agent
            // chooses its own default (specs/Model-Selection.md); the one
            // exception is `remote_proxy_model`.
            config = config.model(model);
        }

        // Continuous snapshots are opt-in (`specs/FS-Snapshots/
        // FS-Snapshots-Overview.md` § "Continuous snapshots are opt-in"). The
        // turn-boundary hooks (`--activity …`) only notify the recorder and
        // are always installed; the per-tool-call snapshot hook only when this
        // launch opted in, and it names its provider so it needs no other
        // signal. The agent is told the decision either way, so a snapshot
        // hook an older build left in a settings file takes nothing under a
        // launch that did not opt in. stderr is suppressed so a provider that
        // is unavailable does not pollute the agent's terminal.
        let continuous = self.continuous_snapshot_provider();
        config = config.env(
            crate::continuous_snapshots::CONTINUOUS_SNAPSHOTS_ENV,
            crate::continuous_snapshots::env_value(continuous),
        );
        if let Ok(ah_path) = ah_full_path() {
            config = config.activity_cmd(format!("{ah_path} agent fs snapshot 2>/dev/null"));
            // The agent-reported cache source (`specs/Inbox-Prioritization.md`
            // § "Sources, in order of precedence"); the launcher installs it
            // only where the agent's status line reports its cache. The path is
            // quoted for the shell Claude Code runs it in: Git Bash drops the
            // backslashes of an unquoted Windows path, and any shell splits one
            // with spaces.
            config = config.status_line_cmd(format!(
                "{} agent status-line",
                crate::credentials::service_oauth::shell_quote(&ah_path)
            ));
            if let Some(provider) = continuous {
                config = config.snapshot_cmd(format!(
                    "{ah_path} agent fs snapshot --fs-snapshots {} 2>/dev/null",
                    provider.as_config_str()
                ));
            }
        }

        // Configure MCP servers
        let mut mcp_servers = Vec::new();

        if let Some(config_path) = &self.mcp_config {
            // Expand tilde in path (e.g., ~/file.json -> /home/user/file.json)
            let path_str = config_path.to_string_lossy();
            let expanded_path = if let Some(stripped) = path_str.strip_prefix("~/") {
                if let Some(home) = dirs::home_dir() {
                    home.join(stripped)
                } else {
                    return Err(anyhow::anyhow!(
                        "Cannot expand ~ in path '{}': home directory not found",
                        config_path.display()
                    ));
                }
            } else if path_str == "~" {
                if let Some(home) = dirs::home_dir() {
                    home
                } else {
                    return Err(anyhow::anyhow!("Cannot expand ~: home directory not found"));
                }
            } else {
                config_path.clone()
            };

            match load_mcp_config_file(&expanded_path) {
                Ok(servers) => mcp_servers = servers,
                Err(e) => {
                    return Err(anyhow::anyhow!("Failed to load MCP config file: {}", e));
                }
            }
        }

        // Merge programmatically injected MCP servers (from convenience flags)
        mcp_servers.extend(self.extra_mcp_servers.iter().cloned());

        for server in &mcp_servers {
            if let Err(e) = server.validate() {
                return Err(anyhow::anyhow!("Invalid MCP server configuration: {}", e));
            }
        }

        if !mcp_servers.is_empty() {
            config = config.mcp_servers(mcp_servers);
        }

        crate::sub_session_reporting::configure(
            self.session_id.as_deref(),
            agent_software,
            config.acp_stdio_command.is_some(),
            self.task_manager_socket.is_some(),
            &self.ah_lib,
            &mut config,
        )
        .await?;
        Ok((config, projected_account))
    }

    fn agent_home_session_cleanup_target(
        &self,
        agent: AgentSoftware,
        home_dir: &Path,
    ) -> Option<PathBuf> {
        if !self.home_isolation.enabled() {
            return None;
        }
        if Self::preserve_native_session_files_requested() {
            tracing::debug!(
                agent = ?agent,
                env = PRESERVE_NATIVE_SESSION_FILES_ENV,
                "Skipping native session cleanup because preservation was requested"
            );
            return None;
        }

        let expected_home = match self.build_home_dir(agent) {
            Ok(path) => path,
            Err(error) => {
                tracing::warn!(
                    agent = ?agent,
                    error = %error,
                    "Could not resolve AH-managed agent home for native session cleanup"
                );
                return None;
            }
        };

        if expected_home != home_dir {
            tracing::warn!(
                agent = ?agent,
                expected = %expected_home.display(),
                actual = %home_dir.display(),
                "Skipping native session cleanup because launch HOME is not the AH-managed agent home"
            );
            return None;
        }

        Some(home_dir.to_path_buf())
    }

    fn preserve_native_session_files_requested() -> bool {
        std::env::var(PRESERVE_NATIVE_SESSION_FILES_ENV)
            .ok()
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
            .unwrap_or(false)
    }

    /// Bind the append-only endpoint this launch's sandboxed agent reaches its
    /// supervisor through, when there is a supervisor to reach.
    ///
    /// `None` is the ordinary answer, not a failure: nothing launched this
    /// process inside a supervised session, so there is no queue to publish to
    /// and no endpoint to bind. The two *loud* `None`s are an endpoint that
    /// could not be bound and a supervised launch with no session id of its
    /// own, because in both a confirmation will go unreported and the operator
    /// has to be able to see why. A failure here never fails the launch: the
    /// agent's work is not the notification. Bound by the Linux and the macOS
    /// sandbox arms.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn bind_supervisor_notify_endpoint(
        &self,
        config: &AgentLaunchConfig,
    ) -> Option<crate::supervisor_notify::SupervisorNotifyEndpoint> {
        use crate::supervisor_notify::{SupervisorNotifyEndpoint, SupervisorNotifyScope};

        let supervisor = crate::session_progress::supervisor_channel_from_env()?;
        let database = match supervisor.database {
            Some(database) => database,
            None => match ah_local_db::Database::default_daemon_path() {
                Ok(database) => database,
                Err(error) => {
                    tracing::warn!(
                        "a supervising session was named but its daemon database could not be \
                         resolved, so a confirmation from this sub-session will not reach it: \
                         {error:#}"
                    );
                    return None;
                }
            },
        };
        // The confirming session is the substrate's, never the peer's: the
        // endpoint attributes every confirmation to the session this launch
        // recorded, so an agent cannot report a finding on another session's
        // behalf. Without one there is nothing to attribute to, and composing
        // an event pointing at an empty session is what
        // `verify_confirmation`'s blank-session gate already refuses.
        let Some(confirming_session) =
            self.session_id.as_deref().map(str::trim).filter(|value| !value.is_empty())
        else {
            tracing::warn!(
                supervising_session = %supervisor.session_id,
                "this launch is supervised but has no session id of its own, so a confirmation \
                 from it could not be attributed and no notification endpoint was bound"
            );
            return None;
        };
        let scope = SupervisorNotifyScope {
            remote_server: std::env::var("AH_REMOTE_SERVER")
                .ok()
                .filter(|value| !value.trim().is_empty()),
            recipient_session: supervisor.session_id,
            // The direct parent sub-session reporting resolved for this launch,
            // read from the agent's command environment where it was put —
            // never from this process's own, which may name an ancestor.
            parent_session: config
                .env_vars
                .iter()
                .find(|(key, _)| key == crate::session_progress::ENV_PARENT_SESSION_ID)
                .map(|(_, value)| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            database,
            org_id: std::env::var(crate::session_progress::ENV_TENANT_ID)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string()),
            confirming_session: confirming_session.to_string(),
            workspace_root: crate::supervisor_notify::workspace_root_for(&config.working_dir),
        };
        match SupervisorNotifyEndpoint::bind(scope) {
            Ok(endpoint) => Some(endpoint),
            Err(error) => {
                tracing::warn!(
                    "could not bind the supervisor notification endpoint, so a confirmation \
                     from this sub-session will not reach its supervisor: {error:#}"
                );
                None
            }
        }
    }

    async fn prune_agent_home_session_artifacts_after_supervised_run(
        &self,
        agent: AgentSoftware,
        home_dir: &Path,
    ) {
        if self.agent_home_session_cleanup_target(agent, home_dir).is_none() {
            return;
        }

        Self::prune_agent_home_session_artifacts(agent, home_dir).await;
    }

    fn agent_home_session_artifact_relative_paths(agent: AgentSoftware) -> Vec<PathBuf> {
        match agent {
            AgentSoftware::Claude => vec![PathBuf::from(".claude/projects")],
            AgentSoftware::Codex => vec![
                PathBuf::from(".codex/sessions"),
                PathBuf::from(".codex/history.jsonl"),
            ],
            AgentSoftware::Goose => vec![
                // Goose's store and logs are PLATFORM-SPECIFIC (it resolves them
                // through `etcetera`, which ignores XDG on Windows), so both come
                // from the single shared derivation rather than a hardcoded XDG
                // path — otherwise supervised runs would leak the real session
                // store on Windows while pruning a directory goose never writes.
                ah_core::agent_paths::goose_sessions_dir_relative(),
                ah_core::agent_paths::goose_logs_dir_relative(),
            ],
            AgentSoftware::Opencode => {
                // Current opencode (1.2+) stores the whole session in a single
                // SQLite db at .local/share/opencode/opencode.db — a SIBLING of
                // the legacy sessions/ and storage/ dirs below, so it must be
                // listed explicitly or the SQLite session leaks across
                // supervised runs. See crates/ah-agents/src/opencode_session/
                // session_writer.rs (file_extension "db", opencode.db). The
                // agent home's launch pins `XDG_DATA_HOME` below it, so the
                // home-relative default data dir is the one in use on every
                // platform (`ah_core::agent_paths`).
                let data = ah_core::agent_paths::opencode_data_dir_relative();
                vec![
                    data.join("opencode.db"),
                    data.join("sessions"),
                    data.join("storage").join("session"),
                    data.join("storage").join("message"),
                    data.join("storage").join("part"),
                ]
            }
            AgentSoftware::Grok => vec![PathBuf::from(".grok/sessions")],
            AgentSoftware::Gemini => vec![
                // Gemini CLI persists per-project auto-sessions (and named
                // checkpoints, logs, chats) under .gemini/tmp/<projId>/. Prune the
                // whole temp root so supervised sessions do not leak across runs.
                // See crates/ah-agents/src/gemini_session/session_writer.rs
                // (auto-session `chats/session-*.jsonl`).
                PathBuf::from(".gemini/tmp"),
            ],
            AgentSoftware::Qwen => vec![
                // Qwen Code (a Gemini CLI fork that DIVERGED from gemini's scheme)
                // persists per-project sessions as a claude-code-style parentUuid
                // JSONL under .qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl
                // (plus a per-project .qwen/tmp/<hash>/ for checkpoints). Prune both
                // roots so supervised sessions do not leak across runs. See
                // crates/ah-agents/src/qwen_session/session_writer.rs.
                PathBuf::from(".qwen/projects"),
                PathBuf::from(".qwen/tmp"),
            ],
            AgentSoftware::AntiGravity => vec![
                // agy persists conversations three ways under its shared Gemini
                // home: the SQLite trajectory stores, the transcript mirrors,
                // and the cross-conversation prompt history. Prune all three so
                // supervised sessions do not leak across runs.
                PathBuf::from(".gemini/antigravity-cli/conversations"),
                PathBuf::from(".gemini/antigravity-cli/brain"),
                PathBuf::from(".gemini/antigravity-cli/history.jsonl"),
            ],
            AgentSoftware::Muse => {
                // Muse's session logs and the SQLite index that lists them
                // (`session/list`, the picker, `resume --last`) go together,
                // so no index row is left naming a pruned session; Muse
                // recreates the index on its next start (verified with
                // 1.4.8, campaign M5). The rewind bookkeeping names sessions
                // too. The MSP view cache lives inside `sessions/`.
                let data = PathBuf::from(".local/share/muse");
                vec![
                    data.join("sessions"),
                    data.join("session-index.db"),
                    data.join("session-index.db-wal"),
                    data.join("session-index.db-shm"),
                    data.join("rewind-progress-v2"),
                ]
            }
            AgentSoftware::Zcode => {
                // ZCode keeps every session in one SQLite store (WAL mode,
                // specs/3rd-Party-Agents/Zai-ZCode.md § Where are chat sessions
                // stored?); the store and its WAL/shared-memory files go
                // together so no half-checkpointed session is left behind.
                let db = PathBuf::from(".zcode/cli/db");
                vec![
                    db.join("db.sqlite"),
                    db.join("db.sqlite-wal"),
                    db.join("db.sqlite-shm"),
                ]
            }
            AgentSoftware::MinimaxCode => {
                // MiniMax Code keeps each session's history in
                // `v2/sessions/<dated>/<id>/` and indexes it in SQLite
                // (specs/3rd-Party-Agents/MiniMax-Code.md § Where are chat
                // sessions stored?); the directory tree and the index travel
                // together.
                let v2 = PathBuf::from(".minimax/v2");
                vec![v2.join("sessions"), v2.join("sqlite")]
            }
            _ => Vec::new(),
        }
    }

    fn agent_home_session_artifact_relative_path_is_safe(relative_path: &Path) -> bool {
        let mut has_component = false;
        for component in relative_path.components() {
            match component {
                std::path::Component::Normal(_) => has_component = true,
                _ => return false,
            }
        }
        has_component
    }

    async fn agent_home_session_artifact_has_symlink_ancestor(
        home_dir: &Path,
        relative_path: &Path,
    ) -> std::io::Result<bool> {
        let mut current = home_dir.to_path_buf();
        let mut components = relative_path.components().peekable();

        while let Some(component) = components.next() {
            let std::path::Component::Normal(name) = component else {
                return Ok(true);
            };
            if components.peek().is_none() {
                break;
            }

            current.push(name);
            match tokio::fs::symlink_metadata(&current).await {
                Ok(metadata) if metadata.file_type().is_symlink() => return Ok(true),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(error),
            }
        }

        Ok(false)
    }

    async fn prune_agent_home_session_artifacts(
        agent: AgentSoftware,
        home_dir: &Path,
    ) -> AgentHomeSessionPruneReport {
        let mut report = AgentHomeSessionPruneReport::default();

        for relative_path in Self::agent_home_session_artifact_relative_paths(agent) {
            if !Self::agent_home_session_artifact_relative_path_is_safe(&relative_path) {
                report.failed_paths += 1;
                tracing::warn!(
                    agent = ?agent,
                    path = %relative_path.display(),
                    "Refusing to prune invalid native session artifact path"
                );
                continue;
            }

            let path = home_dir.join(&relative_path);
            if !path.starts_with(home_dir) {
                report.failed_paths += 1;
                tracing::warn!(
                    agent = ?agent,
                    path = %path.display(),
                    home = %home_dir.display(),
                    "Refusing to prune native session artifact outside AH-managed home"
                );
                continue;
            }

            match Self::agent_home_session_artifact_has_symlink_ancestor(home_dir, &relative_path)
                .await
            {
                Ok(true) => {
                    report.failed_paths += 1;
                    tracing::warn!(
                        agent = ?agent,
                        path = %path.display(),
                        "Refusing to prune native session artifact through a symlinked ancestor"
                    );
                    continue;
                }
                Ok(false) => {}
                Err(error) => {
                    report.failed_paths += 1;
                    tracing::warn!(
                        agent = ?agent,
                        path = %path.display(),
                        error = %error,
                        "Could not inspect native session artifact ancestors for cleanup"
                    );
                    continue;
                }
            }

            let metadata = match tokio::fs::symlink_metadata(&path).await {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    report.failed_paths += 1;
                    tracing::warn!(
                        agent = ?agent,
                        path = %path.display(),
                        error = %error,
                        "Could not inspect native session artifact for cleanup"
                    );
                    continue;
                }
            };

            let remove_result = if metadata.file_type().is_symlink() || metadata.is_file() {
                tokio::fs::remove_file(&path).await
            } else if metadata.is_dir() {
                tokio::fs::remove_dir_all(&path).await
            } else {
                continue;
            };

            match remove_result {
                Ok(()) => {
                    report.removed_paths += 1;
                    tracing::debug!(
                        agent = ?agent,
                        path = %path.display(),
                        "Pruned redundant native session artifact from AH-managed home"
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    report.failed_paths += 1;
                    tracing::warn!(
                        agent = ?agent,
                        path = %path.display(),
                        error = %error,
                        "Failed to prune redundant native session artifact from AH-managed home"
                    );
                }
            }
        }

        if report.removed_paths > 0 || report.failed_paths > 0 {
            tracing::info!(
                agent = ?agent,
                home = %home_dir.display(),
                removed = report.removed_paths,
                failed = report.failed_paths,
                "Native session artifact cleanup finished"
            );
        }

        report
    }

    /// Give an agent launched into its AH-managed home the launcher's cache
    /// locations, through this process's environment, which every adapter and
    /// every execution path (raw exec, spawn, the sandbox allowlist) inherits.
    /// The values are this process's own effective locations, so Agent
    /// Harbor's own behaviour is unchanged.
    ///
    /// @spec specs/Credentials-Management.md#developer-caches-in-an-ah-managed-home
    fn export_developer_cache_env(&self) {
        if self.home_isolation.enabled() {
            crate::agent::managed_home_env::export_developer_cache_env();
        }
    }

    /// Build the home directory path for the agent
    fn build_home_dir(&self, agent_software: AgentSoftware) -> anyhow::Result<PathBuf> {
        Ok(Self::managed_agent_home_path(
            &ah_managed_state_root()?,
            agent_software,
        ))
    }
}

/// What monitoring an agent launched by `ah agent start` actually gets, as
/// told to the agent in `AH_MONITORING_CAPABILITIES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MonitoringProfile {
    /// `--no-monitoring`.
    Disabled,
    /// Monitoring is on but no transparent-capture wrapper runs around the
    /// agent: capture was not requested, the agent has no capture route, or
    /// the proxy or its redirect shim could not be found.
    Uncaptured,
    /// A transparent-capture wrapper runs the agent.
    Captured,
}

/// The `AH_MONITORING_CAPABILITIES` value for `profile`.
///
/// It uses the shape of the AHR monitoring capability event
/// (`specs/LLM-Request-Capture.md` §"Monitoring Capability Model") and claims
/// request capture only for [`MonitoringProfile::Captured`], which is set on
/// the command only once the wrapper exists. Event fusion is reported from
/// this process's view; the recorder can also fuse native session files, and
/// its AHR event is the authoritative record.
fn monitoring_capabilities_json(profile: MonitoringProfile) -> String {
    match profile {
        MonitoringProfile::Captured => serde_json::json!({
            "enabled": true,
            "transport": "transparent-mitm-or-proxy",
            "llm_request_capture": true,
            "token_usage_source": "provider-response",
            "tool_boundary_source": "llm-proxy+session-file",
            "snapshot_indicators": true,
            "event_fusion": "full",
        }),
        MonitoringProfile::Uncaptured => serde_json::json!({
            "enabled": true,
            "transport": "command-trace/session-hooks",
            "llm_request_capture": false,
            "token_usage_source": "session-file-if-available",
            "tool_boundary_source": "session-file-or-command-trace",
            "snapshot_indicators": true,
            "event_fusion": "degraded",
        }),
        MonitoringProfile::Disabled => serde_json::json!({
            "enabled": false,
            "transport": "none",
            "llm_request_capture": false,
            "token_usage_source": "none",
            "tool_boundary_source": "session-file-if-available",
            "snapshot_indicators": false,
            "event_fusion": "session-files-only",
        }),
    }
    .to_string()
}

// ---------------------------------------------------------------------------
// VM sandbox helpers
// ---------------------------------------------------------------------------

/// Clean up a temporary VM by stopping and deleting it.
///
/// This is called after the VM task has completed (or failed) to ensure
/// temporary VMs do not accumulate. Errors during cleanup are logged as
/// warnings rather than propagated, since the main operation has already
/// finished.
fn cleanup_temporary_vm(orchestrator: &dyn VmOrchestrator, vm_id: &ah_vm::VmId) {
    tracing::info!(vm_id = %vm_id, "cleaning up temporary VM");
    if let Err(e) = orchestrator.stop_vm(vm_id, true) {
        tracing::warn!(
            vm_id = %vm_id,
            error = %e,
            "failed to stop temporary VM during cleanup"
        );
    }
    if let Err(e) = orchestrator.delete_vm(vm_id, true) {
        tracing::warn!(
            vm_id = %vm_id,
            error = %e,
            "failed to delete temporary VM during cleanup"
        );
    }
}

fn spawn_temporary_vm_cleanup_watchdog(vm_id: &ah_vm::VmId, orchestrator_id: &str) {
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            tracing::warn!(
                vm_id = %vm_id,
                orchestrator_id,
                error = %err,
                "cleanup watchdog: could not resolve current ah executable"
            );
            return;
        }
    };
    let args = temporary_vm_cleanup_watchdog_args(vm_id, orchestrator_id, std::process::id());
    match crate::agent::vm_session_launcher::spawn_vm_cleanup_watchdog_process(&executable, &args) {
        Ok(watchdog_pid) => {
            tracing::info!(
                vm_id = %vm_id,
                orchestrator_id,
                watchdog_pid,
                "spawned temporary VM cleanup watchdog"
            );
        }
        Err(err) => {
            tracing::warn!(
                vm_id = %vm_id,
                orchestrator_id,
                error = %err,
                "failed to spawn temporary VM cleanup watchdog"
            );
        }
    }
}

fn temporary_vm_cleanup_watchdog_args(
    vm_id: &ah_vm::VmId,
    orchestrator_id: &str,
    parent_pid: u32,
) -> Vec<OsString> {
    vec![
        OsString::from("vm"),
        OsString::from("--orchestrator"),
        OsString::from(orchestrator_id),
        OsString::from("cleanup-watchdog"),
        OsString::from(vm_id),
        OsString::from("--parent-pid"),
        OsString::from(parent_pid.to_string()),
    ]
}

// The legacy URL-based VM REST helpers (`create_task_via_rest_url`,
// `stream_task_output_url`) and the M4–M6 SSH-tunnel + cred-mount
// transport were retired in LR4. The live `ah agent start --sandbox vm`
// flow now goes through the mint+enroll+QUIC-dispatch pipeline in
// `crate::agent::vm_provisioning`.

// ---------------------------------------------------------------------------
// SC22 D4: the SC10 legacy dual-REST-hop devcontainer helpers
// (`find_devcontainer_json`, `DevcontainerTaskRequest`,
// `DevcontainerTaskResponse`, `build_devcontainer_task_request`,
// `create_task_via_rest`, `stream_task_output`) were removed when the
// `AH_DEVCONTAINER_LEGACY_REST_HOP=1` escape hatch retired. All
// devcontainer dispatches now flow through the unified
// `POST /api/v1/vm-sessions/launch` pipeline; see
// `Self::run_in_devcontainer_via_unified_launcher`.
// ---------------------------------------------------------------------------

/// SC8: render the host's session-events SSE stream to stdout for a
/// VM-resident recorder session.
///
fn write_text_with_trailing_newline<W>(
    mut writer: W,
    text: &str,
    error_context: &'static str,
) -> anyhow::Result<()>
where
    W: std::io::Write,
{
    writer.write_all(text.as_bytes()).context(error_context)?;
    if !text.ends_with('\n') {
        writer.write_all(b"\n").context(error_context)?;
    }
    writer.flush().context(error_context)?;
    Ok(())
}

/// After `vm-sessions/launch` returns `agent_exited`, the in-VM
/// recorder has already streamed AHR records to the host's
/// `recording/append` endpoint. This helper opens the host's existing
/// SSE endpoint (`GET /api/v1/sessions/{id}/events`), pulls the
/// historical `SessionEvent` replay reconstructed from the AHR file,
/// renders each event as a single line on stdout, and returns when the
/// stream closes (which happens once the history is exhausted because
/// no live broadcaster is registered for VM sessions on the host).
///
/// The renderer is intentionally minimal: it surfaces the same
/// `SessionEvent` payloads the local-session renderer would show. PTY
/// byte streams captured by the recorder do NOT travel through this
/// endpoint; the canonical record for them is the AHR file the host
/// just ingested under `recordings_dir/<session_id>/events.ahr`,
/// inspectable via `ah session show <id>` and `ah ahr`-style tools.
pub(crate) async fn render_host_sse_session_events(
    base_url: &str,
    session_id: &str,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::io::Write;

    let url = format!(
        "{}/api/v1/sessions/{}/events",
        base_url.trim_end_matches('/'),
        session_id
    );
    // Trusts the CA the server's catalog entry names (`ca_cert_file`) and
    // nothing else: there is no switch that turns certificate verification
    // off (the former `AH_INSECURE_TLS` toggle was removed, operator decision
    // 2026-11-21). A hub with an internal or self-signed certificate is
    // trusted by registering its CA file in the catalog entry.
    let builder = ah_rest_client::trust::client_builder(base_url)
        .connect_timeout(std::time::Duration::from_secs(5));
    let client = builder.build().context("build SSE reqwest client")?;

    tracing::debug!(url = %url, session_id, "SC8: opening host SSE session-events stream");
    let resp = client
        .get(&url)
        .header("accept", "text/event-stream")
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("SSE {url} returned HTTP {status}: {body}");
    }

    // The events endpoint emits the history first then would block on
    // the live broadcaster — we hard-cap our subscription window so a
    // missing broadcaster (no live writer registered for VM sessions
    // on the host) doesn't deadlock the CLI. The in-VM upload is
    // already complete by the time we get here, so the history alone
    // is sufficient.
    //
    // We parse SSE frames by hand instead of pulling in a reqwest-
    // sse crate: SSE is a line-based protocol where each event is a
    // run of lines terminated by a blank line; the line we render is
    // the `data: <payload>` line(s).
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut event_count: usize = 0;
    let mut buf: Vec<u8> = Vec::new();
    let mut resp = resp;
    loop {
        let chunk = tokio::select! {
            chunk = resp.chunk() => chunk,
            _ = tokio::time::sleep_until(deadline) => {
                tracing::debug!(
                    session_id,
                    event_count,
                    "SC8: SSE renderer hit 5s deadline; exiting"
                );
                break;
            }
        };
        match chunk {
            Ok(Some(bytes)) => {
                buf.extend_from_slice(&bytes);
                // Consume complete lines (LF-terminated).
                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    let line_str = String::from_utf8_lossy(&line);
                    let trimmed = line_str.trim_end_matches(['\n', '\r']);
                    if let Some(rest) = trimmed.strip_prefix("data: ") {
                        event_count += 1;
                        // Render the raw JSON payload; users can pipe
                        // the CLI through `jq` for structured output.
                        // Many SC8 demos will produce zero rows here
                        // because the agent ran headless and the AHR
                        // only contains PTY data — no SessionEvent
                        // payloads. The path still proves the SSE
                        // subscription is reaching the right session.
                        writeln!(std::io::stdout().lock(), "[session-event] {rest}")
                            .context("failed to write session event")?;
                    }
                }
            }
            Ok(None) => break, // stream closed cleanly
            Err(err) => {
                tracing::debug!(error = %err, "SC8 SSE read error; closing renderer");
                break;
            }
        }
    }
    tracing::info!(
        session_id,
        event_count,
        "SC8: host SSE session-events render complete"
    );
    Ok(())
}

fn daemon_endpoints_from_pid_file(
    pid: Option<&crate::daemon::DaemonPidFile>,
    fallback_rest_port: u16,
) -> VmSessionDaemonEndpoints {
    let base_url = pid
        .and_then(|pid| pid.rest.as_ref())
        .map(|endpoint| endpoint_url("http", endpoint))
        .unwrap_or_else(|| format!("http://127.0.0.1:{fallback_rest_port}"));
    let fleet_url = pid
        .and_then(|pid| pid.fleet.as_ref())
        .map(|endpoint| endpoint_url("https", endpoint));
    VmSessionDaemonEndpoints {
        base_url,
        fleet_url,
        fleet_required: true,
    }
}

fn vm_session_daemon_context_from_current_env() -> VmSessionDaemonContext {
    let pid_file_path = crate::daemon::resolve_active_pid_file_path();
    let control_sock_path = vm_session_daemon_control_socket_path(
        &pid_file_path,
        crate::daemon::resolve_control_socket_path(None),
    );
    VmSessionDaemonContext {
        pid_file_path,
        control_sock_path,
        spawn_env: vm_session_daemon_spawn_env_from_current_env(),
    }
}

fn vm_session_daemon_spawn_env_from_current_env() -> Vec<(OsString, OsString)> {
    std::env::vars_os()
        .filter(|(key, _)| should_preserve_env_for_vm_session_daemon(key))
        .collect()
}

fn should_preserve_env_for_vm_session_daemon(key: &OsStr) -> bool {
    if !INTERNAL_ENV_VARS.iter().any(|internal| key == OsStr::new(internal)) {
        return true;
    }

    matches!(
        key.to_str(),
        Some("AH_DAEMON_CONTROL_SOCK" | "AH_DAEMON_DB_PATH" | "AH_DAEMON_PID_FILE" | "AH_HOME")
    )
}

fn vm_session_daemon_options_for(
    executable: PathBuf,
    log_file: PathBuf,
    pid_file_path: PathBuf,
    control_sock_path: PathBuf,
    spawn_env: Vec<(OsString, OsString)>,
) -> ah_server::client::EnsureDaemonOptions {
    let payload_version = crate::daemon::payload_version_for_executable(&executable);
    let mut spawn_env = spawn_env;
    let socket_dir = control_sock_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let acp_sock_path = {
        let dir = socket_dir.to_string_lossy();
        let dir = dir.trim_end_matches(['/', '\\']);
        if dir.is_empty() {
            PathBuf::from("acp.sock")
        } else {
            PathBuf::from(format!("{dir}/acp.sock"))
        }
    };
    set_vm_session_daemon_spawn_env_override(
        &mut spawn_env,
        "AH_DAEMON_PAYLOAD_VERSION",
        OsStr::new(&payload_version),
    );
    set_vm_session_daemon_spawn_env_override(
        &mut spawn_env,
        "AH_DAEMON_PID_FILE",
        pid_file_path.as_os_str(),
    );
    set_vm_session_daemon_spawn_env_override(
        &mut spawn_env,
        "AH_DAEMON_CONTROL_SOCK",
        control_sock_path.as_os_str(),
    );
    set_vm_session_daemon_spawn_env_override(
        &mut spawn_env,
        "AH_SOCKET_DIR",
        socket_dir.as_os_str(),
    );

    ah_server::client::EnsureDaemonOptions {
        pid_file_path,
        control_sock_path,
        spawn_args: vec![
            executable.into_os_string(),
            "--log-file".into(),
            log_file.into_os_string(),
            "server".into(),
            "start".into(),
            "--no-access-point-loop".into(),
            "--fleet-listen".into(),
            "127.0.0.1:0".into(),
            "--rest-port".into(),
            "0".into(),
            "--acp-uds".into(),
            acp_sock_path.into_os_string(),
        ],
        spawn_env,
        expected_version: Some(payload_version),
        version_match: ah_server::client::PayloadVersionMatch::Exact,
        overall_timeout: ah_server::client::daemon_discovery_timeout(),
        launchd_registration: None,
    }
}

fn set_vm_session_daemon_spawn_env_override(
    env: &mut Vec<(OsString, OsString)>,
    key: &str,
    value: &OsStr,
) {
    env.retain(|(existing, _)| existing != OsStr::new(key));
    env.push((OsString::from(key), value.to_os_string()));
}

fn vm_session_daemon_control_socket_path(pid_file_path: &Path, fallback: PathBuf) -> PathBuf {
    match crate::daemon::read_pid_file_opt(pid_file_path) {
        Ok(Some(pid_file)) if crate::daemon::is_pid_alive(pid_file.pid) => pid_file.control_sock,
        _ => fallback,
    }
}

async fn ensure_vm_session_daemon_endpoints_once(
    opts: ah_server::client::EnsureDaemonOptions,
) -> anyhow::Result<VmSessionDaemonEndpoints> {
    let pid_file_path = opts.pid_file_path.clone();
    let timeout = opts.overall_timeout;
    let stream = crate::daemon::launchd_start::ensure_daemon_running(opts)
        .await
        .context("ensuring fleet-capable local daemon is running for VM session launch")?;
    drop(stream);

    wait_for_vm_session_daemon_endpoints(&pid_file_path, timeout).await
}

async fn restart_vm_session_daemon_from_pid_file(
    pid_file_path: &Path,
    control_sock_path: &Path,
) -> anyhow::Result<()> {
    if let Some(pid_file) = crate::daemon::read_pid_file_opt(pid_file_path)
        .with_context(|| format!("reading daemon PID file {}", pid_file_path.display()))?
    {
        if pid_file.pid == std::process::id() {
            anyhow::bail!(
                "refusing to restart local daemon recorded in {} because it points at the current process",
                pid_file_path.display()
            );
        }
        if crate::daemon::is_pid_alive(pid_file.pid) {
            terminate_vm_session_daemon_process(pid_file.pid)
                .with_context(|| format!("sending SIGTERM to local daemon pid {}", pid_file.pid))?;
            wait_for_vm_session_daemon_to_exit(pid_file.pid).await;
        }
    }

    let _ = tokio::fs::remove_file(control_sock_path).await;
    let _ = tokio::fs::remove_file(pid_file_path).await;
    Ok(())
}

fn terminate_vm_session_daemon_process(pid: u32) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::NotFound {
            return Ok(());
        }
        Err(err).context("kill(SIGTERM) failed")
    }

    #[cfg(windows)]
    {
        let status = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status()
            .context("launching taskkill")?;
        if status.success() {
            Ok(())
        } else {
            anyhow::bail!("taskkill failed with status {status}")
        }
    }
}

async fn wait_for_vm_session_daemon_to_exit(pid: u32) {
    let deadline = tokio::time::Instant::now() + VM_SESSION_DAEMON_RESTART_GRACE;
    while tokio::time::Instant::now() < deadline {
        if !crate::daemon::is_pid_alive(pid) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tracing::warn!(
        pid,
        grace = ?VM_SESSION_DAEMON_RESTART_GRACE,
        "local Agent Harbor daemon still appears alive after SIGTERM; continuing VM session restart"
    );
}

async fn wait_for_vm_session_daemon_endpoints(
    pid_file_path: &Path,
    timeout: std::time::Duration,
) -> anyhow::Result<VmSessionDaemonEndpoints> {
    wait_for_vm_session_daemon_endpoints_with_grace(
        pid_file_path,
        timeout,
        VM_SESSION_DAEMON_PUBLICATION_GRACE,
    )
    .await
}

async fn wait_for_vm_session_daemon_endpoints_with_grace(
    pid_file_path: &Path,
    timeout: std::time::Duration,
    publication_grace: std::time::Duration,
) -> anyhow::Result<VmSessionDaemonEndpoints> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last_error = format!("PID file {} is not present", pid_file_path.display());
    let mut missing_fleet_since: Option<(u32, tokio::time::Instant)> = None;

    loop {
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "local Agent Harbor daemon did not publish REST and fleet endpoints in {} within {:?}: {}",
                pid_file_path.display(),
                timeout,
                last_error
            );
        }

        match crate::daemon::read_pid_file_opt(pid_file_path) {
            Ok(Some(pid_file)) => {
                if !crate::daemon::is_pid_alive(pid_file.pid) {
                    last_error = format!("daemon pid {} is not alive", pid_file.pid);
                    missing_fleet_since = None;
                } else if pid_file.rest.is_none() {
                    last_error = "daemon PID file does not advertise a REST endpoint".to_string();
                    missing_fleet_since = None;
                } else if pid_file.fleet.is_none() {
                    last_error = "daemon PID file does not advertise a fleet endpoint".to_string();
                    let now = tokio::time::Instant::now();
                    match missing_fleet_since {
                        Some((pid, since))
                            if pid == pid_file.pid
                                && now.saturating_duration_since(since) >= publication_grace =>
                        {
                            anyhow::bail!(
                                "local Agent Harbor daemon PID file {} remained incompatible with VM session launch for {:?}: {}",
                                pid_file_path.display(),
                                publication_grace,
                                last_error
                            );
                        }
                        Some((pid, _)) if pid == pid_file.pid => {}
                        _ => missing_fleet_since = Some((pid_file.pid, now)),
                    }
                } else {
                    let rest_port = pid_file.rest.as_ref().expect("checked above").port;
                    return Ok(daemon_endpoints_from_pid_file(Some(&pid_file), rest_port));
                }
            }
            Ok(None) => {
                last_error = format!("PID file {} is not present", pid_file_path.display());
                missing_fleet_since = None;
            }
            Err(err) => {
                last_error = format!(
                    "failed to read daemon PID file {}: {err:#}",
                    pid_file_path.display()
                );
                missing_fleet_since = None;
            }
        }

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

fn guest_callback_url_for_vm_session(url: &str, args: &AgentStartArgs) -> anyhow::Result<String> {
    if uses_qemu_user_networking(args) {
        rewrite_localhost_url_host(url, "10.0.2.2")
            .with_context(|| format!("rewrite local daemon URL for QEMU guest callback: {url}"))
    } else {
        Ok(url.to_string())
    }
}

fn uses_qemu_user_networking(args: &AgentStartArgs) -> bool {
    super::remote_llm_proxy::guest::qemu_user_networking(&args.vm_orchestrator)
}

/// [`AgentStartArgs::guest_network`] for `target` and `vm_orchestrator`, for
/// the launchers that hold no [`AgentStartArgs`]. A devcontainer's network is
/// `AH_DEVCONTAINER_NETWORK`, as the devcontainer launcher reads it.
pub(crate) fn guest_network_for(
    target: ExecutionTarget,
    vm_orchestrator: &str,
) -> Option<super::remote_llm_proxy::guest::GuestNetwork> {
    use super::remote_llm_proxy::guest::GuestNetwork;
    match target {
        ExecutionTarget::Devcontainer => Some(GuestNetwork::devcontainer(
            std::env::var("AH_DEVCONTAINER_NETWORK").ok().as_deref(),
        )),
        ExecutionTarget::Vm => Some(GuestNetwork::vm(vm_orchestrator)),
        _ => None,
    }
}

fn rewrite_localhost_url_host(url: &str, replacement_host: &str) -> anyhow::Result<String> {
    let mut parsed = url::Url::parse(url)?;
    let is_loopback = match parsed.host() {
        Some(url::Host::Ipv4(addr)) => addr.is_loopback(),
        Some(url::Host::Ipv6(addr)) => addr.is_loopback(),
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    if is_loopback {
        parsed
            .set_host(Some(replacement_host))
            .map_err(|_| anyhow::anyhow!("invalid replacement URL host '{replacement_host}'"))?;
    }
    Ok(parsed.to_string())
}

fn endpoint_url(scheme: &str, endpoint: &crate::daemon::RestEndpoint) -> String {
    format!(
        "{scheme}://{}:{}",
        host_for_url(&endpoint.host),
        endpoint.port
    )
}

fn host_for_url(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

/// Clean up a prepared workspace after execution completes.
///
/// Looks up the appropriate filesystem snapshot provider based on the
/// cleanup token prefix and invokes cleanup. Cleanup failures are returned so
/// a successful agent run cannot hide a still-live durable resource.
async fn cleanup_prepared_workspace(workspace: &PreparedWorkspace) -> anyhow::Result<()> {
    cleanup_prepared_workspace_with(workspace, false).await
}

/// [`cleanup_prepared_workspace`] right after the session in the workspace's
/// branch view ended: a clone dataset still held while the view's mount
/// namespace is released is waited out (up to 6.3 s) instead of failing
/// (`specs/Task-Resource-Management.md`, "Processes a session leaves behind").
async fn cleanup_prepared_workspace_after_session(
    workspace: &PreparedWorkspace,
) -> anyhow::Result<()> {
    cleanup_prepared_workspace_with(workspace, true).await
}

async fn cleanup_prepared_workspace_with(
    workspace: &PreparedWorkspace,
    after_session: bool,
) -> anyhow::Result<()> {
    if workspace.provider == ah_fs_snapshots::SnapshotProviderKind::Disable {
        tracing::debug!(
            "skipping cleanup for disabled provider workspace: {}",
            workspace.exec_path.display()
        );
        return Ok(());
    }

    tracing::info!(
        "cleaning up workspace: {} (token: {})",
        workspace.exec_path.display(),
        workspace.cleanup_token
    );

    let cleanup = super::workspace::WorkspaceCleanupArgs {
        cleanup_token: workspace.cleanup_token.clone(),
        exec_path: workspace.exec_path.clone(),
    };
    if after_session {
        cleanup.run_after_session().await
    } else {
        cleanup.run(None).await
    }
    .with_context(|| {
        format!(
            "failed to clean up workspace {} with token {}",
            workspace.exec_path.display(),
            workspace.cleanup_token
        )
    })?;
    tracing::info!(
        "successfully cleaned up workspace: {}",
        workspace.exec_path.display()
    );
    super::launch_worktree::forget_removed_worktree(workspace);
    Ok(())
}

/// `AH_TEST_HOLD_BEFORE_SPAWN_UNTIL`: a debug-build-only seam for the test of
/// a stop signal that arrives after the launch prepared its workspace and
/// before it spawned its agent
/// (`crates/ah-cli/tests/stop_signal_git_worktree_cleanup.rs`). Every launch
/// has that window — its credentials, Extensions, sandbox and desktop session are
/// prepared in it — but in a test launch it lasts milliseconds, too short for
/// a test to land a signal in reliably. Set to a path, the launch notes that
/// it holds (it creates `<path>.held`) and then waits for `<path>` to exist,
/// polling it asynchronously so that the stop-signal watcher's task runs
/// meanwhile, as in production; a test that never releases it still ends,
/// after [`HOLD_BEFORE_SPAWN_BOUND`]. A release build never reads it.
#[cfg(debug_assertions)]
const HOLD_BEFORE_SPAWN_ENV: &str = "AH_TEST_HOLD_BEFORE_SPAWN_UNTIL";

/// See [`HOLD_BEFORE_SPAWN_ENV`].
#[cfg(debug_assertions)]
const HOLD_BEFORE_SPAWN_BOUND: std::time::Duration = std::time::Duration::from_secs(120);

/// Hold the launch between its workspace's preparation and its agent's spawn
/// when a test asks for it ([`HOLD_BEFORE_SPAWN_ENV`]); nothing otherwise.
async fn hold_before_spawn_for_tests() {
    #[cfg(debug_assertions)]
    {
        let Some(release) = std::env::var_os(HOLD_BEFORE_SPAWN_ENV) else {
            return;
        };
        let release = PathBuf::from(release);
        let held = {
            let mut held = release.clone().into_os_string();
            held.push(".held");
            PathBuf::from(held)
        };
        if let Err(error) = std::fs::write(&held, b"") {
            tracing::warn!(%error, marker = %held.display(), "could not mark the test hold");
        }
        tracing::warn!(
            release = %release.display(),
            "holding the launch before its agent is spawned, for a test ({HOLD_BEFORE_SPAWN_ENV})"
        );
        let deadline = tokio::time::Instant::now() + HOLD_BEFORE_SPAWN_BOUND;
        while !release.exists() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
}

/// How a launch that removed the workspace it prepared ends.
#[derive(Debug)]
struct LaunchEnd {
    /// The status the launcher exits with: the agent's.
    status: std::process::ExitStatus,
    /// Why the workspace could not be removed, when it could not.
    unremoved_workspace: Option<String>,
}

/// The agent's status is the launch's status, signal deaths included: a
/// workspace that could not be removed after the agent ran is a separate
/// problem, reported as one (and left to the resource reaper), not turned into
/// the launcher's exit status. A re-run that never produced a status fails the
/// launch as before.
fn launch_status_after_workspace_cleanup(
    rerun: anyhow::Result<std::process::ExitStatus>,
    cleanup: anyhow::Result<()>,
) -> anyhow::Result<LaunchEnd> {
    match (rerun, cleanup) {
        (Ok(status), Err(cleanup_error)) => Ok(LaunchEnd {
            status,
            unremoved_workspace: Some(format!("{cleanup_error:#}")),
        }),
        (rerun, cleanup) => Ok(LaunchEnd {
            status: combine_agent_execution_and_workspace_cleanup(rerun, cleanup)?,
            unremoved_workspace: None,
        }),
    }
}

fn combine_agent_execution_and_workspace_cleanup<T>(
    execution: anyhow::Result<T>,
    cleanup: anyhow::Result<()>,
) -> anyhow::Result<T> {
    match (execution, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(cleanup_error)) => Err(cleanup_error),
        (Err(error), Err(cleanup_error)) => Err(error.context(format!(
            "agent execution failed and workspace cleanup remains retryable: {cleanup_error:#}"
        ))),
    }
}

/// Convert SessionEvent to SessionEvent for task manager socket forwarding.
///
/// This function is based on the implementation in ah-tui/src/acp_client.rs
/// and performs the same conversions. Returns None for events that don't have
/// a corresponding SessionEvent representation.
fn task_event_to_session_event(
    _session_id: &str,
    event: &ah_core::task_manager::SessionEvent,
) -> Option<ah_rest_api_contract::types::SessionEvent> {
    use ah_core::task_manager::SessionEvent as CoreSessionEvent;
    use ah_rest_api_contract::types::{SessionEvent as ApiSessionEvent, SessionLogLevel};

    match event {
        CoreSessionEvent::Thought {
            thought,
            reasoning,
            ts,
        } => Some(ApiSessionEvent::thought(
            thought.clone(),
            reasoning.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::Status { status, ts } => Some(ApiSessionEvent::status(
            map_task_state_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::Log {
            level,
            message,
            tool_execution_id,
            ts,
        } => Some(ApiSessionEvent::log(
            map_log_level_to_session_level(level),
            message.clone(),
            tool_execution_id.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::ToolUse {
            tool_name,
            tool_args,
            tool_execution_id,
            status,
            ts,
        } => Some(ApiSessionEvent::tool_use(
            tool_name.clone(),
            tool_args.to_string(),
            tool_execution_id.clone(),
            map_tool_status_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::ToolResult {
            tool_name,
            tool_output,
            tool_execution_id,
            status,
            ts,
        } => Some(ApiSessionEvent::tool_result(
            tool_name.clone(),
            tool_output.clone(),
            tool_execution_id.clone(),
            map_tool_status_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::FileEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
            ts,
        } => Some(ApiSessionEvent::file_edit(
            file_path.clone(),
            *lines_added,
            *lines_removed,
            description.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::FileRead { file_path, ts } => Some(ApiSessionEvent::file_read(
            file_path.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::UserInput { .. } => None,
        CoreSessionEvent::SandboxCommandStarted {
            execution_id,
            command,
            ts,
            ..
        } => Some(ApiSessionEvent::log(
            SessionLogLevel::Info,
            format!("[sandbox] Starting {}: {}", execution_id, command),
            Some(execution_id.clone()),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            ts,
            ..
        } => Some(ApiSessionEvent::log(
            SessionLogLevel::Info,
            format!(
                "[sandbox] Completed {}: exit code {:?}",
                execution_id, exit_code
            ),
            Some(execution_id.clone()),
            ts.timestamp_millis() as u64,
        )),
        // RawAcpMessage status re-classification is intentionally disabled. The ACP bridge
        // already emits authoritative `SessionEvent::Status` events via prompt response
        // matching and translation. Re-parsing raw JSON here with recursive scanning could
        // find false `stopReason` values buried in content blocks and produce incorrect
        // status transitions (e.g. marking a session as Failed when a content block merely
        // contains the word "failed" as data).
        CoreSessionEvent::RawAcpMessage { .. } => None,
        CoreSessionEvent::SubAgent { .. }
        | CoreSessionEvent::Delegation { .. }
        | CoreSessionEvent::Orchestration { .. }
        | CoreSessionEvent::ContextFiles { .. } => None,
        CoreSessionEvent::WorkspacePrepared {
            working_dir,
            working_copy,
            provider,
            ts,
        } => Some(ApiSessionEvent::workspace_ready(
            &working_dir.to_string_lossy(),
            working_copy,
            provider,
            ts.timestamp_millis() as u64,
        )),
        // Fine-grained command trace events are not forwarded to REST API
        CoreSessionEvent::CommandStart { .. }
        | CoreSessionEvent::CommandChunk { .. }
        | CoreSessionEvent::CommandEnd { .. }
        | CoreSessionEvent::FileWrite { .. } => None,
        // AgentMessage events from PTY stream processing are not forwarded to REST API
        CoreSessionEvent::AgentMessage { .. } => None,
        // Plan and context usage events - convert to REST API format
        CoreSessionEvent::Plan {
            entries,
            is_update,
            ts,
        } => {
            let api_entries: Vec<ah_rest_api_contract::types::SessionPlanEntry> = entries
                .iter()
                .map(|e| {
                    let status_str = match e.status {
                        ah_core::task_manager::PlanEntryStatus::Pending => "pending",
                        ah_core::task_manager::PlanEntryStatus::InProgress => "in_progress",
                        ah_core::task_manager::PlanEntryStatus::Completed => "completed",
                    };
                    let priority_str = match e.priority {
                        Some(1) => "high",
                        Some(2) => "medium",
                        Some(3) => "low",
                        _ => "medium",
                    };
                    ah_rest_api_contract::types::SessionPlanEntry {
                        content: e.content.as_bytes().to_vec(),
                        priority: priority_str.as_bytes().to_vec(),
                        status: status_str.as_bytes().to_vec(),
                    }
                })
                .collect();
            Some(ApiSessionEvent::plan(
                api_entries,
                *is_update,
                ts.timestamp_millis() as u64,
            ))
        }
        CoreSessionEvent::TurnComplete {
            stop_reason,
            input_tokens,
            output_tokens,
            ts,
        } => Some(ApiSessionEvent::turn_complete(
            stop_reason,
            *input_tokens,
            *output_tokens,
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::LlmRequest {
            model,
            message_count,
            response_summary,
            has_tool_calls,
            usage,
            serving_credential_account,
            is_session_tied,
            ts,
        } => Some(ApiSessionEvent::LlmRequest(
            ah_rest_api_contract::types::SessionLlmRequestEvent {
                model: model.clone().into_bytes(),
                message_count: *message_count,
                response_summary: response_summary.clone().into_bytes(),
                has_tool_calls: *has_tool_calls,
                usage: usage
                    .as_deref()
                    .map(ah_rest_api_contract::types::TokenUsage::from)
                    .map(std::sync::Arc::new),
                serving_credential_account: serving_credential_account
                    .as_ref()
                    .map(|a| a.clone().into_bytes()),
                is_session_tied: *is_session_tied,
                timestamp: ts.timestamp_millis() as u64,
                capture: None,
            },
        )),
        CoreSessionEvent::AgentQuestion {
            request,
            kind,
            prompt,
            options,
            ts,
        } => Some(ApiSessionEvent::agent_question(
            request.clone(),
            *kind,
            prompt.clone(),
            options,
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::SessionAccount { event, ts } => Some(
            ApiSessionEvent::from_account_event(event, ts.timestamp_millis() as u64),
        ),
        CoreSessionEvent::PriorityChanged { from, to, by, ts } => Some(
            ApiSessionEvent::priority_changed(*from, *to, by, ts.timestamp_millis() as u64),
        ),
        CoreSessionEvent::LlmUsage { record, .. } => Some(ApiSessionEvent::LlmUsage(
            ah_rest_api_contract::SessionLlmUsageEvent::from(&**record),
        )),
        CoreSessionEvent::AgentSessionReport { report, .. } => {
            Some(ApiSessionEvent::AgentSessionReport(
                ah_rest_api_contract::SessionAgentSessionReportEvent::from(report),
            ))
        } // Resolved in the viewing process; it has no wire form.
        CoreSessionEvent::CostLineage { .. }
        // The published prevented-halts level (PHM-AREQ1) travels the other
        // way: a host publishes it TO a view, which never re-emits it.
        | CoreSessionEvent::PreventedHalts { .. } => None,
    }
}

/// Classify a RawAcpMessage as a terminal session status.
///
/// **Deprecated**: This function is intentionally no longer called from
/// `task_event_to_session_event`. The ACP bridge emits authoritative `Status`
/// events and re-parsing raw JSON with recursive scanning can produce false
/// positives from content blocks. Kept for reference and unit-test coverage of
/// the classification logic itself.
#[allow(dead_code)]
fn raw_acp_terminal_session_status(
    raw_json: &str,
    method: Option<&str>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    let method_matches = method
        .map(|value| {
            let normalized = value.trim().to_ascii_lowercase();
            normalized.is_empty() || normalized.starts_with("session/update")
        })
        .unwrap_or(true);
    if !method_matches {
        return None;
    }

    let value = serde_json::from_str::<serde_json::Value>(raw_json).ok()?;
    raw_json_terminal_status(&value).or_else(|| raw_json_prompt_answer_status(&value, method))
}

#[allow(dead_code)]
fn raw_json_terminal_status(
    value: &serde_json::Value,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    match value {
        serde_json::Value::Object(map) => {
            let mut saw_completed = false;
            let mut saw_failed = false;
            let mut saw_paused = false;
            for (key, nested) in map {
                if key.eq_ignore_ascii_case("stopReason") || key.eq_ignore_ascii_case("stop_reason")
                {
                    if let Some(raw_reason) = nested.as_str() {
                        match stop_reason_to_terminal_status(raw_reason) {
                            Some(SessionStatus::Cancelled) => {
                                return Some(SessionStatus::Cancelled);
                            }
                            Some(SessionStatus::Failed) => saw_failed = true,
                            Some(SessionStatus::Completed) => saw_completed = true,
                            Some(SessionStatus::Paused) => saw_paused = true,
                            _ => {}
                        }
                    }
                }

                if (key.eq_ignore_ascii_case("sessionUpdate")
                    || key.eq_ignore_ascii_case("session_update"))
                    && nested.as_str().is_some()
                {
                    if let Some(update) = nested.as_str() {
                        match session_update_to_terminal_status(update, Some(map)) {
                            Some(SessionStatus::Cancelled) => {
                                return Some(SessionStatus::Cancelled);
                            }
                            Some(SessionStatus::Failed) => saw_failed = true,
                            Some(SessionStatus::Completed) => saw_completed = true,
                            Some(SessionStatus::Paused) => saw_paused = true,
                            _ => {}
                        }
                    }
                }

                match raw_json_terminal_status(nested) {
                    Some(SessionStatus::Cancelled) => return Some(SessionStatus::Cancelled),
                    Some(SessionStatus::Failed) => saw_failed = true,
                    Some(SessionStatus::Completed) => saw_completed = true,
                    Some(SessionStatus::Paused) => saw_paused = true,
                    _ => {}
                }
            }

            if saw_failed {
                Some(SessionStatus::Failed)
            } else if saw_completed {
                Some(SessionStatus::Completed)
            } else if saw_paused {
                Some(SessionStatus::Paused)
            } else {
                None
            }
        }
        serde_json::Value::Array(items) => {
            let mut saw_completed = false;
            let mut saw_failed = false;
            let mut saw_paused = false;
            for nested in items {
                match raw_json_terminal_status(nested) {
                    Some(SessionStatus::Cancelled) => return Some(SessionStatus::Cancelled),
                    Some(SessionStatus::Failed) => saw_failed = true,
                    Some(SessionStatus::Completed) => saw_completed = true,
                    Some(SessionStatus::Paused) => saw_paused = true,
                    _ => {}
                }
            }
            if saw_failed {
                Some(SessionStatus::Failed)
            } else if saw_completed {
                Some(SessionStatus::Completed)
            } else if saw_paused {
                Some(SessionStatus::Paused)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[allow(dead_code)]
fn raw_json_prompt_answer_status(
    value: &serde_json::Value,
    method: Option<&str>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    // Prompt answers are JSON-RPC responses (`id` + `result`) with no method.
    if method.is_some_and(|value| !value.trim().is_empty()) {
        return None;
    }

    let map = value.as_object()?;
    if map.get("id").is_none() || map.get("result").is_none() {
        return None;
    }
    if map.get("error").is_some_and(|value| !value.is_null()) {
        return None;
    }
    if map.get("method").is_some_and(|value| !value.is_null()) {
        return None;
    }
    // stopReason-based mapping remains authoritative.
    if raw_json_terminal_status(value).is_some() {
        return None;
    }

    if map.get("result").is_some_and(result_contains_non_tool_answer_content) {
        // Prompt answer without stopReason maps to Paused (idle-repromptable).
        // Completed is reserved for process exit to avoid blocking reprompt transitions.
        Some(SessionStatus::Paused)
    } else {
        None
    }
}

#[allow(dead_code)]
fn result_contains_non_tool_answer_content(result: &serde_json::Value) -> bool {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ContentOutcome {
        None,
        Answer,
        ToolCall,
    }

    fn merge_content_outcome(left: ContentOutcome, right: ContentOutcome) -> ContentOutcome {
        use ContentOutcome::{Answer, None, ToolCall};
        match (left, right) {
            (ToolCall, _) | (_, ToolCall) => ToolCall,
            (Answer, _) | (_, Answer) => Answer,
            _ => None,
        }
    }

    fn is_non_terminal_tool_type(compact_type: &str) -> bool {
        matches!(
            compact_type,
            "tooluse"
                | "toolcall"
                | "functioncall"
                | "functiontoolcall"
                | "computeruse"
                | "computercall"
                | "mcpcall"
        )
    }

    fn is_textual_content_key(key: &str) -> bool {
        let compact = normalize_stop_reason(key)
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .collect::<String>();
        matches!(compact.as_str(), "text" | "outputtext" | "content")
    }

    fn scan_content_value(value: &serde_json::Value, key_hint: Option<&str>) -> ContentOutcome {
        match value {
            serde_json::Value::Array(items) => scan_content_array(items, key_hint),
            serde_json::Value::Object(map) => scan_content_object(map),
            serde_json::Value::String(text) => {
                if key_hint.is_some_and(is_textual_content_key) && !text.trim().is_empty() {
                    ContentOutcome::Answer
                } else {
                    ContentOutcome::None
                }
            }
            _ => ContentOutcome::None,
        }
    }

    fn scan_content_array(content: &[serde_json::Value], key_hint: Option<&str>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;
        for block in content {
            outcome = merge_content_outcome(outcome, scan_content_value(block, key_hint));
            if outcome == ContentOutcome::ToolCall {
                return ContentOutcome::ToolCall;
            }
        }
        outcome
    }

    fn scan_content_object(map: &serde_json::Map<String, serde_json::Value>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;

        if let Some(block_type) = map.get("type").and_then(|value| value.as_str()) {
            let compact = normalize_stop_reason(block_type)
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>();
            if is_non_terminal_tool_type(compact.as_str()) {
                return ContentOutcome::ToolCall;
            }
        }

        for (key, value) in map {
            if key.eq_ignore_ascii_case("type") {
                continue;
            }

            if is_textual_content_key(key)
                && value.as_str().is_some_and(|text| !text.trim().is_empty())
            {
                outcome = merge_content_outcome(outcome, ContentOutcome::Answer);
                continue;
            }

            outcome = merge_content_outcome(outcome, scan_content_value(value, Some(key.as_str())));
            if outcome == ContentOutcome::ToolCall {
                return ContentOutcome::ToolCall;
            }
        }

        outcome
    }

    let Some(result_obj) = result.as_object() else {
        return false;
    };

    scan_content_object(result_obj) == ContentOutcome::Answer
}

#[allow(dead_code)]
fn stop_reason_to_terminal_status(
    value: &str,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    match compact.as_str() {
        // Non-terminal stop reasons should keep the task running.
        "tooluse" => None,
        // Explicit cancellation should map to cancelled status.
        "cancelled" | "canceled" => Some(SessionStatus::Cancelled),
        // Explicit failures should map to failed status.
        "failed" | "error" | "aborted" => Some(SessionStatus::Failed),
        // Turn-complete stop reasons map to Paused (idle-repromptable).
        // We use Paused (not Completed) because the TUI treats Completed as a
        // sticky final state that blocks subsequent Running transitions on reprompt.
        // Only process exit should emit Completed.
        "endturn" | "maxtokens" | "maxturnrequests" | "refusal" | "completed" | "contextlimit"
        | "stopsequence" => Some(SessionStatus::Paused),
        // Unknown stop reasons default to idle-repromptable.
        _ => Some(SessionStatus::Paused),
    }
}

#[allow(dead_code)]
fn session_update_to_terminal_status(
    value: &str,
    context: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    match compact.as_str() {
        // Turn-complete / idle session updates map to Paused (idle-repromptable).
        // We use Paused (not Completed) because the TUI treats Completed as a
        // sticky final state that blocks Running transitions on reprompt.
        "sessioncomplete"
        | "turncomplete"
        | "turnended"
        | "promptanswered"
        | "idle"
        | "waitingforinput"
        | "waitingfornextprompt"
        | "waitingforreprompt"
        | "awaitinginput"
        | "awaitinguserinput"
        | "readyforinput"
        | "readyfornextprompt"
        | "readyforreprompt" => Some(SessionStatus::Paused),
        // Access point emits session_ended with success/exitCode metadata.
        "sessionended" => {
            if let Some(map) = context {
                if let Some(success) = map.get("success").and_then(|v| v.as_bool()) {
                    return Some(if success {
                        SessionStatus::Completed
                    } else {
                        SessionStatus::Failed
                    });
                }
                if let Some(exit_code) = map
                    .get("exitCode")
                    .and_then(|v| v.as_i64())
                    .or_else(|| map.get("exit_code").and_then(|v| v.as_i64()))
                {
                    return Some(if exit_code == 0 {
                        SessionStatus::Completed
                    } else {
                        SessionStatus::Failed
                    });
                }
                if let Some(reason) = map.get("reason").and_then(|v| v.as_str()) {
                    let reason_compact = normalize_stop_reason(reason)
                        .chars()
                        .filter(|ch| ch.is_ascii_alphanumeric())
                        .collect::<String>();
                    if matches!(
                        reason_compact.as_str(),
                        "cancelled" | "canceled" | "sessioncancelled" | "sessioncanceled"
                    ) {
                        return Some(SessionStatus::Cancelled);
                    }
                    if matches!(
                        reason_compact.as_str(),
                        "failed"
                            | "error"
                            | "processerror"
                            | "sessionfailed"
                            | "sessionerror"
                            | "aborted"
                    ) {
                        return Some(SessionStatus::Failed);
                    }
                }
            }
            Some(SessionStatus::Completed)
        }
        // Explicit cancellation/failure updates.
        "cancelled" | "canceled" | "sessioncancelled" | "sessioncanceled" => {
            Some(SessionStatus::Cancelled)
        }
        "failed" | "error" | "sessionfailed" | "sessionerror" | "aborted" => {
            Some(SessionStatus::Failed)
        }
        _ => None,
    }
}

fn normalize_stop_reason(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_is_alnum = false;
    let mut prev_is_lower = false;

    for ch in value.trim().chars() {
        if ch == '-' || ch == ' ' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_is_alnum = false;
            prev_is_lower = false;
            continue;
        }

        if ch == '_' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_is_alnum = false;
            prev_is_lower = false;
            continue;
        }

        if ch.is_ascii_uppercase() && prev_is_alnum && prev_is_lower && !out.ends_with('_') {
            out.push('_');
        }

        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_is_alnum = true;
            prev_is_lower = ch.is_ascii_lowercase();
        } else {
            prev_is_alnum = false;
            prev_is_lower = false;
        }
    }

    out.trim_matches('_').to_string()
}

/// Map TaskState to SessionStatus
fn map_task_state_to_session_status(
    state: &ah_domain_types::TaskState,
) -> ah_rest_api_contract::types::SessionStatus {
    use ah_domain_types::TaskState;
    use ah_rest_api_contract::types::SessionStatus;

    match state {
        TaskState::Draft => SessionStatus::Queued,
        TaskState::Queued => SessionStatus::Queued,
        TaskState::Provisioning => SessionStatus::Provisioning,
        TaskState::Running => SessionStatus::Running,
        TaskState::Pausing => SessionStatus::Pausing,
        TaskState::Paused => SessionStatus::Paused,
        TaskState::Resuming => SessionStatus::Resuming,
        TaskState::Stopping => SessionStatus::Stopping,
        TaskState::Stopped => SessionStatus::Stopped,
        TaskState::Completed => SessionStatus::Completed,
        TaskState::Failed => SessionStatus::Failed,
        TaskState::Cancelled => SessionStatus::Cancelled,
        TaskState::Merged => SessionStatus::Completed,
    }
}

/// Map LogLevel to SessionLogLevel
fn map_log_level_to_session_level(
    level: &ah_domain_types::LogLevel,
) -> ah_rest_api_contract::types::SessionLogLevel {
    use ah_domain_types::LogLevel;
    use ah_rest_api_contract::types::SessionLogLevel;

    match level {
        LogLevel::Error => SessionLogLevel::Error,
        LogLevel::Warn => SessionLogLevel::Warn,
        LogLevel::Info => SessionLogLevel::Info,
        LogLevel::Debug => SessionLogLevel::Debug,
        LogLevel::Trace => SessionLogLevel::Debug,
    }
}

/// Map ToolStatus to SessionToolStatus
fn map_tool_status_to_session_status(
    status: &ah_domain_types::task::ToolStatus,
) -> ah_rest_api_contract::types::SessionToolStatus {
    use ah_domain_types::task::ToolStatus;
    use ah_rest_api_contract::types::SessionToolStatus;

    match status {
        ToolStatus::Started => SessionToolStatus::Started,
        ToolStatus::Completed => SessionToolStatus::Completed,
        ToolStatus::Failed => SessionToolStatus::Failed,
    }
}

/// Locate the command-trace shim cdylib on the current host.
///
/// Search order:
/// 1. `AH_CMDTRACE_SHIM_PATH` (explicit override)
/// 2. The shim already loaded into this process
///    ([`ah_command_trace_proto::shim_artifact::loaded_in_process`]), so an
///    agent started under a session's shim loads that one copy
///    (`specs/Command-Execution-Tracing.md`, "Several copies of the shim")
/// 3. Sibling directories of the current executable (binary distributions)
/// 4. The workspace `target/<profile>/deps` (dev builds)
fn find_command_trace_shim() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("AH_CMDTRACE_SHIM_PATH") {
        let candidate = PathBuf::from(path);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(loaded) = ah_command_trace_proto::shim_artifact::loaded_in_process() {
        return Some(loaded);
    }

    let mut search_dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            search_dirs.push(dir.to_path_buf());
            if let Some(parent) = dir.parent() {
                search_dirs.push(parent.to_path_buf());
                search_dirs.push(parent.join("lib"));
                search_dirs.push(parent.join("deps"));
            }
        }
    }

    // Workspace build roots, honoring CARGO_TARGET_DIR (see
    // crate::workspace_artifacts). The manifest-relative path this replaced
    // missed the relocated build directory the devshell configures.
    {
        let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
        for root in crate::workspace_artifacts::profile_roots(&[profile.as_str()]) {
            search_dirs.push(root.join("deps"));
            search_dirs.push(root);
        }
    }

    for dir in search_dirs {
        if let Some(found) = scan_for_shim(&dir) {
            return Some(found);
        }
    }

    None
}

fn native_preload_var() -> &'static str {
    if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    }
}

fn raw_connect_redirect_shim_path() -> Option<PathBuf> {
    std::env::var_os(RAW_CONNECT_REDIRECT_SHIM_ENV)
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(find_command_trace_shim)
}

/// Reconstruct the [`CommandRedirect`] governing the native agent launch from
/// the `AH_REMOTE_COMMAND_EXEC_SOCKET` selection hook.
///
/// The socket is sourced from the value already pending on the agent config
/// (set from `remote_agent_env` → [`CommandRedirect::agent_env`] via
/// `--agent-flags` for a remote `ah ssh` session), falling back to the ambient
/// process env for a local passthrough session. This is the inverse of
/// [`CommandRedirect::agent_env`] applied to the config, so the native exec
/// path and `PtyRunningAgent::spawn` steer routing from the same redirect
/// OBJECT (`ah_running_agent::CommandRedirect`) rather than scattered env reads.
///
/// The routing-witness nonce (`AH_REMOTE_EXEC_NONCE`) is injected daemon-side
/// into command-exec children, never into the agent env, so it is `None` here.
fn command_redirect_from_config(config: &AgentLaunchConfig) -> ah_running_agent::CommandRedirect {
    const ENV: &str = ah_running_agent::ENV_REMOTE_COMMAND_EXEC_SOCKET;
    let pending = config
        .env_vars
        .iter()
        .rev()
        .find(|(k, _)| k == ENV)
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var(ENV).ok());
    match pending {
        Some(sock) if !sock.is_empty() => ah_running_agent::CommandRedirect::Remote {
            command_exec_socket: std::path::PathBuf::from(sock),
            exec_nonce: None,
        },
        _ => ah_running_agent::CommandRedirect::Local,
    }
}

/// Answers every paid Extension entitled, only to learn what a launch would need
/// ([`AgentStartArgs::launch_secret_needs`]); it never gates a launch.
struct AssumeEntitled;

impl ah_extensions::EntitlementSource for AssumeEntitled {
    fn is_entitled(
        &self,
        _org: &str,
        _sku: &str,
    ) -> anyhow::Result<ah_extensions::EntitlementDecision> {
        Ok(ah_extensions::EntitlementDecision::Entitled)
    }
}

fn propagate_raw_connect_redirect_env(mut config: AgentLaunchConfig) -> AgentLaunchConfig {
    let Ok(redirects) = std::env::var("AH_CMDTRACE_CONNECT_REDIRECTS") else {
        return config;
    };

    config = config.env("AH_CMDTRACE_CONNECT_REDIRECTS", redirects);
    // The host rules travel with the literal ones: they redirect the
    // addresses the agent's own lookups return for a routed provider host
    // (`crates/ah-command-trace-shim/src/net_redirect.rs`).
    if let Ok(hosts) = std::env::var("AH_CMDTRACE_CONNECT_REDIRECT_HOSTS") {
        config = config.env("AH_CMDTRACE_CONNECT_REDIRECT_HOSTS", hosts);
    }
    // The shim propagates into every descendant on every platform, so the
    // live monitor sees what the agent's shells run and AHR event fusion can
    // attribute their syscalls. On macOS this once stopped at the agent
    // (`AH_CMDTRACE_DISABLE_AUTO_PROPAGATION` + `AH_CMDTRACE_HIDE_PRELOAD_ENV`)
    // because the arm64 shim propagated into Apple's arm64e tools made dyld
    // kill them; the propagation hooks now withhold the shim from any image
    // that cannot take it (`exec_image_compat`) and execute stackable-hooks'
    // drop-in replacement for a protected system binary such as `/bin/sh`
    // (`AH_SANDBOX_TOOLS_DIR`, specs/Command-Execution-Tracing.md § 7).

    if let Some(shim_path) = raw_connect_redirect_shim_path() {
        let preload_var = native_preload_var();
        // Merge against the config's pending preload value (not `ah`'s process
        // env) so a remote session's FS-interpose shim and the command-trace
        // shim are preserved alongside the request-capture redirect shim.
        let merged = prepend_path_var_in_config(&config, preload_var, &shim_path);
        config = config.env(preload_var, merged);
    } else {
        tracing::warn!(
            "AH_CMDTRACE_CONNECT_REDIRECTS set but command-trace shim not found; \
             transparent request-capture connect redirection will not reach the agent process"
        );
    }

    config
}

/// `path` (a `PATH` value) without the entries that pin this build, if
/// another entry reaches it through a link; `None` when none does.
///
/// This build is `exe` (the running binary) or `identity` (`AH_BIN`, the Nix
/// wrapper that execs it). An entry pins it when its `ah` is this build and
/// the entry itself is a fixed directory (its canonical path is itself, as a
/// store path is). An entry reaches it through a link when its `ah` is this
/// build but the entry is not fixed (`~/.nix-profile/bin`), so it follows the
/// link when the host moves it.
fn path_reaching_ah_through_a_link(
    path: &std::ffi::OsStr,
    exe: &Path,
    identity: Option<&Path>,
) -> Option<std::ffi::OsString> {
    let this_build: Vec<PathBuf> = [Some(exe), identity]
        .into_iter()
        .flatten()
        .filter_map(|candidate| candidate.canonicalize().ok())
        .collect();
    let is_this_build =
        |dir: &Path| dir.join("ah").canonicalize().is_ok_and(|ah| this_build.contains(&ah));
    let is_fixed =
        |dir: &Path| dir.is_absolute() && dir.canonicalize().is_ok_and(|real| real == dir);
    let entries: Vec<PathBuf> = std::env::split_paths(path).collect();
    let reaches_through_a_link = entries.iter().any(|dir| is_this_build(dir) && !is_fixed(dir));
    if !reaches_through_a_link {
        return None;
    }
    let unpinned = entries.into_iter().filter(|dir| !(is_this_build(dir) && is_fixed(dir)));
    std::env::join_paths(unpinned).ok()
}

/// Merge a shim path into an existing preload variable, avoiding duplicates.
fn prepend_path_var(var: &str, shim_path: &Path) -> String {
    merge_path_var(var, shim_path, &std::env::var(var).unwrap_or_default())
}

/// Merge a shim path into the value of `var` **already pending on the agent
/// config** rather than `ah`'s own process env.
///
/// This is the remote-session-correct merge: a remote `ah ssh` / `ah task
/// --remote` launch sets `LD_PRELOAD=<agentharborfs-interpose-shim>` on the agent
/// config (via `remote_agent_env`, flowing in as `--agent-flags`), and the
/// command-trace block must then *prepend* the command-trace shim so the agent
/// loads BOTH libraries. Reading `std::env::var(var)` (as `prepend_path_var`
/// does) would only ever see `ah`'s empty `LD_PRELOAD`, so the subsequent
/// `config.env(var, ..)` would OVERWRITE the FS-interpose shim and the agent's
/// file edits would leak to the local disk. We therefore seed the merge from
/// the most recent value already accumulated on `config.env_vars`, falling
/// back to the process env (the local, non-remote passthrough path) when the
/// config has not set the variable yet.
fn prepend_path_var_in_config(config: &AgentLaunchConfig, var: &str, shim_path: &Path) -> String {
    // `env_vars` is applied last-wins (`Command::envs`), so the effective
    // pending value is the *last* matching entry.
    let pending = config
        .env_vars
        .iter()
        .rev()
        .find(|(k, _)| k == var)
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| std::env::var(var).unwrap_or_default());
    merge_path_var(var, shim_path, &pending)
}

/// Prepend `shim_path` onto `existing` for a preload/path variable, avoiding
/// duplicates. Shared by [`prepend_path_var`] (process-env seed) and
/// [`prepend_path_var_in_config`] (agent-config seed).
fn merge_path_var(var: &str, shim_path: &Path, existing: &str) -> String {
    let shim = shim_path.to_string_lossy();
    // `PATH` uses the platform path-list separator (`;` on Windows, `:` on
    // POSIX). The library-injection variables (`LD_PRELOAD`,
    // `DYLD_INSERT_LIBRARIES`) are POSIX-only and always use `:`. Using `:`
    // unconditionally on Windows produces a corrupt joined entry such as
    // `D:\...\debug:C:\WINDOWS\system32`, so pick the separator per variable.
    let sep = if var.eq_ignore_ascii_case("PATH") {
        if cfg!(windows) { ';' } else { ':' }
    } else {
        ':'
    };
    if existing.split(sep).any(|entry| entry == shim) {
        return existing.to_string();
    }
    if existing.is_empty() {
        shim.into_owned()
    } else {
        format!("{shim}{sep}{existing}")
    }
}

/// Scan a directory for a shim artifact.
fn scan_for_shim(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        // Shared predicate (see `ah_command_trace_proto::shim_artifact`) so this
        // scan recognizes the same artifacts as the launcher on every platform,
        // including the Windows `ah_command_trace_shim.dll`.
        if ah_command_trace_proto::shim_artifact::is_shim_file_name(name) {
            return Some(path);
        }
    }
    None
}

// Stored-account projection for `--home-isolation host` launches (HL5).
#[path = "start_host_home_projection.rs"]
mod host_home_projection;

// What an AH-managed home's credential file holds, against the stored account.
#[path = "start_home_credential_files.rs"]
mod home_credential_files;

// Recording the workspace a direct or ACP launch prepared on its session row.
#[path = "start_launch_workspace.rs"]
mod launch_workspace;

// The launch's sandbox selection, reduced to one spec (SBP-M3).
#[path = "start_sandbox.rs"]
mod sandbox_spec;

// A relaunch's lost-execution recovery and the launch transcript's attribution.
#[path = "start_launch_transcript.rs"]
mod launch_transcript;

// A launch's Extensions, connector credentials and connector session.
#[path = "start_launch_extras.rs"]
mod launch_extras;

// ANC-AREQ7's idle backstop (M16).
#[path = "start_idle_backstop.rs"]
mod idle_backstop;

// The Extension selection a Direct API `agent start` delivers to its server.
#[path = "start_direct_remote_extensions.rs"]
mod direct_remote_extensions;

// Registers the session's connector record (M8 E2b).
#[path = "start_session_registration.rs"]
mod session_registration;

// Shared Agent Configuration's proxy delivery hand-over (SAC-M16).
#[path = "start_agent_config_delivery.rs"]
mod agent_config_delivery;

// The credentials and model a launch carries to a remote executor.
#[path = "start_remote_launch_credentials.rs"]
mod remote_launch_credentials;

// The body of a launch (`run_launch`).
#[path = "start_launch_run.rs"]
mod launch_run;

// A launch's LLM API proxy session.
#[path = "start_proxy_session.rs"]
mod proxy_session;

// A launch's account selection and credential resolution.
#[path = "start_launch_accounts.rs"]
mod launch_accounts;

// An ACP launch and its socket forwarding.
#[path = "start_acp_launch.rs"]
mod acp_launch;

// Devcontainer and VM launches.
#[path = "start_devcontainer_vm.rs"]
mod devcontainer_vm;

#[cfg(test)]
#[path = "start_tests.rs"]
mod tests;

/// What `prepare_agent_command_with_optional_request_capture` prepares: the
/// command to run, whether it is the request-capture wrapper, and the shield's
/// secrets file the wrapper's arguments name, if any. The caller keeps the
/// file's guard until the command has exited (or `exec`s the command, which
/// hands the file over), so a launch that fails first leaves no file behind.
type PreparedAgentCommand = (
    tokio::process::Command,
    bool,
    Option<crate::agent_launchers::ShieldSecretsFile>,
);

/// Open and unlock the device vault for a launch that hands credential
/// material to a locally started process (an agent, a session's connector
/// egress broker, or the broker of one approved call), gated on the native
/// root of trust. `explicit` is a passphrase already in hand; `policy` says
/// whether the unlock may prompt on stdin (never for a process whose stdin is
/// another protocol's, such as `ah extensions connector-call`).
pub(crate) fn open_launch_vault_with(
    credentials_config: &ah_credentials::CredentialsConfig,
    explicit: Option<String>,
    policy: crate::credentials::vault_unlock::PromptPolicy,
) -> anyhow::Result<(
    ah_vault::Vault,
    crate::credentials::vault_unlock::UnlockedHow,
)> {
    let vault_dir = credentials_config
        .storage_dir()
        .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;
    let mut vault = ah_vault::Vault::open(&vault_dir);
    if !vault.is_initialized() {
        anyhow::bail!(
            "refusing to launch: the effective Extension set requires vault credentials but no \
             vault is enrolled on this device (run `ah login` first)"
        );
    }
    // TPWI M23 (`local_native_operator_private`): this is the production path
    // that unlocks the device vault in order to hand credential material to a
    // LOCALLY LAUNCHED agent, so it is the path the native root of trust has
    // to gate. Declaring the client root routes every unlock below through
    // M9's `deliver_unlocked_key`, which refuses any root AH can replace;
    // without it `post_unlock_root` is `None` and that gate never fires.
    //
    // Three outcomes, and the middle one is the honest default:
    //   * a pin policy is installed and the running binary IS the pinned,
    //     externally measured artifact -> the root is declared;
    //   * no policy is installed -> no root is declared, and the
    //     operator-non-exfiltration claim is *withheld* rather than granted
    //     (`PrfUnlockDisposition::may_claim_operator_private()` is false);
    //   * a policy is installed and the running binary is not authorized ->
    //     the launch FAILS CLOSED here, before the vault is unlocked and so
    //     before any credential is materialized.
    match ah_native_root::launch::native_client_root() {
        Ok(Some(root)) => {
            tracing::info!(
                target: "ah::agent::extensions",
                client_root = %root.describe(),
                "Native root of trust verified; credential unwrap is gated on the measured \
                 artifact"
            );
            vault = vault.with_post_unlock_root(root);
        }
        Ok(None) => {
            tracing::info!(
                target: "ah::agent::extensions",
                policy_env = ah_native_root::launch::POLICY_PATH_ENV,
                "No native-root pin policy is installed; unlocking without a declared client \
                 root, and the operator-non-exfiltration claim does NOT apply to this launch"
            );
        }
        Err(refusal) => {
            anyhow::bail!(
                "refusing to launch: a native-root pin policy is installed but this binary is \
                 not authorized to unwrap credential material: {refusal}"
            );
        }
    }
    // A server's launch has no passphrase in its environment: it comes on the
    // launch's descriptor when the effective set declares credentials
    // (`ah_proc_contain::launch_secrets`). A person's run unlocks as ever.
    let handed_over = explicit.or_else(|| {
        ah_proc_contain::launch_secrets::held().and_then(|held| held.vault_passphrase.clone())
    });
    let how = crate::credentials::vault_unlock::try_unlock_vault(&mut vault, handed_over, policy)?
        .ok_or_else(|| anyhow::anyhow!("the vault is locked and no passphrase was handed over"))?;
    Ok((vault, how))
}

/// The CLI launcher's `ah branch create` (WA3b G1-3,
/// [`ah_core::branch_ops::BranchCreate`]): the working copy and provider when
/// they are not the defaults, the source, and the resolved starting point,
/// forwarded as `--from-snapshot`. Cleanup goes with the launched session.
pub(crate) fn cli_launcher_branch_create(
    working_copy: WorkingCopyMode,
    fs_snapshots: FsSnapshotsType,
    cwd: Option<PathBuf>,
    from_snapshot: Option<String>,
) -> ah_core::branch_ops::BranchCreate {
    ah_core::branch_ops::BranchCreate {
        branch_id: None,
        name: None,
        working_copy: (working_copy != WorkingCopyMode::Isolated)
            .then(|| working_copy.as_str().to_string()),
        fs_snapshots: (fs_snapshots != FsSnapshotsType::Auto)
            .then(|| fs_snapshots.as_config_str().to_string()),
        cwd,
        from_snapshot,
        task_id: None,
        base_branch: None,
        ephemeral_owner: true,
    }
}

#[cfg(test)]
mod wa3b_branch_create_tests {
    use super::*;

    /// WA3b G1-3: the CLI launcher's `ah branch create` is the shared
    /// builder's: defaults omitted, the source and the resolved starting
    /// point forwarded, cleanup with the launched session.
    #[test]
    fn the_cli_launcher_composes_branch_create_through_the_builder() {
        let defaults = cli_launcher_branch_create(
            WorkingCopyMode::Isolated,
            FsSnapshotsType::Auto,
            None,
            None,
        );
        assert_eq!(
            defaults.args(),
            ["branch", "create", "--json"].map(std::ffi::OsString::from).to_vec()
        );
        assert_eq!(
            defaults.env(),
            vec![(ah_core::branch_ops::ENV_BRANCH_EPHEMERAL_OWNER, "1".into())]
        );
        let chosen = cli_launcher_branch_create(
            WorkingCopyMode::CowOverlay,
            FsSnapshotsType::Zfs,
            Some(PathBuf::from("/src")),
            Some("sp".into()),
        );
        let args: Vec<String> =
            chosen.args().into_iter().map(|a| a.into_string().unwrap()).collect();
        assert_eq!(
            args,
            [
                "branch",
                "create",
                "--json",
                "--working-copy",
                "cow-overlay",
                "--fs-snapshots",
                "zfs",
                "--cwd",
                "/src",
                "--from-snapshot",
                "sp",
            ]
        );
    }
}
