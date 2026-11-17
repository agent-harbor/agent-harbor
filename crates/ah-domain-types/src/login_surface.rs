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

/// The environment of the **viewer** who opens the Inbox item — the input to
/// the viewer-centric surface decision (Interactive-Login-Requests.md §"Surface
/// Provider Model", normative decision 5).
///
/// **The surface kind is decided by where the Inbox item is opened, not where
/// the request was raised.** A headless cloud step that raises a `LoginRequest`
/// cannot itself show a window; the user opening the Inbox on their own device
/// gets a `RemoteView` surface (or, if they are viewing *on* the AH host with a
/// usable display, a `LocalDesktop` one). The requester's environment does not
/// determine the surface — the viewer's does.
///
/// This is deliberately a small, serde-friendly value (not a live handle) so it
/// can be carried in a REST request from the WebUI at the moment the Inbox item
/// is opened, and unit-tested without any display/OS coupling.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ViewerContext {
    /// The viewer is opening the Inbox item **on the Agent Harbor host itself**
    /// (same machine that owns the login surface), so a real top-level window in
    /// the viewer's own desktop session is reachable.
    pub on_ah_host: bool,
    /// The viewer's environment has a usable interactive display server (a
    /// desktop session a top-level window could be shown in).
    pub has_local_display: bool,
}

impl ViewerContext {
    /// A remote/browser viewer: not on the AH host, so the only reachable
    /// viewport is the same-origin `/novnc/` proxy. This is the hosted /
    /// multi-tenant case (the common one).
    pub fn remote_browser() -> Self {
        Self {
            on_ah_host: false,
            has_local_display: false,
        }
    }

    /// A viewer sitting at the AH host with a usable desktop display.
    pub fn local_host_with_display() -> Self {
        Self {
            on_ah_host: true,
            has_local_display: true,
        }
    }

    /// The surface **kind** this viewer should be served.
    ///
    /// A `LocalDesktop` window is only reachable when the viewer is on the AH
    /// host *and* has a usable display; every other viewer (a browser on their
    /// own device, a headless-adjacent shell, a different tenant's operator) is
    /// served a viewer-reachable `RemoteView` through the request-scoped
    /// same-origin `/novnc/` proxy. Crucially, a headless *requester* never
    /// forces `RemoteView` on a local viewer and never grants `LocalDesktop` to
    /// a remote one: the decision reads only the viewer's environment.
    pub fn surface_kind(self) -> LoginSurfaceKind {
        if self.on_ah_host && self.has_local_display {
            LoginSurfaceKind::LocalDesktop
        } else {
            LoginSurfaceKind::RemoteView
        }
    }
}

