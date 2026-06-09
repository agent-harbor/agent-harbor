// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core primitives shared by cloud automation workers and provider adapters.
//!
//! M1 scope: browser automation engine backed by an external Playwright driver
//! (TypeScript/JavaScript) invoked as a subprocess. The Rust side manages
//! profile-bound sessions, authentication state persistence, and progress
//! monitoring that streams console output (and optional structured driver events)
//! to callers.

use agent_browser_profiles::{
    DiscoveredProfile, ProfileError, discover_profiles, load_profile, resolve_profile_dir,
};
use chrono::{DateTime, Utc};
use crossbeam_channel::{Receiver, Sender};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use thiserror::Error;
use tracing::debug;
use url::Url;

const AUTH_STATE_FILE: &str = "auth_state.json";
const PROFILE_BROWSER_DIR: &str = "browsers";

/// Errors surfaced by cloud automation core utilities.
#[derive(Debug, Error)]
pub enum AutomationError {
    /// Error while resolving or loading an agent browser profile.
    #[error("profile resolution failed: {0}")]
    Profile(#[from] ProfileError),
    /// Origin provided by caller was invalid.
    #[error("invalid origin URL: {0}")]
    InvalidOrigin(url::ParseError),
    /// Failed to spawn a backend process.
    #[error("failed to spawn backend command {command}: {source}")]
    Spawn {
        /// Command attempted.
        command: String,
        /// Underlying spawn error.
        source: std::io::Error,
    },
    /// Generic I/O error surfaced by filesystem or process operations.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Authentication state persistence failure.
    #[error("auth state error: {0}")]
    AuthState(String),
    /// Serialization failure (typically JSON conversion for auth state or HTTP payloads).
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    /// Session thread panicked.
    #[error("session thread panicked: {0}")]
    Join(String),
}

/// Selector for a profile based on desired login expectations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSelector {
    /// Target origin (scheme + host) the worker should be authenticated against.
    pub origin: Url,
    /// Optional username hint to disambiguate multiple profiles for the same origin.
    pub username: Option<String>,
}

impl LoginSelector {
    /// Build a selector from raw strings, validating the origin eagerly.
    pub fn new(origin: &str, username: Option<&str>) -> Result<Self, AutomationError> {
        let parsed = Url::parse(origin).map_err(AutomationError::InvalidOrigin)?;
        Ok(Self {
            origin: parsed,
            username: username.map(|s| s.to_string()),
        })
    }
}

/// Persisted authentication state captured after a successful automation run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthState {
    /// When the auth state was last updated.
    pub last_authenticated: DateTime<Utc>,
    /// Backend that produced the state (Playwright driver identifier).
    pub backend: String,
    /// Free-form note (typically the URL navigated to for the session).
    pub note: String,
}

impl AuthState {
    pub fn new(backend: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            last_authenticated: Utc::now(),
            backend: backend.into(),
            note: note.into(),
        }
    }
}

/// Resolve an explicit profile name to its on-disk representation.
pub fn load_named_profile(name: Option<&str>) -> Result<DiscoveredProfile, AutomationError> {
    let dir = resolve_profile_dir(name)?;
    load_profile(dir).map_err(AutomationError::from)
}

/// Discover profiles matching the desired login selector (origin + optional username).
pub fn discover_matching_profiles(
    selector: &LoginSelector,
) -> Result<Vec<DiscoveredProfile>, AutomationError> {
    let username = selector.username.as_deref();
    let matches = discover_profiles(&selector.origin, username)?;
    Ok(matches)
}

/// Which backend is powering the automation session (Playwright-only for M1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Playwright,
}

/// Stream type emitted by the automation process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleStream {
    Stdout,
    Stderr,
}

/// Outcome of a browser automation session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionOutcome {
    Success {
        exit_code: i32,
    },
    Failure {
        exit_code: Option<i32>,
        message: Option<String>,
    },
}

impl SessionOutcome {
    fn from_status(status: ExitStatus) -> Self {
        if status.success() {
            SessionOutcome::Success {
                exit_code: status.code().unwrap_or(0),
            }
        } else {
            SessionOutcome::Failure {
                exit_code: status.code(),
                message: None,
            }
        }
    }
}

/// Event emitted while a session is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutomationEvent {
    Started {
        backend: BackendKind,
        profile: String,
        headless: bool,
    },
    AuthStateLoaded(AuthState),
    AuthStatePersisted {
        path: PathBuf,
    },
    Navigation {
        url: Url,
    },
    Console {
        stream: ConsoleStream,
        line: String,
    },
    /// Structured event emitted by the external Playwright driver (parsed from NDJSON).
    DriverEvent(DriverEvent),
    Completed {
        outcome: SessionOutcome,
    },
}

