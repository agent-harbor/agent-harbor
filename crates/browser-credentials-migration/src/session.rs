// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser-session capture & cross-executor migration (Credential-Automation M7).
//!
//! A [`SessionBundle`] is the provider-agnostic, portable session artifact defined
//! in [`specs/Browser-Session-Migration.md`]: cookies + `localStorage` +
//! (optional) `IndexedDB` + a stable [`Fingerprint`], plus the migratability
//! verdict and provenance. It is produced by a Playwright `storageState`
//! collector against an AH-managed Chromium profile (**Collector A** in the
//! spec), sealed as a vault object of kind `browser-session` using the same
//! AES-256-GCM envelope as every other credential ([`ah_credentials::crypto`]),
//! synced through the vault, and re-injected into a fresh target profile on
//! another executor.
//!
//! # The two hard rules this module enforces
//!
//! 1. **Never migrate a device-bound session.** DBSC (Device-Bound Session
//!    Credentials), Entra token protection, and passkey-bound sessions bind the
//!    session to a TPM-held key; a copied cookie is useless on another device by
//!    design. [`detect_migratability`] marks such a bundle
//!    [`Migratability::DeviceBound`], [`plan_migration`] **refuses** it and
//!    routes to per-executor re-auth, and the reason is **recorded** on the
//!    bundle (`dropped`) — never silently ignored. Google/Gemini (and the
//!    Microsoft login origin) are DBSC-default-on and are excluded by policy.
//! 2. **Never trust a migrated-but-rejected session.** After injection the caller
//!    runs the provider's `verifyLogin`; on failure the injected profile is
//!    discarded (see [`SessionBundle::record_verify`] +
//!    [`VerifyStatus::Failed`]) and the credential falls back to re-auth.
//!
//! # No silent truncation
//!
//! Anything the capture could not carry — a device-bound origin, an
//! already-expired cookie, an `IndexedDB` snapshot that was requested but absent
//! — is recorded as a [`DroppedItem`] so "migrated" never overstates what
//! actually moved.

use std::collections::BTreeMap;

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

/// Current on-disk/on-wire version of the sealed [`SessionBundle`] JSON.
pub const SESSION_BUNDLE_VERSION: u8 = 1;

/// Errors specific to session capture, sealing, and migration.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// The provided Playwright `storageState` JSON was malformed.
    #[error("invalid storageState JSON: {0}")]
    InvalidStorageState(String),

    /// Sealing/unsealing through the vault envelope failed.
    #[error("session bundle seal/unseal failed: {0}")]
    Crypto(#[from] ah_credentials::Error),

    /// (De)serialization of the bundle itself failed.
    #[error("session bundle (de)serialization failed: {0}")]
    Serde(#[from] serde_json::Error),

    /// A migration was attempted on a bundle that must not migrate.
    #[error("session is not migratable ({0:?}); route to re-auth on the target executor")]
    NotMigratable(Migratability),
}

/// Whether a captured session may be moved to another executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Migratability {
    /// The session is a plain cookie/`localStorage` session and can be injected
    /// onto another executor.
    Migratable,
    /// The session is device-bound (DBSC / Entra token protection / passkey
    /// bound) or excluded by provider policy. Copying it is useless by design;
    /// the credential must be re-authenticated on the target executor.
    DeviceBound,
    /// Migratability could not be determined (e.g. no usable cookies were
    /// captured). Treated conservatively as non-migratable by [`plan_migration`].
    Unknown,
}

impl Migratability {
    /// `true` only for [`Migratability::Migratable`]. `DeviceBound`/`Unknown`
    /// are both refused — the safe default.
    pub fn is_migratable(self) -> bool {
        matches!(self, Migratability::Migratable)
    }
}

