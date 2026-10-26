// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Read-only survey of personal browser profiles (`ah credentials scan --browsers`).
//!
//! For every discovered browser profile the scan resolves the profile's
//! identity (directory, display name, signed-in emails) and detects which
//! AI-provider and web-mail sessions it holds, by matching cookie *metadata*
//! (host, name, expiry) against [`SERVICE_SIGNATURES`].
//!
//! The scan is deliberately incapable of touching secrets:
//!
//! - cookie stores are read through `read_cookie_metadata`, whose SQL selects
//!   no value column, so nothing is decrypted and the OS keystore (Keychain,
//!   Secret Service, KWallet, DPAPI) is never consulted;
//! - the only files it opens are `Local State`, `Preferences`, `profiles.ini`,
//!   `prefs.js` and the cookie databases — never `Login Data`, `logins.json`,
//!   `key4.db` or `signedInUser.json`;
//! - nothing is written.
//!
//! Malformed or missing metadata never aborts the scan; it is reported as a
//! human-readable issue on the affected browser or profile.
//!
//! Behaviour and output schema: `specs/Credential-Minting-and-Sync.md`
//! § "Browser Scan" and `specs/CLI/credentials.md` § "ah credentials scan".

use crate::chromium::{
    ChromiumCookieStore, InfoCacheEntry, read_local_state_info_cache, read_preferences_identity,
};
use crate::firefox::{FirefoxCookieStore, read_sync_username};
use crate::session::{DeviceBoundPolicy, Migratability, SessionCookie, detect_migratability};
use crate::{
    BrowserFamily, BrowserInstallation, BrowserLocations, BrowserProfileInfo, CookieExpiry,
    CookieMetadata, discover_browsers_in,
};
use chrono::{DateTime, TimeZone as _, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// The `schema` value of the JSON document [`BrowserScanReport`] serializes to.
pub const BROWSER_SCAN_SCHEMA: &str = "ah-browser-scan/v1";

// ---------------------------------------------------------------------------
// Report types
// ---------------------------------------------------------------------------

/// The result of a browser scan: every discovered browser installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserScanReport {
    /// Always [`BROWSER_SCAN_SCHEMA`].
    pub schema: String,
    /// The home directory override the scan was rooted at, if any.
    pub browser_home: Option<PathBuf>,
    /// Discovered browser installations, in discovery order.
    pub browsers: Vec<ScannedBrowser>,
}

/// One browser installation (one user-data directory).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedBrowser {
    /// Stable browser id (`chrome`, `brave`, `firefox`, …).
    pub id: String,
    /// Human browser name.
    pub name: String,
    /// `chromium` or `firefox`.
    pub family: String,
    /// The browser's user-data directory (Chromium) or profile root (Firefox).
    pub data_dir: PathBuf,
    /// Problems with installation-wide metadata (e.g. `Local State`).
    pub issues: Vec<String>,
    /// The installation's profiles.
    pub profiles: Vec<ScannedProfile>,
}

/// One browser profile with its identity and detected sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedProfile {
    /// The profile's directory name (`Default`, `Profile 1`, `a1b2.default-release`).
    pub dir: String,
    /// Absolute path of the profile directory.
    pub path: PathBuf,
    /// The human-chosen profile name, when known.
    pub display_name: Option<String>,
    /// The primary signed-in browser email, when known.
    pub email: Option<String>,
    /// Every distinct signed-in email, primary first.
    pub account_emails: Vec<String>,
    /// Whether this is the browser's default profile.
    pub is_default: bool,
    /// Problems reading this profile's metadata or cookie store.
    pub issues: Vec<String>,
    /// Detected services, in [`SERVICE_SIGNATURES`] order.
    pub sessions: Vec<DetectedSession>,
}

