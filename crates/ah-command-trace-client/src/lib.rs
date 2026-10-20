// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! High-level client for interacting with the command trace server.
//!
//! This crate wraps the low-level SSZ-based RPC protocol exposed by the
//! command trace server and provides a convenient API for other components
//! (such as the interpose shim) to establish a handshake and issue requests.

pub mod io_trait;

use ah_command_trace_proto::{
    CommandChunk, CommandEnd, CommandStart, ExecCheckRequest, ExecCheckResponse, FileWrite,
    HandshakeMessage, Request, Response, decode_ssz, encode_ssz,
};
use anyhow::{Context, Result, anyhow};
use io_trait::{SocketHandle, SocketIO};
use std::path::Path;
use std::time::Duration;

/// Configuration describing how a client should identify itself to the server.
#[derive(Clone, Debug)]
pub struct ClientConfig {
    handshake_version: String,
    #[allow(dead_code)] // Reserved for future handshake extensions
    shim_name: String,
    #[allow(dead_code)] // Reserved for future handshake extensions
    crate_version: String,
    #[allow(dead_code)] // Reserved for future handshake extensions
    features: Vec<String>,
    process: ProcessConfig,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
}

impl ClientConfig {
    /// Start building configuration for a client.
    pub fn builder(
        shim_name: impl Into<String>,
        crate_version: impl Into<String>,
    ) -> ClientConfigBuilder {
        ClientConfigBuilder {
            handshake_version: Some("1.0".to_string()),
            shim_name: Some(shim_name.into()),
            crate_version: Some(crate_version.into()),
            features: Vec::new(),
            process: None,
            read_timeout: None,
            write_timeout: None,
        }
    }
}

/// Builder for [`ClientConfig`].
pub struct ClientConfigBuilder {
    handshake_version: Option<String>,
    shim_name: Option<String>,
    crate_version: Option<String>,
    features: Vec<String>,
    process: Option<ProcessConfig>,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
}

impl ClientConfigBuilder {
    /// Override the handshake protocol version (defaults to `1.0`).
    pub fn handshake_version(mut self, version: impl Into<String>) -> Self {
        self.handshake_version = Some(version.into());
        self
    }

    /// Add a single feature string advertised in the handshake.
    pub fn feature(mut self, feature: impl Into<String>) -> Self {
        self.features.push(feature.into());
        self
    }

    /// Replace the feature list with the provided entries.
    pub fn features<I, S>(mut self, features: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.features = features.into_iter().map(Into::into).collect();
        self
    }

    /// Provide explicit process metadata used during the handshake.
    pub fn process(mut self, process: ProcessConfig) -> Self {
        self.process = Some(process);
        self
    }

    /// Set the read timeout applied to the underlying socket.
    pub fn read_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = Some(timeout);
        self
    }

    /// Set the write timeout applied to the underlying socket.
    pub fn write_timeout(mut self, timeout: Duration) -> Self {
        self.write_timeout = Some(timeout);
        self
    }

    /// Finalise the configuration.
    pub fn build(self) -> Result<ClientConfig> {
        let handshake_version =
            self.handshake_version.ok_or_else(|| anyhow!("handshake version missing"))?;
        let shim_name = self.shim_name.ok_or_else(|| anyhow!("shim name missing"))?;
        let crate_version = self.crate_version.ok_or_else(|| anyhow!("crate version missing"))?;

        let process = match self.process {
            Some(process) => process,
            None => ProcessConfig::current_process()
                .context("failed to gather current process metadata")?,
        };

        Ok(ClientConfig {
            handshake_version,
            shim_name,
            crate_version,
            features: self.features,
            process,
            read_timeout: self.read_timeout,
            write_timeout: self.write_timeout,
        })
    }
}

/// Process metadata used during handshake.
#[derive(Clone, Debug)]
pub struct ProcessConfig {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub gid: u32,
    pub exe_path: String,
    pub exe_name: String,
}

impl ProcessConfig {
    pub fn new(
        pid: u32,
        ppid: u32,
        uid: u32,
        gid: u32,
        exe_path: impl Into<String>,
        exe_name: impl Into<String>,
    ) -> Self {
        Self {
            pid,
            ppid,
            uid,
            gid,
            exe_path: exe_path.into(),
            exe_name: exe_name.into(),
        }
    }

    pub fn current_process() -> Result<Self> {
        let pid = std::process::id();
        #[cfg(unix)]
        let ppid = unsafe { libc::getppid() as u32 };
        #[cfg(not(unix))]
        let ppid = 0;
        #[cfg(unix)]
        let uid = unsafe { libc::geteuid() as u32 };
        #[cfg(not(unix))]
        let uid = 0;
        #[cfg(unix)]
        let gid = unsafe { libc::getegid() as u32 };
        #[cfg(not(unix))]
        let gid = 0;

        let exe_path =
            std::env::current_exe().context("failed to resolve current executable path")?;

        let exe_name = exe_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow!("current executable name not valid UTF-8"))?
            .to_string();

        Ok(Self {
            pid,
            ppid,
            uid,
            gid,
            exe_path: exe_path.display().to_string(),
            exe_name,
        })
    }
}

/// Handshake connection to the command trace server.
pub struct CommandTraceClient<IO: SocketIO> {
    fd: SocketHandle,
    io: IO,
}

