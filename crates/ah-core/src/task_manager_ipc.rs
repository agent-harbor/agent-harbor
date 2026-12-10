// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform IPC transport for task manager framing.
//!
//! Unix uses Unix domain sockets, Windows uses named pipes.

pub use ah_ipc::{
    BoxedIpcStream, IpcListener, IpcStream, connect, connect_same_user, connect_trusted,
    is_named_pipe_path, normalize_ipc_path, to_pipe_name,
};
