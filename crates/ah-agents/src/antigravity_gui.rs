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

/// One project file of the application's registry
/// (`~/.gemini/config/projects/<id>.json`, `exa.project_pb.Project` as JSON),
/// as far as the launcher reads it. The registry is the application's own
/// state: the launcher only reads it (SEC-915).
#[derive(Debug, Clone, Deserialize)]
struct ProjectConfig {
    id: String,
    #[serde(rename = "projectResources")]
    project_resources: ProjectResources,
}

#[derive(Debug, Clone, Deserialize)]
struct ProjectResources {
    resources: Vec<ProjectResource>,
}

/// One resource of a project. A resource that is not a folder (no
/// `folderUri`) still counts as one of the project's resources: a project
/// is the workspace's only when the workspace folder is its one resource
/// (SEC-915).
#[derive(Debug, Clone, Deserialize)]
struct ProjectResource {
    #[serde(rename = "folderUri")]
    folder_uri: Option<String>,
}

/// What the application's project registry holds for one workspace folder
/// ([`DiscoveryModule::lookup_project`]). Ids are listed in the order of
/// their project files' names, so the same registry answers the same way on
/// every launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectLookup {
    /// Exactly one project whose only resource is the workspace folder: its
    /// id. Projects that name the folder together with other resources are
    /// not counted.
    Found(String),
    /// No project names the workspace folder.
    NoProject,
    /// No project names the workspace folder alone; these name it together
    /// with other folders (or other resources), and none of them is used.
    WithOtherFolders(Vec<String>),
    /// More than one project's only resource is the workspace folder; none
    /// of them is used.
    Several(Vec<String>),
}

impl ProjectLookup {
    /// The project a launch into `workspace` uses, or why the launch is
    /// refused, naming the remedy (SEC-915).
    fn into_project(self, workspace: &Path) -> Result<String, String> {
        match self {
            Self::Found(id) => Ok(id),
            Self::NoProject => Err(no_project_refusal(workspace)),
            Self::WithOtherFolders(ids) => Err(format!(
                "Antigravity's only projects for {} also name other folders ({}), and a project \
                 is used only when the folder is its one folder: add the folder to Antigravity \
                 as a project of its own (as a user does in the application), then launch \
                 again. Agent Harbor does not register projects in the user's ~/.gemini",
                workspace.display(),
                ids.join(", ")
            )),
            Self::Several(ids) => Err(format!(
                "Antigravity has {} projects for exactly {} ({}): remove the duplicate project \
                 in Antigravity, so that one remains, then launch again",
                ids.len(),
                workspace.display(),
                ids.join(", ")
            )),
        }
    }
}