/// A service session detected in a profile's cookie metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedSession {
    /// Service id (`claude`, `chatgpt`, `gmail`, …).
    pub service: String,
    /// AI provider or web-mail.
    pub category: ServiceCategory,
    /// Whether enough unexpired session cookies are present.
    pub state: SessionState,
    /// How the session was recognised.
    pub confidence: DetectionConfidence,
    /// The names of the cookies behind the verdict (never their values).
    pub cookie_names: Vec<String>,
    /// The host keys of those cookies.
    pub hosts: Vec<String>,
    /// The latest explicit expiry among those cookies; `None` when they are
    /// all browser-session cookies.
    pub expires_at: Option<DateTime<Utc>>,
    /// Whether the session could be migrated to another executor, per the
    /// `SessionBundle` migration policy.
    pub migratability: Migratability,
}

/// The kind of service a signature describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceCategory {
    /// An AI provider whose session Agent Harbor can import.
    AiProvider,
    /// A web-mail service; its presence enables magic-link forwarding setup.
    Webmail,
}

/// Whether a detected session is still usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionState {
    /// At least the signature's minimum of session cookies is unexpired.
    Active,
    /// Session cookies are present but too few are unexpired.
    Expired,
}

/// How strong the evidence for a detected session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DetectionConfidence {
    /// Known session-cookie names matched.
    SessionCookie,
    /// The service's session-cookie names are unknown; cookies on its host
    /// were found. A hint, not proof of a login.
    HostCookies,
}

// ---------------------------------------------------------------------------
// Service signatures
// ---------------------------------------------------------------------------

/// Which cookies show a session for a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCookies {
    /// Cookies with these names (a trailing `*` is a prefix match); at least
    /// `min_distinct` distinct names must be present.
    Named {
        /// Session-cookie names or `prefix*` patterns.
        names: &'static [&'static str],
        /// How many distinct matching names make a session.
        min_distinct: usize,
    },
    /// Any cookie on the service's domains (session-cookie names unknown).
    AnyOnHost,
}

/// How to recognise one service's session from cookie metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceSignature {
    /// Service id as reported (`claude`, `gmail`, …).
    pub id: &'static str,
    /// AI provider or web-mail.
    pub category: ServiceCategory,
    /// Registrable domains or hosts; a cookie host matches a domain when it
    /// equals it or is a subdomain of it (a leading `.` is ignored).
    pub domains: &'static [&'static str],
    /// The cookies that indicate a session.
    pub session_cookies: SessionCookies,
}

