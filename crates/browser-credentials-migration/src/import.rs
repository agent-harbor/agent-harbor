// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Planning and session collection for the 1:1 multi-profile personal-browser
//! import (`ah credentials import --from-browser`; Credential-Automation M20,
//! spec `specs/Browser-Session-Migration.md` § "Collector B" and
//! `specs/Credential-Minting-and-Sync.md` § "Syncing Existing Browser Profiles
//! and Batch Multi-Account Onboarding").
//!
//! The import reuses the read-only [`scan`](crate::scan) as its selection
//! input: the scan's discovered `(browser, profile, provider)` rows are the
//! pairs this module maps — **1:1, never merged into a single `default`
//! profile** — to a distinct Agent Harbor account slug and a dedicated managed
//! Agent Browser Profile.
//!
//! This module is deliberately split in two halves so each is testable on its
//! own:
//!
//! - [`plan_import`] is pure. Given a [`BrowserScanReport`](crate::scan::BrowserScanReport)
//!   and an [`ImportSelection`], it decides which detected provider sessions
//!   become [`PlannedImport`]s and which are [`SkippedImport`]s (with a human
//!   reason), and assigns each planned pair a collision-free account slug that
//!   is valid both as an Agent Harbor account name and as an Agent Browser
//!   Profile name.
//! - [`collect_session_bundle`] performs the decrypt-at-the-source step: it
//!   reads the source profile's cookies for a provider's domains, decrypts them
//!   to cleartext **on this machine** (the OS keystore key is resolved once and
//!   cached, so batching across profiles of one installation unlocks it once),
//!   and normalizes them into a portable [`SessionBundle`].
//!
//! The orchestration that creates accounts, writes the managed profiles, seals
//! the bundles into the vault and records provenance lives in the CLI
//! (`ah-cli` `credentials::import_browser`), because it touches the registry
//! and the vault.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::scan::{
    BrowserScanReport, SERVICE_SIGNATURES, ServiceCategory, SessionCookies, SessionState,
};
use crate::session::{
    DeviceBoundPolicy, Migratability, SessionBundle, SessionCookie, SessionError,
};
use crate::{
    BrowserFamily, CookieError, CookieExpiry, CookieReader, CookieValue,
    chromium::{ChromiumCookieStore, decrypt_v10_value_for_host},
    firefox::FirefoxCookieStore,
};

/// Which personal browser profiles and providers an import run should take.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportSelection {
    /// Import every discovered profile's importable provider sessions.
    pub all_profiles: bool,
    /// Import only this `(browser, profile)` pair. The browser matches a
    /// browser id (`chrome`) or display name (`Google Chrome`) case-
    /// insensitively; the profile matches a profile directory (`Default`,
    /// `Profile 1`) case-insensitively.
    pub browser_profile: Option<(String, String)>,
    /// Restrict to a single provider (a [`scan`](crate::scan) service id such
    /// as `claude` or `chatgpt`). `None` imports every AI-provider session.
    pub provider: Option<String>,
}

impl ImportSelection {
    /// Whether this selection names any source at all. A run with neither
    /// `--all-profiles` nor a `BROWSER:PROFILE` selector has nothing to do and
    /// the caller should ask for one rather than import everything by surprise.
    pub fn has_source(&self) -> bool {
        self.all_profiles || self.browser_profile.is_some()
    }
}

/// One `(browser_profile, provider)` pair selected for import, with the
/// Agent Harbor identities it maps to 1:1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedImport {
    /// Source browser id (`chrome`, `brave`, `firefox`, …).
    pub browser_id: String,
    /// Source browser display name (`Google Chrome`).
    pub browser_name: String,
    /// `chromium` or `firefox`, as the scan reports it.
    pub family: String,
    /// Source profile directory name (`Default`, `Profile 1`).
    pub profile_dir: String,
    /// Absolute path of the source profile directory.
    pub profile_path: PathBuf,
    /// The detected provider's service id (`claude`, `chatgpt`, …).
    pub service: String,
    /// The Agent Harbor account slug this pair maps to (`claude-work-2`), also
    /// used verbatim as the managed Agent Browser Profile name. Unique within
    /// a plan.
    pub slug: String,
    /// The source profile's human-chosen display name, if known.
    pub display_name: Option<String>,
    /// The source profile's signed-in email, if known.
    pub email: Option<String>,
}

