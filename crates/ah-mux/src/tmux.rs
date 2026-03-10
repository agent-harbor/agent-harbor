// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! tmux multiplexer implementation
//!
//! Implements the Multiplexer trait for tmux using its command-line interface.
//! Based on the tmux integration guide in specs/Public/Terminal-Multiplexers/tmux.md

use ah_mux_core::TestMultiplexer;
use ah_mux_core::*;
use std::process::{Command, Stdio};
use std::time::Duration;
use tracing::{debug, error, info, instrument, warn};

/// Default tmux socket name used by Agent Harbor in production.
///
/// Every tmux operation uses this named socket (via `-L`) instead of the default
/// (unnamed) socket. This ensures that different dashboards (e.g. release vs debug
/// builds) run on isolated tmux servers and cannot kill each other's agent sessions
/// during startup/shutdown cleanup.
pub const DEFAULT_TMUX_SOCKET: &str = "agent-harbor";

/// Resolve the tmux socket name to use for all Agent Harbor tmux operations.
///
/// Resolution priority (first match wins):
/// 1. `TMUX_TEST_SOCKET` — explicitly set by the test harness for per-test isolation.
/// 2. `NEXTEST` guard — when running inside cargo-nextest, use `ah-test-guard` to
///    prevent test code from accidentally operating on a production tmux server.
///    This MUST take priority over `AH_TMUX_SOCKET` because that variable leaks
///    from the dashboard into agent child processes and their test suites. Without
///    this guard, tests calling `best_effort_kill_all_ah_tmux_sessions()` would
///    kill live agent panes on the production socket.
/// 3. `AH_TMUX_SOCKET` — user/launcher override (e.g. `ah-dev` for dev dashboards).
/// 4. [`DEFAULT_TMUX_SOCKET`] (`"agent-harbor"`) — the production default.
pub fn resolve_tmux_socket() -> String {
    if let Ok(socket) = std::env::var("TMUX_TEST_SOCKET") {
        return socket;
    }
    if std::env::var("NEXTEST").is_ok() {
        warn!(
            "resolve_tmux_socket() called inside cargo-nextest without TMUX_TEST_SOCKET; \
             using isolated socket 'ah-test-guard' to protect production sessions"
        );
        return "ah-test-guard".to_string();
    }
    if let Ok(socket) = std::env::var("AH_TMUX_SOCKET") {
        return socket;
    }
    DEFAULT_TMUX_SOCKET.to_string()
}

/// Check whether the current tmux session belongs to Agent Harbor.
///
/// Parses `$TMUX` (format: `/path/<socket>,<pid>,<window>` — see `tmux(1)`)
/// and compares the socket name against AH's resolved socket. Returns `false`
/// when not inside any tmux at all.
///
/// This is used to distinguish "user launched `ah tui` from their own tmux"
/// (where we need to create a dedicated AH session) from "the dashboard is
/// already running inside AH's tmux" (where we run directly).
pub fn is_in_ah_tmux() -> bool {
    let tmux_var = match std::env::var("TMUX") {
        Ok(v) => v,
        Err(_) => return false,
    };
    // $TMUX format: "/tmp/tmux-1000/<socket>,<pid>,<window>"
    // Extract the socket path (everything before the first comma).
    let socket_path = tmux_var.split(',').next().unwrap_or("");
    let ah_socket = resolve_tmux_socket();
    // Compare by trailing path component — the full path varies by platform
    // (e.g. /tmp/tmux-1000/agent-harbor vs /run/tmux/agent-harbor).
    socket_path.ends_with(&format!("/{ah_socket}"))
}

/// Create a `Command` for tmux that targets the correct Agent Harbor socket.
///
/// All tmux invocations within Agent Harbor should use this helper (or the
/// [`TmuxMultiplexer`] methods, which call it internally) instead of bare
/// `Command::new("tmux")`. This guarantees the `-L <socket>` flag is always
/// present, preventing cross-dashboard interference.
///
/// **Exception**: functions that query the *outer* tmux environment (e.g.
/// `tmux_client_termname`, `tmux_client_version`) should use bare
/// `Command::new("tmux")` because they need to talk to whatever tmux server
/// the user is currently attached to, not our private Agent Harbor server.
pub fn tmux_command() -> Command {
    let socket = resolve_tmux_socket();
    let mut cmd = Command::new("tmux");
    cmd.args(["-L", &socket]);
    cmd
}

/// Build the shell command string that resolves the dashboard target and
/// switches the tmux client to it.
///
/// Resolves the dashboard window target through three fallback strategies:
/// 1. Global-level `@ah_dashboard_window` option (authoritative)
/// 2. Session-level `@ah_dashboard_window` option (stale fallback)
/// 3. Scanning all windows for one named `ah-dashboard`
///
/// Then discovers the current client explicitly by matching the current process
/// TTY against `list-clients`, falling back to the first client if needed.
/// Without `-c`, `switch-client` requires implicit client context (e.g. from
/// `run-shell`) which is unreliable from a child process.
///
/// The returned command is self-contained and can be executed with `sh -c`.
pub fn build_dashboard_switch_command(socket: &str) -> String {
    r#"target="$(tmux -L AHSOCK show-options -gv @ah_dashboard_window 2>/dev/null)"; if [ -z "$target" ]; then target="$(tmux -L AHSOCK show-options -v @ah_dashboard_window 2>/dev/null)"; fi; if [ -z "$target" ]; then target="$(tmux -L AHSOCK list-windows -a -F '#S:#I:#W' 2>/dev/null | awk -F: '$3=="ah-dashboard"{print $1 ":" $2; exit}')"; fi; if [ -n "$target" ]; then pane_tty="$(tty 2>/dev/null || true)"; client=""; if [ -n "$pane_tty" ]; then client="$(tmux -L AHSOCK list-clients -F '#{pane_tty}:#{client_name}' 2>/dev/null | awk -F: -v pane_tty="$pane_tty" '$1==pane_tty{print $2; exit}')"; fi; if [ -z "$client" ]; then client="$(tmux -L AHSOCK list-clients -F '#{client_name}' 2>/dev/null | head -1)"; fi; if [ -n "$client" ]; then tmux -L AHSOCK switch-client -c "$client" -t "$target" 2>/dev/null; else tmux -L AHSOCK switch-client -t "$target" 2>/dev/null; fi; fi"#
        .replace("AHSOCK", socket)
}

