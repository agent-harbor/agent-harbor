// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor's half of `script` and `workflow` operations
//! (`specs/Graph-Workflows.md` §"Shared operation API", milestone GW2).
//!
//! An operation of either kind is dispatched as an EXECUTION session of its
//! task (`handlers::operations`): admitted through the same envelope as any
//! sub-session — placement, the spend lock, parentage — and claimed from the
//! queue by the task executor like any other session. What the executor does
//! with it is this module:
//!
//! 1. **Plan from the durable record, never from the workspace.** The
//!    session's server-owned labels name its operation and attempt; the
//!    operation's row holds the request — the script's exact bytes, or the
//!    registered command's name — and its pin. A script whose bytes no longer
//!    hash to the pin, or a registered program whose file no longer does, is
//!    refused before anything runs ([`ExecutionOutcome::AssetMismatch`]).
//! 2. **Run contained, with the task's authority and no more.** The program
//!    runs as a contained process
//!    ([`ah_core::agent_executor::AgentProcessHandle::spawn_contained`]) in the
//!    task's workspace, with an environment built from nothing: no provider
//!    key, no SDK token, nothing of the executor's own environment beyond a
//!    `PATH` to find its interpreter. It runs under the sandbox the task's
//!    agents run under (`ah sandbox`), so unsandboxed only when the task asked
//!    for none (`disabled`); when the sandbox is not possible it does not run
//!    at all. Input arrives as a JSON file (`AH_OPERATION_INPUT`); the
//!    result is whatever JSON the program writes to `AH_OPERATION_OUTPUT`.
//!    Stdout and stderr are LOG DATA, recorded on the session — never read as
//!    a result and never as an engine directive.
//! 3. **Lease while running.** The executor renews a lease on the operation's
//!    row every third of [`ExecutionSettings::lease`]. An executor that
//!    crashes stops renewing it, and every replica can then see the run was
//!    interrupted ([`crate::task_operations::execution_interruption`]). An
//!    executor that finds its lease taken (the operation settled, or now bound
//!    to another attempt) stops its program: it is fenced out.
//! 4. **Report on the operation.** The run's outcome is written to the
//!    operation's row by compare-and-swap ([`record_report`]) and settled there
//!    with the same boundary checks as a session's result — exiting 0 without
//!    the declared result is `output_missing`, never success. The report, not
//!    the session's in-process labels, is what every replica reads.
//!
//! A hosted deployment runs the same execution on one of the organization's
//! executors (`specs/Graph-Workflows.md`, "Operation executions on an
//! organization's executor"). The server then builds the executor's
//! [`OperationExecutionRequest`] from the durable record ([`remote_request`]);
//! the executor plans from that request ([`plan_remote`]), against its own
//! workflow-command registry, and runs it with the very functions this module
//! gives the local executor ([`prepare_run_files`], [`build_command`],
//! [`outcome_of`]); its answer travels back as an [`OperationOutcome`]
//! ([`remote_outcome`], [`outcome_from_remote`]) and is reported here by the
//! dispatching replica, which holds the lease while the executor is connected
//! (`crate::hosted_placement`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_core::agent_executor::{ContainedCommand, ContainedOutcome};
use ah_domain_types::private_dir::ensure_private_dir;
use ah_executor_control_proto::{
    OperationExecutionRequest, OperationOutcome, OperationProgram, OperationSandbox,
};
use ah_local_db::{Database, TaskOperationStore, TenantContext};
use ah_rest_api_contract::Session;
use ah_rest_api_contract::workflow::{
    CreateOperationRequest, OperationStatus, ScriptInterpreter, bytes_digest,
};
use serde_json::Value;

use crate::operation_registry::{OperationsConfig, program_digest};

pub mod hub_key_file_setting;
use crate::task_operations::{
    EXECUTION_LABEL, ExecutionOutcome, ExecutionReport, MAX_EXECUTION_RESULT_BYTES,
    OPERATION_ATTEMPT_LABEL, OPERATION_LABEL, StoredOperation, settle_from_report,
};
use crate::workspace_files::{Links, WorkspaceFiles};

/// The environment variable naming the input file.
pub const INPUT_ENV: &str = "AH_OPERATION_INPUT";
/// The environment variable naming the file the program writes its result to.
pub const OUTPUT_ENV: &str = "AH_OPERATION_OUTPUT";
/// How many times [`record_report`] re-reads after losing a compare-and-swap.
const MAX_REPORT_ROUNDS: usize = 16;
/// Whether `interpreter`'s program ([`ScriptInterpreter::program`]) is an
/// executable file on the `PATH` `operations`' executions run with
/// ([`OperationsConfig::execution_path`]) — the interpreter a script pinned to
/// it would actually run under here.
pub fn interpreter_available(
    operations: &OperationsConfig,
    interpreter: ScriptInterpreter,
) -> bool {
    std::env::split_paths(&operations.execution_path())
        .any(|dir| is_executable(&dir.join(interpreter.program())))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file() || path.with_extension("exe").is_file()
}

/// Every interpreter an executor with registry `operations` can run a script
/// under, in contract order — what it advertises in its `operations.program`
/// capability (`interpreters`) so placement can put a pinned script only
/// where its interpreter is (`specs/Graph-Workflows.md` §"Graph validation",
/// asset availability).
pub fn available_interpreters(operations: &OperationsConfig) -> Vec<ScriptInterpreter> {
    ScriptInterpreter::ALL
        .into_iter()
        .filter(|interpreter| interpreter_available(operations, *interpreter))
        .collect()
}

/// What an executor needs to run executions.
#[derive(Debug, Clone)]
pub struct ExecutionSettings {
    /// The registered workflow commands.
    pub operations: Arc<OperationsConfig>,
    /// How long the executor's lease on a running execution is honoured.
    pub lease: Duration,
    /// This executor instance's identity in the leases it renews.
    pub owner: String,
    /// How a registered command's execution reaches the SDK
    /// ([`ExecutionSdk`]); `None` gives no execution an SDK credential.
    pub sdk: Option<ExecutionSdk>,
}

/// How the execution of a registered workflow command (or router, or
/// command gate) reaches the task's SDK — Graph-Workflows GW4: a command
/// that starts a graph does so through the SDK, and the runtime bounds the
/// nested-workflow path of graphs started through commands and routers.
///
/// The execution is given `AH_SDK_TOKEN` minted for its OWN operation
/// ([`crate::sdk_auth::SdkTokenIssuer::mint_operation_token`]): scoped to the
/// task, carrying the role the operation was created under, and naming the
/// operation as its origin, so a run it starts is nested under the run whose
/// node it executes. A `script` execution is given nothing: a script asset is
/// a definition's content, written by whoever wrote the graph, while a
/// registered command is a program the executor's own operator registered.
#[derive(Clone)]
pub struct ExecutionSdk {
    pub issuer: Arc<crate::sdk_auth::SdkTokenIssuer>,
    /// The SDK base URL (`AH_SDK_BASE_URL`) the execution reaches the server
    /// at.
    pub base_url: String,
}

impl std::fmt::Debug for ExecutionSdk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecutionSdk")
            .field("issuer", &self.issuer)
            .field("base_url", &self.base_url)
            .finish()
    }
}

/// The SDK environment of `stored`'s execution: `AH_SDK_TOKEN` (bound to the
/// operation) and `AH_SDK_BASE_URL` for a `workflow` operation, nothing for
/// any other kind ([`ExecutionSdk`]).
pub fn execution_sdk_environment(
    issuer: &crate::sdk_auth::SdkTokenIssuer,
    base_url: &str,
    stored: &StoredOperation,
    org_id: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    if stored.record.kind != ah_rest_api_contract::workflow::OperationKind::Workflow {
        return Ok(Vec::new());
    }
    let token = issuer
        .mint_operation_token(
            &stored.record.task_id,
            &stored.record.created_by.role,
            org_id,
            &stored.record.id,
        )
        .map_err(|err| format!("mint the execution's SDK token: {err}"))?;
    Ok(vec![
        (SDK_TOKEN_ENV.to_string(), token),
        (SDK_BASE_URL_ENV.to_string(), base_url.to_string()),
    ])
}

/// The environment variable carrying an execution's SDK token.
pub const SDK_TOKEN_ENV: &str = "AH_SDK_TOKEN";
/// The environment variable carrying the SDK base URL.
pub const SDK_BASE_URL_ENV: &str = "AH_SDK_BASE_URL";

impl ExecutionSettings {
    /// Settings for an executor instance with a fresh identity.
    pub fn new(operations: Arc<OperationsConfig>, lease: Duration) -> Self {
        Self {
            operations,
            lease,
            owner: format!("executor:{}:{}", std::process::id(), uuid::Uuid::new_v4()),
            sdk: None,
        }
    }
}

/// The operation attempt an execution session runs.
#[derive(Debug, Clone)]
pub struct ExecutionTarget {
    pub session_id: String,
    pub operation_id: String,
    pub attempt: u32,
    pub task_id: String,
    pub tenant: TenantContext,
}

impl ExecutionTarget {
    /// Identify the operation attempt `session` runs from its server-owned
    /// labels. `None` for a session that is not an execution session.
    pub fn from_session(
        session: &Session,
        task_id: Option<String>,
    ) -> Option<Result<Self, String>> {
        let labels = &session.task.labels;
        labels.get(EXECUTION_LABEL)?;
        Some((|| {
            let operation_id = labels
                .get(OPERATION_LABEL)
                .cloned()
                .ok_or_else(|| format!("execution session {} names no operation", session.id))?;
            let attempt = labels
                .get(OPERATION_ATTEMPT_LABEL)
                .and_then(|raw| raw.parse::<u32>().ok())
                .ok_or_else(|| format!("execution session {} names no attempt", session.id))?;
            let task_id =
                task_id.ok_or_else(|| format!("execution session {} has no task", session.id))?;
            let tenant = match session.org_id.as_deref() {
                Some(org_id) => TenantContext::new(
                    ah_local_db::TenantId::new(org_id)
                        .map_err(|err| format!("session {} org id: {err}", session.id))?,
                ),
                None => TenantContext::default(),
            };
            Ok(Self {
                session_id: session.id.clone(),
                operation_id,
                attempt,
                task_id,
                tenant,
            })
        })())
    }