/// A detected pair that was *not* planned, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedImport {
    /// Source browser display name.
    pub browser_name: String,
    /// Source profile directory name.
    pub profile_dir: String,
    /// The provider service id, or `None` when the whole profile was skipped
    /// (for example a `BROWSER:PROFILE` selector that matched no sessions).
    pub service: Option<String>,
    /// Human-readable reason the pair is not importable.
    pub reason: String,
}

/// The outcome of planning an import run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportPlan {
    /// Pairs that will be imported.
    pub planned: Vec<PlannedImport>,
    /// Pairs that were considered but skipped, with reasons.
    pub skipped: Vec<SkippedImport>,
}

/// Decide which detected provider sessions to import and assign each a slug.
///
/// Only AI-provider sessions are imported here; web-mail sessions are left for
/// the email-forwarding setup step. An `active`, `migratable` session is
/// planned; an expired one, a device-bound one (DBSC / Google / Microsoft) or
/// one whose migratability is unknown is skipped with the reason recorded, so
/// "imported" never overstates what moved.
pub fn plan_import(report: &BrowserScanReport, selection: &ImportSelection) -> ImportPlan {
    let mut plan = ImportPlan::default();
    let mut used_slugs: BTreeMap<String, usize> = BTreeMap::new();
    let mut matched_selector = false;

    for browser in &report.browsers {
        for profile in &browser.profiles {
            if !profile_selected(browser, profile, selection) {
                continue;
            }
            matched_selector = true;

            let mut any_provider_session = false;
            for session in &profile.sessions {
                if session.category != ServiceCategory::AiProvider {
                    continue;
                }
                if let Some(provider) = &selection.provider {
                    if &session.service != provider {
                        continue;
                    }
                }
                any_provider_session = true;

                let skip_reason = session_skip_reason(session.state, session.migratability);
                if let Some(reason) = skip_reason {
                    plan.skipped.push(SkippedImport {
                        browser_name: browser.name.clone(),
                        profile_dir: profile.dir.clone(),
                        service: Some(session.service.clone()),
                        reason,
                    });
                    continue;
                }

                let slug = unique_slug(
                    &session.service,
                    profile.display_name.as_deref(),
                    profile.email.as_deref(),
                    &profile.dir,
                    &mut used_slugs,
                );
                plan.planned.push(PlannedImport {
                    browser_id: browser.id.clone(),
                    browser_name: browser.name.clone(),
                    family: browser.family.clone(),
                    profile_dir: profile.dir.clone(),
                    profile_path: profile.path.clone(),
                    service: session.service.clone(),
                    slug,
                    display_name: profile.display_name.clone(),
                    email: profile.email.clone(),
                });
            }

            if !any_provider_session {
                plan.skipped.push(SkippedImport {
                    browser_name: browser.name.clone(),
                    profile_dir: profile.dir.clone(),
                    service: None,
                    reason: match &selection.provider {
                        Some(p) => format!("no {p} session in this profile"),
                        None => "no AI-provider session in this profile".to_string(),
                    },
                });
            }
        }
    }

    // A `BROWSER:PROFILE` selector that matched nothing is a user error worth
    // surfacing, not a silent empty plan.
    if let Some((browser, profile)) = &selection.browser_profile {
        if !matched_selector {
            plan.skipped.push(SkippedImport {
                browser_name: browser.clone(),
                profile_dir: profile.clone(),
                service: None,
                reason: "no such browser profile was discovered by the scan".to_string(),
            });
        }
    }

    plan
}

/// Whether `profile` of `browser` is in `selection`.
fn profile_selected(
    browser: &crate::scan::ScannedBrowser,
    profile: &crate::scan::ScannedProfile,
    selection: &ImportSelection,
) -> bool {
    if selection.all_profiles {
        return true;
    }
    match &selection.browser_profile {
        Some((want_browser, want_profile)) => {
            let browser_matches = browser.id.eq_ignore_ascii_case(want_browser)
                || browser.name.eq_ignore_ascii_case(want_browser);
            let profile_matches = profile.dir.eq_ignore_ascii_case(want_profile);
            browser_matches && profile_matches
        }
        None => false,
    }
}