impl LoginSurface {
    /// Select the surface presented to a viewer opening the Inbox item, keyed by
    /// the **viewer's** environment rather than the requester's
    /// (Interactive-Login-Requests.md §"Surface Provider Model", normative
    /// decision 5).
    ///
    /// The underlying transport (the request-owned nested-Sway `DisplaySession`
    /// with its `wayvnc`/`noVNC` bind) is created once when the request enters
    /// `Pending`; it must exist so *any* viewer can reach it, since the requester
    /// may be headless. What this decides is the handle the viewer is handed. A
    /// `RemoteView` viewer gets the request-scoped `/novnc/` path, while a
    /// `LocalDesktop` viewer (on the AH host, with a display) gets a top-level
    /// window handoff. The engine is always a real system Chromium regardless.
    pub fn for_viewer(request_id: &str, provider: &str, viewer: ViewerContext) -> Self {
        match viewer.surface_kind() {
            LoginSurfaceKind::RemoteView => Self::remote_view(request_id, provider),
            LoginSurfaceKind::LocalDesktop => Self::local_desktop(provider),
        }
    }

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

// ---------------------------------------------------------------------------
// The private sockets of an approval request's remote view (APR-AREQ6)

/// The prefix of a remote-view endpoint (`RemoteViewConfig::server_endpoint`,
/// `RemoteViewConfig::web_client_url`, `ah desktop login-session --vnc` /
/// `--novnc`) that names a Unix-domain socket path instead of a TCP
/// `host:port`.
pub const UNIX_ENDPOINT_PREFIX: &str = "unix:";

/// Overrides the directory under which approval surfaces' sockets are created
/// (a test points it at a temporary directory of its own).
pub const APPROVAL_SURFACE_SOCKET_DIR_ENV: &str = "AH_APPROVAL_SURFACE_SOCKET_DIR";

/// The socket path an endpoint names, when it is a [`UNIX_ENDPOINT_PREFIX`]
/// endpoint with an absolute path; `None` for a TCP endpoint or a relative path.
pub fn unix_endpoint_path(endpoint: &str) -> Option<&std::path::Path> {
    let path = std::path::Path::new(endpoint.strip_prefix(UNIX_ENDPOINT_PREFIX)?);
    path.is_absolute().then_some(path)
}

/// The endpoint string naming the Unix-domain socket at `path`.
pub fn unix_endpoint(path: &std::path::Path) -> String {
    format!("{UNIX_ENDPOINT_PREFIX}{}", path.display())
}

/// The directory under which every approval surface's sockets live:
/// [`APPROVAL_SURFACE_SOCKET_DIR_ENV`] when set to an absolute path, otherwise
/// `ah-approval-surfaces` in the user's runtime directory (`$XDG_RUNTIME_DIR`,
/// or `/run/user/<uid>`). `None` when the user has no runtime directory: the
/// system temporary directory is shared by every user, so it is never used.
///
/// The user's runtime directory is owner-only (`0700`, per the XDG Base
/// Directory Specification,
/// <https://specifications.freedesktop.org/basedir-spec/latest/#variables>),
/// and an agent's Linux sandbox hides it whole, with the rest of the host's
/// `/run` (`sandbox_fs::policy::plan_write_policy`, "Host session IPC is
/// hidden in every posture").
pub fn approval_surface_sockets_root() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os(APPROVAL_SURFACE_SOCKET_DIR_ENV) {
        let dir = std::path::PathBuf::from(dir);
        return dir.is_absolute().then_some(dir);
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.is_absolute());
    #[cfg(unix)]
    let runtime = runtime.or_else(|| {
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        let dir = std::path::PathBuf::from(format!("/run/user/{uid}"));
        dir.is_dir().then_some(dir)
    });
    Some(runtime?.join("ah-approval-surfaces"))
}

/// The directory of approval request `request_id`'s sockets: one directory per
/// request under [`approval_surface_sockets_root`]. `None` for an id that could
/// escape it (the rules of [`entry_path`]) or when there is no root.
pub fn approval_surface_socket_dir(request_id: &str) -> Option<std::path::PathBuf> {
    entry_path(request_id)?;
    Some(approval_surface_sockets_root()?.join(request_id))
}

/// The socket `wayvnc` serves approval request `request_id`'s display on.
pub fn approval_surface_vnc_socket(request_id: &str) -> Option<std::path::PathBuf> {
    Some(approval_surface_socket_dir(request_id)?.join("vnc.sock"))
}

/// The socket the noVNC bridge (`websockify`) serves approval request
/// `request_id`'s remote view on, and the only upstream the daemon's
/// `/novnc/{request_id}/…` proxy forwards that request's surface to.
pub fn approval_surface_novnc_socket(request_id: &str) -> Option<std::path::PathBuf> {
    Some(approval_surface_socket_dir(request_id)?.join("novnc.sock"))
}

/// Whether `dir` is a directory (not a symlink to one) owned by this process's
/// effective user and closed to everyone else (no group or other permission
/// bits): the only kind of directory an approval surface's sockets are placed
/// in, because connecting to a Unix-domain socket needs search permission on
/// every directory above it (<https://man7.org/linux/man-pages/man7/unix.7.html>,
/// "Pathname socket ownership and permissions").
#[cfg(unix)]
pub fn check_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let refuse = |why: &str| {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} {why}", dir.display()),
        ))
    };
    let metadata = std::fs::symlink_metadata(dir)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return refuse("is not a directory");
    }
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return refuse("is not owned by this user");
    }
    if metadata.mode() & 0o077 != 0 {
        return refuse("is open to other users (its mode must be 0700)");
    }
    Ok(())
}

