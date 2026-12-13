// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! View model for the **Share popup** (Session-Sharing **M12**,
//! `Agent-Activity-TUI-PRD.md` §"Share Popup").
//!
//! The terminal counterpart of the WebUI top-bar Share control. Opened by the
//! `share-session` keyboard operation (default `Ctrl+Alt+S`) while viewing a
//! session, it mirrors the WebUI menu:
//!
//! - a **mode** segment (View only / Can suggest / Can drive — collapsed to
//!   View only for a completed session);
//! - a policy-gated **scope** choice (Anyone with the link / Signed-in users /
//!   People in the org);
//! - a **TTL** selector (1 hour / 24 hours / 7 days / no expiry);
//! - **Copy link**, which mints via the M6 `POST /sessions/{id}/shares`
//!   endpoint and yanks the resolved permalink into the system clipboard; and
//! - a **Manage** page listing the active links with per-link Revoke.
//!
//! It drives the *same* REST surface and origin resolution as the CLI and
//! WebUI — no new REST surface, token model, or access-control logic. The mint
//! / list / revoke are performed through the [`SessionShareApi`] seam (backed
//! by `ah_rest_client::RestClient` in production, a fake in tests), and the
//! resolved permalink comes straight from the server (M5 origin resolution).
//!
//! Mirroring the sudo-approval dialog, the popup is held as an optional field
//! on the [`AgentSessionViewModel`](super::AgentSessionViewModel), rendered as a
//! centered overlay, and takes priority over timeline input while present.

use crate::l10n::tr;
use ah_l10n::t;
use ah_rest_api_contract::sharing::{
    MintShareRequest, MintShareResponse, ShareGrant, ShareListResponse, ShareMode, ShareScope,
};
use async_trait::async_trait;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// Async seam the Share popup drives. Backed by `ah_rest_client::RestClient` in
/// production and a fake in tests, so the popup logic (mint + copy + link list)
/// is unit-testable without a live server. Reuses the existing M6 endpoints.
#[async_trait]
pub trait SessionShareApi: Send + Sync {
    /// Mint (or reuse) a share for the session; returns the minted grant plus
    /// the server-resolved permalink (`POST /api/v1/sessions/{id}/shares`).
    async fn create_session_share(
        &self,
        session_id: &str,
        req: &MintShareRequest,
    ) -> Result<MintShareResponse, String>;

    /// List the session's active share grants (`GET .../shares`).
    async fn list_session_shares(&self, session_id: &str) -> Result<ShareListResponse, String>;

    /// Revoke a share grant by id (`DELETE .../shares/{grant_id}`).
    async fn revoke_session_share(&self, session_id: &str, grant_id: &str) -> Result<(), String>;
}

#[async_trait]
impl SessionShareApi for ah_rest_client::RestClient {
    async fn create_session_share(
        &self,
        session_id: &str,
        req: &MintShareRequest,
    ) -> Result<MintShareResponse, String> {
        ah_rest_client::RestClient::create_session_share(self, session_id, req)
            .await
            .map_err(|e| e.to_string())
    }

    async fn list_session_shares(&self, session_id: &str) -> Result<ShareListResponse, String> {
        ah_rest_client::RestClient::list_session_shares(self, session_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn revoke_session_share(&self, session_id: &str, grant_id: &str) -> Result<(), String> {
        ah_rest_client::RestClient::revoke_session_share(self, session_id, grant_id)
            .await
            .map_err(|e| e.to_string())
    }
}

/// A system-clipboard writer closure. Injectable so tests can capture the
/// yanked permalink instead of shelling out to the OS clipboard.
pub type ClipboardWriter = dyn Fn(&str) + Send + Sync;

/// The TTL choices offered by the popup, matching the WebUI selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareTtl {
    OneHour,
    TwentyFourHours,
    SevenDays,
    NoExpiry,
}

impl ShareTtl {
    /// The selector order (short → long → none).
    pub const ORDER: [ShareTtl; 4] = [
        ShareTtl::OneHour,
        ShareTtl::TwentyFourHours,
        ShareTtl::SevenDays,
        ShareTtl::NoExpiry,
    ];

