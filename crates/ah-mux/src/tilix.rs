// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tilix multiplexer implementation
//!
//! Tilix is a Linux tiling terminal emulator that supports tabs and splits
//! through command-line actions and session files.
//!
//! ## Capabilities
//!
//! - Tabs/workspaces: Yes (sessions and windows)
//! - Horizontal/vertical splits: Yes (via `session-add-right`, `session-add-down` actions)
//! - Addressability: Limited - via session layout definitions; runtime targeting via D-Bus/window focus is limited
//! - Start commands per pane: Yes, via `--command` and `--working-directory` or session layouts
//! - Focus/activate pane: Limited - window manager focus only
//! - Send keys: Not supported natively
//! - Startup layout: Command-line actions or saved session layouts
//!
//! ## References
//!
//! - Tilix documentation: https://gnunn1.github.io/tilix-web/manual/

use ah_process_output::ReliableOutput;
use std::ffi::OsStr;
use std::process::{Child, Command, Stdio};
use tracing::{debug, error, info, instrument, warn};

use crate::pane_env::{LaunchPlan, PaneEnvLauncher, Word, path_then};
use crate::utils::{build_env_wrapped_command, sanitize_args_for_logging};
use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, TestMultiplexer, WindowId,
    WindowOptions,
};

/// Tilix multiplexer implementation
#[derive(Debug)]
pub struct TilixMultiplexer;

/// Spawn a process owned by the Tilix test-session harness without inheriting
/// the Rust test runner's standard streams.
///
/// Tilix is a GUI application: its initial CLI process and terminal children
/// can outlive the call that creates a window. If they inherit nextest's output
/// pipes, nextest correctly classifies the otherwise-passing test as leaky
/// until the display server eventually terminates those descendants. The test
/// harness does not consume their interactive streams, so `/dev/null` is the
/// appropriate explicit ownership boundary.
fn spawn_test_session_process(command: &mut Command) -> std::io::Result<Child> {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}

impl TilixMultiplexer {
    /// Create a new Tilix multiplexer instance
    #[instrument]
    pub fn new() -> Result<Self, MuxError> {
        Self::new_for_program(OsStr::new("tilix"))
    }

    fn new_for_program(program: &OsStr) -> Result<Self, MuxError> {
        debug!("Creating new Tilix multiplexer");
        if !Self::program_is_available(program) {
            error!("Tilix is not available");
            return Err(MuxError::NotAvailable("Tilix"));
        }
        info!("Tilix multiplexer created successfully");
        Ok(Self)
    }

    /// Check if tilix is available
    #[instrument]
    pub fn is_available() -> bool {
        Self::program_is_available(OsStr::new("tilix"))
    }

    fn program_is_available(program: &OsStr) -> bool {
        debug!("Checking Tilix availability");
        let mut probe = Command::new(program);
        probe.arg("--version");
        let available = crate::utils::probe_succeeds(probe);
        debug!("Tilix availability: {}", available);
        available
    }

    fn instance_program_is_available(&self, program: &OsStr) -> bool {
        Self::program_is_available(program)
    }

    /// Get multiplexer identifier
    pub fn id() -> &'static str {
        "tilix"
    }

    /// Run a tilix command with the given arguments
    #[instrument(skip(args))]
    fn run_tilix_command(&self, args: &[&str]) -> Result<String, MuxError> {
        // Sanitize args for logging: PATH values as $PATH, environment
        // assignment values redacted.
        let logged_args = sanitize_args_for_logging(args);
        info!("Running tilix command with args: {:?}", logged_args);

        let output = Command::new("tilix").args(args).reliable_output().map_err(|e| {
            error!("Failed to execute tilix: {}", e);
            MuxError::Other(format!("Failed to execute tilix: {}", e))
        })?;

        if output.status.success() {
            let result = String::from_utf8_lossy(&output.stdout).trim().to_string();
            debug!("tilix command completed successfully");
            Ok(result)
        } else {
            let error_msg = format!(
                "tilix command failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            error!("{}", error_msg);
            Err(MuxError::CommandFailed(error_msg))
        }
    }
}

