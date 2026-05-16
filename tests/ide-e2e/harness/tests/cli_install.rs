// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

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
        .output()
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
        .output()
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
        .output()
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
  (setq agent-harbor-daemon-probe-timeout 1.0)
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
        .output()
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

    let root = workspace_root()?;
    let candidate = root.join("target").join("debug").join(executable_name("ah"));
    if is_executable_file(&candidate) {
        return Ok(candidate);
    }

    let status = Command::new("cargo")
        .args(["build", "-p", "ah-cli", "--bin", "ah"])
        .current_dir(&root)
        .status()
        .context("building ah CLI for editor install test")?;
    if !status.success() {
        bail!("cargo build -p ah-cli --bin ah failed with {status}");
    }
    if !is_executable_file(&candidate) {
        bail!("ah binary missing after build: {}", candidate.display());
    }
    Ok(candidate)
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
        .output()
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

fn require_command(name: &str, log_path: &Path) -> Result<()> {
    let output = Command::new(name)
        .arg("--version")
        .output()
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
    const JSON_BEGIN: &str = "AH_JSON_BEGIN\n";
    const JSON_END: &str = "\nAH_JSON_END";
    let start = stdout.find(JSON_BEGIN).context("missing AH_JSON_BEGIN marker")? + JSON_BEGIN.len();
    let end = stdout[start..].find(JSON_END).context("missing AH_JSON_END marker")? + start;
    serde_json::from_str(&stdout[start..end]).context("parsing marked JSON")
}

fn executable_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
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
