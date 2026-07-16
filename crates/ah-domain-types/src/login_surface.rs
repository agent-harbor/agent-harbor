// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-request login surface descriptor and registry state.
//!
//! Interactive-Login-Requests M2 replaces the single global
//! `ah-remote-view-state.json` (one active session at a time) with a
//! **request-id-keyed** surface registry: each `LoginRequest` owns its own
//! surface entry — its `DisplaySession`/window handle, its `wayvnc`/`noVNC`
//! endpoint, and its `/novnc/` proxy scope. Concurrent login requests never
//! collide (see Interactive-Login-Requests.md §"Per-request ownership and
//! lifetime", normative decisions 3 & 4).
//!
//! This module is deliberately in `ah-domain-types` because two crates must
//! agree on the on-disk shape without a dependency edge between them: `ah-cli`
//! is the **writer** (it owns the `DisplaySession` + wayvnc host and persists an
//! entry when a request enters `Pending`, tearing it down on any terminal
//! transition), while `ah-rest-server` is the **reader** (the request-scoped
//! same-origin `/novnc/{request_id}/…` proxy resolves the live upstream and
//! enforces the owner check). The types here are the shared contract.

use serde::{Deserialize, Serialize};

use crate::remote_view::{RemoteViewConfig, RemoteViewStatus};

/// The surface **kind** — where the login viewport is presented.
///
/// Mirrors the spec's `LoginSurface::LocalDesktop` vs `LoginSurface::RemoteView`
/// (Interactive-Login-Requests.md §"Surface kinds and engines").
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LoginSurfaceKind {
    /// Agent Harbor runs on the user's own machine: a real top-level window in
    /// the user's desktop session (no nested compositor, no VNC).
    LocalDesktop,
    /// Agent Harbor runs remote/headless: the login window runs inside AH's
    /// hidden nested-Sway `DisplaySession` and is surfaced through
    /// `wayvnc → noVNC`, reached via the request-scoped same-origin `/novnc/`
    /// proxy.
    RemoteView,
}

/// The login **engine** — the browser binary hosting the interactive login.
///
/// **Normative decision (Interactive-Login-Requests.md §"Surface kinds and
/// engines"): the login engine is ALWAYS a real, system Chromium, for EVERY
/// provider.** Electron is never the login host: OAuth-gated providers reject
/// the Electron user agent, and Electron's cookie/credential store diverges
/// from the system-Chromium layout. This enum has a single variant on purpose —
/// the login window is the one place the engine is not a per-provider choice.
/// (Electron remains the host for the *automation* that later consumes the
/// session; that is a different profile, bridged by the credential carry in M4.)
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LoginSurfaceEngine {
    /// A real, non-Electron system Chromium — the same browser binary the
    /// user's own desktop would use.
    #[default]
    SystemChromium,
}

impl LoginSurfaceEngine {
    /// The engine that hosts a login surface for a given provider.
    ///
    /// This intentionally ignores the provider: the login engine is
    /// provider-independent and always a real system Chromium. Kept as a
    /// function (rather than a bare constant) so the "for all providers" rule is
    /// expressed at the call site and cannot silently drift back into a
    /// per-provider match.
    pub fn for_provider(_provider: &str) -> Self {
        LoginSurfaceEngine::SystemChromium
    }

    /// Whether this engine is a real, non-Electron Chromium. Always true; the
    /// login surface never runs in Electron.
    pub fn is_real_chromium(self) -> bool {
        matches!(self, LoginSurfaceEngine::SystemChromium)
    }
}

/// The surface descriptor attached to a `LoginRequest` (the `surface` field in
/// the data model). Describes the kind, the (always-real-Chromium) engine, and
/// the viewer-reachable handle.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoginSurface {
    /// Where the viewport is presented (`local_desktop` | `remote_view`).
    pub kind: LoginSurfaceKind,
    /// The login engine — always `system_chromium` (never Electron).
    pub engine: LoginSurfaceEngine,
    /// The viewer-reachable handle:
    /// - `RemoteView` → the request-scoped same-origin proxy path
    ///   (`/novnc/{request_id}/vnc.html?…`);
    /// - `LocalDesktop` → an opaque top-level window reference (the local
    ///   desktop hands the window off directly).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

impl LoginSurface {
    /// Build the request-scoped same-origin noVNC handle for a `RemoteView`
    /// surface. The path embeds the request id so the proxy is scoped to it and
    /// can enforce the owner (see `ah-rest-server`'s `novnc_proxy`).
    pub fn remote_view_handle(request_id: &str) -> String {
        format!(
            "/novnc/{request_id}/vnc.html?path=novnc/{request_id}/websockify&autoconnect=1&resize=remote"
        )
    }

    /// A `RemoteView` surface for `request_id`, engine pinned to real Chromium.
    pub fn remote_view(request_id: &str, provider: &str) -> Self {
        Self {
            kind: LoginSurfaceKind::RemoteView,
            engine: LoginSurfaceEngine::for_provider(provider),
            handle: Some(Self::remote_view_handle(request_id)),
        }
    }

    /// A `LocalDesktop` surface, engine pinned to real Chromium.
    pub fn local_desktop(provider: &str) -> Self {
        Self {
            kind: LoginSurfaceKind::LocalDesktop,
            engine: LoginSurfaceEngine::for_provider(provider),
            handle: None,
        }
    }
}

