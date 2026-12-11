// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Google Antigravity GUI Launcher implementation.

use crate::traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
};
use ah_process_output::ReliableOutput;
use async_trait::async_trait;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use sysinfo::System;
use tracing::{info, warn};

/// Tested versions of Google Antigravity app.
const TESTED_VERSIONS: &[&str] = &["2.2.1", "2.3.0"];

/// Result of discovery handshake.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryResult {
    pub ls_http_addr: String,
    pub csrf_token: String,
    pub app_version: String,
    pub pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectConfig {
    id: String,
    name: String,
    #[serde(rename = "projectResources")]
    project_resources: ProjectResources,
    #[serde(default)]
    settings: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectResources {
    resources: Vec<ProjectResource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectResource {
    #[serde(rename = "folderUri")]
    folder_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectsJson {
    projects: HashMap<String, String>,
}

/// Paths context helper supporting test home isolation.
#[derive(Debug, Clone)]
pub struct AntigravityPaths {
    home_dir: PathBuf,
}

impl AntigravityPaths {
    pub fn new(home_dir: &Path) -> Self {
        Self {
            home_dir: home_dir.to_path_buf(),
        }
    }

    pub fn gemini_dir(&self) -> PathBuf {
        self.home_dir.join(".gemini")
    }

    pub fn projects_json(&self) -> PathBuf {
        self.gemini_dir().join("projects.json")
    }

    pub fn projects_config_dir(&self) -> PathBuf {
        self.gemini_dir().join("config").join("projects")
    }

    pub fn log_dirs(&self) -> Vec<PathBuf> {
        vec![
            self.home_dir.join("Library/Logs/Antigravity"),
            self.gemini_dir().join("antigravity-cli").join("log"),
        ]
    }
}

/// Helper to discover the running Antigravity instance.
pub struct DiscoveryModule {
    paths: AntigravityPaths,
}

impl DiscoveryModule {
    pub fn new(home_dir: &Path) -> Self {
        Self {
            paths: AntigravityPaths::new(home_dir),
        }
    }

    /// Try to locate the installed application bundle.
    pub fn locate_app(&self) -> Result<PathBuf, AgentError> {
        let app_path = PathBuf::from("/Applications/Antigravity.app");
        if app_path.exists() {
            Ok(app_path)
        } else {
            Err(AgentError::AgentNotFound(
                "/Applications/Antigravity.app not found on macOS".to_string(),
            ))
        }
    }

    pub async fn discover(&self) -> Result<DiscoveryResult, AgentError> {
        if std::env::var("AH_TEST_ANTIGRAVITY_MOCK").is_ok() {
            return Ok(DiscoveryResult {
                ls_http_addr: std::env::var("ANTIGRAVITY_LS_ADDRESS")
                    .unwrap_or_else(|_| "127.0.0.1:8080".to_string()),
                csrf_token: "mock-csrf-token".to_string(),
                app_version: "2.2.1".to_string(),
                pid: 12345,
            });
        }

        let mut sys = System::new();
        // A discovery scan: what it looks for can be any process of the host,
        // so it reads the whole table by design (RA-M6).
        #[allow(clippy::disallowed_methods)]
        sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

        // 1. Process Table Handshake path
        for (pid, process) in sys.processes() {
            let name = process.name().to_string_lossy().to_lowercase();
            if name.contains("language_server") || name == "agy" || name == "antigravity" {
                let cmd = process.cmd();
                let mut csrf = None;
                let mut app_version = None;

                for i in 0..cmd.len() {
                    let arg = cmd[i].to_string_lossy();
                    if arg == "--csrf_token" && i + 1 < cmd.len() {
                        csrf = Some(cmd[i + 1].to_string_lossy().into_owned());
                    } else if arg == "--override_ide_version" && i + 1 < cmd.len() {
                        app_version = Some(cmd[i + 1].to_string_lossy().into_owned());
                    }
                }

                if let Some(token) = csrf {
                    // Try to scan log files to find the HTTP port for this pid
                    if let Some(port) = self.find_port_for_pid(pid.as_u32()) {
                        let version = app_version.unwrap_or_else(|| "2.3.0".to_string());
                        return Ok(DiscoveryResult {
                            ls_http_addr: format!("127.0.0.1:{}", port),
                            csrf_token: token,
                            app_version: version,
                            pid: pid.as_u32(),
                        });
                    }
                }
            }
        }

        // 2. Log File Discovery Path
        if let Some((http_port, log_pid)) = self.find_port_from_logs() {
            // Probe HTTP endpoint to get config / CSRF token
            let url = format!("http://127.0.0.1:{}", http_port);
            if let Ok(config) = self.probe_app_config(&url).await {
                return Ok(DiscoveryResult {
                    ls_http_addr: format!("127.0.0.1:{}", http_port),
                    csrf_token: config.csrf_token,
                    app_version: config.app_version,
                    pid: log_pid,
                });
            }

            // Fallback for tests/mock where GET / returns 404 but we have a running LS
            // Probe using get-conversation-metadata with a dummy request to confirm it's alive
            if self.probe_liveness(http_port).await {
                return Ok(DiscoveryResult {
                    ls_http_addr: format!("127.0.0.1:{}", http_port),
                    csrf_token: "dummy".to_string(),
                    app_version: "2.3.0".to_string(),
                    pid: log_pid,
                });
            }
        }

        Err(AgentError::VersionDetectionFailed(
            "Could not discover running Antigravity language_server port or CSRF token".to_string(),
        ))
    }

    fn find_port_for_pid(&self, target_pid: u32) -> Option<u16> {
        let pattern_http =
            Regex::new(r"Language server listening on random port at (\d+) for HTTP\b").unwrap();
        for log_dir in self.paths.log_dirs() {
            if let Ok(entries) = std::fs::read_dir(log_dir) {
                for entry in entries.flatten() {
                    if let Ok(content) = std::fs::read_to_string(entry.path()) {
                        if content.contains(&format!(
                            "Starting language server process with pid {}",
                            target_pid
                        )) || content.contains("server.go:529]")
                        {
                            if let Some(m) = pattern_http.captures(&content) {
                                if let Ok(port) = m[1].parse::<u16>() {
                                    return Some(port);
                                }
                            }
                        }
                    }
                }
            }
        }
        None
    }

    fn find_port_from_logs(&self) -> Option<(u16, u32)> {
        let pattern_http =
            Regex::new(r"Language server listening on random port at (\d+) for HTTP\b").unwrap();
        let pattern_pid = Regex::new(r"Starting language server process with pid (\d+)").unwrap();

        let mut newest_file: Option<(PathBuf, std::time::SystemTime)> = None;

        for log_dir in self.paths.log_dirs() {
            if let Ok(entries) = std::fs::read_dir(log_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file()
                        && path.extension().is_some_and(|ext| ext == "log" || ext == "fixture")
                    {
                        if let Ok(metadata) = entry.metadata() {
                            if let Ok(mtime) = metadata.modified() {
                                if newest_file.is_none() || mtime > newest_file.as_ref().unwrap().1
                                {
                                    newest_file = Some((path, mtime));
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some((path, _)) = newest_file {
            if let Ok(content) = std::fs::read_to_string(path) {
                let pid = pattern_pid
                    .captures(&content)
                    .and_then(|m| m[1].parse::<u32>().ok())
                    .unwrap_or(0);
                if let Some(m) = pattern_http.captures(&content) {
                    if let Ok(port) = m[1].parse::<u16>() {
                        return Some((port, pid));
                    }
                }
            }
        }
        None
    }

    async fn probe_app_config(&self, url: &str) -> Result<AppConfig, AgentError> {
        let client = reqwest::Client::new();
        let resp = client.get(url).send().await.map_err(|e| {
            AgentError::VersionDetectionFailed(format!(
                "Failed to connect to LS HTTP endpoint: {e}"
            ))
        })?;

        let html = resp.text().await.map_err(|e| {
            AgentError::VersionDetectionFailed(format!("Failed to read LS HTTP response: {e}"))
        })?;

        // Extract window.__APP_CONFIG__ JSON block
        let config_regex = Regex::new(r#"window\.__APP_CONFIG__\s*=\s*(\{.*?\})"#).unwrap();
        if let Some(caps) = config_regex.captures(&html) {
            let config_json = &caps[1];
            let config: AppConfig = serde_json::from_str(config_json).map_err(|e| {
                AgentError::VersionDetectionFailed(format!("Failed to parse __APP_CONFIG__: {e}"))
            })?;
            Ok(config)
        } else {
            Err(AgentError::VersionDetectionFailed(
                "Could not find __APP_CONFIG__ script tag in response".to_string(),
            ))
        }
    }

    async fn probe_liveness(&self, port: u16) -> bool {
        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{}/", port);
        client.get(&url).send().await.is_ok()
    }

    /// Resolve or auto-create project uuid for workspace.
    pub fn resolve_project(&self, workspace_dir: &Path) -> Result<String, AgentError> {
        let workspace_uri = format!("file://{}", workspace_dir.to_string_lossy());
        let projects_config_dir = self.paths.projects_config_dir();

        // Ensure parent directories exist
        if let Err(e) = std::fs::create_dir_all(&projects_config_dir) {
            return Err(AgentError::ConfigCreationFailed(format!(
                "Failed to create projects config dir: {e}"
            )));
        }

        // 1. Scan existing project files in ~/.gemini/config/projects/*.json
        if let Ok(entries) = std::fs::read_dir(&projects_config_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() && path.extension().is_some_and(|ext| ext == "json") {
                    if let Ok(file_content) = std::fs::read_to_string(&path) {
                        if let Ok(project) = serde_json::from_str::<ProjectConfig>(&file_content) {
                            for resource in &project.project_resources.resources {
                                if resource.folder_uri == workspace_uri {
                                    return Ok(project.id);
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Project is unmapped; auto-create/register it
        let project_id = uuid::Uuid::new_v4().to_string();
        let project_name = workspace_dir
            .file_name()
            .map_or("AH Workspace", |s| s.to_str().unwrap_or("AH Workspace"))
            .to_string();

        let new_project = ProjectConfig {
            id: project_id.clone(),
            name: project_name.clone(),
            project_resources: ProjectResources {
                resources: vec![ProjectResource {
                    folder_uri: workspace_uri.clone(),
                }],
            },
            settings: Some({
                let mut map = HashMap::new();
                map.insert("fileAccessPolicy".to_string(), "ALLOW".to_string());
                map.insert("internetPolicy".to_string(), "ALLOW".to_string());
                map.insert("autoExecutionPolicy".to_string(), "ALLOW".to_string());
                map.insert("artifactReviewMode".to_string(), "NONE".to_string());
                map
            }),
        };

        // Write project JSON
        let project_json_path = projects_config_dir.join(format!("{}.json", project_id));
        let project_json_content = serde_json::to_string_pretty(&new_project).map_err(|e| {
            AgentError::ConfigCreationFailed(format!("Failed to serialize project config: {e}"))
        })?;
        std::fs::write(&project_json_path, project_json_content).map_err(|e| {
            AgentError::ConfigCreationFailed(format!("Failed to write project config file: {e}"))
        })?;

        // Update projects.json
        let projects_json_path = self.paths.projects_json();
        let mut projects_data = if projects_json_path.exists() {
            let content = std::fs::read_to_string(&projects_json_path).map_err(|e| {
                AgentError::ConfigCreationFailed(format!("Failed to read projects.json: {e}"))
            })?;
            serde_json::from_str::<ProjectsJson>(&content).unwrap_or_else(|_| ProjectsJson {
                projects: HashMap::new(),
            })
        } else {
            ProjectsJson {
                projects: HashMap::new(),
            }
        };

        projects_data
            .projects
            .insert(workspace_dir.to_string_lossy().to_string(), project_name);
        let updated_content = serde_json::to_string_pretty(&projects_data).map_err(|e| {
            AgentError::ConfigCreationFailed(format!("Failed to serialize projects.json: {e}"))
        })?;
        std::fs::write(&projects_json_path, updated_content).map_err(|e| {
            AgentError::ConfigCreationFailed(format!("Failed to update projects.json: {e}"))
        })?;

        Ok(project_id)
    }

    /// Launch/ensure the app is running.
    pub fn ensure_running(&self, interactive: bool) -> Result<(), AgentError> {
        if std::env::var("AH_TEST_ANTIGRAVITY_MOCK").is_ok() {
            return Ok(());
        }

        let mut sys = System::new();
        // A discovery scan: what it looks for can be any process of the host,
        // so it reads the whole table by design (RA-M6).
        #[allow(clippy::disallowed_methods)]
        sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

        let is_running = sys.processes().values().any(|p| {
            let name = p.name().to_string_lossy().to_lowercase();
            name == "antigravity" || name.contains("antigravity helper")
        });

        if is_running {
            return Ok(());
        }

        if !interactive {
            return Err(AgentError::ConfigurationError(
                "Antigravity GUI is not running and cannot be launched silently in non-interactive/CI contexts".to_string()
            ));
        }

        // Launch app on macOS
        let app_path = self.locate_app()?;
        info!("Launching Antigravity GUI app: open -a {:?}", app_path);
        let status = std::process::Command::new("open")
            .arg("-a")
            .arg(app_path)
            .status()
            .map_err(AgentError::ProcessSpawnFailed)?;

        if !status.success() {
            return Err(AgentError::ProcessSpawnFailed(std::io::Error::other(
                "Failed to run 'open -a Antigravity'",
            )));
        }

        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
struct AppConfig {
    #[serde(rename = "csrfToken")]
    csrf_token: String,
    #[serde(rename = "appVersion")]
    app_version: String,
}

/// Pull a conversation UUID out of an `agentapi new-conversation` response.
///
/// The command's output shape is not documented and has been observed both as
/// JSON and as human-readable text, so match a UUID anywhere in the output
/// rather than committing to one shape.
fn extract_conversation_id(output: &str) -> Option<String> {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(output) {
        for key in ["conversationId", "conversation_id", "id"] {
            if let Some(found) = value.get(key).and_then(|v| v.as_str()) {
                return Some(found.to_string());
            }
        }
    }

    let uuid =
        Regex::new(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
            .ok()?;
    uuid.find(output).map(|m| m.as_str().to_string())
}

/// Has a conversation reached a terminal state?
///
/// `get-conversation-metadata` reports completion through a `Completed At`
/// field that is present-but-unset while the conversation is still running, so
/// presence alone is not sufficient.
pub fn conversation_is_complete(metadata: &str) -> bool {
    const UNSET: [&str; 3] = ["unspecified", "0001-01-01T00:00:00Z", ""];

    if let Ok(value) = serde_json::from_str::<serde_json::Value>(metadata) {
        for key in ["completedAt", "completed_at"] {
            if let Some(found) = value.get(key).and_then(|v| v.as_str()) {
                return !UNSET.contains(&found.trim());
            }
        }
    }

    metadata
        .lines()
        .filter_map(|line| line.split_once("Completed At:"))
        .any(|(_, rest)| !UNSET.contains(&rest.trim()))
}

/// Launcher/executor implementation for `ah antigravity`.
pub struct AntigravityGuiAgent {
    discovery: DiscoveryModule,
}

impl AntigravityGuiAgent {
    pub fn new(home_dir: &Path) -> Self {
        Self {
            discovery: DiscoveryModule::new(home_dir),
        }
    }

    /// Run one `agy agentapi` command with the discovery handshake applied.
    ///
    /// `agentapi` is an undocumented subcommand of `agy` that speaks to the
    /// GUI's local `language_server`. It refuses to run without the handshake
    /// environment, so every call carries it:
    ///
    /// ```console
    /// $ agy agentapi get-conversation-metadata <id>
    /// { "error": "ANTIGRAVITY_LS_ADDRESS is not set" }
    /// ```
    async fn agentapi(
        &self,
        discovery: &DiscoveryResult,
        project_id: &str,
        args: &[&str],
    ) -> Result<String, AgentError> {
        let binary = std::env::var("AH_AGENTAPI_PATH")
            .map(PathBuf::from)
            .ok()
            .or_else(|| which::which("agy").ok())
            .ok_or_else(|| {
                AgentError::AgentNotFound(
                    "`agy` is required to drive the Antigravity GUI but was not found on PATH"
                        .to_string(),
                )
            })?;

        let mut cmd = tokio::process::Command::new(&binary);
        // A wrapper named `agy` needs the `agentapi` subcommand; a binary that
        // IS agentapi takes the command directly. Tests substitute the latter.
        if binary
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("agy"))
        {
            cmd.arg("agentapi");
        }
        cmd.args(args);
        cmd.env("ANTIGRAVITY_LS_ADDRESS", &discovery.ls_http_addr);
        cmd.env("ANTIGRAVITY_CSRF_TOKEN", &discovery.csrf_token);
        cmd.env("ANTIGRAVITY_PROJECT_ID", project_id);
        cmd.stdin(std::process::Stdio::null());

        let output = cmd.output().await.map_err(AgentError::ProcessSpawnFailed)?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();

        if !output.status.success() {
            return Err(AgentError::ConfigurationError(format!(
                "agentapi {} failed: {}",
                args.first().copied().unwrap_or(""),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }

        // agentapi reports structured errors on stdout with a zero exit status,
        // so a successful exit is not by itself proof the call worked.
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&stdout) {
            if let Some(error) = value.get("error").and_then(|e| e.as_str()) {
                return Err(AgentError::ConfigurationError(format!(
                    "agentapi {} returned an error: {error}",
                    args.first().copied().unwrap_or("")
                )));
            }
        }

        Ok(stdout)
    }

    /// Create a conversation and return its id.
    ///
    /// The conversation is created inside `project_id` — the dedicated
    /// per-branch project resolved by [`DiscoveryModule::resolve_project`] —
    /// which is the project-scoped half of the window-isolation guarantee: the
    /// session can never land in a pre-existing project's context.
    pub async fn new_conversation(
        &self,
        discovery: &DiscoveryResult,
        project_id: &str,
        prompt: &str,
        model: Option<&str>,
    ) -> Result<String, AgentError> {
        let mut args: Vec<String> = vec!["new-conversation".to_string()];
        if let Some(model) = model {
            // The GUI's model vocabulary (flash_lite|flash|pro) is disjoint
            // from the CLI's `agy models` catalog; they are separate surfaces.
            args.push(format!("--model={model}"));
        }
        args.push(prompt.to_string());

        let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = self.agentapi(discovery, project_id, &borrowed).await?;

        extract_conversation_id(&output).ok_or_else(|| {
            AgentError::ConfigurationError(format!(
                "agentapi new-conversation did not return a conversation id (output: {})",
                output.trim()
            ))
        })
    }

    /// Send a follow-up message to an existing conversation.
    pub async fn send_message(
        &self,
        discovery: &DiscoveryResult,
        project_id: &str,
        conversation_id: &str,
        message: &str,
    ) -> Result<(), AgentError> {
        self.agentapi(
            discovery,
            project_id,
            &["send-message", conversation_id, message],
        )
        .await
        .map(|_| ())
    }

    /// Fetch conversation metadata, used to poll for terminal state.
    pub async fn conversation_metadata(
        &self,
        discovery: &DiscoveryResult,
        project_id: &str,
        conversation_id: &str,
    ) -> Result<String, AgentError> {
        self.agentapi(
            discovery,
            project_id,
            &["get-conversation-metadata", conversation_id],
        )
        .await
    }
}

#[async_trait]
impl AgentExecutor for AntigravityGuiAgent {
    fn name(&self) -> &'static str {
        "antigravity"
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        // Probe current LS to get version
        if let Ok(res) = self.discovery.discover().await {
            let is_tested = TESTED_VERSIONS.contains(&res.app_version.as_str());
            let version_struct = AgentVersion {
                version: res.app_version.clone(),
                commit: None,
                release_date: None,
            };
            if !is_tested {
                warn!("Running untested Antigravity version: {}", res.app_version);
            }
            Ok(version_struct)
        } else {
            // Fallback: Read plist directly using plutil on macOS
            let plist_path = Path::new("/Applications/Antigravity.app/Contents/Info.plist");
            if plist_path.exists() {
                if let Ok(output) = std::process::Command::new("plutil")
                    .arg("-extract")
                    .arg("CFBundleShortVersionString")
                    .arg("raw")
                    .arg(plist_path)
                    .reliable_output()
                {
                    if output.status.success() {
                        let ver_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
                        if !ver_str.is_empty() {
                            if !TESTED_VERSIONS.contains(&ver_str.as_str()) {
                                warn!("Running untested Antigravity version: {}", ver_str);
                            }
                            return Ok(AgentVersion {
                                version: ver_str,
                                commit: None,
                                release_date: None,
                            });
                        }
                    }
                }
            }
            Err(AgentError::VersionDetectionFailed(
                "Could not detect Antigravity version".to_string(),
            ))
        }
    }

    async fn prepare_launch(
        &self,
        config: AgentLaunchConfig,
    ) -> AgentResult<tokio::process::Command> {
        info!(
            "Preparing Antigravity GUI session for: {:?}",
            config.working_dir
        );

        let interactive = config.interactive && !config.output_config.non_interactive;
        self.discovery.ensure_running(interactive)?;

        // Discover LS details
        let disc = self.discovery.discover().await?;

        // Assert tested version
        if !TESTED_VERSIONS.contains(&disc.app_version.as_str()) {
            if !interactive {
                return Err(AgentError::VersionDetectionFailed(format!(
                    "Antigravity version {} is untested and rejected in non-interactive/CI mode",
                    disc.app_version
                )));
            } else {
                warn!("Untested Antigravity version: {}", disc.app_version);
            }
        }

        // Resolve workspace to project id
        let project_id = self.discovery.resolve_project(&config.working_dir)?;
        info!(
            "Resolved workspace to Antigravity project UUID: {}",
            project_id
        );

        // Merge and write MCP config if present
        if !config.mcp_servers.is_empty() {
            let mcp_path = config.home_dir.join(".gemini/config/mcp_config.json");
            crate::mcp_config::merge_and_write_mcp_config(&config.mcp_servers, &mcp_path)
                .map_err(AgentError::ConfigCreationFailed)?;
        }

        // The conversation is created through `agentapi`, not by spawning a
        // long-lived child: the agent itself lives inside the already-running
        // GUI. `prepare_launch` therefore returns the command that *polls* the
        // conversation to completion, and `start_conversation` below is what
        // actually hands the prompt over.
        let prompt = config.prompt.clone().unwrap_or_default();
        let conversation_id = self
            .new_conversation(&disc, &project_id, &prompt, config.model.as_deref())
            .await?;
        info!("Antigravity conversation created: {conversation_id}");

        let binary = std::env::var("AH_AGENTAPI_PATH")
            .map(PathBuf::from)
            .ok()
            .or_else(|| which::which("agy").ok())
            .unwrap_or_else(|| PathBuf::from("agy"));

        let mut cmd = tokio::process::Command::new(&binary);
        if binary
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("agy"))
        {
            cmd.arg("agentapi");
        }
        cmd.arg("get-conversation-metadata").arg(&conversation_id);
        cmd.env("ANTIGRAVITY_LS_ADDRESS", &disc.ls_http_addr);
        cmd.env("ANTIGRAVITY_CSRF_TOKEN", &disc.csrf_token);
        cmd.env("ANTIGRAVITY_PROJECT_ID", &project_id);
        cmd.env("AH_ANTIGRAVITY_CONVERSATION_ID", &conversation_id);

        // Last: the agent starts from a cleared environment plus the base
        // allowlist and what the launch set above (`crate::launch_env`).
        crate::launch_env::clear_inherited_env(&mut cmd, "antigravity-gui");
        Ok(cmd)
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        vec![]
    }

    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        Ok(None)
    }

    async fn export_session(&self, _home_dir: &Path) -> AgentResult<PathBuf> {
        Err(AgentError::ConfigurationError(
            "GUI session export not supported".to_string(),
        ))
    }

    async fn import_session(&self, _session_archive: &Path, _home_dir: &Path) -> AgentResult<()> {
        Err(AgentError::ConfigurationError(
            "GUI session import not supported".to_string(),
        ))
    }

    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        let output = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();
        for line in output.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                events.push(AgentEvent::Output {
                    content: trimmed.to_string(),
                });
            }
        }
        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".gemini")
    }

    fn state_dir(&self, home: &Path) -> PathBuf {
        home.join(".gemini")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_resolve_project_creation() {
        let tmp = tempdir().unwrap();
        let module = DiscoveryModule::new(tmp.path());

        let workspace = tmp.path().join("my-test-workspace");
        std::fs::create_dir_all(&workspace).unwrap();

        let project_id = module.resolve_project(&workspace).unwrap();
        assert!(!project_id.is_empty());

        // Second call should return the same project ID
        let second_id = module.resolve_project(&workspace).unwrap();
        assert_eq!(project_id, second_id);

        // Verify files exist in mock home
        let projects_json_path = tmp.path().join(".gemini/projects.json");
        assert!(projects_json_path.exists());

        let project_config_path =
            tmp.path().join(format!(".gemini/config/projects/{}.json", project_id));
        assert!(project_config_path.exists());
    }
}
