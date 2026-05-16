// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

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

fn workspace_root() -> Result<PathBuf> {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|path| path.join("Justfile").exists())
        .map(Path::to_path_buf)
        .context("ide-e2e harness must live under the workspace root")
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