/// The reason a detected session cannot be imported, or `None` when it can.
fn session_skip_reason(state: SessionState, migratability: Migratability) -> Option<String> {
    if state == SessionState::Expired {
        return Some("session cookies are expired; sign in again before importing".to_string());
    }
    match migratability {
        Migratability::Migratable => None,
        Migratability::DeviceBound => Some(
            "session is device-bound (DBSC / Google / Microsoft); it cannot be moved to \
             another executor — re-authenticate there instead"
                .to_string(),
        ),
        Migratability::Unknown => {
            Some("session migratability could not be determined; not imported".to_string())
        }
    }
}

/// Build a collision-free slug for a `(provider, profile)` pair.
///
/// The slug is `<provider>-<base>`, where `base` is the first of the profile's
/// display name, its signed-in email's local part, or its directory name that
/// yields a non-empty sanitized token. The result is lowercase alphanumerics
/// joined by single hyphens, which satisfies both the account-name rule
/// (`ah_credentials::validation::validate_account_name`) and the Agent Browser
/// Profile name pattern (`agent_browser_profiles::PROFILE_NAME_PATTERN`). A
/// repeated slug gets a `-2`, `-3`, … suffix so two profiles signed into the
/// same provider never collapse onto one account.
pub fn unique_slug(
    provider: &str,
    display_name: Option<&str>,
    email: Option<&str>,
    profile_dir: &str,
    used: &mut BTreeMap<String, usize>,
) -> String {
    let email_local = email.and_then(|e| e.split('@').next());
    let base = [display_name, email_local, Some(profile_dir)]
        .into_iter()
        .flatten()
        .map(sanitize_token)
        .find(|t| !t.is_empty())
        .unwrap_or_else(|| "profile".to_string());

    let provider = sanitize_token(provider);
    let provider = if provider.is_empty() {
        "session".to_string()
    } else {
        provider
    };
    let candidate = format!("{provider}-{base}");

    let count = used.entry(candidate.clone()).or_insert(0);
    *count += 1;
    if *count == 1 {
        candidate
    } else {
        format!("{candidate}-{count}")
    }
}

/// Lowercase a string and collapse every run of characters that is not an
/// ASCII letter or digit into a single `-`, trimming leading and trailing `-`.
fn sanitize_token(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_was_sep = true; // suppress a leading separator
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_was_sep = false;
        } else if !last_was_sep {
            out.push('-');
            last_was_sep = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// The domains Agent Harbor reads cookies from for a provider's browser
/// session, taken from the single source of truth in
/// [`SERVICE_SIGNATURES`](crate::scan::SERVICE_SIGNATURES).
pub fn provider_domains(service: &str) -> Option<&'static [&'static str]> {
    SERVICE_SIGNATURES
        .iter()
        .find(|sig| sig.id == service && sig.category == ServiceCategory::AiProvider)
        .map(|sig| sig.domains)
}

/// The provider session-cookie names, when known, used to narrow the captured
/// bundle to the cookies that actually carry the login.
fn provider_cookie_names(service: &str) -> Option<&'static [&'static str]> {
    SERVICE_SIGNATURES.iter().find(|sig| sig.id == service).and_then(|sig| {
        match sig.session_cookies {
            SessionCookies::Named { names, .. } => Some(names),
            SessionCookies::AnyOnHost => None,
        }
    })
}

/// Read and decrypt a source profile's cookies for `service`, and normalize
/// them into a portable [`SessionBundle`].
///
/// This is the decrypt-at-the-source boundary (Collector B, Path B1): cookie
/// values are decrypted to cleartext **on this machine**, because the vault
/// never stores an OS-encrypted blob. The OS keystore key is resolved once and
/// cached (`decrypt_v10_value_for_host`), so importing several profiles of one
/// installation unlocks the keystore a single time.
///
/// `local_storage` is left empty for now: Path B1's LevelDB read is a later
/// refinement, and a cookie-only bundle is still a valid, injectable session
/// for the cookie-authenticated providers.
pub fn collect_session_bundle(
    profile_path: &Path,
    family: BrowserFamily,
    service: &str,
    executor_id: &str,
    policy: &DeviceBoundPolicy,
) -> Result<SessionBundle, CollectError> {
    let domains = provider_domains(service)
        .ok_or_else(|| CollectError::UnknownProvider(service.to_string()))?;

    let cookies = read_decrypted_cookies(profile_path, family, domains)?;
    let session_cookies = to_session_cookies(&cookies, provider_cookie_names(service));
    if session_cookies.is_empty() {
        return Err(CollectError::NoCookies(service.to_string()));
    }

    let storage_state = serde_json::json!({
        "cookies": session_cookies,
        "origins": [],
    });
    let bundle =
        SessionBundle::from_storage_state(&storage_state, executor_id, Default::default(), policy)?;
    Ok(bundle)
}

