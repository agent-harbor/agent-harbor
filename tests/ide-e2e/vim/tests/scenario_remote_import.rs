// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::{Value, json};
use tokio::process::Command;

const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
const JSON_END: &str = "\nAH_JSON_END";
const NEOVIM_HARNESS_TIMEOUT: Duration = Duration::from_secs(60);
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_neovim_remote_branch_import() -> Result<()> {
    configure_short_socket_dir()?;
    let mut source = ScenarioHarness::start(scenario_path("remote-branch-import.yaml")).await?;
    let mut receiver = ScenarioHarness::start(scenario_path("remote-branch-import.yaml")).await?;
    source.health_check().await?;
    receiver.health_check().await?;

    let remote = create_remote_branch(source.daemon_base_url(), "neovim").await?;
    let import_url = format!(
        "agent-harbor://fs/branch/{}?host={}",
        url_escape(&remote.branch_id),
        url_escape(source.daemon_base_url())
    );
    let state = run_neovim_json(
        &receiver,
        &format!(
            r#"
local ah = require("agent-harbor")
ah.setup({{
  daemon = {{
    poll_interval_ms = 100,
    probe_timeout_ms = 1000,
    auto_start = false,
  }},
}})

local uri = {url_json}
vim.cmd("AgentHarborGoto " .. uri)
local result = require("agent-harbor.uri").last_result
local mount_path = result.mountPath
local file = io.open(mount_path .. "/imports/remote.txt", "rb")
if not file then
  error("failed to open imported remote.txt")
end
local read_text = file:read("*a")
file:close()
local status = require("agent-harbor.rest").branch_status(require("agent-harbor.daemon").endpoint, result.branchId)
print("AH_JSON_BEGIN")
print(vim.json.encode({{ result = result, readText = read_text, status = status, cwd = vim.fn.getcwd() }}))
print("AH_JSON_END")
require("agent-harbor.daemon").stop_monitor()
vim.cmd("quitall!")
"#,
            url_json = serde_json::to_string(&import_url)?,
        ),
        "neovim-remote-import.lua",
    )
    .await?;

    let mount_path = state["result"]["mountPath"]
        .as_str()
        .context("Neovim result should include mountPath")?;
    assert_eq!(
        state["result"]["branchId"].as_str(),
        Some(remote.branch_id.as_str())
    );
    assert_eq!(
        state["readText"].as_str(),
        Some("remote branch import ok\nsource=loopback\n"),
        "Neovim should read through the imported mount: {state}"
    );
    assert_eq!(
        state["cwd"].as_str(),
        Some(mount_path),
        ":AgentHarborGoto should tcd to the imported mount path: {state}"
    );
    assert!(
        state["status"]["import"]["verifiedBlobs"]
            .as_array()
            .context("verifiedBlobs should be an array")?
            .iter()
            .any(|blob| blob["hash"].as_str() == Some(remote.remote_hash.as_str())),
        "lazy-fetch evidence should include the read blob hash: {state}, remote={remote:?}"
    );
    assert!(
        state["status"]["import"]["sourceBlobRequests"].as_u64().unwrap_or_default() >= 1,
        "read should fetch at least one source blob: {state}"
    );
    assert!(Path::new(mount_path).join("imports/offline.txt").exists());

    source.shutdown().await?;
    let offline = run_neovim_json(
        &receiver,
        &format!(
            r#"
local ah = require("agent-harbor")
ah.setup({{
  daemon = {{
    poll_interval_ms = 100,
    probe_timeout_ms = 1000,
    auto_start = false,
  }},
}})
local ok, err = pcall(vim.cmd, "AgentHarborGoto " .. {url_json})
print("AH_JSON_BEGIN")
print(vim.json.encode({{ ok = ok, error = tostring(err), lastError = require("agent-harbor.uri").last_error }}))
print("AH_JSON_END")
require("agent-harbor.daemon").stop_monitor()
vim.cmd("quitall!")
"#,
            url_json = serde_json::to_string(&import_url)?,
        ),
        "neovim-remote-import-offline.lua",
    )
    .await?;
    assert_eq!(
        offline["ok"], false,
        "offline import should fail: {offline}"
    );
    assert!(
        offline["lastError"]
            .as_str()
            .or_else(|| offline["error"].as_str())
            .is_some_and(|err| err.contains("source manifest") || err.contains("fetch")),
        "source-daemon-offline error should be surfaced clearly: {offline}"
    );

    receiver.shutdown().await?;
    Ok(())
}

#[derive(Debug)]
struct RemoteBranch {
    branch_id: String,
    remote_hash: String,
}

async fn create_remote_branch(base_url: &str, name: &str) -> Result<RemoteBranch> {
    let workspace = prepare_source_workspace(name)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building REST client")?;
    let snapshot: Value = post_json(
        &client,
        base_url,
        "/api/v1/snapshots",
        json!({"workspacePath": workspace, "name": format!("m31-{name}-source")}),
    )
    .await?;
    let branch: Value = post_json(
        &client,
        base_url,
        "/api/v1/branches",
        json!({"fromSnapshot": snapshot["id"], "name": format!("m31-{name}-remote")}),
    )
    .await?;
    let branch_id = branch["id"].as_str().context("branch response should include id")?.to_string();
    let manifest = get_json(
        &client,
        base_url,
        &format!(
            "/api/v1/agentfs/branches/{}/manifest",
            url_escape(&branch_id)
        ),
    )
    .await?;
    let remote_hash = manifest["entries"]
        .as_array()
        .context("manifest entries should be an array")?
        .iter()
        .find(|entry| entry["path"].as_str() == Some("imports/remote.txt"))
        .and_then(|entry| entry["hash"].as_str())
        .context("manifest should include imports/remote.txt hash")?
        .to_string();
    Ok(RemoteBranch {
        branch_id,
        remote_hash,
    })
}

