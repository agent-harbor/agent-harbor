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
                // Antigravity 2.39.0 keeps the token out of argv and hands it
                // to the language server in its environment instead
                // (`LS_CSRF_TOKEN_ENV`); read it there, and the version from
                // argv, when the table above did not load them.
                if csrf.is_none() && name.contains("language_server") {
                    if let Some(handshake) = language_server_handshake(pid.as_u32()) {
                        csrf = handshake.csrf_token;
                        app_version = app_version.or(handshake.app_version);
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
        for log_dir in self.paths.log_dirs() {
            if let Ok(entries) = std::fs::read_dir(log_dir) {
                for entry in entries.flatten() {
                    if let Ok(content) = std::fs::read_to_string(entry.path()) {
                        if let Some(port) = http_port_for_pid(&content, target_pid) {
                            return Some(port);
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

/// The HTTP port the language server `pid` reported in `log`, the text of
/// one of the application's log files.
///
/// The application logs `Starting language server process with pid <pid>`
/// when it starts a server, and the server then logs `Language server
/// listening on random port at <port> for HTTP` (Antigravity 2.41.x,
/// `language_server.log`). A profile that outlives one run keeps the lines of
/// earlier runs in the same file, so the port is the first one logged after
/// the last start line naming `pid`, and before the next start line; a
/// file whose start lines name other servers only answers `None`. A log
/// without any start line (the 2.2.x format) answers its first HTTP port
/// when it is the server's own log (`server.go:529]`), as before.
pub fn http_port_for_pid(log: &str, pid: u32) -> Option<u16> {
    const START: &str = "Starting language server process with pid ";
    let port_line =
        Regex::new(r"Language server listening on random port at (\d+) for HTTP\b").ok()?;
    let first_port =
        |text: &str| port_line.captures(text).and_then(|found| found[1].parse::<u16>().ok());
    let starts: Vec<(usize, &str)> = log.match_indices(START).collect();
    if starts.is_empty() {
        return log.contains("server.go:529]").then(|| first_port(log)).flatten();
    }
    let named = |at: usize| {
        let digits: String =
            log[at + START.len()..].chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    };
    let (index, (at, _)) =
        starts.iter().enumerate().rev().find(|(_, (at, _))| named(*at) == Some(pid))?;
    let end = starts.get(index + 1).map_or(log.len(), |(next, _)| *next);
    first_port(&log[*at..end])
}

/// The variable through which Antigravity's Electron main hands the language
/// server its admin CSRF token (2.39.0: `dist/languageServer.js`,
/// `env['ANTIGRAVITY_SERVER_CSRF_TOKEN'] = csrf`, "so they are never exposed
/// in `ps`"); 2.2.1 passed it as `--csrf_token` instead.
pub const LS_CSRF_TOKEN_ENV: &str = "ANTIGRAVITY_SERVER_CSRF_TOKEN";

/// What one language-server process tells about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LanguageServerHandshake {
    /// Its CSRF token, from `--csrf_token` or [`LS_CSRF_TOKEN_ENV`].
    pub csrf_token: Option<String>,
    /// The application version it was started for (`--override_ide_version`).
    pub app_version: Option<String>,
}

/// Read the handshake of the language server `pid` from its argv and its
/// environment. Only a process of the caller's own user exposes its
/// environment (`KERN_PROCARGS2` on macOS), which is the case for the
/// application the user runs. `None` when the process is gone.
pub fn language_server_handshake(pid: u32) -> Option<LanguageServerHandshake> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, UpdateKind};
    let mut sys = System::new();
    let target = Pid::from_u32(pid);
    // One process's argv and environment, which `ah_proc_contain::identity`
    // does not read. The application runs on macOS, where sysinfo reads that
    // one pid (`KERN_PROCARGS2`), not the whole table.
    #[allow(clippy::disallowed_methods)]
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::new()
            .with_cmd(UpdateKind::Always)
            .with_environ(UpdateKind::Always),
    );
    let process = sys.process(target)?;
    let argv: Vec<String> =
        process.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let flag = |name: &str| {
        argv.iter().position(|arg| arg == name).and_then(|at| argv.get(at + 1)).cloned()
    };
    let from_env = process.environ().iter().find_map(|entry| {
        entry
            .to_string_lossy()
            .strip_prefix(LS_CSRF_TOKEN_ENV)
            .and_then(|rest| rest.strip_prefix('='))
            .map(str::to_string)
    });
    Some(LanguageServerHandshake {
        csrf_token: flag("--csrf_token").or(from_env).filter(|t| !t.is_empty()),
        app_version: flag("--override_ide_version"),
    })
}

/// An Antigravity application started on a profile of its own: a fresh
/// `HOME` (which also holds `~/.gemini`, where the application and its
/// language server keep their state), `CFFIXED_USER_HOME` (so `~/Library`
/// paths such as its logs resolve there), and a Chromium `--user-data-dir`.
///
/// This is how a test, or a later headless executor, runs the real
/// application without the user's profile or login: measured on Antigravity
/// 2.39.0 (SAC-M9), nothing is written under the user's `~/.gemini` or
/// `~/Library/Application Support`. One write escapes it: macOS's preferences
/// daemon ignores `HOME`, so Chromium's three `NSUserDefaults` keys
/// (`AppleTextDirection`, `NSForceRightToLeftWritingDirection`,
/// `NSTreatUnknownArgumentsAsOpen`) land in the user's
/// `~/Library/Preferences/com.google.antigravity.plist`
/// ([`PREFERENCES_DOMAIN`]); a caller that must leave no trace removes that
/// domain when it created it.
///
/// The instance never updates itself (see [`Self::start`]): its own
/// `autoCheckForUpdates` setting is off, and Chromium, where the updater
/// runs, has no network beyond loopback, so the updater can neither check
/// for, download nor install a release.
///
/// The language server's network is **not** contained. It gets the same
/// proxy in `HTTPS_PROXY`/`HTTP_PROXY`, and some of its clients use it, but
/// its OAuth token refresh ignores them: on 2.41.1, with a dummy token in the
/// isolated home, it reached Google's token endpoint
/// (`issues/2026-12-16-the-isolated-antigravity-instances-language-server-reaches-google-although-it-is-meant-to-have-no-network.org`).
/// Without a stored token no request of it was seen to get through.
///
/// The login: `--use-mock-keychain` covers Chromium's own storage only; the
/// instance reaches no stored login of the user's because of the private
/// `HOME` (a private home or profile starts the app signed out). The
/// instance is not signed in, so its chat (and with it the slash-command
/// menu) is not
/// available; its language server still answers the customization queries
/// ([`LanguageServerClient`]).
pub struct IsolatedInstance {
    child: std::process::Child,
    home: PathBuf,
    user_data_dir: PathBuf,
}

/// A proxy no request gets through: the discard port on loopback, where
/// nothing listens, so every connection through it is refused.
const NO_NETWORK_PROXY: &str = "http://127.0.0.1:9";

/// The preferences domain Antigravity's Chromium writes through `cfprefsd`.
pub const PREFERENCES_DOMAIN: &str = "com.google.antigravity";

/// The application's settings store in its Chromium profile
/// (`app.getPath('userData')/app_storage.json`, a JSON object of string
/// values; Antigravity 2.41.1's `paths.getAppStoragePath`).
pub const APP_STORAGE_FILE: &str = "app_storage.json";

/// The application's own switch for its update checks (2.41.1's
/// `SettingKey.AUTO_CHECK_FOR_UPDATES`, default `true`). Ten seconds after
/// the first window opens it reads the setting, and with `"false"` it logs
/// [`UPDATE_CHECKS_OFF_LOG_LINE`] and never asks for a release.
pub const AUTO_CHECK_FOR_UPDATES_SETTING: &str = "autoCheckForUpdates";

/// What the application logs in `main.log` once it has read
/// [`AUTO_CHECK_FOR_UPDATES_SETTING`] as off (2.41.1's
/// `stopAutoUpdateChecks`).
pub const UPDATE_CHECKS_OFF_LOG_LINE: &str = "[AutoUpdater] Stopping auto update checks";

/// Whether the settings store `app_storage` (the text of a profile's
/// [`APP_STORAGE_FILE`]) turns the application's update checks off: its
/// [`AUTO_CHECK_FOR_UPDATES_SETTING`] is `"false"` (the application stores
/// its settings as strings) or `false`. A store that is not a JSON object,
/// lacks the setting or holds anything else is refused, with the reason: an
/// instance started on it could check for, download and install a release.
pub fn check_update_checks_off(app_storage: &str) -> Result<(), String> {
    let store: serde_json::Value = serde_json::from_str(app_storage)
        .map_err(|e| format!("the settings store is not JSON: {e}"))?;
    let store = store.as_object().ok_or("the settings store is not a JSON object")?;
    match store.get(AUTO_CHECK_FOR_UPDATES_SETTING) {
        Some(serde_json::Value::String(value)) if value == "false" => Ok(()),
        Some(serde_json::Value::Bool(false)) => Ok(()),
        Some(other) => Err(format!(
            "{AUTO_CHECK_FOR_UPDATES_SETTING} is {other}, not \"false\": the application would \
             check for updates"
        )),
        None => Err(format!(
            "{AUTO_CHECK_FOR_UPDATES_SETTING} is missing, and the application checks for updates \
             by default"
        )),
    }
}

/// A profile of the application that already exists and outlives a session:
/// one an operator signed in to once (`scripts/antigravity-signin-profile.sh`
/// makes one), which a test then reuses without copying anything out of it.
///
/// Its layout: `home/` (the `HOME` and `CFFIXED_USER_HOME` the application
/// runs with, which holds its `~/.gemini` and the login), `user-data/` (the
/// Chromium `--user-data-dir`, whose [`APP_STORAGE_FILE`] must turn the
/// update checks off). Opening it reads that one settings file and checks
/// that the directories exist; nothing in the profile is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExistingProfile {
    /// The profile's directory.
    pub root: PathBuf,
    /// `root/home`.
    pub home: PathBuf,
    /// `root/user-data`.
    pub user_data_dir: PathBuf,
}

impl ExistingProfile {
    /// Open the profile at `root` (an absolute path), refusing one that is
    /// incomplete or whose update checks are not off
    /// ([`check_update_checks_off`]).
    pub fn open(root: &Path) -> Result<Self, String> {
        if !root.is_absolute() {
            return Err(format!("{} is not an absolute path", root.display()));
        }
        let profile = Self {
            root: root.to_path_buf(),
            home: root.join("home"),
            user_data_dir: root.join("user-data"),
        };
        for dir in [&profile.root, &profile.home, &profile.user_data_dir] {
            if !dir.is_dir() {
                return Err(format!("{} is not a directory", dir.display()));
            }
        }
        let store = profile.user_data_dir.join(APP_STORAGE_FILE);
        let text =
            std::fs::read_to_string(&store).map_err(|e| format!("{}: {e}", store.display()))?;
        check_update_checks_off(&text).map_err(|e| format!("{}: {e}", store.display()))?;
        Ok(profile)
    }
}

/// The URL scheme the application registers for its deep links
/// (`protocolSchemeFor(app.getName())` in 2.41.x's `dist/main.js`).
pub const URL_SCHEME: &str = "antigravity";

/// The deep link that opens the application's home page on the project
/// `project_id`, with an empty composer: `antigravity://open?project=<id>`.
/// Antigravity 2.41.3's window reads `project` from an `open` link (its
/// deep-link listener, for a signed-in user) and selects that project for
/// the next conversation; given on the command line, the link is read once
/// the window is up. `None` for an id that is not a UUID-like token
/// (letters, digits, `-`), which no link carries.
pub fn open_project_link(project_id: &str) -> Option<String> {
    let valid =
        !project_id.is_empty() && project_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid.then(|| format!("{URL_SCHEME}://open?project={project_id}"))
}

/// A project of the application for one workspace folder, registered in a
/// home's `.gemini/config/projects/<id>.json` in the form the language
/// server reads (`exa.project_pb.Project` as JSON: `id`, `name`,
/// `projectResources.resources[].folderUri`; read back by `ReadProjects` on
/// 2.41.3 when the file exists at start). A conversation started in it runs
/// in that folder, so the folder's `.agents/skills` and `.agents/rules` are
/// loaded. The registration is the caller's: remove it with
/// [`LanguageServerClient::delete_project`] while the application runs, or
/// [`Self::remove`] after it quit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceProject {
    /// The project's id (a fresh UUID).
    pub id: String,
    /// Its file.
    pub path: PathBuf,
}

impl WorkspaceProject {
    /// Register `workspace` (an absolute directory) as the project `name`
    /// in `home`. The file is created new; an existing one is never
    /// replaced.
    pub fn register(home: &Path, workspace: &Path, name: &str) -> std::io::Result<Self> {
        use std::io::Write as _;
        let folder_uri = url::Url::from_directory_path(workspace)
            .map_err(|()| {
                std::io::Error::other(format!(
                    "{} is not an absolute directory",
                    workspace.display()
                ))
            })?
            .as_str()
            .trim_end_matches('/')
            .to_string();
        let id = uuid::Uuid::new_v4().to_string();
        let dir = AntigravityPaths::new(home).projects_config_dir();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{id}.json"));
        let project = serde_json::json!({
            "id": id,
            "name": name,
            "projectResources": { "resources": [ { "folderUri": folder_uri } ] },
        });
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        file.write_all(
            serde_json::to_string_pretty(&project)
                .map_err(std::io::Error::other)?
                .as_bytes(),
        )?;
        Ok(Self { id, path })
    }

    /// Remove the project's file; `false` when it was already gone.
    pub fn remove(&self) -> std::io::Result<bool> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// The application bundle `ah antigravity` reaches.
pub const APP_BUNDLE: &str = "/Applications/Antigravity.app";

/// The lines of a `ps -axo pid=,command=` listing whose command runs from
/// inside `bundle` (the application, its Chromium helpers, its language
/// server): any of them means an instance is running.
pub fn bundle_processes(ps_listing: &str, bundle: &Path) -> Vec<String> {
    let inside = format!("{}/", bundle.display());
    ps_listing
        .lines()
        .filter(|line| {
            line.trim_start()
                .split_once(char::is_whitespace)
                .is_some_and(|(_, command)| command.trim_start().starts_with(&inside))
        })
        .map(|line| line.trim().to_string())
        .collect()
}

/// An update the application's updater staged in `home` (the `HOME` it runs
/// with): electron-updater's download (`Library/Caches/com.google.antigravity/pending`)
/// or Squirrel.Mac's state and unpacked copy for `ShipIt`
/// (`Library/Caches/com.google.antigravity.ShipIt/ShipItState.plist`,
/// `update.*`), the places the 2.39.0 update used. `ShipIt` installs it over
/// the bundle when the application quits.
pub fn staged_update(home: &Path) -> Option<PathBuf> {
    let caches = home.join("Library/Caches");
    let pending = caches.join("com.google.antigravity/pending");
    if pending.exists() {
        return Some(pending);
    }
    let shipit = caches.join("com.google.antigravity.ShipIt");
    let state = shipit.join("ShipItState.plist");
    if state.exists() {
        return Some(state);
    }
    std::fs::read_dir(&shipit)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("update."))
        })
}

