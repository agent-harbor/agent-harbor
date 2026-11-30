// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real-terminal (`tmux`) oracle and driver for TUI parity tests.
//!
//! `TuiTestRunner` emulates terminal output with the workspace's own
//! `vt100::Parser` — the same crate `ah-recorder` uses to project PTY byte
//! streams. Any CSI/ESC sequence missing from `vt100` is therefore invisible
//! when both the recorder and the test harness share that parser.
//!
//! This module drives a real, isolated `tmux` server (`-L ahtt-<pid>-...`,
//! `-f /dev/null`, private `TMUX_TMPDIR`, `TMUX`/`TMUX_PANE` stripped) backed
//! by an owner watchdog (`; run-shell -b ...`) so a killed test never leaks a
//! detached server. Callers can:
//!
//! - drive an interactive program directly in `tmux` and capture its rendered
//!   rows and cursor coordinates ([`TmuxTerminal`]),
//! - replay a raw PTY byte stream (for example from an `.ahr` recording) into
//!   a real `tmux` pane with `stty -opost` ([`replay_bytes_in_tmux`]), and
//! - compare a `vt100::Screen` or two real terminal captures row-for-row with
//!   a structured diff ([`diff_screen_rows`], [`assert_vt100_matches_tmux`]).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput as _;
use anyhow::{Context as _, Result, bail};

/// Prefix of every test `tmux` socket name.
///
/// The full name is `ahtt-<owner pid>-<n>-<label>` ([`test_socket_name`]).
/// `scripts/check-test-tmux-servers.sh` parses the owner PID from this prefix,
/// so the two must stay in sync.
pub const TEST_SOCKET_PREFIX: &str = "ahtt-";

/// Construct a unique private `tmux` socket name owned by this process:
/// `ahtt-<pid>-<n>-<label>`.
///
/// Keep `label` short and free of whitespace and `/`: Unix domain socket paths
/// are limited to roughly 100 bytes on macOS.
pub fn test_socket_name(label: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{TEST_SOCKET_PREFIX}{}-{n}-{label}", std::process::id())
}

/// `tmux` arguments to append to `new-session` so the detached server kills
/// itself if the test process dies (even on `SIGKILL` / nextest timeout):
/// `; run-shell -b <watchdog>`.
///
/// Passing this in the same `tmux` client invocation as `new-session` leaves
/// no window in which the server runs unwatched.
pub fn owner_watchdog_args() -> [String; 4] {
    [
        ";".into(),
        "run-shell".into(),
        "-b".into(),
        format!(
            "exec sh -c 'while kill -0 \"$1\" 2>/dev/null; do sleep 1; done; \
             tmux -S \"$2\" kill-server 2>/dev/null || kill \"$3\"' \
             ahtt-watchdog {} '#{{socket_path}}' '#{{pid}}'",
            std::process::id()
        ),
    ]
}

/// Return `true` when `tmux` is installed and runnable on `PATH`.
pub fn tmux_available() -> bool {
    Command::new("tmux")
        .arg("-V")
        .reliable_output()
        .is_ok_and(|output| output.status.success())
}

/// Build a `tmux` command targeting only the private server `socket` under
/// `tmpdir` (`TMUX_TMPDIR`), ignoring any outer `TMUX` / `TMUX_PANE` session
/// and user config file, with UTF-8 mode enabled (`-u`).
pub fn server_command(tmpdir: &Path, socket: &str) -> Command {
    let mut command = Command::new("tmux");
    command
        .env("TMUX_TMPDIR", tmpdir)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .args(["-u", "-L", socket, "-f", "/dev/null"]);
    command
}