    pub fn label(self) -> String {
        let msg = match self {
            ShareTtl::OneHour => t!("1 hour", ctx = "share link expiry"),
            ShareTtl::TwentyFourHours => t!("24 hours", ctx = "share link expiry"),
            ShareTtl::SevenDays => t!("7 days", ctx = "share link expiry"),
            ShareTtl::NoExpiry => t!("no expiry", ctx = "share link expiry"),
        };
        tr(&msg)
    }

    /// Resolve to an absolute `expires_at` (unix epoch seconds) relative to
    /// `now_secs`, or `None` for a non-expiring share.
    pub fn expires_at(self, now_secs: i64) -> Option<i64> {
        let secs = match self {
            ShareTtl::OneHour => 60 * 60,
            ShareTtl::TwentyFourHours => 24 * 60 * 60,
            ShareTtl::SevenDays => 7 * 24 * 60 * 60,
            ShareTtl::NoExpiry => return None,
        };
        Some(now_secs + secs)
    }
}

/// Which field of the popup has keyboard focus (main page).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareField {
    Mode,
    Scope,
    Ttl,
    Copy,
    Manage,
}

impl ShareField {
    /// Tab order of the main-page fields.
    pub const ORDER: [ShareField; 5] = [
        ShareField::Mode,
        ShareField::Scope,
        ShareField::Ttl,
        ShareField::Copy,
        ShareField::Manage,
    ];

    fn index(self) -> usize {
        Self::ORDER.iter().position(|f| *f == self).unwrap_or(0)
    }
}

/// Which page of the popup is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharePage {
    /// The mint page (mode / scope / TTL / Copy).
    Main,
    /// The Manage page (active links with per-link Revoke).
    Manage,
}

/// The intent a key event produces. Key handling is synchronous; the async
/// REST calls (mint / list / revoke) are performed by the caller (the loop or a
/// test) via the [`SessionShareApi`] seam, mirroring the `changes_modal`
/// request/apply split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareModalIntent {
    /// The user activated **Copy link**: mint (or reuse) and yank the permalink.
    CopyRequested,
    /// The user opened the Manage page: (re)load the active-link list.
    RefreshRequested,
    /// The user revoked the link with this grant id on the Manage page.
    RevokeRequested(String),
    /// The user dismissed the popup.
    Closed,
}

/// View model backing the Share popup. Self-contained and headless-testable.
#[derive(Debug, Clone)]
pub struct ShareModalViewModel {
    session_id: String,
    /// A completed session collapses the mode segment to View only.
    completed: bool,
    /// The operator scope ceiling (`sharing.max-scope`); `None` = no ceiling.
    /// Scopes broader than this are not offered.
    max_scope: Option<ShareScope>,
    mode: ShareMode,
    scope: ShareScope,
    ttl: ShareTtl,
    focus: ShareField,
    page: SharePage,
    /// Active links shown on the Manage page (populated via [`apply_list`]).
    links: Vec<ShareGrant>,
    manage_selected: usize,
    /// The most recently minted / copied permalink.
    last_permalink: Option<String>,
    /// A one-line status/badge message (e.g. the confirm prompt).
    status: Option<String>,
    /// Set after the first Copy on an `anyone_with_link` scope, requiring a
    /// second explicit activation — the per-scope confirmation the WebUI shows.
    confirm_anyone: bool,
}

