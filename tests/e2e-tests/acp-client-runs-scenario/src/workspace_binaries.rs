// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace binary resolution for ACP integration tests.
//!
//! Package-scoped `cargo nextest run -p acp-client-runs-scenario` does not build
//! sibling package binaries such as `llm-api-proxy`. These helpers keep test
//! infrastructure hermetic after `cargo clean` by building required workspace
//! binaries from this checkout instead of falling back to a bare `$PATH` lookup.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::info;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceBinary {
    pub package: &'static str,
    pub bin: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BinaryResolutionPlan {
    UsePath(PathBuf),
    BuildWorkspace(WorkspaceBinary),
    MissingExternal,
}

pub fn workspace_binary_spec(name: &str) -> Option<WorkspaceBinary> {
    match name {
        "ah" => Some(WorkspaceBinary {
            package: "ah-cli",
            bin: "ah",
        }),
        "llm-api-proxy" => Some(WorkspaceBinary {
            package: "llm-api-proxy",
            bin: "llm-api-proxy",
        }),
        "mock-agent" => Some(WorkspaceBinary {
            package: "mock-agent",
            bin: "mock-agent",
        }),
        // The hermetic stdio fixture MCP server used by the Extras EX2b
        // proxy proof (`e2e_extra_surfaced_in_agent_llm_requests_via_proxy`).
        "extensions_fixture_mcp" => Some(WorkspaceBinary {
            package: "ah-agents",
            bin: "extensions_fixture_mcp",
        }),
        // The production terminal session viewer over a recording, which the
        // clickable-identifiers E2E (`clickable_identifiers_matrix.rs`) clicks.
        "click_to_open_harness" => Some(WorkspaceBinary {
            package: "ah-tui",
            bin: "click_to_open_harness",
        }),
        _ => None,
    }
}

pub fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|path| path.join("Justfile").exists())
        .expect("acp-client-runs-scenario must live under the workspace root")
        .to_path_buf()
}

pub fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                workspace_root().join(path)
            }
        })
        .unwrap_or_else(|| workspace_root().join("target"))
}

