// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real `codex-acp` bridge for tests of Codex behind the ACP client
//! (decisions Q96 and Q127 of `specs/Remote-LLM-Proxy-Placeholder-Logins.md`),
//! and the operator's own Codex files those tests must leave alone.
//!
//! The bridge is `AH_CODEX_ACP_BINARY` (the test-only override, in the style
//! of `AH_CODEX_BINARY`), else `codex-acp` on `PATH`. Only the current bridge,
//! `@agentclientprotocol/codex-acp` 1.0 and later, is accepted: it starts
//! Codex as `codex app-server` from `CODEX_PATH` and takes Codex configuration
//! from `CODEX_CONFIG`. The deprecated `@zed-industries/codex-acp`, which
//! Q127 does not cover, is reported as unavailable so the test skips.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The test-only override naming the `codex-acp` bridge to run.
pub const CODEX_ACP_BINARY_ENV: &str = "AH_CODEX_ACP_BINARY";

/// The package name the current bridge reports in its `--version`.
const CURRENT_BRIDGE_PACKAGE: &str = "@agentclientprotocol/codex-acp";

/// The current `codex-acp` bridge and its version, or why there is none (no
/// bridge, one that does not answer, or the deprecated one).
pub fn current_codex_acp() -> Result<(PathBuf, String), String> {
    let bridge = match std::env::var_os(CODEX_ACP_BINARY_ENV).filter(|value| !value.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => which::which("codex-acp")
            .map_err(|_| format!("no codex-acp ({CODEX_ACP_BINARY_ENV} or PATH)"))?,
    };
    let version = bridge_version(&bridge)?;
    // `@agentclientprotocol/codex-acp 2.1.1`
    let current = version
        .strip_prefix(CURRENT_BRIDGE_PACKAGE)
        .map(str::trim)
        .and_then(|number| number.split('.').next())
        .and_then(|major| major.parse::<u64>().ok())
        .is_some_and(|major| major >= 1);
    if !current {
        return Err(format!(
            "{} reports {version:?}, not {CURRENT_BRIDGE_PACKAGE} 1.0 or later (the deprecated \
             @zed-industries/codex-acp is not covered by decision Q127)",
            bridge.display()
        ));
    }
    Ok((bridge, version))
}

/// The first line `bridge --version` prints, waiting at most 30 s.
fn bridge_version(bridge: &Path) -> Result<String, String> {
    let mut child = Command::new(bridge)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("{} does not run: {error}", bridge.display()))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} --version did not answer", bridge.display()));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("{} --version: {error}", bridge.display()))?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string())
}

/// The bytes of the files Codex keeps hook trust in (`config.toml`,
/// `hooks.json`) in the operator's real `~/.codex`, each `None` when absent.
/// Read only, to show a test wrote nothing there; never printed.
pub fn operator_codex_files() -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) else {
        return Vec::new();
    };
    let codex = PathBuf::from(home).join(".codex");
    ["config.toml", "hooks.json"]
        .into_iter()
        .map(|name| {
            let path = codex.join(name);
            let bytes = std::fs::read(&path).ok();
            (path, bytes)
        })
        .collect()
}