/// Request required to launch a browser automation session.
#[derive(Debug, Clone)]
pub struct LaunchRequest {
    /// Desired login selector (origin + optional username) used for discovery and routing.
    pub selector: LoginSelector,
    /// Profile that should be bound to the session.
    pub profile: DiscoveredProfile,
    /// Initial URL to navigate to.
    pub start_url: Url,
    /// Whether to run the browser in headless mode.
    pub headless: bool,
}

/// Configuration for launching the external Playwright driver (TypeScript/JS CLI).
#[derive(Debug, Clone)]
pub struct PlaywrightConfig {
    /// Executable to run (defaults to `playwright`, override with `PLAYWRIGHT_CLI`).
    pub command: PathBuf,
    /// Browser name passed to Playwright's `--browser` flag.
    pub browser: String,
    /// Launch in headless mode (Playwright `--headless`).
    pub headless: bool,
    /// Skip invoking Playwright and emit synthetic events (useful for unit tests).
    pub dry_run: bool,
    /// Extra flags forwarded to the Playwright invocation.
    pub extra_args: Vec<String>,
    /// Optional override for the argument list. Supports placeholders: `{profile_dir}`,
    /// `{start_url}`, `{headless_flag}`, `{browser}`.
    pub override_args: Option<Vec<String>>,
    /// When provided, serialized as JSON and written to the driver's stdin (e.g., task payload).
    pub driver_payload: Option<Value>,
    /// Parse NDJSON lines from stdout/stderr into structured driver events.
    pub parse_driver_events: bool,
    /// Additional environment variables injected into the spawned driver process.
    pub env: Vec<(String, String)>,
}

impl Default for PlaywrightConfig {
    fn default() -> Self {
        let default_cmd = std::env::var("PLAYWRIGHT_CLI")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("playwright"));

        Self {
            command: default_cmd,
            browser: "electron".to_string(),
            headless: true,
            dry_run: false,
            extra_args: Vec::new(),
            override_args: None,
            driver_payload: None,
            parse_driver_events: true,
            env: Vec::new(),
        }
    }
}

impl PlaywrightConfig {
    /// Configuration that uses the bundled JS driver (node + resources/cloud-automation/playwright-driver.js).
    pub fn bundled_driver() -> Self {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("resources")
            .join("cloud-automation")
            .join("playwright-driver.js");

        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let electron_playwright =
            repo_root.join("electron-app").join("node_modules").join("playwright");

        let mut env = vec![(
            "AGENT_HARBOR_REPO_ROOT".into(),
            repo_root.display().to_string(),
        )];

        if electron_playwright.join("package.json").exists() {
            env.push((
                "PLAYWRIGHT_BUNDLED_MODULE".into(),
                electron_playwright.display().to_string(),
            ));

            let bundled_browsers = electron_playwright.join(".local-browsers");
            if bundled_browsers.exists() {
                env.push((
                    "PLAYWRIGHT_BUNDLED_BROWSERS".into(),
                    bundled_browsers.display().to_string(),
                ));
            }
        }

        Self {
            command: PathBuf::from("node"),
            browser: "electron".to_string(),
            headless: true,
            dry_run: false,
            extra_args: Vec::new(),
            override_args: Some(vec![
                script.to_string_lossy().into_owned(),
                "--user-data-dir={profile_dir}".into(),
                "--start-url={start_url}".into(),
                "--browser={browser}".into(),
                "{headless_flag}".into(),
            ]),
            driver_payload: None,
            parse_driver_events: true,
            env,
        }
    }
}

/// Handle returned to callers to observe automation progress.
#[derive(Debug)]
pub struct AutomationSession {
    events: Receiver<AutomationEvent>,
    completion: Option<thread::JoinHandle<Result<SessionOutcome, AutomationError>>>,
}

impl AutomationSession {
    /// Borrow the event receiver for streaming progress.
    pub fn events(&self) -> &Receiver<AutomationEvent> {
        &self.events
    }

    /// Wait for the session to conclude and return its outcome.
    pub fn wait(mut self) -> Result<SessionOutcome, AutomationError> {
        match self.completion.take() {
            Some(handle) => {
                handle.join().map_err(|panic| AutomationError::Join(format!("{panic:?}")))?
            }
            None => Ok(SessionOutcome::Success { exit_code: 0 }),
        }
    }
}