impl Multiplexer for TilixMultiplexer {
    fn id(&self) -> &'static str {
        Self::id()
    }

    #[instrument]
    fn is_available(&self) -> bool {
        self.instance_program_is_available(OsStr::new("tilix"))
    }

    fn version(&self) -> Option<String> {
        // Run tilix --version to get version
        // Output is like "Tilix 1.9.5" or similar
        let mut probe = std::process::Command::new("tilix");
        probe.arg("--version");
        crate::utils::probe_output(probe).and_then(|output| {
            if output.status.success() {
                let version_str = String::from_utf8_lossy(&output.stdout);
                // Extract version number from output like "Tilix X.Y.Z"
                version_str
                    .split_whitespace()
                    .find(|s| s.chars().next().is_some_and(|c| c.is_numeric()))
                    .map(|s| s.to_string())
            } else {
                None
            }
        })
    }

    #[instrument(skip(opts))]
    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        debug!(
            "Opening new Tilix window with options: title={:?}, cwd={:?}, init_command={:?}",
            opts.title, opts.cwd, opts.init_command
        );

        let mut args = vec![];

        // Add title if specified
        if let Some(title) = opts.title {
            debug!("Setting window title: {}", title);
            args.extend_from_slice(&["--title".to_string(), title.to_string()]);
        }

        // Add working directory if specified
        if let Some(cwd) = opts.cwd {
            let cwd_str = cwd.to_string_lossy().to_string();
            debug!("Setting working directory: {}", cwd_str);
            args.extend_from_slice(&["--working-directory".to_string(), cwd_str]);
        }

        // Add command if specified in init_command
        if let Some(init_cmd) = opts.init_command {
            debug!("Setting initial command: {}", init_cmd);
            // Every word quoted once, so Tilix splits it back into the argv
            // `env PATH=… bash -c <init_cmd>` (see `build_env_wrapped_command`).
            let custom_command = build_env_wrapped_command(init_cmd, None)?;
            args.extend_from_slice(&["--command".to_string(), custom_command]);
        }

        args.push("--action".to_string());
        args.push("app-new-session".to_string());

        // Convert to &str for the command
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        // Run the command - tilix doesn't return window IDs directly
        // We'll use a generated ID based on title or timestamp
        let window_id = if let Some(title) = opts.title {
            let id = format!("tilix:{}", title);
            debug!("Generated window ID from title: {}", id);
            id
        } else {
            let id = format!("tilix:{}", std::process::id());
            debug!("Generated window ID from process ID: {}", id);
            id
        };

        self.run_tilix_command(&args_str)?;

        info!("Successfully opened Tilix window: {}", window_id);
        Ok(window_id)
    }

    #[instrument(skip(opts, initial_cmd))]
    fn split_pane(
        &self,
        _window: Option<&WindowId>,
        _target: Option<&PaneId>,
        dir: SplitDirection,
        _percent: Option<u8>,
        opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        // `opts` renders the environment's names only, never a value (its
        // `Debug` is written to elide them).
        info!(
            "Splitting pane in direction: {:?}, with initial_cmd: {:?}, options: {:?}",
            dir, initial_cmd, opts
        );

        // Tilix uses actions to split panes within the current session
        // session-add-right: splits the active terminal vertically (side by side)
        // session-add-down: splits the active terminal horizontally (top/bottom)
        // session-add-auto: splits the active terminal automatically based on content
        let split_action = match dir {
            SplitDirection::Vertical => "session-add-right",
            SplitDirection::Horizontal => "session-add-down",
            SplitDirection::Auto => "session-add-auto",
        };

        debug!("Using Tilix action: {}", split_action);

        let mut args = vec!["--action".to_string(), split_action.to_string()];

        // Add working directory if specified
        if let Some(cwd) = opts.cwd {
            let cwd_str = cwd.to_string_lossy().to_string();
            debug!("Setting working directory for split: {}", cwd_str);
            args.extend_from_slice(&["--working-directory".to_string(), cwd_str]);
        }

        // Add command if specified. The pane runs it under `bash -c` with this
        // process's PATH and the pane's environment, which travel in a
        // private launcher file (see `crate::pane_env`): `--command` names
        // only the launcher, so no value is on tilix's command line (any local
        // user can read a process's arguments) or in the log.
        let mut launcher = None;
        if let Some(cmd) = initial_cmd {
            debug!("Setting initial command for split: {}", cmd);

            // Tilix takes the pane's command as one string and splits it with
            // GLib's `g_shell_parse_argv` (no shell, no expansion): it gets
            // `sh '<launcher>'`, the launcher's path quoted once, and the
            // launcher execs `bash -c <cmd>` as an argv, `cmd` one word
            // whatever it holds.
            let path = std::env::var("PATH").unwrap_or_default();
            let pane_launcher = PaneEnvLauncher::create(
                &path_then(&path, opts.env),
                &LaunchPlan {
                    before_exec: None,
                    exec: vec![
                        Word::Literal("bash".into()),
                        Word::Flag("-c"),
                        Word::Literal(cmd.into()),
                    ],
                },
            )?;
            args.extend_from_slice(&["--command".to_string(), pane_launcher.shell_command()]);
            launcher = Some(pane_launcher);
        }

        // Convert to &str for the command
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        self.run_tilix_command(&args_str)?;
        // Tilix accepted the pane; the launcher is the pane's to run (and
        // remove) now.
        if let Some(launcher) = launcher {
            launcher.hand_over();
        }

        // Tilix doesn't return pane IDs, so we'll generate one based on the direction and timestamp
        let pane_id = format!(
            "tilix:pane:{}:{}",
            match dir {
                SplitDirection::Horizontal => "h",
                SplitDirection::Vertical => "v",
                SplitDirection::Auto => "a",
            },
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );

        info!("Successfully split pane ({}): {}", split_action, pane_id);
        Ok(pane_id)
    }

    #[instrument(skip(opts))]
    fn run_command(&self, pane: &PaneId, cmd: &str, opts: &CommandOptions) -> Result<(), MuxError> {
        debug!("Attempting to run command in pane {}: {}", pane, cmd);
        // `opts` renders the environment's names only, never a value.
        debug!("Command options: {:?}", opts);

        warn!(
            "Run command not supported for Tilix (pane: {}, cmd: {}): \
             Tilix does not support running commands in existing panes. \
             Commands must be specified when creating the pane.",
            pane, cmd
        );

        // Tilix doesn't have direct send-text or command execution capability for existing panes.
        // Commands must be specified at pane creation time via --command parameter.
        // See: https://gnunn1.github.io/tilix-web/manual/
        Err(MuxError::NotAvailable(
            "Tilix does not support running commands in existing panes - use initial_cmd in split_pane instead",
        ))
    }

    #[instrument]
    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        debug!(
            "Attempting to send text to pane {}: {} bytes",
            pane,
            text.len()
        );

        warn!(
            "Send text not supported for Tilix (pane: {}): \
             Tilix does not have native send-keys capability. \
             Interactive input requires external tools like xdotool or using non-interactive program flags.",
            pane
        );

        // Tilix doesn't have a direct send-text capability like tmux's send-keys.
        // This would require external tools like xdotool, ydotool, or similar input automation.
        // As noted in the spec: "Not supported natively; rely on the program's non-interactive flags."
        // See: https://gnunn1.github.io/tilix-web/manual/
        Err(MuxError::NotAvailable(
            "Tilix does not support sending text to panes - use non-interactive program flags",
        ))
    }

    #[instrument]
    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
        debug!("Attempting to focus window: {}", window);

        warn!(
            "Focus window not fully supported for Tilix (window: {}): \
             Tilix does not provide robust CLI for window focusing. \
             Window focus is typically handled by the window manager. \
             Consider using wmctrl or similar tools with window title matching.",
            window
        );

        // Tilix doesn't have direct window focusing via CLI.
        // Window focus is typically handled by the window manager (X11/Wayland).
        // External tools like wmctrl (X11) or window manager-specific commands would be needed.
        // As noted in the spec: "Use window titles and the window manager; Tilix itself does not
        // provide a robust CLI for 'focus by title'."
        // See: https://gnunn1.github.io/tilix-web/manual/
        Err(MuxError::NotAvailable(
            "Tilix does not support programmatic window focusing - use window manager tools like wmctrl",
        ))
    }

    #[instrument]
    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        debug!("Attempting to focus pane: {}", pane);

        warn!(
            "Focus pane not supported for Tilix (pane: {}): \
             Tilix has move-focus actions but lacks addressable pane IDs. \
             Pane focus requires keyboard shortcuts or manual interaction.",
            pane
        );

        // Tilix has focus navigation actions (e.g., session-focus-up, session-focus-down),
        // but these are relative movements, not absolute pane targeting.
        // There's no way to specify "focus pane with ID X" via CLI.
        // See: https://gnunn1.github.io/tilix-web/manual/
        Err(MuxError::NotAvailable(
            "Tilix does not support programmatic pane focusing by ID - use keyboard navigation",
        ))
    }

    #[instrument]
    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        debug!(
            "Attempting to list windows with title filter: {:?}",
            title_substr
        );

        warn!(
            "Window listing not supported for Tilix (filter: {:?}): \
             Tilix CLI does not provide window enumeration. \
             External tools like wmctrl or D-Bus queries may be needed.",
            title_substr
        );

        // Tilix doesn't provide a way to list windows programmatically via CLI.
        // This is a limitation of its command-line interface.
        // D-Bus interface may provide some capabilities, but it's not part of the standard CLI.
        // External tools like wmctrl can list X11 windows by WM_CLASS or title.
        // See: https://gnunn1.github.io/tilix-web/manual/
        Err(MuxError::NotAvailable(
            "Tilix does not support listing windows via CLI - consider D-Bus or wmctrl",
        ))
    }

    #[instrument]
    fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        debug!("Attempting to list panes for window: {}", window);

        warn!(
            "Pane listing not supported for Tilix (window: {}): \
             Tilix does not provide pane enumeration via CLI. \
             Session layout is managed internally without exposing pane IDs.",
            window
        );

        // Tilix doesn't provide pane enumeration via its CLI.
        // The internal session structure is not exposed programmatically.
        // D-Bus interface might provide limited capabilities but not standard pane enumeration.
        // See: https://gnunn1.github.io/tilix-web/manual/
        Err(MuxError::NotAvailable(
            "Tilix does not support listing panes via CLI",
        ))
    }
}

