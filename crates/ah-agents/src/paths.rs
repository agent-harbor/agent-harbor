// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared path helpers for cross-platform runtime defaults.

use std::path::PathBuf;

/// Default directory for per-execution session IPC endpoints.
///
/// This is intentionally rooted under ah-core's runtime IPC base so agent-side
/// defaults align with task-manager IPC conventions on every platform.
pub(crate) fn default_session_socket_dir() -> PathBuf {
    ah_core::task_manager_wire::socket_dir().join("sessions")
}
