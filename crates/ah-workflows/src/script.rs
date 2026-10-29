// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a workflow-command script is invoked on each platform.
//!
//! `specs/Workflows.md` § "Script Execution" is the contract: on Unix a script
//! is executed directly (its shebang picks the interpreter, and the execute bit
//! is set automatically when it is missing); on Windows the file extension picks
//! the host (`.cmd`/`.bat` through `cmd.exe /C`, `.ps1` through PowerShell, any
//! other file directly). Both the task workflow commands
//! ([`crate::WorkflowProcessor`]) and the Extensions' prompt programs
//! ([`crate::prompt_program`]) run scripts under this one rule, so it lives here
//! once rather than in each runner.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The program to start and the arguments that precede the script's own
/// arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptInvocation {
    /// The executable that is started (the script itself, or its host).
    pub program: PathBuf,
    /// Arguments placed before the caller's own (for example `/C <script>`).
    pub leading_args: Vec<OsString>,
}

/// Resolve how `script_path` is started on this platform.
///
/// On Unix the script is its own program; [`ensure_executable`] must have run
/// first, or the kernel refuses the exec.
pub fn script_invocation(script_path: &Path) -> ScriptInvocation {
    #[cfg(windows)]
    {
        let runnable = deverbatim(script_path);
        let ext = script_path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("cmd") | Some("bat") => ScriptInvocation {
                program: PathBuf::from("cmd.exe"),
                leading_args: vec![OsString::from("/C"), runnable.into_os_string()],
            },
            Some("ps1") => ScriptInvocation {
                program: PathBuf::from("powershell.exe"),
                leading_args: vec![
                    OsString::from("-NoProfile"),
                    OsString::from("-ExecutionPolicy"),
                    OsString::from("Bypass"),
                    OsString::from("-File"),
                    runnable.into_os_string(),
                ],
            },
            _ => ScriptInvocation {
                program: runnable,
                leading_args: Vec::new(),
            },
        }
    }
    #[cfg(not(windows))]
    {
        ScriptInvocation {
            program: script_path.to_path_buf(),
            leading_args: Vec::new(),
        }
    }
}

/// Set the execute bit on a Unix script that lacks it, as the workflow
/// contract specifies ("attempts `chmod +x` automatically if not executable").
/// A no-op elsewhere.
///
/// # Errors
///
/// Returns the I/O error when the file cannot be inspected or its mode cannot
/// be changed (for example a read-only store), so the caller refuses the run
/// rather than reporting an opaque exec failure later.
pub fn ensure_executable(script_path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = script_path.metadata()?.permissions();
        if permissions.mode() & 0o111 == 0 {
            permissions.set_mode(permissions.mode() | 0o755);
            std::fs::set_permissions(script_path, permissions)?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = script_path.metadata()?;
    }
    Ok(())
}

/// Strip the `\\?\` verbatim prefix `canonicalize` adds on Windows, which
/// `cmd.exe` and PowerShell do not accept.
#[cfg(windows)]
fn deverbatim(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{stripped}"))
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}
