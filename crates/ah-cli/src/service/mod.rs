// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M12 — OS-service integration for the per-host enrollment daemon.
//!
//! `ah login service enable|disable|status|restart` used to be four
//! `TODO(M9)` print statements on *every* platform. This module is the
//! real glue behind them:
//!
//! * Windows → the Service Control Manager ([`windows_scm`]). The
//!   daemon additionally runs under the SCM *service control
//!   dispatcher* so it can report `START_PENDING` → `RUNNING` →
//!   `STOP_PENDING` → `STOPPED` and drain on an SCM stop request.
//! * Linux → systemd ([`systemd`]), system-wide when running as root,
//!   otherwise a `--user` unit.
//! * macOS → launchd ([`launchd`]), a `LaunchDaemon` when running as
//!   root, otherwise a per-user `LaunchAgent`.
//!
//! The three back-ends share one [`ServiceSpec`] — the platform-native
//! service identity plus the exact argv the supervisor must run — and
//! one [`ServiceState`] vocabulary, so `ah login service status` prints
//! the same words everywhere.
//!
//! ## Why the enrollment daemon and not `ah daemon serve`
//!
//! The service being managed here is `ah server enrollment-agent`: the
//! long-lived per-host process that holds the QUIC enrollment channel
//! open to the remote server and answers pull-RPCs. It is what the
//! dispatcher means by "the executor", and it is what
//! [`crate::server::service_activator::WindowsScmActivator`] wakes up
//! when a dispatch would otherwise return `503 executor_unreachable`.

#[cfg(unix)]
use ah_process_output::ReliableOutput;
use std::path::PathBuf;

use anyhow::Result;

use crate::enroll::paths::EnrollmentPaths;

#[cfg(target_os = "macos")]
pub mod launchd;
#[cfg(target_os = "linux")]
pub mod systemd;
#[cfg(windows)]
pub mod windows_scm;

/// Platform-native service identifier on Windows (SCM key name) and
/// Linux (systemd unit basename, `.service` appended by the back-end).
pub const ENROLLMENT_DAEMON_SERVICE_NAME: &str = "ah-enrollment-daemon";

/// launchd label. Matches the plist shipped in
/// `scripts/dev-vm/install-ah-enrollment-daemon.plist` so an
/// `ah login service enable` on a dev-image host manages the same unit
/// the image already ships rather than a second, competing one.
pub const ENROLLMENT_DAEMON_LAUNCHD_LABEL: &str = "com.agent-harbor.enrollment-daemon";

/// Human-facing name shown in `services.msc` / `systemctl status`.
pub const ENROLLMENT_DAEMON_DISPLAY_NAME: &str = "Agent Harbor Enrollment Daemon";

/// Long description registered with the service manager.
pub const ENROLLMENT_DAEMON_DESCRIPTION: &str = "Maintains the Agent Harbor executor enrollment channel to the remote \
     server, answers pull-RPCs, and routes agent-session recordings.";

/// Basename of the PID file the service writes inside the enrollment
/// state directory. Written on start and removed on a clean stop, so
/// `ah login service status` and the M12 E2E can both tell a drained
/// daemon from a killed one.
pub const ENROLLMENT_DAEMON_PID_FILE: &str = "enrollment-daemon.pid";

/// Normalized service lifecycle state, shared by all three back-ends.
///
/// The variants are deliberately the Windows SCM vocabulary because it
/// is the most granular of the three; systemd and launchd states are
/// projected onto it (`activating` → [`ServiceState::StartPending`],
/// `deactivating` → [`ServiceState::StopPending`], and so on).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceState {
    /// No unit / plist / SCM registration exists for this service.
    NotInstalled,
    /// Registered but not running.
    Stopped,
    /// Registered, start requested, not yet reporting ready.
    StartPending,
    /// Registered and running.
    Running,
    /// Registered, stop requested, still draining.
    StopPending,
    /// Registered, but the supervisor reported something we do not
    /// model (e.g. systemd `failed`). The payload is the raw word.
    Other(String),
}

impl ServiceState {
    /// True when the service is up or on its way up — the condition
    /// the activator treats as "no need to issue another start".
    pub fn is_live(&self) -> bool {
        matches!(self, ServiceState::Running | ServiceState::StartPending)
    }