/// Check whether a named tmux session on the given socket has at least one
/// attached client.
///
/// Uses `tmux -L <socket> list-sessions -F "#{session_name}:#{session_attached}"`
/// to inspect the attachment count. Returns `false` if the socket doesn't
/// exist, the session doesn't exist, or tmux is not installed.
pub fn is_session_attached(socket: &str, session_name: &str) -> bool {
    let output = Command::new("tmux")
        .args([
            "-L",
            socket,
            "list-sessions",
            "-F",
            "#{session_name}:#{session_attached}",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();

    let output = match output {
        Ok(o) if o.status.success() => o,
        _ => return false,
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        // Each line is "session_name:attached_count"
        if let Some((name, count_str)) = line.rsplit_once(':') {
            if name == session_name {
                let attached: u32 = count_str.trim().parse().unwrap_or(0);
                return attached > 0;
            }
        }
    }

    false
}

/// Check whether any session exists on the given tmux socket.
///
/// Uses `tmux -L <socket> has-session` (no `-t` filter) which succeeds when at
/// least one session is present on the server. Returns `false` if the socket
/// doesn't exist, the server has no sessions, or tmux is not installed.
pub fn has_session_on_socket(socket: &str) -> bool {
    Command::new("tmux")
        .args(["-L", socket, "has-session"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Return true when tmux stderr indicates a dead server on the target socket.
///
/// tmux uses different wording across versions/platforms; we match the common
/// variants we have observed in production and CI logs.
fn tmux_stderr_indicates_dead_server(stderr: &str) -> bool {
    let stderr_lc = stderr.to_ascii_lowercase();
    stderr_lc.contains("server exited unexpectedly")
        || stderr_lc.contains("no server running")
        || stderr_lc.contains("failed to connect to server")
        || stderr_lc.contains("connection refused")
}

/// Return true when a command error likely came from a stale/dead tmux socket.
fn command_failed_indicates_stale_socket(error: &MuxError) -> bool {
    match error {
        MuxError::CommandFailed(message) => tmux_stderr_indicates_dead_server(message),
        _ => false,
    }
}

fn redact_tmux_args(args: &[&str]) -> Vec<String> {
    let mut redacted: Vec<String> = Vec::with_capacity(args.len());
    let mut redact_next_env = false;

    for arg in args {
        if redact_next_env {
            redact_next_env = false;
            let mut parts = arg.splitn(2, '=');
            let key = parts.next().unwrap_or("");
            if key.is_empty() {
                redacted.push("<redacted>".to_string());
            } else {
                redacted.push(format!("{key}=<redacted>"));
            }
            continue;
        }

        if *arg == "-e" {
            redact_next_env = true;
            redacted.push(arg.to_string());
            continue;
        }

        redacted.push(arg.to_string());
    }

    redacted
}

/// Maximum combined byte length for `-e` arguments passed to `tmux new-session`.
///
/// tmux uses `imsg` for client→server communication; the buffer size varies by
/// version (2048 in older releases, 16384 in 3.3+).  We use a conservative
/// threshold: if the serialised env arguments exceed this, we fall back to a
/// wrapper script that sets the environment before exec-ing the shell.
///
/// See: <https://github.com/tmux/tmux/blob/master/imsg.h> (`MAX_IMSGSIZE`)
const TMUX_ENV_INLINE_LIMIT: usize = 1536;

fn build_new_session_args(
    session_name: &str,
    cwd: Option<&std::path::Path>,
    env: Option<&[(&str, &str)]>,
) -> Vec<String> {
    let mut args = vec![
        "new-session".to_string(),
        "-d".to_string(),
        "-s".to_string(),
        session_name.to_string(),
    ];

    if let Some(cwd) = cwd {
        args.extend_from_slice(&["-c".to_string(), cwd.to_string_lossy().to_string()]);
    }

    if let Some(env_vars) = env {
        // Check whether the env vars fit within the tmux command buffer.
        // Each entry adds `-e KEY=VALUE` (4 bytes overhead + key=value).
        let env_bytes: usize = env_vars
            .iter()
            .map(|(k, v)| 4 + k.len() + 1 + v.len()) // "-e " + key + "=" + value
            .sum();

        if env_bytes <= TMUX_ENV_INLINE_LIMIT {
            // Small enough — pass inline.
            for (key, value) in env_vars.iter() {
                args.push("-e".to_string());
                args.push(format!("{}={}", key, value));
            }
        } else {
            // Too large for inline — write a launcher script that sets
            // the environment and exec's $SHELL. The session will run
            // this script as its initial command, and subsequent
            // `send-keys` delivers the dashboard command into the resulting
            // shell.
            if let Some(script_path) = write_env_launcher_script(env_vars) {
                // Tell new-session to run the launcher as a shell command.
                // The script exec's $SHELL so the pane ends up in a normal
                // shell with all env vars set.
                args.push(format!("sh {}", script_path.display()));
            } else {
                // Fallback: skip env injection and log a warning.
                // The dashboard will still start but may lack PATH, etc.
                warn!(
                    "Failed to write env launcher script; env vars ({} bytes) \
                     exceed tmux inline limit and cannot be passed",
                    env_bytes
                );
            }
        }
    }

    args
}

/// Write a temporary shell script that exports the given environment
/// variables and then exec's the user's shell (or `/bin/sh`).
///
/// Returns the path to the script, or `None` on failure.
///
/// The script is placed in `$TMPDIR` (or `/tmp`) and is deleted by the
/// shell after sourcing via a self-removing `trap`.
fn write_env_launcher_script(env_vars: &[(&str, &str)]) -> Option<std::path::PathBuf> {
    use std::io::Write;

    let dir = std::env::temp_dir();
    let pid = std::process::id();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = dir.join(format!("ah-env-{pid}-{ts}.sh"));

    let mut file = std::fs::File::create(&path).ok()?;

    writeln!(file, "#!/bin/sh").ok()?;
    writeln!(file, "# Agent Harbor environment launcher (auto-generated)").ok()?;
    // Self-delete on exit so we don't leave temp files around.
    writeln!(file, "trap 'rm -f \"{}\"' EXIT", path.display()).ok()?;

    for (key, value) in env_vars {
        // Shell-escape the value with single quotes. Any embedded
        // single quotes are handled by ending the quote, inserting an
        // escaped single quote, and re-opening the quote.
        let escaped = value.replace('\'', "'\\''");
        writeln!(file, "export {key}='{escaped}'").ok()?;
    }

    // Determine the user's shell. Prefer $SHELL from the env vars we're
    // setting (the caller already resolved it), then the process env,
    // then fall back to /bin/sh.
    let shell = env_vars
        .iter()
        .find(|(k, _)| *k == "SHELL")
        .map(|(_, v)| v.to_string())
        .or_else(|| std::env::var("SHELL").ok())
        .unwrap_or_else(|| "/bin/sh".to_string());

    writeln!(file, "exec '{}'", shell.replace('\'', "'\\''")).ok()?;

    drop(file);

    // Make executable (owner rwx).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
    }

    debug!(
        path = %path.display(),
        env_count = env_vars.len(),
        "Wrote env launcher script for tmux session"
    );

    Some(path)
}

/// tmux multiplexer implementation
#[derive(Debug)]
pub struct TmuxMultiplexer {
    session_name: String,
    /// If true, assume session already exists and don't call ensure_session()
    assume_session_exists: bool,
    /// Named tmux socket (`-L`) for server isolation.
    ///
    /// Always populated via [`resolve_tmux_socket()`] — every tmux operation
    /// targets a named socket to prevent cross-dashboard interference.
    socket: String,
}

impl Default for TmuxMultiplexer {
    fn default() -> Self {
        let socket = resolve_tmux_socket();
        let session_name = std::env::var("TMUX_TEST_SESSION").unwrap_or_else(|_| "ah".to_string());

        Self {
            session_name,
            assume_session_exists: false,
            socket,
        }
    }
}

impl TmuxMultiplexer {
    pub fn new() -> Result<Self, MuxError> {
        Ok(Self::default())
    }

    pub fn with_session_name(session_name: String) -> Self {
        let socket = resolve_tmux_socket();
        Self {
            session_name,
            assume_session_exists: false,
            socket,
        }
    }

    /// Create a tmux multiplexer that assumes the session already exists
    /// (useful for testing with continuous sessions)
    pub fn with_existing_session(session_name: String) -> Self {
        let socket = resolve_tmux_socket();

        // Wait for the session to be ready
        for _ in 0..10 {
            let mut cmd = Command::new("tmux");
            cmd.args(["-L", &socket]);
            if cmd
                .args(["has-session", "-t", &session_name])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Self {
            session_name,
            assume_session_exists: true,
            socket,
        }
    }

    /// Clean up stale tmux sockets that may prevent new servers from starting
    ///
    /// This is critical for CI environments and test runs where tmux servers may have
    /// been terminated unexpectedly, leaving stale socket files that prevent new
    /// servers from starting.
    ///
    /// The function checks for stale sockets by:
    /// 1. Looking in TMUX_TMPDIR or /tmp/tmux-$UID
    /// 2. Testing if the server is actually running by listing sessions
    /// 3. Removing sockets for servers that don't respond
    #[cfg(unix)]
    #[instrument(fields(component = "ah_mux", operation = "cleanup_stale_sockets"))]
    fn cleanup_stale_tmux_sockets() {
        use std::env;
        use std::fs;
        use std::os::unix::fs::FileTypeExt;
        use std::path::PathBuf;
        use std::process::Command;

        // Get user ID for socket directory path
        // On Unix, tmux creates sockets in /tmp/tmux-$UID or $TMUX_TMPDIR/tmux-$UID
        let uid = Command::new("id")
            .arg("-u")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().to_string().parse::<u32>().ok())
            .unwrap_or(1000); // Fallback to 1000 if we can't get UID

        // Determine tmux socket directory
        // tmux uses TMUX_TMPDIR if set, otherwise /tmp/tmux-$UID
        let socket_dir = if let Ok(tmpdir) = env::var("TMUX_TMPDIR") {
            PathBuf::from(tmpdir).join(format!("tmux-{}", uid))
        } else {
            PathBuf::from("/tmp").join(format!("tmux-{}", uid))
        };

        debug!(socket_dir = %socket_dir.display(), "Checking for stale tmux sockets");

        if !socket_dir.exists() {
            debug!("Socket directory does not exist, nothing to clean up");
            return;
        }

        // Read all socket files in the directory
        let entries = match fs::read_dir(&socket_dir) {
            Ok(entries) => entries,
            Err(e) => {
                warn!(error = %e, "Failed to read tmux socket directory");
                return;
            }
        };

        for entry in entries.flatten() {
            let socket_path = entry.path();
            let socket_name = socket_path.file_name().and_then(|n| n.to_str()).unwrap_or("");

            // Skip non-socket files
            // Check if this is a socket by checking the file type
            let is_socket =
                socket_path.metadata().ok().map(|m| m.file_type().is_socket()).unwrap_or(false);

            if !socket_name.is_empty() && is_socket {
                // Try to list sessions on this socket to see if server is alive
                let test_output = std::process::Command::new("tmux")
                    .args(["-L", socket_name, "list-sessions"])
                    .output();

                match test_output {
                    Ok(output) if output.status.success() => {
                        debug!(socket = %socket_name, "Socket is active with running server");
                    }
                    Ok(output) => {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        if tmux_stderr_indicates_dead_server(&stderr) {
                            info!(socket = %socket_name, "Removing stale socket");
                            if let Err(e) = fs::remove_file(&socket_path) {
                                warn!(socket = %socket_name, error = %e, "Failed to remove stale socket");
                            }
                        } else {
                            debug!(socket = %socket_name, stderr = %stderr, "Socket test returned error");
                        }
                    }
                    Err(e) => {
                        warn!(socket = %socket_name, error = %e, "Failed to test socket");
                    }
                }
            }
        }

        debug!("Stale socket cleanup completed");
    }

    #[cfg(not(unix))]
    #[instrument(fields(component = "ah_mux", operation = "cleanup_stale_sockets"))]
    fn cleanup_stale_tmux_sockets() {
        debug!("Skipping stale tmux socket cleanup on non-Unix platform");
    }

    /// Run a tmux command and return its output
    #[instrument(skip(self), fields(component = "ah_mux", operation = "run_tmux_command", session = %self.session_name))]
    fn run_tmux_command(&self, args: &[&str]) -> Result<String, MuxError> {
        let args_redacted = redact_tmux_args(args);
        debug!(args = ?args_redacted, socket = %self.socket, "Executing tmux command");

        let mut cmd = Command::new("tmux");
        cmd.args(["-L", self.socket.as_str()]);

        let output = cmd.args(args).output().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                error!("tmux command not found");
                MuxError::NotAvailable("tmux")
            } else {
                error!(error = %e, "Failed to execute tmux command");
                MuxError::Io(e)
            }
        })?;

        if output.status.success() {
            let result = String::from_utf8_lossy(&output.stdout).trim().to_string();
            debug!(output_length = %result.len(), "tmux command executed successfully");
            Ok(result)
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            error!(stderr = %stderr, "tmux command failed");
            Err(MuxError::CommandFailed(format!(
                "tmux {} failed: {}",
                args_redacted.join(" "),
                stderr
            )))
        }
    }

    /// Ensure a tmux session exists
    #[instrument(skip(self), fields(component = "ah_mux", operation = "ensure_session", session = %self.session_name, assume_exists = %self.assume_session_exists))]
    fn ensure_session(&self) -> Result<(), MuxError> {
        if self.assume_session_exists {
            debug!("Checking that tmux session exists (assume_session_exists=true)");
            // Just check that session exists, don't create it
            self.run_tmux_command(&["has-session", "-t", &self.session_name])?;
            debug!("tmux session confirmed to exist");
            Ok(())
        } else {
            debug!("Ensuring tmux session exists, will create if missing");
            // Check if session exists
            let result = self.run_tmux_command(&["has-session", "-t", &self.session_name]);

            match result {
                Ok(_) => {
                    debug!("tmux session already exists");
                    Ok(()) // Session exists
                }
                Err(MuxError::CommandFailed(_)) => {
                    info!("tmux session does not exist, creating new session");
                    // Session doesn't exist, create it
                    self.run_tmux_command(&[
                        "new-session",
                        "-d",
                        "-s",
                        &self.session_name,
                        "-c",
                        &std::env::current_dir().map_err(MuxError::Io)?.to_string_lossy(),
                    ])?;
                    info!("tmux session created successfully");
                    Ok(())
                }
                Err(e) => {
                    error!(error = %e, "Failed to check tmux session status");
                    Err(e)
                }
            }
        }
    }

    // ── Truecolor support helpers ──────────────────────────────────

    /// Set `terminal-features` for all common truecolor-capable terminal types
    /// on the tmux server **before** any client attaches.
    ///
    /// Called from the launcher process (outside tmux) before `start_session()`.
    /// This prevents the race condition where `attach-session` evaluates the
    /// client's terminal capabilities before the inner dashboard has a chance
    /// to call `install_truecolor_support()`.
    ///
    /// The function starts the tmux server (no-op if already running) and then
    /// appends `:RGB` entries for all common terminal types. Because
    /// `terminal-features` is a server-global option, the setting is already
    /// in place when the first client connects via `attach-session`.
    pub fn install_truecolor_pre_attach(&self) {
        // Ensure the tmux server is running on the AH socket. `start-server`
        // is a no-op if the server already exists.
        let _ = self.run_tmux_command(&["start-server"]);

        // Common terminal types that support truecolor (24-bit RGB).
        // We set RGB for all of them because at this point we don't know
        // which TERM the attaching client will use.
        const COMMON_TRUECOLOR_TERMS: &[&str] = &[
            "xterm-256color",
            "xterm-direct",
            "tmux-256color",
            "screen-256color",
            "xterm-kitty",
            "wezterm",
            "xterm-ghostty",
            "alacritty",
            "foot",
        ];

        let current = self
            .run_tmux_command(&["show-options", "-s", "terminal-features"])
            .unwrap_or_default();

        for term in COMMON_TRUECOLOR_TERMS {
            let entry = format!("{term}:RGB");
            if current.contains(&entry) {
                continue;
            }
            if let Err(e) =
                self.run_tmux_command(&["set-option", "-as", "terminal-features", &entry])
            {
                warn!(
                    "Pre-attach: tmux set-option failed for terminal-features entry {entry}: {e}"
                );
            }
        }
    }

    /// Enable truecolor (RGB) support in the tmux server for the current client's
    /// terminal type.
    ///
    /// Many modern TUIs render with 24-bit colours. When tmux doesn't know
    /// that the client terminal supports RGB, it downgrades colours to the
    /// nearest 256-colour palette. This method adds `:RGB` entries to the
    /// server's `terminal-features` list.
    ///
    /// Ref: <https://man7.org/linux/man-pages/man1/tmux.1.html#terminal-features>
    pub fn install_truecolor_support(&self) -> Result<(), MuxError> {
        // Determine whether the environment hints at truecolor support.
        let colorterm = std::env::var("COLORTERM").unwrap_or_default();
        let colorterm_lower = colorterm.to_ascii_lowercase();
        let hinted_truecolor = colorterm_lower == "truecolor"
            || colorterm_lower == "24bit"
            || colorterm_lower == "24-bit";

        // Try to resolve the exact client terminal name. When this runs inside
        // a freshly created detached session (common for secondary `--name`
        // instances), no client is attached yet and `#{client_termname}` returns
        // empty. In that case we fall back to $TERM.
        let client_termname = self.client_termname();
        let got_real_client = client_termname.is_some();
        let client_termname =
            client_termname.or_else(|| std::env::var("TERM").ok()).unwrap_or_default();
        let client_termname = client_termname.trim().to_string();
        if client_termname.is_empty() && !hinted_truecolor {
            return Ok(());
        }

        let client_term_lower = client_termname.to_ascii_lowercase();
        let term_likely_truecolor = hinted_truecolor
            || client_term_lower.contains("xterm")
            || client_term_lower.contains("tmux")
            || client_term_lower.contains("screen")
            || client_term_lower.contains("kitty")
            || client_term_lower.contains("wezterm")
            || client_term_lower.contains("ghostty")
            || client_term_lower.contains("alacritty")
            || client_term_lower.contains("foot");
        if !term_likely_truecolor {
            return Ok(());
        }

        // When we have the real client terminal, set RGB just for that type.
        // When we only have the pane's $TERM (no client attached yet — race with
        // `new-session -d`), set RGB for all common terminal types so that
        // whichever TERM the client eventually uses will have RGB enabled.
        let entries: Vec<String> = if got_real_client {
            vec![format!("{client_termname}:RGB")]
        } else {
            [
                "xterm-256color",
                "xterm-direct",
                "tmux-256color",
                "screen-256color",
                "xterm-kitty",
                "wezterm",
                "xterm-ghostty",
                "alacritty",
                "foot",
            ]
            .iter()
            .map(|t| format!("{t}:RGB"))
            .collect()
        };

        let current = self
            .run_tmux_command(&["show-options", "-s", "terminal-features"])
            .unwrap_or_default();

        for entry in &entries {
            if current.contains(entry) {
                continue;
            }
            if let Err(e) =
                self.run_tmux_command(&["set-option", "-as", "terminal-features", entry])
            {
                warn!("tmux set-option failed for terminal-features entry {entry}: {e}");
            }
        }

        Ok(())
    }

    // ── Dashboard shortcut + key bindings ──────────────────────────

    /// Install the F1 dashboard shortcut and ESC dead-pane fallback.
    ///
    /// Sets `@ah_dashboard_window` (both session-scoped and global) and binds
    /// F1 to switch-client back to the dashboard. Also installs an ESC handler
    /// that falls back to the dashboard when the current pane is dead.
    pub fn install_dashboard_shortcut(
        &self,
        session_name: &str,
        dashboard_target: &str,
    ) -> Result<(), MuxError> {
        // Set session-scoped option pointing to the dashboard window.
        self.run_tmux_command(&[
            "set-option",
            "-t",
            session_name,
            "@ah_dashboard_window",
            dashboard_target,
        ])?;

        // Keep a global fallback so F1 still works after switching to another session.
        // The global option is the AUTHORITATIVE source — `build_dashboard_switch_command`
        // queries it first.
        let _ =
            self.run_tmux_command(&["set-option", "-g", "@ah_dashboard_window", dashboard_target]);

        // Best-effort: remove stale `@ah_dashboard_window` from OTHER sessions left
        // over by previous dashboard runs.
        if let Ok(sessions) = self.run_tmux_command(&["list-sessions", "-F", "#{session_name}"]) {
            for session in sessions.lines() {
                let session = session.trim();
                if session.is_empty() || session == session_name {
                    continue;
                }
                let _ = self.run_tmux_command(&[
                    "set-option",
                    "-u",
                    "-t",
                    session,
                    "@ah_dashboard_window",
                ]);
            }
        }

        // Best-effort: keep the dashboard window name stable so keybindings
        // work even when tmux automatic renaming is enabled.
        let _ = self.run_tmux_command(&[
            "set-window-option",
            "-t",
            dashboard_target,
            "automatic-rename",
            "off",
        ]);
        let _ = self.run_tmux_command(&[
            "set-window-option",
            "-t",
            dashboard_target,
            "allow-rename",
            "off",
        ]);

        // Bind F1 to switch-client back to the dashboard target.
        // Uses `run-shell` with explicit client discovery because `run-shell`
        // spawns outside any pane context. `#` is escaped as `##` so formats
        // survive bind installation.
        let socket = &self.socket;
        let shell_cmd_raw = build_dashboard_switch_command(socket);
        let shell_cmd = escape_tmux_formats_for_binding(&shell_cmd_raw);
        self.run_tmux_command(&["bind-key", "-n", "F1", "run-shell", &shell_cmd])?;

        // ESC fallback for dead panes:
        // - If the current pane is dead (`remain-on-exit on`), switch the client
        //   back to the dashboard window so users don't get stuck on the frozen pane.
        // - Otherwise forward a literal ESC to the active pane.
        let esc_shell_cmd_raw = format!(
            r#"pane="$(tmux -L {socket} display-message -p '#{{pane_id}}' 2>/dev/null)"; dead="$(tmux -L {socket} display-message -p '#{{pane_dead}}' 2>/dev/null)"; if [ "$dead" = "1" ]; then {switch_cmd}; else if [ -n "$pane" ]; then tmux -L {socket} send-keys -t "$pane" Escape 2>/dev/null; else tmux -L {socket} send-keys Escape 2>/dev/null; fi; fi"#,
            socket = socket,
            switch_cmd = shell_cmd_raw,
        );
        // Never surface noisy "returned 1" messages from this fallback binding.
        let esc_shell_cmd = format!(
            "{}; true",
            escape_tmux_formats_for_binding(&esc_shell_cmd_raw)
        );
        self.run_tmux_command(&[
            "bind-key",
            "-T",
            "root",
            "Escape",
            "run-shell",
            &esc_shell_cmd,
        ])?;

        Ok(())
    }

    /// Install tmux mouse mode and navigation bindings.
    ///
    /// Disables tmux mouse mode (to allow terminal-level text selection with
    /// auto-scroll), removes stale overrides, and configures drag-to-copy,
    /// wheel scrolling, and escape-time.
    pub fn install_mouse_bindings(&self, session_name: &str) -> Result<(), MuxError> {
        // Disable tmux mouse mode to allow terminal-level text selection with auto-scroll.
        //
        // Trade-off: We prioritize auto-scroll selection over click-to-select-pane.
        // Users can navigate with F1 (dashboard), F2 (agent), Ctrl+b arrow keys.
        self.run_tmux_command(&["set-option", "-g", "mouse", "off"])?;

        // Remove stale overrides from previous runs that broke drag-to-select.
        for key in &["MouseDown1Pane", "DoubleClick1Pane", "TripleClick1Pane"] {
            if let Err(e) = self.run_tmux_command(&["unbind-key", "-T", "root", key]) {
                warn!("tmux unbind-key failed for {key}: {e}");
            }
        }

        // MouseDragEnd1Pane: copy selection and exit copy-mode immediately.
        // `copy-selection-and-cancel` copies to the paste buffer and exits
        // copy-mode. This prevents freezing agent pane output.
        for table in &["copy-mode", "copy-mode-vi"] {
            self.run_tmux_command(&[
                "bind-key",
                "-T",
                table,
                "MouseDragEnd1Pane",
                "send-keys",
                "-X",
                "copy-selection-and-cancel",
            ])?;
        }

        // WheelUpPane / WheelDownPane: scroll support for panes WITHOUT
        // application mouse tracking.
        self.run_tmux_command(&[
            "bind-key",
            "-T",
            "root",
            "WheelUpPane",
            "if-shell",
            "-F",
            "#{&&:#{alternate_on},#{?#{pane_dead},0,1}}",
            "send-keys C-Up",
            "if-shell -F '#{pane_in_mode}' 'send-keys -M' 'select-pane -t =; copy-mode -e; send-keys -M'",
        ])?;
        self.run_tmux_command(&[
            "bind-key",
            "-T",
            "root",
            "WheelDownPane",
            "if-shell",
            "-F",
            "#{&&:#{alternate_on},#{?#{pane_dead},0,1}}",
            "send-keys C-Down",
            "if-shell -F '#{pane_in_mode}' 'send-keys -M' 'select-pane -t =; copy-mode -e; send-keys -M'",
        ])?;

        // Reduce escape-time to prevent paste delays in agent panes.
        // Ref: https://github.com/tmux/tmux/wiki/FAQ#what-is-the-escape-time-option
        self.run_tmux_command(&["set-option", "-t", session_name, "escape-time", "10"])?;

        // Forward SSH_AUTH_SOCK to the session environment so agent panes can
        // perform SSH-authenticated git operations.
        if let Ok(sock) = std::env::var("SSH_AUTH_SOCK") {
            let _ = self.run_tmux_command(&[
                "set-environment",
                "-t",
                session_name,
                "SSH_AUTH_SOCK",
                &sock,
            ]);
        }

        Ok(())
    }

    // ── tmux environment querying helpers ──────────────────────────

    /// Query the client terminal name from the *outer* tmux environment.
    ///
    /// Uses bare `tmux` (not `-L <socket>`) because we need to talk to
    /// whatever tmux server the user is currently attached to.
    pub fn client_termname(&self) -> Option<String> {
        std::env::var_os("TMUX")?;

        let output = Command::new("tmux")
            .args(["display-message", "-p", "#{client_termname}"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }

        let termname = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if termname.is_empty() {
            None
        } else {
            Some(termname)
        }
    }

    /// Query the tmux client version (e.g. "3.4").
    pub fn client_version(&self) -> Option<String> {
        let output = Command::new("tmux").arg("-V").output().ok()?;
        if !output.status.success() {
            return None;
        }
        let rendered = String::from_utf8_lossy(&output.stdout);
        let version = rendered.split_whitespace().nth(1)?.trim();
        if version.is_empty() {
            None
        } else {
            Some(version.to_string())
        }
    }

    /// Query the tmux server version by targeting a specific session/window.
    pub fn server_version(&self, target: &str) -> Option<String> {
        let output = self
            .run_tmux_command(&["display-message", "-p", "-t", target, "#{version}"])
            .ok()?;
        let version = output.trim().to_string();
        if version.is_empty() {
            None
        } else {
            Some(version)
        }
    }

    /// Query the tmux server PID by targeting a specific session/window.
    fn server_pid(&self, target: &str) -> Option<u32> {
        let output =
            self.run_tmux_command(&["display-message", "-p", "-t", target, "#{pid}"]).ok()?;
        output.trim().parse::<u32>().ok()
    }

    /// Resolve the tmux server's executable path via /proc on Linux.
    fn server_executable(&self, target: &str) -> Option<std::path::PathBuf> {
        #[cfg(target_os = "linux")]
        {
            let pid = self.server_pid(target)?;
            let exe_link = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
            // When the executable has been removed on disk, Linux appends " (deleted)".
            let exe_rendered = exe_link.to_string_lossy();
            let cleaned = exe_rendered.strip_suffix(" (deleted)").unwrap_or(&exe_rendered);
            let cleaned = cleaned.trim();
            if cleaned.is_empty() {
                None
            } else {
                Some(std::path::PathBuf::from(cleaned))
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = target;
            None
        }
    }
}

/// Escape `#` as `##` for tmux bind-key commands.
///
/// `bind-key` eagerly expands tmux formats in command strings. We must
/// escape `#` so formats survive bind installation and are evaluated at
/// keypress time instead of being frozen to install-time values.
fn escape_tmux_formats_for_binding(cmd: &str) -> String {
    cmd.replace('#', "##")
}

impl Multiplexer for TmuxMultiplexer {
    fn id(&self) -> &'static str {
        "tmux"
    }

    #[instrument(skip(self), fields(component = "ah_mux", operation = "is_available"))]
    fn is_available(&self) -> bool {
        let available = std::process::Command::new("tmux")
            .arg("-V")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        debug!(available = %available, "tmux availability check completed");
        available
    }

    fn version(&self) -> Option<String> {
        // Run tmux -V to get version
        // Output is like "tmux 3.5a" or "tmux 3.4"
        std::process::Command::new("tmux").arg("-V").output().ok().and_then(|output| {
            if output.status.success() {
                let version_str = String::from_utf8_lossy(&output.stdout);
                // Extract version number after "tmux "
                Some(version_str.trim().trim_start_matches("tmux ").to_string())
            } else {
                None
            }
        })
    }

    #[instrument(skip(self), fields(component = "ah_mux", operation = "open_window", session = %self.session_name, title = ?opts.title, focus = %opts.focus))]
    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        info!("Opening new tmux window");

        // Ensure session exists first
        self.ensure_session()?;

        // Use -a to insert after the target window rather than at its index.
        // Without -a, some tmux versions resolve `-t session_name` to the
        // session's current window and attempt to create the new window at the
        // *same* index, which fails with "index N in use" when the session was
        // just created by ensure_session() (since new-session already occupies
        // index 0).  The -a flag guarantees the window is placed at the next
        // available index after the target, which works across all tmux
        // versions.  See: https://man.openbsd.org/tmux.1#new-window
        let mut args = vec!["new-window".to_string(), "-a".to_string(), "-P".to_string()];
        if !opts.focus {
            args.push("-d".to_string());
        }

        // Add title if specified
        if let Some(title) = opts.title {
            args.extend_from_slice(&["-n".to_string(), title.to_string()]);
        }

        // Add working directory if specified
        if let Some(cwd) = opts.cwd {
            args.extend_from_slice(&["-c".to_string(), cwd.to_string_lossy().to_string()]);
        }

        // Add environment variables if specified (using tmux's -e flag)
        // Format: -e "VAR=value" for each variable
        if let Some(env_vars) = opts.env {
            for (key, value) in env_vars.iter() {
                args.push("-e".to_string());
                args.push(format!("{}={}", key, value));
            }
        }

        // Target the session explicitly (trailing ":" avoids pinning a window index).
        args.extend_from_slice(&["-t".to_string(), format!("{}:", self.session_name)]);

        if let Some(init_cmd) = opts.init_command {
            // Wrap command to set remain-on-exit so we can see errors if the process fails.
            // The window will show "Pane is dead" with the exit status if the command fails.
            // Use a shell wrapper to set the option after the pane is created.
            let wrapped_cmd = format!("tmux set-option -p remain-on-exit on; {}", init_cmd);
            args.push(wrapped_cmd);
        }

        // Convert to slice of &str for the command
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        // Run the command and capture output
        debug!(args = ?redact_tmux_args(&args_str), "Running tmux new-window command");
        let output = self.run_tmux_command(&args_str)?;

        // new-window -P returns session:window.pane, but we need session:window as WindowId
        let pane_id = output.trim();
        let window_id = if let Some(dot_pos) = pane_id.rfind('.') {
            pane_id[..dot_pos].to_string()
        } else {
            pane_id.to_string()
        };

        debug!(window_id = %window_id, pane_id = %pane_id, "tmux window created");

        // Focus the window if requested (best-effort when detached).
        if opts.focus {
            if let Err(err) = self.focus_window(&window_id) {
                warn!(
                    window_id = %window_id,
                    error = %err,
                    "Failed to focus tmux window"
                );
            }
        }

        info!(window_id = %window_id, "tmux window opened successfully");
        Ok(window_id)
    }

    #[instrument(skip(self, opts), fields(component = "ah_mux", operation = "split_pane", session = %self.session_name, direction = ?dir, percent = ?percent, has_initial_cmd = %initial_cmd.is_some()))]
    fn split_pane(
        &self,
        window: Option<&WindowId>,
        target: Option<&PaneId>,
        dir: SplitDirection,
        percent: Option<u8>,
        opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        info!("Splitting tmux pane");

        let mut args = vec!["split-window".to_string(), "-P".to_string()];

        // Add direction
        match dir {
            SplitDirection::Horizontal => args.push("-v".to_string()),
            SplitDirection::Vertical => args.push("-h".to_string()),
            SplitDirection::Auto => args.push("-h".to_string()), // Fall back to horizontal split for now
        }

        // Add size percentage if specified
        if let Some(p) = percent {
            args.extend_from_slice(&["-p".to_string(), p.to_string()]);
        }

        // Add working directory if specified
        if let Some(cwd) = opts.cwd {
            args.extend_from_slice(&["-c".to_string(), cwd.to_string_lossy().to_string()]);
        }

        // Add environment variables if specified (using tmux's -e flag)
        // Format: -e "VAR=value" for each variable
        if let Some(env_vars) = opts.env {
            for (key, value) in env_vars.iter() {
                args.push("-e".to_string());
                args.push(format!("{}={}", key, value));
            }
        }

        // Target the specific pane or window (or current window if None)
        if let Some(target_spec) = target {
            args.extend_from_slice(&["-t".to_string(), target_spec.clone()]);
        } else if let Some(window_id) = window {
            args.extend_from_slice(&["-t".to_string(), window_id.clone()]);
        }
        // If both target and window are None, tmux will operate on the current window

        // Add initial command if specified
        if let Some(cmd) = initial_cmd {
            // Wrap command to set remain-on-exit so we can see errors if the process fails.
            // The window will show "Pane is dead" with the exit status if the command fails.
            let wrapped_cmd = format!("tmux set-option -p remain-on-exit on; {}", cmd);
            args.push(wrapped_cmd);
        }

        // Convert to slice of &str for the command
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        // Run the command and capture the new pane ID
        debug!(args = ?redact_tmux_args(&args_str), "Running tmux split-window command");
        let output = self.run_tmux_command(&args_str)?;
        let pane_id = output.trim().to_string();

        info!(pane_id = %pane_id, "tmux pane split successfully");
        Ok(pane_id)
    }

    fn run_command(
        &self,
        pane: &PaneId,
        cmd: &str,
        _opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        // Send the command followed by Enter (C-m)
        self.run_tmux_command(&["send-keys", "-t", pane, cmd, "C-m"])?;
        Ok(())
    }

    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        // Send literal text to the pane
        self.run_tmux_command(&["send-keys", "-t", pane, text])?;
        Ok(())
    }

    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
        self.run_tmux_command(&["select-window", "-t", window])?;
        Ok(())
    }

    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        self.run_tmux_command(&["select-pane", "-t", pane])?;
        Ok(())
    }

    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        // List all windows in the specific session with format: session:window_index:window_name
        let output =
            self.run_tmux_command(&["list-windows", "-t", &self.session_name, "-F", "#S:#I:#W"])?;

        let mut windows = Vec::new();
        for line in output.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 3 {
                let session_name = parts[0];
                let window_index = parts[1];
                let window_name = parts[2];

                // Filter by title substring if provided
                if let Some(substr) = title_substr {
                    if !window_name.contains(substr) {
                        continue;
                    }
                }

                // Only include windows from our session
                if session_name == self.session_name {
                    windows.push(format!("{}:{}", session_name, window_index));
                }
            }
        }

        Ok(windows)
    }

    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        // TMUX_PANE contains the current pane ID in format: %<pane_index>
        // But we need it in session:window.pane format
        if let Ok(_pane_index) = std::env::var("TMUX_PANE") {
            // Get current window information
            let output = self.run_tmux_command(&[
                "display-message",
                "-p",
                "#{session_name}:#{window_index}.#{pane_index}",
            ])?;
            let current_pane = output.trim().to_string();
            Ok(Some(current_pane))
        } else {
            Ok(None)
        }
    }

    fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
        // Get current window in session:window format
        let output =
            self.run_tmux_command(&["display-message", "-p", "#{session_name}:#{window_index}"])?;
        let current_window = output.trim().to_string();
        Ok(Some(current_window))
    }

    /// Start a tmux session or attach to an existing one.
    ///
    /// The method handles three distinct scenarios:
    ///
    /// 1. **Already inside a tmux session** – detected via `$TMUX`.  The
    ///    passed `command` is executed directly in the current session and
    ///    the call returns immediately without creating a new session or
    ///    re-attaching.
    /// 2. **Not inside tmux, but the session exists** – attaches the current
    ///    terminal to the existing session (blocks until detach).
    /// 3. **Session does not exist** – creates a new detached session,
    ///    optionally runs `command` in its initial window, then attaches.
    #[instrument(skip(self, opts), fields(
        component = "ah_mux",
        operation = "start_session",
        session_name = %session_name,
        has_command = %command.is_some(),
    ))]
    fn start_session(
        &self,
        session_name: &str,
        command: Option<&str>,
        opts: &WindowOptions,
    ) -> Result<(), MuxError> {
        info!("Starting tmux session");

        // ── Case 1: already inside a tmux session ───────────────────
        // When $TMUX is set we are running inside a tmux session.
        // In this case, run the command directly in the current session
        // rather than attempting to create a new session or attach.
        if std::env::var("TMUX").is_ok() {
            info!("Already inside a tmux session – running command directly");

            if let Some(cmd) = command {
                debug!(command = %cmd, session = %session_name, "Sending command to target session");
                // Use an explicit `-t` target so the keys reach the intended
                // session even when this process is not a direct tmux client
                // (e.g. a child process that inherited $TMUX).  Without `-t`,
                // tmux picks the most-recently-active pane which may belong to
                // a different session.
                //
                // If the target session does not exist (we are inside a
                // *different* tmux session), sending will fail.  That is not
                // fatal – the caller's primary intent is "ensure I'm inside
                // tmux", which is already satisfied, so we log and move on.
                match self.run_tmux_command(&["send-keys", "-t", session_name, cmd, "C-m"]) {
                    Ok(_) => {}
                    Err(e) => {
                        warn!(
                            error = %e,
                            session = %session_name,
                            "Could not send command to target session \
                             (session may not exist); ignoring because we \
                             are already inside a tmux session"
                        );
                    }
                }
            }

            return Ok(());
        }

        // Best-effort cleanup for dead/stale sockets left by crashed servers.
        // This path is used by normal dashboard startup, unlike TestMultiplexer::start_session.
        Self::cleanup_stale_tmux_sockets();

        // ── Check whether the target session already exists ─────────
        let has_session = {
            let mut cmd = Command::new("tmux");
            cmd.args(["-L", &self.socket]);
            cmd.args(["has-session", "-t", session_name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };

        // ── Case 3: session does not exist – create it ──────────────
        if !has_session {
            info!("Session does not exist – creating new detached session");

            // Build the `new-session` command.
            let args = build_new_session_args(session_name, opts.cwd, opts.env);
            let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            let create_result = self.run_tmux_command(&args_str);
            if let Err(error) = create_result {
                if command_failed_indicates_stale_socket(&error) {
                    warn!(
                        socket = %self.socket,
                        error = %error,
                        "Detected stale tmux socket while creating session; cleaning up and retrying once"
                    );
                    Self::cleanup_stale_tmux_sockets();
                    self.run_tmux_command(&args_str)?;
                } else {
                    return Err(error);
                }
            }

            // If an initial command was provided, send it to the session's
            // first window via send-keys so the session shell runs it.
            if let Some(cmd) = command {
                debug!(command = %cmd, "Sending initial command to session");
                self.run_tmux_command(&["send-keys", "-t", session_name, cmd, "C-m"])?;
            }
        } else {
            // ── Case 2: session exists – just attach ────────────────
            info!("Session already exists – will attach");
        }

        // Attach to the session.  We use `Command::status()` which inherits
        // the current process's stdin/stdout/stderr, giving the user full
        // interactive control of the tmux session.
        let mut attach_cmd = Command::new("tmux");
        attach_cmd.args(["-L", &self.socket]);
        attach_cmd.args(["attach-session", "-t", session_name]);

        info!("Attaching to tmux session (blocking until detach)");
        let status = attach_cmd.status().map_err(MuxError::Io)?;

        if !status.success() {
            error!("tmux attach-session exited with non-zero status");
            return Err(MuxError::CommandFailed(format!(
                "tmux attach-session -t {} failed",
                session_name
            )));
        }

        info!("Detached from tmux session");
        Ok(())
    }

    fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        // The window parameter might be a pane ID (session:window.pane), extract just the window part
        let window_target = if window.contains('.') {
            // It's a pane ID like session:window.pane, extract session:window
            let parts: Vec<&str> = window.split('.').collect();
            if parts.len() >= 2 {
                format!("{}:{}", parts[0], parts[1])
            } else {
                window.clone()
            }
        } else {
            window.clone()
        };

        // List panes in the specified window with format: full pane identifier
        let output = self.run_tmux_command(&[
            "list-panes",
            "-t",
            &window_target,
            "-F",
            "#{session_name}:#{window_index}.#{pane_index}",
        ])?;

        let mut panes = Vec::new();
        for line in output.lines() {
            let pane_id = line.trim();
            if !pane_id.is_empty() && pane_id.contains(':') {
                panes.push(pane_id.to_string());
            }
        }

        Ok(panes)
    }

    // ── Window lifecycle ────────────────────────────────────────────

    fn rename_window(&self, window: &WindowId, name: &str) -> Result<(), MuxError> {
        self.run_tmux_command(&["rename-window", "-t", window, name])?;
        Ok(())
    }

    fn kill_window(&self, window: &WindowId) -> Result<(), MuxError> {
        self.run_tmux_command(&["kill-window", "-t", window])?;
        Ok(())
    }

    // ── Session lifecycle ───────────────────────────────────────────

    fn kill_session(&self, session_name: &str) -> Result<(), MuxError> {
        self.run_tmux_command(&["kill-session", "-t", session_name])?;
        Ok(())
    }

    fn list_sessions(&self) -> Result<Vec<SessionInfo>, MuxError> {
        let output = self.run_tmux_command(&["list-sessions", "-F", "#S"])?;
        Ok(output
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| SessionInfo {
                name: l.trim().to_string(),
            })
            .collect())
    }

    // ── Pane metadata ───────────────────────────────────────────────

    fn set_pane_title(&self, pane: &PaneId, title: &str) -> Result<(), MuxError> {
        self.run_tmux_command(&["select-pane", "-t", pane, "-T", title])?;
        Ok(())
    }

    fn set_pane_metadata(&self, pane: &PaneId, key: &str, value: &str) -> Result<(), MuxError> {
        // tmux user options are prefixed with `@`.
        let option_name = if key.starts_with('@') {
            key.to_string()
        } else {
            format!("@{key}")
        };
        self.run_tmux_command(&["set-option", "-p", "-t", pane, &option_name, value])?;
        Ok(())
    }

    fn list_panes_detailed(
        &self,
        metadata_keys: &[&str],
    ) -> Result<Vec<(WindowInfo, Vec<PaneInfo>)>, MuxError> {
        // Build a dynamic format string that includes the requested metadata keys.
        // Base fields: session, window_index, window_name, pane_id, pane_title, pane_start_command
        // Each metadata key is queried as #{@key}.
        let mut format_parts = vec![
            "#S".to_string(),                    // 0: session name
            "#{window_index}".to_string(),       // 1: window index
            "#W".to_string(),                    // 2: window name
            "#{pane_id}".to_string(),            // 3: pane id
            "#{pane_title}".to_string(),         // 4: pane title
            "#{pane_start_command}".to_string(), // 5: pane start command
        ];
        for key in metadata_keys {
            let at_key = if key.starts_with('@') {
                format!("#{{{key}}}")
            } else {
                format!("#{{@{key}}}")
            };
            format_parts.push(at_key);
        }
        let format_str = format_parts.join("\t");

        let output = self.run_tmux_command(&["list-panes", "-a", "-F", &format_str])?;

        // Group panes by (session, window_index) → (WindowInfo, Vec<PaneInfo>).
        // We use a Vec to preserve the tmux output order.
        let mut window_order: Vec<String> = Vec::new();
        let mut window_map: std::collections::HashMap<String, (WindowInfo, Vec<PaneInfo>)> =
            std::collections::HashMap::new();

        for line in output.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 6 {
                continue;
            }
            let session_name = parts[0].to_string();
            let window_index = parts[1].to_string();
            let window_name = parts[2].to_string();
            let pane_id = parts[3].to_string();
            let pane_title = parts[4].to_string();
            let start_command = parts[5].to_string();

            let mut metadata = std::collections::HashMap::new();
            for (i, key) in metadata_keys.iter().enumerate() {
                if let Some(val) = parts.get(6 + i) {
                    if !val.is_empty() {
                        metadata.insert(key.to_string(), val.to_string());
                    }
                }
            }

            let window_id = format!("{session_name}:{window_index}");
            if !window_map.contains_key(&window_id) {
                window_order.push(window_id.clone());
                window_map.insert(
                    window_id.clone(),
                    (
                        WindowInfo {
                            window_id: window_id.clone(),
                            name: window_name.clone(),
                            session_name: session_name.clone(),
                        },
                        Vec::new(),
                    ),
                );
            }
            window_map
                .get_mut(&window_id)
                .expect("window_id was just inserted")
                .1
                .push(PaneInfo {
                    pane_id,
                    title: pane_title,
                    start_command,
                    metadata,
                });
        }

        Ok(window_order.into_iter().filter_map(|id| window_map.remove(&id)).collect())
    }

    // ── Options ─────────────────────────────────────────────────────

    fn set_pane_option(&self, pane: &PaneId, option: &str, value: &str) -> Result<(), MuxError> {
        self.run_tmux_command(&["set-option", "-p", "-t", pane, option, value])?;
        Ok(())
    }

    fn set_window_option(
        &self,
        window: &WindowId,
        option: &str,
        value: &str,
    ) -> Result<(), MuxError> {
        self.run_tmux_command(&["set-window-option", "-t", window, option, value])?;
        Ok(())
    }

    fn set_session_option(&self, session: &str, option: &str, value: &str) -> Result<(), MuxError> {
        self.run_tmux_command(&["set-option", "-t", session, option, value])?;
        Ok(())
    }

    fn set_global_option(&self, option: &str, value: &str) -> Result<(), MuxError> {
        self.run_tmux_command(&["set-option", "-g", option, value])?;
        Ok(())
    }

    fn get_option(&self, option: &str) -> Result<String, MuxError> {
        self.run_tmux_command(&["show-options", "-v", option])
    }

    // ── Navigation / zoom ───────────────────────────────────────────

    fn switch_client(&self, target: &str) -> Result<(), MuxError> {
        self.run_tmux_command(&["switch-client", "-t", target])?;
        Ok(())
    }

    fn display_message(&self, format: &str) -> Result<String, MuxError> {
        self.run_tmux_command(&["display-message", "-p", format])
    }

    fn is_pane_zoomed(&self, pane: &PaneId) -> Result<bool, MuxError> {
        let output =
            self.run_tmux_command(&["display-message", "-t", pane, "-p", "#{window_zoomed_flag}"])?;
        match output.trim() {
            "1" => Ok(true),
            _ => Ok(false),
        }
    }

    fn toggle_pane_zoom(&self, pane: &PaneId) -> Result<(), MuxError> {
        self.run_tmux_command(&["resize-pane", "-Z", "-t", pane])?;
        Ok(())
    }

    // ── Command wrapping ────────────────────────────────────────────

    fn wrap_command(&self, command: &str) -> String {
        // Some terminal UIs rely on background-colour erase (BCE) semantics.
        // tmux defaults panes to TERM=tmux-256color which does not advertise BCE.
        // Wrap the command so the agent process sees a BCE-friendly TERM.
        const BCE_TERM: &str = "screen-256color-bce";
        if terminfo_entry_exists(BCE_TERM) {
            format!("env TERM={BCE_TERM} {command}")
        } else {
            command.to_string()
        }
    }

    // ── Session lifecycle trait implementations ────────────────────

    fn prepare_session(
        &self,
        _session_name: &str,
        _opts: &SessionSetupOptions,
    ) -> Result<SessionSetupResult, MuxError> {
        // Pre-attach truecolor configuration so the first client that attaches
        // already has RGB enabled for common terminal types.
        self.install_truecolor_pre_attach();

        Ok(SessionSetupResult::default())
    }

    fn attach_or_switch_session(
        &self,
        session_name: &str,
        dashboard_target: &str,
    ) -> Result<AttachOutcome, MuxError> {
        use std::fs::{File, OpenOptions};
        use std::io::IsTerminal;
        use std::process::Stdio;

        // Install runtime bindings before attaching so the user immediately
        // has F1, mouse, and truecolor support when the session opens.
        if let Err(e) = self.install_truecolor_support() {
            warn!("Failed to enable tmux truecolor support: {e}");
        }
        if let Err(e) = self.install_dashboard_shortcut(session_name, dashboard_target) {
            warn!("Failed to install tmux dashboard shortcut: {e}");
        }
        if let Err(e) = self.install_mouse_bindings(session_name) {
            warn!("Failed to install tmux mouse navigation bindings: {e}");
        }

        // ── TTY detection ──────────────────────────────────────────
        let stdin_tty = std::io::stdin().is_terminal();
        let stdout_tty = std::io::stdout().is_terminal();
        let tty_path = std::env::var("SSH_TTY").ok().filter(|val| !val.is_empty());
        let tty = OpenOptions::new().read(true).write(true).open("/dev/tty").ok();
        let tty_available = tty.as_ref().is_some_and(|t| t.is_terminal());
        let has_any_tty = stdin_tty || stdout_tty || tty_available || tty_path.is_some();

        if !has_any_tty {
            let msg = format!(
                "tmux auto-attach skipped: no usable TTY available. \
                 Run: tmux -L {} attach-session -t {}",
                self.socket, dashboard_target
            );
            info!("{msg}");
            return Ok(AttachOutcome::Skipped(msg));
        }

        // ── TTY target selection ───────────────────────────────────
        #[derive(Clone, Debug)]
        enum TtyTarget {
            Inherit,
            DevTty,
            Path(String),
        }

        let open_tty_fn = |path: &str| -> Result<File, MuxError> {
            OpenOptions::new().read(true).write(true).open(path).map_err(MuxError::Io)
        };

        let inside_tmux = std::env::var_os("TMUX").is_some();
        let tmux_action = if inside_tmux {
            "switch-client"
        } else {
            "attach-session"
        };

        let run_tmux_with_bin = |tmux_bin: &std::ffi::OsStr,
                                 target: TtyTarget,
                                 set_ctty: bool,
                                 socket: &str,
                                 tmux_action: &str,
                                 dashboard_target: &str|
         -> Result<std::process::Output, MuxError> {
            let mut cmd = std::process::Command::new(tmux_bin);
            cmd.args(["-L", socket, tmux_action, "-t", dashboard_target]);
            match target {
                TtyTarget::Inherit => {
                    cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit());
                }
                TtyTarget::DevTty => {
                    let tty = open_tty_fn("/dev/tty")?;
                    let stdin = tty.try_clone().map_err(MuxError::Io)?;
                    let stdout = tty.try_clone().map_err(MuxError::Io)?;
                    cmd.stdin(Stdio::from(stdin)).stdout(Stdio::from(stdout));
                }
                TtyTarget::Path(ref path) => {
                    let tty = open_tty_fn(path)?;
                    let stdin = tty.try_clone().map_err(MuxError::Io)?;
                    let stdout = tty.try_clone().map_err(MuxError::Io)?;
                    cmd.stdin(Stdio::from(stdin)).stdout(Stdio::from(stdout));
                }
            }
            if set_ctty {
                #[cfg(unix)]
                unsafe {
                    use std::os::unix::process::CommandExt;
                    cmd.pre_exec(|| {
                        let sid = libc::setsid();
                        if sid == -1 {
                            let err = std::io::Error::last_os_error();
                            if err.raw_os_error() != Some(libc::EPERM) {
                                return Err(err);
                            }
                        }
                        if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) == -1 {
                            let err = std::io::Error::last_os_error();
                            if err.raw_os_error() != Some(libc::EPERM) {
                                return Err(err);
                            }
                        }
                        Ok(())
                    });
                }
            }
            let output = cmd
                .stderr(Stdio::piped())
                .spawn()
                .map_err(MuxError::Io)?
                .wait_with_output()
                .map_err(MuxError::Io)?;
            Ok(output)
        };

        let socket = self.socket.as_str();
        let run_tmux =
            |target: TtyTarget, set_ctty: bool| -> Result<std::process::Output, MuxError> {
                run_tmux_with_bin(
                    std::ffi::OsStr::new("tmux"),
                    target,
                    set_ctty,
                    socket,
                    tmux_action,
                    dashboard_target,
                )
            };

        let is_terminal_permission_error = |err: &MuxError| -> bool {
            if let MuxError::Io(io_err) = err {
                io_err.kind() == std::io::ErrorKind::PermissionDenied
                    || io_err.raw_os_error() == Some(libc::EPERM)
                    || io_err.raw_os_error() == Some(libc::ENOTTY)
            } else {
                false
            }
        };

        let (primary_tty_target, primary_set_ctty) = if stdin_tty && stdout_tty {
            (TtyTarget::Inherit, false)
        } else if tty_available {
            (TtyTarget::DevTty, false)
        } else if let Some(path) = tty_path.as_ref() {
            (TtyTarget::Path(path.clone()), true)
        } else {
            (TtyTarget::Inherit, false)
        };

        let output = run_tmux(primary_tty_target.clone(), primary_set_ctty);

        let output = match output {
            Ok(output) => output,
            Err(ref err) if is_terminal_permission_error(err) => {
                let msg = format!(
                    "tmux auto-attach skipped: terminal unavailable. \
                     Run: tmux attach-session -t {}",
                    dashboard_target
                );
                info!("{msg}");
                return Ok(AttachOutcome::Skipped(msg));
            }
            Err(err) => return Err(err),
        };

        if !output.status.success() {
            let mut stderr = String::from_utf8_lossy(&output.stderr).to_string();
            let mut terminal_error = stderr.contains("not a terminal")
                || stderr.contains("open terminal failed")
                || stderr.contains("missing or unsuitable terminal");

            if terminal_error {
                if let Some(path) = tty_path.as_ref() {
                    let fallback = run_tmux(TtyTarget::Path(path.clone()), true)?;
                    if fallback.status.success() {
                        return Ok(AttachOutcome::Attached);
                    }
                    stderr = String::from_utf8_lossy(&fallback.stderr).to_string();
                    terminal_error = stderr.contains("not a terminal")
                        || stderr.contains("open terminal failed")
                        || stderr.contains("missing or unsuitable terminal");
                } else if (stdin_tty && stdout_tty) && tty_available {
                    let fallback = run_tmux(TtyTarget::DevTty, false)?;
                    if fallback.status.success() {
                        return Ok(AttachOutcome::Attached);
                    }
                    stderr = String::from_utf8_lossy(&fallback.stderr).to_string();
                    terminal_error = stderr.contains("not a terminal")
                        || stderr.contains("open terminal failed")
                        || stderr.contains("missing or unsuitable terminal");
                }
            }

            // tmux client/server version mismatch can manifest as
            // `open terminal failed: not a terminal` when attaching to an old
            // tmux server after upgrading. Detect and retry with the server's binary.
            let mut _tmux_mismatch_hint: Option<String> = None;
            let mut _tmux_mismatch_attach_cmd: Option<String> = None;
            if terminal_error && stderr.contains("not a terminal") {
                let client_version = self.client_version();
                let server_version = self.server_version(dashboard_target);
                if let (Some(ref cv), Some(ref sv)) = (client_version, server_version) {
                    if cv != sv {
                        _tmux_mismatch_hint = Some(format!(
                            "Hint: tmux client/server versions differ (client {cv}, server {sv}). \
                             Either restart the tmux server (`tmux kill-server`) or attach using the server's tmux binary."
                        ));
                        if let Some(server_tmux) = self.server_executable(dashboard_target) {
                            let fallback = run_tmux_with_bin(
                                server_tmux.as_os_str(),
                                primary_tty_target.clone(),
                                primary_set_ctty,
                                socket,
                                tmux_action,
                                dashboard_target,
                            )?;
                            if fallback.status.success() {
                                return Ok(AttachOutcome::Attached);
                            }
                            stderr = String::from_utf8_lossy(&fallback.stderr).to_string();
                            terminal_error = stderr.contains("not a terminal")
                                || stderr.contains("open terminal failed")
                                || stderr.contains("missing or unsuitable terminal");
                            _tmux_mismatch_attach_cmd = Some(format!(
                                "{} {} -t {}",
                                server_tmux.display(),
                                tmux_action,
                                dashboard_target
                            ));
                        }
                    }
                }
            }

            if terminal_error {
                let hint = if stderr.contains("not a terminal") {
                    _tmux_mismatch_hint.as_deref().unwrap_or(
                        "Hint: reconnect with `ssh -tt -o RequestTTY=force` to ensure a \
                         controlling TTY is available for tmux.",
                    )
                } else if stderr.contains("missing or unsuitable terminal") {
                    "Hint: install terminfo for your terminal (e.g. Ghostty), or attach with \
                     `TERM=xterm-256color tmux attach-session -t <target>`."
                } else {
                    ""
                };
                let mut msg = format!("tmux auto-attach skipped: {}", stderr.trim());
                if !hint.is_empty() {
                    msg.push_str(&format!("\n{hint}"));
                }
                if let Some(cmd) = _tmux_mismatch_attach_cmd.as_deref() {
                    msg.push_str(&format!("\nRun: {cmd}"));
                } else {
                    msg.push_str(&format!(
                        "\nRun: tmux attach-session -t {}",
                        dashboard_target
                    ));
                }
                info!("{msg}");
                return Ok(AttachOutcome::Skipped(msg));
            }

            return Err(MuxError::CommandFailed(format!(
                "tmux attach failed with status: {} ({})",
                output.status,
                stderr.trim()
            )));
        }

        Ok(AttachOutcome::Attached)
    }

    fn install_runtime_bindings(
        &self,
        session_name: &str,
        dashboard_target: &str,
    ) -> Result<(), MuxError> {
        // Explicitly name the dashboard window so it appears as "ah-dashboard"
        // in the tmux status bar.
        let _ = self.run_tmux_command(&["rename-window", "-t", dashboard_target, "ah-dashboard"]);

        if let Err(e) = self.install_truecolor_support() {
            warn!("Failed to enable tmux truecolor support: {e}");
        }
        self.install_dashboard_shortcut(session_name, dashboard_target)?;
        self.install_mouse_bindings(session_name)?;

        Ok(())
    }
}