    /// The identity the run's environment names.
    pub fn identity(&self) -> RunIdentity {
        RunIdentity {
            operation_id: self.operation_id.clone(),
            attempt: self.attempt,
            task_id: self.task_id.clone(),
        }
    }

    /// The target of the run an [`OperationExecutionRequest`] describes, for
    /// the session's organization `tenant`.
    pub fn from_request(request: &OperationExecutionRequest, tenant: TenantContext) -> Self {
        Self {
            session_id: request.session_id.clone(),
            operation_id: request.operation_id.clone(),
            attempt: request.attempt,
            task_id: request.task_id.clone(),
            tenant,
        }
    }

    async fn load(&self, db: &Database) -> anyhow::Result<StoredOperation> {
        let row = TaskOperationStore::new(db, &self.tenant)
            .get(&self.task_id, &self.operation_id)
            .await?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "operation {} of task {} does not exist",
                    self.operation_id,
                    self.task_id
                )
            })?;
        StoredOperation::from_row(row).map_err(anyhow::Error::msg)
    }
}

/// What a run's environment says about the operation attempt it runs
/// (`AH_OPERATION_ID`, `AH_OPERATION_ATTEMPT`, `AH_TASK_ID`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunIdentity {
    pub operation_id: String,
    pub attempt: u32,
    pub task_id: String,
}

/// A script's text, written into the run's private directory before it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptFile {
    pub file_name: String,
    pub content: String,
}

/// A verified plan: exactly what will run.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionPlan {
    pub operation_key: String,
    /// The `PATH` the run gets ([`OperationsConfig::execution_path`]).
    pub path: String,
    /// The program to start (an interpreter, or a registered program).
    pub program: String,
    /// Its arguments. `{script}` is replaced by the script file's path.
    pub args: Vec<String>,
    pub script: Option<ScriptFile>,
    pub input: Value,
    pub timeout: Option<Duration>,
}

/// The placeholder [`ExecutionPlan::args`] carries for the script's path.
const SCRIPT_PLACEHOLDER: &str = "{script}";

/// A plan, or the reason nothing will run.
#[derive(Debug, Clone, PartialEq)]
pub enum Planned {
    Run(ExecutionPlan),
    Refused(ExecutionOutcome),
}

/// The script's file name inside the run directory: the asset's last path
/// segment, reduced to a safe alphabet so it can never name another place.
fn script_file_name(asset_path: &str) -> String {
    let last = asset_path.rsplit('/').next().unwrap_or("script");
    let cleaned: String = last
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches('.');
    if cleaned.is_empty() {
        "script".to_string()
    } else {
        cleaned.to_string()
    }
}

/// Plan a script: its bytes must hash to the operation's pin, and to the
/// digest the asset itself names.
#[allow(clippy::too_many_arguments)]
fn plan_script(
    operations: &OperationsConfig,
    operation_key: &str,
    path: &str,
    interpreter: ScriptInterpreter,
    content: &str,
    asset_digest: &str,
    pinned_digest: Option<&str>,
    input: Value,
    timeout: Option<Duration>,
) -> Planned {
    let actual = bytes_digest(content.as_bytes());
    if actual != asset_digest || pinned_digest != Some(actual.as_str()) {
        return Planned::Refused(ExecutionOutcome::AssetMismatch {
            detail: format!(
                "script '{path}' hashes to {actual}, but the operation pinned {}",
                pinned_digest.unwrap_or("nothing")
            ),
        });
    }
    Planned::Run(ExecutionPlan {
        operation_key: operation_key.to_string(),
        path: operations.execution_path(),
        program: interpreter.program().to_string(),
        args: vec![SCRIPT_PLACEHOLDER.to_string()],
        script: Some(ScriptFile {
            file_name: script_file_name(path),
            content: content.to_string(),
        }),
        input,
        timeout,
    })
}

/// Plan a registered workflow command from `operations`, the registry of
/// whoever runs it (the server's own, or an organization executor's): the
/// command must still be registered and its program must still hash to the
/// operation's pin.
fn plan_workflow(
    operation_key: &str,
    command_name: &str,
    operations: &OperationsConfig,
    pinned_digest: Option<&str>,
    request_args: &[String],
    input: Value,
    request_timeout: Option<Duration>,
) -> Planned {
    let Ok(command) = operations.workflow_command(command_name) else {
        return Planned::Refused(ExecutionOutcome::NotStarted {
            detail: format!("workflow command '{command_name}' is no longer registered"),
        });
    };
    match program_digest(&command.program) {
        Ok(actual) if pinned_digest == Some(actual.as_str()) => {}
        Ok(actual) => {
            return Planned::Refused(ExecutionOutcome::AssetMismatch {
                detail: format!(
                    "registered command '{command_name}' ({}) hashes to {actual} now, but the \
                     operation pinned {}",
                    command.program.display(),
                    pinned_digest.unwrap_or("nothing")
                ),
            });
        }
        Err(reason) => {
            return Planned::Refused(ExecutionOutcome::AssetMismatch {
                detail: format!(
                    "registered command '{command_name}' cannot be verified against its pin: \
                     {reason}"
                ),
            });
        }
    }
    let program_path = command.program.to_string_lossy().into_owned();
    let (program, mut args) = match command.interpreter {
        Some(interpreter) => (interpreter.program().to_string(), vec![program_path]),
        None => (program_path, Vec::new()),
    };
    args.extend(command.args.iter().cloned());
    args.extend(request_args.iter().cloned());
    Planned::Run(ExecutionPlan {
        operation_key: operation_key.to_string(),
        path: operations.execution_path(),
        program,
        args,
        script: None,
        input,
        timeout: request_timeout.or(command.timeout),
    })
}

/// Resolve what the operation runs and verify it against its pin.
pub fn plan(stored: &StoredOperation, operations: &OperationsConfig) -> Result<Planned, String> {
    let request = stored.request()?;
    let pinned = stored.record.pinned.as_ref().map(|pinned| pinned.digest.as_str());
    let key = stored.record.key.as_str();
    Ok(match request {
        CreateOperationRequest::Script(script) => plan_script(
            operations,
            key,
            &script.asset.path,
            script.asset.interpreter,
            &script.asset.content,
            &script.asset.digest,
            pinned,
            script.input.clone().unwrap_or(Value::Null),
            script.timeout_seconds.map(Duration::from_secs),
        ),
        CreateOperationRequest::Workflow(workflow) => plan_workflow(
            key,
            &workflow.command,
            operations,
            pinned,
            &workflow.args,
            workflow.input.clone().unwrap_or(Value::Null),
            workflow.timeout_seconds.map(Duration::from_secs),
        ),
        other => {
            return Err(format!(
                "operation {} of kind {} has no execution",
                stored.record.id,
                other.kind()
            ));
        }
    })
}

/// The [`OperationExecutionRequest`] an organization's executor receives for
/// `target`'s run of `stored` (a hosted deployment's execution session).
///
/// It is built from the operation's durable record and carries the PIN, not
/// a verdict: the executor verifies the script's bytes, or its own
/// registration's program, against it before anything runs
/// ([`plan_remote`]). A workflow command carries only its name — the program
/// is the executor's own registration — and the request's timeout; the
/// registration's timeout applies when the request names none.
pub fn remote_request(
    stored: &StoredOperation,
    target: &ExecutionTarget,
    cwd: String,
    sandbox: Option<OperationSandbox>,
) -> Result<OperationExecutionRequest, String> {
    let request = stored.request()?;
    let pinned = stored
        .record
        .pinned
        .as_ref()
        .map(|pinned| pinned.digest.clone())
        .ok_or_else(|| format!("operation {} pinned nothing to run", stored.record.id))?;
    let (program, input, timeout_seconds) = match request {
        CreateOperationRequest::Script(script) => (
            OperationProgram::Script {
                path: script.asset.path.clone(),
                interpreter: script.asset.interpreter.as_str().to_string(),
                content: script.asset.content.clone(),
                digest: pinned,
            },
            script.input.clone(),
            script.timeout_seconds,
        ),
        CreateOperationRequest::Workflow(workflow) => (
            OperationProgram::Workflow {
                command: workflow.command.clone(),
                digest: pinned,
                args: workflow.args.clone(),
            },
            workflow.input.clone(),
            workflow.timeout_seconds,
        ),
        other => {
            return Err(format!(
                "operation {} of kind {} has no execution",
                stored.record.id,
                other.kind()
            ));
        }
    };
    Ok(OperationExecutionRequest {
        session_id: target.session_id.clone(),
        task_id: target.task_id.clone(),
        operation_id: target.operation_id.clone(),
        operation_key: stored.record.key.clone(),
        attempt: target.attempt,
        program,
        input: input.unwrap_or(Value::Null),
        cwd,
        timeout_seconds,
        sandbox,
        // Minted at dispatch, never stored with the request
        // (`crate::hosted_placement`).
        credential_env: Vec::new(),
        credential_reference: None,
    })
}

/// Plan an [`OperationExecutionRequest`] on the executor that received it,
/// against that executor's own workflow-command registry: the same checks the
/// server's own executor applies to the durable record ([`plan`]).
pub fn plan_remote(request: &OperationExecutionRequest, operations: &OperationsConfig) -> Planned {
    let input = request.input.clone();
    let timeout = request.timeout_seconds.map(Duration::from_secs);
    match &request.program {
        OperationProgram::Script {
            path,
            interpreter,
            content,
            digest,
        } => {
            let Ok(interpreter) =
                serde_json::from_value::<ScriptInterpreter>(Value::String(interpreter.clone()))
            else {
                return Planned::Refused(ExecutionOutcome::NotStarted {
                    detail: format!("script '{path}' names an unknown interpreter '{interpreter}'"),
                });
            };
            if content.len() > ah_rest_api_contract::workflow::MAX_SCRIPT_ASSET_BYTES {
                return Planned::Refused(ExecutionOutcome::NotStarted {
                    detail: format!(
                        "script '{path}' is {} bytes; the limit is {}",
                        content.len(),
                        ah_rest_api_contract::workflow::MAX_SCRIPT_ASSET_BYTES
                    ),
                });
            }
            plan_script(
                operations,
                &request.operation_key,
                path,
                interpreter,
                content,
                digest,
                Some(digest),
                input,
                timeout,
            )
        }
        OperationProgram::Workflow {
            command,
            digest,
            args,
        } => plan_workflow(
            &request.operation_key,
            command,
            operations,
            Some(digest),
            args,
            input,
            timeout,
        ),
    }
}