impl IsolatedInstance {
    /// Start the application executable `executable` (for example
    /// `/Applications/Antigravity.app/Contents/MacOS/Antigravity`) with
    /// `home` as its home and `user_data_dir` as its Chromium profile. Both
    /// directories must exist, and `user_data_dir` must not hold a settings
    /// store yet ([`APP_STORAGE_FILE`]): the instance's settings are written
    /// here, so its update checks are off before the application starts.
    pub fn start(executable: &Path, home: &Path, user_data_dir: &Path) -> std::io::Result<Self> {
        // The application's own switch, off (first layer). Its updater
        // (electron-updater, `autoDownload` and `autoInstallOnAppQuit` on)
        // otherwise downloads a newer release into this home and installs it
        // over `/Applications` when the application quits: measured on
        // 2.39.0 (SAC-M9, 2026-12-16), whose first isolated run left 2.41.1
        // installed. `create_new`: a store that is already there is not ours
        // to rewrite, and starting without the switch is refused.
        use std::io::Write as _;
        let mut store = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(user_data_dir.join(APP_STORAGE_FILE))?;
        store.write_all(
            serde_json::json!({ AUTO_CHECK_FOR_UPDATES_SETTING: "false" })
                .to_string()
                .as_bytes(),
        )?;
        drop(store);
        Self::spawn(executable, home, user_data_dir, &[])
    }

