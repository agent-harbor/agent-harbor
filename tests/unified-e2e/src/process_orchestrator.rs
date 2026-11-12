// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process orchestrator: manages LLM API Proxy subprocess and in-process REST server
//! for E2E testing.
//!
//! This module provides:
//! - `ProxyHandle`: manages the lifecycle of the LLM API Proxy process running in
//!   test-server mode.
//! - `UltimateTestOrchestrator`: coordinates an in-process REST server (with default
//!   LLM provider URL pointing at the proxy), the proxy subprocess, and a seeded
//!   workspace copied from a fixture directory.

use crate::test_prereqs::{ensure_ah_binary_for_e2e, ensure_workspace_binary};
use ah_process_output::ReliableOutput;
use ah_rest_server::fleet_assignment::DynamicHostRegistry;
use ah_semantic_index::{DocType, DocumentMeta, SemanticIndex, SqliteSemanticIndex};
use anyhow::{Context, Result};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::AbortHandle;
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

/// Timeout for waiting for the port announcement when using dynamic port allocation.
const PORT_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Prefix used by the proxy when announcing its listening port.
const PORT_ANNOUNCEMENT_PREFIX: &str = "[llm-api-proxy] Server listening on port ";

/// Default interval between health check retries.
const HEALTH_CHECK_RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Maximum number of health check retries.
const HEALTH_CHECK_MAX_RETRIES: usize = 10;

/// Handle to a running LLM API Proxy process.
///
/// Manages the lifecycle of the proxy. When dropped, kills the process.
pub struct ProxyHandle {
    child: Option<Child>,
    /// Actual port the proxy bound to (discovered from stdout or health checks).
    pub port: u16,
}

impl ProxyHandle {
    /// Start the LLM API Proxy in test-server mode with a scenario file.
    ///
    /// Spawns the binary with `test-server --port 0 --scenario-file <path>
    /// --agent-type mock-agent --backend-style anthropic`. Port 0 triggers
    /// dynamic allocation; the actual port is read from stdout.
    pub async fn start(scenario_path: &Path) -> Result<Self> {
        Self::start_with_log_dir(scenario_path, Path::new("/dev/null")).await
    }

    /// Start the proxy with stderr redirected to `proxy.log` in `log_dir`.
    pub async fn start_with_log_dir(scenario_path: &Path, log_dir: &Path) -> Result<Self> {
        let binary = find_proxy_binary()?;
        let port: u16 = 0; // dynamic allocation

        info!("Starting proxy: {} test-server", binary.display());

        // Redirect stderr to a log file in the dump directory.
        let stderr_stdio: std::process::Stdio =
            if let Ok(f) = std::fs::File::create(log_dir.join("proxy.log")) {
                f.into()
            } else {
                std::process::Stdio::piped()
            };

        let mut cmd = Command::new(&binary);
        cmd.arg("test-server")
            .arg("--port")
            .arg(port.to_string())
            .arg("--scenario-file")
            .arg(scenario_path)
            .arg("--agent-type")
            .arg("mock-agent")
            .arg("--backend-style")
            .arg("anthropic")
            .stdout(std::process::Stdio::piped())
            .stderr(stderr_stdio);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to start proxy: {}", binary.display()))?;

        let pid = child.id();
        debug!("Proxy process spawned with PID: {:?}", pid);

        // Discover the actual port from stdout.
        let stdout = child
            .stdout
            .take()
            .context("Failed to capture proxy stdout for port discovery")?;

        let actual_port = timeout(PORT_DISCOVERY_TIMEOUT, discover_port(stdout))
            .await
            .context("Timeout waiting for proxy port announcement")?
            .context("Failed to discover proxy port from stdout")?;

        info!(
            "Proxy listening on dynamically assigned port {}",
            actual_port
        );

        Ok(Self {
            child: Some(child),
            port: actual_port,
        })
    }

    /// Get the base URL for the proxy.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Wait for the proxy to become ready via HTTP health checks.
    pub async fn wait_ready(&mut self) -> Result<()> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .context("Failed to build HTTP client")?;

        let health_url = format!("http://127.0.0.1:{}/health", self.port);

