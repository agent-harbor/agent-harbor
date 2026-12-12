// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A private tmux server for real-TUI tests: its own socket name and
//! `TMUX_TMPDIR`, no configuration file, never the developer's default
//! server, and killed when dropped whatever the outcome. Keys are typed with
//! `tmux send-keys` exactly as a terminal delivers them, and the screen is
//! read with `capture-pane`.
//!
//! Drop is not enough on its own. A tmux server daemonizes (it forks, calls
//! `setsid` and is reparented to init), so it is neither a child nor in the
//! process group of the test that started it, and a test that is killed
//! (a nextest timeout sends the test's process group SIGTERM, then SIGKILL)
//! runs no destructor. Its server, and the agent in the pane, would outlive
//! it indefinitely. Every server started here therefore also runs an
//! owner watchdog ([`owner_watchdog_args`]) as one of its own jobs, which
//! kills the server once the test process is gone, and is named
//! [`test_socket_name`] so `scripts/check-test-tmux-servers.sh` can find any
//! server whose owner died and that is still alive.

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// The prefix of every test tmux socket name. The full name is
/// `ahtt-<owner pid>-<n>-<label>` ([`test_socket_name`]);
/// `scripts/check-test-tmux-servers.sh` parses the owner PID back out of it,
/// so the two must change together.
pub const TEST_SOCKET_PREFIX: &str = "ahtt-";

/// A socket name (for `tmux -L`, or the file name of a `tmux -S` path) for a
/// private test server owned by this process: `ahtt-<pid>-<n>-<label>`,
/// unique within the process. Keep `label` short and free of whitespace and
/// `/`: the socket path is limited to about 100 bytes.
pub fn test_socket_name(label: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{TEST_SOCKET_PREFIX}{}-{n}-{label}", std::process::id())
}

/// tmux arguments to append to the `new-session` command line that starts a
/// private server: `; run-shell -b <watchdog>`. The watchdog is a job of the
/// server itself (so it is outside the test's process group and survives
/// the test being killed), polls the test process every second with
/// `kill -0`, and once it is gone runs `kill-server` on the server's own
/// socket (`#{socket_path}`), falling back to SIGTERM on the server's PID
/// (`#{pid}`) when no `tmux` is on its PATH. Both values are tmux formats,
/// expanded by `run-shell` when the job starts
/// (<https://man.openbsd.org/tmux.1#run-shell>). tmux kills its jobs when the
/// server exits, so a server that ends first takes its watchdog with it and
/// the PID fallback never names a reused process.
///
/// Sending it in the same client invocation as `new-session` leaves no
/// window in which the server runs unwatched.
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

/// Whether `tmux` can be run.
pub fn tmux_available() -> bool {
    Command::new("tmux")
        .arg("-V")
        .reliable_output()
        .is_ok_and(|output| output.status.success())
}

/// A `tmux` command addressed only at the private server `socket` under
/// `tmpdir` (`TMUX_TMPDIR`), never at the one of the session the test runs
/// in (`TMUX`, `TMUX_PANE` removed), and with no configuration file.
pub fn server_command(tmpdir: &Path, socket: &str) -> Command {
    let mut command = Command::new("tmux");
    command
        .env("TMUX_TMPDIR", tmpdir)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .args(["-L", socket, "-f", "/dev/null"]);
    command
}

/// One private tmux server with one session, `t`.
pub struct PrivateTmux {
    socket: String,
    tmpdir: PathBuf,
}

impl PrivateTmux {
    /// A `tmux` command addressed at this server only.
    pub fn command(&self) -> Command {
        server_command(&self.tmpdir, &self.socket)
    }

    /// The server's socket name (`tmux -L`).
    pub fn socket(&self) -> &str {
        &self.socket
    }

    /// Start a server whose socket lives under `tmpdir` (keep it short: a
    /// socket path is limited to about 100 bytes), running the shell script
    /// `script` in a `width` x `height` pane. The script is written to a
    /// file in `tmpdir` and run with `sh`, because tmux refuses a command
    /// line as long as a launch with its whole environment.
    pub fn start(tmpdir: &Path, label: &str, script: &str, width: u16, height: u16) -> Self {
        std::fs::create_dir_all(tmpdir).expect("tmux dir");
        let script_path = tmpdir.join(format!("{label}.sh"));
        std::fs::write(&script_path, script).expect("write the pane's script");
        Self::start_running(
            tmpdir,
            label,
            &[format!(
                "sh {}",
                shell_quote(&script_path.display().to_string())
            )],
            width,
            height,
        )
    }

    /// Start a server whose socket lives under `tmpdir`, its pane running
    /// `pane_command` (one argument: a shell command line; several: a
    /// program and its arguments, run without a shell), with the owner
    /// watchdog ([`owner_watchdog_args`]).
    pub fn start_running(
        tmpdir: &Path,
        label: &str,
        pane_command: &[impl AsRef<OsStr>],
        width: u16,
        height: u16,
    ) -> Self {
        Self::start_running_configured(tmpdir, label, pane_command, width, height, |_| {})
    }