impl<IO: SocketIO> CommandTraceClient<IO> {
    /// Establish a handshake and return a ready-to-use client.
    pub fn connect(socket_path: &Path, config: &ClientConfig, io: IO) -> Result<Self> {
        let socket_display = socket_path.display();
        let fd = io
            .connect(socket_path)
            .with_context(|| format!("failed to connect to {}", socket_display))?;

        if let Some(timeout) = config.read_timeout {
            io.set_read_timeout(fd, timeout)
                .with_context(|| format!("failed to set read timeout on {}", socket_display))?;
        }
        if let Some(timeout) = config.write_timeout {
            io.set_write_timeout(fd, timeout)
                .with_context(|| format!("failed to set write timeout on {}", socket_display))?;
        }

        let handshake = build_handshake(config)?;
        let handshake_bytes = encode_ssz(&handshake);

        // Send length-prefixed message
        let handshake_len = handshake_bytes.len() as u32;
        io.write_all(fd, &handshake_len.to_le_bytes())
            .and_then(|_| io.write_all(fd, &handshake_bytes))
            .with_context(|| format!("failed to send handshake to {}", socket_display))?;

        // Read response (length + SSZ message)
        let mut len_buf = [0u8; 4];
        io.read_exact(fd, &mut len_buf).with_context(|| {
            format!(
                "failed to read handshake acknowledgement from {}",
                socket_display
            )
        })?;
        let response_len = u32::from_le_bytes(len_buf) as usize;

        let mut response_buf = vec![0u8; response_len];
        io.read_exact(fd, &mut response_buf).with_context(|| {
            format!(
                "failed to read handshake response payload from {}",
                socket_display
            )
        })?;

        // Decode SSZ response
        let response_msg: Response = decode_ssz(&response_buf)
            .map_err(|e| anyhow!("Failed to decode SSZ response: {:?}", e))?;

        match response_msg {
            Response::Handshake(response) => {
                if !response.success {
                    return Err(anyhow!("Handshake failed"));
                }
            }
            other => {
                return Err(anyhow!(
                    "unexpected response to handshake: {:?}",
                    std::mem::discriminant(&other)
                ));
            }
        }

        Ok(Self { fd, io })
    }

    /// Send a raw request and expect no response (one-way message).
    pub fn send_request(&mut self, request: Request) -> Result<()> {
        let request_bytes = encode_ssz(&request);
        let request_len = request_bytes.len() as u32;

        self.io
            .write_all(self.fd, &request_len.to_le_bytes())
            .and_then(|_| self.io.write_all(self.fd, &request_bytes))
            .context("failed to send command trace request")?;

        Ok(())
    }

    /// Send a request and read the one response it expects.
    ///
    /// Unlike [`send_request`](Self::send_request) this blocks until the
    /// server answers, bounded by the socket's read timeout
    /// ([`ClientConfigBuilder::read_timeout`]). Every error — a short write, a
    /// timeout, a closed connection, an unexpected variant — is returned, so a
    /// caller that must fail closed can.
    pub fn request_response(&mut self, request: Request) -> Result<Response> {
        let request_bytes = encode_ssz(&request);
        let request_len = request_bytes.len() as u32;
        self.io
            .write_all(self.fd, &request_len.to_le_bytes())
            .and_then(|_| self.io.write_all(self.fd, &request_bytes))
            .context("failed to send command trace request")?;

        let mut len_buf = [0u8; 4];
        self.io
            .read_exact(self.fd, &mut len_buf)
            .context("failed to read the response length")?;
        let response_len = u32::from_le_bytes(len_buf) as usize;
        let mut response_buf = vec![0u8; response_len];
        self.io
            .read_exact(self.fd, &mut response_buf)
            .context("failed to read the response payload")?;
        decode_ssz(&response_buf).map_err(|e| anyhow!("failed to decode SSZ response: {:?}", e))
    }

    /// Ask the exec-time veto whether this already-expanded command may run.
    ///
    /// The caller is inside an exec hook and must **not** exec on an error:
    /// an `Err` here means no verdict arrived, which the shim treats as a
    /// denial. @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
    pub fn exec_check(&mut self, request: ExecCheckRequest) -> Result<ExecCheckResponse> {
        match self.request_response(Request::ExecCheck(request))? {
            Response::ExecCheck(response) => Ok(response),
            other => Err(anyhow!(
                "unexpected response to an exec check: {:?}",
                std::mem::discriminant(&other)
            )),
        }
    }

    /// Send a CommandStart notification.
    pub fn send_command_start(&mut self, command_start: CommandStart) -> Result<()> {
        self.send_request(Request::CommandStart(command_start))
    }

    /// Send a CommandChunk notification.
    pub fn send_command_chunk(&mut self, command_chunk: CommandChunk) -> Result<()> {
        self.send_request(Request::CommandChunk(command_chunk))
    }

    /// Send a CommandEnd notification.
    ///
    /// This notifies the server that a command has completed execution,
    /// either with an exit code or due to a signal.
    pub fn send_command_end(&mut self, command_end: CommandEnd) -> Result<()> {
        self.send_request(Request::CommandEnd(command_end))
    }

    /// Send a FileWrite notification.
    ///
    /// This notifies the server that a file write operation was intercepted
    /// by the shim. Used for tracking file modifications made by commands.
    pub fn send_file_write(&mut self, file_write: FileWrite) -> Result<()> {
        self.send_request(Request::FileWrite(file_write))
    }
}

impl<IO: SocketIO> Drop for CommandTraceClient<IO> {
    fn drop(&mut self) {
        let _ = self.io.close(self.fd);
    }
}

/// Type alias for standard client using normal I/O
pub type StandardClient = CommandTraceClient<io_trait::StandardIO>;

fn build_handshake(config: &ClientConfig) -> Result<Request> {
    Ok(Request::Handshake(HandshakeMessage {
        version: config.handshake_version.as_bytes().to_vec(),
        pid: config.process.pid,
        platform: std::env::consts::OS.as_bytes().to_vec(),
    }))
}