        for attempt in 1..=HEALTH_CHECK_MAX_RETRIES {
            debug!(
                "Health check attempt {}/{}",
                attempt, HEALTH_CHECK_MAX_RETRIES
            );

            // Check if process died.
            if let Some(ref mut child) = self.child {
                if let Ok(Some(status)) = child.try_wait() {
                    anyhow::bail!("Proxy exited prematurely with status: {status}");
                }
            }

            match client.get(&health_url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    info!("Proxy health check passed on attempt {}", attempt);
                    return Ok(());
                }
                Ok(resp) => {
                    debug!(
                        "Health check returned non-success status: {}",
                        resp.status()
                    );
                }
                Err(e) => {
                    debug!("Health check request failed: {}", e);
                }
            }

            if attempt < HEALTH_CHECK_MAX_RETRIES {
                sleep(HEALTH_CHECK_RETRY_INTERVAL).await;
            }
        }

        anyhow::bail!(
            "Proxy health check failed after {} attempts on port {}",
            HEALTH_CHECK_MAX_RETRIES,
            self.port
        )
    }

    /// Kill the proxy process explicitly.
    pub async fn kill(&mut self) -> Result<()> {
        if let Some(mut child) = self.child.take() {
            debug!("Killing proxy process");
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        Ok(())
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Avoid any logging in Drop: logging can panic during unwinding,
            // and test teardown should be best-effort only.
            let _ = child.start_kill();
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                    Err(_) => break,
                }
            }
        }
    }
}

/// Read stdout lines looking for the port announcement.
async fn discover_port(stdout: tokio::process::ChildStdout) -> Result<u16> {
    let mut reader = BufReader::new(stdout).lines();

    while let Some(line) = reader.next_line().await? {
        debug!("Proxy stdout: {}", line);

        if let Some(port_str) = line.strip_prefix(PORT_ANNOUNCEMENT_PREFIX) {
            let port: u16 = port_str
                .trim()
                .parse()
                .with_context(|| format!("Failed to parse port from: {}", line))?;
            return Ok(port);
        }
    }

    anyhow::bail!(
        "Proxy process ended without printing port announcement (expected prefix '{}')",
        PORT_ANNOUNCEMENT_PREFIX
    )
}

/// Locate the llm-api-proxy binary.
fn find_proxy_binary() -> Result<PathBuf> {
    ensure_workspace_binary("llm-api-proxy", "llm-api-proxy", "LLM_API_PROXY_BIN")
        .context("llm-api-proxy binary should be available or buildable from source")
}

// =============================================================================
// UltimateTestOrchestrator
// =============================================================================

/// Full test orchestrator: proxy + in-process REST server + seeded workspace.
///
/// Coordinates the lifecycle of:
/// 1. An LLM API Proxy subprocess (via `ProxyHandle`) serving scenario responses
/// 2. An in-process REST server with `default_llm_provider_url` pointing at the proxy
/// 3. A temporary workspace directory seeded from a fixture and git-initialized
/// 4. A dump directory for evidence capture (logs, SSE events, workspace snapshots)
pub struct UltimateTestOrchestrator {
    /// Handle to the LLM API Proxy subprocess.
    pub proxy: ProxyHandle,
    /// Address the in-process REST server is listening on.
    pub server_addr: SocketAddr,
    /// Abort handles for the REST server and its background tasks.
    pub server_abort_handles: Vec<AbortHandle>,
    /// Path to the temporary workspace (seeded from fixture, git-initialized).
    pub workspace_dir: PathBuf,
    /// Dynamic host registry shared with the REST server.
    ///
    /// Tests can register/unregister executors here and the REST API
    /// (e.g. `GET /api/v1/executors`) will reflect the changes immediately.
    pub host_registry: Arc<DynamicHostRegistry>,
    /// Evidence capture dump directory.
    ///
    /// All subprocess logs, SSE events, and workspace snapshots are written here.
    /// Set `AH_E2E_DUMP_DIR` to control the path; defaults to `dumps/unified-e2e`.
    pub dump_dir: PathBuf,
    /// Temp directory handle — kept alive so the directory is not deleted.
    _temp_dir: tempfile::TempDir,
}