/// Check whether a terminfo database entry exists for the given terminal type.
///
/// Searches `TERMINFO`, `TERMINFO_DIRS` environment variables and common
/// fallback directories. Uses the ncurses subdirectory naming convention
/// (`<first-char>/<term>` for alphabetic names, `<hex>/<term>` otherwise).
///
/// Ref: <https://invisible-island.net/ncurses/man/terminfo.5.html>
pub fn terminfo_entry_exists(term: &str) -> bool {
    let Some(first_byte) = term.as_bytes().first().copied() else {
        return false;
    };

    let subdir = if first_byte.is_ascii_alphabetic() {
        String::from_utf8_lossy(&[first_byte]).to_string()
    } else {
        format!("{first_byte:02x}")
    };

    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("TERMINFO") {
        if !dir.is_empty() {
            dirs.push(std::path::PathBuf::from(dir));
        }
    }
    if let Some(dirs_var) = std::env::var_os("TERMINFO_DIRS") {
        for dir in dirs_var.to_string_lossy().split(':') {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                dirs.push(std::path::PathBuf::from(trimmed));
            }
        }
    }

    // Common fallbacks (TERMINFO_DIRS isn't always set, and TERMINFO may be unset).
    dirs.push(std::path::PathBuf::from("/etc/terminfo"));
    dirs.push(std::path::PathBuf::from("/usr/share/terminfo"));
    dirs.push(std::path::PathBuf::from("/lib/terminfo"));
    dirs.push(std::path::PathBuf::from("/usr/lib/terminfo"));

    dirs.into_iter().any(|dir| dir.join(&subdir).join(term).exists())
}

