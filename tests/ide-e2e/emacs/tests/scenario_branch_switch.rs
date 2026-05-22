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
const SHARED_PATH: &str = "src/shared.ts";
const DELETED_PATH: &str = "src/removed.ts";
const BASE_THEME: &str = "export const color = \"base\";\n";
const BRANCH_A_THEME: &str = "export const color = \"blue\";\n";
const BRANCH_B_THEME: &str = "export const color = \"green\";\nexport const size = \"compact\";\n";
const SHARED_CONTENT: &str = "export const shared = true;\n";
const BRANCH_A_DELETED: &str = "export const removed = \"branch-a\";\n";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_emacs_branch_switch_clean_buffers() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let setup = setup_branch_pair(&harness, "clean").await?;
    let daemon_manifest = sandbox_diff(&harness, &setup).await?;
    assert_manifest_mentions_theme(&daemon_manifest)?;
    assert_manifest_contains_kind(&daemon_manifest, DELETED_PATH, &["Deleted", "deleted"])?;

    let state = run_emacs_json(
        &harness,
        &format!(
            r#"
(progn
  (require 'agent-harbor-e2e)
  (require 'agent-harbor-workspace)
  (agent-harbor-e2e-print-json
   (let ((hook-manifest nil))
     (agent-harbor-e2e--configure)
     (unwind-protect
         (progn
           (agent-harbor-e2e--open-without-timers)
           (unless
               (agent-harbor-e2e--wait-state
                10.0
                (lambda (state)
                  (let ((ids (mapcar (lambda (task) (alist-get 'id task))
                                     (append (alist-get 'tasks state) nil))))
                    (and (member {task_a_json} ids)
                         (member {task_b_json} ids)))))
             (error "branch switch tasks were not visible in sidebar"))
           (agent-harbor-workspace-reroot {task_a_json} (list {session_a_json}) {branch_a_json})
           (setq agent-harbor-sidebar--selected-task-id {task_a_json})
           (find-file {theme_a_json})
           (let ((theme-buffer (current-buffer))
                 (theme-before (buffer-string)))
             (find-file {shared_a_json})
             (let ((shared-buffer (current-buffer))
                   (shared-before (buffer-string)))
               (find-file {deleted_a_json})
               (let ((deleted-buffer (current-buffer))
                     (deleted-before (buffer-string)))
                 (add-hook 'agent-harbor-after-reroot-hook
                           (lambda (_task-id manifest)
                             (setq hook-manifest manifest)))
                 (agent-harbor-sidebar-test-select-task {task_b_json})
                 `((themeBefore . ,theme-before)
                   (themeAlive . ,(buffer-live-p theme-buffer))
                   (themeAfter . ,(and (buffer-live-p theme-buffer)
                                       (with-current-buffer theme-buffer (buffer-string))))
                   (themeFile . ,(and (buffer-live-p theme-buffer)
                                      (with-current-buffer theme-buffer buffer-file-name)))
                   (sharedBefore . ,shared-before)
                   (sharedAlive . ,(buffer-live-p shared-buffer))
                   (sharedAfter . ,(and (buffer-live-p shared-buffer)
                                        (with-current-buffer shared-buffer (buffer-string))))
                   (sharedFile . ,(and (buffer-live-p shared-buffer)
                                       (with-current-buffer shared-buffer buffer-file-name)))
                   (deletedBefore . ,deleted-before)
                   (deletedAlive . ,(buffer-live-p deleted-buffer))
                   (defaultDirectory . ,default-directory)
                   (workspace . ,(agent-harbor-workspace-current-state))
                   (hookManifest . ,hook-manifest))))))
       (agent-harbor-sidebar-stop-refresh)
       (agent-harbor-daemon-stop-monitor)))))
"#,
            task_a_json = serde_json::to_string(&setup.task_a.task_id)?,
            task_b_json = serde_json::to_string(&setup.task_b.task_id)?,
            session_a_json = serde_json::to_string(&setup.task_a.session_id)?,
            branch_a_json = serde_json::to_string(&setup.branch_a.id)?,
            theme_a_json = serde_json::to_string(&setup.branch_a.root.join(THEME_PATH))?,
            shared_a_json = serde_json::to_string(&setup.branch_a.root.join(SHARED_PATH))?,
            deleted_a_json = serde_json::to_string(&setup.branch_a.root.join(DELETED_PATH))?,
        ),
    )
    .await?;

    assert_eq!(
        state["themeBefore"], BRANCH_A_THEME,
        "pre-switch buffer: {state}"
    );
    assert_eq!(
        state["themeAlive"], true,
        "theme buffer should survive switch: {state}"
    );
    assert_eq!(
        state["themeAfter"], BRANCH_B_THEME,
        "theme buffer should be reverted from branch B: {state}"
    );
    assert_eq!(
        state["themeFile"].as_str(),
        Some(setup.branch_b.root.join(THEME_PATH).to_string_lossy().as_ref()),
        "theme buffer should visit branch B path: {state}"
    );
    assert_eq!(
        state["sharedBefore"], SHARED_CONTENT,
        "shared buffer precondition: {state}"
    );
    assert_eq!(
        state["sharedAlive"], true,
        "unmodified shared buffer should survive: {state}"
    );
    assert_eq!(
        state["sharedAfter"], SHARED_CONTENT,
        "shared buffer content: {state}"
    );
    assert_eq!(
        state["sharedFile"].as_str(),
        Some(setup.branch_b.root.join(SHARED_PATH).to_string_lossy().as_ref()),
        "shared buffer should be retargeted to branch B path: {state}"
    );
    assert_eq!(
        state["deletedBefore"], BRANCH_A_DELETED,
        "deleted buffer precondition: {state}"
    );
    assert!(
        !state["deletedAlive"].as_bool().unwrap_or(false),
        "deleted manifest entry should kill clean branch A buffer: {state}"
    );
    assert_eq!(
        state["defaultDirectory"].as_str(),
        Some(with_trailing_slash(&setup.branch_b.root).as_str()),
        "default-directory should move to branch B root: {state}"
    );
    assert_eq!(
        state["workspace"]["branchId"].as_str(),
        Some(setup.branch_b.id.as_str()),
        "workspace state should use real daemon branch id: {state}"
    );
    assert!(
        !state["themeAfter"].as_str().unwrap_or_default().contains("blue"),
        "old branch bytes must not remain visible: {state}"
    );
    assert_manifest_mentions_theme(&state["hookManifest"])?;
    assert_manifest_contains_kind(
        &state["hookManifest"],
        DELETED_PATH,
        &["Deleted", "deleted"],
    )?;

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_emacs_branch_switch_modified_prompt() -> Result<()> {
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let setup = setup_branch_pair(&harness, "modified").await?;
    let dirty = "export const color = \"dirty-blue\";\nexport const unsaved = true;\n";
    let dirty_hash = sha256_hex(dirty.as_bytes());

    let state = run_emacs_json(
        &harness,
        &format!(
            r#"
(progn
  (require 'agent-harbor-e2e)
  (require 'agent-harbor-workspace)
  (agent-harbor-e2e-print-json
   (let ((agent-harbor-on-switch-modified 'prompt)
         (prompt-opened nil)
         (prompt-text nil))
     (agent-harbor-e2e--configure)
     (unwind-protect
         (progn
           (setq agent-harbor-workspace-prompt-function
                 (lambda ()
                   (setq prompt-opened t)
                   (setq prompt-text "stash and switch")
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
             (error "branch switch tasks were not visible in sidebar"))
           (agent-harbor-workspace-reroot {task_a_json} (list {session_a_json}) {branch_a_json})
           (setq agent-harbor-sidebar--selected-task-id {task_a_json})
           (find-file {theme_a_json})
           (erase-buffer)
           (insert {dirty_json})
           (set-buffer-modified-p t)
           (agent-harbor-sidebar-test-select-task {task_b_json})
           (let ((after-switch (buffer-string))
                 (after-switch-file buffer-file-name)
                 (dialog-buffer (get-buffer "*Agent Harbor Switch Modified*")))
             (agent-harbor-sidebar-test-select-task {task_a_json})
             `((promptOpened . ,prompt-opened)
               (promptText . ,prompt-text)
               (dialogVisible . ,(and dialog-buffer (buffer-live-p dialog-buffer)))
               (afterSwitch . ,after-switch)
               (afterSwitchFile . ,after-switch-file)
               (restored . ,(buffer-string))
               (restoredFile . ,buffer-file-name)
               (restoredModified . ,(buffer-modified-p))
               (emacsPid . ,(emacs-pid))
               (workspace . ,(agent-harbor-workspace-current-state)))))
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
        "prompt policy should ask before switching: {state}"
    );
    assert!(
        state["promptText"].as_str().unwrap_or_default().contains("stash and switch"),
        "prompt should expose the save/stash-and-switch action: {state}"
    );
    assert_eq!(
        state["dialogVisible"], true,
        "modified-buffer dialog buffer should be visible: {state}"
    );
    assert_eq!(
        state["afterSwitch"], BRANCH_B_THEME,
        "switch should retarget after stashing: {state}"
    );
    assert_eq!(
        state["afterSwitchFile"].as_str(),
        Some(setup.branch_b.root.join(THEME_PATH).to_string_lossy().as_ref()),
        "dirty buffer should be moved to branch B path after save-and-switch: {state}"
    );

    let emacs_pid =
        state["emacsPid"].as_u64().context("Emacs response did not include emacsPid")? as u32;
    let stashed = get_stash(&harness, &setup.task_a.task_id, emacs_pid, THEME_PATH).await?;
    assert_eq!(
        sha256_hex(&stashed),
        dirty_hash,
        "daemon stash should contain exact dirty bytes"
    );
    assert_eq!(
        sha256_hex(state["restored"].as_str().unwrap_or_default().as_bytes()),
        dirty_hash,
        "switching back should restore exact dirty content hash: {state}"
    );
    assert_eq!(
        state["restoredFile"].as_str(),
        Some(setup.branch_a.root.join(THEME_PATH).to_string_lossy().as_ref()),
        "switching back should restore branch A visited path: {state}"
    );
    assert_eq!(
        state["restoredModified"], true,
        "restored stash should be dirty in Emacs: {state}"
    );
    assert_eq!(
        state["workspace"]["branchId"].as_str(),
        Some(setup.branch_a.id.as_str()),
        "workspace state should switch back to real branch A id: {state}"
    );

    harness.shutdown().await?;
    Ok(())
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

    let task_a = post_task(harness, "Branch A theme", &root_a).await?;
    let task_b = post_task(harness, "Branch B theme", &root_b).await?;

    let base_a = create_snapshot(harness, &root_a, &task_a.session_id, None, "base-a").await?;
    let branch_a = create_branch(harness, &base_a, &task_a.session_id, "branch-switch-a").await?;
    std::fs::write(root_a.join(THEME_PATH), BRANCH_A_THEME)?;
    std::fs::write(root_a.join(DELETED_PATH), BRANCH_A_DELETED)?;
    create_snapshot(
        harness,
        &root_a,
        &task_a.session_id,
        Some(&branch_a.id),
        "branch-a-head",
    )
    .await?;

    let base_b = create_snapshot(harness, &root_b, &task_b.session_id, None, "base-b").await?;
    let branch_b = create_branch(harness, &base_b, &task_b.session_id, "branch-switch-b").await?;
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
        "prompt": format!("Editor M12 branch switch setup: {title}"),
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

async fn sandbox_diff(harness: &ScenarioHarness, setup: &BranchPair) -> Result<Value> {
    let client = http_client()?;
    let url = format!(
        "{}/api/v1/sessions/{}/sandbox-diff?from={}&to={}",
        harness.daemon_base_url(),
        setup.task_b.task_id,
        setup.branch_a.id,
        setup.branch_b.id
    );
    let response = client.post(url).send().await.context("POST sandbox-diff")?;
    parse_response(response).await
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
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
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
    std::fs::write(root.join(SHARED_PATH), SHARED_CONTENT)?;
    Ok(())
}

fn prepare_workspace_root(name: &str) -> Result<PathBuf> {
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
    let root = PathBuf::from(runtime_dir).join("ah3").join("m12").join(suffix);
    if root.exists() {
        std::fs::remove_dir_all(&root).with_context(|| format!("removing {}", root.display()))?;
    }
    std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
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
    std::fs::create_dir_all(&socket_dir)
        .with_context(|| format!("creating {}", socket_dir.display()))?;
    std::env::set_var("AH_SOCKET_DIR", socket_dir);
    Ok(())
}

fn assert_manifest_mentions_theme(manifest: &Value) -> Result<()> {
    assert_manifest_contains_kind(
        manifest,
        THEME_PATH,
        &["Modified", "modified", "tree-replaced", "TreeReplaced"],
    )
    .with_context(|| format!("manifest did not include modified {THEME_PATH}: {manifest}"))
}

fn assert_manifest_contains_kind(manifest: &Value, path: &str, kinds: &[&str]) -> Result<()> {
    let changes = manifest["changes"].as_array().context("manifest changes[] missing")?;
    let has_entry = changes.iter().any(|change| {
        change["path"].as_str() == Some(path)
            && change["kind"].as_str().is_some_and(|kind| kinds.contains(&kind))
    });
    if !has_entry {
        bail!("manifest did not include {path} with kind in {kinds:?}: {manifest}");
    }
    Ok(())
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
