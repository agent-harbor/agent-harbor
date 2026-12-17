// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud env render` run as the real `ah` binary
//! (`specs/Cloud-Environments.md` § Commands, § Rendered artifacts per
//! service; milestone CENV-M3).
//!
//! No mock: render is pure and writes nothing remote, so the binary runs
//! against a temporary workspace holding the golden fixture declaration of
//! `crates/ah-cloud-sessions/tests/fixtures`, and its output is compared
//! with that crate's golden tree.

#![allow(clippy::disallowed_methods)] // The failure log prints its path.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_process_output::ReliableOutput;
use serde_json::Value;

/// A per-test log, printed (by path) only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("cloud-env-{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("append log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn sessions_crate() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ah-cloud-sessions")
}

/// A workspace whose `.agents/cloud-environments.toml` is `declaration`.
fn workspace(declaration: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".agents")).unwrap();
    std::fs::write(
        dir.path().join(".agents/cloud-environments.toml"),
        declaration,
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("sub/dir")).unwrap();
    dir
}

struct Run {
    status: i32,
    stdout: String,
}

fn ah(log: &mut TestLog, cwd: &Path, args: &[&str]) -> Run {
    let home = cwd.join(".home");
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(args)
        .current_dir(cwd)
        .env("HOME", &home)
        .env("AH_HOME", home.join("ah"))
        .env("AH_LOG_FILE", home.join("ah.log"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .reliable_output()
        .expect("run ah");
    let run = Run {
        status: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    };
    log.line(format!("$ ah {}", args.join(" ")));
    log.line(format!("status {}", run.status));
    log.line(&run.stdout);
    log.line(String::from_utf8_lossy(&output.stderr));
    run
}

fn read_tree(dir: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.insert(rel, std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

#[test]
fn cloud_env_render_writes_the_golden_tree_for_every_service() {
    let mut log = TestLog::new("golden");
    let fixture =
        std::fs::read_to_string(sessions_crate().join("tests/fixtures/cloud-environments.toml"))
            .unwrap();
    let ws = workspace(&fixture);
    for service in ["claude", "codex", "cursor", "copilot", "antigravity"] {
        let out = ws.path().join("out").join(service);
        // Discovery walks up from a subdirectory to the declaration.
        let run = ah(
            &mut log,
            &ws.path().join("sub/dir"),
            &[
                "cloud",
                "env",
                "render",
                "reprobuild",
                "--service",
                service,
                "--out",
                out.to_str().unwrap(),
            ],
        );
        assert_eq!(run.status, 0, "{service}: {}", run.stdout);
        let golden = read_tree(&sessions_crate().join("tests/golden").join(service));
        assert!(
            golden.len() >= 2,
            "{service}: the golden tree is checked in"
        );
        assert_eq!(read_tree(&out), golden, "{service}");
    }
}

#[test]
fn cloud_env_render_json_prints_manifest_and_contents() {
    let mut log = TestLog::new("json");
    let fixture =
        std::fs::read_to_string(sessions_crate().join("tests/fixtures/cloud-environments.toml"))
            .unwrap();
    let ws = workspace(&fixture);
    let run = ah(
        &mut log,
        ws.path(),
        &[
            "cloud",
            "env",
            "render",
            "reprobuild",
            "--service",
            "cursor",
            "--json",
        ],
    );
    assert_eq!(run.status, 0, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(value["service"], "cursor");
    assert!(value["digest"].as_str().unwrap().starts_with("sha256:"));
    assert!(
        value["contents"][".cursor/environment.json"]
            .as_str()
            .unwrap()
            .contains("bash .cursor/ah-setup.sh")
    );
}

#[test]
fn cloud_env_render_refuses_a_secret_value_naming_the_key() {
    let mut log = TestLog::new("secret");
    let fixture =
        std::fs::read_to_string(sessions_crate().join("tests/fixtures/cloud-environments.toml"))
            .unwrap();
    let ws = workspace(&fixture.replace(
        "secrets = [\"ARTIFACT_READER\"]",
        "secrets = [\"ARTIFACT_READER\"]\nARTIFACT_READER = \"hunter2-value\"",
    ));
    let run = ah(
        &mut log,
        ws.path(),
        &[
            "cloud",
            "env",
            "render",
            "reprobuild",
            "--service",
            "claude",
            "--json",
        ],
    );
    assert_eq!(run.status, 2, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(value["error"]["code"], "invalid_declaration");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("environment.reprobuild.ARTIFACT_READER"),
        "{message}"
    );
    assert!(
        !message.contains("hunter2"),
        "the value is never echoed: {message}"
    );
    assert!(!ws.path().join("out").exists());
}

#[test]
fn cloud_env_render_refuses_an_undeclared_service() {
    let mut log = TestLog::new("undeclared");
    let fixture =
        std::fs::read_to_string(sessions_crate().join("tests/fixtures/cloud-environments.toml"))
            .unwrap();
    let ws = workspace(&fixture.replace("cursor = {}\n", ""));
    let run = ah(
        &mut log,
        ws.path(),
        &[
            "cloud",
            "env",
            "render",
            "reprobuild",
            "--service",
            "cursor",
            "--json",
        ],
    );
    assert_eq!(run.status, 2, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    assert!(value["error"]["message"].as_str().unwrap().contains("services.cursor"));
}

/// Every file named `name` under `dir`.
fn find_named(dir: &Path, name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(find_named(&path, name));
            } else if path.file_name().is_some_and(|n| n == name) {
                out.push(path);
            }
        }
    }
    out
}

fn fixture_workspace() -> tempfile::TempDir {
    workspace(
        &std::fs::read_to_string(sessions_crate().join("tests/fixtures/cloud-environments.toml"))
            .unwrap(),
    )
}

#[test]
fn cloud_env_apply_dry_run_writes_nothing() {
    let mut log = TestLog::new("apply-dry-run");
    let ws = fixture_workspace();
    let run = ah(
        &mut log,
        ws.path(),
        &[
            "cloud",
            "env",
            "apply",
            "reprobuild",
            "--service",
            "cursor",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(run.status, 0, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    let rows = value["applied"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{value}");
    assert_eq!(rows[0]["service"], "cursor");
    assert_eq!(rows[0]["result"]["outcome"], "would-apply");
    assert!(find_named(ws.path(), "cloud-env-bindings.json").is_empty());
}

/// Every service has its `CloudService` since CENV-M7 (no `PlannedService`
/// left), so a service that cannot be written fails on its own terms: here
/// Codex, with no Codex login on the host, reads the login before any call.
#[test]
fn cloud_env_apply_without_a_service_login_fails_and_records_nothing() {
    let mut log = TestLog::new("apply-no-login");
    let ws = fixture_workspace();
    let run = ah(
        &mut log,
        ws.path(),
        &[
            "cloud",
            "env",
            "apply",
            "reprobuild",
            "--service",
            "codex",
            "--json",
        ],
    );
    assert_eq!(run.status, 3, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    let result = &value["applied"][0]["result"];
    assert_eq!(result["outcome"], "failed");
    assert_eq!(result["code"], "login_missing", "{value}");
    assert!(find_named(ws.path(), "cloud-env-bindings.json").is_empty());
}

#[test]
fn cloud_env_status_reports_every_declared_service_not_applied() {
    let mut log = TestLog::new("status");
    let ws = fixture_workspace();
    let run = ah(&mut log, ws.path(), &["cloud", "env", "status", "--json"]);
    assert_eq!(run.status, 0, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    let rows = value["environments"].as_array().unwrap();
    let services: Vec<&str> = rows.iter().map(|r| r["service"].as_str().unwrap()).collect();
    assert_eq!(
        services,
        ["claude", "codex", "cursor", "copilot", "antigravity"]
    );
    assert!(rows.iter().all(|r| r["drift"] == "not-applied"), "{value}");
    assert!(
        rows.iter()
            .all(|r| r["rendered_digest"].as_str().unwrap().starts_with("sha256:"))
    );
}

#[test]
fn cloud_commands_take_service_and_refuse_one_not_implemented_yet() {
    let mut log = TestLog::new("service-flag");
    let ws = fixture_workspace();
    // Refused before any login is read: no Claude config exists here.
    let run = ah(
        &mut log,
        ws.path(),
        &[
            "cloud",
            "status",
            "session_0123456789abcdef",
            "--service",
            "antigravity",
            "--json",
        ],
    );
    assert_eq!(run.status, 18, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(value["error"]["code"], "unsupported");
    assert!(
        value["error"]["message"].as_str().unwrap().contains("CENV-M8"),
        "{value}"
    );

    // The registry is service-neutral: listing it by service works.
    let run = ah(
        &mut log,
        ws.path(),
        &[
            "cloud",
            "list",
            "--registry",
            "--service",
            "codex",
            "--json",
        ],
    );
    assert_eq!(run.status, 0, "{}", run.stdout);

    // `aws` is not a cloud coding service.
    let run = ah(
        &mut log,
        ws.path(),
        &["cloud", "aws", "audit", "--service", "claude", "--json"],
    );
    assert_eq!(run.status, 2, "{}", run.stdout);
}