/// Launch a Playwright-driven browser session bound to a profile.
pub fn launch_playwright(
    config: PlaywrightConfig,
    request: LaunchRequest,
) -> Result<AutomationSession, AutomationError> {
    let user_data_dir = ensure_user_data_dir(&request.profile)?;
    let auth_state = load_auth_state(&request.profile)?;
    let (tx, rx) = crossbeam_channel::unbounded();

    if config.dry_run {
        let profile = request.profile.clone();
        let start_url = request.start_url.clone();
        let handle = thread::spawn(move || {
            send_started(&tx, BackendKind::Playwright, &profile, request.headless);
            if let Some(state) = auth_state.clone() {
                let _ = tx.send(AutomationEvent::AuthStateLoaded(state));
            }
            let _ = tx.send(AutomationEvent::Navigation {
                url: start_url.clone(),
            });
            let _ = tx.send(AutomationEvent::Console {
                stream: ConsoleStream::Stdout,
                line: format!("playwright dry-run navigating to {start_url}"),
            });

            let state = AuthState::new("playwright", start_url.to_string());
            let path = persist_auth_state(&profile, &state)?;
            let _ = tx.send(AutomationEvent::AuthStatePersisted { path });

            let outcome = SessionOutcome::Success { exit_code: 0 };
            let _ = tx.send(AutomationEvent::Completed {
                outcome: outcome.clone(),
            });
            Ok(outcome)
        });

        return Ok(AutomationSession {
            events: rx,
            completion: Some(handle),
        });
    }

    let args = build_playwright_args(&config, &user_data_dir, &request.start_url);
    let mut child = Command::new(&config.command);
    child.args(&args).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (key, val) in &config.env {
        child.env(key, val);
    }

    if config.driver_payload.is_some() {
        child.stdin(Stdio::piped());
    }

    debug!(command = ?config.command, ?args, "launching Playwright backend");

    let mut child = child.spawn().map_err(|source| AutomationError::Spawn {
        command: config.command.display().to_string(),
        source,
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        if let Some(payload) = &config.driver_payload {
            let json = serde_json::to_vec(payload)?;
            stdin.write_all(&json)?;
            stdin.write_all(b"\n")?;
        }
    }

    let mut reader_handles = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        reader_handles.push(spawn_reader(
            stdout,
            ConsoleStream::Stdout,
            tx.clone(),
            config.parse_driver_events,
        ));
    }
    if let Some(stderr) = child.stderr.take() {
        reader_handles.push(spawn_reader(
            stderr,
            ConsoleStream::Stderr,
            tx.clone(),
            config.parse_driver_events,
        ));
    }

    let profile = request.profile.clone();
    let start_url = request.start_url.clone();
    let headless = request.headless;
    let handle = thread::spawn(move || {
        send_started(&tx, BackendKind::Playwright, &profile, headless);
        if let Some(state) = auth_state {
            let _ = tx.send(AutomationEvent::AuthStateLoaded(state));
        }
        let _ = tx.send(AutomationEvent::Navigation {
            url: start_url.clone(),
        });

        let status = child.wait().map_err(AutomationError::Io)?;
        for handle in reader_handles {
            handle.join().map_err(|panic| AutomationError::Join(format!("{panic:?}")))?;
        }
        let outcome = SessionOutcome::from_status(status);

        let state = AuthState::new("playwright", start_url.to_string());
        let path = persist_auth_state(&profile, &state)?;
        let _ = tx.send(AutomationEvent::AuthStatePersisted { path });

        let _ = tx.send(AutomationEvent::Completed {
            outcome: outcome.clone(),
        });
        Ok(outcome)
    });

    Ok(AutomationSession {
        events: rx,
        completion: Some(handle),
    })
}

fn build_playwright_args(
    config: &PlaywrightConfig,
    user_data_dir: &Path,
    start_url: &Url,
) -> Vec<String> {
    if let Some(override_args) = &config.override_args {
        let headless_flag = if config.headless {
            "--headless"
        } else {
            "--headed"
        };
        return override_args
            .iter()
            .map(|arg| {
                arg.replace("{profile_dir}", &user_data_dir.display().to_string())
                    .replace("{start_url}", start_url.as_str())
                    .replace("{headless_flag}", headless_flag)
                    .replace("{browser}", &config.browser)
            })
            .collect();
    }

    let mut args = vec![
        "open".to_string(),
        format!("--browser={}", config.browser),
        format!("--user-data-dir={}", user_data_dir.display()),
    ];

    args.push(if config.headless {
        "--headless".to_string()
    } else {
        "--headed".to_string()
    });

    args.extend(config.extra_args.clone());
    args.push(start_url.as_str().to_string());
    args
}

