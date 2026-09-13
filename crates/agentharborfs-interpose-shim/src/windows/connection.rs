// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Named pipe connection to the AgentHarborFS daemon.
//!
//! Provides a synchronous client that connects to the daemon via named pipes
//! and exchanges length-prefixed SSZ messages.

use agentharborfs_daemon::named_pipe::SyncNamedPipeStream;
use agentharborfs_proto::{Request, Response};
use std::io::{Read, Write};

/// Connection to the AgentHarborFS daemon over a named pipe.
pub struct DaemonConnection {
    stream: SyncNamedPipeStream,
}

impl DaemonConnection {
    /// Connect to the daemon and perform the handshake.
    pub fn connect(pipe_name: &str) -> Result<Self, String> {
        // Use AgentHarborFsClient to handle the handshake, then take the stream
        let config = agentharborfs_client::ClientConfig::builder(
            "agentharborfs-interpose-shim-windows",
            env!("CARGO_PKG_VERSION"),
        )
        .build()
        .map_err(|e| format!("failed to build client config: {}", e))?;

        let client = agentharborfs_client::AgentHarborFsClient::connect(
            std::path::Path::new(pipe_name),
            &config,
        )
        .map_err(|e| format!("handshake failed: {}", e))?;

        let stream = client.into_stream();
        Ok(Self { stream })
    }

    /// Send a request and receive a response.
    ///
    /// Every failure path here surfaces to the hooks as
    /// `ERROR_GEN_FAILURE` / `STATUS_INTERNAL_ERROR` (the "daemon
    /// unreachable / transport failure" arm mandated by
    /// `specs/Public/AgentHarborFS/Windows-FS-Hooks.md`), which the application
    /// then reports as the almost-useless "A device attached to the system
    /// is not functioning".  The failure detail is therefore logged here —
    /// the single choke point for *all* shim→daemon traffic — so a
    /// transport failure can be diagnosed from the shim log without having
    /// to guess which of the four hook arms produced the generic code.
    pub fn send_request(&mut self, request: Request) -> Result<Response, String> {
        let encoded = agentharborfs_daemon::encode_ssz_message(&request);
        let len_bytes = (encoded.len() as u32).to_le_bytes();

        self.stream
            .write_all(&len_bytes)
            .and_then(|_| self.stream.write_all(&encoded))
            .and_then(|_| self.stream.flush())
            .map_err(|e| {
                log_transport_failure(&request, "write-request", encoded.len(), &e);
                format!("failed to send request: {}", e)
            })?;

        let mut len_buf = [0u8; 4];
        self.stream.read_exact(&mut len_buf).map_err(|e| {
            log_transport_failure(&request, "read-response-length", encoded.len(), &e);
            format!("failed to read response length: {}", e)
        })?;

        let response_len = u32::from_le_bytes(len_buf) as usize;
        let mut response_buf = vec![0u8; response_len];
        self.stream.read_exact(&mut response_buf).map_err(|e| {
            log_transport_failure(&request, "read-response-payload", response_len, &e);
            format!("failed to read response payload: {}", e)
        })?;

        agentharborfs_daemon::decode_ssz_message::<Response>(&response_buf).map_err(|e| {
            // A decode failure means the framing is intact but the bytes are
            // not a `Response` — i.e. the stream is desynchronised.  Log the
            // declared length so an implausible value (a shredded length
            // prefix) is immediately visible.
            crate::windows::log::log_line_unconditional(&format!(
                "daemon-transport FAILED op={} stage=decode-response len={response_len} \
                 error={e:?}",
                agentharborfs_daemon::profiler::variant_name(&request)
            ));
            format!("failed to decode response: {:?}", e)
        })
    }
}

/// Emit one structured line describing a transport failure.
///
/// Only reached on the error path, so the `variant_name` allocation never
/// costs anything in steady state.
///
/// The raw OS error code is included verbatim because it is the only field
/// that distinguishes the plausible causes: `109` (ERROR_BROKEN_PIPE — the
/// daemon closed the pipe or crashed), `232` (ERROR_NO_DATA — the daemon
/// closed its end mid-write), `6` (ERROR_INVALID_HANDLE — the handle was
/// inherited across a fork-emulated child), or a `kind=UnexpectedEof` with
/// no OS error at all, which means a *short read*: the peer produced fewer
/// bytes than the frame promised, the signature of a corrupted or
/// desynchronised stream rather than a disconnect.
fn log_transport_failure(
    request: &Request,
    stage: &'static str,
    bytes: usize,
    err: &std::io::Error,
) {
    crate::windows::log::log_line_unconditional(&format!(
        "daemon-transport FAILED op={} stage={stage} bytes={bytes} kind={:?} os_error={:?} \
         error={err}",
        agentharborfs_daemon::profiler::variant_name(request),
        err.kind(),
        err.raw_os_error()
    ));
}
