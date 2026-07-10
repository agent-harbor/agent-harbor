// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote-view status endpoint.
//!
//! Surfaces the state of a wayvnc/noVNC (or RustDesk) remote-view session to
//! the WebUI so a user can view and drive the agent's headless desktop session
//! from their browser — e.g. to complete an interactive login at
//! `chatgpt.com`.
//!
//! The session itself is started out-of-band by the CLI
//! (`ah desktop login-session` / `ah desktop remote-view-start`), which
//! persists `{status, config, pids}` to a JSON state file. This handler reads
//! that same file — replicating the CLI's path resolution
//! (`$AH_REMOTE_VIEW_STATE_PATH`, else a fixed file under the system temp dir)
//! — and reports whether a session is currently live, deriving the browser
//! noVNC URL for wayvnc sessions.

use crate::ServerResult;
use ah_domain_types::remote_view::{RemoteViewConfig, RemoteViewProvider, RemoteViewStatus};
use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// JSON response describing the current remote-view session for the WebUI.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteViewStatusResponse {
    /// Whether a remote-view host is currently running (state file present and
    /// at least one persisted host PID is alive).
    pub active: bool,
    /// Provider identity (`"rustdesk"` or `"wayvnc"`) when a session exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Connection state (`"disconnected"`, `"connecting"`, `"connected"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Number of active viewer connections.
    pub viewer_count: u32,
    /// Browser-ready URL for viewing/driving the session. For wayvnc this is a
    /// fully composed noVNC `vnc.html` URL; absent when no web client is served.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_client_url: Option<String>,
}

impl RemoteViewStatusResponse {
    /// The response returned when no session is active (no state file, an
    /// unreadable file, or no live host PID).
    fn inactive() -> Self {
        Self {
            active: false,
            provider: None,
            state: None,
            viewer_count: 0,
            web_client_url: None,
        }
    }
}

/// Resolve the path to the remote-view state file.
///
/// This intentionally mirrors `remote_view_cmd::state_path` in `ah-cli`: honour
/// `AH_REMOTE_VIEW_STATE_PATH` (so tests and concurrent processes can redirect
/// to a unique file), otherwise fall back to a fixed file under the system
/// temp directory. The two crates do not share code here on purpose — the CLI
/// owns the writer, this handler is a read-only consumer — but the resolution
/// rule must stay identical for them to agree on the same file.
///
/// Shared at crate visibility so the same-origin noVNC reverse proxy
/// (`handlers::novnc_proxy`) reads exactly the same file.
pub(crate) fn state_path() -> std::path::PathBuf {
    if let Some(path) = std::env::var_os("AH_REMOTE_VIEW_STATE_PATH") {
        return std::path::PathBuf::from(path);
    }
    std::env::temp_dir().join("ah-remote-view-state.json")
}

/// Whether any of the persisted host PIDs is still alive.
///
/// Sentinel/placeholder PIDs (`<= 1`) are skipped so we never probe init or the
/// whole process group. Uses `kill(pid, 0)` which performs the permission /
/// existence check without delivering a signal.
///
/// Shared at crate visibility so the noVNC reverse proxy can apply the same
/// liveness gate before forwarding a request to the upstream noVNC server.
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

/// Deserialize the persisted `{status, config, pids}` triple from the state
/// file. Returns `None` when the file is absent or malformed.
///
/// Symlinks (and any non-regular file at the resolved path) are refused so a
/// local attacker who lost the create race for the fixed state-file path
/// cannot redirect the daemon to attacker-controlled JSON. The CLI's writer
/// makes the same check; this keeps the reader on parity.
///
/// Shared at crate visibility so the noVNC reverse proxy can resolve the live
/// upstream bind from the same persisted state this handler reports on.
pub(crate) fn load_state() -> Option<(RemoteViewStatus, RemoteViewConfig, Vec<u32>)> {
    let path = state_path();
    if let Ok(metadata) = std::fs::symlink_metadata(&path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return None;
        }
    }
    let data = std::fs::read_to_string(&path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&data).ok()?;
    let status: RemoteViewStatus = serde_json::from_value(val["status"].clone()).ok()?;
    let config: RemoteViewConfig = serde_json::from_value(val["config"].clone()).ok()?;
    let pids: Vec<u32> = serde_json::from_value(val["pids"].clone()).unwrap_or_default();
    Some((status, config, pids))
}