    /// Lowercase, stable, machine-greppable tag. `ah login service
    /// status` prints this, and the M12 E2E asserts on it, so it must
    /// not drift with display formatting changes.
    pub fn tag(&self) -> &str {
        match self {
            ServiceState::NotInstalled => "not-installed",
            ServiceState::Stopped => "stopped",
            ServiceState::StartPending => "start-pending",
            ServiceState::Running => "running",
            ServiceState::StopPending => "stop-pending",
            ServiceState::Other(s) => s.as_str(),
        }
    }
}

impl std::fmt::Display for ServiceState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.tag())
    }
}

/// Everything a platform back-end needs to register the service.
#[derive(Debug, Clone)]
pub struct ServiceSpec {
    /// Platform-native identifier (SCM name / systemd unit stem /
    /// launchd label).
    pub name: String,
    /// Human-facing name.
    pub display_name: String,
    /// Long description.
    pub description: String,
    /// Absolute path to the `ah` binary the supervisor must run.
    pub program: PathBuf,
    /// Arguments after the program path.
    pub args: Vec<String>,
    /// PID file the service writes; the back-ends surface it in
    /// `status` output and the E2E asserts it is gone after a stop.
    pub pid_file: PathBuf,
}

impl ServiceSpec {
    /// Fully-quoted command line, the form Windows' `ImagePath`
    /// requires and a readable rendering everywhere else.
    pub fn command_line(&self) -> String {
        let mut out = quote_arg(&self.program.to_string_lossy());
        for a in &self.args {
            out.push(' ');
            out.push_str(&quote_arg(a));
        }
        out
    }
}

/// Quote one argv element for a Windows `CommandLineToArgvW`-style
/// command line. Used for `ImagePath` and for the readable rendering
/// of the unit/plist `ExecStart`.
///
/// Kept dependency-free and platform-independent so the unit tests
/// cover it on every host, not just Windows.
pub fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"', '\\']) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
                out.push('\\');
            }
            '"' => {
                // Every backslash immediately preceding a quote must be
                // doubled, then the quote itself escaped.
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push('\\');
                out.push('"');
            }
            other => {
                backslashes = 0;
                out.push(other);
            }
        }
    }
    // Backslashes at the very end would otherwise escape the closing
    // quote, so double them too.
    for _ in 0..backslashes {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Resolve the `ah` binary the service should run.
///
/// `current_exe()` is the right answer for both the packaged install
/// (`/usr/bin/ah`, `C:\Program Files\...\ah.exe`) and the dev-tree
/// install (`target/debug/ah.exe`), because in both cases the operator
/// ran *that* binary to enable the service and expects the service to
/// be the same build.
fn resolve_ah_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe()
        .map_err(|e| anyhow::anyhow!("cannot resolve the path of the running `ah` binary: {e}"))?;
    // `current_exe` already returns an absolute path on every platform
    // we support, but canonicalize so a service registered from a
    // relative-symlinked dev tree still points somewhere stable.
    let canonical = std::fs::canonicalize(&exe).unwrap_or(exe);
    Ok(PathBuf::from(strip_extended_length_prefix(
        &canonical.to_string_lossy(),
    )))
}

/// Drop Windows' `\\?\` extended-length prefix, which
/// `fs::canonicalize` adds and which has no business in an SCM
/// `ImagePath`: it is legal but unusual, it shows up verbatim in
/// `services.msc` and `sc qc`, and several third-party service tools
/// mis-parse it. Verbatim UNC paths (`\\?\UNC\server\share`) are left
/// alone — stripping those would change what they refer to.
///
/// A no-op on paths that do not carry the prefix, so it is safe to
/// apply unconditionally on every platform.
pub fn strip_extended_length_prefix(path: &str) -> String {
    match path.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
        _ => path.to_string(),
    }
}

/// Build the [`ServiceSpec`] for the per-host enrollment daemon.
///
/// The argv deliberately pins `--state-dir` and `--control-socket` to
/// the already-resolved [`EnrollmentPaths`]: a service does not inherit
/// the enabling user's `XDG_STATE_HOME` / `XDG_RUNTIME_DIR`, so leaving
/// them to default would silently point the service at a different
/// registry than the one `ah login --bootstrap-token-file` just wrote.
///
/// `--idle-shutdown` is deliberately *not* passed: LR1's precedence
/// chain makes the CLI flag win over the persistent `config.toml`, and
/// `ah login service set --idle-shutdown` must keep working on a
/// service-hosted daemon.
pub fn enrollment_daemon_spec(paths: &EnrollmentPaths) -> Result<ServiceSpec> {
    build_spec(platform_service_name(), paths)
}

