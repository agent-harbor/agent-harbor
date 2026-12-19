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
    stderr: String,
}

fn ah(log: &mut TestLog, cwd: &Path, args: &[&str]) -> Run {
    ah_with(log, cwd, args, &[])
}

/// `ah` with extra environment variables; the fit baseline variable is
/// cleared unless given, so the host's never leaks into a test.
fn ah_with(log: &mut TestLog, cwd: &Path, args: &[&str], vars: &[(&str, &str)]) -> Run {
    let home = cwd.join(".home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command.env_remove("AH_CLOUD_FIT_BASELINE");
    for (k, v) in vars {
        command.env(k, v);
    }
    let output = command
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
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    log.line(format!("$ ah {}", args.join(" ")));
    log.line(format!("status {}", run.status));
    log.line(&run.stdout);
    log.line(&run.stderr);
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
fn cloud_commands_take_service_and_refuse_what_a_service_cannot_run() {
    let mut log = TestLog::new("service-flag");
    let ws = fixture_workspace();
    // Refused before any login is read: no Claude config exists here, and
    // Antigravity has no `log` route (only launch, status and land).
    let run = ah(
        &mut log,
        ws.path(),
        &[
            "cloud",
            "log",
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
        value["error"]["message"].as_str().unwrap().contains("launch, status and land"),
        "{value}"
    );

    // `status` runs on Antigravity: a conversation this device never
    // launched is not found, answered from the local record before agy runs.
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
    assert_eq!(run.status, 4, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(value["error"]["code"], "not_found", "{value}");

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

// ---------------------------------------------------------------------------
// Fit gating (CENV-AREQ5, CENV-M9; specs/Cloud-Environments.md § Fit)
// ---------------------------------------------------------------------------

fn gate_baseline() -> PathBuf {
    sessions_crate().join("tests/fixtures/fit/gate-baseline.json")
}

/// The golden fixture plus one Codex environment per selection of the gate
/// fixture (Codex's default tier is Codex Plus: 8 GiB disk, 8 GiB RAM).
fn fit_workspace() -> tempfile::TempDir {
    let mut declaration =
        std::fs::read_to_string(sessions_crate().join("tests/fixtures/cloud-environments.toml"))
            .unwrap();
    for (env, selector) in [
        ("oversized", "huge-mono"),
        ("hungry", "hungry-app"),
        ("tight", "tight-lib"),
        ("fitting", "small-svc"),
        ("unmeasured", "never-measured"),
        ("partial", "partial-bundle"),
    ] {
        declaration.push_str(&format!(
            "\n[environment.{env}]\nbundle = {{ selector = \"{selector}\", family = \"devshell-reprobuild\" }}\n\
             secrets = [\"ARTIFACT_READER\"]\n\n[environment.{env}.services]\ncodex = {{ accounts = [\"pro-1\"] }}\n"
        ));
    }
    workspace(&declaration)
}

fn apply_json(log: &mut TestLog, ws: &Path, env: &str, extra: &[&str]) -> (Run, Value) {
    let baseline = gate_baseline();
    let mut args = vec![
        "cloud",
        "env",
        "apply",
        env,
        "--baseline",
        baseline.to_str().unwrap(),
        "--json",
    ];
    args.extend_from_slice(extra);
    let run = ah(log, ws, &args);
    let value: Value =
        serde_json::from_str(&run.stdout).unwrap_or_else(|e| panic!("{e}: {}", run.stdout));
    (run, value)
}

#[test]
fn fit_refuses_an_oversized_selection() {
    let mut log = TestLog::new("fit-oversized");
    let ws = fit_workspace();

    // Oversized: refused before anything is written, naming disk and both figures.
    let (run, value) = apply_json(&mut log, ws.path(), "oversized", &[]);
    assert_eq!(run.status, 19, "{}", run.stdout);
    let row = &value["applied"][0];
    assert_eq!(row["result"]["outcome"], "failed", "{value}");
    assert_eq!(row["result"]["code"], "unfit");
    let message = row["result"]["message"].as_str().unwrap();
    assert!(
        message.contains("disk needs 24.00 GiB (25769803776 bytes)"),
        "{message}"
    );
    assert!(
        message.contains("the tier has 8.00 GiB (8589934592 bytes)"),
        "{message}"
    );
    assert!(message.contains("Codex Plus"), "{message}");
    assert_eq!(row["fit"]["verdict"], "does-not-fit");
    assert_eq!(row["fit"]["repos"][0]["disk"]["need"], 25_769_803_776_u64);
    assert!(
        row.get("digest").is_none(),
        "nothing was rendered for a refused service"
    );
    assert!(find_named(ws.path(), "cloud-env-bindings.json").is_empty());
    // A dry run is refused the same way.
    let (run, _) = apply_json(&mut log, ws.path(), "oversized", &["--dry-run"]);
    assert_eq!(run.status, 19, "{}", run.stdout);

    // RAM is named when it is the short resource.
    let (run, value) = apply_json(&mut log, ws.path(), "hungry", &["--dry-run"]);
    assert_eq!(run.status, 19, "{}", run.stdout);
    let message = value["applied"][0]["result"]["message"].as_str().unwrap();
    assert!(
        message.contains("RAM needs 12.00 GiB") && message.contains("the tier has 8.00 GiB"),
        "{message}"
    );

    // Inside the 10% headroom: refused, naming the limit.
    let (run, value) = apply_json(&mut log, ws.path(), "tight", &["--dry-run"]);
    assert_eq!(run.status, 19, "{}", run.stdout);
    let message = value["applied"][0]["result"]["message"].as_str().unwrap();
    assert!(message.contains("over 7.20 GiB"), "{message}");

    // A larger tier of the same service takes it.
    let (run, value) = apply_json(
        &mut log,
        ws.path(),
        "oversized",
        &["--dry-run", "--tier", "codex-pro"],
    );
    assert_eq!(run.status, 0, "{}", run.stdout);
    assert_eq!(value["applied"][0]["result"]["outcome"], "would-apply");
    assert_eq!(value["applied"][0]["fit"]["verdict"], "fits");

    // --allow-unfit applies it anyway, with a warning naming the figures.
    let (run, value) = apply_json(
        &mut log,
        ws.path(),
        "oversized",
        &["--dry-run", "--allow-unfit"],
    );
    assert_eq!(run.status, 0, "{}", run.stdout);
    assert_eq!(value["applied"][0]["result"]["outcome"], "would-apply");
    assert!(
        run.stderr.contains("--allow-unfit") && run.stderr.contains("24.00 GiB"),
        "{}",
        run.stderr
    );

    // A fitting selection is applied, with no fit warning.
    let (run, value) = apply_json(&mut log, ws.path(), "fitting", &["--dry-run"]);
    assert_eq!(run.status, 0, "{}", run.stdout);
    assert_eq!(value["applied"][0]["result"]["outcome"], "would-apply");
    assert_eq!(value["applied"][0]["fit"]["verdict"], "fits");
    assert!(!run.stderr.contains("warning:"), "{}", run.stderr);
    // Without --dry-run it passes the gate and reaches the service's write
    // path (whatever that answers here: Codex's is milestone CENV-M7), never
    // `unfit`; the rendered digest shows it got past the gate.
    let (run, value) = apply_json(&mut log, ws.path(), "fitting", &[]);
    assert_ne!(value["applied"][0]["result"]["code"], "unfit", "{value}");
    assert!(value["applied"][0]["digest"].as_str().is_some(), "{value}");
    assert_ne!(run.status, 19);

    // An unmeasured selection is applied with a warning.
    let (run, value) = apply_json(&mut log, ws.path(), "unmeasured", &["--dry-run"]);
    assert_eq!(run.status, 0, "{}", run.stdout);
    assert_eq!(value["applied"][0]["result"]["outcome"], "would-apply");
    assert_eq!(value["applied"][0]["fit"]["verdict"], "unmeasured");
    assert!(
        run.stderr
            .contains("warning: codex: selection \"never-measured\" is unmeasured"),
        "{}",
        run.stderr
    );

    // So is a partly measured one.
    let (run, value) = apply_json(&mut log, ws.path(), "partial", &["--dry-run"]);
    assert_eq!(run.status, 0, "{}", run.stdout);
    assert_eq!(value["applied"][0]["fit"]["verdict"], "incomplete");
    assert!(
        run.stderr.contains("only partly measured"),
        "{}",
        run.stderr
    );
}

#[test]
fn fit_baseline_is_found_from_the_variable_or_reprobuild_pm_and_refused_when_broken() {
    let mut log = TestLog::new("fit-baseline-source");
    let ws = fit_workspace();
    let args = ["cloud", "env", "apply", "oversized", "--dry-run", "--json"];

    // No baseline anywhere: unmeasured, applied with a warning.
    let run = ah(&mut log, ws.path(), &args);
    assert_eq!(run.status, 0, "{}", run.stdout);
    assert!(
        run.stderr.contains("no fit baseline was found"),
        "{}",
        run.stderr
    );

    // $AH_CLOUD_FIT_BASELINE.
    let baseline = gate_baseline();
    let run = ah_with(
        &mut log,
        ws.path(),
        &args,
        &[("AH_CLOUD_FIT_BASELINE", baseline.to_str().unwrap())],
    );
    assert_eq!(run.status, 19, "{}", run.stdout);

    // The newest baseline of reprobuild-pm's Measurements/ in the workspace.
    let measurements = ws.path().join("reprobuild-pm/Measurements");
    std::fs::create_dir_all(&measurements).unwrap();
    std::fs::copy(
        &baseline,
        measurements.join("2026-12-16-Workspace-Cloud-Fit-Baseline.json"),
    )
    .unwrap();
    let run = ah(&mut log, &ws.path().join("sub/dir"), &args);
    assert_eq!(run.status, 19, "{}", run.stdout);

    // A broken baseline is an error, never silently unmeasured.
    std::fs::write(
        measurements.join("2026-12-17-Workspace-Cloud-Fit-Baseline.json"),
        "{}",
    )
    .unwrap();
    let run = ah(&mut log, ws.path(), &args);
    assert_eq!(run.status, 2, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(value["error"]["code"], "invalid_baseline");

    // A --tier of a service not applied is a usage error.
    let run = ah(
        &mut log,
        ws.path(),
        &[
            "cloud",
            "env",
            "apply",
            "oversized",
            "--tier",
            "cursor-cloud",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(run.status, 2, "{}", run.stdout);
}

#[test]
fn cloud_fit_reports_the_verdict_and_figures_per_service() {
    let mut log = TestLog::new("fit-command");
    let ws = fit_workspace();
    let baseline = gate_baseline();
    let b = baseline.to_str().unwrap();

    // A declared environment: its selector on its declared services.
    let run = ah(
        &mut log,
        ws.path(),
        &["cloud", "fit", "oversized", "--baseline", b, "--json"],
    );
    assert_eq!(run.status, 0, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(value["selector"], "huge-mono");
    let rows = value["fit"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["service"], "codex");
    assert_eq!(rows[0]["verdict"], "does-not-fit");
    assert_eq!(rows[0]["refused"], true);

    // A bare selector (a project of the baseline) on every service, with the
    // panel's verdict per default tier.
    let run = ah(
        &mut log,
        ws.path(),
        &["cloud", "fit", "monoproj", "--baseline", b, "--json"],
    );
    assert_eq!(run.status, 0, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    let verdicts: Vec<(String, String)> = value["fit"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["tier"].as_str().unwrap().into(),
                r["verdict"].as_str().unwrap().into(),
            )
        })
        .collect();
    let expected: Vec<(String, String)> = [
        ("claude-code-web", "fits"),
        ("codex-plus", "does-not-fit"),
        ("cursor-cloud", "fits"),
        ("copilot-default", "does-not-fit"),
        ("antigravity-ultra", "fits"),
    ]
    .iter()
    .map(|(t, v)| ((*t).into(), (*v).into()))
    .collect();
    assert_eq!(verdicts, expected);

    // --tier picks a service's other plan.
    let run = ah(
        &mut log,
        ws.path(),
        &[
            "cloud",
            "fit",
            "huge-mono",
            "--tier",
            "codex-pro",
            "--baseline",
            b,
        ],
    );
    assert_eq!(run.status, 0, "{}", run.stdout);
    assert!(
        run.stdout.contains("huge-mono on codex (Codex Pro/Business/Enterprise): fits"),
        "{}",
        run.stdout
    );

    // Status carries the verdict too.
    let run = ah(
        &mut log,
        ws.path(),
        &[
            "cloud",
            "env",
            "status",
            "oversized",
            "--baseline",
            b,
            "--json",
        ],
    );
    assert_eq!(run.status, 0, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(value["environments"][0]["fit"]["verdict"], "does-not-fit");
}