/// Same-origin noVNC web-client URL served through the in-process reverse proxy
/// (`handlers::novnc_proxy`).
///
/// The WebUI shell ships a strict CSP (`default-src 'self'`, with `frame-src`
/// and `connect-src` effectively `'self'`), so the iframe and the VNC WebSocket
/// must both be same-origin. Rather than point the iframe at the noVNC server's
/// own `host:port` (a cross-origin URL the CSP would block), we return a
/// relative URL under `/novnc/`, which the server reverse-proxies to the local
/// noVNC bind. `path=novnc/websockify` tells the noVNC client to open its VNC
/// WebSocket at `/novnc/websockify` (same origin), which the proxy upgrades and
/// relays to the upstream `/websockify`. `autoconnect=1` connects immediately;
/// `resize=remote` asks the server to match the viewer's geometry.
///
/// The `host:port` persisted in `config.web_client_url` is intentionally not
/// embedded here — it is only used server-side by the proxy to reach the
/// upstream — so the URL is independent of where noVNC happens to be bound.
const NOVNC_SAME_ORIGIN_URL: &str =
    "/novnc/vnc.html?path=novnc/websockify&autoconnect=1&resize=remote";

/// Build the WebUI response from persisted state, accounting for process
/// liveness and provider-specific web-client URL composition.
fn build_response(
    status: &RemoteViewStatus,
    config: &RemoteViewConfig,
    pids: &[u32],
) -> RemoteViewStatusResponse {
    if !any_pid_alive(pids) {
        return RemoteViewStatusResponse::inactive();
    }

    // For wayvnc the persisted `web_client_url` is the noVNC bind `host:port`,
    // reachable only by the in-process reverse proxy; the browser instead loads
    // the same-origin proxied URL so it passes the WebUI CSP. RustDesk persists
    // an already-usable web client URL, so pass it through unchanged.
    let web_client_url = config.web_client_url.as_ref().map(|wc| match config.provider {
        RemoteViewProvider::Wayvnc => NOVNC_SAME_ORIGIN_URL.to_string(),
        RemoteViewProvider::Rustdesk => wc.clone(),
    });

    // The provider/state enums serialize to plain strings ("wayvnc",
    // "connected", …); surface those string forms to the WebUI.
    let provider = serde_json::to_value(&status.provider)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string));
    let state = serde_json::to_value(&status.state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string));

    RemoteViewStatusResponse {
        active: true,
        provider,
        state,
        viewer_count: status.viewer_count,
        web_client_url,
    }
}

