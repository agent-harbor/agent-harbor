// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Permalink origin resolution and boot validation for session sharing
//! (Session-Sharing **M5**, `Session-Sharing.md` §"Custom Domains and Permalink
//! Base URL" / §"Permalink and Token Model").
//!
//! A permalink has the stable form
//!
//! ```text
//! <share-base-url>/s/<session_id>?st=<share_token>
//! ```
//!
//! The **origin** is the server's configured base URL, not a hard-coded host:
//!
//! * `service-base-url` is the app's canonical external origin.
//! * `sharing.share-base-url` optionally overrides it with a dedicated share
//!   origin, so links can be served from `https://share.example.com` while the
//!   app lives at `https://ah.example.com`. It defaults to `service-base-url`.
//! * In local single-user mode both default to `http://127.0.0.1:<port>` and
//!   shared links are then only reachable on that machine.
//!
//! This module is a prerequisite of minting (M6): a link cannot be minted
//! without a correct, validated origin. It is **pure** and unit-testable — it
//! holds no I/O and no server state.
//!
//! Boot validation is **fail-closed**: `service-base-url` / `share-base-url`
//! must be well-formed absolute origins, and any scope allowing external access
//! must have a non-loopback, TLS origin to mint against. A misconfigured
//! deployment refuses to hand out links that resolve to `localhost`.

use std::fmt;

pub use ah_config_types::sharing::{ShareScope, SharingConfig};

/// The declarative permalink route prefix (`/s/<session_id>`).
pub const PERMALINK_PATH_PREFIX: &str = "/s/";

/// Reason a configured share origin cannot be used to mint links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareOriginError {
    /// The origin string is not a well-formed absolute origin (missing scheme,
    /// missing host, not a URL, or an unsupported scheme).
    Malformed {
        /// Which config key held the bad value (`service-base-url` or
        /// `sharing.share-base-url`).
        key: &'static str,
        /// The offending value.
        value: String,
        /// Human-readable reason.
        reason: String,
    },
    /// An externally-scoped link was requested against a non-loopback origin
    /// served over plaintext `http`. Refused: an external link must be TLS.
    PlaintextExternalOrigin {
        /// The offending origin.
        origin: String,
        /// The scope that triggered the requirement.
        scope: ShareScope,
    },
}

impl fmt::Display for ShareOriginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ShareOriginError::Malformed { key, value, reason } => write!(
                f,
                "{key} is not a well-formed absolute origin ({value:?}): {reason}"
            ),
            ShareOriginError::PlaintextExternalOrigin { origin, scope } => write!(
                f,
                "refusing to mint a {scope:?} share link against non-loopback plaintext origin {origin:?}: an externally-reachable link must use https"
            ),
        }
    }
}

impl std::error::Error for ShareOriginError {}

/// A validated absolute origin (scheme + host + optional port), normalized to
/// its `scheme://host[:port]` form with no trailing slash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedOrigin {
    origin: String,
    is_loopback: bool,
    is_tls: bool,
}

impl ValidatedOrigin {
    /// Parse and validate a configured origin. `key` names the config key for
    /// error messages.
    pub fn parse(key: &'static str, value: &str) -> Result<Self, ShareOriginError> {
        let malformed = |reason: &str| ShareOriginError::Malformed {
            key,
            value: value.to_string(),
            reason: reason.to_string(),
        };

        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(malformed("empty value"));
        }

        let url = url::Url::parse(trimmed).map_err(|e| malformed(&e.to_string()))?;

        let scheme = url.scheme();
        let is_tls = match scheme {
            "https" => true,
            "http" => false,
            other => return Err(malformed(&format!("unsupported scheme {other:?}"))),
        };

        let host = url.host_str().ok_or_else(|| malformed("missing host"))?.to_string();
        if host.is_empty() {
            return Err(malformed("empty host"));
        }

        // A permalink base must be a bare origin: no path, query, or fragment
        // beyond the root. Reject a stray path so `/s/<id>` is unambiguous.
        let path = url.path();
        if path != "/" && !path.is_empty() {
            return Err(malformed(&format!(
                "origin must not carry a path ({path:?})"
            )));
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(malformed("origin must not carry a query or fragment"));
        }

        let is_loopback = host_is_loopback(&host);

        // Reconstruct a normalized `scheme://host[:port]` without a trailing slash.
        let mut origin = format!("{scheme}://{host}");
        if let Some(port) = url.port() {
            origin.push_str(&format!(":{port}"));
        }

        Ok(ValidatedOrigin {
            origin,
            is_loopback,
            is_tls,
        })
    }

    /// The normalized `scheme://host[:port]` string.
    pub fn as_str(&self) -> &str {
        &self.origin
    }

    /// Whether the origin's host is a loopback address (only reachable on this
    /// machine).
    pub fn is_loopback(&self) -> bool {
        self.is_loopback
    }

    /// Whether the origin is served over TLS (`https`).
    pub fn is_tls(&self) -> bool {
        self.is_tls
    }

    /// Build the stable permalink for a session id and capability token against
    /// this origin: `<origin>/s/<session_id>?st=<token>`.
    pub fn permalink(&self, session_id: &str, token: &str) -> String {
        format!(
            "{}{}{}?st={}",
            self.origin, PERMALINK_PATH_PREFIX, session_id, token
        )
    }
}

fn host_is_loopback(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // Strip IPv6 brackets if present.
    let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        return ip.is_loopback();
    }
    false
}

/// The resolved app and share origins for the running server.
///
/// * `app_origin` is `service-base-url` (or the local loopback default).
/// * `share_origin` is `sharing.share-base-url` when set, otherwise the app
///   origin. A dedicated share origin leaves the app origin unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedShareOrigins {
    app_origin: ValidatedOrigin,
    share_origin: ValidatedOrigin,
    /// True when `share-base-url` was explicitly set (distinct override), even
    /// if it happens to equal the app origin.
    share_override: bool,
}

impl ResolvedShareOrigins {
    /// The app's canonical origin (from `service-base-url`).
    pub fn app_origin(&self) -> &ValidatedOrigin {
        &self.app_origin
    }

