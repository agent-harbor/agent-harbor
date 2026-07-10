// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "linux")]

use acp_client_runs_scenario::agent_launcher::host_incompatibility_env_var;
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::test_template::{
    AfterTurnContext, AgentScenarioTestOptions, run_agent_scenario_test,
    run_agent_scenario_test_with_options,
};
use acp_client_runs_scenario::workspace_binaries;
use anyhow::{Context, Result};
use serial_test::serial;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tempfile::TempDir;
use tokio::process::Command;
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};

const VERSION_N: &str = "2026.05.27-real-acp-n";
const VERSION_N_PLUS_1: &str = "2026.05.27-real-acp-n-plus-1";

#[derive(Clone)]
struct AdapterUnderTest {
    agent_type: AgentType,
    label: &'static str,
    aliases: &'static [&'static str],
    real_binary: PathBuf,
}

struct EnvGuard {
    key: &'static str,
    original: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: OsString) -> Self {
        let original = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, original }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.original.as_ref() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

struct DaemonTestNamespace {
    _ah_home_guard: EnvGuard,
    _pid_file_guard: EnvGuard,
    _control_sock_guard: EnvGuard,
    _socket_dir_guard: EnvGuard,
    _webui_pid_file_guard: EnvGuard,
    pid_file: PathBuf,
}

impl DaemonTestNamespace {
    fn install(root: &Path) -> Result<Self> {
        let ah_home = root.join("ah-home");
        let socket_dir = root.join("sockets");
        let control_sock = root.join("agentharbor").join("daemon.sock");
        let pid_file = ah_home.join("server.pid");
        let webui_pid_file = ah_home.join("webui.pid");

        fs::create_dir_all(&ah_home).context("create isolated AH_HOME")?;
        fs::create_dir_all(&socket_dir).context("create isolated AH_SOCKET_DIR")?;
        if let Some(parent) = control_sock.parent() {
            fs::create_dir_all(parent).context("create isolated daemon socket dir")?;
        }

        Ok(Self {
            _ah_home_guard: EnvGuard::set("AH_HOME", ah_home.into()),
            _pid_file_guard: EnvGuard::set("AH_DAEMON_PID_FILE", pid_file.clone().into()),
            _control_sock_guard: EnvGuard::set("AH_DAEMON_CONTROL_SOCK", control_sock.into()),
            _socket_dir_guard: EnvGuard::set("AH_SOCKET_DIR", socket_dir.into()),
            _webui_pid_file_guard: EnvGuard::set("AH_WEBUI_PID_FILE", webui_pid_file.into()),
            pid_file,
        })
    }

    fn pid_file(&self) -> &Path {
        &self.pid_file
    }
}

/// SIGKILLs any successor daemon whose PID was published to one of the
/// test's owned PID files.  Without this, every `activate_installed_version`
/// call would leak a long-running `ah daemon serve --upgrade-from …`
/// process on the host — observed as 5+ orphaned daemons consuming ~200 MB
/// each (and competing with sibling tests for the shared SQLite migration
/// disk budget) after a single `just test-rust` run.
struct DaemonReaper {
    pid_files: Vec<PathBuf>,
}

impl DaemonReaper {
    fn new() -> Self {
        Self {
            pid_files: Vec::new(),
        }
    }

    fn watch(&mut self, pid_file: PathBuf) {
        self.pid_files.push(pid_file);
    }
}

impl Drop for DaemonReaper {
    fn drop(&mut self) {
        for path in &self.pid_files {
            let raw = match fs::read_to_string(path) {
                Ok(raw) => raw,
                Err(_) => continue,
            };
            let pid_str = serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| v.get("pid").and_then(|p| p.as_u64()))
                .map(|p| p.to_string());
            let Some(pid_str) = pid_str else { continue };
            // SIGTERM first; the daemon's signal handler shuts down cleanly.
            let _ = std::process::Command::new("kill").arg("-TERM").arg(&pid_str).status();
            std::thread::sleep(std::time::Duration::from_secs(2));
            let _ = std::process::Command::new("kill").arg("-KILL").arg(&pid_str).status();
        }
    }
}