/// [`enrollment_daemon_spec`] with an explicit service name.
///
/// The M12 E2E uses it to register a throwaway service rather than
/// clobbering a real `ah-enrollment-daemon` installation on the host it
/// runs on; production callers want [`enrollment_daemon_spec`].
pub fn build_spec(name: &str, paths: &EnrollmentPaths) -> Result<ServiceSpec> {
    let program = resolve_ah_binary()?;
    let pid_file = paths.state_dir.join(ENROLLMENT_DAEMON_PID_FILE);
    let mut args = vec![
        "server".to_string(),
        "enrollment-agent".to_string(),
        "--state-dir".to_string(),
        paths.state_dir.to_string_lossy().into_owned(),
        "--control-socket".to_string(),
        paths.control_socket.to_string_lossy().into_owned(),
        "--pid-file".to_string(),
        pid_file.to_string_lossy().into_owned(),
    ];
    // A Windows service is not a console process; it must hand control
    // to `StartServiceCtrlDispatcherW` within ~30 s of start or the SCM
    // marks it failed. This flag is how the process knows to do that,
    // and it carries the SCM name the process was registered under.
    if cfg!(windows) {
        args.push("--windows-service".to_string());
        args.push(name.to_string());
    }
    Ok(ServiceSpec {
        name: name.to_string(),
        display_name: ENROLLMENT_DAEMON_DISPLAY_NAME.to_string(),
        description: ENROLLMENT_DAEMON_DESCRIPTION.to_string(),
        program,
        args,
        pid_file,
    })
}

/// The platform-native identifier for the enrollment-daemon service.
pub fn platform_service_name() -> &'static str {
    if cfg!(target_os = "macos") {
        ENROLLMENT_DAEMON_LAUNCHD_LABEL
    } else {
        ENROLLMENT_DAEMON_SERVICE_NAME
    }
}

/// Register the service with the platform supervisor and start it.
///
/// Idempotent: re-running against an already-registered service
/// rewrites its configuration in place (SCM `ChangeServiceConfigW`,
/// systemd unit rewrite + `daemon-reload`, plist rewrite + re-bootstrap)
/// and then ensures it is running.
pub fn enable(spec: &ServiceSpec) -> Result<()> {
    platform_backend_enable(spec)
}

/// Stop the service and remove its registration, leaving no residue
/// (no SCM registry key, no unit file, no plist).
pub fn disable(spec: &ServiceSpec) -> Result<()> {
    platform_backend_disable(spec)
}

/// Query the current [`ServiceState`].
pub fn status(spec: &ServiceSpec) -> Result<ServiceState> {
    platform_backend_status(spec)
}

/// Stop-then-start. Falls back to a plain start when the service was
/// not running, so `restart` on a stopped-but-registered service is
/// still useful.
pub fn restart(spec: &ServiceSpec) -> Result<()> {
    platform_backend_restart(spec)
}

// ---------------------------------------------------------------------
// Platform dispatch
// ---------------------------------------------------------------------

#[cfg(windows)]
fn platform_backend_enable(spec: &ServiceSpec) -> Result<()> {
    windows_scm::enable(spec)
}
#[cfg(windows)]
fn platform_backend_disable(spec: &ServiceSpec) -> Result<()> {
    windows_scm::disable(spec)
}
#[cfg(windows)]
fn platform_backend_status(spec: &ServiceSpec) -> Result<ServiceState> {
    windows_scm::status(spec)
}
#[cfg(windows)]
fn platform_backend_restart(spec: &ServiceSpec) -> Result<()> {
    windows_scm::restart(spec)
}

#[cfg(target_os = "linux")]
fn platform_backend_enable(spec: &ServiceSpec) -> Result<()> {
    systemd::enable(spec)
}
#[cfg(target_os = "linux")]
fn platform_backend_disable(spec: &ServiceSpec) -> Result<()> {
    systemd::disable(spec)
}
#[cfg(target_os = "linux")]
fn platform_backend_status(spec: &ServiceSpec) -> Result<ServiceState> {
    systemd::status(spec)
}
#[cfg(target_os = "linux")]
fn platform_backend_restart(spec: &ServiceSpec) -> Result<()> {
    systemd::restart(spec)
}

