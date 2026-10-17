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
//!    `PATH` to find its interpreter. When the task's sessions are sandboxed,
//!    so is the program (`ah sandbox`); when that is not possible it does not
//!    run at all. Input arrives as a JSON file (`AH_OPERATION_INPUT`); the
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

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_core::agent_executor::{ContainedCommand, ContainedOutcome};
use ah_local_db::{Database, TaskOperationStore, TenantContext};
use ah_rest_api_contract::Session;
use ah_rest_api_contract::workflow::{CreateOperationRequest, OperationStatus, bytes_digest};
use serde_json::Value;

use crate::operation_registry::{OperationsConfig, program_digest};
use crate::task_operations::{
    EXECUTION_LABEL, ExecutionOutcome, ExecutionReport, MAX_EXECUTION_RESULT_BYTES,
    OPERATION_ATTEMPT_LABEL, OPERATION_LABEL, StoredOperation, settle_from_report,
};

/// The environment variable naming the input file.
pub const INPUT_ENV: &str = "AH_OPERATION_INPUT";
/// The environment variable naming the file the program writes its result to.
pub const OUTPUT_ENV: &str = "AH_OPERATION_OUTPUT";
/// How many times [`record_report`] re-reads after losing a compare-and-swap.
const MAX_REPORT_ROUNDS: usize = 16;
/// The `PATH` an execution gets when the executor itself has none.
const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// What an executor needs to run executions.
#[derive(Debug, Clone)]
pub struct ExecutionSettings {
    /// The registered workflow commands.
    pub operations: Arc<OperationsConfig>,
    /// How long the executor's lease on a running execution is honoured.
    pub lease: Duration,
    /// This executor instance's identity in the leases it renews.
    pub owner: String,
}

