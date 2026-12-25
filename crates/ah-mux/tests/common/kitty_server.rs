// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The private kitty of the kitty tests.
//!
//! Compiled by path into the integration tests that need one. Each has
//! `basic_environment` beside the module that includes this file.

use std::io::{BufRead as _, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput as _;

use super::basic_environment::basic_variables;

/// Generous, for a loaded host.
const TIMEOUT: Duration = Duration::from_secs(60);

/// A program that ends with this value.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A kitty on an X server of its own; both end with this value, kitty first.
pub struct Kitty {
    pub socket: PathBuf,
    kitty: Running,
    _xvfb: Running,
    _dir: tempfile::TempDir,
}

impl Kitty {
    pub fn start() -> Self {
        // `-displayfd` has the server pick a free display and print it.
        let xvfb = Command::new("Xvfb")
            .env_clear()
            .envs(basic_variables())
            .args(["-displayfd", "1", "-screen", "0", "1280x800x24"])
            .args(["-nolisten", "tcp"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("Xvfb is required: run this test in the development shell");
        let mut xvfb = Running(xvfb);
        let mut display = String::new();
        BufReader::new(xvfb.0.stdout.take().expect("piped"))
            .read_line(&mut display)
            .expect("read the display number");
        assert!(!display.trim().is_empty(), "Xvfb did not start");

        let dir = tempfile::Builder::new().prefix("ahk-").tempdir_in("/tmp").expect("tempdir");
        let socket = dir.path().join("kitty.sock");
        std::fs::write(
            dir.path().join("kitty.conf"),
            "allow_remote_control yes\nenabled_layouts splits\n",
        )
        .expect("write kitty.conf");
        let log = std::fs::File::create(dir.path().join("log")).expect("create the log");
        let kitty = Command::new("kitty")
            .arg(format!("--listen-on=unix:{}", socket.display()))
            .args(["sh", "-c", "exec sleep 600"])
            .env_clear()
            .envs(basic_variables())
            .env("DISPLAY", format!(":{}", display.trim()))
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("KITTY_CONFIG_DIRECTORY", dir.path())
            .env("KITTY_CACHE_DIRECTORY", dir.path())
            .env("SHELL", "/bin/sh")
            // An empty home: no test runs the user's shell setup.
            .env("HOME", dir.path())
            // No desktop services: kitty would wait for them at each start.
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .stdout(log.try_clone().expect("clone the log"))
            .stderr(log)
            .spawn()
            .expect("kitty is required: run this test in the development shell");
        let mut started = Self {
            socket,
            kitty: Running(kitty),
            _xvfb: xvfb,
            _dir: dir,
        };
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let probe = started.command(&["ls"]).reliable_output().expect("run kitty @ ls");
            if probe.status.success() {
                return started;
            }
            let ended = started.kitty.0.try_wait().expect("query kitty");
            assert!(
                ended.is_none() && Instant::now() < deadline,
                "kitty did not answer (ended: {ended:?}; probe: {})",
                probe.status
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    pub fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new("kitty");
        command
            .args(["@", "--to", &format!("unix:{}", self.socket.display())])
            .args(arguments)
            .stdin(Stdio::null());
        command
    }
}
