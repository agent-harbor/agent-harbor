// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The editor-install e2e tests here drive the production `ah daemon serve`
// (Unix-only; `crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`)
// and POSIX-shell test doubles (bash `code`/`yarn` shims). They cannot run on
// Windows yet; remove this gate once the daemon serve path is ported.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use serde_json::Value;

#[test]
fn e2e_ah_editor_install_vscode() -> Result<()> {
    let temp = tempfile::tempdir().context("creating cli install tempdir")?;
    let log_dir = workspace_root()?.join(".tmp").join("t").join("ide-e2e-logs");
    fs::create_dir_all(&log_dir).context("creating durable IDE E2E log directory")?;
    let log_path = log_dir.join(format!(
        "e2e_ah_editor_install_vscode-{}-{}.log",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock before UNIX_EPOCH")?
            .as_nanos()
    ));
    let fixture_vsix = resolve_packaged_vsix()?;
    let download_dir = temp.path().join("downloads");
    let fake_code = temp.path().join("code");

    write_fake_code_binary(&fake_code, &log_path)?;
    fs::write(
        temp.path().join("preflight.txt"),
        "Real VS Code launch is covered by the WDIO activation and daemon-discovery smoke tests; this hermetic installer run verifies download/install/launch using the real packaged VSIX and a code CLI test double.\n",
    )
    .context("writing preflight limitation evidence")?;

    let ah = resolve_ah_binary()?;
    let output = Command::new(&ah)
        .args([
            "editor",
            "install",
            "vscode",
            "--vsix-url",
            &file_url(&fixture_vsix)?,
            "--code-binary",
            &fake_code.to_string_lossy(),
            "--download-dir",
            &download_dir.to_string_lossy(),
            "--extension-version",
            "0.1.0",
            "--force",
        ])
        .env("AH_CODE_LOG", &log_path)
        .reliable_output()
        .with_context(|| format!("running {}", ah.display()))?;

    if !output.status.success() {
        fs::write(
            &log_path,
            format!(
                "ah editor install vscode failed\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        )
        .context("writing failure log")?;
        bail!(
            "ah editor install vscode failed; log: {} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
    }

    let installed_vsix = download_dir.join("agent-harbor.agent-harbor-vscode-extension-0.1.0.vsix");
    if !installed_vsix.is_file() {
        bail!("downloaded VSIX missing at {}", installed_vsix.display());
    }
    assert_vsix_zip(&installed_vsix)?;

    let log = fs::read_to_string(&log_path).context("reading fake code log")?;
    assert!(
        log.contains("--install-extension"),
        "install command missing from log {}:\n{}",
        log_path.display(),
        log
    );
    assert!(
        log.contains(installed_vsix.to_string_lossy().as_ref()),
        "downloaded VSIX path missing from log {}:\n{}",
        log_path.display(),
        log
    );
    assert!(
        log.contains("--force"),
        "forced install flag missing from log {}:\n{}",
        log_path.display(),
        log
    );
    assert!(
        log.contains("--reuse-window"),
        "VS Code launch command missing from log {}:\n{}",
        log_path.display(),
        log
    );

    Ok(())
}

#[tokio::test]
async fn e2e_ah_editor_install_emacs_melpa() -> Result<()> {
    let temp = tempfile::tempdir().context("creating Emacs installer tempdir")?;
    let log_dir = workspace_root()?.join(".tmp").join("t").join("ide-e2e-logs");
    fs::create_dir_all(&log_dir).context("creating durable IDE E2E log directory")?;
    let log_path = log_dir.join(format!(
        "e2e_ah_editor_install_emacs_melpa-{}-{}.log",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock before UNIX_EPOCH")?
            .as_nanos()
    ));

    require_command("emacs", &log_path)?;
    require_command("tar", &log_path)?;

    let home = temp.path().join("home");
    let emacs_d = home.join(".emacs.d");
    fs::create_dir_all(&emacs_d).context("creating temporary Emacs home")?;
    let init_path = emacs_d.join("init.el");
    let archive_dir = temp.path().join("melpa");
    write_emacs_melpa_fixture(&archive_dir, &log_path)?;
    let archive_url = directory_url(&archive_dir)?;

    let ah = resolve_ah_binary()?;
    let output = Command::new(&ah)
        .args([
            "editor",
            "install",
            "emacs",
            "--method",
            "melpa",
            "--melpa-url",
            &archive_url,
            "--config-path",
            &init_path.to_string_lossy(),
            "--emacs-binary",
            "emacs",
        ])
        .env("HOME", &home)
        .env("TMPDIR", temp.path())
        .reliable_output()
        .with_context(|| format!("running {}", ah.display()))?;
    append_command_output(&log_path, "ah editor install emacs", &output)?;
    if !output.status.success() {
        bail_with_log("ah editor install emacs failed", &log_path)?;
    }

    let init = fs::read_to_string(&init_path).context("reading generated Emacs init")?;
    if !init.contains("BEGIN Agent Harbor installer managed block")
        || !init.contains(archive_dir.to_string_lossy().as_ref())
        || !init.contains("package-install 'agent-harbor")
    {
        append_log(
            &log_path,
            &format!("unexpected init.el contents:\n{init}\n"),
        )?;
        bail_with_log(
            "Emacs installer did not write the expected package.el config",
            &log_path,
        )?;
    }

    let require_output = Command::new("emacs")
        .args([
            "--quick",
            "--batch",
            "--eval",
            "(progn (require 'package) (setq package-check-signature nil) (package-initialize) (require 'agent-harbor) (princ \"agent-harbor-required\\n\"))",
        ])
        .env("HOME", &home)
        .env("TMPDIR", temp.path())
        .reliable_output()
        .context("running Emacs require smoke")?;
    append_command_output(&log_path, "emacs package require", &require_output)?;
    if !require_output.status.success() {
        bail_with_log(
            "installed agent-harbor package could not be required",
            &log_path,
        )?;
    }
    let require_stdout = String::from_utf8_lossy(&require_output.stdout);
    if !require_stdout.contains("agent-harbor-required") {
        bail_with_log(
            "Emacs require smoke did not print success marker",
            &log_path,
        )?;
    }

    let mut harness = ScenarioHarness::start(emacs_fixture_path("empty.yaml")).await?;
    harness.health_check().await?;
    let daemon_output = Command::new("emacs")
        .args([
            "--quick",
            "--batch",
            "--eval",
            r#"(progn
  (require 'json)
  (require 'package)
  (setq package-check-signature nil)
  (package-initialize)
  (require 'agent-harbor)
  (setq agent-harbor-daemon-probe-timeout 5.0)
  (agent-harbor-daemon-refresh)
  (princ "AH_JSON_BEGIN\n")
  (princ (json-encode `((state . ,(symbol-name agent-harbor-daemon-state))
                        (endpoint . ,agent-harbor-daemon-endpoint)
                        (health . ,agent-harbor-daemon-last-health)
                        (capabilities . ,agent-harbor-daemon-last-capabilities)
                        (error . ,agent-harbor-daemon-last-error))))
  (princ "\nAH_JSON_END\n"))"#,
        ])
        .env("HOME", &home)
        .env("TMPDIR", temp.path())
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env_remove("AH_DAEMON_URL")
        .reliable_output()
        .context("running Emacs daemon discovery smoke")?;
    append_command_output(&log_path, "emacs daemon discovery smoke", &daemon_output)?;
    if !daemon_output.status.success() {
        let _ = harness.shutdown().await;
        bail_with_log("Emacs daemon discovery smoke failed", &log_path)?;
    }
    let stdout = String::from_utf8_lossy(&daemon_output.stdout);
    let daemon_state = extract_marked_json(&stdout).with_context(|| {
        format!(
            "extracting daemon discovery JSON; see log: {}",
            log_path.display()
        )
    })?;
    if daemon_state["state"] != "connected"
        || daemon_state["endpoint"].as_str() != Some(harness.daemon_base_url())
        || !daemon_state["capabilities"]["mode"].is_string()
    {
        append_log(
            &log_path,
            &format!("unexpected daemon discovery state:\n{daemon_state}\n"),
        )?;
        let _ = harness.shutdown().await;
        bail_with_log(
            "Emacs package did not discover the real harness daemon",
            &log_path,
        )?;
    }

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn e2e_ah_editor_install_vim() -> Result<()> {
    let temp = tempfile::tempdir().context("creating Vim installer tempdir")?;
    let log_dir = workspace_root()?.join(".tmp").join("t").join("ide-e2e-logs");
    fs::create_dir_all(&log_dir).context("creating durable IDE E2E log directory")?;
    let log_path = log_dir.join(format!(
        "e2e_ah_editor_install_vim-{}-{}.log",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock before UNIX_EPOCH")?
            .as_nanos()
    ));

    require_command("nvim", &log_path)?;

    let home = temp.path().join("home");
    let config_home = home.join(".config");
    let data_home = home.join(".local").join("share");
    let nvim_dir = config_home.join("nvim");
    let init_path = nvim_dir.join("init.lua");
    let lazy_stub = temp.path().join("lazy-fixture");
    fs::create_dir_all(&nvim_dir).context("creating temporary Neovim config directory")?;
    write_lazy_nvim_fixture(&init_path, &lazy_stub)?;

    let plugin_dir = workspace_root()?.join("ide-plugins").join("nvim");
    let ah = resolve_ah_binary()?;
    let output = Command::new(&ah)
        .args([
            "editor",
            "install",
            "vim",
            "--config",
            &init_path.to_string_lossy(),
            "--plugin-dir",
            &plugin_dir.to_string_lossy(),
            "--force",
        ])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &config_home)
        .env("XDG_DATA_HOME", &data_home)
        .env("TMPDIR", temp.path())
        .reliable_output()
        .with_context(|| format!("running {}", ah.display()))?;
    append_command_output(&log_path, "ah editor install vim", &output)?;
    if !output.status.success() {
        bail_with_log("ah editor install vim failed", &log_path)?;
    }

    let init = fs::read_to_string(&init_path).context("reading generated Neovim init")?;
    // The installer embeds the plugin dir inside a Lua string literal, so on
    // Windows the path appears with escaped backslashes; match the escaped form.
    let escaped_plugin_dir = escape_lua_string(&plugin_dir.to_string_lossy());
    if !init.contains("BEGIN Agent Harbor Vim installer managed block")
        || !init.contains("lazy.nvim spec")
        || !init.contains(escaped_plugin_dir.as_str())
        || !init.contains("require(\"agent-harbor\").setup")
    {
        append_log(
            &log_path,
            &format!("unexpected init.lua contents:\n{init}\n"),
        )?;
        bail_with_log(
            "Vim installer did not write the expected lazy.nvim managed block",
            &log_path,
        )?;
    }

    let mut harness = ScenarioHarness::start(vim_fixture_path("empty.yaml")).await?;
    harness.health_check().await?;
    let daemon_state = run_installed_neovim_daemon_smoke(
        &init_path,
        temp.path(),
        &home,
        &config_home,
        &data_home,
        harness.webui_pid_file(),
        &log_path,
    )?;
    if daemon_state["state"] != "connected"
        || daemon_state["endpoint"].as_str() != Some(harness.daemon_base_url())
        || !daemon_state["capabilities"]["mode"].is_string()
        || daemon_state["lazyFixtureSetup"] != true
        || daemon_state["required"] != true
    {
        append_log(
            &log_path,
            &format!("unexpected Neovim daemon discovery state:\n{daemon_state}\n"),
        )?;
        let _ = harness.shutdown().await;
        bail_with_log(
            "installed Neovim plugin did not require and discover the real daemon",
            &log_path,
        )?;
    }

    harness.shutdown().await?;
    Ok(())
}

fn resolve_packaged_vsix() -> Result<PathBuf> {
    let root = workspace_root()?;
    let vsix = root
        .join("ide-plugins")
        .join("vscode")
        .join("dist")
        .join("agent-harbor-vscode.vsix");
    if vsix.is_file() {
        assert_vsix_zip(&vsix)?;
        return Ok(vsix);
    }

    let status = Command::new("yarn")
        .args([
            "workspace",
            "agent-harbor-vscode-extension",
            "run",
            "vscode:package",
        ])
        .current_dir(&root)
        .status()
        .context("packaging VS Code extension for installer E2E")?;
    if !status.success() {
        bail!(
            "yarn workspace agent-harbor-vscode-extension run vscode:package failed with {status}"
        );
    }
    assert_vsix_zip(&vsix)?;
    Ok(vsix)
}

fn assert_vsix_zip(path: &Path) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("reading VSIX {}", path.display()))?;
    if bytes.len() < 4 || &bytes[..4] != b"PK\x03\x04" {
        bail!("VSIX is not a ZIP package: {}", path.display());
    }
    Ok(())
}

fn resolve_ah_binary() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("AH_BIN").map(PathBuf::from) {
        if is_executable_file(&path) {
            return Ok(path);
        }
        bail!("AH_BIN is not executable: {}", path.display());
    }

    // `ah-test-paths` honors CARGO_TARGET_DIR, which the devshell relocates out
    // of the worktree; a `<workspace>/target/debug` join misses the pre-built
    // binary and falls through to the nested `cargo build` below, which blocks
    // on the Cargo package-cache lock held by the outer nextest run.
    if let Some(path) = ah_test_paths::find_executable("ah") {
        return Ok(path);
    }

    let root = workspace_root()?;
    let status = Command::new("cargo")
        .args(["build", "-p", "ah-cli", "--bin", "ah"])
        .current_dir(&root)
        .status()
        .context("building ah CLI for editor install test")?;
    if !status.success() {
        bail!("cargo build -p ah-cli --bin ah failed with {status}");
    }
    ah_test_paths::find_executable("ah").with_context(|| {
        format!(
            "ah binary missing after build; searched under {}",
            ah_test_paths::target_dir().display()
        )
    })
}

fn write_emacs_melpa_fixture(archive_dir: &Path, log_path: &Path) -> Result<()> {
    let root = workspace_root()?;
    let source_dir = root.join("ide-plugins").join("emacs");
    let package_name = "agent-harbor-0.1.0";
    let build_dir = archive_dir.join("build").join(package_name);
    fs::create_dir_all(&build_dir).context("creating Emacs package build directory")?;
    for entry in
        fs::read_dir(&source_dir).with_context(|| format!("reading {}", source_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("el") {
            fs::copy(&path, build_dir.join(entry.file_name()))
                .with_context(|| format!("copying {} into package fixture", path.display()))?;
        }
    }
    fs::write(
        build_dir.join("agent-harbor-pkg.el"),
        r#"(define-package "agent-harbor" "0.1.0" "Agent Harbor editor integration" '((emacs "29.1")) :url "https://github.com/agent-harbor/agent-harbor" :keywords '("tools" "ai" "convenience"))
"#,
    )
    .context("writing package descriptor")?;
    fs::write(
        archive_dir.join("archive-contents"),
        r#"(1
 (agent-harbor . [(0 1 0) ((emacs (29 1))) "Agent Harbor editor integration" tar nil]))
"#,
    )
    .context("writing archive-contents")?;

    let tar_path = archive_dir.join(format!("{package_name}.tar"));
    let output = Command::new("tar")
        .args([
            "-cf",
            &tar_path.to_string_lossy(),
            "-C",
            &archive_dir.join("build").to_string_lossy(),
            package_name,
        ])
        .reliable_output()
        .context("creating package.el tar fixture")?;
    append_command_output(log_path, "tar package fixture", &output)?;
    if !output.status.success() {
        bail_with_log("could not create Emacs package tar fixture", log_path)?;
    }
    Ok(())
}

fn workspace_root() -> Result<PathBuf> {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|path| path.join("Justfile").exists())
        .map(Path::to_path_buf)
        .context("ide-e2e harness must live under the workspace root")
}

fn emacs_fixture_path(name: &str) -> PathBuf {
    workspace_root()
        .expect("workspace root")
        .join("tests")
        .join("ide-e2e")
        .join("emacs")
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn vim_fixture_path(name: &str) -> PathBuf {
    workspace_root()
        .expect("workspace root")
        .join("tests")
        .join("ide-e2e")
        .join("vim")
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn require_command(name: &str, log_path: &Path) -> Result<()> {
    let output = Command::new(name)
        .arg("--version")
        .reliable_output()
        .with_context(|| format!("checking {name} availability"))?;
    append_command_output(log_path, &format!("{name} --version"), &output)?;
    if output.status.success() {
        Ok(())
    } else {
        bail_with_log(
            &format!("required command `{name}` is not available"),
            log_path,
        )
    }
}

fn append_command_output(
    log_path: &Path,
    label: &str,
    output: &std::process::Output,
) -> Result<()> {
    append_log(
        log_path,
        &format!(
            "\n## {label}\nstatus: {}\nstdout:\n{}\nstderr:\n{}\n",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

fn append_log(log_path: &Path, text: &str) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .with_context(|| format!("opening log {}", log_path.display()))?;
    file.write_all(text.as_bytes())
        .with_context(|| format!("writing log {}", log_path.display()))
}

fn bail_with_log<T>(message: &str, log_path: &Path) -> Result<T> {
    bail!(
        "{}; log: {} ({} bytes)",
        message,
        log_path.display(),
        fs::metadata(log_path).map(|m| m.len()).unwrap_or(0)
    )
}

fn extract_marked_json(stdout: &str) -> Result<Value> {
    const JSON_BEGIN: &str = "AH_JSON_BEGIN";
    const JSON_END: &str = "AH_JSON_END";
    let normalized = stdout.replace("\r\n", "\n").replace('\r', "\n");
    let mut start =
        normalized.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    if normalized[start..].starts_with('\n') {
        start += 1;
    }
    let end = normalized[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(normalized[start..end].trim()).context("parsing marked JSON")
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }

    #[cfg(not(unix))]
    {
        true
    }
}

fn write_fake_code_binary(path: &Path, log_path: &Path) -> Result<()> {
    fs::write(
        path,
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "{}"
if [[ "${{1:-}}" == "--install-extension" ]]; then
  test -s "${{2:-}}"
fi
"#,
            log_path.display()
        ),
    )
    .with_context(|| format!("writing fake code binary {}", path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions)
            .with_context(|| format!("making fake code binary executable: {}", path.display()))?;
    }

    Ok(())
}

fn write_lazy_nvim_fixture(init_path: &Path, lazy_stub: &Path) -> Result<()> {
    let lazy_module_dir = lazy_stub.join("lua").join("lazy");
    fs::create_dir_all(&lazy_module_dir)
        .with_context(|| format!("creating lazy.nvim fixture {}", lazy_module_dir.display()))?;
    fs::write(
        lazy_module_dir.join("init.lua"),
        r#"local M = {}
function M.setup(_)
  vim.g.agent_harbor_lazy_fixture_setup = true
end
return M
"#,
    )
    .context("writing lazy.nvim fixture module")?;
    fs::write(
        init_path,
        format!(
            r#"vim.opt.runtimepath:prepend({})
-- lazy.nvim fixture setup
require("lazy").setup({{}})
"#,
            lua_string(lazy_stub)?
        ),
    )
    .with_context(|| format!("writing Neovim fixture init {}", init_path.display()))
}

fn run_installed_neovim_daemon_smoke(
    init_path: &Path,
    temp_dir: &Path,
    home: &Path,
    config_home: &Path,
    data_home: &Path,
    webui_pid_file: &Path,
    log_path: &Path,
) -> Result<Value> {
    let script = temp_dir.join("installed-neovim-daemon-smoke.lua");
    fs::write(
        &script,
        r#"local ah = require("agent-harbor")
local daemon = require("agent-harbor.daemon")
for _ = 1, 100 do
  if daemon.refresh() == "connected" then
    break
  end
  vim.wait(50)
end

local payload = {
  required = ah ~= nil,
  lazyFixtureSetup = vim.g.agent_harbor_lazy_fixture_setup == true,
  state = daemon.state,
  endpoint = daemon.endpoint,
  health = daemon.last_health,
  capabilities = daemon.last_capabilities,
  error = daemon.last_error,
  statusline = ah.statusline(),
}
print("AH_JSON_BEGIN")
print(vim.json.encode(payload))
print("AH_JSON_END")
os.exit(0)
"#,
    )
    .with_context(|| format!("writing Neovim smoke script {}", script.display()))?;

    let output = Command::new("nvim")
        .args([
            "--headless",
            "--clean",
            "-u",
            &init_path.to_string_lossy(),
            "-c",
            &format!("luafile {}", script.display()),
        ])
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", config_home)
        .env("XDG_DATA_HOME", data_home)
        .env("TMPDIR", temp_dir)
        .env("AH_WEBUI_PID_FILE", webui_pid_file)
        .env_remove("AH_DAEMON_URL")
        .reliable_output()
        .context("running installed Neovim daemon discovery smoke")?;
    append_command_output(log_path, "nvim installed daemon discovery smoke", &output)?;
    if !output.status.success() {
        bail_with_log("installed Neovim daemon discovery smoke failed", log_path)?;
    }
    extract_marked_json(&format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
    .with_context(|| {
        format!(
            "extracting installed Neovim daemon JSON; see log: {}",
            log_path.display()
        )
    })
}

fn lua_string(path: &Path) -> Result<String> {
    serde_json::to_string(&path.to_string_lossy()).context("serializing path as Lua string")
}

/// Mirrors `ah-cli`'s `escape_lua_string` so the managed-block assertion matches
/// the escaped path the installer writes (Windows paths contain backslashes).
fn escape_lua_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn file_url(path: &Path) -> Result<String> {
    url::Url::from_file_path(path)
        .map(|url| url.to_string())
        .map_err(|_| anyhow::anyhow!("could not convert path to file URL: {}", path.display()))
}

fn directory_url(path: &Path) -> Result<String> {
    url::Url::from_directory_path(path).map(|url| url.to_string()).map_err(|_| {
        anyhow::anyhow!(
            "could not convert path to directory URL: {}",
            path.display()
        )
    })
}
