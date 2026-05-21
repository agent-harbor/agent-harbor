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
use std::time::Duration;

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const THEME_PATH: &str = "src/theme.ts";
const BASE_THEME: &str = "export const color = \"base\";\n";
const BRANCH_A_THEME: &str = "export const color = \"blue\";\n";
const BRANCH_B_THEME: &str = "export const color = \"green\";\nexport const size = \"compact\";\n";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn e2e_emacs_sandboxed_retarget() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let setup = setup_branch_pair(&harness, "emacs-sandboxed").await?;
    let dirty = "export const color = \"dirty-blue\";\nexport const unsaved = true;\n";
    let dirty_hash = sha256_hex(dirty.as_bytes());

    let state = run_emacs_json(
        &harness,
        &format!(
            r#"
(progn
  (require 'agent-harbor-e2e)
  (require 'agent-harbor)
  (require 'agent-harbor-workspace)
  (agent-harbor-e2e-print-json
   (let ((agent-harbor-on-switch-modified 'prompt)
         (prompt-opened nil)
         (hook-manifest nil))
     (agent-harbor-e2e--configure)
     (unwind-protect
         (progn
           (setq agent-harbor-workspace-prompt-function
                 (lambda ()
                   (setq prompt-opened t)
                   'stash))
           (agent-harbor-e2e--open-without-timers)
           (unless
               (agent-harbor-e2e--wait-state
                10.0
                (lambda (state)
                  (let ((ids (mapcar (lambda (task) (alist-get 'id task))
                                     (append (alist-get 'tasks state) nil))))
                    (and (member {task_a_json} ids)
                         (member {task_b_json} ids)))))
             (error "sandboxed retarget tasks were not visible in sidebar"))
           (agent-harbor-workspace-reroot {task_a_json} (list {session_a_json}) {branch_a_json})
           (setq agent-harbor-sidebar--selected-task-id {task_a_json})
           (find-file {theme_a_json})
           (erase-buffer)
           (insert {dirty_json})
           (set-buffer-modified-p t)
           (let ((theme-buffer (current-buffer)))
             (add-hook 'agent-harbor-after-reroot-hook
                       (lambda (_task-id manifest)
                         (setq hook-manifest manifest)))
             (agent-harbor-sidebar-test-select-task {task_b_json})
             `((promptOpened . ,prompt-opened)
               (themeAlive . ,(buffer-live-p theme-buffer))
               (themeAfter . ,(and (buffer-live-p theme-buffer)
                                   (with-current-buffer theme-buffer (buffer-string))))
               (themeFile . ,(and (buffer-live-p theme-buffer)
                                  (with-current-buffer theme-buffer buffer-file-name)))
               (defaultDirectory . ,default-directory)
               (headerLine . ,(substring-no-properties
                               (format "%s" (agent-harbor-header-line))))
               (emacsPid . ,(emacs-pid))
               (workspace . ,(agent-harbor-workspace-current-state))
               (hookManifest . ,hook-manifest))))
       (agent-harbor-sidebar-stop-refresh)
       (agent-harbor-daemon-stop-monitor)))))
"#,
            task_a_json = serde_json::to_string(&setup.task_a.task_id)?,
            task_b_json = serde_json::to_string(&setup.task_b.task_id)?,
            session_a_json = serde_json::to_string(&setup.task_a.session_id)?,
            branch_a_json = serde_json::to_string(&setup.branch_a.id)?,
            theme_a_json = serde_json::to_string(&setup.branch_a.root.join(THEME_PATH))?,
            dirty_json = serde_json::to_string(dirty)?,
        ),
    )
    .await?;

    assert_eq!(
        state["promptOpened"], true,
        "dirty-buffer prompt should run: {state}"
    );
    assert_eq!(
        state["themeAlive"], true,
        "theme buffer should survive: {state}"
    );
    assert_eq!(
        state["themeAfter"], BRANCH_B_THEME,
        "manifest fallback should refresh buffer from branch B: {state}"
    );
    assert!(
        state["headerLine"].as_str().unwrap_or_default().contains("sandboxed"),
        "Emacs header line should indicate sandboxed mode: {state}"
    );
    assert_eq!(
        state["workspace"]["sandboxed"], true,
        "workspace state should expose AH_SANDBOXED=1: {state}"
    );
    assert_eq!(
        state["workspace"]["retargetCallCount"].as_u64().unwrap_or_default(),
        0,
        "sandboxed switch must use sandbox-diff without retired retarget calls: {state}"
    );
    assert!(
        state["workspace"]["watchCycleCount"].as_u64().unwrap_or_default() >= 1,
        "reroot should cycle file-notify watcher state: {state}"
    );
    assert_manifest_mentions_theme(&state["hookManifest"])?;
    assert_retarget_truthful(&state, &setup)?;

    let emacs_pid =
        state["emacsPid"].as_u64().context("Emacs response did not include emacsPid")? as u32;
    let stashed = get_stash(&harness, &setup.task_a.task_id, emacs_pid, THEME_PATH).await?;
    assert_eq!(
        sha256_hex(&stashed),
        dirty_hash,
        "daemon stash should contain exact dirty bytes"
    );

    harness.shutdown().await?;
    Ok(())
}

fn assert_retarget_truthful(state: &Value, setup: &BranchPair) -> Result<()> {
    let retarget = &state["workspace"]["lastRetarget"];
    assert_eq!(
        retarget["toBranchId"].as_str(),
        Some(setup.branch_b.id.as_str()),
        "retarget diagnostics should identify branch B: {state}"
    );
    assert_eq!(retarget["status"].as_str(), Some("not-requested"));
    assert_emacs_false(&retarget["retargeted"], "retargeted", state)?;
    assert_emacs_false(&retarget["fallback"], "fallback", state)?;
    assert_eq!(retarget["action"].as_str(), Some("sandbox-diff"));
    assert_same_path(
        state["workspace"]["root"].as_str(),
        retarget["effectiveRoot"].as_str(),
        state,
    )?;
    assert_eq!(
        state["themeFile"].as_str(),
        Some(setup.branch_b.root.join(THEME_PATH).to_string_lossy().as_ref()),
        "sandbox-diff should refresh buffer path to branch B: {state}"
    );
    Ok(())
}

fn assert_emacs_false(value: &Value, field: &str, state: &Value) -> Result<()> {
    if value.as_bool() == Some(false) || value.as_str() == Some("false") {
        return Ok(());
    }
    bail!("{field} should be false in Emacs workspace diagnostics: {state}")
}

fn assert_same_path(left: Option<&str>, right: Option<&str>, state: &Value) -> Result<()> {
    match (left, right) {
        (Some(left), Some(right)) if normalize_emacs_path(left) == normalize_emacs_path(right) => {
            Ok(())
        }
        _ => {
            bail!("sandbox-diff focus keeps effective root explicit in editor diagnostics: {state}")
        }
    }
}

fn normalize_emacs_path(value: &str) -> &str {
    value.trim_end_matches('/')
}

#[derive(Debug)]
struct PostedTask {
    task_id: String,
    session_id: String,
}

#[derive(Debug)]
struct BranchInfo {
    id: String,
    root: PathBuf,
}

#[derive(Debug)]
struct BranchPair {
    task_a: PostedTask,
    task_b: PostedTask,
    branch_a: BranchInfo,
    branch_b: BranchInfo,
}

async fn setup_branch_pair(harness: &ScenarioHarness, name: &str) -> Result<BranchPair> {
    let root = prepare_workspace_root(name)?;
    let root_a = root.join("branch-switch-a");
    let root_b = root.join("branch-switch-b");
    seed_workspace(&root_a, BASE_THEME)?;
    seed_workspace(&root_b, BASE_THEME)?;

    let task_a = post_task(harness, "M38 Emacs branch A", &root_a).await?;
    let task_b = post_task(harness, "M38 Emacs branch B", &root_b).await?;

    let base_a = create_snapshot(harness, &root_a, &task_a.session_id, None, "base-a").await?;
    let branch_a = create_branch(harness, &base_a, &task_a.session_id, "m38-emacs-a").await?;
    std::fs::write(root_a.join(THEME_PATH), BRANCH_A_THEME)?;
    create_snapshot(
        harness,
        &root_a,
        &task_a.session_id,
        Some(&branch_a.id),
        "branch-a-head",
    )
    .await?;

    let base_b = create_snapshot(harness, &root_b, &task_b.session_id, None, "base-b").await?;
    let branch_b = create_branch(harness, &base_b, &task_b.session_id, "m38-emacs-b").await?;
    std::fs::write(root_b.join(THEME_PATH), BRANCH_B_THEME)?;
    create_snapshot(
        harness,
        &root_b,
        &task_b.session_id,
        Some(&branch_b.id),
        "branch-b-head",
    )
    .await?;

    Ok(BranchPair {
        task_a,
        task_b,
        branch_a: BranchInfo {
            id: branch_a.id,
            root: root_a,
        },
        branch_b: BranchInfo {
            id: branch_b.id,
            root: root_b,
        },
    })
}

#[derive(Debug)]
struct CreatedBranch {
    id: String,
}

async fn post_task(harness: &ScenarioHarness, title: &str, workspace: &Path) -> Result<PostedTask> {
    let body = json!({
        "prompt": format!("Editor M38 sandboxed retarget setup: {title}"),
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace,
        "working_copy_mode": "in_place",
        "agents": [{
            "type": "acp",
            "model": "test-model",
            "count": 1,
            "acpStdioLaunchCommand": {
                "binary": "/bin/true",
                "args": []
            }
        }],
        "llmProvider": {
            "apiStyle": "anthropic",
            "baseUrl": harness.llm_mock_base_url(),
            "apiKey": "test-key-manager_agent",
            "model": "test-model"
        },
        "labels": {
            "agentHarborTaskTitle": title,
            "agentHarbor.taskTitle": title
        }
    });
    let value = post_json(harness, "/api/v1/tasks", &body).await?;
    let task_id = value["task_id"]
        .as_str()
        .context("task response did not include task_id")?
        .to_owned();
    let session_id = value["session_ids"]
        .as_array()
        .and_then(|items| items.first())
        .and_then(Value::as_str)
        .context("task response did not include a startup session id")?
        .to_owned();
    Ok(PostedTask {
        task_id,
        session_id,
    })
}

async fn create_snapshot(
    harness: &ScenarioHarness,
    workspace: &Path,
    session_id: &str,
    branch_id: Option<&str>,
    name: &str,
) -> Result<String> {
    let body = json!({
        "workspacePath": workspace,
        "sessionId": session_id,
        "branchId": branch_id,
        "name": name,
    });
    let value = post_json(harness, "/api/v1/snapshots", &body).await?;
    value["id"]
        .as_str()
        .map(ToOwned::to_owned)
        .context("snapshot response did not include id")
}

async fn create_branch(
    harness: &ScenarioHarness,
    snapshot_id: &str,
    session_id: &str,
    name: &str,
) -> Result<CreatedBranch> {
    let body = json!({
        "fromSnapshot": snapshot_id,
        "sessionId": session_id,
        "name": name,
    });
    let value = post_json(harness, "/api/v1/branches", &body).await?;
    Ok(CreatedBranch {
        id: value["id"].as_str().context("branch response did not include id")?.to_owned(),
    })
}

async fn get_stash(
    harness: &ScenarioHarness,
    task_id: &str,
    editor_pid: u32,
    path: &str,
) -> Result<Vec<u8>> {
    let client = http_client()?;
    let url = reqwest::Url::parse_with_params(
        &format!(
            "{}/api/v1/sessions/{task_id}/stash",
            harness.daemon_base_url()
        ),
        &[
            ("editor_pid", editor_pid.to_string()),
            ("path", path.to_string()),
        ],
    )?;
    let response = client.get(url).send().await.context("GET stash")?;
    let status = response.status();
    let bytes = response.bytes().await.context("reading stash bytes")?.to_vec();
    if !status.is_success() {
        bail!(
            "GET stash failed with {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    Ok(bytes)
}

async fn post_json(harness: &ScenarioHarness, path: &str, body: &Value) -> Result<Value> {
    let client = http_client()?;
    let response = client
        .post(format!("{}{}", harness.daemon_base_url(), path))
        .json(body)
        .send()
        .await
        .with_context(|| format!("POST {path}"))?;
    parse_response(response).await
}

async fn parse_response(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let text = response.text().await.context("reading response body")?;
    if !status.is_success() {
        bail!("request failed with {status}: {text}");
    }
    serde_json::from_str(&text).with_context(|| format!("parsing response JSON: {text}"))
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
    let tmp_dir = repo.join(".tmp").join("t");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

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
        .env("AH_SANDBOXED", "1")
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

fn seed_workspace(root: &Path, theme: &str) -> Result<()> {
    std::fs::create_dir_all(root.join("src"))
        .with_context(|| format!("creating {}", root.display()))?;
    std::fs::write(root.join(THEME_PATH), theme)?;
    Ok(())
}

fn prepare_workspace_root(name: &str) -> Result<PathBuf> {
    let suffix = format!(
        "{}{}",
        sanitize_filename(name).chars().take(16).collect::<String>(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let root = repo_root()?.join(".tmp").join("t").join("m38-emacs").join(suffix);
    if root.exists() {
        std::fs::remove_dir_all(&root).with_context(|| format!("removing {}", root.display()))?;
    }
    std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
    Ok(root)
}

fn configure_short_socket_dir() -> Result<()> {
    let socket_dir = repo_root()?.join(".tmp").join("t").join("ahs");
    std::fs::create_dir_all(&socket_dir)
        .with_context(|| format!("creating {}", socket_dir.display()))?;
    std::env::set_var("AH_SOCKET_DIR", socket_dir);
    Ok(())
}

fn assert_manifest_mentions_theme(manifest: &Value) -> Result<()> {
    let changes = manifest["changes"].as_array().context("manifest changes[] missing")?;
    let has_entry = changes.iter().any(|change| {
        change["path"].as_str() == Some(THEME_PATH)
            && change["kind"].as_str().is_some_and(|kind| {
                matches!(
                    kind,
                    "Modified" | "modified" | "tree-replaced" | "TreeReplaced"
                )
            })
    });
    if !has_entry {
        bail!("manifest did not include modified {THEME_PATH}: {manifest}");
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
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