impl ShareModalViewModel {
    /// Build a Share popup for `session_id`.
    ///
    /// `completed` collapses the mode segment to View only; `max_scope` is the
    /// operator scope ceiling (scopes broader than it are not offered). The
    /// initial scope is the narrowest allowed, so "Anyone with the link" is
    /// never a default.
    pub fn new(
        session_id: impl Into<String>,
        completed: bool,
        max_scope: Option<ShareScope>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            completed,
            max_scope,
            mode: ShareMode::View,
            scope: ShareScope::OrgMembers,
            ttl: ShareTtl::TwentyFourHours,
            focus: ShareField::Mode,
            page: SharePage::Main,
            links: Vec::new(),
            manage_selected: 0,
            last_permalink: None,
            status: None,
            confirm_anyone: false,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn mode(&self) -> ShareMode {
        self.mode
    }

    pub fn scope(&self) -> ShareScope {
        self.scope
    }

    pub fn ttl(&self) -> ShareTtl {
        self.ttl
    }

    pub fn focus(&self) -> ShareField {
        self.focus
    }

    pub fn page(&self) -> SharePage {
        self.page
    }

    pub fn links(&self) -> &[ShareGrant] {
        &self.links
    }

    pub fn manage_selected(&self) -> usize {
        self.manage_selected
    }

    pub fn last_permalink(&self) -> Option<&str> {
        self.last_permalink.as_deref()
    }

    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// Whether a share is currently active (any link exists). Drives the footer
    /// **shared** badge.
    pub fn is_shared(&self) -> bool {
        !self.links.is_empty()
    }

    /// The footer badge viewer count — the active-link count as a proxy for
    /// external viewers (the roster count is not carried by the list response),
    /// matching the WebUI badge's active-link fallback.
    pub fn viewer_count(&self) -> usize {
        self.links.len()
    }

    /// The modes offered given the session phase. A completed session collapses
    /// to View only (the run has ended, so there is nothing to drive).
    pub fn available_modes(&self) -> Vec<ShareMode> {
        if self.completed {
            vec![ShareMode::View]
        } else {
            vec![ShareMode::View, ShareMode::Suggest, ShareMode::Drive]
        }
    }

    /// The scopes offered given the operator ceiling. Scopes broader than
    /// `max_scope` are not offered.
    pub fn available_scopes(&self) -> Vec<ShareScope> {
        let all = [
            ShareScope::OrgMembers,
            ShareScope::SignedIn,
            ShareScope::AnyoneWithLink,
        ];
        all.into_iter()
            .filter(|s| self.max_scope.map(|max| *s <= max).unwrap_or(true))
            .collect()
    }

    /// Build the mint request for the current selection (used by [`share_copy_link`]).
    pub fn mint_request(&self, now_secs: i64) -> MintShareRequest {
        MintShareRequest {
            mode: self.mode,
            scope: self.scope,
            expires_at: self.ttl.expires_at(now_secs),
            max_drivers: None,
            approval_policy: None,
        }
    }

    /// Record a freshly minted grant + permalink (called after a successful
    /// mint). The grant is inserted at the front of the active-link list.
    pub fn apply_minted(&mut self, response: MintShareResponse) {
        self.last_permalink = Some(response.permalink.clone());
        let permalink = &response.permalink;
        self.status = Some(tr(&t!("copied {$permalink}", ctx = "share link status")));
        // Keep the active-link list coherent so the footer badge and Manage page
        // reflect the new grant immediately.
        self.links.retain(|g| g.id != response.grant.id);
        self.links.insert(0, response.grant);
        self.confirm_anyone = false;
    }

    /// Replace the active-link list from a fresh server listing (Manage page).
    pub fn apply_list(&mut self, response: ShareListResponse, now_secs: i64) {
        self.links = response
            .shares
            .into_iter()
            .filter(|g| !g.is_revoked() && !g.is_expired(now_secs))
            .collect();
        if self.manage_selected >= self.links.len() {
            self.manage_selected = self.links.len().saturating_sub(1);
        }
    }

    /// Drop a revoked grant from the active-link list.
    pub fn apply_revoked(&mut self, grant_id: &str) {
        self.links.retain(|g| g.id != grant_id);
        if self.manage_selected >= self.links.len() {
            self.manage_selected = self.links.len().saturating_sub(1);
        }
    }

    /// Handle a key event. Returns an [`ShareModalIntent`] when the user asks
    /// the caller to perform an async REST action (or to close); `None` while
    /// the popup stays open with local state changes only.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<ShareModalIntent> {
        match self.page {
            SharePage::Main => self.handle_key_main(key),
            SharePage::Manage => self.handle_key_manage(key),
        }
    }