async fn post_json(
    client: &reqwest::Client,
    base_url: &str,
    path: &str,
    body: Value,
) -> Result<Value> {
    let response = client
        .post(format!("{base_url}{path}"))
        .json(&body)
        .send()
        .await
        .with_context(|| format!("POST {path}"))?;
    decode_json_response(response).await
}

async fn get_json(client: &reqwest::Client, base_url: &str, path: &str) -> Result<Value> {
    let response = client
        .get(format!("{base_url}{path}"))
        .send()
        .await
        .with_context(|| format!("GET {path}"))?;
    decode_json_response(response).await
}

async fn decode_json_response(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let text = response.text().await.context("reading response body")?;
    if !status.is_success() {
        bail!("REST request failed with {status}: {text}");
    }
    serde_json::from_str(&text).context("parsing JSON response")
}

async fn run_neovim_json(
    harness: &ScenarioHarness,
    lua_source: &str,
    script_name: &str,
) -> Result<Value> {
    let repo = repo_root()?;
    let plugin_dir = repo.join("ide-plugins").join("nvim");
    let tmp_dir = repo.join(".tmp").join("codex-tmp");
    std::fs::create_dir_all(&tmp_dir).with_context(|| format!("creating {}", tmp_dir.display()))?;

    let script = harness.evidence_dir().join(script_name);
    let log = harness.evidence_dir().join(format!("{script_name}.log"));
    let stdout_path = harness.evidence_dir().join(format!("{script_name}.stdout"));
    let stderr_path = harness.evidence_dir().join(format!("{script_name}.stderr"));
    std::fs::write(
        &script,
        format!(
            "vim.opt.runtimepath:prepend({:?})\n{}",
            plugin_dir.to_string_lossy(),
            lua_source
        ),
    )
    .with_context(|| format!("writing Neovim script {}", script.display()))?;

    let stdout_file = std::fs::File::create(&stdout_path)
        .with_context(|| format!("creating Neovim stdout log {}", stdout_path.display()))?;
    let stderr_file = std::fs::File::create(&stderr_path)
        .with_context(|| format!("creating Neovim stderr log {}", stderr_path.display()))?;

    let mut command = Command::new("nvim");
    command
        .arg("--headless")
        .arg("--clean")
        .arg("-u")
        .arg("NONE")
        .arg("-l")
        .arg(&script)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true);
    let mut child = command.spawn().context("spawning Neovim headless harness")?;

    let status = match tokio::time::timeout(NEOVIM_HARNESS_TIMEOUT, child.wait()).await {
        Ok(result) => result.context("waiting for Neovim headless harness")?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
            let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
            write_neovim_log(
                &log,
                &format!("timed out after {:?}", NEOVIM_HARNESS_TIMEOUT),
                &script,
                &stdout,
                &stderr,
            )?;
            bail!(
                "Neovim timed out after {:?}; killed process; log: {} ({} bytes)",
                NEOVIM_HARNESS_TIMEOUT,
                log.display(),
                std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
            );
        }
    };

    let stdout = std::fs::read_to_string(&stdout_path)
        .with_context(|| format!("reading Neovim stdout log {}", stdout_path.display()))?;
    let stderr = std::fs::read_to_string(&stderr_path)
        .with_context(|| format!("reading Neovim stderr log {}", stderr_path.display()))?;
    write_neovim_log(&log, &status.to_string(), &script, &stdout, &stderr)?;

    if !status.success() {
        bail!(
            "Neovim exited with status {}; log: {} ({} bytes)",
            status,
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
    }
    extract_marked_json(&format!("{stdout}{stderr}")).with_context(|| {
        format!(
            "extracting marked JSON from Neovim output; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        )
    })
}

fn write_neovim_log(
    log: &Path,
    status: &str,
    script: &Path,
    stdout: &str,
    stderr: &str,
) -> Result<()> {
    std::fs::write(
        log,
        format!(
            "status: {}\nscript: {}\nstdout:\n{}\nstderr:\n{}",
            status,
            script.display(),
            stdout,
            stderr
        ),
    )
    .with_context(|| format!("writing Neovim log {}", log.display()))
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    let normalized = stdout.replace("\r\n", "\n").replace('\r', "\n");
    let start =
        normalized.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = normalized[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&normalized[start..end]).context("parsing Neovim JSON payload")
}

fn prepare_source_workspace(name: &str) -> Result<String> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| std::env::var("UID").map(|uid| format!("/run/user/{uid}")))
        .unwrap_or_else(|_| "/dev/shm".to_string());
    let workspace = PathBuf::from(runtime_dir).join("ah3").join(format!(
        "m31-neovim-{name}-{}-{}",
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
    ));
    std::fs::create_dir_all(workspace.join("imports"))
        .with_context(|| format!("creating {}", workspace.display()))?;
    std::fs::write(
        workspace.join("imports").join("remote.txt"),
        "remote branch import ok\nsource=loopback\n",
    )?;
    std::fs::write(
        workspace.join("imports").join("offline.txt"),
        "requires source daemon\n",
    )?;
    Ok(workspace.to_string_lossy().into_owned())
}

fn configure_short_socket_dir() -> Result<()> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| std::env::var("UID").map(|uid| format!("/run/user/{uid}")))
        .unwrap_or_else(|_| "/dev/shm".to_string());
    let socket_dir = PathBuf::from(runtime_dir).join("ahs");
    std::fs::create_dir_all(&socket_dir)
        .with_context(|| format!("creating {}", socket_dir.display()))?;
    std::env::set_var("AH_SOCKET_DIR", socket_dir);
    Ok(())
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

fn url_escape(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}
