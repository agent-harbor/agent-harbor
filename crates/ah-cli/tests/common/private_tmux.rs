// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A private tmux server for real-TUI tests: its own socket name and
//! `TMUX_TMPDIR`, no configuration file, never the developer's default
//! server, and killed when dropped whatever the outcome. Keys are typed with
//! `tmux send-keys` exactly as a terminal delivers them, and the screen is
//! read with `capture-pane`.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Whether `tmux` can be run.
pub fn tmux_available() -> bool {
    Command::new("tmux")
        .arg("-V")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// One private tmux server with one session, `t`.
pub struct PrivateTmux {
    socket: String,
    tmpdir: PathBuf,
}

impl PrivateTmux {
    fn command(&self) -> Command {
        let mut command = Command::new("tmux");
        command
            .env("TMUX_TMPDIR", &self.tmpdir)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .args(["-L", &self.socket, "-f", "/dev/null"]);
        command
    }

    /// Start a server whose socket lives under `tmpdir` (keep it short: a
    /// socket path is limited to about 100 bytes), running the shell script
    /// `script` in a `width` x `height` pane. The script is written to a
    /// file in `tmpdir` and run with `sh`, because tmux refuses a command
    /// line as long as a launch with its whole environment.
    pub fn start(tmpdir: &Path, label: &str, script: &str, width: u16, height: u16) -> Self {
        std::fs::create_dir_all(tmpdir).expect("tmux dir");
        let server = Self {
            socket: format!("ahux-{label}-{}", std::process::id()),
            tmpdir: tmpdir.to_path_buf(),
        };
        let script_path = tmpdir.join(format!("{label}.sh"));
        std::fs::write(&script_path, script).expect("write the pane's script");
        let status = server
            .command()
            .args(["new-session", "-d", "-s", "t", "-x"])
            .arg(width.to_string())
            .arg("-y")
            .arg(height.to_string())
            .arg(format!(
                "sh {}",
                shell_quote(&script_path.display().to_string())
            ))
            .status()
            .expect("run tmux new-session");
        assert!(status.success(), "start the private tmux server");
        server
    }

    /// The pane's visible screen.
    pub fn screen(&self) -> String {
        let output = self
            .command()
            .args(["capture-pane", "-p", "-t", "t"])
            .output()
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