/// Every service the scan detects, in report order.
///
/// This is the table in `specs/Credential-Minting-and-Sync.md`
/// § "Browser Scan"; keep the two in step. The names are the providers'
/// authentication cookies as observed in their web apps; they change rarely
/// but without notice, so a missed session is a signature to update here.
pub const SERVICE_SIGNATURES: &[ServiceSignature] = &[
    ServiceSignature {
        id: "claude",
        category: ServiceCategory::AiProvider,
        domains: &["claude.ai", "claude.com"],
        session_cookies: SessionCookies::Named {
            names: &["sessionKey"],
            min_distinct: 1,
        },
    },
    ServiceSignature {
        id: "chatgpt",
        category: ServiceCategory::AiProvider,
        domains: &["chatgpt.com", "openai.com"],
        session_cookies: SessionCookies::Named {
            // NextAuth splits a large session token into numbered chunks.
            names: &[
                "__Secure-next-auth.session-token",
                "__Secure-next-auth.session-token.0",
                "__Secure-next-auth.session-token.1",
            ],
            min_distinct: 1,
        },
    },
    ServiceSignature {
        id: "cursor",
        category: ServiceCategory::AiProvider,
        domains: &["cursor.com"],
        session_cookies: SessionCookies::Named {
            names: &["WorkosCursorSessionToken"],
            min_distinct: 1,
        },
    },
    ServiceSignature {
        id: "gemini",
        category: ServiceCategory::AiProvider,
        domains: &["google.com"],
        session_cookies: SessionCookies::Named {
            // Google account sign-in cookies; two distinct ones are required
            // because a lone `SID`-family cookie can outlive a sign-out.
            names: &[
                "SID",
                "__Secure-1PSID",
                "__Secure-3PSID",
                "HSID",
                "SSID",
                "APISID",
                "SAPISID",
            ],
            min_distinct: 2,
        },
    },
    ServiceSignature {
        id: "grok",
        category: ServiceCategory::AiProvider,
        domains: &["grok.com", "x.com"],
        session_cookies: SessionCookies::Named {
            names: &["sso", "sso-rw", "auth_token"],
            min_distinct: 1,
        },
    },
    ServiceSignature {
        id: "gmail",
        category: ServiceCategory::Webmail,
        domains: &["mail.google.com"],
        session_cookies: SessionCookies::Named {
            names: &["OSID", "__Secure-OSID"],
            min_distinct: 1,
        },
    },
    ServiceSignature {
        id: "outlook",
        category: ServiceCategory::Webmail,
        domains: &[
            "outlook.office.com",
            "outlook.office365.com",
            "outlook.live.com",
            "login.live.com",
        ],
        session_cookies: SessionCookies::Named {
            names: &[
                "DefaultAnchorMailbox",
                "MSPAuth",
                "MSPProf",
                "WLSSC",
                "__Host-MSAAUTH",
            ],
            min_distinct: 2,
        },
    },
    ServiceSignature {
        id: "yahoo",
        category: ServiceCategory::Webmail,
        domains: &["yahoo.com"],
        session_cookies: SessionCookies::Named {
            names: &["T", "Y", "A3"],
            min_distinct: 2,
        },
    },
    ServiceSignature {
        id: "proton",
        category: ServiceCategory::Webmail,
        domains: &["proton.me"],
        session_cookies: SessionCookies::Named {
            // Proton names its session cookie after the session UID.
            names: &["AUTH-*"],
            min_distinct: 1,
        },
    },
    ServiceSignature {
        id: "icloud",
        category: ServiceCategory::Webmail,
        domains: &["icloud.com"],
        session_cookies: SessionCookies::Named {
            names: &["X-APPLE-WEBAUTH-TOKEN", "X-APPLE-WEBAUTH-USER"],
            min_distinct: 1,
        },
    },
    ServiceSignature {
        id: "fastmail",
        category: ServiceCategory::Webmail,
        domains: &["app.fastmail.com"],
        session_cookies: SessionCookies::AnyOnHost,
    },
    ServiceSignature {
        id: "zoho",
        category: ServiceCategory::Webmail,
        domains: &["mail.zoho.com", "mail.zoho.eu"],
        session_cookies: SessionCookies::AnyOnHost,
    },
];

// ---------------------------------------------------------------------------
// Scanning
// ---------------------------------------------------------------------------

/// Scan every browser installation found under `locations`.
///
/// `now` decides which cookies are expired; pass `Utc::now()` in production
/// and a fixed instant in tests.
pub fn scan_browsers(locations: &BrowserLocations, now: DateTime<Utc>) -> BrowserScanReport {
    let browsers = discover_browsers_in(locations)
        .iter()
        .map(|installation| scan_installation(installation, now))
        .collect();
    BrowserScanReport {
        schema: BROWSER_SCAN_SCHEMA.to_string(),
        browser_home: locations.is_override().then(|| locations.home().to_path_buf()),
        browsers,
    }
}

/// Scan one discovered installation.
pub fn scan_installation(installation: &BrowserInstallation, now: DateTime<Utc>) -> ScannedBrowser {
    let mut issues = Vec::new();
    let profiles = match installation.family {
        BrowserFamily::Chromium => {
            let info_cache = match read_local_state_info_cache(&installation.data_dir) {
                Ok(cache) => cache,
                Err(e) => {
                    issues.push(format!(
                        "{e}; profile names and emails fall back to Preferences"
                    ));
                    BTreeMap::new()
                }
            };
            installation
                .profiles
                .iter()
                .map(|profile| scan_chromium_profile(profile, info_cache.get(&profile.name), now))
                .collect()
        }
        BrowserFamily::Firefox => installation
            .profiles
            .iter()
            .map(|profile| scan_firefox_profile(profile, now))
            .collect(),
        // Discovery never yields Safari yet (Planned in the spec).
        BrowserFamily::Safari => Vec::new(),
    };
    ScannedBrowser {
        id: installation.id.clone(),
        name: installation.name.clone(),
        family: installation.family.to_string().to_ascii_lowercase(),
        data_dir: installation.data_dir.clone(),
        issues,
        profiles,
    }
}