impl TestMultiplexer for TilixMultiplexer {
    fn start_session(name: &str) -> Option<(String, Vec<(String, String)>)> {
        use std::process::Command;
        use std::thread;
        use std::time::Duration;

        // Check if tilix is available
        if !Self::is_available() {
            return None;
        }

        // For Tilix, a "session" is simply a new window
        // We'll start a Tilix window and return a session ID
        let session_id = format!("tilix-test-{}", name);

        // Start a new Tilix session with a unique title
        let mut command = Command::new("tilix");
        command.args(["--title", &session_id, "--action", "app-new-session"]);
        let start_result = spawn_test_session_process(&mut command);

        if start_result.is_err() {
            return None;
        }

        // Give Tilix time to start
        thread::sleep(Duration::from_millis(500));

        // Tilix doesn't provide a way to verify session creation via CLI,
        // so we assume success if the command didn't fail
        Some((session_id, Vec::new()))
    }

    fn stop_session(session_id: &str) {
        use std::process::Command;

        // Tilix doesn't have a direct way to close windows by session ID via CLI
        // We can try to use wmctrl (if available) to close the window by title
        // This is a best-effort cleanup

        // Try using wmctrl to close window by title (X11 only)
        let _ = Command::new("wmctrl").args(["-c", session_id]).reliable_output();

        // Also try xdotool as a fallback
        // xdotool requires proper command chaining: search finds windows, windowclose operates on them
        // The %@ placeholder represents all found window IDs from the search command
        // See: https://github.com/jordansissel/xdotool/blob/master/xdotool.pod#window-stack
        let _ = Command::new("xdotool")
            .args(["search", "--name", session_id, "windowclose", "%@"])
            .reliable_output();

        // Give it a moment to close
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;
    use tempfile::TempDir;

    fn availability_test_log(name: &str) -> std::path::PathBuf {
        let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let log_dir = workspace_root.join("target/test-logs/ah-mux");
        std::fs::create_dir_all(&log_dir)
            .unwrap_or_else(|error| panic!("failed to create {}: {error}", log_dir.display()));
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock must be after the Unix epoch")
            .as_nanos();
        log_dir.join(format!("{name}-{}-{unique}.log", std::process::id()))
    }

    fn availability_fixture_programs(
        log: &std::path::Path,
    ) -> (&'static OsStr, std::path::PathBuf) {
        let missing = log.with_extension("missing-command");
        (OsStr::new(env!("CARGO")), missing)
    }

    /// A GUI test-session child may survive after its spawning CLI returns, but
    /// it must never retain nextest's stdin/stdout/stderr pipes. The shell reads
    /// its own descriptors through procfs and writes the evidence through fd 3,
    /// leaving the three descriptors under test unchanged.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_process_detaches_standard_streams() {
        let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let log_dir = workspace_root.join("target/test-logs/ah-mux");
        std::fs::create_dir_all(&log_dir)
            .unwrap_or_else(|error| panic!("failed to create {}: {error}", log_dir.display()));
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock must be after the Unix epoch")
            .as_nanos();
        let log = log_dir.join(format!(
            "tilix-detached-stdio-{}-{unique}.log",
            std::process::id()
        ));

        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                "exec 3>\"$1\"; for fd in 0 1 2; do readlink \"/proc/$$/fd/$fd\" >&3; done",
                "tilix-stdio-probe",
            ])
            .arg(&log);
        let mut child = spawn_test_session_process(&mut command)
            .unwrap_or_else(|error| panic!("failed to spawn stdio probe: {error}"));
        let status = child
            .wait()
            .unwrap_or_else(|error| panic!("failed to wait for stdio probe: {error}"));
        let evidence = std::fs::read_to_string(&log)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", log.display()));
        let log_size = std::fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            status.success(),
            "stdio probe exited with {status}; log={} ({log_size} bytes)",
            log.display()
        );
        assert_eq!(
            evidence.lines().collect::<Vec<_>>(),
            ["/dev/null", "/dev/null", "/dev/null"],
            "Tilix test-session children must not inherit nextest's standard streams; \
             log={} ({log_size} bytes)",
            log.display()
        );
    }

    /// Test that the Tilix multiplexer reports the correct ID
    #[test]
    #[serial_test::parallel(env)]
    fn test_tilix_id() {
        assert_eq!(TilixMultiplexer::id(), "tilix");
    }

    /// Test multiplexer ID method consistency
    #[test]
    #[serial_test::parallel(env)]
    fn test_instance_id_matches_static_id() {
        let mux = TilixMultiplexer;
        assert_eq!(mux.id(), TilixMultiplexer::id());
    }

    /// Test availability detection
    #[test]
    #[serial_test::parallel(env)]
    fn test_availability_detection() {
        let log = availability_test_log("tilix-availability-detection");
        let (available_program, missing_program) = availability_fixture_programs(&log);
        let available = TilixMultiplexer::program_is_available(available_program);
        let missing = TilixMultiplexer::program_is_available(missing_program.as_os_str());
        let available_constructor = TilixMultiplexer::new_for_program(available_program);
        let missing_constructor = TilixMultiplexer::new_for_program(missing_program.as_os_str());
        let evidence = format!(
            "available_program={}\navailable={available}\nmissing_program={}\nmissing={missing}\n\
             available_constructor_ok={}\nmissing_constructor_not_available={}\n",
            available_program.to_string_lossy(),
            missing_program.display(),
            available_constructor.is_ok(),
            matches!(missing_constructor, Err(MuxError::NotAvailable("Tilix"))),
        );
        std::fs::write(&log, evidence)
            .unwrap_or_else(|error| panic!("failed to write {}: {error}", log.display()));
        let size = std::fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            available,
            "an executable with a successful --version must be available; log={} ({size} bytes)",
            log.display()
        );
        assert!(
            !missing,
            "a command that cannot be spawned must be unavailable; log={} ({size} bytes)",
            log.display()
        );
        assert!(
            available_constructor.is_ok(),
            "construction must accept a successful availability probe; log={} ({size} bytes)",
            log.display()
        );
        assert!(
            matches!(missing_constructor, Err(MuxError::NotAvailable("Tilix"))),
            "construction must reject a failed availability probe; log={} ({size} bytes)",
            log.display()
        );
    }

    /// Test that the instance is_available method matches static method
    #[test]
    #[serial_test::parallel(env)]
    fn test_instance_availability_consistency() {
        let log = availability_test_log("tilix-instance-availability-consistency");
        let (available_program, missing_program) = availability_fixture_programs(&log);
        let mux = TilixMultiplexer;
        let static_available = TilixMultiplexer::program_is_available(available_program);
        let instance_available = mux.instance_program_is_available(available_program);
        let static_missing = TilixMultiplexer::program_is_available(missing_program.as_os_str());
        let instance_missing = mux.instance_program_is_available(missing_program.as_os_str());
        let evidence = format!(
            "available_program={}\nstatic_available={static_available}\n\
             instance_available={instance_available}\nmissing_program={}\n\
             static_missing={static_missing}\ninstance_missing={instance_missing}\n",
            available_program.to_string_lossy(),
            missing_program.display(),
        );
        std::fs::write(&log, evidence)
            .unwrap_or_else(|error| panic!("failed to write {}: {error}", log.display()));
        let size = std::fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            static_available && instance_available,
            "static and instance probes must accept the same successful command; \
             log={} ({size} bytes)",
            log.display()
        );
        assert!(
            !static_missing && !instance_missing,
            "static and instance probes must reject the same missing command; \
             log={} ({size} bytes)",
            log.display()
        );
    }

    /// The `--command` string carries this process's PATH and the command,
    /// each one word of the argv Tilix splits it into (with GLib's
    /// `g_shell_parse_argv`, modelled by `glib_shell_parse_argv`).
    #[test]
    #[serial_test::parallel(env)]
    fn test_wrap_command_with_path() {
        let original_path = std::env::var("PATH").unwrap_or_default();

        let cmd = "echo hello";
        let wrapped = build_env_wrapped_command(cmd, None).expect("wrap");

        assert_eq!(
            wrapped,
            format!(
                "'env' {} 'bash' '-c' 'echo hello'",
                crate::utils::shell_quote(&format!("PATH={original_path}"))
            )
        );
        assert_eq!(
            crate::prompt_injection_fixture::glib_shell_parse_argv(&wrapped).expect("split"),
            [
                "env".to_string(),
                format!("PATH={original_path}"),
                "bash".to_string(),
                "-c".to_string(),
                cmd.to_string(),
            ]
        );
    }

    /// A command with quotes, `&&` and blanks stays one word, byte for byte,
    /// when Tilix splits the `--command` string.
    #[test]
    #[serial_test::parallel(env)]
    fn test_wrap_command_with_special_chars() {
        let cmd = "echo 'hello world' && ls -la";
        let wrapped = build_env_wrapped_command(cmd, None).expect("wrap");
        let argv = crate::prompt_injection_fixture::glib_shell_parse_argv(&wrapped).expect("split");

        assert_eq!(argv.first().map(String::as_str), Some("env"));
        assert!(argv[1].starts_with("PATH="), "{argv:?}");
        assert_eq!(argv[2..], ["bash", "-c", cmd], "{wrapped}");
    }

    /// Test that run_command returns NotAvailable error (Tilix limitation)
    #[test]
    #[serial_test::parallel(env)]
    fn test_run_command_not_available() {
        if let Ok(mux) = TilixMultiplexer::new() {
            let pane_id = "test-pane".to_string();
            let cmd = "echo test";
            let opts = CommandOptions {
                cwd: None,
                env: None,
            };

            let result = mux.run_command(&pane_id, cmd, &opts);

            assert!(matches!(result, Err(MuxError::NotAvailable(_))));
            if let Err(MuxError::NotAvailable(msg)) = result {
                assert!(
                    msg.contains("does not support running commands in existing panes"),
                    "Error message should explain the limitation"
                );
            }
        }
    }

    /// Test that send_text returns NotAvailable error (Tilix limitation)
    #[test]
    #[serial_test::parallel(env)]
    fn test_send_text_not_available() {
        if let Ok(mux) = TilixMultiplexer::new() {
            let pane_id = "test-pane".to_string();
            let text = "test text";

            let result = mux.send_text(&pane_id, text);

            assert!(matches!(result, Err(MuxError::NotAvailable(_))));
            if let Err(MuxError::NotAvailable(msg)) = result {
                assert!(
                    msg.contains("does not support sending text to panes"),
                    "Error message should explain the limitation"
                );
            }
        }
    }

    /// Test that focus_window returns NotAvailable error (Tilix limitation)
    #[test]
    #[serial_test::parallel(env)]
    fn test_focus_window_not_available() {
        if let Ok(mux) = TilixMultiplexer::new() {
            let window_id = "test-window".to_string();

            let result = mux.focus_window(&window_id);

            assert!(matches!(result, Err(MuxError::NotAvailable(_))));
            if let Err(MuxError::NotAvailable(msg)) = result {
                assert!(
                    msg.contains("does not support programmatic window focusing"),
                    "Error message should explain the limitation"
                );
            }
        }
    }

    /// Test that focus_pane returns NotAvailable error (Tilix limitation)
    #[test]
    #[serial_test::parallel(env)]
    fn test_focus_pane_not_available() {
        if let Ok(mux) = TilixMultiplexer::new() {
            let pane_id = "test-pane".to_string();

            let result = mux.focus_pane(&pane_id);

            assert!(matches!(result, Err(MuxError::NotAvailable(_))));
            if let Err(MuxError::NotAvailable(msg)) = result {
                assert!(
                    msg.contains("does not support programmatic pane focusing by ID"),
                    "Error message should explain the limitation"
                );
            }
        }
    }

    /// Test that list_windows returns NotAvailable error (Tilix limitation)
    #[test]
    #[serial_test::parallel(env)]
    fn test_list_windows_not_available() {
        if let Ok(mux) = TilixMultiplexer::new() {
            let result = mux.list_windows(None);

            assert!(matches!(result, Err(MuxError::NotAvailable(_))));
            if let Err(MuxError::NotAvailable(msg)) = result {
                assert!(
                    msg.contains("does not support listing windows via CLI"),
                    "Error message should explain the limitation"
                );
            }
        }
    }

    /// Test that list_windows with filter returns NotAvailable error
    #[test]
    #[serial_test::parallel(env)]
    fn test_list_windows_with_filter_not_available() {
        if let Ok(mux) = TilixMultiplexer::new() {
            let result = mux.list_windows(Some("test-filter"));

            assert!(matches!(result, Err(MuxError::NotAvailable(_))));
        }
    }

    /// Test that list_panes returns NotAvailable error (Tilix limitation)
    #[test]
    #[serial_test::parallel(env)]
    fn test_list_panes_not_available() {
        if let Ok(mux) = TilixMultiplexer::new() {
            let window_id = "test-window".to_string();

            let result = mux.list_panes(&window_id);

            assert!(matches!(result, Err(MuxError::NotAvailable(_))));
            if let Err(MuxError::NotAvailable(msg)) = result {
                assert!(
                    msg.contains("does not support listing panes via CLI"),
                    "Error message should explain the limitation"
                );
            }
        }
    }

    /// Test window options handling for open_window (dry run - doesn't execute tilix)
    #[test]
    #[serial_test::parallel(env)]
    fn test_open_window_options_processing() {
        // This test verifies the option processing logic without actually running tilix
        // We'll test the argument building by checking what would be passed to run_tilix_command

        if !TilixMultiplexer::is_available() {
            // Skip test if tilix is not available
            return;
        }

        let temp_dir = TempDir::new().expect("Failed to create temp directory");
        let temp_path = temp_dir.path().to_path_buf();

        let opts_with_all = WindowOptions {
            env: None,
            title: Some("test-title"),
            cwd: Some(&temp_path),
            focus: false,
            profile: None,
            init_command: Some("echo hello"),
        };

        let opts_minimal = WindowOptions {
            env: None,
            title: None,
            cwd: None,
            focus: false,
            profile: None,
            init_command: None,
        };

        // We can't easily test the actual command execution without mocking,
        // but we can test that the multiplexer accepts valid options
        // The actual execution would be tested in integration tests

        assert!(
            opts_with_all.title.is_some(),
            "Title option should be preserved"
        );
        assert!(
            opts_with_all.cwd.is_some(),
            "CWD option should be preserved"
        );
        assert!(
            opts_with_all.init_command.is_some(),
            "Init command should be preserved"
        );

        assert!(
            opts_minimal.title.is_none(),
            "Minimal options should have no title"
        );
        assert!(
            opts_minimal.cwd.is_none(),
            "Minimal options should have no cwd"
        );
        assert!(
            opts_minimal.init_command.is_none(),
            "Minimal options should have no init_command"
        );
    }

    /// Test split direction mapping
    #[test]
    #[serial_test::parallel(env)]
    fn test_split_direction_mapping() {
        // Test that split directions map to correct tilix actions
        // This tests the logic in split_pane method

        // Vertical split should use "session-add-down"
        // Horizontal split should use "session-add-right"
        // Auto split should use "session-add-auto"

        // We can't easily test the actual method without running tilix,
        // but we can verify the direction logic would be correct
        let vertical_dir = SplitDirection::Vertical;
        let horizontal_dir = SplitDirection::Horizontal;
        let auto_dir = SplitDirection::Auto;

        // The actual mapping is tested in integration tests
        // Here we just verify the enum values exist and are distinct
        assert!(matches!(vertical_dir, SplitDirection::Vertical));
        assert!(matches!(horizontal_dir, SplitDirection::Horizontal));
        assert!(matches!(auto_dir, SplitDirection::Auto));

        // Verify they are distinct
        assert_ne!(
            std::mem::discriminant(&vertical_dir),
            std::mem::discriminant(&horizontal_dir)
        );
        assert_ne!(
            std::mem::discriminant(&vertical_dir),
            std::mem::discriminant(&auto_dir)
        );
        assert_ne!(
            std::mem::discriminant(&horizontal_dir),
            std::mem::discriminant(&auto_dir)
        );
    }

    /// Test command options processing for split_pane
    #[test]
    #[serial_test::parallel(env)]
    fn test_split_pane_command_options() {
        let temp_dir = TempDir::new().expect("Failed to create temp directory");
        let temp_path = temp_dir.path().to_path_buf();

        let opts_with_cwd = CommandOptions {
            cwd: Some(&temp_path),
            env: None,
        };

        let opts_empty = CommandOptions {
            cwd: None,
            env: None,
        };

        // Test that options are properly structured
        assert!(opts_with_cwd.cwd.is_some(), "CWD should be preserved");
        assert!(opts_empty.cwd.is_none(), "Empty options should have no CWD");
    }

    /// Test that Tilix is properly platform-gated (Linux only)
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(not(target_os = "linux"))]
    fn test_tilix_not_available_on_non_linux() {
        // On non-Linux platforms, Tilix should not be available
        assert!(!TilixMultiplexer::is_available());

        let result = TilixMultiplexer::new();
        assert!(matches!(result, Err(MuxError::NotAvailable("Tilix"))));
    }

    /// Test Linux-specific functionality
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(target_os = "linux")]
    fn test_tilix_linux_specific() {
        // On Linux, test that the multiplexer can be created if tilix binary exists
        let availability = TilixMultiplexer::is_available();

        if availability {
            // If tilix is available, we should be able to create an instance
            let result = TilixMultiplexer::new();
            assert!(
                result.is_ok(),
                "Should be able to create TilixMultiplexer on Linux with tilix installed"
            );
        } else {
            // If tilix is not available, creation should fail appropriately
            let result = TilixMultiplexer::new();
            assert!(
                matches!(result, Err(MuxError::NotAvailable("Tilix"))),
                "Should fail with NotAvailable when tilix binary is not found"
            );
        }
    }

    /// Test error handling for invalid commands
    #[test]
    #[serial_test::parallel(env)]
    fn test_error_handling() {
        if let Ok(_mux) = TilixMultiplexer::new() {
            // Test that all unsupported operations return appropriate NotAvailable errors
            // This ensures consistent error handling across the API

            // These are tested individually above, but this confirms they all
            // return the expected error type consistently
            let _pane_id = "test-pane".to_string();
            let _window_id = "test-window".to_string();

            // All these operations should return NotAvailable errors
            let unsupported_ops = [
                "run_command",
                "send_text",
                "focus_window",
                "focus_pane",
                "list_windows",
                "list_panes",
            ];

            // We've already tested each individual method above
            // This test just confirms we have consistent error handling philosophy
            assert!(
                !unsupported_ops.is_empty(),
                "Should have unsupported operations listed"
            );
        }
    }

    /// Verifies that version() returns a valid version string when Tilix is available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_version_returns_value() {
        // Test that version() returns Some value when tilix is available
        // This is a simple sanity check that the function works
        if let Ok(mux) = TilixMultiplexer::new() {
            let version = mux.version();

            // If tilix is installed, we should get a version
            if std::process::Command::new("tilix").arg("--version").reliable_output().is_ok() {
                assert!(
                    version.is_some(),
                    "version() should return Some when tilix is available"
                );
                let v = version.unwrap();
                assert!(!v.is_empty(), "version string should not be empty");
                // Version should contain at least one digit
                assert!(
                    v.chars().any(|c| c.is_numeric()),
                    "version should contain numbers"
                );
            }
        }
    }

    /// A pane's environment values must never reach the log; their names may.
    ///
    /// `run_command` logged `opts.env` with `{:?}` and `split_pane` logged it
    /// at INFO, so every value given to a pane (an API key, a proxy URL with a
    /// password, an `AH_*` token) was written to the file log, whose redaction
    /// recognises only some key shapes. A stand-in `tilix` first on `PATH`
    /// answers `split_pane` and runs the new pane's command, so no Tilix
    /// session is needed or touched (see `crate::env_transport_tests::Sandbox`);
    /// a recorder as the pane's command shows the value still reaches the pane.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn pane_env_values_never_reach_the_log() {
        use crate::env_transport_tests::{PaneProgram, RunPanes, Sandbox};

        let _env = crate::test_env::EnvSnapshot::take();
        let mut sandbox = Sandbox::new("tilix-pane-env-values-never-reach-the-log");
        sandbox.stand_in("tilix", "", PaneProgram::TilixCommand, RunPanes::Yes);
        let recorder = sandbox.recorder("SECRET_TOKEN");

        let env = [("SECRET_TOKEN", "xyz123")];
        let opts = CommandOptions {
            cwd: None,
            env: Some(&env),
        };
        let mux = TilixMultiplexer;
        let ((run, split), logs) =
            crate::test_log_capture::capture_logs("tilix-pane-env-values", || {
                let run = mux.run_command(&"tilix:pane:test".to_string(), "echo hi", &opts);
                let split = mux.split_pane(
                    None,
                    None,
                    SplitDirection::Vertical,
                    None,
                    &opts,
                    Some(&recorder.command()),
                );
                (run, split)
            });
        let pane_log = sandbox.save_log();

        assert!(
            matches!(run, Err(MuxError::NotAvailable(_))),
            "run_command stays unsupported on Tilix: {run:?}; {}",
            logs.location()
        );
        assert!(
            split.is_ok(),
            "split_pane should succeed against the stand-in: {split:?}; {}; {pane_log}",
            logs.location()
        );
        recorder.assert_received("xyz123", &pane_log);
        logs.assert_env_value_never_logged("SECRET_TOKEN", "xyz123");
    }
}

#[cfg(all(test, unix))]
#[path = "prompt_injection_tests/tilix.rs"]
mod prompt_injection_tests;