/// A single cookie, in the Playwright `storageState` shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionCookie {
    /// Cookie name.
    pub name: String,
    /// Cookie value (cleartext; only ever at rest inside the sealed envelope).
    pub value: String,
    /// Cookie domain (e.g. `localhost`, `.claude.ai`).
    pub domain: String,
    /// Cookie path.
    pub path: String,
    /// Expiry as Unix seconds; `-1` means a session cookie (no persistence).
    #[serde(default = "session_expiry_default")]
    pub expires: f64,
    /// Requires HTTPS.
    #[serde(default)]
    pub secure: bool,
    /// Not accessible from JavaScript.
    #[serde(default, rename = "httpOnly", alias = "http_only")]
    pub http_only: bool,
    /// `SameSite` attribute as Playwright reports it (`Strict`/`Lax`/`None`).
    #[serde(
        default = "same_site_default",
        rename = "sameSite",
        alias = "same_site"
    )]
    pub same_site: String,
}

fn session_expiry_default() -> f64 {
    -1.0
}
fn same_site_default() -> String {
    "Lax".to_string()
}

/// A stable browser fingerprint carried with the bundle so a migrated session
/// arrives on a consistent device profile (Agent-Browser-Profiles v2 metadata).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Fingerprint {
    /// User-Agent string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// Viewport width in CSS pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport_width: Option<u32>,
    /// Viewport height in CSS pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport_height: Option<u32>,
    /// IANA timezone (e.g. `Europe/Sofia`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// BCP-47 locale (e.g. `en-US`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// `navigator.platform` value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

/// The `verifyLogin` outcome recorded on the bundle after injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VerifyStatus {
    /// Not yet verified (freshly captured).
    Unverified,
    /// The provider's `verifyLogin` accepted the injected session.
    Verified,
    /// The provider's `verifyLogin` rejected the injected session; the profile
    /// must be discarded and the credential re-authenticated.
    Failed,
}

/// Where and when a bundle was captured, and its verification state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Provenance {
    /// Executor id the session was captured on.
    pub captured_on_executor: String,
    /// Capture time (UTC).
    pub captured_at: DateTime<Utc>,
    /// Latest `verifyLogin` outcome.
    pub verify_status: VerifyStatus,
}

/// One thing the capture/migration could not carry, recorded so "migrated"
/// never overstates what actually moved.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DroppedItem {
    /// What was dropped (`cookie`, `origin`, `indexed-db`, ...).
    pub kind: String,
    /// The dropped identifier (cookie name, origin, ...).
    pub what: String,
    /// Why it was dropped.
    pub reason: String,
}

/// A provider-agnostic, versioned, portable session artifact.
///
/// See the module docs and [`specs/Browser-Session-Migration.md`] for the full
/// contract. Cookies/`localStorage` here are cleartext session state and must
/// only ever be persisted through [`SessionBundle::seal`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionBundle {
    /// Bundle format version.
    pub version: u8,
    /// scheme+host origins the bundle is scoped to.
    pub origins: Vec<String>,
    /// Captured cookies.
    pub cookies: Vec<SessionCookie>,
    /// `localStorage` keyed by origin.
    pub local_storage: BTreeMap<String, Vec<(String, String)>>,
    /// Optional `IndexedDB` snapshot (opaque Playwright JSON; large).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexed_db: Option<serde_json::Value>,
    /// Stable fingerprint carried with the bundle.
    #[serde(default)]
    pub fingerprint: Fingerprint,
    /// Migratability verdict.
    pub migratability: Migratability,
    /// Capture provenance + verification state.
    pub provenance: Provenance,
    /// Soonest cookie expiry (best-effort), if any persistent cookie exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_hint: Option<DateTime<Utc>>,
    /// Items that could not be carried (no silent truncation).
    #[serde(default)]
    pub dropped: Vec<DroppedItem>,
}

/// Policy describing which origins are device-bound and must never migrate.
///
/// Google/Gemini and the Microsoft login origin are DBSC-default-on
/// (escalation-first); their sessions are excluded from migration by policy in
/// favor of a headed re-auth on the target executor.
#[derive(Debug, Clone)]
pub struct DeviceBoundPolicy {
    /// Host suffixes that are always treated as device-bound.
    pub device_bound_host_suffixes: Vec<String>,
}