/// Resolve a Chromium profile's identity from its `info_cache` entry and
/// `Preferences`, and detect its sessions.
fn scan_chromium_profile(
    profile: &BrowserProfileInfo,
    info: Option<&InfoCacheEntry>,
    now: DateTime<Utc>,
) -> ScannedProfile {
    let mut issues = Vec::new();
    let preferences = read_preferences_identity(&profile.path).unwrap_or_else(|e| {
        issues.push(e.to_string());
        Default::default()
    });

    let display_name =
        info.and_then(|entry| entry.display_name.clone()).or(preferences.display_name);
    let mut account_emails: Vec<String> = Vec::new();
    let candidates = info
        .and_then(|entry| entry.email.clone())
        .into_iter()
        .chain(preferences.account_emails);
    for email in candidates {
        if !account_emails.iter().any(|known| known.eq_ignore_ascii_case(&email)) {
            account_emails.push(email);
        }
    }

    let sessions = match ChromiumCookieStore::new(&profile.path).read_cookie_metadata() {
        Ok(cookies) => detect_sessions(&cookies, now),
        Err(e) => {
            issues.push(format!("cookie store unreadable: {e}"));
            Vec::new()
        }
    };

    ScannedProfile {
        dir: profile.name.clone(),
        path: profile.path.clone(),
        display_name,
        email: account_emails.first().cloned(),
        account_emails,
        is_default: profile.is_default,
        issues,
        sessions,
    }
}

/// Resolve a Firefox profile's identity from `profiles.ini` (already parsed
/// by discovery) and `prefs.js`, and detect its sessions.
fn scan_firefox_profile(profile: &BrowserProfileInfo, now: DateTime<Utc>) -> ScannedProfile {
    let mut issues = Vec::new();
    let email = match read_sync_username(&profile.path) {
        Ok(email) => email,
        // A profile that never ran has no prefs.js; that is not a problem.
        Err(e) if e.is_missing() => None,
        Err(e) => {
            issues.push(e.to_string());
            None
        }
    };

    let sessions = match FirefoxCookieStore::new(&profile.path).read_cookie_metadata() {
        Ok(cookies) => detect_sessions(&cookies, now),
        Err(e) => {
            issues.push(format!("cookie store unreadable: {e}"));
            Vec::new()
        }
    };

    let dir = profile
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| profile.name.clone());
    ScannedProfile {
        dir,
        path: profile.path.clone(),
        display_name: Some(profile.name.clone()),
        email: email.clone(),
        account_emails: email.into_iter().collect(),
        is_default: profile.is_default,
        issues,
        sessions,
    }
}

// ---------------------------------------------------------------------------
// Session detection
// ---------------------------------------------------------------------------

/// Match cookie metadata against [`SERVICE_SIGNATURES`].
///
/// Returns one [`DetectedSession`] per service with matching cookies, in
/// signature order. A browser-session cookie (no expiry) counts as
/// unexpired.
pub fn detect_sessions(cookies: &[CookieMetadata], now: DateTime<Utc>) -> Vec<DetectedSession> {
    SERVICE_SIGNATURES
        .iter()
        .filter_map(|signature| detect_session(signature, cookies, now))
        .collect()
}