#[cfg(target_os = "macos")]
fn platform_backend_enable(spec: &ServiceSpec) -> Result<()> {
    launchd::enable(spec)
}
#[cfg(target_os = "macos")]
fn platform_backend_disable(spec: &ServiceSpec) -> Result<()> {
    launchd::disable(spec)
}
#[cfg(target_os = "macos")]
fn platform_backend_status(spec: &ServiceSpec) -> Result<ServiceState> {
    launchd::status(spec)
}
#[cfg(target_os = "macos")]
fn platform_backend_restart(spec: &ServiceSpec) -> Result<()> {
    launchd::restart(spec)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform_backend_enable(_spec: &ServiceSpec) -> Result<()> {
    anyhow::bail!("no OS service supervisor integration for this platform")
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform_backend_disable(_spec: &ServiceSpec) -> Result<()> {
    anyhow::bail!("no OS service supervisor integration for this platform")
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform_backend_status(_spec: &ServiceSpec) -> Result<ServiceState> {
    anyhow::bail!("no OS service supervisor integration for this platform")
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform_backend_restart(_spec: &ServiceSpec) -> Result<()> {
    anyhow::bail!("no OS service supervisor integration for this platform")
}

// ---------------------------------------------------------------------
// Shared helpers used by the unix back-ends
// ---------------------------------------------------------------------

/// True when this process is the superuser, i.e. when the unix
/// back-ends should install a system-wide unit instead of a per-user
/// one. Always `false` on Windows, where elevation is checked by
/// letting `OpenSCManagerW` fail with `ERROR_ACCESS_DENIED`.
#[cfg(unix)]
pub(crate) fn running_as_root() -> bool {
    // SAFETY: `geteuid` takes no arguments, mutates nothing, and cannot
    // fail; it is safe to call from any thread at any time.
    unsafe { libc::geteuid() == 0 }
}

/// Run a supervisor CLI (`systemctl`, `launchctl`) and return
/// `(success, stdout, stderr)`. The back-ends decide which non-zero
/// exits are benign (e.g. `systemctl is-active` on a stopped unit).
#[cfg(unix)]
pub(crate) fn run_tool(program: &str, args: &[String]) -> Result<(bool, String, String)> {
    let out = std::process::Command::new(program)
        .args(args)
        .reliable_output()
        .map_err(|e| anyhow::anyhow!("spawn `{program}`: {e}"))?;
    Ok((
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn quote_arg_leaves_simple_tokens_alone() {
        assert_eq!(quote_arg("server"), "server");
        assert_eq!(quote_arg("--state-dir"), "--state-dir");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn quote_arg_wraps_paths_with_spaces_and_backslashes() {
        assert_eq!(
            quote_arg(r"C:\Program Files\ah\ah.exe"),
            r#""C:\Program Files\ah\ah.exe""#
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn quote_arg_doubles_trailing_backslashes_so_the_close_quote_survives() {
        // `C:\dir\` must not become `"C:\dir\"` — that escapes the
        // closing quote and CommandLineToArgvW swallows the next arg.
        assert_eq!(quote_arg(r"C:\a b\"), r#""C:\a b\\""#);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn quote_arg_escapes_embedded_quotes() {
        assert_eq!(quote_arg(r#"a"b"#), r#""a\"b""#);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn extended_length_prefix_is_stripped_from_a_plain_drive_path() {
        assert_eq!(
            strip_extended_length_prefix(r"\\?\D:\ah\target\debug\ah.exe"),
            r"D:\ah\target\debug\ah.exe"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn extended_length_stripping_leaves_verbatim_unc_and_plain_paths_alone() {
        // Stripping `\\?\` from a verbatim UNC path would turn
        // `UNC\server\share` into a relative-looking path.
        assert_eq!(
            strip_extended_length_prefix(r"\\?\UNC\server\share\ah.exe"),
            r"\\?\UNC\server\share\ah.exe"
        );
        assert_eq!(strip_extended_length_prefix("/usr/bin/ah"), "/usr/bin/ah");
        assert_eq!(
            strip_extended_length_prefix(r"C:\Program Files\ah.exe"),
            r"C:\Program Files\ah.exe"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn service_state_tags_are_stable() {
        assert_eq!(ServiceState::NotInstalled.tag(), "not-installed");
        assert_eq!(ServiceState::Stopped.tag(), "stopped");
        assert_eq!(ServiceState::StartPending.tag(), "start-pending");
        assert_eq!(ServiceState::Running.tag(), "running");
        assert_eq!(ServiceState::StopPending.tag(), "stop-pending");
        assert_eq!(ServiceState::Other("failed".into()).tag(), "failed");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_running_and_start_pending_count_as_live() {
        assert!(ServiceState::Running.is_live());
        assert!(ServiceState::StartPending.is_live());
        assert!(!ServiceState::Stopped.is_live());
        assert!(!ServiceState::StopPending.is_live());
        assert!(!ServiceState::NotInstalled.is_live());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn spec_pins_state_dir_control_socket_and_pid_file() {
        let paths = EnrollmentPaths {
            state_dir: PathBuf::from("/var/lib/ah/enrollment-daemon"),
            control_socket: PathBuf::from("/run/agent-harbor/ctl.sock"),
        };
        let spec = enrollment_daemon_spec(&paths).expect("build spec");
        let joined = spec.args.join(" ");
        assert!(joined.contains("server enrollment-agent"), "{joined}");
        assert!(
            joined.contains("--state-dir /var/lib/ah/enrollment-daemon"),
            "{joined}"
        );
        assert!(
            joined.contains("--control-socket /run/agent-harbor/ctl.sock"),
            "{joined}"
        );
        assert!(joined.contains("--pid-file"), "{joined}");
        assert_eq!(
            spec.pid_file,
            PathBuf::from("/var/lib/ah/enrollment-daemon").join(ENROLLMENT_DAEMON_PID_FILE)
        );
        // LR1 precedence: the persistent config.toml knob must keep
        // working, so the service argv must not pin --idle-shutdown.
        assert!(!joined.contains("--idle-shutdown"), "{joined}");
        assert_eq!(
            joined.contains("--windows-service"),
            cfg!(windows),
            "the SCM dispatcher flag belongs on Windows and nowhere else: {joined}"
        );
        if cfg!(windows) {
            // The flag must carry the SCM name the process was
            // registered under, so the dispatcher and the control
            // handler agree with the SCM.
            assert!(
                joined.contains(&format!("--windows-service {}", spec.name)),
                "{joined}"
            );
        }
    }

    /// Characterize — not approve — what the current `ah service` surface
    /// actually enrolls: the enrollment agent, never a session supervisor.
    ///
    /// @tag session-supervision
    /// @spec specs/Agent-Session-Supervision.md#9-daemon-and-service-lifecycle
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_supervision_current_service_enrollment_targets_enrollment_agent() {
        let paths = EnrollmentPaths {
            state_dir: PathBuf::from("/var/lib/ah/session-supervision-fixture"),
            control_socket: PathBuf::from("/run/agent-harbor/session-supervision.sock"),
        };
        let spec = enrollment_daemon_spec(&paths).expect("build enrollment service spec");
        assert_eq!(
            spec.args.get(0..2),
            Some(["server".to_string(), "enrollment-agent".to_string()].as_slice())
        );
        assert!(
            !spec.args.windows(2).any(|args| args == ["daemon", "serve"]),
            "the current service surface must not be mischaracterized as the session supervisor"
        );

        let log_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-cli/session-supervision");
        std::fs::create_dir_all(&log_dir).expect("create service characterization log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let log = log_dir.join(format!(
            "test_session_supervision_current_service_enrollment_targets_enrollment_agent-{}-{nonce}.log",
            std::process::id()
        ));
        std::fs::write(
            &log,
            "status=passed argv_prefix=server,enrollment-agent supervisor_service=false\n",
        )
        .expect("write service characterization log");
        assert!(log.is_file());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_spec_honours_an_explicit_service_name() {
        let paths = EnrollmentPaths {
            state_dir: PathBuf::from("/tmp/m12"),
            control_socket: PathBuf::from("/tmp/m12.sock"),
        };
        let spec = build_spec("ah-m12-throwaway", &paths).expect("build spec");
        assert_eq!(spec.name, "ah-m12-throwaway");
        if cfg!(windows) {
            assert!(
                spec.args.join(" ").contains("--windows-service ah-m12-throwaway"),
                "{:?}",
                spec.args
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn command_line_quotes_every_element() {
        let spec = ServiceSpec {
            name: "ah-enrollment-daemon".into(),
            display_name: "x".into(),
            description: "y".into(),
            program: PathBuf::from(r"C:\Program Files\ah\ah.exe"),
            args: vec!["server".into(), "enrollment-agent".into()],
            pid_file: PathBuf::from("p"),
        };
        assert_eq!(
            spec.command_line(),
            r#""C:\Program Files\ah\ah.exe" server enrollment-agent"#
        );
    }
}
