// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_scenario_format::{Scenario, ScenarioLoader, ScenarioSource, TimelineEvent};
use anyhow::{Context, Result, bail, ensure};
use ide_e2e_harness::LlmMockServer;
use serde::Deserialize;
use serde_json::{Value, json};
use serial_test::serial;
use sha2::{Digest, Sha256};
use uuid::Uuid;

const EXPECTED_SCENARIOS: &[&str] = &[
    "branch-switch-with-change-manifest.yaml",
    "cross-task-preview.yaml",
    "feedback-request-delayed-response.yaml",
    "feedback-request-immediate-response.yaml",
    "heartbeat-late-response.yaml",
    "long-running-task-with-checkpoints.yaml",
    "multi-agent-task-stream-switching.yaml",
    "presence-change-mid-task.yaml",
    "remote-branch-import.yaml",
    "single-task-impl-then-review.yaml",
    "two-milestone-with-fleet.yaml",
];

struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(test_name: &str) -> Result<Self> {
        let dir = workspace_root()
            .context("finding workspace root for test logs")?
            .join("target")
            .join("test-logs")
            .join("ide-e2e-harness");
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(format!("{test_name}-{}.log", Uuid::new_v4()));
        let mut file = fs::File::create(&path)
            .with_context(|| format!("creating test log {}", path.display()))?;
        writeln!(file, "test={test_name}")?;
        Ok(Self { path, file })
    }

    fn line(&mut self, line: impl AsRef<str>) -> Result<()> {
        writeln!(self.file, "{}", line.as_ref())?;
        Ok(())
    }

    fn failure_context(&self) -> String {
        let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", self.path.display())
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorScenarioDocument {
    name: String,
    editor_assertions: EditorAssertions,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditorAssertions {
    version: u32,
    kickoff: KickoffAssertion,
    tasks: Vec<TaskAssertion>,
    sessions: Vec<SessionAssertion>,
    activity_cards: Vec<ActivityCardAssertion>,
    branches: Vec<BranchAssertion>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KickoffAssertion {
    role: String,
    prompt: String,
    expected_response_contains: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskAssertion {
    id: String,
    title: String,
    expected_status: String,
    #[serde(default)]
    session_ids: Vec<String>,
    #[serde(default)]
    branch_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionAssertion {
    id: String,
    role: String,
    task_id: String,
    branch_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityCardAssertion {
    sequence: u32,
    session_id: String,
    #[serde(rename = "type")]
    card_type: String,
    text_contains: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BranchAssertion {
    id: String,
    task_id: String,
    mount_path: String,
    #[serde(default)]
    expected_files: Vec<FileHashAssertion>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileHashAssertion {
    path: String,
    hash_algorithm: String,
    hash_input: String,
    content_sha256: String,
}

fn workspace_root() -> Result<PathBuf> {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|path| path.join("Justfile").exists())
        .map(Path::to_path_buf)
        .context("finding workspace root")
}

fn scenarios_dir() -> Result<PathBuf> {
    Ok(workspace_root()?.join("tests").join("ide-e2e").join("scenarios"))
}

fn scenario_paths() -> Result<Vec<PathBuf>> {
    let dir = scenarios_dir()?;
    ensure!(dir.is_dir(), "missing scenario directory {}", dir.display());
    ensure!(
        dir.join("README.md").is_file(),
        "missing scenario README in {}",
        dir.display()
    );

    let mut paths = fs::read_dir(&dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("listing {}", dir.display()))?;
    paths.retain(|path| path.extension().and_then(|ext| ext.to_str()) == Some("yaml"));
    paths.sort();

    let names = paths
        .iter()
        .map(|path| path.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_string())
        .collect::<Vec<_>>();
    ensure!(
        names == EXPECTED_SCENARIOS,
        "scenario set mismatch: expected {:?}, got {:?}",
        EXPECTED_SCENARIOS,
        names
    );

    Ok(paths)
}

fn load_editor_document(path: &Path) -> Result<EditorScenarioDocument> {
    let contents =
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_yaml::from_str(&contents).with_context(|| format!("parsing {}", path.display()))
}

#[tokio::test]
async fn test_scenario_yaml_lint_all() -> Result<()> {
    let mut log = TestLog::new("test_scenario_yaml_lint_all")?;
    let result = async {
        let paths = scenario_paths()?;
        log.line(format!("scenario_count={}", paths.len()))?;

        for path in &paths {
            log.line(format!("linting={}", path.display()))?;
            let scenario = Scenario::from_file(path)
                .with_context(|| format!("scenario linter rejected {}", path.display()))?;
            ensure!(
                !scenario.name.trim().is_empty(),
                "{} loaded with an empty scenario name",
                path.display()
            );
        }

        let records = ScenarioLoader::from_sources([ScenarioSource::Directory(scenarios_dir()?)])
            .context("loading scenario directory through ScenarioLoader")?
            .into_records();
        ensure!(
            records.len() == EXPECTED_SCENARIOS.len(),
            "ScenarioLoader returned {} records for {} expected scenarios",
            records.len(),
            EXPECTED_SCENARIOS.len()
        );
        Ok::<(), anyhow::Error>(())
    }
    .await;

    if let Err(error) = result {
        log.line(format!("failure={error:?}"))?;
        return Err(error).context(log.failure_context());
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn test_scenario_loads_in_llm_mock_server() -> Result<()> {
    let mut log = TestLog::new("test_scenario_loads_in_llm_mock_server")?;
    let result = async {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .context("building LLM mock test client")?;
        let temp = tempfile::tempdir().context("creating LLM mock evidence tempdir")?;

        for path in scenario_paths()? {
            let document = load_editor_document(&path)?;
            let evidence_dir = temp.path().join(&document.name);
            log.line(format!(
                "starting_llm_mock scenario={} path={} evidence={}",
                document.name,
                path.display(),
                evidence_dir.display()
            ))?;

            let mut server = LlmMockServer::start(&path, &evidence_dir)
                .await
                .with_context(|| format!("starting LlmMockServer for {}", path.display()))?;
            let response = client
                .post(format!("{}/v1/messages", server.base_url()))
                .header(
                    "x-api-key",
                    format!("test-key-{}", document.editor_assertions.kickoff.role),
                )
                .header("x-ah-e2e-role", &document.editor_assertions.kickoff.role)
                .header("x-scenario-name", &document.name)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": "claude-3-5-sonnet-20241022",
                    "max_tokens": 1024,
                    "messages": [
                        {
                            "role": "user",
                            "content": document.editor_assertions.kickoff.prompt
                        }
                    ]
                }))
                .send()
                .await
                .with_context(|| format!("requesting first response for {}", document.name))?;
            let status = response.status();
            let payload: Value = response
                .json()
                .await
                .with_context(|| format!("parsing LLM response JSON for {}", document.name))?;
            ensure!(
                status.is_success(),
                "{} returned non-success status {status}: {payload}",
                document.name
            );
            let response_text = anthropic_response_text(&payload);
            log.line(format!(
                "served scenario={} role={} response={}",
                document.name, document.editor_assertions.kickoff.role, response_text
            ))?;
            ensure!(
                response_text
                    .contains(&document.editor_assertions.kickoff.expected_response_contains),
                "{} first role-tagged response did not contain {:?}; response was {:?}",
                document.name,
                document.editor_assertions.kickoff.expected_response_contains,
                response_text
            );
            server.shutdown().await?;
        }

        Ok::<(), anyhow::Error>(())
    }
    .await;

    if let Err(error) = result {
        log.line(format!("failure={error:?}"))?;
        return Err(error).context(log.failure_context());
    }
    Ok(())
}

#[tokio::test]
async fn test_scenario_declares_editor_e2e_assertions() -> Result<()> {
    let mut log = TestLog::new("test_scenario_declares_editor_e2e_assertions")?;
    let result = async {
        for path in scenario_paths()? {
            log.line(format!("checking_editor_assertions={}", path.display()))?;
            let document = load_editor_document(&path)?;
            let assertions = &document.editor_assertions;

            ensure!(
                assertions.version == 1,
                "{} must declare editorAssertions.version: 1",
                document.name
            );
            ensure!(
                !assertions.kickoff.role.trim().is_empty()
                    && !assertions.kickoff.prompt.trim().is_empty()
                    && !assertions.kickoff.expected_response_contains.trim().is_empty(),
                "{} must declare kickoff role, prompt, and expected response text",
                document.name
            );
            ensure!(
                !assertions.tasks.is_empty(),
                "{} must declare expected task ids",
                document.name
            );
            ensure!(
                !assertions.sessions.is_empty(),
                "{} must declare expected session ids",
                document.name
            );
            ensure!(
                !assertions.activity_cards.is_empty(),
                "{} must declare an activity-card sequence",
                document.name
            );
            ensure!(
                !assertions.branches.is_empty(),
                "{} must declare branch ids",
                document.name
            );

            validate_editor_assertions(&document)?;
        }

        Ok::<(), anyhow::Error>(())
    }
    .await;

    if let Err(error) = result {
        log.line(format!("failure={error:?}"))?;
        return Err(error).context(log.failure_context());
    }
    Ok(())
}

/// The loop driver's agent-output files are the ONLY authoritative record of
/// what each scripted phase decided, so every fixture has to write them.
///
/// `b4cd74cf2` removed the "a synthesized status file means DEVELOPMENT_COMPLETE"
/// default: `parseSupervisorOutput` now turns a missing or schema-invalid
/// decision file into `CONTINUE_DEVELOPMENT`. A fixture that forgets the file
/// therefore does not fail where the mistake is — it loops to `maxIterations`
/// and reports "Max iterations reached" a minute later, in a different test.
/// This lint moves that failure back to the fixture, in milliseconds.
///
/// The three schemas mirrored here live in
/// `packages/loop-driver/src/strategies/planning.ts`:
///
/// - `:2305-2338` `parseCoordinatorOutput` — `selectedReviewers: string[]`,
///   optional boolean `abandoned`.
/// - `:1759-1797` `parseReviewerOutput` — `reviewerType` must equal the
///   requested type, and `fixesApplied` / `blockingIssues` / `warnings` must
///   all be `string[]`.
/// - `:231-241` `SupervisorOutputSchema` — a strict object over
///   `{decision, reasoning, statusUpdates}` whose `decision` is one of six
///   values and whose `reasoning` is non-empty after trimming.
///
/// The TypeScript side of the same contract is pinned by
/// `packages/loop-driver/tests/planning-supervisor-authority.test.ts`.
#[test]
fn test_scenario_honors_loop_driver_output_contract() -> Result<()> {
    let mut log = TestLog::new("test_scenario_honors_loop_driver_output_contract")?;
    match check_loop_driver_output_contract(&mut log) {
        Ok(()) => Ok(()),
        Err(error) => {
            log.line(format!("failure={error:?}"))?;
            Err(error).context(log.failure_context())
        }
    }
}

/// Directory the PLANNING strategy resolves every agent-output path against
/// (`planning.ts:170-176`).
const AGENT_OUTPUTS_DIR: &str = ".ah/loop-state/agent-outputs";
/// Milestone id of the single milestone every ide-e2e loop synthesizes
/// (`planning.ts:535`); it prefixes every agent-output file name.
const LOOP_MILESTONE: &str = "m1";
/// `SupervisorDecision` (`packages/loop-driver/src/types.ts:156-169`).
const SUPERVISOR_DECISIONS: &[&str] = &[
    "CONTINUE_DEVELOPMENT",
    "NEW_REVIEW_ROUND",
    "MILESTONE_COMPLETE",
    "DEVELOPMENT_COMPLETE",
    "BLOCKED",
    "ABANDONED",
];
/// Keys `SupervisorOutputSchema` accepts; it is a `z.strictObject`, so any
/// other key makes the whole decision invalid.
const SUPERVISOR_KEYS: &[&str] = &["decision", "reasoning", "statusUpdates"];

fn check_loop_driver_output_contract(log: &mut TestLog) -> Result<()> {
    for path in scenario_paths()? {
        log.line(format!("checking_loop_outputs={}", path.display()))?;
        let scenario = Scenario::from_file(&path)
            .with_context(|| format!("loading {} for the loop-output lint", path.display()))?;
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();

        let reviewers = check_coordinator_output(&scenario, name)?;
        log.line(format!("{name} selected_reviewers={reviewers:?}"))?;
        for reviewer_type in &reviewers {
            check_reviewer_output(&scenario, name, reviewer_type)?;
        }
        let decision = check_supervisor_decision(&scenario, name)?;
        log.line(format!("{name} decision={decision}"))?;
    }
    Ok(())
}

/// Validate the coordinator output and return the reviewer types it selects.
fn check_coordinator_output(scenario: &Scenario, name: &str) -> Result<Vec<String>> {
    let file = format!("{LOOP_MILESTONE}_coordinator_output.json");
    let output = sole_agent_output(scenario, &loop_role("coordinator"), &file, name)?;
    let object = output
        .as_object()
        .with_context(|| format!("{name} {file} must be a JSON object"))?;

    let selected = object
        .get("selectedReviewers")
        .and_then(Value::as_array)
        .with_context(|| format!("{name} {file} must declare selectedReviewers as an array"))?;
    let mut reviewers = Vec::new();
    for entry in selected {
        let reviewer = entry
            .as_str()
            .with_context(|| format!("{name} {file} selectedReviewers must hold strings"))?;
        ensure!(
            !reviewer.trim().is_empty(),
            "{name} {file} selectedReviewers must not hold blank entries"
        );
        reviewers.push(reviewer.trim().to_owned());
    }
    ensure!(
        !reviewers.is_empty(),
        "{name} {file} must select at least one reviewer; an empty selection skips the \
         review phase the fixture exists to exercise"
    );
    if let Some(abandoned) = object.get("abandoned") {
        ensure!(
            abandoned.as_bool() == Some(false),
            "{name} {file} abandoned must be the boolean false; an abandoned milestone never \
             reaches the supervisor"
        );
    }
    Ok(reviewers)
}

fn check_reviewer_output(scenario: &Scenario, name: &str, reviewer_type: &str) -> Result<()> {
    let normalized = normalize_role_part(reviewer_type);
    let file = format!("{LOOP_MILESTONE}_reviewer_{normalized}_output.json");
    let role = loop_role(&format!("reviewer_{normalized}"));
    let output = sole_agent_output(scenario, &role, &file, name)?;
    let object = output
        .as_object()
        .with_context(|| format!("{name} {file} must be a JSON object"))?;

    ensure!(
        object.get("reviewerType").and_then(Value::as_str) == Some(reviewer_type),
        "{name} {file} must declare reviewerType {reviewer_type:?} exactly, got {:?}",
        object.get("reviewerType")
    );
    for field in ["fixesApplied", "blockingIssues", "warnings"] {
        let entries = object
            .get(field)
            .and_then(Value::as_array)
            .with_context(|| format!("{name} {file} must declare {field} as an array"))?;
        ensure!(
            entries.iter().all(Value::is_string),
            "{name} {file} {field} must hold only strings, got {entries:?}"
        );
    }
    let blocking = object
        .get("blockingIssues")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or_default();
    ensure!(
        blocking == 0,
        "{name} {file} must report no blocking issues: the supervisor prompt tells the agent \
         to choose CONTINUE_DEVELOPMENT while any remain, so a blocking issue contradicts the \
         DEVELOPMENT_COMPLETE decision the fixture then writes"
    );
    Ok(())
}

fn check_supervisor_decision(scenario: &Scenario, name: &str) -> Result<String> {
    let file = format!("{LOOP_MILESTONE}_supervisor_decision.json");
    let output = sole_agent_output(scenario, &loop_role("supervisor"), &file, name)?;
    let object = output
        .as_object()
        .with_context(|| format!("{name} {file} must be a JSON object"))?;

    for key in object.keys() {
        ensure!(
            SUPERVISOR_KEYS.contains(&key.as_str()),
            "{name} {file} carries unknown key {key:?}; SupervisorOutputSchema is a strict \
             object over {SUPERVISOR_KEYS:?} and rejects the whole decision otherwise"
        );
    }
    let decision = object
        .get("decision")
        .and_then(Value::as_str)
        .with_context(|| format!("{name} {file} must declare a string decision"))?;
    ensure!(
        SUPERVISOR_DECISIONS.contains(&decision),
        "{name} {file} decision {decision:?} is not one of {SUPERVISOR_DECISIONS:?}"
    );
    ensure!(
        decision == "DEVELOPMENT_COMPLETE",
        "{name} {file} must decide DEVELOPMENT_COMPLETE: every ide-e2e loop runs the one \
         synthesized milestone M1, and any other decision keeps the loop running"
    );
    let reasoning = object
        .get("reasoning")
        .and_then(Value::as_str)
        .with_context(|| format!("{name} {file} must declare a string reasoning"))?;
    ensure!(
        !reasoning.trim().is_empty(),
        "{name} {file} reasoning must be non-empty after trimming"
    );
    Ok(decision.to_owned())
}

/// The scenario role the loop driver launches for PHASE on the first iteration
/// of the synthesized milestone (`planning.ts:100-141`).
fn loop_role(phase: &str) -> String {
    format!("{phase}_{LOOP_MILESTONE}_iter0")
}

/// Mirror of `normalizeScenarioRolePart` (`planning.ts:92-98`), which decides
/// both the reviewer role name and the reviewer output file name.
fn normalize_role_part(value: &str) -> String {
    let mut normalized = String::with_capacity(value.len());
    let mut separator_pending = false;
    for ch in value.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            if separator_pending && !normalized.is_empty() {
                normalized.push('_');
            }
            separator_pending = false;
            normalized.push(ch);
        } else {
            separator_pending = true;
        }
    }
    normalized
}

/// Parse the one document a mock-agent session started for ROLE produces at
/// `.ah/loop-state/agent-outputs/<file>`.
///
/// Routing goes through `partition_by_session_start_for_role`, which is the
/// exact filter mock-agent applies, so this lint sees what the loop driver's
/// session will see — including the fallback from `coordinator_m1_iter0` to a
/// fixture tagged plainly `coordinator`.
///
/// Two ways of producing the document count, because mock-agent replays every
/// `writeFile` before any `runCmd` whatever their timeline order
/// (`crates/mock-agent/src/executor.rs`, `replay_side_effects`):
///
/// - a `writeFile` whose `path` is the contract path. This is the declarative
///   form, and the right one whenever nothing has to happen first.
/// - a `runCmd` whose command names the contract path, carrying the document
///   as the single JSON object inside the command. This is the ordered form,
///   and the only one available to a phase that must observe a side effect
///   before it may decide — the delayed-feedback supervisor must not report
///   DEVELOPMENT_COMPLETE until its own request has been answered.
///
/// Exactly one producer is required either way. The loop deletes each output
/// file before its phase launches and reads it only once the session has
/// ended, so a second producer for the same path is a silent
/// last-writer-wins race inside one session rather than extra coverage.
fn sole_agent_output(scenario: &Scenario, role: &str, file: &str, name: &str) -> Result<Value> {
    let wanted = format!("{AGENT_OUTPUTS_DIR}/{file}");
    let timeline = scenario.partition_by_session_start_for_role(Some(role));
    let documents = timeline
        .historical
        .iter()
        .chain(timeline.live.iter())
        .filter_map(|event| match event {
            TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                match agent_tool_use.tool_name.as_str() {
                    "writeFile" => {
                        let path = agent_tool_use.args.get("path")?.as_str()?;
                        (path == wanted).then(|| {
                            agent_tool_use
                                .args
                                .get("content")
                                .and_then(|value| value.as_str())
                                .unwrap_or_default()
                                .to_owned()
                        })
                    }
                    "runCmd" => {
                        let command = agent_tool_use.args.get("cmd")?.as_str()?;
                        command.contains(&wanted).then(|| json_object_in(command)).flatten()
                    }
                    _ => None,
                }
            }
            _ => None,
        })
        .collect::<Vec<_>>();

    ensure!(
        documents.len() == 1,
        "{name} role {role:?} must produce {wanted} exactly once, found {} producer(s); the \
         loop driver reads only this file and defaults the phase when it is missing",
        documents.len()
    );
    serde_json::from_str(&documents[0])
        .with_context(|| format!("{name} role {role:?} produced invalid JSON for {wanted}"))
}

/// The single JSON object a command carries, if it carries exactly one.
///
/// A command that writes a contract document embeds it literally, so the
/// outermost brace pair is the document. Returning `None` for a command with
/// no braces keeps the caller's "exactly one producer" count honest rather
/// than turning an unparseable command into a silent zero.
fn json_object_in(command: &str) -> Option<String> {
    let start = command.find('{')?;
    let end = command.rfind('}')?;
    (end > start).then(|| command[start..=end].to_owned())
}

fn validate_editor_assertions(document: &EditorScenarioDocument) -> Result<()> {
    let name = &document.name;
    let assertions = &document.editor_assertions;

    let mut task_ids = HashSet::new();
    let mut task_session_refs = HashSet::new();
    let mut task_session_refs_by_task: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut task_branch_refs = HashSet::new();
    let mut task_branch_refs_by_task: HashMap<&str, HashSet<&str>> = HashMap::new();
    for task in &assertions.tasks {
        ensure_nonempty(name, "task.id", &task.id)?;
        ensure_nonempty(name, "task.title", &task.title)?;
        ensure_nonempty(name, "task.expectedStatus", &task.expected_status)?;
        ensure!(
            task_ids.insert(task.id.as_str()),
            "{name} duplicates task id {}",
            task.id
        );
        ensure!(
            !task.session_ids.is_empty(),
            "{name} task {} must reference at least one session id",
            task.id
        );
        ensure!(
            !task.branch_ids.is_empty(),
            "{name} task {} must reference at least one branch id",
            task.id
        );

        let mut session_refs_for_task = HashSet::new();
        for session_id in &task.session_ids {
            task_session_refs.insert(session_id.as_str());
            session_refs_for_task.insert(session_id.as_str());
        }
        task_session_refs_by_task.insert(task.id.as_str(), session_refs_for_task);

        let mut branch_refs_for_task = HashSet::new();
        for branch_id in &task.branch_ids {
            task_branch_refs.insert(branch_id.as_str());
            branch_refs_for_task.insert(branch_id.as_str());
        }
        task_branch_refs_by_task.insert(task.id.as_str(), branch_refs_for_task);
    }

    let mut session_ids = HashSet::new();
    let mut session_branch_refs = HashSet::new();
    for session in &assertions.sessions {
        ensure_nonempty(name, "session.id", &session.id)?;
        ensure_nonempty(name, "session.role", &session.role)?;
        ensure_nonempty(name, "session.taskId", &session.task_id)?;
        ensure_nonempty(name, "session.branchId", &session.branch_id)?;
        ensure!(
            session_ids.insert(session.id.as_str()),
            "{name} duplicates session id {}",
            session.id
        );
        ensure!(
            task_ids.contains(session.task_id.as_str()),
            "{name} session {} references unknown task {}",
            session.id,
            session.task_id
        );
        let session_is_declared_on_task = task_session_refs_by_task
            .get(session.task_id.as_str())
            .map(|refs| refs.contains(session.id.as_str()))
            .unwrap_or(false);
        ensure!(
            session_is_declared_on_task,
            "{name} session {} is not listed in task {} sessionIds",
            session.id,
            session.task_id
        );
        let branch_is_declared_on_task = task_branch_refs_by_task
            .get(session.task_id.as_str())
            .map(|refs| refs.contains(session.branch_id.as_str()))
            .unwrap_or(false);
        ensure!(
            branch_is_declared_on_task,
            "{name} session {} branch {} is not listed in task {} branchIds",
            session.id,
            session.branch_id,
            session.task_id
        );
        session_branch_refs.insert(session.branch_id.as_str());
    }
    for session_ref in &task_session_refs {
        ensure!(
            session_ids.contains(*session_ref),
            "{name} task references unknown session id {session_ref}"
        );
    }
    ensure!(
        session_ids.contains(assertions.kickoff_session_role_candidate().as_str())
            || assertions
                .sessions
                .iter()
                .any(|session| session.role == assertions.kickoff.role),
        "{name} kickoff role {} must match at least one declared session",
        assertions.kickoff.role
    );

    let mut branch_ids = HashSet::new();
    let mut total_expected_files = 0usize;
    let mut branch_files: HashMap<&str, HashSet<&str>> = HashMap::new();
    for branch in &assertions.branches {
        ensure_nonempty(name, "branch.id", &branch.id)?;
        ensure_nonempty(name, "branch.taskId", &branch.task_id)?;
        ensure_nonempty(name, "branch.mountPath", &branch.mount_path)?;
        ensure!(
            branch_ids.insert(branch.id.as_str()),
            "{name} duplicates branch id {}",
            branch.id
        );
        ensure!(
            task_ids.contains(branch.task_id.as_str()),
            "{name} branch {} references unknown task {}",
            branch.id,
            branch.task_id
        );
        let branch_is_declared_on_task = task_branch_refs_by_task
            .get(branch.task_id.as_str())
            .map(|refs| refs.contains(branch.id.as_str()))
            .unwrap_or(false);
        ensure!(
            branch_is_declared_on_task,
            "{name} branch {} is not listed in task {} branchIds",
            branch.id,
            branch.task_id
        );
        ensure!(
            branch.mount_path.ends_with(&format!("/{}", branch.id)),
            "{name} branch {} mountPath {} must end with the branch id",
            branch.id,
            branch.mount_path
        );

        let mut paths = HashSet::new();
        for file in &branch.expected_files {
            total_expected_files += 1;
            validate_file_hash(name, &branch.id, file)?;
            ensure!(
                paths.insert(file.path.as_str()),
                "{name} branch {} duplicates expected file path {}",
                branch.id,
                file.path
            );
        }
        branch_files.insert(branch.id.as_str(), paths);
    }
    ensure!(
        total_expected_files > 0,
        "{name} must declare at least one expected file hash"
    );

    for branch_ref in task_branch_refs.iter().chain(session_branch_refs.iter()) {
        ensure!(
            branch_ids.contains(*branch_ref),
            "{name} references unknown branch id {branch_ref}"
        );
    }

    for (index, card) in assertions.activity_cards.iter().enumerate() {
        ensure!(
            card.sequence == (index as u32) + 1,
            "{name} activity card sequence must be contiguous starting at 1"
        );
        ensure_nonempty(name, "activityCards[].sessionId", &card.session_id)?;
        ensure_nonempty(name, "activityCards[].type", &card.card_type)?;
        ensure_nonempty(name, "activityCards[].textContains", &card.text_contains)?;
        ensure!(
            session_ids.contains(card.session_id.as_str()),
            "{name} activity card {} references unknown session {}",
            card.sequence,
            card.session_id
        );
    }

    ensure!(
        branch_files.values().any(|paths| !paths.is_empty()),
        "{name} branches must include at least one file path for page-object hash checks"
    );

    Ok(())
}

impl EditorAssertions {
    fn kickoff_session_role_candidate(&self) -> String {
        format!("ide-session-{}", self.kickoff.role)
    }
}

fn validate_file_hash(
    scenario_name: &str,
    branch_id: &str,
    file: &FileHashAssertion,
) -> Result<()> {
    ensure_nonempty(scenario_name, "expectedFiles[].path", &file.path)?;
    ensure!(
        file.hash_algorithm == "sha256",
        "{scenario_name} branch {branch_id} file {} uses unsupported hash algorithm {}",
        file.path,
        file.hash_algorithm
    );
    ensure!(
        !file.hash_input.is_empty(),
        "{scenario_name} branch {branch_id} file {} must declare hashInput",
        file.path
    );
    ensure!(
        file.content_sha256.len() == 64
            && file.content_sha256.chars().all(|ch| ch.is_ascii_hexdigit()),
        "{scenario_name} branch {branch_id} file {} has invalid SHA-256 {}",
        file.path,
        file.content_sha256
    );

    let actual = format!("{:x}", Sha256::digest(file.hash_input.as_bytes()));
    ensure!(
        actual == file.content_sha256,
        "{scenario_name} branch {branch_id} file {} SHA-256 mismatch: expected {}, computed {}",
        file.path,
        file.content_sha256,
        actual
    );
    Ok(())
}

fn ensure_nonempty(scenario_name: &str, field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        bail!("{scenario_name} has empty {field}");
    }
    Ok(())
}

fn anthropic_response_text(payload: &Value) -> String {
    payload
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}