/// Create `dir` owner-only (`0700`), or close an existing one of this user's to
/// everyone else, and check it ([`check_private_dir`]).
#[cfg(unix)]
fn make_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(dir)?;
            // SAFETY: `geteuid` has no preconditions and cannot fail.
            if metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o077 != 0
            {
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        Err(error) => return Err(error),
    }
    check_private_dir(dir)
}

/// Create (or reuse) the private directory of approval request `request_id`'s
/// sockets, and every directory from [`approval_surface_sockets_root`] down,
/// each owner-only ([`check_private_dir`]). Stale sockets of an earlier surface
/// of the request are removed. Answers the directory.
#[cfg(unix)]
pub fn prepare_approval_surface_socket_dir(
    request_id: &str,
) -> std::io::Result<std::path::PathBuf> {
    let root = approval_surface_sockets_root().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the user has no runtime directory (XDG_RUNTIME_DIR) for an approval surface's sockets",
        )
    })?;
    let dir = approval_surface_socket_dir(request_id).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid request id")
    })?;
    make_private_dir(&root)?;
    make_private_dir(&dir)?;
    for socket in [
        approval_surface_vnc_socket(request_id),
        approval_surface_novnc_socket(request_id),
    ]
    .into_iter()
    .flatten()
    {
        match std::fs::remove_file(&socket) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(dir)
}