/// The wire form of a run's outcome; `None` (the run was stopped) is
/// [`OperationOutcome::Cancelled`].
pub fn remote_outcome(outcome: Option<ExecutionOutcome>) -> OperationOutcome {
    match outcome {
        None => OperationOutcome::Cancelled,
        Some(ExecutionOutcome::Exited { result }) => OperationOutcome::Exited { result },
        Some(ExecutionOutcome::Failed { exit_code, detail }) => {
            OperationOutcome::Failed { exit_code, detail }
        }
        Some(ExecutionOutcome::TimedOut { after_seconds }) => {
            OperationOutcome::TimedOut { after_seconds }
        }
        Some(ExecutionOutcome::OutputInvalid { detail }) => {
            OperationOutcome::OutputInvalid { detail }
        }
        Some(ExecutionOutcome::AssetMismatch { detail }) => {
            OperationOutcome::AssetMismatch { detail }
        }
        Some(ExecutionOutcome::NotStarted { detail }) => OperationOutcome::NotStarted { detail },
    }
}

/// The outcome an executor reported, as the operation records it; `None` for
/// a cancelled run, which reports nothing (the stop is already the
/// operation's outcome).
///
/// The executor is the organization's machine, so its answer is untrusted
/// data: a result larger than [`MAX_EXECUTION_RESULT_BYTES`] is
/// `output_invalid` here exactly as on a server's executor, and the boundary
/// checks of [`record_report`] (schema, a missing result) apply to the rest.
pub fn outcome_from_remote(outcome: OperationOutcome) -> Option<ExecutionOutcome> {
    Some(match outcome {
        OperationOutcome::Cancelled => return None,
        OperationOutcome::Exited { result } => {
            let size = result
                .as_ref()
                .map(|result| serde_json::to_vec(result).map(|bytes| bytes.len()).unwrap_or(0))
                .unwrap_or(0);
            if size > MAX_EXECUTION_RESULT_BYTES {
                ExecutionOutcome::OutputInvalid {
                    detail: format!(
                        "the result is {size} bytes; the limit is {MAX_EXECUTION_RESULT_BYTES}"
                    ),
                }
            } else {
                ExecutionOutcome::Exited { result }
            }
        }
        OperationOutcome::Failed { exit_code, detail } => {
            ExecutionOutcome::Failed { exit_code, detail }
        }
        OperationOutcome::TimedOut { after_seconds } => {
            ExecutionOutcome::TimedOut { after_seconds }
        }
        OperationOutcome::OutputInvalid { detail } => ExecutionOutcome::OutputInvalid { detail },
        OperationOutcome::AssetMismatch { detail } => ExecutionOutcome::AssetMismatch { detail },
        OperationOutcome::NotStarted { detail } => ExecutionOutcome::NotStarted { detail },
    })
}

/// How a run is sandboxed, when its task's sessions are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxWrap {
    /// The `ah` launcher that provides `ah sandbox`.
    pub ah_binary: String,
    /// `--type`.
    pub sandbox_type: String,
    /// The sandbox flags (`--allow-network true`, …).
    pub flags: Vec<String>,
}

/// The files of one run, in a private directory the executor owns (never
/// the task workspace, which the task's agents can write).
///
/// `root` holds `dir`, the one folder the program may write (its home,
/// temporary directory, input, script and result), and beside it the
/// command's status, which the launcher records outside the sandbox: a
/// program cannot plant one, nor a link that turns the launcher's write onto
/// another file.
#[derive(Debug, Clone)]
pub struct RunFiles {
    pub root: PathBuf,
    pub dir: PathBuf,
    pub input: PathBuf,
    pub output: PathBuf,
    pub script: Option<PathBuf>,
    pub command_status: PathBuf,
}

/// The folder of a run's directory that the program may write.
const RUN_FOLDER: &str = "run";

/// The most a command status record may hold.
const COMMAND_STATUS_LIMIT_BYTES: u64 = 4 * 1024;

/// Create the run's private directory and write its input (and script). The
/// directory all runs lie in, `base`, must be private to this user and no
/// link.
pub fn prepare_run_files(base: &Path, plan: &ExecutionPlan) -> std::io::Result<RunFiles> {
    ensure_private_dir(base)?;
    let root = base.join(uuid::Uuid::new_v4().to_string());
    make_run_folders(&root)?;
    write_run_files(root, plan)
}

/// Make the run's directory `root`, its folder `run` and the program's home
/// and temporary directory in that, private to this user. Each is a new one: a
/// name that exists is an error, whatever it is.
fn make_run_folders(root: &Path) -> std::io::Result<()> {
    let dir = root.join(RUN_FOLDER);
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(root)?;
    builder.create(&dir)?;
    builder.create(dir.join("home"))?;
    builder.create(dir.join("tmp"))
}

/// Write the plan's input and script into the folder `run` of the run's
/// directory `root`, following no link there.
fn write_run_files(root: PathBuf, plan: &ExecutionPlan) -> std::io::Result<RunFiles> {
    let folder = WorkspaceFiles::open(&root)?;
    let write = |name: &str, bytes: &[u8]| {
        let path = Path::new(RUN_FOLDER).join(name);
        folder.write(&path, bytes).map(|()| root.join(path))
    };
    let input = write(
        "input.json",
        &serde_json::to_vec(&plan.input).map_err(std::io::Error::other)?,
    )?;
    let script = match plan.script.as_ref() {
        Some(script) => Some(write(&script.file_name, script.content.as_bytes())?),
        None => None,
    };
    let dir = root.join(RUN_FOLDER);
    Ok(RunFiles {
        output: dir.join("output.json"),
        command_status: root.join("command-status.json"),
        input,
        script,
        dir,
        root,
    })
}

/// The content of the file `path` of the run `files`, at most `limit` bytes.
/// It is opened from the directory all runs lie in, following no link on the
/// way or at the file itself, and only a regular file with one name is read.
/// What is judged and read is the file that was opened, never the path a
/// second time.
fn read_run_file(files: &RunFiles, path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let not_the_runs = || {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("'{}' is not a file of the run", path.display()),
        )
    };
    let (Some(runs), Some(run)) = (files.root.parent(), files.root.file_name()) else {
        return Err(not_the_runs());
    };
    let below = path.strip_prefix(&files.root).map_err(|_| not_the_runs())?;
    WorkspaceFiles::open(runs)?.read(&Path::new(run).join(below), limit, Links::Refused, |_| true)
}

/// The command a planned run starts: the program with its arguments (the
/// script path substituted), in `cwd`, with an environment built from nothing
/// but what the run needs — and wrapped in `ah sandbox` when the task's
/// sessions are sandboxed.
///
/// `credentials` is the SDK environment of a registered command's execution
/// ([`execution_sdk_environment`]; empty for a script), appended last so
/// nothing else can stand in for it.
pub fn build_command(
    plan: &ExecutionPlan,
    files: &RunFiles,
    target: &RunIdentity,
    cwd: Option<&Path>,
    sandbox: Option<&SandboxWrap>,
    credentials: &[(String, String)],
) -> ContainedCommand {
    let script = files.script.as_ref().map(|path| path.to_string_lossy().into_owned());
    let args: Vec<String> = plan
        .args
        .iter()
        .map(|arg| match (arg.as_str(), script.as_ref()) {
            (SCRIPT_PLACEHOLDER, Some(script)) => script.clone(),
            _ => arg.clone(),
        })
        .collect();
    let mut env = vec![
        ("PATH".to_string(), plan.path.clone()),
        (
            "HOME".to_string(),
            files.dir.join("home").to_string_lossy().into_owned(),
        ),
        (
            "TMPDIR".to_string(),
            files.dir.join("tmp").to_string_lossy().into_owned(),
        ),
        ("LANG".to_string(), "C.UTF-8".to_string()),
        (
            INPUT_ENV.to_string(),
            files.input.to_string_lossy().into_owned(),
        ),
        (
            OUTPUT_ENV.to_string(),
            files.output.to_string_lossy().into_owned(),
        ),
        ("AH_OPERATION_ID".to_string(), target.operation_id.clone()),
        ("AH_OPERATION_KEY".to_string(), plan.operation_key.clone()),
        (
            "AH_OPERATION_ATTEMPT".to_string(),
            target.attempt.to_string(),
        ),
        ("AH_TASK_ID".to_string(), target.task_id.clone()),
    ];
    env.extend(credentials.iter().cloned());
    // What Windows itself needs to start a process at all.
    #[cfg(windows)]
    for name in ["SYSTEMROOT", "PATHEXT", "COMSPEC", "WINDIR"] {
        if let Ok(value) = std::env::var(name) {
            env.push((name.to_string(), value));
        }
    }
    let (program, args) = match sandbox {
        None => (plan.program.clone(), args),
        Some(wrap) => {
            let mut wrapped = vec![
                "sandbox".to_string(),
                "--sandbox-profile".to_string(),
                wrap.sandbox_type.clone(),
            ];
            wrapped.extend(wrap.flags.iter().cloned());
            // The run's private directory (its home, temporary directory,
            // input and result files) is the one place outside the
            // workspace the program writes. The command's status is
            // recorded beside it, where the program cannot write.
            wrapped.push("--mount-rw".to_string());
            wrapped.push(files.dir.to_string_lossy().into_owned());
            wrapped.push("--command-status-file".to_string());
            wrapped.push(files.command_status.to_string_lossy().into_owned());
            wrapped.push("--".to_string());
            wrapped.push(plan.program.clone());
            wrapped.extend(args);
            // The launcher reads its own home for configuration; the run's
            // private home keeps it from reading the operator's.
            env.push((
                "AH_HOME".to_string(),
                files.dir.join("home").to_string_lossy().into_owned(),
            ));
            // The launcher takes a delegated cgroup scope from the user's
            // service manager before it builds the sandbox (`systemd-run
            // --user --scope`), which it reaches through the user session's
            // runtime directory and bus; without them it cannot start the
            // sandbox at all. Neither names a secret, and the sandbox hides
            // the runtime directory from the program.
            #[cfg(target_os = "linux")]
            for name in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
                if let Ok(value) = std::env::var(name) {
                    env.push((name.to_string(), value));
                }
            }
            (wrap.ah_binary.clone(), wrapped)
        }
    };
    ContainedCommand {
        program,
        args,
        cwd: cwd.map(Path::to_path_buf),
        env,
        timeout: plan.timeout,
    }
}

