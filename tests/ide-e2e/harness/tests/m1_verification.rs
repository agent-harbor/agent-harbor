// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The `ScenarioHarness`-backed tests below require `ah daemon serve`, which is
// currently Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on
// `#[cfg(unix)]`); only those tests are gated so the mock-editor-host
// verification still runs on Windows.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use ide_e2e_harness::{EditorHost, EvidenceInput, RestSurfaceKind, ScenarioHarness, Screen};
use serde_json::{Value, json};
use serial_test::serial;
use sha2::{Digest, Sha256};
use tokio::time::sleep;
use tui_testing::vt100;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(test_name: &str) -> Result<Self> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .find(|path| path.join("Justfile").exists())
            .context("finding workspace root")?
            .join("target")
            .join("test-logs")
            .join("ide-e2e-harness");
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(format!("{test_name}-{}.log", Uuid::new_v4()));
        let mut file = fs::File::create(&path)
            .with_context(|| format!("creating test log {}", path.display()))?;
        writeln!(file, "test={test_name}")?;
        Ok(Self { path, file })
    }

    fn line(&mut self, line: impl AsRef<str>) -> Result<()> {
        writeln!(self.file, "{}", line.as_ref())?;
        Ok(())
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

fn write_empty_scenario(dir: &Path, name: &str) -> Result<PathBuf> {
    let path = dir.join(format!("{name}.yaml"));
    fs::write(
        &path,
        format!(
            "name: {name}\ntags: [ide-e2e, m1]\nacp:\n  capabilities:\n    loadSession: false\n    promptCapabilities:\n      image: false\n      audio: false\n      embeddedContext: false\n    mcpCapabilities:\n      http: false\n      sse: false\ntimeline: []\n"
        ),
    )
    .with_context(|| format!("writing empty scenario {}", path.display()))?;
    Ok(path)
}

fn assert_non_placeholder_text_file(path: &Path) -> Result<String> {
    assert!(
        path.is_file(),
        "missing evidence artifact {}",
        path.display()
    );
    let contents =
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    assert!(
        !contents.trim().is_empty(),
        "evidence artifact should not be empty: {}",
        path.display()
    );
    assert!(
        !contents.contains("was not present when evidence was captured"),
        "evidence artifact must not be a placeholder: {}",
        path.display()
    );
    Ok(contents)
}

fn process_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid == 0 {
            return false;
        }
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or_default();
        errno == libc::EPERM
    }

    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

