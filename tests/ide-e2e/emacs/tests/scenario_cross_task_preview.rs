// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio as StdStdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const FOCUSED_PROMPT: &str = "You are an Implementation Agent. Write the focused task README.";
const SOURCE_PROMPT: &str =
    "You are a Review Agent. Preview agentharborfs://branches/branch-preview-task/config.txt.";
const FOCUSED_ASSERTION_ID: &str = "ide-task-preview-focused";
const SOURCE_ASSERTION_ID: &str = "ide-task-preview-source";
const PREVIEW_BRANCH_NAME: &str = "branch-preview-task";
const PREVIEW_PATH: &str = "config.txt";
const PREVIEW_CONTENT: &str = "preview-only config=42\n";
const FOCUSED_CONTENT: &str = "focused workspace config=wrong\n";
const EXPECTED_SHA256: &str = "628fb0dd740172d96b05aba3badfdf3eed5f15234a89d0f644856263e5addd75";
// The sidebar must stay open long enough to absorb the asynchronous sub-agent
// fan-out that promotes the cross-task preview card into the focused task's
// timeline, then observe that card hold steady before we drive the preview.
// 25s was too tight once the wait polls for a *settled* card rather than the
// first appearance; 45s gives comfortable head-room under full-workspace load
// while staying well inside the 90s Emacs subprocess budget and the nextest
// `host-interactive-e2e` slow-timeout.
const PANEL_TIMEOUT_SECS: f64 = 45.0;
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_emacs_cross_task_preview() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness = ScenarioHarness::start(scenario_path("cross-task-preview.yaml")).await?;
    harness.health_check().await?;

    let focused = post_task(
        &harness,
        "m23-emacs-focused",
        FOCUSED_PROMPT,
        FOCUSED_ASSERTION_ID,
        "Focused implementation",
    )
    .await?;
    let source = post_task(
        &harness,
        "m23-emacs-source",
        SOURCE_PROMPT,
        SOURCE_ASSERTION_ID,
        "Preview source",
    )
    .await?;

    std::fs::write(focused.workspace_path.join(PREVIEW_PATH), FOCUSED_CONTENT)?;
    std::fs::write(source.workspace_path.join(PREVIEW_PATH), "")?;
    let base = create_snapshot(
        &harness,
        &source.workspace_path,
        &source.session_id,
        None,
        "m23-emacs-base",
    )
    .await?;
    let branch = create_branch(&harness, &base, &source.session_id, PREVIEW_BRANCH_NAME).await?;
    std::fs::write(source.workspace_path.join(PREVIEW_PATH), PREVIEW_CONTENT)?;
    create_snapshot(
        &harness,
        &source.workspace_path,
        &source.session_id,
        Some(&branch.id),
        "m23-emacs-head",
    )
    .await?;

    let requested_uri = format!("agentharborfs://{}/{PREVIEW_PATH}", branch.id);
    let daemon_bytes = read_branch_file(&harness, &branch.id, PREVIEW_PATH).await?;
    assert_eq!(sha256_hex(&daemon_bytes), EXPECTED_SHA256);
    wait_for_task_history_text(
        &harness,
        &source.task_id,
        &[PREVIEW_PATH, "without switching the focused task"],
    )
    .await?;

    for mode in ["preview", "switch", "new-frame"] {
        let open_form = format!(
            r#"
(let* ((mode '{mode})
       (normal-mode-p (not (eq mode 'preview)))
       (warmup (when normal-mode-p
                 (let ((agent-harbor-cross-task-files 'preview))
                   (agent-harbor-e2e-open-cross-task-preview {focused_json} {uri_json} {timeout}))))
       (frame-count-before (length (frame-list)))
         (selected-frame-before (selected-frame))
         (selected-window-before (selected-window))
         (payload (let ((agent-harbor-cross-task-files mode))
                    (agent-harbor-e2e-open-cross-task-preview {focused_json} {uri_json} {timeout})))
         (selected-frame-after (selected-frame))
         (selected-window-after (selected-window))
         (selected-buffer (window-buffer selected-window-after)))
    (append payload
            `((warmupPreview . ,(and warmup (alist-get 'preview warmup)))
              (warmupAfter . ,(and warmup (alist-get 'after warmup)))
              (warmupBufferName . ,(and warmup
                                         (alist-get 'bufferName
                                                    (alist-get 'preview warmup)))))
            `((frameProof
               . ((frameCountBefore . ,frame-count-before)
                  (frameCountAfter . ,(length (frame-list)))
                  (selectedFrameChanged
                   . ,(if (eq selected-frame-before selected-frame-after)
                          :json-false
                        t))
                  (selectedWindowChanged
                   . ,(if (eq selected-window-before selected-window-after)
                          :json-false
                        t))
                  (selectedWindowBufferName . ,(buffer-name selected-buffer))
                  (selectedWindowBufferFile . ,(buffer-file-name selected-buffer))
                  (selectedWindowDefaultDirectory
                   . ,(with-current-buffer selected-buffer default-directory))
                  (selectedWindowContent
                   . ,(with-current-buffer selected-buffer
                        (buffer-substring-no-properties (point-min) (point-max))))
                  (noninteractive . ,(if noninteractive t :json-false)))))))))
"#,
            mode = mode,
            focused_json = serde_json::to_string(&focused.task_id)?,
            uri_json = serde_json::to_string(&requested_uri)?,
            timeout = PANEL_TIMEOUT_SECS,
        );
        let state = run_emacs_json(
            &harness,
            &format!(
                r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e-print-json
   {open_form}))
"#
            ),
        )
        .await
        .with_context(|| format!("running Emacs cross-task mode {mode}"))?;
        assert_emacs_mode_state(mode, &state, &focused, &source, &branch, &daemon_bytes)?;
    }

    for unsupported_mode in ["new-tab", "side-window"] {
        let rejected = run_emacs_json(
            &harness,
            &format!(
                r#"
(progn
  (require 'agent-harbor-e2e)
  (agent-harbor-e2e-print-json
   (let ((agent-harbor-cross-task-files '{mode}))
     (condition-case err
         (progn
           (agent-harbor-e2e-open-cross-task-preview {focused_json} {uri_json} {timeout})
           '((ok . t) (err . nil)))
       (user-error `((ok . :json-false) (err . ,(error-message-string err))))
       (error `((ok . :json-false) (err . ,(error-message-string err))))))))
"#,
                mode = unsupported_mode,
                focused_json = serde_json::to_string(&focused.task_id)?,
                uri_json = serde_json::to_string(&requested_uri)?,
                timeout = PANEL_TIMEOUT_SECS,
            ),
        )
        .await
        .with_context(|| format!("running Emacs unsupported cross-task mode {unsupported_mode}"))?;
        assert_eq!(
            rejected["ok"], false,
            "Emacs must reject unsupported {unsupported_mode} mode: {rejected}"
        );
        assert!(
            rejected["err"].as_str().unwrap_or_default().contains(unsupported_mode),
            "rejection should name unsupported {unsupported_mode} mode: {rejected}"
        );
    }

    harness.shutdown().await?;
    Ok(())
}

fn assert_emacs_mode_state(
    mode: &str,
    state: &Value,
    focused: &PostedTask,
    source: &PostedTask,
    branch: &CreatedBranch,
    daemon_bytes: &[u8],
) -> Result<()> {
    let opened = &state["preview"];
    if mode != "preview" {
        assert_emacs_warmup_preview_state(mode, state, focused, branch)?;
    }
    assert_eq!(
        state["before"]["selectedTaskId"].as_str(),
        Some(focused.task_id.as_str()),
        "precondition should focus the focused task for {mode}: {state}"
    );
    assert_eq!(
        opened["fileName"].as_str(),
        Some(source.workspace_path.join(PREVIEW_PATH).to_string_lossy().as_ref()),
        "{mode} should visit the foreign branch path: {state}"
    );
    assert_eq!(
        opened["defaultDirectory"].as_str(),
        Some(with_trailing_slash(&source.workspace_path).as_str()),
        "{mode} default-directory should be the foreign branch workspace: {state}"
    );
    assert_eq!(
        opened["content"].as_str(),
        Some(PREVIEW_CONTENT),
        "{mode} content: {state}"
    );
    assert_ne!(
        opened["content"].as_str(),
        Some(FOCUSED_CONTENT),
        "{mode} must not read from the focused live workspace: {state}"
    );
    assert_eq!(
        sha256_hex(opened["content"].as_str().unwrap_or_default().as_bytes()),
        sha256_hex(daemon_bytes),
        "{mode} bytes should match daemon branch-file bytes: {state}"
    );
    assert_eq!(
        sha256_hex(opened["content"].as_str().unwrap_or_default().as_bytes()),
        EXPECTED_SHA256
    );

    match mode {
        "preview" => {
            assert_eq!(
                state["after"]["selectedTaskId"].as_str(),
                Some(focused.task_id.as_str()),
                "preview must not switch focused task: {state}"
            );
            assert_eq!(
                opened["readOnly"], true,
                "preview buffer should be read-only: {state}"
            );
            assert_eq!(
                opened["preview"], true,
                "preview metadata should be set: {state}"
            );
            assert_eq!(
                opened["branchId"].as_str(),
                Some(branch.id.as_str()),
                "preview should resolve the daemon branch id, not only the URI name: {state}"
            );
            assert_eq!(
                opened["path"].as_str(),
                Some(PREVIEW_PATH),
                "preview path: {state}"
            );
            assert!(
                opened["headerLine"].as_str().unwrap_or_default().contains("read-only")
                    && opened["headerLine"].as_str().unwrap_or_default().contains(&branch.id),
                "header-line banner should warn about the read-only AgentHarborFS preview: {state}"
            );
        }
        "switch" | "new-frame" => {
            assert_eq!(
                state["after"]["selectedTaskId"].as_str(),
                Some(source.task_id.as_str()),
                "{mode} should focus the source task: {state}"
            );
            assert_eq!(
                opened["readOnly"], false,
                "{mode} should open a normal writable file buffer: {state}"
            );
            assert_eq!(
                opened["preview"], false,
                "{mode} must not leave preview metadata on the opened file: {state}"
            );
            assert!(
                opened["branchId"].as_str().is_none(),
                "{mode} must clear stale preview branch metadata: {state}"
            );
            assert!(
                opened["path"].as_str().is_none(),
                "{mode} must clear stale preview path metadata: {state}"
            );
            assert!(
                !opened["headerLine"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("AgentHarborFS preview"),
                "{mode} must clear the stale preview header-line banner: {state}"
            );
            assert_eq!(
                opened["workspace"]["branchId"].as_str(),
                Some(branch.id.as_str()),
                "{mode} should re-root workspace state to the source branch: {state}"
            );
            assert_eq!(
                opened["workspace"]["root"].as_str(),
                Some(with_trailing_slash(&source.workspace_path).as_str()),
                "{mode} workspace root: {state}"
            );
            if mode == "new-frame" {
                let frame_proof = &state["frameProof"];
                let frame_count_before =
                    frame_proof["frameCountBefore"].as_u64().context("frameCountBefore")?;
                let frame_count_after =
                    frame_proof["frameCountAfter"].as_u64().context("frameCountAfter")?;
                assert!(
                    frame_count_after >= frame_count_before,
                    "new-frame must not lose frames while opening the file: {state}"
                );
                assert_eq!(
                    opened["frameCount"].as_u64(),
                    Some(frame_count_after),
                    "preview state should report the real post-open frame count: {state}"
                );
                assert!(
                    frame_count_after > frame_count_before
                        || frame_proof["selectedFrameChanged"].as_bool() == Some(true)
                        || frame_proof["noninteractive"].as_bool() == Some(true),
                    "new-frame should create/select a real frame when Emacs supports it; batch fallback must be explicit: {state}"
                );
                assert_eq!(
                    frame_proof["selectedWindowBufferFile"].as_str(),
                    opened["fileName"].as_str(),
                    "selected window should display the cross-task file: {state}"
                );
                assert_eq!(
                    frame_proof["selectedWindowDefaultDirectory"].as_str(),
                    opened["defaultDirectory"].as_str(),
                    "selected window default-directory should be the source branch root: {state}"
                );
                assert_eq!(
                    frame_proof["selectedWindowContent"].as_str(),
                    Some(PREVIEW_CONTENT),
                    "selected window content should come from the daemon branch file: {state}"
                );
                assert_eq!(
                    sha256_hex(
                        frame_proof["selectedWindowContent"]
                            .as_str()
                            .unwrap_or_default()
                            .as_bytes(),
                    ),
                    sha256_hex(daemon_bytes),
                    "selected window bytes should match daemon branch-file bytes: {state}"
                );
            }
        }
        other => bail!("unhandled Emacs cross-task mode {other}"),
    }
    Ok(())
}

fn assert_emacs_warmup_preview_state(
    mode: &str,
    state: &Value,
    focused: &PostedTask,
    branch: &CreatedBranch,
) -> Result<()> {
    let warmup = &state["warmupPreview"];
    assert_eq!(
        state["warmupAfter"]["selectedTaskId"].as_str(),
        Some(focused.task_id.as_str()),
        "{mode} warmup preview must preserve focused task selection: {state}"
    );
    assert_eq!(
        warmup["readOnly"], true,
        "{mode} warmup must first open a read-only preview buffer in the same Emacs process: {state}"
    );
    assert_eq!(
        warmup["preview"], true,
        "{mode} warmup preview metadata should be set before normal open: {state}"
    );
    assert_eq!(
        warmup["branchId"].as_str(),
        Some(branch.id.as_str()),
        "{mode} warmup preview should resolve the source branch id: {state}"
    );
    assert!(
        warmup["headerLine"]
            .as_str()
            .unwrap_or_default()
            .contains("AgentHarborFS preview"),
        "{mode} warmup preview should install the preview banner: {state}"
    );
    assert_eq!(
        warmup["bufferName"].as_str(),
        state["preview"]["bufferName"].as_str(),
        "{mode} should reopen the same file buffer after the preview warmup: {state}"
    );
    Ok(())
}

#[derive(Debug)]
struct PostedTask {
    task_id: String,
    session_id: String,
    workspace_path: PathBuf,
}

#[derive(Debug)]
struct CreatedBranch {
    id: String,
}

async fn post_task(
    harness: &ScenarioHarness,
    evidence_name: &str,
    prompt: &str,
    assertion_id: &str,
    title: &str,
) -> Result<PostedTask> {
    let repo = repo_root()?;
    let workspace_path = prepare_workspace(evidence_name)?;
    let mock_agent =
        resolve_workspace_binary(&repo, "mock-agent", "mock-agent", "AH_MOCK_AGENT_BINARY")?;
    let evidence_dir = harness.evidence_dir().join(evidence_name);
    std::fs::create_dir_all(&evidence_dir)?;
    let body = json!({
        "prompt": prompt,
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace_path.clone(),
        "working_copy_mode": "in_place",
        "agents": [{
            "type": "acp",
            "acpStdioLaunchCommand": {
                "binary": mock_agent,
                "args": [
                    "--scenario", harness.scenario_path(),
                    "--disable-follower",
                    "--grace-period-ms", "0",
                    "--log-file", evidence_dir.join("mock-agent.log"),
                    "--log-level", "debug"
                ]
            }
        }],
        "llmProvider": {
            "apiStyle": "anthropic",
            "baseUrl": harness.llm_mock_base_url(),
            "apiKey": "test-key-manager_agent",
            "model": "test-model"
        },
        "labels": {
            "agentHarborTaskId": assertion_id,
            "agentHarborTaskTitle": title,
            "agentHarbor.taskId": assertion_id,
            "agentHarbor.taskTitle": title,
            "agentHarborBranchId": if assertion_id == SOURCE_ASSERTION_ID { PREVIEW_BRANCH_NAME } else { "branch-preview-focused" },
            "agentHarbor.branchId": if assertion_id == SOURCE_ASSERTION_ID { PREVIEW_BRANCH_NAME } else { "branch-preview-focused" }
        }
    });
    let value = post_json(harness, "/api/v1/tasks", &body).await?;
    Ok(PostedTask {
        task_id: value["task_id"].as_str().context("task_id missing")?.to_owned(),
        session_id: value["session_ids"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .context("session_ids[0] missing")?
            .to_owned(),
        workspace_path,
    })
}

async fn create_snapshot(
    harness: &ScenarioHarness,
    workspace: &Path,
    session_id: &str,
    branch_id: Option<&str>,
    name: &str,
) -> Result<String> {
    let value = post_json(
        harness,
        "/api/v1/snapshots",
        &json!({
            "workspacePath": workspace,
            "sessionId": session_id,
            "branchId": branch_id,
            "name": name,
        }),
    )
    .await?;
    value["id"].as_str().map(ToOwned::to_owned).context("snapshot id missing")
}

async fn create_branch(
    harness: &ScenarioHarness,
    snapshot_id: &str,
    session_id: &str,
    name: &str,
) -> Result<CreatedBranch> {
    let value = post_json(
        harness,
        "/api/v1/branches",
        &json!({
            "fromSnapshot": snapshot_id,
            "sessionId": session_id,
            "name": name,
        }),
    )
    .await?;
    Ok(CreatedBranch {
        id: value["id"].as_str().context("branch id missing")?.to_owned(),
    })
}

async fn read_branch_file(
    harness: &ScenarioHarness,
    branch_id: &str,
    path: &str,
) -> Result<Vec<u8>> {
    let client = http_client()?;
    let response = client
        .get(format!(
            "{}/api/v1/branches/{branch_id}/files/{path}",
            harness.daemon_base_url()
        ))
        .send()
        .await
        .context("GET branch file")?;
    let status = response.status();
    let bytes = response.bytes().await?.to_vec();
    if !status.is_success() {
        bail!(
            "GET branch file failed with {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    Ok(bytes)
}

async fn wait_for_task_history_text(
    harness: &ScenarioHarness,
    task_id: &str,
    required_snippets: &[&str],
) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let text = read_task_history_text(harness, task_id).await?;
        if required_snippets.iter().all(|snippet| text.contains(snippet)) {
            return Ok(text);
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for task history snippets {required_snippets:?}; last={text}");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn read_task_history_text(harness: &ScenarioHarness, task_id: &str) -> Result<String> {
    let sessions = get_json(harness, &format!("/api/v1/tasks/{task_id}/sessions")).await?;
    let mut text = serde_json::to_string(&sessions)?;
    let session_items = sessions["sessions"].as_array().cloned().unwrap_or_default();
    for session in session_items {
        if let Some(session_id) = session["id"].as_str() {
            let history = get_json(
                harness,
                &format!("/api/v1/sessions/{session_id}/events/history?limit=300"),
            )
            .await?;
            text.push('\n');
            text.push_str(&serde_json::to_string(&history)?);
        }
    }
    Ok(text)
}

async fn get_json(harness: &ScenarioHarness, path: &str) -> Result<Value> {
    let client = http_client()?;
    let response = client
        .get(format!("{}{}", harness.daemon_base_url(), path))
        .send()
        .await
        .with_context(|| format!("GET {path}"))?;
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        bail!("GET {path} failed with {status}: {text}");
    }
    serde_json::from_str(&text).with_context(|| format!("parsing JSON: {text}"))
}

async fn post_json(harness: &ScenarioHarness, path: &str, body: &Value) -> Result<Value> {
    let client = http_client()?;
    let response = client
        .post(format!("{}{}", harness.daemon_base_url(), path))
        .json(body)
        .send()
        .await
        .with_context(|| format!("POST {path}"))?;
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        bail!("POST {path} failed with {status}: {text}");
    }
    serde_json::from_str(&text).with_context(|| format!("parsing JSON: {text}"))
}

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")
}

async fn run_emacs_json(harness: &ScenarioHarness, expression: &str) -> Result<Value> {
    let repo = repo_root()?;
    let emacs_dir = repo.join("ide-plugins").join("emacs");
    let emacs_tests_dir = emacs_dir.join("tests");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir)?;
    let output = Command::new("emacs")
        .arg("--quick")
        .arg("--batch")
        .arg("-L")
        .arg(&emacs_dir)
        .arg("-L")
        .arg(&emacs_tests_dir)
        .arg("--eval")
        .arg(expression)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(StdStdio::piped())
        .stderr(StdStdio::piped())
        .output()
        .await
        .context("running Emacs batch harness")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        bail!(
            "Emacs exited with status {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            stdout,
            stderr
        );
    }
    extract_marked_json(&stdout).with_context(|| {
        format!("extracting marked JSON from Emacs stdout\nstdout:\n{stdout}\nstderr:\n{stderr}")
    })
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let start = stdout.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = stdout[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&stdout[start..end]).context("parsing Emacs JSON payload")
}

fn prepare_workspace(name: &str) -> Result<PathBuf> {
    let suffix = format!(
        "{}{}",
        sanitize_filename(name).chars().take(16).collect::<String>(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| {
            if cfg!(target_os = "linux") {
                std::env::var("UID")
                    .map(|uid| format!("/run/user/{uid}"))
                    .ok()
                    .filter(|path| std::path::Path::new(path).is_dir())
                    .ok_or(std::env::VarError::NotPresent)
            } else {
                Err(std::env::VarError::NotPresent)
            }
        })
        .unwrap_or_else(|_| {
            std::fs::canonicalize(std::env::temp_dir())
                .unwrap_or_else(|_| std::env::temp_dir())
                .to_string_lossy()
                .into_owned()
        });
    let root = PathBuf::from(runtime_dir).join("ah3").join("m23-emacs").join(suffix);
    if root.exists() {
        std::fs::remove_dir_all(&root)?;
    }
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

fn configure_short_socket_dir() -> Result<()> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| {
            if cfg!(target_os = "linux") {
                std::env::var("UID")
                    .map(|uid| format!("/run/user/{uid}"))
                    .ok()
                    .filter(|path| std::path::Path::new(path).is_dir())
                    .ok_or(std::env::VarError::NotPresent)
            } else {
                Err(std::env::VarError::NotPresent)
            }
        })
        .unwrap_or_else(|_| {
            std::fs::canonicalize(std::env::temp_dir())
                .unwrap_or_else(|_| std::env::temp_dir())
                .to_string_lossy()
                .into_owned()
        });
    let socket_dir = PathBuf::from(runtime_dir).join("ahs");
    std::fs::create_dir_all(&socket_dir)?;
    std::env::set_var("AH_SOCKET_DIR", socket_dir);
    Ok(())
}

fn resolve_workspace_binary(
    repo: &Path,
    package: &str,
    binary: &str,
    env_var: &str,
) -> Result<PathBuf> {
    if let Ok(path) = std::env::var(env_var) {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
    }
    let direct = repo
        .join("target")
        .join("debug")
        .join(format!("{binary}{}", std::env::consts::EXE_SUFFIX));
    if direct.exists() {
        return Ok(direct);
    }
    let status = std::process::Command::new("cargo")
        .arg("build")
        .arg("-p")
        .arg(package)
        .arg("--bin")
        .arg(binary)
        .current_dir(repo)
        .status()
        .context("building workspace binary")?;
    if !status.success() {
        bail!("cargo build -p {package} --bin {binary} failed with {status}");
    }
    Ok(direct)
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn with_trailing_slash(path: &Path) -> String {
    let mut text = path.to_string_lossy().into_owned();
    if !text.ends_with('/') {
        text.push('/');
    }
    text
}

fn scenario_path(name: &str) -> PathBuf {
    repo_root()
        .expect("repo root")
        .join("tests")
        .join("ide-e2e")
        .join("scenarios")
        .join(name)
}

fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("resolving repository root")
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect()
}