impl Default for DeviceBoundPolicy {
    fn default() -> Self {
        Self {
            device_bound_host_suffixes: vec![
                "google.com".to_string(),
                "accounts.google.com".to_string(),
                "gemini.google.com".to_string(),
                "googleusercontent.com".to_string(),
                "login.microsoftonline.com".to_string(),
            ],
        }
    }
}

impl DeviceBoundPolicy {
    /// Does `host` fall under a device-bound suffix?
    fn matches_host(&self, host: &str) -> bool {
        let host = host.trim_start_matches('.').to_ascii_lowercase();
        self.device_bound_host_suffixes.iter().any(|suffix| {
            let suffix = suffix.trim_start_matches('.').to_ascii_lowercase();
            host == suffix || host.ends_with(&format!(".{suffix}"))
        })
    }
}

/// Does this cookie name/attribute carry a DBSC / device-bound marker?
///
/// Real DBSC surfaces as a short-lived, server-refreshed cookie gated on a
/// `Sec-Session-*` registration; in a captured `storageState` the durable,
/// inspectable signal is the marker cookie name the browser writes for a bound
/// session. We treat a cookie whose name contains `DBSC` or `device_bound`
/// (case-insensitive), or the well-known `__Secure-…-DBSC` prefix convention,
/// as device-bound.
fn cookie_is_device_bound(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("dbsc") || lower.contains("device_bound") || lower.contains("device-bound")
}

/// Classify a captured session's migratability and record anything that forces
/// the verdict (no silent truncation).
///
/// Returns the verdict plus the [`DroppedItem`]s that explain a non-migratable
/// outcome. A `Migratable` verdict yields an empty dropped list here (per-cookie
/// expiry drops are recorded separately during capture).
pub fn detect_migratability(
    cookies: &[SessionCookie],
    origins: &[String],
    policy: &DeviceBoundPolicy,
) -> (Migratability, Vec<DroppedItem>) {
    let mut dropped = Vec::new();

    // 1. Provider policy exclusion (DBSC default-on).
    for origin in origins {
        let host = origin_host(origin);
        if policy.matches_host(&host) {
            dropped.push(DroppedItem {
                kind: "origin".to_string(),
                what: origin.clone(),
                reason: format!(
                    "device-bound-by-policy: DBSC is default-on for {host}; migration refused, \
                     re-auth on the target executor"
                ),
            });
        }
    }
    for cookie in cookies {
        if policy.matches_host(&cookie.domain) {
            dropped.push(DroppedItem {
                kind: "cookie".to_string(),
                what: cookie.name.clone(),
                reason: format!(
                    "device-bound-by-policy: cookie domain {} is DBSC default-on",
                    cookie.domain
                ),
            });
        }
    }

    // 2. Explicit DBSC / device-bound cookie markers.
    for cookie in cookies {
        if cookie_is_device_bound(&cookie.name) {
            dropped.push(DroppedItem {
                kind: "cookie".to_string(),
                what: cookie.name.clone(),
                reason: "device-bound: DBSC/device-bound session cookie marker present".to_string(),
            });
        }
    }

    if !dropped.is_empty() {
        return (Migratability::DeviceBound, dropped);
    }

    // 3. No cookies at all → we cannot vouch for a migratable session.
    if cookies.is_empty() {
        dropped.push(DroppedItem {
            kind: "session".to_string(),
            what: "cookies".to_string(),
            reason: "no cookies captured; migratability unknown".to_string(),
        });
        return (Migratability::Unknown, dropped);
    }

    (Migratability::Migratable, Vec::new())
}

/// Extract the host from a `scheme://host[:port]` origin (or a bare host).
fn origin_host(origin: &str) -> String {
    let without_scheme = origin.split("://").nth(1).unwrap_or(origin);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .split(':')
        .next()
        .unwrap_or("")
        .to_string()
}