impl UltimateTestOrchestrator {
    /// Start the full test infrastructure.
    ///
    /// 1. Starts the LLM API Proxy with the given scenario file
    /// 2. Starts an in-process REST server with `default_llm_provider_url` set
    /// 3. Copies the workspace fixture to a temp directory and initializes git
    pub async fn start(scenario_path: &Path, workspace_fixture: &Path) -> Result<Self> {
        // 0. Create dump directory for evidence capture
        let dump_dir = create_dump_dir()?;
        info!("Dump directory: {}", dump_dir.display());

        // Copy the scenario file into the dump directory for reference.
        if let Ok(content) = std::fs::read_to_string(scenario_path) {
            let _ = std::fs::write(dump_dir.join("scenario.yaml"), &content);
        }

        // Set AH_LOG_FILE so ALL AH subprocesses (agent record, agent start,
        // mock-agent) write their logs to the dump directory. This env var is
        // checked by `ah_logging::get_standard_log_path_for_component()`.
        let ah_log_file = dump_dir.join("ah-components.log");
        std::env::set_var("AH_LOG_FILE", &ah_log_file);

        // Ensure fleet commands execute for real (not mocked) when agents
        // invoke `ah agent followers run`. The fleet config in
        // `.agents/config.toml` defines followers; this env var ensures
        // commands are dispatched via `bash -lc` on each follower.
        std::env::set_var("AH_FLEETCTL__MOCK_EXEC", "false");

        // Put the locally-built `ah` at the front of PATH and expose it via
        // AH_BIN so nested executor code never resolves the integration-test
        // binary as if it were the CLI.
        let ah_binary = ensure_ah_binary_for_e2e().context("failed to configure ah binary")?;
        info!("Configured AH_BIN for local binary {}", ah_binary.display());

        // 1. Start LLM API Proxy (stderr → proxy.log in dump dir)
        let mut proxy = ProxyHandle::start_with_log_dir(scenario_path, &dump_dir).await?;
        proxy.wait_ready().await?;
        let proxy_url = proxy.url();
        info!("Proxy ready at {}", proxy_url);

        // 2. Start in-process REST server with default LLM provider URL
        let (server_addr, abort_handles, host_registry) =
            start_rest_server_with_llm_default(&proxy_url).await?;
        info!("REST server listening on {}", server_addr);

        // 3. Copy workspace fixture to temp dir and initialize git (leader workspace)
        let temp_dir =
            tempfile::TempDir::new().context("Failed to create temp dir for workspace")?;
        let workspace_dir = temp_dir.path().join("workspace");
        copy_workspace_fixture(workspace_fixture, &workspace_dir)?;
        info!("Leader workspace seeded at {}", workspace_dir.display());

        // 3b. Build semantic index for the workspace fixture files
        build_semantic_index(&workspace_dir).await?;
        info!("Semantic index built for workspace");

        // 4. Create per-follower workspaces, fleet config, and start Mutagen sync.
        //
        // Each follower gets its own directory synced from the leader workspace
        // via Mutagen (local-to-local mode, `one-way-replica`). This is the
        // same sync mechanism used in production (where beta is a remote SSH
        // host). The `--fence` flag in `ah agent followers run` triggers
        // `mutagen project flush` to ensure sync completes before commands run.
        let follower_names = ["executor-1", "executor-2", "executor-3"];
        let mut follower_dirs = Vec::new();
        for name in &follower_names {
            let dir = temp_dir.path().join(name);
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("Failed to create follower dir: {}", name))?;
            follower_dirs.push((name.to_string(), dir));
        }

        // Write .agents/config.toml with per-follower workspace-dir.
        let agents_dir = workspace_dir.join(".agents");
        std::fs::create_dir_all(&agents_dir)?;
        let mut config_toml = String::from(
            "[fleetctl]\ndefault-fleet = \"default\"\nmock-exec = false\nnon-interactive = true\n\n\
             [[fleet-followers]]\nfleet = \"default\"\n\n",
        );
        for (name, dir) in &follower_dirs {
            config_toml.push_str(&format!(
                "  [[fleet-followers.followers]]\n  name = \"{}\"\n  os = \"linux\"\n  workspace-dir = \"{}\"\n\n",
                name,
                dir.display()
            ));
        }
        std::fs::write(agents_dir.join("config.toml"), &config_toml)?;

