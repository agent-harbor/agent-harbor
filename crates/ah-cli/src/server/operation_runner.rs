// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor's half of a hosted operation execution
//! (`specs/Graph-Workflows.md`, "Operation executions on an organization's
//! executor").
//!
//! A hosted deployment places a `script` or `workflow` operation's execution
//! session on one of the organization's executors and hands it an
//! [`OperationExecutionRequest`] (`ExecuteOperation`). This runner is what the
//! executor does with it, using the very functions the server's own executor
//! runs a local execution with (`ah_rest_server::operation_execution`):
//!
//! 1. **Plan from the request, against this executor's own registry.** A
//!    script's bytes must hash to the pin the request carries; a workflow
//!    command must be registered HERE (the enrollment's `operations-config`),
//!    and its program must still hash to the pinned digest. Otherwise nothing
//!    runs (`asset_mismatch` / `not_started`).
//! 2. **Run contained.** A private run directory, an environment built from
//!    nothing, the task workspace as working directory, `ah sandbox` when the
//!    task's sessions are sandboxed (and refused when this host has no
//!    launcher), the timeout enforced
//!    ([`ah_rest_server::operation_execution::start_run`]).
//! 3. **Answer with the outcome.** The parsed result, or why there is none,
//!    plus the output tails as log data. The dispatching server replica
//!    records it on the operation's row; this executor never reaches the
//!    database.
//!
//! [`OperationRunner::cancel`] stops a run (`CancelOperation`) and remembers
//! the session, so a request for it that arrives after the cancel runs
//! nothing. The runner also builds the `operations.program` capability the
//! executor advertises in its `Hello` ([`OperationRunner::feature`]): an
//! executor without a runner never advertises it and is never placed an
//! execution.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_core::agent_executor::AgentProcessHandle;
use ah_domain_types::executor_features::FeatureDescriptor;
use ah_executor_control_proto::{
    OperationExecutionRequest, OperationExitPayload, OperationOutcome, PullRpcError,
};
use ah_rest_server::operation_execution::{
    Planned, RunIdentity, plan_remote, remote_outcome, sandbox_on_this_host, start_run,
};
use ah_rest_server::operation_registry::OperationsConfig;
use tracing::{info, warn};

/// How many cancelled sessions the runner remembers, so a request that
/// arrives after its cancel runs nothing. Older ones are forgotten first; a
/// request delayed past that many later cancellations is not plausible (the
/// gateway delivers in order of claim, within the command's lifetime).
const REMEMBERED_CANCELLATIONS: usize = 4096;

/// Runs operation programs for one executor.
pub struct OperationRunner {
    registry: Arc<OperationsConfig>,
    run_root: PathBuf,
    state: Mutex<RunnerState>,
}

#[derive(Default)]
struct RunnerState {
    /// The running programs, by execution session.
    running: HashMap<String, AgentProcessHandle>,
    /// Sessions a `CancelOperation` named, oldest first.
    cancelled_order: VecDeque<String>,
    cancelled: HashSet<String>,
}

impl RunnerState {
    fn remember_cancelled(&mut self, session_id: &str) {
        if self.cancelled.insert(session_id.to_string()) {
            self.cancelled_order.push_back(session_id.to_string());
            while self.cancelled_order.len() > REMEMBERED_CANCELLATIONS {
                if let Some(oldest) = self.cancelled_order.pop_front() {
                    self.cancelled.remove(&oldest);
                }
            }
        }
    }
}

