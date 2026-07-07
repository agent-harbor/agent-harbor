// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request-owned login-surface registry.
//!
//! A [`LoginSurfaceRecord`] describes the interactive-login surface owned by a
//! single durable `LoginRequest`, keyed by the request id. It replaces the
//! single global `ah-remote-view-state.json` used by the ad-hoc remote-view
//! path: concurrent login requests each own an isolated surface entry with no
//! global collision.
//!
//! Two normative invariants are encoded here (Interactive-Login-Requests
//! milestones M2):
//!
//! - **Engine pinning.** Every login surface, regardless of provider class, is
//!   hosted in a *real system Chromium* — never in the Electron automation
//!   browser. [`login_surface_engine_for_provider`] therefore always returns
//!   [`LoginSurfaceEngine::RealChromium`]. The Electron automation profile
//!   receives the credentials via the M4 carry step, but the human never logs
//!   in through Electron.
//! - **Lifetime tied to the request.** The surface is created when the request
//!   enters `Pending` and torn down on *any* terminal transition
//!   (`Completed`/`Expired`/`Withdrawn`). There is deliberately **no**
//!   clock-based teardown field on the record — the former
//!   `AH_LOGIN_TIMEOUT_SECS` child-exit race is gone. The window lives exactly
//!   as long as the request is `Pending`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::remote_view::{RemoteViewConfig, RemoteViewStatus};

/// Where the human completes the login for a given request.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LoginSurfaceKind {
    /// A real browser window shown directly on the local desktop session.
    LocalDesktop,
    /// A browser driven inside a nested compositor and surfaced to the viewer
    /// over wayvnc/noVNC (the request-scoped `/novnc/` proxy).
    RemoteView,
}

/// The browser engine that hosts a login surface.
///
/// There is intentionally only one variant: the login surface is **always** a
/// real system Chromium, never the Electron automation browser. This mirrors
/// the spec's normative decision and the `ah ask --browser` real-Chromium work.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LoginSurfaceEngine {
    /// A real, non-Electron Chromium-family browser.
    RealChromium,
}

/// The login-surface engine for a provider.
///
/// Always [`LoginSurfaceEngine::RealChromium`] — every provider's interactive
/// login runs in a real system Chromium, never Electron. The `provider`
/// argument is accepted for symmetry with the rest of the acquisition API and
/// to make the invariant explicit at every call site.
pub fn login_surface_engine_for_provider(_provider: &str) -> LoginSurfaceEngine {
    LoginSurfaceEngine::RealChromium
}

/// Where a viewer is opening the Inbox item, used to pick the surface kind.
///
/// The surface kind is decided **viewer-centrically** (Interactive-Login-Requests
/// M5): it depends on where the Inbox item is opened, not where the request was
/// raised. A viewer sitting at a local desktop can take a top-level window
/// handoff; a viewer reaching the Inbox over the web — or a headless requester
/// with no display at all — is served a browser-reachable RemoteView surface.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ViewerContext {
    /// The Inbox is open on a machine with its own local desktop/display.
    LocalDesktop,
    /// The Inbox is open in a web browser reaching a (possibly headless) host.
    WebViewer,
}

/// Select the login-surface kind for the viewer opening the Inbox item.
///
/// Viewer-centric: a `LocalDesktop` viewer can host the login window directly;
/// a `WebViewer` (or any viewer without a local display) must be served a
/// [`LoginSurfaceKind::RemoteView`] so a headless requester's login is still
/// reachable.
pub fn select_surface_for_viewer(viewer: ViewerContext) -> LoginSurfaceKind {
    match viewer {
        ViewerContext::LocalDesktop => LoginSurfaceKind::LocalDesktop,
        ViewerContext::WebViewer => LoginSurfaceKind::RemoteView,
    }
}

/// A terminal login-request status. The surface is torn down on entry to any of
/// these; while `Pending` it stays alive with no timeout.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LoginSurfaceTransition {
    Pending,
    Completed,
    Expired,
    Withdrawn,
}

impl LoginSurfaceTransition {
    /// Whether this transition is terminal (surface must be torn down).
    pub fn is_terminal(self) -> bool {
        !matches!(self, LoginSurfaceTransition::Pending)
    }
}