impl TestMultiplexer for TmuxMultiplexer {
    fn start_session(name: &str) -> Option<(String, Vec<(String, String)>)> {
        use std::process::Command;
        use std::thread;
        use std::time::Duration;

        // Check if tmux is available
        let version_check = Command::new("tmux").arg("-V").output().ok()?;
        if !version_check.status.success() {
            return None;
        }

        // Clean up any stale tmux sockets before starting
        // This is critical for CI environments where previous test runs may have left
        // stale sockets that prevent new tmux servers from starting
        Self::cleanup_stale_tmux_sockets();

        // Use a unique socket name for this test session to ensure complete isolation.
        // This prevents conflicts with user's existing tmux sessions.
        // IMPORTANT: We must compute the socket name BEFORE any kill-session call
        // so we target the isolated test server, never the user's default tmux server.
        let socket_name = format!("test-{}", name);

        // Kill any existing session with this name on the TEST socket only.
        // Using -L ensures we never accidentally kill sessions on the default server.
        let _ = Command::new("tmux")
            .args(["-L", &socket_name, "kill-session", "-t", name])
            .output();

        // Give it a moment to clean up
        thread::sleep(Duration::from_millis(100));

        // Create a new detached session using a custom socket
        let create_output = Command::new("tmux")
            .args(["-L", &socket_name, "new-session", "-d", "-s", name])
            .output()
            .ok()?;

        if !create_output.status.success() {
            let stderr = String::from_utf8_lossy(&create_output.stderr);
            error!(
                stderr = %stderr,
                "Failed to create tmux session - this may indicate a stale socket issue"
            );
            return None;
        }

        // Give it a moment to start
        thread::sleep(Duration::from_millis(200));

        // Verify the session exists (using the same socket)
        let verify_output = Command::new("tmux")
            .args(["-L", &socket_name, "has-session", "-t", name])
            .output()
            .ok()?;

        if verify_output.status.success() {
            // Return the socket name as an environment variable
            // The multiplexer will need to use this socket to connect to the test session
            // We use TMUX_TEST_SOCKET as a custom env var for test sessions
            let env_vars = vec![
                ("TMUX_TEST_SOCKET".to_string(), socket_name.clone()),
                ("TMUX_TEST_SESSION".to_string(), name.to_string()),
            ];
            Some((name.to_string(), env_vars))
        } else {
            None
        }
    }