    /// The origin permalinks are minted against (`share-base-url` override or,
    /// by default, the app origin).
    pub fn share_origin(&self) -> &ValidatedOrigin {
        &self.share_origin
    }

    /// Whether `sharing.share-base-url` was explicitly configured.
    pub fn has_share_override(&self) -> bool {
        self.share_override
    }

    /// Mint the stable permalink for a session against the **share** origin.
    pub fn permalink(&self, session_id: &str, token: &str) -> String {
        self.share_origin.permalink(session_id, token)
    }
}

/// Resolve the app and share origins from configuration.
///
/// `service_base_url` is `service-base-url`; when `None` the loopback default
/// `http://127.0.0.1:<local_port>` is used (local single-user mode).
/// `share_base_url` is `sharing.share-base-url`; when `None` it defaults to the
/// app origin.
///
/// This validates well-formedness only; scope-dependent fail-closed rules are
/// applied by [`validate_boot`] / [`check_mint`].
pub fn resolve_origins(
    service_base_url: Option<&str>,
    share_base_url: Option<&str>,
    local_port: u16,
) -> Result<ResolvedShareOrigins, ShareOriginError> {
    let app_origin = match service_base_url {
        Some(v) => ValidatedOrigin::parse("service-base-url", v)?,
        None => ValidatedOrigin::parse("service-base-url", &loopback_default(local_port))
            .expect("loopback default is always well-formed"),
    };

    let (share_origin, share_override) = match share_base_url {
        Some(v) => (ValidatedOrigin::parse("sharing.share-base-url", v)?, true),
        None => (app_origin.clone(), false),
    };

    Ok(ResolvedShareOrigins {
        app_origin,
        share_origin,
        share_override,
    })
}

/// The local single-user default origin, `http://127.0.0.1:<port>`.
pub fn loopback_default(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// Outcome of checking whether a scope may be minted against the share origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MintCheck {
    /// The scope may be minted with no caveat.
    Ok,
    /// The scope may be minted, but the operator should be warned: an
    /// externally-scoped link against a loopback origin is only reachable on
    /// this machine.
    WarnLoopbackExternal { origin: String, scope: ShareScope },
}

/// Check whether a link of `scope` may be minted against the given share origin.
///
/// Rules (fail-closed):
/// * An external scope (`signed_in`, `anyone_with_link`) against a non-loopback
///   plaintext-`http` origin is **refused** (`Err`).
/// * An external scope against a loopback origin is **allowed with a warning**
///   (the link only resolves on this machine).
/// * `org_members` (internal) and any scope against a TLS non-loopback origin
///   are allowed.
pub fn check_mint(
    share_origin: &ValidatedOrigin,
    scope: ShareScope,
) -> Result<MintCheck, ShareOriginError> {
    if !scope.is_external() {
        return Ok(MintCheck::Ok);
    }

    if share_origin.is_loopback() {
        return Ok(MintCheck::WarnLoopbackExternal {
            origin: share_origin.as_str().to_string(),
            scope,
        });
    }

    // Non-loopback external scope must be TLS.
    if !share_origin.is_tls() {
        return Err(ShareOriginError::PlaintextExternalOrigin {
            origin: share_origin.as_str().to_string(),
            scope,
        });
    }

    Ok(MintCheck::Ok)
}

/// The result of boot validation: resolved origins plus any operator warnings.
#[derive(Debug, Clone)]
pub struct BootReport {
    /// The validated origins the server will mint against.
    pub origins: ResolvedShareOrigins,
    /// Non-fatal warnings the operator should see (e.g. an externally-scoped
    /// ceiling against a loopback origin).
    pub warnings: Vec<String>,
}

/// Validate the sharing origin configuration at server boot, fail-closed.
///
/// `max_scope` is the broadest scope the operator permits (`sharing.max-scope`);
/// when `None` the server assumes the broadest external scope may eventually be
/// minted, so it validates against `anyone_with_link` — the strict, fail-closed
/// interpretation. That way a server that leaves `max-scope` open cannot boot
/// with an origin that could later hand out a `localhost` external link over
/// plaintext http.
///
/// Returns `Err` on a malformed origin or a non-loopback plaintext external
/// origin; returns `Ok` with warnings otherwise.
pub fn validate_boot(
    service_base_url: Option<&str>,
    sharing: &SharingConfig,
    local_port: u16,
) -> Result<BootReport, ShareOriginError> {
    let origins = resolve_origins(
        service_base_url,
        sharing.share_base_url.as_deref(),
        local_port,
    )?;

    // The strictest scope the server could mint. If the operator did not cap it,
    // assume the broadest for fail-closed origin validation.
    let ceiling = sharing.max_scope.unwrap_or(ShareScope::AnyoneWithLink);

    let mut warnings = Vec::new();
    match check_mint(origins.share_origin(), ceiling)? {
        MintCheck::Ok => {}
        MintCheck::WarnLoopbackExternal { origin, scope } => {
            warnings.push(format!(
                "sharing.max-scope allows {scope:?} but the share origin {origin:?} is a loopback address; externally-scoped links will only be reachable on this machine"
            ));
        }
    }

    Ok(BootReport { origins, warnings })
}

// =============================================================================
// Session-Sharing M6 — Permalinks, Capability Tokens, and Access-Control Baseline
//
// `Session-Sharing.md` §"Permalink and Token Model" / §"Access Control".
//
// This section adds the contract-layer vocabulary and the *pure* authorization
// primitives M6 needs: the `share_grant` record shape, the capability-token
// scope/mode enforcement, the baseline mint-authorization role check, the
// org-context intersection *framework*, and the forced-redaction visibility
// preview. The DB persistence lives in `ah-local-db` and the REST wiring in
// `ah-rest-server`; the decisions live here so they are unit-testable in
// isolation and reused by every caller.
//
// What is a *framework* (not full enforcement) here, and why: per-mode drive/
// suggest **enforcement** lands with M8/M9, and the [[Organizational-Context]]
// `.ah/org/` role grants the intersection consumes do **not exist yet** (M3
// confirmed they are unbuilt). So `effective_capability` computes the
// intersection against an `OrgContextAuthority` input that a future org-context
// resolver will populate; today the resolver yields the conservative default
// (unauthenticated/unbound), which the intersection correctly caps at `view`.
// =============================================================================

