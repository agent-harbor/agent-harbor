// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_scenario_format::{Scenario, ScenarioLoader, ScenarioSource};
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