fn executable_file_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn explicit_binary_env_vars(name: &str) -> Vec<String> {
    let mut vars = Vec::new();
    match name {
        "ah" => vars.push("AH_BIN".to_string()),
        "llm-api-proxy" => vars.push("LLM_API_PROXY_BIN".to_string()),
        "mock-agent" => vars.push("MOCK_AGENT_BIN".to_string()),
        _ => {}
    }
    vars.push(format!("CARGO_BIN_EXE_{name}"));
    vars
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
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

pub fn target_binary_path(name: &str) -> PathBuf {
    target_dir().join("debug").join(executable_file_name(name))
}

fn release_binary_path(name: &str) -> PathBuf {
    target_dir().join("release").join(executable_file_name(name))
}

fn explicit_binary_path(name: &str) -> Result<Option<PathBuf>> {
    for env_var in explicit_binary_env_vars(name) {
        let Some(path) = std::env::var_os(&env_var).map(PathBuf::from) else {
            continue;
        };
        anyhow::ensure!(
            is_executable_file(&path),
            "{env_var} points to a missing or non-executable binary: {}",
            path.display()
        );
        return Ok(Some(path));
    }
    Ok(None)
}

pub fn find_target_binary(name: &str) -> Option<PathBuf> {
    [target_binary_path(name), release_binary_path(name)]
        .into_iter()
        .find(|path| is_executable_file(path))
}

fn resolution_plan<F>(
    name: &str,
    target_lookup: F,
    path_lookup: Option<PathBuf>,
) -> BinaryResolutionPlan
where
    F: FnOnce(&str) -> Option<PathBuf>,
{
    if let Some(path) = target_lookup(name) {
        return BinaryResolutionPlan::UsePath(path);
    }

    if let Some(spec) = workspace_binary_spec(name) {
        return BinaryResolutionPlan::BuildWorkspace(spec);
    }

    path_lookup
        .map(BinaryResolutionPlan::UsePath)
        .unwrap_or(BinaryResolutionPlan::MissingExternal)
}

pub fn find_binary(name: &str) -> Option<PathBuf> {
    if let Ok(Some(path)) = explicit_binary_path(name) {
        return Some(path);
    }

    match resolution_plan(name, find_target_binary, which::which(name).ok()) {
        BinaryResolutionPlan::UsePath(path) => Some(path),
        BinaryResolutionPlan::BuildWorkspace(_) | BinaryResolutionPlan::MissingExternal => None,
    }
}

pub fn resolve_or_build_binary(name: &str) -> Result<PathBuf> {
    if let Some(path) = explicit_binary_path(name)? {
        return Ok(path);
    }

    // Workspace-owned binaries are ALWAYS (re)built before use. `cargo build` is
    // a near-instant no-op when nothing changed, but when the source moved (the
    // common case during iterative local dev) an existing `target/debug/<bin>`
    // is STALE — spawning it silently runs old code, so an e2e test can "pass"
    // or "fail" against a binary that predates the change under test. Rebuilding
    // unconditionally removes that footgun; freshness is guaranteed, not assumed.
    if let Some(spec) = workspace_binary_spec(name) {
        build_workspace_binary(spec)?;
        let path = target_binary_path(spec.bin);
        anyhow::ensure!(
            is_executable_file(&path),
            "cargo build completed but required binary `{}` was not found at {}",
            spec.bin,
            path.display()
        );
        return Ok(path);
    }

    // External binaries we cannot build (agent CLIs provided by the dev shell,
    // etc.): resolve from the target dir or PATH.
    match resolution_plan(name, find_target_binary, which::which(name).ok()) {
        BinaryResolutionPlan::UsePath(path) => Ok(path),
        BinaryResolutionPlan::BuildWorkspace(spec) => {
            build_workspace_binary(spec)?;
            let path = target_binary_path(spec.bin);
            anyhow::ensure!(
                is_executable_file(&path),
                "cargo build completed but required binary `{}` was not found at {}",
                spec.bin,
                path.display()
            );
            Ok(path)
        }
        BinaryResolutionPlan::MissingExternal => {
            anyhow::bail!("required external binary `{name}` not found in PATH")
        }
    }
}

fn build_workspace_binary(spec: WorkspaceBinary) -> Result<()> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let args = ["build", "-p", spec.package, "--bin", spec.bin];
    let command = format!("{} {}", PathBuf::from(&cargo).display(), args.join(" "));
    info!(
        binary = spec.bin,
        command, "Building required workspace binary"
    );

    let status = Command::new(&cargo)
        .args(args)
        .current_dir(workspace_root())
        .status()
        .with_context(|| format!("run cargo build for required binary `{}`", spec.bin))?;

    anyhow::ensure!(
        status.success(),
        "failed to build required binary `{}` with `cargo {}` (status: {})",
        spec.bin,
        args.join(" "),
        status
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_binary_specs_include_required_test_infrastructure() {
        assert_eq!(
            workspace_binary_spec("llm-api-proxy"),
            Some(WorkspaceBinary {
                package: "llm-api-proxy",
                bin: "llm-api-proxy",
            })
        );
        assert_eq!(
            workspace_binary_spec("ah"),
            Some(WorkspaceBinary {
                package: "ah-cli",
                bin: "ah",
            })
        );
        assert_eq!(workspace_binary_spec("opencode-local"), None);
    }

    #[test]
    fn repo_owned_binary_plans_workspace_build_when_target_binary_is_missing() {
        let plan = resolution_plan(
            "llm-api-proxy",
            |_| None,
            Some(PathBuf::from("/usr/local/bin/llm-api-proxy")),
        );

        assert_eq!(
            plan,
            BinaryResolutionPlan::BuildWorkspace(WorkspaceBinary {
                package: "llm-api-proxy",
                bin: "llm-api-proxy",
            }),
            "repo-owned test infrastructure must be built from this checkout, not borrowed from PATH"
        );
    }

    #[test]
    fn target_binary_wins_before_workspace_build() {
        let target_path = PathBuf::from("/workspace/target/debug/llm-api-proxy");
        let plan = resolution_plan(
            "llm-api-proxy",
            |_| Some(target_path.clone()),
            Some(PathBuf::from("/usr/local/bin/llm-api-proxy")),
        );

        assert_eq!(plan, BinaryResolutionPlan::UsePath(target_path));
    }

    #[test]
    fn external_binary_uses_path_lookup() {
        let external_path = PathBuf::from("/usr/local/bin/opencode-local");
        let plan = resolution_plan("opencode-local", |_| None, Some(external_path.clone()));

        assert_eq!(plan, BinaryResolutionPlan::UsePath(external_path));
    }
}