use serde::{Deserialize, Serialize};

/// The capability **mode** a share grant confers on its grantee.
///
/// Ordered from the **lowest** authority (`view`) to the **highest** (`drive`),
/// so a lower-mode token can never reach a higher-mode capability: requesting a
/// mode greater than the granted one is rejected (`TokenRejection::InsufficientMode`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ShareMode {
    /// Read-only projection of the session event stream. Anonymous-eligible.
    View,
    /// May **propose** messages into an approval queue (moderated driving,
    /// M9). Never anonymous.
    Suggest,
    /// May **steer** the agent directly (collaborative driving, M8). Never
    /// anonymous; requires a bound identity holding `task.steer`.
    Drive,
}

impl ShareMode {
    /// Whether this mode may ever be exercised by an anonymous (unauthenticated)
    /// grantee. Only `view` is anonymous-eligible; drive/suggest always require
    /// authentication so every steering/suggesting action is attributable.
    pub fn allows_anonymous(self) -> bool {
        matches!(self, ShareMode::View)
    }

    /// Parse a snake_case mode tag (`view` / `suggest` / `drive`).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "view" => Some(ShareMode::View),
            "suggest" => Some(ShareMode::Suggest),
            "drive" => Some(ShareMode::Drive),
            _ => None,
        }
    }

    /// The stable snake_case tag persisted in `share_grant.mode`.
    pub fn as_str(self) -> &'static str {
        match self {
            ShareMode::View => "view",
            ShareMode::Suggest => "suggest",
            ShareMode::Drive => "drive",
        }
    }
}

/// Approval routing policy carried by a `suggest` grant, resolved against
/// org-context authority (per-policy enforcement lands with M9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPolicy {
    /// Every proposal requires an explicit human approval decision.
    AlwaysHuman,
    /// Proposals within the grantee's org-context boundary auto-approve.
    AutoWithinBoundary,
    /// Proposals auto-approve after a delay if not resolved.
    AutoAfterDelay,
}

impl ApprovalPolicy {
    /// Parse a snake_case policy tag.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "always_human" => Some(ApprovalPolicy::AlwaysHuman),
            "auto_within_boundary" => Some(ApprovalPolicy::AutoWithinBoundary),
            "auto_after_delay" => Some(ApprovalPolicy::AutoAfterDelay),
            _ => None,
        }
    }

    /// The stable snake_case tag persisted in `share_grant.approval_policy`.
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalPolicy::AlwaysHuman => "always_human",
            ApprovalPolicy::AutoWithinBoundary => "auto_within_boundary",
            ApprovalPolicy::AutoAfterDelay => "auto_after_delay",
        }
    }
}

/// The `share_grant` record (`Session-Sharing.md` §"Token record"). This is the
/// REST/contract projection; the persisted row lives in `ah-local-db`.
///
/// The capability **token** is opaque and revocable: it is a random handle to
/// this record, not a secret embedded in the session. Revoking a grant sets
/// `revoked_at`, invalidating its token without touching the session or any
/// other grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ShareGrant {
    /// Unique grant id (ULID/UUID).
    pub id: String,
    /// The session this grant authorizes reaching.
    pub session_id: String,
    /// The owning tenant.
    pub tenant_id: String,
    /// The owner who minted the share (`ah_user_id`), when known. `None` in
    /// single-user OSS mode where there is no distinct user identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// The capability mode (`view` | `suggest` | `drive`).
    pub mode: ShareMode,
    /// The audience scope (`anyone_with_link` | `signed_in` | `org_members`).
    pub scope: ShareScope,
    /// Expiry (unix epoch seconds). `None` = no expiry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// Revocation time (unix epoch seconds). `Some` = revoked (token invalid).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
    /// Concurrency cap for drive links. `None` = unbounded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_drivers: Option<i64>,
    /// Approval routing policy for suggest grants.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<ApprovalPolicy>,
    /// Creation time (unix epoch seconds).
    pub created_at: i64,
}

impl ShareGrant {
    /// Whether the grant is revoked.
    pub fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }

    /// Whether the grant is expired at `now` (unix epoch seconds).
    pub fn is_expired(&self, now: i64) -> bool {
        self.expires_at.is_some_and(|exp| exp <= now)
    }
}

/// A workspace role, ordered by authority. Minting a share requires **at least
/// `operator`** on the session's workspace — a `viewer` cannot re-share
/// (`Session-Sharing.md` §"Access Control" baseline).
///
/// Note: the OSS server has no owner-vs-grantee RBAC identity yet
/// (`TenantContext` is tenant-only). The role is resolved by the server from a
/// pluggable seam; this enum + [`WorkspaceRole::can_mint_share`] is the real,
/// unit-tested decision the seam feeds.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceRole {
    /// May view the session but not re-share it.
    Viewer,
    /// May operate the session and mint shares.
    Operator,
    /// Workspace administrator.
    Admin,
    /// Session/workspace owner. Always outranks collaborators.
    Owner,
}

impl WorkspaceRole {
    /// Whether this role may mint a share link (>= `operator`).
    pub fn can_mint_share(self) -> bool {
        self >= WorkspaceRole::Operator
    }

    /// Parse a snake_case role tag.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "viewer" => Some(WorkspaceRole::Viewer),
            "operator" => Some(WorkspaceRole::Operator),
            "admin" => Some(WorkspaceRole::Admin),
            "owner" => Some(WorkspaceRole::Owner),
            _ => None,
        }
    }
}

/// Why a capability token was refused for a requested access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenRejection {
    /// The grant was revoked (its `revoked_at` is set).
    Revoked,
    /// The grant has expired.
    Expired,
    /// The token authorizes a different session than the one addressed.
    SessionMismatch,
    /// The requested mode exceeds the granted mode (a `view` token cannot reach
    /// a `suggest`/`drive` capability).
    InsufficientMode {
        /// The mode the grant confers.
        granted: ShareMode,
        /// The higher mode that was requested.
        requested: ShareMode,
    },
}