    /// Start the application executable on `profile`, an existing profile
    /// it has run on before (an operator's sign-in among its state), with
    /// the isolation of [`Self::start`]: the profile's home, its Chromium
    /// profile, no network beyond loopback for Chromium. Nothing in the
    /// profile is written by this call (its settings store is only read):
    /// the update switch is checked again right before the start, and a
    /// store that does not turn the update checks off is refused
    /// ([`check_update_checks_off`]). `extra_args` follow the isolation
    /// switches (for example an [`open_project_link`]).
    pub fn start_on_profile(
        executable: &Path,
        profile: &ExistingProfile,
        extra_args: &[String],
    ) -> std::io::Result<Self> {
        let store = std::fs::read_to_string(profile.user_data_dir.join(APP_STORAGE_FILE))?;
        check_update_checks_off(&store).map_err(std::io::Error::other)?;
        Self::spawn(
            executable,
            &profile.home,
            &profile.user_data_dir,
            extra_args,
        )
    }

    fn spawn(
        executable: &Path,
        home: &Path,
        user_data_dir: &Path,
        extra_args: &[String],
    ) -> std::io::Result<Self> {
        let child = std::process::Command::new(executable)
            .arg(format!("--user-data-dir={}", user_data_dir.display()))
            .arg("--use-mock-keychain")
            .arg("--password-store=basic")
            // No network beyond loopback for Chromium (second layer, should
            // the setting above stop being read): its requests, the
            // updater's among them, go to a proxy that refuses every
            // connection (loopback bypasses it, so the window still loads
            // from the language server). The language server gets the
            // proxy variables too, which some of its clients honour and its
            // OAuth token refresh ignores (see the type's documentation).
            .arg(format!("--proxy-server={NO_NETWORK_PROXY}"))
            .env("HTTPS_PROXY", NO_NETWORK_PROXY)
            .env("HTTP_PROXY", NO_NETWORK_PROXY)
            .env("NO_PROXY", "127.0.0.1,localhost")
            .args(extra_args)
            .env("HOME", home)
            .env("CFFIXED_USER_HOME", home)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        Ok(Self {
            child,
            home: home.to_path_buf(),
            user_data_dir: user_data_dir.to_path_buf(),
        })
    }

