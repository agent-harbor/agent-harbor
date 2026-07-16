// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote-view surface support types + host-liveness probe.
//!
//! Interactive-Login-Requests M6 removed the globally reachable ad-hoc
//! remote-view session: there is no longer a single global
//! `ah-remote-view-state.json` file, no `GET /api/v1/desktop/remote-view`
//! status endpoint, and no global `/novnc/` fallthrough. Every login surface is
//! now created, scoped, authorized, and torn down through a durable
//! `LoginRequest` and reached only via the request-scoped, owner-authorized
//! `/novnc/{request_id}/…` proxy (see [`crate::handlers::novnc_proxy`]).
//!
//! What remains here is the shared, provider-agnostic surface support:
//!
//! - [`RemoteViewStatusResponse`] — the WebUI-facing status shape the
//!   `RemoteViewPanel` component binds to. The WebUI now builds this per-request
//!   (from a `LoginRequest`'s surface) rather than from a global status endpoint,
//!   but the type stays part of the REST contract (and the generated client) so
//!   the request-scoped login card can reuse the existing noVNC embed panel.
//! - [`any_pid_alive`] — the host-liveness probe the request-scoped noVNC proxy
//!   uses to gate a surface's upstream before forwarding.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// JSON response describing a remote-view login surface for the WebUI.
///
/// This is the shape the `RemoteViewPanel` component binds to. Since M6 there is
/// no global remote-view status endpoint; the WebUI login card constructs this
/// per-request from a `LoginRequest`'s surface (pointing `web_client_url` at the
/// request-scoped `/novnc/{request_id}/…` proxy path). The type is retained in
/// the REST contract so the generated client exposes it to the WebUI.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteViewStatusResponse {
    /// Whether the login surface is currently live (the request is `Pending`
    /// with an alive host).
    pub active: bool,
    /// Provider identity (`"chatgpt"`, `"gemini"`, …) when a surface exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Connection state (`"disconnected"`, `"connecting"`, `"connected"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Number of active viewer connections.
    pub viewer_count: u32,
    /// Browser-ready URL for viewing/driving the surface — the request-scoped
    /// same-origin `/novnc/{request_id}/…` proxy path; absent when no viewer URL
    /// is available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_client_url: Option<String>,
}

/// Whether any of the persisted host PIDs is still alive.
///
/// Sentinel/placeholder PIDs (`<= 1`) are skipped so we never probe init or the
/// whole process group. Uses `kill(pid, 0)` which performs the permission /
/// existence check without delivering a signal.
///
/// Shared at crate visibility so the request-scoped noVNC reverse proxy can
/// apply the same liveness gate before forwarding a request to the upstream
/// noVNC server.
#[cfg(unix)]
pub(crate) fn any_pid_alive(pids: &[u32]) -> bool {
    pids.iter()
        .filter(|&&p| p > 1)
        .any(|&pid| unsafe { libc::kill(pid as libc::pid_t, 0) == 0 })
}

#[cfg(windows)]
pub(crate) fn any_pid_alive(pids: &[u32]) -> bool {
    // Windows has no `kill(pid, 0)`; the equivalent existence-only probe is
    // `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)`. That
    // succeeds for live processes we can query, and for exited but not-yet-
    // reaped ones we detect via `GetExitCodeProcess != STILL_ACTIVE`. Sentinel
    // PIDs (`<= 4` — 0/System-idle, 4/System) are skipped to match the Unix
    // filter's intent (never probe init-shaped IDs).
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    pids.iter().filter(|&&p| p > 4).any(|&pid| unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        let alive =
            GetExitCodeProcess(handle, &mut exit_code) != 0 && exit_code == STILL_ACTIVE as u32;
        CloseHandle(handle);
        alive
    })
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn any_pid_alive(_pids: &[u32]) -> bool {
    // Liveness probing is OS-specific; on unsupported targets assume the
    // persisted session is authoritative.
    true
}
