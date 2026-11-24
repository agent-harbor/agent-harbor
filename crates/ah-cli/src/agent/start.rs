// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent start command implementation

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
        AgentSoftware::CloudCodex
        | AgentSoftware::CloudCopilot
        | AgentSoftware::CloudCursor
        | AgentSoftware::CloudJules => return None,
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
/// `binding`'s session: the session's own `ah agent monitor`, inside the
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
                "bound the session's monitor endpoint; its own ah agent monitor records its \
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

/// Whether the session's own `ah agent monitor` can record its presence and
/// deliveries in `database` without a monitor endpoint: never inside this
/// launch's own Linux local sandbox (`agent_in_local_sandbox`), which may deny
/// the write, and otherwise only when this process — whose privileges the agent
/// and its monitor inherit — can write the database
/// ([`crate::notification_drain::database_accepts_writes`]): inside an
/// enclosing sandbox that declared no session it cannot.
pub(crate) async fn own_monitor_can_record(agent_in_local_sandbox: bool, database: &Path) -> bool {
    !agent_in_local_sandbox && crate::notification_drain::database_accepts_writes(database).await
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

/// Why the `ah agent monitor` a bootstrap would start for `binding` could not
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

/// `--acp-stdio` hands the agent's stdio to the caller (`specs/Manager-Agent.md`
/// § "The long-lived ACP agent host", "Start"), so it needs an ACP agent to
/// hand over, has no prompt of its own to send, and must run where its
/// caller's pipes are: not handed to a server, not in a devcontainer or VM.
/// A `--manager-feed` of role `host` (`feed_host`) is the long-lived ACP
/// host's launch, whose stdio the host must be handed, so it needs
/// `--acp-stdio`.
pub(crate) fn acp_stdio_launch_check(
    acp_stdio: bool,
    feed_host: bool,
    agent: AgentSoftware,
    acp_agent_cmd: Option<&str>,
    has_prompt: bool,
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

/// The first-response `ah agent monitor` bootstrap for this launch (Agent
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
            "no session binding or ah binary for the ah agent monitor bootstrap; the session \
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
            "the session is not bootstrapped: the ah agent monitor it would start could not \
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
///   only starts `ah agent monitor` on a request that offers the stream tool,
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

async fn emit_session_log_to_task_manager_socket(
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
///   such launches are handed the daemon's own socket instead
///   ([`RecordedAcpEventRoute::DirectToDaemonSocket`]); before that they kept
///   the daemon-client route, a second sequenced producer the daemon dropped
///   as replays.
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

/// The task-manager sockets the daemon recorded in `pid_file` owns or is
/// about to own, given `cold_start_socket`, the one the recorder spawns a cold
/// daemon with (`ah_tui::record::daemon_spawn_args_for_recording`; production
/// passes [`ah_core::task_manager_wire::task_manager_socket_path`], which reads
/// this process's environment, so callers must compute it before the daemon
/// coordinates are scrubbed).
///
/// * A daemon that is running and has published its PID file owns exactly the
///   socket that file advertises — possibly a custom `--task-manager-sock` —
///   or none. The recorder talks to that daemon instead of spawning one, so
///   the cold-start socket is not the daemon's: a recorder handed it gets the
///   daemon-client route, as every recorded ACP launch did before the direct
///   route existed, rather than a direct route to a socket nobody will bind.
/// * Otherwise — no daemon, a stale PID file, or a daemon still starting that
///   has not published yet — the daemon that will serve the session is the
///   one the recorder spawns, which binds `cold_start_socket`. A stale PID
///   file's socket is not a candidate: its daemon is gone and the replacement
///   binds the cold-start socket.
///
/// One race remains: a daemon started by someone else with a custom socket
/// that holds its instance lock but has not published its PID file yet is
/// taken to bind the cold-start socket. The wrapper's wait then reports that
/// the daemon "serves task-manager socket … instead" as soon as the PID file
/// appears, so the launch fails promptly and says why rather than hanging.
fn daemon_task_manager_socket_candidates(
    pid_file: &Path,
    cold_start_socket: PathBuf,
) -> Vec<PathBuf> {
    match ah_server::client::observe_daemon_start(pid_file) {
        ah_server::client::DaemonStartState::Running {
            published: Some(published),
        } => published.task_manager_sock.into_iter().collect(),
        _ => vec![cold_start_socket],
    }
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
    DirectToDaemon { daemon_pid_file: PathBuf },
    /// The recorder's socket is not the daemon's (a local `ah task create`'s
    /// short-lived one): the wrapper is handed the direct route to the
    /// daemon's own socket instead of the recorder's, naming the daemon as
    /// [`Self::DirectToDaemon`] does. Its events then join the recording the
    /// recorder streams to that daemon as unsequenced frames. The
    /// daemon-client route would make the wrapper a second sequenced
    /// producer of the session beside the recorder, whose frames the daemon
    /// drops as replays of the recorder's (`specs/ACP.md` § "Which daemon a
    /// recorded launch reports to").
    DirectToDaemonSocket {
        daemon_pid_file: PathBuf,
        daemon_socket: PathBuf,
    },
    /// Neither socket is known: the daemon runs and advertises no
    /// task-manager socket. Keep the daemon-client route, to the daemon this
    /// launch's recorder reports to. Its coordinates are handed to the
    /// wrapper explicitly ([`ah_core::task_manager_wire::AcpClientDaemon`]):
    /// the wrapper runs after the `AH_HOME` scrub, and its own discovery
    /// would name the default daemon of whatever `HOME` it has.
    DaemonClient {
        daemon: ah_core::task_manager_wire::AcpClientDaemon,
    },
}

/// `daemon_socket` is the daemon's own task-manager socket, when one is known
/// ([`daemon_task_manager_socket_candidates`]).
fn recorded_acp_event_route(
    caller_requested_direct: bool,
    adds_direct_route: bool,
    daemon_pid_file: PathBuf,
    daemon_control_sock: PathBuf,
    daemon_socket: Option<PathBuf>,
) -> RecordedAcpEventRoute {
    if caller_requested_direct {
        RecordedAcpEventRoute::DirectAsRequested
    } else if adds_direct_route {
        RecordedAcpEventRoute::DirectToDaemon { daemon_pid_file }
    } else if let Some(daemon_socket) = daemon_socket {
        RecordedAcpEventRoute::DirectToDaemonSocket {
            daemon_pid_file,
            daemon_socket,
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
    if let Some(host) = crate::agent::extras_launch::egress_host_from_url(url) {
        if !hosts.iter().any(|existing| existing.eq_ignore_ascii_case(&host)) {
            hosts.push(host);
        }
    }
}

/// EG3: the DNS host(s) the launched agent's own LLM traffic will reach.
///
/// The deny-by-default egress firewall (a third-party-Extra clamp, or
/// `--allow-dynamic-domains`, which forces deny-by-default even with an empty
/// Extra host list) must ALWAYS admit these so the sandboxed agent can actually
/// talk to its model — otherwise the feature breaks the agent it is meant to
/// protect. Everything ELSE stays gated behind an Extra declaration or a runtime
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
        .filter(|value| crate::agent::extras_launch::egress_host_from_url(value).is_some())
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
    fn access(&self) -> &crate::agent::extras_launch::ConnectorBrokerAccess {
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
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(domain)) => domain == "localhost",
        None => false,
    };
    let Some(port) = url.port() else {
        return access;
    };
    if !loopback || url.scheme() != "http" {
        return access;
    }
    if url.set_host(Some(&sandbox_core::SLIRP_HOST_ADDR.to_string())).is_err() {
        return access;
    }
    access.env.push((SESSION_URL_ENV.to_string(), url.to_string()));
    access.host_loopback_port = Some(port);
    access
}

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
/// browser none ([`direct_browser_session_network`]: no network, an Extras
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
) -> Option<(
    ah_server::rpc::client::SessionIngestCapability,
    Option<LimitIngestLeaseConnection>,
)> {
    let mint = async {
        let options = crate::rest_cli::observer_local_daemon_ensure_options()
            .map_err(|error| format!("{error:#}"))?;
        let mut stream = ah_server::ensure_daemon_running(options)
            .await
            .map_err(|error| format!("{error:#}"))?;
        let capability = ah_server::rpc::client::request_session_capability_on_stream(
            &mut stream,
            &session_id,
            std::slice::from_ref(&account),
            bind_to_connection,
        )
        .await?;
        let lease = bind_to_connection.then(|| {
            LimitIngestLeaseConnection(std::sync::Arc::new(std::sync::Mutex::new(stream)))
        });
        Ok::<_, String>((capability, lease))
    };
    match tokio::time::timeout(LIMIT_INGEST_MINT_TIMEOUT, mint).await {
        Ok(Ok(minted)) => Some(minted),
        Ok(Err(reason)) => {
            tracing::debug!(
                %account,
                %reason,
                "account limits: the daemon gave no limit-ingest capability, so the sandboxed \
                 capture wrapper records no limits"
            );
            None
        }
        Err(_) => {
            tracing::debug!(
                %account,
                "account limits: the daemon did not answer in time, so the sandboxed capture \
                 wrapper records no limits"
            );
            None
        }
    }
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

/// EG3: assemble the sandbox's deny-by-default base egress allowlist.
///
/// The list is the third-party-Extra-declared MCP hosts (`extras_hosts`) plus —
/// whenever the egress firewall will actually be active — the agent's own LLM
/// endpoint host(s) (`llm_hosts`). When the firewall is inactive the LLM hosts
/// are NOT added, so a plain open-network launch is never silently forced onto
/// the deny-by-default dynamic path (a non-empty host list is one of the two
/// triggers for that path; see `sandbox_core::process` `dynamic` gating).
///
/// `firewall_active` mirrors that gate: true when a resolver control channel is
/// wired (`--allow-dynamic-domains`) or an Extra already declared egress hosts.
#[cfg(target_os = "linux")]
fn assemble_base_egress_allowlist(
    extras_hosts: &[String],
    llm_hosts: &[String],
    firewall_active: bool,
) -> Vec<String> {
    let mut hosts: Vec<String> = extras_hosts.to_vec();
    if firewall_active {
        for llm_host in llm_hosts {
            if !hosts.iter().any(|existing| existing.eq_ignore_ascii_case(llm_host)) {
                hosts.push(llm_host.clone());
            }
        }
    }
    hosts
}

/// Resolve the uplink and deny-by-default allowlists for a Linux agent sandbox.
///
/// A network-isolated coding agent still needs to reach its own model endpoint.
/// Giving the namespace an unrestricted slirp uplink would also let agent tools
/// reach arbitrary hosts, so restricted launches enable the uplink only together
/// with an nftables allowlist. Hostnames use the DNS-informed dynamic allowlist;
/// IP-literal endpoints (notably hermetic test proxies) use the static IP list
/// because an IP-literal connection performs no DNS lookup that could populate
/// the dynamic sets.
#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
struct SandboxEgressPlan {
    allow_internet: bool,
    allowlist_hosts: Vec<String>,
    allowlist_ips: Vec<std::net::IpAddr>,
}

#[cfg(target_os = "linux")]
fn sandbox_egress_plan(
    unrestricted_network: bool,
    resolver_control_active: bool,
    extras_hosts: &[String],
    llm_hosts: &[String],
) -> SandboxEgressPlan {
    let firewall_active =
        !unrestricted_network || resolver_control_active || !extras_hosts.is_empty();
    let combined = assemble_base_egress_allowlist(extras_hosts, llm_hosts, firewall_active);

    let mut allowlist_hosts = Vec::new();
    let mut allowlist_ips = Vec::new();
    for host in combined {
        match host.parse::<std::net::IpAddr>() {
            Ok(ip) if !allowlist_ips.contains(&ip) => allowlist_ips.push(ip),
            Ok(_) => {}
            Err(_) => allowlist_hosts.push(host),
        }
    }

    // A resolver control channel itself activates the dynamic firewall even
    // before the first domain grant. Otherwise a restricted launch only gets a
    // slirp uplink when at least one concrete destination can be enforced.
    let enforceable_firewall =
        resolver_control_active || !allowlist_hosts.is_empty() || !allowlist_ips.is_empty();

    SandboxEgressPlan {
        allow_internet: unrestricted_network || enforceable_firewall,
        allowlist_hosts,
        allowlist_ips,
    }
}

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

    /// Enable sandbox mode
    #[arg(long)]
    pub sandbox: bool,

    /// Sandbox type (when sandbox is enabled)
    #[arg(long, default_value = "local")]
    pub sandbox_type: String,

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

    /// The posture a `--sandbox --sandbox-type local` launch builds.
    ///
    /// `dynamic` (the default, and the behaviour before this flag existed)
    /// keeps the host's tree writable and gates reads interactively, which is
    /// what an interactive agent keeping state under `$HOME` needs.
    ///
    /// `static` seals the whole mount tree read-only and re-opens only the
    /// workspace, the private `/tmp` and the directories the launch binds
    /// read-write. It is the posture the safety-prompt gate's third condition
    /// is *satisfiable* in: the dynamic posture does not remount the host's
    /// root read-only, so `ah_recorder::filesystem_sandbox`'s probe correctly
    /// reports a writable host view there and every destructive-command prompt
    /// parks (`specs/Agent-Safety-Prompts.md`, milestone S4). Choosing it
    /// means the agent's `$HOME` is read-only unless the launch also isolates
    /// it (`--home-isolation`), which binds the managed home read-write.
    #[arg(long = "sandbox-mode", value_enum, default_value = "dynamic")]
    pub sandbox_mode: crate::sandbox::SandboxModeArg,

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

    /// Allow network access in sandbox
    #[arg(long, value_parser = parse_bool)]
    pub allow_network: Option<bool>,

    /// Allow container access in sandbox
    #[arg(long, value_parser = parse_bool)]
    pub allow_containers: Option<bool>,

    /// Allow VM workloads in sandbox
    #[arg(long = "allow-vms", value_parser = parse_bool)]
    pub allow_vms: Option<bool>,

    /// Allow KVM access in sandbox
    #[arg(long, value_parser = parse_bool)]
    pub allow_kvm: Option<bool>,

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

    /// Additional writable paths to bind mount
    #[arg(long)]
    pub mount_rw: Vec<PathBuf>,

    /// Paths to promote to copy-on-write overlays
    #[arg(long)]
    pub overlay: Vec<PathBuf>,

    /// Mount the workspace read-only inside the sandbox (bound read-only onto
    /// itself after the writable areas are opened), so the agent changes
    /// nothing in it; `--mount-rw` paths outside it stay writable. Needs
    /// `--sandbox`. The REST server passes a task's
    /// `sandbox.read-only-workspace` here.
    #[arg(long = "read-only-workspace")]
    pub read_only_workspace: bool,

    /// Hide a path inside the sandbox (repeatable): a directory is covered by
    /// an empty one, a file by an empty file. A `--mount-rw`, `--mount-ro` or
    /// workspace path below it stays reachable with its own class. Needs the
    /// Linux sandbox in the static posture (`--sandbox --sandbox-mode
    /// static`), the only posture that hides; refused otherwise rather than
    /// ignored. The REST server passes a task's `sandbox.blacklist-paths` here.
    #[arg(long = "blacklist", value_name = "PATH")]
    pub blacklist: Vec<PathBuf>,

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
    /// - auto: Automatically detect the best available interpreter (default).
    ///   Prefers Electron when available, falls back to system node.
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

    /// Add an Extra (by `name` or `name@version`) to the effective set for this
    /// launch. Repeatable. Resolved AFTER the config layers merge, mirroring
    /// `--auto-answer`: `effective = (layered [extensions] default ∪ --with) \
    /// --without`. See `specs/Extras.md`.
    #[arg(long = "with", value_name = "EXTRA")]
    pub with_extras: Vec<String>,

    /// Print what this launch would need handed to it, as JSON, and exit. A server
    /// asks before it launches (`ah_proc_contain::launch_secrets`).
    #[arg(long, hide = true)]
    pub print_launch_secret_needs: bool,

    /// Remove an Extra (by name, version-agnostic) from the effective set for
    /// this launch. Repeatable. Removals always win. See `--with`.
    #[arg(long = "without", value_name = "EXTRA")]
    pub without_extras: Vec<String>,

    /// **EX14** — attach a session-affecting Extra to a specific ROLE (a
    /// session-loop sub-agent `planning`/`implementation`/`reviewer`/… or a review
    /// role) for this launch. Format `ROLE:EXTRA[:key=value]`; repeatable. The
    /// role's effective set is `UNION(task session-affecting set, role set)`; only
    /// `affects_sessions = true` Extras are eligible per-role. See
    /// `specs/Extras.md` §"Per-Role & Sub-Agent Extras".
    #[arg(long = "role-with", value_name = "ROLE:EXTRA")]
    pub role_with_extras: Vec<String>,

    /// **EX14** — remove a named Extra from a ROLE's set for this launch. Format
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

    /// The first-response `ah agent monitor` bootstrap resolved for this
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
    // The command supervisor that started this launch, named to it on macOS
    // so that a stop the supervisor sent the whole tree is not forwarded to
    // the agent a second time (`ah_proc_contain::walk::tree_signal_sender`).
    // Read once, at this scrub, and kept for the launch's own stop-signal
    // handling and its capture wrapper (`launch_tree_signal_sender`); true of
    // this hop only — an agent's own launches run under no
    // such supervisor, and one that inherited the pid would read that
    // process's every `kill(2)` as tree-wide and swallow it. Spelled out
    // because the constant's module is Unix-only; a test pins the two.
    "AH_TREE_SIGNAL_SENDER",
    // Consumed by the re-run they were meant for; never the agent's.
    RERUN_PREPARED_WORKSPACE_ENV,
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
    let _ = launch_tree_signal_sender();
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

/// The command supervisor this launch runs under, as it named itself in
/// `AH_TREE_SIGNAL_SENDER` (macOS; `ah_proc_contain::walk::tree_signal_sender`),
/// read once: [`scrub_internal_env_vars`] takes the variable out of this
/// process's environment, and the launch still needs it afterwards, to tell
/// the supervisor's tree-wide stop from one addressed to it alone.
#[cfg(unix)]
pub(crate) fn launch_tree_signal_sender() -> Option<libc::pid_t> {
    static SENDER: std::sync::OnceLock<Option<libc::pid_t>> = std::sync::OnceLock::new();
    *SENDER.get_or_init(ah_proc_contain::walk::tree_signal_sender)
}

/// Name `sender`, the command supervisor this launch runs under, to the
/// request-capture wrapper `command` starts (`llm-api-proxy
/// raw-tls-mitm-launch`), which forwards stops to the agent as this launch
/// forwards them to it, and must tell the supervisor's tree-wide stop apart
/// as well (specs/LLM-Request-Capture.md, "When capture runs"). The wrapper
/// reads the name and does not pass it to the agent. A command that is the
/// agent itself is not given it: the agent's own launches run under no such
/// supervisor ([`INTERNAL_ENV_VARS`]).
#[cfg(unix)]
pub(crate) fn name_tree_signal_sender_to_capture_wrapper(
    command: &mut std::process::Command,
    sender: Option<libc::pid_t>,
) {
    let Some(sender) = sender else {
        return;
    };
    // The subcommand `agent_launchers` builds the wrapper with.
    if command.get_args().any(|arg| arg == "raw-tls-mitm-launch") {
        command.env("AH_TREE_SIGNAL_SENDER", sender.to_string());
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
    // The organization the session was bootstrapped for. Not a control-plane
    // secret — it names the session's own tenant — and the in-session readers
    // of the notification queue (`ah agent monitor`, the notification hook)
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

#[cfg(target_os = "linux")]
fn default_allow_kvm() -> bool {
    Path::new("/dev/kvm").exists()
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
    /// Resolve the execution target from the two flags that select it.
    ///
    /// `sandbox_type` is the already-normalized launcher spelling (`local`,
    /// `devcontainer`, `vm`); `ah review` normalizes its `remote-*` aliases
    /// through `review_launcher_sandbox_type` before calling in. Unrecognized
    /// values resolve to [`Self::LocalSandbox`] because that is where the
    /// dispatch in `run()` sends them (and where `validate_args` rejects them).
    pub(crate) fn resolve(sandbox_enabled: bool, sandbox_type: &str) -> Self {
        if !sandbox_enabled {
            return Self::Host;
        }
        match sandbox_type {
            "vm" => Self::Vm,
            "devcontainer" => Self::Devcontainer,
            _ => Self::LocalSandbox,
        }
    }

    /// Human-readable description of the resolved target, including the flag
    /// state that produced it, for the refusal message.
    fn describe(self, sandbox_type: &str) -> String {
        match self {
            Self::Host => "the host itself (no sandbox is enabled)".to_string(),
            Self::LocalSandbox => {
                format!("the host-local sandbox (--sandbox-type {sandbox_type})")
            }
            Self::Devcontainer => {
                "a devcontainer executor (--sandbox-type devcontainer)".to_string()
            }
            Self::Vm => "a VM executor (--sandbox-type vm)".to_string(),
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
    sandbox_enabled: bool,
    sandbox_type: &str,
    selectors: ExecutionTargetSelectors<'_>,
) -> anyhow::Result<()> {
    let target = ExecutionTarget::resolve(sandbox_enabled, sandbox_type);

    // Selectors only the VM executor reads. Evidence: `--vm-orchestrator` and
    // `--vm-guest-os` are read by `validate_args` (under `sandbox_type == "vm"`),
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
        "--sandbox-type vm (or --sandbox-type devcontainer)"
    } else {
        "--sandbox-type vm"
    };
    let remedy = if sandbox_enabled {
        format!("Pass {needed} to run there")
    } else {
        format!(
            "Enable the sandbox and pass {needed} to run there \
             (`ah agent start` spells this `--sandbox {needed}`; the direct launchers \
             such as `ah codex` and `ah review` sandbox by default, so drop `--no-sandbox`)"
        )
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
        target.describe(sandbox_type),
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
        if !self.sandbox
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
            let mut stream = ah_server::ensure_daemon_running(options)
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
    ) -> crate::agent::extras_launch::LlmTrafficRoute {
        use crate::agent::extras_launch::LlmTrafficRoute;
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
            CaptureLaunch, process_env, provider_endpoint_overridden_in_env,
            transparent_request_capture_enabled_in_process_env,
        };
        let capture_is_the_route = self.custom_llm_api_capture_backend(agent_software).is_some();
        let flag_is_set =
            |value: &Option<String>| value.as_deref().is_some_and(|value| !value.trim().is_empty());
        let endpoint_overridden = (!capture_is_the_route && flag_is_set(&self.llm_api))
            || flag_is_set(&self.llm_api_proxy_url)
            || provider_endpoint_overridden_in_env(agent_software, process_env);
        transparent_request_capture_enabled_in_process_env(CaptureLaunch {
            monitoring_enabled: !self.no_monitoring,
            capture_is_the_route,
            endpoint_overridden,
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
        mut extras_teardown_guard: Option<crate::agent::extras_launch::ExtrasTeardownGuard>,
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
        name_tree_signal_sender_to_capture_wrapper(cmd.as_std_mut(), launch_tree_signal_sender());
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
                let tree_sender = launch_tree_signal_sender();
                let status = tokio::task::spawn_blocking(move || {
                    ah_proc_contain::forward_signals::run_as_stand_in_under(
                        &mut std_cmd,
                        tree_sender,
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
        // bypasses the Extras teardown guard's `Drop`. Run teardown explicitly
        // now — mirroring the agent-home cleanup above — so the foreground
        // spawn-wait-exit launch leaves no materialized Extra artifacts behind.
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
        if let Some(sender) = launch_tree_signal_sender() {
            command.env("AH_TREE_SIGNAL_SENDER", sender.to_string());
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let tree_sender = launch_tree_signal_sender();
            let status = tokio::task::spawn_blocking(move || {
                ah_proc_contain::forward_signals::run_as_stand_in_under(&mut command, tree_sender)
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
        // Remote LLM proxy (milestone M5): the agent runs behind the device
        // relay instead, whatever `--no-monitoring` says. The relay is a
        // wrapper with an `--out-dir` like the capture wrapper, which the
        // sandbox arms make visible to it.
        // Department SaaS Connectors M7f: patterns this launch's connectors
        // declared (exported by `apply_launch_extras`) must reach a shielding
        // proxy. Every route below that does not build the capture wrapper
        // with them refuses the launch instead of running it unshielded.
        let department_shield_patterns =
            crate::agent::extras_launch::exported_department_shield_patterns();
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
                    self.sandbox,
                    cfg!(target_os = "linux") && self.sandbox_type == "local",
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
            });
        let mut prepared = agent.prepare_launch(config).await?;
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
        let wrapped = crate::agent_launchers::wrap_command_with_transparent_request_capture_backend(
            agent_software,
            child_program,
            child_args,
            &session_id,
            agent_version.as_deref(),
            self.custom_llm_api_capture_backend(agent_software),
            codex_auth,
            // The Linux sandbox arm runs this command (the wrapper) inside the
            // namespace sandbox, as it does the remote relay above, and the
            // macOS one inside the Seatbelt profile.
            crate::agent_launchers::WrapperSandbox::for_local_launch(
                self.sandbox && self.sandbox_type == "local",
            ),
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
        if let (Some(lease), Some(crate::agent_launchers::AccountLimitsSink::Database(_))) = (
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
        extras_teardown_guard: Option<crate::agent::extras_launch::ExtrasTeardownGuard>,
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
        // (FM-AREQ37).
        if !self.request_capture_should_wrap_agent(agent_software)
            && self.remote_llm_proxy.is_none()
            && !holds_host_home_projection
            && self.adopted_session_row.is_none()
            && git_worktree.is_none()
            && self.required_proxy_stage_flag().is_none()
            // `--acp-stdio` adds its bridge flag to the prepared command.
            && !self.acp_stdio
        {
            // Raw `exec` replaces the process image, so the materialized Extra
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
        let mut cmd = Command::new(ah_path);
        cmd.arg("branch")
            .arg("create")
            .arg("--json")
            .env("AH_BRANCH_EPHEMERAL_OWNER", "1");

        // Add working copy mode if not auto
        if self.working_copy != WorkingCopyMode::Isolated {
            cmd.arg("--working-copy").arg(self.working_copy.as_str());
        }

        // Add filesystem snapshot provider if not auto
        if self.fs_snapshots != FsSnapshotsType::Auto {
            cmd.arg("--fs-snapshots").arg(self.fs_snapshots.as_config_str());
        }

        // Add working directory if specified
        if let Some(ref cwd) = self.cwd {
            cmd.arg("--cwd").arg(cwd);
        }

        // Forward the resolved starting point (if any) so that the
        // `ah branch create` subprocess restores from the requested snapshot.
        let starting_point_repository = agent_starting_point_repository(self.cwd.as_deref());
        if let Some(ref sp) = resolve_agent_starting_point(
            &self.from_snapshot,
            &self.starting_point,
            &starting_point_repository,
        ) {
            cmd.arg("--from-snapshot").arg(sp);
        }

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
    /// 3. **A fresh workspace.** When the provider made a ZFS or Btrfs clone, the
    ///    launch re-runs itself inside the clone's path-preserving view —
    ///    `specs/FS-Snapshots/FS-Snapshots-Overview.md`: "Cow‑overlay:
    ///    mount/bind so the agent sees the workspace at the original repo path"
    ///    — then settles a session row it registered from how the re-run
    ///    ended, removes the clone and exits with the re-run's status. Other
    ///    providers' workspaces are returned and used where they are, as before.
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
        let provider = match workspace.provider {
            ah_fs_snapshots::SnapshotProviderKind::Zfs => "zfs",
            ah_fs_snapshots::SnapshotProviderKind::Btrfs => "btrfs",
            // AgentHarborFS presents its own branch view (and in interpose mode
            // `exec_path` is a backstore, not a view at all); git worktrees are
            // never bound. Both keep running where they were prepared.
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
            return Ok((Some(workspace), None));
        };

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
            "running the agent launch inside the clone's path-preserving view"
        );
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
        // This process prepared the clone, so it removes it, however the re-run
        // ended — a launch that could not start must not leave a dataset behind.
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
        self.sandbox && matches!(self.sandbox_type.as_str(), "vm" | "devcontainer")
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
        ExecutionTarget::resolve(self.sandbox, &self.sandbox_type)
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
        if !(self.sandbox && self.sandbox_type == "vm") {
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
        let recipe_path = match self.sandbox_type.as_str() {
            "vm" if self.sandbox => discover_linux_vm_recipe(start_dir),
            "devcontainer" if self.sandbox => discover_devcontainer_recipe(start_dir),
            _ => return BTreeMap::new(),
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
        if !(self.sandbox && self.sandbox_type == "devcontainer") {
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

    fn credential_env_allowlist(agent: AgentSoftware) -> &'static [&'static str] {
        match agent {
            AgentSoftware::Claude => &[
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                // A setup token is self-contained and can cross an executor
                // boundary verbatim. ANTHROPIC_API_KEY_FILE is deliberately
                // absent: its value is a host path, not portable credential
                // material. Native credential files use credential_files.
                "CLAUDE_CODE_OAUTH_TOKEN",
                "ANTHROPIC_BASE_URL",
            ],
            AgentSoftware::Codex => &[
                "OPENAI_API_KEY",
                "CODEX_API_KEY",
                // OPENAI_API_KEY_FILE is a host path. Codex's native
                // auth.json can be projected through credential_files, but an
                // arbitrary host key-file path cannot be valid in the guest.
                "OPENAI_BASE_URL",
                "OPENAI_API_BASE",
            ],
            AgentSoftware::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            AgentSoftware::Qwen => &[
                "QWEN_API_KEY",
                "OPENAI_API_KEY",
                "OPENAI_BASE_URL",
                "OPENAI_API_BASE",
            ],
            AgentSoftware::Goose => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "GOOSE_OPENAI_API_KEY",
                "GOOSE_ANTHROPIC_API_KEY",
                "GOOSE_GOOGLE_API_KEY",
                "GOOSE_GEMINI_API_KEY",
                "OPENAI_HOST",
                "OPENAI_BASE_URL",
            ],
            AgentSoftware::Opencode => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "OPENCODE_API_KEY",
                "OPENAI_BASE_URL",
            ],
            AgentSoftware::Grok => &[
                "XAI_API_KEY",
                "GROK_CODE_XAI_API_KEY",
                // GROK_HOME is host-local. Its auth.json is projected to the
                // guest's native .grok/auth.json path instead.
                "GROK_CLI_CHAT_PROXY_BASE_URL",
                "GROK_API_BASE_URL",
                "GROK_MODELS_BASE_URL",
            ],
            // Muse's endpoint is an argument (`--base-url`), not a variable;
            // its synthetic HOME is rebuilt by the adapter in the guest.
            AgentSoftware::Muse => &["META_API_KEY"],
            // agy has no API-key env surface; credentials are the stored OAuth
            // token, reached by relocating GEMINI_DIR.
            AgentSoftware::AntiGravity => &[],
            AgentSoftware::Copilot => &[
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "COPILOT_GITHUB_TOKEN",
                "GITHUB_COPILOT_TOKEN",
                "COPILOT_PROVIDER_API_KEY",
            ],
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                &["CURSOR_API_KEY", "CURSOR_AUTH_TOKEN"]
            }
            _ => &[],
        }
    }

    fn primary_api_key_env_for_agent(agent: AgentSoftware) -> Option<&'static str> {
        match agent {
            AgentSoftware::Claude => Some("ANTHROPIC_API_KEY"),
            AgentSoftware::Codex | AgentSoftware::Opencode | AgentSoftware::Qwen => {
                Some("OPENAI_API_KEY")
            }
            AgentSoftware::Gemini => Some("GEMINI_API_KEY"),
            AgentSoftware::Goose => Some("OPENAI_API_KEY"),
            AgentSoftware::Grok => Some("XAI_API_KEY"),
            AgentSoftware::Muse => Some("META_API_KEY"),
            AgentSoftware::AntiGravity => None,
            AgentSoftware::Copilot => Some("GITHUB_TOKEN"),
            AgentSoftware::CursorCli | AgentSoftware::Cursor => Some("CURSOR_API_KEY"),
            _ => None,
        }
    }

    fn placeholder_sensitive_api_key_names_for_agent(
        agent: AgentSoftware,
    ) -> &'static [&'static str] {
        match agent {
            AgentSoftware::Claude => &["ANTHROPIC_API_KEY", "api_key", "apiKey", "primaryApiKey"],
            AgentSoftware::Codex => &["OPENAI_API_KEY", "CODEX_API_KEY", "api_key", "apiKey"],
            AgentSoftware::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY", "api_key", "apiKey"],
            AgentSoftware::Qwen => &["QWEN_API_KEY", "OPENAI_API_KEY", "api_key", "apiKey"],
            AgentSoftware::Goose => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "GOOSE_OPENAI_API_KEY",
                "GOOSE_ANTHROPIC_API_KEY",
                "GOOSE_GOOGLE_API_KEY",
                "GOOSE_GEMINI_API_KEY",
                "api_key",
                "apiKey",
            ],
            AgentSoftware::Opencode => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "OPENCODE_API_KEY",
                "api_key",
                "apiKey",
            ],
            AgentSoftware::Grok => &["XAI_API_KEY", "GROK_CODE_XAI_API_KEY", "api_key", "apiKey"],
            AgentSoftware::Muse => &["META_API_KEY"],
            AgentSoftware::Copilot => &[
                "GITHUB_TOKEN",
                "GITHUB_COPILOT_TOKEN",
                "githubToken",
                "oauth_token",
                "token",
            ],
            AgentSoftware::CursorCli | AgentSoftware::Cursor => &[
                "CURSOR_API_KEY",
                "CURSOR_AUTH_TOKEN",
                "cursorApiKey",
                "cursorAuthToken",
                "api_key",
                "apiKey",
                "token",
            ],
            _ => &[],
        }
    }

    /// A placeholder may travel to a REMOTE executor, but only Agent Harbor's
    /// own and only beside an endpoint of Agent Harbor's own choosing.
    ///
    /// The remote case is legitimately different from the local one: a remote
    /// agent runs on another machine, where the local operator's exported
    /// environment does not apply and cannot be substituted for a missing key.
    /// Sending the placeholder is then correct — it is what makes a CLI that
    /// refuses to start without a key start, and the pinned base URL is what
    /// makes it harmless.
    ///
    /// That reasoning covers every placeholder Agent Harbor ISSUES (the ask
    /// dispatch's, the custom-endpoint one, Codex's, and the REST server's
    /// default-provider stand-in) and none of the generic test values, which
    /// pair with no endpoint of ours and would simply fail at the provider.
    fn remote_api_key_placeholder_allowed(config: &AgentLaunchConfig, value: &str) -> bool {
        config.api_server.is_some()
            && ah_agents::llm_credentials::is_ah_issued_placeholder_api_key(value)
    }

    fn push_remote_credential_env(
        env: &mut Vec<AgentCredentialEnv>,
        seen: &mut HashSet<String>,
        name: &str,
        value: impl Into<String>,
    ) {
        let value = value.into();
        if value.trim().is_empty() || !seen.insert(name.to_string()) {
            return;
        }
        env.push(AgentCredentialEnv {
            name: name.to_string(),
            value,
        });
    }

    fn remote_credential_env_entry_is_usable(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        name: &str,
        value: &str,
    ) -> bool {
        if Self::placeholder_sensitive_api_key_names_for_agent(agent).contains(&name)
            && Self::api_key_is_known_placeholder(value)
        {
            if Self::remote_api_key_placeholder_allowed(config, value) {
                return true;
            }
            tracing::warn!(
                agent = %agent.cli_arg(),
                env = name,
                "Skipping placeholder API key env for remote executor"
            );
            return false;
        }
        true
    }

    fn push_usable_remote_credential_env(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        env: &mut Vec<AgentCredentialEnv>,
        seen: &mut HashSet<String>,
        name: &str,
        value: impl Into<String>,
    ) {
        let value = value.into();
        if !Self::remote_credential_env_entry_is_usable(agent, config, name, &value) {
            return;
        }
        Self::push_remote_credential_env(env, seen, name, value);
    }

    fn configured_credential_suppresses_remote_alias(
        agent: AgentSoftware,
        credential: &ah_agents::llm_credentials::AgentCredential,
        name: &str,
    ) -> bool {
        let Some(configured_name) = Self::primary_api_key_env_for_agent(agent) else {
            return false;
        };
        matches!(
            credential,
            ah_agents::llm_credentials::AgentCredential::Configured(_)
        ) && ah_agents::llm_credentials::credential_names_share_role(
            agent.cli_arg(),
            configured_name,
            name,
        )
    }

    fn remote_role_has_transportable_credential(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        allowlist: &HashSet<&'static str>,
        primary_name: &str,
    ) -> bool {
        allowlist.iter().copied().any(|name| {
            if !ah_agents::llm_credentials::credential_names_share_role(
                agent.cli_arg(),
                primary_name,
                name,
            ) {
                return false;
            }

            let value = config
                .env_vars
                .iter()
                .rev()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, value)| value.clone())
                .filter(|value| !value.trim().is_empty())
                .or_else(|| std::env::var(name).ok().filter(|value| !value.trim().is_empty()));
            value.is_some_and(|value| {
                Self::remote_credential_env_entry_is_usable(agent, config, name, &value)
            })
        })
    }

    fn remote_credential_env_for_config(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> Vec<AgentCredentialEnv> {
        let allowlist: HashSet<&'static str> =
            Self::credential_env_allowlist(agent).iter().copied().collect();
        let credential = config.credential();
        let mut env = Vec::new();
        let mut seen = HashSet::new();

        if let (Some(name), Some(key)) =
            (Self::primary_api_key_env_for_agent(agent), &config.api_key)
        {
            let transportable_operator_credential = matches!(
                &credential,
                ah_agents::llm_credentials::AgentCredential::Placeholder(_)
            )
                && Self::remote_role_has_transportable_credential(agent, config, &allowlist, name);
            if !transportable_operator_credential {
                Self::push_usable_remote_credential_env(
                    agent,
                    config,
                    &mut env,
                    &mut seen,
                    name,
                    key.clone(),
                );
            }
        }

        if let Some(api_server) = &config.api_server {
            for name in ["OPENAI_BASE_URL", "OPENAI_API_BASE", "ANTHROPIC_BASE_URL"] {
                if allowlist.contains(name) {
                    Self::push_remote_credential_env(&mut env, &mut seen, name, api_server.clone());
                }
            }
        }

        // Agent launchers apply env_vars in order, so duplicate names are
        // last-value-wins. Walk backwards here to reconstruct the same
        // effective environment while `seen` keeps one wire entry per name.
        for (name, value) in config.env_vars.iter().rev() {
            if allowlist.contains(name.as_str())
                && !Self::configured_credential_suppresses_remote_alias(agent, &credential, name)
            {
                Self::push_usable_remote_credential_env(
                    agent,
                    config,
                    &mut env,
                    &mut seen,
                    name,
                    value.clone(),
                );
            }
        }

        for name in allowlist {
            if seen.contains(name) {
                continue;
            }
            if Self::configured_credential_suppresses_remote_alias(agent, &credential, name) {
                continue;
            }
            if let Ok(value) = std::env::var(name) {
                Self::push_usable_remote_credential_env(
                    agent, config, &mut env, &mut seen, name, value,
                );
            }
        }

        env
    }

    fn wire_relative_path(path: &Path) -> String {
        path.components()
            .filter_map(|component| match component {
                std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    async fn remote_credential_files_for_config(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<Vec<AgentCredentialFile>> {
        let relative = Self::agent_home_credential_relative_path(agent);
        let mirrors = Self::agent_home_credential_mirror_relative_paths(agent);
        // The managed home's own copies first (primary, then mirrors), then,
        // for a no-account launch, the host's native files. The first usable
        // one is sent under the primary path and every mirror path, so each of
        // the agent's credential stacks finds it on the remote side.
        let home_candidates = std::iter::once(&relative)
            .chain(&mirrors)
            .map(|candidate| config.home_dir.join(candidate))
            .collect::<Vec<_>>();
        let host_candidates = if config.copy_credentials {
            Self::external_host_credential_candidate_paths(agent)
        } else {
            Vec::new()
        };
        for candidate in home_candidates.iter().chain(&host_candidates) {
            if let Some(file) =
                Self::remote_credential_file_from_path(agent, &relative, candidate).await?
            {
                let mut files = Vec::with_capacity(1 + mirrors.len());
                for mirror in &mirrors {
                    files.push(AgentCredentialFile {
                        relative_path: Self::wire_relative_path(mirror),
                        contents_utf8: file.contents_utf8.clone(),
                    });
                }
                files.insert(0, file);
                return Ok(files);
            }
        }

        Ok(Vec::new())
    }

    async fn remote_credential_file_from_path(
        agent: AgentSoftware,
        relative: &Path,
        path: &Path,
    ) -> anyhow::Result<Option<AgentCredentialFile>> {
        let metadata = match tokio::fs::metadata(&path).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("Failed to inspect credential file '{}'", path.display())
                });
            }
        };
        if !metadata.is_file() {
            return Ok(None);
        }
        if metadata.len() > MAX_REMOTE_CREDENTIAL_FILE_BYTES {
            anyhow::bail!(
                "Credential file '{}' is too large to send to a remote executor ({} bytes > {} bytes)",
                path.display(),
                metadata.len(),
                MAX_REMOTE_CREDENTIAL_FILE_BYTES
            );
        }
        let contents = tokio::fs::read_to_string(&path).await.with_context(|| {
            format!(
                "Credential file '{}' must be valid UTF-8 to send to a remote executor",
                path.display()
            )
        })?;
        if !Self::remote_credential_file_is_usable(agent, path, &contents)? {
            return Ok(None);
        }
        Ok(Some(AgentCredentialFile {
            relative_path: Self::wire_relative_path(relative),
            contents_utf8: contents,
        }))
    }

    fn remote_credential_file_is_usable(
        agent: AgentSoftware,
        path: &Path,
        contents: &str,
    ) -> anyhow::Result<bool> {
        match agent {
            AgentSoftware::Claude => {
                let credentials: serde_json::Value =
                    serde_json::from_str(contents).with_context(|| {
                        format!(
                            "Claude credential file '{}' exists but does not contain valid JSON",
                            path.display()
                        )
                    })?;

                Ok(Self::claude_remote_credentials_are_usable(
                    &credentials,
                    path,
                ))
            }
            AgentSoftware::Codex => {
                let credentials: serde_json::Value =
                    serde_json::from_str(contents).with_context(|| {
                        format!(
                            "Codex credential file '{}' exists but does not contain valid JSON",
                            path.display()
                        )
                    })?;

                Ok(Self::codex_remote_credentials_are_usable(
                    &credentials,
                    path,
                ))
            }
            AgentSoftware::AntiGravity => {
                let usable =
                    serde_json::from_str::<serde_json::Value>(contents).is_ok_and(|credentials| {
                        ah_agents::antigravity::is_usable_stored_token(&credentials)
                    });
                if !usable {
                    tracing::warn!(
                        path = %path.display(),
                        "Skipping agy credential file for remote executor because it holds no usable login"
                    );
                }
                Ok(usable)
            }
            _ => {
                let Ok(credentials) = serde_json::from_str::<serde_json::Value>(contents) else {
                    return Ok(true);
                };
                if Self::json_api_key_material_for_agent(agent, &credentials)
                    == RemoteApiKeyMaterial::PlaceholderOnly
                {
                    tracing::warn!(
                        path = %path.display(),
                        agent = %agent.cli_arg(),
                        "Skipping credential file for remote executor because it contains only a placeholder API key"
                    );
                    return Ok(false);
                }
                Ok(true)
            }
        }
    }

    fn claude_remote_credentials_are_usable(credentials: &serde_json::Value, path: &Path) -> bool {
        let api_key_material =
            Self::json_api_key_material_for_agent(AgentSoftware::Claude, credentials);
        if api_key_material == RemoteApiKeyMaterial::Usable {
            return true;
        }

        match ah_credentials::claude::assess_claude_oauth(credentials, chrono::Utc::now()) {
            Ok(Some(_)) => true,
            Ok(None) if api_key_material == RemoteApiKeyMaterial::PlaceholderOnly => {
                tracing::warn!(
                    path = %path.display(),
                    "Skipping Claude credential file for remote executor because it contains only a placeholder API key"
                );
                false
            }
            Ok(None) => {
                tracing::warn!(
                    path = %path.display(),
                    "Skipping Claude credential file for remote executor because it has no supported auth material"
                );
                false
            }
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    reason = ?error.kind(),
                    "Skipping Claude credential file that failed launch-readiness validation"
                );
                false
            }
        }
    }

    fn codex_remote_credentials_are_usable(credentials: &serde_json::Value, path: &Path) -> bool {
        let api_key =
            ah_credentials::provider_headers::json_string_at(credentials, &["OPENAI_API_KEY"])
                .or_else(|| {
                    ah_credentials::provider_headers::json_string_at(credentials, &["api_key"])
                })
                .or_else(|| {
                    ah_credentials::provider_headers::json_string_at(credentials, &["apiKey"])
                });

        if api_key.as_deref().is_some_and(|key| !Self::api_key_is_known_placeholder(key)) {
            return true;
        }

        if ah_credentials::provider_headers::json_string_at(credentials, &["oauth", "access_token"])
            .or_else(|| {
                ah_credentials::provider_headers::json_string_at(
                    credentials,
                    &["tokens", "access_token"],
                )
            })
            .or_else(|| {
                ah_credentials::provider_headers::json_string_at(credentials, &["access_token"])
            })
            .or_else(|| {
                ah_credentials::provider_headers::json_string_at(credentials, &["accessToken"])
            })
            .is_some()
        {
            return true;
        }

        if api_key.as_deref().is_some_and(Self::api_key_is_known_placeholder) {
            tracing::warn!(
                path = %path.display(),
                "Skipping Codex credential file for remote executor because it contains only a placeholder API key"
            );
            return false;
        }

        tracing::warn!(
            path = %path.display(),
            "Skipping Codex credential file for remote executor because it has no supported auth material"
        );
        false
    }

    fn json_api_key_material_for_agent(
        agent: AgentSoftware,
        credentials: &serde_json::Value,
    ) -> RemoteApiKeyMaterial {
        let names = Self::placeholder_sensitive_api_key_names_for_agent(agent);
        Self::json_api_key_material_for_names(credentials, names)
    }

    fn json_api_key_material_for_names(
        value: &serde_json::Value,
        names: &[&str],
    ) -> RemoteApiKeyMaterial {
        let mut material = RemoteApiKeyMaterial::None;
        Self::collect_json_api_key_material(value, names, &mut material);
        material
    }

    fn collect_json_api_key_material(
        value: &serde_json::Value,
        names: &[&str],
        material: &mut RemoteApiKeyMaterial,
    ) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, nested) in map {
                    if names.contains(&key.as_str()) {
                        if let Some(value) = nested.as_str() {
                            let trimmed = value.trim();
                            if !trimmed.is_empty() {
                                if Self::api_key_is_known_placeholder(trimmed) {
                                    if *material == RemoteApiKeyMaterial::None {
                                        *material = RemoteApiKeyMaterial::PlaceholderOnly;
                                    }
                                } else {
                                    *material = RemoteApiKeyMaterial::Usable;
                                }
                            }
                        }
                    }
                    if *material != RemoteApiKeyMaterial::Usable {
                        Self::collect_json_api_key_material(nested, names, material);
                    }
                }
            }
            serde_json::Value::Array(values) => {
                for nested in values {
                    if *material == RemoteApiKeyMaterial::Usable {
                        return;
                    }
                    Self::collect_json_api_key_material(nested, names, material);
                }
            }
            _ => {}
        }
    }

    /// The one list lives in [`ah_agents::llm_credentials`].
    ///
    /// This was a second copy of the same strings, kept in step with
    /// `ah-agents`' `codex_api_key_is_known_placeholder` by hand. A
    /// security-relevant list with two owners drifts, and the copy that drifts
    /// LOW is the one that lets a placeholder through as a usable credential —
    /// so the values have one owner and both callers ask it.
    fn api_key_is_known_placeholder(api_key: &str) -> bool {
        ah_agents::llm_credentials::is_known_placeholder_api_key(api_key)
    }

    fn remote_credential_env_has_agent_auth(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        credential_env: &[AgentCredentialEnv],
    ) -> bool {
        let auth_names: &[&str] = match agent {
            AgentSoftware::Claude => &[
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_TOKEN",
            ],
            AgentSoftware::Codex => &["OPENAI_API_KEY", "CODEX_API_KEY"],
            AgentSoftware::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            AgentSoftware::Qwen => &["QWEN_API_KEY", "OPENAI_API_KEY"],
            AgentSoftware::Goose => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "GOOSE_OPENAI_API_KEY",
                "GOOSE_ANTHROPIC_API_KEY",
                "GOOSE_GOOGLE_API_KEY",
                "GOOSE_GEMINI_API_KEY",
            ],
            AgentSoftware::Opencode => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "OPENCODE_API_KEY",
            ],
            AgentSoftware::Grok => &["XAI_API_KEY", "GROK_CODE_XAI_API_KEY"],
            AgentSoftware::Muse => &["META_API_KEY"],
            // agy has no API-key env surface; credentials are the stored OAuth
            // token, reached by relocating GEMINI_DIR.
            AgentSoftware::AntiGravity => &[],
            AgentSoftware::Copilot => &[
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "COPILOT_GITHUB_TOKEN",
                "GITHUB_COPILOT_TOKEN",
                "COPILOT_PROVIDER_API_KEY",
            ],
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                &["CURSOR_API_KEY", "CURSOR_AUTH_TOKEN"]
            }
            _ => &[],
        };
        credential_env.iter().any(|entry| {
            if !auth_names.contains(&entry.name.as_str()) || entry.value.trim().is_empty() {
                return false;
            }
            if !Self::remote_credential_env_entry_is_usable(
                agent,
                config,
                &entry.name,
                &entry.value,
            ) {
                return false;
            }
            true
        })
    }

    fn ensure_remote_noninteractive_credentials(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        credential_files: &[AgentCredentialFile],
        credential_env: &[AgentCredentialEnv],
    ) -> anyhow::Result<()> {
        if config.interactive {
            return Ok(());
        }

        if !agent_needs_scoped_credentials(agent)
            || !credential_files.is_empty()
            || Self::remote_credential_env_has_agent_auth(agent, config, credential_env)
        {
            return Ok(());
        }

        anyhow::bail!(
            "No usable scoped credentials found for non-interactive remote {} launch. \
             Refresh or select an Agent Harbor credential account, provide a supported API-key \
             environment variable, or use an agent with active credentials before starting a \
             VM/devcontainer session.",
            agent.cli_arg()
        );
    }

    async fn remote_credentials_for_config(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<(Vec<AgentCredentialFile>, Vec<AgentCredentialEnv>)> {
        let credential_files = Self::remote_credential_files_for_config(agent, config).await?;
        let credential_env = Self::remote_credential_env_for_config(agent, config);
        Ok((credential_files, credential_env))
    }

    async fn checked_remote_credentials_for_config(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<(Vec<AgentCredentialFile>, Vec<AgentCredentialEnv>)> {
        let (credential_files, credential_env) =
            Self::remote_credentials_for_config(agent, config).await?;
        Self::ensure_remote_noninteractive_credentials(
            agent,
            config,
            &credential_files,
            &credential_env,
        )?;
        Ok((credential_files, credential_env))
    }

    fn selected_projected_claude_credential_path(config: &AgentLaunchConfig) -> Option<PathBuf> {
        // Do not use process-environment fallback here. build_agent_config adds
        // this launch-local signal only after it projects a resolved account;
        // an ordinary HOME credential discovered by environment fallback must
        // retain its existing precedence relative to ambient API keys.
        config
            .env_vars
            .iter()
            .rev()
            .find(|(name, _)| name == CLAUDE_PROJECTED_CREDENTIAL_PATH_ENV)
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }

    fn claude_credential_preflight_error() -> anyhow::Error {
        anyhow::anyhow!(CLAUDE_CREDENTIAL_PREFLIGHT_ERROR)
    }

    /// Identify the authoritative selected Claude credential projection and
    /// refresh OAuth, when necessary and possible, before provider credential
    /// capture or remote provisioning.
    ///
    /// The injected operation is deliberately narrower than an endpoint
    /// override: production always supplies the provider-pinned refresh API,
    /// while tests can deterministically exercise ordering and failures without
    /// sending credentials over the network.
    async fn refresh_projected_claude_oauth_with<R, RFut>(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        refresh: R,
    ) -> anyhow::Result<bool>
    where
        R: FnOnce(PathBuf) -> RFut,
        RFut: Future<Output = Result<bool, String>>,
    {
        Self::refresh_projected_claude_oauth_in_context_with(
            agent,
            config,
            ClaudeCredentialPreflightContext::DirectRemoteLaunch,
            refresh,
        )
        .await
    }

    async fn refresh_projected_claude_oauth_in_context_with<R, RFut>(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        context: ClaudeCredentialPreflightContext,
        refresh: R,
    ) -> anyhow::Result<bool>
    where
        R: FnOnce(PathBuf) -> RFut,
        RFut: Future<Output = Result<bool, String>>,
    {
        if agent != AgentSoftware::Claude {
            return Ok(false);
        }
        if context == ClaudeCredentialPreflightContext::DirectRemoteLaunch
            && (config.interactive || config.api_server.is_some())
        {
            return Ok(false);
        }

        let has_explicit_config_api_key = !config.api_key_is_placeholder
            && config.api_key.as_deref().is_some_and(|value| !value.trim().is_empty());
        let has_explicit_env_auth = config.env_vars.iter().any(|(name, value)| {
            Self::credential_env_allowlist(agent).contains(&name.as_str())
                && ah_agents::llm_credentials::is_credential_alias(agent.cli_arg(), name)
                && !value.trim().is_empty()
                && !Self::api_key_is_known_placeholder(value)
        });
        // During managed-proxy setup the proxy URL replaces a pending direct
        // API server, and these auth fields become proxy-session inputs rather
        // than overrides for the selected provider account. Interactivity also
        // cannot repair provider headers after prepare_proxy_session captures
        // them. Direct launches retain their bypasses above and here.
        if context == ClaudeCredentialPreflightContext::DirectRemoteLaunch
            && (has_explicit_config_api_key || has_explicit_env_auth)
        {
            return Ok(false);
        }

        let Some(path) = Self::selected_projected_claude_credential_path(config) else {
            return Ok(false);
        };
        // The projection is the launch home's own file, or, for a host-home
        // launch, the file in the account's AH-owned projection home.
        let expected_path = config.home_dir.join(Self::agent_home_credential_relative_path(agent));
        if path != expected_path
            && !host_home_projection::is_projected_credential_path(agent, &path)
        {
            tracing::warn!(
                "Selected Claude credential projection did not match the managed agent-home path"
            );
            return Err(Self::claude_credential_preflight_error());
        }

        let metadata = tokio::fs::metadata(&path).await.map_err(|_| {
            tracing::warn!("Selected Claude credential projection could not be inspected");
            Self::claude_credential_preflight_error()
        })?;
        if !metadata.is_file() || metadata.len() > MAX_REMOTE_CREDENTIAL_FILE_BYTES {
            tracing::warn!(
                "Selected Claude credential projection was not a usable credential file"
            );
            return Err(Self::claude_credential_preflight_error());
        }

        // Classify only enough to avoid routing API-key credentials through
        // the OAuth refresh implementation. The final consumer independently
        // re-reads after refresh: either proxy account capture or the remote
        // credential payload receives the persisted token, not this snapshot.
        let contents = tokio::fs::read_to_string(&path).await.map_err(|_| {
            tracing::warn!("Selected Claude credential projection could not be read");
            Self::claude_credential_preflight_error()
        })?;
        let credentials = serde_json::from_str::<serde_json::Value>(&contents).map_err(|_| {
            tracing::warn!("Selected Claude credential projection did not contain valid JSON");
            Self::claude_credential_preflight_error()
        })?;
        if Self::json_api_key_material_for_agent(agent, &credentials)
            == RemoteApiKeyMaterial::Usable
        {
            // Credentials-Management.md, "Credential Precedence for Proxied
            // Agent Sessions": a resolved account is tier 1 and ambient
            // exported credentials are tier 2. API-key projections therefore
            // remain authoritative even though they need no OAuth refresh.
            return Ok(true);
        }
        let assessment =
            ah_credentials::claude::assess_claude_oauth(&credentials, chrono::Utc::now()).map_err(
                |error| {
                    tracing::warn!(
                        reason = ?error.kind(),
                        "Selected Claude OAuth projection failed launch-readiness validation"
                    );
                    Self::claude_credential_preflight_error()
                },
            )?;
        let Some(assessment) = assessment else {
            tracing::warn!(
                "Selected Claude credential projection had no supported credential material"
            );
            return Err(Self::claude_credential_preflight_error());
        };
        if assessment.state == ah_credentials::claude::ClaudeOAuthState::Current {
            return Ok(true);
        }

        refresh(path).await.map(|_| true).map_err(|_| {
            tracing::warn!("Claude OAuth refresh failed during launch preflight");
            Self::claude_credential_preflight_error()
        })
    }

    async fn prepare_proxy_session_for_launch_with<R, RFut, P, PFut, T>(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        refresh: R,
        prepare_proxy_session: P,
    ) -> anyhow::Result<T>
    where
        R: FnOnce(PathBuf) -> RFut,
        RFut: Future<Output = Result<bool, String>>,
        P: FnOnce() -> PFut,
        PFut: Future<Output = anyhow::Result<T>>,
    {
        Self::refresh_projected_claude_oauth_in_context_with(
            agent,
            config,
            ClaudeCredentialPreflightContext::ManagedProxyProviderCapture,
            refresh,
        )
        .await?;

        // The production callback enters prepare_proxy_session, whose account
        // reader re-reads the selected material after any refresh above.
        prepare_proxy_session().await
    }

    /// Complete credential preflight and collection before entering a remote
    /// launch's starting-point phase.
    async fn prepare_remote_launch_with<R, RFut, N, NFut, T>(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        refresh: R,
        next_phase: N,
    ) -> anyhow::Result<((Vec<AgentCredentialFile>, Vec<AgentCredentialEnv>), T)>
    where
        R: FnOnce(PathBuf) -> RFut,
        RFut: Future<Output = Result<bool, String>>,
        N: FnOnce() -> NFut,
        NFut: Future<Output = anyhow::Result<T>>,
    {
        let selected_claude_projection =
            Self::refresh_projected_claude_oauth_with(agent, config, refresh).await?;
        let remote_credentials = Self::remote_credentials_for_config(agent, config).await;
        let (credential_files, mut credential_env) = if selected_claude_projection {
            remote_credentials.map_err(|_| Self::claude_credential_preflight_error())?
        } else {
            remote_credentials?
        };
        if selected_claude_projection {
            credential_env.retain(|entry| {
                !ah_agents::llm_credentials::is_credential_alias(agent.cli_arg(), &entry.name)
            });
        }
        Self::ensure_remote_noninteractive_credentials(
            agent,
            config,
            &credential_files,
            &credential_env,
        )?;
        let remote_credentials = (credential_files, credential_env);
        let next = next_phase().await?;
        Ok((remote_credentials, next))
    }

    fn codex_native_config_paths_for_remote_model(config: &AgentLaunchConfig) -> Vec<PathBuf> {
        let mut paths = vec![config.home_dir.join(".codex/config.toml")];

        if let Ok(codex_home) = std::env::var("CODEX_HOME") {
            let codex_home = codex_home.trim();
            if !codex_home.is_empty() {
                paths.push(PathBuf::from(codex_home).join("config.toml"));
            }
        }

        if let Ok(home) = std::env::var("HOME") {
            let home = home.trim();
            if !home.is_empty() {
                paths.push(PathBuf::from(home).join(".codex/config.toml"));
            }
        }

        let mut unique_paths = Vec::new();
        for path in paths {
            if !unique_paths.iter().any(|seen| seen == &path) {
                unique_paths.push(path);
            }
        }
        unique_paths
    }

    async fn codex_native_model_for_remote_launch(
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<Option<String>> {
        for path in Self::codex_native_config_paths_for_remote_model(config) {
            let content = match tokio::fs::read_to_string(&path).await {
                Ok(content) => content,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("Failed to read Codex config '{}'", path.display())
                    });
                }
            };

            let value: toml::Value = toml::from_str(&content)
                .with_context(|| format!("Failed to parse Codex config '{}'", path.display()))?;
            let Some(model) = value.get("model") else {
                continue;
            };
            let Some(model) = model.as_str() else {
                anyhow::bail!(
                    "Codex config '{}' has a non-string top-level model value",
                    path.display()
                );
            };
            let model = model.trim();
            if model.is_empty() {
                continue;
            }

            return Ok(Some(
                ah_agents::codex::normalize_model_id_for_launch(model).to_string(),
            ));
        }

        Ok(None)
    }

    async fn remote_model_for_config(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<Option<String>> {
        if let Some(model) = config.model.as_deref() {
            let model = match agent {
                AgentSoftware::Codex => ah_agents::codex::normalize_model_id_for_launch(model),
                _ => model.trim(),
            };
            return Ok((!model.is_empty()).then(|| model.to_string()));
        }

        match agent {
            AgentSoftware::Codex => Self::codex_native_model_for_remote_launch(config).await,
            _ => Ok(None),
        }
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
        // REST client of that server.
        crate::rest_cli::direct_api_base_url_for(&crate::rest_cli::RestTargetArgs::default())
            .or_else(|| self.server.clone().filter(|server| !server.trim().is_empty()))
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
        let resolved = crate::session_priority::resolve_session_priority_with_source_from_config(
            self.priority,
            &crate::config::load_config(
                self.cwd.as_ref().and_then(|cwd| cwd.to_str()),
                None,
                None,
            )?,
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
            priority: resolved.level,
            description: self.description.clone(),
            // `ah agent start` takes no `--name`. A launcher's name travels on
            // the `LaunchSession` it registers itself
            // (`crate::agent_launchers::AgentLaunch`), never through these
            // arguments.
            name: None,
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
    pub(crate) fn role_preamble_for_first_follow_up(&self) -> anyhow::Result<Option<String>> {
        if self.prompt.is_some() || self.resume_session_file.is_some() {
            return Ok(None);
        }
        match self.resolve_prompt_snapshot()? {
            Some(snapshot) => snapshot.first_turn_preamble_for(self.agent),
            None => Ok(None),
        }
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
            _ => self.model.clone(),
        };
        model.unwrap_or_else(|| "default".to_string())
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
            AgentSoftware::CloudCodex
                | AgentSoftware::CloudCopilot
                | AgentSoftware::CloudCursor
                | AgentSoftware::CloudJules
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
        // implicit local sandbox (Self-Hosted-Fleet M14), so `self.sandbox`
        // alone no longer catches them there.
        if self.sandbox
            || self.read_only_workspace
            || !self.blacklist.is_empty()
            || !self.mount_ro.is_empty()
            || self.sandbox_mode != crate::sandbox::SandboxModeArg::Dynamic
            || !matches!(self.sandbox_type.as_str(), "" | "local")
            || self.allow_network.is_some()
            || self.allow_containers.is_some()
            || self.allow_vms.is_some()
            || self.allow_kvm.is_some()
            || self.seccomp.is_some()
            || self.seccomp_debug.is_some()
            || !self.mount_rw.is_empty()
            || !self.overlay.is_empty()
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
        let priority = crate::session_priority::resolve_session_priority_from_config(
            self.priority,
            &crate::config::load_config(
                self.cwd.as_ref().and_then(|cwd| cwd.to_str()),
                None,
                None,
            )?,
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
            extras: None,
            manager: None,
            // Agentic-UX M9: `--executor <id>` rides the placement label the
            // hosted task path already reads
            // (`handlers::tasks::requested_hosted_executor_id`), so a session
            // really is created on the named machine by the mechanism that was
            // already there. Inventing a second field would have given the
            // server two places to look and the two a chance to disagree.
            labels: {
                let mut labels = std::collections::HashMap::new();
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
            allowed_tools: None,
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
    async fn dispatch_direct_remote(&self, base_url: &str) -> anyhow::Result<CreateTaskResponse> {
        let mut request = self.build_direct_remote_task_request()?;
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
    /// layers. The session's own resolutions (Extras, role Extras, credential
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
        if let Some(allow_network) = self.allow_network {
            push_flag(
                SecurityCriticalKey::SandboxAllowNetwork,
                SecurityValue::Bool(allow_network),
            );
        }
        if let Some(allow_containers) = self.allow_containers {
            push_flag(
                SecurityCriticalKey::SandboxContainers,
                SecurityValue::Bool(allow_containers),
            );
        }
        if let Some(allow_vms) = self.allow_vms {
            push_flag(
                SecurityCriticalKey::SandboxVm,
                SecurityValue::Bool(allow_vms),
            );
        }
        if let Some(allow_kvm) = self.allow_kvm {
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
    pub async fn run(mut self) -> anyhow::Result<()> {
        if self.print_launch_secret_needs {
            let needs = self.launch_secret_needs()?;
            // The command's answer, on stdout (a server reads it); written through
            // `Write` so that a closed stdout is an error, not a panic
            // (specs/Logging-Guidelines.md).
            use std::io::Write as _;
            writeln!(
                std::io::stdout().lock(),
                "{}",
                serde_json::to_string(&needs)?
            )
            .context("writing the launch's secret needs to stdout")?;
            return Ok(());
        }
        // `--account` as `ah accounts list` prints it (`<agent>:<name>`) or
        // bare: reduced to the bare name every reader below takes, or refused
        // with the reason, before any side effect (a remote proxy would
        // otherwise refuse the label after a round trip). The label's agent
        // is kept beside it: it narrows the local lookup to that agent's
        // account (`select_launch_account`), and a remote proxy launch, whose
        // host resolves the name for the launched agent, refuses a label of
        // an account that cannot serve it. It never rewrites `--agent`: the
        // launch's agent follows the resolved account exactly as it does for
        // a bare name (`effective_agent_for_account` below). The ACP client's
        // bridged agent, when known, must be served by the label's account.
        manager_feed_launch_check(
            self.agent,
            self.acp_agent_cmd.as_deref(),
            self.manager_feed.as_ref(),
            self.direct_remote_base_url().is_some(),
            self.skips_host_workspace_prep_for_remote_sandbox(),
        )?;
        manager_feed_fork_check(self.manager_feed.as_ref(), &self.passthrough_args)?;
        acp_stdio_launch_check(
            self.acp_stdio,
            self.manager_feed.as_ref().is_some_and(|spec| {
                spec.role == ah_domain_types::manager_feed::ManagerFeedRole::Host
            }),
            self.agent,
            self.acp_agent_cmd.as_deref(),
            self.prompt.is_some(),
            self.direct_remote_base_url().is_some(),
            self.skips_host_workspace_prep_for_remote_sandbox(),
        )?;
        prefix_normalization_launch_check(
            self.agent,
            self.acp_agent_cmd.as_deref(),
            self.prefix_normalization.as_ref(),
            self.direct_remote_base_url().is_some(),
            self.skips_host_workspace_prep_for_remote_sandbox(),
        )?;
        self.bind_explicit_account()?;
        // FC10: what a re-made launch needs if the agent meets a usage limit at
        // start (`crate::agent::limit_rollover`): the moves made so far, and
        // the environment before the scrub below and anything the launch sets
        // on itself.
        self.launch_affinity.limit_rollover_attempt =
            crate::agent::limit_rollover::take_rollover_attempt();
        self.launch_affinity.launch_env = crate::agent::limit_rollover::launch_environment();
        // Capture once: the workload environment deliberately loses AH_HOME and
        // AH_DAEMON_DB_PATH before sandbox construction and lifecycle callbacks.
        let report_store = crate::session_report::launch_reports_dir();
        // RAR4: the daemon session registry this launch reads its account
        // affinity and the live per-account load from.
        let daemon_db_path =
            crate::agent::session_affinity::LaunchAccountAffinity::daemon_db_path();
        let mut launch_preparation = crate::session_settle::LaunchPreparation::new(
            report_store.clone(),
            self.session_id.clone(),
        );
        // TPWI M17: the third-party-grant policy floor is resolved BEFORE any
        // side effect — including the remote dispatch immediately below, which
        // sends the task to a server. See `enforce_third_party_policy_floor`.
        self.enforce_third_party_policy_floor()?;

        // Remote Mode M1 (`specs/Remote-Mode.md` §4): a Direct API base URL makes
        // `ah agent start` a thin REST client. Dispatch the task to that remote
        // server and return BEFORE any local side effect — no cgroup delegation,
        // no credential/workspace preparation, no local/VM executor, and no
        // auto-daemonization. This must be the first thing `run()` does so the
        // bypass is structural: nothing below can spawn or consult a daemon.
        // The `--attach` / `--split` rules are checked first, so a refused
        // combination never creates a session on the server.
        let direct_remote = self.direct_remote_base_url();
        Self::validate_attach_flags(self.attach, self.attach_split, direct_remote.is_some())?;
        if let Some(base_url) = direct_remote {
            launch_preparation.handoff();
            let response = self.dispatch_direct_remote(&base_url).await?;
            self.print_direct_remote_response(&base_url, &response)?;
            if self.attach {
                return self.attach_to_created_session(&base_url, &response);
            }
            return Ok(());
        }

        // Enabled-Practices EP1: an Extension enablement that fails the final
        // resolution step (two providers of an exclusive slot, a missing
        // contract option, `depends_on`, `conflicts`) is a configuration error
        // reported before any session side effect. See
        // `enforce_extension_enablement_gate`.
        self.enforce_extension_enablement_gate()?;
        // Department SaaS Connectors M7f (decision E): a remote executor
        // cannot apply connector shield patterns, so such a launch is refused
        // here, before the executor is booted or anything is delivered; so is
        // a third-party session's credentialed connector (decision F3). See
        // `refuse_remote_executor_shield_patterns`.
        self.refuse_remote_executor_shield_patterns()?;

        // Validate before acquiring an external execution boundary, but enter
        // the delegated scope before credentials, workspace preparation, or
        // recorder-environment scrubbing can create state that a re-exec would
        // lose or duplicate. The inner invocation consumes the private scope
        // marker here and carries this root through to sandbox construction.
        self.validate_args()?;

        // `--branch <id>`: run **in** a branch `ah branch create` already made,
        // rather than provisioning a workspace of this launch's own. Resolved
        // here — after validation, before the cgroup scope, credentials or
        // workspace preparation — because everything below reads the branch
        // context out of the environment, and `--cwd` has to be the branch
        // before the workspace preparation decides whether it is already
        // isolated.
        //
        // The working directory is where the branch is *visible*: for a
        // `cow-overlay` clone that is the repository's own path, which this
        // launch reaches by re-running itself inside the branch's
        // path-preserving view (`settle_launch_workspace`, below).
        // A re-run inside a branch view dies with the launcher that started
        // it, including across the agent's `exec` (see
        // `ah_agents::launcher_lifecycle`).
        ah_agents::launcher_lifecycle::adopt_from_env();

        // A relative `--cwd` names a directory relative to where this launch
        // started. Resolve it once, here: everything below compares it with
        // absolute branch paths, and a launch re-run inside a branch view
        // starts somewhere else (see `rerun_arguments`).
        if let Some(cwd) = self.cwd.take() {
            self.cwd = Some(
                std::path::absolute(&cwd)
                    .with_context(|| format!("cannot resolve --cwd {}", cwd.display()))?,
            );
        }

        let attached_branch = match self.branch.clone() {
            Some(branch) => {
                let attached = crate::rest_branch_cmd::attach_to_branch(&branch).await?;
                self.cwd = Some(attached.working_directory.clone());
                Some(attached)
            }
            None => None,
        };

        #[cfg(target_os = "linux")]
        let delegated_cgroup_root = if self.sandbox && self.sandbox_type == "local" {
            Some(self.acquire_delegated_cgroup_root().await?)
        } else {
            None
        };
        // SDS7 review: the directory of the daemon this launch belongs to,
        // resolved as the daemon resolves its database. It must be resolved
        // now: `scrub_internal_env_vars` removes `AH_HOME` and
        // `AH_DAEMON_DB_PATH` from this process before the sandbox is built,
        // after which the sandbox could no longer tell which daemon's state
        // to hide and whose step-up factor file to protect.
        #[cfg(target_os = "linux")]
        let agent_harbor_daemon_dir = ah_server::recorder::default_daemon_db_path()
            .parent()
            .filter(|dir| dir.is_absolute())
            .map(Path::to_path_buf);

        // Where this launch runs. Settled here — after the delegated scope, so
        // a scope relaunch cannot prepare a second workspace, and before
        // credentials, Extras or a desktop session, so a re-run inside a
        // branch view does not duplicate any of them. This either returns the
        // workspace this process prepared and owns, or (for a clone, which is
        // presented at the repository path) re-runs the launch inside the view
        // and exits with its status.
        #[cfg(target_os = "linux")]
        let delegated_scope = delegated_cgroup_root.as_deref();
        #[cfg(not(target_os = "linux"))]
        let delegated_scope: Option<&Path> = None;
        let (prepared_workspace, handed_over_workspace) =
            self.settle_launch_workspace(attached_branch, delegated_scope).await?;
        // A Git worktree this launch prepared is removed when the session
        // ends (specs/FS-Snapshots/Git-Based-Snapshots.md § "Cleanup"). Every
        // path below that runs the agent removes it itself; this guard
        // removes it when `run` returns before that, on an error between the
        // preparation and the agent's exit, and registers it for the stop
        // path, which ends the process without returning here
        // (`super::launch_wait::LAUNCH_WORKTREE`). Nothing else would: unlike
        // a ZFS clone, a Git worktree has no owner-liveness reaper.
        let _git_worktree_guard = GitWorktreeRemovedOnReturn::new(prepared_workspace.as_ref());
        hold_before_spawn_for_tests().await;

        // Invariant: an isolated working-copy request must never silently run in
        // place in the operator's source tree. If no isolated (or handed-over)
        // workspace was prepared and this launch is not one of the legitimate
        // run-here cases, refuse rather than execute the agent against the
        // canonical checkout. See `isolated_launch_lacks_its_workspace`.
        {
            let effective_cwd = match &self.cwd {
                Some(cwd) => cwd.clone(),
                None => std::env::current_dir().context("Failed to get current directory")?,
            };
            let cwd_in_entered_branch =
                crate::branch_context::inherited_branch_view().is_some_and(|view| {
                    path_is_inside_entered_branch(&effective_cwd, view.visible_path())
                });
            if isolated_launch_lacks_its_workspace(
                prepared_workspace.is_some(),
                handed_over_workspace.is_some(),
                self.working_copy,
                self.skips_host_workspace_prep_for_remote_sandbox(),
                is_already_isolated_workspace(&effective_cwd),
                cwd_in_entered_branch,
            ) {
                anyhow::bail!(
                    "refusing to run an isolated working copy (--working-copy {}) in place at \
                     {}: no isolated workspace was prepared and this path is not an Agent Harbor \
                     isolated view, so the agent would run in the source tree. Fix the snapshot \
                     provider so a branch can be created (see `ah branch create`), or pass \
                     --working-copy in-place to run here deliberately.",
                    self.working_copy.as_str(),
                    effective_cwd.display(),
                );
            }
        }

        // Remote LLM proxy (milestone M5), decided before any account is
        // resolved, a continuation's re-binding below included: in remote
        // mode the account is one of the proxy host's (decision Q2), named by
        // `--account` or selected there (decisions Q33-Q34,
        // `specs/Remote-LLM-Proxy-Account-Selection.md`). The device's own
        // registry is not consulted, and nothing of it is projected into the
        // session home (decision Q12). Every remote-mode step lives in
        // `super::remote_llm_proxy`.
        //
        // Decision Q31: an agent listed in `llm-proxy.direct-agents`, and with
        // `llm-proxy.unserved-agents = "direct"` an agent the proxy serves no
        // account of, launch directly instead; both print a line saying so.
        //
        // Decision Q96: the ACP client is served as the agent its
        // `--acp-agent-cmd` bridges to; that agent's capture session and
        // account are the launch's.
        let remote_launch = super::remote_llm_proxy::resolve_for_launch(
            self.cwd.as_deref(),
            self.llm_api_proxy_url.as_deref(),
            self.agent,
            self.acp_agent_cmd.as_deref(),
            self.guest_network().as_ref(),
            true,
        )?;

        // SDS7: the launch's data-source grant (the daemon's
        // `AH_DATA_SOURCE_GRANT` and `--data-source`) and what it makes of the
        // configured directory sources: the ungranted ones are hidden, the
        // granted ones exposed, and the launch refused where the sandbox
        // cannot do either (`specs/Sensitive-Data-Sources.md` § "Directory
        // sources"). Resolved before the environment scrub removes the grant.
        {
            use crate::agent::data_source_grant as grant;
            let granted = grant::launch_grant(
                &self.data_sources,
                std::env::var(grant::DATA_SOURCE_GRANT_ENV).ok().as_deref(),
            )?;
            self.directory_exposure = grant::directory_exposure(
                &crate::data_access_cmd::configured_data_access_policy(),
                &granted,
                &self.data_sources_write,
            )?;
            grant::require_path_hiding_sandbox(
                &self.directory_exposure,
                self.sandbox,
                &self.sandbox_type,
            )?;
        }

        // The launch's account (remote or local), selected and recorded on the
        // session before anything of the agent is prepared. The same selection
        // serves every mode that starts an agent process
        // (`specs/ACP.md` § "Credentials"; `super::launch_credentials`).
        let LaunchAccountSelection {
            launch_affinity,
            session_record,
            repo_llm_policy,
            resolved_credentials,
        } = self.select_launch_account(remote_launch, daemon_db_path).await?;

        // Determine effective agent: account's agent type takes precedence if specified.
        // The ACP client stays the ACP client: its account is its bridged
        // agent's (`Self::credential_agent`), and the bridged agent is what
        // it runs.
        let agent_software = if self.agent == AgentSoftware::Acp {
            AgentSoftware::Acp
        } else {
            effective_agent_for_account(self.agent, &resolved_credentials)
        };

        tracing::info!(
            agent = ?agent_software,
            task_manager_socket = ?self.task_manager_socket,
            resolved_credentials = ?matches!(resolved_credentials, ResolvedCredentials::Account(_)),
            "AgentStartArgs::run() called"
        );

        // Desktop session lifecycle — must be created before agent starts
        // and kept alive until agent exits. When this goes out of scope,
        // Drop shuts down sway and cleans up.
        #[cfg(target_os = "linux")]
        let mut _desktop_lifecycle = if self.with_desktop.is_some() {
            let session_name = self.with_desktop.as_deref().filter(|s| *s != "auto");
            let lifecycle =
                crate::use_cmd::desktop::lifecycle::DesktopSessionLifecycle::new_agent_owned(
                    session_name,
                )?;
            tracing::info!(
                session_id = %lifecycle.session_id(),
                "Desktop session ready for agent"
            );
            Some(lifecycle)
        } else {
            None
        };
        // The variables the agent must not inherit from this process
        // (GuiAssert's `Session.envUnset`, specs/Computer-Use/GuiAssert-Substrate.md
        // § "Sessions"; empty on the native substrate and without a desktop).
        // Removed from the prepared agent command on both Linux launch paths
        // that keep the lifecycle alive: the namespace sandbox and spawn+wait.
        #[cfg(target_os = "linux")]
        let desktop_env_unset: Vec<String> = _desktop_lifecycle
            .as_ref()
            .map(crate::use_cmd::desktop::lifecycle::DesktopSessionLifecycle::env_unset)
            .unwrap_or_default();

        #[cfg(not(target_os = "linux"))]
        if self.with_desktop.is_some() {
            anyhow::bail!(
                "--with-desktop is only supported on Linux. \
                 Desktop automation requires a Wayland compositor (sway)."
            );
        }

        // Detect whether the task-manager-socket was inherited via env var
        // (set by the outer `ah agent record` process).  When it was, we
        // skip the direct-connection path because the recorder already has
        // a connection and the ACP-client forwarder will create another.
        let socket_from_recorder_env = self.task_manager_socket.is_some()
            && std::env::var_os("AH_TASK_MANAGER_SOCKET").is_some();

        // Get the agent executor from the abstraction layer
        let Some(agent) = local_agent_executor(agent_software) else {
            anyhow::bail!(
                "Cloud agent {} should be launched via ACP protocol with TypeScript adapters. \
                 Use 'ah task --agent {}' instead of 'ah agent start'.",
                agent_software.display_name(),
                agent_software.cli_arg()
            );
        };
        // What this launch runs, for the runner that started it, so its daemon
        // can tell when a newer executable is installed
        // (`specs/Live-Upgrades.md` § Detecting a pending upgrade). Only when
        // the runner named a file for it and this is its own child, and only
        // for an agent on this host: a devcontainer or VM runs its own
        // executable, which this host's resolution does not see. The version
        // is the session's own.
        if matches!(
            self.execution_target(),
            ExecutionTarget::Host | ExecutionTarget::LocalSandbox
        ) {
            ah_agents::agent_record::record_this_launch(agent_software, None);
        } else {
            // Nothing to record, but the claim is this launch's: no launch
            // under it may take the session's file.
            ah_agents::agent_record::decline_this_launch();
        }

        // Check if this ACP launch explicitly requested direct local socket
        // forwarding. Recorded sessions usually inherit AH_TASK_MANAGER_SOCKET
        // from the outer recorder; those should keep the daemon-mediated event
        // path unless a harness opts into direct forwarding.
        //
        // Remote LLM proxy (decision Q96): that path runs the bridged agent in
        // this process, outside the device relay, so a remote-mode launch takes
        // the standard path instead, whose `ah tui acp-client` runs under the
        // relay and carries the same direct route itself
        // (`ah_agents::acp::AcpAgent::prepare_launch`).
        // Never for `--acp-stdio`: in-process forwarding drives the agent
        // itself, and the caller must be handed its stdio.
        let is_acp_with_socket = should_use_acp_socket_forwarding(
            agent_software,
            self.task_manager_socket.is_some(),
            self.sandbox,
        ) && self.remote_llm_proxy.is_none()
            && !self.acp_stdio;

        let phase_clock = std::time::Instant::now();
        tracing::info!(
            target: "ah::agent::phases",
            phase = "start",
            elapsed_ms = 0u64,
            "Agent run starting"
        );

        // The workspace was settled at the top of `run`
        // (`settle_launch_workspace`); this phase marker keeps its place in the
        // timeline.
        tracing::info!(
            target: "ah::agent::phases",
            phase = "workspace_ready",
            elapsed_ms = phase_clock.elapsed().as_millis() as u64,
            provider = ?prepared_workspace.as_ref().map(|w| format!("{:?}", w.provider)),
            "Agent workspace prepared"
        );

        // When using agentharborfs-interpose workspace, inject the interpose shim so
        // the agent's file I/O goes through the AgentHarborFS overlay.
        if let Some(ref workspace) = prepared_workspace {
            if workspace.provider == ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs
                && matches!(
                    self.fs_snapshots,
                    crate::tui::FsSnapshotsType::AgentHarborFsInterpose
                        | crate::tui::FsSnapshotsType::AgentHarborFs
                )
            {
                if let Some(shim_path) = crate::sandbox::find_agentharborfs_interpose_shim() {
                    let preload_var = if cfg!(target_os = "macos") {
                        "DYLD_INSERT_LIBRARIES"
                    } else {
                        "LD_PRELOAD"
                    };

                    // SBI-M4b sibling — AgentHarborFS static-binary LEAK guard. The
                    // agentharborfs-interpose shim rides LD_PRELOAD, which is a NO-OP on
                    // an LD_PRELOAD-immune (static / static-pie / Go, no PT_INTERP)
                    // agent such as grok — so injecting it here would silently let
                    // the agent's file writes LEAK to the host FS while the harness
                    // believes the overlay is active. Mirror the SBI-M4b gate: when
                    // the resolved agent binary is immune, DO NOT inject the no-op
                    // preload and either (hybrid) hand the AgentHarborFS socket to the
                    // in-tracee H5 file interpose, or fail loud (never leak).
                    // Dynamic agents fall straight through — byte-identical.
                    // @spec specs/Static-Binary-Command-Interception.md (SBI-M4b sibling)
                    #[cfg(unix)]
                    let static_immune =
                        ah_core::agent_binary::AgentBinary::from_agent_type(&agent_software)
                            .map(|b| {
                                ah_static_inject::is_ld_preload_immune_resolving_wrappers(&b.path)
                            })
                            .unwrap_or(false);
                    #[cfg(not(unix))]
                    let static_immune = false;

                    if static_immune {
                        // The interpose socket the shim would have used; hand it to
                        // the in-tracee H5 file policy under hybrid, else fail loud.
                        let interpose_socket = std::env::var("AGENTHARBORFS_INTERPOSE_SOCKET")
                            .ok()
                            .filter(|v| !v.is_empty());
                        let method = std::env::var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD")
                            .ok()
                            .or_else(|| std::env::var("AH_STATIC_INTERCEPT").ok());
                        if method.as_deref() == Some("hybrid") {
                            if let Some(sock) = interpose_socket {
                                let prefix =
                                    std::env::var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT")
                                        .ok()
                                        .filter(|v| !v.is_empty())
                                        .unwrap_or_else(|| "/".to_string());
                                std::env::set_var("AH_H5_FS_INTERPOSE_SOCKET", &sock);
                                std::env::set_var("AH_H5_FS_INTERPOSE_PREFIX", &prefix);
                                tracing::info!(
                                    target: "ah::agent::agentharborfs",
                                    socket = %sock,
                                    prefix = %prefix,
                                    "AgentHarborFS interpose: static agent — routing file mutations \
                                     to the in-tracee H5 policy (hybrid) instead of the no-op \
                                     LD_PRELOAD shim"
                                );
                            } else {
                                tracing::warn!(
                                    target: "ah::agent::agentharborfs",
                                    "AgentHarborFS interpose requested for a static agent under hybrid, \
                                     but AGENTHARBORFS_INTERPOSE_SOCKET is unset — no endpoint to \
                                     forward to; skipping the no-op preload"
                                );
                            }
                        } else {
                            anyhow::bail!(
                                "AgentHarborFS file-interposition (--fs-snapshots agentharborfs-interpose) was \
                                 requested for a static / LD_PRELOAD-immune agent ({agent_software:?}), \
                                 but the agentharborfs-interpose shim rides LD_PRELOAD and cannot load into \
                                 it — the agent's file writes would LEAK to the host FS. Re-run with \
                                 `--static-syscall-interception-method hybrid` so the in-tracee H5 \
                                 file policy forwards the agent's file mutations to the AgentHarborFS \
                                 overlay endpoint."
                            );
                        }
                    } else {
                        std::env::set_var(preload_var, prepend_path_var(preload_var, &shim_path));
                        tracing::info!(
                            target: "ah::agent::agentharborfs",
                            shim = %shim_path.display(),
                            "Injecting AgentHarborFS interpose shim via {preload_var}"
                        );
                    }
                } else {
                    tracing::warn!(
                        "AgentHarborFS interpose shim not found; file I/O interposition disabled. \
                         Build with: cargo build -p agentharborfs-interpose-shim"
                    );
                }
            }
        }

        // Agent child processes and their scripts must be able to invoke
        // `ah` subcommands. When PATH already reaches this build through a
        // link (the Home Manager profile), the agent keeps that route and
        // loses the store directories that pin this build (the Nix wrapper
        // prepends its own): after the host upgrades, the link reaches the
        // host's current `ah` (issue
        // 2026-11-02-an-agent-session-keeps-calling-the-ah-it-was-launched-with-after-the-host-upgrades).
        // Otherwise the directory of the running `ah` is prepended, as before.
        if let Ok(exe) = std::env::current_exe() {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let identity = crate::daemon::identity_executable().ok();
            match path_reaching_ah_through_a_link(&path, &exe, identity.as_deref()) {
                Some(unpinned) => std::env::set_var("PATH", unpinned),
                None => {
                    if let Some(exe_dir) = exe.parent() {
                        std::env::set_var("PATH", prepend_path_var("PATH", exe_dir));
                    }
                }
            }
        }

        // Build the selected-account projection before proxy preparation so a
        // selected Claude account can refresh before the proxy captures provider
        // credentials. This is required for local and remote proxy launches.
        //
        // Remote LLM proxy (milestone M5): decided before account resolution
        // above, so `resolved_credentials` is the environment fallback and no
        // device-side provider credential is projected into the session home
        // (the proxy injects the credential, decision Q12).
        let (mut config, projected_account) = self
            .build_agent_config_projecting(agent_software, &resolved_credentials)
            .await?;
        // The ACP client's bridged adapter reads no projected credential
        // file: it gets the selected account as an ACP server's adapter does
        // (`specs/ACP.md` § "Credentials").
        if agent_software == AgentSoftware::Acp && projected_account.is_some() {
            config = self.hand_selected_account_to_bridged_adapter(config).await?;
        }
        // Account Limits Dashboard AL2b: what the capture wrapper's limit
        // recorder is handed. Resolved here, once the projection shows which
        // stored account the agent's traffic carries, and before the
        // environment scrub below hides the daemon database's coordinates.
        self.launch_affinity.account_limits_recording = self
            .account_limits_recording_for_launch(agent_software, projected_account.as_deref())
            .await;
        if self.remote_llm_proxy.is_some() {
            config = super::remote_llm_proxy::launch_config(config);
        }

        // The session's notification readers are bound to it here, while
        // `AH_HOME` and `AH_DAEMON_DB_PATH` still name its database: the scrub
        // below removes them from the agent, so a reader that looked for them
        // would find nothing on most launch paths.
        let session_binding = self.bind_launch_session(
            &config,
            super::monitor::session_database_path(),
            &super::monitor::authenticated_org(),
        );

        // Agent notification channel M4 (`native-hook`): for an agent with a
        // hook contract, ask its adapter to install the notification hook.
        // The adapter installs it only for an agent version the contract was
        // verified against, so the version is detected here and handed over.
        //
        // The hook's drain advances a cursor in the daemon database, a write a
        // sandbox may deny the agent (the static Linux posture always does).
        // So a launch that builds a local sandbox — Linux's, or macOS's
        // Seatbelt profile, which hides the daemon database (§5.2) — and
        // spawns and waits on the agent, which keeps this process alive for
        // the whole session, serves a drain endpoint scoped to exactly this
        // session from outside the sandbox and binds the hook to it
        // (`crate::notification_drain`). It is bound here, before the hook is
        // installed, because its path is part of the install-time binding; the
        // sandbox arm below carries its directory in (Linux) or admits a
        // connect to exactly its socket (macOS), and it is dropped — the
        // socket and its directory removed — when the agent ends. Every other
        // arm `exec`s or does not sandbox, so its hook keeps the database
        // route the agent's own privileges allow.
        //
        // An enclosing launcher may already host one: `ah sandbox` binds a
        // drain endpoint outside the sandbox it builds (the static posture's
        // only launcher), and this process — inside that sandbox — could not
        // serve the drain itself, because its own write is denied too. So an
        // endpoint handed down for exactly this session is reused, and wins
        // over binding one here (`crate::notification_drain`, "Hosted by the
        // launcher that builds the sandbox"). Read before the scrub below
        // removes the hand-off names from the agent.
        let inherited_drain_socket = session_binding.as_ref().and_then(|binding| {
            crate::notification_drain::inherited_endpoint(binding.session_id(), |name| {
                std::env::var(name).ok()
            })
        });
        // The same for the Active Proxy note's `proxy-inject` endpoint (M5):
        // an enclosing `ah sandbox` hosts one beside the hook's, for the
        // transparent-capture proxy that runs in the sandbox with the agent.
        let inherited_proxy_drain_socket = session_binding.as_ref().and_then(|binding| {
            crate::notification_drain::inherited_endpoint_for(
                crate::notification_drain::DrainReader::ProxyInject,
                binding.session_id(),
                |name| std::env::var(name).ok(),
            )
        });
        // And the session's own monitor's endpoint (M5), which an enclosing
        // `ah sandbox` hosts beside them for a monitor in its sandbox.
        let inherited_monitor_socket = session_binding.as_ref().and_then(|binding| {
            crate::notification_drain::inherited_endpoint_for(
                crate::notification_drain::DrainReader::Monitor,
                binding.session_id(),
                |name| std::env::var(name).ok(),
            )
        });
        let session_binding = match inherited_drain_socket.as_deref() {
            Some(socket) => reuse_inherited_drain_endpoint(session_binding, socket),
            None => session_binding,
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let (session_binding, notification_drain_endpoint) = if inherited_drain_socket.is_none()
            && self.sandbox
            && self.sandbox_type == "local"
            && matches!(agent_software, AgentSoftware::Codex | AgentSoftware::Gemini)
        {
            bind_notification_drain_endpoint(session_binding)
        } else {
            (session_binding, None)
        };
        if let Some(hook) = notification_hook_launch(
            agent_software,
            agent.as_ref(),
            std::env::current_exe().ok(),
            session_binding.clone(),
        )
        .await
        {
            config = config.notification_hook(hook);
        }

        // Agent notification channel M9 (`native-stream`): for an agent whose
        // background stream-watching tool is verified, the LLM API proxy the
        // session passes starts `ah agent monitor` under that tool on the
        // first request. Resolved here, while the binding is at hand; handed
        // to the proxy below (managed proxy) or by the capture wrapper.
        //
        // The agent is launched for it too: the adapter starts the conversation
        // under the id the spec pinned and allows exactly the bootstrapped
        // command (`AgentLaunchConfig::monitor_bootstrap`). A remote-mode
        // launch (decided above) has no local MITM to start it.
        let proxied = self.remote_llm_proxy.is_none()
            && (self.llm_api_proxy_url.is_some()
                || self.request_capture_should_wrap_agent(agent_software));
        // A one-shot launch (`claude -p`, `codex exec`, `--non-interactive`,
        // ...) takes one turn and exits, and its output is its caller's
        // result. Nothing may give it another turn or add Agent Harbor text to
        // its answer (`specs/CLI/direct-launchers.md` § "One-shot launches
        // end after the answer"): the monitor bootstrap leaves a watch running
        // whose expiry and events Claude Code's print mode answers with more
        // turns (the second fleet matrix measured 77 s of them after "hi"), the
        // proxy note appends to the answer, and TUI injection types a new
        // turn. Only the notification hook, which adds context to a tool call
        // of the running turn, stays.
        let one_shot = self.launch_is_one_shot(agent_software);
        let turn_delivery = proxied && !one_shot;
        if one_shot && proxied {
            tracing::info!(
                component = "ah-cli",
                operation = "one_shot_delivery",
                agent = agent.name(),
                "a one-shot launch gets no monitor bootstrap, proxy note or TUI injection"
            );
        }
        self.monitor_bootstrap = match monitor_bootstrap_for_launch(
            agent_software,
            agent.as_ref(),
            std::env::current_exe().ok(),
            session_binding.as_ref(),
            turn_delivery,
            config.notification_hook.as_ref().map(|hook| hook.agent_version.clone()),
            launch_own_conversation(agent_software, &config.passthrough_args),
        )
        .await
        {
            Some((spec, launch)) => {
                config = config.monitor_bootstrap(launch);
                Some(spec)
            }
            None => None,
        };
        // Agent notification channel M5 (`proxy-inject`): for an agent with
        // neither of the native tiers, the proxy appends the session's queued
        // events to its responses as an Agent Harbor note.
        self.proxy_note = proxy_note_for_launch(
            agent_software,
            agent.as_ref(),
            session_binding.as_ref(),
            turn_delivery,
            config
                .notification_hook
                .as_ref()
                .map(|hook| hook.agent_version.clone())
                .or_else(|| {
                    self.monitor_bootstrap.as_ref().map(|spec| Some(spec.agent_version.clone()))
                }),
        )
        .await;
        // Agent notification channel M6 (`inject-next-turn` /
        // `inject-mid-turn`): for a session whose traffic passes no proxy and
        // that no native tier reaches, the recorder that owns the agent's PTY
        // types queued events into the agent's input at its prompt boundary
        // (Codex: into the running turn, through its steer path). Decided
        // here from the same `proxied` the note's decision used, so the two
        // are never both armed; handed to the recorder below, before the
        // agent starts.
        let mut tui_inject = tui_inject_for_launch(
            agent_software,
            agent.as_ref(),
            session_binding.as_ref(),
            proxied || std::env::var("AH_REQUEST_CAPTURE_ACTIVE").ok().as_deref() == Some("1"),
            !one_shot,
            config.uses_isolated_home(),
            config.notification_hook.as_ref().map(|hook| hook.agent_version.clone()),
        )
        .await;
        let tui_inject_armed =
            tui_inject.as_ref().is_some_and(|decision| decision.boundary.is_some());
        // The hooks that tell the recorder where the agent's turns end, in the
        // agent's own format (Claude Code's come with its snapshot hooks).
        if let (true, Some(decision), Ok(ah)) =
            (tui_inject_armed, tui_inject.as_ref(), ah_full_path())
        {
            if let Some(ah_agents::notification_capability::TuiTurnSignal::Install(format)) =
                ah_agents::notification_capability::tui_injection_row(&decision.agent)
                    .map(|row| row.hooks)
            {
                config = config.turn_hooks(
                    ah_agents::notification_capability::TurnHookLaunch::new(ah, format),
                );
            }
        }
        // A transparent-capture proxy inside the local sandbox cannot write
        // the daemon database, so its note claims events through a drain
        // endpoint outside: the one an enclosing `ah sandbox` handed down,
        // else one bound here.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let mut proxy_note_drain_endpoint = None;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let proxy_runs_in_local_sandbox = self.sandbox
            && self.sandbox_type == "local"
            && self.request_capture_should_wrap_agent(agent_software);
        if let Some(spec) = self.proxy_note.as_mut() {
            if let Some(socket) = inherited_proxy_drain_socket.as_ref() {
                tracing::info!(
                    component = "ah-cli",
                    operation = "proxy_note",
                    session_id = %spec.session_id,
                    socket = %socket.display(),
                    "the proxy note claims through the drain endpoint its enclosing launcher hosts"
                );
                spec.endpoint = Some(socket.clone());
            } else {
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if proxy_runs_in_local_sandbox {
                    proxy_note_drain_endpoint = bind_proxy_note_drain_endpoint(spec);
                }
            }
        }

        // The session's own `ah agent monitor` runs inside the agent's
        // sandbox, which may deny it the database write, and the note and the
        // monitor bootstrap rely on the rows it writes (presence, and before
        // every write how far it is about to deliver) to never deliver one
        // event twice or start a second monitor. So it records them through a
        // monitor drain endpoint bound outside the sandbox: the one an
        // enclosing `ah sandbox` hands down, else, for this arm's own local
        // sandbox (Linux, or macOS's Seatbelt profile), one bound here. It reaches the monitor through the
        // agent's environment. A session whose monitor would have neither
        // that route nor the database write gets no note: delivering it would
        // duplicate every event the monitor streams.
        //
        // Every sandbox also hides the daemon database from the agent
        // (`specs/Sensitive-Data-Sources.md` § "The sandbox removes every other
        // path"; on macOS `specs/Sandboxing/Local-Sandboxing-on-macOS.md`
        // §5.2), so the session's own monitor inside this arm's local sandbox
        // reads its queue through the same endpoint too: the arm binds one for
        // every session it sandboxes, not only for one with a note.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let mut monitor_drain_endpoint = None;
        let own_monitor_is_sandboxed = cfg!(any(target_os = "linux", target_os = "macos"))
            && self.sandbox
            && self.sandbox_type == "local";
        let monitor_socket = if self.proxy_note.is_some()
            || self.monitor_bootstrap.is_some()
            || tui_inject_armed
            || own_monitor_is_sandboxed
        {
            match inherited_monitor_socket.clone() {
                Some(socket) => Some(socket),
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                None if self.sandbox && self.sandbox_type == "local" => {
                    monitor_drain_endpoint =
                        session_binding.as_ref().and_then(bind_monitor_drain_endpoint);
                    monitor_drain_endpoint
                        .as_ref()
                        .map(|endpoint| endpoint.socket_path().to_path_buf())
                }
                None => None,
            }
        } else {
            None
        };
        match (monitor_socket.as_ref(), session_binding.as_ref()) {
            (Some(socket), Some(binding)) => {
                config = config
                    .env(
                        crate::notification_drain::ENV_NOTIFICATION_MONITOR_SOCKET,
                        socket.to_string_lossy().into_owned(),
                    )
                    .env(
                        crate::notification_drain::ENV_NOTIFICATION_DRAIN_SESSION_ID,
                        binding.session_id(),
                    );
            }
            _ => {
                // Only the local sandbox (Linux's, or macOS's Seatbelt
                // profile) is one this arm builds around the agent with the
                // database hidden; the other arms leave the agent this
                // process's own access (`own_monitor_can_record`).
                let agent_in_local_sandbox = cfg!(any(target_os = "linux", target_os = "macos"))
                    && self.sandbox
                    && self.sandbox_type == "local";
                if let Some(spec) = self.proxy_note.as_ref() {
                    if !own_monitor_can_record(agent_in_local_sandbox, &spec.database).await {
                        tracing::warn!(
                            component = "ah-cli",
                            operation = "proxy_note",
                            session_id = %spec.session_id,
                            "the session's own ah agent monitor could record neither its \
                             presence nor its deliveries (no monitor endpoint, and the daemon \
                             database is not writable here), so the Active Proxy note is \
                             withheld: it would deliver every event the monitor streams"
                        );
                        self.proxy_note = None;
                        #[cfg(any(target_os = "linux", target_os = "macos"))]
                        {
                            proxy_note_drain_endpoint = None;
                        }
                    }
                }
                // TUI injection relies on the same rows: its claims are
                // refused while the session's own monitor is attached and skip
                // what it delivered. A monitor that can record nothing would
                // stream every event the recorder also types, so the session
                // is declined instead (and the decision says why).
                if let (true, Some(binding), Some(decision)) = (
                    tui_inject_armed,
                    session_binding.as_ref(),
                    tui_inject.as_mut(),
                ) {
                    if !own_monitor_can_record(agent_in_local_sandbox, binding.database()).await {
                        let reason = "the session's own ah agent monitor could record neither \
                                      its presence nor its deliveries (no monitor endpoint, and \
                                      the daemon database is not writable here), so TUI \
                                      injection is withheld: it would deliver every event the \
                                      monitor streams";
                        tracing::warn!(
                            component = "ah-cli",
                            operation = "tui_inject",
                            session_id = %decision.session_id,
                            "{reason}"
                        );
                        decision.boundary = None;
                        decision.reason = Some(reason.to_string());
                    }
                }
            }
        }
        // Hand the decision to the recorder that owns the agent's PTY now,
        // before the agent starts: the recorder accepts one decision per
        // recording, and its IPC socket is reachable from the agent.
        if let Some(decision) = tui_inject.as_ref() {
            send_tui_inject_decision(
                decision,
                std::env::var_os("AH_RECORDER_IPC_SOCKET")
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from),
            )
            .await;
        }

        // Handle LLM API proxy configuration. In remote mode the flag names
        // the remote proxy (decision Q5), which `remote_llm_proxy` serves.
        if let (Some(proxy_url), None) = (&self.llm_api_proxy_url, &self.remote_llm_proxy) {
            // Account Limits Dashboard AL26: the prepared session's limit
            // recorder reports breakage over the daemon's outbox route while
            // reporting is on, with this launch's connection-bound GUI token
            // (the lease a capture wrapper on the host uses, AL22). Only a
            // launch that records limits (a registry account) asks for one,
            // and only for a proxy on this host (the token travels over plain
            // HTTP; `proxy_may_report_breakage`), so no token is minted for a
            // proxy that may not receive it.
            if self.launch_affinity.breakage_outbox_lease.is_none()
                && self.launch_affinity.registry.is_some()
                && Self::proxy_may_report_breakage(proxy_url)
            {
                self.launch_affinity.breakage_outbox_lease =
                    crate::breakage_reports_cmd::breakage_outbox_lease_for_launch().await;
            }
            let session_api_key = Self::prepare_proxy_session_for_launch_with(
                agent_software,
                &config,
                |path| async move {
                    ah_agents::claude::refresh_oauth_token_if_expired(&path).await
                },
                || {
                    self.prepare_proxy_session(
                        proxy_url,
                        agent.as_ref(),
                        agent_software,
                        &resolved_credentials,
                        repo_llm_policy.as_ref(),
                    )
                },
            )
            .await?;
            config = config.api_server(proxy_url.clone());
            config = config.api_key(session_api_key);
        }

        // RAR4: a resumed session's credentials (and its proxy, seeded with
        // the persisted policy) are in place — Resuming -> Live.
        if self.launch_affinity.rebound_account.is_some() {
            if let Some(record) = session_record.as_ref() {
                launch_affinity.mark_live(&record.id).await;
            }
        }

        // Request broker (M3 sudo + EG0/EG2a domain): the ONE guest↔host request
        // socket. Armed when the sudo vertical (flags/config/env) OR the domain
        // knob (`--allow-dynamic-domains` / `AH_NET_ALLOW_DYNAMIC_DOMAINS` /
        // `[network] allow-dynamic-domains`) is on. It binds one socket serving
        // BOTH `request-sudo` and `request-domain`, prepends the `sudo` shim to
        // PATH (sudo only), exports the socket + `AH_SUDO_*`/`AH_NET_*` markers,
        // and injects the privileged-commands + network-access preambles (each
        // gated on its vertical). The returned guard disarms + cleans up on
        // session end (drop). Disarmed (the default) ⇒ no-op, agent unchanged.
        // The unified sudo+egress broker depends on Unix-domain sockets,
        // `SO_PEERCRED`/`getpeereid` peer verification, and inherited-fd
        // resolver control channels. On Windows the `ah-sudo-broker` stubs
        // return `Unsupported` at runtime for any arm attempt, so skip the
        // arming step entirely rather than always failing closed here.
        #[cfg(unix)]
        let _sudo_broker_guard = self.arm_sudo_broker(&mut config)?;

        // Extras (EX4): resolve the effective Extra set from the layered config
        // (`[extensions] default`) plus the `--with`/`--without` launch flags,
        // materialize the per-agent artifacts on the local executor, inject the
        // required vault credentials into the child env, and arm teardown for
        // session end. This is a strict no-op when no Extras are configured or
        // requested, and it fails closed (bubbling through `run`) — before any
        // vault open — on a withheld or unresolvable Extra, so a launch never
        // partially injects. The returned guard removes materialized artifacts
        // on drop (session end), mirroring the sudo-broker guard above.
        //
        // The spawn-and-wait paths (ACP / devcontainer / VM / local sandbox)
        // `return` normally, so the guard's `Drop` runs teardown for them. The
        // foreground exec/exit paths never unwind (`exec` replaces the image, or
        // the process spawns-waits-and-`process::exit`s), bypassing `Drop`. Those
        // spawn-wait-exit sites call `teardown_now()` explicitly after the child
        // exits and before `process::exit` (see the desktop path below and
        // `run_prepared_command_and_exit`), so a foreground launch also leaves a
        // clean tree. Keep the guard mutable and in scope so those sites reach it.
        let (mut extras_teardown_guard, extras_sandbox_posture, connector_broker_port) =
            self.apply_launch_extras(agent_software, &mut config).await?;
        // The broker's port is admitted by the Linux and macOS sandboxes; no
        // other platform runs a broker.
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = connector_broker_port;

        // EX7/EX8: the effective `allow_network` after the trust-tier posture.
        // A third-party Extra set narrows network egress; this can only ever
        // narrow, never widen, the requested `--allow-network`.
        //
        // Linux realizes the EX8b DNS-informed dynamic per-host allowlist
        // (deny-by-default nftables `output` chain with dynamic timeout sets +
        // an in-netns filtering DNS resolver in the session netns), so a
        // third-party set with declared `http`/`sse` MCP hosts keeps network on
        // but restricted to those hosts. `resolve_extras_egress` passes the HOST
        // allowlist through (the in-netns resolver resolves them dynamically and
        // tracks CDN rotation), rather than pre-resolving to static IPs.
        // Platforms without a per-host egress primitive (macOS: SBPL
        // `network-outbound` is IP-literal, no SNI) collapse any restricted
        // posture to the coarse clamp instead of faking per-host enforcement.
        #[cfg(target_os = "linux")]
        let (extras_effective_allow_network, extras_egress_allowlist_hosts) =
            self.resolve_extras_egress(&extras_sandbox_posture);
        // macOS and Windows consume the coarse "any-network" clamp: neither has
        // a per-host egress primitive (macOS SBPL `network-outbound` is
        // IP-literal with no SNI; the Windows interpose hooks in
        // `ah-sandbox-interpose-shim/src/hooks_net.rs` classify a destination
        // only as loopback / not-loopback), so a restricted posture collapses
        // to the coarse clamp on both rather than faking per-host enforcement.
        //
        // macOS consumes it in `configure_macos_launcher`; Windows consumes it
        // in the Job-Object sandbox branch below, where it selects the
        // `AH_SANDBOX_NET_POLICY` handed to the injected interpose shim.
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let extras_effective_allow_network = extras_sandbox_posture
            .coarse_effective_allow_network(self.allow_network.unwrap_or(false));
        // Linux binds its own `extras_effective_allow_network` above from
        // `resolve_extras_egress`, so the posture is consumed on every platform
        // that has a sandbox launcher. Keep the binding alive for any other
        // target so the destructure above stays warning-free.
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        let _ = &extras_sandbox_posture;

        // If --with-desktop is set, generate MCP config and inject env vars
        #[cfg(target_os = "linux")]
        if let Some(ref mut lifecycle) = _desktop_lifecycle {
            // Inject desktop environment variables into the agent config
            for (key, value) in lifecycle.env_pairs() {
                config = config.env(key, value);
            }

            // Generate and inject MCP config for desktop automation
            let mcp_config_path = lifecycle.generate_mcp_config()?;
            // Load the generated MCP config and merge servers into the config
            match ah_agents::mcp_config::load_mcp_config_file(&mcp_config_path) {
                Ok(servers) => {
                    for server in servers {
                        config = config.mcp_server(server);
                    }
                    tracing::info!("Desktop automation MCP server added to agent config");
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "Failed to load generated desktop MCP config; continuing without it"
                    );
                }
            }

            // If --use-desktop-skill is set, add the skill to the config
            // so the agent gets best-practice usage guidelines for the tools
            if self.use_desktop_skill {
                if agent.supports_skills() {
                    match self.ah_lib.skill("Desktop-Automation") {
                        Ok(content) => {
                            config = config.skill(ah_agents::SkillConfig {
                                name: "desktop-automation".to_string(),
                                content,
                            });
                            tracing::info!("Desktop skill file will be installed for this agent");
                        }
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "Failed to load desktop automation skill from ah-lib; continuing without it"
                            );
                        }
                    }
                } else {
                    tracing::info!(
                        "Agent does not support skills; desktop automation available via MCP tools only"
                    );
                }
            }
        }

        tracing::info!(
            target: "ah::agent::phases",
            phase = "command_start",
            elapsed_ms = phase_clock.elapsed().as_millis() as u64,
            "Agent execution starting"
        );

        let agent_home_cleanup =
            self.agent_home_session_cleanup_target(agent_software, &config.home_dir);
        let vm_session_daemon_context =
            if self.sandbox && matches!(self.sandbox_type.as_str(), "devcontainer" | "vm") {
                Some(vm_session_daemon_context_from_current_env())
            } else {
                None
            };

        // WHERE THE FORK CAPABILITY'S SERVER WILL BE FOUND, captured before the
        // scrub because the scrub is what takes it away (agentic-UX M10).
        //
        // The path, not its contents: on a cold home the monitoring daemon has
        // not written this file yet, and an eager read answers "no daemon" and
        // leaves the launch with no fork capability at all. The path is fixed by
        // the launch; only the contents arrive late. See
        // `crate::session_fork::ForkServer`.
        //
        // `AH_HOME` and `AH_DAEMON_*` are removed one line below — deliberately,
        // so an untrusted agent cannot reach the substrate's state by name. The
        // measured consequence for the agent: its own
        // `ah session moment $AH_SESSION_ID` resolves whichever daemon the
        // ambient `HOME` names and answers `404 Session Not Found`, and inside
        // the sandbox it cannot reach a daemon at all.
        //
        // Both captures are `target_os = "linux"` because their only consumer
        // is the Linux local-sandbox arm below, the one arm that builds the
        // agent's environment from an allowlist and so has to bind or forward
        // the endpoint itself. The macOS arm applies the command's environment
        // to this process, so an inherited endpoint reaches its agent without
        // help; the Windows arm has no endpoint to forward, because the fork
        // endpoint is a Unix-domain socket (`crate::session_fork` binds it only
        // under `#[cfg(unix)]`).
        #[cfg(target_os = "linux")]
        let session_fork_pid_file = crate::daemon::resolve_active_pid_file_path();
        // The endpoint this launch was handed, if any. Not scrubbed, because
        // unlike `AH_HOME` handing it to the agent is the point of it existing;
        // read here so the sandbox arm can forward it after its allowlist.
        #[cfg(target_os = "linux")]
        let inherited_session_fork_socket = crate::session_fork::endpoint_from_env();

        // The outer recorder already owns the daemon's sequence counter.
        // Give the Harbor ACP wrapper the direct route so metadata (e.g.
        // `model_selected`) joins that recording without a second sequenced
        // producer: to the recorder's socket when it is the daemon's own, and
        // otherwise to the daemon's own socket in its place (see
        // `recorded_acp_requests_direct_route` for why the recorder's other
        // socket cannot serve), naming that daemon so the wrapper waits for
        // its socket only while it is running or starting. Decided here, before
        // `scrub_internal_env_vars` removes the daemon coordinates the
        // decision reads; only a recorded ACP launch reads the daemon's PID
        // file for it. The wrapper strips both variables before spawning the
        // vendor process. The route's daemon is this launch's own: one
        // inherited from an enclosing launch must never reach the wrapper.
        std::env::remove_var(
            ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV,
        );
        for key in ah_core::task_manager_wire::AcpClientDaemon::ENV_KEYS {
            std::env::remove_var(key);
        }
        if agent_software == AgentSoftware::Acp && socket_from_recorder_env {
            let daemon_pid_file = recording_daemon_pid_file();
            let daemon_control_sock = recording_daemon_control_socket();
            let candidates = daemon_task_manager_socket_candidates(
                &daemon_pid_file,
                ah_core::task_manager_wire::task_manager_socket_path(),
            );
            let route = recorded_acp_event_route(
                direct_task_manager_route_requested(),
                recorded_acp_requests_direct_route(
                    agent_software,
                    socket_from_recorder_env,
                    self.task_manager_socket.as_deref(),
                    &candidates,
                ),
                daemon_pid_file,
                daemon_control_sock,
                candidates.first().cloned(),
            );
            match &route {
                RecordedAcpEventRoute::DirectAsRequested => tracing::info!(
                    socket = ?self.task_manager_socket,
                    "Recorded ACP launch keeps the direct task-manager event route its caller \
                     requested"
                ),
                RecordedAcpEventRoute::DirectToDaemon { daemon_pid_file } => {
                    std::env::set_var("AH_TASK_MANAGER_DIRECT_SOCKET", "1");
                    std::env::set_var(
                        ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV,
                        daemon_pid_file,
                    );
                    tracing::info!(
                        socket = ?self.task_manager_socket,
                        daemon_pid_file = %daemon_pid_file.display(),
                        "Recorded ACP launch uses the direct event route to the daemon's \
                         task-manager socket"
                    );
                }
                RecordedAcpEventRoute::DirectToDaemonSocket {
                    daemon_pid_file,
                    daemon_socket,
                } => {
                    std::env::set_var("AH_TASK_MANAGER_DIRECT_SOCKET", "1");
                    std::env::set_var(
                        ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV,
                        daemon_pid_file,
                    );
                    // The wrapper's `--task-manager-socket`; the recorder
                    // keeps its own.
                    config = config.task_manager_socket(daemon_socket.clone());
                    tracing::info!(
                        recorder_socket = ?self.task_manager_socket,
                        daemon_socket = %daemon_socket.display(),
                        daemon_pid_file = %daemon_pid_file.display(),
                        "Recorded ACP launch uses the direct event route to the daemon's own \
                         task-manager socket: the recorder's socket is not the daemon's"
                    );
                }
                RecordedAcpEventRoute::DaemonClient { daemon } => {
                    // Not `AH_HOME` or `AH_DAEMON_*`: those are scrubbed
                    // below and stay scrubbed. Only the two coordinates the
                    // wrapper's discovery needs, in variables the wrapper
                    // strips before the vendor process
                    // (`ACP_AGENT_FORBIDDEN_ENV_KEYS`).
                    for (key, value) in daemon.env_pairs() {
                        std::env::set_var(key, value);
                    }
                    tracing::info!(
                        socket = ?self.task_manager_socket,
                        daemon_sockets = ?candidates,
                        daemon_pid_file = %daemon.pid_file.display(),
                        "Recorded ACP launch keeps the daemon-client event route: the \
                         daemon advertises no task-manager socket"
                    );
                }
            }
        }

        // AQ6: where the local daemon a browser session is asked of lives,
        // resolved from this process's `AH_HOME` (and the rest of its
        // environment, which a daemon it has to start inherits) before the
        // scrub below removes it; resolved after, it would name the default
        // daemon of this user instead of this launch's.
        let browser_daemon_options = self
            .direct_browser_profiles()
            .map(|_| crate::rest_cli::observer_local_daemon_ensure_options());

        // §5.2 (specs/Sandboxing/Local-Sandboxing-on-macOS.md): Agent
        // Harbor's own state, which the macOS sandbox arm below hides from the
        // workload. Resolved from this process's `AH_HOME`,
        // `AH_DAEMON_DB_PATH`, `HOME` and the session's database before the
        // scrub removes the first two (`scrub_internal_env_vars_after`); the
        // agent's managed `HOME` replaces the user's only in the agent's own
        // environment.
        #[cfg(target_os = "macos")]
        let hidden_state_paths = scrub_internal_env_vars_after(|| {
            if self.sandbox {
                crate::sandbox::agent_harbor_hidden_state_paths(
                    &session_binding
                        .as_ref()
                        .map(|binding| binding.database().to_path_buf())
                        .into_iter()
                        .chain(super::monitor::session_database_path().ok())
                        .collect::<Vec<_>>(),
                )
            } else {
                Vec::new()
            }
        });
        #[cfg(not(target_os = "macos"))]
        scrub_internal_env_vars_after(|| ());
        self.export_developer_cache_env();

        // If ACP with socket forwarding, use the special path
        if is_acp_with_socket {
            tracing::info!("Using ACP socket forwarding path");

            // Override working directory if we prepared an isolated workspace
            let config = if let Some(ref workspace) = prepared_workspace {
                tracing::info!(
                    "Using isolated workspace at: {} (mode: {:?}, provider: {:?})",
                    workspace.exec_path.display(),
                    workspace.working_copy,
                    workspace.provider
                );
                config.working_dir(workspace.exec_path.clone())
            } else {
                config
            };

            // A re-run inside the view of a workspace its outer launch
            // prepared reports that workspace too: the REST executor and the
            // test harness learn the branch path from the event, whichever
            // process prepared it.
            let reported_workspace = prepared_workspace.as_ref().or(handed_over_workspace.as_ref());
            launch_preparation.handoff();
            let result = self.run_acp_with_socket_forwarding(config, reported_workspace).await;

            tracing::info!(
                target: "ah::agent::phases",
                phase = "command_end",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                success = result.is_ok(),
                "Agent execution finished"
            );

            if let Err(ref e) = result {
                tracing::error!("ACP socket forwarding failed: {:?}", e);
            }

            // Clean up the prepared workspace after the ACP session completes
            let cleanup_result = if let Some(workspace) = prepared_workspace {
                cleanup_prepared_workspace(&workspace).await
            } else {
                tracing::debug!("No prepared workspace to clean up (in-place mode)");
                Ok(())
            };
            let result = combine_agent_execution_and_workspace_cleanup(result, cleanup_result);

            if let Some(home_dir) = agent_home_cleanup {
                self.prune_agent_home_session_artifacts_after_supervised_run(
                    agent_software,
                    &home_dir,
                )
                .await;
            }

            tracing::info!(
                target: "ah::agent::phases",
                phase = "cleanup_done",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                "Agent cleanup completed"
            );

            return result;
        }

        tracing::info!("Using standard exec path (no socket forwarding)");

        // Override working directory if we prepared an isolated workspace
        if let Some(ref workspace) = prepared_workspace {
            tracing::info!(
                "Using isolated workspace at: {} (mode: {:?}, provider: {:?})",
                workspace.exec_path.display(),
                workspace.working_copy,
                workspace.provider
            );
            config = config.working_dir(workspace.exec_path.clone());
        }

        // Devcontainer sandbox: handle separately from local/VM sandbox paths.
        // When --sandbox --sandbox-type devcontainer is specified, the agent runs
        // entirely inside a devcontainer with the REST access point managing execution.
        if self.execution_target() == ExecutionTarget::Devcontainer {
            tracing::info!("Devcontainer sandbox mode enabled");
            let agent_home_cleanup =
                self.agent_home_session_cleanup_target(agent_software, &config.home_dir);
            launch_preparation.handoff();
            let result = self
                .run_in_devcontainer(
                    config,
                    agent_software,
                    socket_from_recorder_env,
                    vm_session_daemon_context.clone(),
                )
                .await;
            // Clean up the prepared workspace after devcontainer execution completes
            let cleanup_result = match prepared_workspace {
                Some(workspace) => cleanup_prepared_workspace(&workspace).await,
                None => Ok(()),
            };
            let result = combine_agent_execution_and_workspace_cleanup(result, cleanup_result);
            if let Some(home_dir) = agent_home_cleanup {
                self.prune_agent_home_session_artifacts_after_supervised_run(
                    agent_software,
                    &home_dir,
                )
                .await;
            }
            return result;
        }

        // VM sandbox: handle separately from local sandbox paths.
        // When --sandbox --sandbox-type vm is specified, the agent runs inside a
        // virtual machine with the REST access point managing execution.
        if self.execution_target() == ExecutionTarget::Vm {
            tracing::info!("VM sandbox mode enabled");
            let agent_home_cleanup =
                self.agent_home_session_cleanup_target(agent_software, &config.home_dir);
            launch_preparation.handoff();
            let result = self
                .run_in_vm(
                    config,
                    agent_software,
                    socket_from_recorder_env,
                    vm_session_daemon_context.clone(),
                )
                .await;
            // Clean up the prepared workspace after VM execution completes
            let cleanup_result = match prepared_workspace {
                Some(workspace) => cleanup_prepared_workspace(&workspace).await,
                None => Ok(()),
            };
            let result = combine_agent_execution_and_workspace_cleanup(result, cleanup_result);
            if let Some(home_dir) = agent_home_cleanup {
                self.prune_agent_home_session_artifacts_after_supervised_run(
                    agent_software,
                    &home_dir,
                )
                .await;
            }
            return result;
        }

        // Execute the agent (replace current process)
        if self.sandbox {
            tracing::info!("Sandbox mode enabled, preparing sandboxed execution");

            // AQ6: a sandboxed launch granted a browser profile gets a
            // session of the local daemon for its agent's `ah browser`, as a
            // launch of the daemon's executor does. Held until this process
            // exits: the session ends when the connection closes.
            //
            // The browser's network is `public` or `none`: a Linux sandbox
            // whose egress Extras restrict to a host allowlist reaches less
            // than the public network, so its browser gets none rather than
            // more than the sandbox.
            #[cfg(target_os = "linux")]
            let browser_allow_network = direct_browser_session_network(
                extras_effective_allow_network,
                &extras_egress_allowlist_hosts,
            );
            #[cfg(not(target_os = "linux"))]
            let browser_allow_network =
                direct_browser_session_network(extras_effective_allow_network, &[]);
            let _browser_session = match browser_daemon_options {
                Some(options) => {
                    self.start_direct_browser_session(options, browser_allow_network).await
                }
                None => None,
            };
            // A launch of the daemon's executor holds its session's token
            // already; the daemon reads the session's network from the stored
            // request, so a sandbox without the browser's network must be
            // reported before the agent starts (fail closed: whatever the
            // launch asked for), or the launch does not start the agent.
            if executor_session_must_narrow_browser_network(
                browser_allow_network,
                _browser_session.is_some(),
            ) {
                self.narrow_executor_session_browser_network().await?;
            }

            #[cfg(target_os = "macos")]
            {
                use ah_macos_launcher::MmapExecPolicy;

                // Remote mode: the relay runs in here with the agent, and a
                // Seatbelt profile without the network has no room for it
                // (decision Q93, macOS). Refuse before the relay command is
                // prepared.
                if self.remote_llm_proxy.is_some() {
                    if let Some(refusal) = super::remote_llm_proxy::macos_seatbelt_refusal(
                        true,
                        extras_effective_allow_network,
                    ) {
                        anyhow::bail!(refusal);
                    }
                }

                // MACSB-AREQ1 (specs/Sandboxing/Local-Sandboxing-on-macOS.md):
                // the launch's own temporary directory, private to this user
                // and to this launch, in the user's temporary root whatever
                // this process's `TMPDIR` is. It is removed when the launch
                // ends (below, or by its `Drop` if the launch fails before
                // the agent starts).
                let private_tmp = ah_core::launch_temp_dir::PrivateLaunchTempDir::create()
                    .context(
                        "Failed to create the sandboxed launch's private temporary directory",
                    )?;

                // Prepare command to get env vars and args
                // The secrets file the wrapper's arguments name, if any, kept to
                // the end of this launch (see `ShieldSecretsFile`).
                let (cmd, capture_wrapped, _shield_secrets_file) = self
                    .prepare_agent_command_with_optional_request_capture(
                        agent.as_ref(),
                        agent_software,
                        config.clone(),
                    )
                    .await?;

                // Resolved before the agent's environment (its managed HOME,
                // its PATH) replaces this process's, as the executor resolved
                // the agent.
                let agent_exec_dirs = crate::sandbox::agent_exec_dirs(agent_software);

                // Apply environment variables to current process so they propagate
                for (key, val) in cmd.as_std().get_envs() {
                    if let Some(val_str) = val {
                        std::env::set_var(key, val_str);
                    } else {
                        std::env::remove_var(key);
                    }
                }
                // After the command's own environment, so nothing the agent
                // or a wrapper was given names another temporary directory.
                for (key, value) in private_tmp.env_vars() {
                    std::env::set_var(key, value);
                }

                // Extract program and args
                let program = cmd.as_std().get_program().to_string_lossy().to_string();
                let args: Vec<String> = cmd
                    .as_std()
                    .get_args()
                    .map(|s: &std::ffi::OsStr| s.to_string_lossy().to_string())
                    .collect();

                // Construct full command vector (program + args)
                let mut full_cmd = vec![program];
                full_cmd.extend(args);
                // LRC-AREQ6: a capture wrapper in here binds no socket and
                // only connects to the recorder's notification sink, so the
                // profile allows connecting to exactly that socket.
                let mut unix_socket_allow: Vec<std::path::PathBuf> = if capture_wrapped {
                    std::env::var_os(ah_core::expected_events_client::NOTIFICATION_SINK_ENV)
                        .filter(|sink| !sink.is_empty())
                        .map(std::path::PathBuf::from)
                        .into_iter()
                        .flat_map(|sink| {
                            let canonical = sink.canonicalize().ok().filter(|c| *c != sink);
                            std::iter::once(sink).chain(canonical)
                        })
                        .collect()
                } else {
                    Vec::new()
                };

                // M6 (specs/Agent-Notification-Channel.md § "A launched
                // sub-session and its supervisor", ANC-AREQ1): the
                // append-only endpoint a sandboxed sub-session reaches its
                // supervisor through, bound by this process, which stays
                // outside the profile for as long as the agent runs. As on
                // Linux, the supervisor's ledger is never named to the agent:
                // the coordinates that locate it are removed from the
                // environment the agent inherits (the Linux arm's closed
                // allowlist drops them), and the agent is given the endpoint
                // instead, with a connect allowance for exactly its socket.
                // Bound before the ledger coordinates are removed, because
                // the supervisor's database is read from them.
                let supervisor_notify_endpoint = self.bind_supervisor_notify_endpoint(&config);
                for name in [
                    crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH,
                    "AH_HOME",
                    "AH_DAEMON_DB_PATH",
                    crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET,
                ] {
                    std::env::remove_var(name);
                }
                // The launcher hands its own log file to the processes it
                // starts (`AH_LOG_FILE`), and the capture wrapper passes it
                // on to the agent. Under the profile that file is not
                // writable (it may even sit in `AH_HOME` beside the
                // supervisor's ledger, as a review's `daemon.log` does), and
                // an `ah` that cannot open its log refuses to run, so `ah
                // agent issue` inside failed with "opening log lock". The
                // workload's own Agent Harbor processes log to their standard
                // location instead, `$HOME/Library/Logs` of the workload's
                // `HOME`, which the profile grants (`configure_macos_launcher`
                // and the agent's home below).
                std::env::remove_var(ah_logging::AH_LOG_FILE_ENV);
                // The private directory of every endpoint the agent is
                // handed, carried in read-only (`LauncherConfig::deny_write`)
                // as the Linux arm carries it: the agent connects to the
                // socket, but cannot unlink it and bind a listener of its own
                // in its place, which the `TMPDIR` write allowance the
                // sockets sit under would otherwise permit.
                let mut endpoint_dirs_read_only: Vec<PathBuf> = Vec::new();
                let mut carry_read_only = |socket: &Path| {
                    if let Some(dir) = socket.parent() {
                        for form in crate::sandbox::seatbelt_path_forms(dir) {
                            if !endpoint_dirs_read_only.contains(&form) {
                                endpoint_dirs_read_only.push(form);
                            }
                        }
                    }
                };
                if let Some(endpoint) = supervisor_notify_endpoint.as_ref() {
                    carry_read_only(endpoint.socket_path());
                    let socket = endpoint.socket_path().to_path_buf();
                    tracing::info!(
                        socket = %socket.display(),
                        "macOS sandbox: naming the supervisor notification endpoint to the agent"
                    );
                    std::env::set_var(
                        crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET,
                        &socket,
                    );
                    if let Some(canonical) = socket.canonicalize().ok().filter(|c| *c != socket) {
                        unix_socket_allow.push(canonical);
                    }
                    unix_socket_allow.push(socket);
                }
                // The notification channel's endpoints, bound outside the
                // profile above (or handed down by an enclosing launcher for
                // exactly this session): the hook's drain, the Active Proxy
                // note's `proxy-inject` drain and the session's own monitor's.
                // The profile hides the daemon database (§5.2), so these
                // sockets are the only route the hook, the transparent-capture
                // proxy and `ah agent monitor` inside have to the session's
                // queue. Each is admitted by its exact path, as the Linux arm
                // carries exactly each endpoint's private directory.
                let notification_sockets: Vec<PathBuf> = [
                    notification_drain_endpoint
                        .as_ref()
                        .map(|endpoint| endpoint.socket_path().to_path_buf())
                        .or_else(|| inherited_drain_socket.clone()),
                    proxy_note_drain_endpoint
                        .as_ref()
                        .map(|endpoint| endpoint.socket_path().to_path_buf())
                        .or_else(|| inherited_proxy_drain_socket.clone()),
                    monitor_socket.clone(),
                ]
                .into_iter()
                .flatten()
                .collect();
                for socket in notification_sockets {
                    tracing::info!(
                        socket = %socket.display(),
                        "macOS sandbox: admitting a connect to a notification channel endpoint"
                    );
                    carry_read_only(&socket);
                    for form in crate::sandbox::seatbelt_path_forms(&socket) {
                        if !unix_socket_allow.contains(&form) {
                            unix_socket_allow.push(form);
                        }
                    }
                }

                // MACSB-AREQ2 (specs/Sandboxing/Local-Sandboxing-on-macOS.md):
                // the network-denied profile still lets the workload connect
                // to the capture wrapper's listener (bound here, below) and
                // to its model endpoints, and to nothing else. Seatbelt names a remote
                // host only as `*`, so a loopback endpoint is admitted by its
                // port and a remote one through the host-side relay, whose
                // loopback port is admitted instead. A captured agent talks
                // only to the wrapper's listener; the endpoints are where the
                // wrapper connects (its routes). An uncaptured agent's are
                // its own (EG3's source order).
                let model_endpoint_urls: Vec<String> = if capture_wrapped {
                    crate::agent_launchers::route_upstreams_in_args(&full_cmd)
                } else {
                    let launch_env: Vec<(String, String)> = std::env::vars().collect();
                    llm_endpoint_urls(
                        config.api_server.as_deref(),
                        &launch_env,
                        egress_agent_software(agent_software, self.acp_agent_cmd.as_deref()),
                    )
                };
                let model_endpoints =
                    super::model_egress::classify_model_endpoints(&model_endpoint_urls);
                let mut loopback_tcp_ports = model_endpoints.loopback_ports.clone();
                // M7d: the session's connector egress broker (its proxy
                // secret keeps every other local process out).
                loopback_tcp_ports.extend(connector_broker_port);
                // The capture wrapper's MITM listener, bound here, outside
                // the profile (which admits no bind: Seatbelt cannot confine
                // one to loopback), and handed to the wrapper on the
                // descriptor its arguments name. This process holds the
                // socket from the bind until the agent ends, so the port the
                // profile names is never free for another process to take.
                let wrapper_listener = match capture_wrapped
                    .then(|| crate::agent_launchers::mitm_listen_fd_in_args(&full_cmd))
                    .flatten()
                {
                    Some(fd) => {
                        let listener =
                            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                                .context(
                                    "Failed to bind the capture wrapper's loopback listener",
                                )?;
                        loopback_tcp_ports.push(listener.local_addr()?.port());
                        Some((listener, fd))
                    }
                    None => {
                        if capture_wrapped {
                            tracing::warn!(
                                "macOS sandbox: the capture wrapper was given no listener, so \
                                 the agent will not be able to reach it"
                            );
                        }
                        None
                    }
                };
                let model_egress_relay =
                    if extras_effective_allow_network || model_endpoints.remote.is_empty() {
                        None
                    } else {
                        let relay = super::model_egress::ModelEgressRelay::start(
                            model_endpoints.remote.clone(),
                        )
                        .context("Failed to start the sandbox's model egress relay")?;
                        loopback_tcp_ports.push(relay.port());
                        let existing_no_proxy =
                            std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")).ok();
                        for (key, value) in relay.proxy_env(existing_no_proxy.as_deref()) {
                            std::env::set_var(key, value);
                        }
                        // A captured agent talks only to the wrapper: the
                        // relay is the wrapper's way to its upstreams, and an
                        // agent that honours the proxy variables would
                        // otherwise tunnel to its provider past the capture.
                        if capture_wrapped {
                            crate::agent_launchers::clear_relay_proxy_env_for_wrapped_agent(
                                &mut full_cmd,
                            );
                        }
                        Some(relay)
                    };
                tracing::info!(
                    target: "ah::sandbox::network",
                    endpoints = ?model_endpoint_urls,
                    loopback_ports = ?loopback_tcp_ports,
                    relay = ?model_egress_relay.as_ref().map(|relay| relay.proxy_url()),
                    allow_network = extras_effective_allow_network,
                    "macOS sandbox: model egress (MACSB-AREQ2)"
                );

                tracing::debug!(
                    "macOS sandbox: configuring launcher with working_dir = {:?}",
                    config.working_dir
                );
                // The agent behind Agent Harbor's wrappers, and `ah`'s own
                // directory (`crate::sandbox::agent_exec_dirs`).
                let extra_exec_allowlist: Vec<std::path::PathBuf> = agent_exec_dirs;

                // SDS7: a directory data source granted read-write is a write
                // carve-out like `--mount-rw`.
                let macos_mount_rw: Vec<PathBuf> = self
                    .mount_rw
                    .iter()
                    .chain(self.directory_exposure.read_write.iter())
                    .cloned()
                    .collect();
                let mut launcher_config = crate::sandbox::configure_macos_launcher(
                    full_cmd,
                    extras_effective_allow_network,
                    Some(&config.working_dir),
                    None,
                    &macos_mount_rw,
                    MmapExecPolicy::Allow,
                    &[],
                    &[],
                    &unix_socket_allow,
                    &extra_exec_allowlist,
                );
                // SDS7: every directory data source the session is not granted is
                // denied like Agent Harbor's own state (Seatbelt denies by rule, so
                // files created later are covered too).
                for path in &self.directory_exposure.hidden {
                    launcher_config =
                        launcher_config.deny_read(path.to_string_lossy().into_owned());
                }
                // §5.2: Agent Harbor's own state is hidden in every profile and
                // cannot be un-hidden. Each rule denies reading and writing the
                // path and pins its ancestors against renaming
                // (`ah_sandbox_macos::SbplBuilder::deny_read_subpath`); a
                // write grant nested strictly inside one (a capture output
                // directory under `recordings/`) is re-allowed after the
                // denies, and the agent's managed HOME under `AH_HOME/agents`
                // is not inside any of them.
                tracing::info!(
                    count = hidden_state_paths.len(),
                    "macOS sandbox: hiding Agent Harbor's own state (§5.2)"
                );
                for path in &hidden_state_paths {
                    launcher_config =
                        launcher_config.deny_read(path.to_string_lossy().into_owned());
                }
                for dir in &endpoint_dirs_read_only {
                    launcher_config =
                        launcher_config.deny_write(dir.to_string_lossy().into_owned());
                }
                // MACSB-AREQ2: the loopback carve-outs (ignored when the
                // network is allowed).
                for port in loopback_tcp_ports {
                    launcher_config = launcher_config.allow_loopback_tcp_port(port);
                }

                // The agent runs against an AH-managed private HOME
                // (`config.home_dir`) that lives under AH_HOME, outside the
                // workspace write carve-out. Agents write per-session state
                // there during startup — e.g. Codex's `$CODEX_HOME`
                // (`home_dir/.codex`) holds its in-process app-server state,
                // rollout/history files, and the AH prompt hand-off files.
                // Without an explicit writable carve-out the Seatbelt profile
                // denies those writes and Codex's app-server init aborts with
                // "Operation not permitted (os error 1)". This directory is an
                // ephemeral, AH-created state dir (not a host-sensitive path
                // and not the read-only host workspace), so granting write here
                // does not widen the sandbox boundary the tests assert.
                let home_dir_str = config.home_dir.to_string_lossy().to_string();
                launcher_config = launcher_config.allow_write(home_dir_str.clone());
                if let Ok(canonical) = std::fs::canonicalize(&config.home_dir) {
                    if let Some(canonical_str) = canonical.to_str() {
                        if canonical_str != home_dir_str {
                            launcher_config = launcher_config.allow_write(canonical_str);
                        }
                    }
                }

                if let Some(out_dir) = prepared_request_capture_output_dir(&cmd, capture_wrapped)? {
                    let out_dir_str = out_dir.to_string_lossy().into_owned();
                    launcher_config = launcher_config.allow_write(out_dir_str.clone());
                    if let Ok(canonical) = std::fs::canonicalize(&out_dir) {
                        if let Some(canonical_str) = canonical.to_str() {
                            if canonical_str != out_dir_str {
                                launcher_config = launcher_config.allow_write(canonical_str);
                            }
                        }
                    }
                }

                // MACSB-AREQ1: the private temporary directory is the
                // workload's to write (and to run what it puts there, as
                // Codex does with its `apply_patch` helper), granted by its
                // own path rather than by granting this process's `TMPDIR`.
                let private_tmp_str = private_tmp.path().to_string_lossy().into_owned();
                launcher_config = launcher_config
                    .allow_write(private_tmp_str.clone())
                    .allow_exec(private_tmp_str);

                // Run the agent as this process's child rather than in its
                // place, so the private temporary directory can be removed
                // once the launch ends (MACSB-AREQ1: "the directory goes away
                // with the launch"). Exit with the agent's status, as if it
                // had replaced this process.
                let inherited_fds: Vec<(std::os::fd::BorrowedFd<'_>, i32)> = wrapper_listener
                    .as_ref()
                    .map(|(listener, fd)| (std::os::fd::AsFd::as_fd(listener), *fd))
                    .into_iter()
                    .collect();
                let status = crate::sandbox::run_seatbelt_stand_in(launcher_config, &inherited_fds)
                    .await
                    .context("Failed to launch agent in sandbox");
                drop(inherited_fds);
                drop(wrapper_listener);
                // Both live exactly as long as the agent: nothing reaches
                // the model or the supervisor through this launch after it.
                drop(model_egress_relay);
                drop(supervisor_notify_endpoint);
                // `std::process::exit` below runs no destructors, so the
                // notification channel's endpoints are closed (their sockets
                // and private directories removed) here, with the agent.
                drop(notification_drain_endpoint);
                drop(proxy_note_drain_endpoint);
                drop(monitor_drain_endpoint);
                let tmp_path = private_tmp.path().to_path_buf();
                if let Err(error) = private_tmp.remove() {
                    tracing::warn!(
                        path = %tmp_path.display(),
                        %error,
                        "Failed to remove the sandboxed launch's private temporary directory"
                    );
                }
                let code = ah_proc_contain::forward_signals::stand_in_exit_code(status?);
                std::process::exit(code);
            }

            #[cfg(target_os = "linux")]
            {
                // Linux sandbox implementation for real agents
                use sandbox_core::{ProcessConfig, ProcessEnvironmentPolicy};

                tracing::debug!("Linux sandbox: starting sandbox setup");

                // Validate sandbox type for Linux namespace sandbox path.
                // The devcontainer and VM sandbox types are handled in separate code
                // paths (run_in_devcontainer, run_in_vm) before reaching this block.
                if self.sandbox_type != "local" {
                    return Err(anyhow::anyhow!(
                        "Linux namespace sandbox only supports 'local' type, got '{}'. \
                         Use --sandbox-type devcontainer for container-based isolation \
                         or --sandbox-type vm for VM-based isolation.",
                        self.sandbox_type
                    ));
                }

                // Build the final command before the namespace mount plan so
                // request capture's exact --out-dir, including its generated
                // default, is writable inside the sandbox.
                tracing::debug!("Linux sandbox: preparing agent launch command");
                let (mut cmd, capture_wrapped, _shield_secrets_file) = self
                    .prepare_agent_command_with_optional_request_capture(
                        agent.as_ref(),
                        agent_software,
                        config.clone(),
                    )
                    .await?;
                // The desktop session's `envUnset` (empty without
                // --with-desktop) is never inherited by the agent; the
                // sandbox environment built below honours a removed variable.
                for name in &desktop_env_unset {
                    cmd.env_remove(name);
                }

                // Create sandbox configuration from CLI parameters
                tracing::debug!("Linux sandbox: creating sandbox configuration");

                // Collect additional paths that need to be bind-mounted into the sandbox.
                let mut extended_mount_rw: Vec<PathBuf> = self.mount_rw.clone();
                // The directories of the Agent Harbor endpoints the agent
                // connects to: the task manager's socket (so the sandboxed
                // agent can send its events back), the command-trace and
                // session sockets, and the two endpoints bound below. The
                // sandbox hides the host's session runtime directory, where
                // they normally live, in every posture, and carries each of
                // these across **read-only**: the agent can connect to the
                // sockets, but cannot bind a listener of its own in their
                // place for an unsandboxed client to reach
                // (specs/Sandboxing/Local-Sandboxing-on-Linux.md §5.4.1).
                //
                // The task-manager socket path can come from either:
                // - CLI argument: --task-manager-socket
                // - Environment variable: AH_TASK_MANAGER_SOCKET (set by ah agent record)
                let mut ipc_endpoint_dirs: Vec<PathBuf> =
                    crate::sandbox::ah_endpoint_dirs_from_env();
                let socket_path_opt = self
                    .task_manager_socket
                    .clone()
                    .or_else(|| std::env::var("AH_TASK_MANAGER_SOCKET").ok().map(PathBuf::from));
                if let Some(ref socket_path) = socket_path_opt {
                    if let Some(socket_dir) = socket_path.parent() {
                        if socket_dir.exists() {
                            tracing::info!(
                                socket_dir = %socket_dir.display(),
                                "Linux sandbox: carrying the task manager socket directory read-only"
                            );
                            ipc_endpoint_dirs.push(socket_dir.to_path_buf());
                        }
                    }
                }
                if let Some(out_dir) = prepared_request_capture_output_dir(&cmd, capture_wrapped)? {
                    extended_mount_rw.push(out_dir);
                }

                // M6: the append-only channel a sandboxed sub-session reaches
                // its supervisor through.
                //
                // `AH_NOTIFY_SESSION_ID` and `AH_SUPERVISOR_DAEMON_DB_PATH`
                // reach a child that inherits an environment and **not** one
                // this function launches, because
                // `build_sandbox_process_environment` admits only
                // `SANDBOX_RUNTIME_PARENT_ENV_VARS`. Widening that list would
                // hand an untrusted process the supervisor's whole ledger by
                // name, and in `--mode static` the write to it is
                // default-denied anyway. So this process — which is outside the
                // sandbox, still holds the supervisor's coordinates, and lives
                // exactly as long as the launch — binds an endpoint that can do
                // one thing, and the socket's private directory is carried
                // read-only in the way the task-manager socket's is just above.
                //
                // The pair is read from this process's environment rather than
                // threaded from `run()`'s start because neither name is in
                // `INTERNAL_ENV_VARS`, which
                // `the_supervisor_channel_survives_the_internal_env_scrub`
                // pins.
                let supervisor_notify_endpoint = self.bind_supervisor_notify_endpoint(&config);
                // THE FORK CAPABILITY, forwarded or — failing that — bound
                // here (agentic-UX M10).
                //
                // `agent_launchers::run_with_recording` is the primary host: it
                // generated the session id, still holds the daemon's
                // coordinates, and awaits the recorded child. When its endpoint
                // reached this process it is **forwarded** rather than replaced,
                // because it is scoped to the same session and two capabilities
                // where one is wanted is two things to reason about.
                //
                // This arm binds one of its own only when nothing arrived, and
                // it is the right arm to do that in for three reasons that have
                // to hold together: `self.session_id` is the agent's own (clap
                // filled it before the scrub), the local-sandbox arm spawns and
                // waits and returns normally so its host outlives the agent,
                // and the agent is this process's own child so there is no
                // question of handing it an endpoint scoped to someone else's
                // session. M6's notification endpoint is bound in this arm for
                // the second of those reasons.
                //
                // What was tried and measured wrong: binding at the scrub, where
                // the socket existed and `connect` answered `Connection
                // refused` because the foreground launch path `exec`s — the
                // comment on `extras_teardown_guard` says "the foreground
                // exec/exit paths never unwind", so the listener was gone before
                // the agent could reach it. That is also why a session the
                // **daemon** launches — every forked child — gets no capability
                // at all: `ah agent record` is its agent's parent but holds no
                // coordinates, and this arm is not the one such a launch takes.
                // Filed as
                // `issues/2026-10-06-a-sessions-fork-capability-does-not-reach-every-launch-path.org`,
                // and refused loudly in the meantime —
                // `SessionForkRequest::session_id` makes a mismatch a refusal
                // naming both sessions.
                //
                // That the re-add below carries this across the sandbox
                // boundary is measured, from the stand-in agent's own recorded
                // environment, by `session_forks_itself.rs`'s
                // `test_a_sandboxed_launch_delivers_its_fork_endpoint_across_the_boundary`
                // — which asserts the agent's PID namespace differs from the
                // test's first, because a `--sandbox` launch that fell through
                // to the plain spawn would make it a second copy of the
                // unsandboxed cell. Deleting the re-add kills it.
                //
                // The endpoint directories below are carried into the
                // sandbox: every posture hides the host's session runtime
                // directory (`$XDG_RUNTIME_DIR`, where these sockets live by
                // default) and mounts a private `/tmp` (the fallback when
                // `XDG_RUNTIME_DIR` is unset), and the sandbox clones each
                // endpoint directory across those covering mounts, then seals
                // it read-only. A fixture that repoints `AH_SOCKET_DIR` to
                // isolate its own daemon puts the socket outside both, so the
                // carrying is not what `session_forks_itself.rs` measures.
                let session_fork_endpoint = if inherited_session_fork_socket.is_some() {
                    // Already have one from the launcher that owns this launch.
                    // Forwarded rather than replaced: it is scoped to the same
                    // session and binding a second would be two capabilities
                    // where one is wanted.
                    None
                } else {
                    self.session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .or_else(|| {
                            tracing::warn!(
                                "this sandboxed launch has no session id of its own, so no session \
                             fork endpoint was bound"
                            );
                            None
                        })
                        .and_then(|session_id| {
                            crate::session_fork::SessionForkEndpoint::bind(
                            crate::session_fork::SessionForkScope::from_pid_file(
                                session_id.to_string(),
                                session_fork_pid_file.clone(),
                                ah_rest_client::AuthConfig::default(),
                            ),
                        )
                        .map_err(|error| {
                            tracing::warn!(
                                session_id = %session_id,
                                "could not bind the session fork endpoint, so this agent cannot \
                                 fork itself: {error:#}"
                            );
                        })
                        .ok()
                        })
                };
                let session_fork_socket = session_fork_endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.socket_path().to_path_buf())
                    .or_else(|| inherited_session_fork_socket.clone());
                if let Some(endpoint) = supervisor_notify_endpoint.as_ref() {
                    tracing::info!(
                        socket_dir = %endpoint.socket_dir().display(),
                        "Linux sandbox: carrying the supervisor notification endpoint's \
                         directory read-only"
                    );
                    ipc_endpoint_dirs.push(endpoint.socket_dir().to_path_buf());
                }
                // The notification hook's drain endpoint, bound before the
                // hook was installed (see where `session_binding` is computed).
                // Without its directory the hook inside cannot connect, falls
                // back to the database, and in a static posture that write is
                // denied.
                let drain_dir = notification_drain_endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.socket_dir().to_path_buf())
                    .or_else(|| {
                        inherited_drain_socket
                            .as_deref()
                            .and_then(Path::parent)
                            .map(Path::to_path_buf)
                    });
                if let Some(drain_dir) = drain_dir {
                    tracing::info!(
                        socket_dir = %drain_dir.display(),
                        "Linux sandbox: carrying the notification drain endpoint's directory \
                         read-only"
                    );
                    ipc_endpoint_dirs.push(drain_dir);
                }
                // The Active Proxy note's endpoint (M5), for the
                // transparent-capture proxy running in here with the agent.
                let proxy_drain_dir = proxy_note_drain_endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.socket_dir().to_path_buf())
                    .or_else(|| {
                        inherited_proxy_drain_socket
                            .as_deref()
                            .and_then(Path::parent)
                            .map(Path::to_path_buf)
                    });
                if let Some(proxy_drain_dir) = proxy_drain_dir {
                    tracing::info!(
                        socket_dir = %proxy_drain_dir.display(),
                        "Linux sandbox: carrying the proxy note's drain endpoint directory \
                         read-only"
                    );
                    ipc_endpoint_dirs.push(proxy_drain_dir);
                }
                // The session's own monitor's endpoint (M5): without its
                // directory the monitor inside cannot record, and the note
                // would deliver what it streams.
                let monitor_dir = monitor_drain_endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.socket_dir().to_path_buf())
                    .or_else(|| {
                        monitor_socket.as_deref().and_then(Path::parent).map(Path::to_path_buf)
                    });
                if let Some(monitor_dir) = monitor_dir {
                    tracing::info!(
                        socket_dir = %monitor_dir.display(),
                        "Linux sandbox: carrying the session monitor endpoint's directory \
                         read-only"
                    );
                    ipc_endpoint_dirs.push(monitor_dir);
                }
                if let Some(socket) = session_fork_socket.as_ref() {
                    if let Some(dir) = socket.parent() {
                        tracing::info!(
                            socket_dir = %dir.display(),
                            "Linux sandbox: carrying the session fork endpoint's directory \
                             read-only"
                        );
                        ipc_endpoint_dirs.push(dir.to_path_buf());
                    }
                }
                // Inside a path-preserving branch view, the branch's working
                // copy stays visible at its provider path as well. A clone
                // lives under the host `/tmp`, which the sandbox replaces, and a
                // launcher the agent starts confirms it is inside the branch by
                // comparing the two paths (`branch_context::view_presence`) —
                // without this it could only refuse.
                extended_mount_rw.extend(crate::branch_context::provider_path_to_keep_visible());
                // The AH-managed agent home (`config.home_dir`, under
                // `AH_HOME/agents/<agent>`) is a launch input: it holds the
                // agent's seeded configuration and credentials and the prompt
                // hand-off file its stdin is redirected from. An `AH_HOME`
                // under `/tmp` puts it under the sandbox's private `/tmp`,
                // where it would not exist for the agent: the prompt
                // redirect then fails before the agent starts.
                // Binding it carries it across that tmpfs; elsewhere it is a
                // self-bind of a directory the dynamic posture already lets the
                // agent write, as the macOS arm grants it. A host-home launch
                // runs against the caller's real home, which is not ours to
                // bind.
                if self.home_isolation.enabled() && config.home_dir.is_dir() {
                    tracing::info!(
                        home_dir = %config.home_dir.display(),
                        "Linux sandbox: binding the managed agent home read-write"
                    );
                    extended_mount_rw.push(config.home_dir.clone());
                }

                let allow_vms = self.allow_vms.unwrap_or(true) || self.allow_kvm == Some(true);
                let allow_kvm = self.allow_kvm.unwrap_or_else(|| {
                    if allow_vms {
                        default_allow_kvm()
                    } else {
                        false
                    }
                });

                let delegated_cgroup_root = delegated_cgroup_root.ok_or_else(|| {
                    anyhow::anyhow!(
                        "Linux local sandbox reached construction without a delegated cgroup root"
                    )
                })?;
                // The entire workspace is writable, with the same boundary in
                // static and dynamic posture; Git pointers cannot enlarge it.
                let workspace_provider = prepared_workspace
                    .as_ref()
                    .or(handed_over_workspace.as_ref())
                    .filter(|workspace| {
                        workspace.working_copy != ah_fs_snapshots::WorkingCopyMode::InPlace
                    })
                    .map(|workspace| workspace.provider.clone());
                extended_mount_rw.extend(crate::sandbox::live_git_binds(
                    &config.working_dir,
                    workspace_provider.as_ref(),
                ));
                // SDS7: a directory data source granted read-write is a writable
                // area; the read-only ones and the hidden ones are passed below.
                extended_mount_rw.extend(self.directory_exposure.read_write.iter().cloned());

                // M-S4 (a)+(b): the safety preflight measures this sandbox
                // from inside it, before the agent starts, and its probe
                // writes a transient report that the host then reads. That
                // report needs a directory writable INSIDE the sandbox, so it
                // is bound here, before the mount plan is fixed.
                //
                // It is NOT the session's state directory and must not be:
                // the state directory holds the verdicts the gate reads, and
                // `specs/Agent-Safety-Prompts.md` § "Who may write the
                // evidence" rests on the agent not being able to write those.
                // This directory holds only the probe's own transient report,
                // which the host consumes before the agent exists.
                //
                // Both are `None` on every launch that has not asked for
                // this, and then no preflight runs and no record is written —
                // which is exactly today's behaviour, and the gate parks.
                let safety_preflight = self
                    .session_state_dir
                    .clone()
                    .filter(|_| self.sandbox_mode == crate::sandbox::SandboxModeArg::Static)
                    .and_then(|state_dir| {
                        let scratch = ah_managed_state_root()
                            .ok()?
                            .join("safety-preflight")
                            .join(self.session_id.as_deref().unwrap_or("session"));
                        Some((state_dir, scratch))
                    });
                if let Some((_, scratch)) = &safety_preflight {
                    extended_mount_rw.push(scratch.clone());
                }
                // `--read-only-workspace`: the workspace joins the paths bound
                // read-only onto themselves. Those binds are sealed after the
                // writable areas are re-opened, so the workspace's own
                // read-write bind does not re-open it, while `--mount-rw`
                // paths outside it stay writable.
                let read_only_paths = sandbox_read_only_paths(
                    &self.directory_exposure.read_only,
                    self.read_only_workspace.then_some(config.working_dir.as_path()),
                    &self.mount_ro,
                );

                let mut sandbox = crate::sandbox::create_sandbox_from_args_with_cgroup_root(
                    extras_effective_allow_network,
                    self.allow_containers.unwrap_or(true),
                    allow_kvm,
                    self.seccomp.unwrap_or(false),
                    self.seccomp_debug.unwrap_or(false),
                    &extended_mount_rw,
                    &self.overlay,
                    Some(&config.working_dir),
                    &ipc_endpoint_dirs,
                    &self.directory_exposure.hidden,
                    &read_only_paths,
                    &self.blacklist,
                    delegated_cgroup_root,
                    self.sandbox_mode.into(),
                    agent_harbor_daemon_dir.as_deref(),
                )?
                // The agent's sandbox never outlives this launcher, even when
                // it is `SIGKILL`ed: the setup helper and the PID-namespace
                // init die with it, and the init's death kills the whole
                // namespace. Signals stay this launcher's own to handle.
                .dying_with_launcher();

                tracing::debug!("Linux sandbox: sandbox configuration created successfully");

                let program = cmd.as_std().get_program().to_string_lossy().to_string();
                let args: Vec<String> =
                    cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();
                let mut full_cmd = vec![program.clone()];
                full_cmd.extend(args.clone());
                tracing::info!(
                    "Linux sandbox: prepared command: {} {}",
                    program,
                    ah_domain_types::redact_cli_args_for_diagnostics(&args).join(" ")
                );

                // Build a complete, bounded environment for the untrusted
                // process. Agent-adapter entries override the runtime
                // allowlist; bulk Nix/direnv build metadata and unrelated
                // supervisor credentials are deliberately absent.
                let mut command_environment: Vec<(String, Option<String>)> = cmd
                    .as_std()
                    .get_envs()
                    .map(|(key, value)| {
                        (
                            key.to_string_lossy().into_owned(),
                            value.map(|value| value.to_string_lossy().into_owned()),
                        )
                    })
                    .collect();
                command_environment.push((
                    "PWD".to_string(),
                    Some(config.working_dir.to_string_lossy().into_owned()),
                ));
                let mut env_vars = build_sandbox_process_environment(
                    std::env::vars_os().map(|(key, value)| {
                        (
                            key.to_string_lossy().into_owned(),
                            value.to_string_lossy().into_owned(),
                        )
                    }),
                    command_environment,
                );

                // Propagate critical environment variables from parent process.
                // These are set by `ah agent record` to enable event forwarding from
                // sandboxed processes back to the task manager socket.
                // Without these, the sandboxed agent cannot communicate events.
                //
                // NOTE: We read from the clap-captured struct fields (`self.task_manager_socket`,
                // `self.session_id`) instead of `std::env::var()` because `scrub_internal_env_vars()`
                // has already removed these env vars earlier in `run()` to prevent leakage to
                // grandchild processes. The struct fields were populated by clap from env/CLI
                // args before scrubbing, so they hold the correct values.
                if let Some(ref socket_path) = self.task_manager_socket {
                    let socket_str = socket_path.to_string_lossy().to_string();
                    tracing::info!(
                        socket_path = %socket_str,
                        "Linux sandbox: propagating AH_TASK_MANAGER_SOCKET to sandboxed process"
                    );
                    env_vars.retain(|(key, _)| key != "AH_TASK_MANAGER_SOCKET");
                    env_vars.push(("AH_TASK_MANAGER_SOCKET".to_string(), socket_str));
                }
                if let Some(ref session_id) = self.session_id {
                    env_vars.retain(|(key, _)| key != "AH_SESSION_ID");
                    env_vars.push(("AH_SESSION_ID".to_string(), session_id.clone()));
                }
                // The endpoint bound for *this* launch, re-added after the
                // allowlist for the same reason `AH_SESSION_ID` is: a value
                // inherited from an enclosing launch would name a socket scoped
                // to a different sub-session, so the allowlist dropping it and
                // this line replacing it is the behaviour that is wanted.
                // Without this line the sandboxed agent has no route to its
                // supervisor at all, because the supervisor pair is dropped too
                // — which is the defect
                // issue `2026-10-04-the-supervisor-channel-does-not-cross-the-sandbox-env-allowlist`, fixed in `2424814000`
                // recorded.
                env_vars.retain(|(key, _)| {
                    key != crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET
                });
                if let Some(endpoint) = supervisor_notify_endpoint.as_ref() {
                    env_vars.push((
                        crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET.to_string(),
                        endpoint.socket_path().to_string_lossy().into_owned(),
                    ));
                }
                // The fork endpoint, re-added after the allowlist. It is not
                // on `SANDBOX_RUNTIME_PARENT_ENV_VARS`, so without this line a
                // sandboxed agent — which is what `ah claude`, `ah codex` and
                // `ah review` launch by default — has no route to its own
                // timeline at all, which is the measured defect
                // `crate::session_fork` records. THIS is the line
                // `session_forks_itself.rs`'s sandboxed cell kills; carrying
                // the endpoint's directory above is the other half (see its
                // own comment).
                env_vars.retain(|(key, _)| key != crate::session_fork::ENV_SESSION_FORK_SOCKET);
                if let Some(socket) = session_fork_socket.as_ref() {
                    env_vars.push((
                        crate::session_fork::ENV_SESSION_FORK_SOCKET.to_string(),
                        socket.to_string_lossy().into_owned(),
                    ));
                }

                let allow_network = extras_effective_allow_network;

                // EG1 production launch wiring: when the egress broker is armed
                // for this session, thread the resolver control channel into the
                // sandbox. `wire_resolver_control` binds the broker end into the
                // grant sink (so an approval opens egress live) and hands us the
                // resolver end fd, which `ProcessConfig::resolver_control_fd`
                // inherits into the in-netns filtering resolver (the guest never
                // holds it). Its presence also forces the deny-by-default dynamic
                // egress path so a grant has a resolver to widen. Unwired sessions
                // (the knob off, or a non-Linux/non-sandbox branch) stay
                // fail-closed — a grant reports it could not open egress rather
                // than falsely claiming it did.
                let resolver_control_fd =
                    _sudo_broker_guard.as_ref().and_then(|g| match g.wire_resolver_control() {
                        Ok(fd) => fd,
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "egress broker: failed to wire resolver control channel; grants \
                                 will fail closed"
                            );
                            None
                        }
                    });

                // EG3: a network-isolated agent still requires its model endpoint.
                // Give the namespace a slirp uplink guarded by the existing
                // deny-by-default firewall, admitting the LLM endpoint while all
                // other agent/tool traffic stays blocked. A third-party Extra or
                // runtime domain broker activates the same firewall for an
                // otherwise open-network launch.
                // An ACP launch runs a concrete agent behind its adapter; its
                // default endpoint is that agent's, not the generic `Acp`
                // fallback (which would allowlist OpenRouter and leave e.g.
                // `claude-code-acp` unable to resolve api.anthropic.com).
                let egress_agent =
                    egress_agent_software(agent_software, self.acp_agent_cmd.as_deref());
                // Remote LLM proxy: the relay runs in here with the agent, and
                // the proxy is where every LLM request goes, so it — not the
                // provider — is the LLM endpoint the allowlist admits: the
                // address the relay was told to dial when the relay command
                // was prepared above (decision Q93).
                let remote_route = self
                    .remote_llm_proxy
                    .as_ref()
                    .map(super::remote_llm_proxy::RemoteLlmProxyLaunch::linux_sandbox_route)
                    .transpose()?;
                let llm_egress_hosts = match &remote_route {
                    Some(route) => route.egress_hosts.clone(),
                    None => llm_endpoint_egress_hosts(
                        config.api_server.as_deref(),
                        &env_vars,
                        egress_agent,
                    ),
                };
                let egress_firewall_requested = !allow_network
                    || resolver_control_fd.is_some()
                    || !extras_egress_allowlist_hosts.is_empty();
                if egress_firewall_requested && llm_egress_hosts.is_empty() {
                    // Fail closed loudly: we could not determine where the agent's
                    // LLM lives, so the planner leaves a restricted namespace
                    // without an uplink unless another enforceable destination or
                    // the runtime broker is present.
                    tracing::warn!(
                        "egress firewall active but the agent's LLM endpoint host could not be \
                         determined; the sandboxed agent may be unable to reach its model"
                    );
                }
                // The proxy's address is admitted for the proxy's port only,
                // not every service of its host (Q93); an unrestricted
                // launch (`--allow-network`, no firewall) is not narrowed.
                let egress_port_restrictions = match &remote_route {
                    Some(route) if egress_firewall_requested => {
                        route.egress_port_restrictions.clone()
                    }
                    _ => Vec::new(),
                };
                let mut host_loopback_ports = match remote_route {
                    Some(route) => route.host_loopback_ports,
                    None => {
                        llm_endpoint_host_loopback_ports(config.api_server.as_deref(), &env_vars)
                    }
                };
                let egress_plan = sandbox_egress_plan(
                    allow_network,
                    resolver_control_fd.is_some(),
                    &extras_egress_allowlist_hosts,
                    &llm_egress_hosts,
                );
                if egress_firewall_requested {
                    tracing::info!(
                        llm_hosts = ?llm_egress_hosts,
                        extra_hosts = ?extras_egress_allowlist_hosts,
                        allowlist_hosts = ?egress_plan.allowlist_hosts,
                        allowlist_ips = ?egress_plan.allowlist_ips,
                        "EG3: base egress allowlist seeded with the agent's LLM endpoint"
                    );
                }
                // SDS5: the session's capability token crosses the env
                // allowlist explicitly, as `AH_SESSION_ID` does; the daemon's
                // token-only session listener is reachable only through the
                // slirp uplink, as a per-port exception. The main REST port
                // never is (its other routes take the tenant-zero path).
                let daemon_access = sandbox_daemon_session_access(
                    ah_proc_contain::server_secrets::var(
                        ah_rest_server::data_auth::SESSION_TOKEN_ENV,
                    )
                    .ok()
                    .as_deref(),
                    std::env::var(ah_rest_server::data_auth::SESSION_URL_ENV).ok().as_deref(),
                    egress_plan.allow_internet,
                );
                env_vars.retain(|(key, _)| {
                    key != ah_rest_server::data_auth::SESSION_TOKEN_ENV
                        && key != ah_rest_server::data_auth::SESSION_URL_ENV
                });
                env_vars.extend(daemon_access.env);
                if let Some(port) = daemon_access.host_loopback_port {
                    if !host_loopback_ports.contains(&port) {
                        host_loopback_ports.push(port);
                    }
                }
                // SDS10: the session's endpoint brokers run on the host's
                // loopback; each broker's port is a per-port exception through
                // the slirp uplink and its secret-free URL is rewritten to the
                // slirp host address. No other host port opens.
                let endpoint_access = super::endpoint_access::sandbox_endpoint_access(
                    std::env::vars(),
                    egress_plan.allow_internet.then_some(sandbox_core::SLIRP_HOST_ADDR),
                );
                env_vars.retain(|(key, _)| !super::endpoint_access::is_endpoint_url_variable(key));
                for (variable, reason) in &endpoint_access.dropped {
                    tracing::warn!(
                        %variable,
                        reason,
                        "an authenticated endpoint is not reachable from this sandbox"
                    );
                }
                env_vars.extend(endpoint_access.env);
                for port in endpoint_access.host_loopback_ports {
                    if !host_loopback_ports.contains(&port) {
                        host_loopback_ports.push(port);
                    }
                }
                // Department SaaS Connectors M7d: the session's connector
                // egress broker listens on the host's loopback, and the
                // connectors' servers were given its address through the
                // uplink (`start_connector_broker`). Its port is this
                // session's exception alone, so another session's sandbox
                // cannot reach it; its proxy secret keeps every other local
                // process out. The SaaS hosts themselves are not added to
                // any allowlist (decision X): a direct call carries only the
                // placeholder.
                if let Some(port) = connector_broker_port {
                    if egress_plan.allow_internet {
                        if !host_loopback_ports.contains(&port) {
                            host_loopback_ports.push(port);
                        }
                    } else {
                        tracing::warn!(
                            port,
                            "the sandbox has no network uplink, so its connectors cannot reach \
                             the session's egress broker"
                        );
                    }
                }
                // Account Limits AL2c: the capture wrapper's limit-ingest
                // listener crosses the sandbox the same way, as a per-port
                // exception through the slirp uplink; the daemon database
                // stays hidden.
                if let Some(port) =
                    carry_limit_ingest_into_sandbox(&mut env_vars, egress_plan.allow_internet)
                {
                    if !host_loopback_ports.contains(&port) {
                        host_loopback_ports.push(port);
                    }
                }
                // Taken now, while the plan is whole: its allowlists are moved
                // into the process config below.
                let failure_context = sandbox_agent_execution_context(&egress_plan);

                let process_config = ProcessConfig {
                    command: full_cmd,
                    working_dir: Some(config.working_dir.to_string_lossy().to_string()),
                    env: env_vars,
                    tmpfs_size: None,    // Use default tmpfs size for /tmp isolation
                    net_isolation: true, // Network isolation enabled by default
                    // Restricted sessions also use slirp, but only when an
                    // enforceable deny-by-default LLM/broker policy is present.
                    allow_internet: egress_plan.allow_internet,
                    agentharborfs_overlay: None, // AgentHarborFS bind-mount not configured for agent start
                    agentharborfs_interpose_runtime_dir: None,
                    allow_containers: false, // Container workloads not configured for agent start
                    init_files: vec![],
                    // IP-literal endpoints cannot populate the DNS-informed
                    // dynamic sets, so the egress planner routes them through
                    // the static launch-time allowlist.
                    egress_allowlist_ips: egress_plan.allowlist_ips,
                    // EX8b/EG3: deny-by-default DNS-informed dynamic per-host
                    // egress allowlist. Assembled above from any third-party-Extra
                    // declared MCP hosts PLUS — whenever the egress firewall is
                    // active — the agent's own LLM endpoint host (EG3), so the
                    // sandboxed agent can always reach its model. Empty when the
                    // firewall is inactive. When set, the sandbox installs the
                    // dynamic-set nftables `output` chain + an in-netns filtering
                    // DNS resolver that admits only these hosts' resolved IPs
                    // (tracking CDN rotation on every re-resolution).
                    egress_allowlist_hosts: egress_plan.allowlist_hosts,
                    dns_upstream: None,
                    dns_min_ttl_secs: None,
                    resolver_control_fd,
                };

                // M-S4 (a)+(b): measure this sandbox from inside it, with the
                // agent's own final environment, before the agent runs in it.
                if let Some((state_dir, scratch)) = &safety_preflight {
                    let host_home =
                        ah_core::resolve_real_user_home().unwrap_or_else(|| PathBuf::from("/"));
                    let shell = PathBuf::from(
                        process_config
                            .env
                            .iter()
                            .find(|(key, _)| key == "SHELL")
                            .map(|(_, value)| value.clone())
                            .filter(|shell| Path::new(shell).is_absolute())
                            .unwrap_or_else(|| "/bin/sh".to_string()),
                    );
                    sandbox = record_safety_preflight(
                        sandbox,
                        &process_config,
                        state_dir,
                        scratch,
                        &host_home,
                        &shell,
                    )
                    .await;
                }

                sandbox = sandbox
                    .with_process_config(process_config)
                    .with_process_environment_policy(ProcessEnvironmentPolicy::Clear)
                    .with_host_loopback_ports(host_loopback_ports)
                    .with_egress_port_restrictions(egress_port_restrictions);

                tracing::info!(
                    "Linux sandbox: starting sandboxed process execution (network_isolated={}, working_dir={:?})",
                    !allow_network,
                    config.working_dir
                );

                let observation =
                    self.session_id.as_ref().zip(report_store.as_ref()).map(|(id, dir)| {
                        crate::session_settle::sandbox_workload_observer(dir.clone(), id.clone())
                    });
                let observed_execution = observation.as_ref().zip(self.session_id.as_ref()).map(
                    |((observer, _), id)| {
                        (("AH_SESSION_ID".to_string(), id.clone()), observer.clone())
                    },
                );
                launch_preparation.handoff();
                let exec_result = sandbox.exec_process_observed(observed_execution).await;
                if exec_result.is_err() {
                    if let Some(((_, started), id)) =
                        observation.as_ref().zip(self.session_id.as_ref())
                    {
                        if !started.load(std::sync::atomic::Ordering::SeqCst) {
                            if let Some(dir) = &report_store {
                                crate::session_settle::observe_agent_not_started(dir, id);
                            }
                        }
                    }
                }

                tracing::debug!(
                    "Linux sandbox: exec_process completed with result: {:?}",
                    exec_result.is_ok()
                );

                if let Err(err) = sandbox.stop() {
                    tracing::warn!(error = %err, "Sandbox stop cleanup encountered an error");
                }

                if let Err(err) = sandbox.cleanup().await {
                    tracing::warn!(error = %err, "Sandbox filesystem cleanup encountered an error");
                }

                // Clean up the prepared workspace after sandbox execution completes
                let workspace_cleanup = match prepared_workspace {
                    Some(workspace) => cleanup_prepared_workspace(&workspace).await,
                    None => Ok(()),
                };

                self.prune_agent_home_session_artifacts_after_supervised_run(
                    agent_software,
                    &config.home_dir,
                )
                .await;

                let exec_result = exec_result.with_context(|| failure_context);
                combine_agent_execution_and_workspace_cleanup(exec_result, workspace_cleanup)
            }

            #[cfg(target_os = "windows")]
            {
                // Windows sandbox: run the agent inside a Job Object container.
                // This mirrors the macOS/Linux paths by using prepare_launch() to
                // obtain the full command and environment, then delegating to the
                // Windows sandbox launcher instead of exec'ing directly.

                // Remote mode: the relay runs in the job object with the
                // interpose shim, whose network policy without
                // --allow-network admits the loopback only (decision Q97).
                // Refuse before the relay command is prepared.
                if self.remote_llm_proxy.is_some() {
                    if let Some(refusal) = super::remote_llm_proxy::windows_job_object_refusal(
                        true,
                        extras_effective_allow_network,
                    ) {
                        anyhow::bail!(refusal);
                    }
                }

                tracing::debug!("Windows sandbox: preparing agent launch command");
                let (cmd, _, _shield_secrets_file) = self
                    .prepare_agent_command_with_optional_request_capture(
                        agent.as_ref(),
                        agent_software,
                        config.clone(),
                    )
                    .await?;

                // Extract program and args
                let program = cmd.as_std().get_program().to_string_lossy().to_string();
                let args: Vec<String> =
                    cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

                let mut full_cmd = vec![program.clone()];
                full_cmd.extend(args.clone());
                tracing::info!(
                    "Windows sandbox: prepared command: {} {}",
                    program,
                    ah_domain_types::redact_cli_args_for_diagnostics(&args).join(" ")
                );

                // Build environment block: start from current process env, then
                // overlay any env vars set by prepare_launch().
                let mut env_vars: Vec<(String, String)> = std::env::vars().collect();
                for (key, val) in cmd.as_std().get_envs() {
                    let key_str = key.to_string_lossy().to_string();
                    if let Some(val_str) = val {
                        // Remove any existing entry with the same key (case-insensitive on Windows)
                        env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case(&key_str));
                        env_vars.push((key_str, val_str.to_string_lossy().to_string()));
                    } else {
                        // Variable was explicitly removed
                        env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case(&key_str));
                    }
                }

                // Propagate critical internal env vars from parent (same as Linux path).
                // These may have been scrubbed from the process env earlier by
                // scrub_internal_env_vars(), so read from the clap-captured fields.
                if let Some(ref socket_path) = self.task_manager_socket {
                    let socket_str = socket_path.to_string_lossy().to_string();
                    tracing::info!(
                        socket_path = %socket_str,
                        "Windows sandbox: propagating AH_TASK_MANAGER_SOCKET to sandboxed process"
                    );
                    env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case("AH_TASK_MANAGER_SOCKET"));
                    env_vars.push(("AH_TASK_MANAGER_SOCKET".to_string(), socket_str));
                }
                if let Some(ref session_id) = self.session_id {
                    env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case("AH_SESSION_ID"));
                    env_vars.push(("AH_SESSION_ID".to_string(), session_id.clone()));
                }

                // ── Network isolation for the whole session tree ──────────
                //
                // `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §6
                // requires the session get "no network capability unless
                // `--allow-network` is set", and §7.1 makes that the default
                // posture rather than an opt-in. §3/§4 name the Detours-based
                // interpose DLL as the primary enforcement mechanism for
                // filesystem, network and process APIs; the kernel-enforced
                // alternative in §18 (WFP filters keyed to a per-session
                // AppContainer SID) needs a privileged service that does not
                // exist yet — `ah_sandbox_windows::wfp::WfpRuleSet::install`
                // still returns `NotImplemented`.
                //
                // Injecting here — at the session boundary, rather than around
                // each terminal command — is what makes the guarantee hold:
                // the shim's `CreateProcessW` hook re-injects itself into every
                // descendant, so the agent, the shell it spawns and any helper
                // those spawn (e.g. `python3`, `curl`) all inherit the policy.
                //
                // The policy is `loopback_only` rather than `block_all` because
                // the sandboxed agent must still reach the loopback LLM proxy
                // (`--llm-api http://127.0.0.1:<port>`); §7.2 covers loopback
                // semantics separately from egress.
                //
                // This closes TODO(agent-harbor#windows-egress-posture): the
                // trust-tier posture computed above now reaches the Windows
                // sandbox instead of being dropped.
                let allow_network = extras_effective_allow_network;
                let sandbox_shim = crate::sandbox::find_sandbox_interpose_shim();

                // Launcher stubs (every `scoop` shim is a 32-bit `PE32`) cannot
                // take a 64-bit shim, and would then spawn the real agent
                // unhooked. Start the stub's target directly so the whole tree
                // stays injectable. No-op when the program is not a stub.
                if let Some((stub, target)) =
                    crate::sandbox::resolve_unhookable_launcher_stub(&mut full_cmd)
                {
                    tracing::info!(
                        target: "ah::sandbox::network",
                        stub = %stub,
                        resolved = %target,
                        "Windows sandbox: resolved launcher stub to its target so the \
                         interpose shim can be injected"
                    );
                }

                // A shim on disk is not enough: it must actually be loadable
                // into the child. Windows refuses to load a DLL into a process
                // of a different bitness, and the injection failure is SILENT —
                // the child just starts unhooked. Detect that before launching
                // so an unenforceable policy never masquerades as an enforced
                // one.
                let injection_blocker = full_cmd
                    .first()
                    .and_then(|program| crate::sandbox::sandbox_shim_injection_blocker(program));

                let interpose_dlls: Vec<std::path::PathBuf> = match sandbox_shim {
                    _ if injection_blocker.is_some() && !allow_network => {
                        let reason = injection_blocker.unwrap_or_default();
                        return Err(anyhow::anyhow!(
                            "network isolation is required for this session (--allow-network \
                             is false) but it cannot be enforced: {reason}\n\
                             Refusing to launch: proceeding would claim an isolation property \
                             the sandbox does not enforce.\n\
                             Workarounds: invoke the agent's real executable directly instead \
                             of a launcher stub, or pass --allow-network true to run without \
                             network isolation."
                        ));
                    }
                    Some(_) if injection_blocker.is_some() => {
                        // `--allow-network true`: there is no policy to
                        // enforce, so an un-injectable child is harmless.
                        tracing::debug!(
                            target: "ah::sandbox::network",
                            reason = %injection_blocker.unwrap_or_default(),
                            "Windows sandbox: skipping shim injection; --allow-network is true"
                        );
                        Vec::new()
                    }
                    Some(shim) => {
                        tracing::info!(
                            target: "ah::sandbox::network",
                            shim = %shim.display(),
                            allow_network = allow_network,
                            "Windows sandbox: injecting interpose shim to enforce network policy"
                        );

                        // An EMPTY `AH_SANDBOX_OVERLAY_DRIVE` is the shim's
                        // documented "sandboxed, but no filesystem
                        // redirection" mode: it is the variable
                        // `SandboxConfig::from_env` keys "am I sandboxed?" on,
                        // and leaving it empty brings up the network and
                        // process hooks while the path rewriter stays
                        // uninitialised (filesystem isolation on this path is
                        // owned by the workspace provider).
                        for key in [
                            "AH_SANDBOX_OVERLAY_DRIVE",
                            "AH_SANDBOX_NET_POLICY",
                            "AH_SANDBOX_SESSION_ID",
                        ] {
                            env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
                        }
                        env_vars.push(("AH_SANDBOX_OVERLAY_DRIVE".to_string(), String::new()));
                        env_vars.push((
                            "AH_SANDBOX_NET_POLICY".to_string(),
                            if allow_network {
                                "allow_all"
                            } else {
                                "loopback_only"
                            }
                            .to_string(),
                        ));
                        if let Some(ref session_id) = self.session_id {
                            env_vars
                                .push(("AH_SANDBOX_SESSION_ID".to_string(), session_id.clone()));
                        }

                        vec![shim]
                    }
                    None if !allow_network => {
                        // Network isolation was requested and cannot be
                        // enforced. Running anyway would advertise an
                        // isolation property the sandbox does not provide,
                        // which is a security hole rather than a degraded
                        // mode — so fail loud, exactly as the AgentHarborFS
                        // interpose path does when its shim is missing.
                        return Err(anyhow::anyhow!(
                            "network isolation is required for this session (--allow-network \
                             is false) but the sandbox interpose shim \
                             `ah_sandbox_interpose_shim.dll` was not found in target/release \
                             or target/debug, so outbound network access CANNOT be blocked.\n\
                             Refusing to launch: proceeding would claim an isolation property \
                             the sandbox does not enforce.\n\
                             Build it with: cargo build --release -p ah-sandbox-interpose-shim\n\
                             Or pass --allow-network true to run without network isolation."
                        ));
                    }
                    None => {
                        tracing::debug!(
                            target: "ah::sandbox::network",
                            "Windows sandbox: interpose shim not found; --allow-network is \
                             true so there is no network policy to enforce"
                        );
                        Vec::new()
                    }
                };

                tracing::info!(
                    "Windows sandbox: starting sandboxed process execution (working_dir={:?})",
                    config.working_dir
                );

                let interpose_dll_refs: Vec<&std::path::Path> =
                    interpose_dlls.iter().map(|p| p.as_path()).collect();

                launch_preparation.handoff();
                let exit_code = ah_sandbox_windows::run_in_job_object_with_dlls(
                    &full_cmd,
                    &config.working_dir,
                    &env_vars,
                    &interpose_dll_refs,
                )
                .map_err(|e| anyhow::anyhow!("Windows sandbox failed: {e}"))?;

                // Clean up the prepared workspace after sandbox execution completes
                let workspace_cleanup = match prepared_workspace {
                    Some(workspace) => cleanup_prepared_workspace(&workspace).await,
                    None => Ok(()),
                };

                self.prune_agent_home_session_artifacts_after_supervised_run(
                    agent_software,
                    &config.home_dir,
                )
                .await;

                let execution = if exit_code == 0 {
                    tracing::info!("Windows sandbox: agent completed successfully");
                    Ok(())
                } else {
                    Err(anyhow::anyhow!(
                        "Sandboxed agent exited with code {exit_code}"
                    ))
                };
                combine_agent_execution_and_workspace_cleanup(execution, workspace_cleanup)
            }

            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
            {
                // FM-AREQ36, FM-AREQ37: this `exec` reaches no capture
                // wrapper, so a Manager-feed baseline would send its feed
                // turns to the model, and a normalized fork its own prefix.
                if let Some(flag) = self.required_proxy_stage_flag() {
                    anyhow::bail!(
                        "{flag} needs the capture proxy that runs the Manager's stage, which \
                         this platform's launch does not have"
                    );
                }
                tracing::warn!(
                    "Sandboxing is not supported on this platform. Running without sandbox."
                );
                agent.exec(config).await?;
                unreachable!("exec() should replace the current process")
            }
        } else {
            // When --with-desktop is set, we cannot use exec() because we need
            // the DesktopSessionLifecycle's Drop to run and clean up sway.
            // Instead, spawn the agent as a child process and wait for it.
            #[cfg(target_os = "linux")]
            if _desktop_lifecycle.is_some() {
                tracing::info!("Using spawn+wait path (desktop session requires cleanup on exit)");
                let agent_home_cleanup =
                    self.agent_home_session_cleanup_target(agent_software, &config.home_dir);
                let (mut command, _, shield_secrets_file) = self
                    .prepare_agent_command_with_optional_request_capture(
                        agent.as_ref(),
                        agent_software,
                        config,
                    )
                    .await?;
                // The desktop session's `envUnset` is never inherited.
                for name in &desktop_env_unset {
                    command.env_remove(name);
                }
                let mut wait = LaunchWait::prepare(self.adopted_session_row.as_ref()).await?;
                let mut child = wait.spawn(&mut command).await?;
                launch_preparation.handoff();
                let waited = wait.wait(&mut child).await?;
                // desktop_lifecycle drops here, killing sway
                drop(_desktop_lifecycle);
                // Clean up workspace if needed
                let workspace_cleanup = match prepared_workspace {
                    Some(workspace) => cleanup_prepared_workspace(&workspace).await,
                    None => Ok(()),
                };
                if let Some(home_dir) = agent_home_cleanup {
                    self.prune_agent_home_session_artifacts_after_supervised_run(
                        agent_software,
                        &home_dir,
                    )
                    .await;
                }
                Self::release_host_home_projections_of_this_process().await;
                // The child has exited; `process::exit` bypasses the Extras
                // teardown guard's `Drop`, so tear down explicitly now (mirroring
                // the agent-home cleanup above) — a foreground desktop launch
                // leaves no materialized Extra artifacts behind.
                if let Some(guard) = extras_teardown_guard.as_mut() {
                    guard.teardown_now();
                }
                // Both exits below skip every `Drop`, the secrets file's guard
                // among them (as on the main spawn-wait-exit path).
                crate::agent_launchers::remove_before_exit(shield_secrets_file);
                let cleaned = match workspace_cleanup {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::error!(%error, "workspace cleanup remains retryable");
                        false
                    }
                };
                // Nothing after `process::exit` settles the row this launch
                // registered (see `Self::adopted_session_row`).
                waited.settle(self.adopted_session_row.as_ref()).await;
                if !cleaned {
                    std::process::exit(1);
                }
                waited.exit()
            }

            // When running inside a recorder (socket inherited via env var),
            // re-inject the session ID so the ACP-client forwarder registers
            // with the correct session.  scrub_internal_env_vars() removed it
            // earlier to prevent leakage to grandchildren, but exec() replaces
            // this process so the var only reaches the immediate child.
            if self.task_manager_socket.is_some() {
                if let Some(ref session_id) = self.session_id {
                    std::env::set_var("AH_SESSION_ID", session_id);
                }
            }
            self.exec_agent_with_optional_request_capture(
                agent.as_ref(),
                agent_software,
                config,
                extras_teardown_guard.take(),
                prepared_workspace.filter(is_launch_owned_git_worktree),
            )
            .await?;
            unreachable!("exec() should replace the current process")
        }
    }

    /// Prepare a session with the LLM API proxy.
    ///
    /// Under a repository LLM policy (RAR3) the proxy session is confined to
    /// it: the provider the proxy routes the session's models to must be an
    /// allowed provider, static switching alternates are only permitted
    /// accounts, and the dynamic credential source carries the permitted
    /// account list so a mid-session reload cannot pick up an excluded one.
    async fn prepare_proxy_session(
        &self,
        proxy_url: &str,
        agent: &dyn AgentExecutor,
        agent_software: AgentSoftware,
        resolved_credentials: &ResolvedCredentials,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<String> {
        // Generate or use provided API key for session
        let session_api_key = self.llm_api_key.clone().unwrap_or_else(|| {
            // Generate a random API key for the session
            format!("sk-session-{}", uuid::Uuid::new_v4().simple())
        });

        let credential_materials = self
            .proxy_credential_materials(
                agent,
                agent_software,
                resolved_credentials,
                repo_llm_policy,
            )
            .await?;

        // Proxy model routing: every model mapping below routes to this one
        // provider, so it must be one the governed repositories allow.
        if let Some(policy) = repo_llm_policy {
            let provider = credential_materials.provider_kind.upstream_provider();
            if !policy.permits_provider(provider) {
                anyhow::bail!(
                    "{}: the LLM API proxy would route this session to {}, which the session's \
                     governed repositories [{}] do not allow (allowed providers: {})",
                    ah_credentials::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE,
                    credential_materials.provider_kind.name(),
                    policy.governed_repositories.join(", "),
                    policy.allowed_providers.join(", ")
                );
            }
        }

        let provider_name = credential_materials.provider_kind.name();
        let base_url = credential_materials.provider_kind.base_url();
        let model_mappings = Self::proxy_model_mappings(credential_materials.provider_kind);

        // ACS-M2, decision Q3: the base-URL proxy can send a subscription
        // login only under a forged client identity, so such a session runs
        // only under the cloaking opt-in, and is refused here, before the
        // proxy is asked for anything and before the agent starts.
        let cloaking = Self::base_url_cloaking_for_launch(
            credential_materials.credential_info.auth_mode,
            self.base_url_cloaking_allowed(),
        )?;
        let auth_mode_str =
            Self::proxy_auth_mode_str(credential_materials.credential_info.auth_mode);
        let provider_headers = ah_credentials::provider_headers::provider_headers(
            provider_name,
            &credential_materials.credential_info,
        );
        let alternate_credentials_json: Vec<serde_json::Value> = credential_materials
            .alternate_credentials
            .iter()
            .enumerate()
            .map(|(index, credential)| {
                json!({
                    "account_name": credential.account_name,
                    "headers": ah_credentials::provider_headers::provider_headers(
                        credential.provider_kind.name(),
                        &credential.credential_info,
                    ),
                    "priority": (index + 1) as u32
                })
            })
            .collect();
        let alternate_credential_count = alternate_credentials_json.len();
        let dynamic_credential_source_enabled =
            credential_materials.dynamic_credential_source.is_some();
        let auto_switch_enabled =
            alternate_credential_count > 0 || dynamic_credential_source_enabled;

        // RAR5: the wait-out threshold and the session the proxy session
        // serves, so a rate/usage limit is waited out or switched within the
        // session's policy, and the switch re-binds its durable account.
        let wait_out = self.resolved_wait_out()?;
        let rate_limit_wait_out = llm_api_proxy::rate_limit_wait::RateLimitWaitSettings {
            wait_out_session_limit_up_to_secs: Some(wait_out.threshold.as_secs()),
            agent: Some(agent_software),
        };
        let session_account_binding = self.proxy_session_account_binding_for(
            proxy_url,
            &credential_materials,
            resolved_credentials,
            repo_llm_policy,
        );

        // Prepare session with proxy using new API format
        let client = Client::new();
        let prepare_url = format!("{}/prepare-session", proxy_url.trim_end_matches('/'));

        let request_body = json!({
            "api_key": session_api_key,
            "providers": [
                {
                    "name": provider_name,
                    "base_url": base_url,
                    "headers": provider_headers,
                    "auth_mode": auth_mode_str,
                    // The proxy's own check of the same opt-in: it refuses
                    // the forged path for a provider without it.
                    "cloaking": cloaking,
                    "alternate_credentials": alternate_credentials_json,
                    "dynamic_credential_source": credential_materials.dynamic_credential_source.clone()
                }
            ],
            "model_mappings": model_mappings,
            "default_provider": provider_name,
            "auto_switch_enabled": auto_switch_enabled,
            "rate_limit_wait_out": rate_limit_wait_out,
            "session_account_binding": session_account_binding,
            // Agent Notification Channel M9: the proxy bootstraps `ah agent
            // monitor` on this session's first request (`null`: it does not).
            "monitor_bootstrap": self.monitor_bootstrap,
            // Agent Notification Channel M5: the proxy appends the session's
            // queued events to its responses (`null`: it does not).
            "proxy_note": self.proxy_note
        });

        let response = client
            .post(&prepare_url)
            .json(&request_body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to prepare proxy session: {}", e))?;

        if !response.status().is_success() {
            let error_text = response.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!(
                "Proxy session preparation failed: {}",
                error_text
            ));
        }

        let response_body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to parse proxy response: {}", e))?;

        tracing::info!(
            primary_account = %credential_materials.primary_account_name,
            alternate_credentials = alternate_credential_count,
            dynamic_credentials = dynamic_credential_source_enabled,
            auto_switch_enabled,
            "Proxy session prepared successfully"
        );
        if let Some(session_id) = response_body.get("session_id").and_then(|v| v.as_str()) {
            tracing::info!(session_id = %session_id, "Proxy session created");
        }

        Ok(session_api_key)
    }

    /// The launch's `wait-out-session-limit-up-to` (flag, then
    /// `AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO`, then the merged
    /// configuration, then 15m).
    fn resolved_wait_out(&self) -> anyhow::Result<crate::agent::wait_out::ResolvedWaitOut> {
        use crate::agent::wait_out::{
            WAIT_OUT_ENV, configured_wait_out, resolve_wait_out_threshold,
        };
        let env = std::env::var(WAIT_OUT_ENV).ok();
        // The configuration is only consulted when neither override is set.
        let config = if self.wait_out_session_limit_up_to.is_none()
            && env.as_deref().is_none_or(|value| value.trim().is_empty())
        {
            let start = match &self.cwd {
                Some(cwd) => cwd.clone(),
                None => std::env::current_dir().context("reading the working directory")?,
            };
            let root = config_core::paths::discover_repo_root(&start).unwrap_or(start);
            crate::config::load_config(Some(&root.to_string_lossy()), None, None)
                .context("loading credentials.switching.wait-out-session-limit-up-to")?
                .resolved_json
        } else {
            serde_json::Value::Null
        };
        let resolved = resolve_wait_out_threshold(
            self.wait_out_session_limit_up_to.as_deref(),
            env.as_deref(),
            configured_wait_out(&config),
        )?;
        tracing::info!(
            threshold_secs = resolved.threshold.as_secs(),
            source = ?resolved.source,
            "Resolved wait-out-session-limit-up-to for the session's credential switcher"
        );
        Ok(resolved)
    }

    /// Whether the proxy at `proxy_url` may be handed the launch's breakage
    /// outbox coordinates (Account Limits Dashboard AL26): only a proxy on
    /// this host, over loopback. `/prepare-session` is plain HTTP, so a
    /// proxy elsewhere (`--llm-api-proxy-url` naming another machine) would
    /// receive the daemon's GUI token in clear, and its own daemon is not
    /// the one the token belongs to anyway.
    fn proxy_may_report_breakage(proxy_url: &str) -> bool {
        llm_api_proxy::breakage_outbox::is_loopback_http_url(proxy_url)
    }

    /// [`Self::proxy_session_account_binding`] for the proxy at `proxy_url`:
    /// without the breakage outbox coordinates unless that proxy is on this
    /// host ([`Self::proxy_may_report_breakage`]).
    fn proxy_session_account_binding_for(
        &self,
        proxy_url: &str,
        credential_materials: &ProxyCredentialSessionMaterials,
        resolved_credentials: &ResolvedCredentials,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> Option<llm_api_proxy::rate_limit_wait::SessionAccountBinding> {
        let mut binding = self.proxy_session_account_binding(
            credential_materials,
            resolved_credentials,
            repo_llm_policy,
        )?;
        if !Self::proxy_may_report_breakage(proxy_url) {
            binding.breakage_outbox = None;
        }
        Some(binding)
    }

    /// The `/prepare-session` `session_account_binding`: the session row the
    /// proxy session updates and the policy it switches within. `None` for an
    /// environment-credential launch (no stored account to bind).
    fn proxy_session_account_binding(
        &self,
        credential_materials: &ProxyCredentialSessionMaterials,
        resolved_credentials: &ResolvedCredentials,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> Option<llm_api_proxy::rate_limit_wait::SessionAccountBinding> {
        let ResolvedCredentials::Account(account) = resolved_credentials else {
            return None;
        };
        let registry = self.launch_affinity.registry.clone();
        // Account Limits Dashboard AL2: the proxy records the limit headers of
        // the session's responses into its database under this device's id.
        let device_id = registry.as_ref().and_then(|_| Self::proxy_limit_device_id());
        // AL9: a launch without a daemon session row still names the daemon
        // database (when it exists), for the wait-out's cached reset fallback
        // to read. With no session id the proxy persists no account ledger,
        // and with no device id it records nothing, exactly as before.
        let database = match registry.as_ref() {
            Some(registry) => Some(registry.database.clone()),
            None => self.launch_affinity.daemon_database.clone().filter(|path| path.is_file()),
        };
        // AL26: the breakage outbox only with a recorder (a device id), and
        // only while the consent gate is on (the lease exists only then).
        let breakage_outbox = device_id
            .as_ref()
            .and(self.launch_affinity.breakage_outbox_lease.as_ref())
            .map(crate::breakage_reports_cmd::BreakageOutboxLease::coordinates);
        Some(llm_api_proxy::rate_limit_wait::SessionAccountBinding {
            session_id: registry.as_ref().map(|registry| registry.session_id.clone()),
            database,
            org_id: None,
            associated_account: Some(credential_materials.primary_account_name.clone()),
            provider: credential_materials
                .provider_kind
                .upstream_provider()
                .map(|provider| provider.id().to_string()),
            permitted_accounts: Self::proxy_permitted_accounts(
                account.as_ref(),
                repo_llm_policy,
                self.launch_affinity.persisted.as_ref(),
            ),
            preferred_accounts: repo_llm_policy
                .map(|policy| policy.preferred_accounts.clone())
                .unwrap_or_default(),
            device_id,
            // SDS7: a resumed or forked session's governing set travels into
            // the proxy session; the proxy refreshes it from the row before
            // every switch decision.
            governing_data_sources: self
                .launch_affinity
                .persisted
                .as_ref()
                .map(|affinity| affinity.governing_data_sources.clone())
                .unwrap_or_default(),
            breakage_outbox,
        })
    }

    /// What this launch's transparent-capture wrapper records limits with
    /// (Account Limits Dashboard AL2b, spec § "Rank 1: passive recording in
    /// the proxy"): the daemon database this launch resolved, this device's
    /// id ([`Self::proxy_limit_device_id`], the one the base-URL path uses)
    /// and `projected_account`, the stored account whose registry credential
    /// [`Self::build_agent_config_projecting`] projected into the agent's
    /// home, for `agent_software`. An account picked by selection (no
    /// `--account`: a policy, the highest remaining limit, a continuation's
    /// re-binding) is projected, and so recorded, exactly as a named one.
    ///
    /// `None` — nothing is recorded — without a projected account: an
    /// environment-credential launch (a host-home launch on the host login
    /// included), and an implicit account whose unreadable credential fell
    /// back to the environment's or the host login, present a credential
    /// Agent Harbor cannot name. A
    /// launch that is not capture-wrapped never uses the recording, so its
    /// device id is not resolved either.
    ///
    /// A launch on the host records into the daemon database (sink (a)). A
    /// sandboxed launch runs its capture wrapper inside the sandbox, where
    /// every profile hides `daemon.sqlite` (`specs/Sensitive-Data-Sources.md`
    /// § "The sandbox removes every other path"), so on Linux and macOS it
    /// posts to the daemon's ingest route instead (sink (b), milestone AL2c)
    /// with a limit-ingest token the daemon mints for it; on Linux that token
    /// lives on a control connection this launch holds in
    /// `launch_affinity.account_limits_ingest_lease`, so it dies with the
    /// launch. A devcontainer or VM has no route to this host's session
    /// listener and records nothing, rather than writing behind a mask.
    async fn account_limits_recording_for_launch(
        &mut self,
        agent_software: AgentSoftware,
        projected_account: Option<&str>,
    ) -> Option<crate::agent_launchers::AccountLimitsRecording> {
        if !self.request_capture_should_wrap_agent(agent_software) {
            return None;
        }
        match self.execution_target() {
            // Sink (a): the wrapper runs on the host and writes the daemon
            // database (milestone AL2b).
            ExecutionTarget::Host => {
                let recording = crate::agent_launchers::AccountLimitsRecording::for_launch(
                    agent_software,
                    projected_account,
                    self.launch_affinity.daemon_database.as_deref(),
                    Self::proxy_limit_device_id,
                );
                // AL22: the wrapper on the host also reports breakage over the
                // daemon's outbox route, while reporting is on.
                if recording.is_some() {
                    self.launch_affinity.breakage_outbox_lease =
                        crate::breakage_reports_cmd::breakage_outbox_lease_for_launch().await;
                }
                recording
            }
            // Sink (b): the wrapper runs inside the sandbox, which hides
            // `daemon.sqlite` (SDS1), so it posts to the daemon's session
            // listener instead (milestone AL2c). The Linux arm carries the
            // listener across the sandbox as it carries the session's own
            // (SDS5), and the macOS arm passes the wrapper's environment
            // through unchanged.
            ExecutionTarget::LocalSandbox
                if cfg!(any(target_os = "linux", target_os = "macos")) =>
            {
                let session_id = self
                    .session_id
                    .clone()
                    .unwrap_or_else(|| format!("agent-start-{}", uuid::Uuid::new_v4()));
                let lease = std::sync::Mutex::new(None);
                let recording =
                    crate::agent_launchers::AccountLimitsRecording::for_session_listener(
                        agent_software,
                        projected_account,
                        |account| async {
                            let (capability, connection) = mint_limit_ingest_capability(
                                session_id,
                                account,
                                LIMIT_INGEST_BIND_TO_CONNECTION,
                            )
                            .await?;
                            if let Ok(mut slot) = lease.lock() {
                                *slot = connection;
                            }
                            Some(capability)
                        },
                        Self::proxy_limit_device_id,
                    )
                    .await;
                // Held for as long as this launch runs; dropped with it.
                self.launch_affinity.account_limits_ingest_lease =
                    lease.into_inner().ok().flatten();
                recording
            }
            target => {
                // A devcontainer or VM runs the wrapper away from this host's
                // loopback session listener (and the Windows sandbox has no
                // route to it), so such a launch records nothing.
                tracing::debug!(
                    agent = %agent_software,
                    target = ?target,
                    "account limits: this launch's capture wrapper reaches neither the daemon \
                     database nor its session listener, so it records no limits"
                );
                None
            }
        }
    }

    /// This device's id for the proxy's limit observations
    /// (`specs/Account-Limits-Dashboard.md` § Rank 1), or `None` when it
    /// cannot be resolved: the session then runs without passive limit
    /// recording, never without its proxy.
    fn proxy_limit_device_id() -> Option<String> {
        let resolved = crate::config::load_config(None, None, None)
            .and_then(|config| crate::servers_proxy::this_device_id(&config));
        match resolved {
            Ok(device_id) => Some(device_id),
            Err(error) => {
                tracing::debug!(
                    error = %format!("{error:#}"),
                    "account limits: no device id, so the proxy records no limit headers"
                );
                None
            }
        }
    }

    async fn proxy_credential_materials(
        &self,
        agent: &dyn AgentExecutor,
        agent_software: AgentSoftware,
        resolved_credentials: &ResolvedCredentials,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<ProxyCredentialSessionMaterials> {
        match resolved_credentials {
            ResolvedCredentials::Account(account) => {
                let credentials_config = self.load_credentials_config()?;
                let (provider_kind, primary) = self
                    .read_proxy_account_credential_info(&credentials_config, account.as_ref())
                    .await?
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Stored credentials for account '{}' cannot be converted into proxy authentication headers for {:?}",
                            account.name,
                            agent_software
                        )
                    })?;
                let alternates = self
                    .proxy_alternate_credentials(
                        &credentials_config,
                        account.as_ref(),
                        provider_kind,
                        primary.auth_mode,
                        repo_llm_policy,
                    )
                    .await?;
                let dynamic_credential_source = Some(self.proxy_dynamic_credential_source(
                    &credentials_config,
                    account.as_ref(),
                    provider_kind,
                    primary.auth_mode,
                    repo_llm_policy,
                )?);
                Ok(ProxyCredentialSessionMaterials {
                    primary_account_name: account.name.clone(),
                    provider_kind,
                    credential_info: primary,
                    alternate_credentials: alternates,
                    dynamic_credential_source,
                })
            }
            ResolvedCredentials::EnvironmentFallback => {
                let credential_info = agent.get_credential_info().await?;
                let credential_info = credential_info.ok_or_else(|| {
                    anyhow::anyhow!(
                        "No API credentials found for agent {:?}. Please ensure credentials are available.",
                        agent_software
                    )
                })?;
                Ok(ProxyCredentialSessionMaterials {
                    primary_account_name: "environment".to_string(),
                    provider_kind: ProxyProviderKind::default_for_agent(agent_software),
                    credential_info,
                    alternate_credentials: Vec::new(),
                    dynamic_credential_source: None,
                })
            }
        }
    }

    fn proxy_dynamic_credential_source(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        primary_account: &ah_credentials::Account,
        provider_kind: ProxyProviderKind,
        auth_mode: AgentAuthMode,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<serde_json::Value> {
        let credentials_storage_path = credentials_config
            .storage_dir()
            .context("Failed to resolve credential storage path for proxy dynamic switching")?;

        let primary_credential_path = if self.home_isolation.enabled() {
            let agent_home = self.build_home_dir(primary_account.agent)?;
            Some(Self::agent_home_credential_path(
                &agent_home,
                primary_account.agent,
            ))
        } else {
            None
        };

        Ok(json!({
            "agent": primary_account.agent,
            "primary_account_name": primary_account.name.clone(),
            "provider_name": provider_kind.name(),
            "auth_mode": Self::proxy_auth_mode_str(auth_mode),
            "credentials_storage_path": credentials_storage_path,
            "primary_credential_path": primary_credential_path,
            "permitted_accounts": Self::proxy_permitted_accounts(
                primary_account,
                repo_llm_policy,
                self.launch_affinity.persisted.as_ref(),
            ),
            "preferred_accounts": repo_llm_policy
                .map(|policy| policy.preferred_accounts.clone())
                .unwrap_or_default(),
        }))
    }

    /// The account labels of `primary_account`'s agent that the repository
    /// policy permits, for the proxy's dynamic credential reload; `None`
    /// (unrestricted) without a policy. A continuation's persisted
    /// (cumulative) policy narrows it further (`RAR4`): the resumed proxy is
    /// seeded with the session's persisted `EffectiveRepoLlmPolicy`.
    fn proxy_permitted_accounts(
        primary_account: &ah_credentials::Account,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
        persisted: Option<&ah_domain_types::SessionAccountAffinity>,
    ) -> Option<Vec<String>> {
        let from_policy: Option<Vec<String>> = repo_llm_policy.map(|policy| {
            policy
                .permitted_for_agent(primary_account.agent.cli_arg())
                .map(|account| account.name.clone())
                .collect()
        });
        let persisted_accounts = persisted.and_then(|affinity| {
            affinity.effective_allowed_accounts.as_ref().map(|allowed| {
                let mut labels: Vec<String> = Vec::new();
                for token in allowed {
                    let label = ah_domain_types::account_label(token).to_string();
                    if !labels.contains(&label) {
                        labels.push(label);
                    }
                }
                labels
            })
        });
        match (from_policy, persisted_accounts) {
            (Some(policy), Some(persisted)) => {
                Some(policy.into_iter().filter(|name| persisted.contains(name)).collect())
            }
            (Some(policy), None) => Some(policy),
            (None, persisted) => persisted,
        }
    }

    async fn proxy_alternate_credentials(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        primary_account: &ah_credentials::Account,
        primary_provider_kind: ProxyProviderKind,
        primary_auth_mode: AgentAuthMode,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<Vec<ProxyCredentialMaterial>> {
        let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
        registry
            .load()
            .await
            .context("Failed to load credential registry for proxy alternates")?;

        // FC10: each alternate with until when it is known to be at a usage
        // limit, so the proxy's switcher, which takes alternates in list
        // order, tries every free account before one at its limit.
        let now = chrono::Utc::now();
        let mut alternates = Vec::new();
        for account in registry.active_accounts_for_agent(&primary_account.agent).await {
            if account.name == primary_account.name && account.agent == primary_account.agent {
                continue;
            }
            // A switching alternate receives the same repository content as the
            // primary, so it must be permitted by the governed repositories.
            if repo_llm_policy.is_some_and(|policy| !policy.permits_account(&account))
                || !crate::agent::session_affinity::persisted_permits(
                    self.launch_affinity.persisted.as_ref(),
                    &account,
                )
            {
                tracing::info!(
                    account = %account.name,
                    agent = ?account.agent,
                    "Skipping stored account as a proxy alternate because the session's governed repositories do not permit it"
                );
                continue;
            }

            match self.read_proxy_account_credential_info(credentials_config, &account).await {
                Ok(Some((provider_kind, credential_info))) => {
                    if !Self::proxy_alternate_is_compatible(
                        primary_provider_kind,
                        primary_auth_mode,
                        provider_kind,
                        credential_info.auth_mode,
                    ) {
                        tracing::warn!(
                            account = %account.name,
                            agent = ?account.agent,
                            primary_provider = primary_provider_kind.name(),
                            account_provider = provider_kind.name(),
                            primary_auth_mode = ?primary_auth_mode,
                            account_auth_mode = ?credential_info.auth_mode,
                            "Skipping stored account because its provider, auth shape, or billing mode differs from the primary proxy credential"
                        );
                        continue;
                    }

                    let limited_until = ah_credentials::LimitSnapshotSource::account_limits(
                        self.launch_affinity.limit_snapshots.as_ref(),
                        &account,
                    )
                    .limited_until(now);
                    alternates.push((
                        limited_until,
                        ProxyCredentialMaterial {
                            account_name: account.name,
                            provider_kind,
                            credential_info,
                        },
                    ));
                }
                Ok(None) => {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        "Skipping stored account because its credential format cannot be used by the proxy"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        error = %error,
                        "Skipping stored account because credentials could not be read for proxy switching"
                    );
                }
            }
        }

        // Free accounts first (registry order kept among them), then those at a
        // limit, the soonest to lift first.
        alternates.sort_by_key(|(limited_until, _)| (limited_until.is_some(), *limited_until));
        Ok(alternates.into_iter().map(|(_, material)| material).collect())
    }

    fn proxy_alternate_is_compatible(
        primary_provider_kind: ProxyProviderKind,
        primary_auth_mode: AgentAuthMode,
        candidate_provider_kind: ProxyProviderKind,
        candidate_auth_mode: AgentAuthMode,
    ) -> bool {
        primary_provider_kind == candidate_provider_kind && primary_auth_mode == candidate_auth_mode
    }

    async fn read_proxy_account_credential_info(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
    ) -> anyhow::Result<Option<(ProxyProviderKind, AgentCredentialInfo)>> {
        let material = self
            .read_stored_account_credentials_for_launch(credentials_config, account)
            .await
            .with_context(|| {
                format!(
                    "Failed to read credentials for stored account '{}'",
                    account.name
                )
            })?;

        Ok(
            ah_credentials::provider_headers::credential_info_from_stored(
                account.agent,
                &material.credentials,
            ),
        )
    }

    /// Write a stored Gemini OAuth account (the `{"oauth_creds.json": …,
    /// "google_accounts.json": …, "settings.json": …}` map that `ah credentials
    /// add/import/mint gemini` capture) back out as the files the Gemini CLI
    /// reads from `$HOME/.gemini/`. Returns whether anything was projected.
    ///
    /// The generic projection target for Gemini (`.credentials/gemini.json`) is
    /// not a path the Gemini CLI reads, so without this an OAuth account was
    /// stored but never usable at launch. `settings.json` is only written when
    /// the home has none, so per-home settings (e.g. onboarding skips) survive.
    async fn project_gemini_oauth_files(
        agent_home: &Path,
        credentials: &serde_json::Value,
    ) -> anyhow::Result<bool> {
        let Some(map) = credentials.as_object() else {
            return Ok(false);
        };
        if !map.get("oauth_creds.json").is_some_and(serde_json::Value::is_object) {
            return Ok(false);
        }
        let gemini_dir = agent_home.join(".gemini");
        tokio::fs::create_dir_all(&gemini_dir)
            .await
            .with_context(|| format!("Failed to create {}", gemini_dir.display()))?;
        for file_name in ["oauth_creds.json", "google_accounts.json", "settings.json"] {
            let Some(content) = map.get(file_name) else {
                continue;
            };
            let target = gemini_dir.join(file_name);
            if file_name == "settings.json" && target.exists() {
                continue;
            }
            let json = serde_json::to_string_pretty(content)
                .context("Failed to serialize Gemini credential file")?;
            tokio::fs::write(&target, json)
                .await
                .with_context(|| format!("Failed to write {}", target.display()))?;
            Self::set_owner_read_write_permissions(&target).await?;
        }
        Ok(true)
    }

    /// Whether this launch's configuration opts into cloaking
    /// (`[credentials.interventions] cloaking = "on"` with
    /// `cloaking-risk-acknowledged = true`), as the policy floor resolves the
    /// two keys, so a repository's `.agents/config.toml` cannot opt in.
    ///
    /// A configuration that does not load opts into nothing: cloaking is
    /// off by default, and a launch that would need it is then refused
    /// rather than cloaked on a value nobody could read.
    fn base_url_cloaking_allowed(&self) -> bool {
        let repo_path = self.session_repo_root();
        match crate::config::load_config(repo_path.as_deref(), None, None) {
            Ok(result) => result.clamped_keys.base_url_cloaking(),
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "Failed to load the configuration; the base-URL proxy does not cloak"
                );
                false
            }
        }
    }

    /// Whether a base-URL proxy session with a credential of `auth_mode`
    /// cloaks (`specs/3rd-Party-Agents/Credential-Switching.md`
    /// § Configuration flags (ACS-M2), decision Q3; review row 9).
    ///
    /// Only a subscription login needs cloaking on this path: the proxy
    /// sends it under Claude Code's or Codex's identity. With the opt-in it
    /// cloaks, and the disclaimer is printed once for the launch; without
    /// it the launch is refused with [`LLM_PROXY_CLOAKING_DISABLED`]. Any
    /// other credential never cloaks, whatever the configuration says.
    fn base_url_cloaking_for_launch(
        auth_mode: AgentAuthMode,
        cloaking_allowed: bool,
    ) -> anyhow::Result<bool> {
        if auth_mode != AgentAuthMode::OAuthSubscription {
            return Ok(false);
        }
        if !cloaking_allowed {
            anyhow::bail!(
                "{LLM_PROXY_CLOAKING_DISABLED}: the LLM API proxy at --llm-api-proxy-url can send \
                 this session's subscription login only by making its requests look like another \
                 client (cloaking), which is off. Use an API key, run without \
                 --llm-api-proxy-url, or opt in with [credentials.interventions] cloaking = \"on\" \
                 and cloaking-risk-acknowledged = true in your own configuration"
            );
        }
        // The user's notice, not log noise: the "CLI user interface output"
        // escape hatch of `specs/Logging-Guidelines.md`.
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!("{BASE_URL_CLOAKING_DISCLAIMER}");
        }
        Ok(true)
    }

    fn proxy_auth_mode_str(auth_mode: AgentAuthMode) -> &'static str {
        match auth_mode {
            AgentAuthMode::ApiKey => "api_key",
            // Serde's snake_case spelling for OAuthSubscription is
            // `o_auth_subscription`; this must match llm-api-proxy's AuthMode.
            AgentAuthMode::OAuthSubscription => "o_auth_subscription",
            AgentAuthMode::BearerToken => "bearer_token",
        }
    }

    /// Routing patterns for the proxy session: which requests go to the
    /// session's provider. The proxy matches a pattern as a case-insensitive
    /// substring of the requested model, so a pattern cannot tell a family
    /// alias from a pinned ID that contains it (`sonnet` is inside
    /// `claude-sonnet-4-5-20250929`). The mappings therefore name no target
    /// model and every request keeps the model it asked for: an explicit model
    /// is never replaced, and any model is chosen when the agent is launched,
    /// not by the proxy (specs/Model-Selection.md).
    fn proxy_model_mappings(provider_kind: ProxyProviderKind) -> Vec<serde_json::Value> {
        use ah_domain_types::model_defaults::identifiers;
        let provider = provider_kind.name();
        let patterns: &[&str] = match provider_kind {
            ProxyProviderKind::OpenAi => &["gpt", "qwen"],
            ProxyProviderKind::Anthropic => &[
                "claude",
                identifiers::FABLE,
                identifiers::OPUS,
                identifiers::SONNET,
                identifiers::HAIKU,
            ],
            ProxyProviderKind::Google => &["gemini"],
            ProxyProviderKind::GitHub => &["copilot"],
            ProxyProviderKind::Cursor => &["cursor", "gpt"],
            ProxyProviderKind::OpenRouter => &["gpt"],
            // Amp's model turns run on Amp's servers; no model maps to it.
            ProxyProviderKind::Amp => &[],
        };
        patterns
            .iter()
            .map(|pattern| json!({ "source_pattern": pattern, "provider": provider }))
            .collect()
    }

    /// Validate command-line arguments
    fn validate_args(&self) -> anyhow::Result<()> {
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

        // Validate sandbox type. The supported values are "local" (Linux namespace
        // sandbox or macOS Seatbelt), "devcontainer" (Docker/Podman container),
        // and "vm" (virtual machine via VmOrchestrator).
        if self.sandbox {
            match self.sandbox_type.as_str() {
                "local" | "devcontainer" | "vm" => {}
                other => {
                    return Err(anyhow::anyhow!(
                        "Unsupported --sandbox-type '{}'. Supported values: local, devcontainer, vm",
                        other
                    ));
                }
            }

            // Validate VM orchestrator flag when using VM sandbox type.
            if self.sandbox_type == "vm" {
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
        } else if !matches!(self.sandbox_type.as_str(), "" | "local") {
            // `--sandbox-type` without `--sandbox` selects an executor that is
            // never reached: `run()` dispatches on `execution_target()`, which
            // is `Host` whenever the sandbox is off. Refuse instead of running
            // on the host under a VM/devcontainer-shaped invocation.
            return Err(anyhow::anyhow!(
                "refusing to launch: --sandbox-type {} selects a non-local execution target, \
                 but no sandbox is enabled, so the agent would run directly on the host. \
                 Pass --sandbox alongside --sandbox-type {} (the direct launchers such as \
                 `ah codex` sandbox by default; drop --no-sandbox instead), or drop \
                 --sandbox-type to run on the host on purpose.",
                self.sandbox_type,
                self.sandbox_type
            ));
        }

        // Fail closed when an execution-target-specific selector cannot be
        // honoured by the target this invocation actually dispatches to.
        ensure_execution_target_honors_selectors(
            self.sandbox,
            &self.sandbox_type,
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

        // Inject the privileged-commands preamble (sudo) and the network-access
        // preamble (domain), each gated on its own vertical being armed. Not
        // under `--acp-stdio`: that launch has no prompt of its own (the
        // caller is the agent's ACP client and sends its prompts), and a
        // prompt would be refused next to `ah tui acp-client --stdio-bridge`.
        if self.acp_stdio {
            if armed.prompt_preamble().is_some() || armed.domain_preamble().is_some() {
                tracing::info!(
                    "--acp-stdio: the broker is armed, but its prompt preamble is left to the \
                     ACP client"
                );
            }
            return Ok(Some(armed));
        }
        if let Some(preamble) = armed.prompt_preamble() {
            config.prompt = Some(match config.prompt.take() {
                Some(existing) if !existing.is_empty() => format!("{preamble}\n{existing}"),
                _ => preamble,
            });
        }
        if let Some(preamble) = armed.domain_preamble() {
            config.prompt = Some(match config.prompt.take() {
                Some(existing) if !existing.is_empty() => format!("{preamble}\n{existing}"),
                _ => preamble,
            });
        }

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

    /// Resolve, materialize, inject, and arm teardown for the effective Extra
    /// Whether this launch targets a REMOTE executor (devcontainer / VM /
    /// cloud) rather than the local host. Remote launches deliver + materialize
    /// the effective Extra set inside the executor (see [`Self::run_vm_task`]),
    /// not on the local host.
    fn is_remote_executor_launch(&self) -> bool {
        self.sandbox && matches!(self.sandbox_type.as_str(), "devcontainer" | "vm")
    }

    /// Resolve the effective Extra set for this launch from the layered
    /// `[extensions] default` config plus the `--with`/`--without` launch flags,
    /// **failing closed** (before any vault access) on a withheld / missing /
    /// unresolvable / revoked Extra. Returns the per-scope contributions (for the
    /// trust-tier posture) and the resolved set, or `None` when no Extras are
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
            Vec<crate::agent::extras_launch::ResolvedExtra>,
            serde_json::Value,
        )>,
    > {
        use crate::agent::extras_entitlement;
        use crate::agent::extras_launch;
        use ah_extras::RevocationList;
        use ah_extras::fragment::enabled_flags;

        // Load the merged configuration. Its `extras` subtree is the EX11 key
        // model (`extensions.<name>.enabled` / `.disabled` / `.options`) the EX12
        // resolver reads; the per-scope `[extensions] default` array history feeds the
        // file→key-model bridge under the monotonic floor. A config-load hiccup
        // must not break a launch that uses no Extras.
        let repo_path = self.session_repo_root();
        let config_result = match crate::config::load_config(repo_path.as_deref(), None, None) {
            Ok(result) => result,
            Err(error) => {
                if self.with_extras.is_empty() {
                    tracing::debug!(
                        target: "ah::agent::extras",
                        error = %error,
                        "Config load failed while resolving Extras; no --with requested, continuing without Extras"
                    );
                    return Ok(None);
                }
                return Err(error).context("loading config to resolve launch Extras");
            }
        };
        let per_scope =
            crate::extras_resolve::layered_default_contributions(&config_result.provenance);

        // Strict no-op only when there is genuinely nothing to resolve: no
        // `[extensions] default` array at any scope, no merged `extensions.<name>.enabled`
        // key, and no `--with`. (A merged `enabled` key alone — e.g. from a
        // database `extensions` fragment — is now a live launch, off the floor array.)
        let has_enabled_keys = !enabled_flags(&config_result.resolved_json).is_empty();
        if per_scope.is_empty() && self.with_extras.is_empty() && !has_enabled_keys {
            return Ok(None);
        }

        let store_roots = self.extras_store_roots();
        // The launch-time revocation list (`$AH_HOME/extras/revocations.toml`):
        // a compromised/withdrawn version is refused before any vault access.
        let revocations = store_roots
            .first()
            .map(|root| RevocationList::load_from_root(root))
            .transpose()
            .context("loading Extra revocation list")?
            .unwrap_or_default();
        // Installed Extensions, with the built-ins of the trusted ah-lib chain
        // beneath them ("installed by default", Enabled-Practices EP1).
        let store = crate::extras_resolve::resolution_store_over(&config_result, store_roots);
        let describe_scope = crate::extras_resolve::scope_describer(&config_result);

        // EX9: the paid-Extra entitlement source. Production selects the platform
        // entitlement endpoint client (`GET /api/v1/orgs/:org/entitlements/:sku`,
        // PM1), built from `[network] service-base-url` + `AH_PLATFORM_ORG` /
        // `AH_PLATFORM_TOKEN`; with no platform configured a paid Extra resolves
        // fail-closed and is refused. Free Extras (no sku) never consult it. The
        // gate now runs INSIDE the EX12 resolver as its entitlement clamp — the
        // single production chokepoint feeding both the local materialization and
        // the remote-executor delivery — so an UNENTITLED paid Extra is refused
        // (fail-closed) before any materialization / bundling.
        let platform_source = extras_entitlement::PlatformEntitlementSource::new(
            config_result.config.network().service_base_url.clone(),
            extras_entitlement::platform_token_from_env(),
        );
        // Asking what the launch needs comes before there is a token to check
        // with, so every paid Extra counts; the launch itself still checks.
        let assume_entitled = AssumeEntitled;
        let entitlement_source: &(dyn ah_extras::EntitlementSource + Send + Sync) =
            if self.print_launch_secret_needs {
                &assume_entitled
            } else {
                &platform_source
            };
        let org = extras_entitlement::platform_org_from_env()
            .or_else(|| self.print_launch_secret_needs.then(|| "assumed".to_string()));

        // LIVE launch resolution off the EX3 floor array: the EX12 enablement
        // resolver over the merged `extensions` fragment (union base +
        // `--with`/`--without` + disabled/entitlement clamps + `affects_sessions`
        // routing), with the file `[extensions] default` array bridged into the key
        // model under the monotonic floor.
        let launch = extras_launch::resolve_launch_enablement(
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
                target: "ah::agent::extras",
                extra = %exclusion.name,
                "Disabled Extra excluded from the launch set (EX16 fail-safe); nothing materialized"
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
    /// if it declares credentials, the platform token if it holds a paid Extra.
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
    /// [`crate::agent::extras_launch::FinalStepRefusal`] is acted on here, so
    /// every other resolution failure (a withheld privileged grant, a missing
    /// or revoked Extension, a refused paid SKU) keeps the place in the launch
    /// it always had. A Direct API launch never reaches this: the remote server
    /// resolves its own configuration.
    fn enforce_extension_enablement_gate(&self) -> anyhow::Result<()> {
        match self.resolve_effective_extras() {
            Err(error)
                if error
                    .downcast_ref::<crate::agent::extras_launch::FinalStepRefusal>()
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
    /// (`extras_launch`) and the REST server apply.
    fn refuse_third_party_connector_credentials_remotely(
        &self,
        resolved: &[crate::agent::extras_launch::ResolvedExtra],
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
        resolved: &[crate::agent::extras_launch::ResolvedExtra],
    ) -> anyhow::Result<()> {
        crate::agent::extras_launch::department_shield_for_launch(
            resolved,
            &crate::agent::extras_launch::LlmTrafficRoute::Unshielded {
                why: format!(
                    "the agent runs in a remote executor (--sandbox-type {}), and the Extension \
                     delivery to it carries no shield patterns to an LLM proxy there",
                    self.sandbox_type
                ),
            },
        )?;
        Ok(())
    }

    /// Build the base64 delivery bundle for a REMOTE-executor launch's effective
    /// Extra set, or `None` when there is nothing to deliver. Reuses the SAME
    /// resolve → translate → confine → materialize as the local seam
    /// ([`Self::resolve_effective_extras`] +
    /// [`crate::agent::extras_remote::build_remote_extras_bundle`]), targeted at
    /// the remote HOME rather than the local host. **Fails closed** on a
    /// withheld / revoked / unresolvable Extra or an EX7 confinement violation,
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
        use crate::agent::{extras_launch, extras_remote};

        let Some((_per_scope, _resolution, resolved, merged)) = self.resolve_effective_extras()?
        else {
            return Ok(None);
        };
        // M7f: never deliver a pattern-declaring connector to an executor that
        // cannot shield its data, nor (decision F3) a credentialed connector
        // in a third-party session (both refused earlier in `run` too).
        self.refuse_third_party_connector_credentials_remotely(&resolved)?;
        self.refuse_shield_patterns_delivered_to_a_remote_executor(&resolved)?;
        let caps = agent_software.extra_translation_capability();

        // EX12/EX13: the per-Extra option override map threaded into the remote
        // translator — the SAME map the local seam builds (stored per-scope
        // `extensions.<name>.options.<key>` values from the merged fragment with the
        // per-task `--with name:key=value` overrides layered on top) — so the
        // remote executor materializes exactly the interpolated `${options.<key>}`
        // artifacts the local executor would, not just the manifest defaults.
        let option_overrides =
            extras_launch::build_launch_option_overrides(&merged, &resolved, &self.with_extras);
        let bundle = match extras_remote::build_remote_extras_bundle_with_options(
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
            target: "ah::agent::extras",
            extras = ?effective,
            agent = ?agent_software,
            "Prepared Extra delivery bundle for the remote executor"
        );

        Ok(Some((
            extras_remote::EXTRAS_BUNDLE_ENV.to_string(),
            extras_remote::encode_bundle(&bundle),
        )))
    }

    /// Resolve, translate, materialize, and inject the effective Extra
    /// set at launch (EX4). Returns a teardown guard held for the session, or
    /// `None` when no Extras are configured/requested (a strict no-op: no
    /// materialization, no vault access).
    ///
    /// Fails closed (bubbling through `run`'s `anyhow::Result`) — before any
    /// vault open — on an Extra the monotonic policy floor withholds, or a
    /// requested Extra that is missing/unresolvable, so a launch never partially
    /// injects. See `specs/Extras.md` §"Per-Agent Translation" /
    /// §"Credential Integration".
    ///
    /// Department SaaS Connectors M7d: when the set (or the connectors a REST
    /// server's task launch handed over) holds credentialed connectors, the
    /// session's egress broker is started first, after the connector refusals
    /// and before anything is materialized, and held by the returned guard
    /// until the session ends; its host loopback port is returned for the
    /// sandbox to admit.
    async fn apply_launch_extras(
        &self,
        agent_software: AgentSoftware,
        config: &mut AgentLaunchConfig,
    ) -> anyhow::Result<(
        Option<crate::agent::extras_launch::ExtrasTeardownGuard>,
        crate::agent::extras_launch::ExtrasSandboxPosture,
        Option<u16>,
    )> {
        use crate::agent::extras_launch::{
            self, ExtrasProvenance, ExtrasSandboxPosture, ExtrasTeardownGuard,
            trust_tier_for_launch,
        };

        let unrestricted = || (None, ExtrasSandboxPosture::unrestricted(), None);
        // M7f: no department patterns unless this launch's connectors declare
        // them below; a previous launch in this process leaves none behind.
        extras_launch::export_department_shield_patterns(&[]);

        // M7d: the credentialed connectors a REST server's task launch handed
        // to this launch (the server materialized them; their credentials and
        // their broker are this process's). Read and consumed first, on every
        // path: the agent, and any launch it makes, is not handed this
        // session's connectors.
        let handed_off = extras_launch::handed_off_connectors();
        std::env::remove_var(ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV);
        let handed_off = handed_off?;

        // Remote executors (devcontainer / VM / cloud) deliver + materialize the
        // effective Extra set INSIDE the executor where the agent runs (see
        // `run_vm_task` → `AH_EXTRAS_BUNDLE_BASE64` → the in-container
        // materialize hook), reusing the SAME resolve/translate/materialize. Skip
        // the LOCAL-executor materialization + credential injection here so a
        // remote launch neither pollutes the host working copy nor opens the
        // local vault; the effective-set credentials ride the cross-executor
        // vault sync, and the delivery fail-closes in `run_vm_task`.
        if self.is_remote_executor_launch() {
            // A remote executor runs no egress broker, so connectors handed
            // over for brokering cannot be served (decision G: never in
            // cleartext).
            if !handed_off.is_empty() {
                anyhow::bail!(
                    "refusing to launch: connector(s) {:?} were handed over for brokering, and \
                     a remote executor (--sandbox-type {}) runs no connector egress broker \
                     (Department SaaS Connectors M7d)",
                    handed_off.iter().map(|item| item.extra.name()).collect::<Vec<_>>(),
                    self.sandbox_type
                );
            }
            return Ok(unrestricted());
        }

        // Resolve the effective Extra set (fail-closed) through the EX12 enablement
        // resolver over the merged `extensions` fragment + `--with`/`--without`. `None`
        // ⇒ strict no-op (no Extras configured/requested). `merged` is the resolved
        // fragment (with the file-array bridge overlaid) — the source of the stored
        // per-extra `options` values threaded into materialization.
        let (per_scope, resolution, resolved, merged) = match self.resolve_effective_extras()? {
            Some(resolution) => resolution,
            None if handed_off.is_empty() => return Ok(unrestricted()),
            None => {
                let (broker, _) = self.start_connector_broker(&handed_off, config).await?;
                let injection = extras_launch::apply_handed_off_connectors(
                    &handed_off,
                    config,
                    self.session_id.as_deref(),
                    broker.as_ref().map(|broker| broker.access()),
                )?;
                let mut guard = ExtrasTeardownGuard::for_injected(injection.secrets);
                let port = broker.as_ref().map(|broker| broker.port());
                if let Some(broker) = broker {
                    guard.hold(Box::new(broker));
                }
                return Ok((Some(guard), ExtrasSandboxPosture::unrestricted(), port));
            }
        };

        // EX7/EX8: derive the sandbox egress posture from the effective set's
        // trust tier. A third-party Extra (introduced by an untrusted workspace
        // scope) that declares `http`/`sse` MCP servers restricts the session's
        // egress to exactly those declared hosts (EX8 per-host allowlist,
        // enforced by the sandbox nftables ruleset on Linux); a third-party set
        // with no reachable MCP host keeps the coarse EX7 clamp (network off).
        // Applied by the caller before sandbox setup.
        let egress_hosts = extras_launch::declared_egress_hosts(&resolved);
        let posture = ExtrasSandboxPosture::for_tier(
            trust_tier_for_launch(&per_scope, &resolution, &resolved),
            egress_hosts,
        );
        for note in &posture.notes {
            tracing::info!(target: "ah::agent::extras", "{note}");
        }

        // Department SaaS Connectors M7f (decision E): the connectors'
        // `shield_patterns` run in the session's LLM proxy. Resolved here,
        // before anything is materialized or injected: an unknown pattern name
        // refuses the launch, and so does a launch whose LLM traffic does not
        // pass through the shielding proxy while a connector declares one.
        let department_shield_patterns = extras_launch::department_shield_for_launch(
            &resolved,
            &self.llm_traffic_route(agent_software),
        )?;

        let caps = agent_software.extra_translation_capability();
        let version = caps.verified_version;
        let root = config.working_dir.clone();

        // EX12/EX13: the per-Extra option override map threaded into the
        // translator — the stored per-scope `extensions.<name>.options.<key>` values
        // from the merged fragment with the per-task `--with name:key=value`
        // overrides layered on top — so an operator-selected option value reaches
        // the materialized skill / MCP artifact via `${options.<key>}`.
        let option_overrides =
            extras_launch::build_launch_option_overrides(&merged, &resolved, &self.with_extras);

        // M7d (decisions F and G): the session's egress broker, bound to
        // exactly the credentialed connectors of this launch (and of a REST
        // server's hand-over), started before anything is materialized. A
        // credential that cannot be bound, or a broker that cannot start,
        // refuses the launch here.
        let broker_set: Vec<extras_launch::ResolvedExtra> =
            resolved.iter().chain(handed_off.iter()).cloned().collect();
        let (connector_broker, vault_passphrase) =
            self.start_connector_broker(&broker_set, config).await?;
        let broker_access = connector_broker.as_ref().map(|broker| broker.access().clone());
        let connector_broker_port = connector_broker.as_ref().map(|broker| broker.port());

        // Materialize the native artifacts, then inject credentials from the
        // vault. If injection fails closed (missing/ambiguous secret, locked
        // vault, …) the just-materialized artifacts are torn down before the
        // error propagates, so a fail-closed launch never leaves stale
        // skill/MCP files on disk.
        let materialized = extras_launch::materialize_apply_and_inject_with_options(
            &resolved,
            agent_software,
            version,
            &root,
            config,
            &option_overrides,
            // Recorded on every approval proposal a connector's gateway holds.
            self.session_id.as_deref(),
            broker_access.as_ref(),
            |config| self.inject_launch_credentials(config, &resolved, vault_passphrase),
        )?;

        for diagnostic in &materialized.unsupported {
            tracing::warn!(target: "ah::agent::extras", "{diagnostic}");
        }
        // The capture wrapper's command line carries them to the proxy
        // (`secret_shielding_launch_args`), and the wrapper step refuses the
        // launch if it cannot build a wrapper that does
        // (`prepare_agent_command_with_optional_request_capture`).
        debug_assert_eq!(
            materialized.department_shield_patterns,
            department_shield_patterns
        );
        extras_launch::export_department_shield_patterns(&department_shield_patterns);
        if !department_shield_patterns.is_empty() {
            tracing::info!(
                target: "ah::agent::extras",
                patterns = ?department_shield_patterns
                    .iter()
                    .map(|pattern| pattern.name())
                    .collect::<Vec<_>>(),
                "Connector shield patterns passed to the session's LLM proxy"
            );
        }

        // Effective-set provenance for audit (names, versions, credential
        // scopes; never secret material), written under the session's isolated
        // home so it is torn down with the session.
        let provenance = ExtrasProvenance::from_resolved(agent_software, version, &resolved);
        let provenance_path = config.home_dir.join(".ah").join("extras").join("effective-set.json");
        if let Err(error) = provenance.write_to(&provenance_path) {
            tracing::warn!(
                target: "ah::agent::extras",
                error = %error,
                "Failed to write Extras effective-set provenance"
            );
        }

        let effective: Vec<String> = resolved.iter().map(|item| item.reference.clone()).collect();
        tracing::info!(
            target: "ah::agent::extras",
            extras = ?effective,
            agent = ?agent_software,
            "Resolved effective Extra set for launch"
        );

        let mut guard = ExtrasTeardownGuard::new(&materialized);
        if !handed_off.is_empty() {
            let injection = extras_launch::apply_handed_off_connectors(
                &handed_off,
                config,
                self.session_id.as_deref(),
                broker_access.as_ref(),
            )?;
            guard.push_injected_secrets(injection.secrets);
        }
        // The broker ends with the session.
        if let Some(broker) = connector_broker {
            guard.hold(Box::new(broker));
        }

        // EX14: resolve AND materialize the per-role effective sets (session-loop
        // roles + `[[review_agents]]` + the launch `--role-with`/`--role-without`
        // flags) against the task's session-affecting set. Each role materializes
        // its own effective set = `UNION(task session set, role set) \
        // role.without` under a role-scoped root, torn down with the session.
        // Best-effort: a config/role hiccup never fails a launch whose per-task set
        // already resolved.
        self.apply_launch_role_extras(
            &effective,
            agent_software,
            version,
            &root,
            &option_overrides,
            &mut guard,
        );

        Ok((Some(guard), posture, connector_broker_port))
    }

    /// EX14: resolve, record, AND materialize the per-role effective Extra sets for
    /// this launch.
    ///
    /// Folds the config-declared session-loop role config (`[roles.<role>]`) and
    /// the `[[review_agents]]` entries with the launch `--role-with` /
    /// `--role-without` selections, then resolves each role's effective set
    /// against `task_session` (the task's session-affecting Extra set) via the
    /// shared [`ah_extras::role`] resolver:
    /// `UNION(task session set, role set) \ role.without`, with any
    /// non-`affects_sessions` Extra named for a role reported as ineligible.
    ///
    /// Best-effort and side-effect-free beyond logging: a config-load failure or a
    /// malformed CLI selection is logged, never propagated, so it cannot break a
    /// launch whose per-task effective set already resolved.
    fn apply_launch_role_extras(
        &self,
        task_session: &[String],
        agent_software: AgentSoftware,
        version: &str,
        task_root: &std::path::Path,
        option_overrides: &std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<String, String>,
        >,
        guard: &mut crate::agent::extras_launch::ExtrasTeardownGuard,
    ) {
        use crate::agent::extras_launch::{self, DirExtraStore};
        use ah_extras::enablement::ExtraFacts;

        // Load the merged config to read the role config sources. A load hiccup with
        // no CLI role flags is a strict no-op.
        let mut loaded_config = None;
        let (session_loop_roles, review_agents) = {
            let repo_path = self.session_repo_root();
            match crate::config::load_config(repo_path.as_deref(), None, None) {
                Ok(result) => {
                    let roles = (
                        crate::role_extras::session_loop_roles_from_json(&result.resolved_json),
                        crate::role_extras::review_agents_from_json(&result.resolved_json),
                    );
                    loaded_config = Some(result);
                    roles
                }
                Err(error) => {
                    if self.role_with_extras.is_empty() && self.role_without_extras.is_empty() {
                        return;
                    }
                    tracing::debug!(
                        target: "ah::agent::extras",
                        error = %error,
                        "Config load failed while resolving per-role Extras; using CLI role flags only"
                    );
                    (std::collections::BTreeMap::new(), Vec::new())
                }
            }
        };

        let roles = match crate::role_extras::collect_role_extras(
            &session_loop_roles,
            &review_agents,
            &self.role_with_extras,
            &self.role_without_extras,
        ) {
            Ok(roles) => roles,
            Err(error) => {
                tracing::warn!(
                    target: "ah::agent::extras",
                    error = %error,
                    "Invalid --role-with/--role-without selection; skipping per-role Extras"
                );
                return;
            }
        };
        if roles.is_empty() {
            return;
        }

        // Classify an Extra by loading its manifest from the store (an unresolvable
        // name is treated conservatively as session-affecting, matching the resolver).
        // The built-in Extensions resolve beneath the installed ones, through the
        // ah-lib chain the loaded configuration's trusted layers select.
        let store: Box<dyn ah_extras::store::ExtensionStore> = match &loaded_config {
            Some(config) => Box::new(crate::extras_resolve::resolution_store_over(
                config,
                self.extras_store_roots(),
            )),
            None => Box::new(DirExtraStore::new(self.extras_store_roots())),
        };
        let facts = |name: &str| ExtraFacts::from_store(&*store, name);

        let resolved = crate::role_extras::resolve_launch_role_extras(&roles, task_session, facts);
        for (role, out) in &resolved {
            tracing::info!(
                target: "ah::agent::extras",
                role = %role,
                extras = ?out.effective,
                "Resolved per-role effective Extra set for launch"
            );
            for ineligible in &out.ineligible {
                tracing::warn!(
                    target: "ah::agent::extras",
                    role = %role,
                    extra = %ineligible.extra,
                    "Per-role Extra rejected: {}",
                    ineligible.reason
                );
            }

            // Materialize this role's effective set under its own role-scoped root
            // and hold it on the session teardown guard. A role whose effective set
            // is identical to the task set (no role-specific additions/removals)
            // still materializes its own copy so the sub-agent runs with exactly
            // its resolved set. Best-effort: a materialization hiccup for one role
            // is logged, never fatal.
            if out.effective.is_empty() {
                continue;
            }
            match extras_launch::materialize_role_extras(
                role,
                &out.effective,
                store.as_ref(),
                agent_software,
                version,
                option_overrides,
                task_root,
            ) {
                Ok(role_materialized) => {
                    tracing::info!(
                        target: "ah::agent::extras",
                        role = %role,
                        root = %role_materialized.root.display(),
                        artifacts = role_materialized.artifacts.len(),
                        "Materialized per-role effective Extra set"
                    );
                    guard.push_materialization(role_materialized.outcome, role_materialized.root);
                }
                Err(error) => tracing::warn!(
                    target: "ah::agent::extras",
                    role = %role,
                    error = %error,
                    "Failed to materialize per-role Extra set; skipping role artifacts"
                ),
            }
        }
    }

    /// EX8b: compute the effective `allow_network` and the per-host egress
    /// **host allowlist** for a Linux launch from the trust-tier posture.
    ///
    /// - No per-host allowlist ⇒ `(posture.effective_allow_network(requested), [])`
    ///   (first-party unrestricted; a hostless third-party set keeps the coarse
    ///   clamp inside the posture).
    /// - A per-host allowlist ⇒ keep network on and pass the declared HOSTS
    ///   through. Unlike EX8, the launch does **not** pre-resolve them to static
    ///   IPs: the in-netns filtering DNS resolver resolves them dynamically at
    ///   session time and tracks CDN rotation on every re-resolution. Deny-by-
    ///   default still holds — a host that never resolves is simply never
    ///   reachable (no launch-time clamp needed).
    #[cfg(target_os = "linux")]
    fn resolve_extras_egress(
        &self,
        posture: &crate::agent::extras_launch::ExtrasSandboxPosture,
    ) -> (bool, Vec<String>) {
        let requested = self.allow_network.unwrap_or(false);
        let effective = posture.effective_allow_network(requested);
        if !effective || posture.egress_hosts.is_empty() {
            return (effective, Vec::new());
        }
        tracing::info!(
            target: "ah::agent::extras",
            hosts = ?posture.egress_hosts,
            "EX8b: restricting session egress to the declared MCP host(s) via the \
             in-netns filtering DNS resolver (dynamic allowlist, CDN-rotation aware)"
        );
        (true, posture.egress_hosts.clone())
    }

    /// Resolve every credential target the resolved Extras declare from the
    /// vault: `env` placeholders folded into `config.env_vars`, `file` targets
    /// written under the isolated home (0600), and `keychain` targets stored in
    /// the OS/session keystore. A **no-op** (opening no vault) when the effective
    /// set declared no credential of any kind — a skills-only set never touches
    /// the vault. Fails closed on an un-enrolled/locked vault or a
    /// missing/ambiguous secret; the caller ([`materialize_apply_and_inject`])
    /// tears down the materialized artifacts on any such failure, and the
    /// injector removes any secret it partially materialized.
    ///
    /// A connector's credentials are brokered (M7d): their targets receive
    /// `ah_broker_ref:<svc>:<cred>`, and the vault is opened only when some
    /// other Extension declares a credential, with `passphrase` (the one the
    /// broker's unlock used, if any) so the user is not asked twice.
    fn inject_launch_credentials(
        &self,
        config: &mut AgentLaunchConfig,
        resolved: &[crate::agent::extras_launch::ResolvedExtra],
        passphrase: Option<zeroize::Zeroizing<String>>,
    ) -> anyhow::Result<crate::agent::extras_launch::CredentialInjection> {
        // A credential of ANY target kind (env/file/keychain) requires the vault;
        // a skills-only / MCP-only effective set declares none and stays a no-op.
        let has_credentials =
            resolved.iter().any(|item| !item.extra.manifest.credentials.is_empty());
        if !has_credentials {
            return Ok(crate::agent::extras_launch::CredentialInjection::default());
        }
        if !crate::agent::extras_launch::launch_needs_vault(resolved) {
            // Only connectors' credentials: placeholders, no vault.
            let injection =
                crate::agent::extras_launch::inject_credentials_with(resolved, config, None)?;
            tracing::info!(
                target: "ah::agent::extras",
                env_injected = injection.env_injected,
                secrets = injection.secrets.len(),
                "Materialized brokered connector credentials as broker placeholders"
            );
            return Ok(injection);
        }
        let (mut vault, _) = self.open_launch_vault(passphrase.map(|p| p.to_string()))?;
        let injection =
            crate::agent::extras_launch::inject_credentials(resolved, config, &mut vault)?;
        tracing::info!(
            target: "ah::agent::extras",
            env_injected = injection.env_injected,
            secrets = injection.secrets.len(),
            "Injected Extra credentials from the vault (env placeholders + file/keychain secrets)"
        );
        Ok(injection)
    }

    /// Start the session's connector egress broker for the credentialed
    /// connectors among `set` (Department SaaS Connectors M7d, decision F),
    /// after the connector refusals; `None` (no vault opened) when there are
    /// none. Returns the broker and the passphrase its vault unlock used, so
    /// the credential injection that follows need not ask again.
    ///
    /// The broker listens on the host's loopback; a Linux sandbox reaches it
    /// at its uplink's host address (`sandbox_core::SLIRP_HOST_ADDR`, the
    /// listener's port named as the launch's host-loopback exception). The
    /// broker is Unix-only: elsewhere a credentialed connector is refused.
    async fn start_connector_broker(
        &self,
        set: &[crate::agent::extras_launch::ResolvedExtra],
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<(ConnectorBrokerSlot, Option<zeroize::Zeroizing<String>>)> {
        crate::agent::extras_launch::refuse_connectors_before_launch(
            set,
            self.session_id.as_deref(),
            cfg!(unix),
        )?;
        #[cfg(unix)]
        {
            use crate::agent::connector_broker_launch::{
                broker_ca_dir, start_session_connector_broker,
            };
            if !set.iter().any(|item| {
                crate::agent::extras_launch::is_credentialed_connector(&item.extra.manifest)
            }) {
                return Ok((None, None));
            }
            #[cfg(target_os = "linux")]
            let reach = self.sandbox.then_some(std::net::IpAddr::V4(sandbox_core::SLIRP_HOST_ADDR));
            #[cfg(not(target_os = "linux"))]
            let reach: Option<std::net::IpAddr> = None;
            let mut passphrase = None;
            let broker = start_session_connector_broker(
                set,
                || {
                    let (vault, how) = self.open_launch_vault(None)?;
                    passphrase = how.passphrase().map(|p| zeroize::Zeroizing::new(p.to_string()));
                    Ok(vault)
                },
                llm_api_proxy::connector_broker::ConnectorBrokerConfig::for_session()
                    .context("refusing to launch: the connector egress broker's CA")?,
                &broker_ca_dir(&config.home_dir),
                reach,
            )
            .await?;
            Ok((broker, passphrase))
        }
        #[cfg(not(unix))]
        {
            let _ = config;
            Ok((None, None))
        }
    }

    /// Open and unlock the device vault for a launch that hands credential
    /// material to a locally launched agent (or to the session's connector
    /// egress broker), gated on the native root of trust. `explicit` is a
    /// passphrase already in hand.
    fn open_launch_vault(
        &self,
        explicit: Option<String>,
    ) -> anyhow::Result<(
        ah_vault::Vault,
        crate::credentials::vault_unlock::UnlockedHow,
    )> {
        open_launch_vault_with(
            &self.load_credentials_config()?,
            explicit,
            crate::credentials::vault_unlock::PromptPolicy::Always,
        )
    }

    /// Directories searched for Extra source trees (`<root>/<name>/extra.toml`),
    /// rooted at the AH home's `extras/` directory (honoring `AH_HOME`).
    ///
    /// Shares one definition with the `ah extras` CLI
    /// ([`crate::extras::extras_store_roots`]) so the store contract does not
    /// diverge between the launch path and the management commands.
    pub(crate) fn extras_store_roots(&self) -> Vec<PathBuf> {
        crate::extras::extras_store_roots()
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
    fn bind_launch_session(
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
            self.mount_rw.push(artifacts);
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
            // session; only the system text is applied again.
            if self.resume_session_file.is_none() {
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
            config = config.api_server(if self.sandbox {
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
        // (`sandbox_parent_env_is_allowed`), and an inherited key
        // is applied at the command boundary only when it is CONFIGURED
        // (`llm_credentials::apply_credential_role_to_command`). So a key the
        // REST server exported for a task's `llmProvider`, which an
        // unsandboxed launch inherits, never reached a sandboxed agent:
        // Claude Code answered "Not logged in" without sending a request
        // (measured at agent-harbor f9d303ac3 with a task sandbox and a local
        // provider). The key is the one the operator exported for this agent
        // (its credential role's own variable), promoted to the configured
        // credential for the endpoint the launch names, so it crosses as a
        // command variable; nothing else from the parent does.
        if self.sandbox && self.llm_api.is_some() && self.llm_api_key.is_none() {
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
        //if self.sandbox {
        config = config.unrestricted(true);
        //}

        // The per-task tool allow-list. Applied after `unrestricted`, which the
        // agent launchers ignore when a list is set, and refused for an agent
        // whose launcher does not map it: a list that reached an agent which
        // ignores it would leave the agent holding every tool of its CLI while
        // the caller believed it bounded (`AgentSoftware::supports_tool_allow_list`).
        // `--read-only-workspace` is enforced by the Linux sandbox alone; a
        // launch that has none would run with a writable workspace.
        if self.read_only_workspace && (!self.sandbox || !cfg!(target_os = "linux")) {
            anyhow::bail!(
                "--read-only-workspace needs the Linux sandbox (--sandbox); without it the \
                 workspace would stay writable"
            );
        }
        sandbox_path_classes_problem(
            self.sandbox && cfg!(target_os = "linux"),
            self.sandbox_mode,
            &self.blacklist,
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

    fn is_unreadable_registry_credential_error(error: &anyhow::Error) -> bool {
        error.chain().any(|cause| {
            let Some(error) = cause.downcast_ref::<ah_credentials::Error>() else {
                return false;
            };

            match error {
                ah_credentials::Error::FileCorruption(_) | ah_credentials::Error::Json(_) => true,
                ah_credentials::Error::Io(error)
                    if error.kind() == std::io::ErrorKind::NotFound =>
                {
                    true
                }
                _ => false,
            }
        })
    }

    /// Select this launch's account, before anything of the agent is prepared,
    /// and record the choice on the session (`specs/ACP.md` § "Credentials",
    /// `specs/Credentials-Management.md` § "Account Selection in `ah agent
    /// start`"): in remote mode (`remote_launch`, from
    /// [`super::remote_llm_proxy::resolve_for_launch`]) the proxy host chooses
    /// when the capture session is opened; otherwise the local policy chooses
    /// among this host's accounts ([`Self::resolve_credentials_with_notice`]).
    ///
    /// `daemon_db_path` is the daemon session registry the launch reads its
    /// account affinity and the live per-account load from (`RAR4`). Shared by
    /// [`Self::run`] and [`super::launch_credentials`], which selects for an
    /// agent process that is not a launcher's (an ACP server's adapter).
    pub(super) async fn select_launch_account(
        &mut self,
        remote_launch: Option<super::remote_llm_proxy::RemoteLlmProxyLaunch>,
        daemon_db_path: Option<PathBuf>,
    ) -> anyhow::Result<LaunchAccountSelection> {
        // RAR4: durable session-to-account affinity. A continuation (a resume
        // after `Session::deliver` or a daemon/host crash, a `switch-os`
        // target) re-binds its persisted account instead of re-running
        // selection; every launch scores accounts by their live load.
        let launch_affinity = crate::agent::session_affinity::LaunchAccountAffinity::open(
            daemon_db_path.as_deref(),
            self.session_id.as_deref(),
        )
        .await;
        let session_record = launch_affinity.record().await;

        // The repository LLM policy of the session's governed repositories
        // (RAR3): every credential choice below — the launch account, the
        // proxy's provider and its switching alternates — stays inside it. In
        // remote mode the proxy host makes those choices over its own
        // accounts, so the policy travels with the capture session in portable
        // form, narrowed by the session's persisted allow-lists, together with
        // the session's persisted account as the affinity hint (RLP-AREQ6,
        // decisions Q34-Q35).
        let mut repo_llm_policy = None;
        self.remote_llm_proxy = match remote_launch {
            Some(launch) => {
                let persisted = session_record.as_ref().map(|record| record.account_affinity());
                let llm_policy = self.resolve_remote_llm_policy(persisted.as_ref()).await?;
                let hint = persisted.and_then(|persisted| persisted.associated_account);
                // The proxy host resolves the bare name for the launched
                // agent, so a label of an account that cannot serve it is
                // refused here, naming both agents, instead of binding a
                // same-named account of the launched agent on the host.
                if let Some(name) = &self.account {
                    let account = super::account_resolution::LaunchAccount {
                        agent: self.launch_affinity.explicit_account_agent,
                        name: name.clone(),
                    };
                    let given = account.lookup_key();
                    account.for_agent(&given, self.credential_agent())?;
                }
                // RAR-AREQ6, decision Q119: a passthrough `--resume <id>` (or
                // `--fork-session`, `codex exec resume|fork <id>`) is a new AH
                // session, which neither the proxy's AH-session record nor the
                // hint names; the conversation id lets the proxy keep it on
                // the account that holds the conversation's prompt cache.
                // Keyed on the launched agent: the ACP client's passthrough
                // arguments are its own, not its bridged agent's, so it names
                // no conversation.
                let continued = super::remote_llm_proxy::continued_native_session(
                    self.agent,
                    &self.passthrough_args,
                );
                let opened = super::remote_llm_proxy::open_capture_session(
                    launch
                        .with_session_context(llm_policy, hint)
                        .with_continued_native_session(continued)
                        .with_manager_feed(self.manager_feed.clone())
                        // ASTR-AREQ1: the proxy host chooses the account, so
                        // the strategy of the launch travels to it.
                        .with_selection_strategy(self.accounts_strategy, self.account.as_deref())
                        .with_prefix_normalization(self.prefix_normalization.clone()),
                    self.session_id.as_deref(),
                    self.account.as_deref(),
                    true,
                )
                .await?;
                if let (Some(flag), true) = (self.required_proxy_stage_flag(), opened.is_none()) {
                    anyhow::bail!(
                        "{flag} needs a remote LLM proxy capture session to carry the Manager's \
                         stage, and this launch opened none"
                    );
                }
                if opened.is_none() {
                    // A Q31 direct launch: it selects locally, under the policy
                    // evaluated against this device's accounts.
                    repo_llm_policy = self.resolve_repo_llm_policy().await?;
                }
                opened
            }
            None => {
                repo_llm_policy = self.resolve_repo_llm_policy().await?;
                None
            }
        };

        self.prepare_launch_affinity(&launch_affinity, session_record.as_ref()).await?;
        // SDS7: a granted directory joins the session's governing set at
        // launch (nothing observes which of its files the agent reads), so
        // the account is chosen only among those every granted directory
        // allows: the persisted policy the account resolution honours carries
        // the directories' governance.
        if !self.directory_exposure.governance.is_empty() {
            let mut persisted = self
                .launch_affinity
                .persisted
                .take()
                .or_else(|| session_record.as_ref().map(|record| record.account_affinity()))
                .unwrap_or_default();
            for governance in &self.directory_exposure.governance {
                if !persisted.governing_data_sources.contains(governance) {
                    persisted.governing_data_sources.push(governance.clone());
                }
            }
            self.launch_affinity.persisted = Some(persisted);
        }
        self.launch_affinity.daemon_database = daemon_db_path.clone();
        // RAR5: the proxy session records runtime account switches and
        // wait-outs on this row.
        if let (Some(database), Some(record)) = (daemon_db_path.as_ref(), session_record.as_ref()) {
            self.launch_affinity.registry = Some(SessionRegistryRef {
                database: database.clone(),
                session_id: record.id.clone(),
            });
        }

        let mut account_notice = None;
        // Resolve credentials account if --account specified or defaults available
        let resolved_credentials = match &self.remote_llm_proxy {
            Some(remote) => {
                // RAR-AREQ6: the proxy host's account becomes the session's
                // associated account when it has none yet, so a fork or a
                // continuation sends it back as the affinity hint.
                if let (Some(record), Some(account)) =
                    (session_record.as_ref(), remote.selected_account())
                {
                    if let Err(error) =
                        // SDS7: a refusal by the governing set is enforced below
                        // (`refuse_account_outside_governance`), which refuses a
                        // remote launch while a granted directory restricts accounts.
                        launch_affinity
                            .record_remote_launch(
                                record,
                                account,
                                remote.served_agent(),
                                &self.directory_exposure.governance,
                            )
                            .await
                    {
                        tracing::warn!(
                            session_id = %record.id,
                            "Could not record the session's proxy-host account: {error:#}"
                        );
                    }
                }
                ResolvedCredentials::EnvironmentFallback
            }
            None => {
                let (resolved, mut notice) =
                    self.resolve_credentials_with_notice(repo_llm_policy.as_ref()).await?;
                // FC10, rule 7: the recorded notice also says what the
                // refresh of stale readings before the choice did (that line
                // was printed when the refresh ended).
                if let (Some(notice), Some(summary)) = (
                    notice.as_mut(),
                    self.launch_affinity.refresh_summary.as_ref(),
                ) {
                    notice.add_note(&self.agent, summary);
                }
                account_notice = notice;
                resolved
            }
        };
        // FC10, rule 5: the launch printed which accounts it considered and
        // which it picked; the same notice goes on the session's durable log,
        // where `ah session show`, the hub and the monitor read it.
        if let (Some(record), Some(notice)) = (session_record.as_ref(), account_notice.as_ref()) {
            launch_affinity.record_account_notice(record, notice).await;
        }
        self.launch_affinity.account_chosen = self.remote_llm_proxy.is_none()
            && self.account.is_none()
            && matches!(resolved_credentials, ResolvedCredentials::Account(_));
        // SDS7: fail closed when a granted directory's governance does not
        // admit the launch's LLM account (or the launch runs on ambient
        // credentials, which cannot be checked against it).
        crate::agent::session_affinity::refuse_account_outside_governance(
            &self.directory_exposure.governance,
            match &resolved_credentials {
                ResolvedCredentials::Account(account) => Some(account),
                _ => None,
            },
        )?;
        if let (Some(record), ResolvedCredentials::Account(account)) =
            (session_record.as_ref(), &resolved_credentials)
        {
            if let Err(error) = launch_affinity
                .record_launch(
                    record,
                    account,
                    repo_llm_policy.as_ref(),
                    &self.directory_exposure.governance,
                )
                .await
            {
                // SDS7: a binding the session's governing set refuses is
                // never run; any other failure to record is degraded
                // bookkeeping, as before.
                if error.chain().any(|cause| {
                    matches!(
                        cause.downcast_ref::<ah_local_db::Error>(),
                        Some(ah_local_db::Error::DataSourcePolicy(_))
                    )
                }) {
                    return Err(error.context("refusing to launch"));
                }
                tracing::warn!(
                    session_id = %record.id,
                    "Could not record the session's account binding: {error:#}"
                );
            }
        }
        Ok(LaunchAccountSelection {
            launch_affinity,
            session_record,
            repo_llm_policy,
            resolved_credentials,
        })
    }

    /// Fill [`Self::launch_affinity`] from the daemon session registry
    /// (`RAR4`): the live per-account load, and for a continuation its
    /// persisted policy and the account
    /// [`crate::agent::session_affinity::LaunchAccountAffinity::rebind_continuation`]
    /// re-binds (moving a `Dormant` session to `Resuming`). An explicit
    /// `--account`, or a custom `--llm-api` endpoint, is the caller's choice
    /// and is not overridden; the persisted policy still constrains it.
    async fn prepare_launch_affinity(
        &mut self,
        launch_affinity: &crate::agent::session_affinity::LaunchAccountAffinity,
        session_record: Option<&ah_local_db::SessionRecord>,
    ) -> anyhow::Result<()> {
        self.launch_affinity.live_session_counts =
            launch_affinity.live_session_counts(session_record).await;
        // Decision Q86: the per-account cap and the live load count the
        // account's sessions on every device.
        let credential_agent = self.credential_agent();
        launch_affinity
            .add_other_devices_load(
                &mut self.launch_affinity.live_session_counts,
                credential_agent,
            )
            .await;
        self.launch_affinity.limit_snapshots =
            std::sync::Arc::new(launch_affinity.limit_snapshots().await);
        // FC10: stale readings are refreshed before the launch (or the
        // continuation's re-binding below) chooses, so that a launch does not
        // choose on an hours-old "room" or pass over an account whose week
        // has since reset. Bounded, and never for a choice this device does
        // not make (`--account`, a custom endpoint, the remote proxy).
        if self.account.is_none()
            && !self.should_skip_stored_credentials_for_custom_llm_api()
            && !self.host_home_keeps_its_own_login()
            && self.remote_llm_proxy.is_none()
        {
            if let Some((refreshed, summary)) = self.refresh_stale_readings_before_selection().await
            {
                if refreshed {
                    self.launch_affinity.limit_snapshots =
                        std::sync::Arc::new(launch_affinity.limit_snapshots().await);
                }
                crate::agent::account_resolution::AccountNotice::print_note(
                    &self.credential_agent(),
                    &summary,
                );
                self.launch_affinity.refresh_summary = Some(summary);
            }
        }
        let Some(record) = session_record else {
            return Ok(());
        };
        let persisted = record.account_affinity();
        if persisted.associated_account.is_some()
            || persisted.effective_allowed_accounts.is_some()
            || persisted.effective_allowed_providers.is_some()
        {
            self.launch_affinity.persisted = Some(persisted);
        }
        // A remote-mode launch selects its account on the proxy host
        // (decisions Q2, Q33-Q34), so a continuation is not re-bound against
        // the device's registry: its persisted account and allow-lists went
        // to the proxy with the capture session (`resolve_remote_llm_policy`).
        if self.account.is_some()
            || self.should_skip_stored_credentials_for_custom_llm_api()
            || self.remote_llm_proxy.is_some()
        {
            return Ok(());
        }
        let credentials_config = self.load_credentials_config()?;
        if let Some(binding) = launch_affinity
            .rebind_continuation(
                record,
                &credentials_config,
                &self.agent,
                &self.launch_affinity.live_session_counts,
                self.launch_affinity.limit_snapshots.as_ref(),
            )
            .await?
        {
            self.launch_affinity.persisted = Some(binding.affinity.clone());
            self.launch_affinity.rebound_account = Some(binding.account);
        }
        Ok(())
    }

    /// Refresh, through the local daemon and within
    /// [`SELECTION_REFRESH_TIMEOUT`], the readings of this agent's accounts
    /// that this host can launch and that are stale or missing
    /// ([`crate::agent::account_resolution::stale_for_selection`]). Nothing
    /// is refreshed when fewer than two accounts can be launched: there is no
    /// choice to inform, and a signed-out account's reading never comes back.
    /// `None` when nothing was refreshed; otherwise whether any refresh
    /// finished (the caller then reloads the limits it chooses on) and a
    /// one-line summary for the account notice.
    /// A failure to refresh is not a failure of the launch: it chooses on the
    /// readings it has, and says how old they are when that matters
    /// ([`crate::agent::account_resolution::AccountNotice`]).
    async fn refresh_stale_readings_before_selection(&self) -> Option<(bool, String)> {
        let credentials_config = self.load_credentials_config().ok()?;
        let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
        registry.load().await.ok()?;
        let accounts = registry.accounts_for_agent(&self.credential_agent()).await;
        let (accounts, _) =
            crate::agent::account_resolution::launch_usable_accounts(&credentials_config, accounts)
                .await;
        if accounts.len() < 2 {
            return None;
        }
        let stale = crate::agent::account_resolution::stale_for_selection(
            &accounts,
            self.launch_affinity.limit_snapshots.as_ref(),
            chrono::Utc::now(),
        );
        if stale.is_empty() {
            return None;
        }
        tracing::info!(
            accounts = ?stale,
            "Refreshing stale account limit readings before choosing an account"
        );
        let outcomes =
            crate::credentials::status::refresh_before_selection(&stale, SELECTION_REFRESH_TIMEOUT)
                .await;
        tracing::info!(?outcomes, "Account limit refresh before selection");
        // Only a refresh that ended `ok` brought a reading back; a refusal
        // (cool-down, no collector), an error or one still running did not.
        let finished = outcomes.iter().filter(|(_, outcome)| outcome == "ok").count();
        let summary = format!(
            "refreshed {finished} of {} stale or missing readings before choosing (within {}s); \
             the others count as unknown, not full",
            stale.len(),
            SELECTION_REFRESH_TIMEOUT.as_secs()
        );
        Some((finished > 0, summary))
    }

    /// The credential half of a `--home-isolation host` launch: the selected
    /// stored account projected into its AH-owned projection home and handed
    /// to the agent through `config`'s environment, and the account projected
    /// (`None` when the agent keeps its own host login). Shared by
    /// [`Self::build_agent_config_projecting`] and
    /// [`super::launch_credentials`], whose adapter processes always run with
    /// the host HOME.
    pub(super) async fn project_host_home_credentials(
        &self,
        mut config: AgentLaunchConfig,
        resolved_credentials: &ResolvedCredentials,
    ) -> anyhow::Result<(AgentLaunchConfig, Option<String>)> {
        let mut projected_account = None;
        // Host-home mode never materializes a credential in the real
        // HOME. A named account is projected into an AH-owned projection
        // home and reaches the agent through its environment or a
        // config-directory variable (`host_home_projection`).
        config = config.copy_credentials(false);
        // Reclaim what an earlier launch's dead launcher left behind.
        Self::reclaim_abandoned_host_home_projections().await;
        if let ResolvedCredentials::Account(account) = resolved_credentials {
            match self.project_host_home_account(config.clone(), account.as_ref()).await {
                Ok(projected) => {
                    config = projected;
                    projected_account = Some(account.name.clone());
                }
                // An account the launch chose itself whose registry
                // credential cannot be read falls back to the host login,
                // as the managed home falls back to the environment.
                Err(error)
                    if self.account.is_none()
                        && Self::is_unreadable_registry_credential_error(&error) =>
                {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        error = %error,
                        "Ignoring unreadable implicit stored credential account; the agent keeps its own host login"
                    );
                }
                // Likewise an account the launch chose itself that cannot
                // be projected without writing the real HOME (an OpenCode
                // OAuth login).
                Err(error)
                    if self.account.is_none()
                        && error
                            .downcast_ref::<host_home_projection::HostHomeProjectionRefusal>()
                            .is_some() =>
                {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        error = %error,
                        "Implicit stored credential account cannot be projected with the host HOME; the agent keeps its own host login"
                    );
                }
                Err(error) => return Err(error),
            }
        }
        Ok((config, projected_account))
    }

    /// [`Self::release_host_home_projections_of_this_process`], for a process
    /// whose agent processes are not launches of this type (an ACP server's
    /// adapters, [`super::launch_credentials`]).
    pub(super) async fn release_adapter_host_home_projections() {
        Self::release_host_home_projections_of_this_process().await;
    }

    /// Project a selected `account` into a host-home launch
    /// (`specs/Credentials-Management.md` § "Stored accounts with the host
    /// HOME"): an explicit `--account`, or the account the selection policy
    /// chose without a prompt (see [`Self::resolve_credentials`]).
    async fn project_host_home_account(
        &self,
        config: AgentLaunchConfig,
        account: &ah_credentials::Account,
    ) -> anyhow::Result<AgentLaunchConfig> {
        if !host_home_projection::has_host_home_carrier(account.agent) {
            return Err(host_home_projection::HostHomeProjectionRefusal::no_carrier(
                account.agent,
                &account.name,
            )
            .into());
        }
        if account.agent == AgentSoftware::Opencode {
            // OpenCode refreshes an OAuth login by rewriting `auth.json` under
            // the real HOME, which `OPENCODE_AUTH_CONTENT` does not redirect.
            let credentials = ah_credentials::storage::read_account_credentials(
                &self.load_credentials_config()?,
                account,
                None,
            )
            .await
            .context("Failed to read credentials from registry")?;
            if ah_agents::opencode::auth_content_from_account(&credentials)
                .is_some_and(|content| ah_agents::opencode::auth_content_has_oauth(&content))
            {
                return Err(
                    host_home_projection::HostHomeProjectionRefusal::opencode_oauth(&account.name)
                        .into(),
                );
            }
        }
        if self.sandbox {
            // The projection home lives under the AH state root and is
            // released when this process has waited for its agent; neither is
            // arranged for a sandboxed launch.
            anyhow::bail!(
                "--home-isolation host with --account '{}' is supported for unsandboxed launches \
                 only; add --no-sandbox, or use --home-isolation isolated",
                account.name
            );
        }
        let projected = self.project_account_for_host_home(account).await?;
        if account.agent == AgentSoftware::AntiGravity {
            // agy reads its login only from `$HOME/.gemini` and the OS
            // keyring, so it runs with a HOME of its own that mirrors the
            // caller's (`host_home_projection::mirror_host_home_for_agy`).
            host_home_projection::mirror_host_home_for_agy(&projected.home, &config.home_dir)
                .await?;
        }
        if account.agent == AgentSoftware::Codex && self.host_home_codex_uses_projection_home() {
            // Codex reads its settings and hooks from the `CODEX_HOME` that
            // holds its login, so the projection's `.codex` links the
            // caller's (decision Q109). The caller's own `CODEX_HOME` when it
            // names one, as a host-home launch without an account would use.
            let host_codex_home = std::env::var_os("CODEX_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| config.home_dir.join(".codex"));
            host_home_projection::link_host_codex_config(&projected.home, &host_codex_home)?;
        }
        tracing::info!(
            account = %account.name,
            agent = ?account.agent,
            "Using stored credential account with the host HOME"
        );
        Ok(self.apply_projected_account_env(
            config,
            account,
            &projected.projection,
            Some(&projected.home),
        ))
    }

    /// Hand a projected stored account to the agent through its launch
    /// environment. Shared by AH-managed homes (`host_projection_home` is
    /// `None`) and host-home launches, where the agent's config directory is
    /// the projection home's (`CODEX_HOME`, `GROK_HOME`), and every other
    /// spelling of the agent's credential is blanked so an ambient credential
    /// exported by the caller cannot displace the selected account
    /// (`specs/Credentials-Management.md` § "Credential Precedence for
    /// Proxied Agent Sessions": a resolved account is tier 1).
    fn apply_projected_account_env(
        &self,
        mut config: AgentLaunchConfig,
        account: &ah_credentials::Account,
        projection: &StoredAccountProjection,
        host_projection_home: Option<&Path>,
    ) -> AgentLaunchConfig {
        let credential_path = &projection.credential_path;
        let claude_setup_token = (account.agent == AgentSoftware::Claude)
            .then(|| ah_credentials::provider_headers::claude_setup_token(&projection.credentials))
            .flatten();
        if let Some(token) = claude_setup_token {
            // A minted setup-token account authenticates through
            // the environment. An ambient ANTHROPIC_API_KEY takes
            // precedence over the setup-token in Claude Code, so it
            // is blanked: the pinned account must win. The
            // projected-credentials-file variable is NOT set — the
            // file holds no OAuth JSON, and on macOS that variable
            // would make the agent fall back to the Keychain login.
            for (name, value) in ah_credentials::setup_token_projection(&token) {
                config = config.env(name, value.unwrap_or_default());
            }
        } else if account.agent == AgentSoftware::Claude {
            config = config.env(
                CLAUDE_PROJECTED_CREDENTIAL_PATH_ENV,
                credential_path.to_string_lossy().to_string(),
            );
        }
        if account.agent == AgentSoftware::Codex
            && (config.api_key.is_none() || config.api_key_is_placeholder)
            && ah_agents::codex::auth_value_allows_api_key_projection(&projection.credentials)
        {
            if let Some(credential) =
                ah_credentials::provider_headers::codex_credential_info(&projection.credentials)
                    .filter(|credential| credential.auth_mode == AgentAuthMode::ApiKey)
            {
                // Codex strips native auth.json when a custom
                // endpoint is selected, to exclude OAuth's
                // fixed provider routing. Carry this already
                // validated API-key account through the shared
                // configured-credential path so ambient keys
                // cannot replace it. Never promote OAuth or
                // override an explicit deployment/session key.
                config = config.api_key(credential.token);
            }
        }
        if account.agent == AgentSoftware::Grok {
            if let Some(credential) =
                ah_credentials::provider_headers::grok_credential_info(&projection.credentials)
                    .filter(|credential| credential.auth_mode == AgentAuthMode::ApiKey)
            {
                config = config.env("XAI_API_KEY", credential.token);
            }
        }
        if account.agent == AgentSoftware::Amp {
            // Amp's access token, which it prefers to any stored login; the
            // adapter applies the launch environment after an inherited
            // `AMP_API_KEY`, so the account's wins.
            if let Some(key) = ah_agents::amp::api_key_from_account(&projection.credentials) {
                config = config.env("AMP_API_KEY", key);
            }
        }
        if account.agent == AgentSoftware::Opencode && host_projection_home.is_none() {
            // In a managed home the account is the home's `auth.json`; an
            // inherited `OPENCODE_AUTH_CONTENT` would replace it (OpenCode
            // treats an empty value as unset).
            config = config.env(ah_agents::opencode::AUTH_CONTENT_ENV, "");
        }

        if let Some(home) = host_projection_home {
            config = self.apply_host_home_config_dirs(config, account, home);
        }
        config
    }

    /// Whether a host-home Codex launch with a stored account runs with the
    /// projection home's `CODEX_HOME`: unless it is routed to a custom
    /// endpoint (`--llm-api`, `--llm-api-proxy-url`), where the adapter
    /// keeps an API-key home of its own.
    fn host_home_codex_uses_projection_home(&self) -> bool {
        self.llm_api.is_none() && self.llm_api_proxy_url.is_none()
    }

    /// The host-home half of [`Self::apply_projected_account_env`].
    fn apply_host_home_config_dirs(
        &self,
        mut config: AgentLaunchConfig,
        account: &ah_credentials::Account,
        home: &Path,
    ) -> AgentLaunchConfig {
        // Blank (not unset: the launch environment cannot express that) the
        // ambient spellings the agent would otherwise prefer. Agent CLIs treat
        // an empty credential variable as absent.
        let blank = |mut config: AgentLaunchConfig, names: &[&str]| {
            for name in names {
                let carried =
                    config.env_vars.iter().any(|(key, value)| key == name && !value.is_empty());
                if !carried {
                    config = config.env(*name, "");
                }
            }
            config
        };
        match account.agent {
            AgentSoftware::Claude => {
                // The setup token or the projected file's bearer (set by the
                // adapter, which also removes the other spellings) is the
                // whole of the carrier: Claude Code keeps the caller's HOME and
                // configuration.
                config = blank(
                    config,
                    &[
                        "ANTHROPIC_API_KEY",
                        "ANTHROPIC_API_KEY_FILE",
                        "ANTHROPIC_AUTH_TOKEN",
                    ],
                );
            }
            AgentSoftware::Codex => {
                // A `CODEX_HOME` whose only own entry is the account's
                // `auth.json` (every other entry links the caller's, decision
                // Q109) makes it Codex's sole login, ChatGPT or API key alike,
                // under the caller's settings and hooks. A launch
                // routed to a custom endpoint (`--llm-api`,
                // `--llm-api-proxy-url`) needs API-key auth against that
                // endpoint instead, which the Codex adapter arranges in a
                // home of its own; the account then travels as the key
                // (above) or through the proxy.
                if self.host_home_codex_uses_projection_home() {
                    config = config.env(
                        "CODEX_HOME",
                        home.join(".codex").to_string_lossy().to_string(),
                    );
                    if config.api_key.is_none() {
                        config = blank(
                            config,
                            &["OPENAI_API_KEY", "CODEX_API_KEY", "OPENAI_API_KEY_FILE"],
                        );
                    }
                }
            }
            AgentSoftware::Grok => {
                config = config.env(
                    "GROK_HOME",
                    home.join(".grok").to_string_lossy().to_string(),
                );
                config = blank(config, &["XAI_API_KEY", "GROK_CODE_XAI_API_KEY"]);
            }
            AgentSoftware::Opencode => {
                // OpenCode reads `OPENCODE_AUTH_CONTENT` instead of its
                // `auth.json`, so the account is its whole login while its
                // configuration and sessions stay the caller's. The key
                // variables of the account's providers are blanked so an
                // exported key cannot stand in for the account's.
                let credential = std::fs::read(home.join(
                    Self::agent_home_credential_relative_path(AgentSoftware::Opencode),
                ))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|value| value.as_object().cloned());
                if let Some(content) = credential {
                    for provider in content.keys() {
                        config = blank(config, ah_agents::opencode::provider_env_keys(provider));
                    }
                    config = config.env(
                        ah_agents::opencode::AUTH_CONTENT_ENV,
                        serde_json::Value::Object(content).to_string(),
                    );
                }
            }
            AgentSoftware::AntiGravity => {
                // agy's HOME is the projection's mirror of the caller's
                // (`host_home_projection::mirror_host_home_for_agy`): the
                // caller's files through links, the account's login and the
                // keyring markers its own. The adapter applies these after
                // its own `HOME`.
                let agy_home = host_home_projection::agy_launch_home(home);
                let agy_home = agy_home.to_string_lossy().to_string();
                config =
                    config.env("HOME", agy_home.clone()).env("USERPROFILE", agy_home.clone()).env(
                        "GEMINI_DIR",
                        Path::new(&agy_home).join(".gemini").to_string_lossy().to_string(),
                    );
            }
            _ => {}
        }
        config
    }

    /// Whether this is a host-home launch without `--account` that no stored
    /// account can serve (an agent without a host-home carrier, or a
    /// sandboxed launch), so the agent keeps its own host login and no
    /// account is chosen.
    fn host_home_keeps_its_own_login(&self) -> bool {
        !self.home_isolation.enabled()
            && self.account.is_none()
            && (self.sandbox
                || !host_home_projection::has_host_home_carrier(self.credential_agent()))
    }

    /// The agent whose accounts `--account` is limited to, when the command
    /// line named the agent (`LaunchAffinityState::agent_pinned`): the
    /// launched agent, or the ACP client's bridged one. `None` when the
    /// account may decide the agent (an `ah agent start` without `--agent`),
    /// when an ACP client's bridged agent is unknown, and for a cloud
    /// variant, which runs no local agent and takes its base agent's
    /// accounts (the launcher checked a label against that agent).
    pub(super) fn pinned_account_agent(&self) -> Option<AgentSoftware> {
        Some(self.credential_agent()).filter(|agent| {
            self.launch_affinity.agent_pinned
                && !matches!(
                    agent,
                    AgentSoftware::Acp
                        | AgentSoftware::CloudCodex
                        | AgentSoftware::CloudCopilot
                        | AgentSoftware::CloudCursor
                        | AgentSoftware::CloudJules
                )
        })
    }

    /// Reduce `--account` as `ah accounts list` prints it (`<agent>:<name>`)
    /// or bare to the bare name every later reader takes, keeping the label's
    /// agent in `LaunchAffinityState::explicit_account_agent`, or refuse it
    /// with the reason, before any side effect. Shared by [`Self::run`] and an
    /// ACP server's operator pin ([`super::launch_credentials`], `specs/ACP.md`
    /// § "An operator's account pin"), which selects for its adapter without
    /// running a launcher.
    pub(super) fn bind_explicit_account(&mut self) -> anyhow::Result<()> {
        let Some(given) = self.account.take() else {
            return Ok(());
        };
        let account = super::account_resolution::LaunchAccount::parse(&given)?;
        // A launch whose agent is named (`pinned_account_agent`) takes
        // only that agent's accounts: a label of another agent is
        // refused here, and a bare name is narrowed to that agent's
        // accounts as a label is, so an account of another agent is never
        // found for it (the account's agent would otherwise replace the
        // launched one, `effective_agent_for_account`). The ACP client's
        // bridged agent and a placed session's agent (a server's executor
        // runs `self.agent`, and the projection reads the label's account)
        // must be the label's too, checked before the Direct API dispatch
        // builds its REST client.
        let pinned = self.pinned_account_agent();
        let account = if self.agent == AgentSoftware::Acp
            || self.direct_remote_base_url().is_some()
            || pinned.is_some()
        {
            account.for_agent(&given, self.credential_agent())?
        } else {
            account
        };
        self.launch_affinity.explicit_account_agent = account.agent.or(pinned);
        self.account = Some(account.name);
        Ok(())
    }

    /// The agent whose stored accounts this launch selects among: the
    /// launched agent itself, or, for the ACP client (`--agent acp`), the
    /// agent its bridged command (`--acp-agent-cmd`, `AH_ACP_AGENT_CMD`)
    /// runs, as remote mode serves it (decision Q96). Selection runs before
    /// any third-party agent process starts, in every mode (`specs/ACP.md`
    /// § "Credentials", approved 2026-11-12 by Zahary Karadjov), and the ACP
    /// client's provider traffic is its bridged agent's. `Acp` itself when the
    /// bridged command names no agent Agent Harbor knows: such a launch has no
    /// account to choose and keeps the bridged agent's own login.
    pub(super) fn credential_agent(&self) -> AgentSoftware {
        if self.agent != AgentSoftware::Acp {
            return self.agent;
        }
        self.acp_agent_cmd
            .as_deref()
            .and_then(super::remote_llm_proxy::acp_bridge::bridged_agent)
            .unwrap_or(AgentSoftware::Acp)
    }

    /// Hand the account a `--agent acp` launch selected and projected for its
    /// bridged agent to the bridged adapter, which `ah tui acp-client` starts
    /// with this launch's environment
    /// ([`super::launch_credentials::adapter_environment`]): for a claude.ai
    /// login the access token in `ANTHROPIC_AUTH_TOKEN` (refreshed first when
    /// it has expired; never the refresh token) instead of the projected
    /// credential file. The other spellings of the credential are blanked, not
    /// removed, because the launch environment cannot express a removal and
    /// agent CLIs treat an empty credential variable as absent (as
    /// [`Self::apply_host_home_config_dirs`] does).
    async fn hand_selected_account_to_bridged_adapter(
        &self,
        mut config: AgentLaunchConfig,
    ) -> anyhow::Result<AgentLaunchConfig> {
        let (env_vars, blank) =
            super::launch_credentials::adapter_environment(Some(self.credential_agent()), &config)
                .await
                .context("prepare the selected account for the ACP client's bridged agent")?;
        config.env_vars = env_vars;
        for name in blank {
            config.env_vars.retain(|(key, _)| *key != name);
            config.env_vars.push((name, String::new()));
        }
        Ok(config)
    }

    /// [`Self::resolve_credentials_with_notice`] without the account notice.
    #[cfg(test)]
    async fn resolve_credentials(
        &self,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<ResolvedCredentials> {
        Ok(self.resolve_credentials_with_notice(repo_llm_policy).await?.0)
    }

    /// Resolve credentials using the M5 priority chain, and the account
    /// notice an implicit choice among stored accounts printed ([`crate::agent::account_resolution::AccountNotice`]).
    ///
    /// This method implements the account resolution priority:
    /// 1. Explicit CLI flag (`--account <name>`), else the account a
    ///    continuation re-bound ([`Self::prepare_launch_affinity`])
    /// 2. Config defaults (`credentials.defaults.<agent>`)
    /// 3. Most-recent active account for agent type
    /// 4. Interactive prompt (if multiple accounts, no default)
    /// 5. Fallback to environment variables (existing behavior)
    ///
    /// A `--home-isolation host` launch without `--account` skips the chain
    /// and keeps the agent's own login (step 5 at once, never step 4).
    async fn resolve_credentials_with_notice(
        &self,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<(
        ResolvedCredentials,
        Option<crate::agent::account_resolution::AccountNotice>,
    )> {
        if self.should_skip_stored_credentials_for_custom_llm_api() {
            // A custom `--llm-api` endpoint is neither a configured account nor
            // a known provider, so it cannot carry the content of repositories
            // that restrict providers or accounts.
            if let Some(policy) = repo_llm_policy.filter(|policy| policy.restricts()) {
                anyhow::bail!(
                    "{}: --llm-api sends the session to a custom endpoint, but the session's \
                     governed repositories [{}] restrict LLM providers or accounts; pass \
                     --account with a permitted account (permitted: {})",
                    ah_credentials::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE,
                    policy.governed_repositories.join(", "),
                    policy.allowed_accounts.join(", ")
                );
            }
            tracing::debug!(
                llm_api = ?self.llm_api,
                "Skipping stored credential resolution for explicit custom LLM API"
            );
            return Ok((ResolvedCredentials::EnvironmentFallback, None));
        }

        // A host-home launch without `--account` never prompts for an account
        // (`specs/Credentials-Management.md` § "Stored accounts with the host
        // HOME"). Its stdin is no evidence of a human: a wrapper such as the
        // dotfiles `ai --ah-lite` gives `ah` a pseudo-terminal, and the picker
        // then blocked a scripted `-p` launch until its timeout. When the
        // agent has a host-home carrier, an active stored account is chosen by
        // the Multi-Account Selection Policy below without a prompt and
        // projected like an explicit `--account`; otherwise the agent keeps
        // its own host login.
        let host_home_implicit = !self.home_isolation.enabled() && self.account.is_none();
        if self.host_home_keeps_its_own_login() {
            // No projection is possible (an agent without a carrier yet, or a
            // sandboxed launch), so no stored account can be used: the host
            // login it is. Repositories that restrict providers or accounts
            // cannot be served by a host login nobody can attribute to a
            // permitted account; refuse, as an unreadable registry does
            // (`account_resolution::resolve_account`).
            if let Some(policy) = repo_llm_policy.filter(|policy| policy.restricts()) {
                anyhow::bail!(
                    "{}: --home-isolation host runs {} with its own host login, but the \
                     session's governed repositories [{}] restrict LLM providers or accounts; \
                     pass --account with a permitted account (permitted: {})",
                    ah_credentials::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE,
                    self.agent.display_name(),
                    policy.governed_repositories.join(", "),
                    policy.allowed_accounts.join(", ")
                );
            }
            tracing::debug!(
                agent = ?self.agent,
                sandbox = self.sandbox,
                "Host-home launch without --account and no host-home carrier: the agent keeps its own login"
            );
            return Ok((ResolvedCredentials::EnvironmentFallback, None));
        }

        // Load credentials configuration
        let mut credentials_config = self.load_credentials_config()?;

        // Per-invocation `--accounts-strategy` overrides the config-file
        // setting so users can opt into Auto (or RoundRobin, etc.) for a
        // single launch without editing `accounts.toml`. Has no effect on
        // the `--account NAME` short-circuit path in `resolve_account`.
        if let Some(strategy_override) = self.accounts_strategy {
            tracing::debug!(
                strategy = %strategy_override.as_cli_str(),
                "Overriding accounts.toml selection_strategy via --accounts-strategy"
            );
            credentials_config.selection_strategy = strategy_override;
        }
        // The prompting `Default` strategy becomes the scored `Auto` policy for
        // a host-home launch that picks its own account; a configured
        // rotation strategy is used as configured.
        if host_home_implicit
            && credentials_config.selection_strategy == ah_credentials::SelectionStrategy::Default
        {
            credentials_config.selection_strategy = ah_credentials::SelectionStrategy::Balanced;
        }

        let resolution_config = AccountResolutionConfig {
            // An explicit `--account` wins; a continuation otherwise resolves
            // the account its persisted affinity re-bound.
            explicit_account: self
                .account
                .clone()
                .map(|name| {
                    super::account_resolution::LaunchAccount {
                        agent: self.launch_affinity.explicit_account_agent,
                        name,
                    }
                    .lookup_key()
                })
                .or_else(|| self.launch_affinity.rebound_account.clone()),
            agent: self.credential_agent(),
            // Allow interactive prompts in interactive (non-batch) mode, never
            // for a host-home launch (see above).
            allow_interactive: !self.non_interactive && !host_home_implicit,
            task_account_hint: None, // Task metadata would be passed here if available
            repo_policy: repo_llm_policy.cloned(),
            live_session_counts: self.launch_affinity.live_session_counts.clone(),
            limit_snapshots: self.launch_affinity.limit_snapshots.clone(),
            persisted_affinity: self.launch_affinity.persisted.clone(),
        };

        let (resolved, notice) =
            resolve_account_with_notice(&credentials_config, &resolution_config)
                .await
                .context("Failed to resolve credential account")?;
        // A continuation's re-bound account resolves like `--account`, which
        // says nothing; the resume says which account it re-bound and what
        // the others are (rule 5), as an implicit choice does.
        let notice = match (
            &resolved,
            &self.account,
            &self.launch_affinity.rebound_account,
        ) {
            (ResolvedCredentials::Account(account), None, Some(_)) => {
                crate::agent::account_resolution::notice_for_rebound(
                    &credentials_config,
                    &resolution_config,
                    account,
                )
                .await
            }
            _ => notice,
        };
        Ok((resolved, notice))
    }

    /// The repository LLM policy of this launch's governed repositories: the
    /// workspace members visible from `--cwd` (else the working directory),
    /// minus those parked in the session root. `None` outside a workspace or
    /// when no repository LLM policy is configured.
    async fn resolve_repo_llm_policy(
        &self,
    ) -> anyhow::Result<Option<ah_credentials::config::EffectiveRepoLlmPolicy>> {
        let start = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir().context("reading the working directory")?,
        };
        let credentials_config = self.load_credentials_config()?;
        let resolved =
            crate::agent::repo_llm_policy::resolve_launch_repo_policy(&start, &credentials_config)
                .await?;
        if let Some(resolved) = &resolved {
            tracing::info!(
                session_root = %resolved.session_root.display(),
                remaining = ?resolved.session.remaining_repositories,
                allowed_providers = ?resolved.policy().allowed_providers,
                allowed_accounts = ?resolved.policy().allowed_accounts,
                "Resolved the repository LLM policy of the launch's governed repositories"
            );
        }
        Ok(resolved.map(|resolved| resolved.session.policy))
    }

    /// The repository LLM policy of a remote-mode launch, in the portable
    /// form the capture session carries (RLP-AREQ6, decision Q35), narrowed
    /// by the session's persisted allow-lists (`RAR4`). `None` when nothing
    /// restricts the session.
    async fn resolve_remote_llm_policy(
        &self,
        persisted: Option<&ah_domain_types::SessionAccountAffinity>,
    ) -> anyhow::Result<Option<ah_credentials::remote_policy::PortableRepoLlmPolicy>> {
        let start = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir().context("reading the working directory")?,
        };
        let credentials_config = self.load_credentials_config()?;
        let policy = crate::agent::repo_llm_policy::resolve_launch_remote_policy(
            &start,
            &credentials_config,
        )
        .await?
        .unwrap_or_default()
        .with_persisted_allow_lists(
            persisted.and_then(|p| p.effective_allowed_providers.as_deref()),
            persisted.and_then(|p| p.effective_allowed_accounts.as_deref()),
        );
        if policy.restricts() {
            tracing::info!(
                governed = policy.repositories.len(),
                "Resolved the portable repository LLM policy for the remote LLM proxy"
            );
        }
        Ok(policy.restricts().then_some(policy))
    }

    fn should_skip_stored_credentials_for_custom_llm_api(&self) -> bool {
        self.llm_api.is_some() && self.account.is_none()
    }

    /// Whether `agent` takes the credential the operator (or the REST server
    /// that launched this process) exported for it to a custom `--llm-api`
    /// endpoint itself, so the custom-endpoint placeholder must not be
    /// configured in its place.
    ///
    /// Cursor CLI only. Its launcher treats a placeholder key as the remote
    /// LLM proxy's (`CursorAgent`: no endpoint override, the placeholder as
    /// `--api-key`), so a placeholder would take the session off the endpoint
    /// and hide the exported key. Without one, the launcher points
    /// `cursor-agent` at the endpoint and passes `CURSOR_API_KEY` on in the
    /// environment, never in argv (Agent Session Supervision M2 deliverable 2:
    /// the REST executor hands Cursor CLI its provider key as
    /// `CURSOR_API_KEY`, the credential its recovery registry entry declares,
    /// not as `--llm-api-key`). Any exported form of the role counts
    /// (`specs/LLM-Request-Capture.md` §"Credential precedence for a proxied
    /// agent", rule 2). `exported` answers what the environment holds, blank
    /// counting as unset.
    fn exported_credential_reaches_custom_endpoint(
        agent: AgentSoftware,
        exported: &dyn Fn(&str) -> Option<String>,
    ) -> bool {
        agent == AgentSoftware::CursorCli
            && ah_agents::llm_credentials::launch_credential_roles(agent.cli_arg())
                .iter()
                .flat_map(|role| role.vars.iter().chain(role.equivalents.iter()))
                .any(|name| exported(name).is_some())
    }

    fn should_use_custom_llm_api_placeholder_key(
        &self,
        resolved_credentials: &ResolvedCredentials,
    ) -> bool {
        self.should_skip_stored_credentials_for_custom_llm_api()
            && matches!(
                resolved_credentials,
                ResolvedCredentials::EnvironmentFallback
            )
    }

    /// Load the credentials configuration from the system.
    fn load_credentials_config(&self) -> anyhow::Result<ah_credentials::CredentialsConfig> {
        Self::credentials_config_from_env()
    }

    /// [`Self::load_credentials_config`] for callers without launch arguments
    /// (the end-of-session re-import of a host-home projection). The
    /// configuration depends on the process environment only.
    pub(crate) fn credentials_config_from_env() -> anyhow::Result<ah_credentials::CredentialsConfig>
    {
        // `$AH_HOME`, else `<effective config dir>/agent-harbor`. One shared
        // definition — this rule used to be open-coded here, in `review.rs`, in
        // `health/credentials.rs` and in the Extras store, each ending in a
        // `/tmp` fallback that is not a real location on Windows.
        let base_config_dir = ah_core::ah_base_config_dir()
            .context("could not determine the Agent Harbor configuration directory")?;

        // Try to load from config-core resolved config if available,
        // otherwise use default configuration
        let mut config =
            ah_credentials::CredentialsConfig::default().with_base_config_dir(base_config_dir);

        // `[credentials.selection]` (the cap per account and the overdue
        // boost) comes from the user's resolved configuration: every launch
        // path that selects an account reads it here (`MAS-INV7`). The
        // end-of-session host-home re-import also passes through here and
        // simply carries the unused table.
        config.selection = super::credential_selection::configured_selection();

        if let Some(storage_path) = std::env::var_os(CREDENTIALS_STORAGE_OVERRIDE_ENV) {
            if storage_path.is_empty() {
                anyhow::bail!("{CREDENTIALS_STORAGE_OVERRIDE_ENV} must not be empty");
            }
            let storage_path = PathBuf::from(storage_path);
            if !storage_path.is_absolute() {
                anyhow::bail!(
                    "{CREDENTIALS_STORAGE_OVERRIDE_ENV} must be an absolute path, got {}",
                    storage_path.display()
                );
            }
            config.storage_path = Some(storage_path);
        }

        Ok(config)
    }

    /// Path to the native credential file inside an AH-managed agent HOME.
    pub(crate) fn agent_home_credential_relative_path(agent: AgentSoftware) -> PathBuf {
        match agent {
            AgentSoftware::Claude => PathBuf::from(".claude/.credentials.json"),
            AgentSoftware::Codex => PathBuf::from(".codex/auth.json"),
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                PathBuf::from(".cursor/credentials.json")
            }
            AgentSoftware::Copilot => PathBuf::from(".config/github-copilot/hosts.json"),
            AgentSoftware::Grok => PathBuf::from(".grok/auth.json"),
            // agy's CLI stack reads `<GEMINI_DIR>/antigravity-cli/antigravity-oauth-token`,
            // and the agy adapter launches it with `GEMINI_DIR=<HOME>/.gemini`.
            AgentSoftware::AntiGravity => Path::new(ah_agents::antigravity::AGY_STATE_SUBDIR)
                .join(ah_agents::antigravity::AGY_CLI_TOKEN_FILE_NAME),
            // OpenCode reads `$XDG_DATA_HOME/opencode/auth.json`; the adapter
            // sets `XDG_DATA_HOME=<HOME>/.local/share` for a managed home.
            AgentSoftware::Opencode => {
                ah_core::agent_paths::opencode_data_dir_relative().join("auth.json")
            }
            // Amp's `secrets.json` in its data directory (`$XDG_DATA_HOME/amp`
            // on Linux, `~/.local/share/amp` on macOS); the token itself
            // travels as `AMP_API_KEY` (`apply_projected_account_env`).
            AgentSoftware::Amp => PathBuf::from(".local/share/amp/secrets.json"),
            _ => PathBuf::from(format!(".credentials/{}.json", agent.cli_arg())),
        }
    }

    /// Further native credential files inside an AH-managed agent HOME that
    /// hold the same payload as [`Self::agent_home_credential_relative_path`].
    ///
    /// agy has two credential stacks with separate token files: the CLI stack
    /// above and the login / language-server stack's
    /// `$HOME/.gemini/jetski-standalone-oauth-token` (which ignores
    /// `GEMINI_DIR`). Both get the projected login, and a refresh by either
    /// stack is re-imported (see [`Self::freshest_agent_home_credentials`]).
    ///
    /// The CLI stack's file also moves with its data root (`agy
    /// --app_data_dir`), so the token files of the data roots wrappers pass
    /// routinely ([`ah_agents::antigravity::AGY_ALTERNATE_DATA_ROOTS`]) are
    /// mirrors too: `ai` runs `agy --app_data_dir=antigravity`, which read no
    /// projected login before HL13 and asked for a browser sign-in.
    fn agent_home_credential_mirror_relative_paths(agent: AgentSoftware) -> Vec<PathBuf> {
        match agent {
            AgentSoftware::AntiGravity => std::iter::once(PathBuf::from(
                ah_agents::antigravity::AGY_JETSKI_TOKEN_RELATIVE_PATH,
            ))
            .chain(ah_agents::antigravity::projected_cli_token_relative_paths().into_iter().skip(1))
            .collect(),
            _ => Vec::new(),
        }
    }

    /// Whether a parsed agent-home credential file can authenticate the agent.
    /// A file that cannot is never preferred over another copy or re-imported.
    fn agent_home_credential_is_usable(
        agent: AgentSoftware,
        credentials: &serde_json::Value,
    ) -> bool {
        // The placeholder login of a login the remote proxy holds is never
        // re-imported (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the device's agent
        // sees, "The placeholder is never imported").
        if ah_credentials::held_placeholder::is_placeholder_login(agent, credentials) {
            return false;
        }
        match agent {
            AgentSoftware::AntiGravity => {
                ah_agents::antigravity::is_usable_stored_token(credentials)
            }
            _ => true,
        }
    }

    /// The freshest usable native credential in an AH-managed agent HOME,
    /// across the primary path and its mirrors, with the path it came from.
    ///
    /// An agent with one path behaves exactly as a plain read of it: `None`
    /// when absent, the read or parse error when unreadable. With mirrors
    /// (agy), whichever stack refreshed its file last wins, so a rotated
    /// token written to only one of the files is not lost: the copy with the
    /// later logical expiry is taken, then the later mtime, and on a full tie
    /// the primary path. An unreadable or unusable copy is skipped when
    /// another copy is usable; when none is, the first read error is returned
    /// (or `None` if every copy was absent or unusable).
    async fn freshest_agent_home_credentials(
        agent: AgentSoftware,
        agent_home: &Path,
    ) -> anyhow::Result<Option<(PathBuf, serde_json::Value)>> {
        let mut best: Option<(PathBuf, serde_json::Value)> = None;
        let mut first_error: Option<anyhow::Error> = None;
        let paths = std::iter::once(Self::agent_home_credential_relative_path(agent))
            .chain(Self::agent_home_credential_mirror_relative_paths(agent))
            .map(|relative| agent_home.join(relative));
        for path in paths {
            let credentials = match Self::read_json_file_if_present(&path).await {
                Ok(Some(credentials)) => credentials,
                Ok(None) => continue,
                Err(error) => {
                    first_error.get_or_insert(error);
                    continue;
                }
            };
            if !Self::agent_home_credential_is_usable(agent, &credentials) {
                tracing::warn!(
                    agent = ?agent,
                    path = %path.display(),
                    "Ignoring agent-home credential file that holds no usable login"
                );
                continue;
            }
            let replace = match &best {
                None => true,
                Some((best_path, best_credentials)) => {
                    Self::credential_candidate_is_fresher(
                        agent,
                        &credentials,
                        best_credentials,
                        &path,
                        best_path,
                    )
                    .await
                }
            };
            if replace {
                best = Some((path, credentials));
            }
        }
        match (best, first_error) {
            (Some(best), _) => Ok(Some(best)),
            (None, Some(error)) => Err(error),
            (None, None) => Ok(None),
        }
    }

    /// Restrict every directory between `agent_home` and `file` (exclusive of
    /// `agent_home`) to its owner, so a credential file written there is never
    /// reachable by another local user, even in the instant before its own
    /// mode is set.
    async fn restrict_credential_parent_dirs(agent_home: &Path, file: &Path) -> anyhow::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut dir = file.parent();
            while let Some(current) = dir {
                if current == agent_home || !current.starts_with(agent_home) {
                    break;
                }
                tokio::fs::set_permissions(current, std::fs::Permissions::from_mode(0o700))
                    .await
                    .with_context(|| {
                        format!("Failed to restrict permissions of '{}'", current.display())
                    })?;
                dir = current.parent();
            }
        }

        #[cfg(not(unix))]
        {
            let _ = (agent_home, file);
        }

        Ok(())
    }

    fn agent_home_credential_path(agent_home: &Path, agent: AgentSoftware) -> PathBuf {
        agent_home.join(Self::agent_home_credential_relative_path(agent))
    }

    pub(crate) fn agent_home_projection_marker_path(agent_home: &Path) -> PathBuf {
        agent_home.join(".agent-harbor").join("credential-projection.json")
    }

    /// Resolve the AH-managed HOME used by an isolated third-party agent.
    ///
    /// Review-session cleanup shares this derivation with launch-time
    /// credential projection so cleanup cannot drift to a different agent
    /// directory as new launchers are added.
    pub(crate) fn managed_agent_home_path(
        base_dir: &Path,
        agent_software: AgentSoftware,
    ) -> PathBuf {
        let agent_name = match agent_software {
            AgentSoftware::Claude => "claude",
            AgentSoftware::Codex => "codex",
            AgentSoftware::CursorCli => "cursor-cli",
            AgentSoftware::Cursor => "cursor",
            AgentSoftware::Copilot => "copilot",
            AgentSoftware::Gemini => "gemini",
            AgentSoftware::Goose => "goose",
            AgentSoftware::Grok => "grok",
            AgentSoftware::Muse => "muse",
            AgentSoftware::Zcode => "zcode",
            AgentSoftware::AntiGravity => "agy",
            AgentSoftware::Acp => "acp",
            AgentSoftware::Opencode => "opencode",
            _ => "unknown",
        };

        base_dir.join("agents").join(agent_name)
    }

    async fn read_agent_home_projection_marker(
        agent_home: &Path,
    ) -> anyhow::Result<Option<AgentHomeCredentialProjection>> {
        let marker_path = Self::agent_home_projection_marker_path(agent_home);
        let content = match tokio::fs::read_to_string(&marker_path).await {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                tracing::warn!(
                    path = %marker_path.display(),
                    error = %error,
                    "Could not read agent-home credential projection marker"
                );
                return Ok(None);
            }
        };

        match serde_json::from_str(&content) {
            Ok(marker) => Ok(Some(marker)),
            Err(error) => {
                tracing::warn!(
                    path = %marker_path.display(),
                    error = %error,
                    "Ignoring malformed agent-home credential projection marker"
                );
                Ok(None)
            }
        }
    }

    async fn write_agent_home_projection_marker(
        agent_home: &Path,
        account: &ah_credentials::Account,
        credential_path: &Path,
    ) -> anyhow::Result<()> {
        let marker_path = Self::agent_home_projection_marker_path(agent_home);
        if let Some(parent) = marker_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let marker = AgentHomeCredentialProjection {
            schema_version: 1,
            agent: account.agent,
            account_name: account.name.clone(),
            credential_path: credential_path
                .strip_prefix(agent_home)
                .unwrap_or(credential_path)
                .to_path_buf(),
            projected_at: chrono::Utc::now().to_rfc3339(),
        };
        let content = serde_json::to_string_pretty(&marker)
            .context("Failed to serialize agent-home credential projection marker")?;
        tokio::fs::write(&marker_path, content).await.with_context(|| {
            format!(
                "Failed to write agent-home credential projection marker '{}'",
                marker_path.display()
            )
        })?;
        Self::set_owner_read_write_permissions(&marker_path).await?;
        Ok(())
    }

    fn projection_marker_matches_account(
        marker: &AgentHomeCredentialProjection,
        account: &ah_credentials::Account,
    ) -> bool {
        marker.schema_version == 1
            && marker.agent == account.agent
            && marker.account_name == account.name
            && marker.credential_path == Self::agent_home_credential_relative_path(account.agent)
    }

    /// Write `contents` to the credential file `path` so that it is never
    /// readable by anyone but its owner, not even for an instant.
    ///
    /// A new file is created with mode 0600 (rather than created with the
    /// umask's mode and restricted afterwards), and an existing file is
    /// restricted to 0600 before it is truncated and rewritten, so the new
    /// contents never sit in a file with a wider mode.
    async fn write_owner_only_file(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
        use tokio::io::AsyncWriteExt as _;

        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let mut file = options
            .open(path)
            .await
            .with_context(|| format!("Failed to open credential file '{}'", path.display()))?;
        // `mode` applies only when the file is created; an existing file keeps
        // its mode, so restrict it before any new contents reach it.
        Self::set_owner_read_write_permissions(path).await?;
        file.set_len(0)
            .await
            .with_context(|| format!("Failed to truncate credential file '{}'", path.display()))?;
        file.write_all(contents)
            .await
            .with_context(|| format!("Failed to write credential file '{}'", path.display()))?;
        file.flush()
            .await
            .with_context(|| format!("Failed to write credential file '{}'", path.display()))?;
        Ok(())
    }

    async fn set_owner_read_write_permissions(path: &Path) -> anyhow::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = tokio::fs::metadata(path).await?.permissions();
            perms.set_mode(0o600);
            tokio::fs::set_permissions(path, perms).await?;
        }

        #[cfg(not(unix))]
        {
            let _ = path;
        }

        Ok(())
    }

    async fn read_json_file_if_present(path: &Path) -> anyhow::Result<Option<serde_json::Value>> {
        let bytes = match tokio::fs::read(path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("Failed to read credential file '{}'", path.display())
                });
            }
        };

        let json = serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "Credential file '{}' exists but does not contain valid JSON",
                path.display()
            )
        })?;
        Ok(Some(json))
    }

    async fn modified_time(path: &Path) -> Option<std::time::SystemTime> {
        tokio::fs::metadata(path).await.ok()?.modified().ok()
    }

    fn external_host_credential_candidate_paths(agent: AgentSoftware) -> Vec<PathBuf> {
        let mut paths = Vec::new();

        if agent == AgentSoftware::Codex {
            if let Ok(codex_home) = std::env::var("CODEX_HOME") {
                let codex_home = codex_home.trim();
                if !codex_home.is_empty() {
                    paths.push(PathBuf::from(codex_home).join("auth.json"));
                }
            }
        }

        if agent == AgentSoftware::Grok {
            if let Ok(grok_home) = std::env::var("GROK_HOME") {
                let grok_home = grok_home.trim();
                if !grok_home.is_empty() {
                    paths.push(PathBuf::from(grok_home).join("auth.json"));
                }
            }
        }

        if let Some(real_home) = ah_core::user_home::resolve_real_user_home() {
            match agent {
                AgentSoftware::Claude => {
                    paths.push(real_home.join(".claude/.credentials.json"));
                    paths.push(real_home.join(".claude/credentials.json"));
                    paths.push(real_home.join(".config/claude/.credentials.json"));
                    paths.push(real_home.join(".config/claude/credentials.json"));
                }
                AgentSoftware::Codex => {
                    paths.push(real_home.join(".codex/auth.json"));
                }
                AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                    paths.push(real_home.join(".config/cursor/auth.json"));
                    paths.push(real_home.join(".cursor/credentials.json"));
                }
                AgentSoftware::Copilot => {
                    paths.push(real_home.join(".config/github-copilot/hosts.json"));
                }
                AgentSoftware::Gemini => {
                    paths.push(real_home.join(".gemini/oauth_creds.json"));
                    paths.push(real_home.join(".gemini/settings.json"));
                }
                AgentSoftware::Grok => {
                    paths.push(real_home.join(".grok/auth.json"));
                }
                AgentSoftware::AntiGravity => {
                    // agy's two token files only. A login kept in the OS
                    // keyring (agy 1.4.x's default) has no path; the
                    // no-account launch reaches it through agy itself.
                    let locations =
                        ah_agents::antigravity::AgyCredentialLocations::from_process_env();
                    paths.extend(locations.cli_token_file);
                    paths.extend(locations.jetski_token_file);
                }
                _ => {
                    paths.push(real_home.join(Self::agent_home_credential_relative_path(agent)));
                }
            }
        }

        let mut seen = HashSet::new();
        paths.into_iter().filter(|path| seen.insert(path.clone())).collect()
    }

    fn json_timestamp_at(credentials: &serde_json::Value, path: &[&str]) -> Option<i64> {
        let mut value = credentials;
        for segment in path {
            value = value.get(*segment)?;
        }
        Self::parse_credential_timestamp(value)
    }

    fn parse_credential_timestamp(value: &serde_json::Value) -> Option<i64> {
        match value {
            serde_json::Value::Number(number) => number
                .as_i64()
                .or_else(|| number.as_u64().and_then(|value| i64::try_from(value).ok()))
                .or_else(|| number.as_f64().map(|value| value as i64))
                .map(Self::normalise_epoch_timestamp),
            serde_json::Value::String(value) => {
                let value = value.trim();
                if value.is_empty() {
                    return None;
                }

                if let Ok(number) = value.parse::<i64>() {
                    return Some(Self::normalise_epoch_timestamp(number));
                }

                chrono::DateTime::parse_from_rfc3339(value)
                    .ok()
                    .map(|timestamp| timestamp.timestamp())
            }
            _ => None,
        }
    }

    fn normalise_epoch_timestamp(timestamp: i64) -> i64 {
        // Values past year 2286 in seconds are almost certainly millisecond
        // epochs (Claude stores `expiresAt` this way).
        if timestamp.abs() > 10_000_000_000 {
            timestamp / 1_000
        } else {
            timestamp
        }
    }

    fn credential_logical_freshness(
        agent: AgentSoftware,
        credentials: &serde_json::Value,
    ) -> Option<i64> {
        let agent_paths: &[&[&str]] = match agent {
            AgentSoftware::Claude => &[
                &["claudeAiOauth", "expiresAt"],
                &["claudeAiOauth", "expires_at"],
                &["expiresAt"],
                &["expires_at"],
                &["updatedAt"],
                &["lastRefresh"],
            ],
            AgentSoftware::Codex => &[
                &["tokens", "expires_at"],
                &["tokens", "expiresAt"],
                &["oauth", "expires_at"],
                &["oauth", "expiresAt"],
                &["expires_at"],
                &["expiresAt"],
                &["last_refresh"],
                &["lastRefresh"],
            ],
            AgentSoftware::CursorCli | AgentSoftware::Cursor => &[
                &["cursorAuth", "expiresAt"],
                &["cursorAuth", "expires_at"],
                &["cursorAuth/expiresAt"],
                &["cursorAuth/expires_at"],
                &["expiresAt"],
                &["expires_at"],
                &["updatedAt"],
                &["lastRefresh"],
            ],
            AgentSoftware::Copilot => &[
                &["expiresAt"],
                &["expires_at"],
                &["updatedAt"],
                &["last_used_at"],
                &["lastRefresh"],
            ],
            // agy's `StoredToken` wraps a Go `oauth2.Token`, whose expiry is
            // the RFC 3339 `expiry` field:
            // https://pkg.go.dev/golang.org/x/oauth2#Token
            AgentSoftware::AntiGravity => &[&["token", "expiry"]],
            _ => &[],
        };

        agent_paths
            .iter()
            .chain(
                [
                    &["expires_at"][..],
                    &["expiresAt"][..],
                    &["expiry"][..],
                    &["expiration"][..],
                    &["expirationTime"][..],
                    &["expiration_time"][..],
                    &["updated_at"][..],
                    &["updatedAt"][..],
                    &["last_refresh"][..],
                    &["lastRefresh"][..],
                ]
                .iter(),
            )
            .filter_map(|path| Self::json_timestamp_at(credentials, path))
            .max()
    }

    async fn credential_candidate_is_fresher(
        agent: AgentSoftware,
        candidate_credentials: &serde_json::Value,
        baseline_credentials: &serde_json::Value,
        candidate_path: &Path,
        baseline_path: &Path,
    ) -> bool {
        let candidate_freshness = Self::credential_logical_freshness(agent, candidate_credentials);
        let baseline_freshness = Self::credential_logical_freshness(agent, baseline_credentials);

        if let (Some(candidate), Some(baseline)) = (candidate_freshness, baseline_freshness) {
            if candidate != baseline {
                return candidate > baseline;
            }
        }

        let Some(candidate_mtime) = Self::modified_time(candidate_path).await else {
            return false;
        };
        let Some(baseline_mtime) = Self::modified_time(baseline_path).await else {
            return false;
        };

        candidate_mtime > baseline_mtime
    }

    async fn has_multiple_active_accounts_for_agent(
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
    ) -> bool {
        let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
        if let Err(error) = registry.load().await {
            // The cause itself is withheld, as established by `3d48bd312`:
            // `ah_credentials::Error` renders its source, and `Error::Toml`
            // quotes the offending line of `accounts.toml` verbatim — a line
            // that can itself be a secret. `public_classification` is derived
            // from the variant, never from file content, so it keeps this WARN
            // actionable without turning the log into a disclosure channel.
            tracing::warn!(
                account = %account.name,
                agent = ?account.agent,
                error_kind = error.public_classification(),
                "Could not load credential registry while checking agent-home credential ownership"
            );
            return false;
        }

        registry.active_accounts_for_agent(&account.agent).await.len() > 1
    }

    fn credential_shapes_compatible(
        agent: AgentSoftware,
        registry_credentials: &serde_json::Value,
        agent_home_credentials: &serde_json::Value,
    ) -> bool {
        match (
            ah_credentials::provider_headers::credential_info_from_stored(
                agent,
                registry_credentials,
            ),
            ah_credentials::provider_headers::credential_info_from_stored(
                agent,
                agent_home_credentials,
            ),
        ) {
            (
                Some((registry_provider, registry_credential)),
                Some((home_provider, home_credential)),
            ) => Self::proxy_alternate_is_compatible(
                registry_provider,
                registry_credential.auth_mode,
                home_provider,
                home_credential.auth_mode,
            ),
            // For agents whose stored credential shape is not proxy-compatible,
            // fall back to the projection marker and mtime rules. This preserves
            // agent-native refreshes without pretending the proxy can use them.
            (None, None) => true,
            _ => false,
        }
    }

    fn insert_json_identity(
        identities: &mut HashSet<String>,
        credentials: &serde_json::Value,
        path: &[&str],
    ) {
        if let Some(value) = ah_credentials::provider_headers::json_string_at(credentials, path) {
            let value = value.trim().to_ascii_lowercase();
            if !value.is_empty() {
                identities.insert(value);
            }
        }
    }

    fn credential_account_identities(
        agent: AgentSoftware,
        credentials: &serde_json::Value,
    ) -> HashSet<String> {
        let mut identities = HashSet::new();

        let common_paths: &[&[&str]] = &[
            &["account_id"],
            &["accountId"],
            &["user_id"],
            &["userId"],
            &["email"],
            &["login"],
            &["account", "id"],
            &["account", "email"],
            &["user", "id"],
            &["user", "email"],
        ];
        for path in common_paths {
            Self::insert_json_identity(&mut identities, credentials, path);
        }

        match agent {
            AgentSoftware::Claude => {
                for path in [
                    &["oauthAccount", "accountUuid"][..],
                    &["oauthAccount", "uuid"][..],
                    &["oauthAccount", "id"][..],
                    &["oauthAccount", "emailAddress"][..],
                    &["oauthAccount", "email"][..],
                    &["claudeAiOauth", "accountUuid"][..],
                    &["claudeAiOauth", "emailAddress"][..],
                    &["claudeAiOauth", "email"][..],
                ] {
                    Self::insert_json_identity(&mut identities, credentials, path);
                }
            }
            AgentSoftware::Codex => {
                for path in [
                    &["chatgpt_account_id"][..],
                    &["oauth", "chatgpt_account_id"][..],
                    &["oauth", "account_id"][..],
                    &["tokens", "chatgpt_account_id"][..],
                    &["tokens", "account_id"][..],
                    &["tokens", "email"][..],
                    &["user", "email"][..],
                ] {
                    Self::insert_json_identity(&mut identities, credentials, path);
                }
            }
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                for path in [
                    &["cursorAuth", "accountId"][..],
                    &["cursorAuth", "userId"][..],
                    &["cursorAuth", "email"][..],
                    &["cursorAuth/accountId"][..],
                    &["cursorAuth/userId"][..],
                    &["cursorAuth/email"][..],
                ] {
                    Self::insert_json_identity(&mut identities, credentials, path);
                }
            }
            AgentSoftware::Copilot => {
                for path in [
                    &["last_logged_in_user"][..],
                    &["last_logged_in_user", "login"][..],
                    &["last_logged_in_user", "email"][..],
                ] {
                    Self::insert_json_identity(&mut identities, credentials, path);
                }
            }
            _ => {}
        }

        identities
    }

    fn account_identifier_matches(account: &ah_credentials::Account, identity: &str) -> bool {
        let identity = identity.trim();
        account
            .all_identifiers()
            .iter()
            .any(|identifier| identifier.eq_ignore_ascii_case(identity))
    }

    async fn external_host_candidate_matches_account(
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
        baseline_credentials: &serde_json::Value,
        candidate_credentials: &serde_json::Value,
    ) -> bool {
        let candidate_identities =
            Self::credential_account_identities(account.agent, candidate_credentials);
        let baseline_identities =
            Self::credential_account_identities(account.agent, baseline_credentials);

        if !candidate_identities.is_empty()
            && !baseline_identities.is_empty()
            && candidate_identities.is_disjoint(&baseline_identities)
        {
            tracing::debug!(
                account = %account.name,
                agent = ?account.agent,
                "Ignoring host credential candidate because its account identity differs from the selected account"
            );
            return false;
        }

        if candidate_identities
            .iter()
            .any(|identity| Self::account_identifier_matches(account, identity))
        {
            return true;
        }

        if !candidate_identities.is_empty()
            && !baseline_identities.is_empty()
            && !candidate_identities.is_disjoint(&baseline_identities)
        {
            return true;
        }

        if Self::has_multiple_active_accounts_for_agent(credentials_config, account).await {
            tracing::debug!(
                account = %account.name,
                agent = ?account.agent,
                "Ignoring unattributed host credential candidate because multiple active accounts exist for this agent"
            );
            return false;
        }

        true
    }

    async fn read_external_host_credentials_if_fresher(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
        current: &StoredAccountCredentialMaterial,
    ) -> anyhow::Result<Option<StoredAccountCredentialMaterial>> {
        // A projected registry is intentionally complete for this launch even
        // though it contains only one account. Consulting native host files at
        // this point could silently replace the explicitly staged credential
        // with unrelated ambient state, especially because the projected
        // registry cannot reveal that the source registry had other accounts.
        if std::env::var_os(CREDENTIALS_STORAGE_OVERRIDE_ENV).is_some() {
            return Ok(None);
        }

        // A shared-scope credential is exempt from refresh orchestration by
        // `CredentialKind`'s own definition: a static key or a long-lived
        // issued token (a `claude setup-token`, a Cursor key, a Copilot PAT)
        // is minted once and reused, so a FRESHER host file cannot carry a
        // newer lineage for it -- there is no lineage to carry.
        //
        // Importing one anyway is actively harmful, not merely redundant. The
        // host's native file is typically a RotatingToken, which
        // `CredentialKind` documents as "must never be shared live: each
        // executor owns its own lineage". Letting it win replaces a shareable
        // credential with a rotating one and then projects that single
        // rotating lineage into every managed home, so the first refresh by
        // any one agent invalidates the token every other agent is holding.
        //
        // Freshness alone cannot see this, and the inversion is
        // self-reinforcing: each refresh makes the host copy look more
        // authoritative than the setup token it displaced.
        //
        // An account whose kind is not recorded is NOT treated as shareable --
        // the unknown case keeps the previous freshness-only behaviour rather
        // than silently suppressing an import the operator may depend on.
        if account.credential_kind.is_some_and(|kind| kind.is_shared()) {
            tracing::debug!(
                account = %account.name,
                agent = ?account.agent,
                kind = account.credential_kind.map(|kind| kind.as_str()),
                "Not consulting host-native credentials: this account's credential kind is shared-scope and needs no refresh orchestration"
            );
            return Ok(None);
        }

        // agy's host token files are candidates for a no-account launch only.
        // Its `StoredToken` carries no account identity, so a host file could
        // never be attributed to the selected account, and with a single agy
        // account the unattributed rule below would let whatever host login
        // has the later expiry replace it. agy 1.4.x also keeps the host login
        // in the OS keyring, so a host file is a legacy or keyring-failure
        // leftover rather than a refresh of this account.
        if account.agent == AgentSoftware::AntiGravity {
            return Ok(None);
        }

        let mut selected: Option<(PathBuf, serde_json::Value)> = None;
        let ah_home = if self.home_isolation.enabled() {
            Some(self.build_home_dir(account.agent)?)
        } else {
            None
        };

        for candidate_path in Self::external_host_credential_candidate_paths(account.agent) {
            if candidate_path == current.credential_path {
                continue;
            }
            if ah_home.as_ref().is_some_and(|home| candidate_path.starts_with(home)) {
                continue;
            }

            let candidate_credentials = match Self::read_json_file_if_present(&candidate_path).await
            {
                Ok(Some(credentials)) => credentials,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        path = %candidate_path.display(),
                        error = %error,
                        "Ignoring unreadable host credential candidate"
                    );
                    continue;
                }
            };

            let (baseline_path, baseline_credentials) = selected.as_ref().map_or(
                (&current.credential_path, &current.credentials),
                |(path, credentials)| (path, credentials),
            );

            if candidate_credentials == *baseline_credentials {
                continue;
            }
            // A held login's placeholder is never imported, however fresh.
            if ah_credentials::held_placeholder::is_placeholder_login(
                account.agent,
                &candidate_credentials,
            ) {
                tracing::debug!(
                    account = %account.name,
                    agent = ?account.agent,
                    path = %candidate_path.display(),
                    "Ignoring host credential candidate: it is a remote-proxy placeholder login"
                );
                continue;
            }

            if !Self::credential_shapes_compatible(
                account.agent,
                baseline_credentials,
                &candidate_credentials,
            ) {
                tracing::warn!(
                    account = %account.name,
                    agent = ?account.agent,
                    path = %candidate_path.display(),
                    "Ignoring host credential candidate because its provider/auth shape differs from the selected account"
                );
                continue;
            }

            if !Self::external_host_candidate_matches_account(
                credentials_config,
                account,
                baseline_credentials,
                &candidate_credentials,
            )
            .await
            {
                continue;
            }

            if !Self::credential_candidate_is_fresher(
                account.agent,
                &candidate_credentials,
                baseline_credentials,
                &candidate_path,
                baseline_path,
            )
            .await
            {
                continue;
            }

            selected = Some((candidate_path, candidate_credentials));
        }

        let Some((candidate_path, candidate_credentials)) = selected else {
            return Ok(None);
        };

        if account.encrypted {
            tracing::warn!(
                account = %account.name,
                agent = ?account.agent,
                source = %candidate_path.display(),
                "Host credentials are fresher than encrypted registry credentials, but automatic import requires an unlock passphrase; using them for this launch only"
            );
        } else {
            ah_credentials::storage::write_account_credentials(
                credentials_config,
                account,
                &candidate_credentials,
                None,
                None,
            )
            .await
            .with_context(|| {
                format!(
                    "Failed to import refreshed host credentials from '{}' into account '{}'",
                    candidate_path.display(),
                    account.name
                )
            })?;

            tracing::info!(
                account = %account.name,
                agent = ?account.agent,
                source = %candidate_path.display(),
                "Imported fresher host credentials into selected Agent Harbor account"
            );
        }

        Ok(Some(StoredAccountCredentialMaterial {
            credentials: candidate_credentials,
            origin: StoredAccountCredentialOrigin::HostHome(candidate_path.clone()),
            credential_path: candidate_path,
        }))
    }

    async fn should_prefer_agent_home_credentials(
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
        candidate: AgentHomeCredentialCandidate<'_>,
    ) -> anyhow::Result<bool> {
        if candidate.registry_credentials == candidate.agent_home_credentials {
            return Ok(false);
        }

        match Self::read_agent_home_projection_marker(candidate.agent_home).await? {
            Some(marker) if !Self::projection_marker_matches_account(&marker, account) => {
                tracing::debug!(
                    account = %account.name,
                    marker_account = %marker.account_name,
                    agent = ?account.agent,
                    "Agent-home credentials belong to another projected account; registry credentials will be projected"
                );
                return Ok(false);
            }
            Some(_) => {}
            None => {
                if Self::has_multiple_active_accounts_for_agent(credentials_config, account).await {
                    tracing::debug!(
                        account = %account.name,
                        agent = ?account.agent,
                        "Agent-home credential projection marker is missing and multiple active accounts exist; registry credentials will be projected"
                    );
                    return Ok(false);
                }
            }
        }

        if !Self::credential_shapes_compatible(
            account.agent,
            candidate.registry_credentials,
            candidate.agent_home_credentials,
        ) {
            tracing::warn!(
                account = %account.name,
                agent = ?account.agent,
                "Ignoring newer-looking agent-home credentials because their provider/auth shape differs from the registry account"
            );
            return Ok(false);
        }

        if !Self::credential_candidate_is_fresher(
            account.agent,
            candidate.agent_home_credentials,
            candidate.registry_credentials,
            candidate.agent_home_credential_path,
            candidate.registry_credential_path,
        )
        .await
        {
            return Ok(false);
        }

        if account.encrypted {
            tracing::warn!(
                account = %account.name,
                agent = ?account.agent,
                storage = %credentials_config.storage_dir().map(|p| p.display().to_string()).unwrap_or_else(|_| "<unresolved>".to_string()),
                "Agent-home credentials are newer than encrypted registry credentials, but automatic re-import requires an unlock passphrase; using them for this launch only"
            );
            return Ok(true);
        }

        ah_credentials::storage::write_account_credentials(
            credentials_config,
            account,
            candidate.agent_home_credentials,
            None,
            None,
        )
        .await
        .with_context(|| {
            format!(
                "Failed to re-import refreshed credentials from '{}' into account '{}'",
                candidate.agent_home_credential_path.display(),
                account.name
            )
        })?;

        tracing::info!(
            account = %account.name,
            agent = ?account.agent,
            source = %candidate.agent_home_credential_path.display(),
            "Re-imported refreshed credentials from AH-managed agent home"
        );

        Ok(true)
    }

    async fn read_stored_account_credentials_for_launch(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
    ) -> anyhow::Result<StoredAccountCredentialMaterial> {
        // An account the registry records as encrypted at rest has no passphrase
        // at launch; the unlocked vault holds the same credential (G9b).
        let registry_credentials =
            crate::credentials::vault_bridge::read_account_credentials_for_launch(
                credentials_config,
                account,
            )
            .await
            .context("Failed to read credentials from registry")?;
        let registry_credential_path = ah_credentials::storage::credential_file_path(
            credentials_config,
            &account.name,
            &account.agent,
            account.encrypted,
        )
        .context("Failed to resolve registry credential file path")?;

        // The AH-owned home whose native credential may be fresher than the
        // registry: the managed agent home, or for a host-home launch the
        // account's projection home while a launch is using it (a concurrent
        // launch of the same account, or this launch's own projection when
        // the proxy reads the account after the launch preflight refreshed
        // it). Its refreshes are re-imported by the same rules.
        let agent_home = if self.home_isolation.enabled() {
            Some(self.build_home_dir(account.agent)?)
        } else {
            Self::existing_host_home_projection(account)
        };
        let Some(agent_home) = agent_home else {
            let material = StoredAccountCredentialMaterial {
                credentials: registry_credentials,
                origin: StoredAccountCredentialOrigin::Registry,
                credential_path: registry_credential_path,
            };
            if let Some(host_material) = self
                .read_external_host_credentials_if_fresher(credentials_config, account, &material)
                .await?
            {
                return Ok(host_material);
            }
            return Ok(material);
        };
        let (agent_home_credential_path, agent_home_credentials) =
            match Self::freshest_agent_home_credentials(account.agent, &agent_home).await {
                Ok(Some(found)) => found,
                Ok(None) => {
                    let material = StoredAccountCredentialMaterial {
                        credentials: registry_credentials,
                        origin: StoredAccountCredentialOrigin::Registry,
                        credential_path: registry_credential_path,
                    };
                    if let Some(host_material) = self
                        .read_external_host_credentials_if_fresher(
                            credentials_config,
                            account,
                            &material,
                        )
                        .await?
                    {
                        return Ok(host_material);
                    }
                    return Ok(material);
                }
                Err(error) => {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        agent_home = %agent_home.display(),
                        error = %error,
                        "Ignoring unreadable AH-managed agent-home credentials and projecting registry credentials"
                    );
                    let material = StoredAccountCredentialMaterial {
                        credentials: registry_credentials,
                        origin: StoredAccountCredentialOrigin::Registry,
                        credential_path: registry_credential_path,
                    };
                    if let Some(host_material) = self
                        .read_external_host_credentials_if_fresher(
                            credentials_config,
                            account,
                            &material,
                        )
                        .await?
                    {
                        return Ok(host_material);
                    }
                    return Ok(material);
                }
            };

        let material = if Self::should_prefer_agent_home_credentials(
            credentials_config,
            account,
            AgentHomeCredentialCandidate {
                registry_credentials: &registry_credentials,
                agent_home_credentials: &agent_home_credentials,
                agent_home: &agent_home,
                agent_home_credential_path: &agent_home_credential_path,
                registry_credential_path: &registry_credential_path,
            },
        )
        .await?
        {
            StoredAccountCredentialMaterial {
                credentials: agent_home_credentials,
                origin: StoredAccountCredentialOrigin::AgentHome(
                    agent_home_credential_path.clone(),
                ),
                credential_path: agent_home_credential_path,
            }
        } else {
            StoredAccountCredentialMaterial {
                credentials: registry_credentials,
                origin: StoredAccountCredentialOrigin::Registry,
                credential_path: registry_credential_path,
            }
        };

        if let Some(host_material) = self
            .read_external_host_credentials_if_fresher(credentials_config, account, &material)
            .await?
        {
            return Ok(host_material);
        }

        Ok(material)
    }

    /// Project credentials from the registry to the agent's home directory.
    ///
    /// If the same AH-managed home already contains a newer credential file for
    /// the same projected account, the home copy is treated as authoritative and
    /// re-imported into the registry. This preserves token refreshes performed by
    /// third-party agents during earlier sessions while still keeping writes out
    /// of the user's real HOME.
    async fn copy_registry_credentials(
        &self,
        account: &ah_credentials::Account,
        agent_home: &Path,
    ) -> anyhow::Result<StoredAccountProjection> {
        use tokio::fs;

        let credentials_config = self.load_credentials_config()?;
        let material = self
            .read_stored_account_credentials_for_launch(&credentials_config, account)
            .await?;

        let target_path = Self::agent_home_credential_path(agent_home, account.agent);
        let mirror_paths: Vec<PathBuf> =
            Self::agent_home_credential_mirror_relative_paths(account.agent)
                .into_iter()
                .map(|relative| agent_home.join(relative))
                .collect();
        for path in std::iter::once(&target_path).chain(&mirror_paths) {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).await?;
            }
            // agy's token files sit under `.gemini/`, which also holds agy's
            // own state; keep the whole chain owner-only (0700) before any
            // token is written into it. Other agents keep their layout.
            if account.agent == AgentSoftware::AntiGravity {
                Self::restrict_credential_parent_dirs(agent_home, path).await?;
            }
        }

        let credentials_for_agent_home = if account.agent == AgentSoftware::Grok {
            match ah_credentials::provider_headers::grok_credential_info(&material.credentials) {
                Some(credential) if credential.auth_mode == AgentAuthMode::ApiKey => {
                    serde_json::json!({})
                }
                _ => material.credentials.clone(),
            }
        } else if account.agent == AgentSoftware::Opencode {
            // OpenCode reads `auth.json` entries only; an account stored in
            // another accepted shape is written in that one.
            ah_agents::opencode::auth_content_from_account(&material.credentials)
                .map(serde_json::Value::Object)
                .unwrap_or_else(|| material.credentials.clone())
        } else if account.agent == AgentSoftware::Claude
            && ah_credentials::provider_headers::claude_setup_token(&material.credentials).is_some()
        {
            // A setup-token is delivered as `CLAUDE_CODE_OAUTH_TOKEN` in the
            // launch environment, not as `.claude/.credentials.json` (whose
            // OAuth shape it does not have); never write the bare token there.
            serde_json::json!({})
        } else {
            material.credentials.clone()
        };
        if account.agent == AgentSoftware::Gemini {
            Self::project_gemini_oauth_files(agent_home, &material.credentials).await?;
        }

        match material.origin {
            StoredAccountCredentialOrigin::AgentHome(path)
                if path == target_path && credentials_for_agent_home == material.credentials =>
            {
                Self::set_owner_read_write_permissions(&target_path).await?;
            }
            StoredAccountCredentialOrigin::HostHome(path)
                if path == target_path && credentials_for_agent_home == material.credentials =>
            {
                Self::set_owner_read_write_permissions(&target_path).await?;
            }
            _ => {
                let credentials_json = serde_json::to_string_pretty(&credentials_for_agent_home)
                    .context("Failed to serialize credentials")?;

                Self::write_owner_only_file(&target_path, credentials_json.as_bytes())
                    .await
                    .context("Failed to write credentials to agent home")?;
            }
        }

        // Mirrors carry the same payload as the primary file (see
        // `agent_home_credential_mirror_relative_paths`). They are rewritten on
        // every projection so a stale copy left by an earlier account can never
        // be the one a stack of the agent reads.
        if !mirror_paths.is_empty() {
            let credentials_json = serde_json::to_string_pretty(&credentials_for_agent_home)
                .context("Failed to serialize credentials")?;
            for mirror_path in &mirror_paths {
                Self::write_owner_only_file(mirror_path, credentials_json.as_bytes())
                    .await
                    .with_context(|| {
                        format!(
                            "Failed to write credentials to agent home '{}'",
                            mirror_path.display()
                        )
                    })?;
            }
        }

        Self::write_agent_home_projection_marker(agent_home, account, &target_path).await?;

        tracing::info!(
            account = %account.name,
            agent = ?account.agent,
            target = %target_path.display(),
            "Projected stored account credentials to AH-managed agent home"
        );

        Ok(StoredAccountProjection {
            credential_path: target_path,
            credentials: material.credentials,
        })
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

    async fn prepare_direct_acp_session_launch(
        mut acp_command: AcpLaunchCommand,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<(AcpLaunchCommand, Vec<(String, String)>)> {
        let mut agent_env_vars = config.env_vars.clone();
        ah_agents::acp::AcpAgent::prepare_grok_acp_session_launch(
            &mut acp_command,
            config,
            &mut agent_env_vars,
        )
        .await
        .map_err(|error| anyhow::anyhow!("Failed to prepare ACP agent launch: {error}"))?;

        Ok((acp_command, agent_env_vars))
    }

    /// Run an ACP agent with task manager socket forwarding.
    ///
    /// This is used when `--task-manager-socket` is provided. Instead of exec'ing
    /// the agent directly, we spawn an AcpAgentSession and forward events to the socket.
    async fn run_acp_with_socket_forwarding(
        &self,
        config: AgentLaunchConfig,
        prepared_workspace: Option<&ah_fs_snapshots_traits::PreparedWorkspace>,
    ) -> anyhow::Result<()> {
        use ah_agents::AcpSessionConfig;
        use ah_core::task_manager::SessionEvent;
        use ah_core::task_manager_ipc::connect as ipc_connect;
        use ah_core::task_manager_wire::{
            RUNNER_PROTOCOL_VERSION_CURRENT, RegisterRunnerPayload, TaskManagerMessage,
        };
        use ah_domain_types::{AgentActivitySink, AgentActivitySource};

        // This process runs the ACP agent itself (`AcpAgentSession`), in a
        // process group of the agent's own, which none of the signals that
        // end this launcher reaches (the executor's retirement of the launch,
        // the recorder's termination of its PTY child, a hang-up). So a
        // launcher told to terminate retires the agent's group first:
        // SIGTERM, a second's grace, SIGKILL (`specs/REST-Service/API.md`
        // § "Task-level Pause / Resume / Stop"). Installed before the agent is
        // spawned, so its startup is covered too.
        if let Err(error) = ah_agents::agent_process_group::retire_agents_on_termination_signals() {
            tracing::warn!(
                %error,
                "Could not install ACP agent retirement on termination signals"
            );
        }

        let socket_path = self.task_manager_socket.as_ref().unwrap();
        // Use the passed session ID, or generate a new one if not provided
        let session_id = self
            .session_id
            .clone()
            .unwrap_or_else(|| format!("acp-session-{}", uuid::Uuid::new_v4()));

        info!(
            session_id = %session_id,
            socket_path = %socket_path.display(),
            "Starting ACP agent with task manager socket forwarding"
        );

        // Connect to the task manager socket
        let mut socket = ipc_connect(socket_path)
            .await
            .context("Failed to connect to task manager socket")?;

        // Register this ACP runner before sending events. Consumers still accept
        // the legacy raw session-id opener, but the versioned frame is the
        // durable daemon/runner protocol and preserves resume metadata.
        write_task_manager_message_bounded(
            &mut socket,
            &TaskManagerMessage::RegisterRunner(RegisterRunnerPayload {
                session_id: session_id.as_bytes().to_vec(),
                runner_protocol_version: RUNNER_PROTOCOL_VERSION_CURRENT,
                last_event_seq: 0,
            }),
        )
        .await
        .context("Failed to write task-manager runner registration")?;

        let (mut primary_socket_reader, writer) = tokio::io::split(socket);

        // Get the ACP agent command from config
        let acp_command = config
            .acp_stdio_command
            .clone()
            .ok_or_else(|| anyhow::anyhow!("No ACP agent command configured"))?;
        let (acp_command, agent_env_vars) =
            Self::prepare_direct_acp_session_launch(acp_command, &config).await?;

        // Build sandbox configuration from CLI arguments if sandbox mode is enabled.
        // This configuration is passed to the TerminalCommandExecutor which wraps
        // terminal commands (like `terminal/executeCommand` requests from the ACP agent)
        // with `ah sandbox` to enforce isolation.
        let sandbox_config = if self.sandbox {
            let allow_vms = self.allow_vms.or_else(|| self.allow_kvm.filter(|kvm| *kvm));
            Some(SandboxConfig {
                allow_network: self.allow_network,
                containers: self.allow_containers,
                vm: allow_vms,
                allow_kvm: self.allow_kvm,
                rw_paths: self.mount_rw.iter().map(|p| p.to_string_lossy().to_string()).collect(),
                ..SandboxConfig::default()
            })
        } else {
            None
        };

        // Create ACP session configuration
        let session_config = AcpSessionConfig {
            agent_command: acp_command.clone(),
            workspace_dir: Some(config.working_dir.clone()),
            session_socket_dir: ah_agents::default_session_socket_dir(),
            sandbox_config,
            initial_prompt: config.prompt.clone(),
            protocol_version: 1,
            pty_cols: 120,
            pty_rows: 40,
            session_socket_grace_period_ms: 5000,
            backlog_size: 0,
            event_cache_size: 0,
            task_manager_socket: self.task_manager_socket.clone(),
            agent_env_vars,
        };

        // Create and start ACP session
        info!("Creating AcpAgentSession with config: {:?}", session_config);
        let mut session = ah_agents::AcpAgentSession::new(session_id.clone(), session_config)
            .context("Failed to create ACP session")?;
        info!("AcpAgentSession created successfully");

        // ACP EndTurn is repromptable by default. A direct non-interactive
        // launch has deliberately disabled the reverse prompt subscriber, so
        // make its first completed turn terminal; interactive launches retain
        // the process for durable follow-up delivery.
        session.set_terminate_after_turn(self.non_interactive && config.prompt.is_some());
        // Only an explicit request selects a model; otherwise the bridge keeps
        // the agent's own default (specs/Model-Selection.md). The one model
        // Agent Harbor pins itself (`remote_proxy_model`) is not a request, so a
        // bridge without model selection may keep its own.
        session.set_initial_model_is_pinned(
            [
                &self.model,
                &self.claude_model,
                &self.codex_model,
                &self.gemini_model,
                &self.grok_model,
                &self.muse_model,
                &self.zcode_model,
                &self.copilot_model,
            ]
            .iter()
            .all(|model| {
                model
                    .as_deref()
                    .is_none_or(|value| value.trim().is_empty() || value == "default")
            }),
        );
        session.set_initial_model(
            config
                .model
                .clone()
                .filter(|model| !model.trim().is_empty() && model != "default"),
        );

        // Drive the session's terminal/fs routing via the single `CommandRedirect`
        // DECISION rather than only the ambient env. The parent (`ah ssh` /
        // `ah task`) built one `CommandRedirect::Remote` and serialized its
        // command-exec socket into this subprocess's env (via
        // `CommandRedirect::agent_env`); we reconstruct the same decision here and
        // hand it to the session so the terminal/create + fs/read|write handlers
        // are steered by the redirect object. The env remains the transport (the
        // command-trace shim protocol is env-based) and the session's own
        // resolver still falls back to the same var, so behavior is unchanged for
        // `Local` — this centralizes the decision, it does not move the transport.
        let command_redirect = ah_running_agent::CommandRedirect::from_agent_env();
        if command_redirect != ah_running_agent::CommandRedirect::Local {
            info!(
                ?command_redirect,
                "ACP session command routing driven by CommandRedirect"
            );
        }
        session.set_command_redirect(command_redirect);

        // Create channel for events
        let (event_tx, mut event_rx) =
            tokio::sync::mpsc::unbounded_channel::<(String, SessionEvent)>();

        // Spawn background task to write to socket. We store the handle so we can
        // await it after the session ends to ensure all events are flushed.
        let mut writer = writer;
        let socket_writer_task = tokio::spawn(async move {
            while let Some((sid, event)) = event_rx.recv().await {
                if let Some(session_event) = task_event_to_session_event(&sid, &event) {
                    let msg = TaskManagerMessage::SessionEvent(session_event);
                    write_task_manager_message_bounded(&mut writer, &msg).await?;
                }
            }

            // Flush every event and then announce the producer drain. The task
            // manager treats that barrier as the publication point: only then
            // can it know that the last status frame is the process-exit status
            // rather than an earlier turn-level failure.
            //
            // `finish_producer_stream` sends the explicit
            // `TaskManagerMessage::ProducerDrained` frame *and* attempts the
            // transport half-close, because a Windows named pipe cannot
            // half-close at all and a task manager predating the frame only
            // understands EOF.
            match tokio::time::timeout(
                TASK_MANAGER_SOCKET_WRITE_TIMEOUT,
                ah_core::task_manager_wire::finish_producer_stream(&mut writer),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "task-manager producer drain timed out after {} seconds",
                        TASK_MANAGER_SOCKET_WRITE_TIMEOUT.as_secs()
                    ),
                )),
            }
        });

        // Create simple sink that sends to channel
        struct ChannelSink {
            tx: tokio::sync::mpsc::UnboundedSender<(String, SessionEvent)>,
        }

        impl AgentActivitySink<SessionEvent> for ChannelSink {
            fn on_event(&mut self, session_id: &str, event: &SessionEvent) -> bool {
                self.tx.send((session_id.to_string(), event.clone())).is_ok()
            }

            fn on_session_ended(&mut self, _session_id: &str, _exit_code: Option<i32>) {
                // Channel will be dropped when sink is dropped
            }
        }

        // If workspace was provisioned by the agent, emit WorkspacePrepared so
        // the REST executor (and test harness) learns the actual branch path.
        if let Some(ws) = prepared_workspace {
            let working_copy = match ws.working_copy {
                ah_domain_types::WorkingCopyMode::CowOverlay => "overlay",
                ah_domain_types::WorkingCopyMode::Worktree => "worktree",
                ah_domain_types::WorkingCopyMode::InPlace => "in_place",
                ah_domain_types::WorkingCopyMode::Isolated => "isolated",
            };
            let provider = format!("{:?}", ws.provider).to_lowercase();
            let _ = event_tx.send((
                session_id.clone(),
                SessionEvent::WorkspacePrepared {
                    working_dir: ws.exec_path.clone(),
                    working_copy: working_copy.to_string(),
                    provider: provider.clone(),
                    ts: chrono::Utc::now(),
                },
            ));
            info!(
                "Emitted WorkspacePrepared event for branch path: {}",
                ws.exec_path.display()
            );

            // Record the resolved provider (and, for a bound clone, its dataset)
            // onto the session row. `register_launch` wrote the row before this
            // clone existed and set a provider only for a `--branch` launch, so
            // without this an auto/isolated launch read back as `in_place` and a
            // safe isolated run could not be told from one editing the host
            // checkout. See `crate::run_sessions::RunSessions::record_workspace`
            // and issues/2026-11-01-ah-session-show-labels-an-isolated-mount-over-clone-as-provider-in-place.org.
            let is_in_place = ws.working_copy == ah_domain_types::WorkingCopyMode::InPlace;
            let recorded_provider = if is_in_place {
                "in_place".to_string()
            } else {
                provider.clone()
            };
            let clone_dataset = if is_in_place {
                None
            } else {
                crate::run_sessions::clone_dataset_from_cleanup_token(&ws.cleanup_token)
            };
            if let Some(runs) = crate::run_sessions::RunSessions::open(&session_id).await {
                let bound =
                    clone_dataset.as_deref().map(|dataset| (ws.exec_path.as_path(), dataset));
                runs.record_workspace(&recorded_provider, &ws.exec_path, bound).await;
            }
        }

        // Attach the forwarding sink
        let sink = Box::new(ChannelSink { tx: event_tx });
        session.attach_sink(sink);

        // Start the session
        info!("Starting ACP session...");
        if let Err(error) = session.start().await {
            session.detach_sinks();
            drop(session);
            drop(primary_socket_reader);
            match socket_writer_task.await {
                Ok(Ok(())) => {}
                Ok(Err(writer_error)) => {
                    tracing::warn!(%writer_error, "Socket writer failed during ACP startup cleanup");
                }
                Err(writer_error) => {
                    tracing::warn!(%writer_error, "Socket writer task failed during ACP startup cleanup");
                }
            }
            return Err(error).context("Failed to start ACP session");
        }
        info!("ACP session started, waiting for completion or follow-up prompts...");

        let (prompt_tx, mut prompt_rx) =
            tokio::sync::mpsc::channel::<DirectSocketPrompt>(ACP_PROMPT_QUEUE_CAPACITY);
        let socket_reader_task = if direct_acp_structured_prompt_enabled(
            self.non_interactive,
            self.prompt.is_some(),
        ) {
            // Structured follow-up prompts travel on a dedicated reverse channel.
            // Register only after the ACP session has started: registration is the
            // readiness signal observed by the task manager, so it must not be
            // visible while there is not yet a consumer capable of dispatching a
            // frame through `session.send_prompt`.
            let prompt_socket = async {
                let mut prompt_socket = ah_core::task_manager_ipc::connect_trusted(socket_path)
                    .await
                    .context("connect structured-prompt subscriber socket")?;
                write_prompt_subscriber_registration(&mut prompt_socket, &session_id)
                    .await
                    .context("write structured-prompt registration")?;
                match tokio::time::timeout(
                    TASK_MANAGER_SOCKET_READ_TIMEOUT,
                    TaskManagerMessage::read_from(&mut prompt_socket),
                )
                .await
                {
                    Ok(Ok(TaskManagerMessage::PromptSubscriberReady(1))) => {}
                    Ok(Ok(other)) => {
                        anyhow::bail!("unexpected structured-prompt readiness frame: {other:?}")
                    }
                    Ok(Err(error)) => return Err(error.into()),
                    Err(_) => anyhow::bail!("structured-prompt readiness timed out"),
                }
                anyhow::Ok(prompt_socket)
            }
            .await;
            match prompt_socket {
                Err(error) => {
                    // This launcher has no viewer, so the reverse socket is
                    // its only possible follow-up source. Continuing after a
                    // failed registration would leave a headless ACP process
                    // alive after EndTurn with no way to prompt it again.
                    tracing::error!(
                        session_id = %session_id,
                        %error,
                        "Structured-prompt reverse channel unavailable"
                    );
                    drop(prompt_tx);
                    let stop_result = session.stop().await;
                    session.detach_sinks();
                    drop(session);
                    drop(primary_socket_reader);
                    match socket_writer_task.await {
                        Ok(Ok(())) => {}
                        Ok(Err(writer_error)) => {
                            tracing::warn!(%writer_error, "Socket writer failed during prompt setup cleanup");
                        }
                        Err(writer_error) => {
                            tracing::warn!(%writer_error, "Socket writer task failed during prompt setup cleanup");
                        }
                    }
                    return match stop_result {
                        Ok(()) => Err(error).context("establish structured-prompt reverse channel"),
                        Err(stop_error) => Err(error).context(format!(
                            "establish structured-prompt reverse channel; stopping the started ACP session also failed: {stop_error}"
                        )),
                    };
                }
                Ok(mut prompt_socket) => {
                    // Spawn a task that reads control frames from the dedicated prompt socket
                    // and forwards SendPrompt requests into a channel. The launcher's main
                    // task drains the channel and dispatches into `session.send_prompt`.
                    // This is the back half of `TaskManager::send_prompt`: successful reads
                    // are dispatched through the ACP session's structured prompt API.
                    let session_id_for_socket_reader = session_id.clone();
                    let replay_cache =
                        ah_core::structured_prompt::PromptOperationReplayCache::default();
                    let socket_reader_task = tokio::spawn(async move {
                        loop {
                            let frame = tokio::time::timeout(
                                TASK_MANAGER_SOCKET_READ_TIMEOUT,
                                TaskManagerMessage::read_from(&mut prompt_socket),
                            )
                            .await;
                            match frame {
                                Ok(Ok(TaskManagerMessage::SendPromptOperation(operation))) => {
                                    let operation_id =
                                        match String::from_utf8(operation.operation_id) {
                                            Ok(id) if !id.is_empty() => id,
                                            _ => break,
                                        };
                                    let prompt = operation.prompt;
                                    let outcome = match replay_cache
                                        .classify(&operation_id, &prompt)
                                    {
                                        ah_core::structured_prompt::PromptOperationReplay::Completed(
                                            outcome,
                                        ) => outcome,
                                        ah_core::structured_prompt::PromptOperationReplay::PayloadConflict => {
                                            ah_core::structured_prompt::PromptWriteOutcome::Ambiguous(
                                                format!(
                                                    "stable operation {operation_id} was replayed with a different prompt"
                                                ),
                                            )
                                        }
                                        ah_core::structured_prompt::PromptOperationReplay::Fresh => {
                                            let text = match std::str::from_utf8(&prompt) {
                                                Ok(text) => text.to_string(),
                                                Err(_) => break,
                                            };
                                            let (completed, completion) =
                                                tokio::sync::oneshot::channel();
                                            let queued = tokio::time::timeout(
                                                ACP_PROMPT_QUEUE_TIMEOUT,
                                                prompt_tx.send(DirectSocketPrompt {
                                                    operation_id: operation_id.clone(),
                                                    text,
                                                    completed,
                                                }),
                                            )
                                            .await;
                                            let outcome = match queued {
                                                Ok(Ok(())) => match tokio::time::timeout(
                                                    ACP_PROMPT_DISPATCH_TIMEOUT
                                                        + std::time::Duration::from_secs(1),
                                                    completion,
                                                )
                                                .await
                                                {
                                                    Ok(Ok(Ok(()))) => ah_core::structured_prompt::PromptWriteOutcome::Accepted,
                                                    Ok(Ok(Err(error))) => ah_core::structured_prompt::PromptWriteOutcome::Ambiguous(error),
                                                    Ok(Err(_)) => ah_core::structured_prompt::PromptWriteOutcome::Ambiguous(
                                                        "ACP dispatch loop closed".to_string(),
                                                    ),
                                                    Err(_) => ah_core::structured_prompt::PromptWriteOutcome::Ambiguous(
                                                        "ACP dispatch completion timed out".to_string(),
                                                    ),
                                                },
                                                Ok(Err(_)) => ah_core::structured_prompt::PromptWriteOutcome::ExplicitlyRejected(
                                                    "ACP dispatch queue closed before enqueue".to_string(),
                                                ),
                                                Err(_) => ah_core::structured_prompt::PromptWriteOutcome::ExplicitlyRejected(
                                                    "ACP dispatch queue timed out before enqueue".to_string(),
                                                ),
                                            };
                                            replay_cache.record(
                                                &operation_id,
                                                &prompt,
                                                &outcome,
                                            );
                                            outcome
                                        }
                                    };
                                    let (ack_status, ack_detail) = outcome.acknowledgement_fields();
                                    let ack = TaskManagerMessage::PromptDeliveryAck(
                                        ah_core::task_manager_wire::PromptDeliveryAckPayload {
                                            operation_id: operation_id.into_bytes(),
                                            accepted: ack_status,
                                            detail: ack_detail,
                                        },
                                    );
                                    if write_task_manager_message_bounded(&mut prompt_socket, &ack)
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Ok(Ok(other)) => {
                                    tracing::trace!(
                                        session_id = %session_id_for_socket_reader,
                                        ?other,
                                        "Ignoring non-SendPrompt frame on launcher socket reader"
                                    );
                                }
                                Ok(Err(e)) => {
                                    if e.kind() != std::io::ErrorKind::UnexpectedEof {
                                        tracing::debug!(
                                            session_id = %session_id_for_socket_reader,
                                            error = %e,
                                            "Task-manager socket reader exited"
                                        );
                                    }
                                    break;
                                }
                                Err(_) => {
                                    tracing::debug!(
                                        session_id = %session_id_for_socket_reader,
                                        "Task-manager prompt socket read timed out"
                                    );
                                    break;
                                }
                            }
                        }
                    });
                    Some(socket_reader_task)
                }
            }
        } else {
            // REST-created direct sessions are one-turn noninteractive
            // launches. Leaving this sender alive would not advertise a
            // socket, but dropping it also makes the disabled state explicit.
            drop(prompt_tx);
            None
        };

        // An **empty start**'s role prompt rides its first follow-up. The
        // specification's `assembly` channel prepends the role's instructions
        // "to the initial user turn"; a session started empty has not had one
        // yet, so its initial user turn is the first `ah session prompt`. Taken
        // once — `take()` — so the second prompt is an ordinary prompt and the
        // role is not restated on every turn.
        let mut role_preamble = self.role_preamble_for_first_follow_up()?;
        if let Some(reporting) =
            crate::sub_session_reporting::pending_preamble(&config, &self.ah_lib)?
        {
            role_preamble = Some(match role_preamble {
                Some(role) => format!("{role}\n\n{reporting}"),
                None => reporting,
            });
        }

        // Drive the session until it ends, while concurrently dispatching any
        // SendPrompt frames that arrive from the task manager.
        let prompt_channel_open = socket_reader_task.is_some();
        let session_result = loop {
            tokio::select! {
                biased;
                prompt = prompt_rx.recv(), if prompt_channel_open => {
                    match prompt {
                        Some(mut prompt) => {
                            prompt.text = Self::prepend_role_preamble(
                                &mut role_preamble,
                                &prompt.text,
                            );
                            if let Err(error) = dispatch_direct_socket_prompt(&mut session, prompt).await {
                                tracing::error!(
                                    session_id = %session_id,
                                    %error,
                                    "Failed to dispatch SendPrompt into ACP session; revoking subscriber"
                                );
                                break Err(error);
                            }
                        }
                        None => {
                            // This direct launcher has no viewer. Once its only
                            // follow-up source disappears it must revoke the
                            // lease and stop the ACP child instead of becoming
                            // a headless process that can never be prompted.
                            // Give a simultaneously exiting child a short
                            // chance to publish its authoritative status so a
                            // normal two-socket teardown is not mislabeled.
                            match tokio::time::timeout(
                                std::time::Duration::from_millis(250),
                                session.run_until_ended(),
                            )
                            .await
                            {
                                Ok(result) => break result.context("ACP session failed"),
                                Err(_) => break Err(anyhow::anyhow!(
                                    "structured-prompt source closed while ACP session was running"
                                )),
                            }
                        }
                    }
                }
                res = session.run_until_ended() => {
                    // Successful turns remain repromptable. Process termination
                    // or a failed turn ends this consumer so the owner publishes
                    // its terminal report and monitor notification.
                    break res.context("ACP session failed");
                }
            }
        };

        if session_result.is_ok() {
            info!("ACP session completed");
        } else if let Err(error) = session.stop().await {
            tracing::warn!(%error, "Failed to stop ACP session after run failure");
        }

        // Explicitly detach sinks to close the channel sender.
        // The sinks field is Arc<Mutex<Vec<...>>> so dropping the session alone
        // won't close the channel because spawned tasks hold references to the Arc.
        // By calling detach_sinks(), we clear the sinks vector which drops our
        // ChannelSink, closing the channel and allowing the socket writer task to exit.
        session.detach_sinks();
        drop(session);

        // First flush every recorder event, then wait until the task manager has
        // applied the terminal status. Only after that authoritative lifecycle
        // point may the dedicated prompt connection disappear. This prevents an
        // externally visible Running-without-subscriber interval after exit.
        let writer_result = match socket_writer_task.await {
            Ok(result) => result
                .map_err(anyhow::Error::from)
                .context("flush terminal ACP session events to the task manager"),
            Err(error) => {
                Err(anyhow::Error::from(error).context("task-manager socket writer task failed"))
            }
        };
        let prompt_shutdown_result = match socket_reader_task {
            Some(socket_reader_task) if writer_result.is_ok() => {
                revoke_prompt_subscriber_after_terminal_publication(
                    &mut primary_socket_reader,
                    socket_reader_task,
                )
                .await
            }
            Some(socket_reader_task) => abort_prompt_socket_reader(socket_reader_task).await,
            None => Ok(()),
        };
        drop(primary_socket_reader);

        let socket_shutdown_result = match (writer_result, prompt_shutdown_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) => Err(error),
            (Ok(()), Err(error)) => Err(error),
            (Err(error), Err(prompt_error)) => Err(error.context(format!(
                "structured-prompt subscriber shutdown also failed: {prompt_error:#}"
            ))),
        };
        match (session_result, socket_shutdown_result) {
            (Ok(()), Ok(())) => {}
            (Err(error), Ok(())) => return Err(error),
            (Ok(()), Err(error)) => return Err(error),
            (Err(error), Err(shutdown_error)) => {
                return Err(error.context(format!(
                    "task-manager socket shutdown also failed: {shutdown_error:#}"
                )));
            }
        }

        info!(session_id = %session_id, "ACP session completed, all events flushed");

        Ok(())
    }

    /// Execute the agent inside a devcontainer sandbox.
    ///
    /// This method provides full container-based isolation for agent execution by:
    /// 1. Locating the `devcontainer.json` in the workspace (or its parent directories)
    /// 2. Starting the devcontainer via Docker or Podman
    /// 3. Bootstrapping the REST access point (`ah webui`) inside the container
    /// 4. Creating a task via the container's REST API
    /// 5. Polling task status until completion and streaming output
    ///
    /// The container's internal `StartingPointProvider` handles workspace management,
    /// so no remote provider bridging is needed. The host communicates with the
    /// containerized agent exclusively through the REST API on the forwarded port.
    ///
    /// See <https://containers.dev/implementors/json_reference/> for the devcontainer
    /// specification and `crates/ah-devcontainer/` for the lifecycle manager.
    async fn run_in_devcontainer(
        &self,
        config: AgentLaunchConfig,
        agent_software: AgentSoftware,
        emit_recorder_lifecycle: bool,
        daemon_context: Option<VmSessionDaemonContext>,
    ) -> anyhow::Result<()> {
        // SC22 D4: the SC10 legacy dual-REST-hop devcontainer path
        // (host daemon → in-container `ah webui` → in-container
        // `POST /api/v1/agents/sessions`) and its
        // `AH_DEVCONTAINER_LEGACY_REST_HOP=1` opt-in have been removed
        // (the "one release" grace window from SC10 has expired). All
        // devcontainer dispatches now route through the unified
        // `POST /api/v1/vm-sessions/launch` pipeline that VMs use — the
        // in-container enrollment-daemon dials the host's fleet QUIC
        // port and the server dispatches `ExecuteAgent` over the
        // retained QUIC connection.
        self.run_in_devcontainer_via_unified_launcher(
            config,
            agent_software,
            emit_recorder_lifecycle,
            daemon_context,
        )
        .await
    }

    /// Run legacy agent implementations (not yet migrated to ah-agents).
    ///
    /// This function is intentionally kept and may not have any current call sites.
    /// It serves as a placeholder for legacy agents that have not yet been
    /// migrated to the unified `ah-agents` framework. For the migration status
    /// and implementation plan of these agents, see `AGENTS.md`.
    ///
    /// The `#[allow(dead_code)]` attribute is used here to avoid compiler
    /// warnings while the migration is in progress. Once all legacy agents are
    /// either fully migrated or definitively dropped, this function should be
    /// revisited and either implemented or removed.
    #[allow(dead_code)]
    async fn run_legacy_agent(&self, agent_software: AgentSoftware) -> anyhow::Result<()> {
        match agent_software {
            AgentSoftware::Qwen => anyhow::bail!("Qwen agent is not yet implemented"),
            AgentSoftware::Goose => anyhow::bail!("Goose agent is not yet implemented"),
            _ => Ok(()),
        }
    }

    /// SC10: dispatch a `--sandbox-type devcontainer` invocation
    /// through the same unified `POST /api/v1/vm-sessions/launch`
    /// pipeline that `--sandbox-type vm` uses. The handler then drives
    /// the JWT mint + bootstrap-carrier stage + container boot +
    /// enrollment-await + `ExecuteAgent` dispatch identically — only
    /// the launcher implementation on the server side differs
    /// (`DevcontainerSessionLauncher` instead of
    /// `TartVmSessionLauncher`).
    ///
    /// This is the SC10 replacement for the pre-SC10
    /// [`Self::run_in_devcontainer`] dual-REST-hop path. SC22 D4 retired
    /// the legacy dual-REST-hop path entirely; the
    /// `AH_DEVCONTAINER_LEGACY_REST_HOP=1` env-var escape hatch is
    /// gone, all devcontainer dispatches now route through this method.
    ///
    /// Concretely: this method is a thin wrapper around
    /// [`Self::run_vm_task`] that overrides the
    /// `vm_orchestrator` token the launcher sees on the server side
    /// to `"devcontainer"`, so the routing launcher
    /// (`RoutingVmSessionLauncher`) dispatches to the Docker/Podman
    /// implementation rather than the VM one.
    async fn run_in_devcontainer_via_unified_launcher(
        &self,
        config: AgentLaunchConfig,
        agent_software: AgentSoftware,
        emit_recorder_lifecycle: bool,
        daemon_context: Option<VmSessionDaemonContext>,
    ) -> anyhow::Result<()> {
        // The DB-backed recipe path owns the base-image choice. The legacy
        // launcher dispatches only a selected or newly materialized project
        // Layer-4 image, never a public devcontainer fallback.
        let (remote_credentials, starting_point_image, guest_relay) = self
            .prepare_guest_launch(agent_software, &config, || {
                self.resolve_devcontainer_starting_point_image(
                    &config.working_dir,
                    emit_recorder_lifecycle,
                )
            })
            .await?;

        let mut overridden = self.clone();
        overridden.vm_orchestrator = "devcontainer".to_string();

        tracing::info!(
            image = %starting_point_image.image_ref,
            starting_point_id = %starting_point_image.selection.starting_point_id,
            "SC10: dispatching devcontainer session via unified vm-sessions/launch"
        );

        // We don't need a `VmOrchestrator` here — the launcher on the
        // server side does the container boot. Pass a typed image
        // reference as the `vm_id` argument so the REST request body's
        // `vm_name` field carries the OCI reference.
        let vm_id: ah_vm::VmId = starting_point_image.image_ref.clone();
        let result = Self::run_vm_task(
            &vm_id,
            VmStartingPointLaunch {
                base_image: None,
                selection: Some(&starting_point_image.selection),
            },
            &config,
            agent_software,
            &overridden,
            Some(remote_credentials),
            daemon_context.as_ref(),
        )
        .await;
        // RLP-AREQ5: the guest's session is over, and so is its relay.
        if let Some(relay) = guest_relay {
            relay.shutdown().await;
        }
        result
    }

    async fn resolve_devcontainer_starting_point_image(
        &self,
        working_dir: &Path,
        emit_recorder_lifecycle: bool,
    ) -> anyhow::Result<RemoteStartingPointImage> {
        let dirty = matches!(self.starting_point.as_ref(), Some(StartingPointMode::Dirty));
        let mode = if dirty { "dirty" } else { "clean" };
        let lifecycle = RecorderLifecycleSink::from_agent_args(self, emit_recorder_lifecycle);
        resolve_devcontainer_starting_point_image_with(
            self.from_snapshot.as_deref(),
            self.starting_point.as_ref(),
            {
                let start_dir = working_dir.to_path_buf();
                let lifecycle = lifecycle.clone();
                move |selection_mode| {
                    let lifecycle = lifecycle.clone();
                    async move {
                        let runtime = StartingPointRuntimeSelector::new(
                            StartingPointArtifactKind::OciImage,
                            StartingPointExecutionEnvironmentKind::Devcontainer,
                        );
                        let selected = select_remote_starting_point_image(
                            &start_dir,
                            selection_mode,
                            runtime,
                            &["oci"],
                        )
                        .await?;
                        if let Some(selected) = selected.as_ref() {
                            let selection_mode =
                                starting_point_image_selection_mode_label(selection_mode);
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "devcontainer {selection_mode} starting-point artifact selected: {} ({})",
                                    selected.image_ref,
                                    selected.selection.starting_point_id
                                ))
                                .await;
                        }
                        Ok(selected)
                    }
                }
            },
            {
                let lifecycle = lifecycle.clone();
                move |id| {
                    let lifecycle = lifecycle.clone();
                    let id = id.to_string();
                    async move {
                        let runtime = StartingPointRuntimeSelector::new(
                            StartingPointArtifactKind::OciImage,
                            StartingPointExecutionEnvironmentKind::Devcontainer,
                        );
                        let selected =
                            select_exact_remote_starting_point_image(&id, runtime, &["oci"])
                                .await?;
                        lifecycle
                            .log_remote_starting_point(format!(
                                "devcontainer specific starting-point artifact selected: {} ({})",
                                selected.image_ref,
                                selected.selection.starting_point_id
                            ))
                            .await;
                        Ok(selected)
                    }
                }
            },
            {
                let lifecycle = lifecycle.clone();
                move |image_ref: String| {
                    let lifecycle = lifecycle.clone();
                    async move {
                        let display_ref = image_ref.clone();
                        let available = tokio::task::spawn_blocking(move || {
                            let orch = ah_vm::backends::docker::DockerOrchestrator::detect()
                                .ok_or_else(|| {
                                    anyhow::anyhow!(
                                        "devcontainer starting-point image availability probe requires docker, podman, or nerdctl on PATH"
                                    )
                                })?;
                            orch.image_exists(&image_ref).map_err(anyhow::Error::from)
                        })
                        .await
                        .map_err(|err| {
                            anyhow::anyhow!(
                                "devcontainer starting-point image availability probe panicked: {err}"
                            )
                        })?
                        .with_context(|| {
                            format!(
                                "probe devcontainer starting-point image availability for {display_ref}"
                            )
                        })?;

                        if !available {
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "devcontainer starting-point artifact is stale in selected backend and will be ignored: {display_ref}"
                                ))
                                .await;
                        }
                        Ok(available)
                    }
                }
            },
            || {
                let start_dir = working_dir.to_path_buf();
                let lifecycle = lifecycle.clone();
                async move {
                    lifecycle
                        .log_remote_starting_point(format!(
                            "devcontainer {mode} starting-point materialization started"
                        ))
                        .await;
                    let result = tokio::task::spawn_blocking(move || {
                        materialize_devcontainer_starting_point_image(&start_dir, dirty)
                    })
                    .await
                    .map_err(|err| {
                        anyhow::anyhow!(
                            "{} devcontainer starting-point materialization task panicked: {err}",
                            if dirty { "dirty" } else { "clean" }
                        )
                    })?;
                    match result {
                        Ok(selected) => {
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "devcontainer {mode} starting-point materialization completed: {} ({})",
                                    selected.image_ref,
                                    selected.selection.starting_point_id
                                ))
                                .await;
                            Ok(selected)
                        }
                        Err(err) => {
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "devcontainer {mode} starting-point materialization failed: {err:#}"
                                ))
                                .await;
                            Err(err)
                        }
                    }
                }
            },
        )
        .await
    }

    async fn resolve_vm_starting_point_image(
        &self,
        working_dir: &Path,
        emit_recorder_lifecycle: bool,
    ) -> anyhow::Result<Option<RemoteStartingPointImage>> {
        if !supports_legacy_linux_vm_starting_points(&self.vm_orchestrator, &self.vm_guest_os) {
            if let Some(snapshot) = self.from_snapshot.as_deref() {
                anyhow::bail!(
                    "remote VM --from-snapshot '{snapshot}' is not supported by the selected \
                     VM runtime; the legacy image resolver currently supports production-backed \
                     QEMU launches on Linux and explicit Tart Linux launches on macOS"
                );
            }
            if !matches!(
                self.starting_point.as_ref(),
                None | Some(StartingPointMode::Auto)
            ) {
                anyhow::bail!(
                    "the selected VM runtime does not support legacy image-backed starting \
                     points; use QEMU on Linux or explicit Tart with --vm-guest-os linux on \
                     macOS, or use the REST task-launch path for other image providers"
                );
            }
            return Ok(None);
        }
        let dirty = matches!(self.starting_point.as_ref(), Some(StartingPointMode::Dirty));
        let mode = if dirty { "dirty" } else { "clean" };
        let accepted_providers = legacy_linux_vm_starting_point_providers(&self.vm_orchestrator);
        anyhow::ensure!(
            !accepted_providers.is_empty(),
            "no production starting-point provider is configured for VM orchestrator '{}'",
            self.vm_orchestrator
        );
        let lifecycle = RecorderLifecycleSink::from_agent_args(self, emit_recorder_lifecycle);
        resolve_vm_starting_point_image_with(
            self.from_snapshot.as_deref(),
            self.starting_point.as_ref(),
            self.vm_name.as_deref(),
            {
                let start_dir = working_dir.to_path_buf();
                let lifecycle = lifecycle.clone();
                move |selection_mode| {
                    let lifecycle = lifecycle.clone();
                    async move {
                        let runtime = StartingPointRuntimeSelector::new(
                            StartingPointArtifactKind::LocalVmImage,
                            StartingPointExecutionEnvironmentKind::LocalVm,
                        );
                        let selected = select_remote_starting_point_image(
                            &start_dir,
                            selection_mode,
                            runtime,
                            accepted_providers,
                        )
                        .await?;
                        if let Some(selected) = selected.as_ref() {
                            let selection_mode =
                                starting_point_image_selection_mode_label(selection_mode);
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "VM {selection_mode} starting-point artifact selected: {} ({})",
                                    selected.image_ref,
                                    selected.selection.starting_point_id
                                ))
                                .await;
                        }
                        Ok(selected)
                    }
                }
            },
            {
                let lifecycle = lifecycle.clone();
                move |id| {
                    let lifecycle = lifecycle.clone();
                    let id = id.to_string();
                    async move {
                        let runtime = StartingPointRuntimeSelector::new(
                            StartingPointArtifactKind::LocalVmImage,
                            StartingPointExecutionEnvironmentKind::LocalVm,
                        );
                        let selected = select_exact_remote_starting_point_image(
                            &id,
                            runtime,
                            accepted_providers,
                        )
                        .await?;
                        lifecycle
                            .log_remote_starting_point(format!(
                                "VM specific starting-point artifact selected: {} ({})",
                                selected.image_ref,
                                selected.selection.starting_point_id
                            ))
                            .await;
                        Ok(selected)
                    }
                }
            },
            {
                let args = self.clone();
                let lifecycle = lifecycle.clone();
                move |image_ref: String| {
                    let args = args.clone();
                    let lifecycle = lifecycle.clone();
                    async move {
                        let display_ref = image_ref.clone();
                        let result = tokio::task::spawn_blocking(move || {
                            let orch = args.create_vm_orchestrator()?;
                            match orch.image_digest(&image_ref) {
                                Ok(_digest) => Ok(true),
                                Err(ah_vm::VmError::NotFound(_)) => Ok(false),
                                Err(err) => Err(anyhow::anyhow!(err)),
                            }
                        })
                        .await
                        .map_err(|err| {
                            anyhow::anyhow!(
                                "VM starting-point image availability probe panicked: {err}"
                            )
                        })?;

                        match result {
                            Ok(true) => Ok(true),
                            Ok(false) => {
                                lifecycle
                                    .log_remote_starting_point(format!(
                                        "VM starting-point artifact is stale in selected backend and will be ignored: {display_ref}"
                                    ))
                                    .await;
                                Ok(false)
                            }
                            Err(err) => Err(err).with_context(|| {
                                format!(
                                    "probe VM starting-point image availability for {display_ref}"
                                )
                            }),
                        }
                    }
                }
            },
            || {
                let start_dir = working_dir.to_path_buf();
                let args = self.clone();
                let lifecycle = lifecycle.clone();
                async move {
                    lifecycle
                        .log_remote_starting_point(format!(
                            "VM {mode} starting-point materialization started"
                        ))
                        .await;
                    let result = tokio::task::spawn_blocking(move || {
                        let orch = args.create_vm_orchestrator()?;
                        let backend = Some(orch.id().to_string());
                        let orch: Arc<dyn VmOrchestrator> = orch.into();
                        materialize_vm_starting_point_image(&start_dir, orch, backend, dirty)
                    })
                    .await
                    .map_err(|err| {
                        anyhow::anyhow!(
                            "{} VM starting-point materialization task panicked: {err}",
                            if dirty { "dirty" } else { "clean" }
                        )
                    })?;
                    match result {
                        Ok(selected) => {
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "VM {mode} starting-point materialization completed: {} ({})",
                                    selected.image_ref,
                                    selected.selection.starting_point_id
                                ))
                                .await;
                            Ok(selected)
                        }
                        Err(err) => {
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "VM {mode} starting-point materialization failed: {err:#}"
                                ))
                                .await;
                            Err(err)
                        }
                    }
                }
            },
        )
        .await
    }

    /// Run the agent inside a virtual machine using the VM orchestrator.
    ///
    /// This method follows the same pattern as [`run_in_devcontainer`] but uses
    /// a [`VmOrchestrator`] backend instead of Docker/Podman. The flow is:
    ///
    /// 1. Detect or create the VM orchestrator backend.
    /// 2. Get an existing VM (by name) or create a temporary one.
    /// 3. Ensure the VM is running.
    /// 4. Bootstrap the REST access point inside the VM.
    /// 5. Create a task via the VM's REST API.
    /// 6. Stream output until the task completes.
    /// 7. Clean up the temporary VM if one was created.
    ///
    /// The VM's internal `StartingPointProvider` and `FsSnapshotProvider` handle
    /// workspace management, just like the devcontainer path.
    ///
    /// # References
    ///
    /// - VM Orchestration spec:
    ///   [VM-Orchestration-Overview.md](https://github.com/agent-harbor/agent-harbor/blob/main/specs/VM-Orchestration/VM-Orchestration-Overview.md)
    /// - Devcontainer sandbox (analogous pattern): [`run_in_devcontainer`]
    async fn run_in_vm(
        &self,
        config: AgentLaunchConfig,
        agent_software: AgentSoftware,
        emit_recorder_lifecycle: bool,
        daemon_context: Option<VmSessionDaemonContext>,
    ) -> anyhow::Result<()> {
        let requires_starting_point_image =
            supports_legacy_linux_vm_starting_points(&self.vm_orchestrator, &self.vm_guest_os);
        let (remote_credentials, starting_point_image, guest_relay) = self
            .prepare_guest_launch(agent_software, &config, || {
                self.resolve_vm_starting_point_image(&config.working_dir, emit_recorder_lifecycle)
            })
            .await?;
        // RLP-AREQ5: a remote-mode guest relay serves the session until every
        // path of the launch has finished with the VM, then stops.
        let result = self
            .run_in_vm_prepared(
                config,
                agent_software,
                daemon_context,
                requires_starting_point_image,
                remote_credentials,
                starting_point_image,
            )
            .await;
        if let Some(relay) = guest_relay {
            relay.shutdown().await;
        }
        result
    }

    /// [`Self::run_in_vm`] once the session's scoped credential payload and
    /// its starting-point image are prepared.
    async fn run_in_vm_prepared(
        &self,
        config: AgentLaunchConfig,
        agent_software: AgentSoftware,
        daemon_context: Option<VmSessionDaemonContext>,
        requires_starting_point_image: bool,
        remote_credentials: (Vec<AgentCredentialFile>, Vec<AgentCredentialEnv>),
        starting_point_image: Option<RemoteStartingPointImage>,
    ) -> anyhow::Result<()> {
        // The LR3 daemon endpoint owns bootstrap staging and VM boot. For a
        // daemon-backed temporary VM, pass a stable executor identity plus the
        // base image separately so the guest enrolls under the same id the
        // REST handler polls, while the backend boots from the Layer-4
        // starting-point image.
        if self.vm_name.is_none()
            && Self::discover_daemon_endpoints_for_vm_session(daemon_context.as_ref())
                .await
                .is_some()
        {
            let vm_id = format!("ah-agent-{}", uuid::Uuid::new_v4().as_simple());
            let starting_point = if let Some(starting_point_image) = starting_point_image.as_ref() {
                tracing::info!(
                    vm_id = %vm_id,
                    base_image = %starting_point_image.image_ref,
                    starting_point_id = %starting_point_image.selection.starting_point_id,
                    "LR3: delegating temporary VM creation to daemon vm-sessions/launch"
                );
                VmStartingPointLaunch {
                    base_image: Some(starting_point_image.image_ref.as_str()),
                    selection: Some(&starting_point_image.selection),
                }
            } else {
                anyhow::ensure!(
                    !requires_starting_point_image,
                    "temporary Linux local-VM launch did not resolve an image-backed Layer-4 starting point"
                );
                VmStartingPointLaunch::default()
            };
            return Self::run_vm_task(
                &vm_id,
                starting_point,
                &config,
                agent_software,
                self,
                Some(remote_credentials),
                daemon_context.as_ref(),
            )
            .await;
        }

        // Steps 1+2: Construct the VM orchestrator and get/create the VM.
        //
        // SC13 cloud orchestrators use a `reqwest::blocking` client, which
        // panics if it is constructed, used, or dropped inside a tokio
        // async context ("Cannot drop a runtime in a context where blocking
        // is not allowed"). Run the entire synchronous orchestrator
        // interaction on a blocking thread via `spawn_blocking`, so the
        // blocking client both lives and dies off the async runtime. The
        // orchestrator is intentionally not returned (it would be dropped on
        // the async thread); temporary-VM teardown reconstructs it below.
        let (vm_id, is_temporary, orchestrator_id) = {
            let args = self.clone();
            let starting_point_image = starting_point_image.clone();
            tokio::task::spawn_blocking(move || -> anyhow::Result<(String, bool, String)> {
                let orchestrator = args.create_vm_orchestrator()?;
                let orchestrator_id = orchestrator.id().to_string();
                tracing::info!(
                    orchestrator_id = orchestrator.id(),
                    orchestrator_name = orchestrator.name(),
                    "using VM orchestrator"
                );

                // Credentials are no longer wired via host-mounted `--dir`
                // shares (the M4–M6 cred-mount transport was retired in LR4);
                // per-session secrets land via the enrollment-channel
                // `LaunchSession` payload instead.
                if let Some(ref name) = args.vm_name {
                    let vm_info = orchestrator
                        .get_vm(name)
                        .map_err(|e| anyhow::anyhow!("failed to find VM '{}': {}", name, e))?;
                    tracing::info!(
                        vm_id = %vm_info.id,
                        vm_state = %vm_info.state,
                        "using existing VM"
                    );
                    if vm_info.state != VmState::Running {
                        tracing::info!(vm_id = %name, "starting stopped VM");
                        orchestrator
                            .start_vm(name)
                            .map_err(|e| anyhow::anyhow!("failed to start VM '{}': {}", name, e))?;
                    }
                    Ok((name.clone(), false, orchestrator_id))
                } else {
                    let vm_name = format!("ah-agent-{}", uuid::Uuid::new_v4().as_simple());
                    tracing::info!(vm_name = %vm_name, "creating temporary VM");
                    let image = match starting_point_image.as_ref() {
                        Some(starting_point) => starting_point.image_ref.as_str(),
                        None if requires_starting_point_image => {
                            anyhow::bail!(
                                "temporary Linux local-VM launch did not resolve an image-backed Layer-4 starting point"
                            )
                        }
                        None => "default",
                    };
                    let opts = VmCreateOptions {
                        name: Some(&vm_name),
                        image,
                        cpus: None,
                        memory_mb: None,
                        disk_gb: None,
                        mounts: vec![],
                        ssh_user: None,
                        cloud_init: None,
                    };
                    let id = orchestrator
                        .create_vm(&opts)
                        .map_err(|e| anyhow::anyhow!("failed to create temporary VM: {}", e))?;
                    orchestrator.start_vm(&id).map_err(|e| {
                        anyhow::anyhow!("failed to start temporary VM '{}': {}", id, e)
                    })?;
                    tracing::info!(vm_id = %id, "temporary VM created and started");
                    Ok((id, true, orchestrator_id))
                }
            })
            .await
            .map_err(|e| anyhow::anyhow!("VM orchestrator task panicked: {e}"))??
        };

        if is_temporary {
            spawn_temporary_vm_cleanup_watchdog(&vm_id, &orchestrator_id);
        }

        // Run the main VM execution flow, capturing any error so we can
        // clean up the temporary VM regardless of success or failure.
        let result = Self::run_vm_task(
            &vm_id,
            VmStartingPointLaunch {
                base_image: None,
                selection: starting_point_image.as_ref().map(|selected| &selected.selection),
            },
            &config,
            agent_software,
            self,
            Some(remote_credentials),
            daemon_context.as_ref(),
        )
        .await;

        // Step 6: Clean up the temporary VM if we created one. Cloud
        // orchestrator teardown is also blocking, so reconstruct the
        // orchestrator and delete the VM on a blocking thread.
        if is_temporary {
            let args = self.clone();
            let vid = vm_id.clone();
            let _ = tokio::task::spawn_blocking(move || match args.create_vm_orchestrator() {
                Ok(orch) => cleanup_temporary_vm(&*orch, &vid),
                Err(e) => {
                    tracing::warn!(error = %e, vm_id = %vid, "cleanup: could not construct orchestrator")
                }
            })
            .await;
        } else {
            tracing::info!(
                vm_id = %vm_id,
                "leaving named VM running after task completion"
            );
        }

        result
    }

    /// Execute the agent inside the VM.
    ///
    /// Default path (LR3): discover the local daemon's REST port and
    /// POST to `POST /api/v1/vm-sessions/launch`. The daemon process
    /// holds the live `BootstrapTokenIssuer` + `ExecutorPresenceRegistry`
    /// and the wired `VmSessionLauncher` (the CLI installs the launcher
    /// at `ah server start` time), so the mint + boot + await chain
    /// resolves correctly across the CLI/daemon process boundary.
    ///
    /// Fallback path (LR2): when daemon discovery fails (no daemon, no
    /// pid file, or the LR3 endpoint is unavailable), the runner falls
    /// back to the in-process LR2 `run_session_via_enrolled_vm` flow.
    /// Because the LR2 flow uses an ephemeral registry, this fallback
    /// will time out at the await step — but the user gets a clear
    /// error pointing at the daemon-discovery failure rather than a
    /// silent stub.
    ///
    async fn run_vm_task(
        vm_id: &ah_vm::VmId,
        starting_point: VmStartingPointLaunch<'_>,
        config: &AgentLaunchConfig,
        agent_software: AgentSoftware,
        args: &AgentStartArgs,
        remote_credentials: Option<(Vec<AgentCredentialFile>, Vec<AgentCredentialEnv>)>,
        daemon_context: Option<&VmSessionDaemonContext>,
    ) -> anyhow::Result<()> {
        // LR3: try the daemon's REST endpoint first.  If we can discover
        // the daemon and POST to it, the response carries the verdict
        // (`ready` | `timeout` | `error`) and we return accordingly.
        if let Some(endpoints) =
            Self::discover_daemon_endpoints_for_vm_session(daemon_context).await
        {
            let base_url = endpoints.base_url;
            tracing::info!(
                vm_id = %vm_id,
                daemon = %base_url,
                "LR3: launching VM session via daemon REST endpoint"
            );
            let agent_label = agent_software.to_string().to_ascii_lowercase();
            let image_workdir_owned = match args.sandbox_type.as_str() {
                "devcontainer" => args.devcontainer_image_workdir(vm_id),
                "vm" => args.vm_recipe_guest_workdir(&config.working_dir),
                _ => None,
            };
            let cwd_owned = args.cwd_for_vm_session_rest(image_workdir_owned.as_deref());
            let mut runtime_env = args.vm_session_runtime_env(&config.working_dir);
            // EX4/D6: deliver the effective Extra set into the remote executor.
            // The non-secret, per-agent-translated skill/MCP bundle rides in
            // `AH_EXTRAS_BUNDLE_BASE64` (relayed as `docker run --env` via the
            // launcher's `runtime_env` loop); the in-container agent-launch hook
            // (`install_remote_extras_bundle`) materializes it into the agent
            // HOME. Credentials ride the vault sync, not the bundle. Fail-closed
            // (before the executor boots) on a withheld/revoked/unresolvable
            // Extra or an EX7 confinement violation.
            if let Some((key, value)) = args.remote_extras_bundle_env(agent_software)? {
                runtime_env.insert(key, value);
            }
            let (credential_files, credential_env) = match remote_credentials {
                Some(remote_credentials) => remote_credentials,
                None => Self::checked_remote_credentials_for_config(agent_software, config).await?,
            };
            let remote_model = Self::remote_model_for_config(agent_software, config).await?;
            let acp_agent_cmd_fallback =
                config.acp_stdio_command.as_ref().map(|command| command.to_command_string());
            let acp_agent_cmd = args.acp_agent_cmd.as_deref().or(acp_agent_cmd_fallback.as_deref());
            let output_files = args.collect_output_files_as_wire_paths()?;
            tracing::info!(
                vm_id = %vm_id,
                agent = %agent_label,
                credential_file_count = credential_files.len(),
                credential_env_count = credential_env.len(),
                model_selected = remote_model.is_some(),
                output_file_count = output_files.len(),
                "LR3: prepared scoped credential payload for remote session"
            );
            // SC6 / SC3: when the operator points the launcher at a
            // non-loopback REST URL via `AH_VM_SESSION_LAUNCH_URL`
            // (typically the Tart bridge IP for the in-VM daemon to dial
            // back), also pick up `AH_FLEET_URL` so the in-VM daemon
            // dials the fleet QUIC port (separate UDP port in the
            // consolidated `ah server start` topology) instead of the
            // REST port. Empty/unset leaves the server-side fallback to
            // the legacy co-located behaviour.
            let fleet_url = std::env::var("AH_FLEET_URL").ok().or(endpoints.fleet_url);
            if fleet_url.is_none() && endpoints.fleet_required {
                return Err(anyhow::anyhow!(
                    "VM/devcontainer session launch requires the daemon's fleet QUIC endpoint, \
                     but the running daemon did not advertise one. Start Agent Harbor with \
                     `ah server start` without `--no-access-point-loop`, or set AH_FLEET_URL \
                     to the fleet QUIC URL."
                ));
            }
            let guest_server_url = std::env::var("AH_VM_SESSION_GUEST_SERVER_URL")
                .ok()
                .map(Ok)
                .unwrap_or_else(|| guest_callback_url_for_vm_session(&base_url, args))?;
            let guest_fleet_url = std::env::var("AH_VM_SESSION_GUEST_FLEET_URL")
                .ok()
                .map(Some)
                .map(Ok)
                .unwrap_or_else(|| {
                    fleet_url
                        .as_deref()
                        .map(|url| guest_callback_url_for_vm_session(url, args))
                        .transpose()
                })?;
            // Optional escape hatches for tests and non-local
            // deployments. When omitted, the REST launch handler uses
            // the default fleet tenant so local VM/devcontainer
            // sessions enroll without requiring caller-side env vars.
            let tenant_id_env = std::env::var("AH_VM_SESSION_TENANT_ID").ok();
            let project_id_env = std::env::var("AH_VM_SESSION_PROJECT_ID").ok();
            let task_label = remote_session_task_label_from_env();
            let task_id_env = std::env::var("AH_TASK_ID").ok();
            let (task_id, parent_session_id) =
                vm_session_owner_ids(task_id_env.as_deref(), args.session_id.as_deref());
            let req = vm_provisioning::VmSessionLaunchRestRequest {
                vm_orchestrator: &args.vm_orchestrator,
                vm_name: vm_id,
                allow_kvm: args.allow_kvm,
                base_image: starting_point.base_image,
                starting_point_selection: starting_point.selection,
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                agent: &agent_label,
                prompt: remote_session_prompt(config, args),
                task_label: task_label.as_deref(),
                cwd: cwd_owned.as_deref(),
                model: remote_model.as_deref(),
                acp_agent_cmd,
                fs_snapshots: Some(args.fs_snapshots.as_config_str()),
                owner_rest_base_url: Some(&base_url),
                server_url: &guest_server_url,
                fleet_url: guest_fleet_url.as_deref(),
                server_ca_pin_sha256: "",
                task_id,
                parent_session_id,
                org_id: tenant_id_env.as_deref(),
                project_id: project_id_env.as_deref(),
                enrollment_timeout_ms: std::env::var("AH_VM_ENROLLMENT_TIMEOUT_MS")
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok()),
                credential_files,
                credential_env,
                runtime_env,
                output_files,
            };
            let response = vm_provisioning::launch_vm_session_via_rest(&base_url, &req).await?;
            args.persist_vm_session_launch_output_files(&response).await?;
            match response.status.as_str() {
                "ready" => {
                    // Pre-SC7 server: the enrollment succeeded but the
                    // handler returned before dispatching ExecuteAgent.
                    // Treat as success — the operator is on an older
                    // daemon that doesn't yet stream agent output back.
                    tracing::info!(
                        vm_id = %vm_id,
                        session_id = %response.session_id,
                        executor_id = %response.executor_id,
                        bootstrap_jti = %response.bootstrap_jti,
                        "LR3: VM enrolled and session ready (pre-SC7 daemon — no agent output streamed)"
                    );
                    return Ok(());
                }
                "agent_exited" => {
                    // SC7: the daemon dispatched ExecuteAgent over the
                    // in-VM pull-RPC channel and the agent process ran
                    // to completion. Relay the captured streams to the
                    // user's terminal and exit with the agent's status.
                    tracing::info!(
                        vm_id = %vm_id,
                        session_id = %response.session_id,
                        executor_id = %response.executor_id,
                        bootstrap_jti = %response.bootstrap_jti,
                        exit_code = ?response.exit_code,
                        "SC8: VM agent run completed; relaying captured streams + host SSE replay"
                    );
                    if let Some(stdout) = response.stdout.as_deref() {
                        if !stdout.is_empty() {
                            // CLI relay of the in-VM agent's captured stdout
                            // is user-facing terminal output, not structured logging.
                            write_text_with_trailing_newline(
                                std::io::stdout().lock(),
                                stdout,
                                "failed to write VM agent stdout",
                            )?;
                        }
                    }
                    if let Some(stderr) = response.stderr.as_deref() {
                        if !stderr.is_empty() {
                            write_text_with_trailing_newline(
                                std::io::stderr().lock(),
                                stderr,
                                "failed to write VM agent stderr",
                            )?;
                        }
                    }
                    // SC8: the in-VM recorder has streamed AHR records to
                    // the host's `recording/append` endpoint. Subscribe
                    // to the host's session-events SSE so any AgentEvent
                    // payloads recorded inside the VM render here exactly
                    // like a local session. The endpoint reconstructs
                    // events from the AHR file even after the recorder
                    // has finished streaming, so this works whether the
                    // CLI subscribes during or after the agent run.
                    if let Err(err) =
                        render_host_sse_session_events(&base_url, &response.session_id).await
                    {
                        tracing::warn!(
                            session_id = %response.session_id,
                            error = %err,
                            "SC8: failed to render host SSE for VM session (recording was still uploaded)"
                        );
                    }

                    let code = response.exit_code.unwrap_or(0);
                    if code == 0 {
                        return Ok(());
                    }
                    // Non-zero exit: surface as a process exit with the
                    // same code so shell-pipelines see the agent's
                    // verdict verbatim.
                    std::process::exit(code);
                }
                "timeout" => {
                    return Err(anyhow::anyhow!(
                        "VM '{}' did not enroll within timeout: {}",
                        vm_id,
                        response.detail
                    ));
                }
                "error" => {
                    // SC7: the dispatch path may also return error
                    // here with captured stderr; surface it so the
                    // user sees the agent diagnostic even on failure.
                    if let Some(stderr) = response.stderr.as_deref() {
                        if !stderr.is_empty() {
                            write_text_with_trailing_newline(
                                std::io::stderr().lock(),
                                stderr,
                                "failed to write VM agent error stderr",
                            )?;
                        }
                    }
                    return Err(anyhow::anyhow!(
                        "VM session launch failed for '{}': {}",
                        vm_id,
                        response.detail
                    ));
                }
                other => {
                    return Err(anyhow::anyhow!(
                        "vm-sessions/launch returned unexpected status '{}' for vm '{}'",
                        other,
                        vm_id
                    ));
                }
            }
        }

        args.validate_lr2_fallback_supported()?;

        // LR2 fallback path — no daemon URL available.  Stage in-process
        // and surface a clear error if the synthetic registry doesn't
        // see an enrollment (the in-VM daemon's enrollment lands in
        // the daemon's registry, not the in-process one).
        tracing::warn!(
            vm_id = %vm_id,
            "LR3: daemon REST endpoint not discoverable; falling back to LR2 in-process flow \
             (this will time out at the await-enrollment step unless a test injects handles)"
        );
        let cfg = vm_provisioning::VmSessionLaunchConfig::new(
            args.vm_orchestrator.clone(),
            vm_id.clone(),
            agent_software,
        )
        .with_agent_args(args.clone());
        let _status = vm_provisioning::run_session_via_enrolled_vm(cfg).await?;
        Ok(())
    }

    fn validate_lr2_fallback_supported(&self) -> anyhow::Result<()> {
        if self.sandbox_type == "devcontainer"
            || matches!(
                self.vm_orchestrator.as_str(),
                "devcontainer" | "docker" | "podman"
            )
        {
            anyhow::bail!(
                "devcontainer session launch requires the daemon REST \
                 /api/v1/vm-sessions/launch endpoint; the in-process LR2 VM fallback \
                 cannot boot devcontainers. Restart the Agent Harbor daemon/server and retry."
            );
        }
        if self.sandbox_type == "vm"
            && (matches!(
                self.vm_orchestrator.as_str(),
                "qemu" | "lima" | "hyperv" | "virtualbox"
            ) || (cfg!(target_os = "linux") && self.vm_orchestrator == "auto"))
        {
            anyhow::bail!(
                "VM session launch with --vm-orchestrator {} requires the daemon REST \
                 /api/v1/vm-sessions/launch endpoint; the in-process LR2 fallback \
                 cannot boot this VM backend. Restart the Agent Harbor daemon/server and retry.",
                self.vm_orchestrator
            );
        }
        Ok(())
    }

    /// LR3 helper: discover the local AH daemon's REST and fleet endpoints so
    /// `run_vm_task` can POST `vm-sessions/launch` against it. Returns
    /// `None` when the daemon isn't running and can't be auto-spawned,
    /// when it was started with `--no-rest`, or when the
    /// `AH_VM_SESSION_LAUNCH_URL` override is unset and discovery fails.
    ///
    /// `AH_VM_SESSION_LAUNCH_URL` lets tests point the CLI at an
    /// in-process REST server without depending on the per-user
    /// `current_port()` discovery path.
    async fn discover_daemon_endpoints_for_vm_session(
        daemon_context: Option<&VmSessionDaemonContext>,
    ) -> Option<VmSessionDaemonEndpoints> {
        if let Ok(override_url) = std::env::var("AH_VM_SESSION_LAUNCH_URL") {
            let trimmed = override_url.trim();
            if !trimmed.is_empty() {
                return Some(VmSessionDaemonEndpoints {
                    base_url: trimmed.to_string(),
                    fleet_url: std::env::var("AH_FLEET_URL").ok(),
                    // Tests and non-local deployments that override
                    // the launch URL may intentionally use a
                    // pre-SC3/co-located endpoint. Do not enforce
                    // local PID-file fleet discovery in that mode.
                    fleet_required: false,
                });
            }
        }
        match Self::ensure_vm_session_daemon_endpoints(daemon_context).await {
            Ok(endpoints) => Some(endpoints),
            Err(err) => {
                tracing::debug!(
                    error = ?err,
                    "LR3: fleet-capable local daemon unavailable for vm-sessions/launch"
                );
                None
            }
        }
    }

    async fn ensure_vm_session_daemon_endpoints(
        daemon_context: Option<&VmSessionDaemonContext>,
    ) -> anyhow::Result<VmSessionDaemonEndpoints> {
        let executable = std::env::var_os("AH_BIN")
            .map(PathBuf::from)
            .map(Ok)
            .unwrap_or_else(|| std::env::current_exe().context("locating current ah executable"))?;
        let log_file = ah_logging::daemon_log_path();
        if let Some(parent) = log_file.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating daemon log directory {}", parent.display()))?;
        }

        let captured_context;
        let daemon_context = match daemon_context {
            Some(daemon_context) => daemon_context,
            None => {
                captured_context = vm_session_daemon_context_from_current_env();
                &captured_context
            }
        };
        let opts = vm_session_daemon_options_for(
            executable,
            log_file,
            daemon_context.pid_file_path.clone(),
            daemon_context.control_sock_path.clone(),
            daemon_context.spawn_env.clone(),
        );

        match ensure_vm_session_daemon_endpoints_once(opts.clone()).await {
            Ok(endpoints) => Ok(endpoints),
            Err(first_error) => {
                tracing::warn!(
                    error = %first_error,
                    "local Agent Harbor daemon is incompatible with VM session launch; restarting once"
                );
                restart_vm_session_daemon_from_pid_file(
                    &opts.pid_file_path,
                    &opts.control_sock_path,
                )
                .await
                .context("restarting incompatible local Agent Harbor daemon")?;
                ensure_vm_session_daemon_endpoints_once(opts)
                    .await
                    .with_context(|| {
                        format!(
                            "local Agent Harbor daemon remained incompatible with VM session launch after restart; \
                             first validation failure: {first_error:#}"
                        )
                    })
            }
        }
    }

    /// Create a VM orchestrator backend based on the `--vm-orchestrator` flag.
    ///
    /// When set to `"auto"`, the method tries available backends in order of
    /// preference for the current platform:
    /// - macOS: Lima
    /// - Linux: QEMU/KVM for Linux guests
    /// - Windows: (Hyper-V -- not yet implemented)
    ///
    /// When a specific backend is named (`"lima"`, `"qemu"`, etc.), only that
    /// backend is tried.
    ///
    /// # Errors
    ///
    /// Returns an error if no suitable orchestrator is available on this system,
    /// or if the requested backend is not yet implemented.
    pub fn create_vm_orchestrator(&self) -> anyhow::Result<Box<dyn VmOrchestrator>> {
        // Resolve the requested guest OS. `auto` means "natural guest for the
        // host" — macOS on macOS, linux elsewhere. This lets auto-detection
        // prefer Tart (the only macOS-guest orchestrator today) on macOS
        // hosts without forcing every caller to pass `--vm-guest-os macos`.
        let requested_guest = self.vm_guest_os.as_str();
        let effective_guest: &str = match requested_guest {
            "auto" => {
                if cfg!(target_os = "macos") {
                    "macos"
                } else {
                    "linux"
                }
            }
            other => other,
        };

        match self.vm_orchestrator.as_str() {
            "auto" => {
                // Try backends in platform-preference order, biased by the
                // requested guest OS.
                #[cfg(target_os = "macos")]
                {
                    // For macOS guests, prefer Tart (per Dev-VM-Sessions.md).
                    if effective_guest == "macos" {
                        if let Ok(tart) = ah_vm::backends::tart::TartOrchestrator::new_macos() {
                            if tart.is_available() {
                                tracing::info!("auto-detected Tart VM orchestrator (macOS guest)");
                                return Ok(Box::new(tart));
                            }
                        }
                    }
                    // For Linux guests, Lima is the natural choice on macOS.
                    if effective_guest == "linux" {
                        if let Ok(lima) = ah_vm::backends::lima::LimaOrchestrator::new() {
                            if lima.is_available() {
                                tracing::info!("auto-detected Lima VM orchestrator (Linux guest)");
                                return Ok(Box::new(lima));
                            }
                        }
                        // Tart also supports Linux-ARM guests as a fallback.
                        if let Ok(tart) = ah_vm::backends::tart::TartOrchestrator::new_linux_arm() {
                            if tart.is_available() {
                                tracing::info!(
                                    "auto-detected Tart VM orchestrator (Linux-ARM guest)"
                                );
                                return Ok(Box::new(tart));
                            }
                        }
                    }
                    // Last-resort fall-throughs in case the guest-specific
                    // preference is unavailable: try the other backend
                    // before giving up.
                    if let Ok(lima) = ah_vm::backends::lima::LimaOrchestrator::new() {
                        if lima.is_available() {
                            tracing::info!("auto-detected Lima VM orchestrator (fallback)");
                            return Ok(Box::new(lima));
                        }
                    }
                    if let Ok(tart) = ah_vm::backends::tart::TartOrchestrator::new_macos() {
                        if tart.is_available() {
                            tracing::info!("auto-detected Tart VM orchestrator (fallback)");
                            return Ok(Box::new(tart));
                        }
                    }
                }

                #[cfg(target_os = "linux")]
                {
                    if effective_guest == "linux" {
                        if let Ok(qemu) = ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::new() {
                            if qemu.is_available() {
                                tracing::info!(
                                    "auto-detected QEMU/KVM VM orchestrator (Linux guest)"
                                );
                                return Ok(Box::new(qemu));
                            }
                        }
                    }
                }

                // On Windows, Hyper-V would be tried here once implemented.

                anyhow::bail!(
                    "no VM orchestrator available on this platform. \
                     Install Tart or Lima (macOS) or specify a backend with --vm-orchestrator. \
                     Supported: tart (macOS), lima (macOS), qemu (Linux). \
                     Coming soon: hyperv (Windows)."
                )
            }
            "tart" => {
                // Pick the Tart variant matching the requested guest OS.
                let tart = match effective_guest {
                    "linux" => ah_vm::backends::tart::TartOrchestrator::new_linux_arm(),
                    // macOS guest (default) — also catches any unexpected
                    // value defended-against above by validate_args.
                    _ => ah_vm::backends::tart::TartOrchestrator::new_macos(),
                }
                .map_err(|e| {
                    anyhow::anyhow!(
                        "Tart orchestrator not available: {}. \
                         Install Tart with: brew install cirruslabs/cli/tart \
                         (and `brew install hudochenkov/sshpass/sshpass` for full lifecycle)",
                        e
                    )
                })?;
                Ok(Box::new(tart))
            }
            "lima" => {
                let lima = ah_vm::backends::lima::LimaOrchestrator::new().map_err(|e| {
                    anyhow::anyhow!(
                        "Lima orchestrator not available: {}. \
                         Install Lima with: brew install lima",
                        e
                    )
                })?;
                Ok(Box::new(lima))
            }
            "qemu" => {
                let qemu = ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::new().map_err(|e| {
                    anyhow::anyhow!(
                        "QEMU orchestrator not available: {}. \
                         Install qemu-system-* and qemu-img, and ensure /dev/kvm is available \
                         for accelerated Linux VM sessions.",
                        e
                    )
                })?;
                Ok(Box::new(qemu))
            }
            // gosti — the `vm-harness` subprocess binding. Selected explicitly
            // (`--vm-orchestrator gosti`); it is NOT part of the `auto` sweep,
            // so existing hosts are unaffected. Construction is infallible;
            // per-host usability (a cloud-init-capable backend + the
            // `vm-harness` binary, via `AH_VM_HARNESS_BIN`/`AH_VM_HARNESS_BACKEND`)
            // is a deployment precondition surfaced LOUDLY as `NotAvailable` at
            // create time, never a silent boot. `gosti` reports
            // `supports_legacy_linux_vm_starting_points == false` (it is absent
            // from that match's arms), which is intentional — do not regress it.
            "gosti" => Ok(Box::new(ah_vm::backends::gosti::GostiOrchestrator::new())),
            "hyperv" => {
                anyhow::bail!(
                    "Hyper-V orchestrator is not yet implemented. \
                     Use --vm-orchestrator auto, --vm-orchestrator tart, \
                     or --vm-orchestrator lima (macOS)."
                )
            }
            "virtualbox" => {
                anyhow::bail!(
                    "VirtualBox orchestrator is not yet implemented. \
                     Use --vm-orchestrator auto, --vm-orchestrator tart, \
                     or --vm-orchestrator lima (macOS)."
                )
            }
            // SC13 — cloud VM adapters. Each constructs from env-var
            // credentials; richer credential discovery (file + IMDS)
            // is in the per-adapter `CloudCredentials` impl.
            "aws-ec2" => {
                use ah_cloud_vm::aws::AwsEc2Orchestrator;
                // `AWS_EC2_ENDPOINT` points the adapter at a mock EC2
                // server (Moto in the SC15 mock-cloud lane); unset in
                // production, where the regional endpoint is computed
                // from the resolved credentials' region.
                // `[cloud.aws]` supplies the launch parameters.
                let config = crate::agent::cloud_vm_session_launcher::aws_ec2_config_from_host()?;
                let orch =
                    AwsEc2Orchestrator::from_default_chain_with_config(config).map_err(|e| {
                        anyhow::anyhow!(
                            "AWS EC2 orchestrator failed to initialize: {}. \
                         Provide credentials through AWS_ACCESS_KEY_ID + \
                         AWS_SECRET_ACCESS_KEY, an AWS profile (static keys, \
                         credential_process, or an `aws sso login` / `aws login` \
                         profile), or an EC2 instance role (IMDSv2).",
                            e
                        )
                    })?;
                Ok(Box::new(orch))
            }
            "gcp-compute" => {
                use ah_cloud_vm::gcp::{GcpComputeConfig, GcpComputeOrchestrator};
                let project = std::env::var("GOOGLE_CLOUD_PROJECT")
                    .or_else(|_| std::env::var("GCP_PROJECT"))
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "GCP Compute orchestrator requires GOOGLE_CLOUD_PROJECT or GCP_PROJECT"
                        )
                    })?;
                let zone =
                    std::env::var("GCP_ZONE").unwrap_or_else(|_| "us-central1-a".to_string());
                let mut cfg = GcpComputeConfig::new(project, zone);
                // `GCP_COMPUTE_ENDPOINT` points the adapter at a mock
                // Compute endpoint (wiremock in the SC15 mock-cloud lane).
                cfg.endpoint_override =
                    std::env::var("GCP_COMPUTE_ENDPOINT").ok().filter(|s| !s.is_empty());
                let orch = GcpComputeOrchestrator::new(cfg)
                    .map_err(|e| anyhow::anyhow!("GCP Compute orchestrator: {e}"))?;
                Ok(Box::new(orch))
            }
            "azure-vm" => {
                use ah_cloud_vm::azure::{AzureVmConfig, AzureVmOrchestrator};
                let sub = std::env::var("AZURE_SUBSCRIPTION_ID").map_err(|_| {
                    anyhow::anyhow!("Azure VM orchestrator requires AZURE_SUBSCRIPTION_ID")
                })?;
                let rg =
                    std::env::var("AZURE_RESOURCE_GROUP").unwrap_or_else(|_| "ah-rg".to_string());
                let loc = std::env::var("AZURE_LOCATION").unwrap_or_else(|_| "eastus".to_string());
                let mut cfg = AzureVmConfig::new(sub, rg, loc);
                cfg.bearer_token = std::env::var("AZURE_ACCESS_TOKEN").ok();
                // `AZURE_ENDPOINT` points the adapter at a mock ARM
                // endpoint (mock-service-host in the SC15 mock-cloud lane).
                cfg.endpoint_override =
                    std::env::var("AZURE_ENDPOINT").ok().filter(|s| !s.is_empty());
                let orch = AzureVmOrchestrator::new(cfg).map_err(|e| anyhow::anyhow!(e))?;
                Ok(Box::new(orch))
            }
            "hetzner-cloud" => {
                use ah_cloud_vm::hetzner::HetznerCloudOrchestrator;
                let tok = std::env::var("HCLOUD_TOKEN").map_err(|_| {
                    anyhow::anyhow!("Hetzner Cloud orchestrator requires HCLOUD_TOKEN")
                })?;
                let loc = std::env::var("HCLOUD_LOCATION").unwrap_or_else(|_| "fsn1".to_string());
                // `HCLOUD_ENDPOINT` points the adapter at a mock Hetzner
                // API (wiremock in the SC15 mock-cloud lane).
                let orch = match std::env::var("HCLOUD_ENDPOINT") {
                    Ok(ep) if !ep.is_empty() => {
                        HetznerCloudOrchestrator::with_endpoint(tok, loc, ep)
                    }
                    _ => HetznerCloudOrchestrator::new(tok, loc),
                };
                Ok(Box::new(orch))
            }
            "digitalocean" => {
                use ah_cloud_vm::digitalocean::DigitalOceanOrchestrator;
                let tok = std::env::var("DIGITALOCEAN_TOKEN")
                    .or_else(|_| std::env::var("DO_TOKEN"))
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "DigitalOcean orchestrator requires DIGITALOCEAN_TOKEN or DO_TOKEN"
                        )
                    })?;
                let region = std::env::var("DO_REGION").unwrap_or_else(|_| "nyc3".to_string());
                // `DO_ENDPOINT` points the adapter at a mock DigitalOcean
                // API (wiremock in the SC15 mock-cloud lane).
                let orch = match std::env::var("DO_ENDPOINT") {
                    Ok(ep) if !ep.is_empty() => {
                        DigitalOceanOrchestrator::with_endpoint(tok, region, ep)
                    }
                    _ => DigitalOceanOrchestrator::new(tok, region),
                };
                Ok(Box::new(orch))
            }
            "oci-compute" => {
                use ah_cloud_vm::oci::OciComputeOrchestrator;
                let tenancy = std::env::var("OCI_TENANCY_OCID")
                    .map_err(|_| anyhow::anyhow!("OCI orchestrator requires OCI_TENANCY_OCID"))?;
                let compartment = std::env::var("OCI_COMPARTMENT_OCID").map_err(|_| {
                    anyhow::anyhow!("OCI orchestrator requires OCI_COMPARTMENT_OCID")
                })?;
                let region =
                    std::env::var("OCI_REGION").unwrap_or_else(|_| "us-ashburn-1".to_string());
                // `OCI_ENDPOINT` points the adapter at a mock OCI IaaS
                // API (wiremock in the SC15 mock-cloud lane).
                let orch = match std::env::var("OCI_ENDPOINT") {
                    Ok(ep) if !ep.is_empty() => {
                        OciComputeOrchestrator::with_endpoint(tenancy, compartment, region, ep)
                    }
                    _ => OciComputeOrchestrator::new(tenancy, compartment, region),
                };
                Ok(Box::new(orch))
            }
            "ovh-cloud" => {
                use ah_cloud_vm::ovh::OvhCloudOrchestrator;
                let appkey = std::env::var("OVH_APPLICATION_KEY").map_err(|_| {
                    anyhow::anyhow!("OVH orchestrator requires OVH_APPLICATION_KEY")
                })?;
                let appsecret = std::env::var("OVH_APPLICATION_SECRET").map_err(|_| {
                    anyhow::anyhow!("OVH orchestrator requires OVH_APPLICATION_SECRET")
                })?;
                let consumer = std::env::var("OVH_CONSUMER_KEY")
                    .map_err(|_| anyhow::anyhow!("OVH orchestrator requires OVH_CONSUMER_KEY"))?;
                let project = std::env::var("OVH_PROJECT_ID")
                    .map_err(|_| anyhow::anyhow!("OVH orchestrator requires OVH_PROJECT_ID"))?;
                let region = std::env::var("OVH_REGION").unwrap_or_else(|_| "GRA".to_string());
                // `OVH_ENDPOINT` points the adapter at a mock OVH API
                // (wiremock in the SC15 mock-cloud lane).
                let orch = match std::env::var("OVH_ENDPOINT") {
                    Ok(ep) if !ep.is_empty() => OvhCloudOrchestrator::with_endpoint(
                        appkey, appsecret, consumer, project, region, ep,
                    ),
                    _ => OvhCloudOrchestrator::new(appkey, appsecret, consumer, project, region),
                };
                Ok(Box::new(orch))
            }
            "openstack" => {
                use ah_cloud_vm::openstack::{OpenStackConfig, OpenStackOrchestrator};
                let auth_url = std::env::var("OS_AUTH_URL")
                    .map_err(|_| anyhow::anyhow!("OpenStack orchestrator requires OS_AUTH_URL"))?;
                let project = std::env::var("OS_PROJECT_NAME").map_err(|_| {
                    anyhow::anyhow!("OpenStack orchestrator requires OS_PROJECT_NAME")
                })?;
                let username = std::env::var("OS_USERNAME")
                    .map_err(|_| anyhow::anyhow!("OpenStack orchestrator requires OS_USERNAME"))?;
                let password = std::env::var("OS_PASSWORD")
                    .map_err(|_| anyhow::anyhow!("OpenStack orchestrator requires OS_PASSWORD"))?;
                let region =
                    std::env::var("OS_REGION_NAME").unwrap_or_else(|_| "RegionOne".to_string());
                let mut cfg = OpenStackConfig::new(auth_url, project, username, password, region);
                // `OS_AUTH_URL` already points Keystone at the mock
                // (Mimic in the SC15 mock-cloud lane); `OS_NOVA_ENDPOINT`
                // optionally bypasses the catalog and pins Nova directly.
                cfg.nova_endpoint_override =
                    std::env::var("OS_NOVA_ENDPOINT").ok().filter(|s| !s.is_empty());
                Ok(Box::new(OpenStackOrchestrator::new(cfg)))
            }
            // SC14 — Kubernetes + Nomad adapters.
            "kube-pod" => {
                use ah_cloud_vm::kubernetes::{KubernetesConfig, KubernetesOrchestrator};
                let api = std::env::var("KUBE_API_SERVER")
                    .or_else(|_| {
                        std::env::var("KUBERNETES_SERVICE_HOST")
                            .map(|h| format!("https://{h}:6443"))
                    })
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "Kubernetes orchestrator requires KUBE_API_SERVER (or in-cluster KUBERNETES_SERVICE_HOST)"
                        )
                    })?;
                let ns = std::env::var("KUBE_NAMESPACE").unwrap_or_else(|_| "default".to_string());
                let mut cfg = KubernetesConfig::new(api, ns);
                cfg.bearer_token = std::env::var("KUBE_TOKEN").ok();
                Ok(Box::new(KubernetesOrchestrator::new(cfg)))
            }
            "kubevirt" => {
                use ah_cloud_vm::kubevirt::{KubeVirtConfig, KubeVirtOrchestrator};
                let api = std::env::var("KUBE_API_SERVER")
                    .or_else(|_| {
                        std::env::var("KUBERNETES_SERVICE_HOST")
                            .map(|h| format!("https://{h}:6443"))
                    })
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "KubeVirt orchestrator requires KUBE_API_SERVER (or in-cluster KUBERNETES_SERVICE_HOST)"
                        )
                    })?;
                let ns = std::env::var("KUBE_NAMESPACE").unwrap_or_else(|_| "default".to_string());
                let mut cfg = KubeVirtConfig::new(api, ns);
                cfg.bearer_token = std::env::var("KUBE_TOKEN").ok();
                Ok(Box::new(KubeVirtOrchestrator::new(cfg)))
            }
            "nomad-job" => {
                use crate::agent::cloud_vm_session_launcher::{
                    NOMAD_DEFAULT_ADDR, configured_nomad_addr,
                };
                use ah_cloud_vm::nomad::{NomadConfig, NomadOrchestrator};
                let addr =
                    configured_nomad_addr().unwrap_or_else(|| NOMAD_DEFAULT_ADDR.to_string());
                let mut cfg = NomadConfig::new(addr);
                cfg.token = std::env::var("NOMAD_TOKEN").ok();
                cfg.datacenter = std::env::var("NOMAD_DC").unwrap_or_else(|_| "dc1".to_string());
                cfg.driver = std::env::var("NOMAD_DRIVER").unwrap_or_else(|_| "docker".to_string());
                Ok(Box::new(NomadOrchestrator::new(cfg)))
            }
            other => {
                anyhow::bail!(
                    "unknown VM orchestrator '{}'. \
                     Supported: auto, tart, lima, qemu, hyperv, virtualbox, \
                     aws-ec2, gcp-compute, azure-vm, oci-compute, hetzner-cloud, \
                     digitalocean, ovh-cloud, openstack, kube-pod, kubevirt, nomad-job",
                    other
                )
            }
        }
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
    let stream = ah_server::client::ensure_daemon_running(opts)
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
/// has that window — its credentials, Extras, sandbox and desktop session are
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
        CoreSessionEvent::CostLineage { .. } => None,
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

/// Answers every paid Extra entitled, only to learn what a launch would need
/// ([`AgentStartArgs::launch_secret_needs`]); it never gates a launch.
struct AssumeEntitled;

impl ah_extras::EntitlementSource for AssumeEntitled {
    fn is_entitled(
        &self,
        _org: &str,
        _sku: &str,
    ) -> anyhow::Result<ah_extras::EntitlementDecision> {
        Ok(ah_extras::EntitlementDecision::Entitled)
    }
}

fn propagate_raw_connect_redirect_env(mut config: AgentLaunchConfig) -> AgentLaunchConfig {
    let Ok(redirects) = std::env::var("AH_CMDTRACE_CONNECT_REDIRECTS") else {
        return config;
    };

    config = config.env("AH_CMDTRACE_CONNECT_REDIRECTS", redirects);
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
            "refusing to launch: the effective Extra set requires vault credentials but no \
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
                target: "ah::agent::extras",
                client_root = %root.describe(),
                "Native root of trust verified; credential unwrap is gated on the measured \
                 artifact"
            );
            vault = vault.with_post_unlock_root(root);
        }
        Ok(None) => {
            tracing::info!(
                target: "ah::agent::extras",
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