        // Sync leader workspace to follower directories.
        // Try Mutagen first (production-like), fall back to direct copy for CI/test.
        let mutagen_available = which::which("mutagen").is_ok();
        let use_mutagen = mutagen_available && std::env::var("AH_TEST_SKIP_MUTAGEN").is_err();

        if use_mutagen {
            let username = std::env::var("USER")
                .or_else(|_| std::env::var("LOGNAME"))
                .unwrap_or_else(|_| "root".to_string());
            let mut mutagen_yml = String::from("sync:\n");
            for (name, dir) in &follower_dirs {
                // `one-way-replica` deletes any path on beta that doesn't exist
                // on alpha, so anything the follower writes — pytest sentinels in
                // `.ah/follower-tests/`, scratch directories, etc. — has to be on
                // the ignore list or Mutagen will reap it before the leader has
                // a chance to check for it. The test waits 60s for
                // `.ah/follower-tests/${AH_FLEET_HOST_NAME}-{greeting,farewell}.passed`,
                // so without `.ah/` here the test panics with
                // "follower pytest sentinels missing after 60s" even though the
                // pytest+touch commands run successfully on every follower.
                mutagen_yml.push_str(&format!(
                    "  {}:\n    alpha: \".\"\n    beta: \"{}@localhost:{}\"\n    mode: \"one-way-replica\"\n    ignore:\n      paths:\n        - \".git/\"\n        - \".agents/\"\n        - \".ah/\"\n        - \"__pycache__/\"\n        - \".pytest_cache/\"\n\n",
                    name,
                    username,
                    dir.display()
                ));
            }
            std::fs::write(workspace_dir.join("mutagen.yml"), &mutagen_yml)?;

            let mutagen_start = std::process::Command::new("mutagen")
                .args(["project", "start", "-f", "mutagen.yml"])
                .current_dir(&workspace_dir)
                .reliable_output()
                .context("Failed to start Mutagen project")?;
            if mutagen_start.status.success() {
                info!(
                    "Mutagen sync started: leader → {} followers",
                    follower_names.len()
                );
            } else {
                let stderr = String::from_utf8_lossy(&mutagen_start.stderr);
                warn!(
                    "Mutagen project start failed (falling back to direct copy): {}",
                    stderr
                );
                symlink_workspace_to_followers(&workspace_dir, &follower_dirs)?;
                info!(
                    "Symlink sync completed (Mutagen fallback): leader → {} followers",
                    follower_names.len()
                );
            }
        } else {
            if !mutagen_available {
                warn!("Mutagen not found in PATH, using symlink sync for followers");
            } else {
                warn!("AH_TEST_SKIP_MUTAGEN set, using symlink sync for followers");
            }
            symlink_workspace_to_followers(&workspace_dir, &follower_dirs)?;
            info!(
                "Symlink sync completed: leader → {} followers",
                follower_names.len()
            );
        }

