// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared by the integration suites: a per-test log that stays quiet unless
//! the test fails, and a driver for the built `ah-mcp-connector` binary.

#![allow(dead_code)] // each suite uses a subset

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// A unique log file per test under `target/test-logs/<suite>/`; its path and
/// size are printed only when the test panics.
pub struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    pub fn new(suite: &str, name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs").join(suite);
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(&dir)
            .expect("create the test log")
            .keep()
            .expect("keep the test log");
        Self { file, path }
    }

    pub fn note(&mut self, text: &str) {
        writeln!(self.file, "{text}").expect("write the test log");
        self.file.flush().expect("flush the test log");
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// How long any single answer may take before the test fails.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// The built binary.
pub fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_ah-mcp-connector")
}

/// A running `ah-mcp-connector`, with its stderr going to a file.
pub struct Connector {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr_path: PathBuf,
    _stderr_dir: tempfile::TempDir,
}

impl Connector {
    /// Start the binary with `args` and an environment that is exactly
    /// `env` plus `PATH` (nothing else of the test's environment leaks in,
    /// so an ambient `HTTPS_PROXY` or `SSL_CERT_FILE` cannot change a result).
    pub fn start(args: &[&str], env: &[(&str, &str)]) -> Self {
        let stderr_dir = tempfile::tempdir().expect("stderr dir");
        let stderr_path = stderr_dir.path().join("stderr.log");
        let stderr = std::fs::File::create(&stderr_path).expect("stderr file");
        let mut command = Command::new(binary());
        command.args(args).env_clear();
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        command
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .kill_on_drop(true);
        let mut child = command.spawn().expect("spawn ah-mcp-connector");
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
            stderr_path,
            _stderr_dir: stderr_dir,
        }
    }

    /// Write raw bytes (a line is not terminated for you).
    pub async fn write_raw(&mut self, bytes: &[u8], log: &mut TestLog) {
        log.note(&format!(">> {}", String::from_utf8_lossy(bytes).trim_end()));
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(bytes).await.expect("write to the connector");
        stdin.flush().await.expect("flush to the connector");
    }

    /// Write raw bytes too large to log; the caller notes what they were.
    pub async fn write_raw_unlogged(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(bytes).await.expect("write to the connector");
        stdin.flush().await.expect("flush to the connector");
    }

    /// Write one JSON message as a line.
    pub async fn send(&mut self, message: &Value, log: &mut TestLog) {
        let mut line = serde_json::to_vec(message).expect("serialize");
        line.push(b'\n');
        self.write_raw(&line, log).await;
    }

    /// Read the next answer line.
    pub async fn answer(&mut self, log: &mut TestLog) -> Value {
        let mut line = String::new();
        let read = tokio::time::timeout(ANSWER_TIMEOUT, self.stdout.read_line(&mut line))
            .await
            .expect("an answer within the timeout")
            .expect("read from the connector");
        assert!(read > 0, "the connector closed stdout instead of answering");
        log.note(&format!("<< {}", line.trim_end()));
        serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("answer is not JSON ({error}): {line}"))
    }

    /// Send `message` and read its answer.
    pub async fn request(&mut self, message: &Value, log: &mut TestLog) -> Value {
        self.send(message, log).await;
        self.answer(log).await
    }

    /// Close stdin, wait for the exit, and return the exit code, whatever was
    /// left on stdout, and stderr.
    pub async fn finish(mut self, log: &mut TestLog) -> (Option<i32>, String, String) {
        drop(self.stdin.take());
        let mut rest = String::new();
        tokio::time::timeout(ANSWER_TIMEOUT, async {
            let mut line = String::new();
            while self.stdout.read_line(&mut line).await.unwrap_or(0) > 0 {
                rest.push_str(&line);
                line.clear();
            }
        })
        .await
        .expect("stdout closes after stdin does");
        let status = tokio::time::timeout(ANSWER_TIMEOUT, self.child.wait())
            .await
            .expect("the connector exits after stdin closes")
            .expect("wait for the connector");
        let stderr = std::fs::read_to_string(&self.stderr_path).unwrap_or_default();
        log.note(&format!(
            "exit: {:?}\nleft on stdout: {rest}\nstderr: {stderr}",
            status.code()
        ));
        (status.code(), rest, stderr)
    }
}