/// Read a profile's cookies for `domains`, decrypting Chromium `v10` values to
/// cleartext. Firefox values are already plaintext.
fn read_decrypted_cookies(
    profile_path: &Path,
    family: BrowserFamily,
    domains: &[&str],
) -> Result<Vec<crate::Cookie>, CollectError> {
    let reader: Box<dyn CookieReader> = match family {
        BrowserFamily::Chromium => Box::new(ChromiumCookieStore::new(profile_path)),
        BrowserFamily::Firefox => Box::new(FirefoxCookieStore::new(profile_path)),
        BrowserFamily::Safari => return Err(CollectError::SafariUnsupported),
    };
    let mut cookies = reader.read_cookies(domains)?;
    for cookie in &mut cookies {
        if let CookieValue::ChromiumEncrypted { encrypted_blob, .. } = &cookie.value {
            if let Some(plaintext) =
                decrypt_v10_value_for_host(encrypted_blob, Some(&cookie.domain))
            {
                cookie.value =
                    CookieValue::Plaintext(String::from_utf8_lossy(&plaintext).into_owned());
            }
        }
    }
    Ok(cookies)
}

/// Convert decrypted [`Cookie`](crate::Cookie)s into the Playwright
/// `storageState` cookie shape, dropping any whose value could not be
/// decrypted (an OS-encrypted blob must never be sealed as if it were the
/// token) and, when the provider's session-cookie names are known, any cookie
/// that is not one of them.
fn to_session_cookies(
    cookies: &[crate::Cookie],
    known_names: Option<&[&str]>,
) -> Vec<SessionCookie> {
    cookies
        .iter()
        .filter_map(|cookie| {
            if let Some(names) = known_names {
                if !name_matches_any(&cookie.name, names) {
                    return None;
                }
            }
            let value = match &cookie.value {
                CookieValue::Plaintext(v) => v.clone(),
                // Still encrypted → we could not decrypt it; do not ship a blob.
                CookieValue::ChromiumEncrypted { .. } => return None,
            };
            let expires = match cookie.expires {
                CookieExpiry::Session => -1.0,
                CookieExpiry::AtUnixSeconds(secs) => secs as f64,
            };
            Some(SessionCookie {
                name: cookie.name.clone(),
                value,
                domain: cookie.domain.clone(),
                path: cookie.path.clone(),
                expires,
                secure: cookie.secure,
                http_only: cookie.http_only,
                same_site: match cookie.same_site {
                    crate::SameSite::Strict => "Strict".to_string(),
                    crate::SameSite::None => "None".to_string(),
                    _ => "Lax".to_string(),
                },
            })
        })
        .collect()
}

/// Whether `name` equals one of `names`, honoring a trailing `*` as a prefix
/// match (as the scan signatures do).
fn name_matches_any(name: &str, names: &[&str]) -> bool {
    names.iter().any(|pattern| match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == *pattern,
    })
}