    fn stop_session(session_id: &str) {
        use std::process::Command;

        // Determine the socket name: prefer TMUX_TEST_SOCKET env var (set by
        // start_session), fall back to the convention "test-<session_id>".
        // IMPORTANT: We NEVER target the default tmux server — only isolated
        // test sockets. Falling back to the default server could accidentally
        // kill user sessions running in the dashboard.
        let socket_name =
            std::env::var("TMUX_TEST_SOCKET").unwrap_or_else(|_| format!("test-{}", session_id));

        let _ = Command::new("tmux")
            .args(["-L", &socket_name, "kill-session", "-t", session_id])
            .output();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ci_skip_tracker::skip_in_ci;
    use std::ffi::{OsStr, OsString};
    use std::io::Write;

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("ah_mux_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let file = std::fs::File::create(&dir).expect("create log file");

            Self { file, path: dir }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    /// Restores an environment variable to its previous value on drop.
    struct EnvVarGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: impl AsRef<OsStr>) -> Self {
            let previous = std::env::var_os(key);
            #[allow(clippy::disallowed_methods)]
            {
                std::env::set_var(key, value.as_ref());
            }
            Self { key, previous }
        }

        fn unset(key: &'static str) -> Self {
            let previous = std::env::var_os(key);
            #[allow(clippy::disallowed_methods)]
            {
                std::env::remove_var(key);
            }
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            #[allow(clippy::disallowed_methods)]
            match &self.previous {
                Some(val) => std::env::set_var(self.key, val),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// DS-156: TestMultiplexer never touches the default tmux server.
    ///
    /// `start_session` and `stop_session` must always use `-L <test_socket>`
    /// isolation so they never accidentally create/kill sessions on the
    /// user's default tmux server. This test verifies the invariant by
    /// running a start→stop cycle and checking that all tmux commands
    /// target an isolated test socket (never the bare default socket).
    #[test]
    fn test_multiplexer_never_contacts_default_server() {
        use std::process::Command;
        let mut log = TestLog::new("test_multiplexer_never_contacts_default_server");

        let test_name = "ds156-isolation-test";

        // start_session() should create a session on an isolated socket.
        let result = <TmuxMultiplexer as ah_mux_core::TestMultiplexer>::start_session(test_name);
        let _ = writeln!(log.file, "start_session result: {:?}", result);

        if let Some((session_id, env_vars)) = &result {
            // Verify TMUX_TEST_SOCKET is set and follows the "test-<name>" convention.
            let socket_var =
                env_vars.iter().find(|(k, _v)| k == "TMUX_TEST_SOCKET").map(|(_, v)| v.as_str());
            let _ = writeln!(log.file, "TMUX_TEST_SOCKET={:?}", socket_var);

            let expected_socket = format!("test-{}", test_name);
            assert_eq!(
                socket_var,
                Some(expected_socket.as_str()),
                "start_session must set TMUX_TEST_SOCKET to 'test-<name>'"
            );

            // Verify that the session exists on the test socket.
            let check = Command::new("tmux")
                .args(["-L", &expected_socket, "has-session", "-t", test_name])
                .output();
            let _ = writeln!(
                log.file,
                "has-session check: {:?}",
                check.as_ref().map(|o| o.status)
            );
            assert!(
                check.map(|o| o.status.success()).unwrap_or(false),
                "session must exist on the test socket"
            );

            // Verify session does NOT exist on the default socket (agent-harbor).
            let default_check = Command::new("tmux")
                .args(["-L", DEFAULT_TMUX_SOCKET, "has-session", "-t", test_name])
                .output();
            let _ = writeln!(
                log.file,
                "default socket check: {:?}",
                default_check.as_ref().map(|o| o.status)
            );
            assert!(
                default_check.map(|o| !o.status.success()).unwrap_or(true),
                "session must NOT exist on the default '{}' socket",
                DEFAULT_TMUX_SOCKET
            );

            // stop_session() should target the test socket.
            std::env::set_var("TMUX_TEST_SOCKET", &expected_socket);
            <TmuxMultiplexer as ah_mux_core::TestMultiplexer>::stop_session(session_id);
            std::env::remove_var("TMUX_TEST_SOCKET");

            // Verify session is gone after stop.
            let post_stop = Command::new("tmux")
                .args(["-L", &expected_socket, "has-session", "-t", test_name])
                .output();
            assert!(
                post_stop.map(|o| !o.status.success()).unwrap_or(true),
                "session must be killed on the test socket after stop_session"
            );
        } else {
            // tmux may not be available in CI — skip gracefully.
            let _ = writeln!(
                log.file,
                "SKIP: tmux not available, start_session returned None"
            );
        }
    }

    #[test]
    fn redact_tmux_args_redacts_env_values() {
        let mut log = TestLog::new("redact_tmux_args_redacts_env_values");
        let args = [
            "new-window",
            "-P",
            "-e",
            "OPENAI_API_KEY=sk-test-123",
            "-e",
            "PATH=/tmp/bin:/usr/bin",
            "-t",
            "ah:",
        ];

        let redacted = redact_tmux_args(&args);
        let _ = writeln!(log.file, "args: {args:?}");
        let _ = writeln!(log.file, "redacted: {redacted:?}");
        assert!(redacted.contains(&"-e".to_string()));
        assert!(redacted.contains(&"OPENAI_API_KEY=<redacted>".to_string()));
        assert!(redacted.contains(&"PATH=<redacted>".to_string()));
        assert!(!redacted.iter().any(|arg| arg.contains("sk-test-123")));
        assert!(!redacted.iter().any(|arg| arg.contains("/tmp/bin")));
    }

    #[test]
    fn build_new_session_args_includes_cwd_and_env_vars() {
        let mut log = TestLog::new("build_new_session_args_includes_cwd_and_env_vars");
        let env_vars = [("PATH", "/tmp/bin:/usr/bin"), ("HOME", "/tmp/home")];
        let args = build_new_session_args("ah-test", Some(Path::new("/tmp/work")), Some(&env_vars));
        let _ = writeln!(log.file, "args={args:?}");

        assert!(
            args.windows(2)
                .any(|window| window == ["-c".to_string(), "/tmp/work".to_string()]),
            "expected -c /tmp/work in args: {args:?}"
        );
        assert!(
            args.windows(2)
                .any(|window| window == ["-e".to_string(), "PATH=/tmp/bin:/usr/bin".to_string()]),
            "expected PATH env injection in args: {args:?}"
        );
        assert!(
            args.windows(2)
                .any(|window| window == ["-e".to_string(), "HOME=/tmp/home".to_string()]),
            "expected HOME env injection in args: {args:?}"
        );
    }

    /// When env vars exceed the inline limit, `build_new_session_args`
    /// must NOT include `-e` flags and instead produce a launcher script
    /// reference (last arg starts with `sh <temp_dir>/ah-env-`).
    #[test]
    fn build_new_session_args_uses_launcher_script_for_large_env() {
        let mut log = TestLog::new("build_new_session_args_uses_launcher_script_for_large_env");

        // Create a PATH value that far exceeds the inline limit.
        let long_path = (0..200)
            .map(|i| format!("/nix/store/xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx-pkg-{i}/bin"))
            .collect::<Vec<_>>()
            .join(":");
        let env_vars: Vec<(&str, &str)> = vec![("PATH", long_path.as_str()), ("HOME", "/tmp/home")];

        let _ = writeln!(log.file, "PATH length: {}", long_path.len());

        let args = build_new_session_args("ah-test", Some(Path::new("/tmp/work")), Some(&env_vars));
        let _ = writeln!(log.file, "args: {args:?}");

        // Must NOT contain any -e flags.
        assert!(
            !args.contains(&"-e".to_string()),
            "Large env vars must not be passed inline via -e; got args: {args:?}"
        );

        // Must contain a reference to a launcher script.
        // The script is created in the system temp directory, which may vary
        // (e.g., /tmp, /tmp/nix-shell.*/), so we check for the pattern dynamically.
        let temp_dir = std::env::temp_dir();
        let expected_prefix = format!("sh {}/ah-env-", temp_dir.display());
        let last_arg = args.last().expect("args must not be empty");
        assert!(
            last_arg.starts_with(&expected_prefix),
            "Last arg must reference a launcher script; got: {last_arg}, expected prefix: {expected_prefix}"
        );

        // Verify the launcher script was created and contains the env vars.
        let script_path = last_arg.strip_prefix("sh ").unwrap();
        let script_content =
            std::fs::read_to_string(script_path).expect("launcher script must exist");
        let _ = writeln!(log.file, "script:\n{script_content}");

        assert!(
            script_content.contains("export PATH="),
            "Launcher script must set PATH"
        );
        assert!(
            script_content.contains("export HOME="),
            "Launcher script must set HOME"
        );
        assert!(
            script_content.contains("exec "),
            "Launcher script must exec a shell"
        );

        // Clean up the temp script.
        let _ = std::fs::remove_file(script_path);
    }

    /// When env vars are small, `build_new_session_args` passes them inline.
    #[test]
    fn build_new_session_args_uses_inline_for_small_env() {
        let mut log = TestLog::new("build_new_session_args_uses_inline_for_small_env");

        let env_vars = [("PATH", "/usr/bin"), ("HOME", "/tmp")];
        let args = build_new_session_args("ah-test", Some(Path::new("/tmp/work")), Some(&env_vars));
        let _ = writeln!(log.file, "args: {args:?}");

        assert!(
            args.contains(&"-e".to_string()),
            "Small env vars must be passed inline via -e; got args: {args:?}"
        );
        // Must NOT contain a launcher script reference.
        // Check for the pattern dynamically using the actual temp directory.
        let temp_dir = std::env::temp_dir();
        let script_prefix = format!("sh {}/ah-env-", temp_dir.display());
        let has_script = args.iter().any(|a| a.starts_with(&script_prefix));
        assert!(
            !has_script,
            "Small env vars must not use a launcher script; got args: {args:?}"
        );
    }

    /// The launcher script properly escapes single quotes in values.
    #[test]
    fn env_launcher_script_escapes_single_quotes() {
        let mut log = TestLog::new("env_launcher_script_escapes_single_quotes");

        let env_vars: Vec<(&str, &str)> = vec![("MY_VAR", "it's a test")];
        let path = write_env_launcher_script(&env_vars).expect("script creation must succeed");
        let content = std::fs::read_to_string(&path).expect("script must be readable");
        let _ = writeln!(log.file, "script:\n{content}");

        // The value must be properly escaped for sh single-quoting.
        assert!(
            content.contains("export MY_VAR='it'\\''s a test'"),
            "Single quotes in values must be escaped; got:\n{content}"
        );

        let _ = std::fs::remove_file(&path);
    }

    /// Verifies that version() returns a valid version string when tmux is available.
    #[test]
    fn test_version_returns_value() {
        // Test that version() returns Some value when tmux is available
        // This is a simple sanity check that the function works
        let mux = TmuxMultiplexer::default();
        let version = mux.version();

        // If tmux is installed, we should get a version
        if Command::new("tmux").arg("-V").output().is_ok() {
            assert!(
                version.is_some(),
                "version() should return Some when tmux is available"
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
    use std::path::Path;
    use std::thread;
    use std::time::Duration;

    /// Verifies TmuxMultiplexer can be created with default session name.
    #[test]
    fn test_tmux_multiplexer_creation() {
        let tmux = TmuxMultiplexer::new().unwrap();
        assert_eq!(tmux.id(), "tmux");
        assert_eq!(tmux.session_name, "ah");
    }

    /// Verifies TmuxMultiplexer can be created with custom session name.
    #[test]
    fn test_tmux_with_custom_session() {
        let tmux = TmuxMultiplexer::with_session_name("custom-session".to_string());
        assert_eq!(tmux.session_name, "custom-session");
    }

    /// Verifies is_available() reports tmux availability correctly.
    #[test]
    fn test_tmux_availability() {
        let tmux = TmuxMultiplexer::new().unwrap();
        let _available = tmux.is_available();
    }

    /// Verifies ensure_session creates a new tmux session when none exists.
    #[test]
    fn test_session_ensure_creates_session() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-session-create".to_string());
        if tmux.is_available() {
            // Clean up any existing session first
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-session-create"]);

            // Verify session doesn't exist initially
            let result = tmux.run_tmux_command(&["has-session", "-t", "test-session-create"]);
            assert!(result.is_err()); // Should fail because session doesn't exist

            // Ensure session creates it
            tmux.ensure_session().unwrap();

            // Verify session now exists
            let result = tmux.run_tmux_command(&["has-session", "-t", "test-session-create"]);
            assert!(result.is_ok());

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-session-create"]);
        }
    }

    /// Verifies ensure_session is idempotent and does not create duplicates.
    #[test]
    fn test_session_ensure_idempotent() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-session-idempotent".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-session-idempotent"]);

            // Create session
            tmux.ensure_session().unwrap();

            // Call ensure_session again - should be idempotent
            tmux.ensure_session().unwrap();

            // Verify session still exists
            let result = tmux.run_tmux_command(&["has-session", "-t", "test-session-idempotent"]);
            assert!(result.is_ok());

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-session-idempotent"]);
        }
    }

    /// Verifies window creation with custom title and working directory.
    #[test]
    fn test_open_window_with_title_and_cwd() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-win-create-001".to_string());
        if tmux.is_available() {
            // Clean up any existing session
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-win-create-001"]);

            let opts = WindowOptions {
                env: None,
                title: Some("my-test-window-001"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let window_id = tmux.open_window(&opts).unwrap();
            assert_eq!(window_id, "test-win-create-001:1");

            // Verify window exists and has correct title
            let windows = tmux.list_windows(Some("my-test-window-001")).unwrap();
            assert_eq!(windows.len(), 1);
            assert_eq!(windows[0], "test-win-create-001:1");

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-win-create-001"]);
        }
    }

    /// Verifies window can be opened with focus enabled.
    #[test]
    fn test_open_window_focus() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-win-focus-002".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-win-focus-002"]);