fn init_tracing() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial]
async fn e2e_linux_local_installed_version_real_acp_adapters_survive_activation() -> Result<()> {
    init_tracing();

    let adapters = required_real_adapters()?;
    if adapters.is_empty() {
        ci_skip_tracker::skip!(
            "no host-compatible real ACP adapters remain after the runner pre-flight probe \
             (e.g. AH_TEST_OPENCODE_INCOMPATIBLE filtered out OpenCode)"
        );
    }
    let temp = TempDir::new().context("create test tempdir")?;
    let activation_store = temp.path().join("activation-store");
    let stable_bin = temp.path().join("stable-bin");
    let roots_dir = temp.path().join("external-installed-roots");
    let wrapper_log = temp.path().join("wrapper-launches.log");
    let ah_bin = workspace_binaries::resolve_or_build_binary("ah").context("resolve ah binary")?;

    fs::create_dir_all(&activation_store).context("create activation store")?;
    fs::create_dir_all(&stable_bin).context("create stable launcher dir")?;
    fs::create_dir_all(&roots_dir).context("create external roots dir")?;

    install_stable_launchers(&stable_bin)?;
    let root_n = roots_dir.join(VERSION_N);
    let root_n_plus_1 = roots_dir.join(VERSION_N_PLUS_1);
    create_installed_root(&root_n, VERSION_N, &ah_bin, &adapters, &wrapper_log)?;
    create_installed_root(
        &root_n_plus_1,
        VERSION_N_PLUS_1,
        &ah_bin,
        &adapters,
        &wrapper_log,
    )?;

    let original_path = std::env::var_os("PATH").context("PATH must be set")?;
    let mut test_path = OsString::from(&stable_bin);
    test_path.push(":");
    test_path.push(&original_path);
    let _path_guard = EnvGuard::set("PATH", test_path);
    let _store_guard = EnvGuard::set("AH_ACTIVATION_STORE", activation_store.clone().into());
    let _package_guard = EnvGuard::set(
        "AH_PACKAGE_SOURCE_ROOT",
        temp.path().join("empty-package-source").into(),
    );
    // Redirect the successor daemons' full discovery namespace off both the
    // developer defaults and the suite-level `run-test-suite.sh` overrides.
    // `AH_DAEMON_PID_FILE` has higher precedence than `AH_HOME`, so the PID file
    // must be overridden explicitly for the reaper to watch the file that the
    // successor actually publishes.
    let daemon_namespace = DaemonTestNamespace::install(temp.path())?;
    let mut daemon_reaper = DaemonReaper::new();
    daemon_reaper.watch(daemon_namespace.pid_file().to_path_buf());

    activate_installed_version(&ah_bin, &activation_store, &root_n)
        .await
        .context("activate version N")?;

    let scenario_path =
        workspace_binaries::workspace_root().join("tests/scenarios/e2e/multi_turn_basic.yaml");
    anyhow::ensure!(
        scenario_path.is_file(),
        "required scenario is missing: {}",
        scenario_path.display()
    );

    for adapter in adapters {
        tracing::info!(
            "running installed-version activation proof for {} via {}",
            adapter.label,
            adapter.real_binary.display()
        );

        assert_wrapper_log_has_version(&wrapper_log, &adapter, VERSION_N, false)?;
        assert_wrapper_log_has_version(&wrapper_log, &adapter, VERSION_N_PLUS_1, false)?;

        let activated = Arc::new(AtomicBool::new(false));
        let hook_store = activation_store.clone();
        let hook_root = root_n_plus_1.clone();
        let hook_ah = ah_bin.clone();
        let hook_activated = activated.clone();
        let options = AgentScenarioTestOptions {
            after_turn_hook: Some(Arc::new(move |ctx: AfterTurnContext| {
                let hook_store = hook_store.clone();
                let hook_root = hook_root.clone();
                let hook_ah = hook_ah.clone();
                let hook_activated = hook_activated.clone();
                Box::pin(async move {
                    if ctx.completed_turn_index == 0 {
                        anyhow::ensure!(
                            ctx.total_turns > 1,
                            "activation proof requires a multi-turn scenario"
                        );
                        tracing::info!(
                            "activating N+1 after turn 1 while {:?} session remains live",
                            ctx.agent_type
                        );
                        activate_installed_version(&hook_ah, &hook_store, &hook_root).await?;
                        hook_activated.store(true, Ordering::SeqCst);
                    }
                    Ok(())
                })
            })),
            ..Default::default()
        };

        run_agent_scenario_test_with_options(adapter.agent_type, &scenario_path, options)
            .await
            .with_context(|| {
                format!(
                    "{} old-session scenario failed across N to N+1 activation",
                    adapter.label
                )
            })?;
        anyhow::ensure!(
            activated.load(Ordering::SeqCst),
            "{} did not activate N+1 from the after-turn hook",
            adapter.label
        );
        assert_wrapper_log_has_version(&wrapper_log, &adapter, VERSION_N, true)?;
        assert_wrapper_log_has_version(&wrapper_log, &adapter, VERSION_N_PLUS_1, false)?;

        run_agent_scenario_test(adapter.agent_type, &scenario_path)
            .await
            .with_context(|| {
                format!(
                    "{} new-session scenario failed after N+1 activation",
                    adapter.label
                )
            })?;
        assert_wrapper_log_has_version(&wrapper_log, &adapter, VERSION_N_PLUS_1, true)?;

        // Reset to N so each adapter proves the same transition independently.
        activate_installed_version(&ah_bin, &activation_store, &root_n)
            .await
            .context("reset activation store to N for next adapter")?;
    }

    Ok(())
}

