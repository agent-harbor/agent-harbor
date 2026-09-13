// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Handshake structures for AgentHarborFS interpose communication

use ssz_derive::{Decode, Encode};

// Handshake structures for interpose communication
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[ssz(enum_behaviour = "union")]
pub enum HandshakeMessage {
    Handshake(HandshakeData),
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct HandshakeData {
    pub version: Vec<u8>,
    pub shim: ShimInfo,
    pub process: ProcessInfo,
    pub allowlist: AllowlistInfo,
    pub timestamp: Vec<u8>,
    pub session_id: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct ShimInfo {
    pub name: Vec<u8>,
    pub crate_version: Vec<u8>,
    pub features: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub gid: u32,
    pub exe_path: Vec<u8>,
    pub exe_name: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode, Default)]
pub struct AllowlistInfo {
    pub matched_entry: Option<Vec<u8>>,
    pub configured_entries: Option<Vec<Vec<u8>>>,
}
// Default is auto-derived: both fields are Option and default to None

/// Capability flag (carried in [`ShimInfo::features`]) by which a shim or
/// client declares it speaks the FD-less *remote* interpose protocol.
///
/// See `specs/Public/SSH-Remote-Sessions.md` §5.1 (handshake capability
/// negotiation). A remote-session daemon advertises FD-less mode and a
/// command-exec service and rejects any client that does **not** carry this
/// feature, because SCM_RIGHTS / `DuplicateHandle` FD passing cannot survive
/// an SSH stream-forward.
pub const REMOTE_FEATURE: &[u8] = b"remote";

/// Capability tokens the remote-session daemon advertises back to a client in
/// its handshake acknowledgement (newline-framed, `key=value`-free tokens
/// after the leading `OK`). A launcher/client parses these to confirm the
/// daemon negotiated FD-less mode and exposes a command-exec service.
pub const ACK_CAP_REMOTE: &str = "remote";
/// The daemon serves files without passing OS file descriptors (no
/// SCM_RIGHTS); the client must use handle-based `FsRequest` verbs.
pub const ACK_CAP_FDLESS: &str = "fdless";
/// The daemon also exposes a command-execution (PTY) service.
pub const ACK_CAP_COMMAND_EXEC: &str = "command-exec";

/// Returns `true` when the given handshake declares the [`REMOTE_FEATURE`]
/// capability in its shim feature list.
pub fn handshake_advertises_remote(data: &HandshakeData) -> bool {
    data.shim.features.iter().any(|feature| feature.as_slice() == REMOTE_FEATURE)
}

/// Build the acknowledgement line a remote-session daemon sends after a
/// successful remote handshake. The first token is the historic `OK` literal
/// (so non-capability-aware readers still observe success), followed by the
/// advertised capability tokens. The line is newline-terminated.
pub fn remote_handshake_ack() -> String {
    format!(
        "OK {} {} {}\n",
        ACK_CAP_REMOTE, ACK_CAP_FDLESS, ACK_CAP_COMMAND_EXEC
    )
}

/// The single-line rejection a remote-session daemon sends when a connecting
/// client/shim did **not** advertise the [`REMOTE_FEATURE`]. This is a typed,
/// machine-parseable refusal (leading `ERR`) rather than a panic or a silent
/// drop, so the shim surfaces a clear error instead of attempting SCM_RIGHTS.
pub const REMOTE_HANDSHAKE_REJECTION: &str =
    "ERR remote-capability-required: this daemon only serves FD-less remote clients\n";