    /// The application's process id.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The home the instance runs with.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The Chromium profile the instance runs with.
    pub fn user_data_dir(&self) -> &Path {
        &self.user_data_dir
    }

    /// The language-server processes the application started (its direct
    /// children named `language_server`).
    pub fn language_servers(&self) -> Vec<u32> {
        let mut sys = System::new();
        // The children of one process: sysinfo has no query by parent, so
        // this scan reads the whole table and keeps the application's
        // `language_server` children.
        #[allow(clippy::disallowed_methods)]
        sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
        let parent = sysinfo::Pid::from_u32(self.pid());
        sys.processes()
            .iter()
            .filter(|(_, process)| {
                process.parent() == Some(parent)
                    && process.name().to_string_lossy().contains("language_server")
            })
            .map(|(pid, _)| pid.as_u32())
            .collect()
    }

    /// Wait up to `timeout` for the language server to report its HTTP port
    /// in the instance's own log, and return the discovery handshake.
    pub async fn discover(
        &self,
        timeout: std::time::Duration,
    ) -> Result<DiscoveryResult, AgentError> {
        let discovery = DiscoveryModule::new(&self.home);
        let deadline = std::time::Instant::now() + timeout;
        loop {
            for pid in self.language_servers() {
                let port = discovery.find_port_for_pid(pid);
                let handshake = language_server_handshake(pid);
                if let (
                    Some(port),
                    Some(LanguageServerHandshake {
                        csrf_token: Some(csrf_token),
                        app_version,
                    }),
                ) = (port, handshake)
                {
                    return Ok(DiscoveryResult {
                        ls_http_addr: format!("127.0.0.1:{port}"),
                        csrf_token,
                        app_version: app_version.unwrap_or_default(),
                        pid,
                    });
                }
            }
            if std::time::Instant::now() >= deadline {
                return Err(AgentError::VersionDetectionFailed(format!(
                    "the Antigravity instance {} reported no language server port and token \
                     within {timeout:?}",
                    self.pid()
                )));
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }

    /// Stop the application and the language servers it started (they
    /// outlive a `SIGTERM` of the application: measured on 2.39.0), and wait
    /// for the application to exit. Only these processes are signalled.
    pub fn stop(mut self) -> std::io::Result<()> {
        let servers = self.language_servers();
        terminate(self.pid());
        for _ in 0..40 {
            if self.child.try_wait()?.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        if self.child.try_wait()?.is_none() {
            self.child.kill()?;
            self.child.wait()?;
        }
        for pid in servers {
            // A server is the application's own child: signalled only when it
            // is still a language server of this instance's home.
            if language_server_home(pid).as_deref() == Some(self.home.as_path()) {
                terminate(pid);
            }
        }
        Ok(())
    }
}

/// `SIGTERM` to one process, never to a group, PID 0 or 1, or this process.
fn terminate(pid: u32) {
    if pid <= 1 || pid == std::process::id() {
        return;
    }
    let _ = std::process::Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// The `HOME` the process `pid` runs with, when it is readable.
fn language_server_home(pid: u32) -> Option<PathBuf> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, UpdateKind};
    let mut sys = System::new();
    let target = Pid::from_u32(pid);
    // One process's environment, as in `language_server_handshake`.
    #[allow(clippy::disallowed_methods)]
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::new().with_environ(UpdateKind::Always),
    );
    sys.process(target)?
        .environ()
        .iter()
        .find_map(|entry| entry.to_string_lossy().strip_prefix("HOME=").map(PathBuf::from))
}

/// A customization the language server loaded for a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedCustomization {
    /// The skill's name, or the rule's file name.
    pub name: String,
    /// The file it was loaded from.
    pub path: PathBuf,
    /// A rule's trigger as the server parsed it (`CORTEX_MEMORY_TRIGGER_*`);
    /// `None` for a skill.
    pub trigger: Option<String>,
    /// A rule's globs (empty for any other trigger).
    pub globs: Vec<String>,
}