fn required_real_adapters() -> Result<Vec<AdapterUnderTest>> {
    let configs = [
        (
            AgentType::OpenCode,
            "opencode",
            &["opencode-local"][..],
            &["opencode-local"][..],
        ),
        (
            AgentType::Codex,
            "codex",
            &["codex-acp"][..],
            &["codex-acp"][..],
        ),
        (
            AgentType::ClaudeCode,
            "claude",
            &["claude-agent-acp", "claude-code-acp"][..],
            &["claude-agent-acp", "claude-code-acp"][..],
        ),
        (AgentType::Grok, "grok", &["grok"][..], &["grok"][..]),
    ];

    configs
        .into_iter()
        // Drop any agent the runner's pre-flight probe flagged as
        // host-incompatible (e.g. opencode-local SIGILLs on a CPU without
        // AVX2). The remaining adapters keep their full coverage; the caller
        // records a tracked skip only when nothing is left to exercise.
        .filter(|(agent_type, ..)| {
            host_incompatibility_env_var(*agent_type)
                .is_none_or(|env_var| std::env::var_os(env_var).is_none_or(|v| v.is_empty()))
        })
        .map(|(agent_type, label, aliases, launch_aliases)| {
            let real_binary =
                aliases.iter().find_map(|alias| which::which(alias).ok()).with_context(|| {
                    format!(
                        "{label} ACP adapter must be on PATH in the Nix dev shell; tried {}",
                        aliases.join(", ")
                    )
                })?;
            Ok(AdapterUnderTest {
                agent_type,
                label,
                aliases: launch_aliases,
                real_binary,
            })
        })
        .collect()
}

fn install_stable_launchers(stable_bin: &Path) -> Result<()> {
    let launcher =
        workspace_binaries::workspace_root().join("packaging/nfpm/launchers/agent-harbor-launcher");
    anyhow::ensure!(
        launcher.is_file(),
        "production nFPM launcher missing: {}",
        launcher.display()
    );

    for tool in [
        "opencode-local",
        "codex-acp",
        "claude-agent-acp",
        "claude-code-acp",
        "grok",
    ] {
        copy_executable(&launcher, &stable_bin.join(tool))
            .with_context(|| format!("install stable launcher for {tool}"))?;
    }
    Ok(())
}

fn create_installed_root(
    root: &Path,
    version: &str,
    ah_bin: &Path,
    adapters: &[AdapterUnderTest],
    wrapper_log: &Path,
) -> Result<()> {
    fs::create_dir_all(root.join("bin"))
        .with_context(|| format!("create installed root bin dir {}", root.display()))?;
    copy_executable(ah_bin, &root.join("bin/ah")).context("copy ah into installed root")?;

    for adapter in adapters {
        for alias in adapter.aliases {
            write_adapter_wrapper(
                &root.join("bin").join(alias),
                version,
                alias,
                &adapter.real_binary,
                wrapper_log,
            )
            .with_context(|| {
                format!(
                    "write {version} wrapper for {} at {}",
                    adapter.label,
                    root.display()
                )
            })?;
        }
    }
    Ok(())
}

