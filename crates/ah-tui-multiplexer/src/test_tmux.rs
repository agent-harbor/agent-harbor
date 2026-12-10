// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: a real tmux server of one test's own, set up to show whether a
//! tmux **format job** ran.
//!
//! tmux expands formats (<https://man.openbsd.org/tmux.1#FORMATS>) in a
//! window name (`new-window -n`, `rename-window`), a pane title
//! (`select-pane -T`), a session name and a start directory; there `#(cmd)`
//! runs `sh -c cmd` as the user (#354). The server here makes such a job
//! leave a marker file:
//!
//! - A format job runs with the server's global environment and in the
//!   working directory of the client that started it. A payload names the
//!   marker as `"$AH_TEST_MARKER"`, which the server sets, or — for a command
//!   run through [`PrivateTmux::run`], whose client starts in the scratch
//!   directory — as [`MARKER_NAME`], free of the `$` that tmux 3.4's
//!   `rename-window` stores as `\$`.
//! - tmux kills a client's format jobs when that client goes away (seen with
//!   tmux 3.4 and 3.8), and a `tmux` command-line client exits as soon as its
//!   command is done, usually before the job ran. The `after-new-window`,
//!   `after-split-window` and `after-rename-window` hooks hold the client
//!   half a second longer, so a job that was started creates the marker
//!   before the command returns. (`select-pane` has no hook that fires on
//!   tmux 3.4; a test of it chains the same `run-shell` itself.)
//! - The pane listing that finds pane markers
//!   ([`ah_mux_core::Multiplexer::find_tagged_panes`]) separates its fields
//!   with tabs, which a tmux client prints as `_` unless its locale is UTF-8
//!   (tmux's `utf8_sanitize`), so a marked pane is found again only under a
//!   UTF-8 locale (`LC_ALL=C.UTF-8`), as a developer's terminal has.
//!
//! The server listens on a socket no other test uses (`-L ah-test-tuimux-…`),
//! starts without the user's configuration (`-f /dev/null`), and is killed
//! when the value is dropped. Every tmux command a test runs through it, with
//! its output, is logged to `<temp dir>/ah_tui_multiplexer_logs/<socket>.log`;
//! the tests' failure messages name the socket.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ah_mux::tmux::TmuxMultiplexer;
use ah_process_output::ReliableOutput as _;

/// The session every [`PrivateTmux`] starts with.
pub(crate) const SESSION: &str = "main";

/// The marker file's name in [`PrivateTmux::scratch`]: a format job a
/// [`PrivateTmux::run`] command starts runs there, so `#(touch <this>)`
/// creates the marker.
pub(crate) const MARKER_NAME: &str = "format-job-ran";

pub(crate) struct PrivateTmux {
    socket: String,
    marker: PathBuf,
    scratch: tempfile::TempDir,
    log: PathBuf,
}

impl PrivateTmux {
    /// Start the server, or `None` when tmux is not installed.
    pub(crate) fn start() -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let installed = Command::new("tmux")
            .arg("-V")
            .stdin(Stdio::null())
            .reliable_output()
            .is_ok_and(|output| output.status.success());
        if !installed {
            return None;
        }
        let socket = format!(
            "ah-test-tuimux-p{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let scratch = tempfile::tempdir().expect("create a scratch directory");
        let marker = scratch.path().join(MARKER_NAME);
        let log_dir = std::env::temp_dir().join("ah_tui_multiplexer_logs");
        std::fs::create_dir_all(&log_dir).expect("create the test log directory");
        let log = log_dir.join(format!("{socket}.log"));
        let server = Self {
            socket,
            marker,
            scratch,
            log,
        };
        let new_session = [
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            SESSION,
            "-x",
            "200",
            "-y",
            "50",
            "sleep 600",
        ];
        let started = server.run(&new_session);
        assert!(started.status.success(), "start tmux: {started:?}");
        let marker = server.marker.to_str().expect("a UTF-8 temporary path").to_string();
        server.expect_ok(&["set-environment", "-g", "AH_TEST_MARKER", &marker]);
        for hook in [
            "after-new-window",
            "after-split-window",
            "after-rename-window",
        ] {
            server.expect_ok(&["set-hook", "-g", hook, "run-shell 'sleep 0.5'"]);
        }
        Some(server)
    }

    /// The socket name (`tmux -L <socket>`).
    pub(crate) fn socket(&self) -> &str {
        &self.socket
    }

    /// A directory the test may use; removed with the server.
    pub(crate) fn scratch(&self) -> &Path {
        self.scratch.path()
    }

    /// The `ah-mux` adapter for this server's session.
    pub(crate) fn multiplexer(&self) -> TmuxMultiplexer {
        TmuxMultiplexer::with_socket_and_existing_session(self.socket.clone(), SESSION.to_string())
    }

    /// Run `tmux -L <socket> <args>` from the scratch directory, and log it
    /// with its output.
    pub(crate) fn run(&self, args: &[&str]) -> Output {
        let output = Command::new("tmux")
            .args(["-L", &self.socket])
            .args(args)
            .current_dir(self.scratch.path())
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run tmux");
        let entry = format!(
            "tmux -L {} {args:?} -> {}\nstdout: {:?}\nstderr: {:?}\n",
            self.socket,
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        // The log is an aid; a test never fails for want of it.
        if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(&self.log) {
            let _ = log.write_all(entry.as_bytes());
        }
        output
    }

    /// Run `tmux -L <socket> <args>` and return its standard output; panics
    /// when tmux fails.
    ///
    /// tmux 3.4 prints a `$` before a name (`$AH_TEST_MARKER`) as `\$`; the
    /// value it stores is exact, and tmux 3.8 prints it raw. The tests'
    /// names and titles hold no other backslash, so the escape is undone
    /// here.
    pub(crate) fn expect_ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "tmux {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).replace("\\$", "$")
    }

    /// The names of every window on the server, as tmux stores them.
    pub(crate) fn window_names(&self) -> Vec<String> {
        self.expect_ok(&["list-windows", "-a", "-F", "#{window_name}"])
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }

    /// Whether a format job created the marker. A job that was started ran
    /// while its client was held; the wait covers a loaded host.
    pub(crate) fn job_ran(&self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if self.marker.exists() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.marker.exists()
    }
}

impl Drop for PrivateTmux {
    fn drop(&mut self) {
        let _ = self.run(&["kill-server"]);
        // `kill-server` returns before the server has exited; wait for it so
        // no tmux process outlives the test.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && self.run(&["has-session"]).status.success() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