/// The sandbox a run of `session` needs, as the `ah sandbox` type and flags:
/// the sandbox the task's agents run under. `None` only when they run on the
/// host: the task asked for no sandbox (`sandbox.profile = "disabled"`), or
/// its launch envelope turns the sandbox off (its agents get `--no-sandbox`).
/// A task with no sandbox request runs its agents under the launcher's
/// default profile, `local` (`specs/CLI/sandbox.md` § Sandbox Profile
/// Selection and Shared Flags, decided 2026-12-01), and so its operations
/// (decided 2026-12-02).
///
/// Every start of an operation takes its sandbox from here, on this server
/// ([`sandbox_for`]) and on an organization's executor (the hosted
/// `ExecuteOperation` command), so this is the one place that decides which
/// of the task's settings reach the program, and refuses one that does not.
///
/// # Errors
///
/// The task's sandbox hides or overlays a place
/// (`ah_config_types::sandbox::path_lists_refusal`, the rule every launch asks
/// for the two lists), names a profile the server does not support
/// (`ah_core::agent_executor::server_sandbox_profile_refusal`), or names another
/// setting the program would run without (`settings_an_operation_drops`). One
/// answer names all of them. Nothing has been started.
pub fn sandbox_spec(
    session: &Session,
    envelope: Option<&ah_rest_api_contract::SubSessionLaunchEnvelope>,
) -> Result<Option<OperationSandbox>, String> {
    let from_session = session.sandbox.as_ref();
    let disabled = from_session.and_then(|config| config.profile.as_deref())
        == Some(ah_core::agent_executor::DISABLED_SANDBOX_PROFILE);
    if let Some(config) = from_session {
        let lists = ah_config_types::sandbox::path_lists_refusal(
            ah_config_types::sandbox::PathListLauncher::Neither("a run of a task's operation"),
            &config.blacklist_paths,
            &config.overlay_paths,
        )
        .map(|(_, why)| why);
        let others = settings_an_operation_drops(config);
        // One answer for all of them, so that every refused setting is named.
        let refused: Vec<String> = others.into_iter().chain(lists).collect();
        if !refused.is_empty() {
            return Err(refused.join("; "));
        }
    }
    if disabled || envelope.is_some_and(|envelope| !envelope.sandbox) {
        return Ok(None);
    }
    let mut flags = Vec::new();
    if let Some(config) = from_session {
        flags.extend(ah_core::AgentExecutor::sandbox_config_to_cli_args(config));
    }
    if let Some(envelope) = envelope {
        for (flag, value) in [
            ("--allow-network", envelope.allow_network),
            ("--allow-containers", envelope.allow_containers),
            ("--allow-vms", envelope.allow_vms),
            ("--allow-kvm", envelope.allow_kvm),
        ] {
            if let Some(value) = value {
                if !flags.iter().any(|existing| existing == flag) {
                    flags.push(flag.to_string());
                    flags.push(value.to_string());
                }
            }
        }
    }
    Ok(Some(OperationSandbox {
        sandbox_type: envelope
            .and_then(|envelope| envelope.sandbox_type.clone())
            .unwrap_or_else(|| "local".to_string()),
        flags,
    }))
}

/// Why a task's sandbox settings that do not reach an operation's launcher are
/// refused, naming each one set, or `None`. `ah sandbox` is given none of `mode`,
/// `rw-paths`, `ro-paths` and `read-only-workspace`, so the program would run
/// under another sandbox than the task asked for, and nobody would be told.
/// `mode = "dynamic"` is what the launcher does unasked, and is what the server
/// fills in for a task that names no mode, so it is not refused. The same rule
/// holds when the run is on the host. The two lists of hidden and overlaid
/// places have their own rule, which [`sandbox_spec`] asks as well.
fn settings_an_operation_drops(config: &ah_rest_api_contract::SandboxConfig) -> Option<String> {
    let dropped: Vec<&str> = [
        (!config.ro_paths.is_empty(), "sandbox.ro-paths"),
        (!config.rw_paths.is_empty(), "sandbox.rw-paths"),
        (
            config.read_only_workspace == Some(true),
            "sandbox.read-only-workspace",
        ),
        (
            config.mode == Some(ah_rest_api_contract::SandboxMode::Static),
            "sandbox.mode \"static\"",
        ),
    ]
    .into_iter()
    .filter_map(|(set, key)| set.then_some(key))
    .collect();
    let settings = (!dropped.is_empty()).then(|| {
        format!(
            "{} is not supported for an operation: the task sets it, but a script or a registered \
             workflow command would run without it, so the operation was not started. Do this work \
             in an agent session of the task, or in a task whose sandbox does not set it",
            dropped.join(", ")
        )
    });
    let profile = crate::handlers::tasks::sandbox_profile_problem(Some(config));
    let refused: Vec<String> = settings.into_iter().chain(profile).collect();
    (!refused.is_empty()).then(|| refused.join("; "))
}

/// Wrap a sandbox spec with THIS host's `ah` launcher, which provides
/// `ah sandbox`. `Err` when it cannot be found — the run is then refused
/// rather than run unsandboxed — and when this server's settings refuse it
/// ([`hub_key_file_setting`]).
fn sandbox_wrap(spec: &OperationSandbox) -> Result<SandboxWrap, String> {
    hub_key_file_setting::refuse_a_hub_key_file_setting()?;
    let ah_binary = ah_core::agent_executor::ah_full_path().map_err(|reason| {
        format!(
            "the task's sessions run sandboxed, so this execution must too, but the ah launcher \
             that provides `ah sandbox` cannot be found: {reason}"
        )
    })?;
    Ok(SandboxWrap {
        ah_binary,
        sandbox_type: spec.sandbox_type.clone(),
        flags: spec.flags.clone(),
    })
}

/// The sandbox of a run with `spec`, which another process decided
/// ([`sandbox_spec`]), or none when it has none, on this host. Every run an
/// enrolled executor is sent passes here before it starts. `Err` when it must
/// not start: this process's own places forbid it
/// ([`crate::server_places::launch_refusal`]), or there is no launcher.
pub fn sandbox_on_this_host(
    spec: Option<&OperationSandbox>,
) -> Result<Option<SandboxWrap>, String> {
    if let Some(refusal) = crate::server_places::launch_refusal() {
        return Err(refusal);
    }
    spec.map(sandbox_wrap).transpose()
}

/// The sandbox a run of `session` needs on this host ([`sandbox_spec`],
/// [`sandbox_wrap`]).
///
/// # Errors
///
/// The task names a setting the run would lack, this server's own places forbid
/// the run ([`crate::server_places::launch_refusal`]), or this host has no `ah`
/// launcher. One answer names every refusal of the first two kinds. The run is
/// refused.
pub fn sandbox_for(
    session: &Session,
    envelope: Option<&ah_rest_api_contract::SubSessionLaunchEnvelope>,
) -> Result<Option<SandboxWrap>, String> {
    let spec = match (
        sandbox_spec(session, envelope),
        crate::server_places::launch_refusal(),
    ) {
        (spec, None) => spec?,
        (Ok(_), Some(places)) => return Err(places),
        (Err(settings), Some(places)) => return Err(format!("{settings}; {places}")),
    };
    spec.as_ref().map(sandbox_wrap).transpose()
}

/// What a finished run produced: its outcome (`None` when it was stopped)
/// and the tails of its output, which are LOG DATA only.
#[derive(Debug, Clone, PartialEq)]
pub struct FinishedRun {
    pub outcome: Option<ExecutionOutcome>,
    pub stdout_tail: Option<String>,
    pub stderr_tail: Option<String>,
}

/// Start a planned run contained: its private run directory under
/// `run_root`, the command [`build_command`] builds, and
/// [`ah_core::agent_executor::AgentProcessHandle::spawn_contained`]. The
/// returned handle stops the run ([`AgentProcessHandle::abort`]); the
/// receiver yields what it produced once the process is retired and its run
/// directory removed.
///
/// [`AgentProcessHandle::abort`]: ah_core::agent_executor::AgentProcessHandle::abort
pub fn start_run(
    plan: &ExecutionPlan,
    run_root: &Path,
    identity: &RunIdentity,
    cwd: &Path,
    sandbox: Option<&SandboxWrap>,
    credentials: &[(String, String)],
) -> std::io::Result<(
    ah_core::agent_executor::AgentProcessHandle,
    tokio::sync::oneshot::Receiver<FinishedRun>,
)> {
    let files = prepare_run_files(run_root, plan)?;
    let command = build_command(plan, &files, identity, Some(cwd), sandbox, credentials);
    let timeout = plan.timeout;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let handle = ah_core::agent_executor::AgentProcessHandle::spawn_contained(
        command,
        move |contained| async move {
            let outcome = outcome_of(&contained, &files, timeout);
            let _ = std::fs::remove_dir_all(&files.root);
            let _ = sender.send(FinishedRun {
                outcome,
                stdout_tail: contained.process.stdout_tail.clone(),
                stderr_tail: contained.process.stderr_tail.clone(),
            });
            contained.process
        },
    );
    Ok((handle, receiver))
}