fn copy_executable(source: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    fs::copy(source, dest)
        .with_context(|| format!("copy {} to {}", source.display(), dest.display()))?;
    let mut permissions = fs::metadata(dest)
        .with_context(|| format!("stat {}", dest.display()))?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(dest, permissions)
        .with_context(|| format!("chmod +x {}", dest.display()))?;
    Ok(())
}

fn write_adapter_wrapper(
    path: &Path,
    version: &str,
    alias: &str,
    real_binary: &Path,
    wrapper_log: &Path,
) -> Result<()> {
    let script = format!(
        r#"#!/bin/sh
set -eu
printf 'tool=%s wrapper_version=%s runtime_root=%s runtime_version=%s runtime_channel=%s activation_store=%s real_binary=%s\n' \
  {} \
  {} \
  "${{AH_RUNTIME_ROOT:-}}" \
  "${{AH_RUNTIME_VERSION:-}}" \
  "${{AH_RUNTIME_ROOT_CHANNEL:-}}" \
  "${{AH_ACTIVATION_STORE:-}}" \
  {} \
  >> {}
exec {} "$@"
"#,
        shell_quote(alias),
        shell_quote(version),
        shell_quote_path(real_binary),
        shell_quote_path(wrapper_log),
        shell_quote_path(real_binary)
    );
    fs::write(path, script).with_context(|| format!("write {}", path.display()))?;
    let mut permissions = fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).with_context(|| format!("chmod +x {}", path.display()))
}

async fn activate_installed_version(
    ah_bin: &Path,
    activation_store: &Path,
    installed_root: &Path,
) -> Result<()> {
    let output = Command::new(ah_bin)
        .arg("daemon")
        .arg("activate-installed-version")
        .arg("--installed-version-dir")
        .arg(installed_root)
        .arg("--storage-mode")
        .arg("external-immutable")
        .arg("--activation-store")
        .arg(activation_store)
        .arg("--runtime-channel")
        .arg("native-linux-real-acp")
        .stdin(Stdio::null())
        .output()
        .await
        .with_context(|| format!("run {} activate-installed-version", ah_bin.display()))?;

    anyhow::ensure!(
        output.status.success(),
        "activate-installed-version failed for {}\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        installed_root.display(),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn assert_wrapper_log_has_version(
    wrapper_log: &Path,
    adapter: &AdapterUnderTest,
    version: &str,
    expected: bool,
) -> Result<()> {
    let content = fs::read_to_string(wrapper_log).unwrap_or_default();
    let found = content.lines().any(|line| {
        line.contains(&format!("wrapper_version={version}"))
            && adapter.aliases.iter().any(|alias| line.contains(&format!("tool={alias}")))
    });

    anyhow::ensure!(
        found == expected,
        "wrapper log expectation failed for {} version {}: expected {}, found {}\nlog path: {}\n{}",
        adapter.label,
        version,
        expected,
        found,
        wrapper_log.display(),
        content
    );
    Ok(())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn shell_quote_path(path: &Path) -> String {
    shell_quote(&path.to_string_lossy())
}

#[test]
#[serial]
fn daemon_namespace_overrides_inherited_suite_pid_file() -> Result<()> {
    let temp = TempDir::new().context("create test tempdir")?;
    let inherited_pid_file = temp.path().join("suite-ah-home").join("server.pid");
    let _inherited_pid_guard =
        EnvGuard::set("AH_DAEMON_PID_FILE", inherited_pid_file.clone().into());

    let namespace = DaemonTestNamespace::install(temp.path())?;
    let actual_pid_file =
        PathBuf::from(std::env::var_os("AH_DAEMON_PID_FILE").context("AH_DAEMON_PID_FILE set")?);

    assert_ne!(
        actual_pid_file, inherited_pid_file,
        "the test namespace must not inherit the suite-level daemon PID file"
    );
    assert_eq!(actual_pid_file, namespace.pid_file());
    assert_eq!(
        actual_pid_file.file_name().and_then(|name| name.to_str()),
        Some("server.pid")
    );
    assert!(
        actual_pid_file.parent().is_some_and(Path::is_dir),
        "daemon PID file parent should exist: {}",
        actual_pid_file.display()
    );

    Ok(())
}