fn ensure_user_data_dir(profile: &DiscoveredProfile) -> Result<PathBuf, AutomationError> {
    let dir = profile.path.join(PROFILE_BROWSER_DIR);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn persist_auth_state(
    profile: &DiscoveredProfile,
    state: &AuthState,
) -> Result<PathBuf, AutomationError> {
    let path = profile.path.join(AUTH_STATE_FILE);
    let content = serde_json::to_vec_pretty(state)?;
    fs::write(&path, content).map_err(|err| AutomationError::AuthState(err.to_string()))?;
    Ok(path)
}

fn load_auth_state(profile: &DiscoveredProfile) -> Result<Option<AuthState>, AutomationError> {
    let path = profile.path.join(AUTH_STATE_FILE);
    if !path.exists() {
        return Ok(None);
    }

    let data = fs::read(&path).map_err(|err| AutomationError::AuthState(err.to_string()))?;
    let parsed: AuthState = serde_json::from_slice(&data)?;
    Ok(Some(parsed))
}

fn spawn_reader(
    stream: impl Read + Send + 'static,
    stream_kind: ConsoleStream,
    tx: Sender<AutomationEvent>,
    parse_driver_events: bool,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let reader = BufReader::new(stream);
        for line in reader.lines().map_while(Result::ok) {
            if parse_driver_events {
                if let Some(driver_evt) = parse_driver_event(&line) {
                    let _ = tx.send(AutomationEvent::DriverEvent(driver_evt));
                }
            }
            let _ = tx.send(AutomationEvent::Console {
                stream: stream_kind,
                line,
            });
        }
    })
}

/// Structured driver event parsed from NDJSON output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverEvent {
    Started {
        browser: Option<String>,
        headless: Option<bool>,
    },
    Navigation {
        url: String,
    },
    Console {
        stream: Option<String>,
        line: String,
    },
    Done {
        ok: bool,
        exit_code: Option<i32>,
    },
    Custom(Value),
}

fn parse_driver_event(line: &str) -> Option<DriverEvent> {
    let value: Value = serde_json::from_str(line).ok()?;
    let obj = value.as_object()?;
    let t = obj.get("type")?.as_str()?;
    match t {
        "started" => Some(DriverEvent::Started {
            browser: obj.get("browser").and_then(|v| v.as_str()).map(ToOwned::to_owned),
            headless: obj.get("headless").and_then(|v| v.as_bool()),
        }),
        "nav" | "navigation" => {
            obj.get("url").and_then(|v| v.as_str()).map(|url| DriverEvent::Navigation {
                url: url.to_owned(),
            })
        }
        "console" => Some(DriverEvent::Console {
            stream: obj.get("stream").and_then(|v| v.as_str()).map(ToOwned::to_owned),
            line: obj
                .get("line")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
                .unwrap_or_default(),
        }),
        "done" => Some(DriverEvent::Done {
            ok: obj.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
            exit_code: obj
                .get("exitCode")
                .or_else(|| obj.get("exit_code"))
                .and_then(|v| v.as_i64())
                .map(|v| v as i32),
        }),
        _ => Some(DriverEvent::Custom(value)),
    }
}