/// Single-quote `value` safely for a POSIX `/bin/sh` command line.
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Expand literal horizontal tabs (`\t`) to 8-column tab stops.
///
/// `tmux capture-pane -p` preserves literal tab characters in some cases where
/// `vt100::Screen::rows` emits spaces; normalizing tabs ensures fair
/// column-by-column comparison.
pub fn expand_tabs(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut col = 0usize;
    for ch in line.chars() {
        if ch == '\t' {
            let spaces = 8 - (col % 8);
            for _ in 0..spaces {
                out.push(' ');
            }
            col += spaces;
        } else {
            out.push(ch);
            col += 1;
        }
    }
    out
}

/// Extract normalized, right-trimmed rows from a `vt100::Screen`.
pub fn vt100_screen_rows(screen: &vt100::Screen, cols: u16) -> Vec<String> {
    screen
        .rows(0, cols)
        .map(|row| expand_tabs(&row).trim_end().to_string())
        .collect()
}

/// A captured visible screen and cursor coordinate from a real `tmux` pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxScreenSnapshot {
    /// Visible rows (`len() == rows`), with tabs expanded and trailing spaces trimmed.
    pub rows: Vec<String>,
    /// 0-based cursor position `(row, col)` as reported by `tmux`.
    pub cursor: (u16, u16),
}

impl TmuxScreenSnapshot {
    /// Join all visible rows with `\n`.
    pub fn text(&self) -> String {
        self.rows.join("\n")
    }
}

/// One private, isolated `tmux` server hosting a single session named `t`.
///
/// The server is stopped on [`Drop`] and guarded by [`owner_watchdog_args`] so
/// it cannot outlive the test process even on `SIGKILL`.
pub struct TmuxTerminal {
    socket: String,
    tmpdir: PathBuf,
    _owned_tmpdir: Option<tempfile::TempDir>,
    cols: u16,
    rows: u16,
}

impl TmuxTerminal {
    /// Start a private `tmux` pane running shell `script` inside `tmpdir`.
    ///
    /// Keep `tmpdir` short (e.g. under `/tmp`) so the Unix socket path stays
    /// within the ~100-byte OS limit. The script is written to a file inside
    /// `tmpdir` to avoid `tmux` command-line length limits.
    pub fn start_script(
        tmpdir: &Path,
        label: &str,
        script: &str,
        cols: u16,
        rows: u16,
    ) -> Result<Self> {
        std::fs::create_dir_all(tmpdir)
            .with_context(|| format!("create tmux tmpdir {}", tmpdir.display()))?;
        let script_path = tmpdir.join(format!("{label}.sh"));
        std::fs::write(&script_path, script)
            .with_context(|| format!("write tmux pane script {}", script_path.display()))?;
        let cmd = format!("sh {}", shell_quote(&script_path.display().to_string()));
        Self::start_command_inner(tmpdir.to_path_buf(), None, label, &[cmd], cols, rows)
    }