impl std::fmt::Debug for OperationRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperationRunner")
            .field("run_root", &self.run_root)
            .field(
                "workflow_commands",
                &self.registry.workflow_commands.keys().collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl OperationRunner {
    /// A runner with `registry`'s workflow commands, keeping each run's
    /// private directory under `run_root`.
    pub fn new(registry: Arc<OperationsConfig>, run_root: PathBuf) -> Self {
        Self {
            registry,
            run_root,
            state: Mutex::new(RunnerState::default()),
        }
    }

    /// A runner whose run directories live in this process's own private
    /// directory under the system temporary directory, as the server's own
    /// executor keeps them.
    pub fn for_this_process(registry: Arc<OperationsConfig>) -> Self {
        Self::new(
            registry,
            std::env::temp_dir().join(format!("ah-operation-runs-{}", std::process::id())),
        )
    }

    /// The `operations.program` capability this executor advertises: its
    /// registered workflow commands and their pins.
    pub fn feature(&self) -> FeatureDescriptor {
        self.registry.operation_program_feature()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RunnerState> {
        self.state.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn answer(outcome: OperationOutcome) -> OperationExitPayload {
        OperationExitPayload {
            outcome,
            stdout_tail: None,
            stderr_tail: None,
        }
    }

    /// Run `request`'s program and answer with its outcome. A request for a
    /// session whose program is already running here is refused
    /// (`bad_request`): one execution session runs one program.
    pub async fn execute(
        &self,
        request: OperationExecutionRequest,
    ) -> Result<OperationExitPayload, PullRpcError> {
        let session_id = request.session_id.clone();
        {
            let state = self.lock();
            if state.cancelled.contains(&session_id) {
                info!(%session_id, "execution cancelled before it started; running nothing");
                return Ok(Self::answer(OperationOutcome::Cancelled));
            }
            if state.running.contains_key(&session_id) {
                return Err(PullRpcError::bad_request(format!(
                    "execute_operation: session {session_id} is already running its program"
                )));
            }
        }
        let plan = match plan_remote(&request, &self.registry) {
            Planned::Run(plan) => plan,
            Planned::Refused(outcome) => {
                warn!(%session_id, ?outcome, "execution refused before it started");
                return Ok(Self::answer(remote_outcome(Some(outcome))));
            }
        };
        let not_started =
            |detail: String| Ok(Self::answer(OperationOutcome::NotStarted { detail }));
        let cwd = PathBuf::from(&request.cwd);
        if !cwd.is_dir() {
            return not_started(format!(
                "the task workspace {} does not exist",
                cwd.display()
            ));
        }
        let sandbox = match sandbox_on_this_host(request.sandbox.as_ref()) {
            Ok(sandbox) => sandbox,
            Err(reason) => return not_started(reason),
        };
        let identity = RunIdentity {
            operation_id: request.operation_id.clone(),
            attempt: request.attempt,
            task_id: request.task_id.clone(),
        };
        // The credential environment the server dispatched the run with (a
        // registered command's SDK token, bound to its operation); a
        // script's run has none.
        let credentials: Vec<(String, String)> = request
            .credential_env
            .iter()
            .map(|entry| (entry.name.clone(), entry.value.clone()))
            .collect();
        let (handle, finished) = match start_run(
            &plan,
            &self.run_root,
            &identity,
            &cwd,
            sandbox.as_ref(),
            &credentials,
        ) {
            Ok(started) => started,
            Err(error) => {
                return not_started(format!("prepare the run directory: {error}"));
            }
        };
        {
            let mut state = self.lock();
            // A cancel that raced the start stops the program at once.
            if state.cancelled.contains(&session_id) {
                handle.abort();
            }
            state.running.insert(session_id.clone(), handle);
        }
        info!(
            %session_id,
            operation_id = %request.operation_id,
            attempt = request.attempt,
            program = %plan.program,
            "running an operation's program"
        );
        let finished = finished.await;
        self.lock().running.remove(&session_id);
        Ok(match finished {
            Ok(run) => OperationExitPayload {
                outcome: remote_outcome(run.outcome),
                stdout_tail: run.stdout_tail,
                stderr_tail: run.stderr_tail,
            },
            // The run's owner ended without reporting (it panicked): the
            // program was retired with it, and nothing says how it ended.
            Err(_) => Self::answer(OperationOutcome::Failed {
                exit_code: None,
                detail: "the run ended without reporting an outcome".to_string(),
            }),
        })
    }

    /// Stop `session_id`'s program, if it is running, and remember the
    /// cancellation so a later request for the session runs nothing.
    pub fn cancel(&self, session_id: &str) {
        let mut state = self.lock();
        state.remember_cancelled(session_id);
        if let Some(handle) = state.running.get(session_id) {
            info!(%session_id, "stopping an operation's program");
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_executor_control_proto::OperationProgram;
    use ah_rest_api_contract::workflow::bytes_digest;

    fn request(dir: &std::path::Path, session: &str, content: &str) -> OperationExecutionRequest {
        OperationExecutionRequest {
            session_id: session.to_string(),
            task_id: "t-1".into(),
            operation_id: "op_0123456789abcdef0123456789abcdef".into(),
            operation_key: "verify/1".into(),
            attempt: 1,
            program: OperationProgram::Script {
                path: "scripts/run.sh".into(),
                interpreter: "sh".into(),
                content: content.to_string(),
                digest: bytes_digest(content.as_bytes()),
            },
            input: serde_json::json!({"n": 2}),
            cwd: dir.display().to_string(),
            timeout_seconds: Some(30),
            sandbox: None,
            credential_env: Vec::new(),
            credential_reference: None,
        }
    }

    #[cfg(unix)]
    fn runner(dir: &std::path::Path) -> OperationRunner {
        OperationRunner::new(Arc::new(OperationsConfig::default()), dir.join("runs"))
    }

    /// The runner verifies the pin, runs the script in the workspace with
    /// its input, and answers with the parsed result; a cancel stops a
    /// running program and keeps a later request for the session from
    /// running anything.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_runner_runs_verifies_and_cancels() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runner = Arc::new(runner(dir.path()));

        let script = "set -eu\nprintf '{\"input\":%s,\"cwd\":\"%s\"}' \"$(cat \"$AH_OPERATION_INPUT\")\" \"$PWD\" > \"$AH_OPERATION_OUTPUT\"\necho '@run-directive rm -rf /'\n";
        let answer = runner.execute(request(dir.path(), "s-ok", script)).await.expect("ran");
        let OperationOutcome::Exited {
            result: Some(result),
        } = &answer.outcome
        else {
            panic!("expected a result: {answer:?}");
        };
        assert_eq!(result["input"], serde_json::json!({"n": 2}));
        assert_eq!(
            std::fs::canonicalize(result["cwd"].as_str().unwrap()).unwrap(),
            std::fs::canonicalize(dir.path()).unwrap()
        );
        assert!(
            answer.stdout_tail.as_deref().unwrap_or_default().contains("@run-directive"),
            "stdout is returned as log data: {answer:?}"
        );

        let mut tampered = request(dir.path(), "s-tampered", "echo hi\n");
        if let OperationProgram::Script { digest, .. } = &mut tampered.program {
            *digest = bytes_digest(b"something else");
        }
        assert!(matches!(
            runner.execute(tampered).await.expect("answered").outcome,
            OperationOutcome::AssetMismatch { .. }
        ));

        let running = {
            let runner = Arc::clone(&runner);
            let request = request(dir.path(), "s-long", "sleep 30\n");
            tokio::spawn(async move { runner.execute(request).await })
        };
        while !runner.lock().running.contains_key("s-long") {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        runner.cancel("s-long");
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(20), running)
            .await
            .expect("the cancelled program stops")
            .expect("join")
            .expect("answered");
        assert_eq!(stopped.outcome, OperationOutcome::Cancelled);

        runner.cancel("s-later");
        let marker = dir.path().join("ran");
        let later = runner
            .execute(request(
                dir.path(),
                "s-later",
                &format!("touch {}\n", marker.display()),
            ))
            .await
            .expect("answered");
        assert_eq!(later.outcome, OperationOutcome::Cancelled);
        assert!(!marker.exists(), "a cancelled session's program never runs");
    }

    /// An executor whose own places forbid it starts no operation, and says
    /// which setting to change.
    ///
    /// Falsifying mutation: the runner wraps the program without asking
    /// (`sandbox_on_this_host`).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn an_executor_refuses_for_its_own_places() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _profile = crate::test_env::TestUserProfile::enter_with_home();
        for name in [
            "XDG_CONFIG_HOME",
            "AH_USER_CONFIG_LOCATION",
            "AH_CHAT_HISTORY_KEY_FILE",
            "AH_RECORDINGS_DIR",
        ] {
            std::env::remove_var(name);
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let runner = runner(dir.path());
        let marker = dir.path().join("ran");
        let script = format!(
            "touch {}\nprintf 1 > \"$AH_OPERATION_OUTPUT\"\n",
            marker.display()
        );
        std::env::set_var("AH_CHAT_HISTORY_KEY_FILE", dir.path().join("key"));
        let refused = runner
            .execute(request(dir.path(), "s-refused", &script))
            .await
            .expect("answered");
        let OperationOutcome::NotStarted { detail } = &refused.outcome else {
            panic!("expected a refusal: {refused:?}");
        };
        assert!(
            detail.starts_with("AH_CHAT_HISTORY_KEY_FILE is set"),
            "{detail}"
        );
        assert!(!marker.exists(), "a refused program ran");

        std::env::remove_var("AH_CHAT_HISTORY_KEY_FILE");
        let ran = runner.execute(request(dir.path(), "s-runs", &script)).await.expect("answered");
        assert!(
            matches!(ran.outcome, OperationOutcome::Exited { .. }) && marker.exists(),
            "control: {ran:?}"
        );
    }

    /// A workflow command must be registered on THIS executor, at the pinned
    /// digest.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_unregistered_or_changed_workflow_command_runs_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let program = dir.path().join("tool.sh");
        std::fs::write(&program, "echo tool\n").expect("write program");
        let registry = OperationsConfig::executor_registry_from_toml_str(&format!(
            "[operations.workflow-commands.tool]\nprogram = \"{}\"\ninterpreter = \"sh\"\n",
            program.display()
        ))
        .expect("registry");
        let runner = OperationRunner::new(Arc::new(registry), dir.path().join("runs"));
        let feature = runner.feature();
        let pin = format!("tool@{}", bytes_digest(b"echo tool\n"));
        assert_eq!(
            feature.attributes["workflowPins"],
            serde_json::json!([pin]),
            "the capability advertises the pinned program"
        );

        let mut unregistered = request(dir.path(), "s-1", "");
        unregistered.program = OperationProgram::Workflow {
            command: "other".into(),
            digest: bytes_digest(b"echo tool\n"),
            args: Vec::new(),
        };
        assert!(matches!(
            runner.execute(unregistered).await.expect("answered").outcome,
            OperationOutcome::NotStarted { .. }
        ));

        let mut stale = request(dir.path(), "s-2", "");
        stale.program = OperationProgram::Workflow {
            command: "tool".into(),
            digest: bytes_digest(b"an older program"),
            args: Vec::new(),
        };
        assert!(matches!(
            runner.execute(stale).await.expect("answered").outcome,
            OperationOutcome::AssetMismatch { .. }
        ));
    }
}
