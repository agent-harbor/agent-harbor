// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The scenario mock the version probe runs an agent against
//! (`llm-api-proxy test-server`, `crates/llm-api-proxy`): a server on loopback
//! that plays the scenario file's model answers in the wire format of the agent
//! under probe, so the agent never reaches a real provider.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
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
    /// the version), and returns once it answers `/health`.
    pub fn start(
        binary: &Path,
        port: u16,
        scenario_file: &Path,
        agent_type: &str,
        agent_version: &str,
        log: &Path,
    ) -> io::Result<Self> {
        let log = std::fs::File::create(log)?;
        let mut child = Command::new(binary)
            .arg("test-server")
            .args(["--port", &port.to_string()])
            .arg("--scenario-file")
            .arg(scenario_file)
            .args(["--agent-type", agent_type, "--agent-version", agent_version])
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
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