        Ok(Self {
            proxy,
            server_addr,
            server_abort_handles: abort_handles,
            workspace_dir,
            host_registry,
            dump_dir,
            _temp_dir: temp_dir,
        })
    }

    /// Get the base URL for the REST server.
    pub fn server_url(&self) -> String {
        format!("http://{}", self.server_addr)
    }

    /// Get the base URL for the LLM API Proxy.
    pub fn proxy_url(&self) -> String {
        self.proxy.url()
    }

    /// Dump SSE events from all discovered sessions to the dump directory.
    pub async fn dump_session_events(&self, session_ids: &[String], http: &reqwest::Client) {
        let sessions_dir = self.dump_dir.join("sessions");
        let _ = std::fs::create_dir_all(&sessions_dir);

        for sid in session_ids {
            let events_url = format!("http://{}/api/v1/sessions/{}/events", self.server_addr, sid);
            // Read buffered SSE data with a short timeout.
            let mut body = String::new();
            if let Ok(Ok(mut resp)) =
                tokio::time::timeout(Duration::from_secs(2), http.get(&events_url).send()).await
            {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                while tokio::time::Instant::now() < deadline {
                    match tokio::time::timeout(Duration::from_millis(200), resp.chunk()).await {
                        Ok(Ok(Some(chunk))) => {
                            body.push_str(&String::from_utf8_lossy(&chunk));
                        }
                        _ => break,
                    }
                }
            }
            if !body.is_empty() {
                let path = sessions_dir.join(format!("{}.sse", sid));
                let _ = std::fs::write(&path, &body);
                info!(
                    "Dumped {} bytes of SSE events for session {} to {}",
                    body.len(),
                    sid,
                    path.display()
                );
            }
        }
    }

    /// Create a tar.gz snapshot of the workspace directory (excluding .git).
    ///
    /// The archive is saved as `{name}.tar.gz` in the dump directory.
    pub fn snapshot_workspace(&self, name: &str) {
        let archive_path = self.dump_dir.join(format!("{}.tar.gz", name));
        let result = std::process::Command::new("tar")
            .arg("czf")
            .arg(&archive_path)
            .arg("--exclude=.git")
            .arg("-C")
            .arg(self.workspace_dir.parent().unwrap_or(&self.workspace_dir))
            .arg(
                self.workspace_dir
                    .file_name()
                    .unwrap_or_else(|| std::ffi::OsStr::new("workspace")),
            )
            .reliable_output();
        match result {
            Ok(output) if output.status.success() => {
                info!(
                    "Workspace snapshot '{}' saved to {}",
                    name,
                    archive_path.display()
                );
            }
            Ok(output) => {
                warn!(
                    "Workspace snapshot '{}' failed: {}",
                    name,
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            Err(e) => {
                warn!("Workspace snapshot '{}' failed to run tar: {}", name, e);
            }
        }
    }

    /// Dump the workspace file listing to the dump directory.
    pub fn dump_workspace_listing(&self) {
        let mut listing = String::new();
        if let Ok(output) = std::process::Command::new("find")
            .arg(&self.workspace_dir)
            .arg("-type")
            .arg("f")
            .arg("-not")
            .arg("-path")
            .arg("*/.git/*")
            .reliable_output()
        {
            listing = String::from_utf8_lossy(&output.stdout).to_string();
        }
        let path = self.dump_dir.join("workspace-listing.txt");
        let _ = std::fs::write(&path, &listing);
        info!(
            "Workspace listing ({} files) written to {}",
            listing.lines().count(),
            path.display()
        );
    }

    /// Write a summary markdown file to the dump directory.
    pub fn write_summary(&self, content: &str) {
        let path = self.dump_dir.join("SUMMARY.md");
        let _ = std::fs::write(&path, content);
    }

    /// Shut down all managed processes and tasks.
    pub async fn cleanup(&mut self) {
        // Terminate Mutagen project (if running).
        let _ = std::process::Command::new("mutagen")
            .args(["project", "terminate"])
            .current_dir(&self.workspace_dir)
            .reliable_output();
        let _ = self.proxy.kill().await;
        for handle in &self.server_abort_handles {
            handle.abort();
        }
        info!("UltimateTestOrchestrator cleaned up");
        info!("Evidence dump directory: {}", self.dump_dir.display());
    }
}

impl Drop for UltimateTestOrchestrator {
    fn drop(&mut self) {
        for handle in &self.server_abort_handles {
            handle.abort();
        }
        // ProxyHandle has its own Drop impl that kills the child process.
    }
}

/// Start an in-process REST server with `default_llm_provider_url` configured.
///
/// This is a variant of the `start_rest_server()` in `full_e2e.rs` that also
/// sets the default LLM provider URL so that all agent-harbor tasks route their
/// LLM calls through the proxy.
async fn start_rest_server_with_llm_default(
    default_llm_provider_url: &str,
) -> Result<(SocketAddr, Vec<AbortHandle>, Arc<DynamicHostRegistry>)> {
    use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};

    let unique_db_path = std::env::temp_dir().join(format!(
        "ah_unified_e2e_{}.sqlite",
        uuid::Uuid::new_v4().as_simple()
    ));

    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: unique_db_path.to_string_lossy().to_string(),
        ..Default::default()
    };

    // Set the default LLM provider URL so tasks automatically use the proxy.
    config.execution.default_llm_provider_url = Some(default_llm_provider_url.to_string());

    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .context("Failed to create server dependencies")?;

    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();

    // Clone the host registry before moving state into the server so we can
    // return it to the test for programmatic executor registration.
    let host_registry = state.host_registry.clone();

    let server = Server::with_state(config, state).await.context("Failed to create server")?;

    let bound_server = server.bind().await.context("Failed to bind server")?;
    let bind_addr = bound_server.local_addr();

    info!("REST server (with LLM default) bound to {}", bind_addr);

    // Set AH_SERVER_PORT so the AgentHarborExecutor (spawned by the task handler)
    // knows which port to pass to the loop driver.
    std::env::set_var("AH_SERVER_PORT", bind_addr.port().to_string());

    let server_handle = tokio::spawn(async move {
        if let Err(e) = bound_server.serve().await {
            warn!("REST server error: {}", e);
        }
    });
    bg_abort_handles.push(server_handle.abort_handle());

    // Brief pause for server to accept connections.
    sleep(Duration::from_millis(100)).await;

    Ok((bind_addr, bg_abort_handles, host_registry))
}