/// Errors from [`collect_session_bundle`].
#[derive(Debug, thiserror::Error)]
pub enum CollectError {
    /// The provider id is not a known AI provider.
    #[error("unknown provider '{0}'")]
    UnknownProvider(String),
    /// No usable (decryptable, matching) cookies were found for the provider.
    #[error("no importable {0} session cookies in the source profile")]
    NoCookies(String),
    /// Safari source stores are not supported by this collector yet.
    #[error("Safari source profiles are not supported yet")]
    SafariUnsupported,
    /// Reading the source cookie store failed.
    #[error(transparent)]
    Cookie(#[from] CookieError),
    /// Normalizing the cookies into a bundle failed.
    #[error(transparent)]
    Session(#[from] SessionError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{BROWSER_SCAN_SCHEMA, DetectionConfidence, ScannedBrowser, ScannedProfile};

    fn session(
        service: &str,
        category: ServiceCategory,
        state: SessionState,
        migratability: Migratability,
    ) -> crate::scan::DetectedSession {
        crate::scan::DetectedSession {
            service: service.to_string(),
            category,
            state,
            confidence: DetectionConfidence::SessionCookie,
            cookie_names: vec!["sessionKey".to_string()],
            hosts: vec![".claude.ai".to_string()],
            expires_at: None,
            migratability,
        }
    }

    fn profile(
        dir: &str,
        display_name: Option<&str>,
        email: Option<&str>,
        sessions: Vec<crate::scan::DetectedSession>,
    ) -> ScannedProfile {
        ScannedProfile {
            dir: dir.to_string(),
            path: PathBuf::from("/fixture").join(dir),
            display_name: display_name.map(str::to_string),
            email: email.map(str::to_string),
            account_emails: email.into_iter().map(str::to_string).collect(),
            is_default: dir == "Default",
            issues: Vec::new(),
            sessions,
        }
    }

    fn report(profiles: Vec<ScannedProfile>) -> BrowserScanReport {
        BrowserScanReport {
            schema: BROWSER_SCAN_SCHEMA.to_string(),
            browser_home: None,
            browsers: vec![ScannedBrowser {
                id: "chrome".to_string(),
                name: "Google Chrome".to_string(),
                family: "chromium".to_string(),
                data_dir: PathBuf::from("/fixture"),
                issues: Vec::new(),
                profiles,
            }],
        }
    }

    #[test]
    fn two_profiles_same_provider_get_distinct_slugs() {
        let report = report(vec![
            profile(
                "Default",
                Some("Personal"),
                Some("alice@example.test"),
                vec![session(
                    "claude",
                    ServiceCategory::AiProvider,
                    SessionState::Active,
                    Migratability::Migratable,
                )],
            ),
            profile(
                "Profile 1",
                Some("Work"),
                Some("bob@example.test"),
                vec![session(
                    "claude",
                    ServiceCategory::AiProvider,
                    SessionState::Active,
                    Migratability::Migratable,
                )],
            ),
        ]);

        let plan = plan_import(
            &report,
            &ImportSelection {
                all_profiles: true,
                ..Default::default()
            },
        );
        assert_eq!(plan.planned.len(), 2, "both profiles planned");
        let slugs: Vec<&str> = plan.planned.iter().map(|p| p.slug.as_str()).collect();
        assert_eq!(slugs, vec!["claude-personal", "claude-work"]);
        // Both are valid account names and valid profile names.
        for slug in slugs {
            ah_slug_is_valid(slug);
        }
    }

    fn ah_slug_is_valid(slug: &str) {
        // account-name rule (ah_credentials::validation): alnum groups joined
        // by single `-`/`_`, starting and ending alphanumeric.
        assert!(!slug.is_empty() && slug.len() <= 64, "'{slug}' length");
        let bytes = slug.as_bytes();
        assert!(
            bytes[0].is_ascii_alphanumeric(),
            "'{slug}' starts non-alnum"
        );
        assert!(
            bytes[bytes.len() - 1].is_ascii_alphanumeric(),
            "'{slug}' ends non-alnum"
        );
        assert!(
            !slug.contains("--")
                && !slug.contains("__")
                && !slug.contains("-_")
                && !slug.contains("_-"),
            "'{slug}' has consecutive separators"
        );
        assert!(
            slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "'{slug}' has an illegal character for an account name"
        );
        // profile-name rule (agent_browser_profiles::PROFILE_NAME_PATTERN):
        // lowercase slug of `[a-z0-9-_@.]`.
        assert!(
            slug.chars().all(|c| c.is_ascii_lowercase()
                || c.is_ascii_digit()
                || matches!(c, '-' | '_' | '@' | '.')),
            "'{slug}' is not a valid profile name"
        );
    }

    #[test]
    fn colliding_bases_are_disambiguated() {
        let mut used = BTreeMap::new();
        let a = unique_slug("claude", Some("Work"), None, "Default", &mut used);
        let b = unique_slug("claude", Some("Work"), None, "Profile 1", &mut used);
        assert_eq!(a, "claude-work");
        assert_eq!(b, "claude-work-2");
    }

    #[test]
    fn device_bound_and_expired_sessions_are_skipped_with_reasons() {
        let report = report(vec![profile(
            "Default",
            Some("Personal"),
            Some("alice@example.test"),
            vec![
                session(
                    "gemini",
                    ServiceCategory::AiProvider,
                    SessionState::Active,
                    Migratability::DeviceBound,
                ),
                session(
                    "claude",
                    ServiceCategory::AiProvider,
                    SessionState::Expired,
                    Migratability::Migratable,
                ),
            ],
        )]);
        let plan = plan_import(
            &report,
            &ImportSelection {
                all_profiles: true,
                ..Default::default()
            },
        );
        assert!(plan.planned.is_empty(), "nothing importable");
        assert_eq!(plan.skipped.len(), 2);
        assert!(plan.skipped.iter().any(|s| s.reason.contains("device-bound")));
        assert!(plan.skipped.iter().any(|s| s.reason.contains("expired")));
    }

    #[test]
    fn webmail_sessions_are_not_imported() {
        let report = report(vec![profile(
            "Default",
            Some("Personal"),
            Some("alice@example.test"),
            vec![session(
                "gmail",
                ServiceCategory::Webmail,
                SessionState::Active,
                Migratability::DeviceBound,
            )],
        )]);
        let plan = plan_import(
            &report,
            &ImportSelection {
                all_profiles: true,
                ..Default::default()
            },
        );
        assert!(plan.planned.is_empty());
        // The profile is skipped as having no AI-provider session, not as a
        // device-bound provider.
        assert_eq!(plan.skipped.len(), 1);
        assert_eq!(plan.skipped[0].service, None);
    }

    #[test]
    fn browser_profile_selector_matches_one_pair() {
        let report = report(vec![
            profile(
                "Default",
                Some("Personal"),
                Some("alice@example.test"),
                vec![session(
                    "claude",
                    ServiceCategory::AiProvider,
                    SessionState::Active,
                    Migratability::Migratable,
                )],
            ),
            profile(
                "Profile 1",
                Some("Work"),
                Some("bob@example.test"),
                vec![session(
                    "claude",
                    ServiceCategory::AiProvider,
                    SessionState::Active,
                    Migratability::Migratable,
                )],
            ),
        ]);
        let selection = ImportSelection {
            browser_profile: Some(("chrome".to_string(), "Profile 1".to_string())),
            ..Default::default()
        };
        let plan = plan_import(&report, &selection);
        assert_eq!(plan.planned.len(), 1);
        assert_eq!(plan.planned[0].profile_dir, "Profile 1");
    }

    #[test]
    fn unknown_browser_profile_selector_is_reported() {
        let report = report(vec![profile(
            "Default",
            None,
            None,
            vec![session(
                "claude",
                ServiceCategory::AiProvider,
                SessionState::Active,
                Migratability::Migratable,
            )],
        )]);
        let selection = ImportSelection {
            browser_profile: Some(("firefox".to_string(), "default-release".to_string())),
            ..Default::default()
        };
        let plan = plan_import(&report, &selection);
        assert!(plan.planned.is_empty());
        assert!(plan.skipped.iter().any(|s| s.reason.contains("no such browser profile")));
    }

    #[test]
    fn provider_filter_restricts_to_one_provider() {
        let report = report(vec![profile(
            "Default",
            Some("Personal"),
            Some("alice@example.test"),
            vec![
                session(
                    "claude",
                    ServiceCategory::AiProvider,
                    SessionState::Active,
                    Migratability::Migratable,
                ),
                session(
                    "chatgpt",
                    ServiceCategory::AiProvider,
                    SessionState::Active,
                    Migratability::Migratable,
                ),
            ],
        )]);
        let selection = ImportSelection {
            all_profiles: true,
            provider: Some("chatgpt".to_string()),
            ..Default::default()
        };
        let plan = plan_import(&report, &selection);
        assert_eq!(plan.planned.len(), 1);
        assert_eq!(plan.planned[0].service, "chatgpt");
    }

    #[test]
    fn collect_session_bundle_rejects_unknown_provider() {
        let dir = std::env::temp_dir();
        let err = collect_session_bundle(
            &dir,
            BrowserFamily::Chromium,
            "gmail",
            "executor",
            &DeviceBoundPolicy::default(),
        )
        .unwrap_err();
        assert!(matches!(err, CollectError::UnknownProvider(_)));
    }

    #[test]
    fn provider_domains_are_known_for_ai_providers_only() {
        assert!(provider_domains("claude").is_some());
        assert!(provider_domains("chatgpt").is_some());
        assert!(provider_domains("gmail").is_none());
        assert!(provider_domains("nope").is_none());
    }

    #[test]
    fn sanitize_token_produces_valid_tokens() {
        assert_eq!(sanitize_token("Work — Claude #2"), "work-claude-2");
        assert_eq!(sanitize_token("alice.secondary"), "alice-secondary");
        assert_eq!(sanitize_token("  "), "");
    }
}
