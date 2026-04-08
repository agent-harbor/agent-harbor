// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Named pipe connection to the AgentFS daemon.
//!
//! Provides a synchronous client that connects to the daemon via named pipes
//! and exchanges length-prefixed SSZ messages.

use agentfs_daemon::named_pipe::SyncNamedPipeStream;
use agentfs_proto::{Request, Response};
use std::io::{Read, Write};

/// Connection to the AgentFS daemon over a named pipe.
pub struct DaemonConnection {
    stream: SyncNamedPipeStream,
}

impl DaemonConnection {
    /// Connect to the daemon and perform the handshake.
    pub fn connect(pipe_name: &str) -> Result<Self, String> {
        // Use AgentFsClient to handle the handshake, then take the stream
        let config = agentfs_client::ClientConfig::builder(
            "agentfs-interpose-shim-windows",
            env!("CARGO_PKG_VERSION"),
        )
        .build()
        .map_err(|e| format!("failed to build client config: {}", e))?;

        let client = agentfs_client::AgentFsClient::connect(
            std::path::Path::new(pipe_name),
            &config,
        )
        .map_err(|e| format!("handshake failed: {}", e))?;

        let stream = client.into_stream();
        Ok(Self { stream })
    }

    /// Send a request and receive a response.
    pub fn send_request(&mut self, request: Request) -> Result<Response, String> {
        let encoded = agentfs_daemon::encode_ssz_message(&request);
        let len_bytes = (encoded.len() as u32).to_le_bytes();

        self.stream
            .write_all(&len_bytes)
            .and_then(|_| self.stream.write_all(&encoded))
            .and_then(|_| self.stream.flush())
            .map_err(|e| format!("failed to send request: {}", e))?;

        let mut len_buf = [0u8; 4];
        self.stream
            .read_exact(&mut len_buf)
            .map_err(|e| format!("failed to read response length: {}", e))?;

        let response_len = u32::from_le_bytes(len_buf) as usize;
        let mut response_buf = vec![0u8; response_len];
        self.stream
            .read_exact(&mut response_buf)
            .map_err(|e| format!("failed to read response payload: {}", e))?;

        agentfs_daemon::decode_ssz_message::<Response>(&response_buf)
            .map_err(|e| format!("failed to decode response: {:?}", e))
    }
}
