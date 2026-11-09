// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The scenario mock the version probe runs an agent against
//! (`llm-api-proxy test-server`, `crates/llm-api-proxy`): a server on loopback
//! that plays the scenario file's model answers in the wire format of the agent
//! under probe, so the agent never reaches a real provider.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long the mock may take to answer its health check.
const START_TIMEOUT: Duration = Duration::from_secs(30);

/// A running mock, ended (by its exact pid) when dropped.
#[derive(Debug)]
pub struct ScenarioMock {
    child: Child,
    port: u16,
}

impl ScenarioMock {
    /// Starts `binary` (`llm-api-proxy`) on `port`, playing `scenario_file` for
    /// `agent_type` at `agent_version` (the mock keys its capability tables on
    /// the version), and returns once it answers `/health`. With
    /// `request_log`, every request's body is logged there, one JSON object
    /// per line, for [`RequestLog`].
    pub fn start(
        binary: &Path,
        port: u16,
        scenario_file: &Path,
        agent_type: &str,
        agent_version: &str,
        log: &Path,
        request_log: Option<&Path>,
    ) -> io::Result<Self> {
        let log = std::fs::File::create(log)?;
        let mut command = Command::new(binary);
        command
            .arg("test-server")
            .args(["--port", &port.to_string()])
            .arg("--scenario-file")
            .arg(scenario_file)
            .args(["--agent-type", agent_type, "--agent-version", agent_version]);
        if let Some(request_log) = request_log {
            command.arg("--request-log").arg(request_log);
            command.args(["--log-body", "--minimize-logs"]);
        }
        let mut child =
            command.stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log).spawn()?;
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            // A mock that already exited will never answer, and a server that
            // took its port in the meantime is not it: check the child first.
            if let Some(status) = child.try_wait()? {
                return Err(io::Error::other(format!("the mock exited: {status}")));
            }
            if healthy(port) {
                return Ok(Self { child, port });
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the mock did not answer /health",
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for ScenarioMock {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A port nothing listens on at this moment. Another process could take it
/// before the mock does; the mock then fails to start and the probe reports the
/// host unable, which a retry resolves.
pub fn free_port() -> io::Result<u16> {
    Ok(
        TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?
            .local_addr()?
            .port(),
    )
}

/// Whether `GET /health` on loopback answers 200.
fn healthy(port: u16) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_secs(1)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    if stream.write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n").is_err() {
        return false;
    }
    let mut head = [0u8; 32];
    let read = stream.read(&mut head).unwrap_or(0);
    String::from_utf8_lossy(&head[..read]).contains(" 200")
}

/// The mock's request log (`--request-log <file> --log-body --minimize-logs`):
/// one JSON object per line, a `request` with the agent's `body`. It is how the
/// probe sees what a resumed agent sent the model.
#[derive(Clone, Debug)]
pub struct RequestLog {
    path: PathBuf,
}

impl RequestLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The log's length now, which later reads can start from. A log the mock
    /// has not written yet is empty.
    pub fn mark(&self) -> u64 {
        std::fs::metadata(&self.path).map_or(0, |metadata| metadata.len())
    }

    /// Whether one request logged after `mark` has every one of `needles` in
    /// its body.
    pub fn mentions_since(&self, mark: u64, needles: &[&str]) -> io::Result<bool> {
        let mut file = match std::fs::File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(mark))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail)?;
        Ok(log_bodies_mention(&String::from_utf8_lossy(&tail), needles))
    }
}

/// Whether one `request` line of `log` has every one of `needles` in its `body`.
/// A line that is not complete JSON (the mock is still writing it) or not a
/// request is skipped. The needles are plain text with no character JSON
/// escapes, which is what the probe's prompts are.
pub fn log_bodies_mention(log: &str, needles: &[&str]) -> bool {
    log.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry.get("type").and_then(|kind| kind.as_str()) == Some("request"))
        .filter_map(|entry| entry.get("body").map(ToString::to_string))
        .any(|body| needles.iter().all(|needle| body.contains(needle)))
}
