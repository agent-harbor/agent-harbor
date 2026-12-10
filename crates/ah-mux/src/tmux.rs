// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! tmux multiplexer implementation
//!
//! Implements the Multiplexer trait for tmux using its command-line interface.
//! Based on the tmux integration guide in specs/Terminal-Multiplexers/tmux.md

#[cfg(not(windows))]
use crate::utils::{TimedCommandError, command_output_with_timeout};
use ah_mux_core::TestMultiplexer;
use ah_mux_core::*;
use ah_process_output::ReliableOutput;
use std::io::IsTerminal;
use std::process::{Command, Stdio};
use std::time::Duration;
use tracing::{debug, error, info, instrument, warn};
#[cfg(windows)]
use wait_timeout::ChildExt;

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
/// 1. `TMUX_TEST_SOCKET` — explicitly set by the test harness for test isolation.
///    In unit tests under `cargo-nextest`, the harness provides a worktree-level
///    socket base (for example `ah-test-main-...`). We derive a process-local
///    socket from that base so each test process gets its own tmux server while
///    still staying isolated from production sockets.
/// 2. `NEXTEST` guard — when running inside cargo-nextest, use `ah-test-guard` to
///    prevent test code from accidentally operating on a production tmux server.
///    This MUST take priority over `AH_TMUX_SOCKET` because that variable leaks
///    from the dashboard into agent child processes and their test suites. Without
///    this guard, tests calling `best_effort_kill_all_ah_tmux_sessions()` would
///    kill live agent panes on the production socket.
/// 3. `AH_TMUX_SOCKET` — user/launcher override (e.g. `ah-dev` for dev dashboards).
/// 4. [`DEFAULT_TMUX_SOCKET`] (`"agent-harbor"`) — the production default.
///
/// In this crate's own unit tests two more rules apply: a socket a test chose
/// for its own thread ([`test_socket::Scope`]) comes first, and when none of
/// the test rules (1, 2) matches, a per-process test socket is used instead
/// of 3 and 4, so a plain `cargo test` never reaches the production socket or
/// one `AH_TMUX_SOCKET` leaked from a dashboard.
pub fn resolve_tmux_socket() -> String {
    #[cfg(test)]
    if let Some(socket) = test_socket::current() {
        return socket;
    }
    if let Ok(socket) = std::env::var("TMUX_TEST_SOCKET") {
        #[cfg(test)]
        if std::env::var("NEXTEST").is_ok()
            && (socket == "ah-test-guard" || socket.starts_with("ah-test-"))
        {
            return format!("{socket}-p{}", std::process::id());
        }
        return socket;
    }
    if std::env::var("NEXTEST").is_ok() {
        warn!(
            "resolve_tmux_socket() called inside cargo-nextest without TMUX_TEST_SOCKET; \
             using isolated socket 'ah-test-guard' to protect production sessions"
        );
        // Derive a *process-local* socket so every nextest test process gets
        // its own tmux server. nextest runs each test in a separate process,
        // so a per-process socket means tmux test cleanup (`kill-server`)
        // cannot disturb a concurrently-running sibling test, and a server
        // left behind by one test process is never shared with another.
        // Without this, all concurrent nextest processes share a single
        // `ah-test-guard` server. This mirrors the `TMUX_TEST_SOCKET` branch
        // above and is test-only (the fallback is only reached under NEXTEST).
        #[cfg(test)]
        {
            return format!("ah-test-guard-p{}", std::process::id());
        }
        #[cfg(not(test))]
        {
            return "ah-test-guard".to_string();
        }
    }
    // A plain `cargo test` sets neither `TMUX_TEST_SOCKET` nor `NEXTEST`. The
    // unit tests start and kill tmux servers, so they must not fall through
    // to the production socket (or to an `AH_TMUX_SOCKET` inherited from the
    // dashboard the tests were started from) and stop a live dashboard.
    if cfg!(test) {
        return format!("ah-test-guard-p{}", std::process::id());
    }
    if let Ok(socket) = std::env::var("AH_TMUX_SOCKET") {
        return socket;
    }
    DEFAULT_TMUX_SOCKET.to_string()
}

