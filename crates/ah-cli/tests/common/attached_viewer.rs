// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real attach viewer (`ah session attach --launched <id>`) on a
//! pseudo-terminal, for tests that need to see what it draws, type at it and
//! read the status it exits with.

#![allow(dead_code)] // each test binary uses the part it needs

use std::io::{Read, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::scratch_home::ScratchWorld;

/// The real viewer, on a pseudo-terminal.
pub struct Viewer {
    child: std::process::Child,
    master: std::fs::File,
    output: Arc<Mutex<Vec<u8>>>,
}

impl Viewer {
    /// Start the viewer of the launch `session`, finding its socket under
    /// `runtime_dir` (`XDG_RUNTIME_DIR`), with a reconnect window of
    /// `window_ms` (the `attach-tui-seam` build's seam).
    pub fn start(world: &ScratchWorld, runtime_dir: &Path, session: &str, window_ms: u64) -> Self {
        Self::start_as(world, runtime_dir, session, window_ms, true)
    }

    /// [`Self::start`] for `ah session attach <id>` when `launched` is false:
    /// an attach that is not the viewer of a launch.
    pub fn start_as(
        world: &ScratchWorld,
        runtime_dir: &Path,
        session: &str,
        window_ms: u64,
        launched: bool,
    ) -> Self {
        let mut command = world.command(env!("CARGO_BIN_EXE_ah"));
        command
            .args(["session", "attach"])
            .args(launched.then_some("--launched"))
            .arg(session)
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .env("AH_ATTACH_RECONNECT_WINDOW_MS", window_ms.to_string())
            .env("AH_LOG_LEVEL", "error");
        // Nothing of an enclosing agent session's `AH_*` reaches the viewer,
        // except what this world sets for it: an inherited runtime root would
        // make it an installed build that upgrades itself.
        let set_here: Vec<std::ffi::OsString> =
            command.get_envs().map(|(name, _)| name.to_os_string()).collect();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("AH_") && !set_here.contains(&name) {
                command.env_remove(&name);
            }
        }
        Self::on_pty(command, &world.path().join("viewer.stderr"))
    }

    /// Run `command` on a new pseudo-terminal (80x24) as the controlling
    /// process of its own session, as a terminal emulator or a multiplexer
    /// pane runs it, with its standard error in the file `stderr`.
    pub fn on_pty(mut command: std::process::Command, stderr: &Path) -> Self {
        let pty = nix::pty::openpty(
            Some(&nix::pty::Winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )
        .expect("openpty");
        let slave = std::fs::File::from(pty.slave);
        command
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave))
            .stderr(Stdio::from(std::fs::File::create(stderr).unwrap()));
        // SAFETY: between fork and exec the closure only makes the PTY,
        // already the child's standard input, its controlling terminal.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, || {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("start the viewer");
        let master = std::fs::File::from(pty.master);
        let output = Arc::new(Mutex::new(Vec::new()));
        let mut reading = master.try_clone().unwrap();
        let seen = Arc::clone(&output);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = reading.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                seen.lock().unwrap().extend_from_slice(&chunk[..n]);
            }
        });
        Self {
            child,
            master,
            output,
        }
    }

    pub fn screen_text(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    pub fn mark(&self) -> usize {
        self.output.lock().unwrap().len()
    }

    /// Whether `needle` was drawn after `mark`.
    pub fn drew_since(&self, mark: usize, needle: &str) -> bool {
        let output = self.output.lock().unwrap();
        String::from_utf8_lossy(&output[mark.min(output.len())..]).contains(needle)
    }

    pub fn type_bytes(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).expect("type at the viewer");
        self.master.flush().expect("flush the keys");
    }

    /// The process id of the command on the terminal.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Send `SIGHUP`, which the kernel sends the controlling process when its
    /// terminal closes (a closed pane or terminal window).
    pub fn hang_up(&self) {
        let pid = libc::pid_t::try_from(self.child.id()).expect("pid fits pid_t");
        // SAFETY: `kill` has no memory-safety preconditions; the pid is this
        // test's own unreaped child, so it names no other process.
        let sent = unsafe { libc::kill(pid, libc::SIGHUP) };
        assert_eq!(sent, 0, "send SIGHUP: {}", std::io::Error::last_os_error());
    }

    pub fn still_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn exit_code(&mut self, within: Duration) -> Option<i32> {
        let deadline = Instant::now() + within;
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Some(status.code().unwrap_or(-1));
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