/// Create a timestamped dump directory for evidence capture.
///
/// Uses `AH_E2E_DUMP_DIR` env var as the parent, defaulting to `dumps/`.
/// Each run gets a unique subdirectory: `{timestamp}_unified_e2e/`.
fn create_dump_dir() -> Result<PathBuf> {
    let parent = std::env::var("AH_E2E_DUMP_DIR").unwrap_or_else(|_| "dumps".to_string());
    let epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let dir = PathBuf::from(parent).join(format!(
        "{}_{}_unified_e2e",
        epoch,
        uuid::Uuid::new_v4().as_simple()
    ));
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("Failed to create dump directory: {}", dir.display()))?;
    Ok(dir)
}

/// Build a semantic index for the workspace, indexing all fixture documents.
///
/// Creates `.ah/semantic-index.db` and indexes:
/// - `specs/Feature-Spec.md` as `DocType::Spec`
/// - `.ah/memory/preferences.md` as `DocType::Memory`
/// - `.ah/memory/decisions.md` as `DocType::Memory`
/// - `Feature.milestones.org` as `DocType::Milestone`
async fn build_semantic_index(workspace_dir: &Path) -> Result<()> {
    let db_path = workspace_dir.join(".ah/semantic-index.db");
    let index = SqliteSemanticIndex::open(&db_path)
        .await
        .context("Failed to create semantic index")?;

    let files_to_index: &[(&str, DocType)] = &[
        ("specs/Feature-Spec.md", DocType::Spec),
        (".ah/memory/preferences.md", DocType::Memory),
        (".ah/memory/decisions.md", DocType::Memory),
        ("Feature.milestones.org", DocType::Milestone),
    ];

    for (rel_path, doc_type) in files_to_index {
        let full_path = workspace_dir.join(rel_path);
        let content = std::fs::read_to_string(&full_path)
            .with_context(|| format!("Failed to read fixture file: {}", rel_path))?;

        let title = Path::new(rel_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(rel_path)
            .to_string();

        let meta = DocumentMeta {
            id: rel_path.to_string(),
            source_path: rel_path.to_string(),
            doc_type: *doc_type,
            title,
            last_modified: String::new(),
            tags: Vec::new(),
        };

        index
            .index_document(&meta, &content)
            .await
            .with_context(|| format!("Failed to index: {}", rel_path))?;

        debug!("Indexed {} as {:?}", rel_path, doc_type);
    }

    let count = index.document_count().await.context("Failed to get document count")?;
    info!(
        "Semantic index built: {} documents in {}",
        count,
        db_path.display()
    );

    Ok(())
}

/// Copy a workspace fixture directory to a target path and initialize a git repo.
///
/// Recursively copies all files and directories from `fixture_src` to `target_dir`,
/// then runs `git init` and creates an initial empty commit so the workspace is
/// a valid git repository (required by `RepoConfig`).
fn copy_workspace_fixture(fixture_src: &Path, target_dir: &Path) -> Result<()> {
    anyhow::ensure!(
        fixture_src.is_dir(),
        "Fixture source is not a directory: {}",
        fixture_src.display()
    );

    copy_dir_recursive(fixture_src, target_dir)
        .with_context(|| format!("Failed to copy fixture from {}", fixture_src.display()))?;

    // Initialize git repo.
    let git_init = std::process::Command::new("git")
        .args(["init", "--initial-branch", "main"])
        .current_dir(target_dir)
        .reliable_output()
        .context("Failed to run git init in workspace")?;
    anyhow::ensure!(
        git_init.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&git_init.stderr)
    );

    // Stage all files and create initial commit.
    let git_add = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(target_dir)
        .reliable_output()
        .context("Failed to run git add in workspace")?;
    anyhow::ensure!(
        git_add.status.success(),
        "git add failed: {}",
        String::from_utf8_lossy(&git_add.stderr)
    );

    let git_commit = std::process::Command::new("git")
        .args([
            "-c",
            "user.email=test@e2e.test",
            "-c",
            "user.name=E2E Test",
            "commit",
            "--allow-empty",
            "-m",
            "Initial workspace from fixture",
        ])
        .current_dir(target_dir)
        .reliable_output()
        .context("Failed to run git commit in workspace")?;
    anyhow::ensure!(
        git_commit.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&git_commit.stderr)
    );

    debug!(
        "Workspace fixture copied and git-initialized at {}",
        target_dir.display()
    );
    Ok(())
}

