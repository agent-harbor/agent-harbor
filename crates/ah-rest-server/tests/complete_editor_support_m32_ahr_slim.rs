// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::ReliableOutput;
use std::{
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use ah_cli::{
    config::load_config,
    record_snapshot_cmd::{IncludeSnapshotMode, RecordExportArgs, export_record},
    rest_cli::RestTargetArgs,
};
use ah_rest_api_contract::{CreateAgentHarborFsBranchRequest, CreateSnapshotRequest};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-m32-{name}-{}.log", Uuid::new_v4()));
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

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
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

async fn server_for_temp(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(abort_handles.is_empty());
    start_server(state).await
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

fn run_git(workspace: &Path, args: &[&str]) -> anyhow::Result<()> {
    let output = Command::new("git").arg("-C").arg(workspace).args(args).reliable_output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn deterministic_bytes(len: usize) -> Vec<u8> {
    deterministic_bytes_with_seed(len, 0x1234_5678)
}

fn deterministic_bytes_with_seed(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        out.push((state >> 32) as u8);
    }
    out
}

fn create_git_workspace(root: &Path, large_bytes: usize) -> anyhow::Result<PathBuf> {
    let workspace = root.join("workspace");
    fs::create_dir_all(workspace.join("src"))?;
    fs::create_dir_all(workspace.join("target/debug"))?;
    fs::write(
        workspace.join("Cargo.toml"),
        b"[package]\nname=\"m32\"\nversion=\"0.1.0\"\n",
    )?;
    fs::write(workspace.join(".gitignore"), b"target/\n.cache/\n")?;
    fs::write(
        workspace.join("src/lib.rs"),
        b"pub fn value() -> &'static str { \"base\" }\n",
    )?;
    fs::write(
        workspace.join("target/debug/generated.bin"),
        deterministic_bytes(large_bytes),
    )?;

    run_git(&workspace, &["init"])?;
    run_git(&workspace, &["config", "user.name", "Agent Harbor"])?;
    run_git(
        &workspace,
        &["config", "user.email", "agent-harbor@example.test"],
    )?;
    run_git(
        &workspace,
        &["add", "Cargo.toml", ".gitignore", "src/lib.rs"],
    )?;
    run_git(&workspace, &["add", "-f", "target/debug/generated.bin"])?;
    run_git(&workspace, &["commit", "-m", "base"])?;
    fs::write(
        workspace.join("src/lib.rs"),
        b"pub fn value() -> &'static str { \"dirty slim payload\" }\n",
    )?;
    fs::write(
        workspace.join(".gitignore"),
        b"target/\n.cache/\nnode_modules/\n",
    )?;
    fs::write(
        workspace.join("target/debug/generated.bin"),
        deterministic_bytes_with_seed(large_bytes, 0x8765_4321),
    )?;
    Ok(workspace)
}

async fn create_session_branch(
    client: &RestClient,
    workspace: &Path,
    session_id: &str,
) -> anyhow::Result<String> {
    let snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: Some(session_id.to_string()),
            branch_id: None,
            name: Some("m32-head".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: snapshot.id,
            session_id: Some(session_id.to_string()),
            name: Some("m32-branch".to_string()),
        })
        .await?;
    Ok(branch.id)
}

async fn export_slim(base_url: &str, session_id: &str, out: PathBuf) -> anyhow::Result<()> {
    let config = load_config(None, None, None)?.config;
    export_record(
        RecordExportArgs {
            session_id: session_id.to_string(),
            include_snapshot: IncludeSnapshotMode::Slim,
            out,
            rest: RestTargetArgs {
                server: None,
                remote_server: Some(base_url.to_string()),
                api_key: None,
                bearer_token: None,
                team: None,
                api_base_url: None,
            },
        },
        &config,
        true,
    )
    .await
}

// Windows: the slim round-trip reads the imported branch through the AgentHarborFS
// import filesystem mount, which is FUSE/FSKit-based. The server returns 501
// "AgentHarborFS import filesystem mounts are implemented on Linux and macOS" because
// the WinFSP port does not yet cover it. (`e2e_ahr_slim_size_budget` below only
// exercises slim export and still runs on Windows.)
#[cfg(not(target_os = "windows"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_ahr_slim_round_trip() -> anyhow::Result<()> {
    if !ah_rest_server::agentharborfs_snapshots::agentharborfs_import_mounts_available() {
        ci_skip_tracker::skip!(
            "AgentHarborFS AHR import mount tests require loaded macFUSE on macOS"
        );
    }

    let mut log = TestLog::new("round-trip");
    let temp = tempfile::tempdir()?;
    let source_server = server_for_temp(&temp.path().join("source")).await?;
    let receiver_server = server_for_temp(&temp.path().join("receiver")).await?;
    let source_client = RestClient::from_url(&source_server.base_url, AuthConfig::default())?;
    let receiver_client = RestClient::from_url(&receiver_server.base_url, AuthConfig::default())?;

    let session_id = "m32-slim-round-trip";
    let workspace = create_git_workspace(temp.path(), 12 * 1024 * 1024)?;
    let branch_id = create_session_branch(&source_client, &workspace, session_id).await?;
    let ahr = temp.path().join("session.ahr");
    export_slim(&source_server.base_url, session_id, ahr.clone()).await?;

    let imported = receiver_client.create_agentharborfs_ahr_import(fs::read(&ahr)?).await?;
    let mount_path = PathBuf::from(&imported.mount_path);
    let imported_lib = fs::read(mount_path.join("src/lib.rs"))?;
    let expected_lib = fs::read(workspace.join("src/lib.rs"))?;
    assert_eq!(
        imported_lib, expected_lib,
        "VCS-tracked dirty file must be byte-identical through the import mount"
    );

    let generated_err = fs::read(mount_path.join("target/debug/generated.bin"))
        .expect_err("default-excluded generated blob must not be silently present");
    assert!(
        generated_err.raw_os_error().is_some(),
        "excluded blob read should fail through the filesystem, got {generated_err:?}"
    );
    let gitignore_err = fs::read(mount_path.join(".gitignore"))
        .expect_err("dirty .gitignore must not be silently carried in slim payloads");
    assert!(
        gitignore_err.raw_os_error().is_some(),
        "excluded .gitignore read should fail through the filesystem, got {gitignore_err:?}"
    );
    let status = receiver_client.get_agentharborfs_branch_status(&imported.branch_id).await?;
    let evidence = status.import.expect("AHR import evidence");
    assert!(
        evidence.local_blob_hits > 0,
        "carried dirty file blob should be served from the receiver CAS"
    );
    assert!(
        evidence.errors.iter().any(|err| err.kind == "fetch-needed-offline"
            && err.path.as_deref() == Some("target/debug/generated.bin")
            && err.message.contains("not carried in the AHR slim payload")),
        "missing excluded blob should report fetch-needed/offline evidence"
    );
    assert!(
        evidence.errors.iter().any(|err| err.kind == "fetch-needed-offline"
            && err.path.as_deref() == Some(".gitignore")
            && err.message.contains("not carried in the AHR slim payload")),
        "missing .gitignore blob should report fetch-needed/offline evidence"
    );

    log.record(format!(
        "AHR {} imported branch {} from source branch {} at {}",
        ahr.display(),
        imported.branch_id,
        branch_id,
        mount_path.display()
    ));
    receiver_client.delete_agentharborfs_import(&imported.import_id).await?;
    source_server.stop().await;
    receiver_server.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_ahr_slim_size_budget() -> anyhow::Result<()> {
    let mut log = TestLog::new("size-budget");
    let temp = tempfile::tempdir()?;
    let source_server = server_for_temp(&temp.path().join("source")).await?;
    let source_client = RestClient::from_url(&source_server.base_url, AuthConfig::default())?;
    let session_id = "m32-slim-size-budget";
    let generated_size = 12 * 1024 * 1024;
    let workspace = create_git_workspace(temp.path(), generated_size)?;
    create_session_branch(&source_client, &workspace, session_id).await?;
    let ahr = temp.path().join("session.ahr");
    export_slim(&source_server.base_url, session_id, ahr.clone()).await?;
    let ahr_size = fs::metadata(&ahr)?.len();

    assert!(
        ahr_size < 10 * 1024 * 1024,
        "typical slim AHR should stay under 10 MiB, got {ahr_size}"
    );
    assert!(
        ahr_size < generated_size as u64 / 4,
        "slim AHR should be materially smaller than carrying excluded generated content"
    );
    log.record(format!(
        "slim AHR size {} bytes vs excluded generated {} bytes",
        ahr_size, generated_size
    ));
    source_server.stop().await;
    Ok(())
}
