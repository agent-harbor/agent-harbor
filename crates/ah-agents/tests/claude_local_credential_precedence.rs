// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production-boundary tests for Claude's local credential environment.

use ah_agents::fake_agent_cli::{FakeAgentCli, FakeAppendLog, FakeLogValue};
use ah_agents::{AgentExecutor, AgentLaunchConfig, claude::ClaudeAgent};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const CREDENTIAL_NAMES: [&str; 4] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY_FILE",
    "CLAUDE_CODE_OAUTH_TOKEN",
];

struct EnvVarGuard {
    name: &'static str,
    previous: Option<OsString>,
}

impl EnvVarGuard {
    fn set(name: &'static str, value: impl AsRef<OsStr>) -> Self {
        let previous = std::env::var_os(name);
        std::env::set_var(name, value);
        Self { name, previous }
    }

    fn remove(name: &'static str) -> Self {
        let previous = std::env::var_os(name);
        std::env::remove_var(name);
        Self { name, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.name, value),
            None => std::env::remove_var(self.name),
        }
    }
}

struct HomeGuard {
    _home: EnvVarGuard,
    #[cfg(windows)]
    _userprofile: EnvVarGuard,
}

impl HomeGuard {
    fn set(path: &Path) -> Self {
        Self {
            _home: EnvVarGuard::set("HOME", path),
            #[cfg(windows)]
            _userprofile: EnvVarGuard::set("USERPROFILE", path),
        }
    }
}

struct FailureLog {
    path: PathBuf,
}

impl FailureLog {
    fn new(test_name: &str) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-agents/claude-local-credential-precedence");
        std::fs::create_dir_all(&directory)
            .expect("create Claude credential-precedence test log directory");
        let path = directory.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create unique Claude credential-precedence test log");
        writeln!(file, "test={test_name}")
            .expect("initialize Claude credential-precedence test log");
        Self { path }
    }

    fn append_child_output(&self, output: &std::process::Output) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .expect("open Claude credential-precedence test log");
        writeln!(file, "child_status={}", output.status)
            .expect("write child status to credential-precedence test log");
        writeln!(
            file,
            "child_stdout={}",
            String::from_utf8_lossy(&output.stdout)
        )
        .expect("write child stdout to credential-precedence test log");
        writeln!(
            file,
            "child_stderr={}",
            String::from_utf8_lossy(&output.stderr)
        )
        .expect("write child stderr to credential-precedence test log");
    }

    fn read_environment(&self) -> HashMap<String, String> {
        std::fs::read_to_string(&self.path)
            .expect("read Claude credential-precedence test log")
            .lines()
            .filter_map(|line| line.split_once(": "))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }
}

impl Drop for FailureLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let bytes = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({bytes} bytes)",
                self.path.display()
            );
        }
    }
}

fn install_fake_claude(directory: &Path, log: &FailureLog) -> PathBuf {
    let mut lines = CREDENTIAL_NAMES
        .iter()
        .map(|name| ((*name).to_string(), FakeLogValue::Env((*name).to_string())))
        .collect::<Vec<_>>();
    lines.extend([
        (
            "ANTHROPIC_BASE_URL".to_string(),
            FakeLogValue::Env("ANTHROPIC_BASE_URL".to_string()),
        ),
        (
            "INDEPENDENT_CREDENTIAL".to_string(),
            FakeLogValue::Env("OPENAI_API_KEY".to_string()),
        ),
        (
            "UNRELATED".to_string(),
            FakeLogValue::Env("AH_CLAUDE_LOCAL_TEST_UNRELATED".to_string()),
        ),
    ]);

    ah_agents::fake_agent_cli::install(
        Path::new(env!("CARGO_BIN_EXE_fake_agent_cli")),
        directory,
        "claude",
        &FakeAgentCli {
            append_log: Some(FakeAppendLog {
                path: log.path.clone(),
                lines,
            }),
            ..FakeAgentCli::default()
        },
    )
    .expect("install fake Claude executable")
}

async fn launch_and_capture(
    binary: &Path,
    home: &Path,
    config: AgentLaunchConfig,
    log: &FailureLog,
) -> HashMap<String, String> {
    let _binary_guard = EnvVarGuard::set("AH_CLAUDE_BINARY", binary);
    let _home_guard = HomeGuard::set(home);
    let agent = ClaudeAgent::new();
    let child = agent.launch(config).await.expect("launch fake Claude process");
    let output = child.wait_with_output().await.expect("wait for fake Claude process");
    log.append_child_output(&output);
    assert!(output.status.success(), "fake Claude launch must succeed");
    assert!(
        output.stderr.is_empty(),
        "fake Claude launch must not write stderr"
    );
    log.read_environment()
}

fn base_config(home: &Path, work: &Path) -> AgentLaunchConfig {
    AgentLaunchConfig::new(home)
        .working_dir(work)
        // A non-empty print-mode prompt exercises Claude's final command
        // wrapper, including its transfer of explicit environment removals.
        .prompt("credential precedence probe")
        .copy_credentials(false)
        .unrestricted(false)
}