/// Test-only: a tmux socket per test, chosen without touching the process
/// environment.
///
/// The unit tests of this module run as threads of one process under a plain
/// `cargo test`. Each test that runs a real tmux server enters a [`Scope`]
/// with a socket name unique in the process ([`unique`]) for as long as it
/// runs; [`resolve_tmux_socket`] answers that socket on the test's thread, so
/// every [`TmuxMultiplexer`] and [`tmux_command`] the test creates reaches its
/// own server, and the test can stop that server without stopping another
/// test's. Choosing the socket through `TMUX_TEST_SOCKET` instead would be a
/// process-wide change that every concurrently running test would see.
#[cfg(test)]
pub(crate) mod test_socket {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicU64, Ordering};

    thread_local! {
        static CURRENT: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// The socket the current thread's test chose, if any.
    pub(crate) fn current() -> Option<String> {
        CURRENT.with(|current| current.borrow().clone())
    }

    /// A socket name no other test of this process uses: the `ah-test-`
    /// prefix marks it as a test socket, the process id keeps it apart from
    /// other test processes, and the counter from other tests of this one.
    /// It is kept short because tmux binds it under `$TMUX_TMPDIR/tmux-<uid>/`
    /// and Unix socket paths are limited to about 104 bytes.
    pub(crate) fn unique() -> String {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        format!(
            "ah-test-p{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// The current thread uses `socket` until the scope is dropped, when the
    /// previous choice (usually none) is restored.
    #[must_use = "the socket is in effect only while the scope is alive"]
    pub(crate) struct Scope {
        previous: Option<String>,
    }

    impl Scope {
        pub(crate) fn enter(socket: String) -> Self {
            let previous = CURRENT.with(|current| current.replace(Some(socket)));
            Self { previous }
        }
    }

    impl Drop for Scope {
        fn drop(&mut self) {
            let previous = self.previous.take();
            CURRENT.with(|current| *current.borrow_mut() = previous);
        }
    }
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
    std::env::var("TMUX").is_ok_and(|tmux| tmux_value_names_socket(&tmux, &resolve_tmux_socket()))
}

/// Whether a `$TMUX` value names the tmux server whose socket is called
/// `socket`: [`is_in_ah_tmux`] without the environment, so a caller that has
/// the value in hand (or a test) can ask the same question.
///
/// `$TMUX` is `/path/<socket>,<pid>,<session>` (see `tmux(1)`, ENVIRONMENT);
/// the socket path is everything before the first comma, compared by its
/// last component because the directory varies by platform
/// (`/tmp/tmux-1000/agent-harbor`, `/run/tmux/agent-harbor`). An empty value
/// names no server.
pub fn tmux_value_names_socket(tmux: &str, socket: &str) -> bool {
    let socket_path = tmux.split(',').next().unwrap_or("");
    !socket.is_empty() && socket_path.ends_with(&format!("/{socket}"))
}

/// Build a bare `Command` for the `tmux` executable, with the Windows MSYS2
/// runtime quirk neutralised.
///
/// On Windows the only working tmux is the MSYS2 build (tmux has no native
/// Windows port). When an MSYS2 program is spawned by a *non*-MSYS2 parent —
/// which is exactly what Rust's `std::process::Command` is — the MSYS2 runtime
/// re-parses the Windows command line and applies shell-style globbing to each
/// argument. tmux format strings such as `#{session_name}:#{window_index}` use
/// brace syntax; the globber treats `{...}` as a brace-expansion pattern and,
/// finding no filesystem match, silently strips the braces. tmux then receives
/// `#session_name:#window_index` and fails with `can't find session`.
///
/// Setting `MSYS=noglob` in the child environment disables that command-line
/// globbing for the spawned tmux process (and only that process), so format
/// strings and target specs reach tmux verbatim. It is a no-op on non-Windows
/// hosts, where the variable is simply unused.
///
/// Every tmux invocation in this module — production and tests — must go
/// through this helper (or [`tmux_command`], which calls it) instead of a bare
/// `Command::new("tmux")`.
pub fn new_tmux_command() -> Command {
    configure_tmux_command(Command::new("tmux"))
}

#[cfg(windows)]
fn configure_tmux_command(mut cmd: Command) -> Command {
    cmd.env("MSYS", "noglob");
    cmd
}

#[cfg(not(windows))]
fn configure_tmux_command(cmd: Command) -> Command {
    cmd
}

/// Create a `Command` for tmux that targets the correct Agent Harbor socket.
///
/// All tmux invocations within Agent Harbor should use this helper (or the
/// [`TmuxMultiplexer`] methods, which call it internally). This guarantees the
/// `-L <socket>` flag is always present, preventing cross-dashboard
/// interference.
///
/// **Exception**: functions that query the *outer* tmux environment (e.g.
/// `tmux_client_termname`, `tmux_client_version`) should use
/// [`new_tmux_command`] directly because they need to talk to whatever tmux
/// server the user is currently attached to, not our private Agent Harbor
/// server.
pub fn tmux_command() -> Command {
    let socket = resolve_tmux_socket();
    let mut cmd = new_tmux_command();
    cmd.args(["-L", &socket]);
    cmd
}

/// Check whether a named tmux session on the given socket has at least one
/// attached client.
///
/// Uses `tmux -L <socket> list-sessions -F "#{session_name}:#{session_attached}"`
/// to inspect the attachment count. Returns `false` if the socket doesn't
/// exist, the session doesn't exist, or tmux is not installed.
pub fn is_session_attached(socket: &str, session_name: &str) -> bool {
    #[cfg(windows)]
    use ah_process_output::ReliableOutput;
    #[cfg(not(windows))]
    let output = {
        let args = ["list-sessions", "-F", "#{session_name}:#{session_attached}"];
        tmux_command_output_with_timeout_on_socket(socket, &args)
    };

    #[cfg(windows)]
    let output = new_tmux_command()
        .args([
            "-L",
            socket,
            "list-sessions",
            "-F",
            "#{session_name}:#{session_attached}",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .reliable_output();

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
    #[cfg(not(windows))]
    {
        tmux_command_status_success(socket, &["has-session"])
    }

    #[cfg(windows)]
    new_tmux_command()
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

/// Environment variable overriding the geometry of detached tmux sessions,
/// formatted `COLUMNSxROWS` (e.g. `AH_MUX_TMUX_SIZE=200x120`).
pub const TMUX_DETACHED_SIZE_ENV_VAR: &str = "AH_MUX_TMUX_SIZE";

/// Default geometry for detached tmux sessions.
///
/// A detached session has no attached client to take its size from, so tmux
/// falls back to the `default-size` option — 80x24. That is far too small for
/// the pane-per-worker layouts this crate creates: at 80x24 the *fifth*
/// `split-window` already fails with "no space for new pane", so a nine-pane
/// review cannot start at all.
///
/// The size is therefore passed with `-x`/`-y` at creation time. Do NOT try to
/// fix this with `set-option -g default-size` (or `-g window-size`): on
/// tmux 3.6a setting either of those on a server with no attached client
/// terminates the server immediately ("server exited unexpectedly"), taking
/// every session on that socket with it.
///
/// Sizing a detached session larger than any real terminal is harmless: when a
/// client later attaches, tmux resizes the window to the client unless
/// `window-size manual` is set.
const TMUX_DETACHED_DEFAULT_COLUMNS: u16 = 400;
const TMUX_DETACHED_DEFAULT_ROWS: u16 = 300;

/// Geometry to give a detached session, honouring
/// [`TMUX_DETACHED_SIZE_ENV_VAR`].
///
/// A malformed or zero-valued override falls back to the default rather than
/// failing: an unusable geometry here would break session creation entirely,
/// and the default is always workable.
fn detached_session_size() -> (u16, u16) {
    let Some(raw) = std::env::var(TMUX_DETACHED_SIZE_ENV_VAR).ok() else {
        return (TMUX_DETACHED_DEFAULT_COLUMNS, TMUX_DETACHED_DEFAULT_ROWS);
    };
    parse_detached_session_size(&raw).unwrap_or_else(|| {
        warn!(
            value = %raw,
            "ignoring malformed {TMUX_DETACHED_SIZE_ENV_VAR}; expected COLUMNSxROWS"
        );
        (TMUX_DETACHED_DEFAULT_COLUMNS, TMUX_DETACHED_DEFAULT_ROWS)
    })
}

/// Parse a `COLUMNSxROWS` geometry, rejecting zero in either dimension.
fn parse_detached_session_size(raw: &str) -> Option<(u16, u16)> {
    let (columns, rows) = raw.trim().split_once(['x', 'X'])?;
    let columns: u16 = columns.trim().parse().ok()?;
    let rows: u16 = rows.trim().parse().ok()?;
    (columns > 0 && rows > 0).then_some((columns, rows))
}

/// Append the `-x`/`-y` geometry arguments for a detached session.
fn push_detached_session_size_args(args: &mut Vec<String>) {
    let (columns, rows) = detached_session_size();
    args.extend_from_slice(&[
        "-x".to_string(),
        columns.to_string(),
        "-y".to_string(),
        rows.to_string(),
    ]);
}

const TMUX_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);

fn tmux_env_arg_bytes(env_vars: &[(&str, &str)]) -> usize {
    env_vars
        .iter()
        .map(|(k, v)| 4 + k.len() + 1 + v.len()) // "-e " + key + "=" + value
        .sum()
}

fn tmux_env_fits_inline(env_vars: &[(&str, &str)]) -> bool {
    tmux_env_arg_bytes(env_vars) <= TMUX_ENV_INLINE_LIMIT
}

fn push_tmux_inline_env_args(args: &mut Vec<String>, env_vars: &[(&str, &str)]) {
    for (key, value) in env_vars.iter() {
        args.push("-e".to_string());
        args.push(format!("{}={}", key, value));
    }
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// The tmux user-option name (`@<key>`) a pane marker is stored under.
///
/// The key is validated rather than escaped: it is interpolated into a format
/// string (`#{@key}`), where `}` or `#` would change what tmux evaluates.
fn tmux_user_option(key: &str) -> Result<String, MuxError> {
    ah_mux_core::validate_pane_marker_key(key)?;
    Ok(format!("@{key}"))
}

/// Parse `list-panes -a -F '#{pane_dead}\t<window>\t<pane>\t#{@key}'` output
/// into the live panes whose marker equals `value`.
///
/// `splitn(4)` keeps a value that itself contains a tab intact, and a dead
/// pane (kept on screen by `remain-on-exit`) is skipped: it shows the last
/// words of an attachment, not a live one, so it must not stop a new one
/// from being opened.
fn parse_tagged_panes(output: &str, value: &str) -> Vec<TaggedPane> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            let dead = fields.next()?;
            let window = fields.next()?;
            let pane = fields.next()?;
            let marker = fields.next()?;
            (dead == "0" && marker == value && !window.is_empty() && !pane.is_empty()).then(|| {
                TaggedPane {
                    window: window.to_string(),
                    pane: pane.to_string(),
                }
            })
        })
        .collect()
}

/// The tmux server and session this process runs in, read from `$TMUX`
/// (`<socket path>,<server pid>,<session index>`, see
/// <https://man.openbsd.org/tmux.1#ENVIRONMENT>) and the server itself
/// (`display-message -p '#S'`, answered for the pane in `$TMUX_PANE`).
///
/// `None` when this process does not run inside tmux. The socket is returned
/// as its *name* (the last path component), which is what `-L` takes; tmux
/// resolves it under `$TMUX_TMPDIR` (default `/tmp`) exactly as it did for the
/// server that set `$TMUX`.
pub fn current_client_target() -> Result<Option<(String, String)>, MuxError> {
    let Ok(tmux) = std::env::var("TMUX") else {
        return Ok(None);
    };
    let socket = socket_name_from_tmux_env(&tmux).ok_or_else(|| {
        MuxError::ConfigurationError(format!("$TMUX has no socket path: {tmux:?}"))
    })?;
    let output = new_tmux_command()
        // No `-L`: a client inside tmux reaches its server through `$TMUX`.
        .args(["display-message", "-p", "#S"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .reliable_output()?;
    if !output.status.success() {
        return Err(MuxError::CommandFailed(format!(
            "tmux display-message failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let session = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if session.is_empty() {
        return Err(MuxError::CommandFailed(
            "tmux display-message returned an empty session name".to_string(),
        ));
    }
    Ok(Some((socket, session)))
}

/// The socket name in a `$TMUX` value (`/tmp/tmux-1000/default,1234,0` →
/// `default`).
fn socket_name_from_tmux_env(tmux: &str) -> Option<String> {
    let path = tmux.split(',').next()?;
    std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
}

fn tmux_remain_on_exit_command(cmd: &str) -> String {
    format!("tmux set-option -p remain-on-exit on; {}", cmd)
}

#[cfg(not(windows))]
fn tmux_command_timeout() -> Duration {
    std::env::var("AH_TMUX_COMMAND_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(TMUX_COMMAND_TIMEOUT)
}

#[cfg(not(windows))]
fn tmux_command_output_with_timeout_on_socket(
    socket: &str,
    args: &[&str],
) -> Result<std::process::Output, TimedCommandError> {
    let mut command = new_tmux_command();
    command.args(["-L", socket]);
    command.args(args);
    command_output_with_timeout(command, None, tmux_command_timeout())
}

#[cfg(not(windows))]
fn tmux_command_status_success(socket: &str, args: &[&str]) -> bool {
    tmux_command_output_with_timeout_on_socket(socket, args)
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Escape `value` for a tmux argument that tmux expands as a format.
///
/// tmux expands formats (<https://man.openbsd.org/tmux.1#FORMATS>) in a
/// window name (`new-window -n`, `rename-window`), a pane title
/// (`select-pane -T`), a session name (`new-session -s`) and a start
/// directory (`-c`), among others. There `#(cmd)` runs `cmd` with `sh -c` as
/// the user (#354), and `#{…}`, `#S`-style aliases and `#[…]` insert values
/// or styles, so a name taken from anywhere else — a session id a server
/// listed, a task title, a workspace path — must never reach tmux as a
/// format. `#` is the only character that starts a format sequence and `##`
/// stands for a literal `#`, so doubling every `#` makes tmux keep `value`
/// exactly: the window, pane, session or directory gets precisely the name
/// asked for. Targets (`-t`) are not expanded and take a name as it is.
pub fn escape_tmux_format(value: &str) -> String {
    value.replace('#', "##")
}

/// The `-c` argument for `path`: tmux's form of the path (an MSYS2 path on
/// Windows), escaped with [`escape_tmux_format`] because tmux expands formats
/// in a start directory too.
fn tmux_working_dir_arg(path: &std::path::Path) -> String {
    #[cfg(windows)]
    let raw = {
        let raw = path.to_string_lossy().replace('\\', "/");
        let bytes = raw.as_bytes();
        if bytes.len() >= 3 && bytes[1] == b':' && bytes[2] == b'/' {
            let drive = raw[..1].to_ascii_lowercase();
            format!("/{drive}/{}", &raw[3..])
        } else {
            raw
        }
    };

    #[cfg(not(windows))]
    let raw = path.to_string_lossy();

    escape_tmux_format(&raw)
}

fn process_stdio_is_interactive_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

fn build_new_session_args(
    session_name: &str,
    cwd: Option<&std::path::Path>,
    env: Option<&[(&str, &str)]>,
) -> Vec<String> {
    let mut args = vec![
        "new-session".to_string(),
        "-d".to_string(),
        "-s".to_string(),
        escape_tmux_format(session_name),
    ];

    // Detached sessions have no client to size them, so state the geometry
    // explicitly or tmux uses 80x24 and later pane splits fail.
    push_detached_session_size_args(&mut args);

    if let Some(cwd) = cwd {
        args.extend_from_slice(&["-c".to_string(), tmux_working_dir_arg(cwd)]);
    }

    if let Some(env_vars) = env {
        // Check whether the env vars fit within the tmux command buffer.
        // Each entry adds `-e KEY=VALUE` (4 bytes overhead + key=value).
        let env_bytes = tmux_env_arg_bytes(env_vars);

        if tmux_env_fits_inline(env_vars) {
            // Small enough — pass inline.
            push_tmux_inline_env_args(&mut args, env_vars);
        } else {
            // Too large for inline — write a launcher script that sets
            // the environment and exec's $SHELL. The session will run
            // this script as its initial command, and subsequent
            // `send-keys` delivers the dashboard command into the resulting
            // shell.
            if let Some(script_path) = write_env_launcher_script(env_vars, None) {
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
/// When `initial_cmd` is provided, the script sets `remain-on-exit` for the
/// current pane and then runs that command through the user's shell. This keeps
/// large environment blocks out of tmux's client/server command buffer for
/// `new-window` and `split-window`, where inline `-e` arguments can otherwise
/// fail with "command too long".
///
/// Returns the path to the script, or `None` on failure.
///
/// The script is placed in `$TMPDIR` (or `/tmp`) and is deleted by the
/// shell after sourcing via a self-removing `trap`.
fn write_env_launcher_script(
    env_vars: &[(&str, &str)],
    initial_cmd: Option<&str>,
) -> Option<std::path::PathBuf> {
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
        writeln!(file, "export {key}={}", shell_single_quote(value)).ok()?;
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

    if let Some(cmd) = initial_cmd {
        writeln!(file, "tmux set-option -p remain-on-exit on").ok()?;
        // A login shell (`-l`) runs the user's profile, which may export some
        // of these very variables (a profile exporting `AH_BIN`, `PATH` or
        // `AH_HOME`). The exports above would then lose to it, and the
        // command would see a different environment than a window whose
        // environment fits inline (`-e`, no login shell) — so a large
        // environment changed which binaries and state a task window used.
        // The command re-applies them after the profile has run.
        let exports: String = env_vars
            .iter()
            .map(|(key, value)| format!("export {key}={}; ", shell_single_quote(value)))
            .collect();
        writeln!(
            file,
            "exec {} -lc {}",
            shell_single_quote(&shell),
            shell_single_quote(&format!("{exports}{cmd}"))
        )
        .ok()?;
    } else {
        writeln!(file, "exec {}", shell_single_quote(&shell)).ok()?;
    }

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
    /// Create a tmux multiplexer targeting a specific named socket and session.
    ///
    /// Editor integrations use this when they are already running inside a user's
    /// tmux session and need to route a new window to that exact host instead of
    /// Agent Harbor's default dashboard socket.
    pub fn with_socket_and_existing_session(socket: String, session_name: String) -> Self {
        Self::wait_for_session_ready(&socket, &session_name, 50, 100);
        Self {
            session_name,
            assume_session_exists: true,
            socket,
        }
    }

    /// The tmux server and session this process runs in (see
    /// [`current_client_target`]), or `None` outside tmux.
    ///
    /// This is "the user's multiplexer": a window opened through it appears in
    /// the session the user is looking at, not on Agent Harbor's private
    /// dashboard socket that [`TmuxMultiplexer::default`] targets.
    pub fn for_current_client() -> Result<Option<Self>, MuxError> {
        Ok(current_client_target()?
            .map(|(socket, session)| Self::with_socket_and_existing_session(socket, session)))
    }

    fn wait_for_session_ready(
        socket: &str,
        session_name: &str,
        attempts: usize,
        delay_ms: u64,
    ) -> bool {
        // Bound by wall-clock time as well as iteration count.  Each
        // has-session call on a dead tmux server on Windows MSYS2 can take
        // ~2 s before failing (`tmux` searches for the socket and writes a
        // diagnostic).  If `attempts * (delay_ms + 2s_per_call)` is large
        // (e.g. the default 50 × ~2.1s ≈ 100s), the original iteration-only
        // loop turned a transient server outage into a multi-minute test
        // hang.  Capping total elapsed time to roughly `attempts * delay_ms`
        // plus a small slop keeps the worst case bounded even if every
        // probe is slow.
        let wall_deadline = std::time::Instant::now()
            + Duration::from_millis(delay_ms.saturating_mul(attempts as u64).saturating_add(2_000));
        for _ in 0..attempts {
            #[cfg(not(windows))]
            let ready = tmux_command_status_success(socket, &["has-session", "-t", session_name]);

            #[cfg(windows)]
            let ready = {
                // `status()` with stdio nulled is faster than `output()` on
                // Windows: it avoids allocating stdout/stderr pipes for a
                // call whose only signal we use is the exit status.  Under
                // full-suite nextest load on Windows MSYS2 every avoided pipe
                // allocation/teardown shaves measurable wall-clock time off a
                // polling hot loop like this one.
                let mut cmd = new_tmux_command();
                cmd.args(["-L", socket]);
                cmd.args(["has-session", "-t", session_name])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            };

            if ready {
                return true;
            }
            if std::time::Instant::now() >= wall_deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        false
    }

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

        // Detached tmux startup can lag briefly under Windows nextest.
        Self::wait_for_session_ready(&socket, &session_name, 50, 100);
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
            .reliable_output()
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
                let test_output =
                    tmux_command_output_with_timeout_on_socket(socket_name, &["list-sessions"]);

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

    fn ensure_pane_exists(&self, pane: &PaneId) -> Result<(), MuxError> {
        self.run_tmux_command(&["capture-pane", "-p", "-t", pane])?;
        Ok(())
    }

    /// Run a tmux command and return its output
    #[instrument(skip(self), fields(component = "ah_mux", operation = "run_tmux_command", session = %self.session_name))]
    fn run_tmux_command(&self, args: &[&str]) -> Result<String, MuxError> {
        let args_redacted = redact_tmux_args(args);
        debug!(args = ?args_redacted, socket = %self.socket, "Executing tmux command");

        #[cfg(windows)]
        {
            let mut cmd = new_tmux_command();
            cmd.args(["-L", self.socket.as_str()]);
            let unique = format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let temp_dir = std::env::temp_dir();
            let stdout_path = temp_dir.join(format!("ah-mux-tmux-stdout-{unique}.log"));
            let stderr_path = temp_dir.join(format!("ah-mux-tmux-stderr-{unique}.log"));

            let stdout_file = std::fs::File::create(&stdout_path).map_err(MuxError::Io)?;
            let stderr_file = std::fs::File::create(&stderr_path).map_err(MuxError::Io)?;

            let mut child = cmd
                .args(args)
                .stdin(Stdio::null())
                .stdout(stdout_file)
                .stderr(stderr_file)
                .spawn()
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        error!("tmux command not found");
                        MuxError::NotAvailable("tmux")
                    } else {
                        error!(error = %e, "Failed to execute tmux command");
                        MuxError::Io(e)
                    }
                })?;

            let status = match child.wait_timeout(TMUX_COMMAND_TIMEOUT).map_err(MuxError::Io)? {
                Some(status) => status,
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let stdout = std::fs::read(&stdout_path).unwrap_or_default();
                    let stderr = std::fs::read(&stderr_path).unwrap_or_default();
                    let _ = std::fs::remove_file(&stdout_path);
                    let _ = std::fs::remove_file(&stderr_path);
                    let stdout = String::from_utf8_lossy(&stdout);
                    let stderr = String::from_utf8_lossy(&stderr);
                    error!(
                        args = ?args_redacted,
                        timeout_seconds = TMUX_COMMAND_TIMEOUT.as_secs(),
                        stdout = %stdout,
                        stderr = %stderr,
                        "tmux command timed out"
                    );
                    return Err(MuxError::CommandFailed(format!(
                        "tmux {} timed out after {}s; stdout: {}; stderr: {}",
                        args_redacted.join(" "),
                        TMUX_COMMAND_TIMEOUT.as_secs(),
                        stdout.trim(),
                        stderr.trim()
                    )));
                }
            };

            let stdout = std::fs::read(&stdout_path).unwrap_or_default();
            let stderr = std::fs::read(&stderr_path).unwrap_or_default();
            let _ = std::fs::remove_file(&stdout_path);
            let _ = std::fs::remove_file(&stderr_path);

            if status.success() {
                let result = String::from_utf8_lossy(&stdout).trim().to_string();
                debug!(output_length = %result.len(), "tmux command executed successfully");
                Ok(result)
            } else {
                let stderr = String::from_utf8_lossy(&stderr);
                error!(stderr = %stderr, "tmux command failed");
                Err(MuxError::CommandFailed(format!(
                    "tmux {} failed: {}",
                    args_redacted.join(" "),
                    stderr
                )))
            }
        }

        #[cfg(not(windows))]
        {
            let output = tmux_command_output_with_timeout_on_socket(&self.socket, args).map_err(
                |error| {
                    if error.io_kind() == Some(std::io::ErrorKind::NotFound) {
                        error!("tmux command not found");
                        MuxError::NotAvailable("tmux")
                    } else {
                        match error {
                            TimedCommandError::Timeout {
                                timeout, output, ..
                            } => {
                                let stdout = String::from_utf8_lossy(&output.stdout);
                                let stderr = String::from_utf8_lossy(&output.stderr);
                                error!(
                                    args = ?args_redacted,
                                    timeout_seconds = timeout.as_secs_f64(),
                                    stdout = %stdout.trim(),
                                    stderr = %stderr.trim(),
                                    "tmux command timed out"
                                );
                                MuxError::CommandFailed(format!(
                                    "tmux {} timed out after {:?}; stdout: {}; stderr: {}",
                                    args_redacted.join(" "),
                                    timeout,
                                    stdout.trim(),
                                    stderr.trim()
                                ))
                            }
                            other => {
                                error!(error = %other, "Failed to execute tmux command");
                                MuxError::CommandFailed(format!(
                                    "Failed to execute tmux command: {}",
                                    other
                                ))
                            }
                        }
                    }
                },
            )?;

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
    }

    /// Ensure a tmux session exists
    #[instrument(skip(self), fields(component = "ah_mux", operation = "ensure_session", session = %self.session_name, assume_exists = %self.assume_session_exists))]
    fn ensure_session(&self) -> Result<(), MuxError> {
        if self.assume_session_exists {
            debug!("Checking that tmux session exists (assume_session_exists=true)");
            Self::wait_for_session_ready(&self.socket, &self.session_name, 50, 100);
            // Just check that session exists, don't create it
            self.run_tmux_command(&["has-session", "-t", &self.session_name])?;
            debug!("tmux session confirmed to exist");
            Ok(())
        } else {
            debug!("Ensuring tmux session exists, will create if missing");
            // Best-effort cleanup for dead/stale sockets left by crashed
            // servers. `open_window` reuses this path for every reviewer pane,
            // so a stale `agent-harbor` socket file from a prior run would
            // otherwise turn `ah review --multiplexer tmux` into a hard launch
            // failure with "server exited unexpectedly". Mirrors the proactive
            // cleanup in `start_session`.
            Self::cleanup_stale_tmux_sockets();

            // Check if session exists
            let result = self.run_tmux_command(&["has-session", "-t", &self.session_name]);

            match result {
                Ok(_) => {
                    debug!("tmux session already exists");
                    Ok(()) // Session exists
                }
                Err(MuxError::CommandFailed(_)) => {
                    info!("tmux session does not exist, creating new session");
                    // Session doesn't exist, create it. State the geometry
                    // explicitly: a detached session otherwise gets tmux's
                    // 80x24 `default-size` and later pane splits fail.
                    let (size_columns, size_rows) = detached_session_size();
                    let size_columns = size_columns.to_string();
                    let size_rows = size_rows.to_string();
                    let session_name_arg = escape_tmux_format(&self.session_name);

                    #[cfg(windows)]
                    let create_args: Vec<&str> = vec![
                        "new-session",
                        "-d",
                        "-s",
                        &session_name_arg,
                        "-x",
                        &size_columns,
                        "-y",
                        &size_rows,
                    ];

                    #[cfg(not(windows))]
                    let cwd_arg =
                        tmux_working_dir_arg(&std::env::current_dir().map_err(MuxError::Io)?);
                    #[cfg(not(windows))]
                    let create_args: Vec<&str> = vec![
                        "new-session",
                        "-d",
                        "-s",
                        &session_name_arg,
                        "-x",
                        &size_columns,
                        "-y",
                        &size_rows,
                        "-c",
                        &cwd_arg,
                    ];

                    // A previous tmux server may have left a stale socket file
                    // behind. The first new-session attempt then surfaces
                    // "server exited unexpectedly" (see
                    // tmux_stderr_indicates_dead_server). Mirror
                    // `start_session`: clean stale sockets and retry once
                    // before failing the whole review run.
                    let create_result = self.run_tmux_command(&create_args);
                    if let Err(error) = create_result {
                        if command_failed_indicates_stale_socket(&error) {
                            warn!(
                                socket = %self.socket,
                                error = %error,
                                "Detected stale tmux socket while ensuring session; cleaning up and retrying once"
                            );
                            #[cfg(unix)]
                            Self::cleanup_stale_tmux_sockets();
                            self.run_tmux_command(&create_args)?;
                        } else {
                            return Err(error);
                        }
                    }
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
}

impl Multiplexer for TmuxMultiplexer {
    fn id(&self) -> &'static str {
        "tmux"
    }

    #[instrument(skip(self), fields(component = "ah_mux", operation = "is_available"))]
    fn is_available(&self) -> bool {
        let mut probe = new_tmux_command();
        probe.arg("-V");
        let available = crate::utils::probe_succeeds(probe);

        debug!(available = %available, "tmux availability check completed");
        available
    }

    fn version(&self) -> Option<String> {
        // Run tmux -V to get version
        // Output is like "tmux 3.5a" or "tmux 3.4"
        let mut probe = new_tmux_command();
        probe.arg("-V");
        crate::utils::probe_output(probe).and_then(|output| {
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
        let can_focus = opts.focus && is_session_attached(&self.socket, &self.session_name);

        // Deliberately NOT `-a`.
        //
        // `-a` inserts the new window *immediately after the target* and pushes
        // every window already sitting at or beyond that index one slot up. The
        // target here is the session (`ah:`), which tmux resolves to the
        // session's *current* window — and because task panes are created
        // detached (`-d`), the current window stays at index 0 forever. So with
        // `-a` every launch lands at index 1 and renumbers all previously
        // created windows: three launches produce `ah:1` three times, with the
        // first session silently displaced to `ah:3`.
        //
        // That breaks the window/pane refs callers persist (e.g. the task
        // manager's `register_external_session`): after a second concurrent task
        // starts, the first task's stored ref addresses the *second* task's
        // pane, so attach / capture / kill hit the wrong agent.
        //
        // `-a` was originally added to dodge an "index N in use" failure that
        // came from targeting a *window* (`-t session_name` resolving to the
        // session's current window). That cause is already handled by targeting
        // the session with a trailing colon below, and a session target makes
        // tmux pick the lowest free index — monotonic, no renumbering.
        // See: https://man.openbsd.org/tmux.1#new-window
        let mut args = vec!["new-window".to_string(), "-P".to_string()];
        if !can_focus {
            args.push("-d".to_string());
        }

        // Add title if specified. tmux expands formats in a window name, so
        // the title is escaped: it is often not ours (`ah-attach-<a server's
        // session id>`, a task title), and a `#(...)` in it would run (#354).
        if let Some(title) = opts.title {
            args.extend_from_slice(&["-n".to_string(), escape_tmux_format(title)]);
        }

        // Add working directory if specified
        if let Some(cwd) = opts.cwd {
            args.extend_from_slice(&["-c".to_string(), tmux_working_dir_arg(cwd)]);
        }

        let large_env = opts.env.filter(|env_vars| !tmux_env_fits_inline(env_vars));

        // Add environment variables inline only when they fit within tmux's
        // client/server command buffer. Large environments are handled by a
        // temp launcher script below, keeping the tmux argv bounded.
        if let Some(env_vars) = opts.env.filter(|env_vars| tmux_env_fits_inline(env_vars)) {
            push_tmux_inline_env_args(&mut args, env_vars);
        }

        // Target the session explicitly (trailing ":" avoids pinning a window index).
        args.extend_from_slice(&["-t".to_string(), format!("{}:", self.session_name)]);

        if let Some(env_vars) = large_env {
            if let Some(script_path) = write_env_launcher_script(env_vars, opts.init_command) {
                args.push(format!("sh {}", script_path.display()));
            } else {
                warn!(
                    env_bytes = tmux_env_arg_bytes(env_vars),
                    "Failed to write env launcher script for tmux new-window; launching without injected env"
                );
                if let Some(init_cmd) = opts.init_command {
                    args.push(tmux_remain_on_exit_command(init_cmd));
                }
            }
        } else if let Some(init_cmd) = opts.init_command {
            // Wrap command to set remain-on-exit so we can see errors if the process fails.
            // The window will show "Pane is dead" with the exit status if the command fails.
            // Use a shell wrapper to set the option after the pane is created.
            args.push(tmux_remain_on_exit_command(init_cmd));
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
        if can_focus {
            if let Err(err) = self.focus_window(&window_id) {
                warn!(
                    window_id = %window_id,
                    error = %err,
                    "Failed to focus tmux window"
                );
            }
        } else if opts.focus {
            debug!(
                session = %self.session_name,
                window_id = %window_id,
                "Created tmux window detached because the session has no attached client"
            );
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
            args.extend_from_slice(&["-c".to_string(), tmux_working_dir_arg(cwd)]);
        }

        let large_env = opts.env.filter(|env_vars| !tmux_env_fits_inline(env_vars));

        // Add environment variables inline only when they fit within tmux's
        // client/server command buffer. Large environments are handled by a
        // temp launcher script below, keeping the tmux argv bounded.
        if let Some(env_vars) = opts.env.filter(|env_vars| tmux_env_fits_inline(env_vars)) {
            push_tmux_inline_env_args(&mut args, env_vars);
        }

        // Target the specific pane or window (or current window if None)
        if let Some(target_spec) = target {
            args.extend_from_slice(&["-t".to_string(), target_spec.clone()]);
        } else if let Some(window_id) = window {
            args.extend_from_slice(&["-t".to_string(), window_id.clone()]);
        }
        // If both target and window are None, tmux will operate on the current window

        // Add initial command if specified
        if let Some(env_vars) = large_env {
            if let Some(script_path) = write_env_launcher_script(env_vars, initial_cmd) {
                args.push(format!("sh {}", script_path.display()));
            } else {
                warn!(
                    env_bytes = tmux_env_arg_bytes(env_vars),
                    "Failed to write env launcher script for tmux split-window; launching without injected env"
                );
                if let Some(cmd) = initial_cmd {
                    args.push(tmux_remain_on_exit_command(cmd));
                }
            }
        } else if let Some(cmd) = initial_cmd {
            // Wrap command to set remain-on-exit so we can see errors if the process fails.
            // The window will show "Pane is dead" with the exit status if the command fails.
            args.push(tmux_remain_on_exit_command(cmd));
        }

        // Convert to slice of &str for the command
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        // Run the command and capture the new pane ID
        debug!(args = ?redact_tmux_args(&args_str), "Running tmux split-window command");
        let output = self.run_tmux_command(&args_str)?;
        let mut pane_id = output.trim().to_string();

        if self.ensure_pane_exists(&pane_id).is_err() {
            if let Some(window_id) = window {
                let panes = self.list_panes(window_id)?;
                if let Some(resolved_pane) = panes
                    .iter()
                    .find(|candidate| Some(candidate.as_str()) != target.map(|t| t.as_str()))
                    .or_else(|| panes.last())
                {
                    warn!(
                        requested_pane = %pane_id,
                        resolved_pane = %resolved_pane,
                        window_id = %window_id,
                        "tmux split-window returned a pane target that was not addressable; using pane from list-panes"
                    );
                    pane_id = resolved_pane.clone();
                }
            }
        }

        info!(pane_id = %pane_id, "tmux pane split successfully");
        Ok(pane_id)
    }

    fn balance_panes(&self, window: &WindowId) -> Result<(), MuxError> {
        // The recursive 50/50 default splits in callers like
        // `ah review codebase --multiplexer tmux` shrink later panes
        // exponentially — with 6 panes the last few end up 2 cols wide
        // and unreadable. `select-layout tiled` rebalances the window so
        // every pane gets a usable share of the screen.
        self.run_tmux_command(&["select-layout", "-t", window, "tiled"])?;
        Ok(())
    }

    /// Markers are tmux pane **user options** (`@<key>`), which tmux keeps per
    /// pane for the pane's lifetime and which no title change, rename or
    /// renumbering touches. See <https://man.openbsd.org/tmux.1#OPTIONS>
    /// ("user options … prefixed with @").
    fn tag_pane(&self, pane: &PaneId, key: &str, value: &str) -> Result<(), MuxError> {
        let option = tmux_user_option(key)?;
        self.run_tmux_command(&["set-option", "-p", "-t", pane, &option, value])?;
        Ok(())
    }

    /// Searches every pane of the server (`list-panes -a`), not only this
    /// adapter's session: a marker means "this pane shows X" wherever the
    /// user moved it.
    fn find_tagged_panes(&self, key: &str, value: &str) -> Result<Vec<TaggedPane>, MuxError> {
        let option = tmux_user_option(key)?;
        let format = format!(
            "#{{pane_dead}}\t#{{session_name}}:#{{window_index}}\t#{{pane_id}}\t#{{{option}}}"
        );
        let output = self.run_tmux_command(&["list-panes", "-a", "-F", &format])?;
        Ok(parse_tagged_panes(&output, value))
    }

    fn run_command(
        &self,
        pane: &PaneId,
        cmd: &str,
        _opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        self.ensure_pane_exists(pane)?;
        // Send the command followed by Enter (C-m)
        self.run_tmux_command(&["send-keys", "-t", pane, cmd, "C-m"])?;
        Ok(())
    }

    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        self.ensure_pane_exists(pane)?;
        // Send literal text to the pane
        self.run_tmux_command(&["send-keys", "-t", pane, text])?;
        Ok(())
    }

    /// `respawn-pane -k`: tmux ends the pane's process and runs `cmd` in the
    /// same pane (<https://man7.org/linux/man-pages/man1/tmux.1.html>,
    /// `respawn-pane [-k] [-c start-directory] [-e environment] [-t target-pane]
    /// [shell-command]`).
    ///
    /// The directory and the environment are passed as `split_pane` passes
    /// them: the directory in tmux's form for this platform, the environment
    /// inline when it fits tmux's command buffer and through a launcher
    /// script when it does not. A respawn that cannot carry its environment
    /// fails rather than starting the viewer without it, so its caller can
    /// reopen the viewer elsewhere. The pane's own options (`remain-on-exit`)
    /// survive the respawn.
    fn respawn_pane(
        &self,
        pane: &PaneId,
        cmd: &str,
        opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        self.ensure_pane_exists(pane)?;
        let mut args: Vec<String> = vec!["respawn-pane".into(), "-k".into()];
        if let Some(cwd) = opts.cwd {
            args.extend_from_slice(&["-c".to_string(), tmux_working_dir_arg(cwd)]);
        }
        let large_env = opts.env.filter(|env_vars| !tmux_env_fits_inline(env_vars));
        if let Some(env_vars) = opts.env.filter(|env_vars| tmux_env_fits_inline(env_vars)) {
            push_tmux_inline_env_args(&mut args, env_vars);
        }
        args.push("-t".into());
        args.push(pane.to_string());
        match large_env {
            Some(env_vars) => {
                let script = write_env_launcher_script(env_vars, Some(cmd)).ok_or_else(|| {
                    MuxError::CommandFailed(format!(
                        "could not write the launcher script carrying {} bytes of environment \
                         for tmux respawn-pane",
                        tmux_env_arg_bytes(env_vars)
                    ))
                })?;
                args.push(format!("sh {}", script.display()));
            }
            None => args.push(cmd.into()),
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run_tmux_command(&args)?;
        Ok(())
    }

    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
        if !is_session_attached(&self.socket, &self.session_name) {
            debug!(
                session = %self.session_name,
                window = %window,
                "Skipping tmux focus_window for detached session"
            );
            return Ok(());
        }
        self.run_tmux_command(&["select-window", "-t", window])?;
        Ok(())
    }

    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        if !is_session_attached(&self.socket, &self.session_name) {
            debug!(
                session = %self.session_name,
                pane = %pane,
                "Skipping tmux focus_pane for detached session"
            );
            return Ok(());
        }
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
            #[cfg(not(windows))]
            {
                tmux_command_status_success(&self.socket, &["has-session", "-t", session_name])
            }

            #[cfg(windows)]
            {
                let mut cmd = new_tmux_command();
                cmd.args(["-L", &self.socket]);
                cmd.args(["has-session", "-t", session_name])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            }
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
            if !Self::wait_for_session_ready(&self.socket, session_name, 50, 100) {
                return Err(MuxError::CommandFailed(format!(
                    "tmux session '{session_name}' was created but did not become ready"
                )));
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

        if !process_stdio_is_interactive_terminal() {
            info!(
                "Current process stdio is not an interactive terminal; \
                 leaving tmux session detached instead of attempting attach"
            );
            return Ok(());
        }

        // Attach to the session.  We use `Command::status()` which inherits
        // the current process's stdin/stdout/stderr, giving the user full
        // interactive control of the tmux session.
        let mut attach_cmd = new_tmux_command();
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
}

impl TestMultiplexer for TmuxMultiplexer {
    fn start_session(name: &str) -> Option<(String, Vec<(String, String)>)> {
        #[cfg(windows)]
        use ah_process_output::ReliableOutput;
        use std::thread;
        use std::time::Duration;

        // Check if tmux is available
        #[cfg(not(windows))]
        let version_check = {
            let mut command = new_tmux_command();
            command.arg("-V");
            command_output_with_timeout(command, None, tmux_command_timeout()).ok()?
        };

        #[cfg(windows)]
        let version_check = {
            let mut probe = new_tmux_command();
            probe.arg("-V");
            crate::utils::probe_output(probe)?
        };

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
        #[cfg(not(windows))]
        let _ =
            tmux_command_output_with_timeout_on_socket(&socket_name, &["kill-session", "-t", name]);

        #[cfg(windows)]
        let _ = new_tmux_command()
            .args(["-L", &socket_name, "kill-session", "-t", name])
            .reliable_output();

        // Give it a moment to clean up
        thread::sleep(Duration::from_millis(100));

        // Create a new detached session using a custom socket. As above, the
        // geometry must be explicit or tmux uses 80x24.
        let (size_columns, size_rows) = detached_session_size();
        let size_columns = size_columns.to_string();
        let size_rows = size_rows.to_string();
        let name_arg = escape_tmux_format(name);

        #[cfg(not(windows))]
        let create_output = tmux_command_output_with_timeout_on_socket(
            &socket_name,
            &[
                "new-session",
                "-d",
                "-s",
                &name_arg,
                "-x",
                &size_columns,
                "-y",
                &size_rows,
            ],
        )
        .ok()?;

        #[cfg(windows)]
        let create_output = new_tmux_command()
            .args([
                "-L",
                &socket_name,
                "new-session",
                "-d",
                "-s",
                &name_arg,
                "-x",
                &size_columns,
                "-y",
                &size_rows,
            ])
            .reliable_output()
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
        #[cfg(not(windows))]
        let verify_output =
            tmux_command_output_with_timeout_on_socket(&socket_name, &["has-session", "-t", name])
                .ok()?;

        #[cfg(windows)]
        let verify_output = new_tmux_command()
            .args(["-L", &socket_name, "has-session", "-t", name])
            .reliable_output()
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
        #[cfg(windows)]
        use ah_process_output::ReliableOutput;
        // Determine the socket name: prefer TMUX_TEST_SOCKET env var (set by
        // start_session), fall back to the convention "test-<session_id>".
        // IMPORTANT: We NEVER target the default tmux server — only isolated
        // test sockets. Falling back to the default server could accidentally
        // kill user sessions running in the dashboard.
        let socket_name =
            std::env::var("TMUX_TEST_SOCKET").unwrap_or_else(|_| format!("test-{}", session_id));

        #[cfg(not(windows))]
        let _ = tmux_command_output_with_timeout_on_socket(
            &socket_name,
            &["kill-session", "-t", session_id],
        );

        #[cfg(windows)]
        let _ = new_tmux_command()
            .args(["-L", &socket_name, "kill-session", "-t", session_id])
            .reliable_output();

        // Reap the tmux server on the isolated test socket. `kill-session`
        // alone leaves the server process running until it auto-exits, and
        // nextest flags that lingering server as a leaked child process (the
        // `integration_tests::tests::pty::test_tmux_comprehensive` LEAK).
        // Send `kill-server` and poll until the socket is dead so every
        // caller of `stop_session` (internal unit tests AND external
        // integration tests via TestSession::Drop) exits cleanly. All steps
        // tolerate failure: `kill-server` is a no-op when no server is
        // running, and the poll simply exits once the socket is dead.
        let _ = new_tmux_command()
            .args(["-L", &socket_name, "kill-server"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let alive = new_tmux_command()
                .args(["-L", &socket_name, "has-session"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !alive || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;
    use ci_skip_tracker::skip_in_ci;
    // OsStr is only referenced by `EnvVarGuard::set`, which is #[cfg(unix)];
    // OsString is used unconditionally (by `EnvVarGuard::previous`).
    #[cfg(unix)]
    use std::ffi::OsStr;
    use std::ffi::OsString;
    use std::io::Write;

    macro_rules! skip_tmux_runtime_tests_on_windows {
        () => {};
    }

    fn use_snapshot_tmux_session() -> bool {
        !cfg!(windows)
    }

    fn unique_session_name(prefix: &str) -> String {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("valid time")
            .as_millis();
        format!("{prefix}-{timestamp}")
    }

    struct TmuxSessionGuard {
        socket: String,
        session_name: String,
    }

    impl TmuxSessionGuard {
        fn new(session_name: &str) -> Self {
            Self {
                socket: resolve_tmux_socket(),
                session_name: session_name.to_string(),
            }
        }

        fn kill(&self) {
            #[cfg(not(windows))]
            {
                let _ = tmux_command_output_with_timeout_on_socket(
                    &self.socket,
                    &["kill-session", "-t", &self.session_name],
                );
            }

            #[cfg(windows)]
            {
                use ah_process_output::ReliableOutput;
                let _ = new_tmux_command()
                    .args(["-L", &self.socket, "kill-session", "-t", &self.session_name])
                    .reliable_output();
            }
        }

        fn exists(&self) -> bool {
            #[cfg(not(windows))]
            {
                tmux_command_status_success(
                    &self.socket,
                    &["has-session", "-t", &self.session_name],
                )
            }

            #[cfg(windows)]
            {
                new_tmux_command()
                    .args(["-L", &self.socket, "has-session", "-t", &self.session_name])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|status| status.success())
                    .unwrap_or(false)
            }
        }
    }

    impl Drop for TmuxSessionGuard {
        fn drop(&mut self) {
            self.kill();
        }
    }

    /// Gives the test a tmux server of its own and reaps it when dropped.
    ///
    /// [`TmuxServerGuard::new`] picks a socket no other test of this process
    /// uses ([`test_socket::unique`]) and makes it the current thread's
    /// socket ([`test_socket::Scope`]), so every [`TmuxMultiplexer`] and
    /// [`tmux_command`] the test creates afterwards reaches a server only this
    /// test uses. Under a plain `cargo test` the tests are threads of one
    /// process; with a server shared between them, one test's cleanup stopped
    /// the server under another that was still running.
    ///
    /// Killing a session does not necessarily kill the server: tmux can keep
    /// the server process alive (e.g. a detached/best-effort-attached session
    /// lingers). A surviving tmux server is a leaked child process — nextest
    /// flags it as a LEAK — so dropping the guard runs
    /// `tmux -L <socket> kill-server` regardless of how the test exits
    /// (success, assertion panic, early return). `kill-server` is idempotent:
    /// it is a no-op (non-zero exit, ignored) when no server is running on the
    /// socket. Only this test's own socket is ever stopped.
    ///
    /// A thread the test spawns does not inherit the choice; it enters
    /// `Scope::enter(guard.socket.clone())` itself.
    struct TmuxServerGuard {
        socket: String,
        _scope: test_socket::Scope,
    }

    impl TmuxServerGuard {
        /// Choose this test's socket and arm the guard. Must be called before
        /// any tmux session is created, so every session the test creates is
        /// on this socket.
        fn new() -> Self {
            let socket = test_socket::unique();
            let scope = test_socket::Scope::enter(socket.clone());
            Self {
                socket,
                _scope: scope,
            }
        }
    }

    impl Drop for TmuxServerGuard {
        fn drop(&mut self) {
            // The scope field is dropped after this body, so the thread keeps
            // resolving to this socket until the server is gone.
            reap_tmux_server(&self.socket);
        }
    }

    /// Kill the tmux server on `socket` and block until it is actually gone.
    ///
    /// `kill-server` is asynchronous: the `tmux` CLI returns as soon as the
    /// shutdown request is delivered, but the daemonized server process needs
    /// a moment to tear down its panes and exit. If the test function returns
    /// while that server is still alive, nextest flags the test as a LEAK
    /// (a surviving tmux server is a leaked child process). So after issuing
    /// `kill-server` we poll `has-session` until the server stops responding,
    /// guaranteeing no tmux process outlives the test.
    ///
    /// All steps tolerate failure: `kill-server` is a no-op when no server is
    /// running, and the poll simply exits once the socket is dead.
    fn reap_tmux_server(socket: &str) {
        #[cfg(windows)]
        use ah_process_output::ReliableOutput;
        // Capture the server PID up-front for the Windows force-kill backstop
        // below. If the server is already gone, this fails harmlessly. The
        // PID is only consulted if the polite kill-server below doesn't take
        // effect within the deadline.
        #[cfg(windows)]
        let server_pid: Option<u32> = new_tmux_command()
            .args(["-L", socket, "display-message", "-p", "#{pid}"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .reliable_output()
            .ok()
            .and_then(|o| {
                if o.status.success() {
                    String::from_utf8_lossy(&o.stdout).trim().parse().ok()
                } else {
                    None
                }
            });

        // Polite shutdown: ask tmux to kill the server, then poll until the
        // socket is unreachable. `has-session` without `-t` fails fast once
        // the server is down.
        let _ = new_tmux_command()
            .args(["-L", socket, "kill-server"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        #[cfg(windows)]
        let mut server_alive_after_deadline = true;
        while std::time::Instant::now() < deadline {
            let alive = new_tmux_command()
                .args(["-L", socket, "has-session"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !alive {
                #[cfg(windows)]
                {
                    server_alive_after_deadline = false;
                }
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }

        // Force-kill backstop on Windows. On Linux/macOS, when the tmux
        // server exits, the OS sends SIGHUP to its pane shells which exit
        // promptly, and the polite path above is enough. On Windows the OS
        // does NOT reap a parent's subprocesses automatically — a tmux pane's
        // shell can outlive the polite kill-server and keep the server's
        // socket alive past our 2s deadline, surfacing as a nextest LEAK.
        // taskkill /T /F walks the full process tree rooted at the captured
        // server PID and terminates it forcefully.
        #[cfg(windows)]
        if server_alive_after_deadline {
            if let Some(pid) = server_pid {
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }

    /// Poll a tmux pane until `marker` appears in its captured content.
    ///
    /// Replaces the brittle "fixed `sleep` then a single `capture-pane`"
    /// pattern: under full-suite parallel load on Windows/MSYS2 an in-pane
    /// `echo` may not have rendered within a fixed sleep window. This
    /// re-captures the pane every `step` until either the marker is found or
    /// `timeout` elapses. The caller still asserts on the returned content, so
    /// the test fails (loudly) if the marker never appears — the assertion is
    /// not weakened, only made resilient to scheduling jitter.
    ///
    /// Returns the most recent pane content captured (so the caller can
    /// include it in an assertion message on failure).
    fn wait_for_pane_marker(pane_target: &str, marker: &str, timeout: Duration) -> String {
        let step = Duration::from_millis(200);
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let capture =
                tmux_command().args(["capture-pane", "-t", pane_target, "-p"]).reliable_output();
            let pane_content = capture
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            if pane_content.contains(marker) {
                return pane_content;
            }
            if std::time::Instant::now() >= deadline {
                return pane_content;
            }
            thread::sleep(step);
        }
    }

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
    /// A detached session must be created with an explicit geometry.
    ///
    /// Without `-x`/`-y` tmux applies `default-size` (80x24), where the fifth
    /// `split-window` fails with "no space for new pane" — so a review that
    /// wants one pane per reviewer cannot start with more than four reviewers.
    #[test]
    #[serial_test::serial(env)]
    fn detached_sessions_are_created_with_an_explicit_geometry() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = EnvVarGuard::unset(TMUX_DETACHED_SIZE_ENV_VAR);
        let args = build_new_session_args("some-session", None, None);

        let x = args.iter().position(|a| a == "-x").expect(
            "new-session must pass -x; a detached session otherwise gets tmux's 80x24 default",
        );
        let y = args.iter().position(|a| a == "-y").expect("new-session must pass -y");

        let columns: u16 = args[x + 1].parse().expect("-x value is a number");
        let rows: u16 = args[y + 1].parse().expect("-y value is a number");

        // Nine reviewers need nine panes. tmux needs roughly two rows per
        // stacked pane plus a separator, so anything near 24 rows cannot work.
        assert!(
            rows >= 64,
            "only {rows} rows: too few for a pane-per-reviewer layout"
        );
        assert!(columns >= 80, "only {columns} columns");
    }

    /// The geometry is overridable, so a caller with different needs does not
    /// have to patch the crate.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn the_detached_geometry_can_be_overridden() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = EnvVarGuard::set(TMUX_DETACHED_SIZE_ENV_VAR, "123x456");
        assert_eq!(detached_session_size(), (123, 456));
    }

    /// A malformed override must fall back to the default rather than produce
    /// an unusable geometry (or a zero, which tmux rejects outright).
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn a_malformed_detached_geometry_falls_back_to_the_default() {
        let _env = crate::test_env::EnvSnapshot::take();
        for bad in ["", "nonsense", "80", "0x24", "80x0", "x24", "80x", "-5x10"] {
            let _guard = EnvVarGuard::set(TMUX_DETACHED_SIZE_ENV_VAR, bad);
            assert_eq!(
                detached_session_size(),
                (TMUX_DETACHED_DEFAULT_COLUMNS, TMUX_DETACHED_DEFAULT_ROWS),
                "{bad:?} should have fallen back to the default geometry"
            );
        }
    }

    /// Geometry parsing accepts both separators and tolerates surrounding
    /// whitespace.
    #[test]
    #[serial_test::parallel(env)]
    fn detached_geometry_parsing_accepts_both_separators() {
        assert_eq!(parse_detached_session_size("200x120"), Some((200, 120)));
        assert_eq!(parse_detached_session_size("200X120"), Some((200, 120)));
        assert_eq!(
            parse_detached_session_size("  200 x 120  "),
            Some((200, 120))
        );
        assert_eq!(parse_detached_session_size("0x0"), None);
    }

    /// End-to-end against a real tmux server: nine panes must fit when created
    /// the way the review coordinator creates them — split the newest pane, then
    /// rebalance — which is the sequence that aborted with "no space for new
    /// pane" before the first reviewer ran.
    ///
    /// Split-only is deliberately measured alongside it: each split halves the
    /// pane it splits, so without a rebalance the count is bounded by the window
    /// geometry, and the assertion below would hold for the wrong reason if the
    /// rebalance silently stopped happening.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn nine_panes_fit_when_split_is_followed_by_a_rebalance() {
        let _env = crate::test_env::EnvSnapshot::take();
        skip_tmux_runtime_tests_on_windows!();
        let _guard = EnvVarGuard::unset(TMUX_DETACHED_SIZE_ENV_VAR);

        let session = unique_session_name("ah-mux-geometry");
        // A socket of our own: never touch a server the user may be attached to.
        let socket = format!("{session}-sock");

        let mut args = vec!["-L".to_string(), socket.clone()];
        args.extend(build_new_session_args(&session, None, None));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let created = std::process::Command::new("tmux")
            .args(&args)
            .reliable_output()
            .expect("tmux new-session runs");
        assert!(
            created.status.success(),
            "could not create the session: {}",
            String::from_utf8_lossy(&created.stderr)
        );

        // Always tear the private server down, even on assertion failure.
        struct ServerGuard(String);
        impl Drop for ServerGuard {
            fn drop(&mut self) {
                let _ = std::process::Command::new("tmux")
                    .args(["-L", &self.0, "kill-server"])
                    .reliable_output();
            }
        }
        let _server = ServerGuard(socket.clone());

        // Nine reviewers is one pane plus eight splits, each followed by a
        // rebalance exactly as `launch_reviewer_panes` does.
        for pane in 1..9 {
            let split = std::process::Command::new("tmux")
                .args(["-L", &socket, "split-window", "-t", &session])
                .reliable_output()
                .expect("tmux split-window runs");
            assert!(
                split.status.success(),
                "split {pane} failed, so a {}-pane layout is impossible: {}",
                pane + 1,
                String::from_utf8_lossy(&split.stderr)
            );
            let balance = std::process::Command::new("tmux")
                .args(["-L", &socket, "select-layout", "-t", &session, "tiled"])
                .reliable_output()
                .expect("tmux select-layout runs");
            assert!(
                balance.status.success(),
                "rebalance after split {pane} failed: {}",
                String::from_utf8_lossy(&balance.stderr)
            );
        }

        let panes = std::process::Command::new("tmux")
            .args(["-L", &socket, "list-panes", "-t", &session])
            .reliable_output()
            .expect("tmux list-panes runs");
        let count = String::from_utf8_lossy(&panes.stdout).lines().count();
        assert_eq!(count, 9, "expected nine panes, got {count}");
    }

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvVarGuard {
        // Only referenced by the `#[cfg(any(target_os = "linux", target_os = "macos"))]`
        // and `#[cfg(unix)]` regression tests below. tmux's fake-shell fixture
        // needs a shebang-executable script, which Windows lacks — see the
        // per-test cfg gates.
        #[cfg(unix)]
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
    #[serial_test::serial(env)]
    fn test_multiplexer_never_contacts_default_server() {
        let _env = crate::test_env::EnvSnapshot::take();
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
            let check = new_tmux_command()
                .args(["-L", &expected_socket, "has-session", "-t", test_name])
                .reliable_output();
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
            let default_check = new_tmux_command()
                .args(["-L", DEFAULT_TMUX_SOCKET, "has-session", "-t", test_name])
                .reliable_output();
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
            let post_stop = new_tmux_command()
                .args(["-L", &expected_socket, "has-session", "-t", test_name])
                .reliable_output();
            assert!(
                post_stop.map(|o| !o.status.success()).unwrap_or(true),
                "session must be killed on the test socket after stop_session"
            );

            // Reap the tmux server on the isolated test socket. `stop_session`
            // only kills the session; the server process can survive and would
            // be flagged as a leaked child process by nextest.
            reap_tmux_server(&expected_socket);
        } else {
            // tmux may not be available in CI — skip gracefully.
            let _ = writeln!(
                log.file,
                "SKIP: tmux not available, start_session returned None"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// #354: tmux expands formats in `new-session -s` and `-c`, so a `#` in a
    /// session name or directory is doubled (`##` is tmux's literal `#`) and
    /// tmux keeps the name and directory exactly; ordinary ones are unchanged.
    #[test]
    #[serial_test::parallel(env)]
    fn build_new_session_args_escape_formats_in_name_and_directory() {
        let mut log = TestLog::new("build_new_session_args_escape_formats_in_name_and_directory");
        let args = build_new_session_args(
            "s#(touch m)#{pane_id}",
            Some(Path::new("/tmp/d#(touch m)")),
            None,
        );
        let plain = build_new_session_args("ah-test_1", Some(Path::new("/tmp/w o-rk")), None);
        let _ = writeln!(log.file, "args={args:?} plain={plain:?}");
        let after = |args: &[String], flag: &str| {
            args.windows(2)
                .find(|pair| pair[0] == flag)
                .map(|pair| pair[1].clone())
                .unwrap_or_default()
        };
        assert_eq!(after(&args, "-s"), "s##(touch m)##{pane_id}", "{args:?}");
        assert_eq!(after(&args, "-c"), "/tmp/d##(touch m)", "{args:?}");
        assert_eq!(after(&plain, "-s"), "ah-test_1", "{plain:?}");
        assert_eq!(after(&plain, "-c"), "/tmp/w o-rk", "{plain:?}");
    }

    /// When env vars exceed the inline limit, `build_new_session_args`
    /// must NOT include `-e` flags and instead produce a launcher script
    /// reference (last arg starts with `sh <temp_dir>/ah-env-`).
    #[test]
    #[serial_test::parallel(env)]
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
        // Use Path::join to properly handle trailing slashes in temp_dir (macOS returns
        // paths like /var/folders/.../T/ with trailing slash).
        let temp_dir = std::env::temp_dir();
        let expected_prefix = format!("sh {}", temp_dir.join("ah-env-").display());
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
    #[serial_test::parallel(env)]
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
        // Use Path::join to properly handle trailing slashes in temp_dir.
        let temp_dir = std::env::temp_dir();
        let script_prefix = format!("sh {}", temp_dir.join("ah-env-").display());
        let has_script = args.iter().any(|a| a.starts_with(&script_prefix));
        assert!(
            !has_script,
            "Small env vars must not use a launcher script; got args: {args:?}"
        );
    }

    /// The launcher script properly escapes single quotes in values.
    #[test]
    #[serial_test::parallel(env)]
    fn env_launcher_script_escapes_single_quotes() {
        let mut log = TestLog::new("env_launcher_script_escapes_single_quotes");

        let env_vars: Vec<(&str, &str)> = vec![("MY_VAR", "it's a test")];
        let path =
            write_env_launcher_script(&env_vars, None).expect("script creation must succeed");
        let content = std::fs::read_to_string(&path).expect("script must be readable");
        let _ = writeln!(log.file, "script:\n{content}");

        // The value must be properly escaped for sh single-quoting.
        assert!(
            content.contains("export MY_VAR='it'\\''s a test'"),
            "Single quotes in values must be escaped; got:\n{content}"
        );

        let _ = std::fs::remove_file(&path);
    }

    /// Large-env pane/window scripts should run the requested command through
    /// the shell instead of only opening an interactive shell.
    #[test]
    #[serial_test::parallel(env)]
    fn env_launcher_script_runs_initial_command_with_remain_on_exit() {
        let mut log = TestLog::new("env_launcher_script_runs_initial_command_with_remain_on_exit");

        let env_vars: Vec<(&str, &str)> = vec![("PATH", "/tmp/bin"), ("SHELL", "/bin/sh")];
        let path = write_env_launcher_script(&env_vars, Some("echo 'hello world'"))
            .expect("script creation must succeed");
        let content = std::fs::read_to_string(&path).expect("script must be readable");
        let _ = writeln!(log.file, "script:\n{content}");

        assert!(
            content.contains("tmux set-option -p remain-on-exit on"),
            "Pane command launcher should preserve remain-on-exit diagnostics; got:\n{content}"
        );
        assert!(
            content.contains("exec '/bin/sh' -lc '"),
            "Pane command launcher should run the initial command through the shell; got:\n{content}"
        );
        assert!(
            content.contains("echo '\\''hello world'\\'''"),
            "the initial command is passed to the shell intact; got:\n{content}"
        );

        let _ = std::fs::remove_file(&path);
    }

    /// The launcher script's command runs in a login shell, whose profile
    /// may export the same variables the task manager set. The task
    /// manager's values win, as they do for an environment small enough to
    /// pass inline: a profile exporting `AH_BIN` made a large-environment
    /// task window run another `ah`
    /// (`issues/2026-11-24-a-local-task-created-with-ah-priority-low-is-intermittently-stored-as-normal-on-linux.org`).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[serial_test::parallel(env)]
    fn env_launcher_script_keeps_its_environment_over_the_login_profile() {
        let mut log =
            TestLog::new("env_launcher_script_keeps_its_environment_over_the_login_profile");
        let Ok(bash) = which::which("bash") else {
            let _ = writeln!(log.file, "skipped: no bash on PATH");
            return;
        };
        let home = tempfile::tempdir().expect("tempdir");
        // What a login bash reads first.
        std::fs::write(
            home.path().join(".bash_profile"),
            "export AH_BIN=/from/the/profile\nexport PROFILE_ONLY=kept\n",
        )
        .expect("write the profile");
        let out = home.path().join("seen");
        let cmd = format!(
            "printf '%s %s' \"$AH_BIN\" \"$PROFILE_ONLY\" > '{}'",
            out.display()
        );
        let bash = bash.to_string_lossy().into_owned();
        let home_dir = home.path().to_string_lossy().into_owned();
        let env_vars: Vec<(&str, &str)> = vec![
            ("SHELL", bash.as_str()),
            ("HOME", home_dir.as_str()),
            ("AH_BIN", "/from/the/task/manager"),
        ];
        let path =
            write_env_launcher_script(&env_vars, Some(&cmd)).expect("script creation must succeed");
        let status = std::process::Command::new("sh")
            .arg(&path)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home.path())
            .status()
            .expect("run the launcher script");
        let seen = std::fs::read_to_string(&out).unwrap_or_default();
        let _ = writeln!(log.file, "status: {status:?}\nseen: {seen}");
        assert_eq!(
            seen, "/from/the/task/manager kept",
            "the task manager's AH_BIN wins over the profile's, and the profile still runs"
        );
    }

    /// Regression for task launches with very long Nix devshell environments:
    /// `tmux new-window -e PATH=...` can exceed tmux's imsg buffer and fail
    /// with "command too long". Large environments must be moved into the
    /// launcher script instead of inlined as `-e` arguments.
    ///
    /// The fake tmux under `bin/tmux` here is a `#!/usr/bin/env bash` script
    /// that logs whatever args were passed. Windows cannot execute such a
    /// script directly (no shebang dispatch, no chmod +x), so the tmux
    /// invocation the driver makes ends up spawning nothing and the log
    /// file the assertion reads never gets written. tmux itself is a
    /// Linux/macOS multiplexer, so this integration path only exists on
    /// those platforms.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[serial_test::serial(env)]
    fn open_window_uses_launcher_script_for_large_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        let mut log = TestLog::new("open_window_uses_launcher_script_for_large_env");

        let temp_root = std::env::temp_dir().join(format!(
            "ah-mux-large-env-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("valid time")
                .as_nanos()
        ));
        let bin_dir = temp_root.join("bin");
        std::fs::create_dir_all(&bin_dir).expect("create fake tmux bin dir");
        let fake_tmux_log = temp_root.join("tmux-args.log");
        let fake_tmux = bin_dir.join("tmux");
        // Written in a forked child so no descriptor open for writing can be
        // inherited by a process another test thread spawns (ETXTBSY).
        ah_test_process_tree::write_executable(
            &fake_tmux,
            format!(
                r#"#!/usr/bin/env bash
printf '%s\n' "$*" >> {}
if [[ "$1" == "-L" ]]; then
  shift 2
fi
case "$1" in
  has-session)
    exit 0
    ;;
  list-sessions)
    exit 0
    ;;
  new-window)
    echo "ah:1.0"
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#,
                shell_single_quote(fake_tmux_log.to_string_lossy().as_ref())
            ),
        )
        .expect("write fake tmux");
        let existing_path = std::env::var_os("PATH").unwrap_or_default();
        let mut path_entries = vec![bin_dir.clone()];
        path_entries.extend(std::env::split_paths(&existing_path));
        let merged_path = std::env::join_paths(path_entries).expect("join PATH");

        let _path_guard = EnvVarGuard::set("PATH", &merged_path);
        let _socket_guard = EnvVarGuard::set("AH_TMUX_SOCKET", "ah-large-env-test");
        let _tmux_guard = EnvVarGuard::unset("TMUX");
        let _tmux_test_socket_guard = EnvVarGuard::unset("TMUX_TEST_SOCKET");

        let long_path = (0..200)
            .map(|i| format!("/nix/store/xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx-pkg-{i}/bin"))
            .collect::<Vec<_>>()
            .join(":");
        let env_vars: Vec<(&str, &str)> = vec![
            ("PATH", long_path.as_str()),
            ("HOME", "/tmp/ah-mux-home"),
            ("SHELL", "/bin/sh"),
        ];

        let tmux = TmuxMultiplexer::with_session_name("ah".to_string());
        let window_id = tmux
            .open_window(&WindowOptions {
                title: Some("large-env"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                init_command: Some("echo OK"),
                focus: false,
                env: Some(env_vars.as_slice()),
            })
            .expect("fake tmux new-window should succeed");
        assert_eq!(window_id, "ah:1");

        let fake_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let _ = writeln!(log.file, "fake tmux log:\n{fake_log}");
        let new_window_line = fake_log
            .lines()
            .find(|line| line.contains("new-window"))
            .expect("fake tmux should record a new-window call");
        assert!(
            !new_window_line.contains(" -e "),
            "large env must not be passed as inline -e args: {new_window_line}"
        );
        assert!(
            new_window_line.contains(" sh "),
            "large env should launch through a temp script: {new_window_line}"
        );

        let _ = std::fs::remove_dir_all(temp_root);
    }

    /// Verifies that version() returns a valid version string when tmux is available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_version_returns_value() {
        // Test that version() returns Some value when tmux is available
        // This is a simple sanity check that the function works
        let mux = TmuxMultiplexer::default();
        let version = mux.version();

        // If tmux is installed, we should get a version
        if new_tmux_command().arg("-V").reliable_output().is_ok() {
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
    #[serial_test::parallel(env)]
    fn test_tmux_multiplexer_creation() {
        let tmux = TmuxMultiplexer::new().unwrap();
        assert_eq!(tmux.id(), "tmux");
        assert_eq!(tmux.session_name, "ah");
    }

    /// Verifies TmuxMultiplexer can be created with custom session name.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tmux_with_custom_session() {
        let tmux = TmuxMultiplexer::with_session_name("custom-session".to_string());
        assert_eq!(tmux.session_name, "custom-session");
    }

    /// Verifies is_available() reports tmux availability correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tmux_availability() {
        let tmux = TmuxMultiplexer::new().unwrap();
        let _available = tmux.is_available();
    }

    /// Verifies ensure_session creates a new tmux session when none exists.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_ensure_creates_session() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let _server_guard = TmuxServerGuard::new();
        let session_name = unique_session_name("test-session-create");
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        if tmux.is_available() {
            // Clean up any existing session first
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);

            // Verify session doesn't exist initially
            let result = tmux.run_tmux_command(&["has-session", "-t", &session_name]);
            assert!(result.is_err()); // Should fail because session doesn't exist

            // Ensure session creates it
            tmux.ensure_session().unwrap();

            // Verify session now exists
            let result = tmux.run_tmux_command(&["has-session", "-t", &session_name]);
            assert!(result.is_ok());

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
        }
    }

    /// Verifies ensure_session is idempotent and does not create duplicates.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_ensure_idempotent() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let _server_guard = TmuxServerGuard::new();
        let session_name = unique_session_name("test-session-idempotent");
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);

            // Create session
            tmux.ensure_session().unwrap();

            // Call ensure_session again - should be idempotent
            tmux.ensure_session().unwrap();

            // Verify session still exists
            let result = tmux.run_tmux_command(&["has-session", "-t", &session_name]);
            assert!(result.is_ok());

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
        }
    }

    /// Verifies window creation with custom title and working directory.
    #[test]
    #[serial_test::parallel(env)]
    fn test_open_window_with_title_and_cwd() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let _server_guard = TmuxServerGuard::new();
        let session_name = unique_session_name("test-win-create");
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        if tmux.is_available() {
            // Clean up any existing session
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);

            let opts = WindowOptions {
                env: None,
                title: Some("my-test-window-001"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: None,
            };

            let window_id = tmux.open_window(&opts).unwrap();
            assert_eq!(window_id, format!("{session_name}:1"));

            // Verify window exists and has correct title
            let windows = tmux.list_windows(Some("my-test-window-001")).unwrap();
            assert_eq!(windows.len(), 1);
            assert_eq!(windows[0], format!("{session_name}:1"));

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
        }
    }

    /// Regression: concurrent task launches must get *stable*, distinct window
    /// refs.
    ///
    /// `open_window` used to pass `new-window -a`, which inserts after the
    /// session's current window and renumbers everything at or past that index.
    /// Task panes are created detached, so the current window never advances
    /// past 0 and every launch landed on index 1 — each new window displacing
    /// the previous one. `open_window` therefore returned `<session>:1` for
    /// every call, and the refs callers had already persisted for earlier
    /// sessions (`register_external_session`'s `window_ref` / `pane_ref`) went
    /// on pointing at index 1, which now belonged to a *different* agent.
    #[test]
    #[serial_test::parallel(env)]
    fn open_window_ids_are_distinct_and_stable_across_launches() {
        skip_tmux_runtime_tests_on_windows!();
        skip_in_ci!("tmux not available in CI environment");

        let _server_guard = TmuxServerGuard::new();
        let session_name = unique_session_name("test-win-stable-ids");
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        if !tmux.is_available() {
            return;
        }
        let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);

        let titles = ["stable-ids-a", "stable-ids-b", "stable-ids-c"];
        let mut ids = Vec::new();
        for title in titles {
            let opts = WindowOptions {
                env: None,
                title: Some(title),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                // Detached, exactly as task launches are created: this is what
                // kept tmux's "current window" pinned at index 0.
                focus: false,
                init_command: None,
            };
            ids.push(tmux.open_window(&opts).expect("open_window must succeed"));
        }

        let unique: std::collections::HashSet<&String> = ids.iter().collect();
        assert_eq!(
            unique.len(),
            ids.len(),
            "each launch must get its own window ref; got {ids:?}"
        );

        // And the refs must still resolve to the window they were handed out
        // for — the earlier ones must not have been renumbered out from under
        // their owners.
        for (title, id) in titles.iter().zip(&ids) {
            let windows = tmux.list_windows(Some(title)).expect("list_windows must succeed");
            assert_eq!(
                windows,
                vec![id.clone()],
                "window {title} must still live at the ref open_window returned ({id}); all ids: {ids:?}"
            );
        }

        let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
    }

    /// Verifies window can be opened with focus enabled.
    #[test]
    #[serial_test::parallel(env)]
    fn test_open_window_focus() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let _server_guard = TmuxServerGuard::new();
        let session_name = unique_session_name("test-win-focus");
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);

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
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
        }
    }

    /// Verifies horizontal pane splitting creates two side-by-side panes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_split_pane_horizontal() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-split-h-{}", timestamp);
        let _server_guard = TmuxServerGuard::new();
        if TmuxMultiplexer::default().is_available() {
            let use_snapshot_session = use_snapshot_tmux_session();
            if use_snapshot_session {
                // Start continuous tmux session for visual testing.
                let _ = snapshot_testing::start_continuous_session(&session_name);
                std::thread::sleep(Duration::from_millis(300));
            }

            let tmux = if use_snapshot_session {
                TmuxMultiplexer::with_existing_session(session_name.to_string())
            } else {
                TmuxMultiplexer::with_session_name(session_name.to_string())
            };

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

            let initial_pane = tmux
                .list_panes(&window_id)
                .unwrap()
                .into_iter()
                .next()
                .expect("horizontal split window must start with one pane");

            // Run command in initial pane
            tmux.run_command(
                &initial_pane,
                "echo 'Left pane content'",
                &CommandOptions::default(),
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: before split
            if use_snapshot_session {
                if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                    snapshot_testing::assert_snapshot_optional("before_split_horizontal", snapshot);
                }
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
            if use_snapshot_session {
                if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                    snapshot_testing::assert_snapshot_optional("after_split_horizontal", snapshot);
                }
            }

            // Verify both panes exist
            let panes = tmux.list_panes(&window_id).unwrap();
            assert_eq!(panes.len(), 2);
            // Just verify the panes have the correct session prefix - exact numbering may vary
            assert!(panes.iter().all(|p| p.starts_with(&format!("{}:", session_name))));

            // Clean up
            if use_snapshot_session {
                let _ = snapshot_testing::stop_continuous_session_by_name(&session_name);
            } else {
                let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
            }
        }
    }

    /// Verifies vertical pane splitting creates two stacked panes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_split_pane_vertical() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let mut log = TestLog::new("tmux_test_split_pane_vertical");
        let _server_guard = TmuxServerGuard::new();
        let session_name = unique_session_name("test-split-v");
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        if tmux.is_available() {
            let _ = writeln!(log.file, "session={session_name}");
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);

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
            let _ = writeln!(log.file, "window_id={window_id}");

            let initial_pane = tmux
                .list_panes(&window_id)
                .unwrap()
                .into_iter()
                .next()
                .expect("vertical split window must start with one pane");
            let _ = writeln!(log.file, "initial_pane={initial_pane}");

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
            let _ = writeln!(log.file, "new_pane={new_pane}");

            assert!(new_pane.starts_with(&format!("{session_name}:")));

            // Verify both panes exist
            let panes = tmux.list_panes(&window_id).unwrap();
            let _ = writeln!(log.file, "panes={panes:?}");
            assert_eq!(panes.len(), 2);
            assert!(panes.contains(&initial_pane));
            assert!(panes.contains(&new_pane));

            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
        }
    }

    /// Verifies pane splitting with an initial command execution.
    #[test]
    #[serial_test::parallel(env)]
    fn test_split_pane_with_initial_command() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let _server_guard = TmuxServerGuard::new();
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

    /// `respawn_pane` replaces the pane's process in place
    /// (`specs/Live-Upgrades.md` § Restart in place, OD-3): the pane keeps its
    /// id, its process is a new one, and that process runs the given command
    /// with the given environment, in the given directory.
    #[test]
    #[serial_test::parallel(env)]
    fn respawn_pane_replaces_the_process_in_place() {
        skip_tmux_runtime_tests_on_windows!();
        skip_in_ci!("tmux not available in CI environment");

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-respawn-{timestamp}");
        let _server_guard = TmuxServerGuard::new();
        if !TmuxMultiplexer::default().is_available() {
            return;
        }
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        let window_id = tmux
            .open_window(&WindowOptions {
                env: None,
                title: Some("respawn-test"),
                cwd: Some(Path::new("/tmp")),
                profile: None,
                focus: false,
                init_command: Some("sleep 300"),
            })
            .unwrap();
        let pane_id = format!("{window_id}.0");
        let pane_pid = |tmux: &TmuxMultiplexer| {
            tmux.run_tmux_command(&["display-message", "-p", "-t", &pane_id, "#{pane_pid}"])
                .unwrap()
                .trim()
                .to_string()
        };
        let before = pane_pid(&tmux);

        let dir = tempfile::tempdir().unwrap();
        tmux.respawn_pane(
            &pane_id,
            "sh -c 'echo respawned-with-$LU_RESPAWN_MARK-in-$(pwd); exec sleep 300'",
            &CommandOptions {
                cwd: Some(dir.path()),
                env: Some(&[("LU_RESPAWN_MARK", "carried")]),
            },
        )
        .unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let screen = loop {
            let screen = tmux.run_tmux_command(&["capture-pane", "-p", "-t", &pane_id]).unwrap();
            if screen.contains("respawned-with-") || std::time::Instant::now() >= deadline {
                break screen;
            }
            thread::sleep(Duration::from_millis(100));
        };
        let after = pane_pid(&tmux);
        let panes = tmux.list_panes(&window_id).unwrap();
        let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);

        assert!(panes.contains(&pane_id), "the pane keeps its id: {panes:?}");
        assert_ne!(before, after, "the pane runs a new process");
        let canonical = dir.path().canonicalize().unwrap();
        assert!(
            screen.contains(&format!(
                "respawned-with-carried-in-{}",
                canonical.display()
            )) || screen.contains(&format!(
                "respawned-with-carried-in-{}",
                dir.path().display()
            )),
            "the new process runs the command with the given environment, in the given \
             directory: {screen}"
        );
    }

    /// Verifies command execution and text sending to panes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_run_command_and_send_text() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-cmd-{}", timestamp);
        let _server_guard = TmuxServerGuard::new();
        if TmuxMultiplexer::default().is_available() {
            let use_snapshot_session = use_snapshot_tmux_session();
            if use_snapshot_session {
                let _ = snapshot_testing::start_continuous_session(&session_name);
                std::thread::sleep(Duration::from_millis(300));
            }

            let tmux = if use_snapshot_session {
                TmuxMultiplexer::with_existing_session(session_name.to_string())
            } else {
                TmuxMultiplexer::with_session_name(session_name.to_string())
            };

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
            if use_snapshot_session {
                if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                    snapshot_testing::assert_snapshot_optional("after_run_command", snapshot);
                }
            }

            // Send text
            tmux.send_text(&pane_id, "some input text").unwrap();
            std::thread::sleep(Duration::from_millis(200));

            // Strategic snapshot: after sending text
            if use_snapshot_session {
                if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                    snapshot_testing::assert_snapshot_optional("after_send_text", snapshot);
                }
            }

            // Commands should not fail - we can't easily verify output without pexpect
            // but we can verify the pane still exists
            let panes = tmux.list_panes(&window_id).unwrap();
            assert!(!panes.is_empty());

            // Clean up
            if use_snapshot_session {
                let _ = snapshot_testing::stop_continuous_session_by_name(&session_name);
            } else {
                let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
            }
        }
    }

    /// Verifies window and pane focus switching operations.
    #[test]
    #[serial_test::parallel(env)]
    fn test_focus_window_and_pane() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let _server_guard = TmuxServerGuard::new();
        let session_name = unique_session_name("test-focus");
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        if tmux.is_available() {
            // Clean up
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);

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
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
        }
    }

    /// Verifies window listing with optional title filtering.
    #[test]
    #[serial_test::parallel(env)]
    fn test_list_windows_filtering() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let _server_guard = TmuxServerGuard::new();
        let session_name = unique_session_name("test-list-win");
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        if tmux.is_available() {
            // Aggressive cleanup - kill any existing session and all windows
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);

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
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
        }
    }

    /// Verifies error handling for operations on non-existent sessions.
    #[test]
    #[serial_test::parallel(env)]
    fn test_error_handling_invalid_session() {
        skip_tmux_runtime_tests_on_windows!();
        let tmux = TmuxMultiplexer::with_session_name("nonexistent-session".to_string());
        if tmux.is_available() {
            // Detached sessions have no active client to focus, so focusing is a no-op.
            let invalid_window = "nonexistent-session:1".to_string();
            let result = tmux.focus_window(&invalid_window);
            assert!(result.is_ok());
        }
    }

    /// Verifies graceful error handling for operations on invalid panes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_error_handling_invalid_pane() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");
        let mut log = TestLog::new("test_error_handling_invalid_pane");
        let _server_guard = TmuxServerGuard::new();

        let session_name = unique_session_name("test-error-pane");
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        if tmux.is_available() {
            // Clean up
            let _ = writeln!(log.file, "cleanup existing session");
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);

            let _ = writeln!(log.file, "opening test window");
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
            let _ = writeln!(log.file, "window_id={window_id}");

            // Detached sessions have no active client to focus, so focusing is a no-op
            // even if the pane target is invalid.
            let _ = writeln!(log.file, "focusing invalid pane");
            let result = tmux.focus_pane(&format!("{}.999", window_id));
            let _ = writeln!(log.file, "focus result={result:?}");
            assert!(result.is_ok());

            // Try to send text to non-existent pane
            let _ = writeln!(log.file, "sending text to invalid pane");
            let result = tmux.send_text(&format!("{}.999", window_id), "test");
            let _ = writeln!(log.file, "send_text result={result:?}");
            assert!(result.is_err());

            // Clean up
            let _ = writeln!(log.file, "cleanup session");
            let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
        }
    }

    /// Verifies creation of a complex 3-pane layout (editor, agent, logs).
    #[test]
    #[serial_test::parallel(env)]
    fn test_complex_layout_creation() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");
        let mut log = TestLog::new("test_complex_layout_creation");

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-complex-{}", timestamp);
        let _ = writeln!(log.file, "session_name={session_name}");
        let _server_guard = TmuxServerGuard::new();
        if TmuxMultiplexer::default().is_available() {
            let use_snapshot_session = use_snapshot_tmux_session();
            let _ = writeln!(log.file, "use_snapshot_session={use_snapshot_session}");
            if use_snapshot_session {
                let _ = writeln!(log.file, "starting continuous snapshot session");
                let _ = snapshot_testing::start_continuous_session(&session_name);
                std::thread::sleep(Duration::from_millis(300));
            }

            let tmux = if use_snapshot_session {
                TmuxMultiplexer::with_existing_session(session_name.to_string())
            } else {
                TmuxMultiplexer::with_session_name(session_name.to_string())
            };
            let _ = writeln!(log.file, "tmux initialized");

            // Create window
            let _ = writeln!(log.file, "opening window");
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
            let _ = writeln!(log.file, "window_id={window_id}");

            let _ = writeln!(log.file, "listing initial panes");
            let pane0 = tmux
                .list_panes(&window_id)
                .unwrap()
                .into_iter()
                .next()
                .expect("complex layout window must start with one pane");
            let _ = writeln!(log.file, "pane0={pane0}");

            // Run initial command in editor pane
            let _ = writeln!(log.file, "running editor pane command");
            tmux.run_command(&pane0, "echo 'editor pane'", &CommandOptions::default())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));
            let _ = writeln!(log.file, "editor pane command finished");

            // Strategic snapshot: initial single pane
            if use_snapshot_session {
                let _ = writeln!(log.file, "capturing initial snapshot");
                if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                    snapshot_testing::assert_snapshot_optional("complex_layout_initial", snapshot);
                }
            }

            // Create a 3-pane layout: editor (left), agent (top-right), logs (bottom-right)
            let _ = writeln!(log.file, "splitting horizontal from pane0");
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
            let _ = writeln!(log.file, "agent_pane={agent_pane}");

            // Run command in agent pane
            let _ = writeln!(log.file, "running agent pane command");
            tmux.run_command(&agent_pane, "echo 'agent pane'", &CommandOptions::default())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));
            let _ = writeln!(log.file, "agent pane command finished");

            // Strategic snapshot: after first split (2 panes)
            if use_snapshot_session {
                let _ = writeln!(log.file, "capturing two-pane snapshot");
                if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                    snapshot_testing::assert_snapshot_optional(
                        "complex_layout_two_panes",
                        snapshot,
                    );
                }
            }

            let _ = writeln!(log.file, "splitting vertical from agent pane");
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
            let _ = writeln!(log.file, "logs_pane={logs_pane}");

            // Run command in logs pane
            let _ = writeln!(log.file, "running logs pane command");
            tmux.run_command(&logs_pane, "echo 'logs pane'", &CommandOptions::default())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));
            let _ = writeln!(log.file, "logs pane command finished");

            // Strategic snapshot: final 3-pane layout
            if use_snapshot_session {
                let _ = writeln!(log.file, "capturing final snapshot");
                if let Ok(snapshot) = snapshot_testing::snapshot_continuous_session() {
                    snapshot_testing::assert_snapshot_optional("complex_layout_final", snapshot);
                }
            }

            // Verify all panes exist
            let _ = writeln!(log.file, "listing final panes");
            let panes = tmux.list_panes(&window_id).unwrap();
            let _ = writeln!(log.file, "final panes={panes:?}");
            assert_eq!(panes.len(), 3);
            assert!(panes.contains(&pane0));
            assert!(panes.contains(&agent_pane));
            assert!(panes.contains(&logs_pane));

            // Clean up
            if use_snapshot_session {
                let _ = writeln!(log.file, "stopping continuous snapshot session");
                let _ = snapshot_testing::stop_continuous_session_by_name(&session_name);
            } else {
                let _ = writeln!(log.file, "killing tmux session");
                let _ = tmux.run_tmux_command(&["kill-session", "-t", &session_name]);
            }
            let _ = writeln!(log.file, "cleanup complete");
        }
    }

    /// Verifies that different sessions are properly isolated.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_isolation() {
        skip_tmux_runtime_tests_on_windows!();
        // Skip tmux tests in CI environments where tmux is not available
        skip_in_ci!("tmux not available in CI environment");

        let _server_guard = TmuxServerGuard::new();
        let session1 = unique_session_name("session1");
        let session2 = unique_session_name("session2");
        let tmux1 = TmuxMultiplexer::with_session_name(session1.clone());
        let tmux2 = TmuxMultiplexer::with_session_name(session2.clone());

        if tmux1.is_available() && tmux2.is_available() {
            // Clean up both sessions aggressively
            let _ = tmux1.run_tmux_command(&["kill-session", "-t", &session1]);
            let _ = tmux2.run_tmux_command(&["kill-session", "-t", &session2]);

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
            assert!(windows1.iter().all(|w| w.starts_with(&format!("{session1}:"))));
            assert!(windows2.iter().all(|w| w.starts_with(&format!("{session2}:"))));

            // Clean up
            let _ = tmux1.run_tmux_command(&["kill-session", "-t", &session1]);
            let _ = tmux2.run_tmux_command(&["kill-session", "-t", &session2]);
        }
    }

    /// Verifies correct error behavior when tmux is not available.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::serial(env)]
    fn test_start_session_creates_new_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        skip_tmux_runtime_tests_on_windows!();
        skip_in_ci!("tmux not available in CI environment");

        let mut log = TestLog::new("test_start_session_creates_new_session");
        let tmux_check = TmuxMultiplexer::with_session_name("dummy".into());
        if !tmux_check.is_available() {
            return;
        }

        // Run on a tmux server of this test's own, reaped when the test ends.
        let _server_guard = TmuxServerGuard::new();
        let _tmux_env_guard = EnvVarGuard::unset("TMUX");

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-create-{}", ts);
        let session_guard = TmuxSessionGuard::new(&session_name);
        let _ = writeln!(log.file, "session_name={session_name}");
        let _ = writeln!(log.file, "socket={}", session_guard.socket);

        // Ensure clean slate on the test's own socket (see
        // `TmuxServerGuard`).
        session_guard.kill();

        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        let opts = WindowOptions {
            cwd: Some(Path::new("/tmp")),
            ..Default::default()
        };
        let result =
            tmux.start_session(&session_name, Some("echo hello-start-session-test"), &opts);
        let _ = writeln!(log.file, "start_session result: {result:?}");
        assert!(
            result.is_ok(),
            "start_session should create a detached session in non-interactive tests: {result:?}"
        );

        assert!(
            session_guard.exists(),
            "start_session must create a detached tmux session before attempting attach"
        );

        // Clean up: kill the whole server (not just the session). `kill-session`
        // is enough on Unix where attached clients detach automatically when
        // their session disappears, but on Windows MSYS2 tmux we have observed
        // races where the worker thread's `start_session` is still in its
        // setup phase (`new-session` -> `wait_for_session_ready` -> `send-keys`)
        // at the moment the test issues cleanup.  Tearing the server down
        // immediately frees any pending wait loop inside `start_session`
        // via the bounded `wait_for_session_ready` timeout.
        let _ = tmux_command()
            .args(["kill-server"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// Verifies that `start_session` does NOT create a duplicate when the
    /// session already exists.
    #[test]
    #[serial_test::parallel(env)]
    fn test_start_session_no_duplicate_for_existing_session() {
        skip_tmux_runtime_tests_on_windows!();
        skip_in_ci!("tmux not available in CI environment");

        let tmux_check = TmuxMultiplexer::with_session_name("dummy".into());
        if !tmux_check.is_available() {
            return;
        }

        // Run on a tmux server of this test's own, reaped when the test ends.
        let server_guard = TmuxServerGuard::new();

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-exist-{}", ts);
        let session_guard = TmuxSessionGuard::new(&session_name);

        // Pre-create the session on the isolated test socket.
        session_guard.kill();
        let create = tmux_command()
            .args(["new-session", "-d", "-s", &session_name])
            .reliable_output()
            .expect("tmux new-session should succeed");
        assert!(
            create.status.success(),
            "pre-creating session failed: {}",
            String::from_utf8_lossy(&create.stderr)
        );

        // Count how many sessions match our name.
        let count_sessions = || -> usize {
            let name = session_name.clone();
            tmux_command()
                .args(["list-sessions", "-F", "#{session_name}"])
                .reliable_output()
                .map(|o| String::from_utf8_lossy(&o.stdout).lines().filter(|l| *l == name).count())
                .unwrap_or(0)
        };
        let before = count_sessions();

        // Run start_session — it should detect the existing session and skip
        // creation.
        let name_for_thread = session_name.clone();
        let socket_for_thread = server_guard.socket.clone();
        let handle = thread::spawn(move || {
            // The test's socket choice is per thread; this one makes it too.
            let _socket = test_socket::Scope::enter(socket_for_thread);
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

        // Clean up before joining to unblock an in-flight attach, then clean
        // again after the worker returns. Under workspace-wide load the worker
        // may not check for the pre-created session until after this first kill,
        // then create the session itself; the guard catches that late-create
        // path so repeated default-profile runs do not accumulate tmux servers.
        session_guard.kill();
        let _ = handle.join();
        session_guard.kill();
        assert!(
            !session_guard.exists(),
            "test must not leave tmux session {} on socket {}",
            session_name,
            session_guard.socket
        );
    }

    /// Verifies that the initial command is sent to the session when creating
    /// a new one.  We check the pane content for a marker string.
    #[test]
    #[serial_test::serial(env)]
    fn test_start_session_sends_initial_command() {
        let _env = crate::test_env::EnvSnapshot::take();
        skip_tmux_runtime_tests_on_windows!();
        skip_in_ci!("tmux not available in CI environment");

        let mut log = TestLog::new("test_start_session_sends_initial_command");
        let tmux_check = TmuxMultiplexer::with_session_name("dummy".into());
        if !tmux_check.is_available() {
            return;
        }

        // Run on a tmux server of this test's own, reaped when the test ends
        // regardless of how it exits, so no server is leaked into nextest.
        let _server_guard = TmuxServerGuard::new();
        let _tmux_env_guard = EnvVarGuard::unset("TMUX");

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-cmd-{}", ts);
        let marker = format!("START_SESSION_MARKER_{}", ts);
        let session_guard = TmuxSessionGuard::new(&session_name);
        let _ = writeln!(log.file, "session_name={session_name}");
        let _ = writeln!(log.file, "socket={}", session_guard.socket);
        let _ = writeln!(log.file, "marker={marker}");

        session_guard.kill();
        let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
        let opts = WindowOptions {
            cwd: Some(Path::new("/tmp")),
            ..Default::default()
        };
        let result = tmux.start_session(&session_name, Some(&format!("echo {}", marker)), &opts);
        let _ = writeln!(log.file, "start_session result: {result:?}");
        assert!(
            result.is_ok(),
            "start_session should create the session and send the initial command: {result:?}"
        );
        assert!(
            session_guard.exists(),
            "Session was not created — cannot verify command sending"
        );

        // Poll the pane until the echo'd marker renders. A fixed sleep is not
        // reliable: under full-suite parallel load on Windows/MSYS2 the shell
        // inside the pane may not have run the `echo` within any fixed window.
        let pane_target = format!("{}:0.0", session_name);
        let pane_content = wait_for_pane_marker(&pane_target, &marker, Duration::from_secs(10));

        assert!(
            pane_content.contains(&marker),
            "pane content should contain the marker from the initial command.\n\
             Expected marker: {marker}\nPane content:\n{pane_content}"
        );

        // Clean up.
        session_guard.kill();
    }

    /// Regression: recover when the selected tmux socket path exists but is
    /// stale/dead. Start-up should clean it and proceed instead of failing.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn test_start_session_recovers_from_stale_socket_file() {
        use std::os::unix::net::UnixListener;
        let _env = crate::test_env::EnvSnapshot::take();

        let mut log = TestLog::new("test_start_session_recovers_from_stale_socket_file");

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
            .reliable_output()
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
        // Written in a forked child so no descriptor open for writing can be
        // inherited by a process another test thread spawns (ETXTBSY).
        ah_test_process_tree::write_executable(&fake_tmux, script).expect("write fake tmux script");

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

    /// Bug D regression: `balance_panes` must issue
    /// `tmux select-layout -t <window> tiled` so callers like
    /// `ah review codebase --multiplexer tmux` can re-balance the recursive
    /// 50/50 splits that otherwise leave reviewer panes 2 cols wide and
    /// unreadable. Verified at the multiplexer layer via the fake-tmux
    /// harness — no real tmux server required, no CI gate.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn balance_panes_emits_select_layout_tiled() {
        let _env = crate::test_env::EnvSnapshot::take();

        let mut log = TestLog::new("balance_panes_emits_select_layout_tiled");

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("valid system time")
            .as_nanos();
        let temp_root =
            std::path::PathBuf::from(format!("/tmp/ahmux-bp-{}-{}", std::process::id(), unique));
        let bin_dir = temp_root.join("bin");
        std::fs::create_dir_all(&bin_dir).expect("create fake bin dir");

        let fake_tmux_log = temp_root.join("fake-tmux.log");
        let fake_tmux = bin_dir.join("tmux");
        // Minimal fake tmux that handles version probes and logs every
        // invocation. `balance_panes` only calls `select-layout`, but the
        // multiplexer's `is_available()` check probes with `-V` first.
        let script = r#"#!/usr/bin/env bash
set -euo pipefail
echo "$*" >> "${AH_TEST_TMUX_LOG}"
args=("$@")
if [[ "${#args[@]}" -ge 2 && "${args[0]}" == "-L" ]]; then
  args=("${args[@]:2}")
fi
case "${args[0]:-}" in
  -V)
    echo "tmux 9.9"
    ;;
esac
exit 0
"#;
        // Written in a forked child so no descriptor open for writing can be
        // inherited by a process another test thread spawns (ETXTBSY).
        ah_test_process_tree::write_executable(&fake_tmux, script).expect("write fake tmux script");

        let path_os = std::env::var_os("PATH").unwrap_or_default();
        let mut path_entries: Vec<std::path::PathBuf> = vec![bin_dir.clone()];
        path_entries.extend(std::env::split_paths(&path_os));
        let merged_path = std::env::join_paths(path_entries).expect("join PATH entries");

        let _path_guard = EnvVarGuard::set("PATH", &merged_path);
        let _tmux_tmpdir_guard = EnvVarGuard::set("TMUX_TMPDIR", &temp_root);
        let _tmux_guard = EnvVarGuard::unset("TMUX");
        let _fake_log_guard = EnvVarGuard::set("AH_TEST_TMUX_LOG", &fake_tmux_log);

        let tmux = TmuxMultiplexer::with_session_name("balance-panes-session".to_string());
        let window_id: WindowId = "balance-panes-session:1".to_string();
        let result = tmux.balance_panes(&window_id);
        assert!(
            result.is_ok(),
            "balance_panes should succeed; got {result:?}"
        );

        let fake_log_contents = std::fs::read_to_string(&fake_tmux_log)
            .unwrap_or_else(|_| "<missing fake tmux log>".to_string());
        let _ = writeln!(
            log.file,
            "fake_tmux_log={}\n{}",
            fake_tmux_log.display(),
            fake_log_contents
        );

        // The actual command the fix must emit. If this ever fails because
        // tmux's `select-layout` switched argument order, the bundled tmux
        // docs in this repo's specs are the source of truth.
        let select_layout_line = fake_log_contents
            .lines()
            .find(|line| line.contains("select-layout"))
            .unwrap_or_else(|| {
                panic!(
                    "fake tmux log should contain a select-layout invocation:\n{fake_log_contents}"
                )
            });
        assert!(
            select_layout_line.contains("-t"),
            "select-layout must scope to the window via -t: {select_layout_line:?}"
        );
        assert!(
            select_layout_line.contains(&window_id),
            "select-layout must target window {window_id:?}: {select_layout_line:?}"
        );
        assert!(
            select_layout_line.contains("tiled"),
            "select-layout must request the tiled preset: {select_layout_line:?}"
        );
    }

    /// Regression: `open_window` must recover from a stale `agent-harbor` tmux
    /// socket the same way `start_session` does. Without recovery,
    /// `ah review --multiplexer tmux` (which calls `open_window` per reviewer)
    /// fails the entire campaign with `server exited unexpectedly` whenever a
    /// previous run left a dead socket behind.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn test_open_window_recovers_from_stale_socket_file() {
        use std::os::unix::net::UnixListener;
        let _env = crate::test_env::EnvSnapshot::take();

        let mut log = TestLog::new("test_open_window_recovers_from_stale_socket_file");

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("valid system time")
            .as_nanos();
        let temp_root =
            std::path::PathBuf::from(format!("/tmp/ahmux-ow-{}-{}", std::process::id(), unique));
        let bin_dir = temp_root.join("bin");
        let state_dir = temp_root.join("state");
        std::fs::create_dir_all(&bin_dir).expect("create fake bin dir");
        std::fs::create_dir_all(&state_dir).expect("create fake state dir");

        let uid = Command::new("id")
            .arg("-u")
            .reliable_output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .expect("resolve uid");
        let socket_dir = temp_root.join(format!("tmux-{}", uid));
        std::fs::create_dir_all(&socket_dir).expect("create fake socket dir");

        let socket_name = format!("ahow{}", std::process::id());
        let stale_socket_path = socket_dir.join(&socket_name);
        let stale_listener = UnixListener::bind(&stale_socket_path).expect("create stale socket");
        drop(stale_listener);
        assert!(
            stale_socket_path.exists(),
            "precondition: stale socket must exist"
        );

        let fake_tmux_log = temp_root.join("fake-tmux.log");
        let fake_tmux = bin_dir.join("tmux");
        // The fake tmux behaves like a real tmux server bound to a dead socket
        // file: every command that would otherwise contact the server fails
        // with "server exited unexpectedly" as long as the socket file is
        // present. Once the socket file is removed by the production cleanup
        // path, subsequent `new-session`/`new-window`/`list-sessions` calls
        // succeed and the synthetic state file tracks the live session.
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
      echo "ah:1"
      exit 0
    fi
    echo "no server running on $socket_path" >&2
    exit 1
    ;;
  has-session)
    if [[ -S "$socket_path" ]]; then
      echo "server exited unexpectedly" >&2
      exit 1
    fi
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
  new-window)
    if [[ -S "$socket_path" ]]; then
      echo "server exited unexpectedly" >&2
      exit 1
    fi
    if [[ ! -f "$session_file" ]]; then
      echo "session not found" >&2
      exit 1
    fi
    # Emit a realistic pane id so production parsing succeeds.
    echo "ah:1.0"
    exit 0
    ;;
  send-keys|attach-session|kill-session|kill-server|display-message|list-windows|list-panes|select-window|select-pane|split-window|select-layout|set-option)
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#;
        // Written in a forked child so no descriptor open for writing can be
        // inherited by a process another test thread spawns (ETXTBSY).
        ah_test_process_tree::write_executable(&fake_tmux, script).expect("write fake tmux script");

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

        let tmux = TmuxMultiplexer::with_session_name("ah".to_string());
        let opts = WindowOptions {
            title: Some("regression-window"),
            cwd: Some(std::path::Path::new("/tmp")),
            ..Default::default()
        };
        let result = tmux.open_window(&opts);
        assert!(
            result.is_ok(),
            "open_window should recover from stale socket; got: {result:?}"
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
            fake_log_contents.contains("new-window"),
            "open_window should reach new-window after stale-socket recovery"
        );
        assert!(
            fake_log_contents.contains("new-session"),
            "ensure_session should still create the management session after cleanup"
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
    #[serial_test::serial(env)]
    fn test_start_session_already_inside_target_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        skip_tmux_runtime_tests_on_windows!();
        skip_in_ci!("tmux not available in CI environment");

        let tmux_check = TmuxMultiplexer::with_session_name("dummy".into());
        if !tmux_check.is_available() {
            return;
        }

        // Run on a tmux server of this test's own, reaped when the test ends.
        let _server_guard = TmuxServerGuard::new();

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name = format!("test-ss-inside-{}", ts);
        let marker = format!("INSIDE_SESSION_MARKER_{}", ts);

        // Clean slate — use tmux_command() to target the isolated socket.
        let _ = tmux_command().args(["kill-session", "-t", &session_name]).reliable_output();

        // Create a detached session that we'll pretend to be "inside".
        let create = tmux_command()
            .args(["new-session", "-d", "-s", &session_name])
            .reliable_output()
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
            .reliable_output()
            .expect("tmux display-message should work");

        if !display_output.status.success() {
            let _ = tmux_command().args(["kill-session", "-t", &session_name]).reliable_output();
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

        // Poll for the marker to appear in the pane content. The shell inside
        // the tmux session may take a while to initialise (especially under
        // Nix/direnv) and may be starved under full-suite parallel load, so a
        // fixed sleep is not reliable.
        let pane_target = format!("{}:0.0", session_name);
        let pane_content = wait_for_pane_marker(&pane_target, &marker, Duration::from_secs(15));

        assert!(
            pane_content.contains(&marker),
            "Command should have been sent to the current session.\n\
             Expected marker: {marker}\nPane content:\n{pane_content}"
        );

        // Clean up.
        let _ = tmux_command().args(["kill-session", "-t", &session_name]).reliable_output();
    }

    /// Verifies that `start_session` returns immediately when inside ANY
    /// tmux session, regardless of the session name.
    #[test]
    #[serial_test::serial(env)]
    fn test_start_session_inside_different_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        skip_tmux_runtime_tests_on_windows!();
        skip_in_ci!("tmux not available in CI environment");

        let tmux_check = TmuxMultiplexer::with_session_name("dummy".into());
        if !tmux_check.is_available() {
            return;
        }

        // Run on a tmux server of this test's own, reaped when the test ends.
        let _server_guard = TmuxServerGuard::new();

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let session_name_1 = format!("test-ss-diff-1-{}", ts);
        let session_name_2 = format!("test-ss-diff-2-{}", ts);

        // Clean slate — use tmux_command() to target the isolated socket.
        let _ = tmux_command().args(["kill-session", "-t", &session_name_1]).reliable_output();
        let _ = tmux_command().args(["kill-session", "-t", &session_name_2]).reliable_output();

        // Create session 1 (the one we're "inside").
        let create1 = tmux_command()
            .args(["new-session", "-d", "-s", &session_name_1])
            .reliable_output()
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
            .reliable_output()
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
        let _ = tmux_command().args(["kill-session", "-t", &session_name_1]).reliable_output();

        assert!(
            !has_session_2,
            "start_session should NOT create a new session when already inside any tmux session"
        );
    }

    // -- is_session_attached / has_session_on_socket tests ---------------------

    /// Verifies that `is_session_attached` returns false for a socket that
    /// doesn't exist (no tmux server is running on it).
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn session_detection_on_live_detached_session() {
        skip_in_ci!("tmux not available in CI environment");
        let mut log = TestLog::new("session_detection_on_live_detached_session");

        let socket = format!("ah-test-detect-{}", std::process::id());
        let session = "detect-test";

        // Create a detached session on an isolated socket. Redirect all stdio
        // to null: `new-session -d` daemonizes a tmux *server* that inherits
        // the spawning process's file descriptors. If it inherited the test's
        // stdout/stderr pipe, the server would keep that pipe open after the
        // test returns and nextest would flag the test as a LEAK. With null
        // stdio the server holds no handle to the test process.
        let status = new_tmux_command()
            .args(["-L", &socket, "new-session", "-d", "-s", session])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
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

        // Clean up: reap the whole server on the isolated socket, not just the
        // session, and wait for it to exit so no tmux process is leaked.
        reap_tmux_server(&socket);
    }

    /// `is_in_ah_tmux()` returns true when `$TMUX` points to the AH socket.
    /// M16 (SVSB-AREQ18): the `$TMUX` value names Agent Harbor's server
    /// only when its socket path ends in the socket's name; the operator's
    /// own server, a socket that merely ends in the same letters, an empty
    /// value and an empty socket name do not.
    #[test]
    fn tmux_value_names_only_the_named_socket() {
        let mut log = TestLog::new("tmux_value_names_only_the_named_socket");
        for (tmux, socket, expected) in [
            ("/tmp/tmux-1000/agent-harbor,12345,0", "agent-harbor", true),
            ("/run/tmux/agent-harbor,1,2", "agent-harbor", true),
            ("/tmp/tmux-1000/agent-harbor", "agent-harbor", true),
            ("/tmp/tmux-1000/default,67890,0", "agent-harbor", false),
            ("/tmp/tmux-1000/my-agent-harbor,1,0", "agent-harbor", false),
            ("", "agent-harbor", false),
            ("/tmp/tmux-1000/default,1,0", "", false),
        ] {
            let _ = writeln!(log.file, "{tmux:?} {socket:?} -> {expected}");
            assert_eq!(
                tmux_value_names_socket(tmux, socket),
                expected,
                "{tmux:?} {socket:?}"
            );
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn is_in_ah_tmux_returns_true_for_ah_socket() {
        let _env = crate::test_env::EnvSnapshot::take();
        let mut log = TestLog::new("is_in_ah_tmux_returns_true_for_ah_socket");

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
    #[serial_test::serial(env)]
    fn is_in_ah_tmux_returns_false_for_user_socket() {
        let _env = crate::test_env::EnvSnapshot::take();
        let mut log = TestLog::new("is_in_ah_tmux_returns_false_for_user_socket");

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
    #[serial_test::serial(env)]
    fn is_in_ah_tmux_returns_false_when_tmux_unset() {
        let _env = crate::test_env::EnvSnapshot::take();
        let mut log = TestLog::new("is_in_ah_tmux_returns_false_when_tmux_unset");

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
    #[serial_test::serial(env)]
    fn is_in_ah_tmux_handles_no_comma_format() {
        let _env = crate::test_env::EnvSnapshot::take();
        let mut log = TestLog::new("is_in_ah_tmux_handles_no_comma_format");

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

    // ── #354: tmux expands formats in names, titles and directories ──────

    /// A real tmux server of the test's own ([`TmuxServerGuard`]) with one
    /// session, set up so that a tmux format job — `#(cmd)` in an argument
    /// tmux expands as a format, which runs `sh -c cmd`
    /// (<https://man.openbsd.org/tmux.1#FORMATS>) — leaves a marker file.
    ///
    /// Two details make "no job ran" a meaningful result:
    ///
    /// - A format job runs with the server's global environment, so the
    ///   payloads name the marker as `"$AH_TEST_MARKER"` and hold no `/`,
    ///   which a directory name cannot hold.
    /// - tmux kills a client's format jobs when the client goes away (seen
    ///   with tmux 3.4 and 3.8), and the `tmux` client this adapter runs
    ///   exits as soon as its command is done, usually before the job ran —
    ///   a race, not a defence. The `after-*` hooks keep the client half a second
    ///   longer, so a job that was started always creates the marker before
    ///   the command returns.
    struct FormatJobProbe {
        tmux: TmuxMultiplexer,
        session_name: String,
        marker: std::path::PathBuf,
        scratch: tempfile::TempDir,
        // Dropped last: the server outlives every use of it above.
        _server: TmuxServerGuard,
    }

    impl FormatJobProbe {
        /// `None` when tmux is not installed.
        fn start(prefix: &str) -> Option<Self> {
            let server = TmuxServerGuard::new();
            let session_name = unique_session_name(prefix);
            let tmux = TmuxMultiplexer::with_session_name(session_name.clone());
            if !tmux.is_available() {
                return None;
            }
            tmux.ensure_session().expect("start the test's tmux session");
            let scratch = tempfile::tempdir().expect("create a scratch directory");
            let marker = scratch.path().join("format-job-ran");
            let marker_arg = marker.to_str().expect("a UTF-8 temporary path").to_string();
            tmux.run_tmux_command(&["set-environment", "-g", "AH_TEST_MARKER", &marker_arg])
                .expect("name the marker in the server's environment");
            // (tmux 3.4 has no `after-respawn-pane`; respawn-pane expands its
            // `-c` before it forks, so that job runs without a held client.)
            for hook in [
                "after-new-window",
                "after-split-window",
                "after-rename-window",
            ] {
                tmux.run_tmux_command(&["set-hook", "-g", hook, "run-shell 'sleep 0.5'"])
                    .expect("keep clients until their format jobs ran");
            }
            Some(Self {
                tmux,
                session_name,
                marker,
                scratch,
                _server: server,
            })
        }

        /// Whether a format job created the marker. A job that was started
        /// ran while its client was held; the wait covers a loaded host.
        fn job_ran(&self) -> bool {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if self.marker.exists() {
                    return true;
                }
                thread::sleep(Duration::from_millis(100));
            }
            self.marker.exists()
        }

        /// The names of the session's windows, as tmux stores them.
        fn window_names(&self) -> Vec<String> {
            self.tmux
                .run_tmux_command(&[
                    "list-windows",
                    "-t",
                    &self.session_name,
                    "-F",
                    "#{window_name}",
                ])
                .expect("list the windows")
                .lines()
                .map(undo_printed_dollar_escape)
                .collect()
        }

        /// The working directory of the process in `target` (a window or
        /// pane), as tmux reports it.
        fn current_path(&self, target: &str) -> String {
            let printed = self
                .tmux
                .run_tmux_command(&[
                    "display-message",
                    "-p",
                    "-t",
                    target,
                    "#{pane_current_path}",
                ])
                .expect("read the pane's directory");
            undo_printed_dollar_escape(printed.trim_end_matches('\n'))
        }
    }

    /// tmux 3.4 prints a `$` before a name (`$AH_TEST_MARKER`) in a
    /// command's output as `\$`. The value it stores is exact — a
    /// `#{==:#{window_name},…}` comparison matches the raw name, which also
    /// targets the window — and tmux 3.8 prints it raw. The probes' payloads
    /// hold no other backslash, so the escape is undone on what tmux prints.
    fn undo_printed_dollar_escape(printed: &str) -> String {
        printed.replace("\\$", "$")
    }

    /// #354: a window title holding tmux formats — `#(...)` runs a shell
    /// command, `#{...}` reads a variable, `##` is a `#` — reaches tmux
    /// literally: no command runs and the window is named exactly as asked
    /// (the title of an attachment window is `ah-attach-<server's id>`).
    #[test]
    #[serial_test::parallel(env)]
    fn test_tmux_escape_window_title_runs_no_format_job() {
        skip_tmux_runtime_tests_on_windows!();
        let mut log = TestLog::new("test_tmux_escape_window_title_runs_no_format_job");
        let Some(probe) = FormatJobProbe::start("test-escape-title") else {
            let _ = writeln!(log.file, "tmux is not installed; nothing to check");
            return;
        };
        let title = r##"ah-attach-s1#(touch "$AH_TEST_MARKER")#{session_name}##"##;
        let window = probe
            .tmux
            .open_window(&WindowOptions {
                title: Some(title),
                init_command: Some("sleep 60"),
                ..WindowOptions::default()
            })
            .expect("open the window");
        let ran = probe.job_ran();
        let names = probe.window_names();
        let _ = writeln!(log.file, "window={window} names={names:?} job_ran={ran}");
        assert!(
            !ran,
            "a `#(...)` in a window title ran a shell command; log: {}",
            log.path.display()
        );
        assert!(
            names.iter().any(|name| name == title),
            "the window must be named exactly {title:?}, tmux has {names:?}; log: {}",
            log.path.display()
        );
    }

    /// #354: tmux expands formats in a start directory (`-c`) as well, so a
    /// directory named with a `#(...)` — one a repository can create — runs
    /// nothing either, for a new window, a split and a respawned pane, and
    /// each starts in that directory.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tmux_escape_start_directory_runs_no_format_job() {
        skip_tmux_runtime_tests_on_windows!();
        let mut log = TestLog::new("test_tmux_escape_start_directory_runs_no_format_job");
        let Some(probe) = FormatJobProbe::start("test-escape-cwd") else {
            let _ = writeln!(log.file, "tmux is not installed; nothing to check");
            return;
        };
        let cwd = probe.scratch.path().join(r##"d#(touch "$AH_TEST_MARKER")##"##);
        std::fs::create_dir(&cwd).expect("create the directory");
        let expected = cwd.to_str().expect("a UTF-8 temporary path");
        let window = probe
            .tmux
            .open_window(&WindowOptions {
                title: Some("escape-cwd"),
                cwd: Some(&cwd),
                init_command: Some("sleep 60"),
                ..WindowOptions::default()
            })
            .expect("open the window");
        let opts = CommandOptions {
            cwd: Some(&cwd),
            env: None,
        };
        let pane = probe
            .tmux
            .split_pane(
                Some(&window),
                None,
                SplitDirection::Horizontal,
                None,
                &opts,
                Some("sleep 60"),
            )
            .expect("split the window");
        probe.tmux.respawn_pane(&pane, "sleep 61", &opts).expect("respawn the pane");
        let ran = probe.job_ran();
        let window_path = probe.current_path(&window);
        let pane_path = probe.current_path(&pane);
        let _ = writeln!(
            log.file,
            "window={window} pane={pane} window_path={window_path:?} pane_path={pane_path:?} \
             job_ran={ran}"
        );
        assert!(
            !ran,
            "a `#(...)` in a start directory ran a shell command; log: {}",
            log.path.display()
        );
        assert_eq!(
            (window_path.as_str(), pane_path.as_str()),
            (expected, expected),
            "the window and the respawned split must start in the directory asked for; log: {}",
            log.path.display()
        );
    }

    /// The control for the two tests above: an ordinary title and directory
    /// reach tmux unchanged, and the window is found again by its title.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tmux_escape_keeps_plain_titles_and_directories() {
        skip_tmux_runtime_tests_on_windows!();
        let mut log = TestLog::new("test_tmux_escape_keeps_plain_titles_and_directories");
        let Some(probe) = FormatJobProbe::start("test-escape-plain") else {
            let _ = writeln!(log.file, "tmux is not installed; nothing to check");
            return;
        };
        let title = "ah-attach-0b6f5f8e-3d0e_S-1 [ab12] (x)";
        let cwd = probe.scratch.path().join("plain dir-1_(x)");
        std::fs::create_dir(&cwd).expect("create the directory");
        let window = probe
            .tmux
            .open_window(&WindowOptions {
                title: Some(title),
                cwd: Some(&cwd),
                init_command: Some("sleep 60"),
                ..WindowOptions::default()
            })
            .expect("open the window");
        let names = probe.window_names();
        let found = probe.tmux.list_windows(Some(title)).expect("list the windows");
        let path = probe.current_path(&window);
        let _ = writeln!(
            log.file,
            "window={window} names={names:?} found={found:?} path={path:?}"
        );
        assert!(
            names.iter().any(|name| name == title),
            "the window must be named exactly {title:?}, tmux has {names:?}; log: {}",
            log.path.display()
        );
        assert_eq!(found, vec![window.clone()], "log: {}", log.path.display());
        assert_eq!(
            path,
            cwd.to_str().expect("a UTF-8 temporary path"),
            "log: {}",
            log.path.display()
        );
        assert!(!probe.job_ran(), "log: {}", log.path.display());
    }
}

/// Strategic snapshot testing utilities for tmux integration tests
#[cfg(test)]
mod snapshot_testing {
    use super::{new_tmux_command, resolve_tmux_socket};
    use ah_process_output::ReliableOutput;
    use expectrl::session::Session;
    use std::time::Duration;
    use vt100::Parser;

    // Thread-local state for continuous tmux session during tests
    thread_local! {
        static CONTINUOUS_SESSION: std::cell::RefCell<Option<(Option<Session>, Parser, std::path::PathBuf)>> = const { std::cell::RefCell::new(None) };
    }

    /// Start a continuous attached tmux session for testing.
    ///
    /// The session is created on the test's own socket (the one
    /// [`resolve_tmux_socket`] answers on this thread, chosen by the test's
    /// `TmuxServerGuard`), so the [`super::TmuxMultiplexer`] the test creates
    /// next reaches it without any environment variable, it never shares a
    /// server with the production dashboard or another test, and the guard
    /// stops its server even when the test fails before
    /// [`stop_continuous_session_by_name`].
    pub fn start_continuous_session(session_name: &str) -> anyhow::Result<()> {
        CONTINUOUS_SESSION.with(|session_cell| {
            let mut session = session_cell.borrow_mut();
            if session.is_some() {
                return Ok(());
            }

            let socket = resolve_tmux_socket();

            // Kill any existing session first (on the isolated test socket)
            let _ = new_tmux_command()
                .args(["-L", &socket, "kill-session", "-t", session_name])
                .reliable_output();

            // Give it a moment to clean up
            std::thread::sleep(Duration::from_millis(100));

            // Create a comprehensive tmux config file for deterministic testing
            let config_path =
                std::env::temp_dir().join(format!("tmux-test-config-{}.conf", session_name));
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
            let config_path_arg = config_path.to_string_lossy().to_string();

            #[cfg(windows)]
            let session_program = "cmd.exe /K";
            #[cfg(not(windows))]
            let session_program = "sh";

            // First create the session detached so tmux doesn't need our controlling TTY
            // (important for headless/CI test runs). Then attach via expectrl so we can
            // capture deterministic snapshots from the pseudo-terminal.
            let create_cmd = new_tmux_command()
                .args([
                    "-L",
                    &socket,
                    "-f",
                    &config_path_arg,
                    "new-session",
                    "-d",
                    "-s",
                    session_name,
                    session_program,
                ])
                .status()?;
            if !create_cmd.success() {
                anyhow::bail!("failed to create tmux session {}", session_name);
            }

            // Create vt100 parser for 80x24 terminal.
            // Snapshot capture is best-effort: if the attached ConPTY/PTY session
            // cannot be created under a given test runner, the tmux server still
            // exists on the isolated socket and the behavioral test can proceed.
            let parser = Parser::new(24, 80, 0);

            #[cfg(windows)]
            let attached_session = Session::spawn(
                expectrl::process::windows::ProcAttr::default()
                    .application("tmux")
                    .arg("-L")
                    .arg(socket.clone())
                    .arg("-f")
                    .arg(config_path_arg.clone())
                    .arg("attach-session")
                    .arg("-t")
                    .arg(session_name.to_string()),
            )
            .ok()
            .inspect(|p| {
                p.set_echo(false).expect("disable tmux echo on Windows");
                std::thread::sleep(Duration::from_millis(200));
            });
            #[cfg(not(windows))]
            let attached_session = Session::spawn({
                let mut cmd = new_tmux_command();
                cmd.args([
                    "-L",
                    &socket,
                    "-f",
                    &config_path_arg,
                    "attach-session",
                    "-t",
                    session_name,
                ]);
                cmd
            })
            .ok()
            .map(|mut p| {
                p.set_echo(false, None).expect("disable tmux echo on Unix");
                std::thread::sleep(Duration::from_millis(200));
                p
            });

            *session = Some((attached_session, parser, config_path));
            Ok(())
        })
    }

    /// Stop the continuous tmux session
    pub fn stop_continuous_session() -> anyhow::Result<()> {
        CONTINUOUS_SESSION.with(|session_cell| {
            let mut session = session_cell.borrow_mut();
            if let Some((attached_session, _, config_path)) = session.take() {
                if let Some(mut p) = attached_session {
                    // Send exit command to tmux
                    std::mem::drop(p.send("exit\n"));
                    std::thread::sleep(Duration::from_millis(200));
                }

                // Clean up temporary config file
                let _ = std::fs::remove_file(&config_path);
            }
            Ok(())
        })
    }

    /// Stop the continuous tmux session and kill it by name if provided.
    /// Uses the same socket as `start_continuous_session`: the test's own.
    pub fn stop_continuous_session_by_name(session_name: &str) -> anyhow::Result<()> {
        // First try the normal cleanup
        stop_continuous_session()?;

        let socket = resolve_tmux_socket();

        // Then kill any remaining session by name (on the isolated test socket)
        let _ = new_tmux_command()
            .args(["-L", &socket, "kill-session", "-t", session_name])
            .reliable_output();

        // Finally reap the tmux *server* on the test's socket.
        // `start_continuous_session` starts a server (`new-session -d`) and an
        // optional best-effort attach; killing only the named session can
        // leave the server process alive (the attach may have failed leaving a
        // detached session). A surviving server is a leaked child process that nextest flags as a
        // LEAK, so explicitly `kill-server` here. It is idempotent — a no-op
        // when no server is running on the socket.
        let _ = new_tmux_command()
            .args(["-L", &socket, "kill-server"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();

        // `kill-server` is asynchronous — poll until the server is actually
        // gone so it cannot outlive the test and be flagged as a LEAK.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let alive = new_tmux_command()
                .args(["-L", &socket, "has-session"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !alive || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        Ok(())
    }

    /// Process any pending output from the continuous tmux session
    pub fn process_pending_output() -> anyhow::Result<()> {
        CONTINUOUS_SESSION.with(|session_cell| {
            let mut session = session_cell.borrow_mut();
            if let Some((Some(ref mut _p), ref mut _parser, _)) = session.as_mut() {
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
            if let Some((Some(_), ref parser, _)) = session.as_ref() {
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

#[cfg(test)]
mod pane_marker_tests {
    use super::*;

    /// Only a live pane whose marker matches is reported; a dead pane kept on
    /// screen by `remain-on-exit`, an untagged pane and a pane tagged for
    /// another value are not.
    #[test]
    #[serial_test::parallel(env)]
    fn parse_tagged_panes_keeps_only_live_matches() {
        let output = "0\tmain:1\t%3\tsess-a\n\
                      1\tmain:2\t%4\tsess-a\n\
                      0\tmain:3\t%5\t\n\
                      0\twork:0\t%6\tsess-b\n\
                      0\twork:4\t%9\tsess-a\n";
        assert_eq!(
            parse_tagged_panes(output, "sess-a"),
            vec![
                TaggedPane {
                    window: "main:1".into(),
                    pane: "%3".into()
                },
                TaggedPane {
                    window: "work:4".into(),
                    pane: "%9".into()
                },
            ]
        );
        assert!(parse_tagged_panes(output, "sess-c").is_empty());
        assert!(parse_tagged_panes("", "sess-a").is_empty());
    }

    /// A value containing a tab survives the field split.
    #[test]
    #[serial_test::parallel(env)]
    fn parse_tagged_panes_keeps_tabs_inside_the_value() {
        let output = "0\tmain:1\t%3\ta\tb\n";
        assert_eq!(parse_tagged_panes(output, "a\tb").len(), 1);
        assert!(parse_tagged_panes(output, "a").is_empty());
    }

    /// Keys reach a tmux format string, so anything that could change what
    /// tmux evaluates is refused instead of interpolated.
    #[test]
    #[serial_test::parallel(env)]
    fn marker_keys_are_validated() {
        assert_eq!(
            tmux_user_option("ah_attach_session").expect("valid"),
            "@ah_attach_session"
        );
        for bad in ["", "a}b", "a#{pane_id}", "with space", "@already"] {
            assert!(tmux_user_option(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn socket_name_is_the_last_component_of_the_tmux_socket_path() {
        assert_eq!(
            socket_name_from_tmux_env("/tmp/tmux-1000/default,1234,0").as_deref(),
            Some("default")
        );
        assert_eq!(
            socket_name_from_tmux_env("/run/t/tmux-1000/ah-test-9,1,3").as_deref(),
            Some("ah-test-9")
        );
        assert_eq!(socket_name_from_tmux_env(""), None);
        assert_eq!(socket_name_from_tmux_env("/,1,0"), None);
    }
}