impl fmt::Display for TokenRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenRejection::Revoked => write!(f, "share token has been revoked"),
            TokenRejection::Expired => write!(f, "share token has expired"),
            TokenRejection::SessionMismatch => {
                write!(f, "share token does not authorize this session")
            }
            TokenRejection::InsufficientMode { granted, requested } => write!(
                f,
                "share token grants {} but {} was requested",
                granted.as_str(),
                requested.as_str()
            ),
        }
    }
}

impl std::error::Error for TokenRejection {}

/// The token claims the server resolves a `st=<token>` handle into, independent
/// of the DB row shape so this authorization is pure and unit-testable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenClaims<'a> {
    /// The session the token is bound to.
    pub session_id: &'a str,
    /// The granted mode.
    pub mode: ShareMode,
    /// The granted scope.
    pub scope: ShareScope,
    /// Expiry (unix epoch seconds), if any.
    pub expires_at: Option<i64>,
    /// Revocation time (unix epoch seconds), if revoked.
    pub revoked_at: Option<i64>,
}

/// Authorize a resolved capability token to reach `session_id` at `requested_mode`.
///
/// Fail-closed order: revoked → expired → wrong session → insufficient mode. A
/// bound `(session_id, mode, scope, exp)` is exactly what the token authorizes,
/// so a `view` token requesting `drive`/`suggest` is rejected here — the scope
/// enforcement `test_share_token_scope_enforced` asserts.
pub fn authorize_token(
    claims: &TokenClaims<'_>,
    session_id: &str,
    requested_mode: ShareMode,
    now: i64,
) -> Result<(), TokenRejection> {
    if claims.revoked_at.is_some() {
        return Err(TokenRejection::Revoked);
    }
    if claims.expires_at.is_some_and(|exp| exp <= now) {
        return Err(TokenRejection::Expired);
    }
    if claims.session_id != session_id {
        return Err(TokenRejection::SessionMismatch);
    }
    if requested_mode > claims.mode {
        return Err(TokenRejection::InsufficientMode {
            granted: claims.mode,
            requested: requested_mode,
        });
    }
    Ok(())
}

/// The org-context authority a grantee holds for the session's project.
///
/// **Framework input, not yet resolved.** The [[Organizational-Context]]
/// `.ah/org/` role grants that populate this do not exist yet (M3 confirmed).
/// A real resolver will fill these fields from the grantee's bound identity and
/// project role; until then the server passes the conservative default
/// (everything `false`), which the intersection caps at `view`. This keeps the
/// baseline honest (drive is never silently granted) while the *shape* of the
/// intersection is real and tested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OrgContextAuthority {
    /// The grantee is authenticated (signed in). Drive/suggest require this.
    pub authenticated: bool,
    /// The grantee resolves to a bound person (not an untrusted identity).
    pub bound_identity: bool,
    /// The grantee's org role holds `task.steer` for the session's project.
    pub holds_task_steer: bool,
}

/// Intersect a grant's mode with the grantee's org-context authority, returning
/// the **effective capability** (`Session-Sharing.md` §"Access Control":
/// "effective capability is the intersection of the link's mode and the
/// request-category grants their org role holds").
///
/// Rules implemented as a framework (per-mode *enforcement* is M8/M9):
/// - Drive/suggest require authentication; an anonymous grantee is capped at
///   `view`.
/// - `drive` requires a bound identity holding `task.steer`; otherwise the
///   grantee is capped at `suggest` (recorded as a suggestion, routed to an
///   approver) — the org spec's under-granted-instruction behavior.
/// - An identity that does not resolve to a bound person is untrusted and may
///   at most `suggest`.
pub fn effective_capability(grant_mode: ShareMode, authority: OrgContextAuthority) -> ShareMode {
    // Anonymous grantees may only ever view (drive/suggest are never anonymous).
    if !authority.authenticated {
        return ShareMode::View;
    }
    match grant_mode {
        ShareMode::View => ShareMode::View,
        ShareMode::Suggest => ShareMode::Suggest,
        ShareMode::Drive => {
            if authority.bound_identity && authority.holds_task_steer {
                ShareMode::Drive
            } else {
                // Under-granted: capped at suggest.
                ShareMode::Suggest
            }
        }
    }
}

/// The pre-mint / resolve-time visibility preview: what a grantee at this scope
/// will and will not see. `redaction_forced` is set when the scope is broader
/// than `org_members` (`Session-Sharing.md` §"Access Control": "When scope is
/// broader than org_members, secret/credential scrubbing is forced on and the
/// owner is shown what will be visible before the link is minted").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct VisibilityPreview {
    /// The scope the preview describes.
    pub scope: ShareScope,
    /// Whether content redaction is forced on for this scope.
    pub redaction_forced: bool,
    /// Human-readable summary of what a grantee will see.
    pub summary: String,
    /// The content categories scrubbed from the grantee's stream when redaction
    /// is forced (empty when not forced).
    pub redacted_categories: Vec<String>,
}

/// Build the visibility preview for a scope. Redaction is forced for any scope
/// broader than `org_members` (i.e. every external scope).
pub fn visibility_preview(scope: ShareScope) -> VisibilityPreview {
    let redaction_forced = scope > ShareScope::OrgMembers;
    let redacted_categories = if redaction_forced {
        vec![
            "secrets".to_string(),
            "credentials".to_string(),
            "api_tokens".to_string(),
        ]
    } else {
        Vec::new()
    };
    let summary = if redaction_forced {
        format!(
            "Scope {scope:?} reaches beyond the organization: the session timeline and diffs \
             are visible with secrets and credential values redacted."
        )
    } else {
        format!(
            "Scope {scope:?} stays within the organization: the session timeline and diffs are \
             visible to org members without forced redaction."
        )
    };
    VisibilityPreview {
        scope,
        redaction_forced,
        summary,
        redacted_categories,
    }
}

/// The scoped view descriptor a resolved permalink returns: which capability,
/// audience, live-vs-completed phase, and whether the grantee stream is redacted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SharedViewDescriptor {
    /// The session addressed by the permalink.
    pub session_id: String,
    /// The effective capability mode the grantee holds.
    pub mode: ShareMode,
    /// The audience scope of the grant.
    pub scope: ShareScope,
    /// `true` while the session is running (live view), `false` once it ended
    /// (recording replay). The same stable link resolves both.
    pub live: bool,
    /// Whether the grantee stream is redaction-filtered (forced for external
    /// scopes).
    pub redacted: bool,
}

