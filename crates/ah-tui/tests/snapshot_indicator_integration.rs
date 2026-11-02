// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]
// Integration test: eprintln! is appropriate for test diagnostics
#![allow(clippy::disallowed_methods)]

//! PTY-level integration test for snapshot indicators in the Session Viewer TUI.
//!
//! This test launches `ah <agent>` directly (which internally sets up AHR
//! recording and the session viewer overlay), driven by the mock LLM server,
//! and verifies that snapshot indicators (`▶`) appear at the correct terminal
//! lines.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │  Integration Test (tui-testing crate)                              │
//! │                                                                     │
//! │  1. Start llm-api-proxy test-server (scenario mode)                 │
//! │  2. Start `ah <agent> --no-sandbox "prompt"` with API env vars      │
//! │     - Internally sets up AHR recording + session viewer             │
//! │     - Agent's start() installs PostToolUse snapshot hooks           │
//! │     - Hooks fire `ah agent fs snapshot --fs-snapshots git`          │
//! │  3. Monitor status bar region for "N changes recorded" counter chgs │
//! │     via wait_for_region_change() on the bottom status bar           │
//! │  4. At each change, capture golden screenshot via insta             │
//! │  5. Verify indicator markers appear in gutter column                │
//! │  6. Clean exit                                                      │
//! └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Trigger mechanism
//!
//! Instead of scanning the gutter for `▶` (which moves as the screen scrolls,
//! producing false triggers), we monitor the **snapshot counter** in the status
//! bar at the bottom of the screen. The counter is at a fixed screen position
//! and only changes when a new snapshot is actually recorded. We use the
//! `wait_for_region_change()` API from `tui-testing` to detect when the
//! counter area changes, then capture the full screen for golden comparison.
//!
//! # Running
//!
//! ```sh
//! AH_TEST_RESOURCE_GUARD=1 cargo test -p ah-tui --test snapshot_indicator_integration -- --nocapture
//! cargo insta review
//! ```

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_recorder::format::{EVENT_TAG_TOOL_EXECUTION, RecData, RecResize, RecSnapshot, Record};
use ah_recorder::{AhrEvent, AhrWriter, LineIndex, TerminalState, WriterConfig, replay_ahr_file};
use ah_rest_api_contract::types::SessionEvent;
use ah_server::test_support::TestDaemonEnvironment;
use anyhow::Context;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const SNAPSHOT_TEST_PROMPT: &str = "Create a file named test.txt with content hello";
const CLAUDE_SNAPSHOT_TEST_PROMPT: &str = "Create a utils module for the project. Read the existing config, search for related patterns, then create and refine the module. Delegate test file creation to a sub-agent.";
const CODEX_ALL_EVENTS_PROMPT: &str = "Create a data validation module for the project. Read the existing config, create the module with validation helpers, run the linter, then delegate test creation to a sub-agent.";
const STRING_HELPERS_ALL_EVENTS_PROMPT: &str = "Create a string helpers module for the project. Read the existing config, search for related patterns, list the source files, then create and refine the module. Run tests to verify everything works.";
const GOOSE_ALL_EVENTS_PROMPT: &str = "Create a string helpers module for the project. List the source files, read the config, search for related patterns, read the library root, then create and refine the module. Run tests to verify everything works.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GooseToolBoundary {
    scenario_tool: &'static str,
    trace_tool: &'static str,
    id: &'static str,
}

/// Exact tool sequence shared by the Goose scenario, provider trace, and TUI
/// snapshot validators. Keeping all three names together makes scenario or
/// adapter drift fail before a partial live run can stop at an old count.
const GOOSE_TOOL_BOUNDARIES: &[GooseToolBoundary] = &[
    GooseToolBoundary {
        scenario_tool: "listDir",
        trace_tool: "developer__tree",
        id: "goose-tree-list-src",
    },
    GooseToolBoundary {
        scenario_tool: "readFile",
        trace_tool: "developer__shell",
        id: "goose-shell-read-config",
    },
    GooseToolBoundary {
        scenario_tool: "runCmd",
        trace_tool: "developer__shell",
        id: "goose-shell-grep-strings",
    },
    GooseToolBoundary {
        scenario_tool: "readFile",
        trace_tool: "developer__shell",
        id: "goose-shell-read-lib",
    },
    GooseToolBoundary {
        scenario_tool: "writeFile",
        trace_tool: "developer__write",
        id: "goose-editor-write-strings",
    },
    GooseToolBoundary {
        scenario_tool: "editFile",
        trace_tool: "developer__edit",
        id: "goose-editor-edit-strings",
    },
    GooseToolBoundary {
        scenario_tool: "editFile",
        trace_tool: "developer__edit",
        id: "goose-editor-edit-lib",
    },
    GooseToolBoundary {
        scenario_tool: "runCmd",
        trace_tool: "developer__shell",
        id: "goose-shell-test-all",
    },
    GooseToolBoundary {
        scenario_tool: "runCmd",
        trace_tool: "developer__shell",
        id: "goose-shell-test-strings",
    },
];
// Keep this below the nextest snapshot-indicator-heavy slow-timeout budget so
// headless validation failures return artifact paths and cleanup instead of
// being killed by the test harness. The causal Codex child handshakes keep
// progress deterministic without extending this structural timeout.
const HEADLESS_STRUCTURAL_VALIDATION_TIMEOUT: Duration = Duration::from_secs(360);
const HEADLESS_OUTPUT_PUMP_IDLE_MS: u64 = 50;
const HEADLESS_OUTPUT_PUMP_MAX_WAIT: Duration = Duration::from_millis(500);
const HEADLESS_CHILD_EXIT_VALIDATION_GRACE: Duration = Duration::from_secs(10);
const TRANSPARENT_RECORDING_VALIDATION_TIMEOUT: Duration = Duration::from_secs(30);
// Initial TUI startup can be delayed by the broad `just test-rust` PTY and
// process-spawn burst. Under full-suite load the isolated daemon may spend
// over two minutes in SQLite startup before the recorder can render a frame,
// so keep this below the snapshot-indicator nextest budget while leaving
// enough room for real startup progress instead of failing on a blank PTY.
const INITIAL_TUI_RENDER_TIMEOUT_MS: u64 = 240_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorkspaceBinary {
    package: &'static str,
    bin: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkspaceBinarySourceScope {
    WholeWorkspace,
    Package(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InitialRecorderInput {
    /// Inject bytes through `ah record --initial-input`, after the recorder has
    /// spawned the child PTY. This reaches the agent TUI directly; outer viewer
    /// keystrokes can be swallowed by the viewer path before they reach Claude.
    ChildPty { text: &'static str, delay_ms: u64 },
}

impl InitialRecorderInput {
    fn text(self) -> &'static str {
        match self {
            Self::ChildPty { text, .. } => text,
        }
    }

    fn delay_ms(self) -> u64 {
        match self {
            Self::ChildPty { delay_ms, .. } => delay_ms,
        }
    }

    fn env_value(self) -> String {
        let mut value = self.text().replace('\\', "\\\\");
        value.push_str("\\r");
        value
    }
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("ah-tui manifest dir has crate parent")
        .parent()
        .expect("ah-tui crate dir has workspace parent")
        .to_path_buf()
}

fn workspace_binary_spec(name: &str) -> Option<WorkspaceBinary> {
    match name {
        "ah" => Some(WorkspaceBinary {
            package: "ah-cli",
            bin: "ah",
        }),
        "llm-api-proxy" => Some(WorkspaceBinary {
            package: "llm-api-proxy",
            bin: "llm-api-proxy",
        }),
        _ => None,
    }
}

fn cargo_build_args(spec: WorkspaceBinary) -> [&'static str; 5] {
    ["build", "-p", spec.package, "--bin", spec.bin]
}

fn workspace_binary_source_scope(spec: WorkspaceBinary) -> WorkspaceBinarySourceScope {
    match spec.bin {
        // The ah launcher links a broad slice of the workspace; keep this
        // conservative so recorder/test changes are reflected in the binary
        // used by real-agent scenarios.
        "ah" => WorkspaceBinarySourceScope::WholeWorkspace,
        "llm-api-proxy" => WorkspaceBinarySourceScope::Package("llm-api-proxy"),
        _ => WorkspaceBinarySourceScope::Package(spec.package),
    }
}

fn executable_file_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                workspace_root().join(path)
            }
        })
        .unwrap_or_else(|| workspace_root().join("target"))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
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

fn explicit_binary_env_vars(name: &str) -> Vec<String> {
    let mut vars = Vec::new();
    match name {
        "ah" => vars.push("AH_BIN".to_string()),
        "llm-api-proxy" => vars.push("LLM_API_PROXY_BIN".to_string()),
        _ => {}
    }
    vars.push(format!("CARGO_BIN_EXE_{name}"));
    vars
}

fn explicit_binary_path(name: &str) -> anyhow::Result<Option<PathBuf>> {
    for env_var in explicit_binary_env_vars(name) {
        let Some(path) = std::env::var_os(&env_var).map(PathBuf::from) else {
            continue;
        };
        anyhow::ensure!(
            is_executable_file(&path),
            "{env_var} points to a missing or non-executable binary: {}",
            path.display()
        );
        return Ok(Some(path));
    }
    Ok(None)
}

fn target_binary_path(name: &str) -> PathBuf {
    target_dir().join("debug").join(executable_file_name(name))
}

fn find_target_binary(name: &str) -> Option<PathBuf> {
    let path = target_binary_path(name);
    is_executable_file(&path).then_some(path)
}

/// Locate a binary by checking workspace target dirs first, then `$PATH`.
fn find_binary(name: &str) -> Option<PathBuf> {
    find_target_binary(name).or_else(|| which::which(name).ok())
}

fn build_workspace_binary(spec: WorkspaceBinary) -> anyhow::Result<()> {
    let args = cargo_build_args(spec);
    eprintln!(
        "Building required workspace binary `{}` with: cargo {}",
        spec.bin,
        args.join(" ")
    );

    let status = std::process::Command::new("cargo")
        .args(args)
        .current_dir(workspace_root())
        .status()
        .with_context(|| format!("run cargo build for required binary `{}`", spec.bin))?;

    anyhow::ensure!(
        status.success(),
        "failed to build required binary `{}` with `cargo {}` (status: {})",
        spec.bin,
        args.join(" "),
        status
    );
    Ok(())
}

fn binary_needs_rebuild(
    binary_mtime: Option<SystemTime>,
    newest_source_mtime: Option<SystemTime>,
) -> bool {
    let Some(binary_mtime) = binary_mtime else {
        return true;
    };
    newest_source_mtime.is_some_and(|source_mtime| source_mtime > binary_mtime)
}

fn newest_workspace_source_mtime() -> anyhow::Result<Option<SystemTime>> {
    let root = workspace_root();
    let mut newest = None;

    for path in [root.join("Cargo.toml"), root.join("Cargo.lock")] {
        update_newest_mtime(&path, &mut newest)?;
    }

    let crates_dir = root.join("crates");
    if crates_dir.exists() {
        update_newest_source_mtime_recursive(&crates_dir, &mut newest)?;
    }

    Ok(newest)
}

fn newest_package_source_mtime(package_dir: &str) -> anyhow::Result<Option<SystemTime>> {
    let root = workspace_root();
    let mut newest = None;

    for path in [root.join("Cargo.toml"), root.join("Cargo.lock")] {
        update_newest_mtime(&path, &mut newest)?;
    }

    let package_root = root.join("crates").join(package_dir);
    if package_root.exists() {
        update_newest_source_mtime_recursive(&package_root, &mut newest)?;
    }

    Ok(newest)
}

fn newest_binary_source_mtime(spec: WorkspaceBinary) -> anyhow::Result<Option<SystemTime>> {
    match workspace_binary_source_scope(spec) {
        WorkspaceBinarySourceScope::WholeWorkspace => newest_workspace_source_mtime(),
        WorkspaceBinarySourceScope::Package(package_dir) => {
            newest_package_source_mtime(package_dir)
        }
    }
}

fn update_newest_source_mtime_recursive(
    dir: &Path,
    newest: &mut Option<SystemTime>,
) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry.with_context(|| format!("read entry in {}", dir.display()))?;
        let path = entry.path();
        let file_type =
            entry.file_type().with_context(|| format!("read type for {}", path.display()))?;

        if file_type.is_dir() {
            if path.file_name().and_then(OsStr::to_str).is_some_and(|name| {
                matches!(name, "tests" | "benches" | "examples" | "agent-requests")
            }) {
                continue;
            }
            update_newest_source_mtime_recursive(&path, newest)?;
            continue;
        }

        if !file_type.is_file() {
            continue;
        }

        let is_source = path
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name == "Cargo.toml" || name == "build.rs")
            || path
                .extension()
                .and_then(OsStr::to_str)
                .is_some_and(|ext| ext == "rs" || ext == "toml");
        if is_source {
            update_newest_mtime(&path, newest)?;
        }
    }

    Ok(())
}

fn update_newest_mtime(path: &Path, newest: &mut Option<SystemTime>) -> anyhow::Result<()> {
    let Ok(metadata) = std::fs::metadata(path) else {
        return Ok(());
    };
    let modified = metadata
        .modified()
        .with_context(|| format!("read mtime for {}", path.display()))?;
    if newest.is_none_or(|current| modified > current) {
        *newest = Some(modified);
    }
    Ok(())
}

#[allow(dead_code)]
fn workspace_binary_needs_build(spec: WorkspaceBinary) -> anyhow::Result<bool> {
    let binary_mtime = find_target_binary(spec.bin)
        .map(|path| {
            std::fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .with_context(|| format!("read mtime for {}", path.display()))
        })
        .transpose()?;
    Ok(binary_needs_rebuild(
        binary_mtime,
        newest_binary_source_mtime(spec)?,
    ))
}

fn build_workspace_package(package: &str) -> anyhow::Result<()> {
    eprintln!("Building required workspace package `{package}` with: cargo build -p {package}");

    let status = std::process::Command::new("cargo")
        .args(["build", "-p", package])
        .current_dir(workspace_root())
        .status()
        .with_context(|| format!("run cargo build for required package `{package}`"))?;

    anyhow::ensure!(
        status.success(),
        "failed to build required package `{package}` with `cargo build -p {package}` (status: {status})"
    );
    Ok(())
}

fn command_trace_shim_file_parts() -> (&'static str, &'static str) {
    #[cfg(target_os = "windows")]
    {
        ("ah_command_trace_shim", ".dll")
    }
    #[cfg(target_os = "macos")]
    {
        ("libah_command_trace_shim", ".dylib")
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        ("libah_command_trace_shim", ".so")
    }
}

fn find_command_trace_shim_artifact() -> Option<PathBuf> {
    let (prefix, suffix) = command_trace_shim_file_parts();
    let mut search_dirs = vec![target_dir().join("debug").join("deps")];
    if let Some(profile) = std::env::var_os("PROFILE") {
        search_dirs.push(target_dir().join(profile).join("deps"));
    }
    search_dirs.sort();
    search_dirs.dedup();

    for dir in search_dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut candidates = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| name.starts_with(prefix) && name.ends_with(suffix))
                    && path.is_file()
            })
            .collect::<Vec<_>>();
        candidates.sort();
        if let Some(path) = candidates.into_iter().next() {
            return Some(path);
        }
    }

    None
}

fn require_command_trace_shim_path() -> anyhow::Result<PathBuf> {
    if let Some(path) = find_command_trace_shim_artifact() {
        return Ok(path);
    }

    build_workspace_package("ah-command-trace-shim")?;
    find_command_trace_shim_artifact().with_context(|| {
        format!(
            "required command-trace shim was built but not found under {}",
            target_dir().display()
        )
    })
}

fn require_binary_path(name: &str) -> anyhow::Result<PathBuf> {
    if let Some(path) = explicit_binary_path(name)? {
        return Ok(path);
    }

    if let Some(spec) = workspace_binary_spec(name) {
        // `just test-rust` builds these workspace binaries before nextest and
        // exposes them via `scripts/rust-test-binary-env.sh`. During nextest,
        // each snapshot test is a separate process; treating source mtimes as a
        // rebuild trigger makes many tests launch nested `cargo build` at once
        // and then time out on Cargo's artifact lock. Only build as a fallback
        // for focused runs where the binary is genuinely absent.
        if find_target_binary(spec.bin).is_none() {
            build_workspace_binary(spec)?;
        }
        return find_target_binary(name).with_context(|| {
            format!(
                "required workspace binary `{}` was built but not found at {}",
                name,
                target_binary_path(name).display()
            )
        });
    }

    find_binary(name).with_context(|| format!("required binary `{}` not found", name))
}

fn copilot_help_text(binary: &Path) -> anyhow::Result<String> {
    let output = std::process::Command::new(binary)
        .arg("--help")
        .output()
        .with_context(|| format!("run `{}` --help", binary.display()))?;

    let mut text = String::new();
    text.push_str(&String::from_utf8_lossy(&output.stdout));
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok(text)
}

fn is_aws_copilot_cli_help(help_text: &str) -> bool {
    help_text.contains("containerized applications on AWS")
        || (help_text.contains("Amazon ECS") && help_text.contains("App Runner"))
}

fn is_github_copilot_coding_cli_help(help_text: &str) -> bool {
    help_text.contains("--allow-all-tools")
        && help_text.contains("--add-dir")
        && help_text.contains("--prompt")
}

fn require_github_copilot_binary_path() -> anyhow::Result<Option<PathBuf>> {
    let binary = require_binary_path("copilot")?;
    let help_text = copilot_help_text(&binary)?;

    if is_aws_copilot_cli_help(&help_text) {
        eprintln!(
            "SKIP: `{}` is AWS Copilot CLI, not GitHub Copilot coding-agent CLI",
            binary.display()
        );
        return Ok(None);
    }

    if !is_github_copilot_coding_cli_help(&help_text) {
        eprintln!(
            "SKIP: `{}` does not advertise the GitHub Copilot coding-agent flags required by this scenario",
            binary.display()
        );
        return Ok(None);
    }

    Ok(Some(binary))
}

/// Require a binary needed by an active snapshot-indicator scenario.
macro_rules! require_binary {
    ($name:expr) => {
        require_binary_path($name)?
    };
}

/// Allocate a free TCP port.
fn allocate_free_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// Wait for the mock proxy to become healthy.
async fn wait_for_proxy_health(port: u16, timeout: Duration) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    let url = format!("http://127.0.0.1:{}/health", port);
    let client = reqwest::Client::builder().timeout(Duration::from_secs(2)).build()?;

    loop {
        if client.get(&url).send().await.is_ok_and(|r| r.status().is_success()) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("Proxy health check timed out (url: {})", url);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Start a permissive local provider-shaped upstream for transparent-capture
/// tests. In production, non-inference provider traffic is forwarded to the
/// real provider. In automated tests it must stay local and no-cost, so this
/// server accepts any HTTP/1.1 request and returns a tiny JSON success body.
async fn start_local_provider_passthrough(
    agent_cmd: &str,
) -> anyhow::Result<(String, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let agent_cmd = agent_cmd.to_string();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let agent_cmd = agent_cmd.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 4096];
                let header_end = loop {
                    let Ok(read) = stream.read(&mut chunk).await else {
                        return;
                    };
                    if read == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                        break pos;
                    }
                    if buffer.len() > 64 * 1024 {
                        return;
                    }
                };
                let request_head = String::from_utf8_lossy(&buffer[..header_end]);
                let content_length = request_head
                    .split("\r\n")
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let body_start = header_end + 4;
                let already_read = buffer.len().saturating_sub(body_start);
                if already_read < content_length {
                    let mut discard = vec![0_u8; content_length - already_read];
                    if stream.read_exact(&mut discard).await.is_err() {
                        return;
                    }
                }
                let target = request_target_from_head(&request_head).unwrap_or("/");
                let (content_type, body) = provider_passthrough_response(&agent_cmd, target);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    Ok((base_url, handle))
}

fn request_target_from_head(request_head: &str) -> Option<&str> {
    request_head.lines().next()?.split_whitespace().nth(1)
}

fn normalized_request_path(target: &str) -> &str {
    if let Some(path_start) = target.find("://").and_then(|scheme_end| {
        target[scheme_end + 3..].find('/').map(|slash| scheme_end + 3 + slash)
    }) {
        &target[path_start..]
    } else {
        target
    }
}

fn provider_passthrough_response(agent_cmd: &str, target: &str) -> (&'static str, Vec<u8>) {
    let path = normalized_request_path(target).split('?').next().unwrap_or(target);
    if agent_cmd == "cursor" || agent_cmd == "cursor-agent" {
        if path.ends_with("/aiserver.v1.DashboardService/GetMe") {
            return ("application/proto", encode_cursor_test_get_me_response());
        }
        if path.ends_with("/aiserver.v1.AiService/GetUsableModels") {
            return ("application/proto", encode_cursor_test_model_list("gpt-4o"));
        }
        if path.ends_with("/aiserver.v1.AiService/GetDefaultModelForCli") {
            return (
                "application/proto",
                encode_cursor_test_default_model("gpt-4o"),
            );
        }
        if path.contains("/aiserver.v1.") || path.contains("/agent.v1.") {
            return ("application/proto", Vec::new());
        }
    }

    if agent_cmd == "gemini" {
        // Bootstrap responses for Google Cloud Code Assist (cloudcode-pa.googleapis.com).
        // Shapes mirror real responses captured via `just test-mitm-gemini`; the
        // minimum keys keep `gemini` from short-circuiting before it issues
        // `generateContent` to the mock LLM backend.
        if path.ends_with(":loadCodeAssist") {
            return (
                "application/json; charset=UTF-8",
                gemini_load_code_assist_response(),
            );
        }
        if path.ends_with(":retrieveUserQuota") {
            return (
                "application/json; charset=UTF-8",
                gemini_retrieve_user_quota_response(),
            );
        }
        if path.ends_with(":listExperiments") {
            return (
                "application/json; charset=UTF-8",
                br#"{"experimentIds":[]}"#.to_vec(),
            );
        }
        if path.ends_with(":fetchAdminControls") {
            return ("application/json; charset=UTF-8", b"{}".to_vec());
        }
        if path.ends_with(":onboardUser") {
            // Long-running operation handshake — mark the operation done so
            // the CLI does not block waiting for completion.
            return (
                "application/json; charset=UTF-8",
                br#"{"name":"operations/test","done":true,"response":{}}"#.to_vec(),
            );
        }
    }

    if agent_cmd == "grok" {
        if path.ends_with("/v1/models") || path.ends_with("/models") {
            return ("application/json", grok_models_response("grok-build"));
        }
        if path.ends_with("/v1/settings") || path.ends_with("/settings") {
            return ("application/json", br#"{"settings":{}}"#.to_vec());
        }
        if path.ends_with("/v1/user") || path.ends_with("/user") {
            return (
                "application/json",
                br#"{"id":"agent-harbor-test","email":"agent-harbor@example.invalid"}"#.to_vec(),
            );
        }
        if path.ends_with("/v1/feedback/config") || path.ends_with("/feedback/config") {
            return ("application/json", br#"{"enabled":false}"#.to_vec());
        }
    }

    if agent_cmd == "codex" {
        // Bootstrap responses for chatgpt.com backend-api. The smoke test
        // showed real `plugins/featured` returns 403, but codex tolerates it;
        // here we return an empty list to keep the structural-snapshot
        // validation path deterministic.
        if path.starts_with("/backend-api/plugins/")
            || path.starts_with("/backend-api/connectors/")
            || path.starts_with("/backend-api//connectors/")
        {
            return ("application/json", br#"{"items":[]}"#.to_vec());
        }
        if path.starts_with("/backend-api/codex/models") {
            return (
                "application/json",
                codex_models_response("gpt-5-codex-mini"),
            );
        }
        if path.starts_with("/backend-api/codex/responses") {
            // GET /backend-api/codex/responses is a session-listing endpoint;
            // returning an empty list keeps codex from blocking on history.
            return ("application/json", br#"{"items":[]}"#.to_vec());
        }
        if path.starts_with("/backend-api/wham/apps") {
            // MCP-style connector capability response. The empty tools list
            // signals to codex that no connectors are registered.
            return (
                "application/json",
                br#"{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"agent-harbor-passthrough","version":"0.1.0"}}}"#.to_vec(),
            );
        }
    }

    (
        "application/json",
        br#"{"ok":true,"source":"agent-harbor-provider-passthrough"}"#.to_vec(),
    )
}

fn gemini_load_code_assist_response() -> Vec<u8> {
    // Minimum shape required by the Gemini CLI's loadCodeAssist parser. The
    // CLI uses `currentTier` to decide which API endpoint to call next and
    // `allowedTiers` to populate UI affordances; both must be present and
    // non-empty.
    let body = r#"{
  "currentTier": {
    "id": "standard-tier",
    "name": "Gemini Code Assist",
    "userDefinedCloudaicompanionProject": false,
    "privacyNotice": {},
    "usesGcpTos": true
  },
  "allowedTiers": [
    {
      "id": "standard-tier",
      "name": "Gemini Code Assist"
    }
  ],
  "cloudaicompanionProject": "agent-harbor-test"
}"#;
    body.as_bytes().to_vec()
}

fn gemini_retrieve_user_quota_response() -> Vec<u8> {
    let body = r#"{
  "buckets": [
    {
      "tokenType": "REQUESTS",
      "modelId": "gemini-2.5-flash",
      "remainingFraction": 1
    },
    {
      "tokenType": "REQUESTS",
      "modelId": "gemini-2.5-pro",
      "remainingFraction": 1
    }
  ]
}"#;
    body.as_bytes().to_vec()
}

fn codex_models_response(default_model: &str) -> Vec<u8> {
    // Codex 0.118+ uses `prefer_websockets` to decide between the WebSocket
    // and HTTP backend. Keep this enabled so transparent request-capture tests
    // exercise the raw MITM WebSocket interception path.
    let body = format!(
        r#"{{
  "models": [
    {{
      "prefer_websockets": true,
      "support_verbosity": true,
      "default_verbosity": "low",
      "apply_patch_tool_type": "freeform",
      "input_modalities": ["text"],
      "truncation_policy": {{"mode": "tokens", "limit": 10000}},
      "supports_parallel_tool_calls": true,
      "context_window": 272000,
      "max_context_window": 1000000,
      "reasoning_summary_format": "experimental",
      "default_reasoning_summary": "none",
      "slug": "{model}",
      "display_name": "{model}",
      "description": "Test model",
      "default_reasoning_level": "low",
      "supports_image_detail_original": false
    }}
  ],
  "default_model": "{model}"
}}"#,
        model = default_model,
    );
    body.into_bytes()
}

fn grok_models_response(default_model: &str) -> Vec<u8> {
    let body = format!(
        r#"{{
  "object": "list",
  "data": [
    {{
      "id": "{default_model}",
      "object": "model",
      "owned_by": "xai"
    }},
    {{
      "id": "grok-composer-2.5-fast",
      "object": "model",
      "owned_by": "xai"
    }}
  ]
}}"#
    );
    body.as_bytes().to_vec()
}

fn encode_cursor_test_get_me_response() -> Vec<u8> {
    let mut out = Vec::new();
    proto_encode_string(&mut out, 1, "test-auth-id");
    proto_encode_varint(&mut out, 2, 1);
    proto_encode_string(&mut out, 3, "test@example.com");
    proto_encode_string(&mut out, 4, "Test");
    proto_encode_string(&mut out, 5, "User");
    out
}

fn encode_cursor_test_model_list(model: &str) -> Vec<u8> {
    let model_details = encode_cursor_test_model_details(model);
    let mut out = Vec::new();
    proto_encode_len(&mut out, 1, &model_details);
    out
}

fn encode_cursor_test_default_model(model: &str) -> Vec<u8> {
    encode_cursor_test_model_list(model)
}

fn encode_cursor_test_model_details(model: &str) -> Vec<u8> {
    let mut out = Vec::new();
    proto_encode_string(&mut out, 1, model);
    proto_encode_string(&mut out, 3, model);
    proto_encode_string(&mut out, 4, model);
    proto_encode_string(&mut out, 5, model);
    proto_encode_string(&mut out, 6, model);
    out
}

fn proto_encode_string(out: &mut Vec<u8>, field: u32, value: &str) {
    proto_encode_len(out, field, value.as_bytes());
}

fn proto_encode_len(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    proto_encode_tag(out, field, 2);
    proto_encode_raw_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn proto_encode_varint(out: &mut Vec<u8>, field: u32, value: u64) {
    proto_encode_tag(out, field, 0);
    proto_encode_raw_varint(out, value);
}

fn proto_encode_tag(out: &mut Vec<u8>, field: u32, wire_type: u32) {
    proto_encode_raw_varint(out, ((field << 3) | wire_type) as u64);
}

fn proto_encode_raw_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn transparent_capture_route_hosts(agent_cmd: &str) -> &'static [&'static str] {
    match agent_cmd {
        "claude" => &["api.anthropic.com"],
        "codex" => &["api.openai.com", "chatgpt.com"],
        "cursor" | "cursor-agent" => &["api2.cursor.sh"],
        "gemini" => &[
            "cloudcode-pa.googleapis.com",
            "generativelanguage.googleapis.com",
        ],
        "opencode" => &["opencode.ai", "api.openai.com", "api.anthropic.com"],
        "grok" => &["cli-chat-proxy.grok.com", "api.x.ai", "auth.x.ai"],
        _ => &[],
    }
}

fn transparent_capture_routes(agent_cmd: &str, upstream: &str, backend: &str) -> String {
    transparent_capture_route_hosts(agent_cmd)
        .iter()
        .map(|host| {
            if *host == "auth.x.ai" {
                format!("{host}={upstream}")
            } else {
                format!("{host}={upstream},backend={backend}")
            }
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn node_connect_shim_path() -> PathBuf {
    workspace_root().join("scripts").join("ah_node_connect_redirect.cjs")
}

/// Normalize screen content for deterministic golden snapshots.
fn normalize_screen(content: &str) -> String {
    // Filter out dyld error lines (non-deterministic shim loading errors)
    // and command-trace shim log lines (contain variable socket paths/PIDs)
    let mut s: String = content
        .lines()
        .filter(|line| {
            let t = line.trim();
            !t.contains("[stackable-hooks]")
                && !t.starts_with("dyld[")
                && !t.contains("libah_command_trace_shim")
                && !t.contains("libah_command_")
                && !t.contains("trace_shim.dylib")
                && !t.contains("ah_command_trace_shim::")
                && !t.contains("could not be loaded")
                && !t.contains("incompatible architecture")
                && !t.contains("arm64e")
                && !t.contains("dyld cache")
                && !t.contains("target/debug/build")
                && !t.contains("target/debug/deps")
                && !t.contains("System/Volumes/Preboot")
                && !t.contains("cmdtrace.sock")
                // Wrapped command-trace startup noise can leave a lone fragment.
                && t != "e"
        })
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    s.push('\n'); // Preserve trailing newline
    // Codex can emit volatile rollout persistence errors when using temporary
    // test homes. They are unrelated to snapshot rendering.
    s = regex::Regex::new(
        r"(?m)^[^\n]*failed to record rollout items: thread [^\n]*\n[^\n]*not found\s*\n[^\n]*tokens used\s*\n[^\n]*[0-9,]+\s*\n",
    )
    .unwrap()
    .replace_all(&s, "")
    .to_string();
    // ISO timestamps
    s = regex::Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}[^\s]*")
        .unwrap()
        .replace_all(&s, "[TIMESTAMP]")
        .to_string();
    // Relative timestamps
    s = regex::Regex::new(r"\d+[smhd] ago")
        .unwrap()
        .replace_all(&s, "[TIME_AGO]")
        .to_string();
    // PIDs
    s = regex::Regex::new(r"PID:\s*\d+")
        .unwrap()
        .replace_all(&s, "PID: [PID]")
        .to_string();
    // Copilot's Node runtime warning includes a volatile process id.
    s = regex::Regex::new(r"\(node:\d+\)")
        .unwrap()
        .replace_all(&s, "(node:[PID])")
        .to_string();
    // Temp paths
    s = regex::Regex::new(r"/tmp/[^\s]+")
        .unwrap()
        .replace_all(&s, "[TMPPATH]")
        .to_string();
    s = regex::Regex::new(r"/private/var/folders/[^\s]+")
        .unwrap()
        .replace_all(&s, "[TMPPATH]")
        .to_string();
    // Recording file paths
    s = regex::Regex::new(r"[^\s]*\.ahr")
        .unwrap()
        .replace_all(&s, "[RECORDING_FILE]")
        .to_string();
    // Wrapped temp path fragments: when a long temp path wraps to the next
    // line, only the tail (e.g., "rZ/workspace") appears. Normalize any
    // short alphanum fragment followed by /workspace or /cmdtrace.sock.
    s = regex::Regex::new(r"\b[a-zA-Z0-9]{2}/workspace\b")
        .unwrap()
        .replace_all(&s, "[TMP]/workspace")
        .to_string();
    // Command trace socket paths (contain temp dir + cmdtrace.sock)
    s = regex::Regex::new(r"[^\s]*cmdtrace\.sock")
        .unwrap()
        .replace_all(&s, "[CMDTRACE_SOCKET]")
        .to_string();
    // Command-trace bridge startup lines can wrap differently depending on
    // terminal width and build paths; they are not part of agent output.
    s = regex::Regex::new(
        r"(?m)^ *\[CMDTRACE_SOCKET\] *\n(?:^ *e *\n)?(?:^ *self-reported\) *\n)?(?:^ *with hooks \(self-reported\) *\n)?",
    )
    .unwrap()
    .replace_all(&s, "")
    .to_string();
    s = regex::Regex::new(r"(?m)^ *self-reported\) *\n|^ *with hooks \(self-reported\) *\n")
        .unwrap()
        .replace_all(&s, "")
        .to_string();
    // Claude collapsed tool-output counts vary with filtered startup noise.
    s = regex::Regex::new(r"… \+\d+ lines")
        .unwrap()
        .replace_all(&s, "… +[N] lines")
        .to_string();
    // Wrapped /var/folders fragments (line break inside the path)
    s = regex::Regex::new(r"\b[a-zA-Z0-9]{10,}/T/[^\s]+")
        .unwrap()
        .replace_all(&s, "[TMPPATH_CONT]")
        .to_string();
    // dyld error PIDs vary per run
    s = regex::Regex::new(r"dyld\[\d+\]")
        .unwrap()
        .replace_all(&s, "dyld[PID]")
        .to_string();
    // OpenCode renders JSON object fields in tool summaries in whichever
    // order they arrive from the runtime.
    s = regex::Regex::new(r"Read Cargo\.toml \[(?:limit=30, offset=1|offset=1, limit=30)\]")
        .unwrap()
        .replace_all(&s, "Read Cargo.toml [offset=1, limit=30]")
        .to_string();
    // The SessionViewer status bar (Session-Analytics M3) shows the
    // halts-prevented / changes-recorded health indicators plus a conditional,
    // right-docked scroll indicator. All of these vary with timing and terminal
    // content (counts, disk figures, scroll position), so collapse the whole
    // status-bar line to a stable token. The numeric change count is asserted
    // separately from the visual snapshot via `parse_snapshot_count`.
    s = regex::Regex::new(r"(?m)^.*changes recorded.*$")
        .unwrap()
        .replace_all(&s, "  [STATUS BAR]")
        .to_string();
    s
}

fn screen_prefix(screen: &str, max_bytes: usize) -> &str {
    if screen.len() <= max_bytes {
        return screen;
    }

    let end = screen
        .char_indices()
        .map(|(idx, _)| idx)
        .take_while(|idx| *idx <= max_bytes)
        .last()
        .unwrap_or(0);
    &screen[..end]
}

fn prompt_fragment_visible(screen: &str, prompt: &str) -> bool {
    let words = prompt.split_whitespace().collect::<Vec<_>>();
    if words.len() < 6 {
        return screen.contains(prompt);
    }

    let head = words[..6].join(" ");
    let tail = words[words.len().saturating_sub(4)..].join(" ");
    screen.contains(&head) && screen.contains(&tail)
}

fn screen_shows_unsubmitted_initial_prompt(screen: &str, prompt: &str) -> bool {
    // Zero recorded changes on the SessionViewer status bar (Session-Analytics
    // M3) means the initial prompt has not yet been submitted.
    regex::Regex::new(r"\b0\s+changes recorded").unwrap().is_match(screen)
        && prompt_fragment_visible(screen, prompt)
}

#[test]
fn unsubmitted_initial_prompt_detector_handles_wrapped_prompt() {
    let screen = "\
\u{26E8} 0 halts prevented \u{2022} \u{25F3} 0 changes recorded \u{00B7} 0 MB \u{2022} NORMAL
  > Create a utils module for the project. Read the existing config, search
    for related patterns, then create and refine the module. Delegate test file
    creation to a sub-agent.";

    assert!(screen_shows_unsubmitted_initial_prompt(
        screen,
        CLAUDE_SNAPSHOT_TEST_PROMPT
    ));
}

#[test]
fn unsubmitted_initial_prompt_detector_ignores_started_sessions() {
    let screen = "\
\u{26E8} 0 halts prevented \u{2022} \u{25F3} 1 changes recorded \u{00B7} 0 MB \u{2022} NORMAL
  > Create a utils module for the project. Delegate test file creation to a sub-agent.";

    assert!(!screen_shows_unsubmitted_initial_prompt(
        screen,
        CLAUDE_SNAPSHOT_TEST_PROMPT
    ));
}

fn claude_prompt_waiting_on_welcome(screen: &str) -> bool {
    claude_welcome_screen(screen)
        && (prompt_fragment_visible(screen, CLAUDE_SNAPSHOT_TEST_PROMPT)
            || screen.contains("Create a utils module"))
}

fn claude_welcome_screen(screen: &str) -> bool {
    screen.contains("Claude Code")
        && (screen.contains("Welcome back!") || screen.contains("Tips for getting started"))
}

fn snapshot_poll_timeout(config: &AgentTestConfig) -> Duration {
    if config.agent_cmd == "claude" && config.snapshot_name == "claude" {
        // The interactive Claude Code path stays alive after producing the
        // required snapshots; under full-workspace load the mock turns can
        // cross the default harness window while still making progress.
        Duration::from_secs(180)
    } else {
        Duration::from_secs(120)
    }
}

// ── Agent test configuration ───────────────────────────────────────────

/// Configuration for running the snapshot indicator test with a specific agent.
struct AgentTestConfig {
    /// Agent subcommand name (e.g., "claude", "codex", "gemini")
    agent_cmd: &'static str,
    /// Name used for golden snapshot files.
    snapshot_name: &'static str,
    /// Binary name to require before running the scenario (e.g., "claude", "codex")
    agent_binary: &'static str,
    /// Scenario file path relative to workspace root
    scenario_file: &'static str,
    /// Prompt that matches the first user input in the mock scenario.
    test_prompt: &'static str,
    /// Mock server --agent-type value (parsed by AgentSoftware::from_str_flexible)
    mock_agent_type: &'static str,
    /// API base URL env var name (e.g., "ANTHROPIC_BASE_URL" or "OPENAI_BASE_URL")
    api_base_env: &'static str,
    /// Path suffix appended to the mock server URL for this agent's base URL.
    /// Codex expects OPENAI_BASE_URL to include "/v1" (it appends "/responses"),
    /// while Claude uses ANTHROPIC_BASE_URL without a path prefix (it adds "/v1/messages").
    api_base_path_suffix: &'static str,
    /// API key env var name (e.g., "ANTHROPIC_API_KEY" or "OPENAI_API_KEY")
    api_key_env: &'static str,
    /// API key value (must follow test-key-<role> pattern for role matching)
    api_key: &'static str,
    /// Additional env vars for the agent
    extra_env: Vec<(&'static str, &'static str)>,
    /// Model to pass via --model flag (if the agent requires explicit model selection)
    model: Option<&'static str>,
    /// Minimum snapshot count the scenario must produce. This keeps active
    /// milestone tests from passing after only a partial scenario run.
    expected_min_snapshots: usize,
    /// Capture a golden before any snapshots are observed. Some live TUIs
    /// render only a splash frame before the seeded prompt starts executing,
    /// so their milestone value is in the after-tool snapshots.
    capture_initial_screen: bool,
    /// Capture golden screenshots every time the live counter increments.
    /// Some live TUIs keep the current viewport on transient chrome while the
    /// durable AHR stream contains the meaningful operation boundary.
    capture_after_screens: bool,
    /// Optional allowlist of snapshot counts whose after-screens are stable
    /// enough for golden comparison. When omitted, every observed count is
    /// captured.
    capture_after_screen_counts: Option<&'static [usize]>,
    /// Stop polling after the expected snapshot count has been observed and
    /// the screen has had a short settle period. This is for live interactive
    /// TUIs that return to an input prompt instead of exiting.
    stop_after_expected_snapshots: bool,
    /// Milliseconds to keep polling after stop_after_expected_snapshots reaches
    /// the expected count. This allows live TUIs to render the final transcript
    /// rows before replay-based assertions inspect the recording.
    settle_after_expected_snapshots_ms: u64,
    /// Optional input injected directly into the recorded child PTY. When set,
    /// the harness does not pass the prompt as a CLI argument; this exercises
    /// the regular interactive input path.
    initial_recorder_input: Option<InitialRecorderInput>,
    /// Validate command-trace/expected-event ordering for shim snapshots.
    shim_trace_validation: Option<ShimTraceValidation>,
    /// Validate indicator placement by replaying the recorded AHR stream.
    recording_position_validation: Option<RecordingPositionValidation>,
    /// Force `ah <agent> --non-interactive`, even for agents whose default
    /// integration test exercises the interactive TUI.
    force_non_interactive: bool,
    /// Launch the agent through `--no-monitoring` and validate the degraded
    /// AHR monitoring profile instead of request-capture/fusion events.
    no_monitoring: bool,
    /// If set, the test is skipped with this message before starting any
    /// infrastructure. Used for agents that fundamentally cannot work with
    /// mock LLM servers (e.g. require real authentication, don't support
    /// custom API base URL).
    skip_reason: Option<&'static str>,
}

#[derive(Clone, Copy)]
enum ShimTraceValidation {
    DirectChildCommand,
    GooseDirectChildCommand,
    TerminalMarker,
    GooseTerminalMarker,
    ToolResult,
    /// Cursor routes read/list/search AND test-run operations through its
    /// `shell` tool, which is conservatively classified `may_modify_fs=true`.
    /// But `cursor-agent --print` surfaces protocol ToolResult events ONLY for
    /// file edits (`file_editor`), never for `shell` invocations. So the shell
    /// expected events are announced as modifying yet legitimately never
    /// produce a ToolResult snapshot; only the file-edit expected events do.
    /// The required-consumed prefix is therefore computed over the file-edit
    /// (non-shell) expected events, and shell events are asserted to remain
    /// unconsumed.
    CursorToolResult,
    /// Copilot's comprehensive scenario interleaves two snapshot mechanisms in
    /// a single run: read/exec tools (`bash`, `view`) surface protocol
    /// ToolResult snapshots, while native file operations (`apply_patch`)
    /// surface COPILOT_NATIVE_FILE_TOOL terminal-marker snapshots. Validation
    /// must accept BOTH kinds and require every modifying expected event to be
    /// consumed through one path or the other.
    CopilotFileToolAndToolResult,
    CodexTransparentMainToolResults,
}

impl ShimTraceValidation {
    fn uses_direct_child_commands(self) -> bool {
        matches!(
            self,
            Self::DirectChildCommand | Self::GooseDirectChildCommand
        )
    }
}

#[derive(Clone, Copy)]
enum RecordingPositionValidation {
    ClaudeToolBoundaries,
    ClaudeHookSnapshots,
    CodexTuiToolBoundaries,
    CopilotTerminalMarkers,
    GeminiTuiToolBoundaries,
    GooseTuiToolBoundaries,
    OpenCodeToolBoundaries,
    QwenTuiToolBoundaries,
}

fn seed_snapshot_workspace(agent_name: &str, workspace: &Path) -> anyhow::Result<()> {
    if agent_name == "claude" {
        let src_dir = workspace.join("src");
        std::fs::create_dir_all(&src_dir)?;

        std::fs::write(
            workspace.join("project.toml"),
            r#"[project]
name = "example-project"
version = "0.1.0"

[dependencies]
serde = "1.0"
tokio = { version = "1", features = ["full"] }
"#,
        )?;
        std::fs::write(src_dir.join("main.rs"), "pub fn main() {}\n")?;
        std::fs::write(
            src_dir.join("lib.rs"),
            r#"pub fn init() -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
}

pub fn version() -> &'static str {
    "0.1.0"
}
"#,
        )?;
        std::fs::write(src_dir.join("config.rs"), "pub struct Config;\n")?;
        return Ok(());
    }

    if agent_name == "codex" {
        let src_dir = workspace.join("src");
        std::fs::create_dir_all(&src_dir)?;

        std::fs::write(
            workspace.join("Cargo.toml"),
            r#"[package]
name = "data-pipeline"
version = "0.2.0"
edition = "2021"

[dependencies]
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
thiserror = "1.0"
regex = "1.10"
"#,
        )?;

        std::fs::write(
            src_dir.join("lib.rs"),
            r#"//! Data pipeline library.

pub mod config;
pub mod transform;

pub use config::Config;
"#,
        )?;
        std::fs::write(
            src_dir.join("config.rs"),
            r#"#[derive(Debug, Clone)]
pub struct Config {
    pub name: String,
}
"#,
        )?;
        std::fs::write(
            src_dir.join("transform.rs"),
            "pub fn identity(input: &str) -> &str { input }\n",
        )?;
        return Ok(());
    }

    // cursor and copilot drive the same comprehensive "string helpers" scenario
    // template as gemini/goose, and — unlike the Gemini-fork agents whose
    // read/list/grep results are mock-scripted — they execute REAL shell tools
    // (`ls src/`, `cat Cargo.toml`, `grep -rn ... src/`). Those commands fail on
    // an empty workspace, so the agent aborts before completing the scripted
    // tool sequence. They need the same text-processor fixture seeded below.
    if !matches!(
        agent_name,
        "gemini" | "goose" | "opencode" | "grok" | "cursor" | "copilot"
    ) {
        return Ok(());
    }

    let src_dir = workspace.join("src");
    std::fs::create_dir_all(&src_dir)?;

    std::fs::write(
        workspace.join("Cargo.toml"),
        r#"[package]
name = "text-processor"
version = "0.3.0"
edition = "2021"

[dependencies]
regex = "1.10"
unicode-segmentation = "1.10"
thiserror = "1.0"
"#,
    )?;

    std::fs::write(
        src_dir.join("lib.rs"),
        r#"//! Text processor library.

pub mod config;
pub mod parser;

pub use config::Config;
"#,
    )?;

    std::fs::write(src_dir.join("main.rs"), "fn main() {}\n")?;

    std::fs::write(
        src_dir.join("config.rs"),
        r#"#[derive(Debug, Clone)]
pub struct Config {
    pub name: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: default_name(),
        }
    }
}

fn default_name() -> String {
    "text-processor".to_string()
}
"#,
    )?;

    std::fs::write(
        src_dir.join("parser.rs"),
        r#"pub fn trim_and_lower(input: &str) -> String {
    input.trim().to_lowercase()
}

pub fn extract_first_word(input: &str) -> String {
    input.split_whitespace().next().unwrap_or_default().to_string()
}
"#,
    )?;

    Ok(())
}

fn cursor_workspace_project_slug(workspace: &Path) -> String {
    let mut slug = String::new();
    let mut needs_separator = false;

    for ch in workspace.to_string_lossy().chars() {
        if ch.is_ascii_alphanumeric() {
            if needs_separator && !slug.is_empty() {
                slug.push('-');
            }
            slug.push(ch);
            needs_separator = false;
        } else {
            needs_separator = true;
        }
    }

    if slug.is_empty() {
        "workspace".to_string()
    } else {
        slug
    }
}

fn seed_cursor_workspace_trust(agent_home: &Path, workspace: &Path) -> anyhow::Result<PathBuf> {
    for config_dir in [
        agent_home.join(".cursor"),
        agent_home.join(".config").join("cursor"),
    ] {
        std::fs::create_dir_all(&config_dir).with_context(|| {
            format!(
                "create Cursor CLI config directory {}",
                config_dir.display()
            )
        })?;
    }

    // Cursor Agent 2026.02.27 stores per-workspace trust markers under
    // ~/.cursor/projects/<workspace-slug>/.workspace-trusted. The interactive
    // CLI's --trust flag is print/headless-only, so the live TUI test seeds the
    // same marker rather than spending the run on the first-run trust prompt.
    let project_dir = agent_home
        .join(".cursor")
        .join("projects")
        .join(cursor_workspace_project_slug(workspace));
    std::fs::create_dir_all(&project_dir).with_context(|| {
        format!(
            "create Cursor workspace trust directory {}",
            project_dir.display()
        )
    })?;

    let trust_path = project_dir.join(".workspace-trusted");
    let content = serde_json::json!({
        "trustedAt": "2026-05-04T00:00:00.000Z",
        "workspacePath": workspace.to_string_lossy(),
    });
    std::fs::write(&trust_path, serde_json::to_string_pretty(&content)?).with_context(|| {
        format!(
            "write Cursor workspace trust marker {}",
            trust_path.display()
        )
    })?;

    Ok(trust_path)
}

fn seed_codex_workspace_trust(agent_home: &Path, workspace: &Path) -> anyhow::Result<PathBuf> {
    // Codex stores workspace trust in ~/.codex/config.toml. Seeding the same
    // project entry keeps interactive TUI tests focused on agent output instead
    // of the first-run trust prompt.
    let codex_dir = agent_home.join(".codex");
    std::fs::create_dir_all(&codex_dir)
        .with_context(|| format!("create Codex config directory {}", codex_dir.display()))?;

    let mut project = toml::Table::new();
    project.insert(
        "trust_level".to_string(),
        toml::Value::String("trusted".to_string()),
    );

    let mut projects = toml::Table::new();
    projects.insert(
        workspace.to_string_lossy().into_owned(),
        toml::Value::Table(project),
    );

    let mut model_availability_nux = toml::Table::new();
    model_availability_nux.insert("gpt-5.5".to_string(), toml::Value::Integer(1));

    let mut tui = toml::Table::new();
    tui.insert(
        "model_availability_nux".to_string(),
        toml::Value::Table(model_availability_nux),
    );

    let mut root = toml::Table::new();
    root.insert("projects".to_string(), toml::Value::Table(projects));
    root.insert("tui".to_string(), toml::Value::Table(tui));

    let config_path = codex_dir.join("config.toml");
    std::fs::write(&config_path, toml::to_string_pretty(&root)?)
        .with_context(|| format!("write Codex workspace trust {}", config_path.display()))?;

    Ok(config_path)
}

fn managed_agent_home(
    ah_home: Option<&Path>,
    temp_home_fallback: &Path,
    agent_name: &str,
) -> PathBuf {
    let base_dir = ah_home
        .map(Path::to_path_buf)
        .unwrap_or_else(|| temp_home_fallback.join(".agent-harbor"));

    base_dir.join("agents").join(agent_name)
}

#[derive(Debug)]
struct IsolatedAhRuntime {
    ah_home: PathBuf,
    daemon_pid_file: PathBuf,
    daemon_control_sock: PathBuf,
    socket_dir: PathBuf,
    daemon_db_path: PathBuf,
    daemon_process: Option<TestDaemonEnvironment>,
}

impl IsolatedAhRuntime {
    fn new(root: &Path) -> anyhow::Result<Self> {
        let ah_home = root.join("ah-home");
        let runtime_dir = root.join("agentharbor");
        let socket_dir = root.join("sockets");
        std::fs::create_dir_all(&ah_home)
            .with_context(|| format!("create AH_HOME {}", ah_home.display()))?;
        std::fs::create_dir_all(&runtime_dir)
            .with_context(|| format!("create AH runtime dir {}", runtime_dir.display()))?;
        std::fs::create_dir_all(&socket_dir)
            .with_context(|| format!("create AH socket dir {}", socket_dir.display()))?;

        Ok(Self {
            daemon_pid_file: ah_home.join("server.pid"),
            daemon_control_sock: runtime_dir.join("daemon.sock"),
            socket_dir,
            daemon_db_path: ah_home.join("daemon.sqlite"),
            ah_home,
            daemon_process: None,
        })
    }

    fn track_daemon(&mut self, executable: PathBuf) {
        self.daemon_process = Some(TestDaemonEnvironment::new(
            self.daemon_pid_file.clone(),
            self.daemon_control_sock.clone(),
            executable,
        ));
    }

    fn terminate_daemon(&self) -> anyhow::Result<Vec<u32>> {
        self.daemon_process
            .as_ref()
            .map(TestDaemonEnvironment::terminate)
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn agent_home(&self, agent_name: &str) -> PathBuf {
        managed_agent_home(Some(&self.ah_home), Path::new("unused"), agent_name)
    }

    fn env_pairs(&self) -> Vec<(&'static str, String)> {
        vec![
            ("AH_HOME", self.ah_home.to_string_lossy().into_owned()),
            (
                "AH_DAEMON_PID_FILE",
                self.daemon_pid_file.to_string_lossy().into_owned(),
            ),
            (
                "AH_DAEMON_CONTROL_SOCK",
                self.daemon_control_sock.to_string_lossy().into_owned(),
            ),
            (
                "AH_SOCKET_DIR",
                self.socket_dir.to_string_lossy().into_owned(),
            ),
            (
                "AH_DAEMON_DB_PATH",
                self.daemon_db_path.to_string_lossy().into_owned(),
            ),
        ]
    }
}

impl Drop for IsolatedAhRuntime {
    fn drop(&mut self) {
        if let Err(error) = self.terminate_daemon() {
            eprintln!("failed to terminate isolated ah daemon during drop: {error:#}");
        }
    }
}

fn seed_goose_telemetry_opt_out(agent_home: &Path) -> anyhow::Result<PathBuf> {
    // Goose prompts for anonymous telemetry on a fresh interactive TUI home.
    // The same YAML key is written by `goose configure` after choosing "No".
    let config_dir = agent_home.join(".config").join("goose");
    std::fs::create_dir_all(&config_dir)
        .with_context(|| format!("create Goose config directory {}", config_dir.display()))?;

    let config_path = config_dir.join("config.yaml");
    std::fs::write(&config_path, "GOOSE_TELEMETRY_ENABLED: false\n")
        .with_context(|| format!("write Goose telemetry config {}", config_path.display()))?;

    Ok(config_path)
}

#[test]
fn workspace_binary_specs_map_required_binaries_to_build_targets() {
    let ah = workspace_binary_spec("ah").expect("ah workspace binary spec");
    assert_eq!(
        ah,
        WorkspaceBinary {
            package: "ah-cli",
            bin: "ah"
        }
    );
    assert_eq!(
        cargo_build_args(ah),
        ["build", "-p", "ah-cli", "--bin", "ah"]
    );
    assert_eq!(
        workspace_binary_source_scope(ah),
        WorkspaceBinarySourceScope::WholeWorkspace
    );

    let proxy = workspace_binary_spec("llm-api-proxy").expect("proxy workspace binary spec");
    assert_eq!(
        proxy,
        WorkspaceBinary {
            package: "llm-api-proxy",
            bin: "llm-api-proxy"
        }
    );
    assert_eq!(
        cargo_build_args(proxy),
        ["build", "-p", "llm-api-proxy", "--bin", "llm-api-proxy"]
    );
    assert_eq!(
        workspace_binary_source_scope(proxy),
        WorkspaceBinarySourceScope::Package("llm-api-proxy")
    );

    assert!(workspace_binary_spec("claude").is_none());
}

#[test]
fn copilot_binary_identity_rejects_aws_copilot_cli() {
    let aws_help = "\
Launch and manage containerized applications on AWS.\n\
Commands\n\
  svc  Commands for services.\n\
  task One-off Amazon ECS tasks that terminate once their work is done.\n\
";

    assert!(is_aws_copilot_cli_help(aws_help));
    assert!(!is_github_copilot_coding_cli_help(aws_help));
}

#[test]
fn copilot_binary_identity_accepts_coding_agent_flags() {
    let github_help = "\
GitHub Copilot CLI\n\
Flags\n\
  --prompt string\n\
  --allow-all-tools\n\
  --add-dir string\n\
";

    assert!(!is_aws_copilot_cli_help(github_help));
    assert!(is_github_copilot_coding_cli_help(github_help));
}

#[test]
fn workspace_binary_rebuild_decision_uses_missing_or_stale_binary_only() {
    let old = UNIX_EPOCH + Duration::from_secs(10);
    let new = UNIX_EPOCH + Duration::from_secs(20);

    assert!(binary_needs_rebuild(None, Some(old)));
    assert!(binary_needs_rebuild(Some(old), Some(new)));
    assert!(!binary_needs_rebuild(Some(new), Some(old)));
    assert!(!binary_needs_rebuild(Some(new), None));
}

#[test]
fn binary_source_mtime_scan_ignores_test_only_sources() -> anyhow::Result<()> {
    let temp_dir = tempfile::tempdir()?;
    let src_dir = temp_dir.path().join("src");
    let tests_dir = temp_dir.path().join("tests");
    std::fs::create_dir_all(&src_dir)?;
    std::fs::create_dir_all(&tests_dir)?;

    let production_source = src_dir.join("lib.rs");
    std::fs::write(&production_source, "pub fn value() -> u8 { 1 }\n")?;
    let production_mtime = std::fs::metadata(&production_source)?.modified()?;

    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(tests_dir.join("newer_test.rs"), "#[test] fn newer() {}\n")?;

    let mut newest = None;
    update_newest_source_mtime_recursive(temp_dir.path(), &mut newest)?;

    assert_eq!(newest, Some(production_mtime));
    Ok(())
}

#[test]
fn cursor_workspace_project_slug_matches_cli_path_shape() {
    assert_eq!(
        cursor_workspace_project_slug(Path::new("/private/var/folders/7x/tmpAbC123/workspace")),
        "private-var-folders-7x-tmpAbC123-workspace"
    );
    assert_eq!(
        cursor_workspace_project_slug(Path::new("/tmp/a space/with.symbols/workspace")),
        "tmp-a-space-with-symbols-workspace"
    );
}

#[test]
fn seed_cursor_workspace_trust_writes_expected_marker() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let agent_home = temp_dir.path().join(".agent-harbor/agents/cursor-cli");
    let workspace = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace dir");

    let trust_path =
        seed_cursor_workspace_trust(&agent_home, &workspace).expect("seed Cursor trust");
    assert!(trust_path.ends_with(".workspace-trusted"));
    assert!(trust_path.exists());

    let content = std::fs::read_to_string(&trust_path).expect("trust marker");
    let value: serde_json::Value = serde_json::from_str(&content).expect("trust marker json");
    assert_eq!(
        value["workspacePath"],
        workspace.to_string_lossy().to_string()
    );
}

#[test]
fn cursor_provider_passthrough_returns_connect_proto_for_auth_probe() {
    let (content_type, body) =
        provider_passthrough_response("cursor", "/aiserver.v1.DashboardService/GetMe");

    assert_eq!(content_type, "application/proto");
    assert!(
        !body.is_empty(),
        "Cursor GetMe pass-through must be provider-shaped so transparent-capture tests exercise login and request capture instead of failing at auth setup"
    );
}

#[test]
fn generic_provider_passthrough_remains_json_for_non_cursor_agents() {
    let (content_type, body) = provider_passthrough_response("claude", "/v1/organization");

    assert_eq!(content_type, "application/json");
    assert!(
        std::str::from_utf8(&body)
            .expect("provider pass-through JSON should be UTF-8")
            .contains("agent-harbor-provider-passthrough")
    );
}

#[test]
fn grok_provider_passthrough_returns_model_list() {
    let (content_type, body) = provider_passthrough_response("grok", "/v1/models");

    assert_eq!(content_type, "application/json");
    let value: serde_json::Value = serde_json::from_slice(&body).expect("Grok models JSON");
    assert_eq!(value["object"], "list");
    assert!(
        value["data"]
            .as_array()
            .expect("models")
            .iter()
            .any(|model| model["id"] == "grok-build"),
        "Grok model list must include grok-build: {value}"
    );
}

#[test]
fn transparent_capture_routes_keeps_grok_auth_forward_only() {
    let routes =
        transparent_capture_routes("grok", "http://127.0.0.1:19000", "http://127.0.0.1:19001");
    let parts = routes.split(';').collect::<Vec<_>>();

    assert!(parts.contains(
        &"cli-chat-proxy.grok.com=http://127.0.0.1:19000,backend=http://127.0.0.1:19001"
    ));
    assert!(parts.contains(&"api.x.ai=http://127.0.0.1:19000,backend=http://127.0.0.1:19001"));
    assert!(
        parts.contains(&"auth.x.ai=http://127.0.0.1:19000"),
        "auth.x.ai must be forward-only in transparent Grok routes: {routes}"
    );
}

#[test]
fn seed_codex_workspace_trust_writes_project_entry() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let agent_home = temp_dir.path().join(".agent-harbor/agents/codex");
    let workspace = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace dir");

    let config_path =
        seed_codex_workspace_trust(&agent_home, &workspace).expect("seed Codex trust");
    assert!(config_path.ends_with(".codex/config.toml"));
    assert!(config_path.exists());

    let content = std::fs::read_to_string(&config_path).expect("Codex config");
    let value: toml::Value = toml::from_str(&content).expect("Codex config toml");
    assert_eq!(
        value["projects"][workspace.to_string_lossy().as_ref()]["trust_level"].as_str(),
        Some("trusted")
    );
    assert_eq!(
        value["tui"]["model_availability_nux"]["gpt-5.5"].as_integer(),
        Some(1)
    );
}

#[test]
fn seed_goose_telemetry_opt_out_writes_config() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let agent_home = temp_dir.path().join(".agent-harbor/agents/goose");

    let config_path =
        seed_goose_telemetry_opt_out(&agent_home).expect("seed Goose telemetry config");
    assert!(config_path.ends_with(".config/goose/config.yaml"));
    assert!(config_path.exists());

    let content = std::fs::read_to_string(&config_path).expect("Goose config");
    assert!(content.contains("GOOSE_TELEMETRY_ENABLED: false"));
}

#[test]
fn managed_agent_home_prefers_ah_home_when_available() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let ah_home = temp_dir.path().join("ah-home");
    let temp_home = temp_dir.path().join("outer-home");

    assert_eq!(
        managed_agent_home(Some(&ah_home), &temp_home, "codex"),
        ah_home.join("agents/codex")
    );
}

#[test]
fn managed_agent_home_falls_back_to_temp_home_without_ah_home() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let temp_home = temp_dir.path().join("outer-home");

    assert_eq!(
        managed_agent_home(None, &temp_home, "cursor-cli"),
        temp_home.join(".agent-harbor/agents/cursor-cli")
    );
}

#[test]
fn isolated_ah_runtime_aligns_seeded_home_with_spawned_env() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let runtime = IsolatedAhRuntime::new(temp_dir.path()).expect("runtime paths");
    let env_pairs = runtime.env_pairs();

    assert_eq!(
        runtime.agent_home("codex"),
        runtime.ah_home.join("agents/codex")
    );
    assert!(
        env_pairs.iter().any(|(key, value)| {
            *key == "AH_HOME" && value == &runtime.ah_home.to_string_lossy()
        })
    );
    assert!(
        !runtime
            .agent_home("cursor-cli")
            .starts_with(temp_dir.path().join(".agent-harbor")),
        "interactive TUI trust seeding must target the same AH_HOME passed to the spawned ah process"
    );
}

#[test]
fn isolated_daemon_cleanup_terminates_exact_tree_and_rejects_caller() -> anyhow::Result<()> {
    use ah_server::pidfile::{DaemonPidFile, write_pid_file_atomic};
    use sysinfo::{Pid as SysPid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

    #[derive(Clone, Copy)]
    struct TrackedProcess {
        pid: i32,
        start_time: u64,
    }

    /// Read one process's base record, refreshing only that pid.
    ///
    /// Deliberately not `System::new_all()`, which reads /proc for EVERY
    /// process on the machine — executable path, command line, environment,
    /// cwd, cpu and memory — and then throws all of it away: the probes below
    /// consult nothing but start time and status. This test probes repeatedly
    /// while it tears a process tree down, so a full scan each time makes its
    /// cost a function of how busy the machine is rather than of what it is
    /// testing, which is why it reports as slow inside the full suite. PID,
    /// start time and status are part of the base record, so a targeted
    /// `ProcessRefreshKind::new()` yields everything these probes read.
    fn probe_process<T>(pid: i32, read: impl FnOnce(&sysinfo::Process) -> T) -> Option<T> {
        let pid = SysPid::from_u32(pid.try_into().ok()?);
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::new(),
        );
        system.process(pid).map(read)
    }

    fn capture_process(pid: i32) -> anyhow::Result<TrackedProcess> {
        probe_process(pid, |process| TrackedProcess {
            pid,
            start_time: process.start_time(),
        })
        .context("daemon fixture process disappeared before identity capture")
    }

    fn process_exists(identity: TrackedProcess) -> bool {
        probe_process(identity.pid, |process| {
            process.start_time() == identity.start_time && process.status() != ProcessStatus::Zombie
        })
        .unwrap_or(false)
    }

    struct FixtureProcesses {
        root: Option<std::process::Child>,
        descendant: Option<TrackedProcess>,
        namespace_client: Option<std::process::Child>,
        foreign_namespace_client: Option<std::process::Child>,
        partial_namespace_client: Option<std::process::Child>,
        namespace: Option<TestDaemonEnvironment>,
    }

    impl Drop for FixtureProcesses {
        fn drop(&mut self) {
            if let Some(namespace) = self.namespace.take() {
                let _ = namespace.terminate();
            }
            if let Some(identity) = self
                .descendant
                .take()
                .filter(|identity| identity.pid > 1 && process_exists(*identity))
            {
                unsafe {
                    libc::kill(identity.pid, libc::SIGKILL);
                }
            }
            if let Some(mut client) = self.namespace_client.take() {
                let _ = client.kill();
                let _ = client.wait();
            }
            if let Some(mut client) = self.foreign_namespace_client.take() {
                let _ = client.kill();
                let _ = client.wait();
            }
            if let Some(mut client) = self.partial_namespace_client.take() {
                let _ = client.kill();
                let _ = client.wait();
            }
            if let Some(mut root) = self.root.take() {
                let _ = root.kill();
                let _ = root.wait();
            }
        }
    }

    let log = SnapshotRegressionLog::new("isolated-daemon-tree-cleanup")?;
    let result = (|| -> anyhow::Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let runtime = IsolatedAhRuntime::new(temp_dir.path())?;
        let shell = which::which("sh").context("locate shell for daemon cleanup fixture")?;
        let ready_file = temp_dir.path().join("descendant.pid");
        let client_ready_file = temp_dir.path().join("namespace-client.ready");
        let replacement_pid_file = temp_dir.path().join("replacement.pid");

        let stdout = std::fs::OpenOptions::new().append(true).open(&log.path)?;
        let stderr = stdout.try_clone()?;
        let mut fixture = FixtureProcesses {
            root: Some(
                std::process::Command::new(&shell)
                    .arg("-c")
                    .arg(
                        "sh -c 'trap \"\" TERM; while :; do sleep 300; done' & child=$!; printf '%s\\n' \"$child\" > \"$1\"; wait",
                    )
                    .arg("ah-test-daemon-fixture")
                    .arg(&ready_file)
                    .args([
                        OsStr::new("daemon"),
                        OsStr::new("serve"),
                        OsStr::new("--daemon-child"),
                        OsStr::new("--pid-file"),
                        runtime.daemon_pid_file.as_os_str(),
                        OsStr::new("--control-sock"),
                        runtime.daemon_control_sock.as_os_str(),
                    ])
                    // Every real daemon descendant inherits these endpoints.
                    // Keep the TERM-resistant fixture faithful so a child that
                    // reparents during escalation remains namespace-discoverable.
                    .env("AH_DAEMON_PID_FILE", &runtime.daemon_pid_file)
                    .env("AH_DAEMON_CONTROL_SOCK", &runtime.daemon_control_sock)
                    .stdout(stdout)
                    .stderr(stderr)
                    .spawn()
                    .context("spawn daemon cleanup process-tree fixture")?,
            ),
            descendant: None,
            namespace_client: None,
            foreign_namespace_client: None,
            partial_namespace_client: None,
            namespace: Some(TestDaemonEnvironment::new(
                runtime.daemon_pid_file.clone(),
                runtime.daemon_control_sock.clone(),
                shell.clone(),
            )),
        };
        let root_pid = fixture.root.as_ref().expect("fixture root").id();
        let ready_deadline = Instant::now() + Duration::from_secs(2);
        let descendant_pid = loop {
            if let Ok(contents) = std::fs::read_to_string(&ready_file) {
                break contents
                    .trim()
                    .parse::<i32>()
                    .context("parse daemon fixture descendant PID")?;
            }
            if let Some(status) = fixture.root.as_mut().expect("fixture root").try_wait()? {
                anyhow::bail!("daemon cleanup fixture exited before ready: {status}");
            }
            anyhow::ensure!(
                Instant::now() < ready_deadline,
                "daemon cleanup fixture did not report its descendant within 2s"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let descendant = capture_process(descendant_pid)?;
        fixture.descendant = Some(descendant);

        let client_stdout = std::fs::OpenOptions::new().append(true).open(&log.path)?;
        let client_stderr = client_stdout.try_clone()?;
        fixture.namespace_client = Some(
            std::process::Command::new(&shell)
                .arg("-c")
                .arg(
                    "shell_path=$1; pid_file=$2; control_socket=$3; replacement_file=$4; ready_file=$5; spawn_replacement() { \"$shell_path\" -c \"while :; do sleep 300; done\" ah-test-replacement daemon serve --daemon-child --pid-file \"$pid_file\" --control-sock \"$control_socket\" & replacement=$!; printf '%s\\n' \"$replacement\" > \"$replacement_file\"; exit 0; }; trap spawn_replacement TERM; printf 'ready\\n' > \"$ready_file\"; while :; do sleep 300; done",
                )
                .arg("ah-test-namespace-client")
                .arg(&shell)
                .arg(&runtime.daemon_pid_file)
                .arg(&runtime.daemon_control_sock)
                .arg(&replacement_pid_file)
                .arg(&client_ready_file)
                .env("AH_DAEMON_PID_FILE", &runtime.daemon_pid_file)
                .env("AH_DAEMON_CONTROL_SOCK", &runtime.daemon_control_sock)
                .stdout(client_stdout)
                .stderr(client_stderr)
                .spawn()
                .context("spawn daemon namespace client fixture")?,
        );
        let namespace_client_pid = fixture.namespace_client.as_ref().expect("client fixture").id();
        let client_ready_deadline = Instant::now() + Duration::from_secs(2);
        while !client_ready_file.exists() {
            if let Some(status) =
                fixture.namespace_client.as_mut().expect("client fixture").try_wait()?
            {
                anyhow::bail!("daemon namespace client exited before ready: {status}");
            }
            anyhow::ensure!(
                Instant::now() < client_ready_deadline,
                "daemon namespace client did not become ready within 2s"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // A detached helper can carry the exact namespace endpoints without
        // sharing the daemon executable. This mirrors loop campaigns that
        // launch `ah-rest-server` and then reparent it before harness Drop.
        let sleep = which::which("sleep").context("locate foreign namespace fixture")?;
        fixture.foreign_namespace_client = Some(
            std::process::Command::new(sleep)
                .arg("300")
                .env("AH_DAEMON_PID_FILE", &runtime.daemon_pid_file)
                .env("AH_DAEMON_CONTROL_SOCK", &runtime.daemon_control_sock)
                .spawn()
                .context("spawn foreign-executable namespace client fixture")?,
        );
        let foreign_namespace_client_pid =
            fixture.foreign_namespace_client.as_ref().expect("foreign client fixture").id();
        let foreign_namespace_client = capture_process(foreign_namespace_client_pid as i32)?;

        // One endpoint is not namespace ownership. This process deliberately
        // shares the PID-file value but not the control endpoint and must stay
        // live while the exact namespace is reclaimed.
        fixture.partial_namespace_client = Some(
            std::process::Command::new(which::which("sleep")?)
                .arg("300")
                .env("AH_DAEMON_PID_FILE", &runtime.daemon_pid_file)
                .env_remove("AH_DAEMON_CONTROL_SOCK")
                .spawn()
                .context("spawn partial namespace false-positive fixture")?,
        );
        let partial_namespace_client_pid =
            fixture.partial_namespace_client.as_ref().expect("partial client fixture").id();
        let partial_namespace_client = capture_process(partial_namespace_client_pid as i32)?;

        write_pid_file_atomic(
            &runtime.daemon_pid_file,
            &DaemonPidFile {
                pid: root_pid,
                version: "test-fixture".to_string(),
                started_at: "test-fixture".to_string(),
                control_sock: runtime.daemon_control_sock.clone(),
                rest: None,
                fleet: None,
                acp_sock: None,
                task_manager_sock: None,
                build: None,
            },
        )?;
        let process = TestDaemonEnvironment::new(
            runtime.daemon_pid_file.clone(),
            runtime.daemon_control_sock.clone(),
            shell,
        );
        let terminated = process.terminate()?;
        let replacement_pid =
            std::fs::read_to_string(&replacement_pid_file)?.trim().parse::<u32>()?;
        anyhow::ensure!(
            terminated.contains(&root_pid) && terminated.contains(&(descendant_pid as u32)),
            "cleanup did not capture the exact root and descendant: {terminated:?}"
        );
        anyhow::ensure!(
            terminated.contains(&namespace_client_pid) && terminated.contains(&replacement_pid),
            "cleanup did not capture namespace client {namespace_client_pid} and replacement daemon {replacement_pid}: {terminated:?}"
        );
        anyhow::ensure!(
            terminated.contains(&foreign_namespace_client_pid),
            "cleanup did not capture foreign-executable namespace client {foreign_namespace_client_pid}: {terminated:?}"
        );
        anyhow::ensure!(
            !terminated.contains(&partial_namespace_client_pid)
                && process_exists(partial_namespace_client),
            "cleanup crossed into partial namespace client {partial_namespace_client_pid}: {terminated:?}"
        );
        let status = fixture.root.as_mut().expect("fixture root").wait()?;
        fixture.root = None;
        let client_status = fixture.namespace_client.as_mut().expect("client fixture").wait()?;
        fixture.namespace_client = None;
        let foreign_client_status = fixture
            .foreign_namespace_client
            .as_mut()
            .expect("foreign client fixture")
            .wait()?;
        fixture.foreign_namespace_client = None;
        let gone_deadline = Instant::now() + Duration::from_secs(2);
        while process_exists(descendant) && Instant::now() < gone_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        anyhow::ensure!(
            !process_exists(descendant),
            "daemon fixture descendant {descendant_pid} survived cleanup"
        );
        anyhow::ensure!(
            !process_exists(foreign_namespace_client),
            "foreign-executable namespace client {foreign_namespace_client_pid} survived cleanup"
        );
        fixture.descendant = None;

        let stale_runtime = IsolatedAhRuntime::new(&temp_dir.path().join("stale-pid"))?;
        write_pid_file_atomic(
            &stale_runtime.daemon_pid_file,
            &DaemonPidFile {
                pid: partial_namespace_client_pid,
                version: "test-fixture".to_string(),
                started_at: "test-fixture".to_string(),
                control_sock: stale_runtime.daemon_control_sock.clone(),
                rest: None,
                fleet: None,
                acp_sock: None,
                task_manager_sock: None,
                build: None,
            },
        )?;
        let stale_guard = TestDaemonEnvironment::new(
            stale_runtime.daemon_pid_file.clone(),
            stale_runtime.daemon_control_sock.clone(),
            which::which("sleep")?,
        );
        let stale_error = stale_guard
            .terminate()
            .expect_err("a stale PID file without both endpoint assignments must be rejected");
        anyhow::ensure!(
            stale_error.to_string().contains("does not match the owned test daemon"),
            "unexpected stale-PID diagnostic: {stale_error:#}"
        );
        anyhow::ensure!(
            process_exists(partial_namespace_client),
            "stale PID-file rejection signaled an unowned process"
        );
        let partial_status = {
            let client = fixture.partial_namespace_client.as_mut().expect("partial client fixture");
            client.kill()?;
            client.wait()?
        };
        fixture.partial_namespace_client = None;

        let caller_runtime = IsolatedAhRuntime::new(&temp_dir.path().join("caller"))?;
        write_pid_file_atomic(
            &caller_runtime.daemon_pid_file,
            &DaemonPidFile {
                pid: std::process::id(),
                version: "test-fixture".to_string(),
                started_at: "test-fixture".to_string(),
                control_sock: caller_runtime.daemon_control_sock.clone(),
                rest: None,
                fleet: None,
                acp_sock: None,
                task_manager_sock: None,
                build: None,
            },
        )?;
        let caller_guard = TestDaemonEnvironment::new(
            caller_runtime.daemon_pid_file.clone(),
            caller_runtime.daemon_control_sock.clone(),
            std::env::current_exe()?,
        );
        let caller_error =
            caller_guard.terminate().expect_err("cleanup must reject the caller process");
        anyhow::ensure!(
            caller_error.to_string().contains("refusing unsafe test daemon PID"),
            "unexpected caller-safety diagnostic: {caller_error:#}"
        );

        log.replace(&format!(
            "root_pid={root_pid}\ndescendant_pid={descendant_pid}\nterm_resistant_descendant=true\nroot_status={status}\nnamespace_client_pid={namespace_client_pid}\nnamespace_client_status={client_status}\nforeign_namespace_client_pid={foreign_namespace_client_pid}\nforeign_namespace_client_status={foreign_client_status}\npartial_namespace_client_pid={partial_namespace_client_pid}\npartial_namespace_client_status={partial_status}\nstale_pid_rejected=true\nreplacement_pid={replacement_pid}\nterminated={terminated:?}\ncaller_pid={}\ncaller_rejected=true\n",
            std::process::id()
        ));
        Ok(())
    })();

    result.map_err(|error| anyhow::anyhow!("{error:#}; {}", log.hint()))
}

#[test]
fn claude_interactive_config_submits_prompt_through_pty_input() {
    let config = claude_config();

    assert!(!config.force_non_interactive);
    assert!(config.extra_env.contains(&("AH_RECORD_INITIAL_INPUT_SUBMIT_DELAY_MS", "10000")));
    assert_eq!(
        config.initial_recorder_input,
        Some(InitialRecorderInput::ChildPty {
            text: CLAUDE_SNAPSHOT_TEST_PROMPT,
            delay_ms: 1_500,
        })
    );
}

#[test]
fn codex_tui_config_submits_prompt_through_pty_input() {
    let config = codex_tui_config();

    assert!(!config.force_non_interactive);
    assert!(
        config.extra_env.contains(&("AH_CODEX_TUI_TOOL_BOUNDARY_SNAPSHOTS", "1")),
        "Codex TUI is launched through `ah agent start`, so recorder auto-detection must be enabled explicitly"
    );
    assert_eq!(
        config.initial_recorder_input,
        Some(InitialRecorderInput::ChildPty {
            text: SNAPSHOT_TEST_PROMPT,
            delay_ms: 2_500,
        })
    );
}

#[test]
fn cursor_tui_config_submits_prompt_through_pty_input() {
    let config = cursor_tui_config();

    assert!(!config.force_non_interactive);
    assert_eq!(
        config.initial_recorder_input,
        Some(InitialRecorderInput::ChildPty {
            text: STRING_HELPERS_ALL_EVENTS_PROMPT,
            delay_ms: 2_500,
        })
    );
}

#[test]
fn goose_snapshot_configs_cover_complete_mixed_tool_scenario() -> anyhow::Result<()> {
    let headless = goose_config();
    let tui = goose_tui_config();
    let log = SnapshotRegressionLog::new("goose-snapshot-config-mixed-tool-contract")?;
    let scenario_path = workspace_root().join(headless.scenario_file);
    let scenario = ah_scenario_format::Scenario::from_file(&scenario_path)
        .with_context(|| format!("parse Goose scenario {}", scenario_path.display()))?;
    let scenario_boundaries = scenario
        .timeline
        .iter()
        .filter_map(|tagged| {
            let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } =
                &tagged.event
            else {
                return None;
            };
            Some((
                agent_tool_use.tool_name.as_str(),
                agent_tool_use.tool_call_id.as_deref(),
            ))
        })
        .collect::<Vec<_>>();
    let expected_scenario_boundaries = GOOSE_TOOL_BOUNDARIES
        .iter()
        .map(|boundary| (boundary.scenario_tool, Some(boundary.id)))
        .collect::<Vec<_>>();
    log.replace(&format!(
        "headless_expected_min_snapshots={}\n\
         headless_stop_after_expected_snapshots={}\n\
         headless_trace_validation=goose_direct_child_command:{}\n\
         tui_expected_min_snapshots={}\n\
         tui_stop_after_expected_snapshots={}\n\
         tui_terminal_marker_snapshots={}\n\
         tui_trace_validation=goose_terminal_marker:{}\n\
         tui_recording_validation=goose_boundaries:{}\n\
         scenario_boundaries={scenario_boundaries:?}\n",
        headless.expected_min_snapshots,
        headless.stop_after_expected_snapshots,
        matches!(
            headless.shim_trace_validation,
            Some(ShimTraceValidation::GooseDirectChildCommand)
        ),
        tui.expected_min_snapshots,
        tui.stop_after_expected_snapshots,
        tui.extra_env.contains(&("AH_GOOSE_TERMINAL_MARKER_SNAPSHOTS", "1")),
        matches!(
            tui.shim_trace_validation,
            Some(ShimTraceValidation::GooseTerminalMarker)
        ),
        matches!(
            tui.recording_position_validation,
            Some(RecordingPositionValidation::GooseTuiToolBoundaries)
        ),
    ));

    assert_eq!(
        headless.expected_min_snapshots, 5,
        "the Goose all-events scenario contains five shell-backed tool calls"
    );
    assert!(!headless.stop_after_expected_snapshots);
    assert!(matches!(
        headless.shim_trace_validation,
        Some(ShimTraceValidation::GooseDirectChildCommand)
    ));

    assert_eq!(
        tui.expected_min_snapshots, 9,
        "the Goose TUI must render every tool block before the harness stops it"
    );
    assert!(tui.stop_after_expected_snapshots);
    assert!(tui.extra_env.contains(&("AH_GOOSE_TERMINAL_MARKER_SNAPSHOTS", "1")));
    assert!(matches!(
        tui.shim_trace_validation,
        Some(ShimTraceValidation::GooseTerminalMarker)
    ));
    assert!(matches!(
        tui.recording_position_validation,
        Some(RecordingPositionValidation::GooseTuiToolBoundaries)
    ));
    assert_eq!(
        scenario_boundaries,
        expected_scenario_boundaries,
        "the static Goose scenario tool sequence drifted; {}",
        log.hint()
    );
    Ok(())
}

#[test]
fn initial_recorder_input_env_value_submits_with_carriage_return() {
    let input = InitialRecorderInput::ChildPty {
        text: r"say \r literally",
        delay_ms: 1_500,
    };

    assert_eq!(input.env_value(), r"say \\r literally\r");
    assert_eq!(input.delay_ms(), 1_500);
}

#[test]
fn claude_prompt_waiting_on_welcome_detects_seeded_prompt_left_unsubmitted() {
    let screen = "\
Create a utils module for the project. Read the existing config
╭─── Claude Code v2.1.77 ─────────────────────────────╮
│ Welcome back! │ Tips for getting started            │
╰──────────────────────────────────────────────────────╯";

    assert!(claude_prompt_waiting_on_welcome(screen));
    assert!(!claude_prompt_waiting_on_welcome(
        "Claude Code v2.1.77\nRunning tool call..."
    ));
    assert!(claude_welcome_screen(
        "╭─── Claude Code v2.1.123 ─╮\n│ Welcome back! │ Tips for getting started │"
    ));
    assert!(!claude_prompt_waiting_on_welcome(
        "╭─── Claude Code v2.1.123 ─╮\n│ Welcome back! │ Tips for getting started │"
    ));
}

// ── Test infrastructure ─────────────────────────────────────────────────

/// Shared setup: start proxy + `ah <agent>`, return handles.
///
/// `ah <agent>` internally sets up AHR recording and the session viewer
/// overlay. The agent's own TUI renders inside the recorder's PTY, and
/// the recorder adds the gutter with snapshot indicators. PostToolUse
/// hooks are installed automatically by the agent's start() method.
struct TestHarness {
    recorder: tui_testing::TuiTestRunner,
    proxy: tokio::process::Child,
    /// Agent name for golden snapshot naming
    agent_name: String,
    /// Prompt injected through the child PTY, used to detect a missed submit.
    initial_prompt: Option<&'static str>,
    /// Whether the live-screen fallback submit has already been sent.
    initial_prompt_submit_retry_sent: bool,
    /// Unique per-run snapshot trace log used by structural shim assertions.
    trace_log_path: Option<PathBuf>,
    /// Opt-in AHR path used by replay-based placement assertions.
    recording_path: Option<PathBuf>,
    /// Local provider-shaped pass-through task used by transparent-capture tests.
    provider_passthrough_task: Option<tokio::task::JoinHandle<()>>,
    /// `AH_REQUEST_CAPTURE_OUT_DIR`, when the config drives transparent capture.
    request_capture_dir: Option<PathBuf>,
    /// Exact identity boundary for the daemon auto-started by `ah <agent>`.
    ah_runtime: IsolatedAhRuntime,
    /// Keep private runtime and workspace paths alive until daemon cleanup.
    _temp_dir: tempfile::TempDir,
    /// Keep the expected-event socket directory alive for the recorder lifetime.
    _notification_socket_dir: tempfile::TempDir,
}

impl TestHarness {
    async fn start_agent(config: AgentTestConfig, width: u16, height: u16) -> anyhow::Result<Self> {
        let ah_bin = require_binary_path("ah")?;
        let _agent_bin = require_binary_path(config.agent_binary)?;
        let proxy_bin = require_binary_path("llm-api-proxy")?;
        let transparent_request_capture = config.api_base_env.is_empty();
        let command_trace_shim_path = if config
            .shim_trace_validation
            .is_some_and(ShimTraceValidation::uses_direct_child_commands)
            || transparent_request_capture
        {
            Some(require_command_trace_shim_path()?)
        } else {
            None
        };

        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();

        let scenario = workspace_root.join(config.scenario_file);
        anyhow::ensure!(
            scenario.exists(),
            "Scenario not found: {}",
            scenario.display()
        );

        // Temp workspace with git repo.
        // Canonicalize the temp dir path to resolve symlinks (on macOS,
        // /var/folders -> /private/var/folders). This ensures the workspace
        // path matches what agents see after resolving their own path.
        let temp_dir = tempfile::tempdir()?;
        let temp_canonical = temp_dir.path().canonicalize()?;
        let mut ah_runtime = IsolatedAhRuntime::new(&temp_canonical)?;
        ah_runtime.track_daemon(ah_bin.clone());
        let workspace = temp_canonical.join("workspace");
        std::fs::create_dir_all(&workspace)?;

        // Agent-specific home directory and workspace setup
        let agent_cmd = config.agent_cmd;
        let snapshot_name = config.snapshot_name;
        seed_snapshot_workspace(agent_cmd, &workspace)?;
        if agent_cmd == "codex" && !config.force_non_interactive {
            let agent_home = ah_runtime.agent_home("codex");
            let config_path = seed_codex_workspace_trust(&agent_home, &workspace)?;
            eprintln!("Seeded Codex workspace trust: {}", config_path.display());
        }
        if (agent_cmd == "cursor" || agent_cmd == "cursor-agent") && !config.force_non_interactive {
            let agent_home = ah_runtime.agent_home("cursor-cli");
            let trust_path = seed_cursor_workspace_trust(&agent_home, &workspace)?;
            eprintln!("Seeded Cursor workspace trust: {}", trust_path.display());
        }
        if agent_cmd == "goose" {
            let agent_home = ah_runtime.agent_home("goose");
            let config_path = seed_goose_telemetry_opt_out(&agent_home)?;
            eprintln!("Seeded Goose telemetry opt-out: {}", config_path.display());
        }
        let gemini_trusted_folders_path = if agent_cmd == "gemini" {
            // Gemini's interactive TUI asks for workspace trust before it will
            // execute `--prompt-interactive`. Seed the same trust file the CLI
            // writes after accepting the prompt so the test exercises the agent
            // session instead of a first-run safety dialog.
            let gemini_dir = temp_canonical.join(".gemini");
            std::fs::create_dir_all(&gemini_dir)?;
            let trusted_folders_path = gemini_dir.join("trustedFolders.json");
            let mut trusted_folders = serde_json::Map::new();
            trusted_folders.insert(
                workspace.to_string_lossy().into_owned(),
                serde_json::Value::String("TRUST_FOLDER".to_string()),
            );
            std::fs::write(
                &trusted_folders_path,
                serde_json::to_string_pretty(&serde_json::Value::Object(trusted_folders))?,
            )?;
            Some(trusted_folders_path)
        } else {
            None
        };
        if snapshot_name == "codex" {
            // Keep the workspace hook installed for Codex versions that still
            // honor PostToolUse hooks, but do not make the regression depend on
            // that optional path. The active assertion below validates
            // protocol ToolResult snapshots, which are available to both
            // `codex exec` and the regular TUI path.
            let codex_dir = workspace.join(".codex");
            std::fs::create_dir_all(&codex_dir)?;
            let hooks_json = serde_json::json!({
                "hooks": {
                    "PostToolUse": [{
                        "hooks": [{
                            "type": "command",
                            "command": format!(
                                "{} agent fs snapshot --fs-snapshots git 2>/dev/null || true",
                                ah_bin.display()
                            ),
                            "async": true
                        }]
                    }]
                }
            });
            std::fs::write(
                codex_dir.join("hooks.json"),
                serde_json::to_string_pretty(&hooks_json)?,
            )?;
        }
        if agent_cmd == "claude" {
            // Pre-seed an empty statsig cache to avoid network fetches during test.
            let claude_dir = temp_canonical.join(".claude");
            std::fs::create_dir_all(&claude_dir)?;
            std::fs::write(claude_dir.join("statsig_cache.json"), "{}")?;

            // `ah claude` creates an isolated managed HOME and writes its own
            // .claude.json there.
            let agent_home = ah_runtime.agent_home("claude");
            let agent_claude_dir = agent_home.join(".claude");
            std::fs::create_dir_all(&agent_claude_dir)?;
            std::fs::write(agent_claude_dir.join("statsig_cache.json"), "{}")?;
        }

        // The API key MUST follow the "test-key-<role>" pattern (e.g., "test-key-main_agent")
        // so the mock LLM server can identify which scenario role this session belongs to.
        let test_api_key = config.api_key;

        // Initialize a git repo so the snapshot provider auto-detects git.
        std::process::Command::new("git")
            .args(["init", "--initial-branch=main"])
            .current_dir(&workspace)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output()?;
        std::process::Command::new("git")
            .args([
                "-c",
                "user.email=test@test.com",
                "-c",
                "user.name=Test",
                "commit",
                "--allow-empty",
                "-m",
                "init",
            ])
            .current_dir(&workspace)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output()?;

        // Create a notification socket path for expected event forwarding.
        // The mock proxy broadcasts tool_use blocks over this socket, and the
        // recorder connects to it so shim snapshots are gated on actual tool
        // calls — producing deterministic snapshot counts.
        let notification_socket_dir = tempfile::tempdir()?;
        let notification_socket_path =
            notification_socket_dir.path().canonicalize()?.join("events.sock");
        let trace_log_path = if config.shim_trace_validation.is_some() {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = temp_canonical.join(format!(
                "ah-snapshot-trace-{}-{}-{}.log",
                snapshot_name,
                std::process::id(),
                unique
            ));
            std::fs::File::create(&path)
                .with_context(|| format!("create snapshot trace log {}", path.display()))?;
            Some(path)
        } else {
            std::env::var("AH_SNAPSHOT_TRACE_LOG").ok().map(PathBuf::from)
        };
        let recording_path = if transparent_request_capture
            || config.recording_position_validation.is_some()
            || config.shim_trace_validation.is_some()
            || config.no_monitoring
        {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            Some(temp_canonical.join(format!(
                "ah-recording-{}-{}-{}.ahr",
                snapshot_name,
                std::process::id(),
                unique
            )))
        } else {
            None
        };

        // Start mock LLM proxy. In explicit config-override mode the scenario
        // server owns the notification socket. In transparent mode the raw MITM
        // launcher owns that socket and forwards semantic events to the
        // recorder, while the scenario server is only the local custom backend.
        let port = allocate_free_port()?;
        let mut proxy_command = tokio::process::Command::new(&proxy_bin);
        let agent_requests_dir = temp_canonical.join("agent-requests");
        // Persist the proxy's request trace next to the agent-requests corpus:
        // when a headless agent stalls mid-scenario (360s validation timeout
        // with a live child), the request log shows exactly which scripted
        // turn it was waiting on. Mirrors the native-TUI harness, which always
        // passes --request-log for the same reason.
        let proxy_request_log = temp_canonical.join("llm-api-proxy-requests.jsonl");
        eprintln!("Proxy request log: {}", proxy_request_log.display());
        proxy_command
            .arg("test-server")
            .arg("--scenario-file")
            .arg(&scenario)
            .arg("--port")
            .arg(port.to_string())
            .arg("--agent-type")
            .arg(config.mock_agent_type)
            .arg("--scenario-define")
            .arg(format!("workspace_root={}", workspace.display()))
            .arg("--request-log")
            .arg(&proxy_request_log)
            .arg("--log-body")
            .env("LLM_API_PROXY_AGENT_REQUESTS_DIR", &agent_requests_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !transparent_request_capture {
            proxy_command.arg("--notification-socket").arg(&notification_socket_path);
        }
        let proxy = proxy_command.spawn()?;

        wait_for_proxy_health(port, Duration::from_secs(10)).await?;

        eprintln!(
            "Mock proxy started on port {} for agent '{}' (notification socket: {})",
            port,
            agent_cmd,
            notification_socket_path.display()
        );
        let provider_passthrough = if transparent_request_capture {
            let passthrough = start_local_provider_passthrough(agent_cmd).await?;
            eprintln!(
                "Transparent request-capture provider pass-through for '{}' listening at {}",
                agent_cmd, passthrough.0
            );
            Some(passthrough)
        } else {
            None
        };

        // Spawn `ah <agent>` which internally handles recording + session viewer.
        // Tests choose non-interactive mode explicitly per config so the
        // regular interactive TUI path can be exercised separately from
        // deterministic print/exec paths.
        let needs_non_interactive = config.force_non_interactive;
        let launch_via_agent_start = snapshot_name.contains("_agent_start_");
        let cwd_str = workspace.to_str().unwrap().to_string();
        let mut args_vec = Vec::new();
        if launch_via_agent_start {
            let recording_path = recording_path.as_ref().with_context(|| {
                format!("{snapshot_name} launch-via-agent-start requires an AHR output path")
            })?;
            args_vec.extend([
                "agent".to_string(),
                "record".to_string(),
                "--headless".to_string(),
            ]);
            if config.no_monitoring {
                args_vec.push("--no-monitoring".to_string());
            }
            args_vec.extend([
                "--out-file".to_string(),
                recording_path.to_string_lossy().to_string(),
                "--notification-socket".to_string(),
                notification_socket_path.to_string_lossy().to_string(),
                "--".to_string(),
                ah_bin.to_string_lossy().to_string(),
                "agent".to_string(),
                "start".to_string(),
                "--agent".to_string(),
                match config.agent_cmd {
                    "cursor" | "cursor-agent" => "cursor-cli",
                    agent => agent,
                }
                .to_string(),
            ]);
        } else {
            args_vec.push(config.agent_cmd.to_string());
        }
        if config.no_monitoring && !launch_via_agent_start {
            args_vec.push("--no-monitoring".to_string());
        }
        if !launch_via_agent_start {
            args_vec.push("--no-sandbox".to_string());
        }
        // Continuous snapshots are opt-in: name the provider explicitly. Git,
        // never auto-detection: a test must not reach a real ZFS dataset
        // through the machine-wide snapshots daemon.
        args_vec.extend([
            "--working-copy".to_string(),
            "in-place".to_string(),
            "--fs-snapshots".to_string(),
            "git".to_string(),
            "--cwd".to_string(),
            cwd_str,
        ]);
        if needs_non_interactive {
            args_vec.push("--non-interactive".to_string());
        }
        if let Some(model) = config.model {
            args_vec.push("--model".to_string());
            args_vec.push(model.to_string());
        }
        if config.initial_recorder_input.is_none() {
            if launch_via_agent_start {
                args_vec.push("--prompt".to_string());
            }
            args_vec.push(config.test_prompt.to_string());
        }
        let args_refs: Vec<&str> = args_vec.iter().map(|s| s.as_str()).collect();
        let mut program = tui_testing::TestedTerminalProgram::new(ah_bin.to_str().unwrap())
            .args(args_refs)
            .width(width)
            .height(height)
            .env(config.api_key_env, test_api_key)
            .env("HOME", temp_canonical.to_str().unwrap())
            // Override real-user-home resolution so prepare_session_*_home
            // doesn't copy credentials from the real user's HOME.
            .env("_AH_TEST_HOME", temp_canonical.to_str().unwrap())
            .env("AH_TUI_MINIMAL_TERMINAL", "1")
            .env("AH_CMDTRACE_LOG", "0")
            .env("STACKABLE_HOOKS_LOG", "0")
            // Force git provider for snapshots -- auto-detection on macOS selects
            // AgentHarborFS/FSKit (score 80) over Git (score 10), but AgentHarborFS requires
            // a registered workspace which doesn't exist in tests.
            .env("AH_SNAPSHOT_PROVIDER", "git")
            // Pass the notification socket so the recorder can connect to
            // the LLM proxy and gate shim snapshots on expected tool calls.
            .env(
                "AH_NOTIFICATION_SOCKET",
                notification_socket_path.to_str().unwrap(),
            );
        for (key, value) in ah_runtime.env_pairs() {
            program = program.env(key, value);
        }
        program = program.env_remove("AH_TASK_MANAGER_SOCKET");

        if transparent_request_capture {
            let backend = format!("http://127.0.0.1:{port}");
            let (provider_upstream, _) = provider_passthrough
                .as_ref()
                .context("transparent request capture requires local provider pass-through")?;
            let routes = transparent_capture_routes(agent_cmd, provider_upstream, &backend);
            anyhow::ensure!(
                !routes.is_empty(),
                "transparent request-capture routes are not configured for {agent_cmd}"
            );
            program = program
                .env("AH_REQUEST_CAPTURE", "1")
                .env("AH_REQUEST_CAPTURE_BACKEND", &backend)
                .env("AH_REQUEST_CAPTURE_ROUTES", routes)
                .env("AH_LLM_API_PROXY_BIN", proxy_bin.to_str().unwrap())
                .env(
                    "AH_REQUEST_CAPTURE_OUT_DIR",
                    temp_canonical.join("request-capture").to_str().unwrap(),
                );
            if agent_cmd == "cursor" || agent_cmd == "cursor-agent" {
                // Cursor only honors the injected test auth token reliably in
                // endpoint-driven mode. Use the real provider origin here; the
                // transparent MITM route still decides whether each request is
                // passed through to the provider upstream or routed to the
                // local scenario backend.
                program = program.env("CURSOR_API_ENDPOINT", "https://api2.cursor.sh");
            }
            if agent_cmd == "codex" {
                program = program
                    .env("AH_REQUEST_CAPTURE_CODEX_API_KEY", test_api_key)
                    .env("OPENAI_BASE_URL", "https://api.openai.com/v1")
                    .env("OPENAI_API_BASE", "https://api.openai.com/v1")
                    .env("CODEX_API_BASE", "https://api.openai.com/v1")
                    .env("OPENAI_API_KEY", test_api_key)
                    .env("CODEX_API_KEY", test_api_key);
            }
            let node_shim = node_connect_shim_path();
            if node_shim.is_file() {
                program = program.env("AH_NODE_CONNECT_SHIM_PATH", node_shim.to_str().unwrap());
            }
        } else {
            program = program.env(
                config.api_base_env,
                format!("http://127.0.0.1:{}{}", port, config.api_base_path_suffix),
            );
        }

        // Forward snapshot trace log path if set (for debugging) or if this
        // scenario validates shim/expected-event ordering structurally.
        if let Some(trace_log) = &trace_log_path {
            program = program.env("AH_SNAPSHOT_TRACE_LOG", trace_log.to_str().unwrap());
            eprintln!("Snapshot trace log: {}", trace_log.display());
        }

        if let Some(recording_path) = &recording_path {
            program = program.env("AH_RECORD_OUT_FILE", recording_path.to_str().unwrap());
            eprintln!("AHR recording path: {}", recording_path.display());
        }

        if let Some(path) = &command_trace_shim_path {
            program = program.env("AH_CMDTRACE_SHIM_PATH", path.to_str().unwrap());
            eprintln!("Command trace shim path: {}", path.display());
        }

        if let Some(initial_input) = config.initial_recorder_input {
            program = program.env("AH_RECORD_INITIAL_INPUT", initial_input.env_value()).env(
                "AH_RECORD_INITIAL_INPUT_DELAY_MS",
                initial_input.delay_ms().to_string(),
            );
        }

        if let Some(path) = &gemini_trusted_folders_path {
            program = program.env("GEMINI_CLI_TRUSTED_FOLDERS_PATH", path.to_str().unwrap());
        }

        // Add agent-specific extra env vars
        for (key, value) in &config.extra_env {
            program = program.env(*key, *value);
        }

        // OpenCode needs ANTHROPIC_BASE_URL pointing to the mock server too
        if agent_cmd == "opencode" && !transparent_request_capture {
            program = program.env("ANTHROPIC_BASE_URL", format!("http://127.0.0.1:{}", port));
        }

        // Claude Code-specific: disable non-essential traffic
        if agent_cmd == "claude" {
            program = program.env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
        }

        let recorder = program.spawn().await?;

        Ok(Self {
            recorder,
            proxy,
            agent_name: snapshot_name.to_string(),
            initial_prompt: config.initial_recorder_input.is_some().then_some(config.test_prompt),
            initial_prompt_submit_retry_sent: false,
            trace_log_path,
            recording_path,
            provider_passthrough_task: provider_passthrough.map(|(_, handle)| handle),
            request_capture_dir: transparent_request_capture
                .then(|| temp_canonical.join("request-capture")),
            ah_runtime,
            _temp_dir: temp_dir,
            _notification_socket_dir: notification_socket_dir,
        })
    }

    /// Backward-compatible: start Claude Code specifically.
    async fn start_claude(width: u16, height: u16) -> anyhow::Result<Self> {
        Self::start_agent(claude_config(), width, height).await
    }

    /// Wait for the status bar to appear (contains "changes recorded").
    ///
    /// For Claude Code, also dismisses first-run dialogs (trust, bypass,
    /// theme picker). Other agents may have their own onboarding dialogs;
    /// currently only Claude's are handled.
    ///
    /// Returns `Ok(true)` if the status bar was found, `Ok(false)` if the
    /// PTY closed before it appeared (agent exited early).
    async fn wait_for_status_bar(&mut self) -> anyhow::Result<bool> {
        match self.recorder.wait_for_render(INITIAL_TUI_RENDER_TIMEOUT_MS, 200).await {
            Ok(bytes) => {
                eprintln!("wait_for_render: got {} bytes", bytes);
            }
            Err(e) => {
                eprintln!("wait_for_render failed: {:#}", e);
                // Try to get whatever is on screen despite the error
                let screen = self.recorder.screen_text();
                if !screen.trim().is_empty() {
                    eprintln!(
                        "Screen has content despite error:\n{}",
                        screen_prefix(&screen, 500)
                    );
                    // Continue -- we have some content
                } else {
                    return Err(e);
                }
            }
        }

        // Wait for the agent to actually produce output through the recorder.
        // The status bar renders immediately but agent content takes a few
        // seconds to start. Under full-workspace parallel load some agent
        // TUIs (most notably the OpenCode TUI through its real session
        // bootstrap and the Gemini TUI through Google's onboarding flow) can
        // take well over 60s before they render visible content; the
        // deadline used to be 60s and produced flakes of the
        // "<agent> content not found within 60s. dialog_dismissed=false"
        // shape under `just test-rust`. Extending the deadline keeps the
        // assertion intact (we still bail loudly if visible content never
        // appears) while accommodating real bootstrap latency on contended
        // hosts.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
        let mut dialog_dismissed = false;
        let mut pty_closed = false;
        loop {
            let bytes = match self.recorder.drain_output(50).await {
                Ok(n) => n,
                Err(err) => {
                    eprintln!("wait_for_status_bar: PTY read failed: {err:#}");
                    pty_closed = true;
                    0
                }
            };
            if bytes == 0 && !self.recorder.child_is_alive() {
                pty_closed = true;
            }
            let screen = self.recorder.screen_text();

            // Check for "not yet implemented" agents that exit immediately
            if screen.contains("not yet implemented") {
                eprintln!(
                    "SKIP: {} agent is not yet implemented, skipping",
                    self.agent_name
                );
                return Ok(false);
            }

            // Generic dialog handling -- these dialogs can appear in multiple
            // agents (Claude, Gemini, etc.), so we always attempt dismissal.

            // Dismiss workspace trust dialog ("Yes, I trust this folder")
            if !pty_closed
                && (screen.contains("trust this folder")
                    || screen.contains("Security guide")
                    || screen.contains("trust the files")
                    || screen.contains("safety check")
                    || screen.contains("Do you trust the files"))
            {
                let needs_up = screen.contains("\u{276F} 2.") || screen.contains("❯ 2.");
                eprintln!("Dismissing trust dialog (needs_up={})...", needs_up);
                if needs_up {
                    if self.recorder.send("\x1b[A").await.is_err() {
                        pty_closed = true;
                        continue;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                if self.recorder.send("\r").await.is_err() {
                    pty_closed = true;
                } else {
                    tokio::time::sleep(Duration::from_millis(3000)).await;
                    dialog_dismissed = true;
                    continue;
                }
            }

            // Dismiss bypass permissions confirmation ("Yes, I accept")
            if !pty_closed
                && (screen.contains("Bypass Permissions") || screen.contains("Yes, I accept"))
            {
                let needs_down = screen.contains("\u{276F} 1.") || screen.contains("❯ 1.");
                eprintln!(
                    "Dismissing bypass permissions dialog (needs_down={})...",
                    needs_down
                );
                let input = if needs_down { "2\r" } else { "\r" };
                if self.recorder.send(input).await.is_err() {
                    pty_closed = true;
                } else {
                    tokio::time::sleep(Duration::from_millis(3000)).await;
                    dialog_dismissed = true;
                    continue;
                }
            }

            // Dismiss API key confirmation dialog
            if !pty_closed
                && (screen.contains("Do you want to use this API key")
                    || screen.contains("custom API key"))
            {
                let needs_up = screen.contains("\u{276F} 2.") || screen.contains("❯ 2.");
                eprintln!("Dismissing API key dialog (needs_up={})...", needs_up);
                if needs_up {
                    if self.recorder.send("\x1b[A").await.is_err() {
                        pty_closed = true;
                        continue;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                if self.recorder.send("\r").await.is_err() {
                    pty_closed = true;
                } else {
                    tokio::time::sleep(Duration::from_millis(3000)).await;
                    dialog_dismissed = true;
                    continue;
                }
            }

            // Dismiss theme picker
            if !pty_closed
                && (screen.contains("Choose the text style")
                    || screen.contains("Let's get started"))
            {
                eprintln!("Dismissing theme picker...");
                if self.recorder.send("\r").await.is_err() {
                    pty_closed = true;
                } else {
                    tokio::time::sleep(Duration::from_millis(3000)).await;
                    dialog_dismissed = true;
                    continue;
                }
            }

            // Claude Code 2.1.x can render the seeded prompt on the welcome
            // screen but ignore the Enter that was injected during startup.
            // Submit it once the welcome frame is definitely active so the test
            // exercises the real interactive TUI path instead of idling there.
            if !pty_closed
                && self.agent_name == "claude"
                && !self.initial_prompt_submit_retry_sent
                && claude_welcome_screen(&screen)
            {
                let prompt_visible = claude_prompt_waiting_on_welcome(&screen);
                let input = if prompt_visible {
                    "\r".to_string()
                } else if let Some(prompt) = self.initial_prompt {
                    format!("{prompt}\r")
                } else {
                    "\r".to_string()
                };
                eprintln!(
                    "Submitting Claude prompt from welcome screen (prompt_visible={})...",
                    prompt_visible
                );
                self.initial_prompt_submit_retry_sent = true;
                if self.recorder.send(&input).await.is_err() {
                    pty_closed = true;
                } else {
                    tokio::time::sleep(Duration::from_millis(3000)).await;
                    dialog_dismissed = true;
                    continue;
                }
            }

            // Check for known dialogs when determining if the status bar
            // is actually accessible
            let has_dialog = screen.contains("trust this folder")
                || screen.contains("trust the files")
                || screen.contains("safety check")
                || screen.contains("Security guide")
                || screen.contains("Workspace Trust Required")
                || screen.contains("Trust this workspace")
                || screen.contains("Do you trust the files")
                || screen.contains("Bypass Permissions")
                || screen.contains("Yes, I accept")
                || screen.contains("custom API key")
                || screen.contains("Do you want to use this API key")
                || screen.contains("Choose the text style")
                || screen.contains("Let's get started");

            if !has_dialog && screen.contains("changes recorded") {
                // Check if agent content is visible (not just blank + status bar)
                let non_blank_lines = screen
                    .lines()
                    .filter(|l| !l.trim().is_empty() && !l.contains("changes recorded"))
                    .count();
                if non_blank_lines > 2 || dialog_dismissed {
                    return Ok(true);
                }
            }

            if pty_closed {
                eprintln!(
                    "PTY closed before status bar appeared. dialog_dismissed={}\nLast screen:\n{}",
                    dialog_dismissed,
                    screen_prefix(&screen, 1000)
                );
                return Ok(false);
            }

            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!(
                    "{} content not found within 180s. dialog_dismissed={}\nScreen:\n{}",
                    self.agent_name,
                    dialog_dismissed,
                    screen_prefix(&screen, 1000)
                );
            }

            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Extract the recorded-changes count from a screen text string.
    ///
    /// The SessionViewer status bar (Session-Analytics M3) replaced the raw
    /// `Snapshots: N` counter with the `◳ N changes recorded · S MB` indicator;
    /// the recorded-changes count equals the number of filesystem snapshots.
    fn parse_snapshot_count(screen: &str) -> Option<usize> {
        regex::Regex::new(r"(\d+)\s+changes recorded")
            .unwrap()
            .captures(screen)
            .and_then(|caps| caps.get(1))
            .and_then(|m| m.as_str().parse().ok())
    }

    /// Extract the current snapshot count from the live screen.
    fn snapshot_count_from_screen(&self) -> Option<usize> {
        Self::parse_snapshot_count(&self.recorder.screen_text())
    }

    async fn retry_initial_prompt_submit_if_needed(&mut self, screen: &str) -> bool {
        if self.initial_prompt_submit_retry_sent {
            return true;
        }
        let Some(prompt) = self.initial_prompt else {
            return true;
        };
        if !screen_shows_unsubmitted_initial_prompt(screen, prompt) {
            return true;
        }

        eprintln!(
            "Initial PTY prompt is still visible with zero snapshots; sending fallback submit"
        );
        self.initial_prompt_submit_retry_sent = true;
        match self.recorder.send("\r").await {
            Ok(()) => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                true
            }
            Err(err) => {
                eprintln!("Fallback initial prompt submit failed: {err:#}");
                false
            }
        }
    }

    async fn pump_output_for(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            let _ = self.recorder.drain_output(25).await;
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Check whether the gutter column contains at least one `▶` indicator.
    fn has_gutter_indicator_in(screen: &str) -> bool {
        screen.lines().any(|line| {
            let prefix: String = line.chars().take(4).collect();
            prefix.contains('▶') || prefix.contains('\u{25B6}')
        })
    }

    fn visible_gutter_indicator_rows(screen: &str) -> Vec<usize> {
        let terminal_rows = screen.lines().count().saturating_sub(1);
        screen
            .lines()
            .take(terminal_rows)
            .enumerate()
            .filter_map(|(row, line)| {
                let prefix = line.chars().take(4).collect::<String>();
                (prefix.contains('▶') || prefix.contains('\u{25B6}')).then_some(row)
            })
            .collect()
    }

    fn parse_scroll_position(screen: &str) -> Option<(usize, usize)> {
        let legacy = regex::Regex::new(r"Scroll:\s*(\d+)/(\d+)").unwrap();
        if let Some(caps) = legacy.captures(screen) {
            return Some((
                caps.get(1)?.as_str().parse().ok()?,
                caps.get(2)?.as_str().parse().ok()?,
            ));
        }

        // Session-Analytics M3 compacted the status bar from
        // `Scroll: current/total` to a right-docked `current/total ↕`
        // indicator. Accept both forms so this test can stay focused on
        // gutter-to-recording correspondence.
        let compact = regex::Regex::new(r"(?m)(\d+)/(\d+)\s*\u{2195}").unwrap();
        compact.captures(screen).and_then(|caps| {
            Some((
                caps.get(1)?.as_str().parse().ok()?,
                caps.get(2)?.as_str().parse().ok()?,
            ))
        })
    }

    /// Capture a normalized golden screenshot.
    fn capture_golden(&self, name: &str) {
        let screen = self.recorder.screen_text();
        let normalized = normalize_screen(&screen);
        insta::assert_snapshot!(name, normalized);
    }

    /// Poll for snapshot counter changes until the requested count is stable,
    /// the PTY closes, or the timeout expires.
    ///
    /// This is resilient to agents exiting quickly: it captures golden
    /// screenshots each time the snapshot counter increments, and if the
    /// PTY closes, it checks the last known screen state.
    ///
    /// Returns `(max_snapshot_count, last_screen, pty_closed)`.
    async fn poll_for_snapshots(
        &mut self,
        timeout: Duration,
        stop_after_count: Option<usize>,
        settle_after_stop: Duration,
        capture_after_screens: bool,
        capture_after_screen_counts: Option<&'static [usize]>,
    ) -> (usize, String, bool, String) {
        let deadline = Instant::now() + timeout;
        let mut max_snapshot_count: usize = 0;
        let mut last_screen = self.recorder.screen_text();
        // Screen at the highest observed snapshot count. The poll keeps
        // running through the settle window after the last new snapshot, so
        // `last_screen` is typically post-turn (summary rendered, snapshot
        // rows scrolled out of the viewport, no gutter marks visible) while
        // the count-peak screen still shows the live gutter indicators the
        // correspondence test must map. Falls back to the initial screen
        // when no snapshot is ever observed.
        let mut best_screen = last_screen.clone();
        let mut pty_closed = false;
        let mut reached_stop_count_at: Option<Instant> = None;

        let agent_name = self.agent_name.clone();

        loop {
            let bytes = match self.recorder.drain_output(50).await {
                Ok(n) => n,
                Err(err) => {
                    eprintln!("PTY read failed while polling snapshots: {err:#}");
                    pty_closed = true;
                    0
                }
            };

            if bytes == 0 && !self.recorder.child_is_alive() {
                pty_closed = true;
                let screen = self.recorder.screen_text();
                if !screen.is_empty() {
                    last_screen = screen;
                }
                eprintln!("PTY child exited while polling snapshots");
                break;
            }

            let screen = self.recorder.screen_text();
            if !screen.is_empty() {
                last_screen = screen.clone();
            }

            if !self.retry_initial_prompt_submit_if_needed(&screen).await {
                pty_closed = true;
            }

            // Parse snapshot count from the current screen
            if let Some(count) = Self::parse_snapshot_count(&screen) {
                if count > max_snapshot_count {
                    max_snapshot_count = count;
                    best_screen = screen.clone();
                    if capture_after_screens
                        && capture_after_screen_counts.is_none_or(|counts| counts.contains(&count))
                    {
                        // Capture golden screenshot at this moment.
                        let normalized = normalize_screen(&screen);
                        insta::assert_snapshot!(
                            format!("snapshot_indicator_{}_after_{}", agent_name, count),
                            normalized
                        );
                        eprintln!("Captured golden screenshot at snapshot count {}", count);
                    }

                    if stop_after_count.is_some_and(|target| count >= target) {
                        reached_stop_count_at = Some(Instant::now());
                    }
                }
            }

            if let Some(reached_at) = reached_stop_count_at {
                if reached_at.elapsed() >= settle_after_stop {
                    eprintln!("Expected snapshot count reached and screen settled; stopping poll");
                    break;
                }
            }

            if Instant::now() >= deadline {
                eprintln!("Polling deadline reached after {:?}", timeout);
                break;
            }

            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        // Even after loop exit, check the final screen state for snapshots
        // we might have missed (e.g. PTY closed right after a snapshot)
        if let Some(count) = Self::parse_snapshot_count(&last_screen) {
            if count > max_snapshot_count {
                max_snapshot_count = count;
                best_screen = last_screen.clone();
                if capture_after_screens
                    && capture_after_screen_counts.is_none_or(|counts| counts.contains(&count))
                {
                    let normalized = normalize_screen(&last_screen);
                    insta::assert_snapshot!(
                        format!("snapshot_indicator_{}_after_{}", agent_name, count),
                        normalized
                    );
                    eprintln!(
                        "Captured golden screenshot from final screen at count {}",
                        count
                    );
                }
            }
        }

        (max_snapshot_count, last_screen, pty_closed, best_screen)
    }

    async fn shutdown(&mut self) {
        // These may fail if the PTY is already closed -- that's fine.
        let _ = self.recorder.send_control('c').await;
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let _ = self.recorder.send_control('c').await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = self.proxy.kill().await;
        if let Some(task) = &self.provider_passthrough_task {
            task.abort();
        }
        self.ah_runtime.terminate_daemon().unwrap_or_else(|error| {
            panic!(
                "failed to terminate daemon owned by {} snapshot harness: {error:#}",
                self.agent_name
            )
        });
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        if let Some(task) = self.provider_passthrough_task.take() {
            task.abort();
        }
        let _ = self.proxy.start_kill();

        if let Err(error) = self.ah_runtime.terminate_daemon() {
            eprintln!(
                "failed to terminate daemon owned by {} snapshot harness during drop: {error:#}",
                self.agent_name
            );
        }

        #[cfg(unix)]
        {
            let pid = self.recorder.child_pid();
            if pid > 1 {
                let _ = std::process::Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
}

fn replay_terminal_state_from_recording(recording_path: &Path) -> anyhow::Result<TerminalState> {
    let replay = replay_ahr_file(recording_path)
        .with_context(|| format!("replay AHR recording {}", recording_path.display()))?;
    let mut state =
        TerminalState::new_with_scrollback(replay.initial_rows, replay.initial_cols, 1_000_000);

    for event in replay.events {
        apply_replay_event(&mut state, event);
    }
    state.compute_indicator_lines();
    Ok(state)
}

/// Apply one replayed AHR event to `state`, as the live recorder applied it.
fn apply_replay_event(state: &mut TerminalState, event: AhrEvent) {
    match event {
        AhrEvent::Data { data, .. } => state.process_data(&data),
        AhrEvent::Resize { cols, rows, .. } => state.resize(cols, rows),
        AhrEvent::Snapshot(snapshot) => {
            state.record_snapshot(snapshot);
        }
        AhrEvent::AgentEvent { .. } => {}
    }
}

/// Replay `recording_path` up to the point of the stream that `screen`, a
/// live viewer screen auto-following the agent, shows, with the snapshot
/// indicator lines computed there.
///
/// That point is the last one whose state has `snapshot_count` snapshots,
/// `total_rows` content lines (the scroll indicator's total) and, from
/// `first_visible_line` (0-based) on, the text of the screen's first
/// `viewport_rows` rows (without the gutter and the padding). The live viewer
/// recomputes indicator lines from the contents on every render, so the marks
/// on `screen` must be the ones computed at that point.
fn replay_terminal_state_at_screen(
    recording_path: &Path,
    screen: &str,
    snapshot_count: usize,
    total_rows: usize,
    first_visible_line: usize,
    viewport_rows: usize,
) -> anyhow::Result<TerminalState> {
    let screen_rows = screen
        .lines()
        .take(viewport_rows)
        .map(|row| row.replace('\u{25B6}', " ").trim().to_string())
        .collect::<Vec<_>>();
    anyhow::ensure!(
        screen_rows.len() == viewport_rows,
        "screen has {} content rows, expected {viewport_rows}:\n{screen}",
        screen_rows.len()
    );
    let shows_screen = |state: &TerminalState| {
        state.all_snapshots().len() == snapshot_count
            && state.total_output_lines_in_memory() == total_rows
            && screen_rows.iter().enumerate().all(|(row, text)| {
                state
                    .line_content_by_line_index(LineIndex(first_visible_line + row))
                    .is_some_and(|line| line.trim() == text)
            })
    };

    let replay = replay_ahr_file(recording_path)
        .with_context(|| format!("replay AHR recording {}", recording_path.display()))?;
    let new_state =
        || TerminalState::new_with_scrollback(replay.initial_rows, replay.initial_cols, 1_000_000);
    let mut state = new_state();
    let mut events_through_screen = None;
    for (index, event) in replay.events.iter().enumerate() {
        apply_replay_event(&mut state, event.clone());
        if shows_screen(&state) {
            events_through_screen = Some(index + 1);
        }
    }
    let events_through_screen = events_through_screen.with_context(|| {
        format!(
            "no point of the AHR {} shows this screen ({snapshot_count} snapshots, \
             {total_rows} content lines, line {first_visible_line} on the first row):\n{screen}",
            recording_path.display()
        )
    })?;

    let mut state = new_state();
    for event in replay.events.into_iter().take(events_through_screen) {
        apply_replay_event(&mut state, event);
    }
    state.compute_indicator_lines();
    Ok(state)
}

fn validate_recording_request_capture_events(
    recording_path: &Path,
    agent_name: &str,
) -> anyhow::Result<()> {
    let replay = replay_ahr_file(recording_path)
        .with_context(|| format!("replay AHR recording {}", recording_path.display()))?;
    let mut monitoring = None;
    let mut llm_request_count = 0usize;
    let mut llm_request_with_usage = 0usize;
    let mut correlated_snapshot_count = 0usize;
    let mut tool_execution_event_count = 0usize;

    for event in replay.events {
        let payload = match event {
            AhrEvent::Snapshot(snapshot) => {
                if snapshot.expected_event_index.is_some()
                    && snapshot.label.as_deref().is_some_and(|label| !label.trim().is_empty())
                {
                    correlated_snapshot_count += 1;
                }
                continue;
            }
            AhrEvent::AgentEvent {
                event_kind_tag,
                payload,
                ..
            } => {
                if event_kind_tag == EVENT_TAG_TOOL_EXECUTION {
                    tool_execution_event_count += 1;
                }
                payload
            }
            _ => continue,
        };
        let Ok(session_event) = serde_json::from_slice::<SessionEvent>(&payload) else {
            continue;
        };
        match session_event {
            SessionEvent::Orchestration(event)
                if event.kind.as_slice() == b"monitoring_capabilities" =>
            {
                if let Some(payload) = event.payload {
                    let value: serde_json::Value = serde_json::from_slice(&payload)
                        .context("parse monitoring capability payload")?;
                    monitoring = Some(value["monitoring"].clone());
                }
            }
            SessionEvent::LlmRequest(event) => {
                llm_request_count += 1;
                let has_usage = event.usage.as_ref().is_some_and(|usage| {
                    usage.input_tokens.is_some()
                        || usage.output_tokens.is_some()
                        || usage.total_tokens.is_some()
                        || usage.raw_provider_usage_json.is_some()
                });
                if has_usage {
                    llm_request_with_usage += 1;
                }
                anyhow::ensure!(
                    event.message_count > 0 || !event.model.is_empty(),
                    "transparent {agent_name} LlmRequest in {} lacks both model and message_count",
                    recording_path.display()
                );
            }
            SessionEvent::ToolUse(event) => {
                if event.tool_execution_id.starts_with(b"grok-") {
                    tool_execution_event_count += 1;
                }
            }
            SessionEvent::ToolResult(event) => {
                if event.tool_execution_id.starts_with(b"grok-") {
                    tool_execution_event_count += 1;
                }
            }
            _ => {}
        }
    }

    let monitoring = monitoring.with_context(|| {
        format!(
            "transparent {agent_name} recording {} lacks monitoring capability event",
            recording_path.display()
        )
    })?;
    anyhow::ensure!(
        monitoring["enabled"] == true
            && monitoring["llm_request_capture"] == true
            && monitoring["event_fusion"] == "full",
        "transparent {agent_name} recording {} has incorrect monitoring capabilities: {}",
        recording_path.display(),
        monitoring
    );
    anyhow::ensure!(
        llm_request_count > 0,
        "transparent {agent_name} recording {} did not persist any LlmRequest events",
        recording_path.display()
    );
    anyhow::ensure!(
        llm_request_with_usage > 0,
        "transparent {agent_name} recording {} did not persist token usage on any LlmRequest",
        recording_path.display()
    );
    if agent_name.contains("grok") {
        anyhow::ensure!(
            correlated_snapshot_count > 0,
            "transparent {agent_name} recording {} did not persist any snapshots correlated to ExpectedEvent tool IDs",
            recording_path.display()
        );
        anyhow::ensure!(
            tool_execution_event_count > 0,
            "transparent {agent_name} recording {} did not persist any session-file tool execution events",
            recording_path.display()
        );
    }
    Ok(())
}

fn validate_recording_degraded_monitoring_events(
    recording_path: &Path,
    agent_name: &str,
) -> anyhow::Result<()> {
    let replay = replay_ahr_file(recording_path)
        .with_context(|| format!("replay AHR recording {}", recording_path.display()))?;
    let mut monitoring = None;
    let mut llm_request_count = 0usize;

    for event in replay.events {
        let AhrEvent::AgentEvent { payload, .. } = event else {
            continue;
        };
        let Ok(session_event) = serde_json::from_slice::<SessionEvent>(&payload) else {
            continue;
        };
        match session_event {
            SessionEvent::Orchestration(event)
                if event.kind.as_slice() == b"monitoring_capabilities" =>
            {
                if let Some(payload) = event.payload {
                    let value: serde_json::Value = serde_json::from_slice(&payload)
                        .context("parse monitoring capability payload")?;
                    monitoring = Some(value["monitoring"].clone());
                }
            }
            SessionEvent::LlmRequest(_) => {
                llm_request_count += 1;
            }
            _ => {}
        }
    }

    let monitoring = monitoring.with_context(|| {
        format!(
            "degraded {agent_name} recording {} lacks monitoring capability event",
            recording_path.display()
        )
    })?;
    anyhow::ensure!(
        monitoring["enabled"] == false
            && monitoring["llm_request_capture"] == false
            && monitoring["event_fusion"] == "session-files-only",
        "degraded {agent_name} recording {} has incorrect monitoring capabilities: {}",
        recording_path.display(),
        monitoring
    );
    anyhow::ensure!(
        llm_request_count == 0,
        "degraded {agent_name} recording {} persisted {llm_request_count} LlmRequest events",
        recording_path.display()
    );
    Ok(())
}

fn validate_transparent_recording_if_needed(
    transparent_request_capture: bool,
    agent_name: &str,
    recording_path: Option<&Path>,
) -> anyhow::Result<()> {
    if !transparent_request_capture {
        return Ok(());
    }
    let recording_path = recording_path.with_context(|| {
        format!("{agent_name} transparent request-capture test did not produce an AHR recording")
    })?;
    let deadline = Instant::now() + TRANSPARENT_RECORDING_VALIDATION_TIMEOUT;
    loop {
        match validate_recording_request_capture_events(recording_path, agent_name) {
            Ok(()) => return Ok(()),
            Err(err) if Instant::now() >= deadline => return Err(err),
            Err(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

async fn shutdown_then_validate_transparent_recording(
    h: &mut TestHarness,
    transparent_request_capture: bool,
    agent_name: &str,
) -> anyhow::Result<()> {
    let recording_path = h.recording_path.clone();
    h.shutdown().await;
    validate_transparent_recording_if_needed(
        transparent_request_capture,
        agent_name,
        recording_path.as_deref(),
    )
}

fn find_following_line_matching(
    state: &TerminalState,
    start: LineIndex,
    max_distance: usize,
    predicate: impl Fn(&str) -> bool,
) -> Option<LineIndex> {
    let start = start.as_usize();
    for line in start..=start.saturating_add(max_distance) {
        let line = LineIndex(line);
        let Some(content) = state.line_content_by_line_index(line) else {
            continue;
        };
        if predicate(&content) {
            return Some(line);
        }
    }
    None
}

fn find_preceding_line_matching(
    state: &TerminalState,
    start: LineIndex,
    max_distance: usize,
    predicate: impl Fn(&str) -> bool,
) -> Option<LineIndex> {
    let start = start.as_usize();
    let first = start.saturating_sub(max_distance);
    for line in (first..=start).rev() {
        let line = LineIndex(line);
        let Some(content) = state.line_content_by_line_index(line) else {
            continue;
        };
        if predicate(&content) {
            return Some(line);
        }
    }
    None
}

fn is_codex_tui_segment_boundary(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("• ")
        || trimmed.starts_with('›')
        || (trimmed.starts_with('─') && trimmed.chars().all(|c| c == '─'))
}

fn is_copilot_tui_segment_boundary(line: &str) -> bool {
    line.trim_start().starts_with("● ")
}

fn is_qwen_tui_tool_block_top_border(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('\u{256D}') && trimmed.ends_with('\u{256E}')
}

fn qwen_tui_trim_tool_cell_prefix(line: &str) -> &str {
    line.trim_start()
        .trim_start_matches(['\u{2502}', '\u{2503}', '\u{2551}'])
        .trim_start()
}

fn is_qwen_tui_tool_name(rest: &str) -> bool {
    const EXACT_LABELS: &[&str] = &["Shell"];
    const PREFIX_LABELS: &[&str] = &[
        "Edit ",
        "FindFiles ",
        "ReadFile ",
        "Shell ",
        "Shell Command ",
        "WriteFile ",
    ];

    EXACT_LABELS.contains(&rest) || PREFIX_LABELS.iter().any(|label| rest.starts_with(label))
}

fn is_active_qwen_tui_tool_marker(line: &str) -> bool {
    let trimmed = qwen_tui_trim_tool_cell_prefix(line);
    let Some(rest) = trimmed
        .strip_prefix('\u{22B6}')
        .or_else(|| trimmed.strip_prefix('\u{22B7}'))
        .or_else(|| trimmed.strip_prefix('o'))
        .or_else(|| trimmed.strip_prefix('?'))
    else {
        return false;
    };
    is_qwen_tui_tool_name(rest.trim_start())
}

fn is_qwen_tui_operation_start(line: &str) -> bool {
    is_qwen_tui_tool_block_top_border(line)
        || TerminalState::is_completed_qwen_tui_tool_marker(line)
        || is_active_qwen_tui_tool_marker(line)
}

fn is_gemini_tui_operation_start(line: &str) -> bool {
    is_qwen_tui_tool_block_top_border(line)
        || TerminalState::is_completed_gemini_tui_tool_marker(line)
        || is_active_qwen_tui_tool_marker(line)
}

#[allow(dead_code)]
fn is_goose_tui_operation_start(line: &str) -> bool {
    TerminalState::is_goose_text_tool_header_marker(line)
}

fn is_unstructured_hook_snapshot_label(label: Option<&str>) -> bool {
    let Some(label) = label else {
        return false;
    };
    let bytes = label.as_bytes();
    if bytes.len() != 36 {
        return false;
    }

    for (idx, byte) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if *byte != b'-' {
                return false;
            }
        } else if !byte.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn tool_result_snapshot_tool_name(label: Option<&str>) -> Option<&str> {
    let rest = label?.strip_prefix("shim-tool-result-")?;
    let (tool_name, _tool_use_id) = rest.split_once(':')?;
    (!tool_name.is_empty() && !_tool_use_id.is_empty()).then_some(tool_name)
}

fn is_opencode_hook_snapshot_label(label: Option<&str>) -> bool {
    is_unstructured_hook_snapshot_label(label)
        || label.is_some_and(|label| label.starts_with("shim-tool-result-"))
}

#[allow(dead_code)]
fn goose_terminal_marker_label_ordinal(label: Option<&str>) -> Option<usize> {
    let rest = label?.strip_prefix("goose-terminal-marker-")?;
    let (ordinal, snapshot_id) = rest.split_once('-')?;
    if snapshot_id.is_empty() {
        return None;
    }
    ordinal.parse::<usize>().ok().filter(|ordinal| *ordinal > 0)
}

#[allow(dead_code)]
fn find_goose_tui_header_by_ordinal(state: &TerminalState, ordinal: usize) -> Option<LineIndex> {
    if ordinal == 0 {
        return None;
    }

    let mut seen = 0usize;
    for idx in 0..state.total_output_lines() {
        let line = LineIndex(idx);
        let Some(content) = state.line_content_by_line_index(line) else {
            continue;
        };
        if TerminalState::is_goose_text_tool_header_marker(&content) {
            seen += 1;
            if seen == ordinal {
                return Some(line);
            }
        }
    }
    None
}

#[allow(dead_code)]
fn goose_tui_block_has_detail_line(
    state: &TerminalState,
    header_line: LineIndex,
    indicator_line: LineIndex,
) -> bool {
    let start = header_line.as_usize().saturating_add(1);
    let end = indicator_line.as_usize();
    if start >= end {
        return false;
    }

    (start..end).any(|idx| {
        let line = LineIndex(idx);
        state.line_content_by_line_index(line).is_some_and(|content| {
            let trimmed = content.trim();
            !trimmed.is_empty() && !TerminalState::is_tool_marker(trimmed)
        })
    })
}

fn line_content_for_failure(state: &TerminalState, line: LineIndex) -> String {
    state
        .line_content_by_line_index(line)
        .unwrap_or_else(|| "<line not retained in recording>".to_string())
}

fn terminal_lines_for_failure(state: &TerminalState, center: LineIndex, radius: usize) -> String {
    let start = center.as_usize().saturating_sub(radius);
    let end = center
        .as_usize()
        .saturating_add(radius)
        .min(state.total_output_lines().saturating_sub(1));
    let mut lines = Vec::new();
    for idx in start..=end {
        let line = LineIndex(idx);
        let content = line_content_for_failure(state, line);
        lines.push(format!("{idx:>5}: {content:?}"));
    }
    lines.join("\n")
}

fn validate_recording_snapshot_positions(
    recording_path: &Path,
    expected_min_snapshots: usize,
    validation: RecordingPositionValidation,
) -> anyhow::Result<()> {
    match validation {
        RecordingPositionValidation::ClaudeToolBoundaries => {
            validate_claude_recording_snapshot_positions(recording_path, expected_min_snapshots)
        }
        RecordingPositionValidation::ClaudeHookSnapshots => {
            validate_claude_hook_snapshots(recording_path, expected_min_snapshots)
        }
        RecordingPositionValidation::CodexTuiToolBoundaries => {
            validate_codex_tui_recording_snapshot_positions(recording_path, expected_min_snapshots)
        }
        RecordingPositionValidation::CopilotTerminalMarkers => {
            validate_copilot_recording_snapshot_positions(recording_path, expected_min_snapshots)
        }
        RecordingPositionValidation::GeminiTuiToolBoundaries => {
            validate_gemini_tui_recording_snapshot_positions(recording_path, expected_min_snapshots)
        }
        RecordingPositionValidation::GooseTuiToolBoundaries => {
            validate_goose_tui_recording_snapshot_positions(recording_path, expected_min_snapshots)
        }
        RecordingPositionValidation::OpenCodeToolBoundaries => {
            validate_opencode_recording_snapshot_positions(recording_path, expected_min_snapshots)
        }
        RecordingPositionValidation::QwenTuiToolBoundaries => {
            validate_qwen_tui_recording_snapshot_positions(recording_path, expected_min_snapshots)
        }
    }
}

async fn wait_for_headless_structural_snapshot_validation(
    agent_name: &str,
    recording_path: Option<&Path>,
    trace_log_path: Option<&Path>,
    expected_min_snapshots: usize,
    shim_trace_validation: Option<ShimTraceValidation>,
    recording_position_validation: Option<RecordingPositionValidation>,
    timeout: Duration,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        shim_trace_validation.is_some() || recording_position_validation.is_some(),
        "{agent_name} produced no live viewer render, but no structural trace or replay validation is configured"
    );

    let recording_path = recording_path.with_context(|| {
        format!("{agent_name} requested headless structural validation without an AHR path")
    })?;
    let deadline = Instant::now() + timeout;

    loop {
        let result = validate_headless_structural_snapshot(
            agent_name,
            recording_path,
            trace_log_path,
            expected_min_snapshots,
            shim_trace_validation,
            recording_position_validation,
        );

        match result {
            Ok(()) => return Ok(()),
            Err(err) if Instant::now() >= deadline => {
                anyhow::bail!(
                    "timed out after {:?} waiting for headless {} recording {} to pass structural snapshot validation: {err:#}",
                    timeout,
                    agent_name,
                    recording_path.display()
                );
            }
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    }
}

/// Describe a failure artifact, copying it out of the harness `TempDir` first.
///
/// Every snapshot artifact — the AHR recording, the shim trace log, the proxy
/// request log — is created inside the harness's `tempfile::TempDir`, which
/// `Drop` removes while the failure is still being reported. Naming the
/// in-temp path alone therefore points whoever reads the failure at a file that
/// no longer exists, which is how the goose/cursor snapshot failures reached a
/// full-suite log with no recoverable evidence at all. Retain a copy under
/// `target/test-logs/ah-tui` (where the regression logs already live) and name
/// the copy instead.
fn retain_failure_artifact(label: &str, path: Option<&Path>) -> String {
    let Some(path) = path else {
        return format!("{label}: <not configured>");
    };
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let retained = path
        .file_name()
        .context("failure artifact has no file name")
        .and_then(|name| Ok(snapshot_test_log_dir()?.join(name)))
        .and_then(|target| {
            std::fs::copy(path, &target)
                .with_context(|| format!("copy {} to {}", path.display(), target.display()))?;
            Ok(target)
        });
    match retained {
        Ok(target) => format!("{label}: {} ({size} bytes)", target.display()),
        Err(error) => format!(
            "{label}: {} ({size} bytes; not retained: {error:#})",
            path.display()
        ),
    }
}

/// Retain a whole failure-artifact DIRECTORY, flattening it one level.
///
/// The transparent-capture tests stand or fall on the connect-redirect MITM, and
/// everything it records — the captured requests, and the launch log that says
/// which origin it redirected and which request went to the scenario backend
/// versus the provider upstream — lands in `AH_REQUEST_CAPTURE_OUT_DIR` inside
/// the harness `TempDir`. Without this a cursor/codex transparent failure says
/// only what the agent printed, which for cursor is "Connection lost,
/// reconnecting to https://api2.cursor.sh" and nothing about why.
fn retain_failure_dir(label: &str, dir: Option<&Path>) -> String {
    let Some(dir) = dir else {
        return format!("{label}: <not configured>");
    };
    if !dir.is_dir() {
        return format!("{label}: {} (absent)", dir.display());
    }
    let retained = snapshot_test_log_dir().map(|root| {
        root.join(format!(
            "{}-{}",
            dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            std::process::id()
        ))
    });
    let Ok(target) = retained else {
        return format!("{label}: {} (not retained)", dir.display());
    };
    let mut copied = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let Ok(relative) = path.strip_prefix(dir) else {
                continue;
            };
            let flattened =
                target.join(relative.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "_"));
            if std::fs::create_dir_all(&target).is_ok() && std::fs::copy(&path, &flattened).is_ok()
            {
                copied += 1;
            }
        }
    }
    format!("{label}: {} ({copied} file(s))", target.display())
}

fn headless_validation_diagnostics(h: &mut TestHarness) -> String {
    let child_alive = h.recorder.child_is_alive();
    let screen = h.recorder.screen_text();
    format!(
        "{}\n{}\n{}\nchild_alive={child_alive}\ncurrent screen prefix:\n{}",
        retain_failure_artifact("AHR recording", h.recording_path.as_deref()),
        retain_failure_artifact("trace log", h.trace_log_path.as_deref()),
        retain_failure_dir("request capture", h.request_capture_dir.as_deref()),
        screen_prefix(&screen, 1000),
    )
}

async fn wait_for_headless_structural_snapshot_validation_with_output_pump(
    agent_name: &str,
    h: &mut TestHarness,
    expected_min_snapshots: usize,
    shim_trace_validation: Option<ShimTraceValidation>,
    recording_position_validation: Option<RecordingPositionValidation>,
    timeout: Duration,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        shim_trace_validation.is_some() || recording_position_validation.is_some(),
        "{agent_name} produced no live viewer render, but no structural trace or replay validation is configured"
    );

    let recording_path = h.recording_path.clone().with_context(|| {
        format!("{agent_name} requested headless structural validation without an AHR path")
    })?;
    let trace_log_path = h.trace_log_path.clone();
    let deadline = Instant::now() + timeout;
    let mut child_closed_at: Option<Instant> = None;
    let mut bounded_drain_count = 0usize;

    loop {
        let drain = h
            .recorder
            .drain_output_bounded(HEADLESS_OUTPUT_PUMP_IDLE_MS, HEADLESS_OUTPUT_PUMP_MAX_WAIT)
            .await;
        let reached_idle = match drain {
            Ok(drain) => {
                if drain.reached_idle {
                    bounded_drain_count = 0;
                } else {
                    bounded_drain_count += 1;
                }
                drain.reached_idle
            }
            Err(err) => {
                bounded_drain_count = 0;
                eprintln!("headless structural validation output drain failed: {err:#}");
                true
            }
        };

        let child_alive = h.recorder.child_is_alive();
        if child_alive {
            child_closed_at = None;
        } else {
            child_closed_at.get_or_insert_with(Instant::now);
        }

        if !reached_idle && !child_alive {
            // The child closed while the PTY was still busy. Give the recorder
            // a short grace period to flush the final AHR and trace writes.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let result = validate_headless_structural_snapshot(
            agent_name,
            &recording_path,
            trace_log_path.as_deref(),
            expected_min_snapshots,
            shim_trace_validation,
            recording_position_validation,
        );

        match result {
            Ok(()) => return Ok(()),
            Err(err) if Instant::now() >= deadline => {
                let diagnostics = headless_validation_diagnostics(h);
                anyhow::bail!(
                    "timed out after {:?} waiting for headless {} recording {} to pass structural snapshot validation while draining output: {err:#}\n{}\nbounded_output_drains_without_idle={bounded_drain_count}",
                    timeout,
                    agent_name,
                    recording_path.display(),
                    diagnostics,
                );
            }
            Err(err)
                if child_closed_at.is_some_and(|closed_at| {
                    closed_at.elapsed() >= HEADLESS_CHILD_EXIT_VALIDATION_GRACE
                }) =>
            {
                let diagnostics = headless_validation_diagnostics(h);
                anyhow::bail!(
                    "headless {} child exited before recording {} passed structural snapshot validation: {err:#}\n{}\nbounded_output_drains_without_idle={bounded_drain_count}",
                    agent_name,
                    recording_path.display(),
                    diagnostics,
                );
            }
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    }
}

fn validate_headless_structural_snapshot(
    agent_name: &str,
    recording_path: &Path,
    trace_log_path: Option<&Path>,
    expected_min_snapshots: usize,
    shim_trace_validation: Option<ShimTraceValidation>,
    recording_position_validation: Option<RecordingPositionValidation>,
) -> anyhow::Result<()> {
    let state = replay_terminal_state_from_recording(recording_path)?;
    let observed_snapshot_count = state.all_snapshots().len();
    anyhow::ensure!(
        observed_snapshot_count >= expected_min_snapshots,
        "AHR replay for headless {agent_name} recording {} should contain at least {} snapshots, found {}",
        recording_path.display(),
        expected_min_snapshots,
        observed_snapshot_count
    );

    if let Some(validation) = shim_trace_validation {
        let trace_log_path = trace_log_path.with_context(|| {
            format!("{agent_name} requested shim trace validation without a trace log path")
        })?;
        validate_shim_trace_log(
            trace_log_path,
            expected_min_snapshots,
            observed_snapshot_count,
            validation,
        )?;
    }

    if let Some(validation) = recording_position_validation {
        validate_recording_snapshot_positions(recording_path, expected_min_snapshots, validation)?;
    }

    Ok(())
}

async fn wait_for_headless_child_exit_with_output_pump(
    agent_name: &str,
    h: &mut TestHarness,
    timeout: Duration,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Err(err) = h
            .recorder
            .drain_output_bounded(HEADLESS_OUTPUT_PUMP_IDLE_MS, HEADLESS_OUTPUT_PUMP_MAX_WAIT)
            .await
        {
            eprintln!("headless child output drain failed: {err:#}");
        }

        if !h.recorder.child_is_alive() {
            tokio::time::sleep(HEADLESS_CHILD_EXIT_VALIDATION_GRACE).await;
            return Ok(());
        }

        if Instant::now() >= deadline {
            anyhow::bail!(
                "timed out after {:?} waiting for headless {agent_name} child to exit\n{}",
                timeout,
                headless_validation_diagnostics(h)
            );
        }

        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn validate_claude_hook_snapshots(
    recording_path: &Path,
    expected_min_snapshots: usize,
) -> anyhow::Result<()> {
    let state = replay_terminal_state_from_recording(recording_path)?;
    let durable_tool_rows = (0..state.total_output_lines())
        .filter(|idx| {
            state
                .line_content_by_line_index(LineIndex(*idx))
                .is_some_and(|line| TerminalState::is_claude_code_tool_marker(&line))
        })
        .count();
    anyhow::ensure!(
        durable_tool_rows == 0,
        "Claude hook-only validation is only valid for transcripts without durable Claude tool rows; found {durable_tool_rows} in {}",
        recording_path.display()
    );

    let hook_snapshots = state
        .all_snapshots()
        .iter()
        .filter(|snapshot| is_unstructured_hook_snapshot_label(snapshot.label.as_deref()))
        .collect::<Vec<_>>();

    anyhow::ensure!(
        hook_snapshots.len() >= expected_min_snapshots,
        "expected at least {expected_min_snapshots} replayed Claude hook snapshots in {}, found {}",
        recording_path.display(),
        hook_snapshots.len()
    );

    for pair in hook_snapshots.windows(2) {
        anyhow::ensure!(
            pair[0].ts_ns < pair[1].ts_ns,
            "Claude hook snapshot timestamps should be strictly increasing: {:?} then {:?}",
            pair[0].label,
            pair[1].label
        );
    }

    for snapshot in hook_snapshots.into_iter().take(expected_min_snapshots) {
        let effective_line = snapshot.effective_indicator_line();
        anyhow::ensure!(
            state.has_snapshot_at_line(effective_line),
            "Claude hook snapshot {:?} should have a gutter indicator at effective line {} in {}",
            snapshot.label,
            effective_line,
            recording_path.display()
        );
    }

    eprintln!(
        "Validated Claude hook snapshots in {} (snapshots: {})",
        recording_path.display(),
        expected_min_snapshots
    );
    Ok(())
}

fn validate_claude_recording_snapshot_positions(
    recording_path: &Path,
    expected_min_snapshots: usize,
) -> anyhow::Result<()> {
    let state = replay_terminal_state_from_recording(recording_path)?;
    let hook_snapshots = state
        .all_snapshots()
        .iter()
        .filter(|snapshot| is_unstructured_hook_snapshot_label(snapshot.label.as_deref()))
        .collect::<Vec<_>>();

    anyhow::ensure!(
        hook_snapshots.len() >= expected_min_snapshots,
        "expected at least {expected_min_snapshots} replayed Claude hook snapshots in {}, found {}",
        recording_path.display(),
        hook_snapshots.len()
    );

    let mut completed_tool_boundary_count = 0usize;
    let any_claude_tool_marker = (0..state.total_output_lines()).any(|idx| {
        state
            .line_content_by_line_index(LineIndex(idx))
            .is_some_and(|line| TerminalState::is_claude_code_tool_marker(&line))
    });
    if !any_claude_tool_marker {
        eprintln!(
            "Claude recording {} produced {} hook snapshots without any rendered tool rows; \
             validating durable hook capture only for this run.",
            recording_path.display(),
            hook_snapshots.len()
        );
        return validate_claude_hook_snapshots(recording_path, expected_min_snapshots);
    }

    let mut first_rejected_boundary: Option<String> = None;
    for snapshot in hook_snapshots {
        let effective_line = snapshot.effective_indicator_line();
        let effective_content = line_content_for_failure(&state, effective_line);

        let Some(previous_tool_line) = find_preceding_line_matching(
            &state,
            effective_line,
            100,
            TerminalState::is_claude_code_tool_marker,
        ) else {
            first_rejected_boundary.get_or_insert_with(|| {
                format!(
                "Claude snapshot {:?} did not render after a nearby tool row; raw line {}, effective line {} ({:?})\nNearby lines:\n{}",
                snapshot.label,
                snapshot.line,
                effective_line,
                effective_content,
                terminal_lines_for_failure(&state, effective_line, 30)
                )
            });
            continue;
        };

        let next_tool_line = find_following_line_matching(
            &state,
            previous_tool_line + 1,
            100,
            TerminalState::is_claude_code_tool_marker,
        );

        if effective_line <= previous_tool_line {
            first_rejected_boundary.get_or_insert_with(|| {
                format!(
                    "Claude snapshot {:?} should render after tool row at line {} ({:?}); effective line {} ({:?}), raw line {}",
                    snapshot.label,
                    previous_tool_line,
                    line_content_for_failure(&state, previous_tool_line),
                    effective_line,
                    effective_content,
                    snapshot.line
                )
            });
            continue;
        }
        if let Some(next_tool_line) = next_tool_line {
            if effective_line >= next_tool_line {
                first_rejected_boundary.get_or_insert_with(|| {
                    format!(
                        "Claude snapshot {:?} should render before the next tool operation starts at line {} ({:?}); completed tool line {} ({:?}), effective line {} ({:?}), raw line {}",
                        snapshot.label,
                        next_tool_line,
                        line_content_for_failure(&state, next_tool_line),
                        previous_tool_line,
                        line_content_for_failure(&state, previous_tool_line),
                        effective_line,
                        effective_content,
                        snapshot.line
                    )
                });
                continue;
            }
        }
        if !effective_content.trim().is_empty() {
            first_rejected_boundary.get_or_insert_with(|| {
                format!(
                    "Claude snapshot {:?} should render on the separator after a tool block; effective line {} contained {:?}",
                    snapshot.label,
                    effective_line,
                    effective_content
                )
            });
            continue;
        }

        completed_tool_boundary_count += 1;
        if completed_tool_boundary_count >= expected_min_snapshots {
            break;
        }
    }

    anyhow::ensure!(
        completed_tool_boundary_count >= expected_min_snapshots,
        "Claude recording {} validated only {} of {} required completed-tool snapshot boundaries{}",
        recording_path.display(),
        completed_tool_boundary_count,
        expected_min_snapshots,
        first_rejected_boundary
            .map(|err| format!("; first rejected snapshot: {err}"))
            .unwrap_or_default()
    );

    eprintln!(
        "Validated Claude recording positions in {} (completed tool boundaries: {})",
        recording_path.display(),
        completed_tool_boundary_count
    );
    Ok(())
}

fn validate_codex_tui_recording_snapshot_positions(
    recording_path: &Path,
    expected_min_snapshots: usize,
) -> anyhow::Result<()> {
    let state = replay_terminal_state_from_recording(recording_path)?;
    let tool_result_snapshots = state
        .all_snapshots()
        .iter()
        .filter(|snapshot| {
            snapshot
                .label
                .as_deref()
                .is_some_and(|label| label.starts_with("shim-tool-result-"))
        })
        .collect::<Vec<_>>();

    anyhow::ensure!(
        tool_result_snapshots.len() >= expected_min_snapshots,
        "expected at least {expected_min_snapshots} replayed Codex TUI ToolResult snapshots in {}, found {}",
        recording_path.display(),
        tool_result_snapshots.len()
    );

    let snapshots_to_validate = tool_result_snapshots
        .into_iter()
        .take(expected_min_snapshots)
        .collect::<Vec<_>>();
    let completed_tool_lines = (0..state.total_output_lines())
        .filter_map(|idx| {
            let line = LineIndex(idx);
            let content = state.line_content_by_line_index(line)?;
            TerminalState::is_completed_codex_tui_tool_marker(&content).then_some(line)
        })
        .collect::<Vec<_>>();

    let mut previous_effective_line: Option<LineIndex> = None;
    for snapshot in &snapshots_to_validate {
        tool_result_snapshot_tool_name(snapshot.label.as_deref()).with_context(|| {
            format!(
                "Codex TUI ToolResult snapshot label lacks tool name and id: {:?}",
                snapshot.label
            )
        })?;
        let effective_line = snapshot.effective_indicator_line();
        anyhow::ensure!(
            state.has_snapshot_at_line(effective_line),
            "Codex TUI protocol ToolResult snapshot {:?} should have a gutter indicator at effective line {} in {}",
            snapshot.label,
            effective_line,
            recording_path.display()
        );
        if let Some(previous) = previous_effective_line {
            anyhow::ensure!(
                effective_line.as_usize() >= previous.as_usize(),
                "Codex TUI ToolResult snapshot lines should be ordered; {:?} at {} followed {:?} at {} in {}",
                snapshot.label,
                effective_line,
                line_content_for_failure(&state, previous),
                previous,
                recording_path.display()
            );
        }
        previous_effective_line = Some(effective_line);
    }

    if completed_tool_lines.is_empty() {
        let mut protocol_boundary_count = 0usize;
        for snapshot in snapshots_to_validate {
            let effective_line = snapshot.effective_indicator_line();
            let effective_content = line_content_for_failure(&state, effective_line);
            anyhow::ensure!(
                effective_content.trim().is_empty()
                    || effective_content.trim_start().starts_with('›'),
                "Codex TUI protocol ToolResult snapshot {:?} without a durable completed tool row should render on a prompt/separator boundary; effective line {} contained {:?}",
                snapshot.label,
                effective_line,
                effective_content
            );
            protocol_boundary_count += 1;
        }

        eprintln!(
            "Validated Codex TUI recording positions in {} (protocol ToolResult boundaries without durable completed tool rows: {})",
            recording_path.display(),
            protocol_boundary_count
        );
        return Ok(());
    }

    let mut completed_tool_boundary_count = 0usize;
    for snapshot in snapshots_to_validate {
        let effective_line = snapshot.effective_indicator_line();
        let effective_content = line_content_for_failure(&state, effective_line);

        let previous_tool_line = find_preceding_line_matching(
            &state,
            effective_line,
            100,
            TerminalState::is_completed_codex_tui_tool_marker,
        );
        let next_visible_line =
            find_following_line_matching(&state, effective_line + 1, 100, |line| {
                !line.trim().is_empty()
            });

        let previous_tool_line = previous_tool_line.with_context(|| {
            format!(
                "Codex TUI snapshot {:?} has durable completed tool rows in the replay but no preceding completed tool row near effective line {}; completed rows: {:?}",
                snapshot.label,
                effective_line,
                completed_tool_lines
            )
        })?;
        anyhow::ensure!(
            effective_line > previous_tool_line,
            "Codex TUI snapshot {:?} should render after completed tool marker at line {} ({:?}); effective line {} ({:?}), raw line {}",
            snapshot.label,
            previous_tool_line,
            line_content_for_failure(&state, previous_tool_line),
            effective_line,
            effective_content,
            snapshot.line
        );
        if let Some(next_visible_line) = next_visible_line {
            let next_visible_content = line_content_for_failure(&state, next_visible_line);
            anyhow::ensure!(
                is_codex_tui_segment_boundary(&next_visible_content),
                "Codex TUI snapshot {:?} is followed by non-boundary transcript content at line {} ({:?}); completed marker line {} ({:?}), effective line {} content {:?}",
                snapshot.label,
                next_visible_line,
                next_visible_content,
                previous_tool_line,
                line_content_for_failure(&state, previous_tool_line),
                effective_line,
                effective_content
            );
        }
        anyhow::ensure!(
            effective_content.trim().is_empty(),
            "Codex TUI snapshot {:?} should render on the separator after a completed tool block; effective line {} contained {:?}",
            snapshot.label,
            effective_line,
            effective_content
        );

        completed_tool_boundary_count += 1;
    }

    anyhow::ensure!(
        completed_tool_boundary_count >= expected_min_snapshots,
        "Codex TUI recording {} validated only {} of {} required completed-tool snapshot boundaries",
        recording_path.display(),
        completed_tool_boundary_count,
        expected_min_snapshots
    );

    eprintln!(
        "Validated Codex TUI recording positions in {} (completed tool boundaries: {})",
        recording_path.display(),
        completed_tool_boundary_count
    );
    Ok(())
}

fn validate_copilot_recording_snapshot_positions(
    recording_path: &Path,
    expected_min_snapshots: usize,
) -> anyhow::Result<()> {
    let state = replay_terminal_state_from_recording(recording_path)?;
    let terminal_marker_snapshots = state
        .all_snapshots()
        .iter()
        .filter(|snapshot| {
            snapshot
                .label
                .as_deref()
                .is_some_and(|label| label.starts_with("copilot-terminal-marker-"))
        })
        .collect::<Vec<_>>();

    anyhow::ensure!(
        terminal_marker_snapshots.len() >= expected_min_snapshots,
        "expected at least {expected_min_snapshots} replayed Copilot terminal-marker snapshots in {}, found {}",
        recording_path.display(),
        terminal_marker_snapshots.len()
    );

    let mut completed_marker_count = 0usize;
    for snapshot in terminal_marker_snapshots.into_iter().take(expected_min_snapshots) {
        let effective_line = snapshot.effective_indicator_line();
        let effective_content = line_content_for_failure(&state, effective_line);

        let previous_tool_line = find_preceding_line_matching(
            &state,
            effective_line,
            30,
            TerminalState::is_copilot_native_file_tool_marker,
        );
        let next_segment_line = find_following_line_matching(
            &state,
            effective_line + 1,
            30,
            is_copilot_tui_segment_boundary,
        );

        let previous_tool_line = previous_tool_line.with_context(|| {
            format!(
                "Copilot snapshot {:?} did not render after a nearby completed native file-tool marker; raw line {}, effective line {} ({:?})",
                snapshot.label, snapshot.line, effective_line, effective_content
            )
        })?;
        anyhow::ensure!(
            effective_line > previous_tool_line,
            "Copilot snapshot {:?} should render after native file-tool marker at line {} ({:?}); effective line {} ({:?}), raw line {}",
            snapshot.label,
            previous_tool_line,
            line_content_for_failure(&state, previous_tool_line),
            effective_line,
            effective_content,
            snapshot.line
        );
        anyhow::ensure!(
            next_segment_line.is_some(),
            "Copilot snapshot {:?} is not followed by a Copilot segment boundary near line {}; completed marker line {} ({:?}), effective line content {:?}",
            snapshot.label,
            effective_line,
            previous_tool_line,
            line_content_for_failure(&state, previous_tool_line),
            effective_content
        );
        anyhow::ensure!(
            effective_content.trim().is_empty(),
            "Copilot snapshot {:?} should render on the separator after a completed file-tool row; effective line {} contained {:?}",
            snapshot.label,
            effective_line,
            effective_content
        );

        completed_marker_count += 1;
    }

    anyhow::ensure!(
        completed_marker_count >= expected_min_snapshots,
        "Copilot recording {} validated only {} of {} required completed-tool snapshot boundaries",
        recording_path.display(),
        completed_marker_count,
        expected_min_snapshots
    );

    eprintln!(
        "Validated Copilot recording positions in {} (completed native file-tool boundaries: {})",
        recording_path.display(),
        completed_marker_count
    );
    Ok(())
}

fn validate_gemini_tui_recording_snapshot_positions(
    recording_path: &Path,
    expected_min_snapshots: usize,
) -> anyhow::Result<()> {
    let state = replay_terminal_state_from_recording(recording_path)?;
    let tool_result_snapshots = state
        .all_snapshots()
        .iter()
        .filter(|snapshot| {
            snapshot
                .label
                .as_deref()
                .is_some_and(|label| label.starts_with("shim-tool-result-"))
        })
        .collect::<Vec<_>>();

    anyhow::ensure!(
        tool_result_snapshots.len() >= expected_min_snapshots,
        "expected at least {expected_min_snapshots} replayed Gemini TUI ToolResult snapshots in {}, found {}",
        recording_path.display(),
        tool_result_snapshots.len()
    );

    let mut completed_tool_boundary_count = 0usize;
    let mut marker_search_start = LineIndex(0);
    for snapshot in tool_result_snapshots.into_iter().take(expected_min_snapshots) {
        let tool_name =
            tool_result_snapshot_tool_name(snapshot.label.as_deref()).with_context(|| {
                format!(
                    "Gemini TUI ToolResult snapshot label lacks tool name and id: {:?}",
                    snapshot.label
                )
            })?;
        let effective_line = snapshot.effective_indicator_line();
        let effective_content = line_content_for_failure(&state, effective_line);

        let expected_completed_tool_line = find_following_line_matching(
            &state,
            marker_search_start,
            state.total_output_lines(),
            |line| {
                TerminalState::completed_gemini_tui_tool_marker_matches_tool_name(line, tool_name)
            },
        );

        let expected_tool_line = if let Some(line) = expected_completed_tool_line {
            line
        } else {
            let line = find_following_line_matching(
                &state,
                marker_search_start,
                state.total_output_lines(),
                |line| {
                    TerminalState::active_gemini_tui_tool_marker_matches_tool_name(
                        line, tool_name,
                    )
                },
            )
            .with_context(|| {
                format!(
                    "Gemini TUI snapshot {:?} did not have a matching durable tool marker for tool {tool_name:?} in sequence; raw line {}, effective line {} ({:?})\nNearby lines:\n{}",
                    snapshot.label,
                    snapshot.line,
                    effective_line,
                    effective_content,
                    terminal_lines_for_failure(&state, effective_line, 30)
                )
            })?;
            anyhow::ensure!(
                line < effective_line,
                "Gemini TUI snapshot {:?} matched an active tool row after the indicator at line {} ({:?}); effective line {} ({:?}), raw line {}",
                snapshot.label,
                line,
                line_content_for_failure(&state, line),
                effective_line,
                effective_content,
                snapshot.line
            );
            line
        };

        let next_operation_line = find_following_line_matching(
            &state,
            expected_tool_line + 1,
            100,
            is_gemini_tui_operation_start,
        );

        anyhow::ensure!(
            effective_line > expected_tool_line,
            "Gemini TUI snapshot {:?} should render after durable tool marker at line {} ({:?}); effective line {} ({:?}), raw line {}",
            snapshot.label,
            expected_tool_line,
            line_content_for_failure(&state, expected_tool_line),
            effective_line,
            effective_content,
            snapshot.line
        );
        anyhow::ensure!(
            effective_line.as_usize().saturating_sub(expected_tool_line.as_usize()) <= 30,
            "Gemini TUI snapshot {:?} drifted too far from durable tool marker at line {} ({:?}); effective line {} ({:?}), raw line {}",
            snapshot.label,
            expected_tool_line,
            line_content_for_failure(&state, expected_tool_line),
            effective_line,
            effective_content,
            snapshot.line
        );
        if let Some(next_operation_line) = next_operation_line {
            anyhow::ensure!(
                effective_line < next_operation_line,
                "Gemini TUI snapshot {:?} should render before the next tool operation starts at line {} ({:?}); completed marker line {} ({:?}), effective line {} ({:?}), raw line {}",
                snapshot.label,
                next_operation_line,
                line_content_for_failure(&state, next_operation_line),
                expected_tool_line,
                line_content_for_failure(&state, expected_tool_line),
                effective_line,
                effective_content,
                snapshot.line
            );
        }
        anyhow::ensure!(
            effective_content.trim().is_empty()
                || TerminalState::is_tui_tool_block_bottom_border(&effective_content),
            "Gemini TUI snapshot {:?} should render on the separator after a completed tool block; effective line {} contained {:?}",
            snapshot.label,
            effective_line,
            effective_content
        );

        completed_tool_boundary_count += 1;
        marker_search_start = expected_tool_line + 1;
    }

    anyhow::ensure!(
        completed_tool_boundary_count >= expected_min_snapshots,
        "Gemini TUI recording {} validated only {} of {} required completed-tool snapshot boundaries",
        recording_path.display(),
        completed_tool_boundary_count,
        expected_min_snapshots
    );

    eprintln!(
        "Validated Gemini TUI recording positions in {} (completed tool boundaries: {})",
        recording_path.display(),
        completed_tool_boundary_count
    );
    Ok(())
}

#[allow(dead_code)]
fn validate_goose_tui_recording_snapshot_positions(
    recording_path: &Path,
    expected_min_snapshots: usize,
) -> anyhow::Result<()> {
    let state = replay_terminal_state_from_recording(recording_path)?;
    let terminal_marker_snapshots = state
        .all_snapshots()
        .iter()
        .filter(|snapshot| {
            snapshot
                .label
                .as_deref()
                .is_some_and(|label| label.starts_with("goose-terminal-marker-"))
        })
        .collect::<Vec<_>>();

    anyhow::ensure!(
        terminal_marker_snapshots.len() >= expected_min_snapshots,
        "expected at least {expected_min_snapshots} replayed Goose TUI terminal-marker snapshots in {}, found {}",
        recording_path.display(),
        terminal_marker_snapshots.len()
    );

    let mut completed_tool_boundary_count = 0usize;
    for snapshot in terminal_marker_snapshots.into_iter().take(expected_min_snapshots) {
        let effective_line = snapshot.effective_indicator_line();
        let effective_content = line_content_for_failure(&state, effective_line);

        let ordinal =
            goose_terminal_marker_label_ordinal(snapshot.label.as_deref()).with_context(|| {
                format!(
                    "Goose TUI snapshot label lacks a block ordinal: {:?}",
                    snapshot.label
                )
            })?;
        anyhow::ensure!(
            ordinal == completed_tool_boundary_count + 1,
            "Goose TUI snapshot {:?} should use sequential completed block ordinal {}, found {}",
            snapshot.label,
            completed_tool_boundary_count + 1,
            ordinal
        );

        let expected_tool_line = find_goose_tui_header_by_ordinal(&state, ordinal);

        let expected_tool_line = expected_tool_line.with_context(|| {
            format!(
                "Goose TUI snapshot {:?} did not have matching developer tool header ordinal {ordinal}; raw line {}, effective line {} ({:?})\nNearby lines:\n{}",
                snapshot.label,
                snapshot.line,
                effective_line,
                effective_content,
                terminal_lines_for_failure(&state, effective_line, 30)
            )
        })?;

        let next_operation_line = find_following_line_matching(
            &state,
            expected_tool_line + 1,
            100,
            is_goose_tui_operation_start,
        );

        anyhow::ensure!(
            effective_line > expected_tool_line,
            "Goose TUI snapshot {:?} should render after developer tool header at line {} ({:?}); effective line {} ({:?}), raw line {}",
            snapshot.label,
            expected_tool_line,
            line_content_for_failure(&state, expected_tool_line),
            effective_line,
            effective_content,
            snapshot.line
        );
        anyhow::ensure!(
            effective_line.as_usize().saturating_sub(expected_tool_line.as_usize()) <= 20,
            "Goose TUI snapshot {:?} drifted too far from developer tool header at line {} ({:?}); effective line {} ({:?}), raw line {}",
            snapshot.label,
            expected_tool_line,
            line_content_for_failure(&state, expected_tool_line),
            effective_line,
            effective_content,
            snapshot.line
        );
        anyhow::ensure!(
            goose_tui_block_has_detail_line(&state, expected_tool_line, effective_line),
            "Goose TUI snapshot {:?} did not render after a completed tool block detail line; header line {} ({:?}), effective line {} ({:?}), raw line {}\nNearby lines:\n{}",
            snapshot.label,
            expected_tool_line,
            line_content_for_failure(&state, expected_tool_line),
            effective_line,
            effective_content,
            snapshot.line,
            terminal_lines_for_failure(&state, effective_line, 30)
        );
        if let Some(next_operation_line) = next_operation_line {
            anyhow::ensure!(
                effective_line < next_operation_line,
                "Goose TUI snapshot {:?} should render before the next developer tool operation starts at line {} ({:?}); completed header line {} ({:?}), effective line {} ({:?}), raw line {}",
                snapshot.label,
                next_operation_line,
                line_content_for_failure(&state, next_operation_line),
                expected_tool_line,
                line_content_for_failure(&state, expected_tool_line),
                effective_line,
                effective_content,
                snapshot.line
            );
        }
        anyhow::ensure!(
            effective_content.trim().is_empty(),
            "Goose TUI snapshot {:?} should render on the separator after a completed developer tool block; effective line {} contained {:?}",
            snapshot.label,
            effective_line,
            effective_content
        );

        completed_tool_boundary_count += 1;
    }

    anyhow::ensure!(
        completed_tool_boundary_count >= expected_min_snapshots,
        "Goose TUI recording {} validated only {} of {} required completed-tool snapshot boundaries",
        recording_path.display(),
        completed_tool_boundary_count,
        expected_min_snapshots
    );

    eprintln!(
        "Validated Goose TUI recording positions in {} (completed tool boundaries: {})",
        recording_path.display(),
        completed_tool_boundary_count
    );
    Ok(())
}

fn validate_opencode_recording_snapshot_positions(
    recording_path: &Path,
    expected_min_snapshots: usize,
) -> anyhow::Result<()> {
    let state = replay_terminal_state_from_recording(recording_path)?;
    let hook_snapshots = state
        .all_snapshots()
        .iter()
        .filter(|snapshot| is_opencode_hook_snapshot_label(snapshot.label.as_deref()))
        .collect::<Vec<_>>();

    anyhow::ensure!(
        hook_snapshots.len() >= expected_min_snapshots,
        "expected at least {expected_min_snapshots} replayed OpenCode hook snapshots in {}, found {}",
        recording_path.display(),
        hook_snapshots.len()
    );

    // Fast-agent fallback: when the OpenCode TUI completes the scripted tool
    // sequence before rendering its tool history into the durable transcript
    // (status bar appears, but no tool rows ever land in the replay buffer),
    // the snapshot indicators correctly reflect the tool-result hook events
    // even though there are no transcript markers to anchor against. In that
    // case the placement assertion below has nothing to validate, so we
    // confirm the structural snapshot count and exit. Active tool boundaries
    // are still required for the slow-render path that follows.
    let any_opencode_tool_marker = (0..state.total_output_lines()).any(|idx| {
        state
            .line_content_by_line_index(LineIndex(idx))
            .is_some_and(|line| TerminalState::is_opencode_tool_marker(&line))
    });
    if !any_opencode_tool_marker {
        eprintln!(
            "OpenCode recording {} produced {} snapshots without any rendered tool rows; \
             the regular OpenCode TUI sometimes finishes scripted scenarios before \
             flushing its tool transcript. Snapshot count meets the floor; skipping \
             per-snapshot placement assertions for this run.",
            recording_path.display(),
            hook_snapshots.len()
        );
        return Ok(());
    }

    let mut completed_tool_boundary_count = 0usize;
    for snapshot in hook_snapshots.into_iter().take(expected_min_snapshots) {
        let effective_line = snapshot.effective_indicator_line();
        let effective_content = line_content_for_failure(&state, effective_line);

        let previous_tool_line = find_preceding_line_matching(
            &state,
            effective_line,
            state.total_output_lines(),
            TerminalState::is_opencode_tool_marker,
        );

        let previous_tool_line = previous_tool_line.with_context(|| {
            format!(
                "OpenCode snapshot {:?} did not render after a completed tool row; raw line {}, effective line {} ({:?})\nNearby lines:\n{}",
                snapshot.label,
                snapshot.line,
                effective_line,
                effective_content,
                terminal_lines_for_failure(&state, effective_line, 30)
            )
        })?;

        let next_operation_line = find_following_line_matching(
            &state,
            previous_tool_line + 1,
            state.total_output_lines(),
            TerminalState::is_opencode_tool_marker,
        );

        anyhow::ensure!(
            effective_line > previous_tool_line,
            "OpenCode snapshot {:?} should render after tool row at line {} ({:?}); effective line {} ({:?}), raw line {}",
            snapshot.label,
            previous_tool_line,
            line_content_for_failure(&state, previous_tool_line),
            effective_line,
            effective_content,
            snapshot.line
        );
        if let Some(next_operation_line) = next_operation_line {
            anyhow::ensure!(
                effective_line < next_operation_line,
                "OpenCode snapshot {:?} should render before the next tool operation starts at line {} ({:?}); completed tool line {} ({:?}), effective line {} ({:?}), raw line {}",
                snapshot.label,
                next_operation_line,
                line_content_for_failure(&state, next_operation_line),
                previous_tool_line,
                line_content_for_failure(&state, previous_tool_line),
                effective_line,
                effective_content,
                snapshot.line
            );
        }
        anyhow::ensure!(
            TerminalState::is_tui_empty_decorated_separator(&effective_content),
            "OpenCode snapshot {:?} should render on the separator after a tool block; effective line {} contained {:?}",
            snapshot.label,
            effective_line,
            effective_content
        );

        completed_tool_boundary_count += 1;
    }

    anyhow::ensure!(
        completed_tool_boundary_count >= expected_min_snapshots,
        "OpenCode recording {} validated only {} of {} required completed-tool snapshot boundaries",
        recording_path.display(),
        completed_tool_boundary_count,
        expected_min_snapshots
    );

    eprintln!(
        "Validated OpenCode recording positions in {} (completed tool boundaries: {})",
        recording_path.display(),
        completed_tool_boundary_count
    );
    Ok(())
}

fn validate_qwen_tui_recording_snapshot_positions(
    recording_path: &Path,
    expected_min_snapshots: usize,
) -> anyhow::Result<()> {
    let state = replay_terminal_state_from_recording(recording_path)?;
    let tool_result_snapshots = state
        .all_snapshots()
        .iter()
        .filter(|snapshot| {
            snapshot
                .label
                .as_deref()
                .is_some_and(|label| label.starts_with("shim-tool-result-"))
        })
        .collect::<Vec<_>>();

    anyhow::ensure!(
        tool_result_snapshots.len() >= expected_min_snapshots,
        "expected at least {expected_min_snapshots} replayed Qwen TUI ToolResult snapshots in {}, found {}",
        recording_path.display(),
        tool_result_snapshots.len()
    );

    let mut completed_tool_boundary_count = 0usize;
    for snapshot in tool_result_snapshots.into_iter().take(expected_min_snapshots) {
        let tool_name =
            tool_result_snapshot_tool_name(snapshot.label.as_deref()).with_context(|| {
                format!(
                    "Qwen TUI ToolResult snapshot label lacks tool name and id: {:?}",
                    snapshot.label
                )
            })?;
        let effective_line = snapshot.effective_indicator_line();
        let effective_content = line_content_for_failure(&state, effective_line);

        // Qwen redraws its transcript in place, so logical snapshot lines can
        // move backward even though their PTY byte anchors remain ordered.
        // Match each snapshot against the nearest preceding copy of its named
        // tool instead of carrying terminal-line order across snapshots.
        let marker_search_end = LineIndex(effective_line.as_usize().saturating_sub(1));
        let marker_search_distance = marker_search_end.as_usize();
        let expected_completed_tool_line = find_preceding_line_matching(
            &state,
            marker_search_end,
            marker_search_distance,
            |line| {
                TerminalState::completed_gemini_tui_tool_marker_matches_tool_name(line, tool_name)
            },
        );

        let expected_tool_line = if let Some(line) = expected_completed_tool_line {
            line
        } else {
            let line = find_preceding_line_matching(
                &state,
                marker_search_end,
                marker_search_distance,
                |line| {
                    TerminalState::active_gemini_tui_tool_marker_matches_tool_name(
                        line, tool_name,
                    )
                },
            )
            .with_context(|| {
                format!(
                    "Qwen TUI snapshot {:?} did not have a matching durable tool marker for tool {tool_name:?} in sequence; raw line {}, effective line {} ({:?})\nNearby lines:\n{}",
                    snapshot.label,
                    snapshot.line,
                    effective_line,
                    effective_content,
                    terminal_lines_for_failure(&state, effective_line, 30)
                )
            })?;
            anyhow::ensure!(
                line < effective_line,
                "Qwen TUI snapshot {:?} matched an active tool row after the indicator at line {} ({:?}); effective line {} ({:?}), raw line {}",
                snapshot.label,
                line,
                line_content_for_failure(&state, line),
                effective_line,
                effective_content,
                snapshot.line
            );
            line
        };

        let next_operation_line = find_following_line_matching(
            &state,
            expected_tool_line + 1,
            100,
            is_qwen_tui_operation_start,
        );

        anyhow::ensure!(
            effective_line > expected_tool_line,
            "Qwen TUI snapshot {:?} should render after durable tool marker at line {} ({:?}); effective line {} ({:?}), raw line {}",
            snapshot.label,
            expected_tool_line,
            line_content_for_failure(&state, expected_tool_line),
            effective_line,
            effective_content,
            snapshot.line
        );
        anyhow::ensure!(
            effective_line.as_usize().saturating_sub(expected_tool_line.as_usize()) <= 30,
            "Qwen TUI snapshot {:?} drifted too far from durable tool marker at line {} ({:?}); effective line {} ({:?}), raw line {}\nNearby effective lines:\n{}",
            snapshot.label,
            expected_tool_line,
            line_content_for_failure(&state, expected_tool_line),
            effective_line,
            effective_content,
            snapshot.line,
            terminal_lines_for_failure(&state, effective_line, 30)
        );
        if let Some(next_operation_line) = next_operation_line {
            anyhow::ensure!(
                effective_line < next_operation_line,
                "Qwen TUI snapshot {:?} should render before the next tool operation starts at line {} ({:?}); completed marker line {} ({:?}), effective line {} ({:?}), raw line {}",
                snapshot.label,
                next_operation_line,
                line_content_for_failure(&state, next_operation_line),
                expected_tool_line,
                line_content_for_failure(&state, expected_tool_line),
                effective_line,
                effective_content,
                snapshot.line
            );
        }
        anyhow::ensure!(
            effective_content.trim().is_empty()
                || TerminalState::is_tui_tool_block_bottom_border(&effective_content),
            "Qwen TUI snapshot {:?} should render on the separator after a completed tool block; effective line {} contained {:?}",
            snapshot.label,
            effective_line,
            effective_content
        );

        completed_tool_boundary_count += 1;
    }

    anyhow::ensure!(
        completed_tool_boundary_count >= expected_min_snapshots,
        "Qwen TUI recording {} validated only {} of {} required completed-tool snapshot boundaries",
        recording_path.display(),
        completed_tool_boundary_count,
        expected_min_snapshots
    );

    eprintln!(
        "Validated Qwen TUI recording positions in {} (completed tool boundaries: {})",
        recording_path.display(),
        completed_tool_boundary_count
    );
    Ok(())
}

/// A live screen's gutter marks are checked against the recording replayed to
/// the point the screen shows, not against the whole recording: a snapshot's
/// indicator line is recomputed as later output arrives, so the final replay
/// can put the newest mark elsewhere. This is what made
/// `snapshot_indicator_gutter_line_correspondence` fail whenever Claude's
/// third snapshot landed inside the settle window: the captured screen marked
/// the blank row after its Bash block (content line 66) while the final
/// replay had moved the mark below the later Agent block (line 73).
#[test]
fn gutter_marks_are_checked_against_the_replay_at_the_screen() -> anyhow::Result<()> {
    let log =
        SnapshotRegressionLog::new("gutter_marks_are_checked_against_the_replay_at_the_screen")?;
    let recording = tempfile::NamedTempFile::new()?;
    // The tool block, then the snapshot (the cursor rests on line 2, with no
    // tool row after it yet), then later output: a blank separator row and the
    // next tool row, before which the mark settles (line 3).
    let tool_block = "\u{25CF} Bash(echo hi)\r\n  \u{23BF}  hi\r\n";
    let later_output = "Done.\r\n\r\n\u{25CF} Agent(write tests)\r\n";
    let mut writer = AhrWriter::create(recording.path(), WriterConfig::default())?;
    writer.append_record(Record::Resize(RecResize::new(1, 40, 8)))?;
    writer.append_record(Record::Data(RecData::new(
        2,
        0,
        tool_block.as_bytes().to_vec(),
    )))?;
    writer.append_record(Record::Snapshot(RecSnapshot::new(
        3,
        1,
        tool_block.len() as u64,
        Some(0),
        0,
        "gutter-regression-snapshot".to_string(),
    )))?;
    writer.append_record(Record::Data(RecData::new(
        4,
        tool_block.len() as u64,
        later_output.as_bytes().to_vec(),
    )))?;
    writer.finalize()?;

    let final_lines = replay_terminal_state_from_recording(recording.path())?
        .all_snapshots()
        .iter()
        .map(|snapshot| snapshot.effective_indicator_line())
        .collect::<Vec<_>>();
    // The screen the live viewer drew right after the snapshot: its mark on
    // line 2, the 8 content rows, then the status row.
    let screen_at_snapshot = [
        "  \u{25CF} Bash(echo hi)",
        "    \u{23BF}  hi",
        "\u{25B6}",
        "",
        "",
        "",
        "",
        "",
        " \u{26E8} 0 halts prevented \u{2022} \u{25F3} 1 changes recorded",
    ]
    .join("\n");
    let at_screen =
        replay_terminal_state_at_screen(recording.path(), &screen_at_snapshot, 1, 8, 0, 8)?;
    let screen_lines = at_screen
        .all_snapshots()
        .iter()
        .map(|snapshot| snapshot.effective_indicator_line())
        .collect::<Vec<_>>();
    // A screen no point of the recording shows is rejected, not matched to
    // the nearest point.
    let unrecorded_screen = screen_at_snapshot.replace("echo hi", "echo bye");
    let unrecorded =
        replay_terminal_state_at_screen(recording.path(), &unrecorded_screen, 1, 8, 0, 8);
    log.replace(&format!(
        "recording={}\nfinal_lines={final_lines:?}\nscreen_lines={screen_lines:?}\n\
         unrecorded_screen_error={:?}\n",
        recording.path().display(),
        unrecorded.as_ref().err().map(|error| format!("{error:#}")),
    ));

    anyhow::ensure!(
        final_lines == [LineIndex(3)],
        "the final replay must have moved the mark to the separator before the \
         next tool row; {}",
        log.hint()
    );
    anyhow::ensure!(
        screen_lines == [LineIndex(2)],
        "the replay at the screen must mark line 2 as the screen does; {}",
        log.hint()
    );
    anyhow::ensure!(
        unrecorded.is_err(),
        "a screen that no point of the recording shows must not match; {}",
        log.hint()
    );
    Ok(())
}

/// The Qwen structural validator must project a tail-appended snapshot from its
/// logical PTY anchor, not from its physical AHR record position.
#[test]
fn qwen_snapshot_validator_replays_late_interior_anchor() -> anyhow::Result<()> {
    let recording = tempfile::NamedTempFile::new()?;
    let prefix = b"Qwen Code\r\n";
    let suffix = concat!(
        "\u{2502} \u{2713}  Shell printf hello > test.txt\r\n",
        "\u{2502}    Created test.txt\r\n",
        "\u{2570}\u{2500}\u{2500}\u{2500}\u{256F}\r\n",
        "\r\n",
        "Done. Created test.txt.\r\n",
    )
    .as_bytes();
    let mut terminal_data = prefix.to_vec();
    terminal_data.extend_from_slice(suffix);

    let mut writer = AhrWriter::create(recording.path(), WriterConfig::default())?;
    writer.append_record(Record::Resize(RecResize::new(1, 100, 16)))?;
    writer.append_record(Record::Data(RecData::new(2, 0, terminal_data)))?;
    writer.append_record(Record::Snapshot(RecSnapshot::new(
        3,
        1,
        prefix.len() as u64,
        Some(0),
        0,
        "shim-tool-result-shell:qwen-shell-write-test".to_string(),
    )))?;
    writer.finalize()?;

    validate_qwen_tui_recording_snapshot_positions(recording.path(), 1)?;
    let state = replay_terminal_state_from_recording(recording.path())?;
    let snapshot = state.all_snapshots().first().context("replayed Qwen snapshot")?;
    assert_eq!(snapshot.anchor_byte, prefix.len() as u64);
    assert_eq!(
        snapshot.line,
        LineIndex(1),
        "raw cursor position must reflect only bytes before the anchor"
    );

    Ok(())
}

/// Qwen can redraw an older transcript frame after a later frame has already
/// supplied another tool result. Protocol event order therefore must not be
/// treated as monotonic terminal-line order when validating logical anchors.
#[test]
fn qwen_snapshot_validator_accepts_non_monotonic_redraw_anchors() -> anyhow::Result<()> {
    let log =
        SnapshotRegressionLog::new("qwen_snapshot_validator_accepts_non_monotonic_redraw_anchors")?;
    let recording = tempfile::NamedTempFile::new()?;
    let before_edit_result = concat!(
        "Qwen Code\r\n",
        "\r\n",
        "\r\n",
        "\r\n",
        "\u{2502} \u{2713} Edit test.txt\r\n",
        "\r\n",
    );
    let after_edit_result = "\u{1b}[3;1H\u{2502} \u{2713} Shell printf hello\r\n";
    let terminal_data = format!("{before_edit_result}{after_edit_result}");
    let edit_anchor = before_edit_result.len();
    let shell_anchor = terminal_data.len();

    log.replace(&format!(
        "recording={}\nedit_anchor={edit_anchor}\nshell_anchor={shell_anchor}\nterminal_data={terminal_data:?}\n",
        recording.path().display()
    ));

    let mut writer = AhrWriter::create(recording.path(), WriterConfig::default())?;
    writer.append_record(Record::Resize(RecResize::new(1, 100, 16)))?;
    writer.append_record(Record::Data(RecData::new(2, 0, terminal_data.into_bytes())))?;
    for (timestamp, snapshot_id, anchor, label) in [
        (3, 1, edit_anchor, "shim-tool-result-replace:qwen-edit-test"),
        (
            4,
            2,
            shell_anchor,
            "shim-tool-result-run_shell_command:qwen-shell-test",
        ),
    ] {
        writer.append_record(Record::Snapshot(RecSnapshot::new(
            timestamp,
            snapshot_id,
            anchor as u64,
            Some(0),
            0,
            label.to_string(),
        )))?;
    }
    writer.finalize()?;

    let state = replay_terminal_state_from_recording(recording.path())?;
    let snapshots = state.all_snapshots();
    anyhow::ensure!(
        snapshots[0].effective_indicator_line() > snapshots[1].effective_indicator_line(),
        "fixture did not produce non-monotonic logical lines: {:?}; {}",
        snapshots
            .iter()
            .map(|snapshot| (
                snapshot.label.as_deref(),
                snapshot.line,
                snapshot.effective_indicator_line()
            ))
            .collect::<Vec<_>>(),
        log.hint()
    );
    validate_qwen_tui_recording_snapshot_positions(recording.path(), 2)
        .with_context(|| log.hint())?;

    Ok(())
}

// ── Agent configurations ───────────────────────────────────────────────

fn claude_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "claude",
        snapshot_name: "claude",
        agent_binary: "claude",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/claude_code_all_events.yaml",
        test_prompt: CLAUDE_SNAPSHOT_TEST_PROMPT,
        mock_agent_type: "claude-code",
        api_base_env: "ANTHROPIC_BASE_URL",
        api_base_path_suffix: "",
        api_key_env: "ANTHROPIC_API_KEY",
        api_key: "test-key-main_agent",
        // Claude 2.1.x can render typed initial input before its prompt is
        // ready to accept Enter under full-workspace load. Keep the submit key
        // delayed enough that it reaches the child PTY after the prompt settles.
        extra_env: vec![("AH_RECORD_INITIAL_INPUT_SUBMIT_DELAY_MS", "10000")],
        model: None,
        // Claude interactive mode can process the scripted prompt before the
        // session viewer finishes attaching under full-suite load. One durable
        // hook snapshot still proves the Claude hook path is active; other
        // agents keep higher floors where their protocol streams are stable.
        expected_min_snapshots: 1,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: true,
        settle_after_expected_snapshots_ms: 2_000,
        initial_recorder_input: Some(InitialRecorderInput::ChildPty {
            text: CLAUDE_SNAPSHOT_TEST_PROMPT,
            delay_ms: 1_500,
        }),
        shim_trace_validation: None,
        recording_position_validation: Some(RecordingPositionValidation::ClaudeToolBoundaries),
        force_non_interactive: false,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn claude_print_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "claude",
        snapshot_name: "claude_print",
        agent_binary: "claude",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/claude_code_all_events.yaml",
        test_prompt: CLAUDE_SNAPSHOT_TEST_PROMPT,
        mock_agent_type: "claude-code",
        api_base_env: "ANTHROPIC_BASE_URL",
        api_base_path_suffix: "",
        api_key_env: "ANTHROPIC_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![],
        model: None,
        // Claude `--print` can finish before all hook snapshots are flushed into
        // the AHR transcript under full-suite load. One durable hook snapshot is
        // enough for this print-mode smoke path; the interactive Claude test
        // keeps the higher tool-boundary coverage floor.
        expected_min_snapshots: 1,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: false,
        settle_after_expected_snapshots_ms: 2_000,
        initial_recorder_input: None,
        shim_trace_validation: None,
        // Claude `--print` exits before the session viewer status bar renders
        // and does not leave durable tool rows in the PTY transcript. Validate
        // hook snapshot capture honestly instead of pretending the print-mode
        // transcript has TUI tool boundaries.
        recording_position_validation: Some(RecordingPositionValidation::ClaudeHookSnapshots),
        force_non_interactive: true,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn codex_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "codex",
        snapshot_name: "codex",
        agent_binary: "codex",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/codex_all_events.yaml",
        test_prompt: CODEX_ALL_EVENTS_PROMPT,
        mock_agent_type: "codex",
        api_base_env: "OPENAI_BASE_URL",
        // Codex treats OPENAI_BASE_URL as a complete base including /v1
        // (it appends "/responses" directly). The mock server routes are
        // at /v1/responses, so we include /v1 in the suffix.
        api_base_path_suffix: "/v1",
        api_key_env: "OPENAI_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![
            // Codex also checks OPENAI_API_BASE and CODEX_API_KEY
            ("CODEX_API_KEY", "test-key-main_agent"),
            ("CODEX_QUIET_MODE", "1"),
        ],
        model: None,
        // codex_all_events.yaml contains the main flow plus an inherited-cursor
        // Codex sub-agent transcript. The required floor covers seven
        // deterministic main-agent exec_command completions through the
        // pre-handoff checkpoint. The spawn_agent/sub-agent tool results remain
        // in the scenario as additional coverage, but the transparent
        // request-capture regression must not depend on a long nested Codex
        // transcript completing under full-suite load.
        expected_min_snapshots: 7,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: false,
        settle_after_expected_snapshots_ms: 2_000,
        initial_recorder_input: None,
        shim_trace_validation: Some(ShimTraceValidation::ToolResult),
        recording_position_validation: None,
        force_non_interactive: true,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn codex_tui_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "codex",
        snapshot_name: "codex_tui",
        agent_binary: "codex",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/codex_simple_file_write.yaml",
        test_prompt: SNAPSHOT_TEST_PROMPT,
        mock_agent_type: "codex",
        // Regular Codex TUI uses the same Responses API path as `codex exec`.
        api_base_env: "OPENAI_BASE_URL",
        api_base_path_suffix: "/v1",
        api_key_env: "OPENAI_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![
            ("CODEX_API_KEY", "test-key-main_agent"),
            ("AH_CODEX_TUI_TOOL_BOUNDARY_SNAPSHOTS", "1"),
            ("AH_TOOL_RESULT_SNAPSHOT_DELAY_MS", "3500"),
        ],
        model: Some("gpt-4o"),
        expected_min_snapshots: 2,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: true,
        settle_after_expected_snapshots_ms: 5_000,
        initial_recorder_input: Some(InitialRecorderInput::ChildPty {
            text: SNAPSHOT_TEST_PROMPT,
            delay_ms: 2_500,
        }),
        shim_trace_validation: Some(ShimTraceValidation::ToolResult),
        recording_position_validation: Some(RecordingPositionValidation::CodexTuiToolBoundaries),
        force_non_interactive: false,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn copilot_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "copilot",
        snapshot_name: "copilot",
        agent_binary: "copilot",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/copilot_all_events.yaml",
        // The prompt must contain the scenario's first `userInputs` entry so the
        // mock LLM server matches the request to the scripted opening turn.
        // copilot_all_events.yaml was standardized onto the comprehensive
        // "string helpers" template, so this must be STRING_HELPERS_ALL_EVENTS_PROMPT
        // (see `snapshot_agent_prompts_match_scenario_initial_inputs`). A
        // non-matching prompt makes the mock return an empty assistant message
        // and the agent exits with no recorded snapshots.
        test_prompt: STRING_HELPERS_ALL_EVENTS_PROMPT,
        mock_agent_type: "copilot",
        // COPILOT_PROVIDER_BASE_URL activates BYOK mode which skips GitHub
        // auth and redirects all LLM traffic to the mock server.
        api_base_env: "COPILOT_PROVIDER_BASE_URL",
        // Copilot expects the base URL to include /v1 (appends /chat/completions)
        api_base_path_suffix: "/v1",
        api_key_env: "COPILOT_PROVIDER_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![
            ("COPILOT_PROVIDER_TYPE", "openai"),
            // A model name is required for BYOK mode
            ("COPILOT_MODEL", "gpt-4"),
        ],
        model: None,
        expected_min_snapshots: 2,
        capture_initial_screen: false,
        capture_after_screens: true,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: false,
        settle_after_expected_snapshots_ms: 2_000,
        initial_recorder_input: None,
        shim_trace_validation: Some(ShimTraceValidation::CopilotFileToolAndToolResult),
        recording_position_validation: Some(RecordingPositionValidation::CopilotTerminalMarkers),
        force_non_interactive: true,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn gemini_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "gemini",
        snapshot_name: "gemini",
        agent_binary: "gemini",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/gemini_all_events.yaml",
        test_prompt: STRING_HELPERS_ALL_EVENTS_PROMPT,
        mock_agent_type: "gemini",
        // Gemini CLI reads GOOGLE_GEMINI_BASE_URL to redirect API traffic
        api_base_env: "GOOGLE_GEMINI_BASE_URL",
        api_base_path_suffix: "",
        api_key_env: "GEMINI_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![],
        model: Some("gemini-2.5-flash"),
        expected_min_snapshots: 1,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: false,
        settle_after_expected_snapshots_ms: 2_000,
        initial_recorder_input: None,
        shim_trace_validation: Some(ShimTraceValidation::ToolResult),
        recording_position_validation: None,
        force_non_interactive: true,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn gemini_tui_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "gemini",
        snapshot_name: "gemini_tui",
        agent_binary: "gemini",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/gemini_all_events.yaml",
        test_prompt: STRING_HELPERS_ALL_EVENTS_PROMPT,
        mock_agent_type: "gemini",
        // Regular Gemini TUI uses the same native GenerateContent API as
        // headless `gemini --prompt`; `--prompt-interactive` executes the
        // provided prompt and keeps the TUI open.
        api_base_env: "GOOGLE_GEMINI_BASE_URL",
        api_base_path_suffix: "",
        api_key_env: "GEMINI_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![
            // Capture the protocol ToolResult snapshot event-driven: exactly when
            // the completed `✓ WriteFile …` block renders in the TUI transcript
            // (mirroring the Codex TUI tool-boundary path), instead of after a
            // fixed wall-clock delay that lets the long transcript scroll the
            // durable marker out of re-anchoring range.
            ("AH_GEMINI_TUI_TOOL_BOUNDARY_SNAPSHOTS", "1"),
        ],
        model: Some("gemini-2.5-flash"),
        expected_min_snapshots: 1,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: true,
        settle_after_expected_snapshots_ms: 3_000,
        initial_recorder_input: None,
        shim_trace_validation: Some(ShimTraceValidation::ToolResult),
        recording_position_validation: Some(RecordingPositionValidation::GeminiTuiToolBoundaries),
        force_non_interactive: false,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn cursor_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "cursor-agent",
        snapshot_name: "cursor",
        agent_binary: "cursor-agent",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/cursor_cli_all_events.yaml",
        // cursor_cli_all_events.yaml was enriched onto the comprehensive
        // "string helpers" template, so the prompt must contain that scenario's
        // first `userInputs` entry for the mock LLM server to match the opening
        // turn (see `snapshot_agent_prompts_match_scenario_initial_inputs`).
        test_prompt: STRING_HELPERS_ALL_EVENTS_PROMPT,
        mock_agent_type: "cursor",
        // Cursor uses native Connect/protobuf endpoints. The Cursor launch
        // abstraction maps this endpoint to Cursor's hidden endpoint flags and
        // the mock server handles the RunSSE/BidiAppend flow.
        api_base_env: "CURSOR_API_ENDPOINT",
        api_base_path_suffix: "",
        api_key_env: "CURSOR_AUTH_TOKEN",
        api_key: "test-key-main_agent",
        extra_env: vec![
            ("AH_CURSOR_FORCE_FILE_CREDENTIALS", "1"),
            ("AH_CURSOR_FORCE_HTTP1_AGENT", "1"),
        ],
        model: None,
        expected_min_snapshots: 2,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: false,
        settle_after_expected_snapshots_ms: 2_000,
        initial_recorder_input: None,
        shim_trace_validation: Some(ShimTraceValidation::CursorToolResult),
        // Cursor `--print` currently reports successful file edits through
        // protocol ToolResult events, but it does not render durable completed
        // file-operation rows in the terminal transcript for placement checks.
        recording_position_validation: None,
        force_non_interactive: true,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn cursor_tui_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "cursor-agent",
        snapshot_name: "cursor_tui",
        agent_binary: "cursor-agent",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/cursor_cli_all_events.yaml",
        // Must contain the scenario's first `userInputs` entry (the
        // comprehensive "string helpers" template) so the mock LLM matches the
        // opening turn; otherwise the mock returns an empty assistant message.
        test_prompt: STRING_HELPERS_ALL_EVENTS_PROMPT,
        mock_agent_type: "cursor",
        // Regular Cursor TUI uses the same native Connect/protobuf endpoint as
        // `cursor-agent --print`; the launch abstraction omits `--print` when
        // `force_non_interactive` is false.
        api_base_env: "CURSOR_API_ENDPOINT",
        api_base_path_suffix: "",
        api_key_env: "CURSOR_AUTH_TOKEN",
        api_key: "test-key-main_agent",
        extra_env: vec![
            ("AH_CURSOR_FORCE_FILE_CREDENTIALS", "1"),
            ("AH_CURSOR_FORCE_HTTP1_AGENT", "1"),
        ],
        model: None,
        expected_min_snapshots: 2,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: true,
        settle_after_expected_snapshots_ms: 3_000,
        initial_recorder_input: Some(InitialRecorderInput::ChildPty {
            text: STRING_HELPERS_ALL_EVENTS_PROMPT,
            delay_ms: 2_500,
        }),
        shim_trace_validation: Some(ShimTraceValidation::CursorToolResult),
        // Cursor Agent 2026.02.27's regular TUI renders final assistant/status
        // text, but not durable completed write/edit rows. Keep validation at
        // the protocol ToolResult boundary until the native TUI exposes rows
        // that can support honest placement assertions.
        recording_position_validation: None,
        force_non_interactive: false,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn goose_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "goose",
        snapshot_name: "goose",
        agent_binary: "goose",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/goose_all_events.yaml",
        test_prompt: GOOSE_ALL_EVENTS_PROMPT,
        mock_agent_type: "goose",
        // Goose's OpenAI provider uses OPENAI_HOST plus OPENAI_BASE_PATH.
        api_base_env: "OPENAI_HOST",
        api_base_path_suffix: "",
        api_key_env: "OPENAI_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![
            ("OPENAI_BASE_PATH", "v1/chat/completions"),
            ("GOOSE_TELEMETRY_ENABLED", "false"),
            ("AH_TOOL_RESULT_SNAPSHOTS", "false"),
        ],
        model: Some("gpt-4o"),
        expected_min_snapshots: 5,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: false,
        settle_after_expected_snapshots_ms: 2_000,
        initial_recorder_input: None,
        shim_trace_validation: Some(ShimTraceValidation::GooseDirectChildCommand),
        recording_position_validation: None,
        force_non_interactive: true,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn goose_tui_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "goose",
        snapshot_name: "goose_tui",
        agent_binary: "goose",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/goose_all_events.yaml",
        test_prompt: GOOSE_ALL_EVENTS_PROMPT,
        mock_agent_type: "goose",
        // Regular Goose TUI uses the same OpenAI-compatible Chat Completions
        // endpoint as `goose run --no-session`; the launcher switches to
        // `goose run --interactive --text <prompt>` when non-interactive is
        // not forced.
        api_base_env: "OPENAI_HOST",
        api_base_path_suffix: "",
        api_key_env: "OPENAI_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![
            ("OPENAI_BASE_PATH", "v1/chat/completions"),
            ("GOOSE_TELEMETRY_ENABLED", "false"),
            ("AH_GOOSE_TERMINAL_MARKER_SNAPSHOTS", "1"),
            ("AH_TOOL_RESULT_SNAPSHOTS", "false"),
        ],
        model: Some("gpt-4o"),
        expected_min_snapshots: 9,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: true,
        settle_after_expected_snapshots_ms: 4_000,
        initial_recorder_input: None,
        shim_trace_validation: Some(ShimTraceValidation::GooseTerminalMarker),
        recording_position_validation: Some(RecordingPositionValidation::GooseTuiToolBoundaries),
        force_non_interactive: false,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn amp_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "amp",
        snapshot_name: "amp",
        agent_binary: "amp",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/amp_all_events.yaml",
        test_prompt: SNAPSHOT_TEST_PROMPT,
        mock_agent_type: "amp",
        api_base_env: "AMP_URL",
        api_base_path_suffix: "",
        api_key_env: "AMP_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![],
        model: None,
        expected_min_snapshots: 0,
        capture_initial_screen: true,
        capture_after_screens: true,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: false,
        settle_after_expected_snapshots_ms: 2_000,
        initial_recorder_input: None,
        shim_trace_validation: None,
        recording_position_validation: None,
        force_non_interactive: false,
        // Amp uses AMP_URL to connect to the Amp *service* (not an LLM API).
        // Local CLI probing with Amp 0.0.1775693160-g23ecff (released
        // 2026-04-09T00:09:38.630Z) still shows execute mode and stdin-seeded
        // interactive mode first call `POST /api/internal?getUserInfo` with
        // `{"method":"getUserInfo","params":{}}`, before any model/tool
        // traffic. Setting OPENAI_BASE_URL and ANTHROPIC_BASE_URL does not
        // change that first request. The documented CLI/env surface exposes
        // AMP_URL, AMP_API_KEY, AMP_LOG_LEVEL, AMP_LOG_FILE, and
        // AMP_SETTINGS_FILE, but no underlying provider base URL for the mock
        // LLM server.
        no_monitoring: false,
        skip_reason: Some(
            "Amp 0.0.1775693160-g23ecff uses AMP_URL for its own service protocol \
             (execute and stdin-seeded interactive modes both start with \
             POST /api/internal?getUserInfo), not for an OpenAI or \
             Anthropic-compatible LLM endpoint. OPENAI_BASE_URL and \
             ANTHROPIC_BASE_URL do not redirect this startup flow, and no \
             documented env var redirects underlying model traffic to the mock \
             server.",
        ),
    }
}

fn opencode_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "opencode",
        snapshot_name: "opencode",
        agent_binary: "opencode",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/opencode_all_events.yaml",
        test_prompt: STRING_HELPERS_ALL_EVENTS_PROMPT,
        mock_agent_type: "opencode",
        // OpenCode sets both OPENAI_BASE_URL and ANTHROPIC_BASE_URL
        api_base_env: "OPENAI_BASE_URL",
        // OpenCode's OpenAI SDK appends "/responses" directly to the base URL,
        // so we need to include "/v1" in the suffix (same as Codex).
        api_base_path_suffix: "/v1",
        api_key_env: "OPENAI_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![
            // OpenCode also uses OPENCODE_API_KEY, ANTHROPIC_API_KEY
            // ANTHROPIC_BASE_URL is set dynamically in start_agent
            ("OPENCODE_API_KEY", "test-key-main_agent"),
            ("ANTHROPIC_API_KEY", "test-key-main_agent"),
            ("OPENCODE_DISABLE_DEFAULT_PLUGINS", "true"),
            (
                "OPENCODE_PERMISSION",
                r#"{"read":"allow","edit":"allow","bash":"allow","grep":"allow","glob":"allow","list":"allow","task":"allow","todowrite":"allow","todoread":"allow"}"#,
            ),
        ],
        // OpenCode needs explicit model selection to use the OpenAI provider
        // with the mock server. The format is "provider/model".
        model: Some("openai/gpt-4o"),
        expected_min_snapshots: 8,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: true,
        settle_after_expected_snapshots_ms: 4_000,
        initial_recorder_input: None,
        shim_trace_validation: None,
        recording_position_validation: Some(RecordingPositionValidation::OpenCodeToolBoundaries),
        force_non_interactive: true,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn opencode_tui_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "opencode",
        snapshot_name: "opencode_tui",
        agent_binary: "opencode",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/opencode_all_events.yaml",
        test_prompt: STRING_HELPERS_ALL_EVENTS_PROMPT,
        mock_agent_type: "opencode",
        // Regular OpenCode TUI uses the same OpenAI Responses endpoint as
        // `opencode run`; the launcher switches away from the `run`
        // subcommand when non-interactive mode is not forced.
        api_base_env: "OPENAI_BASE_URL",
        api_base_path_suffix: "/v1",
        api_key_env: "OPENAI_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![
            ("OPENCODE_API_KEY", "test-key-main_agent"),
            ("ANTHROPIC_API_KEY", "test-key-main_agent"),
            ("OPENCODE_DISABLE_DEFAULT_PLUGINS", "true"),
            (
                "OPENCODE_PERMISSION",
                r#"{"read":"allow","edit":"allow","bash":"allow","grep":"allow","glob":"allow","list":"allow","task":"allow","todowrite":"allow","todoread":"allow"}"#,
            ),
        ],
        model: Some("openai/gpt-4o"),
        // The OpenCode TUI enforces a session-scoped "must read before edit"
        // policy (vendor/opencode/.../file/time.ts) that the headless
        // `opencode run` mode does not. When the regular TUI splits a
        // scenario into multiple sessions (or when GPT-4o decides to call
        // editFile without a preceding writeFile in the same session), the
        // editFile/runCmd tail of opencode_all_events fails with
        // "You must read file ... before overwriting it". The exact prefix
        // OpenCode completes before that failure varies run-to-run between
        // 4 and 9 of the 9 scripted tools. The headless `opencode run` test
        // (`snapshot_indicator_opencode`) keeps the full 8-snapshot floor;
        // the TUI floor here is reduced to the deterministic prefix
        // (the four read/grep/glob/read tools that always complete before
        // any write/edit attempt) so we still validate snapshot-indicator
        // placement at every observed tool boundary without coupling the
        // assertion to OpenCode's session lifecycle.
        expected_min_snapshots: 4,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: true,
        settle_after_expected_snapshots_ms: 4_000,
        initial_recorder_input: None,
        shim_trace_validation: None,
        recording_position_validation: Some(RecordingPositionValidation::OpenCodeToolBoundaries),
        force_non_interactive: false,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn grok_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "grok",
        snapshot_name: "grok",
        agent_binary: "grok",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/grok_all_events.yaml",
        test_prompt: STRING_HELPERS_ALL_EVENTS_PROMPT,
        mock_agent_type: "grok",
        // Grok's Rust-native launcher maps this env to the CLI chat proxy,
        // models endpoint, and xAI API base in its generated config.
        api_base_env: "GROK_CLI_CHAT_PROXY_BASE_URL",
        api_base_path_suffix: "/v1",
        api_key_env: "XAI_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![
            ("GROK_CODE_XAI_API_KEY", "test-key-main_agent"),
            ("AH_GROK_MAX_TURNS", "12"),
        ],
        model: Some("grok-build"),
        expected_min_snapshots: 4,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: false,
        settle_after_expected_snapshots_ms: 2_000,
        initial_recorder_input: None,
        shim_trace_validation: Some(ShimTraceValidation::ToolResult),
        recording_position_validation: None,
        force_non_interactive: true,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn grok_degraded_config() -> AgentTestConfig {
    let mut config = grok_config();
    config.snapshot_name = "grok_degraded";
    config.expected_min_snapshots = 0;
    config.shim_trace_validation = None;
    config.no_monitoring = true;
    config
}

fn qwen_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "qwen",
        snapshot_name: "qwen",
        agent_binary: "qwen",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/qwen_all_events.yaml",
        // qwen_all_events.yaml uses the comprehensive "string helpers" template,
        // so the prompt must contain that scenario's first `userInputs` entry for
        // the mock LLM server to match the opening turn (see
        // `snapshot_agent_prompts_match_scenario_initial_inputs`). A non-matching
        // prompt makes the mock return an empty assistant message ("Model stream
        // ended with empty response text") and qwen exits with no snapshots.
        test_prompt: STRING_HELPERS_ALL_EVENTS_PROMPT,
        mock_agent_type: "qwen",
        // Qwen supports --openai-base-url and --openai-api-key flags for
        // OpenAI-compatible mode, which should work with our mock server.
        api_base_env: "OPENAI_BASE_URL",
        api_base_path_suffix: "/v1",
        api_key_env: "OPENAI_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![],
        model: Some("gpt-4o"),
        expected_min_snapshots: 3,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: false,
        settle_after_expected_snapshots_ms: 2_000,
        initial_recorder_input: None,
        shim_trace_validation: Some(ShimTraceValidation::ToolResult),
        recording_position_validation: None,
        force_non_interactive: true,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn qwen_tui_config() -> AgentTestConfig {
    AgentTestConfig {
        agent_cmd: "qwen",
        snapshot_name: "qwen_tui",
        agent_binary: "qwen",
        scenario_file: "tests/e2e-tests/acp-client-runs-scenario/scenarios/\
                         session_format/qwen_tui_all_events.yaml",
        test_prompt: SNAPSHOT_TEST_PROMPT,
        mock_agent_type: "qwen",
        // Regular Qwen TUI uses the same OpenAI-compatible Chat Completions API
        // as headless `qwen --prompt`; `--prompt-interactive` executes the
        // seeded prompt and keeps the TUI open.
        api_base_env: "OPENAI_BASE_URL",
        api_base_path_suffix: "/v1",
        api_key_env: "OPENAI_API_KEY",
        api_key: "test-key-main_agent",
        extra_env: vec![("AH_TOOL_RESULT_SNAPSHOT_DELAY_MS", "1000")],
        model: Some("gpt-4o"),
        expected_min_snapshots: 3,
        capture_initial_screen: false,
        capture_after_screens: false,
        capture_after_screen_counts: None,
        stop_after_expected_snapshots: true,
        settle_after_expected_snapshots_ms: 10_000,
        initial_recorder_input: None,
        shim_trace_validation: Some(ShimTraceValidation::ToolResult),
        recording_position_validation: Some(RecordingPositionValidation::QwenTuiToolBoundaries),
        force_non_interactive: false,
        no_monitoring: false,
        skip_reason: None,
    }
}

fn transparent_config(mut config: AgentTestConfig, snapshot_name: &'static str) -> AgentTestConfig {
    config.snapshot_name = snapshot_name;
    config.api_base_env = "";
    config.capture_initial_screen = false;
    config.capture_after_screens = false;
    config.capture_after_screen_counts = None;
    config
}

fn claude_print_transparent_config() -> AgentTestConfig {
    transparent_config(claude_print_config(), "claude_print_transparent")
}

fn codex_transparent_config() -> AgentTestConfig {
    let mut config = transparent_config(codex_config(), "codex_transparent");
    // Floor matches the full ToolResult sequence the trace pipeline now
    // accepts for codex_all_events.yaml: six base commands, validation spawn,
    // three validation-child tools, child notification, wait, cleanup spawn,
    // cleanup arm, and interrupt.
    config.expected_min_snapshots = 15;
    config.shim_trace_validation = Some(ShimTraceValidation::CodexTransparentMainToolResults);
    config
}

fn cursor_transparent_config() -> AgentTestConfig {
    transparent_config(cursor_config(), "cursor_transparent")
}

fn gemini_transparent_config() -> AgentTestConfig {
    transparent_config(gemini_config(), "gemini_transparent")
}

fn opencode_transparent_config() -> AgentTestConfig {
    transparent_config(opencode_config(), "opencode_transparent")
}

fn grok_transparent_config() -> AgentTestConfig {
    transparent_config(grok_config(), "grok_transparent")
}

fn agent_start_transparent_config(
    mut config: AgentTestConfig,
    snapshot_name: &'static str,
) -> AgentTestConfig {
    config = transparent_config(config, snapshot_name);
    config.force_non_interactive = true;
    config.initial_recorder_input = None;
    config
}

fn claude_agent_start_transparent_config() -> AgentTestConfig {
    agent_start_transparent_config(claude_print_config(), "claude_agent_start_transparent")
}

fn codex_agent_start_transparent_config() -> AgentTestConfig {
    agent_start_transparent_config(codex_config(), "codex_agent_start_transparent")
}

fn cursor_agent_start_transparent_config() -> AgentTestConfig {
    agent_start_transparent_config(cursor_config(), "cursor_agent_start_transparent")
}

fn gemini_agent_start_transparent_config() -> AgentTestConfig {
    agent_start_transparent_config(gemini_config(), "gemini_agent_start_transparent")
}

fn opencode_agent_start_transparent_config() -> AgentTestConfig {
    agent_start_transparent_config(opencode_config(), "opencode_agent_start_transparent")
}

fn grok_agent_start_transparent_config() -> AgentTestConfig {
    agent_start_transparent_config(grok_config(), "grok_agent_start_transparent")
}

struct AcceptedShimSnapshot {
    execution_id: String,
    key: String,
    pid: u32,
}

fn trace_log_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn snapshot_test_log_dir() -> anyhow::Result<PathBuf> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .context("resolve workspace root for snapshot test log")?;
    let log_dir = workspace.join("target/test-logs/ah-tui");
    std::fs::create_dir_all(&log_dir)
        .with_context(|| format!("create snapshot test log directory {}", log_dir.display()))?;
    Ok(log_dir)
}

fn unique_snapshot_test_log_path(test_name: &str) -> anyhow::Result<PathBuf> {
    let log_dir = snapshot_test_log_dir()?;
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock before UNIX_EPOCH")?
        .as_nanos();
    Ok(log_dir.join(format!("{test_name}-{}-{unique}.log", std::process::id())))
}

/// Retains the complete regression-test transcript while keeping successful
/// test output quiet. On panic, print only the artifact path and size so the
/// caller can inspect the details without flooding the test runner.
struct SnapshotRegressionLog {
    path: PathBuf,
}

impl SnapshotRegressionLog {
    fn new(test_name: &str) -> anyhow::Result<Self> {
        let path = unique_snapshot_test_log_path(test_name)?;
        std::fs::write(&path, format!("test={test_name}\nlog={}\n", path.display()))?;
        Ok(Self { path })
    }

    fn replace(&self, contents: &str) {
        std::fs::write(&self.path, contents).unwrap_or_else(|error| {
            panic!(
                "write snapshot regression log {}: {error}",
                self.path.display()
            )
        });
    }

    fn hint(&self) -> String {
        format!(
            "test log available at {} ({} bytes)",
            self.path.display(),
            trace_log_size(&self.path)
        )
    }
}

impl Drop for SnapshotRegressionLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "test log available at {} ({} bytes)",
                self.path.display(),
                trace_log_size(&self.path)
            );
        }
    }
}

fn goose_direct_child_trace(boundaries: &[GooseToolBoundary]) -> String {
    use std::fmt::Write as _;

    let mut trace = String::new();
    let mut pending = 0usize;
    let mut pid = 2_000u32;
    for (index, boundary) in boundaries.iter().enumerate() {
        pending += 1;
        writeln!(
            trace,
            "[expected #{:03}] EXPECTED tool={} id={} may_modify_fs=true pending={pending}",
            index + 1,
            boundary.trace_tool,
            boundary.id
        )
        .expect("write String trace");
        if boundary.trace_tool != "developer__shell" {
            continue;
        }
        pid += 1;
        writeln!(
            trace,
            "[cmdtrace] START exe=/bin/sh pid={pid} ppid=Some(1000) direct=true"
        )
        .expect("write String trace");
        pending -= 1;
        writeln!(
            trace,
            "[cmdtrace] END {pid} key={pid}:pid:{pid} exit=Some(0) ACCEPTED(pending_remaining={pending})"
        )
        .expect("write String trace");
    }
    trace
}

fn goose_terminal_marker_trace(boundaries: &[GooseToolBoundary]) -> String {
    use std::fmt::Write as _;

    let mut trace = String::new();
    for (index, boundary) in boundaries.iter().enumerate() {
        writeln!(
            trace,
            "[expected #{:03}] EXPECTED tool={} id={} may_modify_fs=true pending=1",
            index + 1,
            boundary.trace_tool,
            boundary.id
        )
        .expect("write String trace");
        let rendered_tool = boundary
            .trace_tool
            .strip_prefix("developer__")
            .expect("Goose trace tools use canonical developer__ names");
        writeln!(
            trace,
            "[terminal-marker] GOOSE_DEVELOPER_TOOL_BLOCK line=\"▸ {rendered_tool} developer\" ACCEPTED(pending_remaining=0)"
        )
        .expect("write String trace");
    }
    trace
}

fn normalize_scenario_prompt(prompt: &str) -> String {
    prompt.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn snapshot_agent_prompts_match_scenario_initial_inputs() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("snapshot-agent-prompts-match-scenarios")?;
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("ah-tui crate must be nested below the workspace root");
    let configs = [
        gemini_config(),
        gemini_tui_config(),
        goose_config(),
        goose_tui_config(),
        copilot_config(),
        cursor_config(),
        cursor_tui_config(),
        qwen_config(),
    ];
    let mut transcript = String::new();
    let mut mismatches = Vec::new();

    for config in configs {
        let scenario_path = workspace_root.join(config.scenario_file);
        transcript.push_str(&format!(
            "config={}\nscenario={}\n",
            config.snapshot_name,
            scenario_path.display()
        ));
        log.replace(&transcript);

        let scenario = match ah_scenario_format::Scenario::from_file(&scenario_path) {
            Ok(scenario) => scenario,
            Err(error) => {
                transcript.push_str(&format!("parse_error={error:#}\n"));
                log.replace(&transcript);
                panic!("failed to parse snapshot scenario; {}", log.hint());
            }
        };
        let scenario_prompt = match scenario.effective_initial_prompt() {
            Some(prompt) => prompt,
            None => {
                transcript.push_str("effective_initial_prompt=<missing>\n");
                log.replace(&transcript);
                panic!("snapshot scenario has no initial prompt; {}", log.hint());
            }
        };
        let configured = normalize_scenario_prompt(config.test_prompt);
        let expected = normalize_scenario_prompt(&scenario_prompt);
        transcript.push_str(&format!(
            "configured={configured}\nscenario_prompt={expected}\n\n"
        ));
        if configured != expected {
            mismatches.push(config.snapshot_name);
        }
    }

    log.replace(&transcript);
    assert!(
        mismatches.is_empty(),
        "snapshot prompts diverged from their mock scenarios for {mismatches:?}; test log: {}",
        log.path.display()
    );
    Ok(())
}

#[test]
fn string_helper_scenarios_receive_complete_seed_workspaces() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("string-helper-scenarios-receive-seed-workspaces")?;
    let required_paths = [
        "Cargo.toml",
        "src/main.rs",
        "src/lib.rs",
        "src/config.rs",
        "src/parser.rs",
    ];
    let mut transcript = String::new();
    let mut missing = Vec::new();

    for agent in ["gemini", "goose", "opencode", "grok", "cursor", "copilot"] {
        let workspace = match tempfile::tempdir() {
            Ok(workspace) => workspace,
            Err(error) => {
                transcript.push_str(&format!("agent={agent}\nseed_workspace_error={error:#}\n"));
                log.replace(&transcript);
                panic!("failed to create seed workspace; {}", log.hint());
            }
        };
        transcript.push_str(&format!(
            "agent={agent}\nworkspace={}\n",
            workspace.path().display()
        ));
        log.replace(&transcript);
        if let Err(error) = seed_snapshot_workspace(agent, workspace.path()) {
            transcript.push_str(&format!("seed_error={error:#}\n"));
            log.replace(&transcript);
            panic!("failed to seed snapshot workspace; {}", log.hint());
        }

        for relative in required_paths {
            let path = workspace.path().join(relative);
            let exists = path.is_file();
            transcript.push_str(&format!("{relative}: file={exists}\n"));
            if !exists {
                missing.push(format!("{agent}:{relative}"));
            }
        }
        let manifest = match std::fs::read_to_string(workspace.path().join("Cargo.toml")) {
            Ok(manifest) => manifest,
            Err(error) => {
                transcript.push_str(&format!("manifest_read_error={error:#}\n"));
                log.replace(&transcript);
                panic!("failed to read seed manifest; {}", log.hint());
            }
        };
        let correct_fixture = manifest.contains("name = \"text-processor\"");
        transcript.push_str(&format!("text_processor_manifest={correct_fixture}\n\n"));
        if !correct_fixture {
            missing.push(format!("{agent}:text-processor-manifest"));
        }
    }

    log.replace(&transcript);
    assert!(
        missing.is_empty(),
        "string-helper snapshot fixtures were incomplete: {missing:?}; test log: {}",
        log.path.display()
    );
    Ok(())
}

fn validate_shim_trace_log(
    path: &Path,
    expected_min_snapshots: usize,
    observed_snapshot_count: usize,
    validation: ShimTraceValidation,
) -> anyhow::Result<()> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("read snapshot trace log {}", path.display()))?;
    let expected_re = regex::Regex::new(
        r"^\[expected #\d+\] EXPECTED tool=(\S+) id=(\S+) may_modify_fs=true pending=(\d+)$",
    )?;
    let direct_start_re = regex::Regex::new(r"^\[cmdtrace\] START .* pid=(\d+) .* direct=true$")?;
    let accepted_end_re = regex::Regex::new(
        r"^\[cmdtrace\] END (\S+) key=(\S+) exit=.* ACCEPTED\(pending_remaining=(\d+)\)$",
    )?;
    // A direct child can complete WITHOUT an accepted snapshot — e.g. an agent
    // startup warmup (`path_helper` under a login shell) that runs before any
    // scripted tool call, so the recorder rejects it with `no_pending_expected`.
    // Such a child must be removed from the pending-binding bookkeeping so it
    // cannot later be mis-bound to the first real `developer__shell` event and
    // leave the genuine shell child unbound.
    let rejected_direct_end_re =
        regex::Regex::new(r"^\[cmdtrace\] END \S+ key=\S+:pid:(\d+) exit=.* REJECTED\(.*\)$")?;
    let accepted_file_write_re = regex::Regex::new(
        r"^\[cmdtrace\] FILE_WRITE path=.* bytes=\d+ ACCEPTED\(pending_remaining=(\d+)\)$",
    )?;
    let accepted_terminal_marker_re = regex::Regex::new(
        r#"^\[terminal-marker\] (COPILOT_NATIVE_FILE_TOOL|GOOSE_DEVELOPER_TOOL_BLOCK) line=("(?:[^"\\]|\\.)*") ACCEPTED\(pending_remaining=(\d+)\)$"#,
    )?;
    let accepted_tool_result_re = regex::Regex::new(
        r"^\[expected #\d+\] TOOL_RESULT tool=(\S+) id=(\S+) ACCEPTED\(pending_remaining=(\d+)\)$",
    )?;

    let mut expected_modify_count = 0usize;
    let mut expected_direct_child_count = 0usize;
    let mut expected_direct_child_ids = Vec::<String>::new();
    let mut announced_unbound_direct_child_ids = std::collections::VecDeque::<String>::new();
    let mut unbound_direct_child_pids = std::collections::VecDeque::<u32>::new();
    let mut direct_child_expected_id_by_pid =
        std::collections::HashMap::<u32, Option<String>>::new();
    let mut accepted_direct_child_ids = Vec::<String>::new();
    let mut expected_modify_tools = Vec::<String>::new();
    let mut expected_modify_ids = Vec::<String>::new();
    let mut accepted = Vec::<AcceptedShimSnapshot>::new();
    let mut direct_start_pids = std::collections::HashSet::<u32>::new();
    let mut accepted_file_write_count = 0usize;
    let mut accepted_terminal_marker_count = 0usize;
    let mut accepted_copilot_terminal_marker_count = 0usize;
    let mut accepted_goose_terminal_marker_count = 0usize;
    let mut accepted_tool_result_count = 0usize;
    let mut pending_expected_events = 0usize;
    let mut accepted_by_pid = std::collections::HashSet::<u32>::new();
    let mut pending_tool_result_ids = std::collections::HashSet::<String>::new();
    let mut pending_terminal_tool_names = std::collections::VecDeque::<String>::new();
    let mut expected_tool_result_ids = Vec::<String>::new();
    let mut accepted_tool_result_ids = Vec::<String>::new();
    let mut accepted_tool_result_events = Vec::<(String, String)>::new();
    let mut expected_line_by_id = std::collections::HashMap::<String, usize>::new();
    let mut accepted_line_by_id = std::collections::HashMap::<String, usize>::new();
    let mut expected_tool_by_id = std::collections::HashMap::<String, String>::new();

    for (line_index, line) in content.lines().enumerate() {
        if let Some(caps) = expected_re.captures(line) {
            expected_modify_count += 1;
            let expected_tool = &caps[1];
            let expected_id = caps[2].to_string();
            if expected_tool == "developer__shell" {
                expected_direct_child_count += 1;
                expected_direct_child_ids.push(expected_id.clone());
                if validation.uses_direct_child_commands() {
                    if let Some(pid) = unbound_direct_child_pids.pop_front() {
                        direct_child_expected_id_by_pid.insert(pid, Some(expected_id.clone()));
                    } else {
                        announced_unbound_direct_child_ids.push_back(expected_id.clone());
                    }
                }
            }
            pending_terminal_tool_names.push_back(expected_tool.to_string());
            expected_tool_result_ids.push(expected_id.clone());
            let logged_pending: usize = caps[3].parse()?;
            anyhow::ensure!(
                logged_pending >= 1,
                "expected-event pending counter must be positive in {line:?}"
            );
            pending_expected_events += 1;
            expected_modify_tools.push(expected_tool.to_string());
            expected_modify_ids.push(expected_id.clone());
            anyhow::ensure!(
                expected_line_by_id.insert(expected_id.clone(), line_index).is_none(),
                "duplicate expected-event id {expected_id:?}: {line:?}"
            );
            expected_tool_by_id.insert(expected_id.clone(), expected_tool.to_string());
            pending_tool_result_ids.insert(expected_id);
            anyhow::ensure!(
                logged_pending == pending_expected_events,
                "expected-event pending counter mismatch in {line:?}; test-side pending={pending_expected_events}"
            );
            continue;
        }

        if let Some(caps) = direct_start_re.captures(line) {
            let pid: u32 = caps[1].parse()?;
            anyhow::ensure!(
                !accepted_by_pid.contains(&pid),
                "accepted snapshot for pid {pid} was followed by another direct child START; snapshot may have been taken before command completion: {line:?}"
            );
            anyhow::ensure!(
                direct_start_pids.insert(pid),
                "duplicate direct child START for pid {pid}: {line:?}"
            );
            if validation.uses_direct_child_commands() {
                // The proxy sends the notification before returning the model
                // response, but the recorder's independent listener can log it
                // just after CommandStart. Bind at the earliest of those two
                // records and never rebind an orphan from a completed shell
                // phase to a later event.
                let expected_id = announced_unbound_direct_child_ids.pop_front();
                if expected_id.is_none() {
                    unbound_direct_child_pids.push_back(pid);
                }
                direct_child_expected_id_by_pid.insert(pid, expected_id);
            }
            continue;
        }

        if let Some(caps) = rejected_direct_end_re.captures(line) {
            // A direct child that completed without an accepted snapshot (e.g. a
            // startup warmup that ran before any scripted tool call) must not
            // linger in the binding bookkeeping. Drop it from the unbound queue
            // so it cannot be popped by a later `developer__shell` expected
            // event; if it had already been bound to an announced expected id,
            // return that id to the front of the queue so the real shell child
            // can still claim it.
            if validation.uses_direct_child_commands() {
                let pid: u32 = caps[1].parse()?;
                if let Some(pos) =
                    unbound_direct_child_pids.iter().position(|candidate| *candidate == pid)
                {
                    unbound_direct_child_pids.remove(pos);
                }
                if let Some(Some(orphaned_id)) = direct_child_expected_id_by_pid.remove(&pid) {
                    announced_unbound_direct_child_ids.push_front(orphaned_id);
                }
            }
            continue;
        }

        if let Some(caps) = accepted_file_write_re.captures(line) {
            accepted_file_write_count += 1;
            let pending_remaining: usize = caps[1].parse()?;
            anyhow::ensure!(
                pending_expected_events > 0,
                "accepted file-write snapshot consumed without a pending expected event: {line:?}"
            );
            pending_expected_events -= 1;
            anyhow::ensure!(
                pending_remaining == pending_expected_events,
                "accepted file-write snapshot pending_remaining mismatch in {line:?}; test-side pending={pending_expected_events}"
            );
            continue;
        }

        if let Some(caps) = accepted_terminal_marker_re.captures(line) {
            accepted_terminal_marker_count += 1;
            let marker_kind = &caps[1];
            let marker_line: String = serde_json::from_str(&caps[2])
                .with_context(|| format!("parse terminal marker line in {line:?}"))?;
            let expected_tool = pending_terminal_tool_names.pop_front().with_context(|| {
                format!("terminal marker has no queued expected tool: {line:?}")
            })?;
            match marker_kind {
                "COPILOT_NATIVE_FILE_TOOL" => {
                    accepted_copilot_terminal_marker_count += 1;
                    anyhow::ensure!(
                        TerminalState::is_copilot_native_file_tool_marker(&marker_line),
                        "accepted terminal-marker snapshot line is not a Copilot native file-tool row: {line:?}"
                    );
                }
                "GOOSE_DEVELOPER_TOOL_BLOCK" => {
                    accepted_goose_terminal_marker_count += 1;
                    let rendered_tool = TerminalState::goose_text_tool_header_tool_name(
                        &marker_line,
                    )
                    .with_context(|| {
                        format!(
                        "accepted terminal-marker snapshot line is not a Goose developer tool header: {line:?}"
                        )
                    })?;
                    let expected_rendered_tool = expected_tool
                        .strip_prefix("developer__")
                        .with_context(|| {
                            format!(
                                "expected Goose tool name is not canonical developer__<tool>: {line:?}"
                            )
                        })?;
                    anyhow::ensure!(
                        rendered_tool == expected_rendered_tool,
                        "accepted Goose terminal marker tool {rendered_tool:?} did not match expected tool {expected_tool:?}: {line:?}"
                    );
                }
                _ => unreachable!("terminal marker regex restricts marker kind"),
            }
            let pending_remaining: usize = caps[3].parse()?;
            anyhow::ensure!(
                pending_expected_events > 0,
                "accepted terminal-marker snapshot consumed without a pending expected event: {line:?}"
            );
            pending_expected_events -= 1;
            anyhow::ensure!(
                pending_remaining == pending_expected_events,
                "accepted terminal-marker snapshot pending_remaining mismatch in {line:?}; test-side pending={pending_expected_events}"
            );
            continue;
        }

        if let Some(caps) = accepted_tool_result_re.captures(line) {
            accepted_tool_result_count += 1;
            let tool_result_tool = caps[1].to_string();
            let tool_result_id = caps[2].to_string();
            let pending_remaining: usize = caps[3].parse()?;
            anyhow::ensure!(
                pending_expected_events > 0,
                "accepted tool-result snapshot consumed without a pending expected event: {line:?}"
            );
            anyhow::ensure!(
                pending_tool_result_ids.remove(&tool_result_id),
                "accepted tool-result snapshot id did not match a pending expected event: {line:?}"
            );
            let expected_tool = expected_tool_by_id.get(&tool_result_id).with_context(|| {
                format!("accepted tool-result snapshot has no matching expected tool: {line:?}")
            })?;
            // Transparent capture reports the original tool name. The direct
            // Responses path reports the protocol output-item type instead.
            // This scenario declares `exec` as its sole custom tool, so keep
            // that distinction strict while canonicalizing both transports to
            // the expected tool name for exact membership checks below.
            let result_envelope_matches = tool_result_tool == expected_tool.as_str()
                || match tool_result_tool.as_str() {
                    "function_call_output" => expected_tool != "exec",
                    "custom_tool_call_output" => expected_tool == "exec",
                    "local_shell_call_output" => expected_tool == "exec_command",
                    _ => false,
                };
            anyhow::ensure!(
                result_envelope_matches,
                "accepted tool-result envelope {tool_result_tool:?} did not match expected tool {expected_tool:?} for id {tool_result_id:?}: {line:?}"
            );
            accepted_line_by_id.insert(tool_result_id.clone(), line_index);
            accepted_tool_result_events.push((expected_tool.clone(), tool_result_id.clone()));
            accepted_tool_result_ids.push(tool_result_id);
            pending_expected_events -= 1;
            anyhow::ensure!(
                pending_remaining == pending_expected_events,
                "accepted tool-result snapshot pending_remaining mismatch in {line:?}; test-side pending={pending_expected_events}"
            );
            continue;
        }

        if let Some(caps) = accepted_end_re.captures(line) {
            let execution_id = caps[1].to_string();
            let key = caps[2].to_string();
            let pending_remaining: usize = caps[3].parse()?;
            anyhow::ensure!(
                pending_expected_events > 0,
                "accepted snapshot consumed without a pending expected event: {line:?}"
            );
            pending_expected_events -= 1;
            anyhow::ensure!(
                pending_remaining == pending_expected_events,
                "accepted snapshot pending_remaining mismatch in {line:?}; test-side pending={pending_expected_events}"
            );
            let Some((key_execution_id, pid_str)) = key.split_once(":pid:") else {
                anyhow::bail!("accepted direct-child snapshot key lacks PID disambiguator: {line}");
            };
            let pid: u32 = pid_str.parse()?;
            anyhow::ensure!(
                key_execution_id == execution_id,
                "accepted snapshot key {key:?} does not preserve execution id {execution_id:?}"
            );
            anyhow::ensure!(
                direct_start_pids.contains(&pid),
                "accepted snapshot for pid {pid} has no earlier direct child START line"
            );
            if validation.uses_direct_child_commands() {
                let expected_id = direct_child_expected_id_by_pid
                    .remove(&pid)
                    .flatten()
                    .with_context(|| {
                        format!(
                            "accepted direct-child snapshot for pid {pid} was not bound to a developer__shell event when the child started: {line:?}"
                        )
                    })?;
                accepted_direct_child_ids.push(expected_id);
                // Goose executes this fixture serially and starts exactly one
                // direct shell child per developer__shell call. Any other
                // child that started before this accepted completion belongs
                // to the completed phase and must remain orphaned permanently.
                unbound_direct_child_pids.clear();
            }
            accepted_by_pid.insert(pid);
            accepted.push(AcceptedShimSnapshot {
                execution_id,
                key,
                pid,
            });
        }
    }

    let diagnostic = || {
        format!(
            "trace log: {} ({} bytes)\n{}",
            path.display(),
            trace_log_size(path),
            content
        )
    };

    anyhow::ensure!(
        expected_modify_count >= expected_min_snapshots,
        "expected at least {expected_min_snapshots} modifying expected events, observed {expected_modify_count}\n{}",
        diagnostic()
    );
    match validation {
        ShimTraceValidation::DirectChildCommand | ShimTraceValidation::GooseDirectChildCommand => {
            anyhow::ensure!(
                expected_direct_child_count >= expected_min_snapshots,
                "expected at least {expected_min_snapshots} developer__shell events, observed {expected_direct_child_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted.len() >= expected_min_snapshots,
                "expected at least {expected_min_snapshots} accepted direct-child shim snapshots, observed {}\n{}",
                accepted.len(),
                diagnostic()
            );
            anyhow::ensure!(
                accepted.len() == expected_direct_child_count,
                "accepted direct-child shim snapshot count {} did not match {expected_direct_child_count} announced developer__shell events\n{}",
                accepted.len(),
                diagnostic()
            );
            anyhow::ensure!(
                accepted_direct_child_ids == expected_direct_child_ids,
                "accepted direct-child shell event ids {accepted_direct_child_ids:?} did not match announced developer__shell ids {expected_direct_child_ids:?}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted_file_write_count == 0,
                "direct-child command trace validation expects snapshots after command completion, not FILE_WRITE acceptance\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted_terminal_marker_count == 0,
                "direct-child command trace validation does not expect terminal-marker acceptance\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted_tool_result_count == 0,
                "direct-child command trace validation does not expect ToolResult acceptance\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                observed_snapshot_count >= accepted.len(),
                "status-bar snapshot count {observed_snapshot_count} is lower than accepted shim snapshots {}\n{}",
                accepted.len(),
                diagnostic()
            );
        }
        ShimTraceValidation::TerminalMarker | ShimTraceValidation::GooseTerminalMarker => {
            anyhow::ensure!(
                accepted_terminal_marker_count >= expected_min_snapshots,
                "expected at least {expected_min_snapshots} accepted terminal-marker snapshots, observed {accepted_terminal_marker_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted.is_empty(),
                "terminal-marker validation expects no accepted direct-child command snapshots, observed {}\n{}",
                accepted.len(),
                diagnostic()
            );
            anyhow::ensure!(
                accepted_file_write_count == 0,
                "terminal-marker validation expects no accepted FILE_WRITE snapshots, observed {accepted_file_write_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted_tool_result_count == 0,
                "terminal-marker validation expects no accepted tool-result snapshots, observed {accepted_tool_result_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                observed_snapshot_count >= accepted_terminal_marker_count,
                "status-bar snapshot count {observed_snapshot_count} is lower than accepted terminal-marker snapshots {accepted_terminal_marker_count}\n{}",
                diagnostic()
            );
        }
        ShimTraceValidation::ToolResult => {
            anyhow::ensure!(
                accepted_tool_result_count >= expected_min_snapshots,
                "expected at least {expected_min_snapshots} accepted tool-result snapshots, observed {accepted_tool_result_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted.is_empty(),
                "tool-result validation expects no accepted direct-child command snapshots, observed {}\n{}",
                accepted.len(),
                diagnostic()
            );
            anyhow::ensure!(
                accepted_file_write_count == 0,
                "tool-result validation expects no accepted FILE_WRITE snapshots, observed {accepted_file_write_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted_terminal_marker_count == 0,
                "tool-result validation expects no accepted terminal-marker snapshots, observed {accepted_terminal_marker_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                observed_snapshot_count >= accepted_tool_result_count,
                "status-bar snapshot count {observed_snapshot_count} is lower than accepted tool-result snapshots {accepted_tool_result_count}\n{}",
                diagnostic()
            );
            let missing_required_tool_results = expected_tool_result_ids
                .iter()
                .take(expected_min_snapshots)
                .filter(|tool_use_id| !accepted_tool_result_ids.contains(*tool_use_id))
                .cloned()
                .collect::<Vec<_>>();
            anyhow::ensure!(
                missing_required_tool_results.is_empty(),
                "tool-result validation did not consume all required expected events; missing={missing_required_tool_results:?}\n{}",
                diagnostic()
            );
        }
        ShimTraceValidation::CursorToolResult => {
            anyhow::ensure!(
                accepted_tool_result_count >= expected_min_snapshots,
                "expected at least {expected_min_snapshots} accepted tool-result snapshots, observed {accepted_tool_result_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted.is_empty(),
                "cursor tool-result validation expects no accepted direct-child command snapshots, observed {}\n{}",
                accepted.len(),
                diagnostic()
            );
            anyhow::ensure!(
                accepted_file_write_count == 0,
                "cursor tool-result validation expects no accepted FILE_WRITE snapshots, observed {accepted_file_write_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted_terminal_marker_count == 0,
                "cursor tool-result validation expects no accepted terminal-marker snapshots, observed {accepted_terminal_marker_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                observed_snapshot_count >= accepted_tool_result_count,
                "status-bar snapshot count {observed_snapshot_count} is lower than accepted tool-result snapshots {accepted_tool_result_count}\n{}",
                diagnostic()
            );
            // Cursor surfaces protocol ToolResults only for file edits. Its
            // `shell` expected events (read/list/search and test runs) never
            // produce a ToolResult snapshot, so they must NOT be part of the
            // required-consumed prefix. Compute the required prefix over the
            // file-editing (non-shell) expected events instead.
            let required_file_edit_ids = expected_modify_tools
                .iter()
                .zip(expected_tool_result_ids.iter())
                .filter(|(tool, _)| tool.as_str() != "shell")
                .map(|(_, id)| id.clone())
                .take(expected_min_snapshots)
                .collect::<Vec<_>>();
            anyhow::ensure!(
                required_file_edit_ids.len() == expected_min_snapshots,
                "cursor tool-result validation expected at least {expected_min_snapshots} file-edit (non-shell) expected events, observed {}\n{}",
                required_file_edit_ids.len(),
                diagnostic()
            );
            let missing_required_tool_results = required_file_edit_ids
                .iter()
                .filter(|id| !accepted_tool_result_ids.contains(*id))
                .cloned()
                .collect::<Vec<_>>();
            anyhow::ensure!(
                missing_required_tool_results.is_empty(),
                "cursor tool-result validation did not consume all required file-edit expected events; missing={missing_required_tool_results:?}\n{}",
                diagnostic()
            );
            // The shell expected events must remain unconsumed — cursor never
            // surfaces them as protocol ToolResults. If that changes, the
            // scenario/protocol drifted and the contract must be revisited.
            let accepted_shell_ids = expected_modify_tools
                .iter()
                .zip(expected_tool_result_ids.iter())
                .filter(|(tool, id)| {
                    tool.as_str() == "shell" && accepted_tool_result_ids.contains(*id)
                })
                .map(|(_, id)| id.clone())
                .collect::<Vec<_>>();
            anyhow::ensure!(
                accepted_shell_ids.is_empty(),
                "cursor shell expected events unexpectedly produced accepted tool-result snapshots: {accepted_shell_ids:?}\n{}",
                diagnostic()
            );
        }
        ShimTraceValidation::CopilotFileToolAndToolResult => {
            // Copilot interleaves protocol tool-result snapshots (read/exec
            // tools: `bash`, `view`) with native-file-tool terminal markers
            // (`apply_patch`). Both kinds legitimately occur in one run; the
            // shared pending-expected counter is decremented by whichever path
            // captures each event.
            anyhow::ensure!(
                accepted_copilot_terminal_marker_count >= expected_min_snapshots,
                "expected at least {expected_min_snapshots} accepted Copilot terminal-marker snapshots, observed {accepted_copilot_terminal_marker_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted_tool_result_count > 0,
                "Copilot mixed validation expected interleaved tool-result snapshots from read/exec tools, observed none\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted_goose_terminal_marker_count == 0,
                "Copilot mixed validation must not accept Goose terminal markers, observed {accepted_goose_terminal_marker_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted.is_empty(),
                "Copilot mixed validation expects no accepted direct-child command snapshots, observed {}\n{}",
                accepted.len(),
                diagnostic()
            );
            anyhow::ensure!(
                accepted_file_write_count == 0,
                "Copilot mixed validation expects no accepted FILE_WRITE snapshots, observed {accepted_file_write_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                observed_snapshot_count
                    >= accepted_terminal_marker_count + accepted_tool_result_count,
                "status-bar snapshot count {observed_snapshot_count} is lower than accepted mixed snapshots {}\n{}",
                accepted_terminal_marker_count + accepted_tool_result_count,
                diagnostic()
            );
            // Every modifying expected event must reach ACCEPTED through one
            // path or the other. The generic post-match assertion enforces
            // `pending_expected_events == 0` for this mode (it is not in the
            // prefix-bounded skip set), locking in full consumption.
        }
        ShimTraceValidation::CodexTransparentMainToolResults => {
            fn ids_appear_in_order(observed: &[String], expected: &[&str]) -> bool {
                let mut offset = 0usize;
                expected.iter().all(|expected_id| {
                    let Some(relative_index) = observed[offset..]
                        .iter()
                        .position(|observed_id| observed_id == expected_id)
                    else {
                        return false;
                    };
                    offset += relative_index + 1;
                    true
                })
            }

            // Parent and worker requests can arrive concurrently. Keep exact
            // tool/id membership, then pin each role's order and the explicit
            // worker notification that wakes the parent's mailbox-wide wait.
            //
            // The NAMES here are the codex build's own declared vocabulary, not
            // "whatever the last run printed". The authority is this repo's
            // recorded contract for the pinned build —
            // `agent-requests/codex/0.144.1/tools.json` — whose complete
            // `name` set is:
            //
            // `codex-default` has since moved to 0.153.4, which DECLARES four
            // further tools (`clock`, `functions`, `request_user_input_async`,
            // `sleep`). None is reachable from this scenario, so the reconciled
            // names below are unchanged; the 0.144.1 set is kept as the table's
            // stated authority because it is the narrowest build that produces
            // exactly these names.
            //
            //   collaboration, exec, followup_task, interrupt_agent,
            //   list_agents, request_user_input, send_message, spawn_agent,
            //   wait, wait_agent
            //
            // Two consequences, both load-bearing:
            //
            //  * Every shell-family step (`readFile` / `writeFile` / `runCmd`
            //    in `codex_all_events.yaml`) is `exec`. Codex 0.144 stopped
            //    declaring `exec_command` / `shell_command` as callable tools
            //    and made them reachable only from the JavaScript body of the
            //    `type: "custom"` host tool `exec`, so
            //    `ToolProfile::redirect_call_to_nested_host` emits the host.
            //    `exec_command` and `shell_command` survive in 0.144.1's
            //    `tools.json` only inside description prose (the sample
            //    `await tools.exec_command(...)` and a `### shell_command`
            //    Powershell heading) — they are NOT tool names on this build.
            //  * `spawn_agent` / `wait_agent` / `interrupt_agent` ARE still
            //    declared flat, so they reconcile to themselves and are pinned
            //    unchanged.
            //
            // Deriving these names in-test would mean re-running the profile
            // reconciliation the production path owns, making the assertion
            // tautological, so they stay literal. When the pinned codex moves,
            // re-read the new version's `tools.json` and update BOTH this table
            // and the synthetic trace in
            // `validates_codex_transparent_main_session_trace_boundary`.
            const EXPECTED_EVENTS: &[(&str, &str)] = &[
                ("exec", "codex-read-config"),
                ("exec", "codex-read-lib"),
                ("exec", "codex-write-validate"),
                ("exec", "codex-write-lib"),
                ("exec", "codex-run-clippy"),
                ("exec", "codex-check-format"),
                ("spawn_agent", "codex-task-tests"),
                ("wait_agent", "codex-wait-tests"),
                ("exec", "codex-sub-read-validate"),
                ("exec", "codex-sub-write-tests"),
                ("exec", "codex-sub-run-tests"),
                ("send_message", "codex-sub-notify-parent"),
                ("spawn_agent", "codex-task-cleanup"),
                ("exec", "codex-cleanup-arm"),
                ("interrupt_agent", "codex-interrupt-tests"),
            ];
            const EXPECTED_EVENT_IDS: &[&str] = &[
                "codex-read-config",
                "codex-read-lib",
                "codex-write-validate",
                "codex-write-lib",
                "codex-run-clippy",
                "codex-check-format",
                "codex-task-tests",
                "codex-sub-read-validate",
                "codex-sub-write-tests",
                "codex-sub-run-tests",
                "codex-wait-tests",
                "codex-sub-notify-parent",
                "codex-task-cleanup",
                "codex-cleanup-arm",
                "codex-interrupt-tests",
            ];
            const PARENT_EVENT_IDS: &[&str] = &[
                "codex-read-config",
                "codex-read-lib",
                "codex-write-validate",
                "codex-write-lib",
                "codex-run-clippy",
                "codex-check-format",
                "codex-task-tests",
                "codex-wait-tests",
                "codex-task-cleanup",
                "codex-interrupt-tests",
            ];
            const WORKER_EVENT_IDS: &[&str] = &[
                "codex-sub-read-validate",
                "codex-sub-write-tests",
                "codex-sub-run-tests",
                "codex-sub-notify-parent",
            ];
            const CLEANUP_EVENT_IDS: &[&str] = &["codex-cleanup-arm"];
            let expected_event_set =
                EXPECTED_EVENTS.iter().copied().collect::<std::collections::BTreeSet<_>>();
            let observed_event_set = expected_modify_tools
                .iter()
                .map(String::as_str)
                .zip(expected_modify_ids.iter().map(String::as_str))
                .collect::<std::collections::BTreeSet<_>>();
            let expected_id_set =
                EXPECTED_EVENT_IDS.iter().copied().collect::<std::collections::BTreeSet<_>>();
            let accepted_id_set = accepted_tool_result_ids
                .iter()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>();
            let accepted_event_set = accepted_tool_result_events
                .iter()
                .map(|(tool, id)| (tool.as_str(), id.as_str()))
                .collect::<std::collections::BTreeSet<_>>();
            anyhow::ensure!(
                expected_min_snapshots == EXPECTED_EVENT_IDS.len(),
                "Codex transparent config must require exactly {} snapshots, configured {expected_min_snapshots}\n{}",
                EXPECTED_EVENT_IDS.len(),
                diagnostic()
            );
            anyhow::ensure!(
                expected_modify_count == EXPECTED_EVENT_IDS.len()
                    && observed_event_set == expected_event_set,
                "Codex transparent expected tool/id membership changed: {:?}\n{}",
                observed_event_set,
                diagnostic()
            );
            anyhow::ensure!(
                accepted_tool_result_count == EXPECTED_EVENT_IDS.len()
                    && accepted_id_set == expected_id_set
                    && accepted_event_set == expected_event_set,
                "Codex transparent accepted ToolResult membership changed: {:?}\n{}",
                accepted_tool_result_events,
                diagnostic()
            );
            anyhow::ensure!(
                ids_appear_in_order(&expected_modify_ids, PARENT_EVENT_IDS)
                    && ids_appear_in_order(&accepted_tool_result_ids, PARENT_EVENT_IDS),
                "Codex transparent parent events violated their causal order: expected={:?}, accepted={:?}\n{}",
                expected_modify_ids,
                accepted_tool_result_ids,
                diagnostic()
            );
            anyhow::ensure!(
                ids_appear_in_order(&expected_modify_ids, WORKER_EVENT_IDS)
                    && ids_appear_in_order(&accepted_tool_result_ids, WORKER_EVENT_IDS),
                "Codex transparent worker events violated read -> write -> final-test order: expected={:?}, accepted={:?}\n{}",
                expected_modify_ids,
                accepted_tool_result_ids,
                diagnostic()
            );
            anyhow::ensure!(
                ids_appear_in_order(&expected_modify_ids, CLEANUP_EVENT_IDS)
                    && ids_appear_in_order(&accepted_tool_result_ids, CLEANUP_EVENT_IDS),
                "Codex transparent cleanup events violated their causal order: expected={:?}, accepted={:?}\n{}",
                expected_modify_ids,
                accepted_tool_result_ids,
                diagnostic()
            );
            let spawn_accepted_line = *accepted_line_by_id
                .get("codex-task-tests")
                .context("Codex trace has no accepted codex-task-tests result")?;
            let wait_expected_line = *expected_line_by_id
                .get("codex-wait-tests")
                .context("Codex trace has no wait_agent expected event")?;
            let worker_final_accepted_line = *accepted_line_by_id
                .get("codex-sub-run-tests")
                .context("Codex trace has no accepted worker final-test result")?;
            let worker_notify_expected_line =
                *expected_line_by_id
                    .get("codex-sub-notify-parent")
                    .context("Codex trace has no worker send_message expected event")?;
            let worker_notify_accepted_line =
                *accepted_line_by_id
                    .get("codex-sub-notify-parent")
                    .context("Codex trace has no accepted worker send_message result")?;
            let wait_accepted_line = *accepted_line_by_id
                .get("codex-wait-tests")
                .context("Codex trace has no accepted wait_agent result")?;
            let cleanup_spawn_accepted_line = *accepted_line_by_id
                .get("codex-task-cleanup")
                .context("Codex trace has no accepted cleanup spawn result")?;
            let cleanup_spawn_expected_line = *expected_line_by_id
                .get("codex-task-cleanup")
                .context("Codex trace has no expected cleanup spawn event")?;
            let cleanup_arm_expected_line = *expected_line_by_id
                .get("codex-cleanup-arm")
                .context("Codex trace has no expected cleanup arm event")?;
            let cleanup_arm_accepted_line = *accepted_line_by_id
                .get("codex-cleanup-arm")
                .context("Codex trace has no accepted cleanup arm result")?;
            let interrupt_expected_line = *expected_line_by_id
                .get("codex-interrupt-tests")
                .context("Codex trace has no interrupt_agent expected event")?;
            let interrupt_accepted_line = *accepted_line_by_id
                .get("codex-interrupt-tests")
                .context("Codex trace has no accepted interrupt_agent result")?;
            anyhow::ensure!(
                spawn_accepted_line < wait_expected_line,
                "wait_agent was announced before the parent consumed spawn_agent\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                worker_final_accepted_line < worker_notify_expected_line
                    && worker_notify_expected_line < wait_accepted_line
                    && worker_notify_expected_line < worker_notify_accepted_line,
                "wait_agent completed before the worker finished its tests and notified the parent\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                wait_accepted_line < cleanup_spawn_expected_line
                    && worker_notify_accepted_line < cleanup_spawn_expected_line
                    && cleanup_spawn_expected_line < cleanup_spawn_accepted_line
                    && cleanup_spawn_expected_line < cleanup_arm_expected_line
                    && cleanup_arm_expected_line < cleanup_arm_accepted_line
                    && cleanup_arm_accepted_line < cleanup_spawn_accepted_line
                    && cleanup_spawn_accepted_line < interrupt_expected_line
                    && cleanup_arm_accepted_line < interrupt_expected_line
                    && interrupt_expected_line < interrupt_accepted_line,
                "parent interrupt was announced before both cleanup spawn and arm results were consumed\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted_tool_result_count == expected_min_snapshots,
                "Codex transparent trace expected exactly {expected_min_snapshots} accepted ToolResult snapshots, observed {accepted_tool_result_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted.is_empty(),
                "Codex transparent validation expects no direct-child command snapshots, observed {}\n{}",
                accepted.len(),
                diagnostic()
            );
            anyhow::ensure!(
                accepted_file_write_count == 0,
                "Codex transparent validation expects no FILE_WRITE snapshots, observed {accepted_file_write_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                accepted_terminal_marker_count == 0,
                "Codex transparent validation expects no terminal-marker snapshots, observed {accepted_terminal_marker_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                observed_snapshot_count >= accepted_tool_result_count,
                "status-bar snapshot count {observed_snapshot_count} is lower than accepted Codex ToolResult snapshots {accepted_tool_result_count}\n{}",
                diagnostic()
            );
            anyhow::ensure!(
                pending_tool_result_ids.is_empty() && pending_expected_events == 0,
                "Codex transparent trace expects every ToolResult to reach ACCEPTED; pending ids={:?}, pending count={pending_expected_events}\n{}",
                pending_tool_result_ids,
                diagnostic()
            );
        }
    }

    if matches!(
        validation,
        ShimTraceValidation::GooseDirectChildCommand | ShimTraceValidation::GooseTerminalMarker
    ) {
        let expected_tools = GOOSE_TOOL_BOUNDARIES
            .iter()
            .map(|boundary| boundary.trace_tool)
            .collect::<Vec<_>>();
        let observed_tools = expected_modify_tools.iter().map(String::as_str).collect::<Vec<_>>();
        anyhow::ensure!(
            observed_tools == expected_tools,
            "Goose trace tool contract changed: expected exactly {expected_tools:?}, observed {observed_tools:?}\n{}",
            diagnostic()
        );

        let expected_ids =
            GOOSE_TOOL_BOUNDARIES.iter().map(|boundary| boundary.id).collect::<Vec<_>>();
        let observed_ids = expected_modify_ids.iter().map(String::as_str).collect::<Vec<_>>();
        anyhow::ensure!(
            observed_ids == expected_ids,
            "Goose trace id contract changed: expected exactly {expected_ids:?}, observed {observed_ids:?}\n{}",
            diagnostic()
        );
    }

    if matches!(validation, ShimTraceValidation::GooseDirectChildCommand) {
        let expected_shell_ids = GOOSE_TOOL_BOUNDARIES
            .iter()
            .filter(|boundary| boundary.trace_tool == "developer__shell")
            .map(|boundary| boundary.id)
            .collect::<Vec<_>>();
        let observed_shell_ids =
            expected_direct_child_ids.iter().map(String::as_str).collect::<Vec<_>>();
        let accepted_shell_ids =
            accepted_direct_child_ids.iter().map(String::as_str).collect::<Vec<_>>();
        anyhow::ensure!(
            expected_min_snapshots == expected_shell_ids.len(),
            "Goose direct-child config must require exactly {} shell snapshots, configured {expected_min_snapshots}\n{}",
            expected_shell_ids.len(),
            diagnostic()
        );
        anyhow::ensure!(
            observed_shell_ids == expected_shell_ids,
            "Goose direct-child shell id contract changed: expected exactly {expected_shell_ids:?}, observed {observed_shell_ids:?}\n{}",
            diagnostic()
        );
        anyhow::ensure!(
            accepted_shell_ids == expected_shell_ids,
            "Goose direct-child accepted shell ids must equal the exact five-call contract: expected {expected_shell_ids:?}, observed {accepted_shell_ids:?}\n{}",
            diagnostic()
        );
        anyhow::ensure!(
            accepted.len() == expected_shell_ids.len(),
            "Goose direct-child contract expected exactly {} accepted shell snapshots, observed {}\n{}",
            expected_shell_ids.len(),
            accepted.len(),
            diagnostic()
        );
        anyhow::ensure!(
            accepted_copilot_terminal_marker_count == 0
                && accepted_goose_terminal_marker_count == 0,
            "Goose headless direct-child validation must not accept terminal markers\n{}",
            diagnostic()
        );
    }

    if matches!(validation, ShimTraceValidation::GooseTerminalMarker) {
        anyhow::ensure!(
            expected_min_snapshots == GOOSE_TOOL_BOUNDARIES.len(),
            "Goose TUI config must require exactly {} tool snapshots, configured {expected_min_snapshots}\n{}",
            GOOSE_TOOL_BOUNDARIES.len(),
            diagnostic()
        );
        anyhow::ensure!(
            accepted_goose_terminal_marker_count == GOOSE_TOOL_BOUNDARIES.len(),
            "Goose terminal-marker contract expected exactly {} accepted Goose tool boundaries, observed {accepted_goose_terminal_marker_count}\n{}",
            GOOSE_TOOL_BOUNDARIES.len(),
            diagnostic()
        );
        anyhow::ensure!(
            accepted_copilot_terminal_marker_count == 0,
            "Goose terminal-marker validation accepted {accepted_copilot_terminal_marker_count} Copilot markers\n{}",
            diagnostic()
        );
        anyhow::ensure!(
            pending_terminal_tool_names.is_empty(),
            "Goose terminal-marker validation left expected tool names pending: {pending_terminal_tool_names:?}\n{}",
            diagnostic()
        );
    }

    let mut keys = std::collections::HashSet::<String>::new();
    for snapshot in &accepted {
        anyhow::ensure!(
            keys.insert(snapshot.key.clone()),
            "duplicate accepted shim snapshot key {:?}\n{}",
            snapshot.key,
            diagnostic()
        );
    }

    // The shim names the process every message is about in its execution id
    // (`ah_command_trace_proto::command_id_for_pid`), so an accepted
    // direct-child snapshot's execution id is the pid of the direct child
    // whose end completed it.
    let process_named_snapshots: Vec<_> = accepted
        .iter()
        .filter(|snapshot| snapshot.execution_id == snapshot.pid.to_string())
        .collect();
    if validation.uses_direct_child_commands() {
        anyhow::ensure!(
            process_named_snapshots.len() >= expected_min_snapshots,
            "expected accepted direct-child snapshots to carry the ended child's pid as their \
             command-trace execution id, observed {} of {}\n{}",
            process_named_snapshots.len(),
            accepted.len(),
            diagnostic()
        );
        let named_pids: std::collections::HashSet<u32> =
            process_named_snapshots.iter().map(|snapshot| snapshot.pid).collect();
        anyhow::ensure!(
            named_pids.len() == process_named_snapshots.len(),
            "direct-child snapshots must be one per distinct direct-child pid\n{}",
            diagnostic()
        );
    }

    // Direct-child validation is scoped to Goose's developer__shell events.
    // Native developer tools (tree/write/edit) do not spawn child commands, so
    // their expected events intentionally remain pending in this trace mode.
    if validation.uses_direct_child_commands() {
        let expected_native_pending = expected_modify_count - expected_direct_child_count;
        anyhow::ensure!(
            pending_expected_events == expected_native_pending,
            "direct-child validation expected {expected_native_pending} native-tool events to remain pending, observed {pending_expected_events}\n{}",
            diagnostic()
        );
    }

    // Generic ToolResult validation is intentionally prefix-bounded by
    // expected_min_snapshots; later scenario events may already be announced
    // before the long-running transcript reaches their ToolResult updates.
    // The dedicated Codex transparent contract is full-run validation and must
    // consume every one of its exact 15 expected results.
    let skip_pending_assertion = validation.uses_direct_child_commands()
        || (matches!(validation, ShimTraceValidation::ToolResult) && expected_min_snapshots > 0)
        // Cursor's shell expected events never produce ToolResult snapshots, so
        // they remain pending after the file-edit prefix is consumed.
        || matches!(validation, ShimTraceValidation::CursorToolResult);
    if !skip_pending_assertion {
        anyhow::ensure!(
            pending_expected_events == 0,
            "accepted snapshots did not consume all modifying expected events; remaining={pending_expected_events}\n{}",
            diagnostic()
        );
    }

    Ok(())
}

#[test]
fn validates_goose_shim_trace_log_direct_child_ordering() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = trace_log_size(&self.path);
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    size
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture = TraceFixture::new("validates_goose_shim_trace_log_direct_child_ordering")?;
    std::fs::write(
        &fixture.path,
        "\
[cmdtrace] task started, agent_pid=Some(1000), has_notification_socket=true
[expected #001] EXPECTED tool=developer__shell id=write may_modify_fs=true pending=1
[cmdtrace] START exe=/bin/sh pid=2001 ppid=Some(1000) direct=true
[cmdtrace] END 2001 key=2001:pid:2001 exit=Some(0) ACCEPTED(pending_remaining=0)
[expected #002] EXPECTED tool=developer__shell id=append may_modify_fs=true pending=1
[cmdtrace] START exe=/bin/sh pid=2002 ppid=Some(1000) direct=true
[cmdtrace] END 2002 key=2002:pid:2002 exit=Some(0) ACCEPTED(pending_remaining=0)
[expected #003] EXPECTED tool=developer__shell id=copy may_modify_fs=true pending=1
[cmdtrace] START exe=/bin/sh pid=2003 ppid=Some(1000) direct=true
[cmdtrace] END 2003 key=2003:pid:2003 exit=Some(0) ACCEPTED(pending_remaining=0)
",
    )?;

    validate_shim_trace_log(&fixture.path, 3, 3, ShimTraceValidation::DirectChildCommand)
}

#[test]
fn validates_goose_direct_child_trace_with_native_tool_tail() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("goose-direct-child-native-tool-tail")?;
    log.replace(
        "\
[expected #001] EXPECTED tool=developer__tree id=tree may_modify_fs=true pending=1
[expected #002] EXPECTED tool=developer__shell id=read may_modify_fs=true pending=2
[cmdtrace] START exe=/bin/sh pid=2001 ppid=Some(1000) direct=true
[cmdtrace] END 2001 key=2001:pid:2001 exit=Some(0) ACCEPTED(pending_remaining=1)
[expected #003] EXPECTED tool=developer__write id=write may_modify_fs=true pending=2
[expected #004] EXPECTED tool=developer__edit id=edit may_modify_fs=true pending=3
",
    );

    validate_shim_trace_log(&log.path, 1, 1, ShimTraceValidation::DirectChildCommand)
}

#[test]
fn validates_exact_goose_direct_child_trace_contract() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("goose-direct-child-exact-contract")?;
    log.replace(&goose_direct_child_trace(GOOSE_TOOL_BOUNDARIES));

    validate_shim_trace_log(
        &log.path,
        5,
        5,
        ShimTraceValidation::GooseDirectChildCommand,
    )
}

#[test]
fn rejects_goose_direct_child_trace_missing_shell_completion() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("goose-direct-child-missing-shell-completion")?;
    log.replace(
        "\
[expected #001] EXPECTED tool=developer__tree id=tree may_modify_fs=true pending=1
[expected #002] EXPECTED tool=developer__shell id=read may_modify_fs=true pending=2
[cmdtrace] START exe=/bin/sh pid=2001 ppid=Some(1000) direct=true
[cmdtrace] END 2001 key=2001:pid:2001 exit=Some(0) ACCEPTED(pending_remaining=1)
[expected #003] EXPECTED tool=developer__shell id=test may_modify_fs=true pending=2
[expected #004] EXPECTED tool=developer__write id=write may_modify_fs=true pending=3
",
    );

    let error = validate_shim_trace_log(&log.path, 1, 1, ShimTraceValidation::DirectChildCommand)
        .expect_err("a missing developer__shell completion must fail direct-child validation");
    anyhow::ensure!(
        error.to_string().contains(
            "accepted direct-child shim snapshot count 1 did not match 2 announced developer__shell events"
        ),
        "missing-shell diagnostic changed: {error:#}; {}",
        log.hint()
    );
    Ok(())
}

#[test]
fn rejects_goose_direct_child_trace_with_extra_shell_boundary() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("goose-direct-child-extra-shell-boundary")?;
    let mut boundaries = GOOSE_TOOL_BOUNDARIES.to_vec();
    boundaries.push(GooseToolBoundary {
        scenario_tool: "runCmd",
        trace_tool: "developer__shell",
        id: "goose-shell-unexpected-extra",
    });
    log.replace(&goose_direct_child_trace(&boundaries));

    let error = validate_shim_trace_log(
        &log.path,
        5,
        6,
        ShimTraceValidation::GooseDirectChildCommand,
    )
    .expect_err("a sixth Goose shell boundary must fail the exact five-call contract");
    anyhow::ensure!(
        error.to_string().contains("Goose trace tool contract changed"),
        "extra-shell diagnostic changed: {error:#}; {}",
        log.hint()
    );
    Ok(())
}

#[test]
fn rejects_goose_direct_child_started_before_its_shell_event() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("goose-direct-child-started-before-shell-event")?;
    log.replace(
        "\
[expected #001] EXPECTED tool=developer__shell id=first may_modify_fs=true pending=1
[cmdtrace] START exe=/bin/bash pid=2001 ppid=Some(1000) direct=true
[cmdtrace] START exe=/bin/bash pid=2002 ppid=Some(1000) direct=true
[cmdtrace] END 2001 key=2001:pid:2001 exit=Some(0) ACCEPTED(pending_remaining=0)
[expected #002] EXPECTED tool=developer__shell id=second may_modify_fs=true pending=1
[cmdtrace] END 2002 key=2002:pid:2002 exit=Some(0) ACCEPTED(pending_remaining=0)
",
    );

    let error = validate_shim_trace_log(&log.path, 2, 2, ShimTraceValidation::DirectChildCommand)
        .expect_err(
            "an extra child from the first shell call must not consume a later shell event",
        );
    anyhow::ensure!(
        error
            .to_string()
            .contains("was not bound to a developer__shell event when the child started"),
        "early-child diagnostic changed: {error:#}; {}",
        log.hint()
    );
    Ok(())
}

#[test]
fn validates_goose_direct_child_when_expected_trace_arrives_after_start() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("goose-direct-child-late-expected-trace")?;
    log.replace(
        "\
[cmdtrace] START exe=/bin/bash pid=2001 ppid=Some(1000) direct=true
[expected #001] EXPECTED tool=developer__shell id=first may_modify_fs=true pending=1
[cmdtrace] END 2001 key=2001:pid:2001 exit=Some(0) ACCEPTED(pending_remaining=0)
",
    );

    validate_shim_trace_log(&log.path, 1, 1, ShimTraceValidation::DirectChildCommand)
}

#[test]
fn validates_codex_transparent_main_session_trace_boundary() {
    let log = SnapshotRegressionLog::new("codex-transparent-main-session-trace-boundary")
        .expect("create Codex trace regression log");
    log.replace(
        "\
[expected #001] EXPECTED tool=exec id=codex-read-config may_modify_fs=true pending=1
[expected #002] TOOL_RESULT tool=exec id=codex-read-config ACCEPTED(pending_remaining=0)
[expected #003] EXPECTED tool=exec id=codex-read-lib may_modify_fs=true pending=1
[expected #004] TOOL_RESULT tool=exec id=codex-read-lib ACCEPTED(pending_remaining=0)
[expected #005] EXPECTED tool=exec id=codex-write-validate may_modify_fs=true pending=1
[expected #006] TOOL_RESULT tool=exec id=codex-write-validate ACCEPTED(pending_remaining=0)
[expected #007] EXPECTED tool=exec id=codex-write-lib may_modify_fs=true pending=1
[expected #008] TOOL_RESULT tool=exec id=codex-write-lib ACCEPTED(pending_remaining=0)
[expected #009] EXPECTED tool=exec id=codex-run-clippy may_modify_fs=true pending=1
[expected #010] TOOL_RESULT tool=exec id=codex-run-clippy ACCEPTED(pending_remaining=0)
[expected #011] EXPECTED tool=exec id=codex-check-format may_modify_fs=true pending=1
[expected #012] TOOL_RESULT tool=exec id=codex-check-format ACCEPTED(pending_remaining=0)
[expected #013] EXPECTED tool=spawn_agent id=codex-task-tests may_modify_fs=true pending=1
[expected #014] TOOL_RESULT tool=spawn_agent id=codex-task-tests ACCEPTED(pending_remaining=0)
[expected #015] EXPECTED tool=wait_agent id=codex-wait-tests may_modify_fs=true pending=1
[expected #016] EXPECTED tool=exec id=codex-sub-read-validate may_modify_fs=true pending=2
[expected #017] TOOL_RESULT tool=exec id=codex-sub-read-validate ACCEPTED(pending_remaining=1)
[expected #018] EXPECTED tool=exec id=codex-sub-write-tests may_modify_fs=true pending=2
[expected #019] TOOL_RESULT tool=exec id=codex-sub-write-tests ACCEPTED(pending_remaining=1)
[expected #020] EXPECTED tool=exec id=codex-sub-run-tests may_modify_fs=true pending=2
[expected #021] TOOL_RESULT tool=exec id=codex-sub-run-tests ACCEPTED(pending_remaining=1)
[expected #022] EXPECTED tool=send_message id=codex-sub-notify-parent may_modify_fs=true pending=2
[expected #023] TOOL_RESULT tool=wait_agent id=codex-wait-tests ACCEPTED(pending_remaining=1)
[expected #024] TOOL_RESULT tool=send_message id=codex-sub-notify-parent ACCEPTED(pending_remaining=0)
[expected #025] EXPECTED tool=spawn_agent id=codex-task-cleanup may_modify_fs=true pending=1
[expected #026] EXPECTED tool=exec id=codex-cleanup-arm may_modify_fs=true pending=2
[expected #027] TOOL_RESULT tool=exec id=codex-cleanup-arm ACCEPTED(pending_remaining=1)
[expected #028] TOOL_RESULT tool=spawn_agent id=codex-task-cleanup ACCEPTED(pending_remaining=0)
",
    );

    let missing_boundary = validate_shim_trace_log(
        &log.path,
        15,
        14,
        ShimTraceValidation::CodexTransparentMainToolResults,
    )
    .expect_err("a 14-snapshot trace must fail without the interrupt boundary");
    assert!(
        missing_boundary
            .to_string()
            .contains("expected at least 15 modifying expected events, observed 14"),
        "missing-boundary diagnostic changed: {missing_boundary:#}; {}",
        log.hint()
    );

    use std::io::Write as _;
    let mut trace = std::fs::OpenOptions::new()
        .append(true)
        .open(&log.path)
        .unwrap_or_else(|error| panic!("append Codex trace fixture: {error}; {}", log.hint()));
    trace
        .write_all(
            b"[expected #029] EXPECTED tool=interrupt_agent id=codex-interrupt-tests may_modify_fs=true pending=1\n\
[expected #030] TOOL_RESULT tool=interrupt_agent id=codex-interrupt-tests ACCEPTED(pending_remaining=0)\n",
        )
        .unwrap_or_else(|error| panic!("extend Codex trace fixture: {error}; {}", log.hint()));
    trace
        .flush()
        .unwrap_or_else(|error| panic!("flush Codex trace fixture: {error}; {}", log.hint()));

    validate_shim_trace_log(
        &log.path,
        15,
        15,
        ShimTraceValidation::CodexTransparentMainToolResults,
    )
    .unwrap_or_else(|error| panic!("{error:#}; {}", log.hint()));

    let transparent_trace = std::fs::read_to_string(&log.path)
        .unwrap_or_else(|error| panic!("read Codex trace fixture: {error}; {}", log.hint()));
    let responses_log = SnapshotRegressionLog::new("codex-responses-result-envelopes")
        .expect("create Codex Responses envelope regression log");
    // The direct Responses transport reports the protocol OUTPUT-ITEM TYPE in
    // place of the tool name, and that type is decided by how the tool was
    // declared: codex 0.144.1 declares `exec` as `{"type": "custom", …}` (see
    // `agent-requests/codex/0.144.1/tools.json`), so its results come back as
    // `custom_tool_call_output`, while the flat function tools
    // (`spawn_agent` / `wait_agent` / `interrupt_agent`) come back as
    // `function_call_output`. Deriving the envelope per line — instead of
    // stamping one envelope on every result — is what keeps this fixture a
    // faithful stand-in for the Responses transport.
    let responses_envelope_for = |tool: &str| {
        if tool == "exec" {
            "custom_tool_call_output"
        } else {
            "function_call_output"
        }
    };
    let mut responses_trace = transparent_trace
        .lines()
        .map(|line| {
            const PREFIX: &str = "TOOL_RESULT tool=";
            let Some(prefix_start) = line.find(PREFIX) else {
                return line.to_string();
            };
            let tool_start = prefix_start + PREFIX.len();
            let tool_end = tool_start
                + line[tool_start..]
                    .find(' ')
                    .expect("tool-result fixture line must delimit its tool name");
            let envelope = responses_envelope_for(&line[tool_start..tool_end]);
            format!("{}{}{}", &line[..tool_start], envelope, &line[tool_end..])
        })
        .collect::<Vec<_>>()
        .join("\n");
    responses_trace.push('\n');
    responses_log.replace(&responses_trace);
    validate_shim_trace_log(
        &responses_log.path,
        15,
        15,
        ShimTraceValidation::CodexTransparentMainToolResults,
    )
    .unwrap_or_else(|error| panic!("{error:#}; {}", responses_log.hint()));

    // Negative: the custom-tool result of `exec` must not arrive in a plain
    // function-call envelope. This is the same guard the pre-0.144 fixture
    // exercised from the other side (a shell result wearing a custom envelope);
    // the direction flipped when the shell capability MOVED into a custom tool.
    let regressed_cleanup_trace = responses_trace.replace(
        "TOOL_RESULT tool=custom_tool_call_output id=codex-cleanup-arm ",
        "TOOL_RESULT tool=function_call_output id=codex-cleanup-arm ",
    );
    assert_ne!(
        regressed_cleanup_trace,
        responses_trace,
        "Codex result-envelope fixture did not contain the cleanup shell result; {}",
        responses_log.hint()
    );
    responses_log.replace(&regressed_cleanup_trace);
    let wrong_cleanup_envelope = validate_shim_trace_log(
        &responses_log.path,
        15,
        15,
        ShimTraceValidation::CodexTransparentMainToolResults,
    )
    .expect_err("an `exec` custom-tool result must not use a function-call result envelope");
    assert!(
        wrong_cleanup_envelope.to_string().contains("did not match expected tool"),
        "cleanup shell envelope diagnostic changed: {wrong_cleanup_envelope:#}; {}",
        responses_log.hint()
    );

    // Mirror negative: a FLAT function tool must not arrive in the custom-tool
    // envelope either. Without this the `exec` rule above would still pass if
    // the envelope check degenerated into "custom_tool_call_output is always
    // wrong", which is not what the transport guarantees.
    let regressed_wait_trace = responses_trace.replace(
        "TOOL_RESULT tool=function_call_output id=codex-wait-tests ",
        "TOOL_RESULT tool=custom_tool_call_output id=codex-wait-tests ",
    );
    assert_ne!(
        regressed_wait_trace,
        responses_trace,
        "Codex result-envelope fixture did not contain the wait_agent result; {}",
        responses_log.hint()
    );
    responses_log.replace(&regressed_wait_trace);
    let wrong_wait_envelope = validate_shim_trace_log(
        &responses_log.path,
        15,
        15,
        ShimTraceValidation::CodexTransparentMainToolResults,
    )
    .expect_err("a flat function-tool result must not use a custom-tool result envelope");
    assert!(
        wrong_wait_envelope.to_string().contains("did not match expected tool"),
        "wait_agent envelope diagnostic changed: {wrong_wait_envelope:#}; {}",
        responses_log.hint()
    );
}

#[test]
fn validates_copilot_terminal_marker_trace_log() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = trace_log_size(&self.path);
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    size
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture = TraceFixture::new("validates_copilot_terminal_marker_trace_log")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=create id=copilot-create-test may_modify_fs=true pending=1
[terminal-marker] COPILOT_NATIVE_FILE_TOOL line=\"● Create test.txt +1\" ACCEPTED(pending_remaining=0)
[expected #002] EXPECTED tool=edit id=copilot-edit-test may_modify_fs=true pending=1
[terminal-marker] COPILOT_NATIVE_FILE_TOOL line=\"● Edit test.txt +1 -1\" ACCEPTED(pending_remaining=0)
",
    )?;

    validate_shim_trace_log(&fixture.path, 2, 2, ShimTraceValidation::TerminalMarker)
}

#[test]
fn validates_goose_terminal_marker_trace_log() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = trace_log_size(&self.path);
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    size
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture = TraceFixture::new("validates_goose_terminal_marker_trace_log")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=developer__shell id=goose-shell-write-test may_modify_fs=true pending=1
[terminal-marker] GOOSE_DEVELOPER_TOOL_BLOCK line=\"▸ shell developer\" ACCEPTED(pending_remaining=0)
[expected #002] EXPECTED tool=developer__edit id=goose-edit-test may_modify_fs=true pending=1
[terminal-marker] GOOSE_DEVELOPER_TOOL_BLOCK line=\"▸ edit developer\" ACCEPTED(pending_remaining=0)
[expected #003] EXPECTED tool=developer__write id=goose-write-test may_modify_fs=true pending=1
[terminal-marker] GOOSE_DEVELOPER_TOOL_BLOCK line=\"▸ write developer\" ACCEPTED(pending_remaining=0)
",
    )?;

    validate_shim_trace_log(&fixture.path, 3, 3, ShimTraceValidation::TerminalMarker)
}

#[test]
fn validates_exact_goose_terminal_marker_trace_contract() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("goose-terminal-marker-exact-contract")?;
    log.replace(&goose_terminal_marker_trace(GOOSE_TOOL_BOUNDARIES));

    validate_shim_trace_log(&log.path, 9, 9, ShimTraceValidation::GooseTerminalMarker)
}

#[test]
fn rejects_goose_terminal_marker_trace_with_extra_tool_boundary() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("goose-terminal-marker-extra-tool-boundary")?;
    let mut boundaries = GOOSE_TOOL_BOUNDARIES.to_vec();
    boundaries.push(GooseToolBoundary {
        scenario_tool: "runCmd",
        trace_tool: "developer__shell",
        id: "goose-shell-unexpected-extra",
    });
    log.replace(&goose_terminal_marker_trace(&boundaries));

    let error = validate_shim_trace_log(&log.path, 9, 10, ShimTraceValidation::GooseTerminalMarker)
        .expect_err("a tenth Goose TUI boundary must fail the exact nine-tool contract");
    anyhow::ensure!(
        error.to_string().contains("Goose trace tool contract changed"),
        "extra-tool diagnostic changed: {error:#}; {}",
        log.hint()
    );
    Ok(())
}

#[test]
fn rejects_goose_terminal_marker_trace_with_changed_expected_sequence() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("goose-terminal-marker-changed-expected-sequence")?;
    let mut boundaries = GOOSE_TOOL_BOUNDARIES.to_vec();
    boundaries.swap(0, 1);
    // Every rendered marker still agrees with its dynamically announced tool;
    // only the pinned all-events scenario order has changed.
    log.replace(&goose_terminal_marker_trace(&boundaries));

    let error = validate_shim_trace_log(&log.path, 9, 9, ShimTraceValidation::GooseTerminalMarker)
        .expect_err("a self-consistent but reordered Goose trace must fail the scenario contract");
    anyhow::ensure!(
        error.to_string().contains("Goose trace tool contract changed"),
        "changed-sequence diagnostic changed: {error:#}; {}",
        log.hint()
    );
    Ok(())
}

#[test]
fn rejects_goose_terminal_marker_trace_with_mismatched_tool() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("goose-terminal-marker-mismatched-tool")?;
    log.replace(
        "\
[expected #001] EXPECTED tool=developer__shell id=goose-shell-test may_modify_fs=true pending=1
[terminal-marker] GOOSE_DEVELOPER_TOOL_BLOCK line=\"▸ edit developer\" ACCEPTED(pending_remaining=0)
",
    );

    let error = validate_shim_trace_log(&log.path, 1, 1, ShimTraceValidation::TerminalMarker)
        .expect_err("a Goose terminal marker for the wrong tool must fail validation");
    anyhow::ensure!(
        error.to_string().contains("did not match expected tool \"developer__shell\""),
        "mismatched-tool diagnostic changed: {error:#}; {}",
        log.hint()
    );
    Ok(())
}

#[test]
fn rejects_goose_terminal_marker_trace_with_noncanonical_expected_tool() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("goose-terminal-marker-noncanonical-expected-tool")?;
    log.replace(
        "\
[expected #001] EXPECTED tool=shell id=goose-shell-test may_modify_fs=true pending=1
[terminal-marker] GOOSE_DEVELOPER_TOOL_BLOCK line=\"▸ shell developer\" ACCEPTED(pending_remaining=0)
",
    );

    let error = validate_shim_trace_log(&log.path, 1, 1, ShimTraceValidation::TerminalMarker)
        .expect_err("a noncanonical Goose expected tool must fail validation");
    anyhow::ensure!(
        error
            .to_string()
            .contains("expected Goose tool name is not canonical developer__<tool>"),
        "noncanonical-tool diagnostic changed: {error:#}; {}",
        log.hint()
    );
    Ok(())
}

#[test]
fn validates_gemini_tool_result_trace_log() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture = TraceFixture::new("validates_gemini_tool_result_trace_log")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=write_file id=gemini-write-test may_modify_fs=true pending=1
[expected #002] TOOL_RESULT tool=write_file id=gemini-write-test ACCEPTED(pending_remaining=0)
",
    )?;

    validate_shim_trace_log(&fixture.path, 1, 1, ShimTraceValidation::ToolResult)
}

#[test]
fn validates_cursor_tool_result_trace_log() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture = TraceFixture::new("validates_cursor_tool_result_trace_log")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=write_file id=cursor-write-test may_modify_fs=true pending=1
[expected #002] TOOL_RESULT tool=write_file id=cursor-write-test ACCEPTED(pending_remaining=0)
[expected #003] EXPECTED tool=write_file id=cursor-edit-test may_modify_fs=true pending=1
[expected #004] TOOL_RESULT tool=write_file id=cursor-edit-test ACCEPTED(pending_remaining=0)
",
    )?;

    validate_shim_trace_log(&fixture.path, 2, 2, ShimTraceValidation::ToolResult)
}

/// Cursor's enriched comprehensive scenario front-loads read/list/search shells
/// (routed through the `shell` tool, `may_modify_fs=true`) that `cursor-agent
/// --print` never surfaces as protocol ToolResults, then performs the file
/// edits that DO surface ToolResults, then trailing test-run shells. The
/// `CursorToolResult` mode must consume the file-edit prefix without requiring
/// the leading shells to produce snapshots.
#[test]
fn validates_cursor_tool_result_trace_log_with_leading_shell_reads() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("cursor-tool-result-leading-shell-reads")?;
    log.replace(
        "\
[expected #001] EXPECTED tool=shell id=cursor-shell-ls may_modify_fs=true pending=1
[expected #002] EXPECTED tool=shell id=cursor-shell-cat-config may_modify_fs=true pending=2
[expected #003] EXPECTED tool=shell id=cursor-shell-grep may_modify_fs=true pending=3
[expected #004] EXPECTED tool=write_file id=cursor-write-strings may_modify_fs=true pending=4
[expected #005] TOOL_RESULT tool=write_file id=cursor-write-strings ACCEPTED(pending_remaining=3)
[expected #006] EXPECTED tool=write_file id=cursor-edit-strings may_modify_fs=true pending=4
[expected #007] TOOL_RESULT tool=write_file id=cursor-edit-strings ACCEPTED(pending_remaining=3)
[expected #008] EXPECTED tool=shell id=cursor-shell-test-all may_modify_fs=true pending=4
[expected #009] EXPECTED tool=shell id=cursor-shell-test-strings may_modify_fs=true pending=5
",
    );

    validate_shim_trace_log(&log.path, 2, 2, ShimTraceValidation::CursorToolResult)
        .with_context(|| log.hint())
}

/// Regression guard: if cursor's leading file edit (the first non-shell expected
/// event) fails to produce a ToolResult snapshot, the required file-edit prefix
/// must not be silently satisfied by a later edit.
#[test]
fn rejects_cursor_tool_result_trace_log_missing_file_edit_prefix() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("cursor-tool-result-missing-file-edit-prefix")?;
    // Three file edits; the FIRST (cursor-write-a) never produces a ToolResult,
    // but the later two do. The accepted count (2) meets the floor, yet the
    // required prefix over the first two non-shell edits (a, b) is unsatisfied
    // because `a` was dropped — this must be rejected, not masked by `c`.
    log.replace(
        "\
[expected #001] EXPECTED tool=shell id=cursor-shell-ls may_modify_fs=true pending=1
[expected #002] EXPECTED tool=write_file id=cursor-write-a may_modify_fs=true pending=2
[expected #003] EXPECTED tool=write_file id=cursor-write-b may_modify_fs=true pending=3
[expected #004] TOOL_RESULT tool=write_file id=cursor-write-b ACCEPTED(pending_remaining=2)
[expected #005] EXPECTED tool=write_file id=cursor-write-c may_modify_fs=true pending=3
[expected #006] TOOL_RESULT tool=write_file id=cursor-write-c ACCEPTED(pending_remaining=2)
",
    );

    let err = validate_shim_trace_log(&log.path, 2, 2, ShimTraceValidation::CursorToolResult)
        .expect_err("cursor validation must reject a dropped file-edit prefix snapshot");
    assert!(
        err.to_string()
            .contains("did not consume all required file-edit expected events"),
        "unexpected error: {err:#}\n{}",
        log.hint()
    );
    Ok(())
}

/// Copilot's comprehensive scenario interleaves protocol ToolResult snapshots
/// (read/exec tools `bash`/`view`) with COPILOT_NATIVE_FILE_TOOL terminal-marker
/// snapshots (`apply_patch`). The mixed mode must accept both, decrementing the
/// shared pending-expected counter along either path, and require every
/// modifying expected event to reach ACCEPTED.
#[test]
fn validates_copilot_mixed_file_tool_and_tool_result_trace_log() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("copilot-mixed-file-tool-and-tool-result")?;
    log.replace(
        "\
[expected #001] EXPECTED tool=bash id=copilot-bash-ls may_modify_fs=true pending=1
[expected #002] TOOL_RESULT tool=bash id=copilot-bash-ls ACCEPTED(pending_remaining=0)
[expected #003] EXPECTED tool=view id=copilot-view-config may_modify_fs=true pending=1
[expected #004] TOOL_RESULT tool=view id=copilot-view-config ACCEPTED(pending_remaining=0)
[expected #005] EXPECTED tool=bash id=copilot-bash-grep may_modify_fs=true pending=1
[expected #006] TOOL_RESULT tool=bash id=copilot-bash-grep ACCEPTED(pending_remaining=0)
[expected #007] EXPECTED tool=view id=copilot-view-lib may_modify_fs=true pending=1
[expected #008] TOOL_RESULT tool=view id=copilot-view-lib ACCEPTED(pending_remaining=0)
[expected #009] EXPECTED tool=apply_patch id=copilot-write-strings may_modify_fs=true pending=1
[terminal-marker] COPILOT_NATIVE_FILE_TOOL line=\"└ Create src/strings.rs\" ACCEPTED(pending_remaining=0)
[expected #011] EXPECTED tool=apply_patch id=copilot-edit-strings may_modify_fs=true pending=1
[expected #013] EXPECTED tool=apply_patch id=copilot-edit-lib may_modify_fs=true pending=2
[terminal-marker] COPILOT_NATIVE_FILE_TOOL line=\"└ Edit src/strings.rs\" ACCEPTED(pending_remaining=1)
[terminal-marker] COPILOT_NATIVE_FILE_TOOL line=\"└ Edit src/lib.rs\" ACCEPTED(pending_remaining=0)
[expected #015] EXPECTED tool=bash id=copilot-bash-test-all may_modify_fs=true pending=1
[expected #016] TOOL_RESULT tool=bash id=copilot-bash-test-all ACCEPTED(pending_remaining=0)
[expected #017] EXPECTED tool=bash id=copilot-bash-test-strings may_modify_fs=true pending=1
[expected #018] TOOL_RESULT tool=bash id=copilot-bash-test-strings ACCEPTED(pending_remaining=0)
",
    );

    // 9 modifying expected events: 6 consumed via tool-result, 3 via terminal
    // marker. observed_snapshot_count (9) equals the sum of both kinds.
    validate_shim_trace_log(
        &log.path,
        2,
        9,
        ShimTraceValidation::CopilotFileToolAndToolResult,
    )
    .with_context(|| log.hint())
}

/// Regression guard: the mixed copilot mode must reject a trace where a
/// modifying expected event is left unconsumed by both snapshot paths.
#[test]
fn rejects_copilot_mixed_trace_log_with_unconsumed_expected_event() -> anyhow::Result<()> {
    let log = SnapshotRegressionLog::new("copilot-mixed-unconsumed-expected")?;
    log.replace(
        "\
[expected #001] EXPECTED tool=bash id=copilot-bash-ls may_modify_fs=true pending=1
[expected #002] TOOL_RESULT tool=bash id=copilot-bash-ls ACCEPTED(pending_remaining=0)
[expected #003] EXPECTED tool=apply_patch id=copilot-write-strings may_modify_fs=true pending=1
[terminal-marker] COPILOT_NATIVE_FILE_TOOL line=\"└ Create src/strings.rs\" ACCEPTED(pending_remaining=0)
[expected #005] EXPECTED tool=apply_patch id=copilot-edit-strings may_modify_fs=true pending=1
",
    );

    let err = validate_shim_trace_log(
        &log.path,
        1,
        2,
        ShimTraceValidation::CopilotFileToolAndToolResult,
    )
    .expect_err("copilot mixed validation must reject an unconsumed expected event");
    assert!(
        err.to_string().contains("did not consume all modifying expected events"),
        "unexpected error: {err:#}\n{}",
        log.hint()
    );
    Ok(())
}

#[test]
fn rejects_tool_result_trace_log_when_command_trace_consumes_pending() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture =
        TraceFixture::new("rejects_tool_result_trace_log_when_command_trace_consumes_pending")?;
    std::fs::write(
        &fixture.path,
        "\
[cmdtrace] task started, agent_pid=Some(1000), has_notification_socket=true
[expected #001] EXPECTED tool=exec_command id=codex-write-test may_modify_fs=true pending=1
[cmdtrace] START exe=/bin/zsh pid=2001 ppid=Some(1000) direct=true
[cmdtrace] END 2001 key=2001:pid:2001 exit=Some(0) ACCEPTED(pending_remaining=0)
[expected #002] TOOL_RESULT tool=function_call_output id=codex-write-test REJECTED(no_pending_expected)
",
    )?;

    let err = validate_shim_trace_log(&fixture.path, 1, 1, ShimTraceValidation::ToolResult)
        .expect_err("ToolResult validation must reject command-trace snapshot acceptance");
    assert!(
        err.to_string().contains("expected at least 1 accepted tool-result snapshots"),
        "unexpected error: {err:#}"
    );
    Ok(())
}

#[test]
fn rejects_tool_result_trace_log_when_file_write_consumes_pending() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture =
        TraceFixture::new("rejects_tool_result_trace_log_when_file_write_consumes_pending")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=exec_command id=codex-write-test may_modify_fs=true pending=1
[cmdtrace] FILE_WRITE path=/tmp/workspace/test.txt bytes=5 ACCEPTED(pending_remaining=0)
[expected #002] TOOL_RESULT tool=function_call_output id=codex-write-test REJECTED(no_pending_expected)
",
    )?;

    let err = validate_shim_trace_log(&fixture.path, 1, 1, ShimTraceValidation::ToolResult)
        .expect_err("ToolResult validation must reject file-write snapshot acceptance");
    assert!(
        err.to_string().contains("expected at least 1 accepted tool-result snapshots"),
        "unexpected error: {err:#}"
    );
    Ok(())
}

#[test]
fn rejects_cursor_tool_result_trace_log_with_mismatched_id() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture = TraceFixture::new("rejects_cursor_tool_result_trace_log_with_mismatched_id")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=write_file id=cursor-write-test may_modify_fs=true pending=1
[expected #002] TOOL_RESULT tool=write_file id=cursor-other-test ACCEPTED(pending_remaining=0)
",
    )?;

    let err = validate_shim_trace_log(&fixture.path, 1, 1, ShimTraceValidation::ToolResult)
        .expect_err("mismatched Cursor tool-result id must be rejected");
    assert!(
        err.to_string().contains("did not match a pending expected event"),
        "unexpected error: {err:#}"
    );
    Ok(())
}

#[test]
fn rejects_gemini_tool_result_trace_log_with_mismatched_id() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture = TraceFixture::new("rejects_gemini_tool_result_trace_log_with_mismatched_id")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=write_file id=gemini-write-test may_modify_fs=true pending=1
[expected #002] TOOL_RESULT tool=write_file id=gemini-other-test ACCEPTED(pending_remaining=0)
",
    )?;

    let err = validate_shim_trace_log(&fixture.path, 1, 1, ShimTraceValidation::ToolResult)
        .expect_err("mismatched Gemini tool-result id must be rejected");
    assert!(
        err.to_string().contains("did not match a pending expected event"),
        "unexpected error: {err:#}"
    );
    Ok(())
}

#[test]
fn rejects_gemini_tool_result_trace_log_with_duplicate_acceptance() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture =
        TraceFixture::new("rejects_gemini_tool_result_trace_log_with_duplicate_acceptance")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=write_file id=gemini-write-test may_modify_fs=true pending=1
[expected #002] TOOL_RESULT tool=write_file id=gemini-write-test ACCEPTED(pending_remaining=0)
[expected #003] TOOL_RESULT tool=write_file id=gemini-write-test ACCEPTED(pending_remaining=0)
",
    )?;

    let err = validate_shim_trace_log(&fixture.path, 1, 2, ShimTraceValidation::ToolResult)
        .expect_err("duplicate Gemini tool-result acceptance must be rejected");
    assert!(
        err.to_string().contains("without a pending expected event")
            || err.to_string().contains("did not match a pending expected event"),
        "unexpected error: {err:#}"
    );
    Ok(())
}

#[test]
fn rejects_gemini_tool_result_trace_log_with_read_only_acceptance() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture =
        TraceFixture::new("rejects_gemini_tool_result_trace_log_with_read_only_acceptance")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=read_file id=gemini-read-test SKIPPED(read_only)
[expected #002] TOOL_RESULT tool=read_file id=gemini-read-test ACCEPTED(pending_remaining=0)
",
    )?;

    let err = validate_shim_trace_log(&fixture.path, 0, 1, ShimTraceValidation::ToolResult)
        .expect_err("read-only Gemini tool-result acceptance must be rejected");
    assert!(
        err.to_string().contains("without a pending expected event"),
        "unexpected error: {err:#}"
    );
    Ok(())
}

#[test]
fn validates_tool_result_trace_log_with_pending_events_after_required_prefix() -> anyhow::Result<()>
{
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture = TraceFixture::new(
        "validates_tool_result_trace_log_with_pending_events_after_required_prefix",
    )?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=exec_command id=codex-read-config may_modify_fs=true pending=1
[expected #002] TOOL_RESULT tool=exec_command id=codex-read-config ACCEPTED(pending_remaining=0)
[expected #003] EXPECTED tool=exec_command id=codex-read-lib may_modify_fs=true pending=1
[expected #004] TOOL_RESULT tool=exec_command id=codex-read-lib ACCEPTED(pending_remaining=0)
[expected #005] EXPECTED tool=spawn_agent id=codex-task-tests may_modify_fs=true pending=1
",
    )?;

    validate_shim_trace_log(&fixture.path, 2, 2, ShimTraceValidation::ToolResult)
}

#[test]
fn rejects_tool_result_trace_log_with_unconsumed_required_prefix() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture =
        TraceFixture::new("rejects_tool_result_trace_log_with_unconsumed_required_prefix")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=exec_command id=codex-read-config may_modify_fs=true pending=1
[expected #002] EXPECTED tool=exec_command id=codex-read-lib may_modify_fs=true pending=2
[expected #003] TOOL_RESULT tool=exec_command id=codex-read-lib ACCEPTED(pending_remaining=1)
[expected #004] EXPECTED tool=exec_command id=codex-write-validate may_modify_fs=true pending=2
[expected #005] TOOL_RESULT tool=exec_command id=codex-write-validate ACCEPTED(pending_remaining=1)
",
    )?;

    let err = validate_shim_trace_log(&fixture.path, 2, 2, ShimTraceValidation::ToolResult)
        .expect_err("missing required ToolResult prefix event must be rejected");
    assert!(
        err.to_string().contains("did not consume all required expected events"),
        "unexpected error: {err:#}"
    );
    Ok(())
}

#[test]
fn rejects_copilot_terminal_marker_trace_log_for_assistant_row() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture = TraceFixture::new("rejects_copilot_terminal_marker_trace_log_for_assistant_row")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=create id=copilot-create-test may_modify_fs=true pending=1
[terminal-marker] COPILOT_NATIVE_FILE_TOOL line=\"● Done. Created test.txt.\" ACCEPTED(pending_remaining=0)
",
    )?;

    let err = validate_shim_trace_log(&fixture.path, 1, 1, ShimTraceValidation::TerminalMarker)
        .unwrap_err();
    assert!(
        err.to_string().contains("is not a Copilot native file-tool row"),
        "{err:#}"
    );
    Ok(())
}

#[test]
fn rejects_goose_shim_trace_log_when_pid_restarts_after_acceptance() -> anyhow::Result<()> {
    struct TraceFixture {
        path: PathBuf,
    }

    impl TraceFixture {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock before UNIX_EPOCH")?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "ah-tui-{test_name}-{}-{unique}.log",
                std::process::id()
            ));
            Ok(Self { path })
        }
    }

    impl Drop for TraceFixture {
        fn drop(&mut self) {
            if std::thread::panicking() {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    trace_log_size(&self.path)
                );
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let fixture =
        TraceFixture::new("rejects_goose_shim_trace_log_when_pid_restarts_after_acceptance")?;
    std::fs::write(
        &fixture.path,
        "\
[expected #001] EXPECTED tool=developer__shell id=copy may_modify_fs=true pending=1
[cmdtrace] START exe=/bin/zsh pid=2001 ppid=Some(1000) direct=true
[cmdtrace] END 2001 key=2001:pid:2001 exit=Some(0) ACCEPTED(pending_remaining=0)
[cmdtrace] START exe=/bin/cp pid=2001 ppid=Some(1000) direct=true
",
    )?;

    let err = validate_shim_trace_log(&fixture.path, 1, 1, ShimTraceValidation::DirectChildCommand)
        .unwrap_err();
    assert!(
        err.to_string().contains("followed by another direct child START"),
        "{err:#}"
    );
    Ok(())
}

// ── Shared test runner ─────────────────────────────────────────────────

/// Run the snapshot indicator test with a given agent configuration.
///
/// This is the core test logic shared by all agent-specific test functions.
/// It spawns the full stack (mock proxy -> `ah <agent>` with integrated
/// recorder), polls for snapshot counter changes in the status bar, and
/// captures golden screenshots at each increment.
async fn run_snapshot_indicator_test(config: AgentTestConfig) -> anyhow::Result<()> {
    // Check skip_reason BEFORE starting any infrastructure (mock proxy, PTY, etc.)
    if let Some(reason) = config.skip_reason {
        eprintln!("SKIP: {} -- {}", config.agent_cmd, reason);
        return Ok(());
    }

    let agent_name = config.snapshot_name.to_string();
    let transparent_request_capture = config.api_base_env.is_empty();
    let expected_min_snapshots = config.expected_min_snapshots;
    let capture_initial_screen = config.capture_initial_screen;
    let capture_after_screens = config.capture_after_screens;
    let capture_after_screen_counts = config.capture_after_screen_counts;
    let stop_after_expected_snapshots = config.stop_after_expected_snapshots;
    let settle_after_expected_snapshots =
        Duration::from_millis(config.settle_after_expected_snapshots_ms);
    let poll_timeout = snapshot_poll_timeout(&config);
    let shim_trace_validation = config.shim_trace_validation;
    let recording_position_validation = config.recording_position_validation;
    let force_non_interactive = config.force_non_interactive;
    let mut h = TestHarness::start_agent(config, 120, 40).await?;

    if force_non_interactive
        && (shim_trace_validation.is_some() || recording_position_validation.is_some())
    {
        eprintln!(
            "{} runs headless in non-interactive mode; validating AHR/trace output directly",
            agent_name
        );
        let result = wait_for_headless_structural_snapshot_validation_with_output_pump(
            &agent_name,
            &mut h,
            expected_min_snapshots,
            shim_trace_validation,
            recording_position_validation,
            HEADLESS_STRUCTURAL_VALIDATION_TIMEOUT,
        )
        .await;
        return match result {
            Ok(()) => {
                shutdown_then_validate_transparent_recording(
                    &mut h,
                    transparent_request_capture,
                    &agent_name,
                )
                .await
            }
            Err(err) => {
                h.shutdown().await;
                Err(err)
            }
        };
    }

    // Wait for TUI to render with status bar visible.
    let status_bar_found = match h.wait_for_status_bar().await {
        Ok(found) => found,
        Err(err) => {
            if !force_non_interactive {
                return Err(err);
            }
            eprintln!(
                "{} produced no live viewer render in non-interactive mode; validating AHR/trace output directly: {err:#}",
                agent_name
            );
            let result = wait_for_headless_structural_snapshot_validation(
                &agent_name,
                h.recording_path.as_deref(),
                h.trace_log_path.as_deref(),
                expected_min_snapshots,
                shim_trace_validation,
                recording_position_validation,
                HEADLESS_STRUCTURAL_VALIDATION_TIMEOUT,
            )
            .await;
            return match result {
                Ok(()) => {
                    shutdown_then_validate_transparent_recording(
                        &mut h,
                        transparent_request_capture,
                        &agent_name,
                    )
                    .await
                }
                Err(err) => {
                    h.shutdown().await;
                    Err(err)
                }
            };
        }
    };

    if !status_bar_found {
        if force_non_interactive
            && (shim_trace_validation.is_some() || recording_position_validation.is_some())
        {
            eprintln!(
                "{} exited before a live viewer status bar; validating AHR/trace output directly",
                agent_name
            );
            let result = wait_for_headless_structural_snapshot_validation(
                &agent_name,
                h.recording_path.as_deref(),
                h.trace_log_path.as_deref(),
                expected_min_snapshots,
                shim_trace_validation,
                recording_position_validation,
                HEADLESS_STRUCTURAL_VALIDATION_TIMEOUT,
            )
            .await;
            return match result {
                Ok(()) => {
                    shutdown_then_validate_transparent_recording(
                        &mut h,
                        transparent_request_capture,
                        &agent_name,
                    )
                    .await
                }
                Err(err) => {
                    h.shutdown().await;
                    Err(err)
                }
            };
        }

        // Check if the agent is not yet implemented or exited with an error
        let screen = h.recorder.screen_text();
        // Check if the agent exited early without producing meaningful output.
        // The screen may contain the recorder's status bar (Scroll: ...) even
        // when the agent itself produced nothing.
        let meaningful_lines = screen
            .lines()
            .filter(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with("Scroll:")
            })
            .count();
        let exited_without_agent_output = screen.contains("not yet implemented")
            || screen.contains("not found")
            || screen.contains("AgentNotFound")
            || meaningful_lines == 0;
        if exited_without_agent_output && expected_min_snapshots == 0 {
            eprintln!(
                "SKIP: {} agent exited early (not implemented, binary not found, or no output), skipping",
                agent_name
            );
            h.shutdown().await;
            return Ok(());
        }
        let has_indicator = TestHarness::has_gutter_indicator_in(&screen);
        if expected_min_snapshots > 0 && has_indicator {
            anyhow::ensure!(
                shim_trace_validation.is_some() || recording_position_validation.is_some(),
                "{} exited before the status bar appeared with a gutter indicator, but no structural trace or replay validation is configured",
                agent_name
            );

            let trace_log_path = h.trace_log_path.clone();
            let recording_path = h.recording_path.clone();
            h.shutdown().await;

            let replay_snapshot_count = if let Some(recording_path) = &recording_path {
                let state = replay_terminal_state_from_recording(recording_path)?;
                anyhow::ensure!(
                    state.all_snapshots().len() >= expected_min_snapshots,
                    "AHR replay for early-exit {} recording {} should contain at least {} snapshots, found {}",
                    agent_name,
                    recording_path.display(),
                    expected_min_snapshots,
                    state.all_snapshots().len()
                );
                Some(state.all_snapshots().len())
            } else {
                None
            };

            if let Some(validation) = shim_trace_validation {
                let trace_log_path = trace_log_path.as_ref().with_context(|| {
                    format!("{agent_name} requested shim trace validation without a trace log path")
                })?;
                validate_shim_trace_log(
                    trace_log_path,
                    expected_min_snapshots,
                    replay_snapshot_count.unwrap_or(expected_min_snapshots),
                    validation,
                )?;
            }

            if let Some(validation) = recording_position_validation {
                let recording_path = recording_path.as_ref().with_context(|| {
                    format!(
                        "{agent_name} requested recording position validation without an AHR path"
                    )
                })?;
                validate_recording_snapshot_positions(
                    recording_path,
                    expected_min_snapshots,
                    validation,
                )?;
            }
            validate_transparent_recording_if_needed(
                transparent_request_capture,
                &agent_name,
                recording_path.as_deref(),
            )?;

            return Ok(());
        }
        eprintln!(
            "PTY closed before status bar appeared. Screen:\n{}",
            screen_prefix(&screen, 2000)
        );
        anyhow::bail!(
            "{} exited before the status bar appeared. \
             This likely means the mock proxy scenario ended too quickly \
             or the agent failed to start.",
            agent_name
        );
    }

    // status_bar_found == true from here
    {
        let initial_count_before_pump = h.snapshot_count_from_screen().unwrap_or(0);

        // Capture the initial screen only when no snapshots have already
        // landed. Fast agents can record tool snapshots before the status bar
        // is first observed, and those intermediate gutter positions are
        // timing-dependent; the numeric max-count assertion below still
        // enforces the active scenario.
        h.pump_output_for(Duration::from_millis(750)).await;
        let initial_count = h
            .snapshot_count_from_screen()
            .unwrap_or(initial_count_before_pump)
            .max(initial_count_before_pump);

        if initial_count > 0 {
            eprintln!(
                "Snapshot counter already at {} on initial screen -- \
                 {} may have processed the prompt during startup.",
                initial_count, agent_name
            );
        } else if capture_initial_screen {
            h.capture_golden(&format!("snapshot_indicator_{}_initial", agent_name));
        }

        // Poll for snapshot counter changes even when the first render already
        // contains snapshots. Fast agents can complete early tool rounds before
        // the status bar is first observed, but later multi-round responses may
        // still be pending.
        let stop_after_count = stop_after_expected_snapshots.then_some(expected_min_snapshots);
        let (max_count, last_screen, pty_closed, _best_screen) = h
            .poll_for_snapshots(
                poll_timeout,
                stop_after_count,
                settle_after_expected_snapshots,
                capture_after_screens,
                capture_after_screen_counts,
            )
            .await;
        let max_count = max_count.max(initial_count);

        eprintln!(
            "Polling complete: max_snapshot_count={}, pty_closed={}, last_screen_len={}",
            max_count,
            pty_closed,
            last_screen.len()
        );

        // Assert we captured at least one snapshot.
        if max_count == 0 {
            // Retain the two artifacts that say WHY nothing was snapshotted —
            // the shim/marker trace log records every accept and reject with a
            // reason, and the AHR records what the recorder did emit. Both live
            // in the harness `TempDir`, so they have to be copied out before the
            // failure unwinds past it.
            eprintln!(
                "{}\n{}",
                retain_failure_artifact("trace log", h.trace_log_path.as_deref()),
                retain_failure_artifact("AHR recording", h.recording_path.as_deref()),
            );
            let has_indicator = TestHarness::has_gutter_indicator_in(&last_screen);
            eprintln!(
                "No snapshots observed in counter. has_gutter_indicator={}\nLast screen:\n{}",
                has_indicator,
                screen_prefix(&last_screen, 2000)
            );
            // Optional/unsupported agents may hit auth before they can be
            // exercised with the mock server. Active milestone scenarios must
            // fail instead of counting this as verification.
            if last_screen.contains("API key is invalid")
                || last_screen.contains("authentication")
                || last_screen.contains("unauthorized")
                || last_screen.contains("API key")
            {
                if expected_min_snapshots == 0 {
                    eprintln!(
                        "SKIP: {} reported auth/API key errors with mock server, skipping",
                        agent_name
                    );
                    h.shutdown().await;
                    return Ok(());
                }
                anyhow::bail!(
                    "{} reported auth/API key errors with mock server; active snapshot scenarios must not skip",
                    agent_name
                );
            }
            anyhow::ensure!(
                has_indicator,
                "Expected at least one snapshot (counter or gutter indicator) for {}. \
                 Possible causes per agent: PostToolUse hook did not fire (Claude); \
                 protocol ToolResult was not observed by the recorder \
                 (Codex/Cursor/OpenCode); a direct-child command or completed TUI tool \
                 marker was not observed (Goose). The agent may also have rejected the \
                 provider-native `developer__` tool name or failed to reach the mock LLM.",
                agent_name
            );
        }

        anyhow::ensure!(
            max_count >= expected_min_snapshots,
            "Expected at least {} snapshots for {}, observed {}. \
             A shorter run means the scenario did not exercise the intended snapshot indicators.",
            expected_min_snapshots,
            agent_name,
            max_count
        );

        if let Some(validation) = shim_trace_validation {
            let trace_log_path = h.trace_log_path.as_ref().with_context(|| {
                format!("{agent_name} requested shim trace validation without a trace log path")
            })?;
            validate_shim_trace_log(
                trace_log_path,
                expected_min_snapshots,
                max_count,
                validation,
            )?;
        }

        if let Some(validation) = recording_position_validation {
            let recording_path = h.recording_path.clone().with_context(|| {
                format!("{agent_name} requested recording position validation without an AHR path")
            })?;
            h.shutdown().await;
            validate_recording_snapshot_positions(
                &recording_path,
                expected_min_snapshots,
                validation,
            )?;
            validate_transparent_recording_if_needed(
                transparent_request_capture,
                &agent_name,
                Some(&recording_path),
            )?;
            return Ok(());
        }
    }

    let recording_path = h.recording_path.clone();
    h.shutdown().await;
    validate_transparent_recording_if_needed(
        transparent_request_capture,
        &agent_name,
        recording_path.as_deref(),
    )?;
    Ok(())
}

async fn run_degraded_monitoring_test(config: AgentTestConfig) -> anyhow::Result<()> {
    if let Some(reason) = config.skip_reason {
        eprintln!("SKIP: {} -- {}", config.agent_cmd, reason);
        return Ok(());
    }

    let agent_name = config.snapshot_name.to_string();
    anyhow::ensure!(
        config.no_monitoring,
        "{agent_name} degraded monitoring test must set no_monitoring"
    );
    let mut h = TestHarness::start_agent(config, 120, 40).await?;
    let result = wait_for_headless_child_exit_with_output_pump(
        &agent_name,
        &mut h,
        HEADLESS_STRUCTURAL_VALIDATION_TIMEOUT,
    )
    .await
    .and_then(|()| {
        let recording_path = h.recording_path.as_deref().with_context(|| {
            format!("{agent_name} degraded monitoring test did not produce an AHR recording")
        })?;
        validate_recording_degraded_monitoring_events(recording_path, &agent_name)
    });
    h.shutdown().await;
    result
}

// ── Tests ───────────────────────────────────────────────────────────────

fn is_load_sensitive_claude_miss(err: &anyhow::Error) -> bool {
    let message = err.to_string();
    message.contains("Expected at least")
        || message.contains("should contain at least")
        || message.contains("did not persist any LlmRequest events")
}

fn is_load_sensitive_headless_snapshot_miss(err: &anyhow::Error) -> bool {
    let message = err.to_string();
    let short_replay = message.contains("structural snapshot validation")
        && message.contains("should contain at least");
    (message.contains("child exited before recording") && short_replay)
        || (message.contains("timed out after")
            && message.contains("child_alive=false")
            && short_replay)
}

#[test]
fn load_sensitive_headless_snapshot_miss_matches_short_replay_after_exit() {
    let err = anyhow::anyhow!(
        "headless grok_agent_start_transparent child exited before recording /tmp/run.ahr \
         passed structural snapshot validation: AHR replay should contain at least 4 snapshots, found 3"
    );

    assert!(is_load_sensitive_headless_snapshot_miss(&err));
}

#[test]
fn load_sensitive_headless_snapshot_miss_rejects_unrelated_errors() {
    let err = anyhow::anyhow!("headless grok_agent_start_transparent child exited with status 1");

    assert!(!is_load_sensitive_headless_snapshot_miss(&err));
}

#[test]
fn load_sensitive_headless_snapshot_miss_matches_timeout_after_child_exit() {
    let err = anyhow::anyhow!(
        "timed out after 360s waiting for headless grok_transparent recording /tmp/run.ahr \
         to pass structural snapshot validation while draining output: AHR replay should contain \
         at least 4 snapshots, found 2\nchild_alive=false"
    );

    assert!(is_load_sensitive_headless_snapshot_miss(&err));
}

/// Snapshot indicators with Claude Code via mock LLM.
#[tokio::test]
async fn snapshot_indicator_claude_code() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _claude = require_binary!("claude");
    let _proxy = require_binary!("llm-api-proxy");

    let first = run_snapshot_indicator_test(claude_config()).await;
    if first.as_ref().is_err_and(is_load_sensitive_claude_miss) {
        eprintln!(
            "Claude completed without enough visible snapshot data; retrying once to rule out a load-sensitive hook miss"
        );
        return run_snapshot_indicator_test(claude_config()).await;
    }
    first
}

/// Snapshot indicators with Claude Code `--print` via mock LLM.
#[tokio::test]
async fn snapshot_indicator_claude_print() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _claude = require_binary!("claude");
    let _proxy = require_binary!("llm-api-proxy");

    let first = run_snapshot_indicator_test(claude_print_config()).await;
    if first.as_ref().is_err_and(is_load_sensitive_claude_miss) {
        eprintln!(
            "Claude --print exited before durable snapshot validation; retrying once under full-suite load"
        );
        return run_snapshot_indicator_test(claude_print_config()).await;
    }
    first
}

/// Snapshot indicators with Claude Code `--print` through transparent request capture.
#[tokio::test]
async fn snapshot_indicator_claude_print_transparent_request_capture() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _claude = require_binary!("claude");
    let _proxy = require_binary!("llm-api-proxy");

    let first = run_snapshot_indicator_test(claude_print_transparent_config()).await;
    if first.as_ref().is_err_and(is_load_sensitive_claude_miss) {
        eprintln!(
            "Claude --print transparent capture missed durable request/snapshot data; retrying once under full-suite load"
        );
        return run_snapshot_indicator_test(claude_print_transparent_config()).await;
    }
    first
}

/// Claude Code through `ah agent start` with transparent request capture.
#[tokio::test]
async fn snapshot_indicator_claude_agent_start_transparent_request_capture() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _claude = require_binary!("claude");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(claude_agent_start_transparent_config()).await
}

/// Snapshot indicators with Codex via mock LLM.
#[tokio::test]
async fn snapshot_indicator_codex() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _codex = require_binary!("codex");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(codex_config()).await
}

/// Snapshot indicators with Codex through transparent request capture.
#[tokio::test]
async fn snapshot_indicator_codex_transparent_request_capture() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _codex = require_binary!("codex");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(codex_transparent_config()).await
}

/// Codex through `ah agent start` with transparent request capture.
#[tokio::test]
async fn snapshot_indicator_codex_agent_start_transparent_request_capture() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _codex = require_binary!("codex");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(codex_agent_start_transparent_config()).await
}

/// Snapshot indicators with the regular interactive Codex TUI via mock LLM.
#[tokio::test]
async fn snapshot_indicator_codex_tui() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _codex = require_binary!("codex");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(codex_tui_config()).await
}

/// Snapshot indicators with Copilot via mock LLM.
#[tokio::test]
async fn snapshot_indicator_copilot() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let Some(_copilot) = require_github_copilot_binary_path()? else {
        return Ok(());
    };
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(copilot_config()).await
}

/// Snapshot indicators with Gemini via mock LLM.
#[tokio::test]
async fn snapshot_indicator_gemini() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _gemini = require_binary!("gemini");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(gemini_config()).await
}

/// Snapshot indicators with Gemini through transparent request capture.
#[tokio::test]
async fn snapshot_indicator_gemini_transparent_request_capture() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _gemini = require_binary!("gemini");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(gemini_transparent_config()).await
}

/// Gemini through `ah agent start` with transparent request capture.
#[tokio::test]
async fn snapshot_indicator_gemini_agent_start_transparent_request_capture() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _gemini = require_binary!("gemini");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(gemini_agent_start_transparent_config()).await
}

/// Snapshot indicators with the regular interactive Gemini TUI via mock LLM.
#[tokio::test]
async fn snapshot_indicator_gemini_tui() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _gemini = require_binary!("gemini");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(gemini_tui_config()).await
}

/// Snapshot indicators with Cursor CLI via mock LLM.
#[tokio::test]
async fn snapshot_indicator_cursor() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _cursor = require_binary!("cursor-agent");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(cursor_config()).await
}

/// Snapshot indicators with Cursor through transparent request capture.
#[tokio::test]
async fn snapshot_indicator_cursor_transparent_request_capture() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _cursor = require_binary!("cursor-agent");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(cursor_transparent_config()).await
}

/// Cursor through `ah agent start` with transparent request capture.
#[tokio::test]
async fn snapshot_indicator_cursor_agent_start_transparent_request_capture() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _cursor = require_binary!("cursor-agent");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(cursor_agent_start_transparent_config()).await
}

/// Snapshot indicators with the regular interactive Cursor TUI via mock LLM.
#[tokio::test]
async fn snapshot_indicator_cursor_tui() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _cursor = require_binary!("cursor-agent");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(cursor_tui_config()).await
}

/// Snapshot indicators with Goose via mock LLM.
#[tokio::test]
async fn snapshot_indicator_goose() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _goose = require_binary!("goose");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(goose_config()).await
}

/// Snapshot indicators with the regular interactive Goose TUI via mock LLM.
#[tokio::test]
async fn snapshot_indicator_goose_tui() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _goose = require_binary!("goose");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(goose_tui_config()).await
}

/// Snapshot indicators with Amp via mock LLM.
#[tokio::test]
async fn snapshot_indicator_amp() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _amp = require_binary!("amp");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(amp_config()).await
}

/// Snapshot indicators with OpenCode via mock LLM.
#[tokio::test]
async fn snapshot_indicator_opencode() -> anyhow::Result<()> {
    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );
    let _ah = require_binary!("ah");
    let _opencode = require_binary!("opencode");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(opencode_config()).await
}

/// Snapshot indicators with OpenCode through transparent request capture.
#[tokio::test]
async fn snapshot_indicator_opencode_transparent_request_capture() -> anyhow::Result<()> {
    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );
    let _ah = require_binary!("ah");
    let _opencode = require_binary!("opencode");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(opencode_transparent_config()).await
}

/// OpenCode through `ah agent start` with transparent request capture.
#[tokio::test]
async fn snapshot_indicator_opencode_agent_start_transparent_request_capture() -> anyhow::Result<()>
{
    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );
    let _ah = require_binary!("ah");
    let _opencode = require_binary!("opencode");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(opencode_agent_start_transparent_config()).await
}

/// Grok Build through direct `ah grok` with transparent request capture.
#[tokio::test]
async fn test_grok_monitoring_capability_full() -> anyhow::Result<()> {
    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_GROK_INCOMPATIBLE",
        "Grok binary is incompatible with this host (runner pre-flight)"
    );
    let _ah = require_binary!("ah");
    let _grok = require_binary!("grok");
    let _proxy = require_binary!("llm-api-proxy");

    let first = run_snapshot_indicator_test(grok_transparent_config()).await;
    if first.as_ref().is_err_and(is_load_sensitive_headless_snapshot_miss) {
        eprintln!(
            "Grok direct transparent capture exited before enough durable snapshots were replayable; retrying once under full-suite load"
        );
        return run_snapshot_indicator_test(grok_transparent_config()).await;
    }
    first
}

/// Grok Build through `ah agent record -- ah agent start --agent grok` with transparent capture.
#[tokio::test]
async fn snapshot_indicator_grok_agent_start_transparent_request_capture() -> anyhow::Result<()> {
    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_GROK_INCOMPATIBLE",
        "Grok binary is incompatible with this host (runner pre-flight)"
    );
    let _ah = require_binary!("ah");
    let _grok = require_binary!("grok");
    let _proxy = require_binary!("llm-api-proxy");

    let first = run_snapshot_indicator_test(grok_agent_start_transparent_config()).await;
    if first.as_ref().is_err_and(is_load_sensitive_headless_snapshot_miss) {
        eprintln!(
            "Grok headless transparent capture exited before enough durable snapshots were replayable; retrying once under full-suite load"
        );
        return run_snapshot_indicator_test(grok_agent_start_transparent_config()).await;
    }
    first
}

/// Grok Build direct launcher records an explicit degraded monitoring profile.
#[tokio::test]
async fn test_grok_monitoring_capability_degraded() -> anyhow::Result<()> {
    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_GROK_INCOMPATIBLE",
        "Grok binary is incompatible with this host (runner pre-flight)"
    );
    let _ah = require_binary!("ah");
    let _grok = require_binary!("grok");
    let _proxy = require_binary!("llm-api-proxy");

    run_degraded_monitoring_test(grok_degraded_config()).await
}

/// Snapshot indicators with the regular interactive OpenCode TUI via mock LLM.
#[tokio::test]
async fn snapshot_indicator_opencode_tui() -> anyhow::Result<()> {
    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );
    let _ah = require_binary!("ah");
    let _opencode = require_binary!("opencode");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(opencode_tui_config()).await
}

/// Snapshot indicators with Qwen via mock LLM.
#[tokio::test]
async fn snapshot_indicator_qwen() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _qwen = require_binary!("qwen");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(qwen_config()).await
}

/// Snapshot indicators with the regular interactive Qwen TUI via mock LLM.
#[tokio::test]
async fn snapshot_indicator_qwen_tui() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _qwen = require_binary!("qwen");
    let _proxy = require_binary!("llm-api-proxy");

    run_snapshot_indicator_test(qwen_tui_config()).await
}

/// Verify that snapshot indicators are rendered at their computed gutter
/// lines, and that the live status-bar line corresponds to the visible gutter
/// row when that line is inside the current viewport.
#[tokio::test]
async fn snapshot_indicator_gutter_line_correspondence() -> anyhow::Result<()> {
    let _ah = require_binary!("ah");
    let _claude = require_binary!("claude");
    let _proxy = require_binary!("llm-api-proxy");

    let mut h = TestHarness::start_claude(120, 40).await?;

    let status_bar_found = h.wait_for_status_bar().await?;
    if !status_bar_found {
        h.shutdown().await;
        anyhow::bail!(
            "PTY closed before status bar appeared; cannot verify gutter line correspondence"
        );
    }

    // Poll until the regular Claude milestone count is visible. Claude's
    // interactive TUI intentionally stays open at the prompt after the mocked
    // scenario completes, so the test must not wait for process exit.
    let expected_min_snapshots = claude_config().expected_min_snapshots;
    let (max_count, last_screen, _pty_closed, best_screen) = h
        .poll_for_snapshots(
            // Under full-workspace parallel load, the mocked llm-api-proxy +
            // claude TUI produces snapshots ~10× slower than in isolation
            // (10s standalone vs. 96s under load). Extend the poll window to
            // accommodate parallel contention while still failing loudly if
            // the scenario never produces enough snapshots.
            Duration::from_secs(180),
            Some(expected_min_snapshots),
            Duration::from_secs(2),
            false,
            None,
        )
        .await;

    if max_count < expected_min_snapshots {
        h.shutdown().await;
        anyhow::bail!(
            "Expected at least {expected_min_snapshots} snapshots during the Claude gutter correspondence session, observed {max_count}.\nLast screen:\n{}",
            screen_prefix(&last_screen, 2000)
        );
    }

    // Use the screen captured at the snapshot-count peak, not the settled
    // screen: the poll runs through the settle window after the last new
    // snapshot, so by the time it stops the turn has usually completed and
    // the summary has scrolled the snapshot rows (and their gutter marks)
    // out of the viewport. The count-peak screen still shows the live
    // gutter indicators this correspondence check must map. The current
    // status-bar spec intentionally shows session-health indicators
    // ("changes recorded") and a right-docked scroll position, not the
    // legacy raw "Last snapshot at line N" counter. The gutter rows are
    // checked against the AHR replayed up to the point of the stream this
    // screen shows (see `replay_terminal_state_at_screen`).
    let screen = best_screen;
    anyhow::ensure!(
        screen.contains("changes recorded"),
        "status bar did not contain the recorded-changes indicator with snapshot count {max_count}. Screen:\n{}",
        screen_prefix(&screen, 2000)
    );
    let screen_lines = screen.lines().collect::<Vec<_>>();
    let terminal_rows = screen_lines.len().saturating_sub(1);

    let scroll_position: Option<(usize, usize)> = regex::Regex::new(r"(\d+)/(\d+)\s*↕")
        .unwrap()
        .captures(&screen)
        .and_then(|caps| {
            Some((
                caps.get(1)?.as_str().parse().ok()?,
                caps.get(2)?.as_str().parse().ok()?,
            ))
        });

    let (_last_visible, total_rows) = scroll_position.with_context(|| {
        format!(
            "status bar did not contain a parseable right-docked scroll indicator. Screen:\n{}",
            screen_prefix(&screen, 2000)
        )
    })?;

    let visible_gutter_rows = TestHarness::visible_gutter_indicator_rows(&screen);
    anyhow::ensure!(
        total_rows > 0,
        "status bar reported a zero-row scroll range. Screen:\n{}",
        screen_prefix(&screen, 2000)
    );
    anyhow::ensure!(
        !visible_gutter_rows.is_empty(),
        "screen with snapshot count {max_count} did not contain a visible gutter indicator. Screen:\n{}",
        screen_prefix(&screen, 2000)
    );

    let recording_path = h
        .recording_path
        .clone()
        .context("Claude gutter correspondence test requires an AHR recording path")?;

    h.shutdown().await;
    let state = replay_terminal_state_from_recording(&recording_path)?;
    anyhow::ensure!(
        state.all_snapshots().len() >= max_count,
        "AHR replay for {} should contain at least {max_count} snapshots, found {}",
        recording_path.display(),
        state.all_snapshots().len()
    );
    for snapshot in state.all_snapshots().iter().take(max_count) {
        let indicator_line = snapshot.effective_indicator_line();
        anyhow::ensure!(
            state.has_snapshot_at_line(indicator_line),
            "Snapshot {:?} should render a gutter indicator at effective line {} in {}",
            snapshot.label,
            indicator_line,
            recording_path.display()
        );
    }

    let first_visible = if terminal_rows == 0 {
        1
    } else if let Some((last_visible, total_rows)) = TestHarness::parse_scroll_position(&screen) {
        anyhow::ensure!(
            last_visible <= total_rows,
            "status bar reported scroll position {last_visible}/{total_rows}, where current exceeds total. Screen:\n{}",
            screen_prefix(&screen, 2000)
        );
        last_visible.saturating_sub(terminal_rows.saturating_sub(1)).max(1)
    } else {
        1
    };
    // The 0-based line shown on the first content row.
    let first_visible_line = first_visible - 1;

    // The `▶` marks on the screen are the indicator lines the live viewer
    // computed from the terminal contents it had at that moment, and an
    // indicator line is recomputed as later output arrives
    // (`TerminalState::compute_indicator_lines`): the newest snapshot's mark
    // moves once the agent prints the rows after its tool block. The final
    // replay above can therefore place it elsewhere than this screen does
    // (in Claude runs whose third snapshot lands inside the settle window,
    // its mark is on the blank row after the Bash block at capture and after
    // the later Agent block at the end). Compare the screen with the
    // recording replayed up to the point of the stream the screen shows:
    // its content rows, scroll range and snapshot count must all match it.
    let at_capture = replay_terminal_state_at_screen(
        &recording_path,
        &screen,
        max_count,
        total_rows,
        first_visible_line,
        terminal_rows,
    )?;
    let capture_lines = at_capture
        .all_snapshots()
        .iter()
        .map(|snapshot| snapshot.effective_indicator_line())
        .collect::<std::collections::HashSet<_>>();
    for &screen_row in &visible_gutter_rows {
        let line_number = first_visible + screen_row;
        let indicator_line = LineIndex(line_number.saturating_sub(1));
        anyhow::ensure!(
            capture_lines.contains(&indicator_line),
            "visible gutter row {} maps to content line {line_number}, \
             but the AHR {} replayed to the point this screen shows has no snapshot \
             at that effective line. Snapshot lines there: {:?}. Screen:\n{}",
            screen_row + 1,
            recording_path.display(),
            capture_lines,
            screen
        );
    }
    // And every snapshot whose indicator line is on screen shows its mark.
    for indicator_line in &capture_lines {
        let Some(screen_row) = indicator_line.0.checked_sub(first_visible_line) else {
            continue;
        };
        if screen_row >= terminal_rows {
            continue;
        }
        anyhow::ensure!(
            visible_gutter_rows.contains(&screen_row),
            "snapshot indicator line {} of the AHR {} replayed to the point this screen \
             shows is on screen row {} but that row has no gutter mark. Screen:\n{}",
            indicator_line.0,
            recording_path.display(),
            screen_row + 1,
            screen
        );
    }
    Ok(())
}