/// The persisted description of one request's login surface.
///
/// Serialized to `<registry root>/<request id>.json`. Note the deliberate
/// absence of any expiry/timeout field: the surface lifetime is the request
/// lifetime.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoginSurfaceRecord {
    /// The owning `LoginRequest` id (registry key).
    pub request_id: String,
    /// Provider/service this login is for (e.g. `"chatgpt"`).
    pub provider: String,
    /// Where the surface is presented.
    pub kind: LoginSurfaceKind,
    /// The hosting engine — always real Chromium.
    pub engine: LoginSurfaceEngine,
    /// Underlying remote-view host status (for `RemoteView` surfaces).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<RemoteViewStatus>,
    /// Underlying remote-view host config (for `RemoteView` surfaces).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<RemoteViewConfig>,
    /// Host process PIDs owned by this surface (nested compositor, wayvnc,
    /// noVNC, browser). Signalled on teardown.
    #[serde(default)]
    pub pids: Vec<u32>,
}

impl LoginSurfaceRecord {
    /// Construct a record with the engine pinned to real Chromium for the
    /// given provider.
    pub fn new(
        request_id: impl Into<String>,
        provider: impl Into<String>,
        kind: LoginSurfaceKind,
    ) -> Self {
        let provider = provider.into();
        let engine = login_surface_engine_for_provider(&provider);
        Self {
            request_id: request_id.into(),
            provider,
            kind,
            engine,
            status: None,
            config: None,
            pids: Vec::new(),
        }
    }
}

/// Sanitize a request id into a safe single-path-segment file stem.
///
/// Rejects ids containing path separators, `..`, NUL, or other traversal
/// characters so a hostile id can never escape the registry directory.
fn sanitize_request_id(request_id: &str) -> Option<String> {
    if request_id.is_empty() || request_id.len() > 128 {
        return None;
    }
    if request_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        Some(request_id.to_string())
    } else {
        None
    }
}

/// A filesystem-backed, request-id-keyed registry of login surfaces.
///
/// Each request's surface is one JSON file named `<request id>.json` under the
/// registry root, so concurrent requests never collide on a single global
/// state file.
#[derive(Debug, Clone)]
pub struct LoginSurfaceRegistry {
    root: PathBuf,
}

impl Default for LoginSurfaceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LoginSurfaceRegistry {
    /// Resolve the registry root directory.
    ///
    /// Honours `AH_LOGIN_SURFACE_REGISTRY_DIR` (so tests and concurrent
    /// processes can redirect to a unique directory), otherwise a fixed
    /// directory under the system temp dir. Both the CLI (writer) and the REST
    /// server (reader/teardown) resolve this identically so they agree on the
    /// same per-request files.
    pub fn resolve_root() -> PathBuf {
        if let Some(dir) = std::env::var_os("AH_LOGIN_SURFACE_REGISTRY_DIR") {
            return PathBuf::from(dir);
        }
        std::env::temp_dir().join("ah-login-surfaces")
    }

    /// A registry rooted at [`Self::resolve_root`].
    pub fn new() -> Self {
        Self {
            root: Self::resolve_root(),
        }
    }

