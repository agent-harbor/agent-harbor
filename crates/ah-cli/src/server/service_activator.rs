// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR1: production [`ServiceActivator`] implementations for Linux
//! (systemd), macOS (launchd), and Windows (SCM).
//!
//! The trait itself lives in `ah-rest-server::service_activator` so
//! `AppState` can own the hook without coupling to the CLI crate.
//! Implementations live here because the cross-platform service-
//! supervisor glue (process spawn, plist discovery, scm bindings) is
//! all CLI-side machinery the REST server crate shouldn't drag in.

use async_trait::async_trait;
use std::path::PathBuf;

use ah_rest_server::service_activator::ServiceActivator;

/// Linux systemd activator. Invokes `systemctl start <service>` either
/// in user-mode (`--user`) when running as a non-root UID, or in
/// system-mode otherwise. The invocation is best-effort: a failed
/// `systemctl` call surfaces as an `Err(String)` but the dispatcher
/// will still wait for presence in case the service comes up
/// asynchronously (e.g. socket-activated start).
pub struct LinuxSystemdActivator;

impl LinuxSystemdActivator {
    pub fn new() -> Self {
        Self
    }

    /// Test seam: produce the `systemctl` argv that would be executed
    /// for `service`. Public so the LR1 integration tests can pin the
    /// expected invocation without spawning real systemd.
    pub fn build_argv(service: &str) -> Vec<String> {
        let mut argv = vec!["systemctl".to_string()];
        // SAFETY: getuid is always safe; needs unix-only context which
        // this fn enforces via cfg(target_os = "linux"). On non-Linux
        // hosts the activator is never constructed, but build_argv
        // exists as a pure helper so we keep it portable.
        #[cfg(unix)]
        unsafe {
            if libc::getuid() != 0 {
                argv.push("--user".to_string());
            }
        }
        argv.push("start".to_string());
        argv.push(service.to_string());
        argv
    }
}

impl Default for LinuxSystemdActivator {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ServiceActivator for LinuxSystemdActivator {
    async fn activate(&self, service_name: &str) -> Result<(), String> {
        let argv = Self::build_argv(service_name);
        let mut iter = argv.iter();
        let program = iter.next().cloned().unwrap_or_else(|| "systemctl".to_string());
        let args: Vec<String> = iter.cloned().collect();
        let out = tokio::process::Command::new(program)
            .args(args)
            .output()
            .await
            .map_err(|e| format!("spawn `systemctl`: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "systemctl exited with status {:?}: {}",
                out.status.code(),
                stderr.trim()
            ));
        }
        Ok(())
    }
}

/// macOS launchd activator. Prefers `launchctl kickstart` against the
/// per-user `gui/<uid>/<service>` target when a matching service is
/// loaded; otherwise (LR1 fallback) spawns `ah server enrollment-agent`
/// as a child process and logs a warning so the operator knows the
/// LaunchAgent isn't installed yet.
pub struct MacosLaunchdActivator {
    /// Path to the `ah` binary used by the fallback spawn path. When
    /// `None`, the activator resolves it via `current_exe()` at the
    /// time of activation.
    pub ah_binary: Option<PathBuf>,
}

impl MacosLaunchdActivator {
    pub fn new() -> Self {
        Self { ah_binary: None }
    }

    pub fn with_ah_binary(mut self, p: PathBuf) -> Self {
        self.ah_binary = Some(p);
        self
    }

    /// LR1: detect whether a launchd service is loaded for the named
    /// label. The match is best-effort — a `launchctl print` failure
    /// or a non-matching output sends the caller down the fallback
    /// spawn path.
    async fn is_loaded(&self, label: &str) -> bool {
        // SAFETY: getuid() is always safe.
        #[cfg(unix)]
        let uid = unsafe { libc::getuid() };
        #[cfg(not(unix))]
        let uid: u32 = 0;
        let target = format!("gui/{uid}/{label}");
        let out = tokio::process::Command::new("launchctl")
            .args(["print", &target])
            .output()
            .await;
        match out {
            Ok(o) => o.status.success(),
            Err(_) => false,
        }
    }
}

impl Default for MacosLaunchdActivator {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ServiceActivator for MacosLaunchdActivator {
    async fn activate(&self, service_name: &str) -> Result<(), String> {
        if self.is_loaded(service_name).await {
            // SAFETY: getuid() is always safe.
            #[cfg(unix)]
            let uid = unsafe { libc::getuid() };
            #[cfg(not(unix))]
            let uid: u32 = 0;
            let target = format!("gui/{uid}/{service_name}");
            let out = tokio::process::Command::new("launchctl")
                .args(["kickstart", "-k", &target])
                .output()
                .await
                .map_err(|e| format!("spawn `launchctl`: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!(
                    "launchctl kickstart {target} exited {:?}: {}",
                    out.status.code(),
                    stderr.trim()
                ));
            }
            return Ok(());
        }

        // Fallback: the LaunchAgent plist isn't installed. Spawn a
        // detached `ah server enrollment-agent` so the dispatcher can
        // still proceed; LR3 will ship the plist as part of the Tart
        // image template.
        tracing::warn!(
            component = "macos-launchd-activator",
            service = %service_name,
            "LaunchAgent plist not installed; falling back to direct spawn"
        );
        let bin = match &self.ah_binary {
            Some(p) => p.clone(),
            None => std::env::current_exe()
                .map_err(|e| format!("resolve current_exe for fallback spawn: {e}"))?,
        };
        let _ = tokio::process::Command::new(bin)
            .args(["server", "enrollment-agent"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn fallback enrollment-agent: {e}"))?;
        Ok(())
    }
}

/// Windows SCM activator. Deferred per the LR1 spec — returns a clear
/// "not implemented" error so the dispatch path surfaces the existing
/// `503 executor_unreachable` instead of silently dropping the
/// request.
pub struct WindowsScmActivator;

impl WindowsScmActivator {
    pub fn new() -> Self {
        Self
    }
}

impl Default for WindowsScmActivator {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ServiceActivator for WindowsScmActivator {
    async fn activate(&self, service_name: &str) -> Result<(), String> {
        Err(format!(
            "windows SCM activation for '{service_name}' is not yet implemented; \
             see Legacy-Retirement-Integration.plan.org §LR1"
        ))
    }
}

/// Build the platform-default [`Arc<dyn ServiceActivator>`] used by
/// the CLI's `ah server start` wiring. Linux → systemd, macOS →
/// launchd, Windows → SCM stub. The CLI calls this once at startup
/// and stores the result on `AppState::executor_activator`.
pub fn platform_default() -> std::sync::Arc<dyn ServiceActivator> {
    #[cfg(target_os = "linux")]
    {
        std::sync::Arc::new(LinuxSystemdActivator::new())
    }
    #[cfg(target_os = "macos")]
    {
        std::sync::Arc::new(MacosLaunchdActivator::new())
    }
    #[cfg(target_os = "windows")]
    {
        std::sync::Arc::new(WindowsScmActivator::new())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        ah_rest_server::service_activator::null_activator()
    }
}
