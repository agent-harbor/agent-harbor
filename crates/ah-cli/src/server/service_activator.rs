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

/// Windows SCM activator (M12). Mirrors [`MacosLaunchdActivator`]:
/// ask the Service Control Manager to start the enrollment-daemon
/// service if it is registered, and fall back to a direct detached
/// spawn of `ah server enrollment-agent` when it is not.
///
/// The `service_name` the dispatcher passes is the *executor id*, not
/// an SCM key. [`WindowsScmActivator::candidate_service_names`] maps it
/// onto the names an install can plausibly have used, in most-specific
/// order, exactly as the launchd activator maps a label onto
/// `gui/<uid>/<label>`.
pub struct WindowsScmActivator {
    /// Path to the `ah` binary used by the fallback spawn path. When
    /// `None`, the activator resolves it via `current_exe()` at the
    /// time of activation.
    pub ah_binary: Option<PathBuf>,
}

impl WindowsScmActivator {
    pub fn new() -> Self {
        Self { ah_binary: None }
    }

    pub fn with_ah_binary(mut self, p: PathBuf) -> Self {
        self.ah_binary = Some(p);
        self
    }

    /// SCM service names to try for `executor_id`, most specific first:
    ///
    /// 1. `ah-enrollment-daemon@<executor>` — the per-executor
    ///    instance name the [`ServiceActivator`] trait docs describe
    ///    (`ah-enrollment-daemon@<executor>.service` on systemd).
    /// 2. the raw id, so an operator who named the SCM service after
    ///    the executor still gets a hit.
    /// 3. `ah-enrollment-daemon` — the per-host service
    ///    `ah enroll daemon enable` registers, which multiplexes every
    ///    enrollment on the host and is the common case.
    ///
    /// A pure function so the mapping is unit-testable on any host.
    pub fn candidate_service_names(executor_id: &str) -> Vec<String> {
        let host_service = crate::service::ENROLLMENT_DAEMON_SERVICE_NAME.to_string();
        let mut names = Vec::new();
        if !executor_id.is_empty() {
            names.push(format!("{host_service}@{executor_id}"));
            if executor_id != host_service {
                names.push(executor_id.to_string());
            }
        }
        names.push(host_service);
        names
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
        let candidates = Self::candidate_service_names(service_name);

        #[cfg(windows)]
        {
            // The SCM calls block (StartServiceW returns as soon as the
            // start is issued, but OpenSCManagerW/QueryServiceStatusEx
            // are still synchronous RPCs), so keep them off the runtime
            // worker threads.
            let probe = candidates.clone();
            let started = tokio::task::spawn_blocking(move || {
                for name in &probe {
                    match crate::service::windows_scm::start_existing_service(name) {
                        Ok(true) => return Ok(Some(name.clone())),
                        Ok(false) => continue,
                        Err(err) => return Err(format!("{err:#}")),
                    }
                }
                Ok(None)
            })
            .await
            .map_err(|e| format!("join SCM activation task: {e}"))??;

            if let Some(name) = started {
                tracing::info!(
                    component = "windows-scm-activator",
                    service = %name,
                    executor = %service_name,
                    "requested SCM start for the enrollment-daemon service"
                );
                return Ok(());
            }
        }

        // Fallback: no SCM registration exists for any candidate name
        // (nobody ran `ah enroll daemon enable` on this host). Spawn a
        // detached `ah server enrollment-agent` so the dispatch can
        // still proceed, and warn so the operator knows the service is
        // not installed — the same shape as the launchd fallback above.
        tracing::warn!(
            component = "windows-scm-activator",
            executor = %service_name,
            candidates = %candidates.join(", "),
            "no SCM service registered for this executor; falling back to direct spawn \
             (run `ah enroll daemon enable` from an elevated shell to install the service)"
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

/// Build the platform-default [`Arc<dyn ServiceActivator>`] used by
/// the CLI's `ah server start` wiring. Linux → systemd, macOS →
/// launchd, Windows → SCM. The CLI calls this once at startup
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The doc comment on [`LinuxSystemdActivator::build_argv`] promises
    /// this seam exists "so the LR1 integration tests can pin the
    /// expected invocation without spawning real systemd". Pin it.
    #[test]
    #[serial_test::parallel(env)]
    fn systemd_argv_starts_the_named_unit() {
        let argv = LinuxSystemdActivator::build_argv("ah-enrollment-daemon");
        assert_eq!(argv.first().map(String::as_str), Some("systemctl"));
        assert_eq!(
            argv.last().map(String::as_str),
            Some("ah-enrollment-daemon")
        );
        assert!(argv.contains(&"start".to_string()), "{argv:?}");
        // `--user` iff we are not uid 0. On non-unix the helper never
        // adds it, which is the documented portable-helper behaviour.
        #[cfg(unix)]
        {
            // SAFETY: `getuid` takes no arguments and cannot fail.
            let is_root = unsafe { libc::getuid() } == 0;
            assert_eq!(argv.contains(&"--user".to_string()), !is_root, "{argv:?}");
        }
        #[cfg(not(unix))]
        assert!(!argv.contains(&"--user".to_string()), "{argv:?}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn scm_candidates_try_the_per_executor_instance_before_the_host_service() {
        let names = WindowsScmActivator::candidate_service_names("exec-7");
        assert_eq!(
            names,
            vec![
                "ah-enrollment-daemon@exec-7".to_string(),
                "exec-7".to_string(),
                "ah-enrollment-daemon".to_string(),
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn scm_candidates_do_not_repeat_the_host_service_name() {
        let names = WindowsScmActivator::candidate_service_names("ah-enrollment-daemon");
        assert_eq!(
            names,
            vec![
                "ah-enrollment-daemon@ah-enrollment-daemon".to_string(),
                "ah-enrollment-daemon".to_string(),
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn scm_candidates_fall_back_to_the_host_service_for_an_empty_id() {
        assert_eq!(
            WindowsScmActivator::candidate_service_names(""),
            vec!["ah-enrollment-daemon".to_string()]
        );
    }

    /// M12 regression: the Windows activator must no longer return the
    /// LR1 "not yet implemented" sentinel. With no service registered
    /// and no daemon to spawn against, it still takes the documented
    /// fallback path rather than erroring out with that string.
    #[cfg(target_os = "windows")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn windows_activator_is_no_longer_a_not_implemented_stub() {
        // Point the fallback spawn at a binary that exits immediately so
        // the test leaves nothing behind.
        let activator = WindowsScmActivator::new()
            .with_ah_binary(PathBuf::from(r"C:\Windows\System32\cmd.exe"));
        let res = activator.activate("ah-m12-unregistered-executor").await;
        match res {
            Ok(()) => {}
            Err(err) => assert!(
                !err.contains("not yet implemented"),
                "the M12 activator must not report the LR1 stub error: {err}"
            ),
        }
    }
}
