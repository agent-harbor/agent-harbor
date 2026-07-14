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
}