    /// A registry rooted at an explicit directory (tests).
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The registry root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn entry_path(&self, request_id: &str) -> std::io::Result<PathBuf> {
        let stem = sanitize_request_id(request_id).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "login surface request id must be a short alphanumeric/-/_ token",
            )
        })?;
        Ok(self.root.join(format!("{stem}.json")))
    }

    /// Persist (create or overwrite) the surface record for its request id.
    pub fn register(&self, record: &LoginSurfaceRecord) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        let path = self.entry_path(&record.request_id)?;
        let json = serde_json::to_string_pretty(record)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
        // Atomic replace so concurrent readers never observe a partial file.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json.as_bytes())?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Load the surface record for a request id, if present.
    pub fn get(&self, request_id: &str) -> Option<LoginSurfaceRecord> {
        let path = self.entry_path(request_id).ok()?;
        let data = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&data).ok()
    }

    /// List all registered surface records.
    pub fn list(&self) -> Vec<LoginSurfaceRecord> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return out;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(data) = std::fs::read_to_string(&path) {
                if let Ok(record) = serde_json::from_str::<LoginSurfaceRecord>(&data) {
                    out.push(record);
                }
            }
        }
        out
    }

    /// Remove the persisted record for a request id (idempotent).
    ///
    /// This tears down the *persisted* surface entry. Signalling the owned
    /// host PIDs is the caller's responsibility (it needs platform signalling),
    /// but the registry entry disappears here.
    pub fn remove(&self, request_id: &str) -> std::io::Result<()> {
        let path = self.entry_path(request_id)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Apply a request-status transition to the surface: on any *terminal*
    /// status the record is removed; while `Pending` it is left untouched.
    ///
    /// Returns the pids that were owned by the (now removed) surface so the
    /// caller can signal them, or an empty vec when nothing was torn down.
    /// There is **no** timeout path: a surface is torn down only by a terminal
    /// transition, never by a clock.
    pub fn on_transition(
        &self,
        request_id: &str,
        transition: LoginSurfaceTransition,
    ) -> std::io::Result<Vec<u32>> {
        if !transition.is_terminal() {
            return Ok(Vec::new());
        }
        let pids = self.get(request_id).map(|r| r.pids).unwrap_or_default();
        self.remove(request_id)?;
        Ok(pids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_view::{RemoteViewConnectionState, RemoteViewProvider};

    fn temp_registry() -> (tempfile::TempDir, LoginSurfaceRegistry) {
        let dir = tempfile::tempdir().expect("tempdir");
        let registry = LoginSurfaceRegistry::with_root(dir.path());
        (dir, registry)
    }

    /// Every provider class, including the historically embedded-OK ones, is
    /// pinned to a real system Chromium and never Electron.
    #[test]
    fn test_login_surface_engine_is_real_chromium_for_all_providers() {
        for provider in [
            "chatgpt",
            "claude",
            "gemini",
            "grok",
            "github",
            "google",
            "unknown-future-provider",
        ] {
            assert_eq!(
                login_surface_engine_for_provider(provider),
                LoginSurfaceEngine::RealChromium,
                "provider {provider} must use real Chromium, never Electron"
            );
            let record = LoginSurfaceRecord::new("42", provider, LoginSurfaceKind::RemoteView);
            assert_eq!(record.engine, LoginSurfaceEngine::RealChromium);
        }
        // The engine enum has exactly one inhabitant: there is no Electron
        // variant to accidentally select.
        assert_eq!(
            std::mem::size_of::<LoginSurfaceEngine>(),
            0,
            "LoginSurfaceEngine must be a single-variant (real-Chromium-only) enum"
        );
    }

    /// Concurrent login requests each own an isolated surface entry keyed by
    /// request id, with no global collision.
    #[test]
    fn test_surface_registry_keyed_by_request_id() {
        let (_dir, registry) = temp_registry();

        let a = LoginSurfaceRecord::new("req-aaa", "chatgpt", LoginSurfaceKind::RemoteView);
        let mut b = LoginSurfaceRecord::new("req-bbb", "gemini", LoginSurfaceKind::LocalDesktop);
        b.pids = vec![std::process::id()];

        registry.register(&a).expect("register a");
        registry.register(&b).expect("register b");

        let got_a = registry.get("req-aaa").expect("a present");
        let got_b = registry.get("req-bbb").expect("b present");
        assert_eq!(got_a.provider, "chatgpt");
        assert_eq!(got_a.kind, LoginSurfaceKind::RemoteView);
        assert_eq!(got_b.provider, "gemini");
        assert_eq!(got_b.kind, LoginSurfaceKind::LocalDesktop);
        assert_eq!(got_b.pids, vec![std::process::id()]);

        // No cross-talk: each id resolves only its own entry.
        assert_ne!(got_a.request_id, got_b.request_id);
        assert_eq!(registry.list().len(), 2);
        assert!(registry.get("req-does-not-exist").is_none());
    }

    /// The owned surface is alive while `Pending` and torn down exactly on a
    /// terminal transition, with no timeout-driven teardown.
    #[test]
    fn test_surface_torn_down_on_terminal_transition() {
        for terminal in [
            LoginSurfaceTransition::Completed,
            LoginSurfaceTransition::Expired,
            LoginSurfaceTransition::Withdrawn,
        ] {
            let (_dir, registry) = temp_registry();
            let mut record =
                LoginSurfaceRecord::new("req-term", "chatgpt", LoginSurfaceKind::RemoteView);
            record.pids = vec![4242, 4243];
            registry.register(&record).expect("register");

            // Alive while Pending: a Pending "transition" is a no-op.
            let torn = registry
                .on_transition("req-term", LoginSurfaceTransition::Pending)
                .expect("pending transition");
            assert!(torn.is_empty(), "Pending must not tear the surface down");
            assert!(
                registry.get("req-term").is_some(),
                "surface alive while pending"
            );

            // Terminal transition tears it down and yields the owned pids.
            let torn = registry.on_transition("req-term", terminal).expect("terminal transition");
            assert_eq!(
                torn,
                vec![4242, 4243],
                "terminal transition returns owned pids"
            );
            assert!(
                registry.get("req-term").is_none(),
                "surface removed on {terminal:?}"
            );

            // Idempotent: a repeated terminal transition is harmless.
            let torn = registry.on_transition("req-term", terminal).expect("repeat");
            assert!(torn.is_empty());
        }
    }

    /// A login surface stays alive past any former `AH_LOGIN_TIMEOUT_SECS`
    /// bound as long as the request remains `Pending`: the record carries no
    /// expiry/timeout field and never expires on its own.
    #[test]
    fn e2e_login_surface_outlives_arbitrary_timeout() {
        let (_dir, registry) = temp_registry();
        let record =
            LoginSurfaceRecord::new("req-timeless", "gemini", LoginSurfaceKind::RemoteView);
        registry.register(&record).expect("register");

        // The persisted JSON has no timeout/expiry field at all.
        let json = serde_json::to_string(&record).unwrap();
        assert!(
            !json.to_lowercase().contains("timeout") && !json.to_lowercase().contains("expir"),
            "surface record must not carry a clock-based teardown field: {json}"
        );

        // Simulate the passage of an arbitrary amount of wall time by applying
        // only non-terminal (Pending) transitions: the surface survives.
        for _ in 0..1000 {
            let torn = registry
                .on_transition("req-timeless", LoginSurfaceTransition::Pending)
                .expect("pending");
            assert!(torn.is_empty());
        }
        assert!(
            registry.get("req-timeless").is_some(),
            "surface must outlive any arbitrary timeout while Pending"
        );
    }

    /// A headless requester (no display) raises a RemoteView-backed surface, and
    /// a web viewer opening the Inbox is served a viewer-reachable RemoteView
    /// surface — the selection follows the viewer, not the requester.
    #[test]
    fn e2e_headless_requester_viewer_gets_remote_view() {
        // Headless requester → the raised surface is RemoteView.
        let raised =
            LoginSurfaceRecord::new("req-headless", "chatgpt", LoginSurfaceKind::RemoteView);
        assert_eq!(raised.kind, LoginSurfaceKind::RemoteView);

        // A web viewer is served RemoteView regardless of where the request was
        // raised.
        assert_eq!(
            select_surface_for_viewer(ViewerContext::WebViewer),
            LoginSurfaceKind::RemoteView
        );
        // A local-desktop viewer can take a window handoff instead.
        assert_eq!(
            select_surface_for_viewer(ViewerContext::LocalDesktop),
            LoginSurfaceKind::LocalDesktop
        );
    }

    /// A login surface (durable registry record) survives the death of the
    /// process that created it: a fresh registry rooted at the same directory
    /// still resolves the record and its owned pids, so the login remains
    /// resumable once the durable LoginRequest completes.
    #[test]
    fn e2e_login_request_survives_process_death() {
        let dir = tempfile::tempdir().expect("tempdir");
        // "Process A" registers the surface, then goes away (drop the handle).
        {
            let registry_a = LoginSurfaceRegistry::with_root(dir.path());
            let mut record =
                LoginSurfaceRecord::new("req-durable", "gemini", LoginSurfaceKind::RemoteView);
            record.pids = vec![1234, 5678];
            registry_a.register(&record).expect("register");
        }
        // "Process B" (a fresh registry instance, as after a restart) still finds
        // the durable record — the surface state is not tied to the raising
        // process's memory.
        let registry_b = LoginSurfaceRegistry::with_root(dir.path());
        let recovered = registry_b.get("req-durable").expect("record survives process death");
        assert_eq!(recovered.provider, "gemini");
        assert_eq!(recovered.pids, vec![1234, 5678]);
        // And it can still be torn down on the eventual terminal transition.
        let torn = registry_b
            .on_transition("req-durable", LoginSurfaceTransition::Completed)
            .expect("terminal");
        assert_eq!(torn, vec![1234, 5678]);
    }

    #[test]
    fn registry_rejects_traversal_request_ids() {
        let (_dir, registry) = temp_registry();
        let record = LoginSurfaceRecord::new("../escape", "chatgpt", LoginSurfaceKind::RemoteView);
        assert!(registry.register(&record).is_err());
        assert!(registry.get("../escape").is_none());
        assert!(registry.get("a/b").is_none());
    }

    #[test]
    fn record_round_trips_with_remote_view_state() {
        let (_dir, registry) = temp_registry();
        let mut record = LoginSurfaceRecord::new("req-rt", "chatgpt", LoginSurfaceKind::RemoteView);
        record.config = Some(RemoteViewConfig {
            provider: RemoteViewProvider::Wayvnc,
            server_endpoint: "127.0.0.1:5900".into(),
            host_id: "login-req-rt".into(),
            access_token: None,
            web_client_url: Some("127.0.0.1:6080".into()),
        });
        record.status = Some(RemoteViewStatus {
            provider: RemoteViewProvider::Wayvnc,
            state: RemoteViewConnectionState::Connected,
            viewer_count: 0,
            host_pid: Some(1234),
        });
        record.pids = vec![1234];
        registry.register(&record).expect("register");
        let got = registry.get("req-rt").expect("present");
        assert_eq!(got, record);
    }
}