            let opts = WindowOptions {
                env: None,
                title: Some("focus-test-002"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: true, // Should focus the window
                init_command: None,
            };

            let window_id = tmux.open_window(&opts).unwrap();

            // Instead of checking global state (which can be affected by other tests),
            // just verify that the window was created and focus operation succeeded
            let windows = tmux.list_windows(Some("focus-test-002")).unwrap();
            assert_eq!(windows.len(), 1);
            assert_eq!(windows[0], window_id);

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-win-focus-002"]);
        }
    }

    /// Verifies horizontal pane splitting creates two side-by-side panes.
    #[test]
    fn test_split_pane_horizontal() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-split-h-{}", timestamp);
        if TmuxMultiplexer::default().is_available() {
            // Start continuous tmux session for visual testing
            let _ = snapshot_testing::start_continuous_session(&session_name);

            // Give tmux a moment to fully initialize
            std::thread::sleep(Duration::from_millis(300));

            // Create tmux API that assumes session already exists
            let tmux = TmuxMultiplexer::with_existing_session(session_name.to_string());

            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("split-test-003"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let initial_pane = format!("{}.0", window_id);

            // Run command in initial pane
            tmux.run_command(
                &initial_pane,
                "echo 'Left pane content'",
                &CommandOptions::default(),
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: before split
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("before_split_horizontal", snapshot);
            }

            // Split horizontally
            let new_pane = tmux
                .split_pane(
                    Some(&window_id),
                    Some(&initial_pane),
                    SplitDirection::Horizontal,
                    Some(60), // 60% for left pane
                    &CommandOptions {
                        cwd: Some(Path::new("/tmp")),
                        env: None,
                    },
                    None,
                )
                .unwrap();

            // The exact window/pane numbering can vary depending on how tmux starts
            // Just verify it's a valid pane ID format
            assert!(new_pane.starts_with(&format!("{}:", session_name)));

            // Run command in new pane
            tmux.run_command(
                &new_pane,
                "echo 'Right pane content'",
                &CommandOptions::default(),
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: after split
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("after_split_horizontal", snapshot);
            }

            // Verify both panes exist
            let panes = tmux.list_panes(&window_id).unwrap();
            assert_eq!(panes.len(), 2);
            // Just verify the panes have the correct session prefix - exact numbering may vary
            assert!(panes.iter().all(|p| p.starts_with(&format!("{}:", session_name))));

            // Clean up
            let _ = snapshot_testing::stop_continuous_session_by_name(&session_name);
        }
    }

    /// Verifies vertical pane splitting creates two stacked panes.
    #[test]
    fn test_split_pane_vertical() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-split-v-004".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-split-v-004"]);

            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("split-v-test-004"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let initial_pane = format!("{}.0", window_id);

            // Split vertically
            let new_pane = tmux
                .split_pane(
                    Some(&window_id),
                    Some(&initial_pane),
                    SplitDirection::Vertical,
                    Some(70),
                    &CommandOptions::default(),
                    None,
                )
                .unwrap();

            assert_eq!(new_pane, "test-split-v-004:1.1");

            // Verify both panes exist
            let panes = tmux.list_panes(&window_id).unwrap();
            assert_eq!(panes.len(), 2);

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-split-v-004"]);
        }
    }

    /// Verifies pane splitting with an initial command execution.
    #[test]
    fn test_split_pane_with_initial_command() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-split-cmd".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-split-cmd"]);

            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("split-cmd-test"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let initial_pane = format!("{}.0", window_id);

            // Split with initial command that should keep the pane alive
            let new_pane = tmux
                .split_pane(
                    Some(&window_id),
                    Some(&initial_pane),
                    SplitDirection::Horizontal,
                    None,
                    &CommandOptions::default(),
                    Some("sleep 300"), // Long-running command to keep pane alive
                )
                .unwrap();

            // Verify pane was created
            let panes = tmux.list_panes(&window_id).unwrap();
            assert_eq!(panes.len(), 2);
            assert!(panes.contains(&new_pane));

            // Clean up (kill the sleep process first)
            let _ = tmux.run_tmux_command(&["send-keys", "-t", &new_pane, "C-c"]);
            thread::sleep(Duration::from_millis(100)); // Give time for signal to be processed
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-split-cmd"]);
        }
    }

    /// Verifies command execution and text sending to panes.
    #[test]
    fn test_run_command_and_send_text() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-cmd-{}", timestamp);
        if TmuxMultiplexer::default().is_available() {
            // Start continuous tmux session for visual testing
            let _ = snapshot_testing::start_continuous_session(&session_name);

            // Give tmux a moment to fully initialize
            std::thread::sleep(Duration::from_millis(300));

            // Create tmux API that assumes session already exists
            let tmux = TmuxMultiplexer::with_existing_session(session_name.to_string());

            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("cmd-text-test"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let pane_id = format!("{}.0", window_id);

            // Run a command
            tmux.run_command(&pane_id, "echo 'hello world'", &CommandOptions::default())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: after running command
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("after_run_command", snapshot);
            }

            // Send text
            tmux.send_text(&pane_id, "some input text").unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: after sending text
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("after_send_text", snapshot);
            }

            // Commands should not fail - we can't easily verify output without pexpect
            // but we can verify the pane still exists
            let panes = tmux.list_panes(&window_id).unwrap();
            assert!(!panes.is_empty());

            // Clean up
            let _ = snapshot_testing::stop_continuous_session_by_name(&session_name);
        }
    }

    /// Verifies window and pane focus switching operations.
    #[test]
    fn test_focus_window_and_pane() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-focus-005".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-focus-005"]);

            // Create first window
            let window1 = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("window1-005"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            // Create second window
            let window2 = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("window2-005"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            // Test window focusing (don't check global state due to test interference)
            tmux.focus_window(&window1).unwrap();
            tmux.focus_window(&window2).unwrap();

            // Split a pane and test pane focusing
            let pane1 = format!("{}.0", window2);
            let pane2 = tmux
                .split_pane(
                    Some(&window2),
                    Some(&pane1),
                    SplitDirection::Horizontal,
                    None,
                    &CommandOptions::default(),
                    None,
                )
                .unwrap();

            // Test pane focusing (don't check global state due to test interference)
            tmux.focus_pane(&pane1).unwrap();
            tmux.focus_pane(&pane2).unwrap();

            // Verify panes were created correctly
            let panes = tmux.list_panes(&window2).unwrap();
            assert_eq!(panes.len(), 2);
            assert!(panes.contains(&pane1));
            assert!(panes.contains(&pane2));

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-focus-005"]);
        }
    }

    /// Verifies window listing with optional title filtering.
    #[test]
    fn test_list_windows_filtering() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-list-win-006".to_string());
        if tmux.is_available() {
            // Aggressive cleanup - kill any existing session and all windows
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-list-win-006"]);

            // Create windows with different titles
            tmux.open_window(&WindowOptions {
                env: None,
                title: Some("alpha-window-006"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            })
            .unwrap();

            tmux.open_window(&WindowOptions {
                env: None,
                title: Some("beta-window-006"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            })
            .unwrap();

            tmux.open_window(&WindowOptions {
                env: None,
                title: Some("alpha-other-006"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            })
            .unwrap();

            // List all windows in our session
            // Note: tmux creates a default window (index 0) when creating a session
            let all_windows = tmux.list_windows(None).unwrap();
            assert_eq!(all_windows.len(), 4); // default window + 3 created windows

            // Filter by "alpha"
            let alpha_windows = tmux.list_windows(Some("alpha")).unwrap();
            assert_eq!(alpha_windows.len(), 2);

            // Filter by "beta"
            let beta_windows = tmux.list_windows(Some("beta")).unwrap();
            assert_eq!(beta_windows.len(), 1);

            // Filter by non-existent title
            let none_windows = tmux.list_windows(Some("nonexistent")).unwrap();
            assert_eq!(none_windows.len(), 0);

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-list-win-006"]);
        }
    }

    /// Verifies error handling for operations on non-existent sessions.
    #[test]
    fn test_error_handling_invalid_session() {
        let tmux = TmuxMultiplexer::with_session_name("nonexistent-session".to_string());
        if tmux.is_available() {
            // Try to focus a window in non-existent session
            let invalid_window = "nonexistent-session:1".to_string();
            let result = tmux.focus_window(&invalid_window);
            assert!(result.is_err());
            assert!(matches!(result.unwrap_err(), MuxError::CommandFailed(_)));
        }
    }

    /// Verifies graceful error handling for operations on invalid panes.
    #[test]
    fn test_error_handling_invalid_pane() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux = TmuxMultiplexer::with_session_name("test-error-pane".to_string());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-error-pane"]);

            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("error-test"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            // Try to focus non-existent pane
            let result = tmux.focus_pane(&format!("{}.999", window_id));
            assert!(result.is_err());

            // Try to send text to non-existent pane
            let result = tmux.send_text(&format!("{}.999", window_id), "test");
            assert!(result.is_err());

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", "test-error-pane"]);
        }
    }

    /// Verifies creation of a complex 3-pane layout (editor, agent, logs).
    #[test]
    fn test_complex_layout_creation() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-complex-{}", timestamp);
        if TmuxMultiplexer::default().is_available() {
            // Start continuous tmux session for visual testing
            let _ = snapshot_testing::start_continuous_session(&session_name);

            // Give tmux a moment to fully initialize
            std::thread::sleep(Duration::from_millis(300));

            // Create tmux API that assumes session already exists
            let tmux = TmuxMultiplexer::with_existing_session(session_name.to_string());

            // Create window
            let window_id = tmux
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("complex-layout-008"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let pane0 = format!("{}.0", window_id);

            // Run initial command in editor pane
            tmux.run_command(&pane0, "echo 'editor pane'", &CommandOptions::default())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: initial single pane
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("complex_layout_initial", snapshot);
            }

            // Create a 3-pane layout: editor (left), agent (top-right), logs (bottom-right)
            let agent_pane = tmux
                .split_pane(
                    Some(&window_id),
                    Some(&pane0),
                    SplitDirection::Horizontal,
                    Some(70), // 70% for editor
                    &CommandOptions::default(),
                    None,
                )
                .unwrap();

            // Run command in agent pane
            tmux.run_command(&agent_pane, "echo 'agent pane'", &CommandOptions::default())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: after first split (2 panes)
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("complex_layout_two_panes", snapshot);
            }

            let logs_pane = tmux
                .split_pane(
                    Some(&window_id),
                    Some(&agent_pane),
                    SplitDirection::Vertical,
                    Some(60), // 60% for agent, 40% for logs
                    &CommandOptions::default(),
                    None,
                )
                .unwrap();

            // Run command in logs pane
            tmux.run_command(&logs_pane, "echo 'logs pane'", &CommandOptions::default())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: final 3-pane layout
            if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                snapshot_testing::assert_snapshot_optional("complex_layout_final", snapshot);
            }

            // Verify all panes exist
            let panes = tmux.list_panes(&window_id).unwrap();
            assert_eq!(panes.len(), 3);
            assert!(panes.contains(&pane0));
            assert!(panes.contains(&agent_pane));
            assert!(panes.contains(&logs_pane));

            // Test focusing different panes - need to focus window first since display-message works on active window
            tmux.focus_window(&window_id).unwrap();

            // Test pane focusing by checking that we can focus different panes
            // (we don't check the exact pane index since tmux pane indexing can be complex)
            tmux.focus_pane(&agent_pane).unwrap();
            tmux.focus_pane(&logs_pane).unwrap();
            tmux.focus_pane(&pane0).unwrap();

            // Clean up
            let _ = snapshot_testing::stop_continuous_session_by_name(&session_name);
        }
    }

    /// Verifies that different sessions are properly isolated.
    #[test]
    fn test_session_isolation() {
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let tmux1 = TmuxMultiplexer::with_session_name("session1-007".to_string());
        let tmux2 = TmuxMultiplexer::with_session_name("session2-007".to_string());

        if tmux1.is_available() && tmux2.is_available() {
            // Clean up both sessions aggressively
            let _ = tmux1.run_tmux_command(&["kill-session", "-t", "session1-007"]);
            let _ = tmux2.run_tmux_command(&["kill-session", "-t", "session2-007"]);

            // Create windows in different sessions
            let _window1 = tmux1
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("session1-win-007"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            let _window2 = tmux2
                .open_window(&WindowOptions {
                    env: None,
                    title: Some("session2-win-007"),
                    cwd: Some(Path::new("/tmp")),
                    profile: None,
                    focus: false,
                    init_command: None,
                })
                .unwrap();

            // Verify sessions are isolated - each should see their session's windows
            // Note: tmux creates a default window (index 0) when creating a session,
            // so each session has 2 windows total
            let windows1 = tmux1.list_windows(None).unwrap();
            let windows2 = tmux2.list_windows(None).unwrap();

            assert_eq!(windows1.len(), 2); // default window + created window
            assert_eq!(windows2.len(), 2); // default window + created window
            assert!(windows1.iter().all(|w| w.starts_with("session1-007:")));
            assert!(windows2.iter().all(|w| w.starts_with("session2-007:")));

            // Clean up
            let _ = tmux1.run_tmux_command(&["kill-session", "-t", "session1-007"]);
            let _ = tmux2.run_tmux_command(&["kill-session", "-t", "session2-007"]);
        }
    }

    /// Verifies correct error behavior when tmux is not available.
    #[test]
    fn test_tmux_not_available() {
        // Test behavior when tmux is not available
        let tmux = TmuxMultiplexer::with_session_name("test-no-tmux".to_string());

        // Mock tmux not being available by checking if it's actually available
        if !tmux.is_available() {
            assert!(!tmux.is_available());

            // These operations should return NotAvailable error
            let result = tmux.open_window(&WindowOptions::default());
            assert!(matches!(result, Err(MuxError::NotAvailable("tmux"))));

            let result = tmux.list_windows(None);
            assert!(matches!(result, Err(MuxError::NotAvailable("tmux"))));
        }
    }

    // -- Multiplexer::start_session tests ------------------------------------

    /// Verifies that `start_session` creates a new detached tmux session when
    /// no session with the given name exists.
    ///
    /// The test spawns `start_session` in a background thread (it blocks on
    /// `attach-session`) and polls for the session to appear.  Once
    /// confirmed, the session is killed to unblock the thread.
    #[test]
    fn test_start_session_creates_new_session() {
        skip_in_ci!("tmux not available in CI environment");

        let tmux_check = TmuxMultiplexer::with_session_name("dummy".into());
        if !tmux_check.is_available() {
            return;
        }

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-create-{}", ts);

        // Ensure clean slate — use tmux_command() to target the correct
        // isolated socket (ah-test-guard under nextest).
        let _ = tmux_command().args(["kill-session", "-t", &session_name]).output();

        // Spawn start_session in a thread. The session creation (new-session
        // + send-keys) uses `Command::output()` which works without a TTY.
        // The final `attach-session` uses `Command::status()` which will
        // fail immediately if stdin is not a terminal (typical in `cargo
        // test`).  Either way the session will have been created before the
        // attach step is attempted.
        //
        // Clear TMUX env var so start_session doesn't short-circuit when test
        // runs inside a tmux session.
        let name_for_thread = session_name.clone();
        let handle = thread::spawn(move || {
            std::env::remove_var("TMUX");
            let tmux = TmuxMultiplexer::with_session_name(name_for_thread.clone());
            let opts = WindowOptions {
                cwd: Some(Path::new("/tmp")),
                ..Default::default()
            };
            tmux.start_session(
                &name_for_thread,
                Some("echo hello-start-session-test"),
                &opts,
            )
        });

        // Poll until the session appears (up to 5 seconds).
        // Use tmux_command() to query the same socket the thread is using.
        let mut found = false;
        for _ in 0..25 {
            thread::sleep(Duration::from_millis(200));
            let ok = tmux_command()
                .args(["has-session", "-t", &session_name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                found = true;
                break;
            }
        }

        assert!(
            found,
            "start_session must create a detached tmux session before attempting attach"
        );

        // Clean up: kill the session (unblocks attach if it's still running).
        let _ = tmux_command().args(["kill-session", "-t", &session_name]).output();

        // Join thread — the result is an error (attach failed) which is expected.
        let _ = handle.join().expect("start_session thread must not panic");
    }

    /// Verifies that `start_session` does NOT create a duplicate when the
    /// session already exists.
    #[test]
    fn test_start_session_no_duplicate_for_existing_session() {
        skip_in_ci!("tmux not available in CI environment");

        let tmux_check = TmuxMultiplexer::with_session_name("dummy".into());
        if !tmux_check.is_available() {
            return;
        }

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-exist-{}", ts);

        // Pre-create the session.
        let _ = Command::new("tmux").args(["kill-session", "-t", &session_name]).output();
        let create = Command::new("tmux")
            .args(["new-session", "-d", "-s", &session_name])
            .output()
            .expect("tmux new-session should succeed");
        assert!(
            create.status.success(),
            "pre-creating session failed: {}",
            String::from_utf8_lossy(&create.stderr)
        );

        // Count how many sessions match our name.
        let count_sessions = || -> usize {
            let name = session_name.clone();
            Command::new("tmux")
                .args(["list-sessions", "-F", "#{session_name}"])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).lines().filter(|l| *l == name).count())
                .unwrap_or(0)
        };
        let before = count_sessions();

        // Run start_session — it should detect the existing session and skip
        // creation.
        let name_for_thread = session_name.clone();
        let handle = thread::spawn(move || {
            let tmux = TmuxMultiplexer::with_session_name(name_for_thread.clone());
            let opts = WindowOptions::default();
            tmux.start_session(&name_for_thread, Some("echo should-not-run"), &opts)
        });

        // Give it a moment, then verify no duplicate.
        thread::sleep(Duration::from_millis(500));
        let after = count_sessions();

        assert_eq!(
            before, after,
            "start_session must not create a duplicate session"
        );

        // Clean up.
        let _ = Command::new("tmux").args(["kill-session", "-t", &session_name]).output();
        let _ = handle.join();
    }

    /// Verifies that the initial command is sent to the session when creating
    /// a new one.  We check the pane content for a marker string.
    #[test]
    fn test_start_session_sends_initial_command() {
        skip_in_ci!("tmux not available in CI environment");

        let tmux_check = TmuxMultiplexer::with_session_name("dummy".into());
        if !tmux_check.is_available() {
            return;
        }

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-cmd-{}", ts);
        let marker = format!("START_SESSION_MARKER_{}", ts);

        let _ = tmux_command().args(["kill-session", "-t", &session_name]).output();

        // Clear TMUX env var so start_session doesn't short-circuit when test
        // runs inside a tmux session.
        let name_for_thread = session_name.clone();
        let marker_for_thread = marker.clone();
        let handle = thread::spawn(move || {
            std::env::remove_var("TMUX");
            let tmux = TmuxMultiplexer::with_session_name(name_for_thread.clone());
            let opts = WindowOptions {
                cwd: Some(Path::new("/tmp")),
                ..Default::default()
            };
            // The command echoes a unique marker that we can find in the pane.
            tmux.start_session(
                &name_for_thread,
                Some(&format!("echo {}", marker_for_thread)),
                &opts,
            )
        });

        // Wait for the session and give the shell time to execute the echo.
        // Use tmux_command() to query the same socket the thread is using.
        let mut found_session = false;
        for _ in 0..25 {
            thread::sleep(Duration::from_millis(200));
            if tmux_command()
                .args(["has-session", "-t", &session_name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
            {
                found_session = true;
                break;
            }
        }

        if !found_session {
            // Clean up and skip assertion – session creation itself is tested
            // separately.
            let _ = handle.join();
            panic!("Session was not created — cannot verify command sending");
        }

        // Allow the echo command time to execute.
        thread::sleep(Duration::from_millis(500));

        // Capture pane content.
        let pane_target = format!("{}:0.0", session_name);
        let capture = tmux_command().args(["capture-pane", "-t", &pane_target, "-p"]).output();

        let pane_content = capture
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();

        assert!(
            pane_content.contains(&marker),
            "pane content should contain the marker from the initial command.\n\
             Expected marker: {marker}\nPane content:\n{pane_content}"
        );

        // Clean up.
        let _ = tmux_command().args(["kill-session", "-t", &session_name]).output();
        let _ = handle.join();
    }

    /// Regression: recover when the selected tmux socket path exists but is
    /// stale/dead. Start-up should clean it and proceed instead of failing.
    #[cfg(unix)]
    #[test]
    fn test_start_session_recovers_from_stale_socket_file() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;

        let mut log = TestLog::new("test_start_session_recovers_from_stale_socket_file");
        let _lock = ENV_MUTEX.lock().expect("ENV mutex poisoned");

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("valid system time")
            .as_nanos();
        // Keep paths short: Unix socket paths are limited (SUN_LEN on macOS),
        // and long temp_dir() prefixes can make bind() fail in tests.
        let temp_root =
            std::path::PathBuf::from(format!("/tmp/ahmux-{}-{}", std::process::id(), unique));
        let bin_dir = temp_root.join("bin");
        let state_dir = temp_root.join("state");
        std::fs::create_dir_all(&bin_dir).expect("create fake bin dir");
        std::fs::create_dir_all(&state_dir).expect("create fake state dir");

        let uid = Command::new("id")
            .arg("-u")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .expect("resolve uid");
        let socket_dir = temp_root.join(format!("tmux-{}", uid));
        std::fs::create_dir_all(&socket_dir).expect("create fake socket dir");

        let socket_name = format!("ahs{}", std::process::id());
        let stale_socket_path = socket_dir.join(&socket_name);
        let stale_listener = UnixListener::bind(&stale_socket_path).expect("create stale socket");
        drop(stale_listener);
        assert!(
            stale_socket_path.exists(),
            "precondition: stale socket must exist"
        );

        let fake_tmux_log = temp_root.join("fake-tmux.log");
        let fake_tmux = bin_dir.join("tmux");
        let script = r#"#!/usr/bin/env bash
set -euo pipefail
args=("$@")
socket=""
if [[ "${#args[@]}" -ge 2 && "${args[0]}" == "-L" ]]; then
  socket="${args[1]}"
  args=("${args[@]:2}")
fi
cmd="${args[0]:-}"
echo "$*" >> "${AH_TEST_TMUX_LOG}"
socket_path="${AH_TEST_SOCKET_DIR}/${socket}"
session_file="${AH_TEST_STATE_DIR}/session-${socket}"
case "$cmd" in
  -V)
    echo "tmux 9.9"
    exit 0
    ;;
  list-sessions)
    if [[ -S "$socket_path" ]]; then
      echo "server exited unexpectedly" >&2
      exit 1
    fi
    if [[ -f "$session_file" ]]; then
      echo "agent-harbor:1"
      exit 0
    fi
    echo "no server running on $socket_path" >&2
    exit 1
    ;;
  has-session)
    if [[ -f "$session_file" ]]; then
      exit 0
    fi
    echo "no server running on $socket_path" >&2
    exit 1
    ;;
  new-session)
    if [[ -S "$socket_path" ]]; then
      echo "server exited unexpectedly" >&2
      exit 1
    fi
    mkdir -p "${AH_TEST_STATE_DIR}"
    touch "$session_file"
    exit 0
    ;;
  send-keys|attach-session|kill-session|kill-server|display-message|list-windows|list-panes|select-window|select-pane|split-window|new-window)
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#;
        std::fs::write(&fake_tmux, script).expect("write fake tmux script");
        let mut perms =
            std::fs::metadata(&fake_tmux).expect("read fake tmux metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_tmux, perms).expect("chmod fake tmux script");

        let path_os = std::env::var_os("PATH").unwrap_or_default();
        let mut path_entries: Vec<std::path::PathBuf> = vec![bin_dir.clone()];
        path_entries.extend(std::env::split_paths(&path_os));
        let merged_path = std::env::join_paths(path_entries).expect("join PATH entries");

        let _path_guard = EnvVarGuard::set("PATH", &merged_path);
        let _tmux_tmpdir_guard = EnvVarGuard::set("TMUX_TMPDIR", &temp_root);
        let _ah_socket_guard = EnvVarGuard::set("AH_TMUX_SOCKET", &socket_name);
        let _tmux_guard = EnvVarGuard::unset("TMUX");
        let _tmux_test_socket_guard = EnvVarGuard::unset("TMUX_TEST_SOCKET");
        let _fake_log_guard = EnvVarGuard::set("AH_TEST_TMUX_LOG", &fake_tmux_log);
        let _fake_socket_dir_guard = EnvVarGuard::set("AH_TEST_SOCKET_DIR", &socket_dir);
        let _fake_state_dir_guard = EnvVarGuard::set("AH_TEST_STATE_DIR", &state_dir);

        let tmux = TmuxMultiplexer::with_session_name("stale-recover-session".to_string());
        let opts = WindowOptions {
            cwd: Some(std::path::Path::new("/tmp")),
            ..Default::default()
        };
        let result = tmux.start_session("stale-recover-session", Some("echo recovered"), &opts);
        assert!(
            result.is_ok(),
            "start_session should recover from stale socket; got: {result:?}"
        );
        assert!(
            !stale_socket_path.exists(),
            "stale socket should be removed during recovery"
        );

        let fake_log_contents = std::fs::read_to_string(&fake_tmux_log)
            .unwrap_or_else(|_| "<missing fake tmux log>".to_string());
        let _ = writeln!(
            log.file,
            "fake_tmux_log={} stale_socket={} result={:?}\n{}",
            fake_tmux_log.display(),
            stale_socket_path.display(),
            result,
            fake_log_contents
        );
        assert!(
            fake_log_contents.contains("list-sessions"),
            "cleanup probe should check list-sessions before startup"
        );
        assert!(
            fake_log_contents.contains("new-session"),
            "start_session should retry/create a new session after cleanup"
        );
    }

    /// Verifies that `start_session` detects when already inside any tmux
    /// session and executes the command directly without re-attaching.
    ///
    /// This test simulates being inside a tmux session by creating one,
    /// setting $TMUX appropriately, and then calling start_session. It
    /// verifies that the method returns immediately and sends the command
    /// to the current session, regardless of the session name.
    #[test]
    fn test_start_session_already_inside_target_session() {
        skip_in_ci!("tmux not available in CI environment");

        let tmux_check = TmuxMultiplexer::with_session_name("dummy".into());
        if !tmux_check.is_available() {
            return;
        }

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-inside-{}", ts);
        let marker = format!("INSIDE_SESSION_MARKER_{}", ts);

        // Clean slate — use tmux_command() to target the isolated socket.
        let _ = tmux_command().args(["kill-session", "-t", &session_name]).output();

        // Create a detached session that we'll pretend to be "inside".
        let create = tmux_command()
            .args(["new-session", "-d", "-s", &session_name])
            .output()
            .expect("tmux new-session should succeed");
        assert!(
            create.status.success(),
            "Failed to create test session: {}",
            String::from_utf8_lossy(&create.stderr)
        );

        thread::sleep(Duration::from_millis(200));

        // Get the tmux server socket path to set $TMUX correctly.
        // $TMUX format: /tmp/tmux-1000/default,<server_pid>,<session_id>
        // We need to query tmux to get the proper socket info.
        let display_output = tmux_command()
            .args([
                "display-message",
                "-t",
                &session_name,
                "-p",
                "#{socket_path},#{pid},0",
            ])
            .output()
            .expect("tmux display-message should work");

        if !display_output.status.success() {
            let _ = tmux_command().args(["kill-session", "-t", &session_name]).output();
            panic!("Failed to get tmux socket info");
        }

        let tmux_env_value = String::from_utf8_lossy(&display_output.stdout).trim().to_string();

        // Set $TMUX to simulate being inside this session.
        std::env::set_var("TMUX", &tmux_env_value);

        // Now call start_session with the same session name.
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        let opts = WindowOptions {
            cwd: Some(Path::new("/tmp")),
            ..Default::default()
        };

        // This should return immediately without blocking (no attach attempt).
        let result = tmux.start_session(&session_name, Some(&format!("echo {}", marker)), &opts);

        // Clean up env var.
        std::env::remove_var("TMUX");

        // Verify it succeeded.
        assert!(
            result.is_ok(),
            "start_session should succeed when already inside target session"
        );

        // Give the command time to execute.
        thread::sleep(Duration::from_millis(500));

        // Verify the command was sent by capturing pane content.
        let pane_target = format!("{}:0.0", session_name);
        let capture = tmux_command().args(["capture-pane", "-t", &pane_target, "-p"]).output();

        let pane_content = capture
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();

        assert!(
            pane_content.contains(&marker),
            "Command should have been sent to the current session.\n\
             Expected marker: {marker}\nPane content:\n{pane_content}"
        );

        // Clean up.
        let _ = tmux_command().args(["kill-session", "-t", &session_name]).output();
    }

    /// Verifies that `start_session` returns immediately when inside ANY
    /// tmux session, regardless of the session name.
    #[test]
    fn test_start_session_inside_different_session() {
        skip_in_ci!("tmux not available in CI environment");

        let tmux_check = TmuxMultiplexer::with_session_name("dummy".into());
        if !tmux_check.is_available() {
            return;
        }

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name_1 = format!("test-ss-diff-1-{}", ts);
        let session_name_2 = format!("test-ss-diff-2-{}", ts);

        // Clean slate — use tmux_command() to target the isolated socket.
        let _ = tmux_command().args(["kill-session", "-t", &session_name_1]).output();
        let _ = tmux_command().args(["kill-session", "-t", &session_name_2]).output();

        // Create session 1 (the one we're "inside").
        let create1 = tmux_command()
            .args(["new-session", "-d", "-s", &session_name_1])
            .output()
            .expect("tmux new-session should succeed");
        assert!(create1.status.success());

        thread::sleep(Duration::from_millis(200));

        // Get socket info for session 1.
        let display_output = tmux_command()
            .args([
                "display-message",
                "-t",
                &session_name_1,
                "-p",
                "#{socket_path},#{pid},0",
            ])
            .output()
            .expect("tmux display-message should work");

        let tmux_env_value = String::from_utf8_lossy(&display_output.stdout).trim().to_string();
        std::env::set_var("TMUX", &tmux_env_value);

        // Now call start_session with session_name_2 (different session name).
        // Since we're inside ANY tmux session, this should return immediately
        // without creating session_name_2.
        let tmux = TmuxMultiplexer::with_session_name(session_name_2.clone());
        let opts = WindowOptions::default();

        let result = tmux.start_session(&session_name_2, Some("echo test"), &opts);

        // Clean up env var first.
        std::env::remove_var("TMUX");

        // Verify it succeeded and returned immediately.
        assert!(
            result.is_ok(),
            "start_session should succeed and return immediately when inside any tmux session"
        );

        // Verify that session 2 was NOT created (proving early return).
        let has_session_2 = tmux_command()
            .args(["has-session", "-t", &session_name_2])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        // Clean up.
        let _ = tmux_command().args(["kill-session", "-t", &session_name_1]).output();

        assert!(
            !has_session_2,
            "start_session should NOT create a new session when already inside any tmux session"
        );
    }

    // -- is_session_attached / has_session_on_socket tests ---------------------

    /// Verifies that `is_session_attached` returns false for a socket that
    /// doesn't exist (no tmux server is running on it).
    #[test]
    fn is_session_attached_returns_false_for_nonexistent_socket() {
        let mut log = TestLog::new("is_session_attached_returns_false_for_nonexistent_socket");
        let socket = format!("ah-test-no-exist-{}", std::process::id());
        let result = is_session_attached(&socket, "agent-harbor");
        let _ = writeln!(log.file, "socket={socket} result={result}");
        assert!(
            !result,
            "is_session_attached must return false when the tmux socket does not exist"
        );
    }

    /// Verifies that `has_session_on_socket` returns false for a socket that
    /// doesn't exist (no tmux server is running on it).
    #[test]
    fn has_session_on_socket_returns_false_for_nonexistent_socket() {
        let mut log = TestLog::new("has_session_on_socket_returns_false_for_nonexistent_socket");
        let socket = format!("ah-test-no-exist-{}", std::process::id());
        let result = has_session_on_socket(&socket);
        let _ = writeln!(log.file, "socket={socket} result={result}");
        assert!(
            !result,
            "has_session_on_socket must return false when the tmux socket does not exist"
        );
    }

    /// Verifies that `has_session_on_socket` returns true for a socket that has
    /// at least one session, and that `is_session_attached` returns false for a
    /// detached session (created with `new-session -d`).
    #[test]
    fn session_detection_on_live_detached_session() {
        skip_in_ci!("tmux not available in CI environment");
        let mut log = TestLog::new("session_detection_on_live_detached_session");

        let socket = format!("ah-test-detect-{}", std::process::id());
        let session = "detect-test";

        // Create a detached session on an isolated socket.
        let status = Command::new("tmux")
            .args(["-L", &socket, "new-session", "-d", "-s", session])
            .status();
        let _ = writeln!(log.file, "new-session status: {status:?}");

        let created = status.map(|s| s.success()).unwrap_or(false);
        if !created {
            let _ = writeln!(log.file, "SKIP: could not create tmux session");
            return;
        }

        // has_session_on_socket should be true now.
        let has = has_session_on_socket(&socket);
        let _ = writeln!(log.file, "has_session_on_socket={has}");
        assert!(
            has,
            "has_session_on_socket must return true for a live socket"
        );

        // is_session_attached should be false — session is detached.
        let attached = is_session_attached(&socket, session);
        let _ = writeln!(log.file, "is_session_attached={attached}");
        assert!(
            !attached,
            "is_session_attached must return false for a detached session"
        );

        // Clean up.
        let _ = Command::new("tmux")
            .args(["-L", &socket, "kill-session", "-t", session])
            .output();
    }

    /// Guard for tests that mutate environment variables.
    static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// `is_in_ah_tmux()` returns true when `$TMUX` points to the AH socket.
    #[test]
    fn is_in_ah_tmux_returns_true_for_ah_socket() {
        let mut log = TestLog::new("is_in_ah_tmux_returns_true_for_ah_socket");
        let _lock = ENV_MUTEX.lock().unwrap();

        let original_tmux = std::env::var("TMUX").ok();

        // Simulate being inside AH's tmux. The $TMUX format is:
        //   /tmp/tmux-<uid>/<socket>,<pid>,<window>
        let ah_socket = resolve_tmux_socket();
        let fake_tmux = format!("/tmp/tmux-1000/{ah_socket},12345,0");
        #[allow(clippy::disallowed_methods)]
        {
            std::env::set_var("TMUX", &fake_tmux);
        }

        let _ = writeln!(log.file, "TMUX={fake_tmux}, ah_socket={ah_socket}");
        assert!(
            is_in_ah_tmux(),
            "is_in_ah_tmux() should return true when TMUX points to AH socket"
        );

        // Restore
        #[allow(clippy::disallowed_methods)]
        match original_tmux {
            Some(val) => std::env::set_var("TMUX", val),
            None => std::env::remove_var("TMUX"),
        }
    }

    /// `is_in_ah_tmux()` returns false when `$TMUX` points to the user's default socket.
    #[test]
    fn is_in_ah_tmux_returns_false_for_user_socket() {
        let mut log = TestLog::new("is_in_ah_tmux_returns_false_for_user_socket");
        let _lock = ENV_MUTEX.lock().unwrap();

        let original_tmux = std::env::var("TMUX").ok();

        // Simulate being inside the user's own tmux (default socket = "default").
        let fake_tmux = "/tmp/tmux-1000/default,67890,0";
        #[allow(clippy::disallowed_methods)]
        {
            std::env::set_var("TMUX", fake_tmux);
        }

        let _ = writeln!(log.file, "TMUX={fake_tmux}");
        assert!(
            !is_in_ah_tmux(),
            "is_in_ah_tmux() should return false when TMUX points to user's default socket"
        );

        // Restore
        #[allow(clippy::disallowed_methods)]
        match original_tmux {
            Some(val) => std::env::set_var("TMUX", val),
            None => std::env::remove_var("TMUX"),
        }
    }

    /// `is_in_ah_tmux()` returns false when `$TMUX` is not set.
    #[test]
    fn is_in_ah_tmux_returns_false_when_tmux_unset() {
        let mut log = TestLog::new("is_in_ah_tmux_returns_false_when_tmux_unset");
        let _lock = ENV_MUTEX.lock().unwrap();

        let original_tmux = std::env::var("TMUX").ok();

        #[allow(clippy::disallowed_methods)]
        {
            std::env::remove_var("TMUX");
        }

        let _ = writeln!(log.file, "TMUX unset");
        assert!(
            !is_in_ah_tmux(),
            "is_in_ah_tmux() should return false when TMUX is not set"
        );

        // Restore
        #[allow(clippy::disallowed_methods)]
        match original_tmux {
            Some(val) => std::env::set_var("TMUX", val),
            None => std::env::remove_var("TMUX"),
        }
    }

    /// `is_in_ah_tmux()` handles TMUX values without commas (edge case).
    #[test]
    fn is_in_ah_tmux_handles_no_comma_format() {
        let mut log = TestLog::new("is_in_ah_tmux_handles_no_comma_format");
        let _lock = ENV_MUTEX.lock().unwrap();

        let original_tmux = std::env::var("TMUX").ok();

        let ah_socket = resolve_tmux_socket();
        // Some tmux versions or edge cases might not include commas
        let fake_tmux = format!("/tmp/tmux-1000/{ah_socket}");
        #[allow(clippy::disallowed_methods)]
        {
            std::env::set_var("TMUX", &fake_tmux);
        }

        let _ = writeln!(log.file, "TMUX={fake_tmux} (no commas)");
        assert!(
            is_in_ah_tmux(),
            "is_in_ah_tmux() should handle TMUX values without commas"
        );

        // Restore
        #[allow(clippy::disallowed_methods)]
        match original_tmux {
            Some(val) => std::env::set_var("TMUX", val),
            None => std::env::remove_var("TMUX"),
        }
    }
}