/// Recursively copy a directory tree.
fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)
        .with_context(|| format!("Failed to create directory: {}", dst.display()))?;

    for entry in std::fs::read_dir(src)
        .with_context(|| format!("Failed to read directory: {}", src.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());

        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path).with_context(|| {
                format!(
                    "Failed to copy {} -> {}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
        }
    }

    Ok(())
}

/// Symlink each follower directory to the leader workspace.
///
/// Instead of copying files, we remove the pre-created follower directories and replace
/// them with symlinks pointing to the leader workspace. This provides instant "sync" —
/// any file created in the leader workspace is immediately visible in every follower.
fn symlink_workspace_to_followers(
    workspace_dir: &Path,
    follower_dirs: &[(String, PathBuf)],
) -> Result<()> {
    for (_name, dir) in follower_dirs {
        // Remove the empty directory created earlier
        if dir.exists() {
            std::fs::remove_dir_all(dir)?;
        }
        // Create a symlink from follower dir → leader workspace
        #[cfg(unix)]
        let symlink_result = std::os::unix::fs::symlink(workspace_dir, dir);
        #[cfg(windows)]
        let symlink_result = std::os::windows::fs::symlink_dir(workspace_dir, dir);
        symlink_result.with_context(|| {
            format!(
                "Failed to symlink {} → {}",
                dir.display(),
                workspace_dir.display()
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_port_announcement_parsing() {
        let line = format!("{}54321", PORT_ANNOUNCEMENT_PREFIX);
        let port_str = line.strip_prefix(PORT_ANNOUNCEMENT_PREFIX).unwrap();
        let port: u16 = port_str.parse().unwrap();
        assert_eq!(port, 54321);
    }

    #[test]
    fn test_find_proxy_binary_env_override() {
        // When env var is set, it should be used directly.
        let temp_dir = tempfile::TempDir::new().unwrap();
        let proxy_path = temp_dir.path().join("test-proxy");
        std::fs::write(&proxy_path, "").unwrap();
        std::env::set_var("LLM_API_PROXY_BIN", &proxy_path);
        let result = find_proxy_binary().unwrap();
        assert_eq!(result, proxy_path);
        std::env::remove_var("LLM_API_PROXY_BIN");
    }
}