impl ExecutionSettings {
    /// Settings for an executor instance with a fresh identity.
    pub fn new(operations: Arc<OperationsConfig>, lease: Duration) -> Self {
        Self {
            operations,
            lease,
            owner: format!("executor:{}:{}", std::process::id(), uuid::Uuid::new_v4()),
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

/// Resolve what the operation runs and verify it against its pin.
pub fn plan(stored: &StoredOperation, operations: &OperationsConfig) -> Result<Planned, String> {
    let request = stored.request()?;
    let pinned = stored.record.pinned.as_ref();
    Ok(match request {
        CreateOperationRequest::Script(script) => {
            let actual = bytes_digest(script.asset.content.as_bytes());
            let pinned_digest = pinned.map(|pinned| pinned.digest.as_str());
            if actual != script.asset.digest || pinned_digest != Some(actual.as_str()) {
                return Ok(Planned::Refused(ExecutionOutcome::AssetMismatch {
                    detail: format!(
                        "script '{}' hashes to {actual}, but the operation pinned {}",
                        script.asset.path,
                        pinned_digest.unwrap_or("nothing")
                    ),
                }));
            }
            Planned::Run(ExecutionPlan {
                operation_key: stored.record.key.clone(),
                program: script.asset.interpreter.program().to_string(),
                args: vec![SCRIPT_PLACEHOLDER.to_string()],
                script: Some(ScriptFile {
                    file_name: script_file_name(&script.asset.path),
                    content: script.asset.content.clone(),
                }),
                input: script.input.clone().unwrap_or(Value::Null),
                timeout: script.timeout_seconds.map(Duration::from_secs),
            })
        }
        CreateOperationRequest::Workflow(workflow) => {
            let Ok(command) = operations.workflow_command(&workflow.command) else {
                return Ok(Planned::Refused(ExecutionOutcome::NotStarted {
                    detail: format!(
                        "workflow command '{}' is no longer registered",
                        workflow.command
                    ),
                }));
            };
            let pinned_digest = pinned.map(|pinned| pinned.digest.as_str());
            match program_digest(&command.program) {
                Ok(actual) if pinned_digest == Some(actual.as_str()) => {}
                Ok(actual) => {
                    return Ok(Planned::Refused(ExecutionOutcome::AssetMismatch {
                        detail: format!(
                            "registered command '{}' ({}) hashes to {actual} now, but the \
                             operation pinned {}",
                            workflow.command,
                            command.program.display(),
                            pinned_digest.unwrap_or("nothing")
                        ),
                    }));
                }
                Err(reason) => {
                    return Ok(Planned::Refused(ExecutionOutcome::AssetMismatch {
                        detail: format!(
                            "registered command '{}' cannot be verified against its pin: {reason}",
                            workflow.command
                        ),
                    }));
                }
            }
            let program_path = command.program.to_string_lossy().into_owned();
            let (program, mut args) = match command.interpreter {
                Some(interpreter) => (interpreter.program().to_string(), vec![program_path]),
                None => (program_path, Vec::new()),
            };
            args.extend(command.args.iter().cloned());
            args.extend(workflow.args.iter().cloned());
            Planned::Run(ExecutionPlan {
                operation_key: stored.record.key.clone(),
                program,
                args,
                script: None,
                input: workflow.input.clone().unwrap_or(Value::Null),
                timeout: workflow.timeout_seconds.map(Duration::from_secs).or(command.timeout),
            })
        }
        other => {
            return Err(format!(
                "operation {} of kind {} has no execution",
                stored.record.id,
                other.kind()
            ));
        }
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
#[derive(Debug, Clone)]
pub struct RunFiles {
    pub dir: PathBuf,
    pub input: PathBuf,
    pub output: PathBuf,
    pub script: Option<PathBuf>,
    pub command_status: PathBuf,
}

/// Create the run's private directory and write its input (and script).
pub fn prepare_run_files(base: &Path, plan: &ExecutionPlan) -> std::io::Result<RunFiles> {
    let dir = base.join(uuid::Uuid::new_v4().to_string());
    create_private_dir(base)?;
    create_private_dir(&dir)?;
    create_private_dir(&dir.join("home"))?;
    create_private_dir(&dir.join("tmp"))?;
    let input = dir.join("input.json");
    std::fs::write(
        &input,
        serde_json::to_vec(&plan.input).map_err(std::io::Error::other)?,
    )?;
    let script = match plan.script.as_ref() {
        Some(script) => {
            let path = dir.join(&script.file_name);
            std::fs::write(&path, script.content.as_bytes())?;
            Some(path)
        }
        None => None,
    };
    Ok(RunFiles {
        output: dir.join("output.json"),
        command_status: dir.join("command-status.json"),
        input,
        script,
        dir,
    })
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    match std::fs::DirBuilder::new().mode(0o700).recursive(true).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// The command a planned run starts: the program with its arguments (the
/// script path substituted), in `cwd`, with an environment built from nothing
/// but what the run needs — and wrapped in `ah sandbox` when the task's
/// sessions are sandboxed.
pub fn build_command(
    plan: &ExecutionPlan,
    files: &RunFiles,
    target: &ExecutionTarget,
    cwd: Option<&Path>,
    sandbox: Option<&SandboxWrap>,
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
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_else(|_| DEFAULT_PATH.to_string()),
        ),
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
                "--type".to_string(),
                wrap.sandbox_type.clone(),
            ];
            wrapped.extend(wrap.flags.iter().cloned());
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

/// The sandbox a run of `session` needs: `Some` when the task's sessions are
/// sandboxed (its launch envelope turns the sandbox on, or the session carries
/// a sandbox configuration). `Err` when one is needed but `ah sandbox` cannot
/// be found — the run is then refused rather than run unsandboxed.
pub fn sandbox_for(
    session: &Session,
    envelope: Option<&ah_rest_api_contract::SubSessionLaunchEnvelope>,
) -> Result<Option<SandboxWrap>, String> {
    let from_envelope = envelope.filter(|envelope| envelope.sandbox);
    let from_session = session.sandbox.as_ref();
    if from_envelope.is_none() && from_session.is_none() {
        return Ok(None);
    }
    let mut flags = Vec::new();
    if let Some(config) = from_session {
        flags.extend(ah_core::AgentExecutor::sandbox_config_to_cli_args(config));
    }
    if let Some(envelope) = from_envelope {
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
    let ah_binary = ah_core::agent_executor::ah_full_path().map_err(|reason| {
        format!(
            "the task's sessions run sandboxed, so this execution must too, but the ah launcher \
             that provides `ah sandbox` cannot be found: {reason}"
        )
    })?;
    Ok(Some(SandboxWrap {
        ah_binary,
        sandbox_type: from_envelope
            .and_then(|envelope| envelope.sandbox_type.clone())
            .unwrap_or_else(|| "local".to_string()),
        flags,
    }))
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
    // Under `ah sandbox` the launcher's own status is 0/1; the command's
    // status, when the launcher recorded it, is the authority.
    let recorded_status = std::fs::read(&files.command_status)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let exit_code = recorded_status
        .as_ref()
        .and_then(|status| status.get("exitCode"))
        .and_then(Value::as_i64)
        .and_then(|code| i32::try_from(code).ok())
        .or(contained.process.exit_code);
    let succeeded = match recorded_status.as_ref() {
        Some(_) => exit_code == Some(0),
        None => contained.process.success,
    };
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
    Some(read_result(&files.output))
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

/// The result a successful run wrote, checked for size and syntax.
fn read_result(output: &Path) -> ExecutionOutcome {
    let metadata = match std::fs::metadata(output) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ExecutionOutcome::Exited { result: None };
        }
        Err(error) => {
            return ExecutionOutcome::OutputInvalid {
                detail: format!("the result file cannot be read: {error}"),
            };
        }
    };
    if metadata.len() > MAX_EXECUTION_RESULT_BYTES as u64 {
        return ExecutionOutcome::OutputInvalid {
            detail: format!(
                "the result is {} bytes; the limit is {MAX_EXECUTION_RESULT_BYTES}",
                metadata.len()
            ),
        };
    }
    match std::fs::read(output) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(result) => ExecutionOutcome::Exited {
                result: Some(result),
            },
            Err(error) => ExecutionOutcome::OutputInvalid {
                detail: format!("the result file is not JSON: {error}"),
            },
        },
        Err(error) => ExecutionOutcome::OutputInvalid {
            detail: format!("the result file cannot be read: {error}"),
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
    let stored = target.load(db).await?;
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

    fn files(dir: &Path) -> RunFiles {
        RunFiles {
            dir: dir.to_path_buf(),
            input: dir.join("input.json"),
            output: dir.join("output.json"),
            script: Some(dir.join("verify.mjs")),
            command_status: dir.join("command-status.json"),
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

    #[test]
    fn script_file_names_cannot_escape_the_run_directory() {
        assert_eq!(script_file_name("scripts/verify.mjs"), "verify.mjs");
        assert_eq!(script_file_name("a/..hidden"), "hidden");
        assert_eq!(script_file_name("we ird$name.py"), "we_ird_name.py");
        assert_eq!(script_file_name("..."), "script");
    }

    #[test]
    fn the_environment_is_built_from_nothing_and_carries_no_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let command = build_command(
            &plan(),
            &files(dir.path()),
            &target(),
            Some(dir.path()),
            None,
        );
        assert_eq!(command.program, "node");
        assert_eq!(
            command.args,
            vec![
                dir.path().join("verify.mjs").to_string_lossy().into_owned(),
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

    #[test]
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
            &target(),
            Some(dir.path()),
            Some(&wrap),
        );
        assert_eq!(command.program, "/opt/ah/bin/ah");
        let separator = command.args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(
            &command.args[..3],
            &["sandbox".to_string(), "--type".into(), "local".into()]
        );
        assert!(command.args[..separator].contains(&"--allow-network".to_string()));
        assert!(command.args[..separator].contains(&"--command-status-file".to_string()));
        assert_eq!(command.args[separator + 1], "node");
    }

    #[test]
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
        // Under `ah sandbox` the recorded command status decides.
        std::fs::write(&files.command_status, br#"{"exitCode":5}"#).unwrap();
        assert!(matches!(
            outcome_of(&finished(false, 1), &files, None),
            Some(ExecutionOutcome::Failed {
                exit_code: Some(5),
                ..
            })
        ));
    }

    #[test]
    fn an_oversized_result_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("output.json");
        std::fs::write(&output, vec![b' '; MAX_EXECUTION_RESULT_BYTES + 1]).unwrap();
        assert!(matches!(
            read_result(&output),
            ExecutionOutcome::OutputInvalid { detail } if detail.contains("limit")
        ));
    }

    #[test]
    fn run_files_live_in_a_private_directory() {
        let base = tempfile::tempdir().unwrap();
        let files = prepare_run_files(base.path(), &plan()).unwrap();
        assert!(files.dir.starts_with(base.path()));
        assert_eq!(std::fs::read_to_string(&files.input).unwrap(), r#"{"a":1}"#);
        assert_eq!(
            std::fs::read_to_string(files.script.as_ref().unwrap()).unwrap(),
            "x"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&files.dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }
}