/// A deployment-selected key is authoritative even when both inheritance and
/// later per-launch variables try to select Claude's subscription credential.
#[tokio::test]
#[serial_test::serial(env)]
async fn configured_key_suppresses_all_effective_child_aliases() {
    let log = FailureLog::new("configured-key-suppresses-all-effective-child-aliases");
    let home = TempDir::new().expect("create temporary Claude home");
    let work = TempDir::new().expect("create temporary Claude working directory");
    let binary_dir = TempDir::new().expect("create fake Claude binary directory");
    let binary = install_fake_claude(binary_dir.path(), &log);

    let _api_key_guard = EnvVarGuard::set("ANTHROPIC_API_KEY", "inherited-api-key");
    let _auth_guard = EnvVarGuard::set("ANTHROPIC_AUTH_TOKEN", "inherited-auth-token");
    let _file_guard = EnvVarGuard::set("ANTHROPIC_API_KEY_FILE", "/inherited/key-file");
    let _oauth_guard = EnvVarGuard::set("CLAUDE_CODE_OAUTH_TOKEN", "inherited-setup-token");
    let _independent_guard = EnvVarGuard::set("OPENAI_API_KEY", "inherited-openai-key");
    let _unrelated_guard = EnvVarGuard::set("AH_CLAUDE_LOCAL_TEST_UNRELATED", "inherited-value");

    let config = base_config(home.path(), work.path())
        .api_server("http://127.0.0.1:43123")
        .api_key("deployment-api-key")
        .env("ANTHROPIC_API_KEY", "launch-api-key")
        .env("ANTHROPIC_AUTH_TOKEN", "launch-auth-token")
        .env("ANTHROPIC_API_KEY_FILE", "/launch/key-file")
        .env("CLAUDE_CODE_OAUTH_TOKEN", "launch-setup-token")
        .env("OPENAI_API_KEY", "launch-openai-key")
        .env("AH_CLAUDE_LOCAL_TEST_UNRELATED", "launch-value");

    let env = launch_and_capture(&binary, home.path(), config, &log).await;
    assert_eq!(
        env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("deployment-api-key")
    );
    assert_eq!(
        env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
        Some("")
    );
    assert_eq!(
        env.get("ANTHROPIC_API_KEY_FILE").map(String::as_str),
        Some("")
    );
    assert_eq!(
        env.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str),
        Some("")
    );
    assert_eq!(
        env.get("ANTHROPIC_BASE_URL").map(String::as_str),
        Some("http://127.0.0.1:43123")
    );
    assert_eq!(
        env.get("INDEPENDENT_CREDENTIAL").map(String::as_str),
        Some("launch-openai-key")
    );
    assert_eq!(
        env.get("UNRELATED").map(String::as_str),
        Some("launch-value")
    );
}

/// A placeholder exists only to make an unauthenticated CLI start; an
/// operator's subscription form must remain the exact child credential.
#[tokio::test]
#[serial_test::serial(env)]
async fn placeholder_preserves_operator_credential_form() {
    let log = FailureLog::new("placeholder-preserves-operator-credential-form");
    let home = TempDir::new().expect("create temporary Claude home");
    let work = TempDir::new().expect("create temporary Claude working directory");
    let binary_dir = TempDir::new().expect("create fake Claude binary directory");
    let binary = install_fake_claude(binary_dir.path(), &log);

    let _api_key_guard = EnvVarGuard::remove("ANTHROPIC_API_KEY");
    let _auth_guard = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let _file_guard = EnvVarGuard::remove("ANTHROPIC_API_KEY_FILE");
    let _oauth_guard = EnvVarGuard::set(
        "CLAUDE_CODE_OAUTH_TOKEN",
        "  operator-setup-token with spaces  ",
    );
    let _independent_guard = EnvVarGuard::remove("OPENAI_API_KEY");

    let config = base_config(home.path(), work.path())
        .api_server("http://127.0.0.1:43124")
        .placeholder_api_key("ah-proxy-managed");

    let env = launch_and_capture(&binary, home.path(), config, &log).await;
    assert_eq!(env.get("ANTHROPIC_API_KEY").map(String::as_str), Some(""));
    assert_eq!(
        env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
        Some("")
    );
    assert_eq!(
        env.get("ANTHROPIC_API_KEY_FILE").map(String::as_str),
        Some("")
    );
    assert_eq!(
        env.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str),
        Some("  operator-setup-token with spaces  ")
    );
    assert_eq!(
        env.get("ANTHROPIC_BASE_URL").map(String::as_str),
        Some("http://127.0.0.1:43124")
    );
}