/// The persisted per-request surface registry entry.
///
/// One of these is written per `LoginRequest.id` when the request enters
/// `Pending`, and removed on any terminal transition. The `owner` scopes access
/// to the surface: only the request owner may drive it via the request-scoped
/// `/novnc/{request_id}/…` proxy.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoginSurfaceEntry {
    /// The owning `LoginRequest` id — the registry key.
    pub request_id: String,
    /// Identity permitted to drive this surface (the WebUI session/user that
    /// owns the request). `None` means no owner check is applied (single-user
    /// local dev); when present, the proxy rejects any other caller.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The surface descriptor (kind / engine / viewer handle).
    pub surface: LoginSurface,
    /// The remote-view provider config (wayvnc bind, noVNC web-client bind).
    /// Absent for a `LocalDesktop` surface (no VNC transport).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<RemoteViewConfig>,
    /// The last-known remote-view status. Absent for `LocalDesktop`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<RemoteViewStatus>,
    /// Detached host PIDs owned by this surface (wayvnc/noVNC), signalled on
    /// teardown. The surface's lifetime is the request's lifetime — these are
    /// killed on any terminal transition, never on a clock.
    #[serde(default)]
    pub pids: Vec<u32>,
}

impl LoginSurfaceEntry {
    /// Whether `caller` is permitted to drive this surface. When the entry has
    /// no `owner`, any caller is allowed (single-user local dev). When it has an
    /// owner, only that exact identity is allowed.
    pub fn is_authorized(&self, caller: Option<&str>) -> bool {
        match &self.owner {
            None => true,
            Some(owner) => caller == Some(owner.as_str()),
        }
    }
}

/// Directory holding the per-request surface registry entries.
///
/// The `ah-cli` writer and the `ah-rest-server` reader (the request-scoped
/// `/novnc/{request_id}/…` proxy) must agree on the same directory without a
/// dependency edge between the crates, so the resolution rule lives here.
/// Honours `AH_LOGIN_SURFACE_REGISTRY_DIR` (so tests and concurrent processes
/// redirect to a unique directory), otherwise a fixed sub-directory of the
/// system temp dir. This is the request-id-keyed replacement for the single
/// global `ah-remote-view-state.json` file.
pub fn registry_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("AH_LOGIN_SURFACE_REGISTRY_DIR") {
        return std::path::PathBuf::from(dir);
    }
    std::env::temp_dir().join("ah-login-surfaces")
}

/// On-disk path for a request's surface entry. Returns `None` for a
/// `request_id` that contains path separators or `.`/`..`, so a caller-supplied
/// id can never escape the registry directory.
pub fn entry_path(request_id: &str) -> Option<std::path::PathBuf> {
    if request_id.is_empty()
        || request_id
            .chars()
            .any(|c| c == '/' || c == '\\' || c == std::path::MAIN_SEPARATOR || c == '\0')
        || request_id == ".."
        || request_id == "."
    {
        return None;
    }
    Some(registry_dir().join(format!("login-surface-{request_id}.json")))
}

/// Read the surface entry for `request_id` from the registry, refusing to read
/// through a symlink or a non-regular file (parity with the writer). Returns
/// `None` when no surface is registered for the request or the file is
/// malformed.
pub fn load_entry(request_id: &str) -> Option<LoginSurfaceEntry> {
    let path = entry_path(request_id)?;
    if let Ok(metadata) = std::fs::symlink_metadata(&path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return None;
        }
    } else {
        return None;
    }
    let data = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&data).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_surface_engine_is_real_chromium_for_all_providers() {
        // Every provider class — OAuth-gated (gemini/chatgpt via Google SSO) and
        // otherwise — resolves to a real system Chromium, never Electron.
        for provider in ["chatgpt", "gemini", "claude", "grok", "anything-else"] {
            let engine = LoginSurfaceEngine::for_provider(provider);
            assert_eq!(
                engine,
                LoginSurfaceEngine::SystemChromium,
                "provider {provider} must use real system Chromium for its login surface"
            );
            assert!(engine.is_real_chromium());
        }
    }

    #[test]
    fn remote_view_handle_is_scoped_to_request_id() {
        let handle = LoginSurface::remote_view_handle("42");
        assert!(handle.starts_with("/novnc/42/"));
        assert!(handle.contains("path=novnc/42/websockify"));
    }

    #[test]
    fn owner_authorization_rejects_non_owner() {
        let entry = LoginSurfaceEntry {
            request_id: "7".to_string(),
            owner: Some("tenant-a".to_string()),
            surface: LoginSurface::remote_view("7", "gemini"),
            config: None,
            status: None,
            pids: vec![],
        };
        assert!(entry.is_authorized(Some("tenant-a")));
        assert!(!entry.is_authorized(Some("tenant-b")));
        assert!(!entry.is_authorized(None));
    }

    #[test]
    fn ownerless_entry_allows_any_caller() {
        let entry = LoginSurfaceEntry {
            request_id: "7".to_string(),
            owner: None,
            surface: LoginSurface::local_desktop("claude"),
            config: None,
            status: None,
            pids: vec![],
        };
        assert!(entry.is_authorized(None));
        assert!(entry.is_authorized(Some("anyone")));
    }

    #[test]
    fn surface_entry_roundtrips_through_json() {
        let entry = LoginSurfaceEntry {
            request_id: "99".to_string(),
            owner: Some("owner-x".to_string()),
            surface: LoginSurface::remote_view("99", "chatgpt"),
            config: None,
            status: None,
            pids: vec![4242],
        };
        let json = serde_json::to_string(&entry).unwrap();
        let back: LoginSurfaceEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(entry, back);
        assert_eq!(back.surface.engine, LoginSurfaceEngine::SystemChromium);
    }
}
