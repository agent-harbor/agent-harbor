// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M11** — the OSS-side metering and enforced-SSO **seams**
//! (`Session-Sharing.md` §"Access Control" hosted additions / §"Deployment: OSS
//! Server and the Hosted Platform").
//!
//! The open-core boundary puts the *mechanism* (share modes, permalink
//! resolution, capability tokens, viewer / co-driving / moderated runtimes,
//! access-control baseline) in the AGPL server, and the *managed, at-scale,
//! multi-tenant layer* (billing / metering of external viewers & drivers,
//! enforced-SSO / hosted identity on grantee login) in the commercial
//! `@agent-harbor/platform` package.
//!
//! This module is the **OSS seam**: the trait the commercial package implements
//! and the point in the request path where it is invoked. The OSS default is
//! `None` — a no-op — exactly like the M9 `suggestion_notifier`: on a self-hosted
//! OSS server there is **no per-seat metering** of viewers or drivers, and the
//! single trust domain means grantee logins are not gated by an enforced-SSO
//! overlay. The commercial backend (the concurrency accounting for billing, and
//! the front-door SSO/domain policy) is deliberately **not** implemented here; it
//! lives in the platform package.

use async_trait::async_trait;

use ah_rest_api_contract::sharing::{ShareMode, ShareScope};

/// Whether an external share open is a **viewer** (read-only) or a **driver**
/// (co-driving / moderated driving). The commercial meter counts concurrent
/// members of each class per the configured tier / per-tenant policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareParticipantClass {
    /// A read-only viewer opening the permalink stream.
    Viewer,
    /// A co-driver / moderated driver joining or steering the session.
    Driver,
}

impl ShareParticipantClass {
    /// Stable tag for audit / metering payloads.
    pub fn as_str(self) -> &'static str {
        match self {
            ShareParticipantClass::Viewer => "viewer",
            ShareParticipantClass::Driver => "driver",
        }
    }
}

/// A single external-share **open** event handed to the metering / SSO seams.
///
/// It names the tenant, session, grant, grantee (actor), audience scope, the
/// effective capability mode, and the participant class — everything the
/// commercial backend needs to attribute a metered concurrent viewer/driver to a
/// tier and a tenant, and everything an enforced-SSO gate needs to decide a
/// grantee login.
#[derive(Debug, Clone)]
pub struct ShareOpenEvent {
    /// The owning tenant of the shared session (the grant's tenant).
    pub tenant_id: String,
    /// The shared session id.
    pub session_id: String,
    /// The capability grant id backing this open.
    pub grant_id: String,
    /// The grantee identity (`ah_user_id`) when known; `None` for an anonymous
    /// (`anyone_with_link`) viewer.
    pub actor: Option<String>,
    /// The grant's audience scope.
    pub scope: ShareScope,
    /// The effective capability the grantee is exercising on this open.
    pub mode: ShareMode,
    /// Viewer vs. driver — which concurrency class this open joins.
    pub class: ShareParticipantClass,
}

/// **Metering seam.** The commercial platform package injects an implementation
/// that counts concurrent external viewers/drivers for billing per the
/// configured tier / per-tenant policy. The OSS default is `None` (no metering);
/// see [`crate::state::AppState::share_meter`].
///
/// The seam only *reports* opens; computing concurrency, applying the tier caps,
/// and emitting billing records are the commercial backend's job and are not
/// implemented in the OSS server.
#[async_trait]
pub trait ConcurrentShareMeter: Send + Sync {
    /// Report that an external viewer/driver opened a shared session.
    async fn record_open(&self, event: &ShareOpenEvent);
}

/// **Enforced-SSO seam.** For `signed_in` / `org_members` grantee logins the
/// hosted front-door / enforced-SSO gate applies to the grantee as usual
/// (`Session-Sharing.md` §"Access Control" → "Enforced SSO / domain policy").
/// The commercial platform package injects an implementation backed by the
/// hosted identity directory; the OSS default is `None`, which **permits** —
/// a single-server OSS deployment has one trust domain, so there is no external
/// identity provider to enforce against. See
/// [`crate::state::AppState::grantee_sso_gate`].
#[async_trait]
pub trait GranteeSsoGate: Send + Sync {
    /// Decide whether the grantee login backing this open is allowed. Returns
    /// `Err(reason)` to deny (mapped to `403` by the caller). The OSS default
    /// (no gate installed) permits.
    async fn check_grantee_login(&self, event: &ShareOpenEvent) -> Result<(), String>;
}