/// A client of one Antigravity language server's Connect API
/// (`exa.language_server_pb.LanguageServerService`, JSON over HTTP on the
/// port the server logs, the CSRF token in `x-codeium-csrf-token`). These
/// are the queries the application's own UI makes; measured on 2.39.0,
/// `GetAllSkills` and `GetAllRules` answer without a sign-in, while
/// `GetSlashCommands` needs a model, which needs one.
pub struct LanguageServerClient {
    base: String,
    csrf_token: String,
    http: reqwest::Client,
}

impl LanguageServerClient {
    /// A client of the server `discovery` found.
    pub fn new(discovery: &DiscoveryResult) -> Self {
        Self {
            base: format!("http://{}", discovery.ls_http_addr),
            csrf_token: discovery.csrf_token.clone(),
            // Loopback only: a proxy of the caller's environment must not
            // carry the token anywhere.
            http: reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    async fn call(
        &self,
        method: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, AgentError> {
        let url = format!(
            "{}/exa.language_server_pb.LanguageServerService/{method}",
            self.base
        );
        let response = self
            .http
            .post(&url)
            .header("x-codeium-csrf-token", &self.csrf_token)
            .json(&body)
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| AgentError::ConfigurationError(format!("{method}: {e}")))?;
        let status = response.status();
        let value: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AgentError::ConfigurationError(format!("{method}: {e}")))?;
        if !status.is_success() || value.get("code").is_some() {
            return Err(AgentError::ConfigurationError(format!(
                "{method} answered {status}: {value}"
            )));
        }
        Ok(value)
    }

    /// The skills (the `/<name>` commands) the server loads for `workspace`.
    pub async fn skills(&self, workspace: &Path) -> Result<Vec<LoadedCustomization>, AgentError> {
        let value = self.call("GetAllSkills", workspace_request(workspace)).await?;
        Ok(value
            .get("skills")
            .and_then(|skills| skills.as_array())
            .into_iter()
            .flatten()
            .map(|skill| LoadedCustomization {
                name: json_str(skill, "name"),
                path: PathBuf::from(json_str(skill, "path")),
                trigger: None,
                globs: Vec::new(),
            })
            .collect())
    }

    /// The rules the server loads for `workspace`.
    pub async fn rules(&self, workspace: &Path) -> Result<Vec<LoadedCustomization>, AgentError> {
        let value = self.call("GetAllRules", workspace_request(workspace)).await?;
        Ok(value
            .get("memories")
            .and_then(|memories| memories.as_array())
            .into_iter()
            .flatten()
            .map(|memory| {
                let scope = memory.pointer("/scope/projectScope");
                LoadedCustomization {
                    name: json_str(memory, "title"),
                    path: PathBuf::from(json_str(memory, "absolutePath")),
                    trigger: scope
                        .and_then(|scope| scope.get("trigger"))
                        .and_then(|t| t.as_str())
                        .map(str::to_string),
                    globs: scope
                        .and_then(|scope| scope.get("globs"))
                        .and_then(|g| g.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|g| g.as_str())
                        .filter(|g| !g.is_empty())
                        .map(str::to_string)
                        .collect(),
                }
            })
            .collect())
    }
}

impl LanguageServerClient {
    /// Remove the project `id` (`DeleteProject`; 2.41.3 deletes its file
    /// under `~/.gemini/config/projects`).
    pub async fn delete_project(&self, id: &str) -> Result<(), AgentError> {
        self.call("DeleteProject", serde_json::json!({ "id": id })).await.map(|_| ())
    }

