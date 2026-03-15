// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows sandbox provider for Agent Harbor.
//!
//! Provides sandbox isolation on Windows using:
//! - **Job Objects**: Process containment with atomic cleanup (`KILL_ON_JOB_CLOSE`)
//! - **Drive substitution**: Virtual drive letter mapping via `DefineDosDevice`
//! - **Detours DLL injection**: Interpose DLL for FS/network/process isolation
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────┐
//! │         Windows Sandbox Session             │
//! ├────────────┬──────────┬─────────────────────┤
//! │ AgentFS    │  Drive   │  Sandbox Interpose  │
//! │ WinFSP     │  Subst   │  DLL (Detours)      │
//! │ Host       │          │                     │
//! │  Z:\       │  S: →    │  • FS path rewrite  │
//! │  branches\ │  Z:\br\  │  • Network isolation│
//! │  overlay   │  default │  • Process isolation│
//! ├────────────┴──────────┴─────────────────────┤
//! │        Job Object Container                 │
//! │   (KILL_ON_JOB_CLOSE, resource limits)      │
//! └─────────────────────────────────────────────┘
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod appcontainer;
pub mod cache_paths;
pub mod conpty;
pub mod drive_subst;
pub mod job_object;
pub mod launcher;
pub mod orphan_cleanup;
pub mod path_classifier;
pub mod policy;
pub mod process_security;
pub mod session_registry;
pub mod supervisor;
pub mod token;
pub mod virtualization;
pub mod wfp;

use ah_sandbox::{SandboxConfig, SandboxProvider, SandboxResult};
use async_trait::async_trait;

/// Windows sandbox provider using Job Objects, drive substitution, and DLL injection.
pub struct WindowsSandboxProvider {
    /// Path to the interpose DLL.
    interpose_dll_path: Option<std::path::PathBuf>,
}

impl WindowsSandboxProvider {
    /// Create a new Windows sandbox provider.
    pub fn new() -> Self {
        Self {
            interpose_dll_path: None,
        }
    }

    /// Create a provider with a specific interpose DLL path.
    pub fn with_dll(dll_path: std::path::PathBuf) -> Self {
        Self {
            interpose_dll_path: Some(dll_path),
        }
    }

    /// Find the interpose DLL next to the current executable.
    fn find_interpose_dll(&self) -> Option<std::path::PathBuf> {
        if let Some(ref path) = self.interpose_dll_path {
            if path.exists() {
                return Some(path.clone());
            }
        }

        // Look next to the current executable
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let dll = dir.join("ah_sandbox_interpose_shim.dll");
                if dll.exists() {
                    return Some(dll);
                }
            }
        }

        None
    }
}

impl Default for WindowsSandboxProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl SandboxProvider for WindowsSandboxProvider {
    async fn execute(&self, config: &SandboxConfig) -> ah_sandbox::Result<SandboxResult> {
        if config.command.is_empty() {
            return Err(ah_sandbox::Error::execution("No command specified"));
        }

        // For now, execute directly without full sandbox setup.
        // Full sandbox integration requires the WinFSP host to be running.
        let mut cmd = tokio::process::Command::new(&config.command[0]);
        cmd.args(&config.command[1..]);

        if let Some(workdir) = &config.working_dir {
            cmd.current_dir(workdir);
        }

        for (key, value) in &config.env {
            cmd.env(key, value);
        }

        // If the interpose DLL is available, set up sandbox env vars
        if let Some(dll_path) = self.find_interpose_dll() {
            tracing::debug!("Interpose DLL found at: {}", dll_path.display());
            // The DLL will be injected via auto-propagation or explicit injection
            // depending on the launch method
        }

        let output = cmd.output().await?;

        Ok(SandboxResult {
            exit_code: output.status.code().unwrap_or(-1),
            success: output.status.success(),
        })
    }

    fn is_available() -> bool
    where
        Self: Sized,
    {
        cfg!(target_os = "windows")
    }
}
