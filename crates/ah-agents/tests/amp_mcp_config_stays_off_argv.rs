// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Issue #394: an Amp launch must not carry its MCP servers' configuration on
//! the command line.
//!
//! A connector server's `env` holds the session's broker secret in
//! `HTTPS_PROXY` (`http://ah-session:<secret>@127.0.0.1:<port>`). Amp was
//! handed that configuration as `--mcp-config '<json>'`, so the secret sat in
//! Amp's argv, readable by every local user (`/proc/<pid>/cmdline`, `ps`), and
//! in the info-level "Amp CLI command prepared" log line, whose redactor did
//! not know URL userinfo. Amp's `--mcp-config` also takes a file path; the
//! launch now writes an owner-only file and passes, and logs, only its path.
//!
//! `prepare_launch` builds the command without spawning it, so no Amp binary
//! is needed.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_agents::amp::AmpAgent;
use ah_agents::mcp_config::{McpServerConfig, McpTransportType, write_mcp_config_file};
use ah_agents::{AgentExecutor as _, AgentLaunchConfig};

/// The dummy broker secret. Distinctive, so any appearance is unambiguous.
const SECRET: &str = "s3cr3t-DUMMY-394-broker-0123456789abcdef";

/// These tests change `HOME`. nextest runs each test in its own process; plain
/// `cargo test` runs them on threads of one, so they also take this lock.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// A per-test log under `.result/amp-mcp-config-tests/`, named on failure only.
/// It records outcomes, never the secret or the configuration text.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/amp-mcp-config-tests");
        std::fs::create_dir_all(&root).expect("create the log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(root)
            .expect("create the log")
            .keep()
            .expect("keep the log");
        Self { file, path }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "Amp MCP config test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Points `HOME` at a test directory and restores it when dropped, so a
/// failing assertion cannot leak the change into a later test.
struct HomeOverride(Option<OsString>);

impl HomeOverride {
    fn set(home: &Path) -> Self {
        let saved = std::env::var_os("HOME");
        // SAFETY of the environment change: ENV_LOCK serializes the tests of
        // this file, and nextest runs each test in its own process.
        unsafe { std::env::set_var("HOME", home) };
        Self(saved)
    }
}

impl Drop for HomeOverride {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe {
            match self.0.take() {
                Some(home) => std::env::set_var("HOME", home),
                None => std::env::remove_var("HOME"),
            }
        }
    }
}

/// Everything `tracing` writes while a test prepares a launch.
#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl CapturedLogs {
    fn text(&self) -> String {
        let bytes = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn proxy_url() -> String {
    format!("http://ah-session:{SECRET}@127.0.0.1:43123")
}

/// A connector MCP server as the connector launch configures one: its
/// `HTTPS_PROXY` names the session's broker with the broker's secret.
fn connector_server() -> McpServerConfig {
    McpServerConfig {
        name: "saas-connector".to_string(),
        transport_type: McpTransportType::Stdio,
        command: Some("ah-mcp-connector".to_string()),
        args: Some(vec![
            "serve".to_string(),
            "--service".to_string(),
            "saas-echo".to_string(),
        ]),
        url: None,
        env: Some(std::collections::HashMap::from([(
            "HTTPS_PROXY".to_string(),
            proxy_url(),
        )])),
        headers: None,
        timeout: None,
        tools: None,
    }
}

fn launch_config(home: &Path, work: &Path) -> AgentLaunchConfig {
    let mut config = AgentLaunchConfig::new(home)
        .working_dir(work)
        .prompt("summarize the open invoices")
        .copy_credentials(false);
    config.mcp_servers = vec![connector_server()];
    config
}

/// Prepare an Amp launch of `config`: its argv, and everything it logged.
///
/// The launch runs to completion on a current-thread runtime of its own, so
/// the tests stay synchronous and hold `ENV_LOCK` in plain code, never across
/// an await point (`clippy::await_holding_lock`). `block_on` polls on this
/// thread, where the capturing subscriber is the default.
fn prepare(config: AgentLaunchConfig) -> (Vec<String>, String) {
    let logs = CapturedLogs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build the test's runtime");
    let cmd = runtime
        .block_on(AmpAgent::new().prepare_launch(config))
        .expect("prepare_launch succeeds");
    let args = cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
    (args, logs.text())
}

/// The value after `--mcp-config`.
fn mcp_config_value(args: &[String]) -> &str {
    let at = args
        .iter()
        .position(|arg| arg == "--mcp-config")
        .expect("--mcp-config is on the command line");
    args.get(at + 1).expect("--mcp-config has a value")
}

/// The file named by `--mcp-config`, parsed.
fn written_config(path: &Path) -> serde_json::Value {
    let text = std::fs::read_to_string(path).expect("the --mcp-config file exists");
    serde_json::from_str(&text).expect("the --mcp-config file is JSON")
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

/// Every regular file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(_) => files.push(path),
                Err(_) => {}
            }
        }
    }
    files
}