    /// Whether the application trusts the project `id`'s folders
    /// (`GetProjectTrustStatus`), when it says.
    pub async fn project_trusted(&self, id: &str) -> Result<Option<bool>, AgentError> {
        let value = self
            .call(
                "GetProjectTrustStatus",
                serde_json::json!({ "projectId": id }),
            )
            .await?;
        Ok(value.pointer("/status/isProjectTrusted").and_then(|v| v.as_bool()))
    }

    /// The ids of the conversations the server holds
    /// (`GetAllCascadeTrajectories`).
    pub async fn conversation_ids(&self) -> Result<std::collections::BTreeSet<String>, AgentError> {
        let value = self.call("GetAllCascadeTrajectories", serde_json::json!({})).await?;
        Ok(conversation_ids_in(&value))
    }

    /// One conversation, its steps included (`GetCascadeTrajectory`).
    pub async fn conversation(&self, id: &str) -> Result<serde_json::Value, AgentError> {
        self.call(
            "GetCascadeTrajectory",
            serde_json::json!({ "cascadeId": id }),
        )
        .await
    }

    /// The slash commands the chat box offers for `workspace`
    /// (`GetSlashCommands`), in the conversation `conversation` when given
    /// (the server resolves the model from it; without one it needs a
    /// model, which needs a sign-in).
    pub async fn slash_commands(
        &self,
        workspace: &Path,
        conversation: Option<&str>,
    ) -> Result<serde_json::Value, AgentError> {
        let mut request = workspace_request(workspace);
        if let Some(id) = conversation {
            request["cascadeId"] = serde_json::Value::from(id);
        }
        self.call("GetSlashCommands", request).await
    }

    /// The signed-in user's status (`GetUserStatus`). It names the account:
    /// a caller uses it to redact, never to log.
    pub async fn user_status(&self) -> Result<serde_json::Value, AgentError> {
        self.call("GetUserStatus", serde_json::json!({})).await
    }
}

/// The conversation ids in a `GetAllCascadeTrajectories` answer: the keys
/// of its `trajectorySummaries` map (2.41.x), and every UUID-shaped
/// `cascadeId`/`trajectoryId` value, so a change of shape still yields them.
pub fn conversation_ids_in(answer: &serde_json::Value) -> std::collections::BTreeSet<String> {
    fn is_uuid(text: &str) -> bool {
        uuid::Uuid::parse_str(text).is_ok()
    }
    fn visit(value: &serde_json::Value, out: &mut std::collections::BTreeSet<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, inner) in map {
                    if (key == "cascadeId" || key == "trajectoryId")
                        && inner.as_str().is_some_and(is_uuid)
                    {
                        out.insert(inner.as_str().unwrap_or_default().to_string());
                    }
                    visit(inner, out);
                }
            }
            serde_json::Value::Array(items) => {
                for inner in items {
                    visit(inner, out);
                }
            }
            _ => {}
        }
    }
    let mut out = std::collections::BTreeSet::new();
    if let Some(summaries) = answer.get("trajectorySummaries").and_then(|s| s.as_object()) {
        out.extend(summaries.keys().filter(|k| is_uuid(k)).cloned());
    }
    visit(answer, &mut out);
    out
}

fn workspace_request(workspace: &Path) -> serde_json::Value {
    serde_json::json!({ "workspaceUris": [format!("file://{}", workspace.display())] })
}

fn json_str(value: &serde_json::Value, key: &str) -> String {
    value.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_string()
}