/// Remove approval request `request_id`'s sockets and their directory, if any
/// (the surface was reaped). Best effort.
pub fn remove_approval_surface_socket_dir(request_id: &str) {
    for socket in [
        approval_surface_vnc_socket(request_id),
        approval_surface_novnc_socket(request_id),
    ]
    .into_iter()
    .flatten()
    {
        let _ = std::fs::remove_file(socket);
    }
    if let Some(dir) = approval_surface_socket_dir(request_id) {
        let _ = std::fs::remove_dir(dir);
    }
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

    /// Viewer-centric surface selection (normative decision 5): the surface kind
    /// is decided by the VIEWER's environment, not the requester's. A headless
    /// requester never forces the kind — the same request id yields RemoteView
    /// for a remote-browser viewer and LocalDesktop for an on-host viewer.
    #[test]
    fn surface_kind_is_decided_by_viewer_not_requester() {
        // A remote/browser viewer (the hosted, headless-requester common case) is
        // served the viewer-reachable RemoteView surface.
        let remote = ViewerContext::remote_browser();
        assert_eq!(remote.surface_kind(), LoginSurfaceKind::RemoteView);
        let remote_surface = LoginSurface::for_viewer("42", "gemini", remote);
        assert_eq!(remote_surface.kind, LoginSurfaceKind::RemoteView);
        assert_eq!(
            remote_surface.handle.as_deref(),
            Some(LoginSurface::remote_view_handle("42").as_str()),
            "a RemoteView viewer is handed the request-scoped /novnc/ path"
        );

        // A viewer on the AH host with a usable display is served a LocalDesktop
        // window handoff (no VNC handle).
        let local = ViewerContext::local_host_with_display();
        assert_eq!(local.surface_kind(), LoginSurfaceKind::LocalDesktop);
        let local_surface = LoginSurface::for_viewer("42", "gemini", local);
        assert_eq!(local_surface.kind, LoginSurfaceKind::LocalDesktop);
        assert!(local_surface.handle.is_none());

        // On the AH host but WITHOUT a usable display → still RemoteView (there is
        // no window to hand off), proving the display gate, not just the host bit.
        let host_no_display = ViewerContext {
            on_ah_host: true,
            has_local_display: false,
        };
        assert_eq!(host_no_display.surface_kind(), LoginSurfaceKind::RemoteView);

        // The engine is a real system Chromium regardless of the viewer kind.
        assert_eq!(remote_surface.engine, LoginSurfaceEngine::SystemChromium);
        assert_eq!(local_surface.engine, LoginSurfaceEngine::SystemChromium);
    }

    /// M6 (Escalation surfaces) — `test_login_escalation_rejects_screencast_surface`.
    ///
    /// An interactive login surface must NEVER be a CDP screencast: a login needs
    /// real navigation chrome (choose the OAuth provider, recover a wrong
    /// password, verify origin vs a phishing page), so the only surfaces the
    /// selector may offer are `LocalDesktop` and `RemoteView`. CDP
    /// screencast+input is reserved for MID-RUN CAPTCHA intervention on an
    /// already-loaded page — a different subsystem, deliberately absent from these
    /// login-surface types (specs/Interactive-Login-Requests.md §"Surface Provider
    /// Model"; Credential-Automation.md §"Escalation surfaces"). This test locks
    /// that invariant **structurally** (a compile-time exhaustiveness guard) and
    /// **behaviourally** (across every viewer environment and every constructor).
    #[test]
    fn test_login_escalation_rejects_screencast_surface() {
        // Structural guard: the login-surface kinds are EXACTLY the two
        // navigation-chrome variants. This match is exhaustive with no wildcard,
        // so introducing a `Screencast` variant would fail to compile here and
        // force a reviewer to reckon with the login-never-screencast invariant.
        fn is_navigation_chrome(kind: LoginSurfaceKind) -> bool {
            match kind {
                LoginSurfaceKind::LocalDesktop | LoginSurfaceKind::RemoteView => true,
            }
        }

        // Behavioural guard: across EVERY viewer environment, the selected login
        // surface is a navigation-chrome surface hosted by a real Chromium —
        // never a screencast surface.
        for on_ah_host in [false, true] {
            for has_local_display in [false, true] {
                let viewer = ViewerContext {
                    on_ah_host,
                    has_local_display,
                };
                assert!(
                    is_navigation_chrome(viewer.surface_kind()),
                    "viewer {viewer:?} must be served a navigation-chrome login surface, never screencast"
                );
                let surface = LoginSurface::for_viewer("req-escalation", "gemini", viewer);
                assert!(
                    is_navigation_chrome(surface.kind),
                    "for_viewer must never yield a screencast login surface for {viewer:?}"
                );
                assert!(
                    surface.engine.is_real_chromium(),
                    "the login engine is always a real Chromium, never a screencast/Electron host"
                );
            }
        }

        // The explicit constructors likewise only ever produce navigation-chrome
        // surfaces.
        assert!(is_navigation_chrome(
            LoginSurface::remote_view("r", "claude").kind
        ));
        assert!(is_navigation_chrome(
            LoginSurface::local_desktop("claude").kind
        ));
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

    #[test]
    fn a_unix_endpoint_names_an_absolute_socket_path_and_a_tcp_one_none() {
        assert_eq!(
            unix_endpoint_path("unix:/run/user/1/s/novnc.sock"),
            Some(std::path::Path::new("/run/user/1/s/novnc.sock"))
        );
        for not_unix in ["127.0.0.1:6080", "unix:relative.sock", "unix:", "/abs.sock"] {
            assert_eq!(unix_endpoint_path(not_unix), None, "{not_unix:?}");
        }
        let path = std::path::Path::new("/run/user/1/s/vnc.sock");
        assert_eq!(unix_endpoint_path(&unix_endpoint(path)), Some(path));
    }

    /// APR-AREQ6: an approval surface's sockets sit only in a directory closed
    /// to other users; a looser directory of this user's is closed, a symlink
    /// is refused.
    #[cfg(unix)]
    #[test]
    fn approval_surface_sockets_live_only_in_an_owner_only_directory() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("surfaces");
        make_private_dir(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{mode:o}");

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            check_private_dir(&dir).is_err(),
            "a 0755 directory is not private"
        );
        make_private_dir(&dir).unwrap();
        check_private_dir(&dir).unwrap();

        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(check_private_dir(&link).is_err(), "a symlink is refused");
        assert!(make_private_dir(&link).is_err(), "a symlink is refused");
        let file = temp.path().join("file");
        std::fs::write(&file, b"").unwrap();
        assert!(make_private_dir(&file).is_err(), "a file is refused");

        for bad in ["", ".", "..", "a/b"] {
            assert!(approval_surface_socket_dir(bad).is_none(), "{bad:?}");
        }
    }
}