fn send_started(
    tx: &Sender<AutomationEvent>,
    backend: BackendKind,
    profile: &DiscoveredProfile,
    headless: bool,
) {
    let _ = tx.send(AutomationEvent::Started {
        backend,
        profile: profile.name.clone(),
        headless,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_browser_profiles::{LoginExpectation, METADATA_FILE_NAME, ProfileMetadata};
    use chrono::Utc;
    use std::fs;
    use std::fs::File;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio as PStdio};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;
    use tracing::info;

    struct EnvGuard {
        base_dir: Option<String>,
        default_profile: Option<String>,
    }

    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    fn lock_env<'a>() -> std::sync::MutexGuard<'a, ()> {
        ENV_LOCK.get_or_init(|| Mutex::new(())).lock().expect("env lock poisoned")
    }

    impl EnvGuard {
        fn set(base_dir: Option<&str>, default_profile: Option<&str>) -> Self {
            let prev_base = std::env::var(agent_browser_profiles::ENV_BASE_DIR).ok();
            let prev_default = std::env::var(agent_browser_profiles::ENV_DEFAULT_PROFILE).ok();

            match base_dir {
                Some(path) => std::env::set_var(agent_browser_profiles::ENV_BASE_DIR, path),
                None => std::env::remove_var(agent_browser_profiles::ENV_BASE_DIR),
            }

            match default_profile {
                Some(name) => std::env::set_var(agent_browser_profiles::ENV_DEFAULT_PROFILE, name),
                None => std::env::remove_var(agent_browser_profiles::ENV_DEFAULT_PROFILE),
            }

            Self {
                base_dir: prev_base,
                default_profile: prev_default,
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.base_dir.take() {
                Some(val) => std::env::set_var(agent_browser_profiles::ENV_BASE_DIR, val),
                None => std::env::remove_var(agent_browser_profiles::ENV_BASE_DIR),
            }

            match self.default_profile.take() {
                Some(val) => std::env::set_var(agent_browser_profiles::ENV_DEFAULT_PROFILE, val),
                None => std::env::remove_var(agent_browser_profiles::ENV_DEFAULT_PROFILE),
            }
        }
    }

    /// Returns the platform-appropriate Python command name.
    /// On Windows the `python3` alias is not available; use `python` instead.
    fn python_cmd() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from("python")
        } else {
            PathBuf::from("python3")
        }
    }

    fn write_log(test_name: &str) -> PathBuf {
        let timestamp = Utc::now().timestamp_nanos_opt().expect("timestamp within range");
        let path =
            std::env::temp_dir().join(format!("cloud-automation-core-{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("log file");
        writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
        path
    }

    fn sample_metadata(name: &str, origin: &str, username: &str) -> ProfileMetadata {
        ProfileMetadata {
            schema_version: 1,
            profile_name: name.to_string(),
            description: Some("Sample".into()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            created_by: vec!["cloud-automation-core-tests".into()],
            login_expectations: vec![LoginExpectation {
                origins: vec![origin.to_string()],
                username: Some(username.to_string()),
            }],
            ..ProfileMetadata::default()
        }
    }

    fn write_profile(dir: &PathBuf, metadata: &ProfileMetadata) {
        fs::create_dir_all(dir).unwrap();
        let metadata_path = dir.join(METADATA_FILE_NAME);
        fs::write(
            &metadata_path,
            serde_json::to_string_pretty(metadata).unwrap(),
        )
        .unwrap();
    }

    struct MockServer {
        child: Child,
        port: u16,
    }

    fn ensure_mock_site_built(repo_root: &Path) -> Result<PathBuf, std::io::Error> {
        let tsconfig = repo_root
            .join("tests")
            .join("tools")
            .join("mock-cloud-agent-service")
            .join("tsconfig.json");
        let source = tsconfig.parent().unwrap().join("server.ts");
        let dist = tsconfig.parent().unwrap().join("dist").join("server.js");

        // Use the compiled artifact if it exists and is newer than the TS source.
        if dist.exists() {
            if let (Ok(dist_meta), Ok(src_meta)) = (fs::metadata(&dist), fs::metadata(&source)) {
                if dist_meta.modified().ok() >= src_meta.modified().ok() {
                    return Ok(dist);
                }
            }
        }

        let tsc_path = repo_root
            .join("electron-app")
            .join("node_modules")
            .join("typescript")
            .join("bin")
            .join("tsc");
        let tsc = if tsc_path.exists() {
            tsc_path
        } else {
            PathBuf::from("tsc")
        };

        let status = Command::new(tsc).current_dir(repo_root).arg("-p").arg(&tsconfig).status()?;
        if !status.success() {
            return Err(std::io::Error::other(
                "failed to compile mock cloud agent server",
            ));
        }

        if dist.exists() {
            Ok(dist)
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "compiled mock server not found after tsc",
            ))
        }
    }

    fn start_mock_server(repo_root: &Path) -> Result<MockServer, std::io::Error> {
        let _compiled_server = ensure_mock_site_built(repo_root)?;

        let script = r#"
const { startMockServer } = require('./tests/tools/mock-cloud-agent-service/dist/server.js');
startMockServer(0).then(({ port }) => {
  console.log(port);
  // keep process alive
});
setInterval(() => {}, 1000);
"#;

        let mut child = Command::new("node")
            .current_dir(repo_root)
            .arg("-e")
            .arg(script)
            .stdout(PStdio::piped())
            .stderr(PStdio::null())
            .spawn()?;

        let stdout = child.stdout.take().expect("stdout");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let port: u16 = line
            .trim()
            .parse()
            .map_err(|err| std::io::Error::other(format!("parse port: {err}")))?;

        Ok(MockServer { child, port })
    }

    fn wait_for_port(port: u16, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Verifies that `LoginSelector::new` returns `AutomationError::InvalidOrigin` when
    /// given a malformed URL string that cannot be parsed.
    #[test]
    fn selector_rejects_invalid_origin() {
        let _env_lock = lock_env();
        let _log_path = write_log("selector_rejects_invalid_origin");
        let err = LoginSelector::new("not a url", None).unwrap_err();
        assert!(matches!(err, AutomationError::InvalidOrigin(_)));
    }

    /// Verifies that `discover_matching_profiles` correctly delegates to `agent_browser_profiles`
    /// and returns profiles matching the specified origin and username.
    #[test]
    fn discover_profiles_delegates_to_agent_profiles() {
        let _env_lock = lock_env();
        let _log_path = write_log("discover_profiles_delegates_to_agent_profiles");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        let _guard = EnvGuard::set(base.to_str(), None);

        let target_dir = base.join("primary");
        write_profile(
            &target_dir,
            &sample_metadata("primary", "https://chatgpt.com", "alice@example.com"),
        );

        let selector =
            LoginSelector::new("https://chatgpt.com", Some("alice@example.com")).unwrap();
        let matches = discover_matching_profiles(&selector).unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "primary");
    }

    /// Verifies that `load_named_profile` reads and parses the profile metadata file
    /// from the expected directory location.
    #[test]
    fn load_named_profile_reads_metadata() {
        let _env_lock = lock_env();
        let _log_path = write_log("load_named_profile_reads_metadata");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        let _guard = EnvGuard::set(base.to_str(), None);

        let profile_dir = base.join("default");
        write_profile(
            &profile_dir,
            &sample_metadata("default", "https://chatgpt.com", "alice@example.com"),
        );

        let loaded = load_named_profile(Some("default")).unwrap();
        assert_eq!(loaded.name, "default");
    }

    /// Verifies that `launch_playwright` in dry-run mode emits the expected lifecycle events
    /// (Started, AuthStatePersisted, Completed) and persists authentication state to disk.
    #[test]
    fn playwright_dry_run_persists_auth_and_events() {
        let _env_lock = lock_env();
        let _log_path = write_log("playwright_dry_run_persists_auth_and_events");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        let _guard = EnvGuard::set(base.to_str(), None);

        let profile_dir = base.join("codex");
        write_profile(
            &profile_dir,
            &sample_metadata("codex", "https://chatgpt.com", "alice@example.com"),
        );

        let selector =
            LoginSelector::new("https://chatgpt.com", Some("alice@example.com")).unwrap();
        let profile = load_named_profile(Some("codex")).unwrap();

        let request = LaunchRequest {
            selector,
            profile,
            start_url: Url::parse("https://chatgpt.com/codex").unwrap(),
            headless: true,
        };

        let config = PlaywrightConfig {
            dry_run: true,
            driver_payload: Some(serde_json::json!({"type": "task", "provider": "codex"})),
            ..PlaywrightConfig::default()
        };

        let session = launch_playwright(config, request).unwrap();
        let mut events = Vec::new();
        while let Ok(event) = session.events().recv() {
            events.push(event.clone());
            if matches!(event, AutomationEvent::Completed { .. }) {
                break;
            }
        }

        let outcome = session.wait().unwrap();
        assert!(matches!(outcome, SessionOutcome::Success { .. }));

        assert!(events.iter().any(|e| matches!(e, AutomationEvent::Started { .. })));
        assert!(events.iter().any(|e| matches!(e, AutomationEvent::AuthStatePersisted { .. })));

        let persisted_state = load_auth_state(&load_named_profile(Some("codex")).unwrap())
            .unwrap()
            .expect("auth state persisted");
        assert_eq!(persisted_state.backend, "playwright");
    }

    /// Verifies that console output from the subprocess (both stdout and stderr) is captured
    /// and emitted as `AutomationEvent::Console` events with the correct stream designation.
    #[test]
    fn playwright_streams_console_output() {
        let _env_lock = lock_env();
        let _log_path = write_log("playwright_streams_console_output");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        let _guard = EnvGuard::set(base.to_str(), None);

        let profile_dir = base.join("default");
        write_profile(
            &profile_dir,
            &sample_metadata("default", "https://chatgpt.com", "alice@example.com"),
        );

        let selector =
            LoginSelector::new("https://chatgpt.com", Some("alice@example.com")).unwrap();
        let profile = load_named_profile(Some("default")).unwrap();

        let request = LaunchRequest {
            selector,
            profile,
            start_url: Url::parse("https://chatgpt.com/codex").unwrap(),
            headless: true,
        };

        // Use Python to simulate stdout/stderr lines while accepting arbitrary args.
        let script = "import sys, json; print(json.dumps({'type':'done','ok':True})); sys.stdout.flush(); print('stdout-line'); print('stderr-line', file=sys.stderr)";
        let config = PlaywrightConfig {
            command: python_cmd(),
            override_args: Some(vec!["-c".into(), script.into(), "{start_url}".into()]),
            dry_run: false,
            parse_driver_events: false,
            ..PlaywrightConfig::default()
        };

        let session = launch_playwright(config, request).unwrap();
        let mut saw_stdout = false;
        let mut saw_stderr = false;
        let mut saw_driver = false;
        while let Ok(event) = session.events().recv() {
            match event {
                AutomationEvent::Console {
                    stream: ConsoleStream::Stdout,
                    ref line,
                } if line.contains("stdout-line") => {
                    saw_stdout = true;
                }
                AutomationEvent::Console {
                    stream: ConsoleStream::Stderr,
                    ref line,
                } if line.contains("stderr-line") => {
                    saw_stderr = true;
                }
                AutomationEvent::DriverEvent(_) => saw_driver = true,
                AutomationEvent::Completed { .. } => break,
                _ => {}
            }
        }

        let outcome = session.wait().unwrap();
        assert!(matches!(outcome, SessionOutcome::Success { .. }));
        assert!(saw_stdout);
        assert!(saw_stderr);
        assert!(!saw_driver); // parse_driver_events disabled for this test
    }

    /// Verifies that NDJSON lines emitted by the driver process are parsed into structured
    /// `DriverEvent` variants (e.g., `Done` with `ok` and `exit_code` fields).
    #[test]
    fn driver_events_are_parsed_from_ndjson() {
        let _env_lock = lock_env();
        let _log_path = write_log("driver_events_are_parsed_from_ndjson");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        let _guard = EnvGuard::set(base.to_str(), None);

        let profile_dir = base.join("default");
        write_profile(
            &profile_dir,
            &sample_metadata("default", "https://chatgpt.com", "alice@example.com"),
        );

        let selector =
            LoginSelector::new("https://chatgpt.com", Some("alice@example.com")).unwrap();
        let profile = load_named_profile(Some("default")).unwrap();

        let request = LaunchRequest {
            selector,
            profile,
            start_url: Url::parse("https://chatgpt.com/codex").unwrap(),
            headless: true,
        };

        // Emit a driver NDJSON line then exit cleanly.
        let script = "import json; print(json.dumps({'type':'done','ok':True,'exitCode':0})); import sys; sys.stdout.flush()";
        let config = PlaywrightConfig {
            command: python_cmd(),
            override_args: Some(vec!["-c".into(), script.into(), "{start_url}".into()]),
            dry_run: false,
            parse_driver_events: true,
            ..PlaywrightConfig::default()
        };

        let session = launch_playwright(config, request).unwrap();
        let mut saw_driver_done = false;
        while let Ok(event) = session.events().recv() {
            match event {
                AutomationEvent::DriverEvent(DriverEvent::Done { ok, exit_code }) => {
                    saw_driver_done = ok && exit_code == Some(0)
                }
                AutomationEvent::Completed { .. } => break,
                _ => {}
            }
        }

        let outcome = session.wait().unwrap();
        assert!(matches!(outcome, SessionOutcome::Success { .. }));
        assert!(saw_driver_done);
    }

    /// Verifies that a mock provider can receive a JSON payload via stdin and emit custom
    /// driver events (provider/result) that are parsed and delivered to the session consumer.
    #[test]
    fn driver_mock_provider_streams_events() {
        let _env_lock = lock_env();
        let _log_path = write_log("driver_mock_provider_streams_events");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        let _guard = EnvGuard::set(base.to_str(), None);

        let profile_dir = base.join("default");
        write_profile(
            &profile_dir,
            &sample_metadata("default", "https://chatgpt.com", "alice@example.com"),
        );

        let selector =
            LoginSelector::new("https://chatgpt.com", Some("alice@example.com")).unwrap();
        let profile = load_named_profile(Some("default")).unwrap();

        let request = LaunchRequest {
            selector,
            profile,
            start_url: Url::parse("https://chatgpt.com/codex").unwrap(),
            headless: true,
        };

        let script = r#"import json,sys
payload=json.loads(sys.stdin.read() or "{}")
print(json.dumps({"type":"provider","provider":payload.get("provider","mock"),"stage":"received","taskId":payload.get("taskId")}))
print(json.dumps({"type":"result","provider":payload.get("provider","mock"),"taskId":payload.get("taskId"),"ok":True,"result":{"done":True}}))
print(json.dumps({"type":"done","ok":True,"exitCode":0}))
"#;

        let config = PlaywrightConfig {
            command: python_cmd(),
            override_args: Some(vec!["-c".into(), script.into()]),
            driver_payload: Some(serde_json::json!({
                "provider": "cloud-codex",
                "taskId": "mock-task-1",
                "workspace": "ws",
                "instructions": "hello world",
                "stream": ["a","b","c"],
            })),
            parse_driver_events: true,
            ..PlaywrightConfig::default()
        };

        let session = launch_playwright(config, request).unwrap();
        let mut saw_provider_custom = false;
        while let Ok(event) = session.events().recv() {
            if let AutomationEvent::DriverEvent(DriverEvent::Custom(ref val)) = event {
                if val.get("type").and_then(|v| v.as_str()) == Some("result") {
                    saw_provider_custom = true;
                }
            }
            if matches!(event, AutomationEvent::Completed { .. }) {
                break;
            }
        }

        let outcome = session.wait().unwrap();
        assert!(matches!(outcome, SessionOutcome::Success { .. }));
        assert!(saw_provider_custom);
    }

    /// Verifies that the bundled Playwright JS driver can launch a real browser against a
    /// mock HTTP server and emit structured result/done events for the automation session.
    #[test]
    fn driver_launches_bundled_playwright_against_mock_site() {
        let _env_lock = lock_env();
        let _log_path = write_log("driver_launches_bundled_playwright_against_mock_site");

        // Prepare temp profile
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        let _guard = EnvGuard::set(base.to_str(), None);
        let profile_dir = base.join("codex");
        write_profile(
            &profile_dir,
            &sample_metadata("codex", "http://127.0.0.1", "tester@example.com"),
        );

        // Point the JS driver at the repo's bundled Playwright + browsers (installed under repo root)
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let bundled_playwright =
            repo_root.join("electron-app").join("node_modules").join("playwright");
        let bundled_browsers = bundled_playwright.join(".local-browsers");

        if !bundled_playwright.join("package.json").exists() || !bundled_browsers.exists() {
            info!(
                "skipping test: bundled Playwright or browsers missing at {}",
                bundled_playwright.display()
            );
            return;
        }

        std::env::set_var(
            "PLAYWRIGHT_BUNDLED_MODULE",
            bundled_playwright.display().to_string(),
        );
        std::env::set_var(
            "PLAYWRIGHT_BUNDLED_BROWSERS",
            bundled_browsers.display().to_string(),
        );
        std::env::set_var("AGENT_HARBOR_REPO_ROOT", repo_root.display().to_string());

        // Start mock cloud site via Node server and capture the port.
        let mut server = start_mock_server(&repo_root).expect("spawn mock server");
        let port = server.port;

        assert!(
            wait_for_port(port, Duration::from_secs(3)),
            "mock server did not start"
        );

        let selector = LoginSelector::new(
            &format!("http://127.0.0.1:{port}"),
            Some("tester@example.com"),
        )
        .unwrap();
        let profile = load_named_profile(Some("codex")).unwrap();

        let request = LaunchRequest {
            selector,
            profile,
            start_url: Url::parse(&format!("http://127.0.0.1:{port}/codex")).unwrap(),
            headless: true,
        };

        let mut config = PlaywrightConfig::bundled_driver();
        config.headless = true;
        config.driver_payload = Some(serde_json::json!({
            "provider": "cloud-codex",
            "instructions": "hello-mock",
            "stream": ["processing", "tokens", "complete"],
        }));

        let session = launch_playwright(config, request).unwrap();
        let mut saw_result = false;
        let mut saw_done = false;
        let mut logs: Vec<String> = Vec::new();
        while let Ok(event) = session.events().recv() {
            match event {
                AutomationEvent::DriverEvent(DriverEvent::Custom(val)) => {
                    if val.get("type").and_then(|v| v.as_str()) == Some("result") {
                        saw_result = val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                    }
                    logs.push(format!("driver-custom: {val:?}"));
                }
                AutomationEvent::DriverEvent(DriverEvent::Done { ok, exit_code }) => {
                    saw_done = ok;
                    logs.push(format!("driver-done ok={ok} exit={exit_code:?}"));
                }
                AutomationEvent::Completed { .. } => break,
                AutomationEvent::Console { stream, line } => {
                    logs.push(format!("console:{:?}:{line}", stream));
                }
                other => logs.push(format!("event:{other:?}")),
            }
        }

        let outcome = session.wait().unwrap();
        info!("driver logs:\n{}", logs.join("\n"));
        assert!(matches!(outcome, SessionOutcome::Success { .. }));
        assert!(saw_result, "driver should emit provider result");
        assert!(saw_done, "driver should emit done event");

        // Clean up mock server
        let _ = server.child.kill();
    }
}
