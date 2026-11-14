// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::ReliableOutput;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use tracing::info;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WorkspaceBinary {
    package: &'static str,
    bin: &'static str,
    env_var: &'static str,
}

fn workspace_binary(name: &str) -> Option<WorkspaceBinary> {
    match name {
        "ah" => Some(WorkspaceBinary {
            package: "ah-cli",
            bin: "ah",
            env_var: "AH_BIN",
        }),
        "llm-api-proxy" => Some(WorkspaceBinary {
            package: "llm-api-proxy",
            bin: "llm-api-proxy",
            env_var: "LLM_API_PROXY_BIN",
        }),
        "mock-agent" => Some(WorkspaceBinary {
            package: "mock-agent",
            bin: "mock-agent",
            env_var: "AH_MOCK_AGENT_BINARY",
        }),
        _ => None,
    }
}

pub(crate) fn workspace_root() -> Result<PathBuf> {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|path| path.join("Justfile").exists())
        .map(Path::to_path_buf)
        .context("ide-e2e harness must live under the workspace root")
}

fn target_dir() -> Result<PathBuf> {
    Ok(std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                workspace_root().map(|root| root.join(&path)).unwrap_or_else(|_| path)
            }
        })
        .unwrap_or_else(|| {
            workspace_root()
                .map(|root| root.join("target"))
                .unwrap_or_else(|_| PathBuf::from("target"))
        }))
}

fn executable_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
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

fn cargo_bin_env_name(binary: &str) -> String {
    format!("CARGO_BIN_EXE_{binary}")
}

fn target_binary_path(binary: &str) -> Result<PathBuf> {
    Ok(target_dir()?.join("debug").join(executable_name(binary)))
}

fn release_binary_path(binary: &str) -> Result<PathBuf> {
    Ok(target_dir()?.join("release").join(executable_name(binary)))
}

fn find_built_binary(binary: &str) -> Result<Option<PathBuf>> {
    let candidates = [target_binary_path(binary)?, release_binary_path(binary)?];
    Ok(candidates.into_iter().find(|path| is_executable_file(path)))
}

/// Resolve a workspace binary for tests, building it when missing.
///
/// Lookup order: `CARGO_BIN_EXE_<bin>`, the per-binary override env var,
/// then `<CARGO_TARGET_DIR or <repo>/target>/{debug,release}`. The
/// `CARGO_TARGET_DIR` step is what makes relocated build directories (the
/// devshell default) work; resolving `target/debug` directly breaks every
/// suite that spawns a workspace binary.
pub fn resolve_or_build_workspace_binary(name: &str) -> Result<PathBuf> {
    let spec = workspace_binary(name)
        .with_context(|| format!("no workspace binary specification for `{name}`"))?;

    let cargo_env = cargo_bin_env_name(spec.bin);
    if let Some(path) = std::env::var_os(&cargo_env) {
        let path = PathBuf::from(path);
        if is_executable_file(&path) {
            return Ok(path);
        }
        bail!(
            "{cargo_env} points to a missing or non-executable path: {}",
            path.display()
        );
    }

    if let Some(path) = std::env::var_os(spec.env_var) {
        let path = PathBuf::from(path);
        if is_executable_file(&path) {
            return Ok(path);
        }
        bail!(
            "{} points to a missing or non-executable path: {}",
            spec.env_var,
            path.display()
        );
    }

    if let Some(path) = find_built_binary(spec.bin)? {
        return Ok(path);
    }

    build_workspace_binary(spec)?;

    let path = target_binary_path(spec.bin)?;
    if !is_executable_file(&path) {
        bail!(
            "cargo build completed but required binary `{}` was not found at {}",
            spec.bin,
            path.display()
        );
    }
    Ok(path)
}

fn build_workspace_binary(spec: WorkspaceBinary) -> Result<()> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let args = ["build", "-p", spec.package, "--bin", spec.bin];

    info!(
        binary = spec.bin,
        command = %format!("{} {}", PathBuf::from(&cargo).display(), args.join(" ")),
        "building required workspace binary"
    );

    let output = Command::new(&cargo)
        .args(args)
        .current_dir(workspace_root()?)
        .reliable_output()
        .with_context(|| format!("run cargo build for required binary `{}`", spec.bin))?;

    if !output.status.success() {
        bail!(
            "failed to build required binary `{}` with `cargo {}` (status: {})\nstdout:\n{}\nstderr:\n{}",
            spec.bin,
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::{Mutex, OnceLock};

    use anyhow::Result;

    use super::*;

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn write_executable(path: &Path) -> Result<()> {
        fs::write(path, "#!/bin/sh\nexit 0\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(path)?.permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(path, permissions)?;
        }
        Ok(())
    }

    #[test]
    fn resolve_prefers_cargo_bin_for_current_checkout_over_ambient_override() -> Result<()> {
        let _guard = env_lock().lock().expect("env lock poisoned");
        let temp = tempfile::tempdir()?;
        let ambient = temp.path().join("ambient-ah");
        let cargo = temp.path().join("cargo-ah");
        write_executable(&ambient)?;
        write_executable(&cargo)?;

        let original_ah_bin = std::env::var_os("AH_BIN");
        let original_cargo_bin = std::env::var_os("CARGO_BIN_EXE_ah");
        std::env::set_var("AH_BIN", &ambient);
        std::env::set_var("CARGO_BIN_EXE_ah", &cargo);

        let resolved = resolve_or_build_workspace_binary("ah");

        match original_ah_bin {
            Some(value) => std::env::set_var("AH_BIN", value),
            None => std::env::remove_var("AH_BIN"),
        }
        match original_cargo_bin {
            Some(value) => std::env::set_var("CARGO_BIN_EXE_ah", value),
            None => std::env::remove_var("CARGO_BIN_EXE_ah"),
        }

        assert_eq!(resolved?, cargo);
        Ok(())
    }
}