/// Strategic snapshot testing utilities for tmux integration tests
#[cfg(test)]
mod snapshot_testing {
    use expectrl::spawn;
    use std::time::Duration;
    use vt100::Parser;

    // Thread-local state for continuous tmux session during tests
    thread_local! {
        static CONTINUOUS_SESSION: std::cell::RefCell<Option<(expectrl::session::Session, Parser, String)>> = const { std::cell::RefCell::new(None) };
    }

    /// Derive a unique tmux socket name for test isolation.
    /// Using a dedicated socket (`-L`) prevents test sessions from sharing
    /// a tmux server with production dashboard sessions on the default socket.
    /// This avoids accidental interference — a test killing its session cannot
    /// affect agent windows belonging to a live dashboard.
    fn test_socket_name(session_name: &str) -> String {
        format!("ah_snap_test_{session_name}")
    }

    /// Start a continuous attached tmux session for testing.
    ///
    /// Uses an isolated tmux socket (`-L ah_snap_test_<name>`) so that test
    /// sessions never share a server with the production dashboard.
    pub fn start_continuous_session(session_name: &str) -> anyhow::Result<()> {
        CONTINUOUS_SESSION.with(|session_cell| {
            let mut session = session_cell.borrow_mut();
            if session.is_some() {
                return Ok(());
            }

            let socket = test_socket_name(session_name);

            // Kill any existing session first (on the isolated test socket)
            let _ = std::process::Command::new("tmux")
                .args(["-L", &socket, "kill-session", "-t", session_name])
                .output();

            // Give it a moment to clean up
            std::thread::sleep(Duration::from_millis(100));

            // Create a comprehensive tmux config file for deterministic testing
            let config_path = format!("/tmp/tmux-test-config-{}", session_name);
            let tmux_config = r#"
# Disable status bar completely
set -g status off
set -g status-interval 0

# Disable all status line elements that could vary
set -g status-left ""
set -g status-right ""
set -g window-status-format ""
set -g window-status-current-format ""

# Disable mouse to prevent interference
set -g mouse off

# Disable automatic renaming which can be non-deterministic
set -g automatic-rename off
set -g allow-rename off

# Set consistent colors to avoid terminal color variations
set -g default-terminal "screen-256color"
set -g terminal-overrides ""

# Disable any startup messages or bells
set -g bell-action none
set -g visual-bell off
set -g visual-activity off
set -g visual-silence off

# Set consistent window/pane base indices
set -g base-index 0
set -g pane-base-index 0

# Disable aggressive resize
set -g aggressive-resize off

# Set environment variables to disable shell customization
set-environment -g ENV ""
set-environment -g BASH_ENV ""
set-environment -g ZDOTDIR ""
"#;
            std::fs::write(&config_path, tmux_config)?;

            // First create the session detached so tmux doesn't need our controlling TTY
            // (important for headless/CI test runs). Then attach via expectrl so we can
            // capture deterministic snapshots from the pseudo-terminal.
            let create_cmd = std::process::Command::new("tmux")
                .args([
                    "-L",
                    &socket,
                    "-f",
                    &config_path,
                    "new-session",
                    "-d",
                    "-s",
                    session_name,
                    "sh",
                ])
                .status()?;
            if !create_cmd.success() {
                anyhow::bail!("failed to create tmux session {}", session_name);
            }

            // Attach to the freshly created session using the same config and socket
            let tmux_cmd = format!(
                "tmux -L {} -f {} attach-session -t {}",
                socket, config_path, session_name
            );
            let mut p = spawn(&tmux_cmd)?;
            #[cfg(unix)]
            p.set_echo(false, None)?;
            #[cfg(windows)]
            p.set_echo(false)?;

            // Create vt100 parser for 80x24 terminal
            let parser = Parser::new(24, 80, 0);

            // Give tmux a moment to start up
            std::thread::sleep(Duration::from_millis(200));

            // Expose the socket name so that `TmuxMultiplexer::with_existing_session`
            // (which reads `TMUX_TEST_SOCKET`) connects to the same isolated server.
            std::env::set_var("TMUX_TEST_SOCKET", &socket);

            *session = Some((p, parser, config_path));
            Ok(())
        })
    }