/// What the finished process proves. `None` when it was stopped (cancelled):
/// a stopped run reports nothing, because the stop is already the
/// operation's outcome.
pub fn outcome_of(
    contained: &ContainedOutcome,
    files: &RunFiles,
    timeout: Option<Duration>,
) -> Option<ExecutionOutcome> {
    if contained.cancelled {
        return None;
    }
    if !contained.started {
        return Some(ExecutionOutcome::NotStarted {
            detail: contained
                .process
                .error
                .clone()
                .unwrap_or_else(|| "the process did not start".to_string()),
        });
    }
    if contained.timed_out {
        return Some(ExecutionOutcome::TimedOut {
            after_seconds: timeout.map(|timeout| timeout.as_secs()).unwrap_or_default(),
        });
    }
    // Under `ah sandbox` the launcher's own status is 0/1: it succeeds only
    // when the command did. The command's status, when the launcher recorded
    // it, says how the command ended, and is believed only where it agrees
    // with the launcher; the launcher's own status decides whether the run
    // succeeded.
    let succeeded = contained.process.success;
    let recorded_exit_code = recorded_command_status(files)
        .and_then(|status| status.get("exitCode").and_then(Value::as_i64))
        .and_then(|code| i32::try_from(code).ok())
        .filter(|code| (*code == 0) == succeeded);
    let exit_code = recorded_exit_code.or(contained.process.exit_code);
    if !succeeded {
        let mut detail = contained
            .process
            .error
            .clone()
            .unwrap_or_else(|| "the process exited unsuccessfully".to_string());
        if let Some(stderr) = contained.process.stderr_tail.as_deref() {
            detail.push_str(&format!("; stderr tail: {stderr}"));
        }
        return Some(ExecutionOutcome::Failed { exit_code, detail });
    }
    Some(read_result(files))
}

/// The command's status as the launcher recorded it (`--command-status-file`):
/// only the Linux launcher records one, once every process of the sandbox has
/// ended, and only a regular file of at most [`COMMAND_STATUS_LIMIT_BYTES`] is
/// read ([`read_run_file`]). Elsewhere, and for anything else at that name, the
/// launcher's own exit status stands.
fn recorded_command_status(files: &RunFiles) -> Option<Value> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    read_run_file(files, &files.command_status, COMMAND_STATUS_LIMIT_BYTES)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
}

/// The session failure reason an outcome records on its execution session's
/// own record (`sdk.failureReason`); `None` for a run that exited 0.
pub fn failure_reason(outcome: &ExecutionOutcome) -> Option<&'static str> {
    match outcome {
        ExecutionOutcome::Exited { .. } => None,
        ExecutionOutcome::Failed { .. } => Some("execution_failed"),
        ExecutionOutcome::TimedOut { .. } => Some("execution_timed_out"),
        ExecutionOutcome::OutputInvalid { .. } => Some("execution_output_invalid"),
        ExecutionOutcome::AssetMismatch { .. } => Some("execution_asset_mismatch"),
        ExecutionOutcome::NotStarted { .. } => Some("execution_not_started"),
    }
}

/// The result a successful run wrote, checked for size and syntax: a regular
/// file of the run's folder ([`read_run_file`]).
fn read_result(files: &RunFiles) -> ExecutionOutcome {
    let limit = MAX_EXECUTION_RESULT_BYTES as u64;
    let bytes = match read_run_file(files, &files.output, limit) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ExecutionOutcome::Exited { result: None };
        }
        Err(error) if error.kind() == std::io::ErrorKind::FileTooLarge => {
            return ExecutionOutcome::OutputInvalid {
                detail: format!(
                    "the result is over the limit of {MAX_EXECUTION_RESULT_BYTES} bytes"
                ),
            };
        }
        Err(error) => {
            return ExecutionOutcome::OutputInvalid {
                detail: format!("the result file cannot be read: {error}"),
            };
        }
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(result) => ExecutionOutcome::Exited {
            result: Some(result),
        },
        Err(error) => ExecutionOutcome::OutputInvalid {
            detail: format!("the result file is not JSON: {error}"),
        },
    }
}

/// What renewing the lease found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseState {
    /// The lease is this executor's.
    Held,
    /// The operation has not recorded this session as its execution yet (the
    /// dispatch that created it is still recording, or recovery will bind it
    /// by its labels). Keep running.
    Unbound,
    /// The operation settled, or binds another session: this run is fenced
    /// out and must stop.
    Lost,
}

/// Renew this executor's lease on the operation `target` executes.
pub async fn renew_lease(
    db: &Database,
    target: &ExecutionTarget,
    settings: &ExecutionSettings,
    started_at: Option<&str>,
) -> anyhow::Result<LeaseState> {
    let deadline = chrono::Utc::now()
        + chrono::Duration::from_std(settings.lease).unwrap_or(chrono::Duration::minutes(1));
    // Two rounds: the operation can come to bind this session between the
    // renewal's conditional write and the read that explains its failure (the
    // dispatch that created the session records it), and a session it binds
    // is never fenced out — the renewal is simply made again.
    for _ in 0..2 {
        let renewed = TaskOperationStore::new(db, &target.tenant)
            .renew_execution_lease(
                &target.task_id,
                &target.operation_id,
                &target.session_id,
                &settings.owner,
                &deadline.to_rfc3339(),
                started_at,
            )
            .await?;
        if renewed {
            return Ok(LeaseState::Held);
        }
        match lease_state(db, target).await? {
            LeaseState::Held => continue,
            other => return Ok(other),
        }
    }
    // Bound to this session and running, yet the write kept missing: report
    // it as held rather than fence out a run its operation binds; the next
    // renewal writes the lease.
    Ok(LeaseState::Held)
}

/// Whether the operation `target` executes still waits for this run, read
/// WITHOUT renewing its lease: [`LeaseState::Held`] while it binds the session
/// and runs, [`LeaseState::Unbound`] while its dispatch is still recording the
/// session, [`LeaseState::Lost`] once it settled or moved to another attempt.
/// A run whose executor is gone cannot renew, but must still learn that it
/// was fenced out.
pub async fn lease_state(db: &Database, target: &ExecutionTarget) -> anyhow::Result<LeaseState> {
    let stored = target.load(db).await?;
    if stored.record.status == OperationStatus::Running
        && stored.record.session_id.as_deref() == Some(target.session_id.as_str())
    {
        return Ok(LeaseState::Held);
    }
    let unbound = stored.record.status == OperationStatus::Pending
        && stored
            .dispatch_claim
            .as_ref()
            .is_some_and(|claim| claim.attempt == target.attempt);
    Ok(if unbound {
        LeaseState::Unbound
    } else {
        LeaseState::Lost
    })
}

/// Why the operation `target` executes no longer waits for this run, for the
/// session's log: its status, the session it binds and its dispatch claim.
pub async fn fenced_reason(db: &Database, target: &ExecutionTarget) -> String {
    match target.load(db).await {
        Ok(stored) => format!(
            "operation {} is {}, binds session {}, claims attempt {} (this run is attempt {})",
            target.operation_id,
            stored.record.status,
            stored.record.session_id.as_deref().unwrap_or("none"),
            stored
                .dispatch_claim
                .as_ref()
                .map(|claim| claim.attempt.to_string())
                .unwrap_or_else(|| "none".to_string()),
            target.attempt
        ),
        Err(error) => format!("operation {} cannot be read: {error}", target.operation_id),
    }
}