/// Detect one service's session, or `None` when its cookies are absent (or
/// fewer distinct session-cookie names than the signature requires).
pub fn detect_session(
    signature: &ServiceSignature,
    cookies: &[CookieMetadata],
    now: DateTime<Utc>,
) -> Option<DetectedSession> {
    let matching: Vec<&CookieMetadata> = cookies
        .iter()
        .filter(|cookie| host_matches(signature.domains, &cookie.host))
        .filter(|cookie| match signature.session_cookies {
            SessionCookies::Named { names, .. } => name_matches(names, &cookie.name),
            SessionCookies::AnyOnHost => true,
        })
        .collect();
    let (min_distinct, confidence) = match signature.session_cookies {
        SessionCookies::Named { min_distinct, .. } => {
            (min_distinct.max(1), DetectionConfidence::SessionCookie)
        }
        SessionCookies::AnyOnHost => (1, DetectionConfidence::HostCookies),
    };
    if distinct_names(&matching) < min_distinct {
        return None;
    }

    let now_secs = now.timestamp();
    let unexpired: Vec<&CookieMetadata> = matching
        .iter()
        .copied()
        .filter(|cookie| is_unexpired(cookie.expires, now_secs))
        .collect();
    let (state, evidence) = if distinct_names(&unexpired) >= min_distinct {
        (SessionState::Active, unexpired)
    } else {
        (SessionState::Expired, matching)
    };

    let cookie_names: Vec<String> = evidence
        .iter()
        .map(|c| c.name.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let hosts: Vec<String> = evidence
        .iter()
        .map(|c| c.host.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let expires_at = evidence
        .iter()
        .filter_map(|cookie| match cookie.expires {
            CookieExpiry::AtUnixSeconds(secs) => Some(secs),
            CookieExpiry::Session => None,
        })
        .max()
        .and_then(|secs| Utc.timestamp_opt(secs, 0).single());

    Some(DetectedSession {
        service: signature.id.to_string(),
        category: signature.category,
        state,
        confidence,
        migratability: classify_migratability(&evidence),
        cookie_names,
        hosts,
        expires_at,
    })
}

/// Classify the session with the `SessionBundle` migration policy
/// ([`detect_migratability`]), handing it value-less cookies: the policy
/// looks only at hosts and cookie names.
fn classify_migratability(evidence: &[&CookieMetadata]) -> Migratability {
    let cookies: Vec<SessionCookie> = evidence
        .iter()
        .map(|cookie| SessionCookie {
            name: cookie.name.clone(),
            value: String::new(),
            domain: cookie.host.clone(),
            path: "/".to_string(),
            expires: -1.0,
            secure: true,
            http_only: true,
            same_site: "Lax".to_string(),
        })
        .collect();
    let origins: Vec<String> = evidence
        .iter()
        .map(|cookie| format!("https://{}", cookie.host.trim_start_matches('.')))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    detect_migratability(&cookies, &origins, &DeviceBoundPolicy::default()).0
}

fn distinct_names(cookies: &[&CookieMetadata]) -> usize {
    cookies.iter().map(|cookie| cookie.name.as_str()).collect::<BTreeSet<_>>().len()
}

fn is_unexpired(expires: CookieExpiry, now_secs: i64) -> bool {
    match expires {
        CookieExpiry::Session => true,
        CookieExpiry::AtUnixSeconds(secs) => secs > now_secs,
    }
}

/// Whether `host` (a cookie host key, possibly with a leading `.`) equals one
/// of `domains` or is a subdomain of one. Host names are case-insensitive.
fn host_matches(domains: &[&str], host: &str) -> bool {
    let host = host.trim_start_matches('.').to_ascii_lowercase();
    domains.iter().any(|domain| {
        let domain = domain.trim_start_matches('.');
        host == domain || host.strip_suffix(domain).is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// Whether a cookie name matches one of the patterns: exact, or by prefix
/// for a pattern ending in `*`. Cookie names are case-sensitive.
fn name_matches(patterns: &[&str], name: &str) -> bool {
    patterns.iter().any(|pattern| match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix) && name.len() > prefix.len(),
        None => name == *pattern,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).single().unwrap()
    }

    fn cookie(host: &str, name: &str, expires: CookieExpiry) -> CookieMetadata {
        CookieMetadata {
            host: host.to_string(),
            name: name.to_string(),
            expires,
        }
    }

    const NOW: i64 = 1_800_000_000;
    const FUTURE: CookieExpiry = CookieExpiry::AtUnixSeconds(NOW + 86_400);
    const PAST: CookieExpiry = CookieExpiry::AtUnixSeconds(NOW - 86_400);

    #[test]
    fn host_matching_requires_a_label_boundary() {
        assert!(host_matches(&["claude.ai"], ".claude.ai"));
        assert!(host_matches(&["claude.ai"], "CLAUDE.AI"));
        assert!(host_matches(&["google.com"], "mail.google.com"));
        assert!(!host_matches(&["claude.ai"], "notclaude.ai"));
        assert!(!host_matches(&["x.com"], "box.com"));
        assert!(!host_matches(&["mail.google.com"], ".google.com"));
    }

    #[test]
    fn name_patterns_match_exactly_or_by_prefix() {
        assert!(name_matches(&["sessionKey"], "sessionKey"));
        assert!(!name_matches(&["sessionKey"], "sessionkey"));
        assert!(name_matches(&["AUTH-*"], "AUTH-0123abcd"));
        assert!(!name_matches(&["AUTH-*"], "AUTH-"));
        assert!(!name_matches(&["AUTH-*"], "REFRESH-0123abcd"));
    }

    #[test]
    fn active_expired_and_absent_sessions_are_distinguished() {
        let cookies = vec![
            cookie(".claude.ai", "sessionKey", FUTURE),
            cookie(".chatgpt.com", "__Secure-next-auth.session-token", PAST),
            // Not a session cookie: must not make cursor appear.
            cookie(".cursor.com", "analytics_id", FUTURE),
        ];
        let sessions = detect_sessions(&cookies, at(NOW));
        let ids: Vec<&str> = sessions.iter().map(|s| s.service.as_str()).collect();
        assert_eq!(ids, vec!["claude", "chatgpt"]);
        assert_eq!(sessions[0].state, SessionState::Active);
        assert_eq!(sessions[0].expires_at, Some(at(NOW + 86_400)));
        assert_eq!(sessions[0].migratability, Migratability::Migratable);
        assert_eq!(sessions[1].state, SessionState::Expired);
    }

    #[test]
    fn browser_session_cookies_count_as_unexpired_without_an_expiry() {
        let cookies = vec![cookie("claude.ai", "sessionKey", CookieExpiry::Session)];
        let session = detect_session(&SERVICE_SIGNATURES[0], &cookies, at(NOW)).unwrap();
        assert_eq!(session.state, SessionState::Active);
        assert_eq!(session.expires_at, None);
    }

    #[test]
    fn minimum_distinct_names_is_enforced_for_google() {
        let one = vec![cookie(".google.com", "SID", FUTURE)];
        assert!(detect_sessions(&one, at(NOW)).is_empty());

        let two = vec![
            cookie(".google.com", "SID", FUTURE),
            cookie(".google.com", "__Secure-1PSID", PAST),
        ];
        let sessions = detect_sessions(&two, at(NOW));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].service, "gemini");
        // Only one of the two required names is unexpired.
        assert_eq!(sessions[0].state, SessionState::Expired);
        assert_eq!(sessions[0].migratability, Migratability::DeviceBound);
    }

    #[test]
    fn host_cookie_signatures_report_lower_confidence() {
        let cookies = vec![cookie("app.fastmail.com", "anything", FUTURE)];
        let sessions = detect_sessions(&cookies, at(NOW));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].service, "fastmail");
        assert_eq!(sessions[0].category, ServiceCategory::Webmail);
        assert_eq!(sessions[0].confidence, DetectionConfidence::HostCookies);
    }

    #[test]
    fn dbsc_marker_cookie_makes_a_session_device_bound() {
        let cookies = vec![cookie(".claude.ai", "sessionKey", FUTURE)];
        let mut session = detect_session(&SERVICE_SIGNATURES[0], &cookies, at(NOW)).unwrap();
        assert_eq!(session.migratability, Migratability::Migratable);
        let bound = vec![cookie(".proton.me", "AUTH-device_bound", FUTURE)];
        session = detect_sessions(&bound, at(NOW)).remove(0);
        assert_eq!(session.migratability, Migratability::DeviceBound);
    }
}
