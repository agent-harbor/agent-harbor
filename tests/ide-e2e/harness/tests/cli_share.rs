// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `e2e_cli_branch_share` imports a shared branch through an AgentHarborFS filesystem
// mount; the REST server returns 501 on Windows because AgentHarborFS import mounts
// are implemented only on Linux and macOS. Remove this gate once Windows AgentHarborFS
// import mounts land.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::{
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use ah_rest_api_contract::{
    AgentHarborFsManifestEntry, AgentHarborFsManifestEntryKind, CreateAgentHarborFsBranchRequest,
    CreateAgentHarborFsImportRequest, CreateSnapshotRequest,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use anyhow::{Context, Result, bail};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "ah-ide-e2e-cli-share-{name}-{}.log",
            Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

struct SharedBranch {
    branch_id: String,
    file_hash: String,
}

async fn start_server(state: AppState) -> Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;

    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;

    Ok(RunningServer { base_url, handle })
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }

        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn create_server(temp: &Path, name: &str) -> Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join(format!("{name}-rest.sqlite")).to_string_lossy().to_string(),
        recordings_dir: Some(temp.join(format!("{name}-recordings"))),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(abort_handles.is_empty());
    start_server(state).await
}

async fn create_shared_branch(client: &RestClient, root: &Path) -> Result<SharedBranch> {
    let workspace = root.join("m45-cli-share-source");
    fs::create_dir_all(workspace.join("src"))?;
    fs::write(
        workspace.join("src/shared.txt"),
        b"m45 cli share import ok\n",
    )?;
    let snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: None,
            branch_id: None,
            name: Some("m45-cli-share-source".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: snapshot.id,
            name: Some("m45-cli-share-branch".to_string()),
            session_id: None,
        })
        .await?;
    let manifest = client.get_agentharborfs_branch_manifest(&branch.id, None).await?;
    let file_hash = file_entry(&manifest.manifest.entries, "src/shared.txt").hash.clone();
    Ok(SharedBranch {
        branch_id: branch.id,
        file_hash,
    })
}

fn file_entry<'a>(
    entries: &'a [AgentHarborFsManifestEntry],
    path: &str,
) -> &'a AgentHarborFsManifestEntry {
    entries
        .iter()
        .find(|entry| entry.path == path && entry.kind == AgentHarborFsManifestEntryKind::File)
        .unwrap_or_else(|| panic!("manifest missing file entry {path}"))
}

fn resolve_ah_binary() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("AH_BIN").map(PathBuf::from) {
        if is_executable_file(&path) {
            return Ok(path);
        }
        bail!(
            "AH_BIN points to a missing or non-executable path: {}",
            path.display()
        );
    }
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_ah").map(PathBuf::from) {
        if is_executable_file(&path) {
            return Ok(path);
        }
        bail!(
            "CARGO_BIN_EXE_ah points to a missing or non-executable path: {}",
            path.display()
        );
    }

    // `ah-test-paths` honors CARGO_TARGET_DIR, which the devshell relocates out
    // of the worktree; a `<workspace>/target/debug` join misses the pre-built
    // binary and falls through to the nested `cargo build` below, which blocks
    // on the Cargo package-cache lock held by the outer nextest run.
    if let Some(path) = ah_test_paths::find_executable("ah") {
        return Ok(path);
    }

    let status = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args(["build", "-p", "ah-cli", "--bin", "ah"])
        .current_dir(repo_root()?)
        .status()
        .context("building ah CLI")?;
    if !status.success() {
        bail!("cargo build -p ah-cli --bin ah failed with {status}");
    }
    ah_test_paths::find_executable("ah").with_context(|| {
        format!(
            "ah binary missing after build; searched under {}",
            ah_test_paths::target_dir().display()
        )
    })
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }

    #[cfg(not(unix))]
    {
        true
    }
}

fn repo_root() -> Result<PathBuf> {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|path| path.join("Justfile").exists())
        .map(Path::to_path_buf)
        .context("ide-e2e harness must live under the workspace root")
}

fn run_ah_stdout(ah: &Path, ah_home: &Path, cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(ah)
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .current_dir(cwd)
        .reliable_output()
        .with_context(|| format!("run ah {}", args.join(" ")))?;

    if !output.status.success() {
        bail!(
            "ah {} failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8(output.stdout)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_cli_branch_share() -> Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!(
            "AgentHarborFS CLI share import tests require loaded macFUSE on macOS"
        );
    }

    let mut log = TestLog::new("branch-share");
    let temp = tempfile::tempdir()?;
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home)?;
    let source = create_server(temp.path(), "source").await?;
    let receiver = create_server(temp.path(), "receiver").await?;
    let source_client = RestClient::from_url(&source.base_url, AuthConfig::default())?;
    let receiver_client = RestClient::from_url(&receiver.base_url, AuthConfig::default())?;
    let ah = resolve_ah_binary()?;
    let shared = create_shared_branch(&source_client, temp.path()).await?;

    let share_url = run_ah_stdout(
        &ah,
        &ah_home,
        temp.path(),
        &[
            "branch",
            "share",
            &shared.branch_id,
            "--expires",
            "24h",
            "--remote-server",
            &source.base_url,
        ],
    )?;
    let share_url = share_url.trim().to_string();
    log.record(format!("share_url={share_url}"));
    assert!(share_url.starts_with("agent-harbor://fs/branch/"));
    assert!(
        share_url.contains("token="),
        "share URL must carry a scoped token"
    );

    let imported = receiver_client
        .create_agentharborfs_import(&CreateAgentHarborFsImportRequest {
            url: share_url.clone(),
            token: None,
            materialization_mode: None,
        })
        .await
        .context("importing CLI share URL into second daemon")?;
    let imported_manifest = receiver_client
        .get_agentharborfs_branch_manifest(&imported.branch_id, None)
        .await?;
    let imported_hash = &file_entry(&imported_manifest.manifest.entries, "src/shared.txt").hash;
    assert_eq!(
        imported_hash, &shared.file_hash,
        "imported file hash must match source branch hash"
    );
    assert_eq!(
        fs::read_to_string(Path::new(&imported.mount_path).join("src/shared.txt"))?,
        "m45 cli share import ok\n"
    );

    let expiring_url = run_ah_stdout(
        &ah,
        &ah_home,
        temp.path(),
        &[
            "branch",
            "share",
            &shared.branch_id,
            "--expires",
            "1s",
            "--remote-server",
            &source.base_url,
        ],
    )?;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let expired = receiver_client
        .create_agentharborfs_import(&CreateAgentHarborFsImportRequest {
            url: expiring_url.trim().to_string(),
            token: None,
            materialization_mode: None,
        })
        .await;
    assert!(
        expired.is_err(),
        "second daemon must reject an expired tokenized share URL"
    );

    receiver.stop().await;
    source.stop().await;
    Ok(())
}