    fn handle_key_main(&mut self, key: KeyEvent) -> Option<ShareModalIntent> {
        match key.code {
            KeyCode::Esc => Some(ShareModalIntent::Closed),
            KeyCode::Tab | KeyCode::Down => {
                self.focus_next();
                None
            }
            KeyCode::BackTab | KeyCode::Up => {
                self.focus_prev();
                None
            }
            KeyCode::Left => {
                self.adjust_focused(false);
                None
            }
            KeyCode::Right => {
                self.adjust_focused(true);
                None
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.activate_focused(),
            _ => None,
        }
    }

    fn handle_key_manage(&mut self, key: KeyEvent) -> Option<ShareModalIntent> {
        match key.code {
            KeyCode::Esc | KeyCode::BackTab => {
                // Back to the mint page.
                self.page = SharePage::Main;
                None
            }
            KeyCode::Up => {
                self.manage_selected = self.manage_selected.saturating_sub(1);
                None
            }
            KeyCode::Down => {
                if !self.links.is_empty() {
                    self.manage_selected = (self.manage_selected + 1).min(self.links.len() - 1);
                }
                None
            }
            KeyCode::Enter | KeyCode::Char('d') | KeyCode::Delete => {
                let id = self.links.get(self.manage_selected).map(|g| g.id.clone())?;
                Some(ShareModalIntent::RevokeRequested(id))
            }
            _ => None,
        }
    }

    fn focus_next(&mut self) {
        let idx = self.focus.index();
        self.focus = ShareField::ORDER[(idx + 1) % ShareField::ORDER.len()];
    }

    fn focus_prev(&mut self) {
        let idx = self.focus.index();
        self.focus =
            ShareField::ORDER[(idx + ShareField::ORDER.len() - 1) % ShareField::ORDER.len()];
    }

    /// Cycle the value of the focused selector field (`forward` = Right).
    fn adjust_focused(&mut self, forward: bool) {
        match self.focus {
            ShareField::Mode => {
                let modes = self.available_modes();
                self.mode = cycle(&modes, self.mode, forward);
            }
            ShareField::Scope => {
                let scopes = self.available_scopes();
                self.scope = cycle(&scopes, self.scope, forward);
                // Changing scope resets the anyone-with-link confirmation.
                self.confirm_anyone = false;
            }
            ShareField::Ttl => {
                self.ttl = cycle(&ShareTtl::ORDER, self.ttl, forward);
            }
            _ => {}
        }
    }

    fn activate_focused(&mut self) -> Option<ShareModalIntent> {
        match self.focus {
            ShareField::Copy => {
                // Picking "Anyone with the link" requires an explicit confirm.
                if self.scope == ShareScope::AnyoneWithLink && !self.confirm_anyone {
                    self.confirm_anyone = true;
                    self.status = Some(tr(&t!(
                        "Anyone with the link can open this session — press {$key} again to confirm",
                        comment = "key is a key name (Enter); keep it as a placeholder",
                        key = "Enter"
                    )));
                    return None;
                }
                Some(ShareModalIntent::CopyRequested)
            }
            ShareField::Manage => {
                self.page = SharePage::Manage;
                self.manage_selected = 0;
                Some(ShareModalIntent::RefreshRequested)
            }
            // Enter on a selector field advances focus for convenience.
            _ => {
                self.focus_next();
                None
            }
        }
    }
}

/// Cycle `current` within `options` by one step (`forward` = next). Falls back
/// to the first option if `current` is not present (e.g. after gating).
fn cycle<T: Copy + PartialEq>(options: &[T], current: T, forward: bool) -> T {
    if options.is_empty() {
        return current;
    }
    let idx = options.iter().position(|o| *o == current).unwrap_or(0);
    let next = if forward {
        (idx + 1) % options.len()
    } else {
        (idx + options.len() - 1) % options.len()
    };
    options[next]
}

/// Perform the **Copy link** action: mint (or reuse) a share for the popup's
/// current selection via the M6 endpoint and yank the server-resolved permalink
/// into the clipboard. Keeps the mint + copy in one tested place, shared by the
/// agent-session loop (real `RestClient` + OS clipboard) and tests (fake API +
/// capturing writer).
pub async fn share_copy_link(
    modal: &mut ShareModalViewModel,
    api: &dyn SessionShareApi,
    clipboard: &ClipboardWriter,
    now_secs: i64,
) -> Result<String, String> {
    let request = modal.mint_request(now_secs);
    let response = api.create_session_share(modal.session_id(), &request).await?;
    let permalink = response.permalink.clone();
    modal.apply_minted(response);
    clipboard(&permalink);
    Ok(permalink)
}

/// Perform a Manage-page **Revoke** and drop the link locally.
pub async fn share_revoke_link(
    modal: &mut ShareModalViewModel,
    api: &dyn SessionShareApi,
    grant_id: &str,
) -> Result<(), String> {
    api.revoke_session_share(modal.session_id(), grant_id).await?;
    modal.apply_revoked(grant_id);
    Ok(())
}

/// Refresh the Manage-page active-link list from the server.
pub async fn share_refresh_links(
    modal: &mut ShareModalViewModel,
    api: &dyn SessionShareApi,
    now_secs: i64,
) -> Result<(), String> {
    let list = api.list_session_shares(modal.session_id()).await?;
    modal.apply_list(list, now_secs);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};
    use std::sync::{Arc, Mutex};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// A fake [`SessionShareApi`] that records the requests it received and
    /// returns a synthetic permalink under a configured origin.
    #[derive(Default, Clone)]
    struct FakeApi {
        origin: String,
        minted: Arc<Mutex<Vec<(String, MintShareRequest)>>>,
        revoked: Arc<Mutex<Vec<(String, String)>>>,
        counter: Arc<Mutex<u32>>,
    }