/// Record the run's outcome on its operation, and settle the operation when
/// the session is its execution.
///
/// A compare-and-swap loop: the report is written only for the operation's
/// bound session (and settled with the boundary checks at once), or — when
/// the dispatch that created the session has not recorded it yet — kept for
/// the binding to settle from. A report for a session the operation no longer
/// binds (it settled, or moved to another attempt) is dropped: that run was
/// fenced out.
pub async fn record_report(
    db: &Database,
    target: &ExecutionTarget,
    outcome: ExecutionOutcome,
) -> anyhow::Result<bool> {
    let store = TaskOperationStore::new(db, &target.tenant);
    for _ in 0..MAX_REPORT_ROUNDS {
        let mut stored = target.load(db).await?;
        let bound = stored.record.session_id.as_deref() == Some(target.session_id.as_str())
            && stored.record.status == OperationStatus::Running;
        let awaiting_binding = stored.record.status == OperationStatus::Pending
            && stored
                .dispatch_claim
                .as_ref()
                .is_some_and(|claim| claim.attempt == target.attempt);
        if !bound && !awaiting_binding {
            tracing::info!(
                operation_id = %target.operation_id,
                session_id = %target.session_id,
                status = %stored.record.status,
                "execution report dropped: the operation no longer binds this session"
            );
            return Ok(false);
        }
        let now = chrono::Utc::now().to_rfc3339();
        stored.execution_report = Some(ExecutionReport {
            session_id: target.session_id.clone(),
            attempt: target.attempt,
            outcome: outcome.clone(),
            reported_at: now.clone(),
        });
        if bound {
            let request = stored.request().map_err(anyhow::Error::msg)?;
            let schema = request.output_schema().cloned().or_else(|| {
                stored.record.pinned.as_ref().and_then(|pinned| pinned.output_schema.clone())
            });
            settle_from_report(&mut stored, schema.as_ref(), &now);
        }
        let expected = stored
            .stored_revision
            .ok_or_else(|| anyhow::anyhow!("operation {} was never read", target.operation_id))?;
        if stored.record.revision <= expected {
            stored.touch(&now);
        }
        let row = stored.to_row().map_err(anyhow::Error::msg)?;
        if store.compare_and_swap(&row, i64::try_from(expected)?).await? {
            return Ok(true);
        }
    }
    anyhow::bail!(
        "the report of operation {} kept losing to concurrent writers",
        target.operation_id
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::agent_executor::AgentProcessOutcome;

    fn files(root: &Path) -> RunFiles {
        let dir = root.join("run");
        std::fs::create_dir_all(&dir).unwrap();
        RunFiles {
            root: root.to_path_buf(),
            input: dir.join("input.json"),
            output: dir.join("output.json"),
            script: Some(dir.join("verify.mjs")),
            command_status: root.join("command-status.json"),
            dir,
        }
    }

    fn target() -> ExecutionTarget {
        ExecutionTarget {
            session_id: "s-1".into(),
            operation_id: "op_0123456789abcdef0123456789abcdef".into(),
            attempt: 2,
            task_id: "t-1".into(),
            tenant: TenantContext::default(),
        }
    }

    fn plan() -> ExecutionPlan {
        ExecutionPlan {
            operation_key: "verify/1".into(),
            path: "/opt/interpreters/bin".into(),
            program: "node".into(),
            args: vec![SCRIPT_PLACEHOLDER.into(), "--flag".into()],
            script: Some(ScriptFile {
                file_name: "verify.mjs".into(),
                content: "x".into(),
            }),
            input: serde_json::json!({"a": 1}),
            timeout: Some(Duration::from_secs(5)),
        }
    }

    /// GW4: an interpreter counts as available only when its program is an
    /// executable file on the PATH executions run with
    /// (`operations.execution-path`), which is what the executor advertises
    /// and what a local dispatch checks; a run gets exactly that PATH.
    #[test]
    #[serial_test::parallel(env)]
    fn interpreters_are_found_only_as_executables_on_the_execution_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let python = dir.path().join("python3");
        std::fs::write(&python, "#!/bin/sh\n").expect("write stub");
        let node = dir.path().join("node");
        std::fs::write(&node, "not executable").expect("write stub");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
            std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        }
        let operations = OperationsConfig::executor_registry_from_toml_str(&format!(
            "[operations]\nexecution-path = \"{}\"\n",
            dir.path().display()
        ))
        .expect("an executor registry may set its execution path");
        assert!(
            interpreter_available(&operations, ScriptInterpreter::Python),
            "an executable python3 on the PATH is available"
        );
        assert!(
            !interpreter_available(&operations, ScriptInterpreter::Node),
            "a file that is not executable is not an interpreter"
        );
        assert_eq!(
            available_interpreters(&operations),
            vec![ScriptInterpreter::Python]
        );
        let feature = operations.operation_program_feature();
        assert_eq!(
            feature.attributes[ah_executor_control_proto::INTERPRETERS_ATTRIBUTE],
            serde_json::json!(["python"]),
            "the executor advertises exactly what its executions can run"
        );
        // A script planned on it runs with that PATH, and nothing else.
        let content = "print(1)\n";
        let Planned::Run(plan) = plan_script(
            &operations,
            "k",
            "check.py",
            ScriptInterpreter::Python,
            content,
            &bytes_digest(content.as_bytes()),
            Some(&bytes_digest(content.as_bytes())),
            Value::Null,
            None,
        ) else {
            panic!("the script is planned");
        };
        assert_eq!(plan.path, dir.path().display().to_string());
        let empty = OperationsConfig::executor_registry_from_toml_str(
            "[operations]\nexecution-path = \"  \"\n",
        );
        assert!(empty.is_err(), "an empty execution path is refused");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn script_file_names_cannot_escape_the_run_directory() {
        assert_eq!(script_file_name("scripts/verify.mjs"), "verify.mjs");
        assert_eq!(script_file_name("a/..hidden"), "hidden");
        assert_eq!(script_file_name("we ird$name.py"), "we_ird_name.py");
        assert_eq!(script_file_name("..."), "script");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_environment_is_built_from_nothing_and_carries_no_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let command = build_command(
            &plan(),
            &files(dir.path()),
            &target().identity(),
            Some(dir.path()),
            None,
            &[],
        );
        assert_eq!(command.program, "node");
        assert_eq!(
            command.args,
            vec![
                dir.path().join("run/verify.mjs").to_string_lossy().into_owned(),
                "--flag".into()
            ]
        );
        let names: Vec<&str> = command.env.iter().map(|(name, _)| name.as_str()).collect();
        for expected in [
            "PATH",
            "HOME",
            "TMPDIR",
            INPUT_ENV,
            OUTPUT_ENV,
            "AH_OPERATION_ID",
        ] {
            assert!(
                names.contains(&expected),
                "{expected} missing from {names:?}"
            );
        }
        for forbidden in [
            "AH_SDK_TOKEN",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GITHUB_TOKEN",
        ] {
            assert!(
                !names.contains(&forbidden),
                "{forbidden} must not reach a script"
            );
        }
        let home = command.env.iter().find(|(name, _)| name == "HOME").unwrap();
        assert!(
            home.1.starts_with(&*dir.path().to_string_lossy()),
            "a private home"
        );
        assert_eq!(command.timeout, Some(Duration::from_secs(5)));
    }

    /// A session of the fleet fixture, with `sandbox` as its task's request.
    fn session_with(sandbox: Option<ah_rest_api_contract::SandboxConfig>) -> Session {
        let fleet: ah_scenario_format::FleetSession =
            serde_json::from_value(serde_json::json!({ "id": "s-op" })).expect("fleet session");
        let agent = crate::mock_fleet::fleet_agent(&fleet).expect("agent");
        let mut session = crate::mock_fleet::fleet_session(&fleet, agent);
        session.sandbox = sandbox;
        session
    }

    /// The server's own executor starts no operation, sandboxed or not, when
    /// one of the server's places forbids it.
    ///
    /// The answer names the task's own refused settings too, before the place.
    ///
    /// Falsifying mutation: `sandbox_for` does not ask.
    #[test]
    #[serial_test::serial(env)]
    fn an_operation_is_refused_for_the_servers_places() {
        let _env = crate::test_env::EnvSnapshot::take();
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("AH_HOME", home.path());
        for name in [
            "XDG_CONFIG_HOME",
            "AH_USER_CONFIG_LOCATION",
            "AH_CHAT_HISTORY_KEY_FILE",
            "AH_RECORDINGS_DIR",
        ] {
            std::env::remove_var(name);
        }
        let on_the_host = || {
            session_with(Some(ah_rest_api_contract::SandboxConfig {
                profile: Some("disabled".into()),
                ..Default::default()
            }))
        };
        assert_eq!(
            sandbox_for(&on_the_host(), None),
            Ok(None),
            "control: it starts"
        );
        std::env::set_var("AH_RECORDINGS_DIR", home.path().join("recordings"));
        for session in [on_the_host(), session_with(None)] {
            let refusal = sandbox_for(&session, None).expect_err("the operation is refused");
            assert!(refusal.starts_with("AH_RECORDINGS_DIR is set"), "{refusal}");
        }
        let everything = session_with(Some(ah_rest_api_contract::SandboxConfig {
            mode: Some(ah_rest_api_contract::SandboxMode::Static),
            blacklist_paths: vec!["/srv/hidden".into()],
            ..Default::default()
        }));
        let refusal = sandbox_for(&everything, None).expect_err("every refusal is named");
        let named = [
            "sandbox.mode \"static\" is not supported",
            "; sandbox.blacklist-paths names \"/srv/hidden\"",
            "; AH_RECORDINGS_DIR is set",
        ]
        .map(|part| refusal.find(part));
        assert!(
            named.iter().all(Option::is_some) && named.is_sorted(),
            "{refusal}"
        );
        assert!(
            sandbox_spec(&session_with(None), None).is_ok(),
            "a run on another host is not refused for this server's places"
        );
    }

    /// SBP-M4 (decided 2026-12-02): an operation runs under the sandbox the
    /// task's agents run under. No request is the launcher's default,
    /// `local`; `disabled`, or an envelope that turns the sandbox off, is the
    /// host. Before, the first ran unsandboxed and the second sandboxed.
    #[test]
    #[serial_test::parallel(env)]
    fn an_operation_runs_under_the_agents_sandbox() {
        let local = sandbox_spec(&session_with(None), None)
            .expect("nothing to refuse")
            .expect("no request runs under local");
        assert_eq!(local.sandbox_type, "local");
        assert!(local.flags.is_empty(), "{:?}", local.flags);

        let disabled = ah_rest_api_contract::SandboxConfig {
            profile: Some("disabled".into()),
            ..Default::default()
        };
        assert_eq!(sandbox_spec(&session_with(Some(disabled)), None), Ok(None));

        let off = ah_rest_api_contract::SubSessionLaunchEnvelope {
            sandbox: false,
            ..Default::default()
        };
        assert_eq!(sandbox_spec(&session_with(None), Some(&off)), Ok(None));

        let restricted = ah_rest_api_contract::SandboxConfig {
            allow_network: Some(false),
            ..Default::default()
        };
        let wrapped = sandbox_spec(&session_with(Some(restricted)), None)
            .expect("nothing to refuse")
            .expect("sandboxed");
        assert_eq!(
            wrapped.flags,
            vec!["--allow-network".to_string(), "false".into()]
        );
    }

    /// An operation's own sandbox takes neither path list, so a run of a task
    /// that names one is refused, in either mode, naming the setting. Controls:
    /// a task without a list, and one that runs on the host.
    #[test]
    #[serial_test::parallel(env)]
    fn an_operation_of_a_task_with_a_path_list_is_refused() {
        let refusal = |sandbox: serde_json::Value| {
            let sandbox = serde_json::from_value(sandbox).expect("a sandbox");
            sandbox_for(&session_with(Some(sandbox)), None)
                .err()
                .filter(|why| why.contains(" names "))
        };
        for mode in ["static", "dynamic"] {
            for key in ["blacklist-paths", "overlay-paths"] {
                let why = refusal(serde_json::json!({ "mode": mode, key: ["/srv/place"] }));
                assert!(
                    why.as_deref().is_some_and(|why| why
                        .contains(&format!("sandbox.{key} names \"/srv/place\""))
                        && why.contains("a run of a task's operation")),
                    "{mode} {key}: the run was not refused: {why:?}"
                );
            }
            assert_eq!(refusal(serde_json::json!({ "mode": mode })), None, "{mode}");
        }
        let host = serde_json::json!({ "profile": "disabled" });
        assert_eq!(refusal(host), None);
    }

    /// The rule itself, for every setting: one the program would run without
    /// is refused by its name, also when the run is on the host, and what the
    /// server fills in for an ordinary task is not refused.
    ///
    /// Falsifying mutations: `sandbox_spec` does not call
    /// `settings_an_operation_drops`, or drops the refusals of
    /// `path_lists_refusal`.
    #[test]
    #[serial_test::parallel(env)]
    fn a_setting_an_operation_would_run_without_is_refused_by_name() {
        let asked = |sandbox: serde_json::Value| {
            session_with(Some(serde_json::from_value(sandbox).expect("a sandbox")))
        };
        let off = ah_rest_api_contract::SubSessionLaunchEnvelope {
            sandbox: false,
            ..Default::default()
        };
        let unsupported = |keys: &str| {
            format!(
                "{keys} is not supported for an operation: the task sets it, but a script or a \
                 registered workflow command would run without it, so the operation was not started"
            )
        };
        let hidden = "sandbox.blacklist-paths names \"/srv/hidden\"".to_string();
        let overlaid = "sandbox.overlay-paths names \"/srv/cache\"".to_string();
        for (sandbox, refusals) in [
            (
                serde_json::json!({"mode": "static", "ro-paths": ["/srv/kept"]}),
                vec![unsupported("sandbox.ro-paths, sandbox.mode \"static\"")],
            ),
            (
                serde_json::json!({"rw-paths": ["/srv/shared"]}),
                vec![unsupported("sandbox.rw-paths")],
            ),
            (
                serde_json::json!({"read-only-workspace": true}),
                vec![unsupported("sandbox.read-only-workspace")],
            ),
            (
                serde_json::json!({"mode": "static"}),
                vec![unsupported("sandbox.mode \"static\"")],
            ),
            (
                serde_json::json!({"mode": "static", "blacklist-paths": ["/srv/hidden"]}),
                vec![unsupported("sandbox.mode \"static\""), hidden.clone()],
            ),
            (
                serde_json::json!({"overlay-paths": ["/srv/cache"]}),
                vec![overlaid.clone()],
            ),
            (
                serde_json::json!({
                    "ro-paths": ["/srv/kept"],
                    "blacklist-paths": ["/srv/hidden"],
                    "overlay-paths": ["/srv/cache"],
                }),
                vec![unsupported("sandbox.ro-paths"), hidden, overlaid],
            ),
        ] {
            for envelope in [None, Some(&off)] {
                let decided = sandbox_spec(&asked(sandbox.clone()), envelope);
                assert!(
                    matches!(&decided, Err(reason)
                        if refusals.iter().all(|refusal| reason.contains(refusal))),
                    "{sandbox} must be refused by name: {decided:?}"
                );
            }
        }

        // Every key the server fills in for a task that names none.
        let defaults = crate::sandbox_defaults::resolve_sandbox_defaults_for_host(
            ah_rest_api_contract::SandboxConfig::default(),
            crate::sandbox_defaults::SandboxHostCapacity::UNKNOWN,
        );
        for envelope in [None, Some(&off)] {
            assert!(
                sandbox_spec(&session_with(Some(defaults.clone())), envelope).is_ok(),
                "an ordinary task's operation is not refused"
            );
        }
        let dynamic = asked(serde_json::json!({"mode": "dynamic", "read-only-workspace": false}));
        assert!(
            sandbox_spec(&dynamic, None).is_ok(),
            "the dynamic mode and an unset restriction are not refused"
        );
    }

    /// An operation of a task stored with a sandbox profile the server does not
    /// support is refused by the profile's name, beside every other refused
    /// setting. Controls: `local` and `disabled`.
    #[test]
    #[serial_test::parallel(env)]
    fn an_operation_under_an_unsupported_sandbox_profile_is_refused() {
        let decided = |sandbox: serde_json::Value| {
            let sandbox = serde_json::from_value(sandbox).expect("a sandbox");
            sandbox_spec(&session_with(Some(sandbox)), None)
        };
        let refused = decided(serde_json::json!({
            "profile": "default-tight",
            "ro-paths": ["/srv/kept"],
        }));
        for named in [
            "sandbox.profile \"default-tight\" is not supported",
            "sandbox.ro-paths",
        ] {
            assert!(
                matches!(&refused, Err(why) if why.contains(named)),
                "the operation must be refused with {named}: {refused:?}"
            );
        }
        for name in ["local", "disabled"] {
            let supported = decided(serde_json::json!({ "profile": name }));
            assert!(supported.is_ok(), "{name}: {supported:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_sandboxed_run_goes_through_ah_sandbox_with_its_flags() {
        let dir = tempfile::tempdir().unwrap();
        let wrap = SandboxWrap {
            ah_binary: "/opt/ah/bin/ah".into(),
            sandbox_type: "local".into(),
            flags: vec!["--allow-network".into(), "false".into()],
        };
        let command = build_command(
            &plan(),
            &files(dir.path()),
            &target().identity(),
            Some(dir.path()),
            Some(&wrap),
            &[],
        );
        assert_eq!(command.program, "/opt/ah/bin/ah");
        let separator = command.args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(
            &command.args[..3],
            &[
                "sandbox".to_string(),
                "--sandbox-profile".into(),
                "local".into()
            ]
        );
        assert!(command.args[..separator].contains(&"--allow-network".to_string()));
        assert!(command.args[..separator].contains(&"--command-status-file".to_string()));
        assert_eq!(command.args[separator + 1], "node");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn outcomes_distinguish_not_started_timeout_failure_and_results() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let finished = |success: bool, code: i32| ContainedOutcome {
            process: if success {
                AgentProcessOutcome::success(Some(code))
            } else {
                AgentProcessOutcome::failure(Some(code), "exited")
            },
            timed_out: false,
            cancelled: false,
            started: true,
        };
        // Exit 0 with no result file: a run that produced nothing.
        assert_eq!(
            outcome_of(&finished(true, 0), &files, None),
            Some(ExecutionOutcome::Exited { result: None })
        );
        std::fs::write(&files.output, br#"{"ok":true}"#).unwrap();
        assert_eq!(
            outcome_of(&finished(true, 0), &files, None),
            Some(ExecutionOutcome::Exited {
                result: Some(serde_json::json!({"ok": true}))
            })
        );
        std::fs::write(&files.output, b"@run-script rm -rf /").unwrap();
        assert!(matches!(
            outcome_of(&finished(true, 0), &files, None),
            Some(ExecutionOutcome::OutputInvalid { .. })
        ));
        assert!(matches!(
            outcome_of(&finished(false, 3), &files, None),
            Some(ExecutionOutcome::Failed {
                exit_code: Some(3),
                ..
            })
        ));
        let timed_out = ContainedOutcome {
            timed_out: true,
            ..finished(false, 137)
        };
        assert_eq!(
            outcome_of(&timed_out, &files, Some(Duration::from_secs(4))),
            Some(ExecutionOutcome::TimedOut { after_seconds: 4 })
        );
        let cancelled = ContainedOutcome {
            cancelled: true,
            ..finished(false, 143)
        };
        assert_eq!(outcome_of(&cancelled, &files, None), None);
        let not_started = ContainedOutcome {
            started: false,
            ..finished(false, 1)
        };
        assert!(matches!(
            outcome_of(&not_started, &files, None),
            Some(ExecutionOutcome::NotStarted { .. })
        ));
        // Under `ah sandbox` on Linux the recorded command status decides;
        // elsewhere no launcher records one, and the launcher's status stands.
        std::fs::write(&files.command_status, br#"{"exitCode":5}"#).unwrap();
        let recorded = if cfg!(target_os = "linux") { 5 } else { 1 };
        assert!(matches!(
            outcome_of(&finished(false, 1), &files, None),
            Some(ExecutionOutcome::Failed {
                exit_code: Some(code),
                ..
            }) if code == recorded
        ));
        // A record believed is one that agrees with the launcher: a success
        // beside a failed launcher, or a failure beside a successful one, is
        // not the command's.
        std::fs::write(&files.command_status, br#"{"exitCode":0}"#).unwrap();
        assert!(matches!(
            outcome_of(&finished(false, 1), &files, None),
            Some(ExecutionOutcome::Failed {
                exit_code: Some(1),
                ..
            })
        ));
        std::fs::write(&files.command_status, br#"{"exitCode":5}"#).unwrap();
        std::fs::write(&files.output, br#"{"ok":true}"#).unwrap();
        assert_eq!(
            outcome_of(&finished(true, 0), &files, None),
            Some(ExecutionOutcome::Exited {
                result: Some(serde_json::json!({"ok": true}))
            })
        );
        // Only a regular file is a record: a link to one is not read.
        #[cfg(unix)]
        {
            let elsewhere = dir.path().join("elsewhere.json");
            std::fs::write(&elsewhere, br#"{"exitCode":0}"#).unwrap();
            std::fs::remove_file(&files.command_status).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &files.command_status).unwrap();
            assert!(matches!(
                outcome_of(&finished(false, 1), &files, None),
                Some(ExecutionOutcome::Failed {
                    exit_code: Some(1),
                    ..
                })
            ));
        }
    }

    /// The command's status is recorded outside the one folder the program
    /// may write (`--mount-rw`), so a status the program writes there is not
    /// taken for the command's: a failed command with a planted
    /// `{"exitCode":0}` in its folder fails.
    ///
    /// Falsifying mutations: put `command_status` in `dir`; believe a record
    /// of success beside a failed launcher.
    #[test]
    #[serial_test::parallel(env)]
    fn a_status_the_program_plants_is_not_the_commands() {
        let base = tempfile::tempdir().unwrap();
        let files = prepare_run_files(&base.path().join("runs"), &plan()).unwrap();
        let wrap = SandboxWrap {
            ah_binary: "/opt/ah/bin/ah".into(),
            sandbox_type: "local".into(),
            flags: Vec::new(),
        };
        let command = build_command(
            &plan(),
            &files,
            &target().identity(),
            Some(base.path()),
            Some(&wrap),
            &[],
        );
        let after = |flag: &str| {
            let at = command.args.iter().position(|arg| arg == flag).unwrap();
            PathBuf::from(&command.args[at + 1])
        };
        let (writable, status) = (after("--mount-rw"), after("--command-status-file"));
        assert_eq!(status, files.command_status);
        assert!(
            !status.starts_with(&writable),
            "the status file {} is in the writable {}",
            status.display(),
            writable.display()
        );
        // What the program can write: everything below `--mount-rw`; and, in
        // a mode that leaves the run's root in reach, a regular record at the
        // real place, which the launcher then fails to replace.
        std::fs::write(writable.join("command-status.json"), br#"{"exitCode":0}"#).unwrap();
        std::fs::write(&files.command_status, br#"{"exitCode":0}"#).unwrap();
        std::fs::write(&files.output, br#"{"ok":true}"#).unwrap();
        let failed = ContainedOutcome {
            process: AgentProcessOutcome::failure(Some(1), "exited"),
            started: true,
            timed_out: false,
            cancelled: false,
        };
        assert!(
            matches!(
                outcome_of(&failed, &files, None),
                Some(ExecutionOutcome::Failed { .. })
            ),
            "a planted status made the failed command succeed"
        );
    }

    #[cfg(target_os = "linux")]
    fn failed_with_1() -> ContainedOutcome {
        ContainedOutcome {
            process: AgentProcessOutcome::failure(Some(1), "exited"),
            timed_out: false,
            cancelled: false,
            started: true,
        }
    }

    /// The exit code of a failed outcome.
    #[cfg(target_os = "linux")]
    fn failure_code(outcome: Option<ExecutionOutcome>) -> Option<i32> {
        match outcome {
            Some(ExecutionOutcome::Failed { exit_code, .. }) => exit_code,
            other => panic!("not a failure: {other:?}"),
        }
    }

    /// A result is a regular file of the run's own folder: a link at its name
    /// or at the folder's, a second name of another file, or a pipe is not
    /// read.
    ///
    /// Falsifying mutation: `read_result` reads `files.output` by its path
    /// (`std::fs::read`), following a link.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_linked_result_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("other");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("output.json"), br#"{"a":"b"}"#).unwrap();
        let files = files(&dir.path().join("run-1"));
        let not_used = |what: &str| {
            let outcome = read_result(&files);
            assert!(
                matches!(outcome, ExecutionOutcome::OutputInvalid { .. }),
                "{what}: {outcome:?}"
            );
        };

        std::os::unix::fs::symlink(outside.join("output.json"), &files.output).unwrap();
        not_used("a link");
        std::fs::remove_file(&files.output).unwrap();
        std::fs::remove_dir_all(&files.dir).unwrap();
        std::os::unix::fs::symlink(&outside, &files.dir).unwrap();
        not_used("a linked folder");
        std::fs::remove_file(&files.dir).unwrap();
        std::fs::create_dir(&files.dir).unwrap();
        std::fs::hard_link(outside.join("output.json"), &files.output).unwrap();
        not_used("a second name of another file");
        std::fs::remove_file(&files.output).unwrap();
        let name = std::ffi::CString::new(files.output.to_string_lossy().into_owned()).unwrap();
        // SAFETY: `name` is a NUL-terminated string alive for the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        not_used("a pipe");
        std::fs::remove_file(&files.output).unwrap();
        std::fs::write(&files.output, b"1").unwrap();
        assert_eq!(
            read_result(&files),
            ExecutionOutcome::Exited {
                result: Some(serde_json::json!(1))
            }
        );
    }

    /// A status record is a regular file of the run's directory: a link at its
    /// name is not followed, whether it leads out of the run or into the
    /// program's own folder; for an operation's run and for a sandbox job.
    ///
    /// Falsifying mutations: `recorded_command_status`, or `CommandStatus::read`
    /// of a sandbox job, reads the record by its path (`std::fs::read`).
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn a_linked_status_record_is_not_used() {
        use crate::sandbox_jobs::CommandStatus;
        let base = tempfile::tempdir().unwrap();
        let files = prepare_run_files(&base.path().join("runs"), &plan()).unwrap();
        let other = base.path().join("other.json");
        let own = files.dir.join("other.json");
        for target in [&other, &own] {
            std::fs::write(target, br#"{"exitCode":5}"#).unwrap();
            std::os::unix::fs::symlink(target, &files.command_status).unwrap();
            let what = target.display();
            assert_eq!(
                failure_code(outcome_of(&failed_with_1(), &files, None)),
                Some(1),
                "{what}"
            );
            assert_eq!(CommandStatus::read(&files.command_status), None, "{what}");
            std::fs::remove_file(&files.command_status).unwrap();
        }
        // The same record, as a regular file at that name, is used.
        std::fs::copy(&other, &files.command_status).unwrap();
        assert_eq!(
            failure_code(outcome_of(&failed_with_1(), &files, None)),
            Some(5)
        );
        assert_eq!(
            CommandStatus::read(&files.command_status).map(|status| status.exit_code),
            Some(Some(5))
        );
    }

    /// A result over its limit is refused, and a status record over its own
    /// (4 KiB) is not used; for an operation's run and for a sandbox job.
    ///
    /// Falsifying mutations: no limit (`u64::MAX`) for the result, for an
    /// operation's status record, or for a sandbox job's.
    #[test]
    #[serial_test::parallel(env)]
    fn a_file_over_its_limit_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(&dir.path().join("run-1"));
        std::fs::write(&files.output, vec![b' '; MAX_EXECUTION_RESULT_BYTES + 1]).unwrap();
        let outcome = read_result(&files);
        assert!(
            matches!(&outcome, ExecutionOutcome::OutputInvalid { detail } if detail.contains("limit")),
            "{outcome:?}"
        );
        #[cfg(target_os = "linux")]
        {
            use crate::sandbox_jobs::CommandStatus;
            let padded = |pad: usize| format!(r#"{{"exitCode":5}}{}"#, " ".repeat(pad));
            std::fs::write(
                &files.command_status,
                padded(COMMAND_STATUS_LIMIT_BYTES as usize),
            )
            .unwrap();
            assert_eq!(
                failure_code(outcome_of(&failed_with_1(), &files, None)),
                Some(1)
            );
            assert_eq!(CommandStatus::read(&files.command_status), None);
            // Within the limit, the same record is used.
            std::fs::write(&files.command_status, padded(64)).unwrap();
            assert_eq!(
                failure_code(outcome_of(&failed_with_1(), &files, None)),
                Some(5)
            );
            assert_eq!(
                CommandStatus::read(&files.command_status).map(|status| status.exit_code),
                Some(Some(5))
            );
        }
    }

    /// What is judged and read is the file that was opened: a link put at the
    /// result's or the status record's name once it is open is neither
    /// followed nor looked at.
    ///
    /// Falsifying mutations: `WorkspaceFiles::read` reads the path again after
    /// the open; `WorkspaceFiles::open_file` judges the path, not the open
    /// file.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_link_swapped_in_after_the_open_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(&dir.path().join("run-1"));
        let swap = |name: &Path, content: &[u8]| {
            let other = dir.path().join("other");
            std::fs::write(&other, content).unwrap();
            let (name, moved) = (name.to_path_buf(), dir.path().join("moved"));
            crate::workspace_files::opened::then(move || {
                std::fs::rename(&name, moved).unwrap();
                std::os::unix::fs::symlink(other, &name).unwrap();
            });
        };
        let swapped = |name: &Path| {
            let found = std::fs::symlink_metadata(name).unwrap();
            assert!(found.file_type().is_symlink(), "no link was swapped in");
            std::fs::remove_file(name).unwrap();
        };

        std::fs::write(&files.output, br#""opened""#).unwrap();
        swap(&files.output, br#""swapped in""#);
        assert_eq!(
            read_result(&files),
            ExecutionOutcome::Exited {
                result: Some(serde_json::json!("opened"))
            }
        );
        swapped(&files.output);
        #[cfg(target_os = "linux")]
        {
            std::fs::write(&files.command_status, br#"{"exitCode":5}"#).unwrap();
            swap(&files.command_status, br#"{"exitCode":0}"#);
            assert_eq!(
                failure_code(outcome_of(&failed_with_1(), &files, None)),
                Some(5)
            );
            swapped(&files.command_status);
        }
    }

    /// A run's folders are new, and its input and script are written in them
    /// following no link.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_runs_folders_are_new_and_its_files_follow_no_link() {
        use std::os::unix::fs::symlink;
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("run-1");
        make_run_folders(&root).unwrap();
        let taken = base.path().join("link");
        symlink(&root, &taken).unwrap();
        for name in [&root, &taken] {
            let error = make_run_folders(name).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        }

        let other = base.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("file"), "kept").unwrap();
        let script = plan().script.unwrap().file_name;
        let dir = root.join(RUN_FOLDER);
        for name in ["input.json", script.as_str()] {
            let link = dir.join(name);
            symlink(other.join("file"), &link).unwrap();
            assert!(write_run_files(root.clone(), &plan()).is_err(), "{name}");
            std::fs::remove_file(link).unwrap();
        }
        std::fs::rename(&dir, base.path().join("moved")).unwrap();
        symlink(&other, &dir).unwrap();
        assert!(write_run_files(root, &plan()).is_err());
        assert_eq!(std::fs::read(other.join("file")).unwrap(), b"kept");
        assert_eq!(std::fs::read_dir(&other).unwrap().count(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn run_files_live_in_a_private_directory() {
        let base = tempfile::tempdir().unwrap();
        let files = prepare_run_files(&base.path().join("runs"), &plan()).unwrap();
        assert!(files.dir.starts_with(&files.root) && files.root.starts_with(base.path()));
        assert_eq!(std::fs::read_to_string(&files.input).unwrap(), r#"{"a":1}"#);
        assert_eq!(
            std::fs::read_to_string(files.script.as_ref().unwrap()).unwrap(),
            "x"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for dir in [&files.root, &files.dir] {
                let mode = std::fs::metadata(dir).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o700);
            }
        }
    }

    /// The directory all runs lie in is private to this user and no link.
    ///
    /// Falsifying mutation: `prepare_run_files` makes `base` without checking
    /// it (`std::fs::create_dir_all`).
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_runs_folder_is_private_and_no_link() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = tempfile::tempdir().unwrap();
        let runs = base.path().join("runs");
        assert!(prepare_run_files(&runs, &plan()).is_ok());
        let link = base.path().join("link");
        std::os::unix::fs::symlink(&runs, &link).unwrap();
        assert!(prepare_run_files(&link, &plan()).is_err(), "a link");
        let open = base.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare_run_files(&open, &plan()).is_err(), "open to others");
    }
}
