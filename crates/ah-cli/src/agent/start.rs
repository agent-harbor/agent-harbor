// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent start command implementation

use clap::Args;
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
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
    AccountResolutionConfig, ResolvedCredentials, effective_agent_for_account, resolve_account,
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
const RAW_CONNECT_HIDE_PRELOAD_SKIP_COUNT_ENV: &str = "AH_CMDTRACE_HIDE_PRELOAD_SKIP_COUNT";
const VM_SESSION_GUEST_CWD_ENV: &str = "AH_VM_SESSION_GUEST_CWD";
const RECORD_TASK_PROMPT_ENV: &str = "AH_RECORD_TASK_PROMPT";
const PRESERVE_NATIVE_SESSION_FILES_ENV: &str = "AH_PRESERVE_NATIVE_SESSION_FILES";
const MAX_REMOTE_CREDENTIAL_FILE_BYTES: u64 = 1024 * 1024;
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
/// including `.claude.json`, `.codex/auth.json` and the rest of
/// [`AgentStartArgs::agent_home_projected_secret_relative_paths`].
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
fn ah_managed_state_root() -> anyhow::Result<PathBuf> {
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

fn should_use_acp_socket_forwarding(
    agent_software: AgentSoftware,
    has_task_manager_socket: bool,
    sandbox_enabled: bool,
) -> bool {
    let prefer_direct_socket = std::env::var("AH_TASK_MANAGER_DIRECT_SOCKET")
        .ok()
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    agent_software == AgentSoftware::Acp
        && has_task_manager_socket
        && !sandbox_enabled
        && prefer_direct_socket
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
        .output()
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
enum ProxyProviderKind {
    OpenAi,
    Anthropic,
    Google,
    GitHub,
    Cursor,
    OpenRouter,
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

impl ProxyProviderKind {
    fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Google => "google",
            Self::GitHub => "github",
            Self::Cursor => "cursor",
            Self::OpenRouter => "openrouter",
        }
    }

    fn base_url(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com",
            Self::Google => "https://generativelanguage.googleapis.com/v1beta",
            Self::GitHub => "https://api.github.com",
            Self::Cursor => "https://api2.cursor.sh",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
        }
    }

    fn default_for_agent(agent_software: AgentSoftware) -> Self {
        match agent_software {
            AgentSoftware::Codex
            | AgentSoftware::Opencode
            | AgentSoftware::Qwen
            | AgentSoftware::Goose
            | AgentSoftware::Grok
            | AgentSoftware::AntiGravity => Self::OpenAi,
            AgentSoftware::Claude => Self::Anthropic,
            AgentSoftware::Gemini => Self::Google,
            AgentSoftware::Copilot => Self::GitHub,
            AgentSoftware::CursorCli | AgentSoftware::Cursor => Self::Cursor,
            _ => Self::OpenRouter,
        }
    }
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
// The egress-firewall helpers below are only consumed from the
// `#[cfg(target_os = "linux")]` sandbox arm (nftables in-netns filtering).
// On other platforms nothing calls them.
#[cfg(target_os = "linux")]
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

    // 1. Explicit override is authoritative — it is literally the endpoint the
    // agent is pointed at (the proxy URL in tests, a custom LLM URL in prod).
    if let Some(api) = api_server.map(str::trim).filter(|s| !s.is_empty()) {
        push_egress_host(&mut hosts, api);
        return hosts;
    }

    // 2. No explicit override: honour any base-URL env the launcher injected for
    // a non-default provider before falling back to the agent default.
    for (key, value) in launch_env {
        if LLM_BASE_URL_ENV_NAMES.contains(&key.as_str()) && !value.trim().is_empty() {
            push_egress_host(&mut hosts, value.trim());
        }
    }

    // 3. Fall back to the agent's default provider endpoint.
    if hosts.is_empty() {
        push_egress_host(
            &mut hosts,
            ProxyProviderKind::default_for_agent(agent_software).base_url(),
        );
    }

    hosts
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
    if let Some(branch_path) = crate::branch_context::branch_path_from_env() {
        if path_is_inside_entered_branch(path, &branch_path) {
            return true;
        }
    }
    let path_str = path.to_string_lossy();
    ISOLATION_PATH_PATTERNS.iter().any(|pattern| path_str.contains(pattern))
}

/// Controls whether Agent Harbor runs third-party agents with an isolated HOME.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum HomeIsolationMode {
    /// Use an Agent Harbor managed HOME under AH_HOME.
    Isolated,
    /// Use the caller's normal HOME and skip isolated-home preparation.
    Host,
}

impl HomeIsolationMode {
    pub fn enabled(self) -> bool {
        matches!(self, Self::Isolated)
    }
}

/// Agent start command arguments
#[derive(Args, Clone)]
pub struct AgentStartArgs {
    /// Agent type to start (includes `acp` to wrap an external ACP-compliant binary)
    #[arg(long, default_value_t = AgentSoftware::Codex)]
    pub agent: AgentSoftware,

    /// Credential account to use for authentication
    ///
    /// Specifies which stored credential account to use when starting the agent.
    /// The account name implies the agent type (e.g., an account stored for Claude
    /// will automatically select the Claude agent unless --agent is explicitly specified).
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

    /// Select this role's system prompt from the registry
    /// ([`crate::role_prompt`]).
    #[arg(long = "role", value_name = "NAME")]
    pub role: Option<String>,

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

    /// Working copy mode
    #[arg(long, value_enum, default_value = "isolated")]
    pub working_copy: WorkingCopyMode,

    /// Filesystem snapshot provider to use
    #[arg(long, value_enum, default_value = "auto")]
    pub fs_snapshots: FsSnapshotsType,

    /// Controls whether third-party agents run with an Agent Harbor managed HOME.
    ///
    /// `isolated` copies/projects credentials into an AH-owned HOME and may
    /// write agent setup files there. `host` preserves the caller's HOME and
    /// skips isolated-home preparation; requested MCP/skill configuration may
    /// still be applied to the native agent configuration.
    #[arg(long = "home-isolation", value_enum, default_value = "isolated")]
    pub home_isolation: HomeIsolationMode,

    /// Working directory for agent execution
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Relative output files to collect from a VM/devcontainer session after
    /// the agent exits. Internal coordinator surface used by `ah review`.
    #[arg(long = "collect-output-file", value_name = "REL_PATH", hide = true)]
    pub collect_output_files: Vec<PathBuf>,

    /// Command to launch an external ACP-compliant agent (used when --agent acp)
    /// Examples: `mock-agent --scenario path.yaml`, `opencode-local acp`
    #[arg(long = "acp-agent-cmd", value_name = "CMD", env = "AH_ACP_AGENT_CMD")]
    pub acp_agent_cmd: Option<String>,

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

    /// Additional writable paths to bind mount
    #[arg(long)]
    pub mount_rw: Vec<PathBuf>,

    /// Paths to promote to copy-on-write overlays
    #[arg(long)]
    pub overlay: Vec<PathBuf>,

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
    /// `questions,permissions,feedback,product-decisions` (or `all` / `none`).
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
    /// `--auto-answer`: `effective = (layered [extras] default ∪ --with) \
    /// --without`. See `specs/Extras.md`.
    #[arg(long = "with", value_name = "EXTRA")]
    pub with_extras: Vec<String>,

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

    /// The ah-lib loader (set by the CLI dispatcher, not a CLI flag).
    #[arg(skip)]
    pub ah_lib: ah_lib_loader::AhLib,

    /// Extra MCP servers injected programmatically (not from CLI flags).
    ///
    /// Used by convenience commands (`ah codex --github`, etc.) to inject
    /// well-known MCP servers without writing a temporary config file.
    #[arg(skip)]
    pub extra_mcp_servers: Vec<ah_domain_types::mcp::McpServerConfig>,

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
const INTERNAL_ENV_VARS: &[&str] = &[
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
    // AH_TMUX_SOCKET is set by the dashboard launcher to direct tmux operations to
    // the correct named socket. If leaked to agent children (e.g. `just test-rust`),
    // test code calling `best_effort_kill_all_ah_tmux_sessions()` or
    // `take_exit_request()` would kill live agent panes on the production socket.
    "AH_TMUX_SOCKET",
];

/// Scrub AH-internal env vars so they don't leak to agent-spawned child processes.
///
/// Called in [`AgentStartArgs::run`] after Agent Harbor has resolved launch-time
/// paths from the environment, but before the third-party agent process is
/// spawned or exec'd.
#[allow(unused_unsafe)] // remove_var is unsafe in Rust 2024
fn scrub_internal_env_vars() {
    for var in INTERNAL_ENV_VARS {
        std::env::remove_var(var);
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
    "AH_MONITORING",
    "AH_MONITORING_CAPABILITIES",
    "AH_NOTIFICATION_SOCKET",
    "AH_STATIC_INTERCEPT",
    "AH_STATIC_SYSCALL_INTERCEPTION_METHOD",
];

#[cfg(target_os = "linux")]
fn sandbox_parent_env_is_allowed(key: &str) -> bool {
    SANDBOX_RUNTIME_PARENT_ENV_VARS.contains(&key)
        || key.starts_with("LC_")
        || key.starts_with("AH_CMDTRACE_")
        || key.starts_with("AH_H5_FS_INTERPOSE_")
        || key.starts_with("AGENTHARBORFS_INTERPOSE_")
}

/// Build the complete environment for an untrusted local-sandbox agent.
///
/// Command-specific entries are deliberate settings produced by the selected
/// agent adapter, so they override the runtime allowlist and may introduce new
/// keys. A command-level removal wins over both sources.
#[cfg(target_os = "linux")]
fn build_sandbox_process_environment<I, J>(parent: I, command_entries: J) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (String, String)>,
    J: IntoIterator<Item = (String, Option<String>)>,
{
    let mut environment = BTreeMap::new();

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

// Used by the Linux-only sandbox execution path (and unit tests); dead in the
// non-Linux lib build.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn sandbox_agent_execution_context(allow_network: bool) -> &'static str {
    if allow_network {
        "Failed to execute agent in sandbox"
    } else {
        "Failed to execute agent in sandbox; sandbox network egress is disabled. \
         Retry with --allow-network true when the agent must reach an LLM provider, \
         or use --no-sandbox only when host-level access is acceptable"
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

impl AgentStartArgs {
    fn custom_llm_api_capture_backend(&self, agent_software: AgentSoftware) -> Option<&str> {
        matches!(agent_software, AgentSoftware::AntiGravity)
            .then_some(self.llm_api.as_deref())
            .flatten()
            .map(str::trim)
            .filter(|backend| !backend.is_empty())
    }

    fn request_capture_should_wrap_agent(&self, agent_software: AgentSoftware) -> bool {
        if self.no_monitoring {
            return false;
        }
        if std::env::var("AH_REQUEST_CAPTURE_ACTIVE").ok().as_deref() == Some("1") {
            return false;
        }
        let explicitly_requested = std::env::var("AH_REQUEST_CAPTURE")
            .ok()
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on" | "required"
                )
            })
            .unwrap_or(false);
        explicitly_requested || self.custom_llm_api_capture_backend(agent_software).is_some()
    }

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

    async fn run_prepared_command_and_exit(
        mut cmd: tokio::process::Command,
        context: &'static str,
        agent_home_cleanup: Option<(AgentSoftware, PathBuf)>,
        mut extras_teardown_guard: Option<crate::agent::extras_launch::ExtrasTeardownGuard>,
    ) -> anyhow::Result<()> {
        if let Some(log_path) = ah_logging::get_current_log_file_path() {
            cmd.env(ah_logging::AH_LOG_FILE_ENV, log_path);
        }
        cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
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
        let status = cmd.status().await.with_context(|| format!("Failed to execute {context}"))?;
        if let Some((agent, home_dir)) = agent_home_cleanup {
            Self::prune_agent_home_session_artifacts(agent, &home_dir).await;
        }
        // The child has exited; this process is about to `process::exit`, which
        // bypasses the Extras teardown guard's `Drop`. Run teardown explicitly
        // now — mirroring the agent-home cleanup above — so the foreground
        // spawn-wait-exit launch leaves no materialized Extra artifacts behind.
        if let Some(guard) = extras_teardown_guard.as_mut() {
            guard.teardown_now();
        }
        std::process::exit(status.code().unwrap_or(1));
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
    ) -> anyhow::Result<(tokio::process::Command, bool)> {
        let capture_requested = self.request_capture_should_wrap_agent(agent_software);
        if capture_requested
            && matches!(
                agent_software,
                AgentSoftware::Codex | AgentSoftware::CloudCodex
            )
        {
            // Prepare Codex for the OpenAI-compatible provider origin before
            // building the command so transparent capture can route traffic to
            // the raw MITM. Do not disable WebSockets here: the MITM records
            // upgraded Responses streams as semantic request-capture events.
            // The key is intentionally non-secret: if redirect setup is
            // broken, the real provider rejects the request. Tests may override
            // it with a mock-scenario key such as `test-key-main_agent`.
            let codex_api_key = std::env::var("AH_REQUEST_CAPTURE_CODEX_API_KEY")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "ah-mock-api-key".to_string());
            for (key, value) in [
                ("OPENAI_BASE_URL", "https://api.openai.com/v1"),
                ("OPENAI_API_BASE", "https://api.openai.com/v1"),
                ("CODEX_API_BASE", "https://api.openai.com/v1"),
            ] {
                std::env::set_var(key, value);
            }
            std::env::set_var("OPENAI_API_KEY", &codex_api_key);
            std::env::set_var("CODEX_API_KEY", &codex_api_key);
        }

        let session_id = self
            .session_id
            .clone()
            .unwrap_or_else(|| format!("agent-start-{}", uuid::Uuid::new_v4()));
        let mut prepared = agent.prepare_launch(config).await?;
        if !capture_requested {
            return Ok((prepared, false));
        }
        if matches!(
            agent_software,
            AgentSoftware::Codex | AgentSoftware::CloudCodex
        ) {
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
            std::env::set_var(key, value);
        }

        // Resolve the running agent's version so the transparent request-capture
        // tee can stamp `--agent-version` onto every recorded request (feeding
        // `capture-agent-request-fixtures from-log`). Best-effort: a failed or
        // slow probe simply omits the version (recorded as empty) rather than
        // aborting the launch.
        let agent_version = agent.detect_version().await.ok().map(|v| v.version);
        let custom_backend = self.custom_llm_api_capture_backend(agent_software);
        let wrapped = match custom_backend {
            Some(backend) => {
                crate::agent_launchers::wrap_command_with_transparent_request_capture_backend(
                    agent_software,
                    child_program,
                    child_args,
                    &session_id,
                    agent_version.as_deref(),
                    Some(backend),
                )
            }
            None => crate::agent_launchers::wrap_command_with_transparent_request_capture(
                agent_software,
                child_program,
                child_args,
                &session_id,
                agent_version.as_deref(),
            ),
        };
        let Some((proxy_program, proxy_args, notification_socket)) = wrapped else {
            tracing::warn!(
                agent = %agent.name(),
                "Request capture was requested but no transparent capture wrapper was available"
            );
            return Ok((prepared, false));
        };

        let mut wrapper = tokio::process::Command::new(proxy_program);
        wrapper.args(proxy_args);
        if let Some(cwd) = prepared.as_std().get_current_dir() {
            wrapper.current_dir(cwd);
        }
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
            wrapper.env(key, value);
        }
        wrapper.env("AH_REQUEST_CAPTURE_ACTIVE", "1");

        tracing::info!(
            agent = %agent.name(),
            notification_socket,
            "Executing agent through transparent request-capture wrapper"
        );

        Ok((wrapper, true))
    }

    async fn exec_agent_with_optional_request_capture(
        &self,
        agent: &dyn AgentExecutor,
        agent_software: AgentSoftware,
        config: AgentLaunchConfig,
        extras_teardown_guard: Option<crate::agent::extras_launch::ExtrasTeardownGuard>,
    ) -> anyhow::Result<()> {
        let agent_home_cleanup = self
            .agent_home_session_cleanup_target(agent_software, &config.home_dir)
            .map(|home_dir| (agent_software, home_dir));
        if !self.request_capture_should_wrap_agent(agent_software) {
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

        let (command, capture_wrapped) = self
            .prepare_agent_command_with_optional_request_capture(agent, agent_software, config)
            .await?;

        Self::run_prepared_command_and_exit(
            command,
            if capture_wrapped {
                "transparent request-capture wrapper"
            } else {
                "agent command"
            },
            agent_home_cleanup,
            extras_teardown_guard,
        )
        .await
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
            let ok = Command::new(candidate)
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if let Ok(status) = ok {
                if status.success() {
                    return Ok(candidate.to_string());
                }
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
    async fn prepare_isolated_workspace(&self) -> anyhow::Result<Option<PreparedWorkspace>> {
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
        let output = cmd.output().context("Failed to execute `ah branch create` command")?;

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

        Ok(Some(workspace))
    }

    fn skips_host_workspace_prep_for_remote_sandbox(&self) -> bool {
        self.sandbox && matches!(self.sandbox_type.as_str(), "vm" | "devcontainer")
    }

    /// The execution target this invocation dispatches to.
    ///
    /// `run()` branches on exactly this value, so a test that pins this pins
    /// the real dispatch decision without booting anything.
    pub(crate) fn execution_target(&self) -> ExecutionTarget {
        ExecutionTarget::resolve(self.sandbox, &self.sandbox_type)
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
            .output()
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
        let path = config.home_dir.join(&relative);
        if let Some(file) = Self::remote_credential_file_from_path(agent, &relative, &path).await? {
            return Ok(vec![file]);
        }

        if config.copy_credentials {
            for candidate in Self::external_host_credential_candidate_paths(agent) {
                if let Some(file) =
                    Self::remote_credential_file_from_path(agent, &relative, &candidate).await?
                {
                    return Ok(vec![file]);
                }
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
        let api_key = Self::json_string_at(credentials, &["OPENAI_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["apiKey"]));

        if api_key.as_deref().is_some_and(|key| !Self::api_key_is_known_placeholder(key)) {
            return true;
        }

        if Self::json_string_at(credentials, &["oauth", "access_token"])
            .or_else(|| Self::json_string_at(credentials, &["tokens", "access_token"]))
            .or_else(|| Self::json_string_at(credentials, &["access_token"]))
            .or_else(|| Self::json_string_at(credentials, &["accessToken"]))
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

        let needs_scoped_auth = matches!(
            agent,
            AgentSoftware::Claude
                | AgentSoftware::Codex
                | AgentSoftware::Gemini
                | AgentSoftware::Qwen
                | AgentSoftware::Goose
                | AgentSoftware::Opencode
                | AgentSoftware::Grok
                | AgentSoftware::AntiGravity
                | AgentSoftware::Copilot
                | AgentSoftware::CursorCli
                | AgentSoftware::Cursor
        );
        if !needs_scoped_auth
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
        let expected_path = config.home_dir.join(Self::agent_home_credential_relative_path(agent));
        if path != expected_path {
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
        crate::rest_cli::direct_api_base_url_for(&crate::rest_cli::RestTargetArgs::default())
    }

    // ---------------------------------------------------------------------
    // `--role <name>` (M8)
    // ---------------------------------------------------------------------

    /// Resolve `--role` into the prompt text and the channel that carries it,
    /// or `None` when no role was selected.
    ///
    /// **The** resolution: both delivery sites call this, so the registry
    /// lookup, the three-layer configuration precedence, the refusal of an
    /// unknown role and the channel choice happen once as a rule even though
    /// they are applied at two points in a launch.
    ///
    /// The agent passed to the channel resolution is the **effective** agent,
    /// which is what actually runs. Under `--acp` that is
    /// [`AgentSoftware::Acp`], a bridge with no system-prompt flag of its own,
    /// so an ACP launch resolves to `assembly` — correctly, because handing the
    /// text to a flag the bridge does not pass is the "parsed, printed and
    /// never delivered" failure this flag exists to avoid.
    pub(crate) fn resolve_role_prompt(
        &self,
    ) -> anyhow::Result<Option<crate::role_prompt::LoadedRolePrompt>> {
        let Some(role) = self.role.as_deref() else {
            return Ok(None);
        };
        let merged =
            crate::config::load_config(self.cwd.as_ref().and_then(|cwd| cwd.to_str()), None, None)
                .map(|resolved| resolved.resolved_json)
                .unwrap_or_else(|_| serde_json::Value::Null);
        let selection = crate::role_prompt::resolve_role(role, &merged)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        selection.load(self.agent, &self.ah_lib).map(Some)
    }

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
        if self.prompt.is_some() {
            return Ok(None);
        }
        Ok(self.resolve_role_prompt()?.and_then(|role| {
            matches!(
                role.delivery,
                crate::role_prompt::RolePromptDelivery::Assembly
            )
            .then_some(role.text)
        }))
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
        if self.sandbox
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

        Ok(CreateTaskRequest {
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
            labels: match self.executor.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
                Some(executor_id) => std::collections::HashMap::from([(
                    crate::executor::discovery::EXECUTOR_PLACEMENT_LABEL.to_string(),
                    executor_id.to_string(),
                )]),
                None => std::collections::HashMap::new(),
            },
            webhooks: vec![],
            fleet: None,
            requires: Vec::new(),
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
        })
    }

    /// Create the task/session on the Direct API server and return the server's
    /// response.
    ///
    /// Builds its REST client through the shared [`crate::rest_cli::RestTargetArgs`]
    /// helper (same auth resolution as every other REST-backed command) and
    /// never touches the local daemon: no PID file is read or written, and
    /// `ah_server::ensure_daemon_running` is unreachable from here.
    async fn dispatch_direct_remote(&self, base_url: &str) -> anyhow::Result<CreateTaskResponse> {
        let request = self.build_direct_remote_task_request()?;
        let target = crate::rest_cli::RestTargetArgs::default()
            .client_for_base_url(base_url)
            .with_context(|| format!("building Direct API REST client for {base_url}"))?;
        target
            .rest_client()
            .create_task(&request)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
            .with_context(|| format!("creating task on remote server {base_url}"))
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
        crate::rest_cli::write_stdout_line(format!(
            "Task {} created on {base_url} (sessions: {sessions}). \
             Attach with: ah --api-base-url {base_url} session attach {}",
            response.task_id,
            response.session_ids.first().map(String::as_str).unwrap_or("<session-id>")
        ))
    }

    /// The directory whose `.agents/config.toml` the policy floor must read.
    ///
    /// Starts at `--cwd` (or the process working directory) and walks up to the
    /// nearest ancestor holding an `.agents` directory, falling back to the
    /// starting directory. The walk is bounded by the filesystem root, so it
    /// terminates on any path; it touches only directory metadata, so it is cheap
    /// enough to run before every launch.
    /// TPWI **M18** moved the walk itself into
    /// [`config_core::paths::discover_repo_root`], because M18 discharges M17
    /// residual 2 by giving `ah config --explain-security` the same discovery — and
    /// two independent copies of "which repository is this" is how the gate and the
    /// report stop describing the same one.
    ///
    /// The fallback to `start` is kept here and deliberately *not* in the shared
    /// function: for the gate, `Some(<a directory with no .agents>)` and `None` are
    /// equivalent (`load_config` finds no layer either way), whereas the report needs
    /// them distinguished so that "outside any repository" can print
    /// `(no scope set it)` rather than a scope it invented.
    fn policy_floor_repo_root(cwd: Option<&Path>) -> Option<PathBuf> {
        let start = match cwd {
            Some(path) => path.to_path_buf(),
            None => std::env::current_dir().ok()?,
        };
        config_core::paths::discover_repo_root(&start).or(Some(start))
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
    /// `platform/specs/Third-Party-Web-Integration.milestones.org`.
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
        // ancestor that has an `.agents` directory.
        let repo = Self::policy_floor_repo_root(self.cwd.as_deref())
            .map(|p| p.to_string_lossy().into_owned());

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
        if let Some(base_url) = self.direct_remote_base_url() {
            let response = self.dispatch_direct_remote(&base_url).await?;
            self.print_direct_remote_response(&base_url, &response)?;
            return Ok(());
        }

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
        if let Some(branch) = self.branch.clone() {
            let exec_path = crate::rest_branch_cmd::attach_to_branch(&branch).await?;
            self.cwd = Some(exec_path);
        }

        #[cfg(target_os = "linux")]
        let delegated_cgroup_root = if self.sandbox && self.sandbox_type == "local" {
            Some(crate::sandbox::acquire_delegated_cgroup_root()?)
        } else {
            None
        };

        // Resolve credentials account if --account specified or defaults available
        let resolved_credentials = self.resolve_credentials().await?;

        // Determine effective agent: account's agent type takes precedence if specified
        let agent_software = effective_agent_for_account(self.agent, &resolved_credentials);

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
        let agent: Box<dyn AgentExecutor> = match agent_software {
            AgentSoftware::Claude => Box::new(ah_agents::claude()),
            AgentSoftware::Codex => Box::new(ah_agents::codex()),
            AgentSoftware::Copilot => Box::new(ah_agents::copilot_cli()),
            AgentSoftware::CursorCli => Box::new(ah_agents::cursor_cli()),
            AgentSoftware::Cursor => Box::new(ah_agents::cursor()),
            AgentSoftware::Gemini => Box::new(ah_agents::gemini()),
            AgentSoftware::Acp => Box::new(ah_agents::acp()),
            AgentSoftware::Amp => Box::new(ah_agents::amp()),
            // Cloud agents should use ACP protocol via TypeScript adapters
            AgentSoftware::CloudCodex
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor
            | AgentSoftware::CloudJules => {
                anyhow::bail!(
                    "Cloud agent {} should be launched via ACP protocol with TypeScript adapters. \
                     Use 'ah task --agent {}' instead of 'ah agent start'.",
                    agent_software.display_name(),
                    agent_software.cli_arg()
                );
            }
            AgentSoftware::Opencode => Box::new(ah_agents::opencode()),
            AgentSoftware::Qwen => Box::new(ah_agents::qwen()),
            AgentSoftware::Goose => Box::new(ah_agents::goose()),
            AgentSoftware::Grok => Box::new(ah_agents::grok()),
            AgentSoftware::AntiGravity => Box::new(ah_agents::antigravity()),
            AgentSoftware::Antigravity => Box::new(ah_agents::antigravity_gui()),
        };

        // Check if this ACP launch explicitly requested direct local socket
        // forwarding. Recorded sessions usually inherit AH_TASK_MANAGER_SOCKET
        // from the outer recorder; those should keep the daemon-mediated event
        // path unless a harness opts into direct forwarding.
        let is_acp_with_socket = should_use_acp_socket_forwarding(
            agent_software,
            self.task_manager_socket.is_some(),
            self.sandbox,
        );

        let phase_clock = std::time::Instant::now();
        tracing::info!(
            target: "ah::agent::phases",
            phase = "start",
            elapsed_ms = 0u64,
            "Agent run starting"
        );

        // Prepare isolated workspace if not in-place mode. Skipped for
        // remote execution substrates because the VM/container `ah`
        // instance does its own workspace prep against the guest filesystem;
        // any host-side interpretation of `--cwd` is likely to be wrong.
        let skip_host_workspace_prep = self.skips_host_workspace_prep_for_remote_sandbox();
        let prepared_workspace =
            if self.working_copy != WorkingCopyMode::InPlace && !skip_host_workspace_prep {
                self.prepare_isolated_workspace().await?
            } else {
                None
            };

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

        // Prepend the directory containing the current `ah` binary to PATH so
        // agent child processes and their scripts can invoke `ah` subcommands.
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                std::env::set_var("PATH", prepend_path_var("PATH", exe_dir));
            }
        }

        // Build the selected-account projection before proxy preparation so a
        // selected Claude account can refresh before the proxy captures provider
        // credentials. This is required for local and remote proxy launches.
        let mut config = self.build_agent_config(agent_software, &resolved_credentials).await?;

        // Handle LLM API proxy configuration.
        if let Some(proxy_url) = &self.llm_api_proxy_url {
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
                    )
                },
            )
            .await?;
            config = config.api_server(proxy_url.clone());
            config = config.api_key(session_api_key);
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
        // (`[extras] default`) plus the `--with`/`--without` launch flags,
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
        let (mut extras_teardown_guard, extras_sandbox_posture) =
            self.apply_launch_extras(agent_software, &mut config)?;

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

        scrub_internal_env_vars();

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

            let result =
                self.run_acp_with_socket_forwarding(config, prepared_workspace.as_ref()).await;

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

            #[cfg(target_os = "macos")]
            {
                use ah_macos_launcher::{MmapExecPolicy, launch_in_sandbox};

                // Prepare command to get env vars and args
                let (cmd, capture_wrapped) = self
                    .prepare_agent_command_with_optional_request_capture(
                        agent.as_ref(),
                        agent_software,
                        config.clone(),
                    )
                    .await?;

                // Apply environment variables to current process so they propagate
                for (key, val) in cmd.as_std().get_envs() {
                    if let Some(val_str) = val {
                        std::env::set_var(key, val_str);
                    } else {
                        std::env::remove_var(key);
                    }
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
                let unix_socket_allow: Vec<std::path::PathBuf> = Vec::new();

                tracing::debug!(
                    "macOS sandbox: configuring launcher with working_dir = {:?}",
                    config.working_dir
                );
                // Extra exec allowlist for development environments (e.g., target/debug/deps).
                // In production, this should be empty.
                let extra_exec_allowlist: Vec<std::path::PathBuf> = Vec::new();

                let mut launcher_config = crate::sandbox::configure_macos_launcher(
                    full_cmd,
                    extras_effective_allow_network,
                    Some(&config.working_dir),
                    None,
                    &self.mount_rw,
                    MmapExecPolicy::Allow,
                    &[],
                    &[],
                    &unix_socket_allow,
                    &extra_exec_allowlist,
                );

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

                // Launch in sandbox
                launch_in_sandbox(launcher_config).context("Failed to launch agent in sandbox")?;

                // This should never return on success
                unreachable!("launch_in_sandbox should replace the current process")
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
                let (cmd, capture_wrapped) = self
                    .prepare_agent_command_with_optional_request_capture(
                        agent.as_ref(),
                        agent_software,
                        config.clone(),
                    )
                    .await?;

                // Create sandbox configuration from CLI parameters
                tracing::debug!("Linux sandbox: creating sandbox configuration");

                // Collect additional paths that need to be bind-mounted into the sandbox.
                // This includes the task manager socket directory so the sandboxed agent
                // can communicate back to the REST server's task manager listener.
                //
                // The socket path can come from either:
                // - CLI argument: --task-manager-socket
                // - Environment variable: AH_TASK_MANAGER_SOCKET (set by ah agent record)
                let mut extended_mount_rw: Vec<PathBuf> = self.mount_rw.clone();
                let socket_path_opt = self
                    .task_manager_socket
                    .clone()
                    .or_else(|| std::env::var("AH_TASK_MANAGER_SOCKET").ok().map(PathBuf::from));
                if let Some(ref socket_path) = socket_path_opt {
                    if let Some(socket_dir) = socket_path.parent() {
                        if socket_dir.exists() {
                            tracing::info!(
                                socket_dir = %socket_dir.display(),
                                "Linux sandbox: adding task manager socket directory to bind mounts"
                            );
                            extended_mount_rw.push(socket_dir.to_path_buf());
                        }
                    }
                }
                if let Some(out_dir) = prepared_request_capture_output_dir(&cmd, capture_wrapped)? {
                    extended_mount_rw.push(out_dir);
                }

                // M6: the append-only channel a sandboxed sub-session reaches
                // its supervisor through.
                //
                // `AH_SUPERVISOR_SESSION_ID` and `AH_SUPERVISOR_DAEMON_DB_PATH`
                // reach a child that inherits an environment and **not** one
                // this function launches, because
                // `build_sandbox_process_environment` admits only
                // `SANDBOX_RUNTIME_PARENT_ENV_VARS`. Widening that list would
                // hand an untrusted process the supervisor's whole ledger by
                // name, and in `--mode static` the write to it is
                // default-denied anyway. So this process — which is outside the
                // sandbox, still holds the supervisor's coordinates, and lives
                // exactly as long as the launch — binds an endpoint that can do
                // one thing, and the socket's private directory is bind-mounted
                // in the way the task-manager socket's is just above.
                //
                // The pair is read from this process's environment rather than
                // threaded from `run()`'s start because neither name is in
                // `INTERNAL_ENV_VARS`, which
                // `the_supervisor_channel_survives_the_internal_env_scrub`
                // pins.
                let supervisor_notify_endpoint = self.bind_supervisor_notify_endpoint(&config);
                if let Some(endpoint) = supervisor_notify_endpoint.as_ref() {
                    tracing::info!(
                        socket_dir = %endpoint.socket_dir().display(),
                        "Linux sandbox: adding the supervisor notification endpoint's directory \
                         to bind mounts"
                    );
                    extended_mount_rw.push(endpoint.socket_dir().to_path_buf());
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
                let mut sandbox = crate::sandbox::create_sandbox_from_args_with_cgroup_root(
                    extras_effective_allow_network,
                    self.allow_containers.unwrap_or(true),
                    allow_kvm,
                    self.seccomp.unwrap_or(false),
                    self.seccomp_debug.unwrap_or(false),
                    &extended_mount_rw,
                    &self.overlay,
                    Some(&config.working_dir),
                    delegated_cgroup_root,
                )?;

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
                // `issues/2026-10-04-the-supervisor-channel-does-not-cross-the-sandbox-env-allowlist.md`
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
                let llm_egress_hosts = llm_endpoint_egress_hosts(
                    config.api_server.as_deref(),
                    &env_vars,
                    agent_software,
                );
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

                sandbox = sandbox
                    .with_process_config(process_config)
                    .with_process_environment_policy(ProcessEnvironmentPolicy::Clear);

                tracing::info!(
                    "Linux sandbox: starting sandboxed process execution (network_isolated={}, working_dir={:?})",
                    !allow_network,
                    config.working_dir
                );

                let exec_result = sandbox.exec_process().await;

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

                let exec_result =
                    exec_result.with_context(|| sandbox_agent_execution_context(allow_network));
                combine_agent_execution_and_workspace_cleanup(exec_result, workspace_cleanup)
            }

            #[cfg(target_os = "windows")]
            {
                // Windows sandbox: run the agent inside a Job Object container.
                // This mirrors the macOS/Linux paths by using prepare_launch() to
                // obtain the full command and environment, then delegating to the
                // Windows sandbox launcher instead of exec'ing directly.

                tracing::debug!("Windows sandbox: preparing agent launch command");
                let (cmd, _) = self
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
                let (mut command, _) = self
                    .prepare_agent_command_with_optional_request_capture(
                        agent.as_ref(),
                        agent_software,
                        config,
                    )
                    .await?;
                let mut child = command.spawn()?;
                let status = child.wait().await?;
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
                // The child has exited; `process::exit` bypasses the Extras
                // teardown guard's `Drop`, so tear down explicitly now (mirroring
                // the agent-home cleanup above) — a foreground desktop launch
                // leaves no materialized Extra artifacts behind.
                if let Some(guard) = extras_teardown_guard.as_mut() {
                    guard.teardown_now();
                }
                let exit_code = match workspace_cleanup {
                    Ok(()) => status.code().unwrap_or(1),
                    Err(error) => {
                        tracing::error!(%error, "workspace cleanup remains retryable");
                        1
                    }
                };
                std::process::exit(exit_code);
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
            )
            .await?;
            unreachable!("exec() should replace the current process")
        }
    }

    /// Prepare a session with the LLM API proxy
    async fn prepare_proxy_session(
        &self,
        proxy_url: &str,
        agent: &dyn AgentExecutor,
        agent_software: AgentSoftware,
        resolved_credentials: &ResolvedCredentials,
    ) -> anyhow::Result<String> {
        // Generate or use provided API key for session
        let session_api_key = self.llm_api_key.clone().unwrap_or_else(|| {
            // Generate a random API key for the session
            format!("sk-session-{}", uuid::Uuid::new_v4().simple())
        });

        let credential_materials = self
            .proxy_credential_materials(agent, agent_software, resolved_credentials)
            .await?;

        let provider_name = credential_materials.provider_kind.name();
        let base_url = credential_materials.provider_kind.base_url();
        let model_mappings = Self::proxy_model_mappings(credential_materials.provider_kind);

        let auth_mode_str =
            Self::proxy_auth_mode_str(credential_materials.credential_info.auth_mode);
        let provider_headers = Self::proxy_headers_for_credential(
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
                    "headers": Self::proxy_headers_for_credential(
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
                    "alternate_credentials": alternate_credentials_json,
                    "dynamic_credential_source": credential_materials.dynamic_credential_source.clone()
                }
            ],
            "model_mappings": model_mappings,
            "default_provider": provider_name,
            "auto_switch_enabled": auto_switch_enabled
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

    async fn proxy_credential_materials(
        &self,
        agent: &dyn AgentExecutor,
        agent_software: AgentSoftware,
        resolved_credentials: &ResolvedCredentials,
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
                    )
                    .await?;
                let dynamic_credential_source = Some(self.proxy_dynamic_credential_source(
                    &credentials_config,
                    account.as_ref(),
                    provider_kind,
                    primary.auth_mode,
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
        }))
    }

    async fn proxy_alternate_credentials(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        primary_account: &ah_credentials::Account,
        primary_provider_kind: ProxyProviderKind,
        primary_auth_mode: AgentAuthMode,
    ) -> anyhow::Result<Vec<ProxyCredentialMaterial>> {
        let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
        registry
            .load()
            .await
            .context("Failed to load credential registry for proxy alternates")?;

        let mut alternates = Vec::new();
        for account in registry.active_accounts_for_agent(&primary_account.agent).await {
            if account.name == primary_account.name && account.agent == primary_account.agent {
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

                    alternates.push(ProxyCredentialMaterial {
                        account_name: account.name,
                        provider_kind,
                        credential_info,
                    });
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

        Ok(alternates)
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

        Ok(Self::proxy_credential_from_stored_credentials(
            account.agent,
            &material.credentials,
        ))
    }

    fn proxy_credential_from_stored_credentials(
        agent_software: AgentSoftware,
        credentials: &serde_json::Value,
    ) -> Option<(ProxyProviderKind, AgentCredentialInfo)> {
        match agent_software {
            AgentSoftware::Claude => Self::claude_proxy_credential_info(credentials)
                .map(|credential| (ProxyProviderKind::Anthropic, credential)),
            AgentSoftware::Codex => Self::codex_proxy_credential_info(credentials)
                .map(|credential| (ProxyProviderKind::OpenAi, credential)),
            AgentSoftware::Gemini => Self::gemini_proxy_credential_info(credentials)
                .map(|credential| (ProxyProviderKind::Google, credential)),
            AgentSoftware::Opencode => Self::opencode_proxy_credential_info(credentials),
            AgentSoftware::Qwen => Self::qwen_proxy_credential_info(credentials)
                .map(|credential| (ProxyProviderKind::OpenAi, credential)),
            AgentSoftware::Goose => Self::goose_proxy_credential_info(credentials),
            AgentSoftware::Grok => Self::grok_proxy_credential_info(credentials)
                .map(|credential| (ProxyProviderKind::OpenAi, credential)),
            AgentSoftware::AntiGravity => None,
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                Self::cursor_proxy_credential_info(credentials)
                    .map(|credential| (ProxyProviderKind::Cursor, credential))
            }
            AgentSoftware::Copilot => Self::copilot_proxy_credential_info(credentials)
                .map(|credential| (ProxyProviderKind::GitHub, credential)),
            _ => None,
        }
    }

    fn claude_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<AgentCredentialInfo> {
        if let Some(token) = Self::json_string_at(credentials, &["claudeAiOauth", "accessToken"]) {
            return Some(AgentCredentialInfo::oauth_subscription(token));
        }

        let token = Self::json_string_at(credentials, &["api_key"])
            .or_else(|| Self::json_string_at(credentials, &["apiKey"]))
            .or_else(|| Self::json_string_at(credentials, &["ANTHROPIC_API_KEY"]))
            .or_else(|| Self::json_string_at(credentials, &["primaryApiKey"]))?;

        if token.starts_with("sk-ant-oat01-") {
            Some(AgentCredentialInfo::oauth_subscription(token))
        } else {
            Some(AgentCredentialInfo::api_key(token))
        }
    }

    fn codex_proxy_credential_info(credentials: &serde_json::Value) -> Option<AgentCredentialInfo> {
        if let Some(api_key) = Self::json_string_at(credentials, &["OPENAI_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["apiKey"]))
        {
            return Some(AgentCredentialInfo::api_key(api_key));
        }

        let auth_mode = Self::json_string_at(credentials, &["auth_mode"]);
        let access_token = Self::json_string_at(credentials, &["oauth", "access_token"])
            .or_else(|| Self::json_string_at(credentials, &["tokens", "access_token"]))
            .or_else(|| Self::json_string_at(credentials, &["access_token"]))
            .or_else(|| Self::json_string_at(credentials, &["accessToken"]));

        let access_token = access_token?;

        if !auth_mode.as_deref().is_some_and(Self::codex_auth_mode_is_chatgpt_subscription) {
            tracing::warn!(
                "Stored Codex OAuth credentials without a known ChatGPT auth_mode cannot be exchanged in the proxy; using subscription token directly"
            );
        }

        let mut credential = AgentCredentialInfo::oauth_subscription(access_token);
        if let Some(account_id) = Self::json_string_at(credentials, &["chatgpt_account_id"])
            .or_else(|| Self::json_string_at(credentials, &["oauth", "chatgpt_account_id"]))
            .or_else(|| Self::json_string_at(credentials, &["oauth", "account_id"]))
            .or_else(|| Self::json_string_at(credentials, &["tokens", "chatgpt_account_id"]))
            .or_else(|| Self::json_string_at(credentials, &["tokens", "account_id"]))
        {
            credential = credential.with_chatgpt_account_id(account_id);
        }
        Some(credential)
    }

    fn codex_auth_mode_is_chatgpt_subscription(auth_mode: &str) -> bool {
        matches!(
            auth_mode,
            "oauth_subscription" | "chatgpt" | "chatgptAuthTokens"
        )
    }

    fn gemini_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<AgentCredentialInfo> {
        Self::json_string_at(credentials, &["GEMINI_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["GOOGLE_API_KEY"]))
            .or_else(|| Self::json_string_at(credentials, &["api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["apiKey"]))
            .map(AgentCredentialInfo::api_key)
    }

    fn opencode_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<(ProxyProviderKind, AgentCredentialInfo)> {
        if let Some(key) = Self::json_string_at(credentials, &["OPENAI_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["openai", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["openai", "apiKey"]))
            .or_else(|| Self::json_string_at(credentials, &["openai", "key"]))
            .or_else(|| Self::json_string_at(credentials, &["providers", "openai", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["providers", "openai", "key"]))
        {
            return Some((ProxyProviderKind::OpenAi, AgentCredentialInfo::api_key(key)));
        }

        if let Some(key) = Self::json_string_at(credentials, &["ANTHROPIC_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["anthropic", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["anthropic", "apiKey"]))
            .or_else(|| Self::json_string_at(credentials, &["anthropic", "key"]))
            .or_else(|| Self::json_string_at(credentials, &["providers", "anthropic", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["providers", "anthropic", "key"]))
        {
            return Some((
                ProxyProviderKind::Anthropic,
                AgentCredentialInfo::api_key(key),
            ));
        }

        if let Some(key) = Self::json_string_at(credentials, &["GOOGLE_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["GEMINI_API_KEY"]))
            .or_else(|| Self::json_string_at(credentials, &["google", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["google", "apiKey"]))
            .or_else(|| Self::json_string_at(credentials, &["google", "key"]))
            .or_else(|| Self::json_string_at(credentials, &["gemini", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["gemini", "key"]))
            .or_else(|| Self::json_string_at(credentials, &["providers", "google", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["providers", "google", "key"]))
        {
            return Some((ProxyProviderKind::Google, AgentCredentialInfo::api_key(key)));
        }

        Self::json_string_at(credentials, &["OPENCODE_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["apiKey"]))
            .map(|key| (ProxyProviderKind::OpenAi, AgentCredentialInfo::api_key(key)))
    }

    fn qwen_proxy_credential_info(credentials: &serde_json::Value) -> Option<AgentCredentialInfo> {
        Self::json_string_at(credentials, &["OPENAI_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["QWEN_API_KEY"]))
            .or_else(|| Self::json_string_at(credentials, &["api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["apiKey"]))
            .or_else(|| Self::json_string_at(credentials, &["security", "auth", "apiKey"]))
            .map(AgentCredentialInfo::api_key)
    }

    fn goose_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<(ProxyProviderKind, AgentCredentialInfo)> {
        if let Some(key) = Self::json_string_at(credentials, &["OPENAI_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["GOOSE_OPENAI_API_KEY"]))
            .or_else(|| Self::json_string_at(credentials, &["openai", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["openai", "apiKey"]))
            .or_else(|| Self::json_string_at(credentials, &["openai", "key"]))
        {
            return Some((ProxyProviderKind::OpenAi, AgentCredentialInfo::api_key(key)));
        }

        if let Some(key) = Self::json_string_at(credentials, &["ANTHROPIC_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["GOOSE_ANTHROPIC_API_KEY"]))
            .or_else(|| Self::json_string_at(credentials, &["anthropic", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["anthropic", "apiKey"]))
            .or_else(|| Self::json_string_at(credentials, &["anthropic", "key"]))
        {
            return Some((
                ProxyProviderKind::Anthropic,
                AgentCredentialInfo::api_key(key),
            ));
        }

        if let Some(key) = Self::json_string_at(credentials, &["GOOGLE_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["GEMINI_API_KEY"]))
            .or_else(|| Self::json_string_at(credentials, &["GOOSE_GOOGLE_API_KEY"]))
            .or_else(|| Self::json_string_at(credentials, &["GOOSE_GEMINI_API_KEY"]))
            .or_else(|| Self::json_string_at(credentials, &["google", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["google", "apiKey"]))
            .or_else(|| Self::json_string_at(credentials, &["google", "key"]))
            .or_else(|| Self::json_string_at(credentials, &["gemini", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["gemini", "key"]))
        {
            return Some((ProxyProviderKind::Google, AgentCredentialInfo::api_key(key)));
        }

        if let Some(key) = Self::json_string_at(credentials, &["OPENROUTER_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["GOOSE_OPENROUTER_API_KEY"]))
            .or_else(|| Self::json_string_at(credentials, &["openrouter", "api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["openrouter", "apiKey"]))
            .or_else(|| Self::json_string_at(credentials, &["openrouter", "key"]))
        {
            return Some((
                ProxyProviderKind::OpenRouter,
                AgentCredentialInfo::api_key(key),
            ));
        }

        let provider_kind =
            Self::goose_provider_hint(credentials).unwrap_or(ProxyProviderKind::OpenAi);
        Self::json_string_at(credentials, &["GOOSE_PROVIDER__API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["apiKey"]))
            .map(|key| (provider_kind, AgentCredentialInfo::api_key(key)))
    }

    fn grok_proxy_credential_info(credentials: &serde_json::Value) -> Option<AgentCredentialInfo> {
        if let Some(key) = Self::json_string_at(credentials, &["XAI_API_KEY"])
            .or_else(|| Self::json_string_at(credentials, &["GROK_CODE_XAI_API_KEY"]))
            .or_else(|| Self::json_string_at(credentials, &["api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["apiKey"]))
        {
            return Some(AgentCredentialInfo::api_key(key));
        }

        if let Some(token) = Self::json_string_at(credentials, &["access_token"])
            .or_else(|| Self::json_string_at(credentials, &["accessToken"]))
            .or_else(|| Self::json_string_at(credentials, &["key"]))
        {
            return Some(AgentCredentialInfo::oauth_subscription(token));
        }

        if let Some(entries) = credentials.as_object() {
            for entry in entries.values() {
                for field in ["XAI_API_KEY", "GROK_CODE_XAI_API_KEY", "api_key", "apiKey"] {
                    if let Some(key) = entry.get(field).and_then(|value| value.as_str()) {
                        if !key.trim().is_empty() {
                            return Some(AgentCredentialInfo::api_key(key.to_string()));
                        }
                    }
                }

                for field in ["key", "access_token", "accessToken"] {
                    if let Some(token) = entry.get(field).and_then(|value| value.as_str()) {
                        if !token.trim().is_empty() {
                            return Some(AgentCredentialInfo::oauth_subscription(
                                token.to_string(),
                            ));
                        }
                    }
                }
            }
        }

        None
    }

    fn cursor_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<AgentCredentialInfo> {
        if let Some(token) = Self::json_string_at(credentials, &["accessToken"])
            .or_else(|| Self::json_string_at(credentials, &["access_token"]))
            .or_else(|| Self::json_string_at(credentials, &["cursorAuth", "accessToken"]))
            .or_else(|| Self::json_string_at(credentials, &["cursorAuth/accessToken"]))
            .or_else(|| Self::json_string_at(credentials, &["CURSOR_ACCESS_TOKEN"]))
        {
            return Some(AgentCredentialInfo::bearer_token(token));
        }

        Self::json_string_at(credentials, &["apiKey"])
            .or_else(|| Self::json_string_at(credentials, &["api_key"]))
            .or_else(|| Self::json_string_at(credentials, &["cursorAuth", "apiKey"]))
            .or_else(|| Self::json_string_at(credentials, &["cursorAuth/apiKey"]))
            .map(AgentCredentialInfo::api_key)
    }

    fn copilot_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<AgentCredentialInfo> {
        Self::json_string_at(credentials, &["oauth_token"])
            .or_else(|| Self::json_string_at(credentials, &["access_token"]))
            .or_else(|| Self::json_string_at(credentials, &["github_token"]))
            .or_else(|| Self::json_string_at(credentials, &["GITHUB_TOKEN"]))
            .or_else(|| Self::copilot_token_from_config(credentials))
            .map(AgentCredentialInfo::bearer_token)
    }

    fn copilot_token_from_config(credentials: &serde_json::Value) -> Option<String> {
        let tokens = credentials.get("copilot_tokens")?.as_object()?;

        if let Some(login) = credentials.get("last_logged_in_user").and_then(|value| value.as_str())
        {
            let key = format!("https://github.com:{login}");
            if let Some(token) = tokens
                .get(&key)
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|token| !token.is_empty())
            {
                return Some(token.to_string());
            }
        }

        if let Some(user) =
            credentials.get("last_logged_in_user").and_then(|value| value.as_object())
        {
            if let Some(login) = user.get("login").and_then(|value| value.as_str()) {
                let host = user
                    .get("host")
                    .and_then(|value| value.as_str())
                    .unwrap_or("https://github.com");
                let key = format!("{host}:{login}");
                if let Some(token) = tokens
                    .get(&key)
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|token| !token.is_empty())
                {
                    return Some(token.to_string());
                }
            }
        }

        if let Some(token) = credentials
            .get("logged_in_users")
            .and_then(|value| value.as_array())
            .into_iter()
            .flatten()
            .filter_map(|user| user.as_object())
            .find_map(|user| {
                let login = user.get("login").and_then(|value| value.as_str())?;
                let host = user
                    .get("host")
                    .and_then(|value| value.as_str())
                    .unwrap_or("https://github.com");
                let key = format!("{host}:{login}");
                tokens
                    .get(&key)
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|token| !token.is_empty())
                    .map(str::to_string)
            })
        {
            return Some(token);
        }

        tokens
            .values()
            .filter_map(|value| value.as_str())
            .map(str::trim)
            .find(|token| !token.is_empty())
            .map(str::to_string)
    }

    fn goose_provider_hint(credentials: &serde_json::Value) -> Option<ProxyProviderKind> {
        let provider = Self::json_string_at(credentials, &["GOOSE_PROVIDER"])
            .or_else(|| Self::json_string_at(credentials, &["provider"]))
            .or_else(|| Self::json_string_at(credentials, &["PROVIDER"]))?;

        match provider.to_ascii_lowercase().as_str() {
            "openai" => Some(ProxyProviderKind::OpenAi),
            "anthropic" | "claude" => Some(ProxyProviderKind::Anthropic),
            "google" | "gemini" => Some(ProxyProviderKind::Google),
            "openrouter" => Some(ProxyProviderKind::OpenRouter),
            _ => None,
        }
    }

    fn json_string_at(credentials: &serde_json::Value, path: &[&str]) -> Option<String> {
        let mut value = credentials;
        for segment in path {
            value = value.get(*segment)?;
        }

        value
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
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

    fn proxy_model_mappings(provider_kind: ProxyProviderKind) -> Vec<serde_json::Value> {
        let provider_name = provider_kind.name();
        match provider_kind {
            ProxyProviderKind::OpenAi => vec![
                json!({"source_pattern": "gpt-4", "provider": provider_name, "model": "gpt-4o"}),
                json!({"source_pattern": "gpt-5", "provider": provider_name, "model": "gpt-5.5"}),
                json!({"source_pattern": "qwen", "provider": provider_name, "model": "gpt-4o"}),
            ],
            ProxyProviderKind::Anthropic => vec![
                json!({"source_pattern": "claude", "provider": provider_name, "model": "claude-opus-4-6"}),
                json!({"source_pattern": "haiku", "provider": provider_name, "model": "claude-haiku-4-5-20251001"}),
                json!({"source_pattern": "opus", "provider": provider_name, "model": "claude-opus-4-6"}),
                json!({"source_pattern": "sonnet", "provider": provider_name, "model": "claude-sonnet-4-5-20250929"}),
            ],
            ProxyProviderKind::Google => vec![
                json!({"source_pattern": "gemini", "provider": provider_name, "model": "gemini-2.5-pro"}),
            ],
            ProxyProviderKind::GitHub => vec![
                json!({"source_pattern": "copilot", "provider": provider_name, "model": "claude-sonnet-4-5-20250929"}),
            ],
            ProxyProviderKind::Cursor => vec![
                json!({"source_pattern": "cursor", "provider": provider_name, "model": "gpt-4o"}),
                json!({"source_pattern": "gpt", "provider": provider_name, "model": "gpt-4o"}),
            ],
            ProxyProviderKind::OpenRouter => vec![
                json!({"source_pattern": "gpt-4", "provider": provider_name, "model": "openai/gpt-4o"}),
            ],
        }
    }

    fn proxy_headers_for_credential(
        provider_name: &str,
        credential_info: &AgentCredentialInfo,
    ) -> HashMap<String, String> {
        let mut headers = HashMap::new();

        match (provider_name, credential_info.auth_mode) {
            ("anthropic", AgentAuthMode::ApiKey) => {
                headers.insert("x-api-key".to_string(), credential_info.token.clone());
            }
            ("google", AgentAuthMode::ApiKey) => {
                headers.insert("x-goog-api-key".to_string(), credential_info.token.clone());
                headers.insert("x-api-key".to_string(), credential_info.token.clone());
            }
            _ => {
                headers.insert(
                    "authorization".to_string(),
                    format!("Bearer {}", credential_info.token),
                );
            }
        }

        if credential_info.is_oauth() {
            if let Some(account_id) = &credential_info.chatgpt_account_id {
                headers.insert("chatgpt-account-id".to_string(), account_id.clone());
            }
        }

        headers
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

        // `--role`: resolved HERE, among the cheap refusals, and not where it
        // is delivered. Delivery happens in `build_launch_config`, which runs
        // after credentials and workspace preparation — so an unknown role
        // resolved there would be reported only once a workspace had been
        // provisioned, if the provisioning succeeded at all. A name that is not
        // a role is a typo, and a typo must cost nothing.
        self.resolve_role_prompt()?;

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
        // preamble (domain), each gated on its own vertical being armed.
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
    /// `[extras] default` config plus the `--with`/`--without` launch flags,
    /// **failing closed** (before any vault access) on a withheld / missing /
    /// unresolvable / revoked Extra. Returns the per-scope contributions (for the
    /// trust-tier posture) and the resolved set, or `None` when no Extras are
    /// configured/requested (a strict no-op).
    ///
    /// Shared by the LOCAL-executor materialization ([`Self::apply_launch_extras`])
    /// and the REMOTE-executor delivery ([`Self::remote_extras_bundle_env`]) so the
    /// two paths never diverge on the security-critical resolve.
    #[allow(clippy::type_complexity)]
    fn resolve_effective_extras(
        &self,
    ) -> anyhow::Result<
        Option<(
            Vec<(config_core::Scope, Vec<String>)>,
            Vec<crate::agent::extras_launch::ResolvedExtra>,
            serde_json::Value,
        )>,
    > {
        use crate::agent::extras_entitlement;
        use crate::agent::extras_launch::{self, DirExtraStore};
        use ah_extras::RevocationList;
        use ah_extras::fragment::enabled_flags;

        // Load the merged configuration. Its `extras` subtree is the EX11 key
        // model (`extras.<name>.enabled` / `.disabled` / `.options`) the EX12
        // resolver reads; the per-scope `[extras] default` array history feeds the
        // file→key-model bridge under the monotonic floor. A config-load hiccup
        // must not break a launch that uses no Extras.
        let repo_path = self.cwd.as_ref().map(|p| p.to_string_lossy().to_string());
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
        // `[extras] default` array at any scope, no merged `extras.<name>.enabled`
        // key, and no `--with`. (A merged `enabled` key alone — e.g. from a
        // database `extras` fragment — is now a live launch, off the floor array.)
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
        let store = DirExtraStore::new(store_roots);

        // EX9: the paid-Extra entitlement source. Production selects the platform
        // entitlement endpoint client (`GET /api/v1/orgs/:org/entitlements/:sku`,
        // PM1), built from `[network] service-base-url` + `AH_PLATFORM_ORG` /
        // `AH_PLATFORM_TOKEN`; with no platform configured a paid Extra resolves
        // fail-closed and is refused. Free Extras (no sku) never consult it. The
        // gate now runs INSIDE the EX12 resolver as its entitlement clamp — the
        // single production chokepoint feeding both the local materialization and
        // the remote-executor delivery — so an UNENTITLED paid Extra is refused
        // (fail-closed) before any materialization / bundling.
        let entitlement_source = extras_entitlement::PlatformEntitlementSource::new(
            config_result.config.network().service_base_url.clone(),
            extras_entitlement::platform_token_from_env(),
        );
        let org = extras_entitlement::platform_org_from_env();

        // LIVE launch resolution off the EX3 floor array: the EX12 enablement
        // resolver over the merged `extras` fragment (union base +
        // `--with`/`--without` + disabled/entitlement clamps + `affects_sessions`
        // routing), with the file `[extras] default` array bridged into the key
        // model under the monotonic floor.
        let launch = extras_launch::resolve_launch_enablement(
            &config_result.resolved_json,
            &per_scope,
            &self.with_extras,
            &self.without_extras,
            &store,
            &revocations,
            &entitlement_source,
            org.as_deref(),
        )?;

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

        Ok(Some((per_scope, launch.resolved, launch.merged)))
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

        let Some((_per_scope, resolved, merged)) = self.resolve_effective_extras()? else {
            return Ok(None);
        };
        let caps = agent_software.extra_translation_capability();

        // EX12/EX13: the per-Extra option override map threaded into the remote
        // translator — the SAME map the local seam builds (stored per-scope
        // `extras.<name>.options.<key>` values from the merged fragment with the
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
    fn apply_launch_extras(
        &self,
        agent_software: AgentSoftware,
        config: &mut AgentLaunchConfig,
    ) -> anyhow::Result<(
        Option<crate::agent::extras_launch::ExtrasTeardownGuard>,
        crate::agent::extras_launch::ExtrasSandboxPosture,
    )> {
        use crate::agent::extras_launch::{
            self, ExtrasProvenance, ExtrasSandboxPosture, ExtrasTeardownGuard,
            trust_tier_for_launch,
        };

        let unrestricted = || (None, ExtrasSandboxPosture::unrestricted());

        // Remote executors (devcontainer / VM / cloud) deliver + materialize the
        // effective Extra set INSIDE the executor where the agent runs (see
        // `run_vm_task` → `AH_EXTRAS_BUNDLE_BASE64` → the in-container
        // materialize hook), reusing the SAME resolve/translate/materialize. Skip
        // the LOCAL-executor materialization + credential injection here so a
        // remote launch neither pollutes the host working copy nor opens the
        // local vault; the effective-set credentials ride the cross-executor
        // vault sync, and the delivery fail-closes in `run_vm_task`.
        if self.is_remote_executor_launch() {
            return Ok(unrestricted());
        }

        // Resolve the effective Extra set (fail-closed) through the EX12 enablement
        // resolver over the merged `extras` fragment + `--with`/`--without`. `None`
        // ⇒ strict no-op (no Extras configured/requested). `merged` is the resolved
        // fragment (with the file-array bridge overlaid) — the source of the stored
        // per-extra `options` values threaded into materialization.
        let (per_scope, resolved, merged) = match self.resolve_effective_extras()? {
            Some(triple) => triple,
            None => return Ok(unrestricted()),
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
            trust_tier_for_launch(&per_scope, &resolved),
            egress_hosts,
        );
        for note in &posture.notes {
            tracing::info!(target: "ah::agent::extras", "{note}");
        }

        let caps = agent_software.extra_translation_capability();
        let version = caps.verified_version;
        let root = config.working_dir.clone();

        // EX12/EX13: the per-Extra option override map threaded into the
        // translator — the stored per-scope `extras.<name>.options.<key>` values
        // from the merged fragment with the per-task `--with name:key=value`
        // overrides layered on top — so an operator-selected option value reaches
        // the materialized skill / MCP artifact via `${options.<key>}`.
        let option_overrides =
            extras_launch::build_launch_option_overrides(&merged, &resolved, &self.with_extras);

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
            |config| self.inject_launch_credentials(config, &resolved),
        )?;

        for diagnostic in &materialized.unsupported {
            tracing::warn!(target: "ah::agent::extras", "{diagnostic}");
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

        Ok((Some(guard), posture))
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
        use ah_extras::load_extra;

        // Load the merged config to read the role config sources. A load hiccup with
        // no CLI role flags is a strict no-op.
        let (session_loop_roles, review_agents) = {
            let repo_path = self.cwd.as_ref().map(|p| p.to_string_lossy().to_string());
            match crate::config::load_config(repo_path.as_deref(), None, None) {
                Ok(result) => (
                    crate::role_extras::session_loop_roles_from_json(&result.resolved_json),
                    crate::role_extras::review_agents_from_json(&result.resolved_json),
                ),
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
        let store = DirExtraStore::new(self.extras_store_roots());
        let facts = |name: &str| -> Option<ExtraFacts> {
            let dir = store.extra_dir(name)?;
            let extra = load_extra(&dir).ok()?;
            Some(ExtraFacts::from_manifest(&extra.manifest))
        };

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
                &store,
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
    fn inject_launch_credentials(
        &self,
        config: &mut AgentLaunchConfig,
        resolved: &[crate::agent::extras_launch::ResolvedExtra],
    ) -> anyhow::Result<crate::agent::extras_launch::CredentialInjection> {
        // A credential of ANY target kind (env/file/keychain) requires the vault;
        // a skills-only / MCP-only effective set declares none and stays a no-op.
        let has_credentials =
            resolved.iter().any(|item| !item.extra.manifest.credentials.is_empty());
        if !has_credentials {
            return Ok(crate::agent::extras_launch::CredentialInjection::default());
        }

        let credentials_config = self.load_credentials_config()?;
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
        let passphrase = crate::credentials::commands::resolve_vault_passphrase(None)?;
        vault.unlock(&passphrase)?;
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

    /// Directories searched for Extra source trees (`<root>/<name>/extra.toml`),
    /// rooted at the AH home's `extras/` directory (honoring `AH_HOME`).
    ///
    /// Shares one definition with the `ah extras` CLI
    /// ([`crate::extras::extras_store_roots`]) so the store contract does not
    /// diverge between the launch path and the management commands.
    fn extras_store_roots(&self) -> Vec<PathBuf> {
        crate::extras::extras_store_roots()
    }

    /// Build AgentLaunchConfig from command line arguments
    ///
    /// If resolved_credentials contains an Account, credentials are copied from
    /// the registry to the agent's home directory instead of relying on the
    /// agent's default credential discovery.
    async fn build_agent_config(
        &self,
        agent_software: AgentSoftware,
        resolved_credentials: &ResolvedCredentials,
    ) -> anyhow::Result<AgentLaunchConfig> {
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

        // `--role <name>`: the registry's system prompt for that role, on
        // whichever channel this agent has. Applied AFTER the prompt, because
        // the universal `assembly` channel prepends to it.
        if let Some(role) = self.resolve_role_prompt()? {
            match role.delivery {
                crate::role_prompt::RolePromptDelivery::Append => {
                    config = config.system_prompt(role.text, true);
                }
                crate::role_prompt::RolePromptDelivery::Replace => {
                    config = config.system_prompt(role.text, false);
                }
                crate::role_prompt::RolePromptDelivery::Assembly => {
                    // The specification's universal fallback: "prepends the
                    // instructions to the initial user turn". For a launch that
                    // HAS an initial turn, that is here. For an empty start it
                    // is the first `ah session prompt`, which the ACP dispatch
                    // loop does with the same text from the same resolution —
                    // and an empty start reaching this arm with no channel is
                    // why `role_preamble_for_first_follow_up` exists rather
                    // than this silently dropping the role.
                    if let Some(prompt) = config.prompt.take() {
                        config.prompt = Some(format!("{}\n\n{prompt}", role.text));
                    }
                }
            }
        }

        // Set interactive mode based on --non-interactive flag
        config = config.interactive(!self.non_interactive);

        // Set API server if provided (will be overridden if using proxy)
        if let Some(api) = &self.llm_api {
            config = config.api_server(api.clone());
        }

        // Set API key if provided (will be overridden if using proxy)
        if let Some(key) = &self.llm_api_key {
            config = config.api_key(key.clone());
        } else if self.should_use_custom_llm_api_placeholder_key(resolved_credentials) {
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

        // Set working directory
        let cwd = self
            .cwd
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")));
        config = config.working_dir(cwd);

        let monitoring_capabilities = monitoring_capabilities_json(!self.no_monitoring);
        config = config
            .env("AH_MONITORING", if self.no_monitoring { "0" } else { "1" })
            .env("AH_MONITORING_CAPABILITIES", monitoring_capabilities);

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
                            let credential_path = projection.credential_path.clone();

                            // Disable default credential copying since we've already set them up
                            config = config.copy_credentials(false);
                            if account.agent == AgentSoftware::Claude {
                                config = config.env(
                                    CLAUDE_PROJECTED_CREDENTIAL_PATH_ENV,
                                    credential_path.to_string_lossy().to_string(),
                                );
                            }
                            if account.agent == AgentSoftware::Codex
                                && (config.api_key.is_none() || config.api_key_is_placeholder)
                                && ah_agents::codex::auth_value_allows_api_key_projection(
                                    &projection.credentials,
                                )
                            {
                                if let Some(credential) =
                                    Self::codex_proxy_credential_info(&projection.credentials)
                                        .filter(|credential| {
                                            credential.auth_mode == AgentAuthMode::ApiKey
                                        })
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
                                    Self::grok_proxy_credential_info(&projection.credentials)
                                        .filter(|credential| {
                                            credential.auth_mode == AgentAuthMode::ApiKey
                                        })
                                {
                                    config = config.env("XAI_API_KEY", credential.token);
                                }
                            }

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
            match resolved_credentials {
                ResolvedCredentials::Account(account) => {
                    if self.account.is_some() {
                        anyhow::bail!(
                            "--home-isolation host cannot use stored credential account '{}' because \
                             Agent Harbor would have to materialize those credentials in the real HOME; \
                             omit --account or use --home-isolation isolated",
                            account.name
                        );
                    }
                    tracing::info!(
                        account = %account.name,
                        agent = ?account.agent,
                        "--home-isolation host ignoring implicit stored credential account"
                    );
                    config = config.copy_credentials(false);
                }
                ResolvedCredentials::EnvironmentFallback => {
                    config = config.copy_credentials(false);
                }
            }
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
            let repo_path = self.cwd.as_ref().map(|p| p.to_string_lossy().to_string());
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

        // Set model only when the user supplied a generic or agent-specific
        // model flag. Otherwise preserve the third-party agent's own default
        // and any model configured in that agent's native config files.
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
            AgentSoftware::AntiGravity => self.model.clone(),
            AgentSoftware::Acp => self.model.clone(),
            // For other agents, use the general model flag or None
            _ => self.model.clone(),
        };

        if let Some(model) = model {
            config = config.model(model);
        }

        // Set snapshot command to use full path to ah agent fs snapshot.
        // Suppress stderr so that provider-unavailable errors (e.g. no AgentHarborFS daemon,
        // no btrfs/zfs backing) don't pollute the agent's terminal output when the hook
        // fires but no snapshot provider is configured.
        if let Ok(ah_path) = ah_full_path() {
            config = config.snapshot_cmd(format!("{} agent fs snapshot 2>/dev/null", ah_path));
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

        Ok(config)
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

    /// Resolve credentials using the M5 priority chain.
    ///
    /// This method implements the account resolution priority:
    /// 1. Explicit CLI flag (`--account <name>`)
    /// 2. Config defaults (`credentials.defaults.<agent>`)
    /// 3. Most-recent active account for agent type
    /// 4. Interactive prompt (if multiple accounts, no default)
    /// 5. Fallback to environment variables (existing behavior)
    async fn resolve_credentials(&self) -> anyhow::Result<ResolvedCredentials> {
        if self.should_skip_stored_credentials_for_custom_llm_api() {
            tracing::debug!(
                llm_api = ?self.llm_api,
                "Skipping stored credential resolution for explicit custom LLM API"
            );
            return Ok(ResolvedCredentials::EnvironmentFallback);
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

        let resolution_config = AccountResolutionConfig {
            explicit_account: self.account.clone(),
            agent: self.agent,
            // Allow interactive prompts in interactive (non-batch) mode
            allow_interactive: !self.non_interactive,
            task_account_hint: None, // Task metadata would be passed here if available
        };

        resolve_account(&credentials_config, &resolution_config)
            .await
            .context("Failed to resolve credential account")
    }

    fn should_skip_stored_credentials_for_custom_llm_api(&self) -> bool {
        self.llm_api.is_some() && self.account.is_none()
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
            _ => PathBuf::from(format!(".credentials/{}.json", agent.cli_arg())),
        }
    }

    /// Secret-bearing native files that may be materialized inside an
    /// AH-managed HOME while launching an agent.
    ///
    /// This includes both the canonical account-registry projection and
    /// launcher-specific derivatives or host credential copies. Keep the list
    /// deliberately narrower than general agent configuration/state paths so
    /// callers can retire credentials without discarding non-secret postmortem
    /// state. `ah review` consumes this list when its private recording daemon
    /// reaches a terminal path.
    pub(crate) fn agent_home_projected_secret_relative_paths(agent: AgentSoftware) -> Vec<PathBuf> {
        let mut paths = vec![Self::agent_home_credential_relative_path(agent)];
        match agent {
            AgentSoftware::Claude => paths.extend([
                PathBuf::from(".claude.json"),
                PathBuf::from(".config/claude/.credentials.json"),
                // `ah-agents::claude` derives this raw-token file for Claude
                // Code's dynamic `apiKeyHelper` from the projected OAuth JSON.
                PathBuf::from(".claude/agent-harbor-auth-token"),
            ]),
            AgentSoftware::Copilot => paths.extend([
                PathBuf::from(".config/gh/hosts.yml"),
                PathBuf::from(".copilot/config.json"),
            ]),
            AgentSoftware::Gemini => paths.extend([
                PathBuf::from(".gemini/google_accounts.json"),
                PathBuf::from(".gemini/oauth_creds.json"),
                PathBuf::from(".gemini/settings.json"),
            ]),
            AgentSoftware::Opencode => {
                paths.push(PathBuf::from(".local/share/opencode/auth.json"));
            }
            AgentSoftware::Qwen => paths.extend([
                PathBuf::from(".qwen/settings.json"),
                PathBuf::from(".qwen/oauth_creds.json"),
            ]),
            AgentSoftware::CursorCli | AgentSoftware::Cursor => paths.extend([
                PathBuf::from(".config/cursor/auth.json"),
                PathBuf::from(".cursor/cli-config.json"),
                PathBuf::from(".cursor/agent-cli-state.json"),
                PathBuf::from(".config/cursor/cli-config.json"),
            ]),
            AgentSoftware::Goose => paths.extend([
                PathBuf::from(".config/goose/config.yaml"),
                PathBuf::from(".config/goose/secrets.yaml"),
                PathBuf::from(".config/goose/profiles.yaml"),
            ]),
            AgentSoftware::Amp => {
                paths.push(PathBuf::from(".local/share/amp/secrets.json"));
            }
            AgentSoftware::AntiGravity => paths.push(PathBuf::from(
                ".gemini/antigravity-cli/antigravity-oauth-token",
            )),
            AgentSoftware::Codex
            | AgentSoftware::Grok
            | AgentSoftware::Antigravity
            | AgentSoftware::Acp
            | AgentSoftware::CloudCodex
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor
            | AgentSoftware::CloudJules => {}
        }
        paths.sort();
        paths.dedup();
        paths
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
            Self::proxy_credential_from_stored_credentials(agent, registry_credentials),
            Self::proxy_credential_from_stored_credentials(agent, agent_home_credentials),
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
        if let Some(value) = Self::json_string_at(credentials, path) {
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
        let registry_credentials =
            ah_credentials::storage::read_account_credentials(credentials_config, account, None)
                .await
                .context("Failed to read credentials from registry")?;
        let registry_credential_path = ah_credentials::storage::credential_file_path(
            credentials_config,
            &account.name,
            &account.agent,
            account.encrypted,
        )
        .context("Failed to resolve registry credential file path")?;

        if !self.home_isolation.enabled() {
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
        }

        let agent_home = self.build_home_dir(account.agent)?;
        let agent_home_credential_path =
            Self::agent_home_credential_path(&agent_home, account.agent);
        let agent_home_credentials = match Self::read_json_file_if_present(
            &agent_home_credential_path,
        )
        .await
        {
            Ok(Some(credentials)) => credentials,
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
                    path = %agent_home_credential_path.display(),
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
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent).await?;
        }

        let credentials_for_agent_home = if account.agent == AgentSoftware::Grok {
            match Self::grok_proxy_credential_info(&material.credentials) {
                Some(credential) if credential.auth_mode == AgentAuthMode::ApiKey => {
                    serde_json::json!({})
                }
                _ => material.credentials.clone(),
            }
        } else {
            material.credentials.clone()
        };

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

                fs::write(&target_path, credentials_json)
                    .await
                    .context("Failed to write credentials to agent home")?;
                Self::set_owner_read_write_permissions(&target_path).await?;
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
    /// agent's work is not the notification.
    #[cfg(target_os = "linux")]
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
            recipient_session: supervisor.session_id,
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
            AgentSoftware::Opencode => vec![
                // Current opencode (1.2+) stores the whole session in a single
                // SQLite db at .local/share/opencode/opencode.db — a SIBLING of
                // the legacy sessions/ and storage/ dirs below, so it must be
                // listed explicitly or the SQLite session leaks across
                // supervised runs. See crates/ah-agents/src/opencode_session/
                // session_writer.rs (file_extension "db", opencode.db).
                PathBuf::from(".local/share/opencode/opencode.db"),
                PathBuf::from(".local/share/opencode/sessions"),
                PathBuf::from(".local/share/opencode/storage/session"),
                PathBuf::from(".local/share/opencode/storage/message"),
                PathBuf::from(".local/share/opencode/storage/part"),
            ],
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
        // with `ah agent sandbox` to enforce isolation.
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
            agent_command: acp_command,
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
        session.set_terminate_after_turn(self.non_interactive);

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
                    provider,
                    ts: chrono::Utc::now(),
                },
            ));
            info!(
                "Emitted WorkspacePrepared event for branch path: {}",
                ws.exec_path.display()
            );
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
                let mut prompt_socket = ipc_connect(socket_path)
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
                    // `run_until_ended` observes process termination, not an
                    // ACP turn boundary. A live process remains pending here
                    // and continues to accept prompts through the other select
                    // branch. Once this future resolves, keeping the socket
                    // registered would advertise a dead consumer.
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
        let (remote_credentials, starting_point_image) = Self::prepare_remote_launch_with(
            agent_software,
            &config,
            |path| async move { ah_agents::claude::refresh_oauth_token_if_expired(&path).await },
            || {
                self.resolve_devcontainer_starting_point_image(
                    &config.working_dir,
                    emit_recorder_lifecycle,
                )
            },
        )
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
        Self::run_vm_task(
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
        .await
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
        let (remote_credentials, starting_point_image) = Self::prepare_remote_launch_with(
            agent_software,
            &config,
            |path| async move { ah_agents::claude::refresh_oauth_token_if_expired(&path).await },
            || self.resolve_vm_starting_point_image(&config.working_dir, emit_recorder_lifecycle),
        )
        .await?;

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
        let log_file = ah_logging::get_standard_log_path_for_component("daemon");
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
                let orch = match std::env::var("AWS_EC2_ENDPOINT") {
                    Ok(ep) if !ep.is_empty() => {
                        AwsEc2Orchestrator::from_default_chain_with_endpoint(ep)
                    }
                    _ => AwsEc2Orchestrator::from_default_chain(),
                }
                .map_err(|e| {
                    anyhow::anyhow!(
                        "AWS EC2 orchestrator failed to initialize: {}. \
                         Set AWS_ACCESS_KEY_ID + AWS_SECRET_ACCESS_KEY + AWS_REGION \
                         (or use the IMDSv2 IAM role path).",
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
                use ah_cloud_vm::nomad::{NomadConfig, NomadOrchestrator};
                let addr = std::env::var("NOMAD_ADDR")
                    .unwrap_or_else(|_| "http://127.0.0.1:4646".to_string());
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

fn monitoring_capabilities_json(enabled: bool) -> String {
    if enabled {
        serde_json::json!({
            "enabled": true,
            "transport": "transparent-mitm-or-proxy",
            "llm_request_capture": true,
            "token_usage_source": "provider-response",
            "tool_boundary_source": "llm-proxy+session-file",
            "snapshot_indicators": true,
            "event_fusion": "full",
        })
        .to_string()
    } else {
        serde_json::json!({
            "enabled": false,
            "transport": "none",
            "llm_request_capture": false,
            "token_usage_source": "none",
            "tool_boundary_source": "session-file-if-available",
            "snapshot_indicators": false,
            "event_fusion": "session-files-only",
        })
        .to_string()
    }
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
    let mut command = Command::new(executable);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match command.spawn() {
        Ok(child) => {
            tracing::info!(
                vm_id = %vm_id,
                orchestrator_id,
                watchdog_pid = child.id(),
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
async fn render_host_sse_session_events(base_url: &str, session_id: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::io::Write;

    let url = format!(
        "{}/api/v1/sessions/{}/events",
        base_url.trim_end_matches('/'),
        session_id
    );
    // The same insecure-TLS toggle the rest of the in-VM pool honors —
    // SC8 demos against the dev REST server use `AH_INSECURE_TLS=1`,
    // and the SSE endpoint runs on the same listener as
    // `vm-sessions/launch`, so reusing the toggle keeps the demo
    // ergonomic without leaking the option into production builds.
    let mut builder = reqwest::Client::builder().connect_timeout(std::time::Duration::from_secs(5));
    if std::env::var_os("AH_INSECURE_TLS").is_some() {
        builder = builder.danger_accept_invalid_certs(true);
    }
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
        overall_timeout: ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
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
    matches!(args.vm_orchestrator.as_str(), "qemu")
        || (cfg!(target_os = "linux") && matches!(args.vm_orchestrator.as_str(), "auto"))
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

    (super::workspace::WorkspaceCleanupArgs {
        cleanup_token: workspace.cleanup_token.clone(),
        exec_path: workspace.exec_path.clone(),
    })
    .run(None)
    .await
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
    Ok(())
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
                usage: usage.as_deref().map(ah_rest_api_contract::types::TokenUsage::from),
                serving_credential_account: serving_credential_account
                    .as_ref()
                    .map(|a| a.clone().into_bytes()),
                is_session_tied: *is_session_tied,
                timestamp: ts.timestamp_millis() as u64,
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
/// 2. Sibling directories of the current executable (binary distributions)
/// 3. The workspace `target/<profile>/deps` (dev builds)
fn find_command_trace_shim() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("AH_CMDTRACE_SHIM_PATH") {
        let candidate = PathBuf::from(path);
        if candidate.is_file() {
            return Some(candidate);
        }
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

fn propagate_raw_connect_redirect_env(mut config: AgentLaunchConfig) -> AgentLaunchConfig {
    let Ok(redirects) = std::env::var("AH_CMDTRACE_CONNECT_REDIRECTS") else {
        return config;
    };

    config = config.env("AH_CMDTRACE_CONNECT_REDIRECTS", redirects);
    // macOS needs to restrict propagation to avoid loading the Rust-built
    // arm64 shim into system arm64e binaries; Linux/Windows want the shim
    // in every descendant so AHR event fusion can attribute their syscalls.
    if cfg!(target_os = "macos") {
        config = config
            .env("AH_CMDTRACE_DISABLE_AUTO_PROPAGATION", "1")
            .env("AH_CMDTRACE_HIDE_PRELOAD_ENV", "1");
        if let Ok(skip_count) = std::env::var(RAW_CONNECT_HIDE_PRELOAD_SKIP_COUNT_ENV) {
            config = config.env(RAW_CONNECT_HIDE_PRELOAD_SKIP_COUNT_ENV, skip_count);
        }
    }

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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// The agent-home credential-ownership check must not log the credential
    /// registry's *source* when the registry fails to load.
    ///
    /// `ah_credentials::Error::Toml` renders the TOML decoder diagnostic, and
    /// that diagnostic quotes the offending line of `accounts.toml` verbatim —
    /// a line that can itself be a secret. Commit `3d48bd312` established the
    /// rule for `resolve_account`; this WARN is the same leak on the ordinary
    /// `ah agent start` path, where it fires without any opt-in and lands in
    /// whatever log sink the launch is wired to.
    ///
    /// The WARN must stay useful rather than be blanked, so this also pins that
    /// it still reports the account, the agent and a variant-derived
    /// classification of the failure.
    ///
    /// The leak assertion is made over the **whole** captured log rather than
    /// line by line: `toml::de::Error` renders multi-line and puts the offending
    /// source on a continuation line, so a per-line assertion passes while the
    /// secret is being written.
    #[tokio::test]
    async fn agent_home_ownership_check_does_not_log_the_registry_source() {
        use std::io::Write as _;
        use tracing::instrument::WithSubscriber as _;

        let log_path = std::env::temp_dir().join(format!(
            "ah-agent-home-ownership-registry-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &log_path,
            "starting agent-home ownership WARN leak regression\n",
        )
        .unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .without_time()
            .with_writer(std::sync::Mutex::new(
                std::fs::OpenOptions::new().append(true).open(&log_path).unwrap(),
            ))
            .finish();
        let dispatch = tracing::Dispatch::new(subscriber);

        let storage = tempfile::TempDir::new().expect("credentials storage");
        let credentials_config = ah_credentials::CredentialsConfig {
            storage_path: Some(storage.path().to_path_buf()),
            ..Default::default()
        };
        std::fs::write(
            credentials_config.accounts_file().unwrap(),
            "secret = start-ownership-secret-canary INVALID",
        )
        .unwrap();
        let account = ah_credentials::Account::new("pinned".to_string(), AgentSoftware::Codex);

        let multiple =
            AgentStartArgs::has_multiple_active_accounts_for_agent(&credentials_config, &account)
                .with_subscriber(dispatch.clone())
                .await;
        assert!(
            !multiple,
            "an unloadable registry cannot prove multiple active accounts; log: {}",
            log_path.display()
        );

        drop(dispatch);
        let captured = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            !captured.contains("canary"),
            "the credential registry source leaked into the ownership-check WARN; log: {}\n{captured}",
            log_path.display()
        );
        assert!(
            captured.contains(
                "Could not load credential registry while checking agent-home credential ownership"
            ),
            "the WARN must still be emitted; log: {}\n{captured}",
            log_path.display()
        );
        assert!(
            captured.contains("pinned") && captured.contains("malformed TOML"),
            "the WARN must still name the account and classify the failure; log: {}\n{captured}",
            log_path.display()
        );
        writeln!(
            std::fs::OpenOptions::new().append(true).open(&log_path).unwrap(),
            "ownership check warned with a classification and without the registry source"
        )
        .unwrap();
    }

    // ==================================================================
    // Home isolation — an isolated caller must be able to redirect every
    // location a launch writes to.
    //
    // nextest runs each test in its own process, so the `set_var` calls
    // below cannot race a sibling test.
    // ==================================================================

    /// Launching an agent materializes an AH-managed HOME and fills it with
    /// seeded agent configuration and projected credentials
    /// (`agent_home_projected_secret_relative_paths` — `.claude.json`,
    /// `.codex/auth.json`, …). A caller that isolated itself must get all of
    /// that inside its own directory.
    ///
    /// This is the regression for the `dirs::home_dir()` leak, and it fails on
    /// the old code on **both** platform families — which is the whole point,
    /// because the defect was invisible on Linux:
    ///
    /// * Windows: `dirs::home_dir()` is `SHGetKnownFolderPath(FOLDERID_Profile)`
    ///   and ignores `HOME`/`USERPROFILE`, so the old body resolved the
    ///   developer's real `C:\Users\<user>\.agent-harbor` and wrote agent state
    ///   into it.
    /// * unix: `dirs::home_dir()` reads `$HOME`, so the old body resolved the
    ///   *decoy* rather than the home the caller actually asked for.
    #[test]
    fn ah_managed_state_root_stays_inside_an_isolated_home() {
        let isolated = tempfile::TempDir::new().expect("isolated home");
        let decoy = tempfile::TempDir::new().expect("decoy home");

        std::env::remove_var("AH_HOME");
        std::env::set_var("HOME", decoy.path());
        std::env::set_var("USERPROFILE", decoy.path());
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());

        let root = ah_managed_state_root().expect("resolve AH state root");
        let agent_home = AgentStartArgs::managed_agent_home_path(&root, AgentSoftware::Claude);
        let seeded_config = agent_home.join(".claude.json");

        assert_eq!(
            root,
            isolated.path().join(".agent-harbor"),
            "AH state must live under the isolated home"
        );
        assert!(
            seeded_config.starts_with(isolated.path()),
            "a launch would seed {} — outside the isolated home {}",
            seeded_config.display(),
            isolated.path().display()
        );

        // Without this the expectation would be one the buggy code already met
        // on some platform, and the regression would not actually be pinned.
        assert_ne!(
            dirs::home_dir(),
            Some(isolated.path().to_path_buf()),
            "fixture is meaningless: dirs::home_dir() already agrees with the \
             isolated home, so this test would pass on the unfixed code"
        );
    }

    /// An explicit `AH_HOME` still outranks the home resolution — that is the
    /// override most harnesses and the review path use, and collapsing it into
    /// the home lookup would break session isolation.
    #[test]
    fn ah_managed_state_root_prefers_an_explicit_ah_home() {
        let ah_home = tempfile::TempDir::new().expect("ah home");
        let other = tempfile::TempDir::new().expect("other home");

        std::env::set_var("AH_HOME", ah_home.path());
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, other.path());

        assert_eq!(
            ah_managed_state_root().expect("resolve AH state root"),
            ah_home.path().to_path_buf()
        );
    }

    /// An empty `AH_HOME` is not a directory. Taking it literally would root
    /// AH's state at the process cwd, which is how "my agent HOME appeared in
    /// the middle of my repo" bugs happen.
    #[test]
    fn ah_managed_state_root_treats_empty_ah_home_as_unset() {
        let isolated = tempfile::TempDir::new().expect("isolated home");

        std::env::set_var("AH_HOME", "");
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());

        assert_eq!(
            ah_managed_state_root().expect("resolve AH state root"),
            isolated.path().join(".agent-harbor")
        );
    }

    // ==================================================================
    // EG3 — the base egress allowlist always includes the agent's LLM
    // endpoint so a sandboxed agent can reach its model.
    // (Gated to Linux because the callers `llm_endpoint_egress_hosts` and
    // `assemble_base_egress_allowlist` are Linux-only: they only exist to
    // seed the in-netns filtering resolver's allowlist.)
    // ==================================================================

    /// An explicit `--llm-api` / proxy URL is authoritative: its host (and only
    /// its host, no scheme/port/path) is the LLM egress host.
    #[cfg(target_os = "linux")]
    #[test]
    fn eg3_llm_host_from_explicit_api_server() {
        let hosts =
            llm_endpoint_egress_hosts(Some("http://localhost:8080/v1"), &[], AgentSoftware::Codex);
        assert_eq!(hosts, vec!["localhost".to_string()]);

        let hosts = llm_endpoint_egress_hosts(
            Some("https://proxy.internal.example:9000"),
            // A base-URL env is present but the explicit override wins.
            &[(
                "OPENAI_BASE_URL".to_string(),
                "https://ignored.example".to_string(),
            )],
            AgentSoftware::Codex,
        );
        assert_eq!(hosts, vec!["proxy.internal.example".to_string()]);
    }

    /// With no explicit override, a base-URL env the launcher injected for a
    /// non-default provider is honoured (accurate for e.g. OpenRouter accounts).
    #[cfg(target_os = "linux")]
    #[test]
    fn eg3_llm_host_from_base_url_env() {
        let hosts = llm_endpoint_egress_hosts(
            None,
            &[(
                "OPENAI_BASE_URL".to_string(),
                "https://openrouter.ai/api/v1".to_string(),
            )],
            AgentSoftware::Codex,
        );
        assert_eq!(hosts, vec!["openrouter.ai".to_string()]);
    }

    /// With neither an explicit override nor a base-URL env, the agent's default
    /// provider endpoint is used (Claude → api.anthropic.com, Codex →
    /// api.openai.com). This is the common `ah claude --allow-dynamic-domains`
    /// production shape.
    #[cfg(target_os = "linux")]
    #[test]
    fn eg3_llm_host_falls_back_to_agent_default_provider() {
        assert_eq!(
            llm_endpoint_egress_hosts(None, &[], AgentSoftware::Claude),
            vec!["api.anthropic.com".to_string()]
        );
        assert_eq!(
            llm_endpoint_egress_hosts(None, &[], AgentSoftware::Codex),
            vec!["api.openai.com".to_string()]
        );
    }

    /// The base allowlist admits the LLM host ALONGSIDE Extra-declared hosts when
    /// the firewall is active, and dedupes case-insensitively.
    #[cfg(target_os = "linux")]
    #[test]
    fn eg3_base_allowlist_includes_llm_host_when_firewall_active() {
        let extras = vec!["mcp.vendor.example".to_string()];
        let llm = vec!["api.anthropic.com".to_string()];
        let assembled = assemble_base_egress_allowlist(&extras, &llm, true);
        assert_eq!(
            assembled,
            vec![
                "mcp.vendor.example".to_string(),
                "api.anthropic.com".to_string()
            ]
        );

        // Deduped case-insensitively when the LLM host already appears.
        let extras = vec!["API.Anthropic.com".to_string()];
        let assembled =
            assemble_base_egress_allowlist(&extras, &["api.anthropic.com".to_string()], true);
        assert_eq!(assembled, vec!["API.Anthropic.com".to_string()]);
    }

    /// When the firewall is INACTIVE (no resolver control channel, no Extra
    /// hosts), the LLM host is NOT added — a plain open-network launch must never
    /// be silently forced onto the deny-by-default dynamic path.
    #[cfg(target_os = "linux")]
    #[test]
    fn eg3_base_allowlist_stays_empty_when_firewall_inactive() {
        let assembled =
            assemble_base_egress_allowlist(&[], &["api.anthropic.com".to_string()], false);
        assert!(
            assembled.is_empty(),
            "LLM host must not be added when the egress firewall is inactive: {assembled:?}"
        );
    }

    /// The `--allow-dynamic-domains` case: an empty Extra host list but an active
    /// firewall (resolver control channel wired) still admits the LLM host, so a
    /// real agent launched with only the domain knob can reach its model.
    #[cfg(target_os = "linux")]
    #[test]
    fn eg3_dynamic_domains_only_still_admits_llm_host() {
        let assembled =
            assemble_base_egress_allowlist(&[], &["api.anthropic.com".to_string()], true);
        assert_eq!(assembled, vec!["api.anthropic.com".to_string()]);
    }

    /// A network-isolated launch gets an uplink only behind a concrete LLM
    /// allowlist. DNS names use the dynamic resolver, while a hermetic proxy's
    /// IP literal uses the static nftables list and cannot accidentally widen
    /// general egress.
    #[cfg(target_os = "linux")]
    #[test]
    fn eg3_network_isolated_launch_allows_only_its_llm_endpoint() {
        let _log = create_test_log("eg3-network-isolated-llm-uplink");

        let hostname_plan =
            sandbox_egress_plan(false, false, &[], &["proxy.internal.example".to_string()]);
        assert!(hostname_plan.allow_internet);
        assert_eq!(
            hostname_plan.allowlist_hosts,
            vec!["proxy.internal.example".to_string()]
        );
        assert!(hostname_plan.allowlist_ips.is_empty());

        let ip_plan = sandbox_egress_plan(false, false, &[], &["192.0.2.44".to_string()]);
        assert!(ip_plan.allow_internet);
        assert!(ip_plan.allowlist_hosts.is_empty());
        assert_eq!(
            ip_plan.allowlist_ips,
            vec!["192.0.2.44".parse::<std::net::IpAddr>().unwrap()]
        );

        let no_destination_plan = sandbox_egress_plan(false, false, &[], &[]);
        assert!(!no_destination_plan.allow_internet);
        assert!(no_destination_plan.allowlist_hosts.is_empty());
        assert!(no_destination_plan.allowlist_ips.is_empty());
    }

    #[test]
    fn sandbox_failure_context_mentions_disabled_network_egress() {
        let context = sandbox_agent_execution_context(false);

        assert!(context.contains("sandbox network egress is disabled"));
        assert!(context.contains("--allow-network true"));
        assert_eq!(
            sandbox_agent_execution_context(true),
            "Failed to execute agent in sandbox"
        );
    }

    /// SSH-Remote-Sessions gap #1: the command-trace shim injection must merge
    /// with the `LD_PRELOAD` ALREADY pending on the agent config (e.g. the
    /// AgentHarborFS FS-interpose shim set by `remote::remote_agent_env`), NOT with
    /// `ah`'s own (empty) process env. Both shims must end up colon-joined so the
    /// agent's file ops AND its launched commands are interposed. The regression
    /// this guards: reading `std::env::var("LD_PRELOAD")` and then
    /// `config.env("LD_PRELOAD", ..)` OVERWROTE the FS shim, leaking the agent's
    /// file edits to the local disk.
    ///
    /// @tag ah-cli ssh-remote-sessions m12 gap1
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    fn prepend_path_var_in_config_merges_with_pending_fs_shim() {
        let fs_shim = "/lib/libagentharborfs_interpose_shim.so";
        let cmdtrace_shim = Path::new("/lib/libah_command_trace_shim.so");

        // The agent config already carries the FS-interpose shim (as
        // `remote_agent_env` sets it, flowing in via --agent-flags).
        let config = AgentLaunchConfig::new("/home/agent").env("LD_PRELOAD", fs_shim);

        let merged = prepend_path_var_in_config(&config, "LD_PRELOAD", cmdtrace_shim);

        // BOTH shims must be present, command-trace first (prepended).
        assert_eq!(
            merged,
            format!("{}:{}", cmdtrace_shim.display(), fs_shim),
            "the merge must combine the command-trace shim with the FS-interpose \
             shim already pending on the config"
        );

        // When the config has no pending LD_PRELOAD, fall back to the (here
        // empty) process env: just the command-trace shim.
        // SAFETY: single-threaded unit test; we explicitly clear the var.
        unsafe { std::env::remove_var("LD_PRELOAD") };
        let empty = AgentLaunchConfig::new("/home/agent");
        assert_eq!(
            prepend_path_var_in_config(&empty, "LD_PRELOAD", cmdtrace_shim),
            cmdtrace_shim.display().to_string(),
            "with no pending value and an empty process env, only the \
             command-trace shim is set (local passthrough non-regression)"
        );

        // The last pending entry wins (env_vars is applied last-wins by
        // `Command::envs`), and a duplicate shim is not doubled.
        let dup = AgentLaunchConfig::new("/home/agent")
            .env("LD_PRELOAD", fs_shim)
            .env("LD_PRELOAD", cmdtrace_shim.to_string_lossy().into_owned());
        assert_eq!(
            prepend_path_var_in_config(&dup, "LD_PRELOAD", cmdtrace_shim),
            cmdtrace_shim.display().to_string(),
            "merging a shim already present in the pending value must not duplicate it"
        );
    }

    #[test]
    fn daemon_endpoints_from_pid_file_uses_rest_and_fleet() {
        let pid = crate::daemon::DaemonPidFile {
            pid: std::process::id(),
            version: "test".to_string(),
            started_at: "2026-06-22T00:00:00Z".to_string(),
            control_sock: PathBuf::from("/tmp/ah.sock"),
            rest: Some(crate::daemon::RestEndpoint {
                host: "127.0.0.1".to_string(),
                port: 3001,
            }),
            fleet: Some(crate::daemon::RestEndpoint {
                host: "127.0.0.1".to_string(),
                port: 33749,
            }),
            acp_sock: None,
            task_manager_sock: None,
        };

        let endpoints = daemon_endpoints_from_pid_file(Some(&pid), 3999);

        assert_eq!(endpoints.base_url, "http://127.0.0.1:3001");
        assert_eq!(
            endpoints.fleet_url.as_deref(),
            Some("https://127.0.0.1:33749")
        );
        assert!(endpoints.fleet_required);
    }

    #[test]
    fn daemon_endpoints_from_pid_file_falls_back_to_rest_port_and_brackets_ipv6() {
        let pid = crate::daemon::DaemonPidFile {
            pid: std::process::id(),
            version: "test".to_string(),
            started_at: "2026-06-22T00:00:00Z".to_string(),
            control_sock: PathBuf::from("/tmp/ah.sock"),
            rest: None,
            fleet: Some(crate::daemon::RestEndpoint {
                host: "::1".to_string(),
                port: 4433,
            }),
            acp_sock: None,
            task_manager_sock: None,
        };

        let endpoints = daemon_endpoints_from_pid_file(Some(&pid), 3999);

        assert_eq!(endpoints.base_url, "http://127.0.0.1:3999");
        assert_eq!(endpoints.fleet_url.as_deref(), Some("https://[::1]:4433"));
    }

    #[test]
    fn vm_session_daemon_options_start_fleet_enabled_daemon_with_payload_identity() {
        let opts = vm_session_daemon_options_for(
            PathBuf::from("/opt/agent-harbor/bin/ah"),
            PathBuf::from("/tmp/ah-daemon.log"),
            PathBuf::from("/tmp/server.pid"),
            PathBuf::from("/tmp/control.sock"),
            vec![
                (OsString::from("AH_TEST_ENV"), OsString::from("1")),
                (
                    OsString::from("AH_DAEMON_PID_FILE"),
                    OsString::from("/tmp/stale.pid"),
                ),
                (
                    OsString::from("AH_DAEMON_CONTROL_SOCK"),
                    OsString::from("/tmp/stale.sock"),
                ),
            ],
        );

        let expected_args: Vec<OsString> = [
            "/opt/agent-harbor/bin/ah",
            "--log-file",
            "/tmp/ah-daemon.log",
            "server",
            "start",
            "--no-access-point-loop",
            "--fleet-listen",
            "127.0.0.1:0",
            "--rest-port",
            "0",
            "--acp-uds",
            "/tmp/acp.sock",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();

        assert_eq!(opts.pid_file_path, PathBuf::from("/tmp/server.pid"));
        assert_eq!(opts.control_sock_path, PathBuf::from("/tmp/control.sock"));
        assert_eq!(opts.spawn_args, expected_args);
        assert_eq!(
            opts.overall_timeout,
            ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT
        );
        assert!(opts.spawn_env.contains(&(OsString::from("AH_TEST_ENV"), OsString::from("1"))));
        assert!(opts.spawn_env.contains(&(
            OsString::from("AH_DAEMON_PID_FILE"),
            OsString::from("/tmp/server.pid")
        )));
        assert!(opts.spawn_env.contains(&(
            OsString::from("AH_DAEMON_CONTROL_SOCK"),
            OsString::from("/tmp/control.sock")
        )));
        assert!(
            opts.spawn_env
                .contains(&(OsString::from("AH_SOCKET_DIR"), OsString::from("/tmp")))
        );
        assert!(!opts.spawn_env.iter().any(|(_, value)| value == OsStr::new("/tmp/stale.pid")));
        assert!(!opts.spawn_env.iter().any(|(_, value)| value == OsStr::new("/tmp/stale.sock")));
        assert!(opts.expected_version.is_some());
        assert!(opts.expected_version.as_deref().is_some_and(|version| {
            version.contains("|runtime-tools:") && version.contains("cloud-localds=")
        }));
        assert!(opts.spawn_env.iter().any(|(key, value)| {
            key == OsStr::new("AH_DAEMON_PAYLOAD_VERSION")
                && value == OsStr::new(opts.expected_version.as_deref().unwrap())
        }));
    }

    #[test]
    #[serial_test::serial]
    fn vm_session_daemon_context_preserves_ah_home_paths_across_internal_env_scrub() {
        let ah_home = tempfile::TempDir::new().expect("temp AH_HOME");
        let _home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _pid = EnvVarGuard::remove("AH_DAEMON_PID_FILE");
        let _control = EnvVarGuard::remove("AH_DAEMON_CONTROL_SOCK");
        // `AH_SOCKET_DIR` outranks `AH_HOME` for the control socket, and the
        // test harness (scripts/run-test-suite.sh) exports it for every run.
        let _socket_dir = EnvVarGuard::remove("AH_SOCKET_DIR");
        let _task_socket = EnvVarGuard::set("AH_TASK_MANAGER_SOCKET", "/tmp/leaked-task.sock");

        let context = vm_session_daemon_context_from_current_env();
        scrub_internal_env_vars();

        assert_eq!(std::env::var_os("AH_HOME"), None);
        assert_eq!(context.pid_file_path, ah_home.path().join("server.pid"));
        assert_eq!(
            context.control_sock_path,
            ah_home.path().join("daemon.sock")
        );
        assert!(
            context.spawn_env.contains(&(
                OsString::from("AH_HOME"),
                ah_home.path().as_os_str().to_os_string()
            )),
            "daemon spawn env should retain AH_HOME for DB/state isolation"
        );
        assert!(
            !context
                .spawn_env
                .iter()
                .any(|(key, _)| key == OsStr::new("AH_TASK_MANAGER_SOCKET")),
            "daemon spawn env must not leak task-manager session env"
        );
    }

    #[tokio::test]
    async fn wait_for_vm_session_daemon_endpoints_rejects_live_daemon_without_fleet() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("server.pid");
        crate::daemon::write_pid_file_atomic(
            &pid_file,
            &crate::daemon::DaemonPidFile {
                pid: std::process::id(),
                version: "test".to_string(),
                started_at: "2026-06-22T00:00:00Z".to_string(),
                control_sock: dir.path().join("daemon.sock"),
                rest: Some(crate::daemon::RestEndpoint {
                    host: "127.0.0.1".to_string(),
                    port: 3001,
                }),
                fleet: None,
                acp_sock: None,
                task_manager_sock: None,
            },
        )
        .expect("write pid file");

        let err = wait_for_vm_session_daemon_endpoints_with_grace(
            &pid_file,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_millis(1),
        )
        .await
        .expect_err("daemon without fleet must be incompatible");
        let message = format!("{err:#}");

        assert!(
            message.contains("remained incompatible with VM session launch"),
            "error should explain incompatible live daemon: {message}"
        );
        assert!(
            message.contains("fleet endpoint"),
            "error should name missing fleet endpoint: {message}"
        );
    }

    #[test]
    fn qemu_guest_callback_rewrites_loopback_daemon_urls_to_host_gateway() {
        let args = vm_orch_test_args("vm", "qemu", "linux");

        assert_eq!(
            guest_callback_url_for_vm_session("http://127.0.0.1:46395", &args).unwrap(),
            "http://10.0.2.2:46395/"
        );
        assert_eq!(
            guest_callback_url_for_vm_session("https://localhost:59552", &args).unwrap(),
            "https://10.0.2.2:59552/"
        );
        assert_eq!(
            guest_callback_url_for_vm_session("https://[::1]:59552", &args).unwrap(),
            "https://10.0.2.2:59552/"
        );
    }

    #[test]
    fn qemu_guest_callback_preserves_non_loopback_daemon_urls() {
        let args = vm_orch_test_args("vm", "qemu", "linux");

        assert_eq!(
            guest_callback_url_for_vm_session("http://192.0.2.10:46395", &args).unwrap(),
            "http://192.0.2.10:46395/"
        );
    }

    #[test]
    fn non_qemu_guest_callback_preserves_loopback_daemon_urls() {
        let args = vm_orch_test_args("vm", "tart", "macos");

        assert_eq!(
            guest_callback_url_for_vm_session("http://127.0.0.1:46395", &args).unwrap(),
            "http://127.0.0.1:46395"
        );
    }

    #[test]
    #[serial_test::serial(remote_session_task_label_env)]
    fn remote_session_task_label_uses_recorder_task_prompt_env() {
        let _log = create_test_log("remote-session-task-label-env");
        let _guard = EnvVarGuard::set(RECORD_TASK_PROMPT_ENV, "  ah review security reviewer  ");

        assert_eq!(
            remote_session_task_label_from_env().as_deref(),
            Some("ah review security reviewer"),
            "remote VM/devcontainer session metadata should reuse the concise recorder task label"
        );
    }

    #[test]
    #[serial_test::serial(remote_session_task_label_env)]
    fn remote_session_task_label_omits_blank_recorder_task_prompt_env() {
        let _log = create_test_log("remote-session-task-label-blank-env");
        let _guard = EnvVarGuard::set(RECORD_TASK_PROMPT_ENV, "   \n\t  ");

        assert_eq!(
            remote_session_task_label_from_env(),
            None,
            "blank recorder task labels must not override the real execution prompt"
        );
    }

    #[test]
    fn vm_session_owner_ids_do_not_treat_foreground_review_session_as_task() {
        let log = create_test_log("vm-session-owner-ids-foreground-review");
        let _failure_log = FailureLog(log.clone());
        let foreground_session = "7d27c42a-0974-4b2f-86f4-fe28fe65af51";

        let foreground = vm_session_owner_ids(None, Some(foreground_session));
        assert_eq!(
            foreground,
            (None, Some(foreground_session)),
            "a recorder-created foreground review session must be sent only as parent_session_id; log={}",
            log.display()
        );

        let task_backed = vm_session_owner_ids(
            Some("  persisted-team-task  "),
            Some("  recorder-parent-session  "),
        );
        assert_eq!(
            task_backed,
            (Some("persisted-team-task"), Some("recorder-parent-session")),
            "an explicit AH_TASK_ID must remain a distinct, server-verified task link; log={}",
            log.display()
        );

        let blank_task = vm_session_owner_ids(Some(" \n\t "), Some(foreground_session));
        assert_eq!(
            blank_task,
            (None, Some(foreground_session)),
            "blank task input must not claim ownership or suppress the authorized parent; log={}",
            log.display()
        );
        append_test_log(
            &log,
            "foreground task_id=None parent_session_id=7d27c42a-0974-4b2f-86f4-fe28fe65af51; explicit task remains separate; blank task omitted",
        );
    }

    #[test]
    fn remote_session_prompt_uses_resolved_launch_config_prompt() {
        let _log = create_test_log("remote-session-prompt-config");
        let mut args = vm_orch_test_args("vm", "qemu", "linux");
        args.prompt = None;
        let config =
            AgentLaunchConfig::new("/tmp/ah-remote-session-home").prompt("review prompt body");

        assert_eq!(
            remote_session_prompt(&config, &args),
            Some("review prompt body"),
            "VM/devcontainer REST launches must forward prompts resolved from --prompt-file"
        );
    }

    #[test]
    fn remote_session_prompt_falls_back_to_agent_args_prompt() {
        let _log = create_test_log("remote-session-prompt-args-fallback");
        let mut args = vm_orch_test_args("vm", "qemu", "linux");
        args.prompt = Some("inline prompt body".to_string());
        let config = AgentLaunchConfig::new("/tmp/ah-remote-session-home");

        assert_eq!(
            remote_session_prompt(&config, &args),
            Some("inline prompt body"),
            "legacy callers that populate AgentStartArgs.prompt directly should keep working"
        );
    }

    struct EnvVarGuard {
        key: &'static str,
        original: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn preserve(key: &'static str) -> Self {
            Self {
                key,
                original: std::env::var_os(key),
            }
        }

        fn set(key: &'static str, value: &str) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, original }
        }

        fn remove(key: &'static str) -> Self {
            let original = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, original }
        }

        fn set_path(key: &'static str, value: &Path) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(value) = &self.original {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    fn create_test_log(test_name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("ah-cli-{test_name}-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&path, format!("starting {test_name}\n"))
            .expect("test log should be created");
        path
    }

    struct FailureLog(PathBuf);

    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    struct ResultFailureLog {
        path: PathBuf,
        completed: bool,
    }

    impl ResultFailureLog {
        fn new(path: PathBuf) -> Self {
            Self {
                path,
                completed: false,
            }
        }

        fn complete(&mut self) {
            self.completed = true;
        }
    }

    impl Drop for ResultFailureLog {
        fn drop(&mut self) {
            if !self.completed && !std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    fn append_test_log(path: &Path, message: &str) {
        use std::io::Write as _;

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .expect("test log should remain writable");
        writeln!(file, "{message}").expect("test log entry should be written");
    }

    #[test]
    fn agent_completion_reports_retryable_workspace_cleanup_failure() {
        let log = create_test_log("agent-completion-reports-workspace-cleanup-failure");
        let _failure_log = FailureLog(log.clone());
        let error = combine_agent_execution_and_workspace_cleanup::<()>(
            Err(anyhow::anyhow!("agent exited unsuccessfully")),
            Err(anyhow::anyhow!("exact ZFS absence was not confirmed")),
        )
        .expect_err("both failures must remain visible");
        let rendered = format!("{error:#}");
        assert!(rendered.contains("agent exited unsuccessfully"));
        assert!(rendered.contains("workspace cleanup remains retryable"));
        assert!(rendered.contains("exact ZFS absence was not confirmed"));

        let cleanup_only = combine_agent_execution_and_workspace_cleanup(
            Ok(()),
            Err(anyhow::anyhow!("cleanup failed")),
        )
        .expect_err("successful execution must not hide cleanup failure");
        assert!(cleanup_only.to_string().contains("cleanup failed"));
        std::fs::write(
            &log,
            format!("combined_error={rendered}\ncleanup_only={cleanup_only:#}\n"),
        )
        .expect("write test log");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sandbox_process_environment_drops_supervisor_state_and_keeps_explicit_entries() {
        let log_path = create_test_log("sandbox-process-environment-allowlist");
        let parent = vec![
            (
                "PATH".to_string(),
                "/nix/store/agent-tools/bin:/usr/bin".to_string(),
            ),
            ("LANG".to_string(), "en_US.UTF-8".to_string()),
            ("LC_TIME".to_string(), "C".to_string()),
            ("__NIXOS_SET_ENVIRONMENT_DONE".to_string(), "1".to_string()),
            (
                "AH_CMDTRACE_SESSION_SOCKET".to_string(),
                "/run/user/1000/trace.sock".to_string(),
            ),
            ("DIRENV_DIFF".to_string(), "x".repeat(256 * 1024)),
            (
                "NIX_CFLAGS_COMPILE".to_string(),
                "-I/nix/store/private-dependency/include".to_string(),
            ),
            ("IN_NIX_SHELL".to_string(), "impure".to_string()),
            (
                "CARGO_TARGET_DIR".to_string(),
                "/nix/store/supervisor-target".to_string(),
            ),
            (
                "buildInputs".to_string(),
                "/nix/store/a /nix/store/b".to_string(),
            ),
            ("OPENAI_API_KEY".to_string(), "ambient-secret".to_string()),
            (
                "AWS_SECRET_ACCESS_KEY".to_string(),
                "ambient-cloud-secret".to_string(),
            ),
            (
                "SSH_AUTH_SOCK".to_string(),
                "/run/user/1000/ssh-agent".to_string(),
            ),
            (
                "LD_PRELOAD".to_string(),
                "/tmp/ambient-preload.so".to_string(),
            ),
            (
                "DYLD_INSERT_LIBRARIES".to_string(),
                "/tmp/ambient-dyld.dylib".to_string(),
            ),
        ];
        let command = vec![
            ("LANG".to_string(), None),
            ("HOME".to_string(), Some("/tmp/task-home".to_string())),
            (
                "OPENAI_API_KEY".to_string(),
                Some("task-scoped-key".to_string()),
            ),
            (
                "LD_PRELOAD".to_string(),
                Some("/nix/store/ah-monitor.so".to_string()),
            ),
        ];

        let without_explicit_preload =
            build_sandbox_process_environment(parent.clone(), std::iter::empty());
        let environment = build_sandbox_process_environment(parent, command);
        let as_map: BTreeMap<_, _> = environment.iter().cloned().collect();
        let total_bytes: usize =
            environment.iter().map(|(key, value)| key.len() + value.len() + 2).sum();
        std::fs::write(
            &log_path,
            format!(
                "keys={:?}\ntotal_bytes={total_bytes}\n",
                as_map.keys().collect::<Vec<_>>()
            ),
        )
        .expect("write sandbox environment regression log");

        assert_eq!(
            as_map.get("PATH").map(String::as_str),
            Some("/nix/store/agent-tools/bin:/usr/bin"),
            "the Nix-provided tool path must remain available; log={}",
            log_path.display()
        );
        assert_eq!(as_map.get("LC_TIME").map(String::as_str), Some("C"));
        assert_eq!(
            as_map.get("__NIXOS_SET_ENVIRONMENT_DONE").map(String::as_str),
            Some("1"),
            "NixOS shells must not replace the inherited dev-shell PATH; log={}",
            log_path.display()
        );
        assert!(!as_map.contains_key("LANG"), "command removal must win");
        assert_eq!(as_map.get("TMPDIR").map(String::as_str), Some("/tmp"));
        assert_eq!(
            as_map.get("AH_CMDTRACE_SESSION_SOCKET").map(String::as_str),
            Some("/run/user/1000/trace.sock")
        );
        assert_eq!(
            as_map.get("OPENAI_API_KEY").map(String::as_str),
            Some("task-scoped-key"),
            "an adapter's deliberate credential must override a dropped ambient value"
        );
        assert_eq!(
            as_map.get("LD_PRELOAD").map(String::as_str),
            Some("/nix/store/ah-monitor.so"),
            "only the explicitly prepared monitor preload may enter the sandbox"
        );
        assert!(
            without_explicit_preload
                .iter()
                .all(|(key, _)| key != "LD_PRELOAD" && key != "DYLD_INSERT_LIBRARIES"),
            "ambient dynamic-loader injection leaked into the sandbox; log={}",
            log_path.display()
        );
        for forbidden in [
            "DIRENV_DIFF",
            "NIX_CFLAGS_COMPILE",
            "IN_NIX_SHELL",
            "CARGO_TARGET_DIR",
            "buildInputs",
            "AWS_SECRET_ACCESS_KEY",
            "SSH_AUTH_SOCK",
            "DYLD_INSERT_LIBRARIES",
        ] {
            assert!(
                !as_map.contains_key(forbidden),
                "{forbidden} leaked into the sandbox; log={}",
                log_path.display()
            );
        }
        assert!(
            total_bytes < 16 * 1024,
            "bulk parent state must not dominate the child environment; bytes={total_bytes}; log={}",
            log_path.display()
        );
    }

    /// The sandbox hands an untrusted agent a capability, not the supervisor's
    /// ledger — and the substrate's own carrier of that ledger survives the
    /// internal scrub so an endpoint can be built out of it.
    ///
    /// Three claims the M6 socket design rests on, each of which was a measured
    /// surprise rather than a guess:
    ///
    ///   1. `AH_SUPERVISOR_SESSION_ID` and `AH_SUPERVISOR_DAEMON_DB_PATH` are
    ///      dropped by the allowlist. That is the defect
    ///      `issues/2026-10-04-...-sandbox-env-allowlist.md` recorded, and it is
    ///      asserted as *intended* here: the fix narrowed the capability instead
    ///      of widening this list, so a later widening should fail this cell and
    ///      be argued rather than slipped in.
    ///   2. `AH_SUPERVISOR_NOTIFY_SOCKET` is dropped too. An inherited value
    ///      names an endpoint scoped to a different sub-session, so the Linux
    ///      arm re-adds the one it bound and nothing else may arrive.
    ///   3. the pair is **not** in `INTERNAL_ENV_VARS`, which is how
    ///      `bind_supervisor_notify_endpoint` can read the supervisor's
    ///      coordinates out of its own environment at the point the sandbox is
    ///      built. Adding either name there would silently unbind every
    ///      endpoint.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag security
    /// @tag unit
    #[cfg(target_os = "linux")]
    #[test]
    fn the_sandbox_env_carries_a_capability_and_not_the_supervisors_ledger() {
        let parent = vec![
            (
                crate::session_progress::ENV_SUPERVISOR_SESSION_ID.to_string(),
                "ses_super".to_string(),
            ),
            (
                crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH.to_string(),
                "/home/supervisor/.ah/daemon.sqlite".to_string(),
            ),
            (
                crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET.to_string(),
                "/run/user/1000/ah/sup-stale/events.sock".to_string(),
            ),
            ("PATH".to_string(), "/usr/bin".to_string()),
        ];
        let environment = build_sandbox_process_environment(parent, std::iter::empty());
        let as_map: BTreeMap<_, _> = environment.into_iter().collect();
        for dropped in [
            crate::session_progress::ENV_SUPERVISOR_SESSION_ID,
            crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH,
            crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET,
        ] {
            assert!(
                !as_map.contains_key(dropped),
                "{dropped} must not reach a sandboxed agent by inheritance: the supervisor's \
                 ledger is not a capability, and a stale endpoint is somebody else's",
            );
        }

        for carried in [
            crate::session_progress::ENV_SUPERVISOR_SESSION_ID,
            crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH,
        ] {
            assert!(
                !INTERNAL_ENV_VARS.contains(&carried),
                "{carried} is how `ah agent start` learns which supervisor to bind an endpoint \
                 for; scrubbing it would unbind every endpoint without failing anything else",
            );
        }

        // And the endpoint's own name **is** scrubbed, which the allowlist
        // cannot do for the arms that have no allowlist. Every non-Linux arm,
        // and every Linux arm that is not the local sandbox, hands the agent
        // this process's own environment — so without this an endpoint bound
        // for an enclosing launch reaches a nested one, where `ah agent issue`
        // prefers it and the endpoint refuses the confirmation for naming a
        // session it is not scoped to. That is a loud failure in a
        // configuration where the database route would have worked.
        assert!(
            INTERNAL_ENV_VARS.contains(&crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET),
            "an inherited endpoint is somebody else's capability and must not survive into a \
             launch that did not bind one of its own",
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn project_just_launcher_enters_nix_before_justfile_evaluation() {
        use std::os::unix::fs::PermissionsExt as _;

        let log_path = create_test_log("project-just-launcher-nix-reentry");
        let fixture = tempfile::TempDir::new().expect("create just launcher fixture");
        let fake_bin = fixture.path().join("bin");
        std::fs::create_dir(&fake_bin).expect("create fake binary directory");

        let write_executable = |name: &str, contents: &str| {
            let path = fake_bin.join(name);
            std::fs::write(&path, contents).expect("write fake executable");
            let mut permissions =
                std::fs::metadata(&path).expect("stat fake executable").permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions).expect("chmod fake executable");
            path
        };
        let fake_just = write_executable(
            "just",
            "#!/bin/sh\nprintf 'real-just' >> \"$AH_TEST_WRAPPER_LOG\"\nprintf ' <%s>' \"$@\" >> \"$AH_TEST_WRAPPER_LOG\"\nprintf '\\n' >> \"$AH_TEST_WRAPPER_LOG\"\n",
        );
        let fake_nix = write_executable(
            "nix",
            "#!/bin/sh\nprintf 'nix' >> \"$AH_TEST_WRAPPER_LOG\"\nprintf ' <%s>' \"$@\" >> \"$AH_TEST_WRAPPER_LOG\"\nprintf '\\n' >> \"$AH_TEST_WRAPPER_LOG\"\n",
        );

        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("canonicalize repository root");
        let launcher = repo_root.join("dev-bin/just");
        let launcher_dir = launcher.parent().expect("just launcher parent");
        let mut path_entries = vec![launcher_dir.to_path_buf(), fake_bin.clone()];
        path_entries.extend(std::env::split_paths(
            &std::env::var_os("PATH").expect("test PATH must be defined"),
        ));
        let path = std::env::join_paths(path_entries).expect("compose fixture PATH");

        let outside = std::process::Command::new(&launcher)
            .args(["verify", "--flag"])
            .current_dir(&repo_root)
            .env_clear()
            .env("PATH", &path)
            .env("HOME", fixture.path())
            .env("AH_TEST_WRAPPER_LOG", &log_path)
            .output()
            .expect("run just launcher outside Nix shell");
        assert!(
            outside.status.success(),
            "outside-shell launcher failed: status={:?}, stderr={}; log={}",
            outside.status,
            String::from_utf8_lossy(&outside.stderr),
            log_path.display()
        );

        let outside_log = std::fs::read_to_string(&log_path).expect("read reentry log");
        assert!(
            outside_log.starts_with("starting project-just-launcher-nix-reentry\nnix"),
            "the launcher must invoke Nix before the real Just binary: {outside_log:?}; log={}",
            log_path.display()
        );
        assert!(
            outside_log.contains(&format!(" <{}>", repo_root.display())),
            "Nix must enter the current worktree flake: {outside_log:?}; log={}",
            log_path.display()
        );
        assert!(
            outside_log.contains(&format!(" <{}> <verify> <--flag>", fake_just.display())),
            "Nix must receive the real Just binary and all arguments: {outside_log:?}; log={}",
            log_path.display()
        );

        std::fs::write(&log_path, "inside-shell\n").expect("reset wrapper regression log");
        let inside = std::process::Command::new(&launcher)
            .arg("verify")
            .current_dir(&repo_root)
            .env_clear()
            .env("PATH", &path)
            .env("HOME", fixture.path())
            .env("IN_NIX_SHELL", "impure")
            .env("AH_TEST_WRAPPER_LOG", &log_path)
            .output()
            .expect("run just launcher inside Nix shell");
        assert!(
            inside.status.success(),
            "inside-shell launcher failed: status={:?}, stderr={}; log={}",
            inside.status,
            String::from_utf8_lossy(&inside.stderr),
            log_path.display()
        );
        let inside_log = std::fs::read_to_string(&log_path).expect("read direct-launch log");
        assert_eq!(
            inside_log,
            "inside-shell\nreal-just <verify>\n",
            "an existing Nix shell must execute Just directly; fake nix={}; log={}",
            fake_nix.display(),
            log_path.display()
        );
    }

    #[test]
    fn prepared_capture_output_dir_is_materialized_for_sandbox_mounts() {
        let log_path = create_test_log("prepared-capture-output-dir-sandbox-mounts");
        let temp = tempfile::TempDir::new().expect("create capture output fixture");
        let out_dir = temp.path().join("nested/capture-output");
        let mut command = tokio::process::Command::new("llm-api-proxy");
        command
            .arg("raw-tls-mitm-launch")
            .arg("--out-dir")
            .arg(&out_dir)
            .arg("--")
            .arg("agent");

        let resolved = prepared_request_capture_output_dir(&command, true)
            .expect("resolve prepared request-capture output directory");
        std::fs::write(
            &log_path,
            format!(
                "command={:?}\nresolved={resolved:?}\nexists={}\n",
                command.as_std(),
                out_dir.is_dir()
            ),
        )
        .expect("write request-capture sandbox regression log");
        assert_eq!(resolved.as_deref(), Some(out_dir.as_path()));
        assert!(
            out_dir.is_dir(),
            "capture output directory must exist before sandbox construction; log={}",
            log_path.display()
        );
        assert_eq!(
            prepared_request_capture_output_dir(&command, false)
                .expect("disabled capture should not inspect wrapper arguments"),
            None
        );

        let missing = tokio::process::Command::new("llm-api-proxy");
        let error = prepared_request_capture_output_dir(&missing, true)
            .expect_err("wrapped capture without --out-dir must fail closed");
        assert!(
            error.to_string().contains("no non-empty --out-dir"),
            "unexpected invariant error: {error:#}; log={}",
            log_path.display()
        );
    }

    fn unexpected_exact_starting_point_query(
        id: &str,
    ) -> impl std::future::Future<Output = anyhow::Result<String>> {
        let id = id.to_string();
        async move { anyhow::bail!("unexpected exact starting-point query for {id}") }
    }

    async fn unexpected_mode_starting_point_query(
        mode: StartingPointImageSelectionMode,
    ) -> anyhow::Result<Option<String>> {
        anyhow::bail!("unexpected {mode:?} starting-point image query")
    }

    async fn vm_starting_point_image_exists(_image: String) -> anyhow::Result<bool> {
        Ok(true)
    }

    async fn vm_starting_point_image_missing(_image: String) -> anyhow::Result<bool> {
        Ok(false)
    }

    #[tokio::test]
    async fn remote_starting_point_lifecycle_log_uses_daemon_register_and_unsequenced_event() {
        let _log = create_test_log("remote-starting-point-lifecycle-log");
        let dir = tempfile::tempdir().expect("temp dir");
        let socket_path = dir.path().join("task-manager.sock");
        let mut listener = ah_ipc::IpcListener::bind(&socket_path).expect("bind IPC listener");

        let reader = tokio::spawn(async move {
            let mut stream = listener.accept().await.expect("accept lifecycle connection");
            let register = ah_core::task_manager_wire::TaskManagerMessage::read_from(&mut stream)
                .await
                .expect("read register frame");
            let event = ah_core::task_manager_wire::TaskManagerMessage::read_from(&mut stream)
                .await
                .expect("read event frame");
            (register, event)
        });

        emit_session_log_to_task_manager_socket(
            &socket_path,
            "session-123",
            "VM dirty starting-point materialization started".to_string(),
            Some(REMOTE_STARTING_POINT_TOOL_ID),
        )
        .await
        .expect("emit lifecycle log");

        let (register, event) = tokio::time::timeout(std::time::Duration::from_secs(3), reader)
            .await
            .expect("reader should finish")
            .expect("reader task should not panic");

        match register {
            ah_core::task_manager_wire::TaskManagerMessage::RegisterRunner(payload) => {
                assert_eq!(payload.session_id, b"session-123");
                assert_eq!(
                    payload.runner_protocol_version,
                    ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT
                );
                assert_eq!(payload.last_event_seq, 0);
            }
            other => panic!("expected RegisterRunner frame, got {other:?}"),
        }

        match event {
            ah_core::task_manager_wire::TaskManagerMessage::SessionEvent(
                ah_rest_api_contract::types::SessionEvent::Log(log),
            ) => {
                assert_eq!(
                    log.message.as_slice(),
                    b"VM dirty starting-point materialization started"
                );
                assert_eq!(
                    log.tool_execution_id.as_deref(),
                    Some(REMOTE_STARTING_POINT_TOOL_ID.as_bytes())
                );
            }
            other => panic!("expected unsequenced SessionEvent::Log frame, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn direct_acp_launcher_registers_a_dedicated_prompt_subscriber() {
        let log = create_test_log("direct-acp-prompt-subscriber-registration");
        let _failure_log = FailureLog(log.clone());
        let (mut client, mut server) = tokio::io::duplex(256);

        let writer = tokio::spawn(async move {
            write_prompt_subscriber_registration(&mut client, "acp-session-123").await
        });
        let registration = ah_core::task_manager_wire::TaskManagerMessage::read_from(&mut server)
            .await
            .expect("read prompt registration");
        writer.await.expect("writer task").expect("write registration");
        append_test_log(&log, &format!("registration={registration:?}"));

        assert_eq!(
            registration,
            ah_core::task_manager_wire::TaskManagerMessage::RegisterPromptSubscriber(
                b"acp-session-123".to_vec()
            )
        );
    }

    #[tokio::test]
    async fn direct_acp_launcher_keeps_prompt_subscriber_until_terminal_publication()
    -> anyhow::Result<()> {
        struct RevocationSignal(Option<tokio::sync::oneshot::Sender<()>>);

        impl Drop for RevocationSignal {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }

        let log = create_test_log("direct-acp-terminal-publication-before-prompt-revocation");
        let _failure_log = FailureLog(log.clone());
        let mut result_log = ResultFailureLog::new(log.clone());
        let (mut task_manager, mut launcher_reader) = tokio::io::duplex(256);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (revoked_tx, mut revoked_rx) = tokio::sync::oneshot::channel();
        let prompt_reader = tokio::spawn(async move {
            let _revocation_signal = RevocationSignal(Some(revoked_tx));
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        });
        started_rx.await.expect("prompt reader started");

        let mut shutdown = tokio::spawn(async move {
            revoke_prompt_subscriber_after_terminal_publication(&mut launcher_reader, prompt_reader)
                .await
        });
        tokio::task::yield_now().await;
        let retained_before_publication = !shutdown.is_finished()
            && matches!(
                revoked_rx.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            );
        append_test_log(
            &log,
            &format!("retained_before_publication={retained_before_publication}"),
        );
        assert!(
            retained_before_publication,
            "prompt subscriber was revoked before terminal publication; log={}",
            log.display()
        );

        ah_core::task_manager_wire::TaskManagerMessage::TerminalStatusPublished(0)
            .write_to(&mut task_manager)
            .await
            .expect("advertise terminal publication support");
        tokio::task::yield_now().await;
        assert!(
            !shutdown.is_finished()
                && matches!(
                    revoked_rx.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                ),
            "capability advertisement must not revoke the prompt subscriber"
        );
        ah_core::task_manager_wire::TaskManagerMessage::TerminalStatusPublished(1)
            .write_to(&mut task_manager)
            .await
            .expect("publish terminal status acknowledgement");
        let shutdown_result =
            tokio::time::timeout(std::time::Duration::from_secs(1), &mut shutdown)
                .await
                .expect("launcher shutdown should finish after publication")
                .expect("launcher shutdown task should not panic");
        tokio::time::timeout(std::time::Duration::from_secs(1), revoked_rx)
            .await
            .expect("prompt reader should be revoked")
            .expect("prompt revocation signal should be delivered");
        append_test_log(&log, &format!("shutdown_result={shutdown_result:?}"));
        if shutdown_result.is_ok() {
            result_log.complete();
        }
        shutdown_result
    }

    #[tokio::test]
    async fn direct_acp_launcher_accepts_legacy_task_manager_eof() -> anyhow::Result<()> {
        let log = create_test_log("direct-acp-legacy-terminal-publication-fallback");
        let _failure_log = FailureLog(log.clone());
        let mut result_log = ResultFailureLog::new(log.clone());
        let (task_manager, mut launcher_reader) = tokio::io::duplex(64);
        drop(task_manager);

        let result = await_terminal_status_publication(&mut launcher_reader).await;
        append_test_log(&log, &format!("legacy_eof_result={result:?}"));
        if result.is_ok() {
            result_log.complete();
        }
        result.map_err(anyhow::Error::from)
    }

    #[tokio::test]
    async fn direct_acp_launcher_rejects_eof_after_publication_capability() -> anyhow::Result<()> {
        let log = create_test_log("direct-acp-terminal-publication-missing-ack");
        let _failure_log = FailureLog(log.clone());
        let mut result_log = ResultFailureLog::new(log.clone());
        let (mut task_manager, mut launcher_reader) = tokio::io::duplex(64);
        ah_core::task_manager_wire::TaskManagerMessage::TerminalStatusPublished(0)
            .write_to(&mut task_manager)
            .await?;
        drop(task_manager);

        let error = await_terminal_status_publication(&mut launcher_reader)
            .await
            .expect_err("negotiated publication requires an acknowledgement");
        append_test_log(&log, &format!("missing_ack_error={error:?}"));
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
        result_log.complete();
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn direct_acp_launcher_bounds_terminal_publication_ack_wait() {
        let log = create_test_log("direct-acp-terminal-publication-ack-timeout");
        let _failure_log = FailureLog(log.clone());
        let (mut task_manager, mut launcher_reader) = tokio::io::duplex(64);
        ah_core::task_manager_wire::TaskManagerMessage::TerminalStatusPublished(0)
            .write_to(&mut task_manager)
            .await
            .expect("advertise terminal publication support");

        let waiter =
            tokio::spawn(
                async move { await_terminal_status_publication(&mut launcher_reader).await },
            );
        tokio::task::yield_now().await;
        tokio::time::advance(
            TERMINAL_STATUS_PUBLICATION_TIMEOUT + std::time::Duration::from_millis(1),
        )
        .await;
        let result = waiter.await.expect("publication waiter task");
        append_test_log(&log, &format!("timeout_result={result:?}"));

        assert_eq!(
            result
                .expect_err("missing terminal publication acknowledgement must time out")
                .kind(),
            std::io::ErrorKind::TimedOut
        );
        drop(task_manager);
    }

    #[tokio::test(start_paused = true)]
    async fn direct_acp_task_manager_write_is_bounded_when_peer_stalls() {
        let log = create_test_log("direct-acp-task-manager-write-timeout");
        let _failure_log = FailureLog(log.clone());
        let (mut writer, _non_reading_peer) = tokio::io::duplex(16);
        let message = ah_core::task_manager_wire::TaskManagerMessage::SendPrompt(vec![0; 1024]);
        let task =
            tokio::spawn(
                async move { write_task_manager_message_bounded(&mut writer, &message).await },
            );

        tokio::task::yield_now().await;
        tokio::time::advance(TASK_MANAGER_SOCKET_WRITE_TIMEOUT).await;
        let result = task.await.expect("bounded writer task");
        append_test_log(&log, &format!("result={result:?}"));

        assert_eq!(
            result.expect_err("stalled write must time out").kind(),
            std::io::ErrorKind::TimedOut
        );
    }

    #[tokio::test(start_paused = true)]
    async fn direct_acp_prompt_dispatch_is_bounded_when_agent_stalls() {
        let log = create_test_log("direct-acp-prompt-dispatch-timeout");
        let _failure_log = FailureLog(log.clone());
        let task = tokio::spawn(async {
            await_acp_prompt_dispatch(std::future::pending::<anyhow::Result<()>>()).await
        });

        tokio::task::yield_now().await;
        tokio::time::advance(ACP_PROMPT_DISPATCH_TIMEOUT).await;
        let result = task.await.expect("bounded ACP dispatch task");
        append_test_log(&log, &format!("result={result:?}"));

        assert!(
            result
                .expect_err("stalled ACP dispatch must time out")
                .to_string()
                .contains("ACP prompt dispatch timed out")
        );
    }

    /// A one-turn non-interactive launch does not advertise the reverse prompt
    /// channel; an **empty start** does.
    ///
    /// The original two rows are unchanged: a `--non-interactive` launch *with
    /// a prompt* is terminal after its turn and must not look like a live
    /// consumer, and an interactive launch advertises. The third row is M8's:
    /// `--non-interactive` with **no** prompt is a session whose only turns are
    /// follow-ups, so refusing it the channel would make
    /// `ah session prompt <id>` answer "no live prompt subscriber" for the one
    /// session shape that exists in order to be prompted.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    fn direct_noninteractive_acp_launcher_does_not_advertise_prompt_subscriber() {
        let log = create_test_log("direct-noninteractive-acp-no-prompt-subscriber");
        let _failure_log = FailureLog(log.clone());
        let noninteractive = direct_acp_structured_prompt_enabled(true, true);
        let interactive = direct_acp_structured_prompt_enabled(false, true);
        let empty_start = direct_acp_structured_prompt_enabled(true, false);
        append_test_log(
            &log,
            &format!(
                "noninteractive={noninteractive} interactive={interactive} \
                 empty_start={empty_start}"
            ),
        );

        assert!(!noninteractive);
        assert!(interactive);
        assert!(
            empty_start,
            "an empty start's only turns are follow-ups, so it must advertise the reverse \
             prompt channel"
        );
        // And an interactive launch with no prompt keeps advertising, so the
        // new clause widened the predicate rather than replacing a case.
        assert!(direct_acp_structured_prompt_enabled(false, false));
    }

    /// An empty start's role prompt is resolved for its **first follow-up**,
    /// and is stated on that turn only.
    ///
    /// The delivery an empty start actually gets. An empty start is an ACP
    /// launch, and the ACP bridge has no system-prompt flag of its own, so the
    /// role takes the specification's universal `assembly` route — and a
    /// session that has run no turn has no initial turn to prepend to, so the
    /// turn in question is the first `ah session prompt`.
    ///
    /// Four rows for the decision and two for the take-once rule, because
    /// mutating either in place killed nothing: no cell passes `--role` to the
    /// harness that drives follow-ups, and the cell that does drive `--role`
    /// end to end is a *prompted* launch on the agent's own channel.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    fn test_an_empty_starts_role_prompt_rides_its_first_follow_up_once() {
        let mut args = AgentStartArgs::default_for_vm_provisioning();
        args.role = Some("reviewer".to_string());
        args.prompt = None;
        // An ACP launch: the bridge carries no system prompt, so `assembly`.
        args.agent = AgentSoftware::Acp;
        let preamble = args
            .role_preamble_for_first_follow_up()
            .expect("the reviewer role resolves")
            .expect("an ACP empty start has nowhere else to put it");
        assert!(
            preamble.contains("Adversarial Code Reviewer"),
            "the reviewer role's own prompt: {}",
            &preamble[..preamble.len().min(120)]
        );

        // An agent whose CLI *can* carry a system prompt delivers at launch
        // instead, so there is nothing left for the follow-up.
        args.agent = AgentSoftware::Claude;
        assert!(
            args.role_preamble_for_first_follow_up().expect("resolves").is_none(),
            "a channel at launch means no preamble on the first turn"
        );

        // A prompted launch prepends to the prompt instead.
        args.agent = AgentSoftware::Acp;
        args.prompt = Some("work".to_string());
        assert!(args.role_preamble_for_first_follow_up().expect("resolves").is_none());

        // And no `--role` resolves to nothing, which keeps every existing
        // launch unchanged.
        args.prompt = None;
        args.role = None;
        assert!(args.role_preamble_for_first_follow_up().expect("resolves").is_none());

        // Once, not on every turn.
        let mut pending = Some("ROLE PROMPT".to_string());
        assert_eq!(
            AgentStartArgs::prepend_role_preamble(&mut pending, "the first thing I say"),
            "ROLE PROMPT\n\nthe first thing I say"
        );
        assert_eq!(pending, None, "taken, so the next turn is an ordinary turn");
        assert_eq!(
            AgentStartArgs::prepend_role_preamble(&mut pending, "the next thing"),
            "the next thing",
            "a role restated on every turn would be a different defect"
        );
    }

    /// Tests parse_bool handles yes/no, true/false, 1/0, y/n values.
    #[test]
    fn test_parse_bool() {
        assert!(parse_bool("true").unwrap());
        assert!(!parse_bool("false").unwrap());
        assert!(parse_bool("yes").unwrap());
        assert!(!parse_bool("no").unwrap());
        assert!(parse_bool("1").unwrap());
        assert!(!parse_bool("0").unwrap());
        assert!(parse_bool("y").unwrap());
        assert!(!parse_bool("n").unwrap());

        assert!(parse_bool("invalid").is_err());
    }

    #[test]
    fn monitoring_capabilities_json_documents_enabled_and_disabled_modes() {
        let enabled: serde_json::Value = serde_json::from_str(&monitoring_capabilities_json(true))
            .expect("enabled capabilities JSON");
        assert_eq!(enabled["enabled"], true);
        assert_eq!(enabled["llm_request_capture"], true);
        assert_eq!(enabled["event_fusion"], "full");

        let disabled: serde_json::Value =
            serde_json::from_str(&monitoring_capabilities_json(false))
                .expect("disabled capabilities JSON");
        assert_eq!(disabled["enabled"], false);
        assert_eq!(disabled["llm_request_capture"], false);
        assert_eq!(disabled["snapshot_indicators"], false);
        assert_eq!(disabled["event_fusion"], "session-files-only");
    }

    #[test]
    fn proxy_credential_info_extracts_codex_subscription_account() {
        let credentials = serde_json::json!({
            "auth_mode": "oauth_subscription",
            "chatgpt_account_id": "acct_123",
            "oauth": {
                "access_token": "codex-access-token"
            }
        });

        let (provider_kind, credential) = AgentStartArgs::proxy_credential_from_stored_credentials(
            AgentSoftware::Codex,
            &credentials,
        )
        .expect("codex credential should be extracted");

        assert_eq!(provider_kind, ProxyProviderKind::OpenAi);
        assert_eq!(credential.token, "codex-access-token");
        assert_eq!(credential.auth_mode, AgentAuthMode::OAuthSubscription);
        assert_eq!(credential.chatgpt_account_id.as_deref(), Some("acct_123"));

        let headers = AgentStartArgs::proxy_headers_for_credential("openai", &credential);
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer codex-access-token")
        );
        assert_eq!(
            headers.get("chatgpt-account-id").map(String::as_str),
            Some("acct_123")
        );

        let native_credentials = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "native-codex-access-token",
                "account_id": "acct_native"
            }
        });
        let (_provider_kind, native_credential) =
            AgentStartArgs::proxy_credential_from_stored_credentials(
                AgentSoftware::Codex,
                &native_credentials,
            )
            .expect("native codex chatgpt credential should be extracted");
        assert_eq!(native_credential.token, "native-codex-access-token");
        assert_eq!(
            native_credential.auth_mode,
            AgentAuthMode::OAuthSubscription
        );
        assert_eq!(
            native_credential.chatgpt_account_id.as_deref(),
            Some("acct_native")
        );
    }

    #[test]
    fn proxy_credential_info_extracts_claude_oauth_and_api_key_headers() {
        let oauth_credentials = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "sk-ant-oat01-test"
            }
        });
        let (oauth_provider, oauth) = AgentStartArgs::proxy_credential_from_stored_credentials(
            AgentSoftware::Claude,
            &oauth_credentials,
        )
        .expect("claude oauth credential should be extracted");
        assert_eq!(oauth_provider, ProxyProviderKind::Anthropic);
        assert_eq!(oauth.auth_mode, AgentAuthMode::OAuthSubscription);
        assert_eq!(
            AgentStartArgs::proxy_headers_for_credential("anthropic", &oauth)
                .get("authorization")
                .map(String::as_str),
            Some("Bearer sk-ant-oat01-test")
        );

        let api_key_credentials = serde_json::json!({
            "ANTHROPIC_API_KEY": "sk-ant-api03-test"
        });
        let (api_key_provider, api_key) = AgentStartArgs::proxy_credential_from_stored_credentials(
            AgentSoftware::Claude,
            &api_key_credentials,
        )
        .expect("claude api key should be extracted");
        assert_eq!(api_key_provider, ProxyProviderKind::Anthropic);
        assert_eq!(api_key.auth_mode, AgentAuthMode::ApiKey);
        assert_eq!(
            AgentStartArgs::proxy_headers_for_credential("anthropic", &api_key)
                .get("x-api-key")
                .map(String::as_str),
            Some("sk-ant-api03-test")
        );
    }

    #[test]
    fn proxy_credential_info_covers_open_source_agent_auth_schemes() {
        for (agent, credentials, expected_provider, expected_header) in [
            (
                AgentSoftware::Qwen,
                serde_json::json!({"security": {"auth": {"apiKey": "sk-qwen"}}}),
                ProxyProviderKind::OpenAi,
                ("authorization", "Bearer sk-qwen"),
            ),
            (
                AgentSoftware::Opencode,
                serde_json::json!({"openai": {"key": "sk-opencode"}}),
                ProxyProviderKind::OpenAi,
                ("authorization", "Bearer sk-opencode"),
            ),
            (
                AgentSoftware::Opencode,
                serde_json::json!({"anthropic": {"key": "sk-ant-opencode"}}),
                ProxyProviderKind::Anthropic,
                ("x-api-key", "sk-ant-opencode"),
            ),
            (
                AgentSoftware::Opencode,
                serde_json::json!({"google": {"key": "AIza-opencode"}}),
                ProxyProviderKind::Google,
                ("x-goog-api-key", "AIza-opencode"),
            ),
            (
                AgentSoftware::Goose,
                serde_json::json!({"OPENAI_API_KEY": "sk-goose"}),
                ProxyProviderKind::OpenAi,
                ("authorization", "Bearer sk-goose"),
            ),
            (
                AgentSoftware::Goose,
                serde_json::json!({
                    "GOOSE_PROVIDER": "anthropic",
                    "GOOSE_PROVIDER__API_KEY": "sk-ant-goose"
                }),
                ProxyProviderKind::Anthropic,
                ("x-api-key", "sk-ant-goose"),
            ),
            (
                AgentSoftware::Goose,
                serde_json::json!({
                    "GOOSE_PROVIDER": "gemini",
                    "GOOSE_PROVIDER__API_KEY": "AIza-goose"
                }),
                ProxyProviderKind::Google,
                ("x-goog-api-key", "AIza-goose"),
            ),
            (
                AgentSoftware::Gemini,
                serde_json::json!({"GEMINI_API_KEY": "AIza-gemini"}),
                ProxyProviderKind::Google,
                ("x-goog-api-key", "AIza-gemini"),
            ),
            (
                AgentSoftware::Grok,
                serde_json::json!({"XAI_API_KEY": "xai-grok-test-key"}),
                ProxyProviderKind::OpenAi,
                ("authorization", "Bearer xai-grok-test-key"),
            ),
            (
                AgentSoftware::Grok,
                serde_json::json!({"api_key": "xai-grok-oauth-token"}),
                ProxyProviderKind::OpenAi,
                ("authorization", "Bearer xai-grok-oauth-token"),
            ),
        ] {
            let (provider_kind, credential) =
                AgentStartArgs::proxy_credential_from_stored_credentials(agent, &credentials)
                    .expect("credential should be extracted");
            assert_eq!(provider_kind, expected_provider);
            let headers =
                AgentStartArgs::proxy_headers_for_credential(provider_kind.name(), &credential);
            assert_eq!(
                headers.get(expected_header.0).map(String::as_str),
                Some(expected_header.1),
                "unexpected proxy auth header for {agent:?}"
            );
        }
    }

    #[test]
    fn proxy_credential_info_extracts_grok_api_keys_and_oauth_bearers() {
        let _log = create_test_log("grok-proxy-credential-auth-modes");

        let cases = [
            (
                serde_json::json!({"GROK_CODE_XAI_API_KEY": "xai-legacy-env-key"}),
                AgentAuthMode::ApiKey,
                "xai-legacy-env-key",
            ),
            (
                serde_json::json!({
                    "https://auth.x.ai::client": {
                        "api_key": "xai-nested-api-key"
                    }
                }),
                AgentAuthMode::ApiKey,
                "xai-nested-api-key",
            ),
            (
                serde_json::json!({
                    "https://auth.x.ai::client": {
                        "key": "grok-oauth-bearer"
                    }
                }),
                AgentAuthMode::OAuthSubscription,
                "grok-oauth-bearer",
            ),
        ];

        for (credentials, expected_mode, expected_token) in cases {
            let (provider_kind, credential) =
                AgentStartArgs::proxy_credential_from_stored_credentials(
                    AgentSoftware::Grok,
                    &credentials,
                )
                .expect("Grok credential should be extracted");
            assert_eq!(provider_kind, ProxyProviderKind::OpenAi);
            assert_eq!(credential.auth_mode, expected_mode);
            assert_eq!(credential.token, expected_token);
        }
    }

    #[test]
    fn proxy_credential_info_preserves_closed_source_subscription_bearers() {
        let cursor_credentials = serde_json::json!({
            "cursorAuth/accessToken": "cursor-access-token",
            "cursorAuth/refreshToken": "cursor-refresh-token",
            "cursorAuth/apiKey": "cursor-metered-api-key"
        });
        let (cursor_provider, cursor_credential) =
            AgentStartArgs::proxy_credential_from_stored_credentials(
                AgentSoftware::CursorCli,
                &cursor_credentials,
            )
            .expect("cursor subscription bearer should be extracted");
        assert_eq!(cursor_provider, ProxyProviderKind::Cursor);
        assert_eq!(cursor_credential.auth_mode, AgentAuthMode::BearerToken);
        assert_eq!(cursor_credential.token, "cursor-access-token");
        assert_eq!(
            AgentStartArgs::proxy_headers_for_credential("cursor", &cursor_credential)
                .get("authorization")
                .map(String::as_str),
            Some("Bearer cursor-access-token")
        );

        let cursor_api_key = serde_json::json!({"apiKey": "cursor-api-key"});
        let (_, cursor_api_key_credential) =
            AgentStartArgs::proxy_credential_from_stored_credentials(
                AgentSoftware::CursorCli,
                &cursor_api_key,
            )
            .expect("cursor api key should be extracted");
        assert_eq!(cursor_api_key_credential.auth_mode, AgentAuthMode::ApiKey);

        let copilot_credentials = serde_json::json!({
            "last_logged_in_user": {
                "host": "https://github.com",
                "login": "octo"
            },
            "copilot_tokens": {
                "https://github.com:octo": "github-copilot-token"
            }
        });
        let (copilot_provider, copilot_credential) =
            AgentStartArgs::proxy_credential_from_stored_credentials(
                AgentSoftware::Copilot,
                &copilot_credentials,
            )
            .expect("copilot config token should be extracted");
        assert_eq!(copilot_provider, ProxyProviderKind::GitHub);
        assert_eq!(copilot_credential.auth_mode, AgentAuthMode::BearerToken);
        assert_eq!(
            AgentStartArgs::proxy_headers_for_credential("github", &copilot_credential)
                .get("authorization")
                .map(String::as_str),
            Some("Bearer github-copilot-token")
        );
    }

    #[test]
    fn gemini_code_assist_oauth_credentials_fail_closed_for_proxy_switching() {
        let oauth_credentials = serde_json::json!({
            "security": {
                "auth": {
                    "selectedType": "oauth-personal"
                }
            },
            "access_token": "google-code-assist-access-token",
            "refresh_token": "google-code-assist-refresh-token"
        });

        assert!(
            AgentStartArgs::proxy_credential_from_stored_credentials(
                AgentSoftware::Gemini,
                &oauth_credentials,
            )
            .is_none(),
            "Gemini OAuth/Code Assist credentials must not be treated as Gemini API keys until AH implements that protocol"
        );
    }

    #[test]
    fn proxy_alternate_compatibility_preserves_subscription_billing_mode() {
        assert!(AgentStartArgs::proxy_alternate_is_compatible(
            ProxyProviderKind::OpenAi,
            AgentAuthMode::OAuthSubscription,
            ProxyProviderKind::OpenAi,
            AgentAuthMode::OAuthSubscription,
        ));

        assert!(!AgentStartArgs::proxy_alternate_is_compatible(
            ProxyProviderKind::OpenAi,
            AgentAuthMode::OAuthSubscription,
            ProxyProviderKind::OpenAi,
            AgentAuthMode::ApiKey,
        ));

        assert!(!AgentStartArgs::proxy_alternate_is_compatible(
            ProxyProviderKind::Cursor,
            AgentAuthMode::BearerToken,
            ProxyProviderKind::Cursor,
            AgentAuthMode::ApiKey,
        ));

        assert!(!AgentStartArgs::proxy_alternate_is_compatible(
            ProxyProviderKind::Cursor,
            AgentAuthMode::BearerToken,
            ProxyProviderKind::Cursor,
            AgentAuthMode::OAuthSubscription,
        ));

        assert!(AgentStartArgs::proxy_alternate_is_compatible(
            ProxyProviderKind::GitHub,
            AgentAuthMode::BearerToken,
            ProxyProviderKind::GitHub,
            AgentAuthMode::BearerToken,
        ));

        assert!(!AgentStartArgs::proxy_alternate_is_compatible(
            ProxyProviderKind::OpenAi,
            AgentAuthMode::ApiKey,
            ProxyProviderKind::Anthropic,
            AgentAuthMode::ApiKey,
        ));
    }

    #[test]
    #[serial_test::serial(env)]
    fn agent_start_request_capture_wraps_only_when_explicitly_requested() {
        let _log = create_test_log("agent-start-explicit-request-capture");
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let _socket = EnvVarGuard::set("AH_NOTIFICATION_SOCKET", "/tmp/ah-monitoring.sock");
        let _capture = EnvVarGuard::set("AH_REQUEST_CAPTURE", "required");
        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--prompt",
            "say hi",
            "--non-interactive",
        ]);

        assert!(
            wrapper.args.request_capture_should_wrap_agent(AgentSoftware::Codex),
            "ah agent start should enable transparent request capture when the recorder explicitly requests it"
        );

        let disabled = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--prompt",
            "say hi",
            "--non-interactive",
            "--no-monitoring",
        ]);
        assert!(
            !disabled.args.request_capture_should_wrap_agent(AgentSoftware::Codex),
            "--no-monitoring should disable transparent request capture"
        );

        let _capture = EnvVarGuard::remove("AH_REQUEST_CAPTURE");
        let socket_only = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--prompt",
            "say hi",
            "--non-interactive",
        ]);
        assert!(
            !socket_only.args.request_capture_should_wrap_agent(AgentSoftware::Codex),
            "a notification socket alone is also used by config-override monitoring and must not imply transparent request capture"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn antigravity_custom_llm_api_enables_capture_without_global_env() {
        let _log = create_test_log("antigravity-custom-api-request-capture");
        let _capture = EnvVarGuard::remove("AH_REQUEST_CAPTURE");
        let _active = EnvVarGuard::remove("AH_REQUEST_CAPTURE_ACTIVE");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let antigravity = Wrapper::parse_from([
            "cmd",
            "--agent",
            "anti-gravity",
            "--llm-api",
            "http://127.0.0.1:18081/v1",
            "--prompt",
            "say hi",
            "--non-interactive",
        ]);
        assert_eq!(
            antigravity.args.custom_llm_api_capture_backend(AgentSoftware::AntiGravity),
            Some("http://127.0.0.1:18081/v1")
        );
        assert!(
            antigravity.args.request_capture_should_wrap_agent(AgentSoftware::AntiGravity),
            "AntiGravity has no native API endpoint override, so its custom backend must use transparent routing"
        );

        let codex = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--llm-api",
            "http://127.0.0.1:18081/v1",
            "--prompt",
            "say hi",
            "--non-interactive",
        ]);
        assert!(
            !codex.args.request_capture_should_wrap_agent(AgentSoftware::Codex),
            "agents with native custom endpoint support must retain the normal non-capture launch path"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn agent_start_request_capture_codex_home_avoids_temp_home() {
        let temp_home = tempfile::TempDir::new().expect("temp home");
        let _home = EnvVarGuard::set_path("HOME", temp_home.path());
        let _xdg_cache_home = EnvVarGuard::remove("XDG_CACHE_HOME");

        let codex_home = AgentStartArgs::request_capture_codex_home("session/with spaces")
            .expect("request-capture Codex home should be created");
        let temp_dir = std::env::temp_dir().canonicalize().unwrap_or_else(|_| std::env::temp_dir());
        let canonical = codex_home.canonicalize().expect("created Codex home should canonicalize");

        assert!(
            !canonical.starts_with(&temp_dir),
            "Codex 0.128 refuses helper setup when CODEX_HOME is under std::env::temp_dir(): {canonical:?}"
        );
        assert!(
            canonical.ends_with("session_with_spaces"),
            "session ids should be path-safe: {canonical:?}"
        );
    }

    #[test]
    fn agent_start_default_agent_is_parseable() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from(["cmd", "--prompt", "say hi", "--non-interactive"]);

        assert_eq!(wrapper.args.agent, AgentSoftware::Codex);
    }

    /// Verifies --acp-agent-cmd flag parses binary path and arguments.
    #[tokio::test]
    async fn parse_acp_agent_cmd_flag() {
        use super::super::account_resolution::ResolvedCredentials;

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            "/tmp/acp-agent --flag-a foo",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Acp,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await
            .expect("config builds");

        let launch = config.acp_stdio_command.expect("command parsed");
        assert_eq!(launch.binary, PathBuf::from("/tmp/acp-agent"));
        assert_eq!(launch.args, vec!["--flag-a", "foo"]);
    }

    /// Direct `ah grok --non-interactive` goes through `AgentStartArgs`, then
    /// `GrokAgent::prepare_launch()`, before transparent capture wraps the
    /// child command. Keep the memory-disabling flag on that direct path so
    /// Grok does not perform background memory work between title generation
    /// and the main inference request.
    #[tokio::test]
    async fn direct_grok_launcher_prepares_no_memory_headless_command() {
        use super::super::account_resolution::ResolvedCredentials;

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let home = tempfile::tempdir().expect("temp HOME");
        let work = tempfile::tempdir().expect("temp cwd");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", home.path());
        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "grok",
            "--home-isolation",
            "isolated",
            "--working-copy",
            "in-place",
            "--cwd",
            work.path().to_str().expect("utf-8 cwd"),
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Grok,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await
            .expect("direct grok config builds");

        let cmd = ah_agents::grok()
            .prepare_launch(config)
            .await
            .expect("direct grok launch prepares");
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        assert!(
            args.windows(2).any(|pair| pair == ["-p", "hello"]),
            "direct Grok launcher must pass the prompt in headless mode: {args:?}"
        );
        assert!(
            args.iter().any(|arg| arg == "--no-memory"),
            "direct Grok launcher must disable Grok memory before MITM wrapping: {args:?}"
        );
        assert!(
            args.iter().any(|arg| arg == "--no-subagents"),
            "direct Grok launcher should keep deterministic headless execution: {args:?}"
        );
    }

    /// Verifies host home-isolation preserves the real HOME and disables
    /// fallback credential copying.
    ///
    /// The fixture is fully controlled: `_AH_TEST_HOME` stands in for the OS
    /// passwd home that `ah_core::resolve_real_user_home()` would otherwise
    /// read, and `HOME` points at a *different* tempdir. Two reasons this is
    /// not `dirs::home_dir()`:
    ///
    ///   1. Correctness. Production deliberately resolves host-home launches
    ///      through `resolve_real_user_home()`, not `dirs::home_dir()`, so that
    ///      a wrapper which overrides `HOME` (an agent sandbox, CI, Claude
    ///      Code's own sandbox) cannot redirect the launch away from the real
    ///      user home the agent CLIs expect. Asserting against
    ///      `dirs::home_dir()` asserts the behaviour production rejects, and on
    ///      Windows `dirs::home_dir()` is a registry read that no env var can
    ///      move. The `assert_ne!` below keeps the fixture honest by proving
    ///      the resolver ignored the ambient `HOME`.
    ///   2. Safety. `dirs::home_dir()` is the developer's actual home. A
    ///      host-home launch writes there — that is the 2026-07-17 pollution
    ///      incident recorded on `build_agent_config`, where tests overwrote a
    ///      real `~/.codex/config.toml`. Tests must never name it.
    #[tokio::test]
    async fn home_isolation_host_uses_real_home_without_copying_credentials() {
        use super::super::account_resolution::ResolvedCredentials;

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let real_home = tempfile::tempdir().expect("temp real HOME");
        let sandbox_home = tempfile::tempdir().expect("temp sandbox HOME");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", real_home.path());
        let _sandbox_home = EnvVarGuard::set_path("HOME", sandbox_home.path());

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--home-isolation",
            "host",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await
            .expect("host-home config builds");

        assert_eq!(
            config.home_dir,
            real_home.path(),
            "host-home mode must launch against the real user home, not an \
             isolated per-agent home"
        );
        assert_ne!(
            config.home_dir,
            sandbox_home.path(),
            "host-home mode must resolve the real user home rather than the \
             ambient HOME a sandbox wrapper exported"
        );
        assert!(
            !config.copy_credentials,
            "host-home mode must not copy credentials into the real HOME"
        );
    }

    /// Verifies AH preserves native third-party agent model defaults unless the
    /// user explicitly provides `--model` or an agent-specific model flag.
    #[tokio::test]
    async fn agent_start_does_not_invent_default_models() {
        use super::super::account_resolution::ResolvedCredentials;

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        for (agent_arg, software) in [
            ("codex", AgentSoftware::Codex),
            ("claude", AgentSoftware::Claude),
            ("copilot", AgentSoftware::Copilot),
            ("gemini", AgentSoftware::Gemini),
        ] {
            let wrapper = Wrapper::parse_from([
                "cmd",
                "--agent",
                agent_arg,
                "--prompt",
                "hello",
                "--non-interactive",
            ]);

            let config = wrapper
                .args
                .build_agent_config(software, &ResolvedCredentials::EnvironmentFallback)
                .await
                .expect("config builds");

            assert!(
                config.model.is_none(),
                "AH must not synthesize a default model for {agent_arg}"
            );
        }
    }

    /// Verifies custom LLM API launches do not depend on ambient stored credentials.
    #[tokio::test]
    async fn custom_llm_api_uses_placeholder_credentials_without_copying() {
        use super::super::account_resolution::ResolvedCredentials;

        let _log = create_test_log("custom-llm-api-placeholder");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--llm-api",
            "http://127.0.0.1:52795/v1",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await
            .expect("config builds");

        assert_eq!(
            config.api_server.as_deref(),
            Some("http://127.0.0.1:52795/v1")
        );
        assert_eq!(
            config.api_key.as_deref(),
            Some(CUSTOM_LLM_API_PLACEHOLDER_KEY)
        );
        assert!(
            !config.copy_credentials,
            "custom LLM API launches should not copy ambient credentials"
        );
    }

    /// Verifies explicit stored accounts are copied for custom endpoints without
    /// exporting the hermetic placeholder API key.
    #[tokio::test]
    #[serial_test::serial(custom_llm_api_env)]
    async fn custom_llm_api_with_account_copies_credentials_without_placeholder() {
        use super::super::account_resolution::ResolvedCredentials;

        let _log = create_test_log("custom-llm-api-account");
        let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());

        let account =
            ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
        let stored_credentials = serde_json::json!({
            "OPENAI_API_KEY": "stored-account-secret"
        });
        ah_credentials::storage::write_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &account,
            &stored_credentials,
            None,
            None,
        )
        .await
        .expect("stored account credentials should be written");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--account",
            "work",
            "--llm-api",
            "http://127.0.0.1:52795/v1",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::Account(Box::new(account)),
            )
            .await
            .expect("config builds and stored credentials are copied");

        assert_eq!(
            config.api_server.as_deref(),
            Some("http://127.0.0.1:52795/v1")
        );
        assert_eq!(
            config.api_key.as_deref(),
            Some("stored-account-secret"),
            "stored-account launches must carry the selected API key, not a placeholder"
        );
        assert!(!config.api_key_is_placeholder);
        assert!(
            !config.copy_credentials,
            "stored account credentials are copied explicitly, not via ambient fallback"
        );

        let copied_credentials_path = config.home_dir.join(".codex").join("auth.json");
        let copied_credentials: serde_json::Value = serde_json::from_slice(
            &tokio::fs::read(&copied_credentials_path)
                .await
                .expect("copied Codex credentials should exist"),
        )
        .expect("copied credentials should be valid JSON");
        assert_eq!(copied_credentials, stored_credentials);
    }

    /// Verifies an implicit stored account with a corrupted key file does not
    /// abort launches that can fall back to environment credentials.
    #[tokio::test]
    #[serial_test::serial(custom_llm_api_env)]
    async fn implicit_stored_account_with_corrupt_key_falls_back_to_environment() {
        use super::super::account_resolution::ResolvedCredentials;

        let _log = create_test_log("implicit-corrupt-account-fallback");
        let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());

        let config = ah_credentials::CredentialsConfig::default();
        let account =
            ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.expect("registry should load");
        registry
            .add_account(account.clone())
            .await
            .expect("implicit account should be registered");
        registry.save().await.expect("registry should be saved");

        let credential_path = ah_credentials::storage::credential_file_path(
            &config,
            &account.name,
            &account.agent,
            account.encrypted,
        )
        .expect("credential path should resolve");
        tokio::fs::create_dir_all(credential_path.parent().unwrap())
            .await
            .expect("credential parent should be created");
        tokio::fs::write(&credential_path, b"{not valid json")
            .await
            .expect("corrupt credential should be written");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::Account(Box::new(account)),
            )
            .await
            .expect("implicit corrupt account should fall back to environment credentials");

        assert!(
            config.copy_credentials,
            "implicit corrupt stored accounts should use the normal environment fallback"
        );
        assert!(
            !config.home_dir.join(".codex/auth.json").exists(),
            "the corrupt registry credential must not be projected into the agent home"
        );
        assert!(
            !AgentStartArgs::agent_home_projection_marker_path(&config.home_dir).exists(),
            "environment fallback must not leave a stored-account projection marker"
        );
    }

    /// Verifies explicit `--account` remains strict when the selected key file
    /// is corrupted.
    #[tokio::test]
    #[serial_test::serial(custom_llm_api_env)]
    async fn explicit_stored_account_with_corrupt_key_still_errors() {
        use super::super::account_resolution::ResolvedCredentials;

        let _log = create_test_log("explicit-corrupt-account-error");
        let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());

        let config = ah_credentials::CredentialsConfig::default();
        let account =
            ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.expect("registry should load");
        registry
            .add_account(account.clone())
            .await
            .expect("explicit account should be registered");
        registry.save().await.expect("registry should be saved");

        let credential_path = ah_credentials::storage::credential_file_path(
            &config,
            &account.name,
            &account.agent,
            account.encrypted,
        )
        .expect("credential path should resolve");
        tokio::fs::create_dir_all(credential_path.parent().unwrap())
            .await
            .expect("credential parent should be created");
        tokio::fs::write(&credential_path, b"{not valid json")
            .await
            .expect("corrupt credential should be written");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--account",
            "work",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let error = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::Account(Box::new(account)),
            )
            .await
            .expect_err("explicit corrupt account should remain a hard error");

        let message = format!("{error:#}");
        assert!(
            message.contains("Failed to read credentials from registry"),
            "explicit account error should preserve registry context: {message}"
        );
        assert!(
            message.contains("JSON parsing error") || message.contains("File corruption detected"),
            "explicit account error should expose the corrupt credential cause: {message}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(grok_credentials_env)]
    async fn test_grok_managed_home_projection() {
        use super::super::account_resolution::ResolvedCredentials;

        let _log = create_test_log("grok-managed-home-projection");
        let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let host_home = tempfile::TempDir::new().expect("temp host HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
        let _grok_home = EnvVarGuard::remove("GROK_HOME");
        let _xai_key = EnvVarGuard::remove("XAI_API_KEY");
        let _legacy_xai_key = EnvVarGuard::remove("GROK_CODE_XAI_API_KEY");

        let account =
            ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Grok);
        let stored_credentials = serde_json::json!({
            "https://auth.x.ai::agent-harbor": {
                "key": "grok-oauth-stored-token",
                "auth_mode": "oidc",
                "refresh_token": "grok-oauth-refresh-token",
                "expires_at": "2099-01-01T00:00:00.000Z"
            }
        });
        ah_credentials::storage::write_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &account,
            &stored_credentials,
            None,
            None,
        )
        .await
        .expect("stored Grok account credentials should be written");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "grok",
            "--account",
            "work",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Grok,
                &ResolvedCredentials::Account(Box::new(account)),
            )
            .await
            .expect("config builds and stored Grok credentials are projected");

        let env_map: std::collections::HashMap<String, String> =
            config.env_vars.iter().cloned().collect();
        assert!(
            !env_map.contains_key("XAI_API_KEY"),
            "OAuth/session Grok credentials should project through auth.json, not API-key env"
        );

        let projected_path = config.home_dir.join(".grok/auth.json");
        let projected_credentials: serde_json::Value = serde_json::from_slice(
            &tokio::fs::read(&projected_path)
                .await
                .expect("projected Grok credentials should exist"),
        )
        .expect("projected Grok credentials should be valid JSON");
        assert_eq!(projected_credentials, stored_credentials);
        assert!(
            !config.home_dir.join(".credentials/grok.json").exists(),
            "Grok stored accounts must project to the native ~/.grok/auth.json path"
        );

        let marker_path = AgentStartArgs::agent_home_projection_marker_path(&config.home_dir);
        let marker: serde_json::Value = serde_json::from_slice(
            &tokio::fs::read(&marker_path).await.expect("projection marker should exist"),
        )
        .expect("projection marker should be valid JSON");
        assert_eq!(
            marker.get("credential_path").and_then(serde_json::Value::as_str),
            Some(".grok/auth.json")
        );
    }

    #[tokio::test]
    #[serial_test::serial(grok_credentials_env)]
    async fn test_grok_api_key_managed_home_sets_xai_env() {
        use super::super::account_resolution::ResolvedCredentials;

        let _log = create_test_log("grok-api-key-managed-home-env");
        let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let host_home = tempfile::TempDir::new().expect("temp host HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
        let _grok_home = EnvVarGuard::remove("GROK_HOME");
        let _xai_key = EnvVarGuard::remove("XAI_API_KEY");
        let _legacy_xai_key = EnvVarGuard::remove("GROK_CODE_XAI_API_KEY");

        let account = ah_credentials::Account::new(
            "api-key".to_string(),
            ah_credentials::AgentSoftware::Grok,
        );
        let stored_credentials = serde_json::json!({
            "api_key": "xai-stored-grok-key"
        });
        ah_credentials::storage::write_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &account,
            &stored_credentials,
            None,
            None,
        )
        .await
        .expect("stored Grok API-key account credentials should be written");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "grok",
            "--account",
            "api-key",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Grok,
                &ResolvedCredentials::Account(Box::new(account)),
            )
            .await
            .expect("config builds and stored Grok API key is projected");

        let env_map: std::collections::HashMap<String, String> =
            config.env_vars.iter().cloned().collect();
        assert_eq!(
            env_map.get("XAI_API_KEY").map(String::as_str),
            Some("xai-stored-grok-key")
        );

        let projected_path = config.home_dir.join(".grok/auth.json");
        let projected_credentials: serde_json::Value = serde_json::from_slice(
            &tokio::fs::read(&projected_path)
                .await
                .expect("projected Grok auth file should exist"),
        )
        .expect("projected Grok auth file should be valid JSON");
        assert_eq!(
            projected_credentials,
            serde_json::json!({}),
            "Grok API-key accounts launch via XAI_API_KEY; flat api_key auth.json is not native Grok syntax"
        );
    }

    /// Verifies remote VM/devcontainer launches serialize only scoped
    /// credential material for the selected agent.
    #[tokio::test]
    #[serial_test::serial(custom_llm_api_env)]
    async fn remote_credentials_for_config_uses_agent_home_file_and_allowlisted_env() {
        let _log = create_test_log("remote-credentials-scoped-payload");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
        let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");

        let home = tempfile::TempDir::new().expect("temp agent home should be created");
        let auth_path = home.path().join(".codex/auth.json");
        tokio::fs::create_dir_all(auth_path.parent().unwrap())
            .await
            .expect("codex auth parent should be created");
        tokio::fs::write(
            &auth_path,
            r#"{"auth_mode":"chatgpt","tokens":{"access_token":"secret-access-token"}}"#,
        )
        .await
        .expect("codex auth should be written");

        let config = AgentLaunchConfig::new(home.path())
            .api_key("sk-config-key")
            .env("UNRELATED_SECRET", "must-not-cross")
            .env("OPENAI_BASE_URL", "https://example.invalid/v1");

        let (files, env) =
            AgentStartArgs::remote_credentials_for_config(AgentSoftware::Codex, &config)
                .await
                .expect("remote credentials should build");

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, ".codex/auth.json");
        assert!(files[0].contents_utf8.contains("secret-access-token"));
        assert!(
            !format!("{:?}", files[0]).contains("secret-access-token"),
            "Debug output must redact credential contents"
        );

        assert!(
            env.iter()
                .any(|entry| entry.name == "OPENAI_API_KEY" && entry.value == "sk-config-key")
        );
        assert!(env.iter().any(|entry| {
            entry.name == "OPENAI_BASE_URL" && entry.value == "https://example.invalid/v1"
        }));
        assert!(
            env.iter().all(|entry| entry.name != "UNRELATED_SECRET"),
            "remote credential env must not include arbitrary launch env"
        );
        assert!(
            !format!("{:?}", env).contains("sk-config-key"),
            "Debug output must redact credential env values"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_skips_placeholder_codex_host_auth_file() {
        let _log = create_test_log("remote-credentials-placeholder-codex-auth");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let host_home = tempfile::TempDir::new().expect("temp host home should be created");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

        let host_auth = host_home.path().join(".codex/auth.json");
        tokio::fs::create_dir_all(host_auth.parent().unwrap())
            .await
            .expect("host Codex auth parent should be created");
        tokio::fs::write(
            &host_auth,
            r#"{"auth_mode":"api_key","OPENAI_API_KEY":"test-api-key"}"#,
        )
        .await
        .expect("placeholder host Codex auth should be written");

        let config = AgentLaunchConfig::new(agent_home.path())
            .copy_credentials(true)
            .interactive(false);
        let (files, env) =
            AgentStartArgs::remote_credentials_for_config(AgentSoftware::Codex, &config)
                .await
                .expect("remote credentials should build");

        assert!(
            files.is_empty(),
            "placeholder-only Codex auth.json must not be sent to a remote executor"
        );
        assert!(
            !AgentStartArgs::remote_credential_env_has_agent_auth(
                AgentSoftware::Codex,
                &config,
                &env,
            ),
            "test must prove the placeholder file is not masked by env auth"
        );
        let err = AgentStartArgs::ensure_remote_noninteractive_credentials(
            AgentSoftware::Codex,
            &config,
            &files,
            &env,
        )
        .expect_err("remote non-interactive Codex launch should fail before VM boot");
        assert!(
            err.to_string().contains("No usable scoped credentials"),
            "expected actionable preflight error, got {err:#}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_keeps_non_placeholder_codex_host_auth_file() {
        let _log = create_test_log("remote-credentials-real-codex-auth");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let host_home = tempfile::TempDir::new().expect("temp host home should be created");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

        let host_auth = host_home.path().join(".codex/auth.json");
        tokio::fs::create_dir_all(host_auth.parent().unwrap())
            .await
            .expect("host Codex auth parent should be created");
        tokio::fs::write(
            &host_auth,
            r#"{"auth_mode":"api_key","OPENAI_API_KEY":"sk-live-testable-remote-key"}"#,
        )
        .await
        .expect("host Codex auth should be written");

        let config = AgentLaunchConfig::new(agent_home.path())
            .copy_credentials(true)
            .interactive(false);
        let (files, env) =
            AgentStartArgs::remote_credentials_for_config(AgentSoftware::Codex, &config)
                .await
                .expect("remote credentials should build");

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, ".codex/auth.json");
        assert!(files[0].contents_utf8.contains("sk-live-testable-remote-key"));
        AgentStartArgs::ensure_remote_noninteractive_credentials(
            AgentSoftware::Codex,
            &config,
            &files,
            &env,
        )
        .expect("non-placeholder Codex auth file should satisfy remote preflight");
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_keeps_codex_oauth_when_api_key_placeholder() {
        let _log = create_test_log("remote-credentials-codex-placeholder-plus-oauth");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let host_home = tempfile::TempDir::new().expect("temp host home should be created");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

        let host_auth = host_home.path().join(".codex/auth.json");
        tokio::fs::create_dir_all(host_auth.parent().unwrap())
            .await
            .expect("host Codex auth parent should be created");
        tokio::fs::write(
            &host_auth,
            r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":"test-api-key","tokens":{"access_token":"oauth-access-token"}}"#,
        )
        .await
        .expect("host Codex OAuth auth should be written");

        let config = AgentLaunchConfig::new(agent_home.path())
            .copy_credentials(true)
            .interactive(false);
        let (files, env) =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Codex, &config)
                .await
                .expect("OAuth material should satisfy remote credential preflight");

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, ".codex/auth.json");
        assert!(files[0].contents_utf8.contains("oauth-access-token"));
        assert!(
            !AgentStartArgs::remote_credential_env_has_agent_auth(
                AgentSoftware::Codex,
                &config,
                &env,
            ),
            "test should prove the file, not env fallback, satisfies preflight"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_codex_rejects_a_host_only_api_key_file_path() {
        let log = create_test_log("remote-codex-host-api-key-file");
        let _failure_log = FailureLog(log.clone());
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let agent_home = tempfile::TempDir::new().expect("remote Codex home should be created");
        let host_key_dir = tempfile::TempDir::new().expect("host key directory should be created");
        let host_key_path = host_key_dir.path().join("openai.key");
        tokio::fs::write(&host_key_path, "sk-host-file-key")
            .await
            .expect("host API key file should be written");
        let config = AgentLaunchConfig::new(agent_home.path())
            .copy_credentials(false)
            .interactive(false)
            .env("OPENAI_API_KEY_FILE", host_key_path.to_string_lossy());

        let (files, env) =
            AgentStartArgs::remote_credentials_for_config(AgentSoftware::Codex, &config)
                .await
                .expect("remote credential collection should classify the host path");
        assert!(files.is_empty());
        assert!(
            env.iter().all(|entry| entry.name != "OPENAI_API_KEY_FILE"),
            "the host path must never be serialized into the guest environment: {env:?}"
        );
        let error = AgentStartArgs::ensure_remote_noninteractive_credentials(
            AgentSoftware::Codex,
            &config,
            &files,
            &env,
        )
        .expect_err("a host-only API key path cannot satisfy remote preflight");
        assert!(error.to_string().contains("No usable scoped credentials"));
        append_test_log(
            &log,
            "host OPENAI_API_KEY_FILE was suppressed and remote preflight failed closed",
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_drops_placeholder_env_when_file_is_usable() {
        let _log = create_test_log("remote-credentials-drop-placeholder-env-with-file");
        let _openai_key = EnvVarGuard::set("OPENAI_API_KEY", "test-api-key");
        let _codex_key = EnvVarGuard::set("CODEX_API_KEY", "test-api-key");
        let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let host_home = tempfile::TempDir::new().expect("temp host home should be created");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

        let host_auth = host_home.path().join(".codex/auth.json");
        tokio::fs::create_dir_all(host_auth.parent().unwrap())
            .await
            .expect("host Codex auth parent should be created");
        tokio::fs::write(
            &host_auth,
            r#"{"auth_mode":"chatgpt","tokens":{"access_token":"usable-oauth-token"}}"#,
        )
        .await
        .expect("host Codex OAuth auth should be written");

        let config = AgentLaunchConfig::new(agent_home.path())
            .copy_credentials(true)
            .interactive(false);
        let (files, env) =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Codex, &config)
                .await
                .expect("usable file credentials should satisfy preflight");

        assert_eq!(files.len(), 1);
        assert!(files[0].contents_utf8.contains("usable-oauth-token"));
        assert!(
            env.iter()
                .all(|entry| entry.name != "OPENAI_API_KEY" && entry.name != "CODEX_API_KEY"),
            "placeholder Codex env must not override copied auth files in the remote payload: {env:?}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_rejects_codex_placeholder_env_without_custom_api() {
        let _log = create_test_log("remote-credentials-codex-placeholder-env");
        let _openai_key = EnvVarGuard::set("OPENAI_API_KEY", "test-api-key");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

        let config = AgentLaunchConfig::new(agent_home.path())
            .copy_credentials(false)
            .interactive(false);
        let err =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Codex, &config)
                .await
                .expect_err(
                    "placeholder Codex env must not satisfy real-provider remote preflight",
                );

        assert!(
            err.to_string().contains("No usable scoped credentials"),
            "expected actionable preflight error, got {err:#}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_rejects_claude_placeholder_env() {
        let _log = create_test_log("remote-credentials-claude-placeholder-env");
        let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-api-key");
        let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

        let config = AgentLaunchConfig::new(agent_home.path())
            .copy_credentials(false)
            .interactive(false);
        let err =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Claude, &config)
                .await
                .expect_err("placeholder Claude env must not satisfy remote credential preflight");

        assert!(
            err.to_string().contains("No usable scoped credentials"),
            "expected actionable preflight error, got {err:#}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_rejects_gemini_placeholder_env() {
        let _log = create_test_log("remote-credentials-gemini-placeholder-env");
        let _gemini_key = EnvVarGuard::set("GEMINI_API_KEY", "ah-mock-api-key");
        let _google_key = EnvVarGuard::remove("GOOGLE_API_KEY");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

        let config = AgentLaunchConfig::new(agent_home.path())
            .copy_credentials(false)
            .interactive(false);
        let err =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Gemini, &config)
                .await
                .expect_err("placeholder Gemini env must not satisfy remote credential preflight");

        assert!(
            err.to_string().contains("No usable scoped credentials"),
            "expected actionable preflight error, got {err:#}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_allows_codex_placeholder_for_custom_api() {
        let _log = create_test_log("remote-credentials-codex-placeholder-custom-api");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

        let config = AgentLaunchConfig::new(agent_home.path())
            .api_server("http://127.0.0.1:52795/v1")
            .api_key(CUSTOM_LLM_API_PLACEHOLDER_KEY)
            .copy_credentials(false)
            .interactive(false);
        let (files, env) =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Codex, &config)
                .await
                .expect("custom LLM API placeholder should satisfy remote preflight");

        assert!(files.is_empty());
        assert!(env.iter().any(|entry| {
            entry.name == "OPENAI_API_KEY" && entry.value == CUSTOM_LLM_API_PLACEHOLDER_KEY
        }));
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_allows_qwen_custom_api_placeholder() {
        let _log = create_test_log("remote-credentials-qwen-placeholder-custom-api");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _qwen_key = EnvVarGuard::remove("QWEN_API_KEY");
        let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
        let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

        let config = AgentLaunchConfig::new(agent_home.path())
            .api_server("http://127.0.0.1:52795/v1")
            .api_key(CUSTOM_LLM_API_PLACEHOLDER_KEY)
            .copy_credentials(false)
            .interactive(false);
        let (files, env) =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Qwen, &config)
                .await
                .expect("custom LLM API placeholder should satisfy Qwen remote preflight");

        assert!(files.is_empty());
        assert!(env.iter().any(|entry| {
            entry.name == "OPENAI_API_KEY" && entry.value == CUSTOM_LLM_API_PLACEHOLDER_KEY
        }));
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_rejects_qwen_generic_placeholder_with_custom_api() {
        let _log = create_test_log("remote-credentials-qwen-generic-placeholder-custom-api");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _qwen_key = EnvVarGuard::remove("QWEN_API_KEY");
        let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
        let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");

        let config = AgentLaunchConfig::new(agent_home.path())
            .api_server("http://127.0.0.1:52795/v1")
            .api_key("test-api-key")
            .copy_credentials(false)
            .interactive(false);
        let err =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Qwen, &config)
                .await
                .expect_err(
                    "generic placeholder must not satisfy Qwen remote preflight with custom API",
                );

        assert!(
            err.to_string().contains("No usable scoped credentials"),
            "expected actionable preflight error, got {err:#}"
        );
    }

    async fn write_placeholder_codex_auth(home: &Path) -> PathBuf {
        let auth = home.join(".codex/auth.json");
        tokio::fs::create_dir_all(auth.parent().unwrap())
            .await
            .expect("host Codex auth parent should be created");
        tokio::fs::write(
            &auth,
            r#"{"auth_mode":"api_key","OPENAI_API_KEY":"test-api-key"}"#,
        )
        .await
        .expect("placeholder host Codex auth should be written");
        auth
    }

    async fn write_projected_claude_credentials(home: &Path, credentials: serde_json::Value) {
        let credential_path = home.join(".claude/.credentials.json");
        tokio::fs::create_dir_all(credential_path.parent().unwrap())
            .await
            .expect("Claude credential parent should be created");
        tokio::fs::write(credential_path, credentials.to_string())
            .await
            .expect("Claude credentials should be written");
    }

    async fn write_projected_claude_oauth(home: &Path, access_token: &str, expires_at: u64) {
        write_projected_claude_credentials(
            home,
            serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": access_token,
                    "refreshToken": "test-refresh-token",
                    "expiresAt": expires_at,
                    "scopes": ["user:inference"],
                    "subscriptionType": null
                }
            }),
        )
        .await;
    }

    async fn write_projected_claude_access_only(home: &Path, access_token: &str, expires_at: u64) {
        write_projected_claude_credentials(
            home,
            serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": access_token,
                    "expiresAt": expires_at
                }
            }),
        )
        .await;
    }

    async fn write_minimal_refreshable_claude_oauth(home: &Path, expires_at: Option<u64>) {
        let mut oauth = serde_json::json!({
            "accessToken": "minimal-access-token",
            "refreshToken": "minimal-refresh-token"
        });
        if let Some(expires_at) = expires_at {
            oauth["expiresAt"] = serde_json::json!(expires_at);
        }
        write_projected_claude_credentials(home, serde_json::json!({ "claudeAiOauth": oauth }))
            .await;
    }

    fn selected_projected_claude_config(home: &Path) -> AgentLaunchConfig {
        AgentLaunchConfig::new(home).copy_credentials(false).interactive(false).env(
            CLAUDE_PROJECTED_CREDENTIAL_PATH_ENV,
            home.join(".claude/.credentials.json").to_string_lossy(),
        )
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn managed_proxy_claude_key_suppresses_ambient_aliases_in_remote_payload() {
        let log = create_test_log("managed-proxy-claude-remote-credential-precedence");
        let _failure_log = FailureLog(log.clone());
        let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key");
        let _anthropic_auth = EnvVarGuard::set("ANTHROPIC_AUTH_TOKEN", "ambient-auth-token");
        let _claude_oauth = EnvVarGuard::set("CLAUDE_CODE_OAUTH_TOKEN", "ambient-setup-token");
        let _anthropic_file =
            EnvVarGuard::set("ANTHROPIC_API_KEY_FILE", "/host-only/anthropic-key");
        let fallback_home = tempfile::TempDir::new().expect("fallback home should be created");
        let selected_home = tempfile::TempDir::new().expect("selected home should be created");
        write_projected_claude_oauth(
            selected_home.path(),
            "selected-provider-token",
            4_102_444_800_000,
        )
        .await;

        let proxy_url = "http://managed-proxy.invalid";
        let session_key = "proxy-session-key";
        let cases = [
            (
                "managed proxy with environment fallback",
                AgentLaunchConfig::new(fallback_home.path())
                    .copy_credentials(false)
                    .interactive(false)
                    .api_server(proxy_url)
                    .api_key(session_key),
                0,
                Some(proxy_url),
            ),
            (
                "managed proxy with selected account",
                selected_projected_claude_config(selected_home.path())
                    .api_server(proxy_url)
                    .api_key(session_key),
                1,
                Some(proxy_url),
            ),
            (
                "direct configured API key",
                AgentLaunchConfig::new(fallback_home.path())
                    .copy_credentials(false)
                    .interactive(false)
                    .api_key(session_key),
                0,
                None,
            ),
        ];

        for (case, config, expected_file_count, expected_base_url) in cases {
            let (files, env) = AgentStartArgs::checked_remote_credentials_for_config(
                AgentSoftware::Claude,
                &config,
            )
            .await
            .expect("configured proxy credential should satisfy remote preflight");
            assert_eq!(files.len(), expected_file_count, "{case}");
            if case == "managed proxy with selected account" {
                assert!(files[0].contents_utf8.contains("selected-provider-token"));
            }

            let env_by_name: HashMap<&str, &str> =
                env.iter().map(|entry| (entry.name.as_str(), entry.value.as_str())).collect();
            let mut expected_env = HashMap::from([("ANTHROPIC_API_KEY", session_key)]);
            if let Some(base_url) = expected_base_url {
                expected_env.insert("ANTHROPIC_BASE_URL", base_url);
            }
            assert_eq!(
                env_by_name, expected_env,
                "{case}: a proxy-issued configured key must be the guest's only Claude credential"
            );
            assert!(env.iter().all(|entry| {
                entry.name == "ANTHROPIC_API_KEY"
                    || !ah_agents::llm_credentials::is_credential_alias(
                        AgentSoftware::Claude.cli_arg(),
                        &entry.name,
                    )
            }));
            append_test_log(
                &log,
                &format!("{case}: only proxy session credential emitted"),
            );
        }
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_claude_environment_fallback_preserves_transportable_aliases_exactly() {
        let log = create_test_log("remote-claude-environment-fallback-aliases");
        let _failure_log = FailureLog(log.clone());
        let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key");
        let _anthropic_auth = EnvVarGuard::set("ANTHROPIC_AUTH_TOKEN", "ambient-auth-token");
        let _claude_oauth = EnvVarGuard::set("CLAUDE_CODE_OAUTH_TOKEN", "ambient-setup-token");
        let _anthropic_file =
            EnvVarGuard::set("ANTHROPIC_API_KEY_FILE", "/host-only/anthropic-key");
        let home = tempfile::TempDir::new().expect("fallback home should be created");
        let config = AgentLaunchConfig::new(home.path())
            .copy_credentials(false)
            .interactive(false)
            .env("ANTHROPIC_AUTH_TOKEN", "stale-launch-auth-token")
            .env("ANTHROPIC_AUTH_TOKEN", "effective-launch-auth-token");

        let (files, env) =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Claude, &config)
                .await
                .expect("ambient Claude credentials should satisfy remote preflight");
        assert!(files.is_empty());
        let env_by_name: HashMap<&str, &str> =
            env.iter().map(|entry| (entry.name.as_str(), entry.value.as_str())).collect();
        assert_eq!(
            env_by_name,
            HashMap::from([
                ("ANTHROPIC_API_KEY", "ambient-api-key"),
                ("ANTHROPIC_AUTH_TOKEN", "effective-launch-auth-token"),
                ("CLAUDE_CODE_OAUTH_TOKEN", "ambient-setup-token"),
            ]),
            "environment fallback must preserve aliases and launch-local last-value-wins semantics"
        );
        assert!(
            !env_by_name.contains_key("ANTHROPIC_API_KEY_FILE"),
            "a host-only file path must not be presented as a guest credential path"
        );

        let placeholder_config = AgentLaunchConfig::new(home.path())
            .copy_credentials(false)
            .interactive(false)
            .api_server("http://custom-endpoint.invalid")
            .placeholder_api_key(CUSTOM_LLM_API_PLACEHOLDER_KEY);
        let (_, placeholder_env) = AgentStartArgs::checked_remote_credentials_for_config(
            AgentSoftware::Claude,
            &placeholder_config,
        )
        .await
        .expect("a startup placeholder must defer to transportable ambient credentials");
        let placeholder_env_by_name: HashMap<&str, &str> = placeholder_env
            .iter()
            .map(|entry| (entry.name.as_str(), entry.value.as_str()))
            .collect();
        assert_eq!(
            placeholder_env_by_name,
            HashMap::from([
                ("ANTHROPIC_API_KEY", "ambient-api-key"),
                ("ANTHROPIC_AUTH_TOKEN", "ambient-auth-token"),
                ("CLAUDE_CODE_OAUTH_TOKEN", "ambient-setup-token"),
                ("ANTHROPIC_BASE_URL", "http://custom-endpoint.invalid"),
            ]),
            "a placeholder must not occupy the primary alias before environment fallback runs"
        );

        {
            let _without_api_key = EnvVarGuard::remove("ANTHROPIC_API_KEY");
            let _without_auth_token = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
            let _without_setup_token = EnvVarGuard::remove("CLAUDE_CODE_OAUTH_TOKEN");
            let file_only = AgentLaunchConfig::new(home.path())
                .copy_credentials(false)
                .interactive(false)
                .env("ANTHROPIC_API_KEY_FILE", "/host-only/anthropic-key");
            let error = AgentStartArgs::checked_remote_credentials_for_config(
                AgentSoftware::Claude,
                &file_only,
            )
            .await
            .expect_err("a host-only Claude key-file path cannot authenticate the guest");
            assert!(error.to_string().contains("No usable scoped credentials"));
        }
        append_test_log(
            &log,
            "API key, auth token, and setup token preserved under their original aliases for inherit and placeholder launches",
        );
    }

    #[tokio::test]
    async fn configured_remote_copilot_identity_preserves_the_provider_credential_role() {
        let log = create_test_log("remote-copilot-independent-credential-roles");
        let _failure_log = FailureLog(log.clone());
        let home = tempfile::TempDir::new().expect("remote Copilot home should be created");
        let config = AgentLaunchConfig::new(home.path())
            .copy_credentials(false)
            .interactive(false)
            .api_key("configured-github-identity")
            .env("GH_TOKEN", "ambient-gh-token")
            .env("GITHUB_TOKEN", "ambient-github-token")
            .env("COPILOT_GITHUB_TOKEN", "ambient-copilot-github-token")
            .env("GITHUB_COPILOT_TOKEN", "ambient-legacy-copilot-token")
            .env("COPILOT_PROVIDER_API_KEY", "ambient-provider-key");

        let (files, env) =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Copilot, &config)
                .await
                .expect("configured Copilot identity should satisfy remote preflight");
        assert!(files.is_empty());
        let env_by_name: HashMap<&str, &str> =
            env.iter().map(|entry| (entry.name.as_str(), entry.value.as_str())).collect();
        assert_eq!(
            env_by_name,
            HashMap::from([
                ("GITHUB_TOKEN", "configured-github-identity"),
                ("COPILOT_PROVIDER_API_KEY", "ambient-provider-key"),
            ]),
            "configured identity aliases must be suppressed without suppressing Copilot's independent BYOK role"
        );
        append_test_log(
            &log,
            "configured GitHub identity suppressed only its own aliases and preserved BYOK",
        );
    }

    #[test]
    fn configured_remote_credentials_are_suppressed_by_role_for_every_supported_agent() {
        struct Case {
            agent: AgentSoftware,
            primary: &'static str,
            expected_ambient: &'static [&'static str],
        }

        let log = create_test_log("remote-configured-credential-role-boundaries");
        let _failure_log = FailureLog(log.clone());
        let home = tempfile::TempDir::new().expect("remote agent home should be created");
        let cases = [
            Case {
                agent: AgentSoftware::Claude,
                primary: "ANTHROPIC_API_KEY",
                expected_ambient: &["ANTHROPIC_BASE_URL"],
            },
            Case {
                agent: AgentSoftware::Codex,
                primary: "OPENAI_API_KEY",
                expected_ambient: &["OPENAI_BASE_URL", "OPENAI_API_BASE"],
            },
            Case {
                agent: AgentSoftware::Gemini,
                primary: "GEMINI_API_KEY",
                expected_ambient: &[],
            },
            Case {
                agent: AgentSoftware::Qwen,
                primary: "OPENAI_API_KEY",
                expected_ambient: &["QWEN_API_KEY", "OPENAI_BASE_URL", "OPENAI_API_BASE"],
            },
            Case {
                agent: AgentSoftware::Goose,
                primary: "OPENAI_API_KEY",
                expected_ambient: &[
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
            },
            Case {
                agent: AgentSoftware::Opencode,
                primary: "OPENAI_API_KEY",
                expected_ambient: &["GOOGLE_API_KEY", "GEMINI_API_KEY", "OPENAI_BASE_URL"],
            },
            Case {
                agent: AgentSoftware::Grok,
                primary: "XAI_API_KEY",
                expected_ambient: &[
                    "GROK_CLI_CHAT_PROXY_BASE_URL",
                    "GROK_API_BASE_URL",
                    "GROK_MODELS_BASE_URL",
                ],
            },
            Case {
                agent: AgentSoftware::Copilot,
                primary: "GITHUB_TOKEN",
                expected_ambient: &["COPILOT_PROVIDER_API_KEY"],
            },
            Case {
                agent: AgentSoftware::CursorCli,
                primary: "CURSOR_API_KEY",
                expected_ambient: &[],
            },
            Case {
                agent: AgentSoftware::Cursor,
                primary: "CURSOR_API_KEY",
                expected_ambient: &[],
            },
        ];

        for case in cases {
            let mut config = AgentLaunchConfig::new(home.path())
                .copy_credentials(false)
                .interactive(false)
                .api_key("configured-credential");
            for name in AgentStartArgs::credential_env_allowlist(case.agent) {
                config.env_vars.push(((*name).to_string(), format!("ambient-{name}")));
            }

            let env = AgentStartArgs::remote_credential_env_for_config(case.agent, &config);
            let env_by_name: HashMap<String, String> =
                env.into_iter().map(|entry| (entry.name, entry.value)).collect();
            let mut expected = HashMap::from([(
                case.primary.to_string(),
                "configured-credential".to_string(),
            )]);
            for name in case.expected_ambient {
                expected.insert((*name).to_string(), format!("ambient-{name}"));
            }
            assert_eq!(
                env_by_name,
                expected,
                "{} remote credentials crossed a central role boundary",
                case.agent.cli_arg()
            );
        }
        append_test_log(
            &log,
            "configured credentials suppressed only central same-role aliases for ten remote agent paths",
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn host_only_claude_key_file_does_not_bypass_selected_account_preflight() {
        let log = create_test_log("selected-claude-host-key-file-preflight");
        let _failure_log = FailureLog(log.clone());
        let _anthropic_key =
            EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
        let _anthropic_auth =
            EnvVarGuard::set("ANTHROPIC_AUTH_TOKEN", "ambient-auth-that-must-not-win");
        let _claude_oauth = EnvVarGuard::set(
            "CLAUDE_CODE_OAUTH_TOKEN",
            "ambient-setup-token-that-must-not-win",
        );
        let _anthropic_file = EnvVarGuard::remove("ANTHROPIC_API_KEY_FILE");
        let home = tempfile::TempDir::new().expect("selected Claude home should be created");
        write_projected_claude_oauth(home.path(), "stale-selected-token", 1_000_000_000_000).await;
        let config = selected_projected_claude_config(home.path()).env(
            "ANTHROPIC_API_KEY_FILE",
            "/host-only/selected-anthropic-key",
        );

        let ((files, env), next) = AgentStartArgs::prepare_remote_launch_with(
            AgentSoftware::Claude,
            &config,
            |path| async move {
                let refreshed = serde_json::json!({
                    "claudeAiOauth": {
                        "accessToken": "refreshed-selected-token",
                        "refreshToken": "refreshed-selected-refresh-token",
                        "expiresAt": 4_102_444_800_000_u64
                    }
                });
                tokio::fs::write(path, refreshed.to_string())
                    .await
                    .map_err(|error| error.to_string())?;
                Ok(true)
            },
            || async { Ok("starting-point") },
        )
        .await
        .expect("the selected account should refresh despite the unusable host key-file path");

        assert_eq!(next, "starting-point");
        assert_eq!(files.len(), 1);
        assert!(files[0].contents_utf8.contains("refreshed-selected-token"));
        assert!(!files[0].contents_utf8.contains("stale-selected-token"));
        assert!(env.iter().all(|entry| {
            !ah_agents::llm_credentials::is_credential_alias(
                AgentSoftware::Claude.cli_arg(),
                &entry.name,
            )
        }));
        append_test_log(
            &log,
            "host key-file path was rejected as remote auth; selected account refreshed and remained authoritative",
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn selected_claude_oauth_refresh_precedes_starting_point_and_updates_payload() {
        use std::sync::Mutex;

        let log = create_test_log("selected-claude-refresh-before-starting-point");
        let _failure_log = FailureLog(log.clone());
        let _anthropic_key =
            EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
        let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
        let home = tempfile::TempDir::new().expect("temp agent home should be created");
        write_projected_claude_oauth(home.path(), "stale-access-token", 1_000_000_000_000).await;
        let config = selected_projected_claude_config(home.path());
        let expected_path = home.path().join(".claude/.credentials.json");
        let events = Arc::new(Mutex::new(Vec::new()));
        let refresh_events = Arc::clone(&events);
        let next_events = Arc::clone(&events);
        let refresh_home = home.path().to_path_buf();

        let ((files, env), selected_starting_point) = AgentStartArgs::prepare_remote_launch_with(
            AgentSoftware::Claude,
            &config,
            move |path| async move {
                assert_eq!(
                    path, expected_path,
                    "refresh must target the projected credential"
                );
                refresh_events.lock().unwrap().push("refresh");
                write_projected_claude_oauth(
                    &refresh_home,
                    "fresh-access-token",
                    4_102_444_800_000,
                )
                .await;
                Ok(true)
            },
            move || async move {
                next_events.lock().unwrap().push("starting-point");
                Ok("selected-starting-point")
            },
        )
        .await
        .expect("remote launch preparation should succeed");

        assert_eq!(selected_starting_point, "selected-starting-point");
        assert_eq!(*events.lock().unwrap(), ["refresh", "starting-point"]);
        assert_eq!(
            files.len(),
            1,
            "the refreshed projected credential must be collected"
        );
        assert!(files[0].contents_utf8.contains("fresh-access-token"));
        assert!(
            !files[0].contents_utf8.contains("stale-access-token"),
            "credential payload must be re-read after refresh"
        );
        assert!(
            env.iter().all(|entry| {
                !ah_agents::llm_credentials::is_credential_alias(
                    AgentSoftware::Claude.cli_arg(),
                    &entry.name,
                )
            }),
            "the selected projected OAuth account must exclude ambient Claude auth: {env:?}"
        );
        append_test_log(&log, "refresh, payload re-read, starting-point");
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_claude_oauth_refresh_failure_is_redacted_and_blocks_starting_point() {
        use std::sync::Mutex;

        let log = create_test_log("remote-claude-refresh-failure");
        let _failure_log = FailureLog(log.clone());
        let _anthropic_key = EnvVarGuard::remove("ANTHROPIC_API_KEY");
        let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
        let home = tempfile::TempDir::new().expect("temp agent home should be created");
        write_projected_claude_oauth(home.path(), "stale-access-token", 1_000_000_000_000).await;
        let config = selected_projected_claude_config(home.path());
        let events = Arc::new(Mutex::new(Vec::new()));
        let refresh_events = Arc::clone(&events);
        let next_events = Arc::clone(&events);

        let error = AgentStartArgs::prepare_remote_launch_with(
            AgentSoftware::Claude,
            &config,
            move |_| async move {
                refresh_events.lock().unwrap().push("refresh");
                Err("provider body with stale-access-token at /private/credential/path".to_string())
            },
            move || async move {
                next_events.lock().unwrap().push("starting-point");
                Ok(())
            },
        )
        .await
        .expect_err("refresh failure must stop remote launch preparation");

        let message = format!("{error:#}");
        assert_eq!(message, CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
        assert!(!message.contains("stale-access-token"));
        assert!(!message.contains("/private/credential/path"));
        assert!(!message.contains("provider body"));
        assert_eq!(*events.lock().unwrap(), ["refresh"]);
        append_test_log(&log, "refresh failure redacted; starting-point blocked");
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn environment_fallback_claude_file_retains_ambient_auth_precedence() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let log = create_test_log("environment-fallback-claude-precedence");
        let _failure_log = FailureLog(log.clone());
        let _anthropic_key =
            EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-remain");
        let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
        let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let mut args = vm_orch_test_args("vm", "qemu", "linux");
        args.non_interactive = true;
        let config = args
            .build_agent_config(
                AgentSoftware::Claude,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await
            .expect("environment fallback config should build through production");
        assert!(config.copy_credentials);
        assert_eq!(
            AgentStartArgs::selected_projected_claude_credential_path(&config),
            None,
            "environment fallback must not carry the selected-account projection signal"
        );
        write_projected_claude_oauth(&config.home_dir, "stale-access-token", 1_000_000_000_000)
            .await;
        let calls = AtomicUsize::new(0);

        let ((files, env), next) = AgentStartArgs::prepare_remote_launch_with(
            AgentSoftware::Claude,
            &config,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(false) }
            },
            || async { Ok("starting-point") },
        )
        .await
        .expect("environment fallback should retain existing credential behavior");

        assert_eq!(next, "starting-point");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(files.len(), 1);
        assert!(env.iter().any(|entry| {
            entry.name == "ANTHROPIC_API_KEY" && entry.value == "ambient-api-key-that-must-remain"
        }));
        append_test_log(
            &log,
            "environment fallback did not trigger selected-account preflight",
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn selected_claude_projection_is_authoritative_over_ambient_auth() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let log = create_test_log("selected-claude-projection-precedence");
        let _failure_log = FailureLog(log.clone());
        let _anthropic_key =
            EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
        let _anthropic_auth = EnvVarGuard::set(
            "ANTHROPIC_AUTH_TOKEN",
            "ambient-auth-token-that-must-not-win",
        );
        let _claude_oauth = EnvVarGuard::set(
            "CLAUDE_CODE_OAUTH_TOKEN",
            "ambient-setup-token-that-must-not-win",
        );
        let _anthropic_file = EnvVarGuard::set(
            "ANTHROPIC_API_KEY_FILE",
            "/host-only/selected-account-conflict",
        );
        let home = tempfile::TempDir::new().expect("temp agent home should be created");
        let calls = AtomicUsize::new(0);

        write_projected_claude_credentials(
            home.path(),
            serde_json::json!({"api_key": "selected-account-api-key"}),
        )
        .await;
        let config = selected_projected_claude_config(home.path());
        let ((files, env), next) = AgentStartArgs::prepare_remote_launch_with(
            AgentSoftware::Claude,
            &config,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Err("OAuth refresh must not run for an API-key projection".to_string()) }
            },
            || async { Ok("starting-point") },
        )
        .await
        .expect("selected API-key projection should remain authoritative");

        assert_eq!(next, "starting-point");
        assert_eq!(files.len(), 1);
        assert!(files[0].contents_utf8.contains("selected-account-api-key"));
        assert!(env.iter().all(|entry| {
            !ah_agents::llm_credentials::is_credential_alias(
                AgentSoftware::Claude.cli_arg(),
                &entry.name,
            )
        }));

        // Credentials-Management.md, "Credential Precedence for Proxied Agent
        // Sessions": a resolved account is tier 1 and ambient exports are tier
        // 2. An invalid tier-1 payload must not silently fall through to tier 2.
        write_projected_claude_credentials(
            home.path(),
            serde_json::json!({"unsupported": "selected-account-secret"}),
        )
        .await;
        let next_phase_called = AtomicBool::new(false);
        let error = AgentStartArgs::prepare_remote_launch_with(
            AgentSoftware::Claude,
            &config,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(false) }
            },
            || {
                next_phase_called.store(true, Ordering::SeqCst);
                async { Ok(()) }
            },
        )
        .await
        .expect_err("unsupported selected projection must fail before provisioning");

        assert_eq!(error.to_string(), CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
        assert!(!format!("{error:#}").contains("selected-account-secret"));
        assert!(!next_phase_called.load(Ordering::SeqCst));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        append_test_log(
            &log,
            "selected API key excluded ambient auth; unsupported projection failed redacted",
        );
    }

    #[tokio::test]
    async fn managed_proxy_local_selected_claude_refreshes_before_provider_capture() {
        use std::sync::Mutex;

        let log = create_test_log("managed-proxy-local-selected-claude-refresh-order");
        let _failure_log = FailureLog(log.clone());
        let home = tempfile::TempDir::new().expect("temp agent home should be created");
        write_projected_claude_oauth(home.path(), "stale-local-proxy-token", 1_000_000_000_000)
            .await;
        // The managed proxy URL replaces the pending custom API, and this key
        // becomes the proxy session credential. Neither that provenance nor an
        // interactive agent can repair stale provider headers after capture.
        let config = selected_projected_claude_config(home.path())
            .interactive(true)
            .api_server("https://custom-api-that-managed-proxy-replaces.invalid")
            .api_key("proxy-session-key");
        let expected_path = home.path().join(".claude/.credentials.json");
        let events = Arc::new(Mutex::new(Vec::new()));
        let refresh_events = Arc::clone(&events);
        let capture_events = Arc::clone(&events);
        let refresh_home = home.path().to_path_buf();
        let capture_path = expected_path.clone();

        let captured_token = AgentStartArgs::prepare_proxy_session_for_launch_with(
            AgentSoftware::Claude,
            &config,
            move |path| async move {
                assert_eq!(path, expected_path);
                refresh_events.lock().unwrap().push("refresh");
                write_projected_claude_oauth(
                    &refresh_home,
                    "fresh-local-proxy-token",
                    4_102_444_800_000,
                )
                .await;
                Ok(true)
            },
            move || async move {
                capture_events.lock().unwrap().push("proxy-capture");
                let credentials: serde_json::Value = serde_json::from_slice(
                    &tokio::fs::read(capture_path)
                        .await
                        .context("refreshed projection should be re-readable")?,
                )
                .context("refreshed projection should remain valid JSON")?;
                AgentStartArgs::json_string_at(&credentials, &["claudeAiOauth", "accessToken"])
                    .context("captured projection should contain an access token")
            },
        )
        .await
        .expect("local managed-proxy capture should follow selected OAuth refresh");

        assert_eq!(captured_token, "fresh-local-proxy-token");
        assert_eq!(*events.lock().unwrap(), ["refresh", "proxy-capture"]);
        append_test_log(
            &log,
            "managed proxy refreshed before provider capture despite direct-launch bypass fields",
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn proxied_vm_selected_claude_refreshes_before_proxy_capture_and_starting_point() {
        use std::sync::Mutex;

        let log = create_test_log("proxied-vm-selected-claude-refresh-order");
        let _failure_log = FailureLog(log.clone());
        let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let credential_storage = ah_home.path().join("credentials");
        let _storage_override =
            EnvVarGuard::set_path(CREDENTIALS_STORAGE_OVERRIDE_ENV, &credential_storage);
        let _anthropic_key =
            EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
        let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");

        let account =
            ah_credentials::Account::new("proxy-refresh".to_string(), AgentSoftware::Claude);
        let credentials_config = ah_credentials::CredentialsConfig::default();
        let mut registry = ah_credentials::types::AccountRegistry::new();
        registry.add_account(account.clone());
        ah_credentials::storage::save_registry(&credentials_config, &registry)
            .await
            .expect("selected account registry should be written");
        let stale_credentials = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "stale-proxy-access-token",
                "refreshToken": "proxy-refresh-token",
                "expiresAt": 1_000_000_000_000_u64,
                "scopes": ["user:inference"]
            }
        });
        ah_credentials::storage::write_account_credentials(
            &credentials_config,
            &account,
            &stale_credentials,
            None,
            None,
        )
        .await
        .expect("selected account credentials should be written");

        // The tail of this test asserts on the VM starting-point failure, which
        // is only reachable through a runtime the legacy image resolver
        // supports. Hard-coding QEMU made the assertion unreachable on macOS
        // (see `legacy_starting_point_vm_orchestrator`).
        let Some((vm_orchestrator, vm_guest_os)) = legacy_starting_point_vm_orchestrator() else {
            ci_skip_tracker::skip_void!(
                "no VM runtime on this platform supports legacy image-backed \
                 starting points, so the post-proxy-capture starting-point \
                 lookup this test asserts on is unreachable here. Runs \
                 unskipped on Linux (QEMU) and macOS (Tart with a Linux guest)."
            );
        };
        let mut args = vm_orch_test_args("vm", vm_orchestrator, vm_guest_os);
        args.non_interactive = true;
        args.llm_api_proxy_url = Some("http://managed-proxy.invalid".to_string());
        args.llm_api_key = Some("proxy-session-key".to_string());
        let resolved = ResolvedCredentials::Account(Box::new(account));
        let config = args
            .build_agent_config(AgentSoftware::Claude, &resolved)
            .await
            .expect("production selected-account config should build");
        assert_eq!(config.api_key.as_deref(), Some("proxy-session-key"));
        let projected_path = AgentStartArgs::selected_projected_claude_credential_path(&config)
            .expect("production config must mark the selected Claude projection");

        let events = Arc::new(Mutex::new(Vec::new()));
        let refresh_events = Arc::clone(&events);
        let capture_events = Arc::clone(&events);
        let refresh_home = config.home_dir.clone();
        let capture_args = args.clone();
        let capture_resolved = resolved.clone();
        let claude = ah_agents::claude();
        let materials = AgentStartArgs::prepare_proxy_session_for_launch_with(
            AgentSoftware::Claude,
            &config,
            move |path| async move {
                assert_eq!(path, projected_path);
                refresh_events.lock().unwrap().push("refresh");
                write_projected_claude_oauth(
                    &refresh_home,
                    "fresh-proxy-access-token",
                    4_102_444_800_000,
                )
                .await;
                Ok(true)
            },
            move || async move {
                capture_events.lock().unwrap().push("proxy-capture");
                capture_args
                    .proxy_credential_materials(&claude, AgentSoftware::Claude, &capture_resolved)
                    .await
            },
        )
        .await
        .expect("managed proxy should capture refreshed selected credentials");

        assert_eq!(
            materials.credential_info.token, "fresh-proxy-access-token",
            "proxy provider material must be re-read after refresh"
        );
        assert_eq!(*events.lock().unwrap(), ["refresh", "proxy-capture"]);

        args.starting_point = Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new("missing-proxied-starting-point"),
        ));
        let proxy_config =
            config.api_server("http://managed-proxy.invalid").api_key("proxy-session-key");
        let error = args
            .run_in_vm(proxy_config, AgentSoftware::Claude, false, None)
            .await
            .expect_err("VM path should reach starting-point resolution after proxy capture");
        let rendered = format!("{error:#}");
        // What this test pins is the ORDER: `run_in_vm` must refresh the
        // selected account and capture proxy material BEFORE it touches
        // starting points, so the proxy never sees a stale token. The failure
        // it observes at the starting-point step is therefore the marker, and
        // *which* refusal that step emits is not a property of this test — it
        // is `supports_legacy_linux_vm_starting_points`, whose runtime scope
        // (QEMU on Linux, explicit Tart-Linux on macOS, nothing anywhere else)
        // is pinned by
        // `legacy_vm_starting_point_build_on_miss_is_scoped_to_linux_local_backends`.
        // Asserting the Linux-only spelling unconditionally made this test red
        // on every other host for a reason that had nothing to do with credential
        // ordering, so key the expectation off the same predicate the production
        // code branches on.
        if super::supports_legacy_linux_vm_starting_points(&args.vm_orchestrator, &args.vm_guest_os)
        {
            assert!(
                rendered.contains("missing-proxied-starting-point"),
                "expected the production VM starting-point lookup to fail on the requested \
                 id after proxy capture, got {rendered}"
            );
        } else {
            // Off the legacy image-backed runtimes the same step must refuse an
            // explicit `--starting-point` outright rather than silently ignoring
            // it and booting a default image — the fail-closed half of the same
            // contract. Assert the refusal names the requested mode AND points at
            // the supported runtimes, so a regression that degrades this into a
            // generic error (or a silent `Ok(None)`) still fails here.
            assert!(
                rendered.contains("does not support legacy image-backed starting points"),
                "off QEMU-on-Linux / Tart-Linux-on-macOS the VM starting-point step must \
                 refuse an explicit --starting-point, got {rendered}"
            );
            assert!(
                rendered.contains("REST task-launch path"),
                "the refusal must name the supported alternative, got {rendered}"
            );
        }
        events.lock().unwrap().push("starting-point");
        assert_eq!(
            *events.lock().unwrap(),
            ["refresh", "proxy-capture", "starting-point"]
        );
        append_test_log(
            &log,
            "selected OAuth refreshed, proxy captured fresh token, VM reached starting-point lookup",
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn proxied_vm_run_rejects_expired_access_only_claude_before_proxy_request() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let log = create_test_log("proxied-vm-expired-access-only-before-proxy");
        let _failure_log = FailureLog(log.clone());
        let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let credential_storage = ah_home.path().join("credentials");
        let _storage_override =
            EnvVarGuard::set_path(CREDENTIALS_STORAGE_OVERRIDE_ENV, &credential_storage);
        // run() prepends current_exe() to PATH before credential preflight.
        // Preserve the exact OsString so the test cannot leak that mutation.
        let _path = EnvVarGuard::preserve("PATH");

        let account =
            ah_credentials::Account::new("proxy-expired".to_string(), AgentSoftware::Claude);
        let credentials_config = ah_credentials::CredentialsConfig::default();
        let mut registry = ah_credentials::types::AccountRegistry::new();
        registry.add_account(account.clone());
        ah_credentials::storage::save_registry(&credentials_config, &registry)
            .await
            .expect("selected account registry should be written");
        ah_credentials::storage::write_account_credentials(
            &credentials_config,
            &account,
            &serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": "expired-access-only-token",
                    "expiresAt": 1_000_000_000_000_u64
                }
            }),
            None,
            None,
        )
        .await
        .expect("expired access-only account credentials should be written");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock prepare-session listener should bind");
        let proxy_url = format!(
            "http://{}",
            listener.local_addr().expect("mock listener address should resolve")
        );
        let request_count = Arc::new(AtomicUsize::new(0));
        let server_request_count = Arc::clone(&request_count);
        let server = tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            server_request_count.fetch_add(1, Ordering::SeqCst);
            let mut request = vec![0_u8; 16 * 1024];
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(2), stream.read(&mut request))
                    .await;
            let body = r#"{"session_id":"unexpected-proxy-session"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });

        let mut args = vm_orch_test_args("vm", "qemu", "linux");
        args.account = Some(account.name);
        args.non_interactive = true;
        args.llm_api_proxy_url = Some(proxy_url);
        args.llm_api_key = Some("proxy-session-key".to_string());
        args.starting_point = Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new("missing-proxied-starting-point"),
        ));

        let error = args
            .run()
            .await
            .expect_err("expired selected OAuth must stop the production proxied VM launch");
        server.abort();
        let _ = server.await;

        assert_eq!(error.to_string(), CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
        assert!(!format!("{error:#}").contains("expired-access-only-token"));
        assert!(!format!("{error:#}").contains("missing-proxied-starting-point"));
        assert_eq!(
            request_count.load(Ordering::SeqCst),
            0,
            "prepare-session must not be contacted before selected OAuth preflight succeeds"
        );
        append_test_log(
            &log,
            "run rejected selected expired access-only OAuth before proxy request or starting point",
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn selected_minimal_claude_oauth_skips_unnecessary_typed_refresh() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let log = create_test_log("selected-minimal-claude-skips-refresh");
        let _failure_log = FailureLog(log.clone());
        let _anthropic_key =
            EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
        let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
        let home = tempfile::TempDir::new().expect("temp agent home should be created");
        let calls = AtomicUsize::new(0);

        for expires_at in [Some(4_102_444_800_000), None] {
            write_minimal_refreshable_claude_oauth(home.path(), expires_at).await;
            let config = selected_projected_claude_config(home.path());
            let ((files, env), next) = AgentStartArgs::prepare_remote_launch_with(
                AgentSoftware::Claude,
                &config,
                |_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async { Err("typed refresh must not run".to_string()) }
                },
                || async { Ok("starting-point") },
            )
            .await
            .expect("minimal selected OAuth should remain usable without typed refresh");

            assert_eq!(next, "starting-point");
            assert_eq!(files.len(), 1);
            assert!(files[0].contents_utf8.contains("minimal-access-token"));
            assert!(env.iter().all(|entry| {
                !ah_agents::llm_credentials::is_credential_alias(
                    AgentSoftware::Claude.cli_arg(),
                    &entry.name,
                )
            }));
        }

        assert_eq!(calls.load(Ordering::SeqCst), 0);
        append_test_log(
            &log,
            "future and no-expiry minimal OAuth skipped typed refresh and ambient auth",
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn selected_claude_oauth_preserves_explicit_launch_auth_and_access_only_tokens() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let log = create_test_log("selected-claude-explicit-and-access-only");
        let _failure_log = FailureLog(log.clone());
        let _anthropic_key =
            EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
        let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
        let home = tempfile::TempDir::new().expect("temp agent home should be created");
        write_projected_claude_oauth(home.path(), "stale-access-token", 1_000_000_000_000).await;
        let calls = AtomicUsize::new(0);

        let interactive = selected_projected_claude_config(home.path()).interactive(true);
        AgentStartArgs::refresh_projected_claude_oauth_with(
            AgentSoftware::Claude,
            &interactive,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(false) }
            },
        )
        .await
        .expect("interactive launch should retain login-capable refresh bypass");

        let custom_api = selected_projected_claude_config(home.path())
            .api_server("https://llm.example.invalid")
            .api_key("custom-api-key");
        AgentStartArgs::refresh_projected_claude_oauth_with(
            AgentSoftware::Claude,
            &custom_api,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(false) }
            },
        )
        .await
        .expect("custom LLM launch should bypass provider OAuth refresh");

        let api_key = selected_projected_claude_config(home.path()).api_key("anthropic-api-key");
        AgentStartArgs::refresh_projected_claude_oauth_with(
            AgentSoftware::Claude,
            &api_key,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(false) }
            },
        )
        .await
        .expect("API-key launch should bypass OAuth refresh");

        let configured_placeholder_value =
            selected_projected_claude_config(home.path()).api_key(CUSTOM_LLM_API_PLACEHOLDER_KEY);
        assert!(!configured_placeholder_value.api_key_is_placeholder);
        AgentStartArgs::refresh_projected_claude_oauth_with(
            AgentSoftware::Claude,
            &configured_placeholder_value,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(false) }
            },
        )
        .await
        .expect("an explicitly configured key must retain its provenance-based refresh bypass");

        let auth_token = selected_projected_claude_config(home.path())
            .env("ANTHROPIC_AUTH_TOKEN", "explicit-auth-token");
        AgentStartArgs::refresh_projected_claude_oauth_with(
            AgentSoftware::Claude,
            &auth_token,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(false) }
            },
        )
        .await
        .expect("explicit launch auth token should bypass OAuth refresh");

        write_projected_claude_access_only(home.path(), "future-access-token", 4_102_444_800_000)
            .await;
        let access_only = selected_projected_claude_config(home.path());
        let ((files, env), access_only_next_phase) = AgentStartArgs::prepare_remote_launch_with(
            AgentSoftware::Claude,
            &access_only,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(false) }
            },
            || async { Ok("access-only-starting-point") },
        )
        .await
        .expect("future access-only OAuth should remain usable without refresh parsing");
        assert_eq!(access_only_next_phase, "access-only-starting-point");
        assert_eq!(files.len(), 1);
        assert!(
            env.iter().all(|entry| {
                !ah_agents::llm_credentials::is_credential_alias(
                    AgentSoftware::Claude.cli_arg(),
                    &entry.name,
                )
            }),
            "selected access-only OAuth must exclude ambient Claude auth: {env:?}"
        );

        let refresh_boundary_ms = u64::try_from(
            chrono::Utc::now()
                .timestamp()
                .saturating_add(ah_credentials::claude::CLAUDE_OAUTH_REFRESH_BUFFER_SECS),
        )
        .expect("current epoch should be positive")
        .saturating_mul(1_000);
        write_projected_claude_access_only(
            home.path(),
            "near-expiry-access-token",
            refresh_boundary_ms,
        )
        .await;
        let near_expiry_access_only = selected_projected_claude_config(home.path());
        let next_phase_called = AtomicBool::new(false);
        let error = AgentStartArgs::prepare_remote_launch_with(
            AgentSoftware::Claude,
            &near_expiry_access_only,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(false) }
            },
            || {
                next_phase_called.store(true, Ordering::SeqCst);
                async { Ok(()) }
            },
        )
        .await
        .expect_err("near-expiry selected OAuth without refresh token must fail preflight");
        assert_eq!(error.to_string(), CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
        assert!(!next_phase_called.load(Ordering::SeqCst));

        write_projected_claude_credentials(
            home.path(),
            serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": "malformed-expiry-access-token",
                    "refreshToken": "malformed-expiry-refresh-token",
                    "expiresAt": "not-a-timestamp"
                }
            }),
        )
        .await;
        let malformed_expiry = selected_projected_claude_config(home.path());
        let malformed_next_phase_called = AtomicBool::new(false);
        let error = AgentStartArgs::prepare_remote_launch_with(
            AgentSoftware::Claude,
            &malformed_expiry,
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(false) }
            },
            || {
                malformed_next_phase_called.store(true, Ordering::SeqCst);
                async { Ok(()) }
            },
        )
        .await
        .expect_err("a present but invalid selected OAuth expiry must fail preflight");
        let message = format!("{error:#}");
        assert_eq!(message, CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
        assert!(!message.contains("malformed-expiry-access-token"));
        assert!(!message.contains("not-a-timestamp"));
        assert!(!malformed_next_phase_called.load(Ordering::SeqCst));

        assert_eq!(calls.load(Ordering::SeqCst), 0);
        append_test_log(
            &log,
            "interactive and explicit auth preserved; future access-only OAuth excluded ambient auth; refresh-boundary and malformed-expiry OAuth failed closed",
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn vm_launch_rejects_expired_selected_claude_before_starting_point_resolution() {
        let log = create_test_log("vm-expired-selected-claude-before-starting-point");
        let _failure_log = FailureLog(log.clone());
        let _anthropic_key =
            EnvVarGuard::set("ANTHROPIC_API_KEY", "ambient-api-key-that-must-not-win");
        let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let workspace = tempfile::TempDir::new().expect("temp workspace should be created");
        write_projected_claude_access_only(
            agent_home.path(),
            "expired-access-token",
            1_000_000_000_000,
        )
        .await;

        let mut args = vm_orch_test_args("vm", "qemu", "linux");
        args.starting_point = Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new("missing-starting-point"),
        ));
        let config =
            selected_projected_claude_config(agent_home.path()).working_dir(workspace.path());

        let error = args
            .run_in_vm(config, AgentSoftware::Claude, false, None)
            .await
            .expect_err("VM launch must reject expired selected OAuth before provisioning");
        assert_eq!(error.to_string(), CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
        assert!(!format!("{error:#}").contains("missing-starting-point"));
        append_test_log(&log, "VM path blocked before starting-point resolution");
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn devcontainer_launch_rejects_expired_selected_claude_before_starting_point_resolution()
    {
        let log = create_test_log("devcontainer-expired-selected-claude-before-starting-point");
        let _failure_log = FailureLog(log.clone());
        let _anthropic_key = EnvVarGuard::remove("ANTHROPIC_API_KEY");
        let _anthropic_auth = EnvVarGuard::set(
            "ANTHROPIC_AUTH_TOKEN",
            "ambient-auth-token-that-must-not-win",
        );
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let workspace = tempfile::TempDir::new().expect("temp workspace should be created");
        write_projected_claude_access_only(
            agent_home.path(),
            "expired-access-token",
            1_000_000_000_000,
        )
        .await;

        let mut args = vm_orch_test_args("devcontainer", "devcontainer", "linux");
        args.starting_point = Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new("missing-starting-point"),
        ));
        let config =
            selected_projected_claude_config(agent_home.path()).working_dir(workspace.path());

        let error = args
            .run_in_devcontainer(config, AgentSoftware::Claude, false, None)
            .await
            .expect_err(
                "devcontainer launch must reject expired selected OAuth before provisioning",
            );
        assert_eq!(error.to_string(), CLAUDE_CREDENTIAL_PREFLIGHT_ERROR);
        assert!(!format!("{error:#}").contains("missing-starting-point"));
        append_test_log(
            &log,
            "devcontainer path blocked before starting-point resolution",
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn vm_launch_checks_credentials_before_starting_point_resolution() {
        let _log = create_test_log("vm-credential-preflight-before-starting-point");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let host_home = tempfile::TempDir::new().expect("temp host home should be created");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let workspace = tempfile::TempDir::new().expect("temp workspace should be created");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
        write_placeholder_codex_auth(host_home.path()).await;

        let mut args = vm_orch_test_args("vm", "qemu", "linux");
        args.starting_point = Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new("missing-starting-point"),
        ));
        let config = AgentLaunchConfig::new(agent_home.path())
            .working_dir(workspace.path())
            .copy_credentials(true)
            .interactive(false);

        let error = args.run_in_vm(config, AgentSoftware::Codex, false, None).await.expect_err(
            "remote VM launch must fail credential preflight before starting-point lookup",
        );
        let message = format!("{error:#}");
        assert!(
            message.contains("No usable scoped credentials"),
            "expected credential preflight error, got: {message}"
        );
        assert!(
            !message.contains("starting point"),
            "starting-point resolution should not run before credential preflight, got: {message}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn devcontainer_launch_checks_credentials_before_starting_point_resolution() {
        let _log = create_test_log("devcontainer-credential-preflight-before-starting-point");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let host_home = tempfile::TempDir::new().expect("temp host home should be created");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let workspace = tempfile::TempDir::new().expect("temp workspace should be created");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
        write_placeholder_codex_auth(host_home.path()).await;

        let mut args = vm_orch_test_args("devcontainer", "devcontainer", "linux");
        args.starting_point = Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new("missing-starting-point"),
        ));
        let config = AgentLaunchConfig::new(agent_home.path())
            .working_dir(workspace.path())
            .copy_credentials(true)
            .interactive(false);

        let error = args
            .run_in_devcontainer_via_unified_launcher(config, AgentSoftware::Codex, false, None)
            .await
            .expect_err(
                "remote devcontainer launch must fail credential preflight before starting-point lookup",
            );
        let message = format!("{error:#}");
        assert!(
            message.contains("No usable scoped credentials"),
            "expected credential preflight error, got: {message}"
        );
        assert!(
            !message.contains("starting point"),
            "starting-point resolution should not run before credential preflight, got: {message}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn vm_launch_rejects_claude_placeholder_before_starting_point_resolution() {
        let _log = create_test_log("vm-claude-placeholder-before-starting-point");
        let _anthropic_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "mock-key");
        let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let workspace = tempfile::TempDir::new().expect("temp workspace should be created");

        let mut args = vm_orch_test_args("vm", "qemu", "linux");
        args.starting_point = Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new("missing-starting-point"),
        ));
        let config = AgentLaunchConfig::new(agent_home.path())
            .working_dir(workspace.path())
            .copy_credentials(false)
            .interactive(false);

        let error = args.run_in_vm(config, AgentSoftware::Claude, false, None).await.expect_err(
            "remote VM launch must reject Claude placeholder env before starting-point lookup",
        );
        let message = format!("{error:#}");
        assert!(
            message.contains("No usable scoped credentials"),
            "expected credential preflight error, got: {message}"
        );
        assert!(
            !message.contains("starting point"),
            "starting-point resolution should not run before credential preflight, got: {message}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(grok_credentials_env)]
    async fn remote_grok_projects_auth_from_grok_home_without_forwarding_the_host_path() {
        let log = create_test_log("remote-grok-home-credential-projection");
        let _failure_log = FailureLog(log.clone());
        let _xai_key = EnvVarGuard::remove("XAI_API_KEY");
        let _legacy_xai_key = EnvVarGuard::remove("GROK_CODE_XAI_API_KEY");
        let _chat_proxy = EnvVarGuard::remove("GROK_CLI_CHAT_PROXY_BASE_URL");
        let _api_base = EnvVarGuard::remove("GROK_API_BASE_URL");
        let _models_base = EnvVarGuard::remove("GROK_MODELS_BASE_URL");
        let host_grok_home = tempfile::TempDir::new().expect("host Grok home should be created");
        let _grok_home = EnvVarGuard::set_path("GROK_HOME", host_grok_home.path());
        tokio::fs::write(
            host_grok_home.path().join("auth.json"),
            r#"{"api_key":"xai-projected-host-key"}"#,
        )
        .await
        .expect("host Grok auth should be written");
        let agent_home = tempfile::TempDir::new().expect("remote Grok home should be created");
        let config = AgentLaunchConfig::new(agent_home.path())
            .copy_credentials(true)
            .interactive(false);

        let (files, env) =
            AgentStartArgs::checked_remote_credentials_for_config(AgentSoftware::Grok, &config)
                .await
                .expect("projected Grok auth should satisfy remote preflight");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, ".grok/auth.json");
        assert!(files[0].contents_utf8.contains("xai-projected-host-key"));
        assert!(
            env.iter().all(|entry| entry.name != "GROK_HOME"),
            "the guest must use its projected native path, not the host GROK_HOME: {env:?}"
        );
        append_test_log(
            &log,
            "GROK_HOME auth.json projected to .grok/auth.json without forwarding the host path",
        );
    }

    #[tokio::test]
    #[serial_test::serial(grok_credentials_env)]
    async fn remote_credentials_for_config_allows_grok_legacy_api_key_env() {
        let _log = create_test_log("remote-credentials-grok-legacy-env");
        let _xai_key = EnvVarGuard::remove("XAI_API_KEY");
        let _grok_home = EnvVarGuard::remove("GROK_HOME");
        let _chat_proxy = EnvVarGuard::remove("GROK_CLI_CHAT_PROXY_BASE_URL");
        let _api_base = EnvVarGuard::remove("GROK_API_BASE_URL");
        let _models_base = EnvVarGuard::remove("GROK_MODELS_BASE_URL");
        let _legacy_xai_key = EnvVarGuard::set("GROK_CODE_XAI_API_KEY", "xai-legacy-remote-key");
        let home = tempfile::TempDir::new().expect("temp agent home should be created");
        let config = AgentLaunchConfig::new(home.path()).copy_credentials(false);

        let (files, env) =
            AgentStartArgs::remote_credentials_for_config(AgentSoftware::Grok, &config)
                .await
                .expect("remote Grok credentials should build");

        assert!(
            files.is_empty(),
            "test must prove env auth path without host credential-file fallback"
        );
        assert!(
            env.iter().all(|entry| entry.name != "XAI_API_KEY"),
            "legacy-env coverage should not be masked by primary XAI_API_KEY"
        );
        assert!(env.iter().any(|entry| {
            entry.name == "GROK_CODE_XAI_API_KEY" && entry.value == "xai-legacy-remote-key"
        }));
        AgentStartArgs::ensure_remote_noninteractive_credentials(
            AgentSoftware::Grok,
            &config,
            &files,
            &env,
        )
        .expect("legacy GROK_CODE_XAI_API_KEY should satisfy noninteractive remote auth gate");
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_falls_back_to_host_claude_credentials_when_copying() {
        let _log = create_test_log("remote-credentials-host-claude-fallback");
        let host_home = tempfile::TempDir::new().expect("temp host home should be created");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

        let host_credentials = host_home.path().join(".claude/.credentials.json");
        tokio::fs::create_dir_all(host_credentials.parent().unwrap())
            .await
            .expect("host credentials parent should be created");
        tokio::fs::write(
            &host_credentials,
            r#"{"claudeAiOauth":{"accessToken":"host-access","refreshToken":"host-refresh","expiresAt":4102444800000}}"#,
        )
        .await
        .expect("host Claude credentials should be written");

        let config = AgentLaunchConfig::new(agent_home.path()).copy_credentials(true);
        let (files, _env) =
            AgentStartArgs::remote_credentials_for_config(AgentSoftware::Claude, &config)
                .await
                .expect("remote credentials should build");

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, ".claude/.credentials.json");
        assert!(files[0].contents_utf8.contains("host-access"));

        let isolated = AgentLaunchConfig::new(agent_home.path()).copy_credentials(false);
        let (files, _env) =
            AgentStartArgs::remote_credentials_for_config(AgentSoftware::Claude, &isolated)
                .await
                .expect("remote credentials should build without host fallback");
        assert!(
            files.is_empty(),
            "copy_credentials(false) must not send host credentials to a remote executor"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_skips_expired_claude_oauth_without_refresh() {
        let _log = create_test_log("remote-credentials-expired-claude-oauth");
        let _anthropic_key = EnvVarGuard::remove("ANTHROPIC_API_KEY");
        let _anthropic_auth = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
        let host_home = tempfile::TempDir::new().expect("temp host home should be created");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

        let host_credentials = host_home.path().join(".claude/.credentials.json");
        tokio::fs::create_dir_all(host_credentials.parent().unwrap())
            .await
            .expect("host credentials parent should be created");
        tokio::fs::write(
            &host_credentials,
            r#"{"claudeAiOauth":{"accessToken":"expired-access","expiresAt":1000000000000}}"#,
        )
        .await
        .expect("expired host Claude credentials should be written");

        let config = AgentLaunchConfig::new(agent_home.path())
            .copy_credentials(true)
            .interactive(false);
        let (files, env) =
            AgentStartArgs::remote_credentials_for_config(AgentSoftware::Claude, &config)
                .await
                .expect("remote credentials should build");

        assert!(
            files.is_empty(),
            "expired OAuth credentials without a refresh token must not be sent to a remote executor"
        );
        let err = AgentStartArgs::ensure_remote_noninteractive_credentials(
            AgentSoftware::Claude,
            &config,
            &files,
            &env,
        )
        .expect_err("remote non-interactive Claude launch should fail before VM boot");
        assert!(
            err.to_string().contains("No usable scoped credentials"),
            "expected actionable preflight error, got {err:#}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn remote_credentials_for_config_keeps_refreshable_expired_claude_oauth() {
        let _log = create_test_log("remote-credentials-refreshable-claude-oauth");
        let host_home = tempfile::TempDir::new().expect("temp host home should be created");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());

        let host_credentials = host_home.path().join(".claude/.credentials.json");
        tokio::fs::create_dir_all(host_credentials.parent().unwrap())
            .await
            .expect("host credentials parent should be created");
        tokio::fs::write(
            &host_credentials,
            r#"{"claudeAiOauth":{"accessToken":"expired-access","refreshToken":"refreshable","expiresAt":1000000000000}}"#,
        )
        .await
        .expect("refreshable host Claude credentials should be written");

        let config = AgentLaunchConfig::new(agent_home.path())
            .copy_credentials(true)
            .interactive(false);
        let (files, env) =
            AgentStartArgs::remote_credentials_for_config(AgentSoftware::Claude, &config)
                .await
                .expect("remote credentials should build");

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative_path, ".claude/.credentials.json");
        assert!(files[0].contents_utf8.contains("refreshable"));
        AgentStartArgs::ensure_remote_noninteractive_credentials(
            AgentSoftware::Claude,
            &config,
            &files,
            &env,
        )
        .expect("refreshable OAuth credentials should satisfy remote preflight");
    }

    /// Verifies remote VM/devcontainer launches use the already-resolved
    /// agent-specific model from `AgentLaunchConfig` instead of the generic
    /// CLI flag, and normalize Codex model IDs the same way as local launches.
    #[tokio::test]
    async fn remote_model_for_config_uses_resolved_agent_model() {
        let _log = create_test_log("remote-model-resolved-agent-model");
        let home = tempfile::TempDir::new().expect("temp agent home should be created");
        let config = AgentLaunchConfig::new(home.path()).model("openai/gpt-5.2-codex/xhigh");

        let model = AgentStartArgs::remote_model_for_config(AgentSoftware::Codex, &config)
            .await
            .expect("remote model should resolve");

        assert_eq!(model.as_deref(), Some("gpt-5.2-codex"));
    }

    /// Verifies remote Codex launches inherit only the native top-level model
    /// setting when AH was not asked to choose a model, avoiding wholesale
    /// projection of host `config.toml` into the remote executor.
    #[tokio::test]
    #[serial_test::serial(custom_llm_api_env)]
    async fn remote_model_for_config_reads_codex_native_model_only() {
        let _log = create_test_log("remote-model-codex-native-config");
        let home = tempfile::TempDir::new().expect("temp agent home should be created");
        let _home = EnvVarGuard::set_path("HOME", home.path());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");

        let codex_config = home.path().join(".codex/config.toml");
        tokio::fs::create_dir_all(codex_config.parent().unwrap())
            .await
            .expect("codex config parent should be created");
        tokio::fs::write(
            &codex_config,
            r#"
model = "openai/gpt-5.2-codex/xhigh"

[projects."/host/private/source/path"]
trust_level = "trusted"
"#,
        )
        .await
        .expect("codex config should be written");

        let config = AgentLaunchConfig::new(home.path());
        let model = AgentStartArgs::remote_model_for_config(AgentSoftware::Codex, &config)
            .await
            .expect("remote model should resolve from native config");

        assert_eq!(model.as_deref(), Some("gpt-5.2-codex"));
    }

    /// Verifies VM/devcontainer launches with AH-managed HOME still inherit the
    /// caller's account-compatible Codex model without projecting host-specific
    /// project trust entries into the remote executor.
    #[tokio::test]
    #[serial_test::serial(custom_llm_api_env)]
    async fn remote_model_for_config_falls_back_to_host_codex_model_for_isolated_home() {
        let _log = create_test_log("remote-model-host-codex-fallback");
        let host_home = tempfile::TempDir::new().expect("temp host HOME should be created");
        let agent_home = tempfile::TempDir::new().expect("temp agent home should be created");
        let _home = EnvVarGuard::set_path("HOME", host_home.path());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");

        let codex_config = host_home.path().join(".codex/config.toml");
        tokio::fs::create_dir_all(codex_config.parent().unwrap())
            .await
            .expect("codex config parent should be created");
        tokio::fs::write(
            &codex_config,
            r#"
model = "gpt-5.5"

[projects."/host/private/source/path"]
trust_level = "trusted"
"#,
        )
        .await
        .expect("host Codex config should be written");

        let config = AgentLaunchConfig::new(agent_home.path());
        let model = AgentStartArgs::remote_model_for_config(AgentSoftware::Codex, &config)
            .await
            .expect("remote model should fall back to host Codex config");

        assert_eq!(model.as_deref(), Some("gpt-5.5"));
        assert!(
            !agent_home.path().join(".codex/config.toml").exists(),
            "remote model resolution must not copy the host Codex config"
        );
    }

    /// Verifies an agent-refreshed subscription credential in AH's persistent
    /// managed HOME is not overwritten by stale registry state on the next
    /// launch of the same stored account.
    #[tokio::test]
    #[serial_test::serial(custom_llm_api_env)]
    async fn stored_account_preserves_refreshed_agent_home_credentials() {
        use super::super::account_resolution::ResolvedCredentials;

        let _log = create_test_log("stored-account-preserves-agent-home-refresh");
        let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());

        let account =
            ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
        let stored_credentials = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "stale-access-token",
                "id_token": "stale-id-token",
                "refresh_token": "stale-refresh-token",
                "account_id": "acct-work"
            }
        });
        let refreshed_credentials = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "refreshed-access-token",
                "id_token": "refreshed-id-token",
                "refresh_token": "refreshed-refresh-token",
                "account_id": "acct-work"
            }
        });
        ah_credentials::storage::write_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &account,
            &stored_credentials,
            None,
            None,
        )
        .await
        .expect("stored account credentials should be written");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--account",
            "work",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let first_config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::Account(Box::new(account.clone())),
            )
            .await
            .expect("first config builds and stored credentials are projected");

        let projected_path = first_config.home_dir.join(".codex").join("auth.json");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        tokio::fs::write(
            &projected_path,
            serde_json::to_string_pretty(&refreshed_credentials).unwrap(),
        )
        .await
        .expect("agent refresh should update the managed home credential file");

        let second_config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::Account(Box::new(account.clone())),
            )
            .await
            .expect("second config preserves refreshed agent-home credentials");
        assert_eq!(second_config.home_dir, first_config.home_dir);

        let projected_credentials: serde_json::Value = serde_json::from_slice(
            &tokio::fs::read(&projected_path)
                .await
                .expect("projected Codex credentials should still exist"),
        )
        .expect("projected credentials should be valid JSON");
        assert_eq!(projected_credentials, refreshed_credentials);

        let registry_credentials = ah_credentials::storage::read_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &account,
            None,
        )
        .await
        .expect("refreshed credentials should be re-imported into the registry");
        assert_eq!(registry_credentials, refreshed_credentials);
    }

    /// Verifies startup can import a host-home credential refreshed outside AH
    /// even when file mtimes alone would make the registry copy look newer.
    #[tokio::test]
    #[serial_test::serial(custom_llm_api_env)]
    async fn stored_account_imports_fresher_host_credentials_on_startup() {
        use super::super::account_resolution::ResolvedCredentials;

        let _log = create_test_log("stored-account-imports-host-refresh");
        let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let host_home = tempfile::TempDir::new().expect("temp host HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");

        let account =
            ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
        let host_credentials = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "host-refreshed-access-token",
                "refresh_token": "host-refreshed-refresh-token",
                "account_id": "acct-work",
                "expires_at": 4_102_444_800_u64
            }
        });
        let host_auth_path = host_home.path().join(".codex/auth.json");
        tokio::fs::create_dir_all(host_auth_path.parent().unwrap())
            .await
            .expect("host Codex credential parent should be created");
        tokio::fs::write(
            &host_auth_path,
            serde_json::to_string_pretty(&host_credentials).unwrap(),
        )
        .await
        .expect("host Codex credentials should be written");

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let stale_registry_credentials = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "stale-registry-access-token",
                "refresh_token": "stale-registry-refresh-token",
                "account_id": "acct-work",
                "expires_at": 1_735_689_600_u64
            }
        });
        ah_credentials::storage::write_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &account,
            &stale_registry_credentials,
            None,
            None,
        )
        .await
        .expect("stale registry credentials should be written after host file");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--account",
            "work",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::Account(Box::new(account.clone())),
            )
            .await
            .expect("config builds and imports fresher host credentials");

        let projected_path = config.home_dir.join(".codex/auth.json");
        let projected_credentials: serde_json::Value = serde_json::from_slice(
            &tokio::fs::read(&projected_path)
                .await
                .expect("projected Codex credentials should exist"),
        )
        .expect("projected credentials should be valid JSON");
        assert_eq!(projected_credentials, host_credentials);

        let registry_credentials = ah_credentials::storage::read_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &account,
            None,
        )
        .await
        .expect("host credentials should be imported into the registry");
        assert_eq!(registry_credentials, host_credentials);
    }

    /// Verifies an unattributed host credential is not imported when it could
    /// belong to another active account for the same agent.
    #[tokio::test]
    #[serial_test::serial(custom_llm_api_env)]
    async fn stored_account_skips_ambiguous_host_credentials_with_multiple_accounts() {
        use super::super::account_resolution::ResolvedCredentials;

        let _log = create_test_log("stored-account-skips-ambiguous-host-refresh");
        let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let host_home = tempfile::TempDir::new().expect("temp host HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _test_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");

        let account =
            ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Codex);
        let other_account = ah_credentials::Account::new(
            "personal".to_string(),
            ah_credentials::AgentSoftware::Codex,
        );
        let registry =
            ah_credentials::AccountRegistry::new(ah_credentials::CredentialsConfig::default());
        registry.load().await.expect("registry should load");
        registry
            .add_account(account.clone())
            .await
            .expect("selected account should be registered");
        registry
            .add_account(other_account)
            .await
            .expect("second active account should be registered");
        registry.save().await.expect("registry should be saved");

        let selected_credentials = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "selected-access-token",
                "refresh_token": "selected-refresh-token",
                "expires_at": 1_735_689_600_u64
            }
        });
        ah_credentials::storage::write_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &account,
            &selected_credentials,
            None,
            None,
        )
        .await
        .expect("selected registry credentials should be written");

        let ambiguous_host_credentials = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "ambiguous-host-access-token",
                "refresh_token": "ambiguous-host-refresh-token",
                "expires_at": 4_102_444_800_u64
            }
        });
        let host_auth_path = host_home.path().join(".codex/auth.json");
        tokio::fs::create_dir_all(host_auth_path.parent().unwrap())
            .await
            .expect("host Codex credential parent should be created");
        tokio::fs::write(
            &host_auth_path,
            serde_json::to_string_pretty(&ambiguous_host_credentials).unwrap(),
        )
        .await
        .expect("ambiguous host credentials should be written");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--account",
            "work",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::Account(Box::new(account.clone())),
            )
            .await
            .expect("config builds without importing ambiguous host credentials");

        let projected_path = config.home_dir.join(".codex/auth.json");
        let projected_credentials: serde_json::Value = serde_json::from_slice(
            &tokio::fs::read(&projected_path)
                .await
                .expect("projected Codex credentials should exist"),
        )
        .expect("projected credentials should be valid JSON");
        assert_eq!(projected_credentials, selected_credentials);

        let registry_credentials = ah_credentials::storage::read_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &account,
            None,
        )
        .await
        .expect("selected registry credentials should remain unchanged");
        assert_eq!(registry_credentials, selected_credentials);
    }

    #[tokio::test]
    async fn prunes_redundant_native_session_artifacts_without_removing_credentials() {
        let _log = create_test_log("agent-home-session-artifact-prune");
        let home = tempfile::TempDir::new().expect("temp agent home should be created");

        let codex_auth = home.path().join(".codex/auth.json");
        let codex_config = home.path().join(".codex/config.toml");
        let codex_session = home.path().join(".codex/sessions/2026/05/22/session.rollout.jsonl");
        let codex_history = home.path().join(".codex/history.jsonl");
        tokio::fs::create_dir_all(codex_session.parent().unwrap())
            .await
            .expect("codex session parent should be created");
        tokio::fs::write(&codex_auth, "{}").await.expect("codex auth should be written");
        tokio::fs::write(&codex_config, "model = \"gpt-5\"\n")
            .await
            .expect("codex config should be written");
        tokio::fs::write(&codex_session, "{}\n")
            .await
            .expect("codex session should be written");
        tokio::fs::write(&codex_history, "prompt\n")
            .await
            .expect("codex history should be written");

        let report =
            AgentStartArgs::prune_agent_home_session_artifacts(AgentSoftware::Codex, home.path())
                .await;

        assert_eq!(report.failed_paths, 0);
        assert_eq!(report.removed_paths, 2);
        assert!(codex_auth.exists(), "credential file must be preserved");
        assert!(codex_config.exists(), "config file must be preserved");
        assert!(
            !home.path().join(".codex/sessions").exists(),
            "Codex native session tree should be pruned"
        );
        assert!(
            !codex_history.exists(),
            "Codex prompt history should be pruned"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn preserve_native_session_files_env_suppresses_cleanup_targeting() {
        let _log = create_test_log("agent-home-session-artifact-preserve-env");
        let ah_home = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", ah_home.path());
        let _preserve = EnvVarGuard::set(PRESERVE_NATIVE_SESSION_FILES_ENV, "1");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);
        let home_dir = ah_home.path().join("agents").join("codex");

        assert!(
            wrapper
                .args
                .agent_home_session_cleanup_target(AgentSoftware::Codex, &home_dir)
                .is_none(),
            "{PRESERVE_NATIVE_SESSION_FILES_ENV}=1 must leave native session files available for AHR agreement evidence"
        );
    }

    #[tokio::test]
    async fn prunes_multifile_opencode_session_artifacts_without_removing_auth() {
        let _log = create_test_log("opencode-session-artifact-prune");
        let home = tempfile::TempDir::new().expect("temp agent home should be created");

        let auth_path = home.path().join(".local/share/opencode/auth.json");
        let model_path = home.path().join(".local/state/opencode/model.json");
        let session_path =
            home.path().join(".local/share/opencode/storage/session/global/ses_test.json");
        let message_path =
            home.path().join(".local/share/opencode/storage/message/ses_test/msg_test.json");
        let part_path =
            home.path().join(".local/share/opencode/storage/part/msg_test/prt_test.json");
        let legacy_session_path = home.path().join(".local/share/opencode/sessions/ses_old.json");
        // Current opencode (1.2+) SQLite session store — a sibling file of the
        // sessions/ and storage/ dirs; must be pruned too.
        let db_path = home.path().join(".local/share/opencode/opencode.db");

        for path in [
            &auth_path,
            &model_path,
            &session_path,
            &message_path,
            &part_path,
            &legacy_session_path,
            &db_path,
        ] {
            tokio::fs::create_dir_all(path.parent().unwrap())
                .await
                .expect("opencode parent should be created");
            tokio::fs::write(path, "{}")
                .await
                .expect("opencode fixture file should be written");
        }

        let report = AgentStartArgs::prune_agent_home_session_artifacts(
            AgentSoftware::Opencode,
            home.path(),
        )
        .await;

        assert_eq!(report.failed_paths, 0);
        assert_eq!(report.removed_paths, 5);
        assert!(auth_path.exists(), "OpenCode auth must be preserved");
        assert!(
            model_path.exists(),
            "OpenCode selected model must be preserved"
        );
        assert!(
            !home.path().join(".local/share/opencode/storage/session").exists(),
            "OpenCode session metadata should be pruned"
        );
        assert!(
            !home.path().join(".local/share/opencode/storage/message").exists(),
            "OpenCode message metadata should be pruned"
        );
        assert!(
            !home.path().join(".local/share/opencode/storage/part").exists(),
            "OpenCode part content should be pruned"
        );
        assert!(
            !home.path().join(".local/share/opencode/sessions").exists(),
            "legacy OpenCode session files should be pruned"
        );
        assert!(
            !db_path.exists(),
            "OpenCode SQLite session store (opencode.db) should be pruned"
        );
    }

    #[tokio::test]
    async fn native_session_cleanup_does_not_follow_symlinked_ancestors() {
        let _log = create_test_log("agent-home-session-artifact-prune-symlink");
        let home = tempfile::TempDir::new().expect("temp agent home should be created");
        let outside = tempfile::TempDir::new().expect("outside temp dir should be created");
        let outside_session = outside.path().join("sessions/keep.jsonl");
        tokio::fs::create_dir_all(outside_session.parent().unwrap())
            .await
            .expect("outside session parent should be created");
        tokio::fs::write(&outside_session, "{}\n")
            .await
            .expect("outside session should be written");

        // Create the directory symlink in a cross-platform way. On
        // Windows this requires Developer Mode (or the SeCreateSymbolicLink
        // privilege); short-circuit the test if neither is available, so
        // the test still passes the symlink-resolution guarantee.
        let codex_link = home.path().join(".codex");
        let symlink_result = {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(outside.path(), &codex_link)
            }
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_dir(outside.path(), &codex_link)
            }
        };
        if let Err(err) = symlink_result {
            #[cfg(windows)]
            {
                use std::io::ErrorKind;
                // ERROR_PRIVILEGE_NOT_HELD = 1314.
                if err.kind() == ErrorKind::PermissionDenied || err.raw_os_error() == Some(1314) {
                    // Direct stderr write in a `#[test]` for a graceful skip
                    // notice — the test harness is not wired to structured
                    // tracing here.
                    #[allow(clippy::disallowed_methods)]
                    {
                        eprintln!(
                            "skipping: Windows symlink creation requires Developer Mode \
                             or SeCreateSymbolicLinkPrivilege (got {err:?})"
                        );
                    }
                    return;
                }
            }
            panic!("symlinked codex directory should be created: {err}");
        }

        let report =
            AgentStartArgs::prune_agent_home_session_artifacts(AgentSoftware::Codex, home.path())
                .await;

        assert_eq!(report.removed_paths, 0);
        assert_eq!(report.failed_paths, 2);
        assert!(
            outside_session.exists(),
            "cleanup must not follow symlinked ancestors outside the managed home"
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_credential_home)]
    async fn claude_stored_account_projects_credentials_for_dynamic_helper() {
        use super::super::account_resolution::ResolvedCredentials;

        let _log = create_test_log("claude-dynamic-helper-projection");
        let temp_dir = tempfile::TempDir::new().expect("temp AH_HOME should be created");
        let _ah_home = EnvVarGuard::set_path("AH_HOME", temp_dir.path());

        let account =
            ah_credentials::Account::new("work".to_string(), ah_credentials::AgentSoftware::Claude);
        let stored_credentials = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "sk-ant-oat01-stored",
                "refreshToken": "sk-ant-ort01-stored",
                "expiresAt": 4_102_444_800_000_u64,
                "scopes": ["user:inference"],
                "subscriptionType": "max"
            }
        });
        ah_credentials::storage::write_account_credentials(
            &ah_credentials::CredentialsConfig::default(),
            &account,
            &stored_credentials,
            None,
            None,
        )
        .await
        .expect("stored Claude account credentials should be written");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--account",
            "work",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Claude,
                &ResolvedCredentials::Account(Box::new(account)),
            )
            .await
            .expect("config builds and stored Claude credentials are copied");

        let env_map: std::collections::HashMap<String, String> =
            config.env_vars.iter().cloned().collect();
        let projected_path = env_map
            .get(CLAUDE_PROJECTED_CREDENTIAL_PATH_ENV)
            .map(PathBuf::from)
            .expect("stored Claude account should be projected for dynamic helper setup");
        assert_eq!(
            projected_path,
            config.home_dir.join(".claude/.credentials.json")
        );
        assert_eq!(
            AgentStartArgs::selected_projected_claude_credential_path(&config),
            Some(projected_path.clone()),
            "remote preflight must recognize the production selected-account signal"
        );
        let copied_credentials: serde_json::Value = serde_json::from_slice(
            &tokio::fs::read(&projected_path)
                .await
                .expect("copied Claude credentials should exist"),
        )
        .expect("copied credentials should be valid JSON");
        assert_eq!(copied_credentials, stored_credentials);
    }

    /// The validated stored API-key projection is a configured launch
    /// credential, while native OAuth (including mixed legacy files) is not.
    /// This component test complements the real recorded Codex HTTP test; the
    /// explicit-key cases test config precedence, not one-off admission.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_codex_stored_account_api_key_preserves_auth_mode_and_explicit_precedence() {
        let log = create_test_log("codex-stored-account-api-key-precedence");
        let _failure_log = FailureLog(log.clone());
        let host_home = tempfile::TempDir::new().unwrap();
        let _host_home = EnvVarGuard::set_path("_AH_TEST_HOME", host_home.path());
        let _credential_override = EnvVarGuard::remove(CREDENTIALS_STORAGE_OVERRIDE_ENV);
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let _openai_key = EnvVarGuard::set("OPENAI_API_KEY", "ambient-openai-canary");
        let _codex_key = EnvVarGuard::set("CODEX_API_KEY", "ambient-codex-canary");
        let _key_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        for (name, payload, expected_key) in [
            (
                "api-key",
                json!({"OPENAI_API_KEY": "stored-api-key-canary"}),
                Some("stored-api-key-canary"),
            ),
            (
                "native-api-key",
                json!({"auth_mode": "apikey", "OPENAI_API_KEY": "stored-api-key-canary", "tokens": null}),
                Some("stored-api-key-canary"),
            ),
            (
                "oauth",
                json!({"auth_mode": "chatgpt", "tokens": {"access_token": "oauth-canary", "id_token": "id-canary"}}),
                None,
            ),
            (
                "incomplete-oauth",
                json!({"auth_mode": "chatgpt", "OPENAI_API_KEY": "stored-api-key-canary"}),
                None,
            ),
            (
                "malformed-oauth",
                json!({"OPENAI_API_KEY": "stored-api-key-canary", "oauth": {"access_token": 7}}),
                None,
            ),
            (
                "malformed-tokens",
                json!({"OPENAI_API_KEY": "stored-api-key-canary", "tokens": "invalid"}),
                None,
            ),
            (
                "unknown-auth-mode",
                json!({"auth_mode": "future-auth-mode", "OPENAI_API_KEY": "stored-api-key-canary"}),
                None,
            ),
            (
                "mixed-oauth",
                json!({"auth_mode": "chatgpt", "OPENAI_API_KEY": "test-api-key", "tokens": {"access_token": "oauth-canary", "id_token": "id-canary"}}),
                None,
            ),
            // A bare top-level `access_token` sits outside the `oauth`/`tokens`
            // containers the shape guard inspects, so the guard admits it and
            // credential extraction still yields an OAuth subscription token.
            // The auth-mode filter is the only control that stops that token
            // from being promoted to API-key authority.
            (
                "top-level-oauth-token",
                json!({"access_token": "oauth-canary"}),
                None,
            ),
        ] {
            for custom_endpoint in [false, true] {
                let isolated = tempfile::TempDir::new().unwrap();
                let _ah_home = EnvVarGuard::set_path("AH_HOME", isolated.path());
                let mut args = Wrapper::parse_from([
                    "cmd",
                    "--agent",
                    "codex",
                    "--account",
                    name,
                    "--non-interactive",
                    "--cwd",
                    isolated.path().to_str().unwrap(),
                ])
                .args;
                if custom_endpoint {
                    args.llm_api = Some("http://127.0.0.1:52795/v1".into());
                }
                let storage = args.load_credentials_config().unwrap();
                let account = ah_credentials::Account::new(name.into(), AgentSoftware::Codex);
                let registry = ah_credentials::AccountRegistry::new(storage.clone());
                registry.add_account(account.clone()).await.unwrap();
                registry.save().await.unwrap();
                ah_credentials::storage::write_account_credentials(
                    &storage, &account, &payload, None, None,
                )
                .await
                .unwrap();
                let credentials = ResolvedCredentials::Account(Box::new(account));
                let config =
                    args.build_agent_config(AgentSoftware::Codex, &credentials).await.unwrap();
                assert!(
                    config.api_key.as_deref() == expected_key,
                    "stored auth mode lost; case={name} custom_endpoint={custom_endpoint}"
                );
                assert!(!config.api_key_is_placeholder);
                assert!(!config.copy_credentials);
                assert!(
                    config.model.is_none(),
                    "credential propagation must not choose a model"
                );
                let projected: serde_json::Value = serde_json::from_slice(
                    &std::fs::read(config.home_dir.join(".codex/auth.json")).unwrap(),
                )
                .unwrap();
                assert!(
                    projected == payload,
                    "native credential projection must remain intact"
                );

                // --llm-api-key is already deliberate configured authority at
                // this boundary; an account must not displace it. Proxy-issued
                // session keys use the same builder after account projection.
                args.llm_api_key = Some("explicit-configured-key-canary".into());
                let config =
                    args.build_agent_config(AgentSoftware::Codex, &credentials).await.unwrap();
                assert!(config.api_key.as_deref() == Some("explicit-configured-key-canary"));
                assert!(!config.api_key_is_placeholder);
                append_test_log(
                    &log,
                    &format!(
                        "case={name} custom_endpoint={custom_endpoint}: native projection/auth mode and explicit key precedence verified"
                    ),
                );
            }
        }
    }

    /// Verifies explicit API keys win over the custom-endpoint placeholder.
    #[tokio::test]
    async fn custom_llm_api_key_wins_over_placeholder_credentials() {
        use super::super::account_resolution::ResolvedCredentials;

        let _log = create_test_log("custom-llm-api-key");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--llm-api",
            "http://127.0.0.1:52795/v1",
            "--llm-api-key",
            "explicit-api-key",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper
            .args
            .build_agent_config(
                AgentSoftware::Codex,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await
            .expect("config builds");

        assert_eq!(config.api_key.as_deref(), Some("explicit-api-key"));
    }

    /// Verifies explicit accounts still opt in to stored credentials with custom endpoints.
    #[test]
    fn custom_llm_api_only_skips_implicit_stored_credentials() {
        let _log = create_test_log("custom-llm-api-skip-resolution");

        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let implicit = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--llm-api",
            "http://127.0.0.1:52795/v1",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);
        assert!(implicit.args.should_skip_stored_credentials_for_custom_llm_api());

        let explicit = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--account",
            "work",
            "--llm-api",
            "http://127.0.0.1:52795/v1",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);
        assert!(
            !explicit.args.should_skip_stored_credentials_for_custom_llm_api(),
            "explicit --account should still use stored credentials"
        );
    }

    /// Tests prepend_path_var deduplicates existing paths in LD_PRELOAD.
    #[test]
    fn prepend_path_var_dedupes() {
        let path = PathBuf::from("/tmp/libah_command_trace_shim.so");
        std::env::set_var(
            "LD_PRELOAD",
            "/tmp/other.so:/tmp/libah_command_trace_shim.so",
        );
        let merged = prepend_path_var("LD_PRELOAD", &path);
        assert_eq!(merged, "/tmp/other.so:/tmp/libah_command_trace_shim.so");
    }

    #[test]
    fn raw_connect_redirect_env_reinjects_preload_for_agent_exec() {
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join(if cfg!(target_os = "macos") {
            "libah_command_trace_shim.dylib"
        } else {
            "libah_command_trace_shim.so"
        });
        std::fs::write(&shim, b"shim").unwrap();

        let _redirects = EnvVarGuard::set(
            "AH_CMDTRACE_CONNECT_REDIRECTS",
            "93.184.216.34:443=127.0.0.1:5555",
        );
        let _skip_count = EnvVarGuard::set(RAW_CONNECT_HIDE_PRELOAD_SKIP_COUNT_ENV, "1");
        let _shim = EnvVarGuard::set_path(RAW_CONNECT_REDIRECT_SHIM_ENV, &shim);
        let _preload = EnvVarGuard::remove(native_preload_var());

        let config = propagate_raw_connect_redirect_env(AgentLaunchConfig::new(dir.path()));
        let env_map: std::collections::HashMap<String, String> =
            config.env_vars.iter().cloned().collect();

        assert_eq!(
            env_map.get("AH_CMDTRACE_CONNECT_REDIRECTS"),
            Some(&"93.184.216.34:443=127.0.0.1:5555".to_string())
        );
        // macOS scopes connect-redirect interposition to the immediate child to
        // avoid loading the Rust-built arm64 shim into arm64e system binaries
        // (see propagate_raw_connect_redirect_env). Linux/Windows keep
        // auto-propagation enabled so AHR can attribute syscalls in every
        // descendant.
        if cfg!(target_os = "macos") {
            assert_eq!(
                env_map.get("AH_CMDTRACE_DISABLE_AUTO_PROPAGATION"),
                Some(&"1".to_string())
            );
            assert_eq!(
                env_map.get("AH_CMDTRACE_HIDE_PRELOAD_ENV"),
                Some(&"1".to_string())
            );
            assert_eq!(
                env_map.get(RAW_CONNECT_HIDE_PRELOAD_SKIP_COUNT_ENV),
                Some(&"1".to_string())
            );
        } else {
            assert_eq!(env_map.get("AH_CMDTRACE_DISABLE_AUTO_PROPAGATION"), None);
            assert_eq!(env_map.get("AH_CMDTRACE_HIDE_PRELOAD_ENV"), None);
            assert_eq!(env_map.get(RAW_CONNECT_HIDE_PRELOAD_SKIP_COUNT_ENV), None);
        }
        assert_eq!(
            env_map.get(native_preload_var()),
            Some(&shim.to_string_lossy().into_owned())
        );
    }

    /// Verifies find_command_trace_shim prefers AH_CMDTRACE_SHIM_PATH override.
    #[test]
    fn find_shim_prefers_override() {
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("libah_command_trace_shim.so");
        std::fs::write(&shim, b"shim").unwrap();
        let prev = std::env::var("AH_CMDTRACE_SHIM_PATH").ok();
        std::env::set_var("AH_CMDTRACE_SHIM_PATH", shim.to_string_lossy().to_string());

        let found = super::find_command_trace_shim();
        assert_eq!(found.as_deref(), Some(shim.as_path()));

        if let Some(v) = prev {
            std::env::set_var("AH_CMDTRACE_SHIM_PATH", v);
        } else {
            std::env::remove_var("AH_CMDTRACE_SHIM_PATH");
        }
    }

    /// Tests MCP config path with tilde expands to home directory.
    #[tokio::test]
    async fn test_mcp_config_tilde_expansion() {
        use super::super::account_resolution::ResolvedCredentials;

        // Create a temporary MCP config file in home directory
        let home = dirs::home_dir().expect("Home directory should be available in tests");
        let test_file = home.join("test_mcp_config_tilde.json");

        let mcp_config = r#"{
  "mcpServers": {
    "test": {
      "type": "http",
      "url": "http://localhost:8080",
      "timeout": 30000
    }
  }
}"#;
        std::fs::write(&test_file, mcp_config).expect("Failed to write test config");

        // Manually construct AgentStartArgs with minimal fields
        let args = AgentStartArgs {
            agent: AgentSoftware::Claude,
            account: None,
            accounts_strategy: None,
            non_interactive: false,
            branch: None,
            executor: None,
            role: None,
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            strict_output_spec: false,
            llm_api: None,
            llm_api_key: None,
            llm_api_proxy_url: None,
            working_copy: WorkingCopyMode::Isolated,
            fs_snapshots: FsSnapshotsType::Auto,
            home_isolation: HomeIsolationMode::Isolated,
            cwd: None,
            collect_output_files: Vec::new(),
            acp_agent_cmd: None,
            from_snapshot: None,
            starting_point: None,
            sandbox: false,
            sandbox_type: "local".to_string(),
            allow_network: None,
            allow_containers: None,
            allow_vms: None,
            allow_kvm: None,
            seccomp: None,
            seccomp_debug: None,
            allow_web_search: false,
            model: None,
            codex_model: None,
            copilot_model: None,
            claude_model: None,
            gemini_model: None,
            grok_model: None,
            mount_rw: vec![],
            overlay: vec![],
            prompt: Some("test".to_string()),
            agent_flags: None,
            mcp_config: Some(PathBuf::from("~/test_mcp_config_tilde.json")),
            task_manager_socket: None,
            session_id: None,
            task_executor: TaskExecutorEngine::Native,
            auto_answer: None,
            nodejs_interpreter: "auto".to_string(),
            vm_orchestrator: "auto".to_string(),
            vm_guest_os: "auto".to_string(),
            vm_name: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            use_desktop_skill: false,
            with_extras: Vec::new(),
            without_extras: Vec::new(),
            role_with_extras: Vec::new(),
            role_without_extras: Vec::new(),
            ah_lib: ah_lib_loader::AhLib::default(),
            extra_mcp_servers: vec![],
            no_record: true,
            no_monitoring: false,
            no_viewer: false,
            allowed_sudo_commands: None,
            allow_dynamic_sudo: false,
            sudo_run_as: None,
            no_sudo_daemon: false,
            allow_dynamic_domains: false,
        };

        let result = args
            .build_agent_config(
                AgentSoftware::Claude,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await;

        // Clean up
        std::fs::remove_file(&test_file).ok();

        // Verify the config loaded successfully
        assert!(
            result.is_ok(),
            "Should successfully load config with tilde path: {:?}",
            result.err()
        );
        let config = result.unwrap();
        assert_eq!(
            config.mcp_servers.len(),
            1,
            "Should have loaded 1 MCP server"
        );
        assert_eq!(config.mcp_servers[0].name, "test");
    }

    /// Tests MCP config with absolute path loads servers correctly.
    #[tokio::test]
    async fn test_mcp_config_absolute_path() {
        use super::super::account_resolution::ResolvedCredentials;
        use std::io::Write;
        use tempfile::NamedTempFile;

        // Create a temporary MCP config file
        let mut temp_file = NamedTempFile::new().expect("Failed to create temp file");
        let mcp_config = r#"{
  "mcpServers": {
    "test": {
      "type": "stdio",
      "command": "node",
      "args": ["server.js"]
    }
  }
}"#;
        temp_file
            .write_all(mcp_config.as_bytes())
            .expect("Failed to write to temp file");
        temp_file.flush().expect("Failed to flush temp file");

        let config_path = temp_file.path().to_path_buf();

        // Manually construct AgentStartArgs with minimal fields
        let args = AgentStartArgs {
            agent: AgentSoftware::Claude,
            account: None,
            accounts_strategy: None,
            non_interactive: false,
            branch: None,
            executor: None,
            role: None,
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            strict_output_spec: false,
            llm_api: None,
            llm_api_key: None,
            llm_api_proxy_url: None,
            working_copy: WorkingCopyMode::Isolated,
            fs_snapshots: FsSnapshotsType::Auto,
            home_isolation: HomeIsolationMode::Isolated,
            cwd: None,
            collect_output_files: Vec::new(),
            acp_agent_cmd: None,
            from_snapshot: None,
            starting_point: None,
            sandbox: false,
            sandbox_type: "local".to_string(),
            allow_network: None,
            allow_containers: None,
            allow_vms: None,
            allow_kvm: None,
            seccomp: None,
            seccomp_debug: None,
            allow_web_search: false,
            model: None,
            codex_model: None,
            copilot_model: None,
            claude_model: None,
            gemini_model: None,
            grok_model: None,
            mount_rw: vec![],
            overlay: vec![],
            prompt: Some("test".to_string()),
            agent_flags: None,
            mcp_config: Some(config_path),
            task_manager_socket: None,
            session_id: None,
            task_executor: TaskExecutorEngine::Native,
            auto_answer: None,
            nodejs_interpreter: "auto".to_string(),
            vm_orchestrator: "auto".to_string(),
            vm_guest_os: "auto".to_string(),
            vm_name: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            use_desktop_skill: false,
            with_extras: Vec::new(),
            without_extras: Vec::new(),
            role_with_extras: Vec::new(),
            role_without_extras: Vec::new(),
            ah_lib: ah_lib_loader::AhLib::default(),
            extra_mcp_servers: vec![],
            no_record: true,
            no_monitoring: false,
            no_viewer: false,
            allowed_sudo_commands: None,
            allow_dynamic_sudo: false,
            sudo_run_as: None,
            no_sudo_daemon: false,
            allow_dynamic_domains: false,
        };

        let result = args
            .build_agent_config(
                AgentSoftware::Claude,
                &ResolvedCredentials::EnvironmentFallback,
            )
            .await;

        // Verify the config loaded successfully
        assert!(
            result.is_ok(),
            "Should successfully load config with absolute path: {:?}",
            result.err()
        );
        let config = result.unwrap();
        assert_eq!(
            config.mcp_servers.len(),
            1,
            "Should have loaded 1 MCP server"
        );
        assert_eq!(config.mcp_servers[0].name, "test");
        assert_eq!(config.mcp_servers[0].command, Some("node".to_string()));
    }

    /// RawAcpMessage events are intentionally NOT re-classified into Status events by
    /// `task_event_to_session_event`. The ACP bridge emits authoritative Status events
    /// via prompt response matching and translation. Re-parsing raw JSON here with
    /// recursive scanning could find false `stopReason` values in content blocks.
    #[test]
    fn raw_acp_message_is_not_re_classified_as_status() {
        // end_turn stop reason — previously mapped to Paused, now returns None.
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": {
                        "stopReason": "end_turn"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };
        assert!(
            task_event_to_session_event("sess-1", &event).is_none(),
            "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
        );

        // cancelled stop reason — previously mapped to Cancelled, now returns None.
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "result": {
                    "stopReason": "cancelled"
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };
        assert!(
            task_event_to_session_event("sess-1", &event).is_none(),
            "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
        );

        // session_complete update — previously mapped to Paused, now returns None.
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sess-1",
                    "update": {
                        "sessionUpdate": "session_complete"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };
        assert!(
            task_event_to_session_event("sess-1", &event).is_none(),
            "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
        );

        // Prompt answer without stop reason — previously mapped to Paused, now returns None.
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-1",
                "result": {
                    "content": [
                        {
                            "type": "text",
                            "text": "All set. I completed the requested change."
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };
        assert!(
            task_event_to_session_event("sess-1", &event).is_none(),
            "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
        );
    }

    /// The deprecated `raw_acp_terminal_session_status` classification function still works
    /// correctly in isolation — these tests verify the helper for reference.
    #[test]
    fn raw_acp_terminal_session_status_helper_still_classifies_correctly() {
        // end_turn → Paused
        assert_eq!(
            raw_acp_terminal_session_status(
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": { "update": { "stopReason": "end_turn" } }
                })
                .to_string(),
                Some("session/update"),
            ),
            Some(ah_rest_api_contract::types::SessionStatus::Paused),
        );

        // cancelled → Cancelled
        assert_eq!(
            raw_acp_terminal_session_status(
                &serde_json::json!({ "result": { "stopReason": "cancelled" } }).to_string(),
                None,
            ),
            Some(ah_rest_api_contract::types::SessionStatus::Cancelled),
        );

        // tool_use → None (non-terminal)
        assert_eq!(
            raw_acp_terminal_session_status(
                &serde_json::json!({
                    "method": "session/update",
                    "params": { "update": { "stopReason": "tool_use" } }
                })
                .to_string(),
                Some("session/update"),
            ),
            None,
        );
    }

    // =========================================================================
    // Task Executor CLI Parsing Tests
    // =========================================================================

    /// Tests --task-executor CLI flag parses native value correctly.
    #[test]
    fn test_task_executor_cli_parsing_native() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--task-executor",
            "native",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.task_executor, TaskExecutorEngine::Native);
    }

    /// Tests --task-executor CLI flag parses agent-harbor value correctly.
    #[test]
    fn test_task_executor_cli_parsing_agent_harbor() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--task-executor",
            "agent-harbor",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.task_executor, TaskExecutorEngine::AgentHarbor);
    }

    /// Tests --task-executor defaults to native when not specified.
    #[test]
    fn test_task_executor_cli_default() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.task_executor, TaskExecutorEngine::Native);
    }

    /// Tests the documented --allow-vms sandbox flag parses for legacy agent start.
    #[test]
    fn test_allow_vms_cli_parsing() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--sandbox",
            "--allow-vms",
            "false",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.allow_vms, Some(false));
    }

    /// Tests --nodejs-interpreter CLI flag parses auto value correctly.
    #[test]
    fn test_nodejs_interpreter_cli_parsing_auto() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--nodejs-interpreter",
            "auto",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.nodejs_interpreter, "auto");
        let config = wrapper.args.build_task_executor_config().unwrap();
        assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Auto);
    }

    /// Tests --nodejs-interpreter CLI flag parses electron value correctly.
    #[test]
    fn test_nodejs_interpreter_cli_parsing_electron() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--nodejs-interpreter",
            "electron",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.nodejs_interpreter, "electron");
        let config = wrapper.args.build_task_executor_config().unwrap();
        assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Electron);
    }

    /// Tests --nodejs-interpreter CLI flag parses custom path correctly.
    #[test]
    fn test_nodejs_interpreter_cli_parsing_path() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--nodejs-interpreter",
            "/usr/local/bin/node",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.nodejs_interpreter, "/usr/local/bin/node");
        let config = wrapper.args.build_task_executor_config().unwrap();
        assert_eq!(
            config.nodejs_interpreter,
            NodejsInterpreter::Path(PathBuf::from("/usr/local/bin/node"))
        );
    }

    /// Tests --nodejs-interpreter defaults to auto when not specified.
    #[test]
    fn test_nodejs_interpreter_cli_default() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.nodejs_interpreter, "auto");
        let config = wrapper.args.build_task_executor_config().unwrap();
        assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Auto);
    }

    // =========================================================================
    // Task Executor Validation Tests
    // =========================================================================

    /// Tests validation warns when nodejs-interpreter is set with native executor.
    #[test]
    fn test_task_executor_validation_warning_nodejs_with_native() {
        let config = TaskExecutorConfig {
            task_executor: TaskExecutorEngine::Native,
            nodejs_interpreter: NodejsInterpreter::Electron,
        };

        let result = config.validate();
        assert!(result.is_ok());
        let warnings = result.unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("ignored when --task-executor is 'native'"));
    }

    /// Tests validation passes with agent-harbor executor and nodejs-interpreter.
    #[test]
    fn test_task_executor_validation_valid_agent_harbor() {
        let config = TaskExecutorConfig {
            task_executor: TaskExecutorEngine::AgentHarbor,
            nodejs_interpreter: NodejsInterpreter::Electron,
        };

        let result = config.validate();
        assert!(result.is_ok());
        let warnings = result.unwrap();
        assert!(warnings.is_empty());
    }

    /// Tests validation passes with native executor and auto interpreter (no warning).
    #[test]
    fn test_task_executor_validation_native_auto() {
        let config = TaskExecutorConfig {
            task_executor: TaskExecutorEngine::Native,
            nodejs_interpreter: NodejsInterpreter::Auto,
        };

        let result = config.validate();
        assert!(result.is_ok());
        let warnings = result.unwrap();
        assert!(warnings.is_empty());
    }

    /// Tests validation fails when custom path does not exist.
    #[test]
    fn test_task_executor_validation_invalid_path() {
        let config = TaskExecutorConfig {
            task_executor: TaskExecutorEngine::AgentHarbor,
            nodejs_interpreter: NodejsInterpreter::Path(PathBuf::from("/nonexistent/path/to/node")),
        };

        let result = config.validate();
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.contains("does not exist"));
    }

    // =========================================================================
    // Task Executor Configuration Building Tests
    // =========================================================================

    /// Tests task_executor_config() builds correct configuration from CLI args.
    #[test]
    fn test_task_executor_config_building() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--task-executor",
            "agent-harbor",
            "--nodejs-interpreter",
            "electron",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        let config = wrapper.args.task_executor_config().unwrap();
        assert_eq!(config.task_executor, TaskExecutorEngine::AgentHarbor);
        assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Electron);
        assert!(config.nodejs_interpreter_is_relevant());
    }

    /// Tests TaskExecutorEngine display names are correct.
    #[test]
    fn test_task_executor_engine_display() {
        assert_eq!(TaskExecutorEngine::Native.display_name(), "Native");
        assert_eq!(
            TaskExecutorEngine::AgentHarbor.display_name(),
            "Agent Harbor"
        );
        assert_eq!(TaskExecutorEngine::Native.to_string(), "native");
        assert_eq!(TaskExecutorEngine::AgentHarbor.to_string(), "agent-harbor");
    }

    /// Tests NodejsInterpreter display format is correct.
    #[test]
    fn test_nodejs_interpreter_display() {
        assert_eq!(NodejsInterpreter::Auto.to_string(), "auto");
        assert_eq!(NodejsInterpreter::Electron.to_string(), "electron");
        assert_eq!(
            NodejsInterpreter::Path(PathBuf::from("/usr/bin/node")).to_string(),
            "/usr/bin/node"
        );
    }

    /// Tests TaskExecutorEngine::uses_loop_driver() returns correct values.
    #[test]
    fn test_task_executor_uses_loop_driver() {
        assert!(!TaskExecutorEngine::Native.uses_loop_driver());
        assert!(TaskExecutorEngine::AgentHarbor.uses_loop_driver());
    }

    /// Tests NodejsInterpreter helper methods.
    #[test]
    fn test_nodejs_interpreter_helpers() {
        assert!(NodejsInterpreter::Auto.is_auto());
        assert!(!NodejsInterpreter::Electron.is_auto());

        assert!(NodejsInterpreter::Electron.is_electron());
        assert!(!NodejsInterpreter::Auto.is_electron());

        let path_interp = NodejsInterpreter::Path(PathBuf::from("/usr/bin/node"));
        assert!(path_interp.is_path());
        assert!(!NodejsInterpreter::Auto.is_path());

        assert_eq!(
            path_interp.as_path(),
            Some(std::path::Path::new("/usr/bin/node"))
        );
        assert_eq!(NodejsInterpreter::Auto.as_path(), None);
    }

    /// DS-159: `run()` scrubs AH-internal environment variables so they don't
    /// leak to agent-spawned child processes.
    ///
    /// The cleanup code runs early in `run()` right after argument validation.
    /// This test verifies that `scrub_internal_env_vars()` actually removes
    /// task/session socket variables plus daemon identity and REST port
    /// variables from the environment, and that `INTERNAL_ENV_VARS` covers the
    /// known campaign-hijack variables.
    #[test]
    fn agent_start_removes_internal_env_vars() {
        let _log = tempfile::tempfile().expect("create isolated agent-start test log");

        let sentinel = "ds159-test-sentinel";

        // Save originals, set sentinels.
        let originals: Vec<Option<String>> = INTERNAL_ENV_VARS
            .iter()
            .map(|v| {
                let orig = std::env::var(v).ok();
                std::env::set_var(v, sentinel);
                orig
            })
            .collect();
        let preserved_vars = [
            "AH_REQUEST_CAPTURE",
            "AH_VM_SESSION_LAUNCH_URL",
            "AH_FLEET_URL",
        ];
        let preserved_originals: Vec<Option<String>> =
            preserved_vars.iter().map(|var| std::env::var(var).ok()).collect();
        for var in preserved_vars {
            std::env::set_var(var, sentinel);
        }

        // Call the PRODUCTION cleanup function (not a reimplementation).
        scrub_internal_env_vars();

        // Verify all vars from INTERNAL_ENV_VARS are removed.
        for var in INTERNAL_ENV_VARS {
            assert!(
                std::env::var(var).is_err(),
                "{var} must be removed from the environment after scrub_internal_env_vars()"
            );
        }

        // Also verify the constant covers the specific vars from
        // DS-159/DS-162/DS-167.
        let expected = [
            "AH_DAEMON_CONTROL_SOCK",
            "AH_DAEMON_DB_PATH",
            "AH_DAEMON_PID_FILE",
            "AH_HOME",
            PRESERVE_NATIVE_SESSION_FILES_ENV,
            "AH_REST_PORT",
            "AH_SERVER_PORT",
            "AH_SOCKET_DIR",
            "AH_TASK_MANAGER_SOCKET",
            "AH_SESSION_ID",
            "AH_TMUX_SOCKET",
        ];
        for var in &expected {
            assert!(
                INTERNAL_ENV_VARS.contains(var),
                "INTERNAL_ENV_VARS must include {var}"
            );
        }
        for var in preserved_vars {
            assert_eq!(
                std::env::var(var).ok().as_deref(),
                Some(sentinel),
                "scrub_internal_env_vars must preserve {var}"
            );
        }

        // Restore originals.
        for (var, orig) in INTERNAL_ENV_VARS.iter().zip(originals.iter()) {
            if let Some(v) = orig {
                std::env::set_var(var, v);
            }
        }
        for (var, original) in preserved_vars.iter().zip(preserved_originals.iter()) {
            if let Some(v) = original {
                std::env::set_var(var, v);
            } else {
                std::env::remove_var(var);
            }
        }
    }

    #[test]
    fn acp_socket_forwarding_requires_direct_socket_opt_in() {
        let _direct = EnvVarGuard::remove("AH_TASK_MANAGER_DIRECT_SOCKET");
        assert!(
            !should_use_acp_socket_forwarding(AgentSoftware::Acp, true, false),
            "recorded ACP launches inherit AH_TASK_MANAGER_SOCKET but route through the daemon unless direct socket mode is requested"
        );

        let _direct = EnvVarGuard::set("AH_TASK_MANAGER_DIRECT_SOCKET", "1");
        assert!(
            should_use_acp_socket_forwarding(AgentSoftware::Acp, true, false),
            "LocalTaskHarness-style ACP launches can still opt into the direct socket forwarder"
        );
        assert!(
            !should_use_acp_socket_forwarding(AgentSoftware::Acp, true, true),
            "sandboxed ACP launches keep the sandbox-managed path"
        );
        assert!(
            !should_use_acp_socket_forwarding(AgentSoftware::Codex, true, false),
            "native launchers must not be routed through the ACP forwarder"
        );
        assert!(
            !should_use_acp_socket_forwarding(AgentSoftware::Acp, false, false),
            "ACP launches without a task-manager socket can use the normal exec path"
        );
    }

    #[tokio::test]
    async fn direct_acp_socket_launch_prepares_grok_env_and_preserves_config_env() {
        let _log = create_test_log("direct-acp-grok-env");
        let home = tempfile::tempdir().expect("home tempdir");
        let work = tempfile::tempdir().expect("work tempdir");
        let proxy_url = "http://127.0.0.1:43827/v1";
        let launch =
            AcpLaunchCommand::from_command_string("grok agent stdio").expect("parse command");
        let config = AgentLaunchConfig::new(home.path())
            .working_dir(work.path())
            .copy_credentials(false)
            .api_server(proxy_url)
            .api_key("xai-test-key")
            .env("FOO", "bar")
            .env("GROK_HOME", "/stale/grok");

        let (prepared_launch, env_vars) =
            AgentStartArgs::prepare_direct_acp_session_launch(launch, &config)
                .await
                .expect("prepare direct ACP session launch");

        assert_eq!(prepared_launch.binary, PathBuf::from("grok"));
        assert!(
            prepared_launch.args.iter().any(|arg| arg == "--no-leader"),
            "direct ACP Grok launch should disable the Grok leader, got {:?}",
            prepared_launch.args
        );
        assert!(
            prepared_launch.args.iter().any(|arg| arg == "--always-approve"),
            "direct ACP Grok launch should run without approval prompts, got {:?}",
            prepared_launch.args
        );
        assert!(
            prepared_launch
                .args
                .windows(2)
                .any(|w| w == ["--cli-chat-proxy-base-url", proxy_url]),
            "direct ACP Grok launch should include proxy CLI args, got {:?}",
            prepared_launch.args
        );

        let env_map: std::collections::HashMap<String, String> = env_vars.into_iter().collect();
        let grok_home = home.path().join(".grok");
        assert_eq!(env_map.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(
            env_map.get("GROK_HOME").map(String::as_str),
            Some(grok_home.to_str().unwrap())
        );
        assert_eq!(
            env_map.get("GROK_CLI_CHAT_PROXY_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            env_map.get("GROK_API_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            env_map.get("GROK_MODELS_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            env_map.get("XAI_API_KEY").map(String::as_str),
            Some("xai-test-key")
        );
    }

    // =========================================================================
    // Already Isolated Workspace Detection Tests
    // =========================================================================

    /// Verifies that workspace preparation detects already-isolated paths.
    ///
    /// When the current directory is under one of the Agent Harbor isolation
    /// directories (~/.cache/ah/git-worktrees/, ~/.cache/ah/agentharborfs/, etc.),
    /// workspace preparation should be skipped to prevent double-isolation.
    /// This is critical for nested agent invocations where an outer agent
    /// spawns an inner agent - the inner agent should not attempt to create
    /// another isolated workspace.
    ///
    /// @tag workspace
    /// @tag unit
    /// @spec specs/FS-Snapshots/FS-Snapshots-Overview.md
    #[test]
    fn test_is_already_isolated_workspace_detects_git_worktrees() {
        use std::path::Path;

        // Git worktree isolation paths should be detected
        let git_worktree_path =
            Path::new("/home/user/.cache/ah/git-worktrees/abc123/my-repo/src/main.rs");
        assert!(
            super::is_already_isolated_workspace(git_worktree_path),
            "Path within git-worktrees should be detected as isolated"
        );

        // Also test the root of a worktree
        let git_worktree_root = Path::new("/home/user/.cache/ah/git-worktrees/abc123");
        assert!(
            super::is_already_isolated_workspace(git_worktree_root),
            "Git worktree root path should be detected as isolated"
        );
    }

    /// Verifies detection of AgentHarborFS isolation paths.
    ///
    /// AgentHarborFS is a FUSE-based filesystem that provides copy-on-write
    /// semantics for agent workspaces. Paths under ~/.cache/ah/agentharborfs/
    /// should be recognized as already isolated.
    ///
    /// @tag workspace
    /// @tag unit
    #[test]
    fn test_is_already_isolated_workspace_detects_agentharborfs() {
        use std::path::Path;

        let agentharborfs_path =
            Path::new("/home/user/.cache/ah/agentharborfs/session-456/project");
        assert!(
            super::is_already_isolated_workspace(agentharborfs_path),
            "Path within agentharborfs should be detected as isolated"
        );

        let agentharborfs_nested =
            Path::new("/home/user/.cache/ah/agentharborfs/session-456/project/deep/nested/file.rs");
        assert!(
            super::is_already_isolated_workspace(agentharborfs_nested),
            "Deeply nested path within agentharborfs should be detected as isolated"
        );
    }

    /// Verifies detection of ZFS snapshot isolation paths.
    ///
    /// ZFS snapshots provide filesystem-level isolation with efficient
    /// copy-on-write semantics. Paths under ~/.cache/ah/zfs/ should be
    /// recognized as already isolated.
    ///
    /// @tag workspace
    /// @tag unit
    #[test]
    fn test_is_already_isolated_workspace_detects_zfs() {
        use std::path::Path;

        let zfs_path = Path::new("/home/user/.cache/ah/zfs/snapshot-789/workspace");
        assert!(
            super::is_already_isolated_workspace(zfs_path),
            "Path within zfs should be detected as isolated"
        );

        // ZFS clones are mounted at /tmp/ah-zfs-clones/ (the actual mount_root in zfs.rs)
        let zfs_clone_path = Path::new(
            "/tmp/ah-zfs-clones/zfs_root_root_home-ah_clone_ah_123_456_0/user/code/repos/my-repo",
        );
        assert!(
            super::is_already_isolated_workspace(zfs_clone_path),
            "Path within /tmp/ah-zfs-clones/ should be detected as isolated"
        );
    }

    /// Verifies detection of Btrfs snapshot isolation paths.
    ///
    /// Btrfs subvolumes and snapshots provide efficient copy-on-write
    /// isolation. Paths under ~/.cache/ah/btrfs/ should be recognized
    /// as already isolated.
    ///
    /// @tag workspace
    /// @tag unit
    #[test]
    fn test_is_already_isolated_workspace_detects_btrfs() {
        use std::path::Path;

        let btrfs_path = Path::new("/home/user/.cache/ah/btrfs/subvol-abc/repo");
        assert!(
            super::is_already_isolated_workspace(btrfs_path),
            "Path within btrfs should be detected as isolated"
        );
    }

    /// Verifies that regular paths are NOT detected as isolated.
    ///
    /// Non-isolated paths (user home directories, project directories, etc.)
    /// should NOT trigger isolation detection. These paths require normal
    /// workspace preparation.
    ///
    /// @tag workspace
    /// @tag unit
    #[test]
    fn test_is_already_isolated_workspace_rejects_regular_paths() {
        use std::path::Path;

        // Regular user home directory
        let home_path = Path::new("/home/user/projects/my-repo");
        assert!(
            !super::is_already_isolated_workspace(home_path),
            "Regular home directory path should NOT be detected as isolated"
        );

        // System path
        let system_path = Path::new("/usr/local/bin");
        assert!(
            !super::is_already_isolated_workspace(system_path),
            "System path should NOT be detected as isolated"
        );

        // Tmp directory
        let tmp_path = Path::new("/tmp/test-workspace");
        assert!(
            !super::is_already_isolated_workspace(tmp_path),
            "Tmp directory should NOT be detected as isolated"
        );

        // Root path
        let root_path = Path::new("/");
        assert!(
            !super::is_already_isolated_workspace(root_path),
            "Root path should NOT be detected as isolated"
        );

        // Current directory marker
        let current_dir = Path::new(".");
        assert!(
            !super::is_already_isolated_workspace(current_dir),
            "Current directory marker should NOT be detected as isolated"
        );
    }

    /// Verifies that paths with similar but different patterns are NOT detected.
    ///
    /// This tests edge cases where paths might look similar to isolation
    /// patterns but are actually different directories. For example, a
    /// user-created directory named "ah" that is not under ~/.cache.
    ///
    /// @tag workspace
    /// @tag unit
    #[test]
    fn test_is_already_isolated_workspace_rejects_similar_patterns() {
        use std::path::Path;

        // User has a directory named "ah" but not in .cache
        let fake_ah_path = Path::new("/home/user/ah/git-worktrees/something");
        assert!(
            !super::is_already_isolated_workspace(fake_ah_path),
            "Path with 'ah' not under .cache should NOT be detected as isolated"
        );

        // Directory named git-worktrees outside of ah cache
        let fake_worktrees = Path::new("/home/user/.cache/other/git-worktrees/repo");
        assert!(
            !super::is_already_isolated_workspace(fake_worktrees),
            "git-worktrees not under .cache/ah should NOT be detected as isolated"
        );

        // Partial pattern match - missing trailing slash in directory name
        // This path contains "agentharborfs" as a file/directory name, not the pattern
        let partial_match = Path::new("/home/user/.cache/ah/agentharborfs-backup");
        assert!(
            !super::is_already_isolated_workspace(partial_match),
            "Partial pattern without trailing slash should NOT be detected as isolated"
        );

        // Path that contains pattern as substring but in non-standard location.
        // This WILL match because the pattern is present in the path.
        // The detection is intentionally permissive - if you're in a path that
        // contains the pattern, you're considered isolated regardless of where
        // .cache is relative to the actual home directory. This is a deliberate
        // design choice to err on the side of caution and avoid double-isolation.
        let non_standard_location = Path::new("/home/user/docs/.cache/ah/git-worktrees/notes.txt");
        assert!(
            super::is_already_isolated_workspace(non_standard_location),
            "Path with isolation pattern in non-standard location should still be detected \
             (intentionally permissive to prevent double-isolation)"
        );

        // Similar directory names that shouldn't match
        let similar_name = Path::new("/home/user/.cache/ah/git-worktree/repo");
        assert!(
            !super::is_already_isolated_workspace(similar_name),
            "git-worktree (singular, no trailing slash) should NOT be detected"
        );
    }

    /// Verifies isolation detection works with different home directory paths.
    ///
    /// Different systems and users may have different home directory structures.
    /// The detection should work regardless of the user name or home location.
    ///
    /// @tag workspace
    /// @tag unit
    #[test]
    fn test_is_already_isolated_workspace_different_home_paths() {
        use std::path::Path;

        // Different usernames
        let alice_path = Path::new("/home/alice/.cache/ah/git-worktrees/repo");
        assert!(
            super::is_already_isolated_workspace(alice_path),
            "Path with different username should be detected as isolated"
        );

        // macOS-style home directory
        let macos_path = Path::new("/Users/bob/.cache/ah/agentharborfs/project");
        assert!(
            super::is_already_isolated_workspace(macos_path),
            "macOS-style path should be detected as isolated"
        );

        // Root user
        let root_path = Path::new("/root/.cache/ah/zfs/snapshot");
        assert!(
            super::is_already_isolated_workspace(root_path),
            "Root user path should be detected as isolated"
        );

        // Non-standard home location
        let custom_home = Path::new("/data/users/charlie/.cache/ah/btrfs/subvol");
        assert!(
            super::is_already_isolated_workspace(custom_home),
            "Custom home location should be detected as isolated"
        );
    }

    /// Verifies the constant ISOLATION_PATH_PATTERNS contains all expected patterns.
    ///
    /// This test serves as documentation and ensures all snapshot providers
    /// have corresponding detection patterns. ZFS has two patterns: one for the
    /// cache path (`/.cache/ah/zfs/`) and one for the actual clone mountpoint
    /// (`/tmp/ah-zfs-clones/`).
    ///
    /// @tag workspace
    /// @tag unit
    #[test]
    fn test_isolation_path_patterns_completeness() {
        // Verify all expected patterns are present
        assert!(
            super::ISOLATION_PATH_PATTERNS.contains(&"/.cache/ah/git-worktrees/"),
            "git-worktrees pattern should be defined"
        );
        assert!(
            super::ISOLATION_PATH_PATTERNS.contains(&"/.cache/ah/agentharborfs/"),
            "agentharborfs pattern should be defined"
        );
        assert!(
            super::ISOLATION_PATH_PATTERNS.contains(&"/.cache/ah/zfs/"),
            "zfs cache pattern should be defined"
        );
        assert!(
            super::ISOLATION_PATH_PATTERNS.contains(&"/.cache/ah/btrfs/"),
            "btrfs pattern should be defined"
        );
        assert!(
            super::ISOLATION_PATH_PATTERNS.contains(&"/tmp/ah-zfs-clones/"),
            "ZFS clone mountpoint pattern should be defined"
        );

        // Verify we have exactly 5 patterns (one per provider, plus ZFS clone mountpoint)
        assert_eq!(
            super::ISOLATION_PATH_PATTERNS.len(),
            5,
            "Should have exactly 5 isolation path patterns"
        );
    }

    // ------------------------------------------------------------------
    // M16: --starting-point integration with `ah agent start`
    // ------------------------------------------------------------------

    /// Verify `--starting-point clean` preserves repository context for the
    /// workspace prepare subprocess.
    #[test]
    fn test_cli_agent_start_starting_point_clean() {
        let _log = create_test_log("agent-start-starting-point-clean-selector");
        let result = super::resolve_agent_starting_point(
            &None,
            &Some(StartingPointMode::Clean),
            "/repos/my-project",
        );
        assert_eq!(
            result,
            Some("clean:/repos/my-project".to_string()),
            "--starting-point clean should preserve repository context"
        );
    }

    /// Verify `--starting-point dirty` preserves repository context for the
    /// workspace prepare subprocess.
    #[test]
    fn test_cli_agent_start_starting_point_dirty() {
        let _log = create_test_log("agent-start-starting-point-dirty-selector");
        let result = super::resolve_agent_starting_point(
            &None,
            &Some(StartingPointMode::Dirty),
            "/repos/my-project",
        );
        assert_eq!(
            result,
            Some("dirty:/repos/my-project".to_string()),
            "--starting-point dirty should preserve repository context"
        );
    }

    /// Verify the auto-select behaviour: explicit `--starting-point auto` is
    /// preserved while omitting both flags keeps the legacy default.
    #[test]
    fn test_cli_agent_start_starting_point_auto() {
        let _log = create_test_log("agent-start-starting-point-auto-selector");
        // Explicit --starting-point auto
        let result_auto = super::resolve_agent_starting_point(
            &None,
            &Some(StartingPointMode::Auto),
            "/repos/my-project",
        );
        assert_eq!(
            result_auto,
            Some("auto:/repos/my-project".to_string()),
            "--starting-point auto should preserve explicit selector intent"
        );

        // Omitted entirely (both flags None)
        let result_default = super::resolve_agent_starting_point(&None, &None, "/repos/my-project");
        assert_eq!(
            result_default, None,
            "omitting both flags should keep the legacy workspace-prepare default"
        );
    }

    /// Verify `--from-snapshot <id>` takes priority over `--starting-point`.
    /// (clap prevents both from being supplied, but the resolver should still
    /// be robust to it.)
    #[test]
    fn test_cli_agent_start_from_snapshot_priority() {
        let _log = create_test_log("agent-start-from-snapshot-priority");
        let result = super::resolve_agent_starting_point(
            &Some("snap-42".to_string()),
            &Some(StartingPointMode::Clean),
            "/repos/my-project",
        );
        assert_eq!(
            result,
            Some("snap-42".to_string()),
            "--from-snapshot should take priority over --starting-point"
        );
    }

    /// Verify `--starting-point <specific-id>` passes through the ID verbatim.
    #[test]
    fn test_cli_agent_start_starting_point_specific() {
        let _log = create_test_log("agent-start-starting-point-specific-selector");
        let specific_id = "sp-abc-123-deadbeef";
        let result = super::resolve_agent_starting_point(
            &None,
            &Some(StartingPointMode::Specific(
                ah_domain_types::starting_point::StartingPointId::new(specific_id),
            )),
            "/repos/my-project",
        );
        assert_eq!(
            result,
            Some(specific_id.to_string()),
            "--starting-point <id> should pass through the ID verbatim"
        );
    }

    #[test]
    fn materialized_starting_point_output_retains_artifact_and_build_metadata() {
        let _log = create_test_log("materialized-starting-point-output-retains-metadata");
        let output = serde_json::json!({
            "materialization_key": "materialization-m64",
            "build": {
                "image": "registry.test/project:layer4",
                "status": "built"
            },
            "artifact": {
                "id": "sp-layer4-m64",
                "artifact_identity": "sp-artifact-sha256-m64"
            }
        })
        .to_string();

        let selected = super::parse_materialized_remote_starting_point_image(&output)
            .expect("valid production JSON should retain launch provenance");

        assert_eq!(selected.image_ref, "registry.test/project:layer4");
        assert_eq!(selected.selection.starting_point_id, "sp-layer4-m64");
        assert_eq!(
            selected.selection.selected_artifact_identity.as_deref(),
            Some("sp-artifact-sha256-m64")
        );
        assert_eq!(
            selected.selection.build,
            Some(StartingPointBuildMetadata {
                status: StartingPointBuildStatus::Built,
                materialization_key: Some("materialization-m64".to_string()),
            })
        );
    }

    #[test]
    fn materialized_starting_point_output_rejects_missing_or_unknown_provenance() {
        let _log = create_test_log("materialized-starting-point-output-rejects-invalid-metadata");
        let missing_identity = serde_json::json!({
            "build": {
                "image": "registry.test/project:layer4",
                "status": "built"
            },
            "artifact": {
                "id": "sp-layer4-m64"
            }
        })
        .to_string();
        let unknown_status = serde_json::json!({
            "materialization_key": "materialization-m64",
            "build": {
                "image": "registry.test/project:layer4",
                "status": "partial"
            },
            "artifact": {
                "id": "sp-layer4-m64",
                "artifact_identity": "sp-artifact-sha256-m64"
            }
        })
        .to_string();
        let missing_materialization_key = serde_json::json!({
            "build": {
                "image": "registry.test/project:layer4",
                "status": "built"
            },
            "artifact": {
                "id": "sp-layer4-m64",
                "artifact_identity": "sp-artifact-sha256-m64"
            }
        })
        .to_string();

        let identity_error =
            super::parse_materialized_remote_starting_point_image(&missing_identity)
                .expect_err("an image without immutable artifact identity must not launch");
        assert!(identity_error.to_string().contains("/artifact/artifact_identity"));

        let status_error = super::parse_materialized_remote_starting_point_image(&unknown_status)
            .expect_err("an unknown materialization outcome must not launch");
        assert!(status_error.to_string().contains("unsupported build.status 'partial'"));

        let key_error =
            super::parse_materialized_remote_starting_point_image(&missing_materialization_key)
                .expect_err("build provenance without its deterministic key must not launch");
        assert!(key_error.to_string().contains("/materialization_key"));
    }

    struct CliLayer4RecordSpec<'a> {
        id: &'a str,
        repo_url: &'a str,
        kind: &'a str,
        commit: &'a str,
        artifact_kind: StartingPointArtifactKind,
        environment_kind: StartingPointExecutionEnvironmentKind,
        created_at: &'a str,
        provider_reference: &'a str,
    }

    fn cli_layer4_record(spec: CliLayer4RecordSpec<'_>) -> StartingPointRecord {
        let provider_ref = ah_domain_types::starting_point::ProviderNativeArtifactRef {
            provider: "mock-image".to_string(),
            reference: spec.provider_reference.to_string(),
            metadata: Default::default(),
        };
        StartingPointRecord {
            id: spec.id.to_string(),
            kind: spec.kind.to_string(),
            repo_url: spec.repo_url.to_string(),
            base_commit: spec.commit.to_string(),
            working_copy_patch: None,
            storage_json: serde_json::json!({
                "type": "image-artifact",
                "layer": 4,
                "provider": provider_ref.provider.clone(),
                "reference": provider_ref.reference.clone(),
            })
            .to_string(),
            created_at: "2026-07-01T00:00:00Z".to_string(),
            disk_usage_bytes: 0,
            creation_duration_ms: 0,
            status: "active".to_string(),
            tombstoned_at: None,
            updated_at: "2026-07-01T00:00:00Z".to_string(),
            last_used_at: None,
            use_count: 0,
            artifact_json: None,
            artifact_kind: Some(spec.artifact_kind.as_str().to_string()),
            artifact_identity: Some(format!("artifact-{}", spec.id)),
            parent_artifact_identity: Some("artifact-parent".to_string()),
            recipe_cache_key: Some("recipe-cache-key".to_string()),
            resolved_source_commit: Some(spec.commit.to_string()),
            source_ref: Some("refs/heads/main".to_string()),
            execution_environment_json: Some(
                serde_json::to_string(
                    &ah_domain_types::starting_point::StartingPointExecutionEnvironment {
                        kind: spec.environment_kind,
                        name: "test-runtime".to_string(),
                    },
                )
                .expect("serialize execution environment"),
            ),
            architecture_json: None,
            provider_artifact_ref_json: Some(
                serde_json::to_string(&provider_ref).expect("serialize provider ref"),
            ),
            artifact_size_bytes: Some(0),
            artifact_build_duration_ms: Some(0),
            artifact_created_at: Some(spec.created_at.to_string()),
            artifact_last_used_at: None,
            artifact_use_count: Some(0),
            retention_class: Some("cache".to_string()),
        }
    }

    #[test]
    fn db_selected_starting_point_without_immutable_identity_fails_closed() {
        let _log =
            create_test_log("db-selected-starting-point-without-immutable-identity-fails-closed");
        let mut record = cli_layer4_record(CliLayer4RecordSpec {
            id: "missing-artifact-identity",
            repo_url: "https://example.invalid/missing-identity.git",
            kind: "clean-build",
            commit: "commit-a",
            artifact_kind: StartingPointArtifactKind::OciImage,
            environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
            created_at: "2026-07-01T01:00:00Z",
            provider_reference: "mock/layer4:missing-identity",
        });
        record.artifact_identity = None;

        let error = super::remote_starting_point_image_from_record(&record, &["mock-image"])
            .expect_err("a DB-selected image without immutable identity must not launch");
        assert!(
            error.to_string().contains("missing its immutable artifact identity"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn db_selected_starting_point_provider_must_match_launch_backend() {
        let _log = create_test_log("db-selected-starting-point-provider-matches-launch-backend");
        let record = cli_layer4_record(CliLayer4RecordSpec {
            id: "wrong-provider",
            repo_url: "https://example.invalid/wrong-provider.git",
            kind: "clean-build",
            commit: "commit-a",
            artifact_kind: StartingPointArtifactKind::LocalVmImage,
            environment_kind: StartingPointExecutionEnvironmentKind::LocalVm,
            created_at: "2026-07-01T01:00:00Z",
            provider_reference: "mock/layer4:wrong-provider",
        });

        let error = super::remote_starting_point_image_from_record(&record, &["qemu"])
            .expect_err("a provider-mismatched image must not reach availability probing");
        assert_eq!(
            error.to_string(),
            "starting point 'wrong-provider' uses provider 'mock-image', but this launch requires one of: qemu"
        );
    }

    #[test]
    fn remote_starting_point_image_reference_selects_runtime_compatible_records() {
        let _log =
            create_test_log("remote-starting-point-image-reference-selects-runtime-compatible");
        let repo_url = "https://example.invalid/cli-selector.git";
        let commit = "commit-a";
        let records = vec![
            cli_layer4_record(CliLayer4RecordSpec {
                id: "devcontainer-image",
                repo_url,
                kind: "clean-build",
                commit,
                artifact_kind: StartingPointArtifactKind::OciImage,
                environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                created_at: "2026-07-01T01:00:00Z",
                provider_reference: "mock/layer4:devcontainer",
            }),
            cli_layer4_record(CliLayer4RecordSpec {
                id: "newer-local-host-oci",
                repo_url,
                kind: "clean-build",
                commit,
                artifact_kind: StartingPointArtifactKind::OciImage,
                environment_kind: StartingPointExecutionEnvironmentKind::LocalHost,
                created_at: "2026-07-01T03:00:00Z",
                provider_reference: "mock/layer4:local-host-oci",
            }),
            cli_layer4_record(CliLayer4RecordSpec {
                id: "local-vm-image",
                repo_url,
                kind: "clean-build",
                commit,
                artifact_kind: StartingPointArtifactKind::LocalVmImage,
                environment_kind: StartingPointExecutionEnvironmentKind::LocalVm,
                created_at: "2026-07-01T02:00:00Z",
                provider_reference: "mock/layer4:local-vm",
            }),
        ];
        let source = RemoteStartingPointImageSource {
            repo_url: repo_url.to_string(),
            commit: Some(commit.to_string()),
            branch: Some("main".to_string()),
        };

        let devcontainer = select_remote_starting_point_image_reference_from_records(
            &records,
            &source,
            StartingPointImageSelectionMode::Auto,
            &StartingPointRuntimeSelector::new(
                StartingPointArtifactKind::OciImage,
                StartingPointExecutionEnvironmentKind::Devcontainer,
            ),
        );
        assert_eq!(
            devcontainer.as_deref(),
            Some("mock/layer4:devcontainer"),
            "newer local-host OCI records must not satisfy devcontainer launch"
        );

        let local_vm = select_remote_starting_point_image_reference_from_records(
            &records,
            &source,
            StartingPointImageSelectionMode::Auto,
            &StartingPointRuntimeSelector::new(
                StartingPointArtifactKind::LocalVmImage,
                StartingPointExecutionEnvironmentKind::LocalVm,
            ),
        );
        assert_eq!(
            local_vm.as_deref(),
            Some("mock/layer4:local-vm"),
            "local VM launch must select a local VM image, not a newer local-host OCI record"
        );
    }

    #[tokio::test]
    async fn devcontainer_auto_starting_point_uses_existing_layer4_image() {
        let _log = create_test_log("devcontainer-auto-starting-point-uses-existing-layer4-image");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Auto),
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Auto);
                Ok(Some(
                    "ah-linux-nixos-24.11-agent-harbor:startingpoint-existing".to_string(),
                ))
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("auto hit must not materialize")
            },
        )
        .await
        .expect("auto should select the existing devcontainer image");

        assert_eq!(
            image, "ah-linux-nixos-24.11-agent-harbor:startingpoint-existing",
            "devcontainer auto must prefer a compatible Layer-4 OCI image"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn devcontainer_auto_stale_layer4_image_is_rematerialized() {
        let _log = create_test_log("devcontainer-auto-stale-layer4-image-rematerialized");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Auto),
            |_| async { Ok(Some("project-layer4:deleted".to_string())) },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_missing,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("project-layer4:rematerialized".to_string())
            },
        )
        .await
        .expect("auto should replace a stale devcontainer image");

        assert_eq!(image, "project-layer4:rematerialized");
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a stale database record must trigger exactly one clean materialization"
        );
    }

    #[tokio::test]
    async fn devcontainer_auto_starting_point_no_match_materializes_clean_image() {
        let _log = create_test_log("devcontainer-auto-starting-point-no-match-materializes-clean");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Auto),
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Auto);
                Ok(None)
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("ah-linux-nixos-24.11-agent-harbor:startingpoint-auto-built".to_string())
            },
        )
        .await
        .expect("auto miss should materialize a clean Layer-4 image");

        assert_eq!(
            image,
            "ah-linux-nixos-24.11-agent-harbor:startingpoint-auto-built"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn devcontainer_default_starting_point_no_match_materializes_clean_image() {
        let _log =
            create_test_log("devcontainer-default-starting-point-no-match-materializes-clean");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_devcontainer_starting_point_image_with(
            None,
            None,
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Auto);
                Ok(None)
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("project-layer4:default-built".to_string())
            },
        )
        .await
        .expect("the default review path should materialize a clean Layer-4 image");

        assert_eq!(image, "project-layer4:default-built");
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn devcontainer_auto_starting_point_query_error_fails_closed() {
        let _log = create_test_log("devcontainer-auto-starting-point-query-error-fails-closed");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let error = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Auto),
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Auto);
                anyhow::bail!("artifact database unavailable")
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("auto query error must not materialize")
            },
        )
        .await
        .expect_err("auto query errors must fail closed");

        assert!(error.to_string().contains("artifact database unavailable"));
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn devcontainer_clean_starting_point_uses_existing_layer4_image() {
        let _log = create_test_log("devcontainer-clean-starting-point-uses-existing-layer4-image");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Clean),
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Clean);
                Ok(Some(
                    "ah-linux-nixos-24.11-agent-harbor:startingpoint-clean-existing".to_string(),
                ))
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("clean hit must not materialize")
            },
        )
        .await
        .expect("clean should select the existing devcontainer image");

        assert_eq!(
            image, "ah-linux-nixos-24.11-agent-harbor:startingpoint-clean-existing",
            "devcontainer clean must prefer a compatible Layer-4 OCI image"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn devcontainer_clean_starting_point_no_match_materializes_launch_image() {
        let _log = create_test_log("devcontainer-clean-starting-point-no-match-materializes");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Clean),
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Clean);
                Ok(None)
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("ah-linux-nixos-24.11-agent-harbor:startingpoint-abc123".to_string())
            },
        )
        .await
        .expect("clean miss should materialize");

        assert_eq!(
            image, "ah-linux-nixos-24.11-agent-harbor:startingpoint-abc123",
            "devcontainer clean misses must keep the existing materialization fallback"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn devcontainer_clean_starting_point_query_error_fails_closed() {
        let _log = create_test_log("devcontainer-clean-starting-point-query-error-fails-closed");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let error = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Clean),
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Clean);
                anyhow::bail!("artifact database unavailable")
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("clean query error must not materialize")
            },
        )
        .await
        .expect_err("explicit clean should fail closed on artifact query errors");

        assert!(
            error.to_string().contains("artifact database unavailable"),
            "diagnostic should expose the query failure, got: {error:#}"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn devcontainer_dirty_starting_point_validates_delta_through_materializer() {
        let _log = create_test_log(
            "devcontainer-dirty-starting-point-validates-delta-through-materializer",
        );
        let selection_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let selections = std::sync::Arc::clone(&selection_calls);
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Dirty),
            move |_mode| async move {
                selections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(Some(
                    "ah-linux-nixos-24.11-agent-harbor:commit-only-stale-dirty".to_string(),
                ))
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("ah-linux-nixos-24.11-agent-harbor:exact-delta-cache-hit".to_string())
            },
        )
        .await
        .expect("dirty should validate the current delta through materialization");

        assert_eq!(
            image, "ah-linux-nixos-24.11-agent-harbor:exact-delta-cache-hit",
            "devcontainer dirty must return the materializer's exact-key cache result"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "dirty resolution must invoke materialization exactly once"
        );
        assert_eq!(
            selection_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "dirty resolution must never query the commit-only artifact selector"
        );
    }

    #[tokio::test]
    async fn devcontainer_dirty_starting_point_materializer_error_propagates() {
        let _log = create_test_log("devcontainer-dirty-starting-point-materializer-error");
        let selection_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let selections = std::sync::Arc::clone(&selection_calls);
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let error = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Dirty),
            move |_mode| async move {
                selections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(None)
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("current dirty delta materialization failed")
            },
        )
        .await
        .expect_err("dirty devcontainer materialization errors must propagate");

        assert!(
            error.to_string().contains("current dirty delta materialization failed"),
            "dirty devcontainer failure must retain the materializer diagnostic: {error:#}"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            selection_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "dirty resolution must bypass commit-only selection when materialization fails"
        );
    }

    #[tokio::test]
    async fn devcontainer_from_snapshot_fails_closed_without_remote_provider_bridge() {
        let _log = create_test_log("devcontainer-from-snapshot-fails-closed");
        let error = super::resolve_devcontainer_starting_point_image_with(
            Some("sp-specific"),
            None,
            |_| async { anyhow::bail!("from-snapshot must not query existing images") },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            || async { anyhow::bail!("from-snapshot must not materialize") },
        )
        .await
        .expect_err("specific snapshots are not wired for remote devcontainers");

        assert!(
            error.to_string().contains("not wired"),
            "diagnostic should explain the unsupported remote selector, got: {error:#}"
        );
    }

    #[tokio::test]
    async fn devcontainer_specific_starting_point_uses_exact_layer4_image() {
        let _log = create_test_log("devcontainer-specific-starting-point-uses-exact-layer4-image");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Specific(
                ah_domain_types::starting_point::StartingPointId::new("sp-specific"),
            )),
            unexpected_mode_starting_point_query,
            |id| {
                assert_eq!(id, "sp-specific");
                async { Ok("ah-linux-nixos-24.11-agent-harbor:startingpoint-specific".to_string()) }
            },
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("specific ID hit must not materialize")
            },
        )
        .await
        .expect("specific image-backed ID should resolve to its provider reference");

        assert_eq!(
            image, "ah-linux-nixos-24.11-agent-harbor:startingpoint-specific",
            "devcontainer specific IDs must launch the selected provider-native image reference"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn devcontainer_specific_stale_layer4_image_fails_closed() {
        let _log = create_test_log("devcontainer-specific-stale-layer4-image-fails-closed");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let error = super::resolve_devcontainer_starting_point_image_with(
            None,
            Some(&StartingPointMode::Specific(
                ah_domain_types::starting_point::StartingPointId::new("sp-deleted"),
            )),
            unexpected_mode_starting_point_query,
            |_| async { Ok("project-layer4:deleted".to_string()) },
            vm_starting_point_image_missing,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("an exact stale ID must not materialize a replacement")
            },
        )
        .await
        .expect_err("an exact ID must fail when its OCI image no longer exists");

        assert!(
            error.to_string().contains(
                "starting-point image artifact 'project-layer4:deleted' is not available"
            ),
            "the failure must identify the unavailable immutable artifact: {error:#}"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "exact-ID behavior must not silently select another artifact"
        );
    }

    #[tokio::test]
    async fn devcontainer_specific_starting_point_failures_do_not_materialize() {
        let _log = create_test_log("devcontainer-specific-starting-point-failures");

        for (case, diagnostic) in [
            ("missing", "starting point 'sp-specific' was not found"),
            (
                "incompatible",
                "starting point 'sp-specific' is not compatible with the target runtime",
            ),
            (
                "non-image",
                "starting point 'sp-specific' is not an image-backed Layer-4 artifact",
            ),
            (
                "missing-ref",
                "starting point 'sp-specific' is missing a provider-native image reference",
            ),
        ] {
            let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let calls = std::sync::Arc::clone(&materialize_calls);
            let result = super::resolve_devcontainer_starting_point_image_with(
                None,
                Some(&StartingPointMode::Specific(
                    ah_domain_types::starting_point::StartingPointId::new("sp-specific"),
                )),
                unexpected_mode_starting_point_query,
                move |id| {
                    assert_eq!(id, "sp-specific");
                    async move { anyhow::bail!("{diagnostic}") }
                },
                vm_starting_point_image_exists,
                move || async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    anyhow::bail!("specific ID failure must not materialize")
                },
            )
            .await;
            let error = match result {
                Ok(image) => panic!("{case} exact ID should fail closed, got image {image}"),
                Err(error) => error,
            };

            assert!(
                error.to_string().contains(diagnostic),
                "{case} diagnostic should fail closed clearly, got: {error:#}"
            );
            assert_eq!(
                materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "{case} exact ID failure must not materialize"
            );
        }
    }

    #[test]
    fn legacy_vm_starting_point_build_on_miss_is_scoped_to_linux_local_backends() {
        let _log = create_test_log("legacy-vm-starting-point-runtime-scope");
        assert_eq!(
            super::supports_legacy_linux_vm_starting_points("qemu", "linux"),
            cfg!(target_os = "linux"),
            "QEMU Layer-4 launches are wired by the production daemon only on Linux"
        );
        assert_eq!(
            super::supports_legacy_linux_vm_starting_points("tart", "linux"),
            cfg!(target_os = "macos"),
            "Tart Linux Layer-4 launches are wired by the production daemon only on macOS"
        );
        assert!(
            !super::supports_legacy_linux_vm_starting_points("lima", "linux"),
            "the daemon has no production Lima VM-session launcher yet"
        );
        for orchestrator in [
            "aws-ec2",
            "gcp-compute",
            "azure-vm",
            "oci-compute",
            "hetzner-cloud",
            "digitalocean",
            "ovh-cloud",
            "openstack",
            "kube-pod",
            "kubevirt",
            "nomad-job",
        ] {
            assert!(
                !super::supports_legacy_linux_vm_starting_points(orchestrator, "linux"),
                "{orchestrator} must not be mislabeled as a local-VM artifact runtime"
            );
        }
        assert!(
            !super::supports_legacy_linux_vm_starting_points("tart", "macos"),
            "Tart macOS guests must preserve their provider default until macOS recipes exist"
        );
        assert_eq!(
            super::supports_legacy_linux_vm_starting_points("auto", "auto"),
            cfg!(target_os = "linux"),
            "auto materialization must run only where the daemon's auto local-VM launcher is Linux"
        );
        assert_eq!(
            super::supports_legacy_linux_vm_starting_points("auto", "linux"),
            cfg!(target_os = "linux"),
            "macOS auto prefers Lima for Linux guests, but the daemon does not yet route Lima sessions"
        );
    }

    #[tokio::test]
    async fn vm_auto_starting_point_uses_existing_layer4_image_without_vm_name() {
        let _log = create_test_log("vm-auto-starting-point-uses-existing-layer4-image");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Auto),
            None,
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Auto);
                Ok(Some(
                    "agent-harbor-local-vm:startingpoint-existing".to_string(),
                ))
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("auto hit must not materialize")
            },
        )
        .await
        .expect("auto should select the existing VM image");

        assert_eq!(
            image.as_deref(),
            Some("agent-harbor-local-vm:startingpoint-existing"),
            "VM auto must prefer a compatible Layer-4 local VM image"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn vm_auto_starting_point_no_match_materializes_clean_image() {
        let _log = create_test_log("vm-auto-starting-point-no-match-materializes-clean");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Auto),
            None,
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Auto);
                Ok(None)
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("agent-harbor-local-vm:startingpoint-auto-built".to_string())
            },
        )
        .await
        .expect("auto miss should materialize a clean Layer-4 VM image");

        assert_eq!(
            image.as_deref(),
            Some("agent-harbor-local-vm:startingpoint-auto-built")
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn vm_default_starting_point_no_match_materializes_clean_image() {
        let _log = create_test_log("vm-default-starting-point-no-match-materializes-clean");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_vm_starting_point_image_with(
            None,
            None,
            None,
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Auto);
                Ok(None)
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("project-local-vm:default-built".to_string())
            },
        )
        .await
        .expect("the default review path should materialize a clean Layer-4 VM image");

        assert_eq!(image.as_deref(), Some("project-local-vm:default-built"));
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn vm_auto_starting_point_stale_existing_image_materializes_replacement() {
        let _log = create_test_log("vm-auto-starting-point-stale-existing-image-materializes");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Auto),
            None,
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Auto);
                Ok(Some(
                    "agent-harbor-local-vm:startingpoint-stale-auto".to_string(),
                ))
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_missing,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("agent-harbor-local-vm:startingpoint-auto-replacement".to_string())
            },
        )
        .await
        .expect("auto stale image should materialize a replacement");

        assert_eq!(
            image.as_deref(),
            Some("agent-harbor-local-vm:startingpoint-auto-replacement")
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn vm_auto_starting_point_query_error_fails_closed() {
        let _log = create_test_log("vm-auto-starting-point-query-error-fails-closed");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let error = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Auto),
            None,
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Auto);
                anyhow::bail!("artifact database unavailable")
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("auto query error must not materialize")
            },
        )
        .await
        .expect_err("auto query errors must fail closed");

        assert!(error.to_string().contains("artifact database unavailable"));
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn vm_clean_starting_point_uses_existing_layer4_image() {
        let _log = create_test_log("vm-clean-starting-point-uses-existing-layer4-image");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Clean),
            None,
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Clean);
                Ok(Some(
                    "agent-harbor-local-vm:startingpoint-clean-existing".to_string(),
                ))
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("clean hit must not materialize")
            },
        )
        .await
        .expect("clean should select the existing VM image");

        assert_eq!(
            image.as_deref(),
            Some("agent-harbor-local-vm:startingpoint-clean-existing"),
            "VM clean must prefer a compatible Layer-4 local VM image"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn vm_clean_starting_point_no_match_materializes_temporary_vm_image() {
        let _log = create_test_log("vm-clean-starting-point-no-match-materializes");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Clean),
            None,
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Clean);
                Ok(None)
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("ah-linux-nixos-24.11-agent-harbor:startingpoint-abc123".to_string())
            },
        )
        .await
        .expect("clean VM miss should materialize");

        assert_eq!(
            image.as_deref(),
            Some("ah-linux-nixos-24.11-agent-harbor:startingpoint-abc123"),
            "VM clean misses must create temporary VMs from a materialized Layer-4 image"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn vm_clean_starting_point_stale_existing_image_materializes_replacement() {
        let _log = create_test_log("vm-clean-starting-point-stale-existing-image-materializes");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Clean),
            None,
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Clean);
                Ok(Some(
                    "agent-harbor-local-vm:startingpoint-stale-clean".to_string(),
                ))
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_missing,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("ah-linux-nixos-24.11-agent-harbor:startingpoint-replacement".to_string())
            },
        )
        .await
        .expect("clean stale image should materialize a replacement");

        assert_eq!(
            image.as_deref(),
            Some("ah-linux-nixos-24.11-agent-harbor:startingpoint-replacement"),
            "VM clean stale records must not return missing backend images"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn vm_clean_starting_point_query_error_fails_closed() {
        let _log = create_test_log("vm-clean-starting-point-query-error-fails-closed");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let error = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Clean),
            None,
            |mode| async move {
                assert_eq!(mode, StartingPointImageSelectionMode::Clean);
                anyhow::bail!("artifact database unavailable")
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("clean query error must not materialize")
            },
        )
        .await
        .expect_err("explicit clean should fail closed on artifact query errors");

        assert!(
            error.to_string().contains("artifact database unavailable"),
            "diagnostic should expose the query failure, got: {error:#}"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn vm_clean_starting_point_rejects_existing_vm_name() {
        let _log = create_test_log("vm-clean-starting-point-rejects-existing-vm-name");
        let error = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Clean),
            Some("existing-vm"),
            |_| async { anyhow::bail!("existing VM path must not query existing images") },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            || async { anyhow::bail!("existing VM path must not materialize") },
        )
        .await
        .expect_err("clean VM starting point cannot target an existing VM yet");

        assert!(
            error.to_string().contains("--vm-name 'existing-vm'"),
            "diagnostic should explain the --vm-name conflict, got: {error:#}"
        );
    }

    #[tokio::test]
    async fn vm_dirty_starting_point_rejects_existing_vm_name_before_selection() {
        let _log = create_test_log("vm-dirty-starting-point-rejects-existing-vm-name");
        let error = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Dirty),
            Some("existing-vm"),
            |_| async { anyhow::bail!("dirty with --vm-name must not query existing images") },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            || async { anyhow::bail!("dirty with --vm-name must not materialize") },
        )
        .await
        .expect_err("dirty VM starting point cannot target an existing VM yet");

        assert!(
            error.to_string().contains("--vm-name 'existing-vm'"),
            "diagnostic should explain the --vm-name conflict, got: {error:#}"
        );
    }

    #[tokio::test]
    async fn vm_specific_starting_point_uses_exact_layer4_image_without_vm_name() {
        let _log = create_test_log("vm-specific-starting-point-uses-exact-layer4-image");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Specific(
                ah_domain_types::starting_point::StartingPointId::new("sp-specific"),
            )),
            None,
            unexpected_mode_starting_point_query,
            |id| {
                assert_eq!(id, "sp-specific");
                async { Ok("agent-harbor-local-vm:startingpoint-specific".to_string()) }
            },
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("specific ID hit must not materialize")
            },
        )
        .await
        .expect("specific VM image-backed ID should resolve to its provider reference");

        assert_eq!(
            image.as_deref(),
            Some("agent-harbor-local-vm:startingpoint-specific"),
            "VM specific IDs must launch the selected provider-native image reference"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn vm_specific_starting_point_stale_image_fails_closed_without_materializing() {
        let _log = create_test_log("vm-specific-starting-point-stale-image-fails-closed");
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let error = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Specific(
                ah_domain_types::starting_point::StartingPointId::new("sp-specific"),
            )),
            None,
            unexpected_mode_starting_point_query,
            |id| {
                assert_eq!(id, "sp-specific");
                async { Ok("agent-harbor-local-vm:startingpoint-specific-stale".to_string()) }
            },
            vm_starting_point_image_missing,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("specific stale ID must not materialize")
            },
        )
        .await
        .expect_err("specific stale image should fail closed");

        assert_eq!(
            error.to_string(),
            "starting-point image artifact 'agent-harbor-local-vm:startingpoint-specific-stale' is not available in the selected runtime backend",
            "diagnostic should identify the stale immutable image and runtime boundary"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn vm_specific_starting_point_failures_do_not_materialize() {
        let _log = create_test_log("vm-specific-starting-point-failures");

        for (case, diagnostic) in [
            ("missing", "starting point 'sp-specific' was not found"),
            (
                "incompatible",
                "starting point 'sp-specific' is not compatible with the target runtime",
            ),
            (
                "non-image",
                "starting point 'sp-specific' is not an image-backed Layer-4 artifact",
            ),
            (
                "missing-ref",
                "starting point 'sp-specific' is missing a provider-native image reference",
            ),
        ] {
            let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let calls = std::sync::Arc::clone(&materialize_calls);
            let result = super::resolve_vm_starting_point_image_with(
                None,
                Some(&StartingPointMode::Specific(
                    ah_domain_types::starting_point::StartingPointId::new("sp-specific"),
                )),
                None,
                unexpected_mode_starting_point_query,
                move |id| {
                    assert_eq!(id, "sp-specific");
                    async move { anyhow::bail!("{diagnostic}") }
                },
                vm_starting_point_image_exists,
                move || async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    anyhow::bail!("specific ID failure must not materialize")
                },
            )
            .await;
            let error = match result {
                Ok(image) => panic!("{case} exact ID should fail closed, got image {image:?}"),
                Err(error) => error,
            };

            assert!(
                error.to_string().contains(diagnostic),
                "{case} diagnostic should fail closed clearly, got: {error:#}"
            );
            assert_eq!(
                materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "{case} exact ID failure must not materialize"
            );
        }
    }

    #[tokio::test]
    async fn vm_dirty_starting_point_validates_delta_through_materializer() {
        let _log = create_test_log("vm-dirty-starting-point-validates-delta-through-materializer");
        let selection_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let selections = std::sync::Arc::clone(&selection_calls);
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let image = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Dirty),
            None,
            move |_mode| async move {
                selections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(Some(
                    "agent-harbor-local-vm:commit-only-stale-dirty".to_string(),
                ))
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("agent-harbor-local-vm:exact-delta-cache-hit".to_string())
            },
        )
        .await
        .expect("dirty should validate the current delta through materialization");

        assert_eq!(
            image.as_deref(),
            Some("agent-harbor-local-vm:exact-delta-cache-hit"),
            "VM dirty must return the materializer's exact-key cache result"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "dirty VM resolution must invoke materialization exactly once"
        );
        assert_eq!(
            selection_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "dirty VM resolution must never query the commit-only artifact selector"
        );
    }

    #[tokio::test]
    async fn vm_dirty_starting_point_materializer_error_propagates() {
        let _log = create_test_log("vm-dirty-starting-point-materializer-error");
        let selection_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let selections = std::sync::Arc::clone(&selection_calls);
        let materialize_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&materialize_calls);

        let error = super::resolve_vm_starting_point_image_with(
            None,
            Some(&StartingPointMode::Dirty),
            None,
            move |_mode| async move {
                selections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(None)
            },
            unexpected_exact_starting_point_query,
            vm_starting_point_image_exists,
            move || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("current dirty VM delta materialization failed")
            },
        )
        .await
        .expect_err("dirty VM materialization errors must propagate");

        assert!(
            error.to_string().contains("current dirty VM delta materialization failed"),
            "dirty VM failure must retain the materializer diagnostic: {error:#}"
        );
        assert_eq!(
            materialize_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            selection_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "dirty VM resolution must bypass commit-only selection when materialization fails"
        );
    }

    // ---------------------------------------------------------------------------
    // VM orchestrator selection (Dev-VM-Sessions.md M1)
    // ---------------------------------------------------------------------------

    /// The `(vm_orchestrator, vm_guest_os)` pair whose legacy image-backed
    /// starting-point resolver is wired up on THIS host, or `None` where no
    /// pair is.
    ///
    /// [`supports_legacy_linux_vm_starting_points`] accepts only QEMU/auto on
    /// Linux and *explicit* Tart with a Linux guest on macOS. A test that
    /// hard-codes `("qemu", "linux")` and then asserts on a starting-point
    /// failure therefore does not merely lose coverage off Linux — it takes the
    /// unsupported-runtime early return and fails with "the selected VM runtime
    /// does not support legacy image-backed starting points" instead of the
    /// error it was written to assert. Choosing the locally supported pair keeps
    /// the SAME production path under test on every host, which is strictly
    /// better than trading a red run for a skipped one.
    ///
    /// `None` is the genuine no-runtime case (currently Windows, where the
    /// resolver supports nothing at all); callers record that through the CI
    /// skip tracker so it stays visible rather than silent.
    fn legacy_starting_point_vm_orchestrator() -> Option<(&'static str, &'static str)> {
        if cfg!(target_os = "linux") {
            Some(("qemu", "linux"))
        } else if cfg!(target_os = "macos") {
            Some(("tart", "linux"))
        } else {
            None
        }
    }

    /// Regression: [`legacy_starting_point_vm_orchestrator`] must name a pair
    /// the production predicate actually accepts.
    ///
    /// Without this, a change to `supports_legacy_linux_vm_starting_points`
    /// would silently push every test that uses the helper back onto the
    /// unsupported-runtime early return — the exact failure mode the helper
    /// exists to remove, and one that only shows up as a confusing assertion
    /// message far away from the cause.
    #[test]
    fn locally_supported_vm_orchestrator_reaches_the_legacy_starting_point_resolver() {
        match legacy_starting_point_vm_orchestrator() {
            Some((orchestrator, guest_os)) => {
                assert!(
                    supports_legacy_linux_vm_starting_points(orchestrator, guest_os),
                    "({orchestrator}, {guest_os}) must reach the legacy starting-point \
                     resolver on this platform"
                );
                assert!(
                    !legacy_linux_vm_starting_point_providers(orchestrator).is_empty(),
                    "({orchestrator}, {guest_os}) must have configured starting-point providers"
                );
            }
            // Reporting `None` is only honest if the predicate really rejects
            // every runtime here; otherwise the helper would be skipping tests
            // on a platform that can in fact run them.
            None => {
                for (orchestrator, guest_os) in
                    [("qemu", "linux"), ("auto", "linux"), ("tart", "linux")]
                {
                    assert!(
                        !supports_legacy_linux_vm_starting_points(orchestrator, guest_os),
                        "this platform was reported as having no legacy \
                         starting-point runtime, yet ({orchestrator}, {guest_os}) is accepted"
                    );
                }
            }
        }
    }

    /// Build a minimal `AgentStartArgs` for orchestrator-selection tests.
    ///
    /// We need a fully-populated value because `AgentStartArgs` has dozens of
    /// fields without `Default`. We only override the orchestrator-related
    /// fields per call; everything else is set to safe placeholders that
    /// don't affect `create_vm_orchestrator` or `validate_args`.
    fn vm_orch_test_args(
        sandbox_type: &str,
        vm_orchestrator: &str,
        vm_guest_os: &str,
    ) -> AgentStartArgs {
        AgentStartArgs {
            agent: AgentSoftware::Claude,
            account: None,
            accounts_strategy: None,
            non_interactive: false,
            branch: None,
            executor: None,
            role: None,
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            strict_output_spec: false,
            llm_api: None,
            llm_api_key: None,
            llm_api_proxy_url: None,
            working_copy: WorkingCopyMode::Isolated,
            fs_snapshots: FsSnapshotsType::Auto,
            home_isolation: HomeIsolationMode::Isolated,
            cwd: None,
            collect_output_files: Vec::new(),
            acp_agent_cmd: None,
            from_snapshot: None,
            starting_point: None,
            sandbox: sandbox_type != "local",
            sandbox_type: sandbox_type.to_string(),
            allow_network: None,
            allow_containers: None,
            allow_vms: None,
            allow_kvm: None,
            seccomp: None,
            seccomp_debug: None,
            allow_web_search: false,
            model: None,
            codex_model: None,
            copilot_model: None,
            claude_model: None,
            gemini_model: None,
            grok_model: None,
            mount_rw: vec![],
            overlay: vec![],
            prompt: Some("test".to_string()),
            agent_flags: None,
            mcp_config: None,
            task_manager_socket: None,
            session_id: None,
            task_executor: TaskExecutorEngine::Native,
            auto_answer: None,
            nodejs_interpreter: "auto".to_string(),
            vm_orchestrator: vm_orchestrator.to_string(),
            vm_guest_os: vm_guest_os.to_string(),
            vm_name: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            use_desktop_skill: false,
            with_extras: Vec::new(),
            without_extras: Vec::new(),
            role_with_extras: Vec::new(),
            role_without_extras: Vec::new(),
            ah_lib: ah_lib_loader::AhLib::default(),
            extra_mcp_servers: vec![],
            no_record: true,
            no_monitoring: false,
            no_viewer: false,
            allowed_sudo_commands: None,
            allow_dynamic_sudo: false,
            sudo_run_as: None,
            no_sudo_daemon: false,
            allow_dynamic_domains: false,
        }
    }

    // -----------------------------------------------------------------------
    // Remote Mode M1: Direct API `agent start` dispatch.
    //
    // `ah --api-base-url <url> agent start …` must create the task/session on
    // the remote server and NOT spawn a local daemon / run the local executor.
    // See `specs/Remote-Mode.md` §4 and
    // `milestones/Remote-Mode/milestones/001-m1-direct-api-base-url.milestones.org`.
    // -----------------------------------------------------------------------

    /// Serializes the tests that mutate process-global env vars
    /// (`AH_API_BASE_URL`, `AH_DAEMON_PID_FILE`) so cargo's parallel test
    /// execution cannot cross-contaminate them.
    static DIRECT_REMOTE_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// An in-process REST stub that records POST `/api/v1/tasks` hits and
    /// returns a canned [`CreateTaskResponse`]. Returns the stub base URL.
    async fn spawn_create_task_probe_server(
        hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> String {
        use std::sync::atomic::Ordering;
        let app = axum::Router::new().route(
            "/api/v1/tasks",
            axum::routing::post(move || {
                let hits = std::sync::Arc::clone(&hits);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    axum::Json(serde_json::json!({
                        "task_id": "task-remote-1",
                        "session_ids": ["sess-remote-1"],
                        "status": "queued",
                        "links": {
                            "self": "/api/v1/tasks/task-remote-1",
                            "events": "/api/v1/tasks/task-remote-1/events",
                            "logs": "/api/v1/tasks/task-remote-1/logs"
                        }
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind create-task probe stub");
        let addr = listener.local_addr().expect("create-task stub local_addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    /// `ah --api-base-url http://127.0.0.1:<port> agent start …` creates the
    /// task on that remote server (a POST landing on the `--api-base-url` host)
    /// and never spawns a local daemon or runs the local executor.
    #[tokio::test]
    async fn test_api_base_url_agent_start_dispatches_remotely() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let _guard = DIRECT_REMOTE_ENV_LOCK.lock().await;

        // Point the daemon PID file at a path that does not exist. Only the
        // local-daemon path reads (and its spawn writes) this file; asserting
        // it stays absent after dispatch proves auto-daemonization never ran.
        let pid_dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_dir.path().join("daemon.pid");
        // SAFETY: env access is serialized by `DIRECT_REMOTE_ENV_LOCK`.
        unsafe {
            std::env::set_var("AH_DAEMON_PID_FILE", &pid_file);
            std::env::remove_var("AH_API_BASE_URL");
        }

        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let base_url = spawn_create_task_probe_server(std::sync::Arc::clone(&hits)).await;

        // `main.rs` re-exports `--api-base-url` into `AH_API_BASE_URL`; mirror
        // that here so the production resolver picks the Direct API endpoint.
        // SAFETY: still under the env lock.
        unsafe {
            std::env::set_var("AH_API_BASE_URL", &base_url);
        }

        let args = vm_orch_test_args("local", "auto", "auto");

        // The dispatch decision: `run()` short-circuits to the remote server.
        assert_eq!(
            args.direct_remote_base_url(),
            Some(base_url.clone()),
            "the --api-base-url endpoint must select Direct API dispatch"
        );

        // The production dispatch creates the task on the remote server.
        let response = args
            .dispatch_direct_remote(&base_url)
            .await
            .expect("agent start must create the task on the --api-base-url server");
        assert_eq!(response.task_id, "task-remote-1");
        assert_eq!(response.session_ids, vec!["sess-remote-1".to_string()]);

        // The create request landed on the direct server exactly once.
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "the create-task request must be sent directly to the --api-base-url server"
        );

        // No daemon PID file was created → no local daemon was spawned and the
        // local/VM executor never ran.
        assert!(
            !pid_file.exists(),
            "remote agent start must bypass auto-daemonization; no daemon PID file may be written"
        );

        // SAFETY: still under the env lock.
        unsafe {
            std::env::remove_var("AH_API_BASE_URL");
            std::env::remove_var("AH_DAEMON_PID_FILE");
        }
    }

    /// The remote request faithfully carries the invocation's prompt, agent,
    /// and model; an empty prompt is refused before any network call.
    #[test]
    fn direct_remote_task_request_carries_agent_prompt_and_model() {
        let mut args = vm_orch_test_args("local", "auto", "auto");
        args.agent = AgentSoftware::Claude;
        args.prompt = Some("do the thing".to_string());
        args.claude_model = Some("opus".to_string());

        let request = args
            .build_direct_remote_task_request()
            .expect("a prompted agent start builds a remote task request");
        assert_eq!(request.prompt, "do the thing");
        assert_eq!(request.agents.len(), 1);
        assert_eq!(request.agents[0].agent.software, AgentSoftware::Claude);
        assert_eq!(request.agents[0].model, "opus");

        // A missing prompt is refused (the REST contract rejects an empty one).
        args.prompt = None;
        let err = args
            .build_direct_remote_task_request()
            .expect_err("remote agent start without a prompt must be refused");
        assert!(
            format!("{err:#}").contains("requires a prompt"),
            "error should explain the missing prompt: {err:#}"
        );
    }

    /// Direct dispatch must refuse isolation options it cannot represent before
    /// creating a task that would execute with weaker server defaults.
    #[tokio::test]
    async fn direct_remote_refuses_unrepresentable_isolation_before_task_creation() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let log = create_test_log("direct-remote-isolation");
        let _failure_log = FailureLog(log.clone());
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let base = spawn_create_task_probe_server(hits.clone()).await;
        let mut cases = Vec::new();
        for sandbox_type in ["local", "vm", "devcontainer"] {
            let mut args = vm_orch_test_args(sandbox_type, "auto", "auto");
            args.sandbox = true;
            cases.push(args);
        }
        let mut network = vm_orch_test_args("local", "auto", "auto");
        network.allow_network = Some(false);
        cases.push(network);
        let mut seccomp = vm_orch_test_args("local", "auto", "auto");
        seccomp.seccomp = Some(true);
        cases.push(seccomp);
        for (orchestrator, guest) in [("qemu", "auto"), ("auto", "linux")] {
            cases.push(vm_orch_test_args("local", orchestrator, guest));
        }
        let mut named_vm = vm_orch_test_args("local", "auto", "auto");
        named_vm.vm_name = Some("review-vm".to_string());
        cases.push(named_vm);

        let mut rejected = 0;
        for args in cases {
            let result = args.dispatch_direct_remote(&base).await;
            append_test_log(
                &log,
                &format!("sandbox={} result={result:?}", args.sandbox_type),
            );
            if let Err(error) = result {
                let message = error.to_string();
                assert!(
                    message.contains("isolation") || message.contains("execution target"),
                    "{error:#}"
                );
                rejected += 1;
            }
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "no task may be created after dropping isolation policy"
        );
        assert_eq!(rejected, 8);
    }

    /// Omitting this field lets the remote executor default to in-place writes
    /// even when the caller selected an isolated working copy.
    #[test]
    fn direct_remote_preserves_working_copy_isolation() {
        let log = create_test_log("direct-remote-working-copy");
        let _failure_log = FailureLog(log.clone());
        for (mode, wire_mode) in [
            (WorkingCopyMode::Isolated, "snapshot"),
            (WorkingCopyMode::CowOverlay, "overlay"),
            (WorkingCopyMode::Worktree, "git_worktree"),
            (WorkingCopyMode::InPlace, "in_place"),
        ] {
            let mut args = vm_orch_test_args("local", "auto", "auto");
            args.working_copy = mode;
            let request = args.build_direct_remote_task_request().unwrap();
            append_test_log(
                &log,
                &format!("mode={mode:?} wire={:?}", request.working_copy_mode),
            );
            assert_eq!(request.working_copy_mode.as_deref(), Some(wire_mode));
        }
    }

    // -----------------------------------------------------------------------
    // Execution-target guard
    //
    // `ah agent start` / `ah codex` accept `--vm-orchestrator`,
    // `--vm-guest-os`, `--vm-name` and an image-artifact `--starting-point`
    // independently of `--sandbox --sandbox-type vm`. Before the guard those
    // flags were parsed and then silently dropped, and the agent ran on the
    // host in a local sandbox while the operator believed it was confined to a
    // VM. These cells pin the refusal, pin the dispatch decision on the
    // accepted side (`execution_target()` is what `run()` branches on, so no VM
    // is booted), and pin that ordinary local selectors are NOT over-refused.
    // -----------------------------------------------------------------------

    /// Build args with explicit control over the two flags that select the
    /// execution target (`vm_orch_test_args` ties `sandbox` to `sandbox_type`).
    fn execution_target_args(
        sandbox: bool,
        sandbox_type: &str,
        vm_orchestrator: &str,
        vm_guest_os: &str,
    ) -> AgentStartArgs {
        let mut args = vm_orch_test_args(sandbox_type, vm_orchestrator, vm_guest_os);
        args.sandbox = sandbox;
        args
    }

    /// A syntactically valid Layer-4 image-artifact starting-point id, in the
    /// exact shape `StartingPointArtifact::compute_identity` mints.
    const IMAGE_ARTIFACT_STARTING_POINT_ID: &str =
        "sp-artifact-sha256-c97aba93962f6aad6afeedd30701086982c7cadd47d93e592d2b96822df337d7";

    #[test]
    fn image_artifact_starting_point_ids_are_distinguished_from_snapshot_ids() {
        let log = create_test_log("image-artifact-starting-point-id-shape");
        let _failure_log = FailureLog(log.clone());

        assert!(is_image_artifact_starting_point_id(
            IMAGE_ARTIFACT_STARTING_POINT_ID
        ));
        // Filesystem-snapshot starting points carry provider-generated ids and
        // must stay usable on the host-local path.
        assert!(!is_image_artifact_starting_point_id("sp-host-19af3c-7"));
        assert!(!is_image_artifact_starting_point_id("sp-7"));
        assert!(!is_image_artifact_starting_point_id("clean"));
        // Right prefix, wrong digest length / alphabet: not an artifact id.
        assert!(!is_image_artifact_starting_point_id(
            "sp-artifact-sha256-abc"
        ));
        assert!(!is_image_artifact_starting_point_id(
            "sp-artifact-sha256-zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"
        ));

        append_test_log(&log, "artifact ids separated from snapshot ids");
    }

    #[test]
    fn vm_selectors_with_local_sandbox_target_are_refused_before_launch() {
        let log = create_test_log("vm-selectors-refused-on-local-target");
        let _failure_log = FailureLog(log.clone());

        let mut args = execution_target_args(true, "local", "qemu", "linux");
        args.vm_name = Some("ah-dev-vm".to_string());

        // Pinning the dispatch decision: `run()` branches on this value, and it
        // is not the VM branch.
        assert_eq!(args.execution_target(), ExecutionTarget::LocalSandbox);

        let error = args
            .validate_args()
            .expect_err("a VM-only selector on a host-local target must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("--vm-orchestrator qemu"), "{message}");
        assert!(message.contains("--vm-guest-os linux"), "{message}");
        assert!(message.contains("--vm-name ah-dev-vm"), "{message}");
        assert!(
            message.contains("require a VM execution target"),
            "{message}"
        );
        assert!(
            message.contains("the host-local sandbox (--sandbox-type local)"),
            "{message}"
        );
        assert!(message.contains("--sandbox-type vm"), "{message}");

        append_test_log(&log, "local target refused the VM selectors");
    }

    #[test]
    fn vm_selectors_without_any_sandbox_are_refused_before_launch() {
        let log = create_test_log("vm-selectors-refused-on-host-target");
        let _failure_log = FailureLog(log.clone());

        let args = execution_target_args(false, "local", "qemu", "auto");
        assert_eq!(args.execution_target(), ExecutionTarget::Host);

        let error = args
            .validate_args()
            .expect_err("a VM-only selector with no sandbox must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("--vm-orchestrator qemu"), "{message}");
        assert!(
            message.contains("the host itself (no sandbox is enabled)"),
            "{message}"
        );
        assert!(
            message.contains("Enable the sandbox and pass --sandbox-type vm"),
            "{message}"
        );

        append_test_log(&log, "no-sandbox target refused the VM selectors");
    }

    #[test]
    fn vm_selectors_with_devcontainer_target_are_refused_before_launch() {
        let log = create_test_log("vm-selectors-refused-on-devcontainer-target");
        let _failure_log = FailureLog(log.clone());

        let args = execution_target_args(true, "devcontainer", "qemu", "auto");
        assert_eq!(args.execution_target(), ExecutionTarget::Devcontainer);

        let error = args
            .validate_args()
            .expect_err("a VM-only selector on a devcontainer target must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("--vm-orchestrator qemu"), "{message}");
        assert!(
            message.contains("a devcontainer executor (--sandbox-type devcontainer)"),
            "{message}"
        );
        assert!(message.contains("--sandbox-type vm"), "{message}");

        append_test_log(&log, "devcontainer target refused the VM-only selector");
    }

    #[test]
    fn vm_selectors_with_vm_target_are_accepted_and_dispatch_to_the_vm() {
        let log = create_test_log("vm-selectors-accepted-on-vm-target");
        let _failure_log = FailureLog(log.clone());

        let mut args = execution_target_args(true, "vm", "qemu", "linux");
        args.vm_name = Some("ah-dev-vm".to_string());

        args.validate_args().expect("a VM selector on a VM target must be accepted");
        // The accepted side asserts the dispatch decision rather than booting a
        // VM: `run()` takes its VM branch on exactly this value.
        assert_eq!(args.execution_target(), ExecutionTarget::Vm);

        append_test_log(
            &log,
            "VM target accepted the VM selectors and dispatches to run_in_vm",
        );
    }

    #[test]
    fn image_artifact_starting_point_with_local_target_is_refused_before_launch() {
        let log = create_test_log("image-artifact-starting-point-refused-on-local-target");
        let _failure_log = FailureLog(log.clone());

        let mut args = execution_target_args(true, "local", "auto", "auto");
        args.starting_point = Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new(IMAGE_ARTIFACT_STARTING_POINT_ID),
        ));

        let error = args
            .validate_args()
            .expect_err("an image-artifact starting point on a host-local target must be refused");
        let message = format!("{error:#}");
        assert!(
            message.contains(&format!(
                "--starting-point {IMAGE_ARTIFACT_STARTING_POINT_ID}"
            )),
            "{message}"
        );
        assert!(
            message.contains("requires a VM or devcontainer execution target"),
            "{message}"
        );
        assert!(
            message.contains("--sandbox-type vm (or --sandbox-type devcontainer)"),
            "{message}"
        );

        append_test_log(
            &log,
            "image-artifact starting point refused on local target",
        );
    }

    #[test]
    fn image_artifact_starting_point_is_accepted_by_both_image_backed_targets() {
        let log = create_test_log("image-artifact-starting-point-accepted-on-image-targets");
        let _failure_log = FailureLog(log.clone());

        for (sandbox_type, expected) in [
            ("vm", ExecutionTarget::Vm),
            ("devcontainer", ExecutionTarget::Devcontainer),
        ] {
            let mut args = execution_target_args(true, sandbox_type, "auto", "auto");
            args.starting_point = Some(StartingPointMode::Specific(
                ah_domain_types::starting_point::StartingPointId::new(
                    IMAGE_ARTIFACT_STARTING_POINT_ID,
                ),
            ));
            args.validate_args()
                .unwrap_or_else(|error| panic!("{sandbox_type} must accept it: {error:#}"));
            assert_eq!(args.execution_target(), expected);
        }

        append_test_log(
            &log,
            "image-artifact starting point accepted by vm and devcontainer",
        );
    }

    /// The over-refusal guard: `--starting-point` MODE values drive host-local
    /// workspace provisioning (`resolve_starting_point_record` in
    /// `agent/workspace.rs` handles `auto`/`clean`/`dirty`), so they must keep
    /// working on a host-local target.
    #[test]
    fn starting_point_modes_and_snapshot_ids_stay_accepted_on_local_targets() {
        let log = create_test_log("starting-point-modes-accepted-on-local-target");
        let _failure_log = FailureLog(log.clone());

        for mode in [
            StartingPointMode::Auto,
            StartingPointMode::Clean,
            StartingPointMode::Dirty,
            StartingPointMode::Specific(ah_domain_types::starting_point::StartingPointId::new(
                "sp-host-19af3c-7",
            )),
        ] {
            let mut args = execution_target_args(true, "local", "auto", "auto");
            args.starting_point = Some(mode.clone());
            args.validate_args()
                .unwrap_or_else(|error| panic!("{mode:?} must stay accepted locally: {error:#}"));
            assert_eq!(args.execution_target(), ExecutionTarget::LocalSandbox);
        }

        append_test_log(&log, "MODE selectors and snapshot ids not over-refused");
    }

    #[test]
    fn non_local_sandbox_type_without_a_sandbox_is_refused_before_launch() {
        let log = create_test_log("non-local-sandbox-type-without-sandbox-refused");
        let _failure_log = FailureLog(log.clone());

        let args = execution_target_args(false, "vm", "auto", "auto");
        assert_eq!(args.execution_target(), ExecutionTarget::Host);

        let error = args
            .validate_args()
            .expect_err("--sandbox-type vm without --sandbox must be refused");
        let message = format!("{error:#}");
        assert!(
            message.contains("--sandbox-type vm selects a non-local execution target"),
            "{message}"
        );
        assert!(
            message.contains("the agent would run directly on the host"),
            "{message}"
        );

        append_test_log(&log, "unsandboxed non-local sandbox type refused");
    }

    #[tokio::test]
    #[serial_test::serial(review_credential_env)]
    async fn projected_credential_storage_resolves_across_private_ah_home() {
        let log = create_test_log("projected-credential-storage-override");
        let projection_root = tempfile::tempdir().expect("projection root");
        let private_ah_home = tempfile::tempdir().expect("private AH_HOME");
        let storage_path = projection_root.path().join("credentials");
        let mut projected_config = ah_credentials::CredentialsConfig::default()
            .with_base_config_dir(projection_root.path().to_path_buf());
        projected_config.storage_path = Some(storage_path.clone());

        let mut account =
            ah_credentials::Account::new("review-selected".to_string(), AgentSoftware::Claude);
        account.add_alias("review-selected-alias".to_string());
        let mut registry = ah_credentials::types::AccountRegistry::new();
        registry.add_account(account.clone());
        ah_credentials::storage::save_registry(&projected_config, &registry)
            .await
            .expect("save projected registry");
        ah_credentials::storage::write_credential_file(
            &projected_config,
            &account.name,
            &account.agent,
            account.encrypted,
            br#"{"claudeAiOauth":{"accessToken":"projected-marker"}}"#,
        )
        .await
        .expect("write projected credential");

        let _ah_home = EnvVarGuard::set_path("AH_HOME", private_ah_home.path());
        let _storage_override =
            EnvVarGuard::set_path(CREDENTIALS_STORAGE_OVERRIDE_ENV, &storage_path);
        let mut args = vm_orch_test_args("local", "auto", "auto");
        args.account = Some("review-selected-alias".to_string());
        args.non_interactive = true;

        let loaded_config = args.load_credentials_config().unwrap_or_else(|error| {
            panic!(
                "load projected config failed: {error:#}; test log: {} ({} bytes)",
                log.display(),
                fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
            )
        });
        assert_eq!(
            loaded_config.storage_path.as_deref(),
            Some(storage_path.as_path()),
            "internal storage override must win over private AH_HOME; test log: {}",
            log.display()
        );

        let resolved = args.resolve_credentials().await.unwrap_or_else(|error| {
            panic!(
                "resolve projected account failed: {error:#}; test log: {} ({} bytes)",
                log.display(),
                fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
            )
        });
        match resolved {
            ResolvedCredentials::Account(resolved_account) => {
                assert_eq!(resolved_account.name, account.name);
                assert_eq!(resolved_account.aliases, account.aliases);
            }
            ResolvedCredentials::EnvironmentFallback => panic!(
                "projected explicit account must not fall back to ambient credentials; test log: {}",
                log.display()
            ),
        }

        let current = StoredAccountCredentialMaterial {
            credentials: serde_json::json!({"claudeAiOauth": {"accessToken": "projected-marker"}}),
            origin: StoredAccountCredentialOrigin::Registry,
            credential_path: ah_credentials::storage::credential_file_path(
                &loaded_config,
                &account.name,
                &account.agent,
                account.encrypted,
            )
            .expect("projected credential path"),
        };
        assert!(
            args.read_external_host_credentials_if_fresher(&loaded_config, &account, &current,)
                .await
                .expect("projected store should suppress external refresh")
                .is_none(),
            "a staged account must remain authoritative over native host files; test log: {}",
            log.display()
        );
    }

    #[test]
    fn remote_sandboxes_skip_host_workspace_preparation() {
        let vm = vm_orch_test_args("vm", "qemu", "linux");
        assert!(
            vm.skips_host_workspace_prep_for_remote_sandbox(),
            "VM sandbox cwd and starting point resolution happen in the guest"
        );

        let devcontainer = vm_orch_test_args("devcontainer", "auto", "linux");
        assert!(
            devcontainer.skips_host_workspace_prep_for_remote_sandbox(),
            "devcontainer sandbox cwd and starting point resolution happen in the container"
        );

        let local = vm_orch_test_args("local", "auto", "auto");
        assert!(
            !local.skips_host_workspace_prep_for_remote_sandbox(),
            "local sandbox should keep using host-side workspace preparation"
        );
    }

    #[test]
    fn devcontainer_lr2_fallback_fails_before_vm_provisioning() {
        let args = vm_orch_test_args("devcontainer", "devcontainer", "linux");

        let error = args
            .validate_lr2_fallback_supported()
            .expect_err("devcontainer launches require the daemon REST route");

        let message = error.to_string();
        assert!(
            message.contains("/api/v1/vm-sessions/launch")
                && message.contains("cannot boot devcontainers")
                && !message.contains("vm_provisioning supports"),
            "diagnostic should explain the missing daemon route without falling into VM-only provisioning, got: {message}"
        );
    }

    #[test]
    fn qemu_lr2_fallback_fails_before_vm_provisioning() {
        let args = vm_orch_test_args("vm", "qemu", "linux");

        let error = args
            .validate_lr2_fallback_supported()
            .expect_err("qemu launches require the daemon REST route");

        let message = error.to_string();
        assert!(
            message.contains("/api/v1/vm-sessions/launch")
                && message.contains("cannot boot this VM backend")
                && !message.contains("vm_provisioning supports"),
            "diagnostic should explain the missing daemon route without falling into stale VM provisioning, got: {message}"
        );
    }

    #[test]
    fn qemu_vm_orchestrator_is_not_hardcoded_as_unimplemented() {
        let args = vm_orch_test_args("vm", "qemu", "linux");

        match args.create_vm_orchestrator() {
            Ok(orch) => assert_eq!(orch.id(), "qemu"),
            Err(error) => {
                let message = error.to_string();
                assert!(
                    message.contains("QEMU orchestrator not available"),
                    "explicit qemu should report availability issues, not a hardcoded not-implemented gate; got: {message}"
                );
                assert!(
                    !message.contains("not yet implemented"),
                    "explicit qemu must not be rejected as unimplemented; got: {message}"
                );
            }
        }
    }

    /// `--vm-orchestrator gosti` selects the gosti `vm-harness` binding in the
    /// in-process `create_vm_orchestrator` path. Construction is infallible
    /// (per-host readiness is a runtime `NotAvailable`, not a construction
    /// failure), so this always resolves to the gosti orchestrator.
    #[test]
    fn gosti_vm_orchestrator_selects_the_gosti_binding() {
        let args = vm_orch_test_args("vm", "gosti", "linux");

        let orch = args
            .create_vm_orchestrator()
            .expect("gosti orchestrator construction is infallible");
        assert_eq!(
            orch.id(),
            "gosti",
            "--vm-orchestrator gosti must resolve to the gosti binding"
        );
    }

    /// The default sandbox VM backend is unchanged: an unset selection resolves
    /// to QEMU on Linux, never gosti. `create_vm_orchestrator` for the default
    /// `auto`/`qemu` tokens never yields a gosti orchestrator.
    #[test]
    fn default_vm_orchestrator_is_not_gosti() {
        for token in ["qemu", "auto"] {
            let args = vm_orch_test_args("vm", token, "linux");
            if let Ok(orch) = args.create_vm_orchestrator() {
                assert_ne!(
                    orch.id(),
                    "gosti",
                    "default token '{token}' must never resolve to gosti; gosti is opt-in only"
                );
            }
        }
    }

    /// gosti must NOT claim the legacy Linux VM starting-point path — that stays
    /// the QEMU/Tart contract. A regression here would wrongly route gosti
    /// sessions through the legacy provisioning gate.
    #[test]
    fn gosti_does_not_support_legacy_linux_vm_starting_points() {
        for guest in ["linux", "auto", "macos"] {
            assert!(
                !super::supports_legacy_linux_vm_starting_points("gosti", guest),
                "gosti must report no legacy Linux VM starting-point support (guest={guest})"
            );
        }
    }

    #[test]
    fn temporary_vm_cleanup_watchdog_args_target_hidden_vm_command() {
        let vm_id = "ah-agent-temporary-123".to_string();
        let args = temporary_vm_cleanup_watchdog_args(&vm_id, "qemu", 12345);
        let args: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();

        assert_eq!(
            args,
            vec![
                OsStr::new("vm"),
                OsStr::new("--orchestrator"),
                OsStr::new("qemu"),
                OsStr::new("cleanup-watchdog"),
                OsStr::new("ah-agent-temporary-123"),
                OsStr::new("--parent-pid"),
                OsStr::new("12345"),
            ],
            "temporary VM sessions must spawn the cleanup watchdog with the owning parent pid"
        );
    }

    #[test]
    fn collect_output_file_wire_path_rejects_workspace_escape() {
        let _log = create_test_log("collect-output-file-path-validation");

        assert_eq!(
            AgentStartArgs::collect_output_file_wire_path(Path::new("target/report.json"))
                .expect("valid relative path"),
            "target/report.json"
        );

        for path in [
            "",
            "/tmp/report.json",
            "../report.json",
            "target/../../report.json",
        ] {
            assert!(
                AgentStartArgs::collect_output_file_wire_path(Path::new(path)).is_err(),
                "path should be rejected: {path}"
            );
        }
    }

    #[tokio::test]
    async fn persist_collected_output_files_writes_under_cwd() {
        use base64::Engine as _;

        let _log = create_test_log("persist-collected-output-files");
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut args = vm_orch_test_args("devcontainer", "devcontainer", "linux");
        args.cwd = Some(tmp.path().to_path_buf());

        let output = AgentOutputFile {
            path: "target/ah-review/report.json".to_string(),
            content_base64: base64::engine::general_purpose::STANDARD
                .encode(br#"{"reviewer":"security","findings":[]}"#),
            error: None,
        };

        args.persist_collected_output_files(&[output])
            .await
            .expect("persist collected output");

        let written = std::fs::read_to_string(tmp.path().join("target/ah-review/report.json"))
            .expect("read persisted output");
        assert_eq!(written, r#"{"reviewer":"security","findings":[]}"#);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn persist_collected_output_files_refuses_symlinked_leaf() {
        use base64::Engine as _;

        let _log = create_test_log("persist-collected-output-file-symlink-leaf");
        let tmp = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside tempdir");
        let outside_report = outside.path().join("report.json");
        std::fs::write(&outside_report, "outside").expect("write outside report");
        std::fs::create_dir_all(tmp.path().join("target/ah-review")).expect("create parent");
        std::os::unix::fs::symlink(
            &outside_report,
            tmp.path().join("target/ah-review/report.json"),
        )
        .expect("create symlinked report");

        let mut args = vm_orch_test_args("devcontainer", "devcontainer", "linux");
        args.cwd = Some(tmp.path().to_path_buf());
        let output = AgentOutputFile {
            path: "target/ah-review/report.json".to_string(),
            content_base64: base64::engine::general_purpose::STANDARD.encode(b"host overwrite"),
            error: None,
        };

        let err = args
            .persist_collected_output_files(&[output])
            .await
            .expect_err("symlinked output target must be rejected");

        assert!(
            err.to_string().contains("symlinked collected output"),
            "unexpected error: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&outside_report).expect("read outside report"),
            "outside",
            "collected output must not follow a workspace symlink into host files"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn persist_collected_output_files_refuses_symlinked_parent() {
        use base64::Engine as _;

        let _log = create_test_log("persist-collected-output-file-symlink-parent");
        let tmp = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside tempdir");
        std::fs::create_dir_all(tmp.path().join("target")).expect("create target");
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("target/ah-review"))
            .expect("create symlinked parent");

        let mut args = vm_orch_test_args("devcontainer", "devcontainer", "linux");
        args.cwd = Some(tmp.path().to_path_buf());
        let output = AgentOutputFile {
            path: "target/ah-review/report.json".to_string(),
            content_base64: base64::engine::general_purpose::STANDARD.encode(b"host overwrite"),
            error: None,
        };

        let err = args
            .persist_collected_output_files(&[output])
            .await
            .expect_err("symlinked output parent must be rejected");

        assert!(
            err.to_string().contains("symlinked directory '")
                || err.to_string().contains("non-directory '"),
            "unexpected error: {err:#}"
        );
        assert!(
            !outside.path().join("report.json").exists(),
            "collected output must not follow a workspace directory symlink into host files"
        );
    }

    #[tokio::test]
    async fn vm_session_error_response_still_persists_collected_output_files() {
        use base64::Engine as _;

        let _log = create_test_log("persist-vm-session-error-output-files");
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut args = vm_orch_test_args("vm", "qemu", "linux");
        args.cwd = Some(tmp.path().to_path_buf());

        let response = vm_provisioning::VmSessionLaunchRestResponse {
            session_id: "vm-session-review".to_string(),
            executor_id: "review-vm".to_string(),
            status: "error".to_string(),
            bootstrap_jti: "review-jti".to_string(),
            detail: "transport closed after agent finished".to_string(),
            exit_code: None,
            stdout: None,
            stderr: None,
            output_files: vec![AgentOutputFile {
                path: "target/ah-review/report.json".to_string(),
                content_base64: base64::engine::general_purpose::STANDARD
                    .encode(br#"{"verdict":"pass","blocking_issues":[]}"#),
                error: None,
            }],
        };

        args.persist_vm_session_launch_output_files(&response)
            .await
            .expect("persist collected output from launch response");

        let written = std::fs::read_to_string(tmp.path().join("target/ah-review/report.json"))
            .expect("read persisted output");
        assert_eq!(written, r#"{"verdict":"pass","blocking_issues":[]}"#);
    }

    #[test]
    fn remote_vm_session_launch_omits_host_cwd() {
        let host_cwd = PathBuf::from("/home/user/agent-harbor");

        let mut vm = vm_orch_test_args("vm", "qemu", "linux");
        vm.cwd = Some(host_cwd.clone());
        assert_eq!(
            vm.cwd_for_vm_session_rest_with_sources(None, None),
            None,
            "VM launches must not send host filesystem paths to the guest"
        );
        assert_eq!(
            vm.cwd_for_vm_session_rest_with_sources(Some("/home/agent/agent-harbor"), None)
                .as_deref(),
            Some("/home/agent/agent-harbor"),
            "VM launches can use an explicit guest cwd without leaking the host path"
        );

        let mut devcontainer = vm_orch_test_args("devcontainer", "auto", "linux");
        devcontainer.cwd = Some(host_cwd.clone());
        assert_eq!(
            devcontainer.cwd_for_vm_session_rest_with_sources(None, None),
            None,
            "devcontainer launches must not fall back to host filesystem paths"
        );
        assert_eq!(
            devcontainer
                .cwd_for_vm_session_rest_with_sources(None, Some("/home/agent/agent-harbor"))
                .as_deref(),
            Some("/home/agent/agent-harbor"),
            "devcontainer launches can use the image's guest WORKDIR"
        );
        assert_eq!(
            devcontainer
                .cwd_for_vm_session_rest_with_sources(
                    Some("/workspace/from-recipe"),
                    Some("/home/agent/agent-harbor")
                )
                .as_deref(),
            Some("/workspace/from-recipe"),
            "an explicit guest cwd override takes precedence over image metadata"
        );

        let mut local = vm_orch_test_args("local", "auto", "auto");
        local.cwd = Some(host_cwd.clone());
        assert_eq!(
            local.cwd_for_vm_session_rest_with_sources(None, None).as_deref(),
            Some(host_cwd.to_str().expect("utf8 cwd")),
            "local launches keep the host cwd"
        );
    }

    #[test]
    fn vm_recipe_guest_workdir_uses_project_build_root_without_host_path() {
        let root = tempfile::tempdir().expect("temp project root");
        let ah_dir = root.path().join(".ah");
        std::fs::create_dir_all(&ah_dir).expect("create .ah");
        std::fs::write(
            ah_dir.join("vm-recipe-linux.toml"),
            r#"
[recipe]
name = "demo"
description = "demo linux vm"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "vm"
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"
user = "agent"

[stage.env]
AH_PROJECT_BUILD_ROOT = "/home/agent/demo"

[output]
tags = ["latest"]
"#,
        )
        .expect("write recipe");

        let mut vm = vm_orch_test_args("vm", "qemu", "linux");
        vm.cwd = Some(PathBuf::from("/Users/example/agent-harbor"));

        let guest_workdir = vm.vm_recipe_guest_workdir(root.path());
        assert_eq!(guest_workdir.as_deref(), Some("/home/agent/demo"));
        assert_eq!(
            vm.cwd_for_vm_session_rest_with_sources(None, guest_workdir.as_deref())
                .as_deref(),
            Some("/home/agent/demo"),
            "recipe-backed VM sessions should send the recipe's guest build root, not the host cwd"
        );
    }

    #[test]
    fn vm_session_runtime_env_uses_project_recipe_output_env() {
        let root = tempfile::tempdir().expect("temp project root");
        let ah_dir = root.path().join(".ah");
        std::fs::create_dir_all(&ah_dir).expect("create .ah");
        std::fs::write(
            ah_dir.join("vm-recipe-linux.toml"),
            r#"
[recipe]
name = "demo"
description = "demo linux vm"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "vm"
image = "ah-linux-nixos-base"
family = "linux-nixos-24.11"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"
user = "agent"

[output]
tags = ["latest"]

[output.env]
AH_NIX_DEVSHELL = "ci"
AH_AGENT_NIX_DEVELOP = "always"
"#,
        )
        .expect("write recipe");

        let vm = vm_orch_test_args("vm", "qemu", "linux");
        let env = vm.vm_session_runtime_env(root.path());

        assert_eq!(env.get("AH_NIX_DEVSHELL").map(String::as_str), Some("ci"));
        assert_eq!(
            env.get("AH_AGENT_NIX_DEVELOP").map(String::as_str),
            Some("always")
        );
    }

    #[test]
    fn devcontainer_session_runtime_env_uses_project_recipe_output_env() {
        let root = tempfile::tempdir().expect("temp project root");
        let ah_dir = root.path().join(".ah");
        std::fs::create_dir_all(&ah_dir).expect("create .ah");
        std::fs::write(
            ah_dir.join("devcontainer-recipe.toml"),
            r#"
[recipe]
name = "demo"
description = "demo linux devcontainer"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
image = "agent-harbor-agents-base-nixos:latest"
family = "linux-nixos-24.11"
flavor = "nixos"

[[stage]]
name = "bootstrap"
script = "bootstrap.sh"
user = "agent"

[output]
tags = ["latest"]

[output.env]
AH_NIX_DEVSHELL = "ci"
AH_AGENT_NIX_DEVELOP = "always"
"#,
        )
        .expect("write recipe");

        let devcontainer = vm_orch_test_args("devcontainer", "devcontainer", "linux");
        let env = devcontainer.vm_session_runtime_env(root.path());

        assert_eq!(env.get("AH_NIX_DEVSHELL").map(String::as_str), Some("ci"));
        assert_eq!(
            env.get("AH_AGENT_NIX_DEVELOP").map(String::as_str),
            Some("always")
        );
    }

    /// Probe the host for a `tart` binary on PATH. Used to decide whether to
    /// expect a successful Tart construction or an error from
    /// `create_vm_orchestrator`.
    fn host_has_tart() -> bool {
        std::process::Command::new("tart")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Probe the host for a `limactl` binary on PATH.
    #[allow(dead_code)] // platform-gated helper; gating conditions evolve
    fn host_has_lima() -> bool {
        std::process::Command::new("limactl")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Probe the host through the production QEMU/KVM availability contract.
    #[allow(dead_code)] // platform-gated helper; gating conditions evolve
    fn host_has_qemu_kvm() -> bool {
        ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::new()
            .is_ok_and(|orchestrator| orchestrator.is_available())
    }

    /// `--vm-orchestrator` validation accepts the new `tart` value and
    /// rejects unknown ones.
    #[test]
    fn test_vm_orchestrator_validate_accepts_tart() {
        let args = vm_orch_test_args("vm", "tart", "auto");
        args.validate_args()
            .expect("--vm-orchestrator tart must be accepted by validate_args");

        let args = vm_orch_test_args("vm", "lima", "auto");
        args.validate_args().expect("--vm-orchestrator lima must still be accepted");

        let args = vm_orch_test_args("vm", "auto", "auto");
        args.validate_args().expect("--vm-orchestrator auto must still be accepted");

        // SC13/SC14: cloud + Kubernetes/Nomad adapters are now accepted
        // (they are constructed in create_vm_orchestrator).
        for orch in [
            "aws-ec2",
            "gcp-compute",
            "azure-vm",
            "oci-compute",
            "hetzner-cloud",
            "digitalocean",
            "ovh-cloud",
            "openstack",
            "kube-pod",
            "kubevirt",
            "nomad-job",
        ] {
            let args = vm_orch_test_args("vm", orch, "auto");
            args.validate_args()
                .unwrap_or_else(|e| panic!("--vm-orchestrator {orch} must be accepted: {e}"));
        }

        let args = vm_orch_test_args("vm", "definitely-not-a-backend", "auto");
        let err = args
            .validate_args()
            .expect_err("unknown --vm-orchestrator value must be rejected");
        let msg = err.to_string();
        assert!(
            msg.contains("Unsupported --vm-orchestrator"),
            "unexpected error message: {msg}"
        );
        assert!(
            msg.contains("tart"),
            "rejection message must advertise tart as a supported value: {msg}"
        );
    }

    /// `--vm-guest-os` validation accepts `auto`, `macos`, `linux` and rejects
    /// anything else.
    #[test]
    fn test_vm_guest_os_validate_accepts_supported_values() {
        for guest in ["auto", "macos", "linux"] {
            let args = vm_orch_test_args("vm", "tart", guest);
            args.validate_args().unwrap_or_else(|e| {
                panic!("--vm-guest-os {guest} must be accepted: {e}");
            });
        }

        let args = vm_orch_test_args("vm", "tart", "freebsd");
        let err = args.validate_args().expect_err("unknown --vm-guest-os value must be rejected");
        assert!(
            err.to_string().contains("Unsupported --vm-guest-os"),
            "unexpected error: {err}"
        );
    }

    /// Explicit `--vm-orchestrator tart`: when Tart is installed the
    /// orchestrator must be returned with a `tart-*` id; when Tart is not
    /// installed the call must fail with a Tart-specific error message. No
    /// other outcome is permitted.
    #[test]
    fn test_create_vm_orchestrator_explicit_tart_macos_guest() {
        let args = vm_orch_test_args("vm", "tart", "macos");
        let result = args.create_vm_orchestrator();
        if host_has_tart() {
            match result {
                Ok(orch) => {
                    assert_eq!(
                        orch.id(),
                        "tart-macos",
                        "--vm-orchestrator tart --vm-guest-os macos must select the \
                         macOS-guest Tart variant"
                    );
                }
                Err(e) => panic!(
                    "create_vm_orchestrator must succeed when --vm-orchestrator tart \
                     is requested and `tart` is on PATH: {}",
                    e
                ),
            }
        } else {
            match result {
                Err(e) => {
                    let msg = e.to_string();
                    assert!(
                        msg.contains("Tart"),
                        "error must mention Tart so the user knows what is missing: {msg}"
                    );
                }
                Ok(orch) => panic!(
                    "create_vm_orchestrator must fail when --vm-orchestrator tart \
                     is requested but `tart` is not on PATH; got orchestrator id={}",
                    orch.id()
                ),
            }
        }
    }

    /// Explicit `--vm-orchestrator tart --vm-guest-os linux`: must produce the
    /// Linux-ARM Tart variant when Tart is installed.
    #[test]
    fn test_create_vm_orchestrator_explicit_tart_linux_guest() {
        let args = vm_orch_test_args("vm", "tart", "linux");
        let result = args.create_vm_orchestrator();
        if host_has_tart() {
            match result {
                Ok(orch) => {
                    assert_eq!(
                        orch.id(),
                        "tart-linux-arm",
                        "--vm-orchestrator tart --vm-guest-os linux must select the \
                         Linux-ARM Tart variant"
                    );
                }
                Err(e) => panic!(
                    "create_vm_orchestrator must succeed when --vm-orchestrator tart \
                     + --vm-guest-os linux are requested and `tart` is on PATH: {}",
                    e
                ),
            }
        } else {
            match result {
                Err(e) => {
                    let msg = e.to_string();
                    assert!(msg.contains("Tart"), "error must mention Tart: {msg}");
                }
                Ok(orch) => panic!(
                    "create_vm_orchestrator must fail when `tart` is not on PATH; \
                     got orchestrator id={}",
                    orch.id()
                ),
            }
        }
    }

    /// `--vm-orchestrator auto`: on macOS hosts with Tart available, the
    /// macOS-guest auto path must prefer Tart over Lima (Dev-VM-Sessions.md
    /// M1 — the only orchestrator that supports a macOS guest today). On
    /// non-macOS hosts Tart's `is_available()` is always false; auto is
    /// expected to fall through to other backends, so we instead assert
    /// "if a tart-* orchestrator was returned, then we're on macOS with
    /// tart available" — i.e. Tart is never returned where it shouldn't be.
    #[test]
    fn test_create_vm_orchestrator_auto_prefers_tart_for_macos_guest() {
        let args = vm_orch_test_args("vm", "auto", "macos");
        let result = args.create_vm_orchestrator();

        #[cfg(target_os = "macos")]
        {
            if host_has_tart() {
                // sshpass is also required for `is_available()` to return
                // true; without it Tart's auto-detect probe declines and we
                // fall back to Lima. So the assertion is:
                //   - if both tart + sshpass present → must select tart
                //   - else if lima present → must select lima
                //   - else → must error (no backend available)
                let sshpass_ok = std::process::Command::new("sshpass")
                    .arg("-V")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok();
                if sshpass_ok {
                    match result {
                        Ok(orch) => {
                            assert!(
                                orch.id().starts_with("tart"),
                                "auto + macOS guest on macOS must prefer Tart over \
                                 Lima when Tart is available; got id={}",
                                orch.id()
                            );
                        }
                        Err(e) => panic!(
                            "auto + macOS guest on macOS with tart+sshpass must \
                             succeed: {}",
                            e
                        ),
                    }
                } else if host_has_lima() {
                    // Tart's `is_available()` will return false without
                    // sshpass; auto must fall back to Lima.
                    match result {
                        Ok(orch) => {
                            assert_eq!(
                                orch.id(),
                                "lima",
                                "fallback must be Lima; got id={}",
                                orch.id()
                            );
                        }
                        Err(e) => panic!(
                            "auto on macOS must fall back to Lima when Tart is \
                             not fully available (sshpass missing): {}",
                            e
                        ),
                    }
                }
            } else if host_has_lima() {
                match result {
                    Ok(orch) => {
                        assert_eq!(
                            orch.id(),
                            "lima",
                            "without Tart the fallback must be Lima; got id={}",
                            orch.id()
                        );
                    }
                    Err(e) => panic!(
                        "auto on macOS without Tart must succeed when Lima is \
                         installed (fallback path): {}",
                        e
                    ),
                }
            } else {
                // Neither orchestrator is installed — auto must report so.
                match result {
                    Err(e) => {
                        let msg = e.to_string();
                        assert!(
                            msg.contains("no VM orchestrator available"),
                            "unexpected error: {msg}"
                        );
                    }
                    Ok(orch) => panic!(
                        "auto must fail when no VM orchestrator is installed; \
                         got orchestrator id={}",
                        orch.id()
                    ),
                }
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            // On non-macOS hosts neither Tart nor Lima is available; auto
            // must surface the "no VM orchestrator" error.
            match result {
                Err(e) => {
                    let msg = e.to_string();
                    assert!(
                        msg.contains("no VM orchestrator available"),
                        "unexpected error: {msg}"
                    );
                }
                Ok(orch) => panic!(
                    "auto must fail off-macOS where no backend is wired in; \
                     got orchestrator id={}",
                    orch.id()
                ),
            }
        }
    }

    /// `--vm-orchestrator auto --vm-guest-os linux` on macOS must continue to
    /// pick Lima first (per the spec's "Lima still wins for Linux guests on
    /// macOS hosts" caveat), only falling through to Tart's Linux-ARM
    /// variant if Lima is absent.
    #[test]
    fn test_create_vm_orchestrator_auto_prefers_lima_for_linux_guest_on_macos() {
        let args = vm_orch_test_args("vm", "auto", "linux");
        let result = args.create_vm_orchestrator();

        #[cfg(target_os = "macos")]
        {
            if host_has_lima() {
                match result {
                    Ok(orch) => {
                        assert_eq!(
                            orch.id(),
                            "lima",
                            "auto + linux guest on macOS must prefer Lima; got id={}",
                            orch.id()
                        );
                    }
                    Err(e) => panic!(
                        "auto + linux guest on macOS must succeed when Lima is \
                         installed: {}",
                        e
                    ),
                }
            } else if host_has_tart() {
                // Lima missing → fall back to Tart's Linux-ARM variant if
                // available.
                let sshpass_ok = std::process::Command::new("sshpass")
                    .arg("-V")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok();
                if sshpass_ok {
                    match result {
                        Ok(orch) => {
                            assert_eq!(
                                orch.id(),
                                "tart-linux-arm",
                                "fallback must be Tart Linux-ARM; got id={}",
                                orch.id()
                            );
                        }
                        Err(e) => panic!(
                            "auto + linux guest must fall back to Tart Linux-ARM \
                             when Lima is missing and Tart is fully installed: {}",
                            e
                        ),
                    }
                }
            } else {
                match result {
                    Err(e) => {
                        let msg = e.to_string();
                        assert!(
                            msg.contains("no VM orchestrator available"),
                            "unexpected error: {msg}"
                        );
                    }
                    Ok(orch) => panic!(
                        "auto must fail when neither Lima nor Tart is installed; \
                         got orchestrator id={}",
                        orch.id()
                    ),
                }
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            #[cfg(target_os = "linux")]
            {
                if host_has_qemu_kvm() {
                    match result {
                        Ok(orch) => {
                            assert_eq!(
                                orch.id(),
                                "qemu",
                                "auto + linux guest on Linux must select QEMU/KVM; got id={}",
                                orch.id()
                            );
                        }
                        Err(e) => panic!(
                            "auto + linux guest on Linux must succeed when QEMU/KVM is installed: {}",
                            e
                        ),
                    }
                } else {
                    match result {
                        Err(e) => {
                            let msg = e.to_string();
                            assert!(
                                msg.contains("no VM orchestrator available"),
                                "unexpected error: {msg}"
                            );
                        }
                        Ok(orch) => panic!(
                            "auto must fail on Linux when QEMU/KVM is unavailable; \
                             got orchestrator id={}",
                            orch.id()
                        ),
                    }
                }
            }

            #[cfg(not(target_os = "linux"))]
            {
                match result {
                    Err(e) => {
                        let msg = e.to_string();
                        assert!(
                            msg.contains("no VM orchestrator available"),
                            "unexpected error: {msg}"
                        );
                    }
                    Ok(orch) => panic!(
                        "auto must fail off macOS/Linux where no backend is wired in; \
                         got orchestrator id={}",
                        orch.id()
                    ),
                }
            }
        }
    }
}