/// The folder a project resource's `folderUri` names: the URI decoded once,
/// as a `file://` URL (RFC 8089, <https://www.rfc-editor.org/rfc/rfc8089>),
/// into a path, each percent-encoded octet decoded
/// (RFC 3986 § 2.1, <https://www.rfc-editor.org/rfc/rfc3986#section-2.1>).
/// The application writes the folder percent-encoded (2.41.x, as
/// `url::Url::from_directory_path` does); 2.2.x wrote the path verbatim,
/// which decodes to the same folder unless the path holds a `%`.
///
/// `None` when the URI does not name one absolute folder plainly (SEC-915):
/// not a `file` URL, or one with a query or a fragment, or text the URL
/// parser (WHATWG, <https://url.spec.whatwg.org/#concept-basic-url-parser>)
/// would drop or reinterpret rather than decode: a control character, a
/// space at either end, a backslash (a separator there), a `.` or `..`
/// segment, plain or encoded (the parser collapses those textually, which
/// is not the folder a symbolic link on the way leads to), or an encoded
/// separator inside a segment.
fn project_folder(folder_uri: &str) -> Option<PathBuf> {
    if folder_uri.trim() != folder_uri || folder_uri.chars().any(|c| c.is_control() || c == '\\') {
        return None;
    }
    let unclear_segment = |segment: &str| {
        let segment = segment.to_ascii_lowercase();
        matches!(
            segment.as_str(),
            "." | "%2e" | ".." | ".%2e" | "%2e." | "%2e%2e"
        ) || segment.contains("%2f")
            || (cfg!(windows) && segment.contains("%5c"))
    };
    if folder_uri.split('/').any(unclear_segment) {
        return None;
    }
    let url = url::Url::parse(folder_uri).ok()?;
    if url.scheme() != "file" || url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    url.to_file_path().ok()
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

    /// The id of the application's existing project for exactly
    /// `workspace_dir` ([`Self::lookup_project`] answers
    /// [`ProjectLookup::Found`]), and `None` otherwise: no project, only
    /// projects that also name other folders, or more than one project of
    /// exactly that folder.
    pub fn find_project(&self, workspace_dir: &Path) -> Option<String> {
        match self.lookup_project(workspace_dir) {
            ProjectLookup::Found(id) => Some(id),
            _ => None,
        }
    }

    /// What the application's project registry
    /// (`~/.gemini/config/projects/*.json`, the files its language server
    /// reads back with `ReadProjects`) holds for `workspace_dir`. A project
    /// is the workspace's only when its resources are exactly one folder,
    /// `workspace_dir` itself: a project of a parent directory is not one,
    /// nor is a project that names other folders too (the session must not
    /// land in a pre-existing project's wider context), and when several
    /// projects are the workspace's, none is chosen.
    ///
    /// Each project folder is its `folderUri` decoded once into a path
    /// (`project_folder`) and compared with `workspace_dir` exactly, as
    /// `Path`s (component by component: a trailing or doubled separator
    /// makes no difference). Neither side is canonicalised and no symbolic
    /// link is resolved, on either side: a workspace reached through a
    /// symbolic link does not match a project registered under the link's
    /// target, nor the reverse: such a folder is one without a project
    /// (refused under the default [`MissingProject::Refuse`] policy, naming
    /// the remedy) rather than given a project by guessing.
    ///
    /// Read only (SEC-915): the Antigravity GUI launcher writes nothing in
    /// the user's own `~/.gemini`. The registry is the application's state;
    /// creating a project is the application's act (the user adding the
    /// folder to it), never the launcher's.
    pub fn lookup_project(&self, workspace_dir: &Path) -> ProjectLookup {
        let Ok(entries) = std::fs::read_dir(self.paths.projects_config_dir()) else {
            return ProjectLookup::NoProject;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        // Directory order is arbitrary: the same registry answers the same
        // way on every launch.
        files.sort();
        let mut alone = Vec::new();
        let mut with_others = Vec::new();
        for path in files {
            let Some(project) = std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<ProjectConfig>(&text).ok())
            else {
                continue;
            };
            let resources = &project.project_resources.resources;
            let names_workspace = resources.iter().any(|resource| {
                resource.folder_uri.as_deref().and_then(project_folder).as_deref()
                    == Some(workspace_dir)
            });
            if !names_workspace {
                continue;
            }
            if resources.len() == 1 {
                alone.push(project.id);
            } else {
                with_others.push(project.id);
            }
        }
        match alone.len() {
            1 => ProjectLookup::Found(alone.remove(0)),
            0 if with_others.is_empty() => ProjectLookup::NoProject,
            0 => ProjectLookup::WithOtherFolders(with_others),
            _ => ProjectLookup::Several(alone),
        }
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
/// (internal issue record).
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

    /// Start the application executable `executable` on `profile`, an
    /// existing profile it has run on before (an operator's sign-in among
    /// its state), with the isolation of [`Self::start`]: the profile's
    /// home, its Chromium profile, no network beyond loopback for Chromium.
    ///
    /// This start carries the update-switch check, which is why it stays
    /// here beside the private [`Self::spawn`] rather than with the tests
    /// that use it: right before the start the profile's settings store is
    /// read again, and a store that does not turn the update checks off is
    /// refused ([`check_update_checks_off`]). Nothing in the profile is
    /// written by this call. `extra_args` follow the isolation switches (for
    /// example a deep link that opens a project).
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

    /// Start the application executable with the isolation switches, on
    /// `home` and `user_data_dir` as they are: the settings store is
    /// neither written nor read here, so only [`Self::start`] (which writes
    /// the update switch first) and [`Self::start_on_profile`] (which checks
    /// it first) may call it.
    fn spawn(
        executable: &Path,
        home: &Path,
        user_data_dir: &Path,
        extra_args: &[String],
    ) -> std::io::Result<Self> {
        let mut command = std::process::Command::new(executable);
        // Built like the other launches: the environment goes through
        // ah_proc_contain::server_secrets first; the launch's own variables
        // are set after it, so they stay.
        ah_proc_contain::server_secrets::scrub_std(&mut command);
        let child = command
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

    /// Call `method` of the server's Connect API with the JSON `body`; its
    /// JSON answer, or an error for a failed request or an error answer.
    /// It is public for the queries this client has no method of its own
    /// for (the SAC-M9 tests' signed-in calls); it reaches no further than
    /// the [`DiscoveryResult`] the client was made from, whose address and
    /// token are public already.
    pub async fn call(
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

/// The request body naming `workspace`, as the application's own queries
/// for a workspace send it.
pub fn workspace_request(workspace: &Path) -> serde_json::Value {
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
    // Built like the other launches: the environment goes through
    // ah_proc_contain::server_secrets first; the launch's own variables
    // are set after it, so they stay.
    ah_proc_contain::server_secrets::scrub_tokio(&mut cmd);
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

/// Why a launch with MCP servers is refused (SEC-915): each server is
/// `unsupported` with `no-session-private-location`, the reason the
/// configuration facet records for the Antigravity GUI's `mcp-servers`.
fn mcp_servers_refusal(servers: &[crate::mcp_config::McpServerConfig]) -> String {
    let names: Vec<&str> = servers.iter().map(|server| server.name.as_str()).collect();
    format!(
        "the Antigravity GUI cannot be given the MCP servers {names:?}: unsupported ({}: its \
         MCP servers are read from the user's own ~/.gemini/config/mcp_config.json, which an \
         `ah antigravity` launch never writes)",
        crate::agent_config::delivery::NO_SESSION_PRIVATE_LOCATION
    )
}

/// Why a launch into a folder the application has no project for is
/// refused (SEC-915): the launcher does not register projects in the user's
/// ~/.gemini, so the folder must become a project the way a user makes one.
fn no_project_refusal(workspace: &Path) -> String {
    format!(
        "Antigravity has no project for {}: add the folder to Antigravity as a project (as a \
         user does in the application), then launch again. Agent Harbor does not register \
         projects in the user's ~/.gemini",
        workspace.display()
    )
}

/// What a launch does when the application has no project for the
/// launch's workspace folder (SEC-915, open question 12 of
/// `specs/Antigravity-Launcher.md`, an operator decision).
///
/// The launcher never writes the application's project registry in the
/// user's own `~/.gemini` itself, under either value. No command-line flag,
/// configuration key or environment variable selects a value: a launch
/// always runs with the default, [`MissingProject::Refuse`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MissingProject {
    /// Refuse the launch, naming the remedy (add the folder to Antigravity
    /// as a project).
    #[default]
    Refuse,
    /// Ask the application's own language server to create the project
    /// (`CreateProject`, over the discovered port with its CSRF token),
    /// naming only the launch's workspace folder
    /// ([`create_project_request`]), then read the project the application
    /// made from its registry. The application, not Agent Harbor, writes
    /// the registry.
    AskApplication,
}

/// The body of the `CreateProject` request a launch with
/// [`MissingProject::AskApplication`] sends for `workspace`, the launch's own
/// workspace folder: an `exa.project_pb.Project` (the request's `project`
/// field) whose only resource is that folder, and nothing else. The request
/// has two more fields, `backend` and `files`, and the project has an id, a
/// name, settings, permission grants and more (the `exa.language_server_pb`
/// and `exa.project_pb` descriptors in Antigravity 2.42.0's language
/// server); none is set (SEC-915).
///
/// The folder is spelled as the application spells its own projects'
/// folders, a percent-encoded `file://` URL without a trailing slash.
/// `None` for a path that is not absolute, which names no folder.
pub fn create_project_request(workspace: &Path) -> Option<serde_json::Value> {
    let folder = url::Url::from_directory_path(workspace).ok()?;
    Some(serde_json::json!({
        "project": {
            "projectResources": {
                "resources": [ { "folderUri": folder.as_str().trim_end_matches('/') } ]
            }
        }
    }))
}

/// Launcher/executor implementation for `ah antigravity`.
pub struct AntigravityGuiAgent {
    discovery: DiscoveryModule,
    missing_project: MissingProject,
}

impl AntigravityGuiAgent {
    pub fn new(home_dir: &Path) -> Self {
        Self {
            discovery: DiscoveryModule::new(home_dir),
            missing_project: MissingProject::default(),
        }
    }

    /// The launcher with `policy` for a workspace folder the application has
    /// no project for. Production launches never call this and keep the
    /// default ([`MissingProject::Refuse`]); it exists so the
    /// [`MissingProject::AskApplication`] route can be verified before the
    /// operator decides on it.
    pub fn with_missing_project(mut self, policy: MissingProject) -> Self {
        self.missing_project = policy;
        self
    }

    /// The application's project for exactly `workspace`, the launch's
    /// workspace folder, by the launcher's [`MissingProject`] policy when
    /// the application has none yet. SEC-915: the launcher itself writes
    /// nothing in the user's own `~/.gemini`.
    ///
    /// The policy applies only when no project names the folder at all
    /// ([`ProjectLookup::NoProject`]). A folder named only by projects that
    /// also name other folders, or by more than one project of exactly
    /// that folder, is refused under either policy, naming the remedy; the
    /// application is not asked for another project then.
    async fn workspace_project(
        &self,
        discovery: &DiscoveryResult,
        workspace: &Path,
    ) -> Result<String, AgentError> {
        let lookup = self.discovery.lookup_project(workspace);
        if lookup != ProjectLookup::NoProject {
            return lookup.into_project(workspace).map_err(AgentError::ConfigurationError);
        }
        match self.missing_project {
            MissingProject::Refuse => Err(AgentError::ConfigurationError(no_project_refusal(
                workspace,
            ))),
            MissingProject::AskApplication => {
                let request = create_project_request(workspace).ok_or_else(|| {
                    AgentError::ConfigurationError(format!(
                        "the workspace folder {} is not an absolute path",
                        workspace.display()
                    ))
                })?;
                // `CreateProjectResponse` carries no field (the 2.42.0
                // descriptor), so the project's id is read back from the
                // registry the application wrote, by the same rule as any
                // other launch: exactly one project whose one folder is the
                // workspace folder, or the launch is refused.
                LanguageServerClient::new(discovery).call("CreateProject", request).await?;
                self.discovery.lookup_project(workspace).into_project(workspace).map_err(|why| {
                    AgentError::ConfigurationError(format!(
                        "Antigravity was asked to create a project for {}, and then: {why}",
                        workspace.display()
                    ))
                })
            }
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
        // Built like the other launches: the environment goes through
        // ah_proc_contain::server_secrets first; the launch's own variables
        // are set after it, so they stay.
        ah_proc_contain::server_secrets::scrub_tokio(&mut cmd);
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
    /// The conversation is created inside `project_id` — the application's
    /// project for exactly the branch workspace, found by
    /// [`DiscoveryModule::find_project`] — which is the project-scoped half of
    /// the window-isolation guarantee: the session can never land in a
    /// project of a parent directory.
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

        // SEC-915: the Antigravity GUI launcher writes nothing in the user's
        // own ~/.gemini. The only MCP location the application is known to
        // read is the user's `~/.gemini/config/mcp_config.json` (and a
        // plugin's), and `ah antigravity` runs the user's own application
        // (`agent_config::delivery::runs_with_launch_home`), so no MCP server
        // has a session-private location. The launch is refused before the
        // application is touched rather than run without the servers it was
        // asked for (`specs/Shared-Agent-Configuration/README.md` § Delivery,
        // `no-session-private-location`).
        if !config.mcp_servers.is_empty() {
            return Err(AgentError::ConfigurationError(mcp_servers_refusal(
                &config.mcp_servers,
            )));
        }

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

        // The workspace's project: one the application already has for this
        // folder, read from its registry, or (only under
        // `MissingProject::AskApplication`) one the application creates for
        // the launch's own workspace folder. SEC-915: the launcher never
        // creates or registers one in the user's ~/.gemini itself.
        let project_id = self.workspace_project(&disc, &config.working_dir).await?;
        info!("Resolved workspace to Antigravity project UUID: {project_id}");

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

    /// SEC-915: the project lookup reads the application's registry and
    /// writes nothing in the home it is given (the user's own, in
    /// production): an unmapped folder answers `None` and the home stays as
    /// it was, a mapped one answers its id in either `folderUri` spelling,
    /// and a parent directory's project is not the workspace's.
    #[test]
    fn the_project_lookup_writes_nothing_in_the_home() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let module = DiscoveryModule::new(&home);
        let workspace = tmp.path().join("my test workspace");
        std::fs::create_dir_all(&workspace).unwrap();

        assert_eq!(module.find_project(&workspace), None);
        assert_eq!(
            std::fs::read_dir(&home).unwrap().count(),
            0,
            "nothing is created in the home"
        );

        let projects = home.join(".gemini/config/projects");
        std::fs::create_dir_all(&projects).unwrap();
        let project = |id: &str, uri: &str| {
            serde_json::json!({
                "id": id,
                "name": "n",
                "projectResources": { "resources": [ { "folderUri": uri } ] },
            })
            .to_string()
        };
        std::fs::write(
            projects.join("p.json"),
            project("parent", &format!("file://{}", tmp.path().display())),
        )
        .unwrap();
        assert_eq!(module.find_project(&workspace), None, "a parent's project");
        let encoded = url::Url::from_directory_path(&workspace).unwrap();
        std::fs::write(
            projects.join("w.json"),
            project("ws", encoded.as_str().trim_end_matches('/')),
        )
        .unwrap();
        assert_eq!(module.find_project(&workspace).as_deref(), Some("ws"));
        std::fs::write(
            projects.join("w.json"),
            project("ws2", &format!("file://{}", workspace.display())),
        )
        .unwrap();
        assert_eq!(module.find_project(&workspace).as_deref(), Some("ws2"));
        let names: Vec<_> = std::fs::read_dir(&projects)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2, "no project file was added: {names:?}");
        assert!(!home.join(".gemini/projects.json").exists());
    }

    /// SEC-915: a project's `folderUri` is decoded once, as a `file://`
    /// URL, into one folder: a percent-encoded octet is decoded exactly
    /// once, the verbatim spelling of a path without `%` names the same
    /// folder, and a URI that does not name one absolute folder plainly
    /// names none.
    #[cfg(unix)]
    #[test]
    fn a_folder_uri_is_decoded_once_into_one_folder() {
        let folder = |uri: &str| project_folder(uri);
        assert_eq!(folder("file:///ws/a%20b"), Some(PathBuf::from("/ws/a b")));
        assert_eq!(
            folder("file:///ws/a%2520b"),
            Some(PathBuf::from("/ws/a%20b"))
        );
        assert_eq!(folder("file:///ws/a b"), Some(PathBuf::from("/ws/a b")));
        assert_eq!(folder("file:///ws/%C3%A9"), Some(PathBuf::from("/ws/é")));
        assert_eq!(folder("file://localhost/ws"), Some(PathBuf::from("/ws")));
        for unclear in [
            "",
            "/ws",
            "ws",
            "http://host/ws",
            "file://elsewhere/ws",
            "file:///ws?x",
            "file:///ws#x",
            "file:///ws/a/../b",
            "file:///ws/a/./b",
            "file:///ws/a/%2e%2E/b",
            "file:///ws/a/.%2e",
            "file:///ws/%2E",
            "file:///ws/a%2Fb",
            "file:///ws\\a",
            "file:///ws/a\tb",
            "file:///ws/a\nb",
            " file:///ws",
            "file:///ws ",
        ] {
            assert_eq!(folder(unclear), None, "{unclear:?}");
        }
    }

    /// SEC-915: the workspace folder is compared as given, and no symbolic
    /// link is resolved on either side: a workspace reached through a link
    /// is not the folder of a project registered under the link's target,
    /// nor the reverse.
    #[cfg(unix)]
    #[test]
    fn a_folder_reached_through_a_symbolic_link_is_not_its_targets_folder() {
        let tmp = tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let home = base.join("home");
        let real = base.join("real");
        let link = base.join("link");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let projects = home.join(".gemini/config/projects");
        std::fs::create_dir_all(&projects).unwrap();
        let register = |folder: &Path| {
            let uri = url::Url::from_directory_path(folder).unwrap();
            let text = serde_json::json!({
                "id": "p",
                "projectResources": {
                    "resources": [ { "folderUri": uri.as_str().trim_end_matches('/') } ]
                },
            })
            .to_string();
            std::fs::write(projects.join("p.json"), text).unwrap();
        };
        let module = DiscoveryModule::new(&home);

        register(&real);
        assert_eq!(module.find_project(&real).as_deref(), Some("p"));
        assert_eq!(module.lookup_project(&link), ProjectLookup::NoProject);
        register(&link);
        assert_eq!(module.find_project(&link).as_deref(), Some("p"));
        assert_eq!(module.lookup_project(&real), ProjectLookup::NoProject);
    }

    // ---------------------------------------------------------------------
    // The two launches get the launch environment.
    //
    // A made-up name the scrub covers is set only in a helper process: this
    // test binary run again (`--exact <probe>`), never `set_var` in the
    // shared binary. The helper starts the real launch with a stand-in child
    // that writes, for each name it is asked about, only `name=yes` or
    // `name=no`; no value is ever printed or compared.
    // ---------------------------------------------------------------------

    /// A name the launch environment removes by the `AH_*` rule (it
    /// contains `TOKEN`); made up.
    const PROBE_SECRET_ENV: &str = "AH_SCRUB_PROBE_FAKE_TOKEN";
    /// A name no rule covers; it must reach the child, which shows that the
    /// child sees inherited variables at all (so a `no` above is not vacuous).
    const PROBE_PLAIN_ENV: &str = "AH_SCRUB_PROBE_PLAIN";
    /// Set only in the helper process: which launch to run, the stand-in
    /// child it starts, and the folder it may use.
    const PROBE_SITE_ENV: &str = "AH_SCRUB_PROBE_SITE";
    const PROBE_CHILD_ENV: &str = "AH_SCRUB_PROBE_CHILD";
    const PROBE_DIR_ENV: &str = "AH_SCRUB_PROBE_DIR";

    /// A stand-in child at `dir/<file_name>` that writes `name=yes|no` for
    /// each of `names` to `dir/seen`, and nothing else.
    #[cfg(unix)]
    fn presence_writer(dir: &Path, file_name: &str, names: &[&str]) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let seen = dir.join("seen");
        let mut script = String::from("#!/bin/sh\n: > '");
        script.push_str(&seen.display().to_string());
        script.push_str("'\n");
        for name in names {
            script.push_str(&format!(
                "if [ -n \"${{{name}+x}}\" ]; then echo '{name}=yes'; else echo '{name}=no'; fi >> '{}'\n",
                seen.display()
            ));
        }
        let path = dir.join(file_name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Run the probe for `site` in a helper process with the made-up name
    /// and the plain name set in it, and return what the launched child saw
    /// (`name -> yes|no`). The helper's output goes to a log file of its own,
    /// whose path is in every failure message.
    #[cfg(unix)]
    fn run_scrub_probe(site: &str) -> std::collections::BTreeMap<String, String> {
        let dir = tempdir().unwrap();
        // The stand-in for each launch, and the names it is asked about.
        let child = match site {
            "spawn" => presence_writer(
                dir.path(),
                "application",
                &[PROBE_SECRET_ENV, PROBE_PLAIN_ENV, "HOME"],
            ),
            // A binary that IS agentapi (no `agy` prefix) takes the command
            // directly; the session's command runs it the same way.
            "agentapi" | "session" => presence_writer(
                dir.path(),
                "stand-in-agentapi",
                &[PROBE_SECRET_ENV, PROBE_PLAIN_ENV, "ANTIGRAVITY_CSRF_TOKEN"],
            ),
            other => panic!("unknown probe site {other}"),
        };
        let log_path = std::env::temp_dir().join(format!(
            "ah-agents-antigravity-scrub-{site}-{}.log",
            std::process::id()
        ));
        let exe = std::env::current_exe().expect("the test binary");
        let output = std::process::Command::new(&exe)
            .args([
                "--exact",
                "antigravity_gui::tests::scrub_probe_helper",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(PROBE_SITE_ENV, site)
            .env(PROBE_CHILD_ENV, &child)
            .env(PROBE_DIR_ENV, dir.path())
            // Where `agentapi` finds its binary; set in the helper only.
            .env("AH_AGENTAPI_PATH", &child)
            .env(PROBE_SECRET_ENV, "made-up-value-for-the-scrub-probe")
            .env(PROBE_PLAIN_ENV, "1")
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .expect("run the helper");
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&output.stderr));
        std::fs::write(&log_path, &text).unwrap();
        assert!(
            output.status.success() && text.contains("1 passed"),
            "the {site} probe did not run and pass; log {} ({} bytes)",
            log_path.display(),
            text.len()
        );
        let seen = std::fs::read_to_string(dir.path().join("seen")).unwrap_or_else(|why| {
            panic!(
                "the {site} child wrote nothing ({why}); log {}",
                log_path.display()
            )
        });
        let _ = std::fs::remove_file(&log_path);
        seen.lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, answer)| (name.to_string(), answer.to_string()))
            .collect()
    }

    /// The helper: does nothing unless the probe started it. It checks that
    /// the made-up name is really set here and really one the scrub covers,
    /// then runs the one launch named by [`PROBE_SITE_ENV`].
    #[cfg(unix)]
    #[tokio::test]
    async fn scrub_probe_helper() {
        let Ok(site) = std::env::var(PROBE_SITE_ENV) else {
            return;
        };
        let dir = PathBuf::from(std::env::var_os(PROBE_DIR_ENV).expect("the probe dir"));
        let child = PathBuf::from(std::env::var_os(PROBE_CHILD_ENV).expect("the stand-in"));
        assert!(
            std::env::var_os(PROBE_SECRET_ENV).is_some(),
            "the made-up name is set in the helper"
        );
        assert!(
            ah_proc_contain::server_secrets::is_server_secret(PROBE_SECRET_ENV),
            "the made-up name is one the scrub removes"
        );
        assert!(
            !ah_proc_contain::server_secrets::is_server_secret(PROBE_PLAIN_ENV),
            "the plain name is one the scrub keeps"
        );
        match site.as_str() {
            "spawn" => {
                let home = dir.join("home");
                let user_data = dir.join("user-data");
                std::fs::create_dir_all(&home).unwrap();
                std::fs::create_dir_all(&user_data).unwrap();
                let mut instance = IsolatedInstance::spawn(&child, &home, &user_data, &[])
                    .expect("start the stand-in application");
                instance.child.wait().expect("the stand-in application exits");
            }
            "agentapi" => {
                let home = dir.join("home");
                std::fs::create_dir_all(&home).unwrap();
                let agent = AntigravityGuiAgent::new(&home);
                let discovery = DiscoveryResult {
                    ls_http_addr: "http://127.0.0.1:9".to_string(),
                    csrf_token: "made-up-handshake".to_string(),
                    app_version: "0".to_string(),
                    pid: 0,
                };
                agent
                    .agentapi(&discovery, "project", &["get-conversation-metadata", "c"])
                    .await
                    .expect("the stand-in agentapi runs");
            }
            "session" => {
                // The session's command as `prepare_launch` makes it: built
                // by `session_command`, then given the handshake. It waits
                // while the application's language server lives, so the
                // stand-in for that server is a live child of this test that
                // stays unreaped (its pid cannot be reused) until the
                // command has reported and been ended.
                let mut language_server = std::process::Command::new("sleep")
                    .arg("300")
                    .spawn()
                    .expect("the language server stand-in starts");
                let mut cmd = session_command(&child, "conversation", language_server.id());
                cmd.env("ANTIGRAVITY_CSRF_TOKEN", "made-up-handshake");
                cmd.stdin(std::process::Stdio::null());
                let mut session = cmd.spawn().expect("the session's command starts");
                let seen = dir.join("seen");
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
                while !seen.exists() && std::time::Instant::now() < deadline {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                let _ = session.kill().await;
                let _ = language_server.kill();
                let _ = language_server.wait();
                assert!(seen.exists(), "the session's command never ran agentapi");
            }
            other => panic!("unknown probe site {other}"),
        }
    }

    /// The isolated application (`spawn`) gets the launch environment: the
    /// made-up name is removed; what it inherits otherwise and what the
    /// launch sets itself (`HOME`) stay.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_isolated_application_gets_the_launch_environment() {
        let seen = run_scrub_probe("spawn");
        assert_eq!(
            seen.get(PROBE_PLAIN_ENV).map(String::as_str),
            Some("yes"),
            "{seen:?}"
        );
        assert_eq!(
            seen.get("HOME").map(String::as_str),
            Some("yes"),
            "{seen:?}"
        );
        assert_eq!(
            seen.get(PROBE_SECRET_ENV).map(String::as_str),
            Some("no"),
            "a variable outside the launch environment reached the child: {seen:?}"
        );
    }

    /// `agy agentapi` gets the launch environment: the made-up name is
    /// removed; what it inherits otherwise stays.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn agentapi_gets_the_launch_environment() {
        let seen = run_scrub_probe("agentapi");
        assert_eq!(
            seen.get(PROBE_PLAIN_ENV).map(String::as_str),
            Some("yes"),
            "{seen:?}"
        );
        assert_eq!(
            seen.get(PROBE_SECRET_ENV).map(String::as_str),
            Some("no"),
            "a variable outside the launch environment reached the child: {seen:?}"
        );
    }

    /// The session's command (`session_command`) gets the launch
    /// environment: the made-up name is removed; what it inherits otherwise
    /// and the handshake its caller sets after it is built stay.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_session_command_gets_the_launch_environment() {
        let seen = run_scrub_probe("session");
        assert_eq!(
            seen.get(PROBE_PLAIN_ENV).map(String::as_str),
            Some("yes"),
            "{seen:?}"
        );
        assert_eq!(
            seen.get("ANTIGRAVITY_CSRF_TOKEN").map(String::as_str),
            Some("yes"),
            "{seen:?}"
        );
        assert_eq!(
            seen.get(PROBE_SECRET_ENV).map(String::as_str),
            Some("no"),
            "a variable outside the launch environment reached the child: {seen:?}"
        );
    }

    /// The variables the Antigravity launches set themselves are not ones
    /// the launch environment removes, wherever that happens.
    #[test]
    fn the_variables_the_launches_set_are_kept_by_the_launch_environment() {
        for name in [
            "ANTIGRAVITY_LS_ADDRESS",
            "ANTIGRAVITY_CSRF_TOKEN",
            "ANTIGRAVITY_PROJECT_ID",
            "AH_ANTIGRAVITY_CONVERSATION_ID",
        ] {
            assert!(
                !ah_proc_contain::server_secrets::is_server_secret(name),
                "the launch environment would remove {name}"
            );
        }
    }

    /// The session's command, as built, has the launch environment applied
    /// (read from the command itself, without a child process).
    #[test]
    fn the_session_command_is_built_with_the_launch_environment() {
        let cmd = session_command(Path::new("/bin/true"), "conversation", 1);
        assert!(ah_proc_contain::server_secrets::command_is_scrubbed(
            cmd.as_std()
        ));
    }

    /// The handshake the launch sets itself survives the scrub:
    /// `ANTIGRAVITY_CSRF_TOKEN` reaches the `agentapi` child.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn agentapi_keeps_the_handshake_token_the_launch_sets() {
        let seen = run_scrub_probe("agentapi");
        assert_eq!(
            seen.get("ANTIGRAVITY_CSRF_TOKEN").map(String::as_str),
            Some("yes"),
            "{seen:?}"
        );
    }
}
