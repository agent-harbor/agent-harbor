// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real Electron automation host, spoken to over its stdio JSON-RPC as
//! the CLI's `ElectronRpcClient` does (`crates/ah-cli/src/cloud_coding.rs`),
//! for the `ah browser` e2e tests that exercise the host's own choke points
//! directly (`browser_site_modes.rs`, `browser_site_packs.rs`).
//!
//! The host handles each request line as it arrives, so a test may have
//! several requests outstanding ([`AutomationHost::send`]); a response that
//! arrives while the test waits for another is kept until it is asked for.
//! Every request and response is appended to the test's log, and the host's
//! stderr goes there too.

#![allow(dead_code)] // Each test binary uses the subset it needs.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Where a host of one test lives: the test's log, its profiles directory
/// (`AGENT_BROWSER_PROFILES_DIR`) and its temporary directory (`TMPDIR`).
pub struct HostWorld<'a> {
    pub log_path: &'a Path,
    pub profiles_dir: &'a Path,
    pub tmp_dir: &'a Path,
}

/// A running automation host (module docs). Dropping it shuts the host down
/// and kills its process group.
pub struct AutomationHost {
    child: std::process::Child,
    /// Keeps the host's display session alive.
    _launch: ah_cli::cloud_coding::AutomationHostCommand,
    lines: Receiver<String>,
    next_id: u64,
    log_path: PathBuf,
    /// Responses read while waiting for another, by request id.
    pending: HashMap<u64, Value>,
}

impl AutomationHost {
    /// Start the host for `profile_dir` and wait for its `ready`
    /// notification. `repo_root` is where the built Electron app is looked
    /// up from; `env` adds variables to the host's environment.
    pub fn spawn(
        world: &HostWorld<'_>,
        repo_root: &Path,
        profile_dir: &Path,
        env: &[(&str, String)],
    ) -> Self {
        let log_path = world.log_path.to_path_buf();
        // Started exactly as `ah` starts it (its display session and the
        // headless flags that session needs), from the repository root where
        // the built app is looked up.
        let previous = std::env::current_dir().ok();
        let _ = std::env::set_current_dir(repo_root);
        let launch = ah_cli::cloud_coding::AutomationHostCommand::for_profile(profile_dir);
        if let Some(previous) = previous {
            let _ = std::env::set_current_dir(previous);
        }
        let mut launch =
            launch.unwrap_or_else(|err| fail(&log_path, format!("no automation host: {err:#}")));
        let cmd = &mut launch.command;
        cmd.env("AGENT_BROWSER_PROFILES_DIR", world.profiles_dir)
            .env("TMPDIR", world.tmp_dir);
        for (name, value) in env {
            cmd.env(name, value);
        }
        let stderr_log = OpenOptions::new().append(true).open(&log_path).expect("log");
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr_log))
            .spawn()
            .unwrap_or_else(|err| fail(&log_path, format!("spawn the automation host: {err}")));
        let stdout = child.stdout.take().expect("stdout");
        let (tx, lines) = std::sync::mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut host = Self {
            child,
            _launch: launch,
            lines,
            next_id: 1,
            log_path,
            pending: HashMap::new(),
        };
        host.wait_for(Duration::from_secs(120), |message| {
            message["method"] == "ready"
        });
        host
    }

    /// Read the host's messages until one `matches`, keeping every response
    /// read on the way ([`Self::take_response`]).
    pub fn wait_for(&mut self, timeout: Duration, matches: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).unwrap_or_else(|err| {
                fail(
                    &self.log_path,
                    format!("the automation host went quiet: {err}"),
                )
            });
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if matches(&message) {
                self.log(format!("<- {message}"));
                return message;
            }
            self.keep(message);
        }
    }

    /// Send one request without waiting for its response; its id.
    pub fn send(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let stdin = self.child.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{request}").expect("write request");
        stdin.flush().expect("flush request");
        self.log(format!("== {method} (id {id}) ==\n{request}"));
        id
    }

    /// The response to request `id` if it has arrived, without waiting.
    pub fn take_response(&mut self, id: u64) -> Option<Value> {
        loop {
            match self.lines.recv_timeout(Duration::ZERO) {
                Ok(line) => {
                    if let Ok(message) = serde_json::from_str::<Value>(&line) {
                        self.keep(message);
                    }
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    fail(&self.log_path, "the automation host exited")
                }
            }
        }
        self.pending.remove(&id)
    }

    /// Wait for the response to request `id` (`result` or `error`).
    pub fn response(&mut self, id: u64, timeout: Duration) -> Value {
        if let Some(response) = self.pending.remove(&id) {
            return response;
        }
        self.wait_for(timeout, |message| message["id"] == id)
    }

    /// Send one request and return its whole response (`result` or `error`).
    pub fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params);
        self.response(id, Duration::from_secs(120))
    }

    pub fn log(&self, line: impl std::fmt::Display) {
        let mut log = OpenOptions::new().append(true).open(&self.log_path).expect("log");
        writeln!(log, "{line}").unwrap();
    }

    /// Keep a response for [`Self::take_response`]; notifications are logged.
    fn keep(&mut self, message: Value) {
        self.log(format!("<- {message}"));
        if let Some(id) = message["id"].as_u64() {
            self.pending.insert(id, message);
        }
    }
}

impl Drop for AutomationHost {
    fn drop(&mut self) {
        if let Some(stdin) = self.child.stdin.as_mut() {
            let _ = writeln!(
                stdin,
                r#"{{"jsonrpc":"2.0","id":0,"method":"shutdown","params":{{}}}}"#
            );
        }
        thread::sleep(Duration::from_millis(500));
        // The host leads its own process group (spawn), so this ends only
        // processes this test started.
        let pgid = self.child.id() as libc::pid_t;
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

fn fail(log_path: &Path, message: impl std::fmt::Display) -> ! {
    panic!(
        "{message}\nlog={} ({} bytes)",
        log_path.display(),
        std::fs::metadata(log_path).map(|m| m.len()).unwrap_or(0)
    );
}