    /// [`Self::start_running`], with `configure` given the `tmux` command
    /// that starts the server. The server keeps the environment it was
    /// started with as its global environment, which every pane and window
    /// it opens later inherits, so a test that opens windows from inside the
    /// pane (the session TUI's workspace tools) shapes their environment here.
    pub fn start_running_configured(
        tmpdir: &Path,
        label: &str,
        pane_command: &[impl AsRef<OsStr>],
        width: u16,
        height: u16,
        configure: impl FnOnce(&mut Command),
    ) -> Self {
        std::fs::create_dir_all(tmpdir).expect("tmux dir");
        let server = Self {
            socket: test_socket_name(label),
            tmpdir: tmpdir.to_path_buf(),
        };
        let mut start = server.command();
        configure(&mut start);
        let output = start
            .args(["new-session", "-d", "-s", "t", "-x"])
            .arg(width.to_string())
            .arg("-y")
            .arg(height.to_string())
            .args(pane_command)
            .args(owner_watchdog_args())
            .reliable_output()
            .expect("run tmux new-session");
        assert!(
            output.status.success(),
            "start the private tmux server: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        server
    }

    /// The pane's visible screen.
    pub fn screen(&self) -> String {
        let output = self
            .command()
            .args(["capture-pane", "-p", "-t", "t"])
            .reliable_output()
            .expect("tmux capture-pane");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Press `keys` (tmux key names).
    pub fn keys(&self, keys: &[&str]) {
        let status = self
            .command()
            .args(["send-keys", "-t", "t"])
            .args(keys)
            .status()
            .expect("tmux send-keys");
        assert!(status.success(), "tmux send-keys {keys:?}");
    }

    /// Type `text` literally.
    pub fn type_text(&self, text: &str) {
        let status = self
            .command()
            .args(["send-keys", "-t", "t", "-l", text])
            .status()
            .expect("tmux send-keys -l");
        assert!(status.success(), "tmux send-keys -l");
    }

    /// Poll the screen every 200 ms until `done` holds for it, or `timeout`
    /// passes. `Ok` with the screen that satisfied it, else `Err` with the
    /// last screen. `seen` is called with every screen polled, so a caller
    /// can watch for something that must never appear on the way.
    pub fn wait_until(
        &self,
        timeout: Duration,
        mut seen: impl FnMut(&str),
        done: impl Fn(&str) -> bool,
    ) -> Result<String, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let screen = self.screen();
            seen(&screen);
            if done(&screen) {
                return Ok(screen);
            }
            if Instant::now() > deadline {
                return Err(screen);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

impl Drop for PrivateTmux {
    fn drop(&mut self) {
        let _ = self.command().arg("kill-server").status();
    }
}

/// `'value'` for a POSIX shell.
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Codex's startup hooks review (`codex-rs/tui/src/startup_hooks_review.rs`).
pub const CODEX_HOOKS_REVIEW: &str = "Hooks need review";

/// Where an interactive Codex settled at start.
pub enum CodexStart {
    /// Its composer, with no dialog over it: the screen.
    Composer(String),
    /// Its startup hooks review: the screen.
    HooksReview(String),
}

/// Codex's folder-trust dialog ("Trust and continue" from 0.162, "Yes,
/// continue" in 0.154).
fn codex_folder_trust(screen: &str) -> bool {
    screen.contains("Trust and continue") || screen.contains("Yes, continue")
}

/// Bring the interactive Codex in `tmux` to where it settles at start,
/// confirming the folder-trust dialog (with Enter, its first choice) on the
/// way. Codex may draw its header before a dialog, and lists the hooks for
/// its review once the session is up, so the composer counts only once no
/// dialog has appeared over it for a few seconds. `Err` with the screen when
/// the launch ends or nothing settles within `timeout`.
pub fn start_codex(tmux: &PrivateTmux, timeout: Duration) -> Result<CodexStart, String> {
    const SETTLE: Duration = Duration::from_secs(4);
    let review = |screen: &str| screen.contains(CODEX_HOOKS_REVIEW);
    let exited = |screen: &str| screen.contains("AH-EXITED");
    let composer = |screen: &str| {
        screen.contains("OpenAI Codex") && !codex_folder_trust(screen) && !review(screen)
    };
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let screen = tmux
            .wait_until(
                remaining,
                |_| {},
                |screen| {
                    composer(screen)
                        || codex_folder_trust(screen)
                        || review(screen)
                        || exited(screen)
                },
            )
            .map_err(|screen| format!("Codex did not settle at start; screen:\n{screen}"))?;
        if review(&screen) {
            return Ok(CodexStart::HooksReview(screen));
        }
        if exited(&screen) {
            return Err(format!("the launch ended at start; screen:\n{screen}"));
        }
        if codex_folder_trust(&screen) {
            // A TUI that has just drawn a dialog may not read keys yet; a
            // press it missed is repeated by the next round.
            std::thread::sleep(Duration::from_millis(800));
            tmux.keys(&["Enter"]);
            let _ = tmux.wait_until(
                Duration::from_secs(8),
                |_| {},
                |screen| !codex_folder_trust(screen),
            );
            continue;
        }
        match tmux.wait_until(
            SETTLE,
            |_| {},
            |screen| codex_folder_trust(screen) || review(screen) || exited(screen),
        ) {
            // Something appeared over the composer: handle it.
            Ok(_) => continue,
            Err(settled) => return Ok(CodexStart::Composer(settled)),
        }
    }
}