    #[async_trait]
    impl SessionShareApi for FakeApi {
        async fn create_session_share(
            &self,
            session_id: &str,
            req: &MintShareRequest,
        ) -> Result<MintShareResponse, String> {
            self.minted.lock().unwrap().push((session_id.to_string(), req.clone()));
            let mut c = self.counter.lock().unwrap();
            *c += 1;
            let id = format!("grant-{}", *c);
            let token = format!("tok{}", *c);
            let grant = ShareGrant {
                id: id.clone(),
                session_id: session_id.to_string(),
                org_id: "t".to_string(),
                created_by: None,
                mode: req.mode,
                scope: req.scope,
                expires_at: req.expires_at,
                revoked_at: None,
                max_drivers: None,
                approval_policy: None,
                created_at: 1,
            };
            Ok(MintShareResponse {
                grant,
                token: token.clone(),
                permalink: format!("{}/s/{}?st={}", self.origin, session_id, token),
                preview: ah_rest_api_contract::sharing::visibility_preview(req.scope),
            })
        }

        async fn list_session_shares(
            &self,
            _session_id: &str,
        ) -> Result<ShareListResponse, String> {
            Ok(ShareListResponse { shares: Vec::new() })
        }

        async fn revoke_session_share(
            &self,
            session_id: &str,
            grant_id: &str,
        ) -> Result<(), String> {
            self.revoked
                .lock()
                .unwrap()
                .push((session_id.to_string(), grant_id.to_string()));
            Ok(())
        }
    }

    #[test]
    fn completed_session_collapses_to_view_only() {
        let m = ShareModalViewModel::new("S1", true, None);
        assert_eq!(m.available_modes(), vec![ShareMode::View]);
    }

    #[test]
    fn scope_ceiling_hides_broader_scopes() {
        let m = ShareModalViewModel::new("S1", false, Some(ShareScope::SignedIn));
        let scopes = m.available_scopes();
        assert!(scopes.contains(&ShareScope::OrgMembers));
        assert!(scopes.contains(&ShareScope::SignedIn));
        assert!(!scopes.contains(&ShareScope::AnyoneWithLink));
    }

    #[test]
    fn ttl_resolves_to_expires_at() {
        assert_eq!(ShareTtl::NoExpiry.expires_at(1000), None);
        assert_eq!(ShareTtl::OneHour.expires_at(1000), Some(1000 + 3600));
        assert_eq!(ShareTtl::SevenDays.expires_at(0), Some(7 * 86400));
    }

