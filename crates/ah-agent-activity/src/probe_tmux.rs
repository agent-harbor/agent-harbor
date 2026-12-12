// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A terminal for the version probe's scenario run: one program in its own tmux
//! server on a private socket, so the probe can type to it and read its screen
//! without touching any other tmux of the user's, and so ending the probe ends
//! exactly what it started.
//!
//! The terminal model is tmux's (<https://github.com/tmux/tmux/wiki>): the screen
//! is what `capture-pane -p` prints, the same text the agents' idle prompts were
//! measured on (`specs/evidence/live-upgrades-lu-m5/idle-prompts.md`).

use ah_process_output::ReliableOutput;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

/// The window every measurement was made in (`idle-prompt-lab.sh`).
const COLUMNS: &str = "120";
const ROWS: &str = "40";

/// The one session on a private server. Dropping it ends the server, and with
/// it the program.
#[derive(Debug)]
pub struct PrivateTmux {
    tmux: PathBuf,
    socket: String,
    /// The terminal's own environment, which `tmux` needs again for each
    /// command (a clean one, so no `TMUX` of the caller's reaches it).
    env: Vec<(String, String)>,
}

impl PrivateTmux {
    /// Starts `argv` in `cwd` with exactly `env` (plus `TERM` and `LANG` when
    /// absent) as its environment; tmux itself sets `TERM` and `TMUX` inside the
    /// pane, as it did for the lab's measurements. The pane stays after the
    /// program exits, so its last screen and exit status can still be read.
    pub fn start(cwd: &Path, env: &[(String, String)], argv: &[String]) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if argv.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "no program to start",
            ));
        }
        let mut env = env.to_vec();
        for (name, value) in [("TERM", "xterm-256color"), ("LANG", "C.UTF-8")] {
            if !env.iter().any(|(key, _)| key == name) {
                env.push((name.to_string(), value.to_string()));
            }
        }
        let path = env
            .iter()
            .find(|(key, _)| key == "PATH")
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var("PATH").ok())
            .unwrap_or_default();
        let tmux = find_in_path("tmux", &path)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "tmux is not on PATH"))?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let terminal = Self {
            tmux,
            socket: format!(
                "ah-probe-{}-{nanos}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ),
            env,
        };
        // `remain-on-exit` is set before the session exists, so a program that
        // exits at once still leaves its screen.
        let mut command = terminal.command();
        command
            .args([
                "start-server",
                ";",
                "set-option",
                "-g",
                "remain-on-exit",
                "on",
            ])
            .args([
                ";",
                "new-session",
                "-d",
                "-s",
                "probe",
                "-x",
                COLUMNS,
                "-y",
                ROWS,
            ])
            .arg("-c")
            .arg(cwd)
            .arg("--");
        // tmux runs a single word through `sh -c`, where a path with a space or
        // a `$` would be taken apart; two or more words are executed directly.
        if argv.len() == 1 {
            command.args(["env", "--"]);
        }
        command.args(argv);
        let output = command.reliable_output()?;
        if !output.status.success() {
            return Err(failed("start the terminal", &output));
        }
        Ok(terminal)
    }

    /// The private socket's name (`tmux -L <name>`).
    pub fn socket(&self) -> &str {
        &self.socket
    }

    /// The visible screen as text, trailing blanks removed from every row.
    pub fn screen(&self) -> io::Result<String> {
        self.capture(&["-p"])
    }

    /// The screen with everything that scrolled off it above.
    pub fn scrollback(&self) -> io::Result<String> {
        // `-J` joins the rows the terminal wrapped, so a long line is one line.
        self.capture(&["-p", "-J", "-S", "-"])
    }

    /// Types `text` literally (no key names).
    pub fn send_text(&self, text: &str) -> io::Result<()> {
        self.run(&["send-keys", "-t", "probe", "-l", "--", text])
    }

    /// Sends one key by its tmux name (`Enter`, `C-c`, `Escape`).
    pub fn send_key(&self, key: &str) -> io::Result<()> {
        self.run(&["send-keys", "-t", "probe", key])
    }

    /// `None` while the program runs; its exit status once it has ended (`-1`
    /// when a signal ended it).
    ///
    /// tmux marks the pane dead (`#{pane_dead}`) as soon as the program's
    /// terminal closes, and learns how the program ended only when it reaps
    /// it, on the `SIGCHLD` that follows: until then `#{pane_dead_status}`
    /// and `#{pane_dead_signal}` (tmux 3.3 and later) are both empty. Such a
    /// pane is still `None` here, so a program's status is never read too
    /// soon: read as ended, a clean exit would show as a signal's `-1`. On a
    /// tmux older than 3.3, which has no `#{pane_dead_signal}`, a program a
    /// signal ended stays `None`.
    ///
    /// A tmux before 3.6 built with utempter (Debian's and Ubuntu's are) can
    /// lose that `SIGCHLD` for good. Closing the pane removes its utmp record
    /// through libutempter, which runs a helper with `SIGCHLD` reset to its
    /// default action, ignoring it, so a program whose `SIGCHLD` comes
    /// meanwhile is never reaped, and its end never known. tmux 3.6 sends
    /// itself a `SIGCHLD` after the removal; this sends the server one each
    /// time it finds a dead pane whose end tmux does not know, the same
    /// remedy for any version. A server with nothing to reap ignores it.
    ///
    /// The sources: the terminal's end closes the pane
    /// ([`window_pane_error_callback`], [`server_destroy_pane`]), reaping
    /// records the status ([`server_child_exited`]), and the formats read
    /// both ([`format_cb_pane_dead`]), in tmux 3.4; libutempter's
    /// [`execute_helper`]; tmux 3.6's [re-sent `SIGCHLD`].
    ///
    /// [`window_pane_error_callback`]: https://github.com/tmux/tmux/blob/3.4/window.c#L1033-L1043
    /// [`server_destroy_pane`]: https://github.com/tmux/tmux/blob/3.4/server-fn.c#L306-L330
    /// [`server_child_exited`]: https://github.com/tmux/tmux/blob/3.4/server.c#L483-L499
    /// [`format_cb_pane_dead`]: https://github.com/tmux/tmux/blob/3.4/format.c#L1846-L1887
    /// [`execute_helper`]: https://github.com/altlinux/libutempter/blob/717116b93d496a19f7f8abf8702517de0053f66e/libutempter/iface.c#L84-L113
    /// [re-sent `SIGCHLD`]: https://github.com/tmux/tmux/blob/3.6/server-fn.c#L320-L324
    pub fn exit_status(&self) -> io::Result<Option<i32>> {
        let output = self.output(&[
            "list-panes",
            "-t",
            "probe",
            "-F",
            "#{pane_dead}:#{pane_dead_status}:#{pane_dead_signal}:#{pid}",
        ])?;
        let text = String::from_utf8_lossy(&output.stdout);
        let text = text.trim();
        let unexpected = || io::Error::other(format!("unexpected pane state: {text:?}"));
        match text.split(':').collect::<Vec<_>>()[..] {
            ["0", _, _, _] => Ok(None),
            // Dead, but not reaped yet, or its `SIGCHLD` lost.
            ["1", "", "", server] => {
                remind_to_reap(server.parse().map_err(|_| unexpected())?);
                Ok(None)
            }
            // The signal is a number, or its name where the C library has
            // `sys_signame` (macOS, the BSDs): tmux prints it with `sig2name`.
            ["1", "", _signal, _] => Ok(Some(-1)),
            ["1", status, _, _] => status.parse().map(Some).map_err(|_| unexpected()),
            _ => Err(unexpected()),
        }
    }

    fn capture(&self, flags: &[&str]) -> io::Result<String> {
        let mut args = vec!["capture-pane", "-t", "probe"];
        args.extend_from_slice(flags);
        let output = self.output(&args)?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n"))
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.tmux);
        command
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .args(["-f", "/dev/null", "-L", &self.socket])
            .stdin(Stdio::null());
        command
    }

    fn output(&self, args: &[&str]) -> io::Result<Output> {
        let output = self.command().args(args).reliable_output()?;
        if output.status.success() {
            Ok(output)
        } else {
            Err(failed(args[0], &output))
        }
    }

    fn run(&self, args: &[&str]) -> io::Result<()> {
        self.output(args).map(|_| ())
    }
}

impl Drop for PrivateTmux {
    fn drop(&mut self) {
        // The server is this terminal's own (a socket made for it), so ending
        // it ends the program and nothing else.
        let _ = self.command().arg("kill-server").reliable_output();
    }
}

/// Sends the tmux server `pid` a `SIGCHLD`, so that it reaps whatever has
/// ended: tmux handles one by reaping every child that has exited, and a
/// spurious one finds none (see [`PrivateTmux::exit_status`]).
fn remind_to_reap(server: i32) {
    if server > 1 {
        // SAFETY: `kill(2)` only sends a signal, to the pid this terminal's
        // own tmux server just reported as its own; the server's `SIGCHLD`
        // handler only reaps exited children.
        unsafe {
            libc::kill(server, libc::SIGCHLD);
        }
    }
}

fn failed(what: &str, output: &Output) -> io::Error {
    io::Error::other(format!(
        "tmux could not {what}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

/// The first executable called `name` in the `:`-separated `path`.
fn find_in_path(name: &str, path: &str) -> Option<PathBuf> {
    path.split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(name))
        .find(|candidate| candidate.is_file())
}