/// Request body for `POST /api/v1/sessions/{id}/shares` (mint).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct MintShareRequest {
    /// The capability mode to grant. Defaults to `view`.
    #[serde(default = "default_view_mode")]
    pub mode: ShareMode,
    /// The audience scope to grant.
    pub scope: ShareScope,
    /// Optional expiry (unix epoch seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// Optional concurrency cap for drive links.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_drivers: Option<i64>,
    /// Optional approval routing policy for suggest grants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<ApprovalPolicy>,
}

fn default_view_mode() -> ShareMode {
    ShareMode::View
}

/// Response body for a successful mint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct MintShareResponse {
    /// The persisted grant record.
    pub grant: ShareGrant,
    /// The opaque capability token (`st=<token>` in the permalink).
    pub token: String,
    /// The stable permalink minted against the configured share origin.
    pub permalink: String,
    /// The visibility preview for the granted scope.
    pub preview: VisibilityPreview,
}

/// Response body for `GET /api/v1/sessions/{id}/shares` (list).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ShareListResponse {
    /// The grants minted for the session (most recent first).
    pub shares: Vec<ShareGrant>,
}

/// Response body for a dry-run mint (`?dryRun=true`): the pre-mint visibility
/// preview without persisting a grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SharePreviewResponse {
    /// The visibility preview for the requested scope.
    pub preview: VisibilityPreview,
}

// =============================================================================
// `ah session join` — permalink parsing, joiner response DTOs, and the grantee
// identity seam (`Handling-AH-URL-Scheme.md` §"agent-harbor:// share links").
//
// These are the **pure** client-side plumbing for joining a shared session from
// a terminal: the parser/classifier inputs (a WebUI `/s/<id>?st=` permalink or
// an `agent-harbor://shared/<id>?st=` scheme link) and the deserializable
// response shapes the rest-client needs. The joiner endpoints live server-side;
// this module only owns the vocabulary both ends agree on.
// =============================================================================

/// The components of a resolved WebUI permalink
/// (`<origin>/s/<session_id>?st=<token>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPermalink {
    /// The normalized `scheme://host[:port]` origin the link was served from.
    pub origin: String,
    /// The session id addressed by the permalink.
    pub session_id: String,
    /// The opaque capability token (`st=`).
    pub token: String,
}

/// The components of an `agent-harbor://shared/<session_id>?st=<token>[&host=<origin>]`
/// scheme link. The `host` origin is optional — it may instead come from a
/// `--server` flag or configuration when the scheme link omits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShare {
    /// The session id addressed by the scheme link.
    pub session_id: String,
    /// The opaque capability token (`st=`).
    pub token: String,
    /// The normalized origin (`host=`), when the link carried one.
    pub host: Option<String>,
}

/// Why a permalink / scheme link could not be parsed into share components.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PermalinkParseError {
    /// The URL is well-formed but is not a share permalink (its path does not
    /// start with `/s/`, or the scheme is not `agent-harbor`). The classifier
    /// uses this to fall through to the next disambiguation rule.
    #[error("not a share permalink")]
    NotAPermalink,
    /// The link is missing the required `st=<token>` query parameter.
    #[error("share link is missing its capability token (st)")]
    MissingToken,
    /// The session-id segment is empty or violates `^[A-Za-z0-9_-]{6,128}$`.
    #[error("share link carries an invalid session id")]
    BadSessionId,
    /// The URL itself is malformed (not a URL, unsupported scheme, missing host).
    #[error("malformed share link: {0}")]
    Malformed(String),
}

/// The session-id validity rule shared with the server route
/// (`^[A-Za-z0-9_-]{6,128}$`, `Handling-AH-URL-Scheme.md`).
fn is_valid_session_id(s: &str) -> bool {
    (6..=128).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Reduce a parsed URL to its normalized `scheme://host[:port]` origin, reusing
/// [`ValidatedOrigin::parse`] so the normalization matches minting exactly.
fn normalized_origin(parsed: &url::Url) -> Result<String, PermalinkParseError> {
    let host = parsed
        .host_str()
        .ok_or_else(|| PermalinkParseError::Malformed("missing host".to_string()))?;
    let mut bare = format!("{}://{}", parsed.scheme(), host);
    if let Some(port) = parsed.port() {
        bare.push_str(&format!(":{port}"));
    }
    Ok(ValidatedOrigin::parse("permalink origin", &bare)
        .map_err(|e| PermalinkParseError::Malformed(e.to_string()))?
        .as_str()
        .to_string())
}

/// Parse a WebUI permalink `<origin>/s/<session_id>?st=<token>` into its parts.
///
/// Requires an `http`/`https` URL whose path starts with [`PERMALINK_PATH_PREFIX`].
/// Non-`/s/` URLs return [`PermalinkParseError::NotAPermalink`] so a classifier
/// can fall through to the next rule. The origin is normalized the same way
/// [`ValidatedOrigin::parse`] normalizes a configured origin.
pub fn parse_permalink(url: &str) -> Result<ParsedPermalink, PermalinkParseError> {
    let parsed =
        url::Url::parse(url.trim()).map_err(|e| PermalinkParseError::Malformed(e.to_string()))?;

    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(PermalinkParseError::Malformed(format!(
                "unsupported scheme {other:?}"
            )));
        }
    }

    let rest = parsed
        .path()
        .strip_prefix(PERMALINK_PATH_PREFIX)
        .ok_or(PermalinkParseError::NotAPermalink)?;
    let session_id = rest.split('/').next().unwrap_or("");
    if session_id.is_empty() {
        return Err(PermalinkParseError::NotAPermalink);
    }
    if !is_valid_session_id(session_id) {
        return Err(PermalinkParseError::BadSessionId);
    }

    let token = parsed
        .query_pairs()
        .find(|(k, _)| k == "st")
        .map(|(_, v)| v.into_owned())
        .filter(|t| !t.is_empty())
        .ok_or(PermalinkParseError::MissingToken)?;

    let origin = normalized_origin(&parsed)?;
    Ok(ParsedPermalink {
        origin,
        session_id: session_id.to_string(),
        token,
    })
}