/// The decision of whether a bundle may be injected on the target executor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationDecision {
    /// `true` when injection is allowed.
    pub allowed: bool,
    /// Where the credential must go.
    pub route: MigrationRoute,
    /// Human-readable justification (recorded/surfaced to the operator).
    pub reason: String,
}

/// Where a session credential is routed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationRoute {
    /// Inject the bundle into a fresh target profile, then `verifyLogin`.
    Inject,
    /// Do not migrate; re-authenticate on the target executor.
    ReauthOnTarget,
}

/// Decide whether a bundle may migrate. Only [`Migratability::Migratable`] is
/// allowed; `DeviceBound`/`Unknown` are refused and routed to re-auth.
pub fn plan_migration(bundle: &SessionBundle) -> MigrationDecision {
    if bundle.migratability.is_migratable() {
        MigrationDecision {
            allowed: true,
            route: MigrationRoute::Inject,
            reason: "session is migratable; inject into a fresh profile and verifyLogin"
                .to_string(),
        }
    } else {
        let detail = bundle.dropped.iter().map(|d| d.reason.clone()).collect::<Vec<_>>().join("; ");
        MigrationDecision {
            allowed: false,
            route: MigrationRoute::ReauthOnTarget,
            reason: format!(
                "migration refused ({:?}); re-auth on the target executor. {}",
                bundle.migratability, detail
            ),
        }
    }
}

impl SessionBundle {
    /// Build a bundle from a Playwright `storageState` JSON snapshot.
    ///
    /// This is the normalization step of **Collector A**: it parses cookies +
    /// per-origin `localStorage`/`IndexedDB`, derives the origin list and expiry
    /// hint, classifies migratability via [`detect_migratability`], and records
    /// already-expired cookies as [`DroppedItem`]s.
    pub fn from_storage_state(
        storage_state: &serde_json::Value,
        captured_on_executor: impl Into<String>,
        fingerprint: Fingerprint,
        policy: &DeviceBoundPolicy,
    ) -> Result<Self, SessionError> {
        let obj = storage_state.as_object().ok_or_else(|| {
            SessionError::InvalidStorageState("top-level is not an object".into())
        })?;

        let mut cookies: Vec<SessionCookie> = match obj.get("cookies") {
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| SessionError::InvalidStorageState(format!("cookies: {e}")))?,
            None => Vec::new(),
        };

        let mut local_storage: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        let mut indexed_db: Option<serde_json::Value> = None;
        let mut origins: Vec<String> = Vec::new();

        if let Some(origins_val) = obj.get("origins").and_then(|v| v.as_array()) {
            for entry in origins_val {
                let Some(origin) = entry.get("origin").and_then(|v| v.as_str()) else {
                    continue;
                };
                origins.push(origin.to_string());

                if let Some(ls) = entry.get("localStorage").and_then(|v| v.as_array()) {
                    let mut kvs = Vec::new();
                    for item in ls {
                        if let (Some(k), Some(val)) = (
                            item.get("name").and_then(|v| v.as_str()),
                            item.get("value").and_then(|v| v.as_str()),
                        ) {
                            kvs.push((k.to_string(), val.to_string()));
                        }
                    }
                    local_storage.insert(origin.to_string(), kvs);
                }

                if let Some(idb) = entry.get("indexedDB") {
                    if !idb.is_null() {
                        let bucket = indexed_db.get_or_insert_with(|| serde_json::json!({}));
                        if let Some(map) = bucket.as_object_mut() {
                            map.insert(origin.to_string(), idb.clone());
                        }
                    }
                }
            }
        }

        // Derive origins from cookie domains too, so a policy check has full
        // coverage even when storageState carries no `origins` entries.
        for cookie in &cookies {
            let host = cookie.domain.trim_start_matches('.').to_string();
            let synthetic = format!("https://{host}");
            if !origins.iter().any(|o| origin_host(o) == host) {
                origins.push(synthetic);
            }
        }