    /// Start a private `tmux` pane running shell `script` using an ephemeral
    /// short socket directory under `/tmp` (cleaned up on drop).
    pub fn start_script_temp(label: &str, script: &str, cols: u16, rows: u16) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("ahtt")
            .tempdir_in("/tmp")
            .context("create short /tmp directory for tmux socket")?;
        let script_path = dir.path().join(format!("{label}.sh"));
        std::fs::write(&script_path, script)
            .with_context(|| format!("write tmux pane script {}", script_path.display()))?;
        let cmd = format!("sh {}", shell_quote(&script_path.display().to_string()));
        let tmpdir = dir.path().to_path_buf();
        Self::start_command_inner(tmpdir, Some(dir), label, &[cmd], cols, rows)
    }

    /// Start a private `tmux` pane executing `pane_command` directly (one arg
    /// runs via shell; multiple args execute program + args without a shell).
    pub fn start_command(
        tmpdir: &Path,
        label: &str,
        pane_command: &[impl AsRef<OsStr>],
        cols: u16,
        rows: u16,
    ) -> Result<Self> {
        std::fs::create_dir_all(tmpdir)
            .with_context(|| format!("create tmux tmpdir {}", tmpdir.display()))?;
        Self::start_command_inner(tmpdir.to_path_buf(), None, label, pane_command, cols, rows)
    }

    fn start_command_inner(
        tmpdir: PathBuf,
        owned_tmpdir: Option<tempfile::TempDir>,
        label: &str,
        pane_command: &[impl AsRef<OsStr>],
        cols: u16,
        rows: u16,
    ) -> Result<Self> {
        let server = Self {
            socket: test_socket_name(label),
            tmpdir,
            _owned_tmpdir: owned_tmpdir,
            cols,
            rows,
        };
        let output = server
            .command()
            .args(["new-session", "-d", "-s", "t", "-x"])
            .arg(cols.to_string())
            .arg("-y")
            .arg(rows.to_string())
            .args(pane_command)
            .args(owner_watchdog_args())
            .reliable_output()
            .context("run tmux new-session")?;
        if !output.status.success() {
            bail!(
                "tmux new-session failed (status={}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(server)
    }

    /// Build a `tmux` command targeting this private server.
    pub fn command(&self) -> Command {
        server_command(&self.tmpdir, &self.socket)
    }

    /// Private socket name (`tmux -L`).
    pub fn socket(&self) -> &str {
        &self.socket
    }

    /// Configured pane width in columns.
    pub fn cols(&self) -> u16 {
        self.cols
    }

    /// Configured pane height in rows.
    pub fn rows(&self) -> u16 {
        self.rows
    }

    /// Capture the raw visible screen via `tmux capture-pane -p`.
    pub fn capture_screen(&self) -> Result<String> {
        let output = self
            .command()
            .args(["capture-pane", "-p", "-t", "t"])
            .reliable_output()
            .context("run tmux capture-pane")?;
        if !output.status.success() {
            bail!(
                "tmux capture-pane failed (status={}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Capture exactly `self.rows` normalized, right-trimmed visible rows.
    pub fn capture_rows(&self) -> Result<Vec<String>> {
        let screen = self.capture_screen()?;
        let mut lines: Vec<String> = screen
            .lines()
            .take(usize::from(self.rows))
            .map(|line| expand_tabs(line).trim_end().to_string())
            .collect();
        lines.resize(usize::from(self.rows), String::new());
        Ok(lines)
    }

    /// Query the 0-based cursor coordinate `(row, col)` from `tmux`.
    pub fn cursor_position(&self) -> Result<(u16, u16)> {
        let output = self
            .command()
            .args([
                "display-message",
                "-p",
                "-t",
                "t",
                "#{cursor_y} #{cursor_x}",
            ])
            .reliable_output()
            .context("run tmux display-message for cursor position")?;
        if !output.status.success() {
            bail!(
                "tmux display-message failed (status={}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let raw = String::from_utf8_lossy(&output.stdout);
        let mut parts = raw.split_whitespace();
        let row = parts
            .next()
            .context("missing cursor_y from tmux")?
            .parse::<u16>()
            .context("parse cursor_y")?;
        let col = parts
            .next()
            .context("missing cursor_x from tmux")?
            .parse::<u16>()
            .context("parse cursor_x")?;
        Ok((row, col))
    }

    /// Capture both visible rows and cursor coordinates.
    pub fn snapshot(&self) -> Result<TmuxScreenSnapshot> {
        let rows = self.capture_rows()?;
        let cursor = self.cursor_position()?;
        Ok(TmuxScreenSnapshot { rows, cursor })
    }

    /// Send named `tmux` keys (e.g. `Enter`, `C-c`, `Escape`, `Down`).
    pub fn send_keys(&self, keys: &[&str]) -> Result<()> {
        let output = self
            .command()
            .args(["send-keys", "-t", "t"])
            .args(keys)
            .reliable_output()
            .context("run tmux send-keys")?;
        if !output.status.success() {
            bail!(
                "tmux send-keys {keys:?} failed (status={}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }

    /// Type literal text into the pane (`tmux send-keys -l`).
    pub fn type_text(&self, text: &str) -> Result<()> {
        let output = self
            .command()
            .args(["send-keys", "-t", "t", "-l", text])
            .reliable_output()
            .context("run tmux send-keys -l")?;
        if !output.status.success() {
            bail!(
                "tmux send-keys -l failed (status={}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }

    /// Deliver `text` to the pane via bracketed paste (`tmux load-buffer` +
    /// `paste-buffer -p`), useful for Ink TUIs that distinguish paste from
    /// per-keystroke typing.
    pub fn send_bracketed_paste(&self, text: &str) -> Result<()> {
        let paste_path = self.tmpdir.join("paste.txt");
        std::fs::write(&paste_path, text).context("write paste buffer file")?;
        let load = self
            .command()
            .args(["load-buffer", "-b", "ahtt-paste"])
            .arg(&paste_path)
            .reliable_output()
            .context("run tmux load-buffer")?;
        if !load.status.success() {
            bail!(
                "tmux load-buffer failed (status={}): {}",
                load.status,
                String::from_utf8_lossy(&load.stderr)
            );
        }
        let paste = self
            .command()
            .args(["paste-buffer", "-p", "-d", "-b", "ahtt-paste", "-t", "t"])
            .reliable_output()
            .context("run tmux paste-buffer")?;
        if !paste.status.success() {
            bail!(
                "tmux paste-buffer failed (status={}): {}",
                paste.status,
                String::from_utf8_lossy(&paste.stderr)
            );
        }
        Ok(())
    }

    /// Poll the visible screen every 150 ms until `done(screen)` holds or
    /// `timeout` elapses. Returns `Ok(screen)` when satisfied, else
    /// `Err(last_screen)`.
    pub fn wait_until(
        &self,
        timeout: Duration,
        mut seen: impl FnMut(&str),
        done: impl Fn(&str) -> bool,
    ) -> std::result::Result<String, String> {
        let deadline = Instant::now() + timeout;
        let mut last = String::new();
        loop {
            if let Ok(screen) = self.capture_screen() {
                seen(&screen);
                if done(&screen) {
                    return Ok(screen);
                }
                last = screen;
            }
            if Instant::now() >= deadline {
                return Err(last);
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    /// Wait until consecutive screen captures stop changing for at least
    /// `settle_window`, bounded by `max_wait`. Returns the latest screen.
    pub fn wait_until_settled(
        &self,
        settle_window: Duration,
        max_wait: Duration,
    ) -> Result<String> {
        let start = Instant::now();
        let mut last = self.capture_screen()?;
        let mut stable_since = Instant::now();
        while start.elapsed() < max_wait {
            std::thread::sleep(Duration::from_millis(150));
            let current = self.capture_screen()?;
            if current == last {
                if stable_since.elapsed() >= settle_window {
                    return Ok(current);
                }
            } else {
                last = current;
                stable_since = Instant::now();
            }
        }
        Ok(last)
    }
}

impl Drop for TmuxTerminal {
    fn drop(&mut self) {
        let _ = self
            .command()
            .arg("kill-server")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .reliable_output();
    }
}

/// Replay a raw PTY byte stream into a fresh `cols` x `rows` real `tmux` pane
/// with `stty -opost` (so `\n` is not translated to `\r\n`), wait for `tmux` to
/// finish processing the stream, and return the captured rows and cursor.
pub fn replay_bytes_in_tmux(cols: u16, rows: u16, bytes: &[u8]) -> Result<TmuxScreenSnapshot> {
    if !tmux_available() {
        bail!("tmux is not available on PATH");
    }
    let dir = tempfile::Builder::new()
        .prefix("ahtt")
        .tempdir_in("/tmp")
        .context("create short /tmp directory for tmux replay")?;
    let stream_path = dir.path().join("stream.bin");
    std::fs::write(&stream_path, bytes).context("write raw PTY byte stream")?;

    let socket = test_socket_name("replay");
    let marker = format!("done-{socket}");
    let script = format!(
        "stty -opost; cat {}; TMUX_TMPDIR={} tmux -u -L {} -f /dev/null wait-for -S {}; sleep 60",
        shell_quote(&stream_path.display().to_string()),
        shell_quote(&dir.path().display().to_string()),
        shell_quote(&socket),
        shell_quote(&marker),
    );
    let script_path = dir.path().join("replay.sh");
    std::fs::write(&script_path, &script).context("write replay script")?;

    let terminal = TmuxTerminal {
        socket: socket.clone(),
        tmpdir: dir.path().to_path_buf(),
        _owned_tmpdir: Some(dir),
        cols,
        rows,
    };

    let cmd = format!("sh {}", shell_quote(&script_path.display().to_string()));
    let launch = terminal
        .command()
        .args(["new-session", "-d", "-s", "t", "-x"])
        .arg(cols.to_string())
        .arg("-y")
        .arg(rows.to_string())
        .arg(&cmd)
        .args(owner_watchdog_args())
        .reliable_output()
        .context("start tmux replay session")?;
    if !launch.status.success() {
        bail!(
            "tmux replay new-session failed (status={}): {}",
            launch.status,
            String::from_utf8_lossy(&launch.stderr)
        );
    }

    let wait = terminal
        .command()
        .args(["wait-for", &marker])
        .reliable_output()
        .context("wait for tmux replay stream completion")?;
    if !wait.status.success() {
        bail!(
            "tmux wait-for failed (status={}): {}",
            wait.status,
            String::from_utf8_lossy(&wait.stderr)
        );
    }

    // Wait briefly for tmux's terminal state machine to finish flushing the
    // final chunk after `cat` closes.
    let _ = terminal.wait_until_settled(Duration::from_millis(200), Duration::from_secs(3))?;
    terminal.snapshot()
}

/// Compare two normalized screen row vectors and return a human-readable diff
/// if they diverge, or `None` when identical.
pub fn diff_screen_rows(
    label_a: &str,
    rows_a: &[String],
    label_b: &str,
    rows_b: &[String],
) -> Option<String> {
    if rows_a == rows_b {
        return None;
    }
    let total = rows_a.len().max(rows_b.len());
    let mut diffs = Vec::new();
    for idx in 0..total {
        let a = rows_a.get(idx).map(String::as_str).unwrap_or("<missing>");
        let b = rows_b.get(idx).map(String::as_str).unwrap_or("<missing>");
        if a != b {
            diffs.push(format!(
                "  row {idx:02}:\n    {label_a}: {a:?}\n    {label_b}: {b:?}"
            ));
        }
    }
    Some(format!(
        "{} of {total} rows differed between {label_a} ({} rows) and {label_b} ({} rows):\n{}",
        diffs.len(),
        rows_a.len(),
        rows_b.len(),
        diffs.join("\n")
    ))
}

/// Assert that two normalized row slices match exactly, returning a rich diff
/// error if any row differs.
pub fn assert_screen_rows_match(
    label_a: &str,
    rows_a: &[String],
    label_b: &str,
    rows_b: &[String],
) -> Result<()> {
    if let Some(diff) = diff_screen_rows(label_a, rows_a, label_b, rows_b) {
        bail!("{diff}");
    }
    Ok(())
}

/// Feed `bytes` into both `vt100::Parser` (`rows` x `cols`) and a real `tmux`
/// pane of the same size, asserting row-for-row visual parity.
pub fn assert_vt100_matches_tmux(cols: u16, rows: u16, bytes: &[u8]) -> Result<TmuxScreenSnapshot> {
    let mut parser = vt100::Parser::new(rows, cols, 0);
    parser.process(bytes);
    let vt_rows = vt100_screen_rows(parser.screen(), cols);
    let tmux_snap = replay_bytes_in_tmux(cols, rows, bytes)?;
    assert_screen_rows_match("vt100", &vt_rows, "tmux", &tmux_snap.rows)?;
    Ok(tmux_snap)
}