/// The command a launch runs once the conversation exists: it prints the
/// conversation's metadata once, then stays until the application's
/// language server `ls_pid` exits (the user quit Antigravity) or the launch
/// is stopped (its signals reach this command). The session lasts that
/// long, so what Agent Harbor delivered for it (the workspace's skills and
/// rules, Shared Agent Configuration delivery rule 3) is torn down when the
/// command exits, not as soon as the conversation is created: the GUI keeps
/// reading the workspace's customizations while the user works in it.
pub fn session_command(
    agentapi: &Path,
    conversation_id: &str,
    ls_pid: u32,
) -> tokio::process::Command {
    // `$2` is `agentapi` for a wrapper named `agy`, empty for a binary that
    // is agentapi itself (tests substitute one).
    const SCRIPT: &str = r#""$1" ${2:+"$2"} get-conversation-metadata "$3"
status=$?
while kill -0 "$4" 2>/dev/null; do sleep 2; done
exit $status"#;
    let subcommand = if agentapi
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("agy"))
    {
        "agentapi"
    } else {
        ""
    };
    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(SCRIPT)
        .arg("ah-antigravity-session")
        .arg(agentapi)
        .arg(subcommand)
        .arg(conversation_id)
        .arg(ls_pid.to_string());
    cmd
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
        // GUI. `prepare_launch` therefore returns the command that reports the
        // conversation and then waits for the application to end
        // (`session_command`); `new_conversation` above is what actually hands
        // the prompt over.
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

        // The session lasts while the application does (`session_command`),
        // so its teardown follows the user's work in the GUI.
        let mut cmd = session_command(&binary, &conversation_id, disc.pid);
        cmd.env("ANTIGRAVITY_LS_ADDRESS", &disc.ls_http_addr);
        cmd.env("ANTIGRAVITY_CSRF_TOKEN", &disc.csrf_token);
        cmd.env("ANTIGRAVITY_PROJECT_ID", &project_id);
        cmd.env("AH_ANTIGRAVITY_CONVERSATION_ID", &conversation_id);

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

    /// The launch's command lasts while the application's language server
    /// does (so Shared Agent Configuration teardown follows the GUI session,
    /// not the conversation's creation), reports the conversation first,
    /// and exits with agentapi's status.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_session_command_waits_for_the_language_server() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempdir().unwrap();
        // A binary that IS agentapi (no `agy` prefix): it records its argv
        // and exits 3.
        let agentapi = tmp.path().join("fake-agentapi");
        let argv_log = tmp.path().join("argv");
        std::fs::write(
            &agentapi,
            format!(
                "#!/bin/sh\necho \"$@\" > '{}'\nexit 3\n",
                argv_log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&agentapi, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The stand-in language server: alive for about three seconds, and
        // reaped as soon as it exits (an unreaped child stays a zombie that
        // `kill -0` still finds, as the application reaps its own server).
        let mut server = std::process::Command::new("sleep").arg("3").spawn().unwrap();
        let server_pid = server.id();
        let reaper = std::thread::spawn(move || server.wait());

        let started = std::time::Instant::now();
        let status = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            session_command(&agentapi, "conv-1", server_pid).status(),
        )
        .await
        .expect("the command ends once the server has exited")
        .unwrap();
        let waited = started.elapsed();
        let _ = reaper.join();

        assert_eq!(status.code(), Some(3), "agentapi's status");
        assert_eq!(
            std::fs::read_to_string(&argv_log).unwrap().trim(),
            "get-conversation-metadata conv-1"
        );
        assert!(
            waited >= std::time::Duration::from_millis(2500),
            "the command lasted only {waited:?}, not while the server ran"
        );
    }

    /// A profile that outlives a run keeps earlier runs' lines: the port is
    /// the one logged after the last start line naming the server, and a
    /// log whose start lines name other servers answers nothing (it used to
    /// answer the first port in the file, a stale one).
    #[test]
    fn the_port_is_read_after_the_servers_own_start_line() {
        let log = "Starting language server process with pid 100\n\
                   I1218 server.go:1591] Language server listening on random port at 5001 for HTTPS (gRPC)\n\
                   I1218 server.go:1591] Language server listening on random port at 5002 for HTTP\n\
                   Starting language server process with pid 1000\n\
                   I1218 server.go:1591] Language server listening on random port at 6002 for HTTP\n\
                   Starting language server process with pid 200\n\
                   I1218 server.go:1591] Language server listening on random port at 7002 for HTTP\n";
        assert_eq!(http_port_for_pid(log, 100), Some(5002));
        assert_eq!(
            http_port_for_pid(log, 1000),
            Some(6002),
            "not 100's, a prefix of it"
        );
        assert_eq!(http_port_for_pid(log, 200), Some(7002));
        assert_eq!(http_port_for_pid(log, 300), None, "another server's log");
        // A pid that started a server in an earlier run too: the last start.
        let reused = format!(
            "{log}Starting language server process with pid 100\n\
             I1218 server.go:1591] Language server listening on random port at 8002 for HTTP\n"
        );
        assert_eq!(
            http_port_for_pid(&reused, 100),
            Some(8002),
            "the last run's"
        );
        // The server was started but has not logged its port yet.
        assert_eq!(
            http_port_for_pid("Starting language server process with pid 300\n", 300),
            None
        );
        // The 2.2.x log: no start line, the server's own line.
        let old =
            "I0717 server.go:529] Language server listening on random port at 50884 for HTTP\n";
        assert_eq!(http_port_for_pid(old, 4), Some(50884));
        assert_eq!(
            http_port_for_pid("listening on random port at 1 for HTTP", 4),
            None
        );
    }

    /// Only a store whose update switch is off is accepted.
    #[test]
    fn the_update_switch_must_be_off() {
        assert!(check_update_checks_off(r#"{"autoCheckForUpdates":"false","x":"1"}"#).is_ok());
        assert!(check_update_checks_off(r#"{"autoCheckForUpdates":false}"#).is_ok());
        for (store, reason) in [
            (r#"{"autoCheckForUpdates":"true"}"#, "not \"false\""),
            (r#"{"autoCheckForUpdates":true}"#, "not \"false\""),
            (r#"{"autoCheckForUpdates":"FALSE"}"#, "not \"false\""),
            (r#"{"other":"false"}"#, "missing"),
            ("[]", "not a JSON object"),
            ("", "not JSON"),
        ] {
            let refused = check_update_checks_off(store).expect_err(store);
            assert!(refused.contains(reason), "{store}: {refused}");
        }
    }

    /// An existing profile opens only with its directories and an update
    /// switch that is off, and opening it writes nothing.
    #[test]
    fn an_existing_profile_is_checked_and_left_as_it_was() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("profile");
        assert!(ExistingProfile::open(&root).unwrap_err().contains("not a directory"));
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("user-data")).unwrap();
        assert!(ExistingProfile::open(&root).unwrap_err().contains(APP_STORAGE_FILE));
        let store = root.join("user-data").join(APP_STORAGE_FILE);
        std::fs::write(&store, r#"{"autoCheckForUpdates":"true"}"#).unwrap();
        assert!(ExistingProfile::open(&root).unwrap_err().contains("not \"false\""));
        std::fs::write(&store, r#"{"autoCheckForUpdates":"false"}"#).unwrap();
        let before = std::fs::read(&store).unwrap();
        let profile = ExistingProfile::open(&root).unwrap();
        assert_eq!(profile.home, root.join("home"));
        assert_eq!(profile.user_data_dir, root.join("user-data"));
        assert_eq!(std::fs::read(&store).unwrap(), before);
        assert_eq!(std::fs::read_dir(root.join("home")).unwrap().count(), 0);
        assert!(ExistingProfile::open(Path::new("relative")).unwrap_err().contains("absolute"));
    }

    /// The deep link names the project, and nothing else gets into it.
    #[test]
    fn the_project_link_carries_only_an_id() {
        assert_eq!(
            open_project_link("3f2b-11aa").as_deref(),
            Some("antigravity://open?project=3f2b-11aa")
        );
        for bad in ["", "a&prompt=x", "a b", "a/b", "../x"] {
            assert_eq!(open_project_link(bad), None, "{bad:?}");
        }
    }

    /// A project is registered in the language server's form, never over an
    /// existing file, and removed once.
    #[test]
    fn a_workspace_project_is_registered_and_removed() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        let workspace = tmp.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let project = WorkspaceProject::register(&home, &workspace, "ws-project").unwrap();
        assert_eq!(
            project.path,
            home.join(format!(".gemini/config/projects/{}.json", project.id))
        );
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&project.path).unwrap()).unwrap();
        assert_eq!(value["id"], project.id.as_str());
        assert_eq!(value["name"], "ws-project");
        assert_eq!(
            value["projectResources"]["resources"][0]["folderUri"],
            format!("file://{}", workspace.display()).as_str()
        );
        assert!(WorkspaceProject::register(&home, Path::new("relative"), "x").is_err());
        assert!(project.remove().unwrap());
        assert!(!project.remove().unwrap());
        assert!(!project.path.exists());
    }

    /// Only processes running from inside the bundle are an instance.
    #[test]
    fn bundle_processes_are_found_by_their_path() {
        let listing = "\
  101 /Applications/Antigravity.app/Contents/MacOS/Antigravity --user-data-dir=/x
  102 /Applications/Antigravity.app/Contents/Resources/bin/language_server --x
  103 /Applications/Antigravity.apps/Contents/MacOS/Other
  104 /usr/bin/grep /Applications/Antigravity.app/Contents/MacOS/Antigravity
  105 /opt/homebrew/bin/agy
";
        let found = bundle_processes(listing, Path::new(APP_BUNDLE));
        assert_eq!(found.len(), 2, "{found:#?}");
        assert!(found[0].starts_with("101 ") && found[1].starts_with("102 "));
        assert!(bundle_processes("", Path::new(APP_BUNDLE)).is_empty());
    }

    /// Each place the updater stages a release is found.
    #[test]
    fn a_staged_update_is_found() {
        let tmp = tempdir().unwrap();
        let home = tmp.path();
        assert_eq!(staged_update(home), None);
        let caches = home.join("Library/Caches");
        let shipit = caches.join("com.google.antigravity.ShipIt");
        std::fs::create_dir_all(&shipit).unwrap();
        assert_eq!(
            staged_update(home),
            None,
            "an empty ShipIt cache stages nothing"
        );
        std::fs::create_dir_all(shipit.join("update.AbCd")).unwrap();
        assert_eq!(staged_update(home), Some(shipit.join("update.AbCd")));
        std::fs::write(shipit.join("ShipItState.plist"), "x").unwrap();
        assert_eq!(staged_update(home), Some(shipit.join("ShipItState.plist")));
        std::fs::create_dir_all(caches.join("com.google.antigravity/pending")).unwrap();
        assert_eq!(
            staged_update(home),
            Some(caches.join("com.google.antigravity/pending"))
        );
    }

    /// Conversation ids come from the summaries' keys and from id fields.
    #[test]
    fn conversation_ids_are_read_from_the_answer() {
        let a = "11111111-2222-3333-4444-555555555555";
        let b = "21111111-2222-3333-4444-555555555555";
        let answer = serde_json::json!({
            "trajectorySummaries": { a: { "summary": "x" }, "not-a-uuid": {} },
            "other": [ { "cascadeId": b }, { "cascadeId": "nope" } ],
        });
        let ids: Vec<String> = conversation_ids_in(&answer).into_iter().collect();
        assert_eq!(ids, [a, b]);
        assert!(conversation_ids_in(&serde_json::json!({})).is_empty());
    }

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