/// Parse an `agent-harbor://shared/<session_id>?st=<token>[&host=<origin>]`
/// scheme link (`Handling-AH-URL-Scheme.md`). The `host` origin is optional.
///
/// A URL whose scheme is not `agent-harbor` (or whose authority is not `shared`)
/// returns [`PermalinkParseError::NotAPermalink`].
pub fn parse_ah_scheme_share(url: &str) -> Result<ParsedShare, PermalinkParseError> {
    let parsed =
        url::Url::parse(url.trim()).map_err(|e| PermalinkParseError::Malformed(e.to_string()))?;

    if parsed.scheme() != "agent-harbor" {
        return Err(PermalinkParseError::NotAPermalink);
    }
    if parsed.host_str() != Some("shared") {
        return Err(PermalinkParseError::Malformed(format!(
            "expected agent-harbor://shared/<session_id>, got host {:?}",
            parsed.host_str()
        )));
    }

    let session_id = parsed.path().trim_start_matches('/').split('/').next().unwrap_or("");
    if session_id.is_empty() {
        return Err(PermalinkParseError::BadSessionId);
    }
    if !is_valid_session_id(session_id) {
        return Err(PermalinkParseError::BadSessionId);
    }

    let mut token = None;
    let mut host = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "st" => token = Some(v.into_owned()),
            "host" => host = Some(v.into_owned()),
            _ => {}
        }
    }
    let token = token.filter(|t| !t.is_empty()).ok_or(PermalinkParseError::MissingToken)?;
    let host = match host.filter(|h| !h.is_empty()) {
        Some(h) => Some(
            ValidatedOrigin::parse("share host", &h)
                .map_err(|e| PermalinkParseError::Malformed(e.to_string()))?
                .as_str()
                .to_string(),
        ),
        None => None,
    };

    Ok(ParsedShare {
        session_id: session_id.to_string(),
        token,
        host,
    })
}

/// The grantee identity carried on the `x-ah-*` header seam for the join / drive
/// / suggest actions (`sharing.rs` handlers read `x-ah-user-id`,
/// `x-ah-authenticated`, `x-ah-bound-identity`, `x-ah-task-steer`).
///
/// **Identity policy (single-user OSS default).** [`GranteeIdentity::default`]
/// and [`GranteeIdentity::for_local_user`] set `authenticated = bound_identity =
/// task_steer = true` so a `drive` token can drive out of the box — the server's
/// `effective_capability` intersection then yields full `drive`. A **view** join
/// sends *no* identity headers (the `st` token is the sole authorization); only
/// join / drive / suggest attach this payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GranteeIdentity {
    /// The grantee's `ah_user_id` (attributes every steering / suggesting action).
    pub user_id: String,
    /// The grantee is authenticated (signed in). Drive / suggest require this.
    pub authenticated: bool,
    /// The grantee resolves to a bound person (not an untrusted identity).
    pub bound_identity: bool,
    /// The grantee's org role holds `task.steer` — required for full drive.
    pub task_steer: bool,
}

impl GranteeIdentity {
    /// The single-user OSS local grantee: fully authenticated, bound, and holding
    /// `task.steer`, so a drive token drives immediately. `user_id` attributes
    /// the grantee's actions.
    pub fn for_local_user(user_id: impl Into<String>) -> Self {
        Self {
            user_id: user_id.into(),
            authenticated: true,
            bound_identity: true,
            task_steer: true,
        }
    }
}

impl Default for GranteeIdentity {
    /// A local user with a freshly generated `user_id` (see [`Self::for_local_user`]).
    fn default() -> Self {
        Self::for_local_user(uuid::Uuid::new_v4().simple().to_string())
    }
}

/// Response body for `POST /api/v1/shared/{session_id}/join?st=<token>`
/// (Session-Sharing **M8**, Collaborative Driving). Deserialized by the joiner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveJoinResponse {
    /// The session joined.
    pub session_id: String,
    /// The roster participant id assigned to the grantee.
    pub participant_id: String,
    /// The effective capability the grantee holds (`drive`).
    pub mode: ShareMode,
    /// `true` if this open added the grantee to the roster (first join), `false`
    /// if they were already present.
    pub joined: bool,
    /// The system-authored join announcement emitted into the session.
    pub announcement: String,
}