/// A placeholder must not normalize a real API key that was supplied in the
/// launch environment, even though that is the variable Agent Harbor writes
/// when it has to inject the placeholder itself.
#[tokio::test]
#[serial_test::serial(env)]
async fn placeholder_preserves_per_launch_api_key_verbatim() {
    let log = FailureLog::new("placeholder-preserves-per-launch-api-key-verbatim");
    let home = TempDir::new().expect("create temporary Claude home");
    let work = TempDir::new().expect("create temporary Claude working directory");
    let binary_dir = TempDir::new().expect("create fake Claude binary directory");
    let binary = install_fake_claude(binary_dir.path(), &log);

    let _api_key_guard = EnvVarGuard::remove("ANTHROPIC_API_KEY");
    let _auth_guard = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let _file_guard = EnvVarGuard::remove("ANTHROPIC_API_KEY_FILE");
    let _oauth_guard = EnvVarGuard::remove("CLAUDE_CODE_OAUTH_TOKEN");
    let _independent_guard = EnvVarGuard::remove("OPENAI_API_KEY");

    let config = base_config(home.path(), work.path())
        .api_server("http://127.0.0.1:43125")
        .placeholder_api_key("ah-proxy-managed")
        .env("ANTHROPIC_API_KEY", "  operator-api-key with spaces  ");

    let env = launch_and_capture(&binary, home.path(), config, &log).await;
    assert_eq!(
        env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("  operator-api-key with spaces  ")
    );
    assert_eq!(
        env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
        Some("")
    );
    assert_eq!(
        env.get("ANTHROPIC_API_KEY_FILE").map(String::as_str),
        Some("")
    );
    assert_eq!(
        env.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str),
        Some("")
    );
}

/// When the role is genuinely unsatisfied, the placeholder still performs its
/// only intended job: giving the CLI a launchable credential form. For Claude
/// Code that form is `ANTHROPIC_AUTH_TOKEN`, never `ANTHROPIC_API_KEY`, which
/// would stop an interactive launch at "Do you want to use this API key?"
/// (`specs/Credentials-Management.md` § "Placeholder credentials and
/// interactive Claude Code"; FC4 UXFIX, HL15).
#[tokio::test]
#[serial_test::serial(env)]
async fn placeholder_is_injected_only_for_an_unsatisfied_role() {
    let log = FailureLog::new("placeholder-is-injected-only-for-an-unsatisfied-role");
    let home = TempDir::new().expect("create temporary Claude home");
    let work = TempDir::new().expect("create temporary Claude working directory");
    let binary_dir = TempDir::new().expect("create fake Claude binary directory");
    let binary = install_fake_claude(binary_dir.path(), &log);

    let _api_key_guard = EnvVarGuard::remove("ANTHROPIC_API_KEY");
    let _auth_guard = EnvVarGuard::remove("ANTHROPIC_AUTH_TOKEN");
    let _file_guard = EnvVarGuard::remove("ANTHROPIC_API_KEY_FILE");
    let _oauth_guard = EnvVarGuard::remove("CLAUDE_CODE_OAUTH_TOKEN");
    let _independent_guard = EnvVarGuard::remove("OPENAI_API_KEY");

    let config = base_config(home.path(), work.path())
        .api_server("http://127.0.0.1:43126")
        .placeholder_api_key("ah-proxy-managed");

    let env = launch_and_capture(&binary, home.path(), config, &log).await;
    assert_eq!(env.get("ANTHROPIC_API_KEY").map(String::as_str), Some(""));
    assert_eq!(
        env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
        Some("ah-proxy-managed")
    );
    assert_eq!(
        env.get("ANTHROPIC_API_KEY_FILE").map(String::as_str),
        Some("")
    );
    assert_eq!(
        env.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str),
        Some("")
    );
}

/// With no configured credential, local launches retain process fallback and
/// per-launch overrides without normalizing or deleting accepted forms.
#[tokio::test]
#[serial_test::serial(env)]
async fn inherit_preserves_effective_environment_forms() {
    let log = FailureLog::new("inherit-preserves-effective-environment-forms");
    let home = TempDir::new().expect("create temporary Claude home");
    let work = TempDir::new().expect("create temporary Claude working directory");
    let binary_dir = TempDir::new().expect("create fake Claude binary directory");
    let binary = install_fake_claude(binary_dir.path(), &log);

    let _api_key_guard = EnvVarGuard::set("ANTHROPIC_API_KEY", " inherited-api-key ");
    let _auth_guard = EnvVarGuard::set("ANTHROPIC_AUTH_TOKEN", " inherited-auth-token ");
    let _file_guard = EnvVarGuard::set("ANTHROPIC_API_KEY_FILE", " /inherited/key-file ");
    let _oauth_guard = EnvVarGuard::set("CLAUDE_CODE_OAUTH_TOKEN", " inherited-setup-token ");
    let _independent_guard = EnvVarGuard::remove("OPENAI_API_KEY");

    let config = base_config(home.path(), work.path())
        .env("ANTHROPIC_API_KEY", " launch-api-key ")
        .env("ANTHROPIC_AUTH_TOKEN", " launch-auth-token ");

    let env = launch_and_capture(&binary, home.path(), config, &log).await;
    assert_eq!(
        env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some(" launch-api-key ")
    );
    assert_eq!(
        env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
        Some(" launch-auth-token ")
    );
    assert_eq!(
        env.get("ANTHROPIC_API_KEY_FILE").map(String::as_str),
        Some(" /inherited/key-file ")
    );
    assert_eq!(
        env.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str),
        Some(" inherited-setup-token ")
    );
}
