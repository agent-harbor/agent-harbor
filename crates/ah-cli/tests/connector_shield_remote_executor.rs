// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Department SaaS Connectors **M7f** (operator decision E): a launch on a
//! remote executor (`--sandbox-type devcontainer` or `vm`) whose connectors
//! declare `shield_patterns` is refused before any side effect.
//!
//! The patterns run only in the session's `llm-api-proxy`, which only the
//! local launch hands them to. A remote executor receives the Extension set as
//! a pre-materialized bundle and nothing in it applies the patterns, so the
//! launch is refused right after the enablement gate, before argument
//! validation, the executor's boot or the bundle.
//!
//! The test runs the real `ah agent start` binary against a real Extension
//! store under its own `AH_HOME`, for both remote executor kinds. The fixture
//! launch has no prompt and `--non-interactive`, so a launch that passes the
//! refusal stops at argument validation, which is the control's proof that it
//! got past the check; no executor is ever booted.
//!
//! # Mocks
//!
//! None.
//!
//! Each test writes its full output under
//! `target/test-logs/connector-shield-remote-executor/` and prints the path
//! only on failure.

use ah_process_output::ReliableOutput;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "common/user_profile.rs"]
mod user_profile;

/// A per-test log file; its path and size are printed only when the test
/// panics.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/connector-shield-remote-executor");
        fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    // Test-failure output pointing at the log (allowed for tests by
    // specs/Logging-Guidelines.md); no tracing subscriber is installed.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The message argument validation refuses the fixture launch with: its
/// presence proves the launch passed the shield-pattern refusal.
const PAST_THE_CHECK: &str = "--non-interactive with no prompt";

/// What the refusal says, whichever executor kind.
const REFUSAL: &str = "declare shield_patterns";

/// Install a read-only connector `name` declaring `patterns` into `store`. It
/// declares a skill and no MCP server, so nothing needs the Connector Tool
/// Gateway.
fn install_connector(store: &Path, name: &str, patterns: &[&str]) {
    let dir = store.join(name);
    fs::create_dir_all(&dir).expect("create the connector directory");
    let list: Vec<String> = patterns.iter().map(|p| format!("\"{p}\"")).collect();
    fs::write(
        dir.join("extension.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} connector\"\n\
             categories = [\"saas-connector\"]\n\n[[skills]]\npath = \"SKILL.md\"\n\n\
             [connector_policy]\ndepartment = \"finance\"\n\
             allowed_egress_hosts = [\"api.{name}.example\"]\n\
             read_only_tools = [\"{name}.records.list\"]\nforbidden_tools = [\"*\"]\n\
             shield_patterns = [{}]\n",
            list.join(", ")
        ),
    )
    .expect("write the manifest");
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n"),
    )
    .expect("write the skill");
}

/// Run `ah agent start --non-interactive --sandbox --sandbox-type <kind>
/// --with <connector>` with no prompt, returning (success, stderr).
fn launch(
    log: &mut TestLog,
    home: &Path,
    repo: &Path,
    kind: &str,
    connector: &str,
) -> (bool, String) {
    let repo_arg = repo.to_string_lossy().to_string();
    let args = [
        "agent",
        "start",
        "--agent",
        "gemini",
        "--non-interactive",
        "--sandbox",
        "--sandbox-type",
        kind,
        "--with",
        connector,
        "--cwd",
        &repo_arg,
    ];
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .current_dir(repo)
        .env("AH_HOME", home)
        .envs(user_profile::user_profile_env(&home.join("profile")))
        .args(args);
    for key in [
        "AH_API_BASE_URL",
        "AH_REMOTE_SERVER",
        "AH_DAEMON_DB_PATH",
        "AH_LIB_DIR",
        "AH_THIRD_PARTY_GRANT",
    ] {
        command.env_remove(key);
    }
    let output = command.reliable_output().expect("run the ah binary");
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    log.record(format!(
        "$ ah {}\nstatus: {}\nstdout:\n{}\nstderr:\n{stderr}\n",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout)
    ));
    (output.status.success(), stderr)
}

/// A connector declaring `shield_patterns` is refused on both remote executor
/// kinds before argument validation, naming the connector, its patterns and
/// the remote executor; the same launch of a connector declaring none passes
/// the check and stops at argument validation.
#[test]
fn a_remote_executor_launch_with_a_shield_pattern_connector_is_refused() {
    let mut log = TestLog::new("remote-executor-shield-patterns");
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join(".agents")).expect("create the repository");
    install_connector(
        &home.join("extensions"),
        "ledger-a",
        &["iban", "routing_number"],
    );
    install_connector(&home.join("extensions"), "ledger-plain", &[]);

    for kind in ["vm", "devcontainer"] {
        let (ok, stderr) = launch(&mut log, &home, &repo, kind, "ledger-a");
        assert!(!ok, "{kind}: the launch is refused");
        for needle in [
            "connector(s) [\"ledger-a\"] declare shield_patterns [\"iban\", \"routing_number\"]",
            &format!("the agent runs in a remote executor (--sandbox-type {kind})"),
            "would reach the provider untokenized",
        ] {
            assert!(
                stderr.contains(needle),
                "{kind}: missing {needle:?} in:\n{stderr}"
            );
        }
        assert!(
            !stderr.contains(PAST_THE_CHECK),
            "{kind}: refused before argument validation:\n{stderr}"
        );

        // Control: no declared pattern, no refusal.
        let (ok, stderr) = launch(&mut log, &home, &repo, kind, "ledger-plain");
        assert!(!ok, "{kind}: the control stops at argument validation");
        assert!(!stderr.contains(REFUSAL), "{kind}: not refused:\n{stderr}");
        assert!(
            stderr.contains(PAST_THE_CHECK),
            "{kind}: past the check:\n{stderr}"
        );
    }
}