/// Response body for a successful co-driver drive submission
/// (`POST /api/v1/shared/{session_id}/drive?st=<token>`). Deserialized by the
/// joiner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveMessageResponse {
    /// The session the message was delivered into.
    pub session_id: String,
    /// Whether the message was accepted for delivery.
    pub accepted: bool,
    /// The roster participant id the delivery is attributed to.
    pub participant_id: String,
    /// The host-generated attribution header the agent sees (`[from: Bob (guest)]`).
    pub attribution: String,
    /// The effective capability exercised (`drive`).
    pub mode: ShareMode,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permalink_uses_configured_origin_not_hardcoded_host() {
        let origins = resolve_origins(Some("https://ah.example.com"), None, 8080).unwrap();
        let link = origins.permalink("01ABCSESSION", "tok123");
        assert_eq!(link, "https://ah.example.com/s/01ABCSESSION?st=tok123");
        assert!(!link.contains("127.0.0.1"));
        assert!(!link.contains("localhost"));
    }

    #[test]
    fn local_mode_defaults_to_loopback() {
        let origins = resolve_origins(None, None, 8080).unwrap();
        assert_eq!(origins.app_origin().as_str(), "http://127.0.0.1:8080");
        assert_eq!(
            origins.permalink("S", "t"),
            "http://127.0.0.1:8080/s/S?st=t"
        );
    }

    #[test]
    fn share_override_leaves_app_origin_unchanged() {
        let origins = resolve_origins(
            Some("https://ah.example.com"),
            Some("https://share.example.com"),
            8080,
        )
        .unwrap();
        assert_eq!(origins.app_origin().as_str(), "https://ah.example.com");
        assert_eq!(origins.share_origin().as_str(), "https://share.example.com");
        assert!(origins.has_share_override());
        assert!(origins.permalink("S", "t").starts_with("https://share.example.com/s/"));
    }

    #[test]
    fn malformed_origin_is_error() {
        assert!(matches!(
            ValidatedOrigin::parse("service-base-url", "not a url"),
            Err(ShareOriginError::Malformed { .. })
        ));
        assert!(matches!(
            ValidatedOrigin::parse("service-base-url", "ftp://host"),
            Err(ShareOriginError::Malformed { .. })
        ));
        assert!(matches!(
            ValidatedOrigin::parse("service-base-url", "https://host/some/path"),
            Err(ShareOriginError::Malformed { .. })
        ));
    }

    #[test]
    fn external_scope_over_plaintext_non_loopback_is_refused() {
        let origin =
            ValidatedOrigin::parse("sharing.share-base-url", "http://share.example.com").unwrap();
        assert!(matches!(
            check_mint(&origin, ShareScope::AnyoneWithLink),
            Err(ShareOriginError::PlaintextExternalOrigin { .. })
        ));
        // org_members (internal) is fine against the same origin.
        assert_eq!(
            check_mint(&origin, ShareScope::OrgMembers).unwrap(),
            MintCheck::Ok
        );
    }

    #[test]
    fn external_scope_against_loopback_warns() {
        let origin = ValidatedOrigin::parse("service-base-url", "http://127.0.0.1:8080").unwrap();
        assert!(matches!(
            check_mint(&origin, ShareScope::SignedIn).unwrap(),
            MintCheck::WarnLoopbackExternal { .. }
        ));
    }

    // ---- M6: capability-token, authz, intersection, preview -----------------

    #[test]
    fn share_mode_ordered_view_lt_suggest_lt_drive() {
        assert!(ShareMode::View < ShareMode::Suggest);
        assert!(ShareMode::Suggest < ShareMode::Drive);
        assert!(ShareMode::View.allows_anonymous());
        assert!(!ShareMode::Suggest.allows_anonymous());
        assert!(!ShareMode::Drive.allows_anonymous());
    }

    #[test]
    fn only_operator_and_above_may_mint() {
        assert!(!WorkspaceRole::Viewer.can_mint_share());
        assert!(WorkspaceRole::Operator.can_mint_share());
        assert!(WorkspaceRole::Admin.can_mint_share());
        assert!(WorkspaceRole::Owner.can_mint_share());
        assert_eq!(WorkspaceRole::parse("viewer"), Some(WorkspaceRole::Viewer));
        assert_eq!(
            WorkspaceRole::parse("OPERATOR"),
            Some(WorkspaceRole::Operator)
        );
        assert_eq!(WorkspaceRole::parse("nonsense"), None);
    }

    fn view_claims(session_id: &str) -> TokenClaims<'_> {
        TokenClaims {
            session_id,
            mode: ShareMode::View,
            scope: ShareScope::AnyoneWithLink,
            expires_at: None,
            revoked_at: None,
        }
    }

    #[test]
    fn view_token_cannot_reach_drive_or_suggest() {
        let claims = view_claims("S1");
        assert!(authorize_token(&claims, "S1", ShareMode::View, 100).is_ok());
        assert_eq!(
            authorize_token(&claims, "S1", ShareMode::Suggest, 100),
            Err(TokenRejection::InsufficientMode {
                granted: ShareMode::View,
                requested: ShareMode::Suggest,
            })
        );
        assert_eq!(
            authorize_token(&claims, "S1", ShareMode::Drive, 100),
            Err(TokenRejection::InsufficientMode {
                granted: ShareMode::View,
                requested: ShareMode::Drive,
            })
        );
    }

    #[test]
    fn expired_or_revoked_token_rejected() {
        let expired = TokenClaims {
            expires_at: Some(50),
            ..view_claims("S1")
        };
        assert_eq!(
            authorize_token(&expired, "S1", ShareMode::View, 100),
            Err(TokenRejection::Expired)
        );
        // Not yet expired.
        assert!(authorize_token(&expired, "S1", ShareMode::View, 40).is_ok());

        let revoked = TokenClaims {
            revoked_at: Some(90),
            ..view_claims("S1")
        };
        assert_eq!(
            authorize_token(&revoked, "S1", ShareMode::View, 100),
            Err(TokenRejection::Revoked)
        );
    }

    #[test]
    fn token_bound_to_its_session() {
        let claims = view_claims("S1");
        assert_eq!(
            authorize_token(&claims, "OTHER", ShareMode::View, 100),
            Err(TokenRejection::SessionMismatch)
        );
    }

    #[test]
    fn effective_capability_intersects_mode_with_org_context() {
        // Anonymous → view only, regardless of the granted mode.
        let anon = OrgContextAuthority::default();
        assert_eq!(
            effective_capability(ShareMode::Drive, anon),
            ShareMode::View
        );
        assert_eq!(
            effective_capability(ShareMode::Suggest, anon),
            ShareMode::View
        );

        // Authenticated but unbound / lacking task.steer → drive capped at suggest.
        let authed_unbound = OrgContextAuthority {
            authenticated: true,
            bound_identity: false,
            holds_task_steer: false,
        };
        assert_eq!(
            effective_capability(ShareMode::Drive, authed_unbound),
            ShareMode::Suggest
        );
        assert_eq!(
            effective_capability(ShareMode::Suggest, authed_unbound),
            ShareMode::Suggest
        );

        // Authenticated + bound + task.steer → full drive.
        let full = OrgContextAuthority {
            authenticated: true,
            bound_identity: true,
            holds_task_steer: true,
        };
        assert_eq!(
            effective_capability(ShareMode::Drive, full),
            ShareMode::Drive
        );
        // A view grant is never elevated by org context.
        assert_eq!(effective_capability(ShareMode::View, full), ShareMode::View);
    }

    #[test]
    fn external_scopes_force_redaction_preview() {
        let internal = visibility_preview(ShareScope::OrgMembers);
        assert!(!internal.redaction_forced);
        assert!(internal.redacted_categories.is_empty());

        for scope in [ShareScope::SignedIn, ShareScope::AnyoneWithLink] {
            let preview = visibility_preview(scope);
            assert!(
                preview.redaction_forced,
                "scope {scope:?} broader than org_members must force redaction"
            );
            assert!(preview.redacted_categories.iter().any(|c| c == "secrets"));
            assert!(!preview.summary.is_empty());
        }
    }

    #[test]
    fn grant_revoked_and_expired_helpers() {
        let mut grant = ShareGrant {
            id: "g1".into(),
            session_id: "S1".into(),
            tenant_id: "t".into(),
            created_by: None,
            mode: ShareMode::View,
            scope: ShareScope::SignedIn,
            expires_at: Some(100),
            revoked_at: None,
            max_drivers: None,
            approval_policy: None,
            created_at: 1,
        };
        assert!(!grant.is_revoked());
        assert!(!grant.is_expired(50));
        assert!(grant.is_expired(100));
        grant.revoked_at = Some(60);
        assert!(grant.is_revoked());
    }

    // ---- `ah session join` — permalink parsing + joiner DTOs ----------------

    #[test]
    fn parse_permalink_happy_path_normalizes_origin() {
        let parsed = parse_permalink("https://ah.example.com/s/01ABCSESSION?st=tok123").unwrap();
        assert_eq!(parsed.origin, "https://ah.example.com");
        assert_eq!(parsed.session_id, "01ABCSESSION");
        assert_eq!(parsed.token, "tok123");

        // Port and extra query params are preserved / ignored appropriately.
        let with_port = parse_permalink("http://127.0.0.1:8080/s/sess-123?after=5&st=abc").unwrap();
        assert_eq!(with_port.origin, "http://127.0.0.1:8080");
        assert_eq!(with_port.session_id, "sess-123");
        assert_eq!(with_port.token, "abc");
    }

    #[test]
    fn parse_permalink_non_s_url_is_not_a_permalink() {
        assert_eq!(
            parse_permalink("https://ah.example.com/api/v1/sessions/foo?st=t"),
            Err(PermalinkParseError::NotAPermalink)
        );
    }

    #[test]
    fn parse_permalink_missing_token_is_error() {
        assert_eq!(
            parse_permalink("https://ah.example.com/s/01ABCSESSION"),
            Err(PermalinkParseError::MissingToken)
        );
        // An empty token is treated as missing.
        assert_eq!(
            parse_permalink("https://ah.example.com/s/01ABCSESSION?st="),
            Err(PermalinkParseError::MissingToken)
        );
    }

    #[test]
    fn parse_permalink_bad_session_id_is_error() {
        // Too short (< 6).
        assert_eq!(
            parse_permalink("https://ah.example.com/s/abc?st=t"),
            Err(PermalinkParseError::BadSessionId)
        );
        // Illegal character.
        assert_eq!(
            parse_permalink("https://ah.example.com/s/has%20space?st=t"),
            Err(PermalinkParseError::BadSessionId)
        );
    }

    #[test]
    fn parse_permalink_malformed_and_bad_scheme() {
        assert!(matches!(
            parse_permalink("not a url"),
            Err(PermalinkParseError::Malformed(_))
        ));
        assert!(matches!(
            parse_permalink("ftp://host/s/01ABCSESSION?st=t"),
            Err(PermalinkParseError::Malformed(_))
        ));
    }

    #[test]
    fn parse_ah_scheme_share_with_and_without_host() {
        let with_host = parse_ah_scheme_share(
            "agent-harbor://shared/01ABCSESSION?st=tok&host=https://ah.example.com",
        )
        .unwrap();
        assert_eq!(with_host.session_id, "01ABCSESSION");
        assert_eq!(with_host.token, "tok");
        assert_eq!(with_host.host.as_deref(), Some("https://ah.example.com"));

        let without_host =
            parse_ah_scheme_share("agent-harbor://shared/01ABCSESSION?st=tok").unwrap();
        assert_eq!(without_host.session_id, "01ABCSESSION");
        assert_eq!(without_host.token, "tok");
        assert_eq!(without_host.host, None);
    }

    #[test]
    fn parse_ah_scheme_share_errors() {
        // Wrong scheme falls through as NotAPermalink.
        assert_eq!(
            parse_ah_scheme_share("https://ah.example.com/s/01ABCSESSION?st=t"),
            Err(PermalinkParseError::NotAPermalink)
        );
        // Missing token.
        assert_eq!(
            parse_ah_scheme_share("agent-harbor://shared/01ABCSESSION"),
            Err(PermalinkParseError::MissingToken)
        );
        // Bad session id.
        assert_eq!(
            parse_ah_scheme_share("agent-harbor://shared/ab?st=t"),
            Err(PermalinkParseError::BadSessionId)
        );
    }

    #[test]
    fn grantee_identity_local_default_can_drive() {
        let id = GranteeIdentity::for_local_user("alice");
        assert_eq!(id.user_id, "alice");
        assert!(id.authenticated && id.bound_identity && id.task_steer);

        let d = GranteeIdentity::default();
        assert!(d.authenticated && d.bound_identity && d.task_steer);
        assert!(!d.user_id.is_empty());
    }

    #[test]
    fn joiner_dtos_wire_shape_is_camel_case() {
        let join = DriveJoinResponse {
            session_id: "s1".into(),
            participant_id: "bob".into(),
            mode: ShareMode::Drive,
            joined: true,
            announcement: "Bob joined".into(),
        };
        let v = serde_json::to_value(&join).unwrap();
        assert_eq!(v["sessionId"], "s1");
        assert_eq!(v["participantId"], "bob");
        assert_eq!(v["mode"], "drive");
        assert_eq!(v["joined"], true);
        // Round-trips back through Deserialize (the client's decode path).
        let back: DriveJoinResponse = serde_json::from_value(v).unwrap();
        assert_eq!(back, join);

        let drive = DriveMessageResponse {
            session_id: "s1".into(),
            accepted: true,
            participant_id: "bob".into(),
            attribution: "[from: Bob (guest)]".into(),
            mode: ShareMode::Drive,
        };
        let v = serde_json::to_value(&drive).unwrap();
        assert_eq!(v["sessionId"], "s1");
        assert_eq!(v["accepted"], true);
        assert_eq!(v["participantId"], "bob");
        assert_eq!(v["attribution"], "[from: Bob (guest)]");
        let back: DriveMessageResponse = serde_json::from_value(v).unwrap();
        assert_eq!(back, drive);
    }
}