async fn wait_for_teardown(pid: u32, base_url: &str, pid_file: &Path) -> Result<()> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(300))
        .build()?;
    let healthz = format!("{base_url}/api/v1/healthz");

    for _ in 0..50 {
        let health_down = client.get(&healthz).send().await.is_err();
        let pid_gone = !process_is_alive(pid);
        let pid_file_removed = !pid_file.exists();
        if health_down && (pid_gone || pid_file_removed) {
            return Ok(());
        }
        sleep(Duration::from_millis(100)).await;
    }

    bail!(
        "daemon did not tear down: pid={pid}, base_url={base_url}, pid_file={}",
        pid_file.display()
    )
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn test_scenario_harness_lifecycle() -> Result<()> {
    let mut log = TestLog::new("test_scenario_harness_lifecycle")?;
    let result = async {
        let temp = tempfile::tempdir().context("creating scenario tempdir")?;
        let scenario_path = write_empty_scenario(temp.path(), "m1_empty_lifecycle")?;

        let harness = ScenarioHarness::start(&scenario_path).await?;
        log.line(format!("evidence_dir={}", harness.evidence_dir().display()))?;

        let client =
            reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build()?;
        let daemon_health = client
            .get(format!("{}/api/v1/healthz", harness.daemon_base_url()))
            .send()
            .await
            .context("requesting daemon health")?;
        assert!(
            daemon_health.status().is_success(),
            "daemon health should be reachable on announced port"
        );

        let llm_health = client
            .get(harness.llm_mock_health_url())
            .send()
            .await
            .context("requesting llm mock health")?;
        assert!(
            llm_health.status().is_success(),
            "LlmMockServer /health should respond"
        );

        let pid = harness.daemon_pid();
        let base_url = harness.daemon_base_url().to_string();
        let pid_file = harness.daemon_pid_file().to_path_buf();
        assert!(
            process_is_alive(pid),
            "daemon pid should be live before teardown"
        );

        drop(harness);
        wait_for_teardown(pid, &base_url, &pid_file).await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;

    if let Err(error) = result {
        log.line(format!("failure={error:?}"))?;
        return Err(error).with_context(|| format!("test log: {}", log.path().display()));
    }
    Ok(())
}

struct MockEditorHost {
    parser: vt100::Parser,
    keys_seen: Vec<String>,
    commands_seen: Vec<String>,
}

impl MockEditorHost {
    fn new() -> Self {
        let mut parser = vt100::Parser::new(8, 40, 0);
        parser.process(b"Agent Harbor\nM1 harness\n");
        Self {
            parser,
            keys_seen: Vec::new(),
            commands_seen: Vec::new(),
        }
    }
}

#[async_trait]
impl EditorHost for MockEditorHost {
    async fn keys(&mut self, keys: &str) -> Result<()> {
        self.keys_seen.push(keys.to_string());
        Ok(())
    }

    async fn execute(&mut self, command: &str) -> Result<()> {
        self.commands_seen.push(command.to_string());
        Ok(())
    }

    async fn eval_json(&mut self, expr: &str) -> Result<Value> {
        Ok(match expr {
            "string" => json!("value"),
            "number" => json!(42),
            other => json!({ "expr": other }),
        })
    }

    fn screen(&self) -> &Screen {
        self.parser.screen()
    }

    fn normalized_screen(&self) -> String {
        self.parser
            .screen()
            .contents()
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[tokio::test]
async fn test_editor_host_trait_compiles() -> Result<()> {
    let mut log = TestLog::new("test_editor_host_trait_compiles")?;
    let result = async {
        let mut host = MockEditorHost::new();
        host.keys("C-x b").await?;
        host.execute("AgentHarbor").await?;
        let string_value: String = host.eval("string").await?;
        let number_value: u64 = host.eval("number").await?;

        assert_eq!(string_value, "value");
        assert_eq!(number_value, 42);
        assert!(host.screen().contents().contains("Agent Harbor"));
        assert!(host.normalized_screen().contains("M1 harness"));
        assert_eq!(host.keys_seen, ["C-x b"]);
        assert_eq!(host.commands_seen, ["AgentHarbor"]);
        Ok::<(), anyhow::Error>(())
    }
    .await;

    if let Err(error) = result {
        log.line(format!("failure={error:?}"))?;
        return Err(error).with_context(|| format!("test log: {}", log.path().display()));
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn test_editor_e2e_evidence_bundle_contract() -> Result<()> {
    let mut log = TestLog::new("test_editor_e2e_evidence_bundle_contract")?;
    let result = async {
        let temp = tempfile::tempdir().context("creating scenario tempdir")?;
        let scenario_path = write_empty_scenario(temp.path(), "m1_empty_evidence")?;
        let mut harness = ScenarioHarness::start(&scenario_path).await?;
        harness.health_check().await?;

        let workspace = temp.path().join("workspace");
        fs::create_dir_all(&workspace)?;
        fs::write(workspace.join("tracked.txt"), "workspace state\n")?;

        let simulated_failure =
            anyhow::anyhow!("expected ActivityCard was missing from the side panel");
        let summary = harness.write_failure_evidence(EvidenceInput {
            failure_summary: simulated_failure.to_string(),
            editor_log: "editor log line\nstack trace intentionally retained in file\n".to_string(),
            request_ids: vec!["req-m1-1".to_string(), "req-m1-2".to_string()],
            screen_snapshot: "Agent Harbor\n<missing card>\n".to_string(),
            dom_snapshot: Some("<main data-testid=\"agent-harbor\"></main>\n".to_string()),
            workspace_roots: vec![workspace.clone()],
        })?;

        assert_eq!(
            summary.evidence_dir,
            harness.evidence_dir(),
            "a failing scenario should write into the harness evidence directory"
        );

        let dir = summary.evidence_dir.clone();
        for required in [
            "daemon.log",
            "ah-webui.stdout.log",
            "ah-webui.stderr.log",
            "editor.log",
            "llm-mock.stdout.log",
            "llm-mock.stderr.log",
            "scenario.yaml",
            "request-ids.json",
            "screen.txt",
            "dom.html",
            "workspace-hashes.json",
        ] {
            assert!(
                dir.join(required).is_file(),
                "missing required evidence artifact {required}"
            );
        }

        let daemon_log = assert_non_placeholder_text_file(&dir.join("daemon.log"))?;
        assert!(
            daemon_log.contains("daemon"),
            "daemon log should contain real daemon output"
        );
        let webui_stdout = assert_non_placeholder_text_file(&dir.join("ah-webui.stdout.log"))?;
        assert!(
            webui_stdout.contains("http://127.0.0.1:"),
            "ah webui stdout should contain the announced daemon URL"
        );
        let llm_stdout = assert_non_placeholder_text_file(&dir.join("llm-mock.stdout.log"))?;
        assert!(
            llm_stdout.contains("[llm-api-proxy] Server listening on port"),
            "llm mock stdout should contain the real test-server port announcement"
        );
        assert_eq!(
            fs::read_to_string(dir.join("scenario.yaml"))?,
            fs::read_to_string(&scenario_path)?,
            "evidence should copy the real scenario YAML"
        );
        assert!(
            fs::read_to_string(dir.join("editor.log"))?
                .contains("stack trace intentionally retained in file"),
            "editor log should keep verbose details in the artifact"
        );
        assert!(
            fs::read_to_string(dir.join("screen.txt"))?.contains("<missing card>"),
            "screen snapshot should capture the failing editor state"
        );
        assert!(
            fs::read_to_string(dir.join("dom.html"))?.contains("agent-harbor"),
            "DOM snapshot should capture the failing webview/editor state"
        );

        let request_ids: Vec<String> =
            serde_json::from_str(&fs::read_to_string(dir.join("request-ids.json"))?)?;
        assert_eq!(request_ids, ["req-m1-1", "req-m1-2"]);

        let workspace_hashes: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("workspace-hashes.json"))?)?;
        let expected_hash = format!("{:x}", Sha256::digest(b"workspace state\n"));
        let workspace_key = workspace.display().to_string();
        let actual_hash = workspace_hashes
            .get("roots")
            .and_then(|roots| roots.get(&workspace_key))
            .and_then(|files| files.get("tracked.txt"))
            .and_then(Value::as_str);
        assert_eq!(actual_hash, Some(expected_hash.as_str()));

        assert!(
            summary.console_summary.len() < 512,
            "console evidence summary should remain compact"
        );
        assert_eq!(summary.console_summary.lines().count(), 1);
        assert!(
            !summary.console_summary.contains("stack trace intentionally retained"),
            "console summary must not inline verbose logs"
        );

        harness.shutdown().await?;
        drop(harness);
        assert!(
            dir.join("daemon.log").is_file(),
            "failure evidence must persist after harness teardown"
        );
        Ok::<(), anyhow::Error>(())
    }
    .await;

    if let Err(error) = result {
        log.line(format!("failure={error:?}"))?;
        return Err(error).with_context(|| format!("test log: {}", log.path().display()));
    }
    Ok(())
}

#[cfg(unix)]
#[ide_e2e_harness::scenario_test("tests/fixtures/m1_macro_empty.yaml")]
#[serial]
async fn test_scenario_test_attribute_macro_wraps_tokio_test(
    mut harness: ScenarioHarness,
) -> Result<()> {
    let mut log = TestLog::new("test_scenario_test_attribute_macro_wraps_tokio_test")?;
    let result = async {
        assert_eq!(harness.scenario_name(), "m1_macro_empty");
        assert_eq!(harness.rest_surface_kind(), RestSurfaceKind::RealDaemon);
        harness.health_check().await?;
        assert!(
            harness.daemon_base_url().starts_with("http://127.0.0.1:"),
            "scenario_test should pass a started real daemon harness"
        );
        assert!(
            harness.llm_mock_health_url().starts_with("http://127.0.0.1:"),
            "scenario_test should pass a started real llm mock harness"
        );
        harness.shutdown().await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;

    if let Err(error) = result {
        log.line(format!("failure={error:?}"))?;
        return Err(error).with_context(|| format!("test log: {}", log.path().display()));
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn test_scenario_harness_uses_real_daemon_not_mock_rest() -> Result<()> {
    let mut log = TestLog::new("test_scenario_harness_uses_real_daemon_not_mock_rest")?;
    let result = async {
        let temp = tempfile::tempdir().context("creating scenario tempdir")?;
        let scenario_path = write_empty_scenario(temp.path(), "m1_empty_real_daemon")?;
        let mut harness = ScenarioHarness::start(&scenario_path).await?;

        assert_eq!(harness.rest_surface_kind(), RestSurfaceKind::RealDaemon);
        assert!(
            harness.daemon_base_url().starts_with("http://127.0.0.1:"),
            "editor hosts should receive the real daemon loopback base URL"
        );
        assert!(
            harness.daemon_pid_file().is_file(),
            "real daemon discovery PID file should exist"
        );
        assert!(
            harness.webui_pid_file().is_file(),
            "legacy webui PID shim should exist for editor auto-discovery"
        );

        let pid_file = fs::read_to_string(harness.daemon_pid_file())?;
        assert!(pid_file.contains("\"rest\""));
        assert!(pid_file.contains(&harness.daemon_pid().to_string()));

        let client =
            reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build()?;
        let response = client
            .get(format!("{}/api/v1/healthz", harness.daemon_base_url()))
            .send()
            .await?;
        assert!(
            response.status().is_success(),
            "REST assertions are satisfied by the daemon, not a per-test mock"
        );

        harness.shutdown().await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;

    if let Err(error) = result {
        log.line(format!("failure={error:?}"))?;
        return Err(error).with_context(|| format!("test log: {}", log.path().display()));
    }
    Ok(())
}