    #[tokio::test]
    async fn copy_mints_and_yanks_permalink() {
        let api = FakeApi {
            origin: "https://ah.example.com".to_string(),
            ..Default::default()
        };
        let clipboard: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let clip = clipboard.clone();
        let writer = move |s: &str| clip.lock().unwrap().push(s.to_string());

        let mut m = ShareModalViewModel::new("S1", false, None);
        // Move focus Mode -> Scope -> Ttl -> Copy and activate.
        for _ in 0..3 {
            assert_eq!(m.handle_key(key(KeyCode::Tab)), None);
        }
        assert_eq!(m.focus(), ShareField::Copy);
        assert_eq!(
            m.handle_key(key(KeyCode::Enter)),
            Some(ShareModalIntent::CopyRequested)
        );

        let permalink = share_copy_link(&mut m, &api, &writer, 1000).await.unwrap();

        // The POST went to the shares endpoint for this session.
        let minted = api.minted.lock().unwrap();
        assert_eq!(minted.len(), 1);
        assert_eq!(minted[0].0, "S1");
        assert_eq!(minted[0].1.mode, ShareMode::View);
        // The resolved permalink is under the server origin and on the clipboard.
        assert_eq!(permalink, "https://ah.example.com/s/S1?st=tok1");
        assert_eq!(
            clipboard.lock().unwrap().as_slice(),
            std::slice::from_ref(&permalink)
        );
        assert_eq!(m.last_permalink(), Some(permalink.as_str()));
        assert!(m.is_shared());
        assert_eq!(m.viewer_count(), 1);
    }

    #[tokio::test]
    async fn anyone_with_link_requires_confirm() {
        let api = FakeApi {
            origin: "https://ah.example.com".to_string(),
            ..Default::default()
        };
        let mut m = ShareModalViewModel::new("S1", false, None);
        // Focus Scope, cycle to anyone-with-link (OrgMembers -> SignedIn -> Anyone).
        m.handle_key(key(KeyCode::Tab)); // -> Scope
        assert_eq!(m.focus(), ShareField::Scope);
        m.handle_key(key(KeyCode::Right));
        m.handle_key(key(KeyCode::Right));
        assert_eq!(m.scope(), ShareScope::AnyoneWithLink);
        // Focus Copy.
        m.handle_key(key(KeyCode::Tab)); // -> Ttl
        m.handle_key(key(KeyCode::Tab)); // -> Copy
        assert_eq!(m.focus(), ShareField::Copy);
        // First Enter arms the confirmation, does not mint.
        assert_eq!(m.handle_key(key(KeyCode::Enter)), None);
        assert!(m.status().unwrap().contains("confirm"));
        // Second Enter mints.
        assert_eq!(
            m.handle_key(key(KeyCode::Enter)),
            Some(ShareModalIntent::CopyRequested)
        );
        let writer = |_: &str| {};
        share_copy_link(&mut m, &api, &writer, 0).await.unwrap();
        assert_eq!(api.minted.lock().unwrap().len(), 1);
        assert_eq!(
            api.minted.lock().unwrap()[0].1.scope,
            ShareScope::AnyoneWithLink
        );
    }

    #[tokio::test]
    async fn manage_page_revokes_selected_link() {
        let api = FakeApi::default();
        let mut m = ShareModalViewModel::new("S1", false, None);
        // Seed an active link.
        m.apply_minted(MintShareResponse {
            grant: ShareGrant {
                id: "grant-x".to_string(),
                session_id: "S1".to_string(),
                org_id: "t".to_string(),
                created_by: None,
                mode: ShareMode::View,
                scope: ShareScope::OrgMembers,
                expires_at: None,
                revoked_at: None,
                max_drivers: None,
                approval_policy: None,
                created_at: 1,
            },
            token: "tok".to_string(),
            permalink: "https://ah.example.com/s/S1?st=tok".to_string(),
            preview: ah_rest_api_contract::sharing::visibility_preview(ShareScope::OrgMembers),
        });
        // Open Manage (focus Manage, Enter).
        for _ in 0..4 {
            m.handle_key(key(KeyCode::Tab));
        }
        assert_eq!(m.focus(), ShareField::Manage);
        assert_eq!(
            m.handle_key(key(KeyCode::Enter)),
            Some(ShareModalIntent::RefreshRequested)
        );
        assert_eq!(m.page(), SharePage::Manage);
        // Revoke the selected link.
        let intent = m.handle_key(key(KeyCode::Enter));
        assert_eq!(
            intent,
            Some(ShareModalIntent::RevokeRequested("grant-x".to_string()))
        );
        share_revoke_link(&mut m, &api, "grant-x").await.unwrap();
        assert_eq!(
            api.revoked.lock().unwrap().as_slice(),
            &[("S1".to_string(), "grant-x".to_string())]
        );
        assert!(!m.is_shared());
    }
}