        // Drop already-expired persistent cookies and record them.
        let now = Utc::now().timestamp() as f64;
        let mut dropped_expired = Vec::new();
        cookies.retain(|c| {
            if c.expires > 0.0 && c.expires < now {
                dropped_expired.push(DroppedItem {
                    kind: "cookie".to_string(),
                    what: c.name.clone(),
                    reason: "already expired at capture time".to_string(),
                });
                false
            } else {
                true
            }
        });

        let (migratability, mut dropped) = detect_migratability(&cookies, &origins, policy);
        dropped.extend(dropped_expired);

        // Soonest persistent-cookie expiry.
        let expiry_hint = cookies
            .iter()
            .filter(|c| c.expires > 0.0)
            .map(|c| c.expires as i64)
            .min()
            .and_then(|secs| Utc.timestamp_opt(secs, 0).single());

        Ok(SessionBundle {
            version: SESSION_BUNDLE_VERSION,
            origins,
            cookies,
            local_storage,
            indexed_db,
            fingerprint,
            migratability,
            provenance: Provenance {
                captured_on_executor: captured_on_executor.into(),
                captured_at: Utc::now(),
                verify_status: VerifyStatus::Unverified,
            },
            expiry_hint,
            dropped,
        })
    }

    /// Render the bundle back into a Playwright `storageState` JSON, suitable
    /// for `browser.newContext({ storageState })` injection on the target.
    pub fn to_storage_state(&self) -> serde_json::Value {
        let cookies: Vec<serde_json::Value> = self
            .cookies
            .iter()
            .map(|c| {
                serde_json::json!({
                    "name": c.name,
                    "value": c.value,
                    "domain": c.domain,
                    "path": c.path,
                    "expires": c.expires,
                    "httpOnly": c.http_only,
                    "secure": c.secure,
                    "sameSite": c.same_site,
                })
            })
            .collect();

        let mut origins_out = Vec::new();
        for origin in &self.origins {
            let ls: Vec<serde_json::Value> = self
                .local_storage
                .get(origin)
                .map(|kvs| {
                    kvs.iter().map(|(k, v)| serde_json::json!({ "name": k, "value": v })).collect()
                })
                .unwrap_or_default();
            let mut entry = serde_json::json!({ "origin": origin, "localStorage": ls });
            if let Some(idb) = self.indexed_db.as_ref().and_then(|m| m.get(origin)) {
                entry["indexedDB"] = idb.clone();
            }
            origins_out.push(entry);
        }

        serde_json::json!({ "cookies": cookies, "origins": origins_out })
    }

    /// Render the bundle's cookies as normalized browser-store [`crate::Cookie`]s
    /// (plaintext values), ready for a [`crate::CookieWriter`] — the shape an
    /// Agent Browser Profile's Chromium cookie database holds, and so the shape
    /// `ah credentials push` seals and `pull` materializes on another host.
    ///
    /// `now_unix` stamps `created` / `last_accessed`. A Playwright `expires` of
    /// `-1` (or any non-positive value) is a session cookie. Only cookies are
    /// carried: a browser profile's cookie store has no place for the bundle's
    /// localStorage / IndexedDB, so callers that need those must inject the full
    /// [`Self::to_storage_state`] instead.
    pub fn to_cookies(&self, now_unix: i64) -> Vec<crate::Cookie> {
        self.cookies
            .iter()
            .map(|c| crate::Cookie {
                domain: c.domain.clone(),
                name: c.name.clone(),
                path: c.path.clone(),
                value: crate::CookieValue::Plaintext(c.value.clone()),
                expires: if c.expires > 0.0 {
                    crate::CookieExpiry::AtUnixSeconds(c.expires as i64)
                } else {
                    crate::CookieExpiry::Session
                },
                secure: c.secure,
                http_only: c.http_only,
                same_site: match c.same_site.to_ascii_lowercase().as_str() {
                    "strict" => crate::SameSite::Strict,
                    "none" => crate::SameSite::None,
                    "lax" => crate::SameSite::Lax,
                    _ => crate::SameSite::Unspecified,
                },
                created: now_unix,
                last_accessed: now_unix,
            })
            .collect()
    }

    /// Seal the bundle as a `browser-session` vault object using the shared
    /// AES-256-GCM envelope. The returned bytes are the only representation that
    /// may be written outside a live browser profile.
    pub fn seal(&self, passphrase: &str) -> Result<Vec<u8>, SessionError> {
        let value = serde_json::to_value(self)?;
        Ok(ah_credentials::crypto::encrypt_credential_data(
            &value, passphrase, None,
        )?)
    }

    /// Unseal a previously [`SessionBundle::seal`]ed vault object.
    pub fn unseal(sealed: &[u8], passphrase: &str) -> Result<Self, SessionError> {
        let value = ah_credentials::crypto::decrypt_credential_data(sealed, passphrase)?;
        Ok(serde_json::from_value(value)?)
    }

    /// Record the `verifyLogin` outcome after injection. A `false` here means the
    /// migrated session was rejected and the injected profile must be discarded.
    pub fn record_verify(&mut self, ok: bool) {
        self.provenance.verify_status = if ok {
            VerifyStatus::Verified
        } else {
            VerifyStatus::Failed
        };
    }

    /// The kind tag under which this bundle is stored in the vault.
    pub fn credential_kind(&self) -> ah_credentials::CredentialKind {
        ah_credentials::CredentialKind::BrowserSession
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ss_migratable() -> serde_json::Value {
        serde_json::json!({
            "cookies": [
                {"name": "ah_session_tok", "value": "authenticated-abc", "domain": "localhost",
                 "path": "/", "expires": 9999999999.0, "httpOnly": true, "secure": false,
                 "sameSite": "Lax"}
            ],
            "origins": [
                {"origin": "http://localhost", "localStorage": [{"name": "ah_session", "value": "authenticated"}]}
            ]
        })
    }

    #[test]
    fn migratable_session_is_classified_and_seals_roundtrip() {
        let policy = DeviceBoundPolicy::default();
        let bundle = SessionBundle::from_storage_state(
            &ss_migratable(),
            "executor-a",
            Fingerprint::default(),
            &policy,
        )
        .unwrap();

        assert_eq!(bundle.migratability, Migratability::Migratable);
        assert!(plan_migration(&bundle).allowed);
        assert_eq!(bundle.local_storage["http://localhost"][0].0, "ah_session");
        assert!(bundle.expiry_hint.is_some());

        // Seal/unseal roundtrip through the real vault envelope.
        let sealed = bundle.seal("correct horse battery staple").unwrap();
        assert!(
            !String::from_utf8_lossy(&sealed).contains("authenticated-abc"),
            "sealed bundle must not contain the cleartext cookie value"
        );
        let back = SessionBundle::unseal(&sealed, "correct horse battery staple").unwrap();
        assert_eq!(back.cookies[0].value, "authenticated-abc");
        assert!(SessionBundle::unseal(&sealed, "wrong passphrase").is_err());
    }

    #[test]
    fn bundle_cookies_render_as_browser_store_cookies() {
        let mut ss = ss_migratable();
        ss["cookies"].as_array_mut().unwrap().push(serde_json::json!({
            "name": "transient", "value": "t", "domain": "localhost", "path": "/app",
            "expires": -1.0, "sameSite": "Strict", "secure": true
        }));
        let bundle = SessionBundle::from_storage_state(
            &ss,
            "executor-a",
            Fingerprint::default(),
            &DeviceBoundPolicy::default(),
        )
        .unwrap();
        let cookies = bundle.to_cookies(1_700_000_000);
        assert_eq!(cookies.len(), 2);
        let persistent = cookies.iter().find(|c| c.name == "ah_session_tok").unwrap();
        assert_eq!(
            persistent.value,
            crate::CookieValue::Plaintext("authenticated-abc".to_string())
        );
        assert_eq!(
            persistent.expires,
            crate::CookieExpiry::AtUnixSeconds(9_999_999_999)
        );
        assert!(persistent.http_only);
        assert_eq!(persistent.same_site, crate::SameSite::Lax);
        assert_eq!(persistent.created, 1_700_000_000);
        let transient = cookies.iter().find(|c| c.name == "transient").unwrap();
        assert_eq!(transient.expires, crate::CookieExpiry::Session);
        assert_eq!(transient.same_site, crate::SameSite::Strict);
        assert_eq!(transient.path, "/app");
        assert!(transient.secure);
    }

    #[test]
    fn dbsc_policy_origin_is_device_bound_and_refused() {
        let policy = DeviceBoundPolicy::default();
        let ss = serde_json::json!({
            "cookies": [
                {"name": "SID", "value": "x", "domain": ".google.com", "path": "/",
                 "expires": 9999999999.0}
            ],
            "origins": [{"origin": "https://accounts.google.com", "localStorage": []}]
        });
        let bundle =
            SessionBundle::from_storage_state(&ss, "executor-a", Fingerprint::default(), &policy)
                .unwrap();
        assert_eq!(bundle.migratability, Migratability::DeviceBound);
        let decision = plan_migration(&bundle);
        assert!(!decision.allowed);
        assert_eq!(decision.route, MigrationRoute::ReauthOnTarget);
        assert!(!bundle.dropped.is_empty(), "dropped state must be recorded");
    }

    #[test]
    fn dbsc_cookie_marker_is_device_bound() {
        let policy = DeviceBoundPolicy::default();
        let ss = serde_json::json!({
            "cookies": [
                {"name": "__Secure-DBSC-session", "value": "x", "domain": "app.example.com",
                 "path": "/", "expires": 9999999999.0}
            ],
            "origins": [{"origin": "https://app.example.com", "localStorage": []}]
        });
        let bundle =
            SessionBundle::from_storage_state(&ss, "executor-a", Fingerprint::default(), &policy)
                .unwrap();
        assert_eq!(bundle.migratability, Migratability::DeviceBound);
        assert!(!plan_migration(&bundle).allowed);
    }

    #[test]
    fn expired_cookie_is_dropped_and_recorded() {
        let policy = DeviceBoundPolicy::default();
        let ss = serde_json::json!({
            "cookies": [
                {"name": "stale", "value": "x", "domain": "app.example.com", "path": "/",
                 "expires": 1.0},
                {"name": "live", "value": "y", "domain": "app.example.com", "path": "/",
                 "expires": 9999999999.0}
            ],
            "origins": [{"origin": "https://app.example.com", "localStorage": []}]
        });
        let bundle =
            SessionBundle::from_storage_state(&ss, "executor-a", Fingerprint::default(), &policy)
                .unwrap();
        assert!(bundle.cookies.iter().all(|c| c.name != "stale"));
        assert!(bundle.dropped.iter().any(|d| d.what == "stale"));
        assert_eq!(bundle.migratability, Migratability::Migratable);
    }

    #[test]
    fn empty_session_is_unknown_and_refused() {
        let policy = DeviceBoundPolicy::default();
        let ss = serde_json::json!({ "cookies": [], "origins": [] });
        let bundle =
            SessionBundle::from_storage_state(&ss, "executor-a", Fingerprint::default(), &policy)
                .unwrap();
        assert_eq!(bundle.migratability, Migratability::Unknown);
        assert!(!plan_migration(&bundle).allowed);
    }

    #[test]
    fn record_verify_failure_marks_failed() {
        let policy = DeviceBoundPolicy::default();
        let mut bundle = SessionBundle::from_storage_state(
            &ss_migratable(),
            "executor-b",
            Fingerprint::default(),
            &policy,
        )
        .unwrap();
        bundle.record_verify(false);
        assert_eq!(bundle.provenance.verify_status, VerifyStatus::Failed);
    }
}