    /// Stop the continuous tmux session
    pub fn stop_continuous_session() -> anyhow::Result<()> {
        CONTINUOUS_SESSION.with(|session_cell| {
            let mut session = session_cell.borrow_mut();
            if let Some((mut p, _, config_path)) = session.take() {
                // Send exit command to tmux
                std::mem::drop(p.send("exit\n"));
                std::thread::sleep(Duration::from_millis(200));

                // Clean up temporary config file
                let _ = std::fs::remove_file(&config_path);

                // Remove the test socket env var so subsequent operations
                // don't accidentally target a dead server.
                std::env::remove_var("TMUX_TEST_SOCKET");
            }
            Ok(())
        })
    }

    /// Stop the continuous tmux session and kill it by name if provided.
    /// Uses the same isolated socket as `start_continuous_session`.
    pub fn stop_continuous_session_by_name(session_name: &str) -> anyhow::Result<()> {
        // First try the normal cleanup
        stop_continuous_session()?;

        let socket = test_socket_name(session_name);

        // Then kill any remaining session by name (on the isolated test socket)
        let _ = std::process::Command::new("tmux")
            .args(["-L", &socket, "kill-session", "-t", session_name])
            .output();

        // Give it a moment to die
        std::thread::sleep(Duration::from_millis(100));

        Ok(())
    }

    /// Process any pending output from the continuous tmux session
    pub fn process_pending_output() -> anyhow::Result<()> {
        CONTINUOUS_SESSION.with(|session_cell| {
            let mut session = session_cell.borrow_mut();
            if let Some((ref mut _p, ref mut _parser, _)) = session.as_mut() {
                let _buf = [0u8; 8192];
                // Try to read any available output
                // TODO: Implement proper async reading or use expectrl's expect API
                // For now, skip raw byte reading to avoid async/sync complexity in tests
                // match p.read(&mut buf) {
                //     Ok(n) if n > 0 => {
                //         parser.process(&buf[..n]);
                //     }
                //     _ => {} // No more data available
                // }
            }
            Ok(())
        })
    }

    /// Get a snapshot from the continuous tmux session
    pub fn snapshot_continuous_session() -> anyhow::Result<String> {
        process_pending_output()?; // Make sure we have the latest output

        CONTINUOUS_SESSION.with(|session_cell| {
            let session = session_cell.borrow();
            if let Some((_, ref parser, _)) = session.as_ref() {
                Ok(snapshot_from_parser(parser))
            } else {
                Err(anyhow::anyhow!("No continuous tmux session running"))
            }
        })
    }

    /// Capture a snapshot from an existing vt100 parser that has been fed with tmux output
    /// Normalizes dynamic content to make snapshots deterministic
    pub fn snapshot_from_parser(parser: &Parser) -> String {
        let screen_contents = parser.screen().contents_formatted();
        let content = String::from_utf8_lossy(&screen_contents);

        // Filter out all lines that contain dynamic or non-deterministic content
        let filtered_lines: Vec<String> = content
            .lines()
            .filter_map(|line| {
                // Skip lines that contain dynamic content
                if line.contains("direnv: unloading") ||
                   line.contains("via 💎") ||
                   line.contains("❯") ||
                   line.contains("home-pc") ||
                   line.matches(char::is_numeric).count() >= 8 || // Likely timestamps
                   line.contains("zsh") ||
                   line.contains("sh") ||
                   line.contains("bash") ||
                   line.trim().is_empty()
                {
                    None // Skip this line
                } else {
                    // Normalize remaining content
                    Some(
                        line.replace("home-pc", "[HOSTNAME]")
                            .replace("❯", "[PROMPT]")
                            .replace("zsh", "[SHELL]")
                            .replace("sh", "[SHELL]")
                            .replace("bash", "[SHELL]"),
                    )
                }
            })
            .collect();

        filtered_lines.join("\n")
    }

    /// Optional snapshot assertion - only runs if SNAPSHOT_TESTS environment variable is set
    /// These snapshots capture tmux screen output which can be non-deterministic due to
    /// timing, terminal control sequences, and shell behavior. They are primarily for
    /// visual verification and may need occasional updates.
    pub fn assert_snapshot_optional(name: &str, snapshot: String) {
        if std::env::var("SNAPSHOT_TESTS").is_ok() {
            // Use a more lenient snapshot that doesn't fail on minor differences
            // This helps with the non-deterministic nature of terminal output
            insta::assert_snapshot!(name, snapshot);
        } else {
            // When snapshots are disabled, just log that we would have taken one
            tracing::debug!(
                snapshot_name = name,
                "SNAPSHOT_TESTS not set, skipping snapshot"
            );
        }
    }
}