/// `GET /api/v1/desktop/remote-view` — report the current remote-view session.
///
/// Returns `active: false` (with all optional fields omitted) when no session
/// is running; otherwise reports the provider, connection state, viewer count,
/// and a browser-ready web-client URL.
#[utoipa::path(
    get,
    path = "/api/v1/desktop/remote-view",
    responses(
        (status = 200, description = "Current remote-view session status", body = RemoteViewStatusResponse)
    ),
    tag = "desktop"
)]
pub async fn get_remote_view_status() -> ServerResult<Json<RemoteViewStatusResponse>> {
    let response = match load_state() {
        Some((status, config, pids)) => build_response(&status, &config, &pids),
        None => RemoteViewStatusResponse::inactive(),
    };
    Ok(Json(response))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::remote_view::RemoteViewConnectionState;

    /// Drop guard that points `AH_REMOTE_VIEW_STATE_PATH` at a per-test temp
    /// file so parallel test processes don't share the global state file.
    struct StatePathGuard {
        _temp_dir: tempfile::TempDir,
        path: std::path::PathBuf,
        previous: Option<std::ffi::OsString>,
    }

    impl StatePathGuard {
        fn new() -> Self {
            let temp_dir = tempfile::tempdir().expect("create remote-view test temp dir");
            let path = temp_dir.path().join("ah-remote-view-state.json");
            let previous = std::env::var_os("AH_REMOTE_VIEW_STATE_PATH");
            unsafe {
                std::env::set_var("AH_REMOTE_VIEW_STATE_PATH", &path);
            }
            Self {
                _temp_dir: temp_dir,
                path,
                previous,
            }
        }

        fn write_state(&self, status: &RemoteViewStatus, config: &RemoteViewConfig, pids: &[u32]) {
            let combined = serde_json::json!({
                "status": status,
                "config": config,
                "pids": pids,
            });
            std::fs::write(&self.path, serde_json::to_string_pretty(&combined).unwrap()).unwrap();
        }
    }

    impl Drop for StatePathGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var("AH_REMOTE_VIEW_STATE_PATH", value),
                    None => std::env::remove_var("AH_REMOTE_VIEW_STATE_PATH"),
                }
            }
        }
    }

    #[tokio::test]
    #[serial_test::serial(remote_view_state)]
    async fn returns_inactive_when_state_file_absent() {
        let guard = StatePathGuard::new();
        // Ensure the file does not exist.
        let _ = std::fs::remove_file(&guard.path);

        let Json(resp) = get_remote_view_status().await.unwrap();
        assert!(!resp.active);
        assert_eq!(resp.provider, None);
        assert_eq!(resp.state, None);
        assert_eq!(resp.viewer_count, 0);
        assert_eq!(resp.web_client_url, None);
    }

    #[tokio::test]
    #[serial_test::serial(remote_view_state)]
    async fn composes_novnc_url_for_live_wayvnc_session() {
        let guard = StatePathGuard::new();

        // Use our own PID as a guaranteed-live host PID so the liveness probe
        // reports the session active without spawning anything.
        let live_pid = std::process::id();

        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Wayvnc,
            server_endpoint: "0.0.0.0:5900".to_string(),
            host_id: "login-session-test".to_string(),
            access_token: None,
            web_client_url: Some("0.0.0.0:6080".to_string()),
        };
        let status = RemoteViewStatus {
            provider: RemoteViewProvider::Wayvnc,
            state: RemoteViewConnectionState::Connected,
            viewer_count: 0,
            host_pid: Some(live_pid),
        };
        guard.write_state(&status, &config, &[live_pid]);

        let Json(resp) = get_remote_view_status().await.unwrap();
        assert!(resp.active);
        assert_eq!(resp.provider.as_deref(), Some("wayvnc"));
        assert_eq!(resp.state.as_deref(), Some("connected"));
        // wayvnc sessions are surfaced as a same-origin relative URL so the
        // iframe + its VNC WebSocket pass the WebUI CSP; the proxy resolves the
        // real upstream bind server-side.
        assert_eq!(
            resp.web_client_url.as_deref(),
            Some("/novnc/vnc.html?path=novnc/websockify&autoconnect=1&resize=remote")
        );
    }

    #[tokio::test]
    #[serial_test::serial(remote_view_state)]
    async fn returns_inactive_when_host_pid_is_dead() {
        let guard = StatePathGuard::new();

        // PID 2 is filtered out by the liveness probe (treated as a sentinel),
        // so a session whose only PID is <= 1 is reported inactive. Use a
        // very-high PID that is overwhelmingly unlikely to be in use.
        let dead_pid: u32 = 4_000_000_000;
        let config = RemoteViewConfig {
            provider: RemoteViewProvider::Wayvnc,
            server_endpoint: "0.0.0.0:5900".to_string(),
            host_id: "dead-session".to_string(),
            access_token: None,
            web_client_url: Some("0.0.0.0:6080".to_string()),
        };
        let status = RemoteViewStatus {
            provider: RemoteViewProvider::Wayvnc,
            state: RemoteViewConnectionState::Connected,
            viewer_count: 0,
            host_pid: Some(dead_pid),
        };
        guard.write_state(&status, &config, &[dead_pid]);

        let Json(resp) = get_remote_view_status().await.unwrap();
        assert!(!resp.active);
    }
}