#[test]
fn amp_mcp_servers_reach_amp_through_an_owner_only_file_never_argv() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut log = TestLog::new("amp_mcp_config_isolated_home");
    let root = tempfile::tempdir().expect("tempdir");
    let home = root.path().join("session-home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).expect("create the work dir");

    let (args, logs) = prepare(launch_config(&home, &work));
    let on_argv = args.iter().any(|arg| arg.contains(SECRET));
    let in_logs = logs.contains(SECRET);
    log.line(format!(
        "secret on argv: {on_argv}; secret in the log: {in_logs}; {} arguments",
        args.len()
    ));
    assert!(!on_argv, "the broker secret is on Amp's command line");
    assert!(!in_logs, "the broker secret is in the launch log");
    assert!(
        logs.contains("Amp CLI command prepared"),
        "the launch is still logged"
    );

    let path = PathBuf::from(mcp_config_value(&args));
    log.line(format!("--mcp-config names {}", path.display()));
    assert!(
        path.starts_with(&home),
        "an isolated launch keeps its MCP config in its own session home: {path:?}"
    );
    #[cfg(unix)]
    assert_eq!(mode_of(&path), 0o600, "the MCP config is owner-only");
    let written = written_config(&path);
    assert_eq!(written["saas-connector"]["command"], "ah-mcp-connector");
    assert_eq!(
        written["saas-connector"]["env"]["HTTPS_PROXY"],
        proxy_url().as_str(),
        "Amp still gets the server's env, from the file"
    );
}

#[test]
fn a_host_home_amp_launch_writes_its_mcp_config_outside_home_once_per_launch() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut log = TestLog::new("amp_mcp_config_host_home");
    let root = tempfile::tempdir().expect("tempdir");
    let home = root.path().join("caller-home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("create the home");
    std::fs::create_dir_all(&work).expect("create the work dir");

    // The launch home IS the caller's HOME: a `--home-isolation host` launch.
    let (first, second) = {
        let _home = HomeOverride::set(&home);
        let first = prepare(launch_config(&home, &work));
        let second = prepare(launch_config(&home, &work));
        (first, second)
    };
    for (args, logs) in [&first, &second] {
        let on_argv = args.iter().any(|arg| arg.contains(SECRET));
        log.line(format!(
            "secret on argv: {on_argv}; in the log: {}",
            logs.contains(SECRET)
        ));
        assert!(!on_argv, "the broker secret is on Amp's command line");
        assert!(
            !logs.contains(SECRET),
            "the broker secret is in the launch log"
        );
    }

    let paths = [
        PathBuf::from(mcp_config_value(&first.0)),
        PathBuf::from(mcp_config_value(&second.0)),
    ];
    log.line(format!("--mcp-config names {paths:?}"));
    assert_ne!(
        paths[0], paths[1],
        "each launch gets its own file, not one every host-home session shares"
    );
    for path in &paths {
        assert!(
            !path.starts_with(&home),
            "a host-home launch must not write into the caller's HOME: {path:?}"
        );
        #[cfg(unix)]
        {
            assert_eq!(mode_of(path), 0o600, "the MCP config is owner-only");
            let dir = path.parent().expect("the file has a directory");
            assert_eq!(mode_of(dir), 0o700, "its directory is owner-only");
        }
        assert_eq!(
            written_config(path)["saas-connector"]["env"]["HTTPS_PROXY"],
            proxy_url().as_str()
        );
    }
    let leaked: Vec<PathBuf> = files_under(&home)
        .into_iter()
        .filter(|file| {
            std::fs::read_to_string(file).map(|text| text.contains(SECRET)).unwrap_or(false)
        })
        .collect();
    assert!(
        leaked.is_empty(),
        "the caller's HOME holds the secret: {leaked:?}"
    );

    // The per-launch directories are this test's; leave nothing behind.
    for path in &paths {
        if let Some(dir) = path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// The shared writer behind Claude Code's and Copilot's `mcp-config.json`
/// writes the same server `env` and is owner-only as well. A previous file with
/// wider permissions, or a symlink planted where the file goes, is replaced
/// rather than written through.
#[cfg(unix)]
#[test]
fn the_shared_mcp_config_writer_is_owner_only_and_never_writes_through_a_symlink() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut log = TestLog::new("amp_mcp_config_shared_writer");
    let root = tempfile::tempdir().expect("tempdir");

    let wide = root.path().join("home/mcp-config.json");
    std::fs::create_dir_all(wide.parent().expect("parent")).expect("create the home");
    std::fs::write(&wide, "{}").expect("write the previous config");
    std::fs::set_permissions(&wide, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    write_mcp_config_file(&[connector_server()], &wide).expect("write the config");
    log.line(format!("rewritten config mode {:o}", mode_of(&wide)));
    assert_eq!(mode_of(&wide), 0o600, "a rewritten config is owner-only");
    assert!(std::fs::read_to_string(&wide).expect("read").contains("saas-connector"));

    let target = root.path().join("elsewhere.txt");
    std::fs::write(&target, "untouched").expect("write the symlink target");
    let planted = root.path().join("home/planted.json");
    std::os::unix::fs::symlink(&target, &planted).expect("plant the symlink");
    write_mcp_config_file(&[connector_server()], &planted).expect("write the config");
    let replaced = std::fs::symlink_metadata(&planted).expect("metadata");
    log.line(format!(
        "planted path is a symlink after the write: {}",
        replaced.file_type().is_symlink()
    ));
    assert!(
        !replaced.file_type().is_symlink(),
        "the symlink is replaced by the config"
    );
    assert_eq!(mode_of(&planted), 0o600);
    assert_eq!(
        std::fs::read_to_string(&target).expect("read the target"),
        "untouched",
        "nothing is written through the symlink"
    );
    let staged: Vec<_> = std::fs::read_dir(root.path().join("home"))
        .expect("list the home")
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(".ah-private-"))
        .collect();
    assert!(staged.is_empty(), "no staging file is left behind");
}
