// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::cloud_coding::ChatService;
use crate::login_acquisition::ImportAttempt;
use ah_browser_detect::{
    BrowserFamily as SurveyBrowserFamily, BrowserId, BrowserProfileSurvey, BrowserSurvey,
    CookieStoreScheme, ImportBlocker,
};
use ah_foreign_sqlite::{ForeignOpenOptions, PrivateSnapshot, open_foreign_sqlite};
use anyhow::{Context, Result, anyhow, bail};
use browser_credentials_migration::{
    Cookie, CookieExpiry, CookieReader, CookieValue, CookieWriter, chromium::ChromiumCookieStore,
    firefox::FirefoxCookieStore, migrate_cookies, migrate_cookies_decrypted,
};
use rookie::config::get_browser_config;
use std::cmp::Ordering;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "linux")]
pub(super) fn import_linux_session(
    service: ChatService,
    profile_path: &Path,
    survey: &BrowserSurvey,
) -> Result<ImportAttempt> {
    SessionImporter::<RookieCookieBackend>::default().import_session(service, profile_path, survey)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn import_macos_session(
    service: ChatService,
    profile_path: &Path,
    survey: &BrowserSurvey,
) -> Result<ImportAttempt> {
    SessionImporter::<RookieCookieBackend>::default().import_session(service, profile_path, survey)
}

#[derive(Default)]
struct SessionImporter<B = RookieCookieBackend> {
    backend: B,
}

impl<B> SessionImporter<B>
where
    B: CookieBackend,
{
    fn import_session(
        &self,
        service: ChatService,
        profile_path: &Path,
        survey: &BrowserSurvey,
    ) -> Result<ImportAttempt> {
        let candidates = sorted_profiles(survey);
        if candidates.is_empty() {
            return Ok(ImportAttempt {
                imported: false,
                skipped_reason: Some("no importable browser installs found".to_string()),
            });
        }

        // Electron automation uses `session.fromPath(<profile>/browsers/chromium)`,
        // not a nested `Default/` profile directory.
        let target_dir = ensure_managed_import_target(profile_path)?;
        let target_store = ChromiumCookieStore::new(&target_dir);
        let spec = session_spec(service);

        let mut skipped = Vec::new();

        for candidate in candidates {
            if !candidate.profile.import_capability.can_import {
                skipped.push(format!(
                    "{}: {}",
                    candidate.label(),
                    blocked_reason(candidate.profile.import_capability.blocked_by)
                ));
                continue;
            }

            if let Err(error) = validate_source_profile(candidate.profile) {
                skipped.push(format!(
                    "{}: refused unsafe cookie-store path ({error:#})",
                    candidate.label()
                ));
                continue;
            }

            let validation = match self.read_for_validation(candidate.profile, candidate.browser.id)
            {
                Ok(cookies) => cookies,
                Err(error) => {
                    skipped.push(format!(
                        "{}: cannot read cookie store ({error:#})",
                        candidate.label()
                    ));
                    continue;
                }
            };

            if !has_valid_session_cookie(&validation, spec) {
                skipped.push(format!(
                    "{}: no valid unexpired {} session cookies",
                    candidate.label(),
                    service
                ));
                continue;
            }

            let import_result =
                self.import_candidate(candidate.profile, candidate.browser.id, &target_store, spec);
            match import_result {
                Ok(report) if report.cookies_written > 0 => {
                    // Mirror imported cookies into Default/Cookies so both
                    // `<profile>/browsers/chromium/Cookies` and
                    // `<profile>/browsers/chromium/Default/Cookies` stay in sync.
                    let default_store = ChromiumCookieStore::new(target_dir.join("Default"));
                    let _ = migrate_cookies(&target_store, &default_store, spec.domains);
                    tighten_imported_chromium_artifacts(&target_dir)?;
                    return Ok(ImportAttempt {
                        imported: true,
                        skipped_reason: None,
                    });
                }
                Ok(report) => {
                    let reason = if report.warnings.is_empty() {
                        "no matching cookies were written".to_string()
                    } else {
                        report.warnings.join(", ")
                    };
                    skipped.push(format!("{}: {reason}", candidate.label()));
                }
                Err(error) => {
                    skipped.push(format!("{}: import failed ({error:#})", candidate.label()))
                }
            }
        }

        Ok(ImportAttempt {
            imported: false,
            skipped_reason: Some(format_skip_reasons(skipped)),
        })
    }

    fn read_for_validation(
        &self,
        profile: &BrowserProfileSurvey,
        browser_id: BrowserId,
    ) -> Result<Vec<Cookie>> {
        let domains = all_domains();
        match &profile.oscrypt {
            CookieStoreScheme::FirefoxSqlitePlaintext => {
                let store = FirefoxCookieStore::new(&profile.profile_dir);
                store.read_cookies(&domains).map_err(anyhow::Error::from).with_context(|| {
                    format!(
                        "read Firefox cookies from {}",
                        profile.cookie_store_path.display()
                    )
                })
            }
            CookieStoreScheme::ChromiumBasic => {
                let store = ChromiumCookieStore::new(&profile.profile_dir);
                store.read_cookies(&domains).map_err(anyhow::Error::from).with_context(|| {
                    format!(
                        "read Chromium cookies from {}",
                        profile.cookie_store_path.display()
                    )
                })
            }
            CookieStoreScheme::ChromiumV11 { .. } | CookieStoreScheme::ChromiumMacosKeychain => {
                self.backend
                    .read_chromium_cookies(browser_id, &profile.cookie_store_path, &domains)
                    .with_context(|| {
                        format!(
                            "read Chromium cookies from {}",
                            profile.cookie_store_path.display()
                        )
                    })
            }
            CookieStoreScheme::SafariBinaryCookies => self
                .backend
                .read_safari_cookies(&profile.cookie_store_path, &domains)
                .with_context(|| {
                    format!(
                        "read Safari cookies from {}",
                        profile.cookie_store_path.display()
                    )
                }),
        }
    }

    fn import_plaintext_cookies(
        &self,
        cookies: Vec<Cookie>,
        target: &dyn CookieWriter,
        domains: &[&str],
    ) -> Result<browser_credentials_migration::MigrationReport> {
        let filtered: Vec<Cookie> = cookies
            .into_iter()
            .filter(|cookie| cookie_matches_domains(cookie, domains))
            .collect();
        if filtered.is_empty() {
            return Ok(browser_credentials_migration::MigrationReport {
                warnings: vec!["No cookies found matching the given domains".to_string()],
                ..Default::default()
            });
        }
        let written = target.write_cookies(&filtered)?;
        let mut domains_found: Vec<String> =
            filtered.iter().map(|cookie| cookie.domain.clone()).collect();
        domains_found.sort();
        domains_found.dedup();
        Ok(browser_credentials_migration::MigrationReport {
            cookies_written: written,
            cookies_skipped: filtered.len().saturating_sub(written),
            domains_found,
            warnings: Vec::new(),
        })
    }

    fn import_candidate(
        &self,
        profile: &BrowserProfileSurvey,
        browser_id: BrowserId,
        target: &dyn CookieWriter,
        spec: SessionCookieSpec,
    ) -> Result<browser_credentials_migration::MigrationReport> {
        match &profile.oscrypt {
            CookieStoreScheme::FirefoxSqlitePlaintext => {
                let source = FirefoxCookieStore::new(&profile.profile_dir);
                migrate_cookies(&source, target, spec.domains).map_err(Into::into)
            }
            CookieStoreScheme::ChromiumBasic => {
                let source = ChromiumCookieStore::new(&profile.profile_dir);
                migrate_cookies_decrypted(&source, target, spec.domains).map_err(Into::into)
            }
            CookieStoreScheme::ChromiumV11 { .. } | CookieStoreScheme::ChromiumMacosKeychain => {
                let cookies = self
                    .backend
                    .read_chromium_cookies(browser_id, &profile.cookie_store_path, spec.domains)
                    .with_context(|| {
                        format!(
                            "decrypt Chromium cookies from {}",
                            profile.cookie_store_path.display()
                        )
                    })?;
                self.import_plaintext_cookies(cookies, target, spec.domains)
            }
            CookieStoreScheme::SafariBinaryCookies => {
                let cookies = self
                    .backend
                    .read_safari_cookies(&profile.cookie_store_path, spec.domains)
                    .with_context(|| {
                        format!(
                            "read Safari cookies from {}",
                            profile.cookie_store_path.display()
                        )
                    })?;
                self.import_plaintext_cookies(cookies, target, spec.domains)
            }
        }
    }
}

trait CookieBackend {
    fn read_chromium_cookies(
        &self,
        browser_id: BrowserId,
        cookie_store_path: &Path,
        domains: &[&str],
    ) -> Result<Vec<Cookie>>;

    fn read_safari_cookies(
        &self,
        cookie_store_path: &Path,
        domains: &[&str],
    ) -> Result<Vec<Cookie>>;
}

#[derive(Default)]
struct RookieCookieBackend;

impl CookieBackend for RookieCookieBackend {
    fn read_chromium_cookies(
        &self,
        browser_id: BrowserId,
        cookie_store_path: &Path,
        domains: &[&str],
    ) -> Result<Vec<Cookie>> {
        // On macOS (or when v10 decryption is available), prefer direct SQLite +
        // decrypt_v10_value_for_host so Chromium DB v24 32-byte SHA256(host_key)
        // domain-binding prefixes and subdomain cookies are handled cleanly.
        if let Some(parent) = cookie_store_path.parent() {
            let profile_dir = if parent.file_name().is_some_and(|n| n == "Network") {
                parent.parent().unwrap_or(parent)
            } else {
                parent
            };
            let store = ChromiumCookieStore::new(profile_dir);
            if let Ok(mut raw_cookies) = store.read_cookies(domains) {
                let mut decrypted_any = false;
                let mut all_ok = true;
                for cookie in &mut raw_cookies {
                    match &cookie.value {
                        CookieValue::Plaintext(_) => {
                            decrypted_any = true;
                        }
                        CookieValue::ChromiumEncrypted { encrypted_blob, .. } => {
                            if let Some(plaintext) =
                                browser_credentials_migration::chromium::decrypt_v10_value_for_host(
                                    encrypted_blob,
                                    Some(&cookie.domain),
                                )
                            {
                                cookie.value = CookieValue::Plaintext(
                                    String::from_utf8_lossy(&plaintext).into_owned(),
                                );
                                decrypted_any = true;
                            } else {
                                all_ok = false;
                            }
                        }
                    }
                }
                if decrypted_any && all_ok {
                    return Ok(raw_cookies);
                }
            }
        }

        // `rookie` opens the store itself (`file:…?mode=ro&immutable=1`, with
        // none of the untrusted-database settings) and cannot be handed a
        // hardened connection. It therefore reads a private copy that has
        // passed the hardened open and `quick_check`, and whose `cookies`
        // table can be read under `trusted_schema = OFF`; a writer of the
        // original cannot swap the file between that validation and rookie's
        // read. The copy is deleted when `snapshot` drops.
        // The copy and rookie's read both parse the store, so in a process that
        // must not parse a foreign file (the daemon, SDS3) they run in the
        // foreign-database helper (`ah_foreign_helper`).
        let rookie_name = rookie_name_for_browser(browser_id);
        ah_foreign_helper::run_or_inline(
            ROOKIE_CHROMIUM_READ_OPERATION,
            (
                rookie_name.to_owned(),
                cookie_store_path.to_path_buf(),
                domains.iter().map(|domain| (*domain).to_string()).collect::<Vec<_>>(),
            ),
            |(rookie_name, path, domains): (String, std::path::PathBuf, Vec<String>)| {
                rookie_chromium_read_in_process(&rookie_name, &path, domains)
            },
        )
    }

    fn read_safari_cookies(
        &self,
        cookie_store_path: &Path,
        domains: &[&str],
    ) -> Result<Vec<Cookie>> {
        #[cfg(target_os = "macos")]
        {
            let cookies = rookie::safari_based(
                cookie_store_path.to_path_buf(),
                Some(domains.iter().map(|domain| (*domain).to_string()).collect()),
            )
            .map_err(|error| anyhow::anyhow!("{error}"))
            .with_context(|| {
                format!(
                    "rookie Safari read failed at {}",
                    cookie_store_path.display()
                )
            })?;
            Ok(cookies.into_iter().map(convert_rookie_cookie).collect())
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = (cookie_store_path, domains);
            Err(anyhow::anyhow!("Safari cookie import requires macOS"))
        }
    }
}

fn rookie_name_for_browser(browser_id: BrowserId) -> &'static str {
    match browser_id {
        BrowserId::Chrome => "chrome",
        BrowserId::Chromium => "chromium",
        BrowserId::Edge => "edge",
        BrowserId::Brave => "brave",
        BrowserId::Firefox | BrowserId::Safari => {
            unreachable!("Firefox cookie stores do not use the Chromium v11 backend")
        }
    }
}

fn convert_rookie_cookie(cookie: rookie::common::enums::Cookie) -> Cookie {
    Cookie {
        domain: cookie.domain,
        name: cookie.name,
        path: cookie.path,
        value: CookieValue::Plaintext(cookie.value),
        expires: match cookie.expires {
            Some(expires) => CookieExpiry::AtUnixSeconds(expires as i64),
            None => CookieExpiry::Session,
        },
        secure: cookie.secure,
        http_only: cookie.http_only,
        same_site: match cookie.same_site {
            0 => browser_credentials_migration::SameSite::None,
            1 => browser_credentials_migration::SameSite::Lax,
            2 => browser_credentials_migration::SameSite::Strict,
            _ => browser_credentials_migration::SameSite::Unspecified,
        },
        created: 0,
        last_accessed: 0,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SessionCookieSpec {
    domains: &'static [&'static str],
    host_keys: &'static [&'static str],
    names: &'static [&'static str],
    min_matches: usize,
}

pub(crate) fn session_spec(service: ChatService) -> SessionCookieSpec {
    match service {
        ChatService::ChatGpt => SessionCookieSpec {
            domains: &[".chatgpt.com", ".openai.com"],
            host_keys: &[".chatgpt.com", "chatgpt.com", ".openai.com", "openai.com"],
            names: &[
                "__Secure-next-auth.session-token",
                "__Secure-next-auth.session-token.0",
                "__Secure-next-auth.session-token.1",
            ],
            min_matches: 1,
        },
        ChatService::Claude => SessionCookieSpec {
            domains: &[".claude.ai"],
            host_keys: &[".claude.ai", "claude.ai"],
            names: &[
                "sessionKey",
                "__Secure-next-auth.session-token",
                "lastActiveOrg",
            ],
            min_matches: 1,
        },
        ChatService::Gemini => SessionCookieSpec {
            domains: &[".google.com"],
            host_keys: &[".google.com", "google.com"],
            names: &["SID", "HSID", "SSID", "APISID", "SAPISID"],
            min_matches: 2,
        },
        ChatService::Grok => SessionCookieSpec {
            domains: &[".x.com", ".twitter.com", ".grok.com"],
            host_keys: &[
                ".x.com",
                "x.com",
                ".twitter.com",
                "twitter.com",
                ".grok.com",
                "grok.com",
            ],
            names: &["auth_token", "ct0", "sso", "sso-rw"],
            min_matches: 1,
        },
    }
}

pub(crate) fn expected_session_domains(service: ChatService) -> &'static [&'static str] {
    session_spec(service).domains
}

fn all_domains() -> Vec<&'static str> {
    let mut domains = Vec::new();
    for service in [
        ChatService::ChatGpt,
        ChatService::Claude,
        ChatService::Gemini,
        ChatService::Grok,
    ] {
        domains.extend_from_slice(session_spec(service).domains);
    }
    domains
}

pub(crate) fn has_valid_session_cookie(cookies: &[Cookie], spec: SessionCookieSpec) -> bool {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    let mut matched = Vec::new();

    for cookie in cookies {
        if !spec.host_keys.contains(&cookie.domain.as_str())
            || !spec.names.contains(&cookie.name.as_str())
        {
            continue;
        }
        let unexpired = match cookie.expires {
            CookieExpiry::Session => true,
            CookieExpiry::AtUnixSeconds(expires) => expires > now,
        };
        if unexpired {
            matched.push(cookie.name.as_str());
        }
    }

    matched.sort_unstable();
    matched.dedup();
    matched.len() >= spec.min_matches
}

fn cookie_matches_domains(cookie: &Cookie, domains: &[&str]) -> bool {
    domains.iter().any(|domain| {
        let host = domain.strip_prefix('.').unwrap_or(domain);
        cookie.domain == *domain
            || cookie.domain == host
            || cookie.domain.strip_prefix('.') == Some(host)
            || cookie.domain.ends_with(&format!(".{host}"))
    })
}

fn blocked_reason(blocker: Option<ImportBlocker>) -> &'static str {
    match blocker {
        Some(ImportBlocker::KeyringUnavailable) => {
            "keyring unavailable; falling back to interactive login"
        }
        Some(ImportBlocker::V11WithoutSecret) => {
            "keyring secret unavailable; falling back to interactive login"
        }
        Some(ImportBlocker::FullDiskAccessRequired) => {
            "full disk access required; falling back to interactive login"
        }
        None => "browser survey marked this profile as non-importable",
    }
}

fn ensure_managed_import_target(profile_dir: &Path) -> Result<std::path::PathBuf> {
    let managed_root = ensure_private_directory_root(profile_dir, "managed profile directory")?;
    let browsers_dir = ensure_private_directory_child(&managed_root, "browsers")?;
    let chromium_dir = ensure_private_directory_child(&browsers_dir, "chromium")?;
    let _default_dir = ensure_private_directory_child(&chromium_dir, "Default")?;
    Ok(chromium_dir)
}

fn validate_source_profile(profile: &BrowserProfileSurvey) -> Result<()> {
    let profile_root = ensure_directory_root(&profile.profile_dir, "browser profile directory")?;
    let cookie_store_metadata = std::fs::symlink_metadata(&profile.cookie_store_path)
        .with_context(|| {
            format!(
                "failed to inspect cookie store {}",
                profile.cookie_store_path.display()
            )
        })?;
    if cookie_store_metadata.file_type().is_symlink() {
        bail!(
            "cookie store path must not resolve through a symbolic link: {}",
            profile.cookie_store_path.display()
        );
    }
    if !cookie_store_metadata.is_file() {
        bail!(
            "cookie store path must be a regular file inside the browser profile: {}",
            profile.cookie_store_path.display()
        );
    }
    let real_cookie_store =
        std::fs::canonicalize(&profile.cookie_store_path).with_context(|| {
            format!(
                "failed to canonicalize cookie store {}",
                profile.cookie_store_path.display()
            )
        })?;
    ensure_path_within(
        &profile_root,
        &real_cookie_store,
        "cookie store path",
        "browser profile directory",
    )?;
    validate_cookie_store_format(&profile.cookie_store_path, &profile.oscrypt)
}

fn validate_cookie_store_format(path: &Path, scheme: &CookieStoreScheme) -> Result<()> {
    match scheme {
        CookieStoreScheme::ChromiumBasic
        | CookieStoreScheme::ChromiumV11 { .. }
        | CookieStoreScheme::ChromiumMacosKeychain => {
            validate_sqlite_cookie_store(path, "cookies", "Chromium")
        }
        CookieStoreScheme::FirefoxSqlitePlaintext => {
            validate_sqlite_cookie_store(path, "moz_cookies", "Firefox")
        }
        CookieStoreScheme::SafariBinaryCookies => validate_safari_cookie_store(path),
    }
}

/// The `ah foreign-helper` operation of the rookie fallback in
/// `RookieCookieBackend::read_chromium_cookies`.
pub(crate) const ROOKIE_CHROMIUM_READ_OPERATION: &str = "rookie-chromium-read";

/// The `ah foreign-helper` operation of [`validate_sqlite_cookie_store`].
pub(crate) const VALIDATE_COOKIE_STORE_OPERATION: &str = "validate-cookie-store";

/// The rookie fallback in this process: what the helper runs.
///
/// `rookie` opens the store itself (`file:…?mode=ro&immutable=1`, with none of
/// the untrusted-database settings) and cannot be handed a hardened
/// connection. It therefore reads a private copy that has passed the hardened
/// open and `quick_check`, and whose `cookies` table can be read under
/// `trusted_schema = OFF`; a writer of the original cannot swap the file
/// between that validation and rookie's read. The copy is deleted when
/// `snapshot` drops.
pub(crate) fn rookie_chromium_read_in_process(
    rookie_name: &str,
    cookie_store_path: &Path,
    domains: Vec<String>,
) -> Result<Vec<Cookie>> {
    let snapshot =
        PrivateSnapshot::validated_copy(cookie_store_path, "cookies").with_context(|| {
            format!(
                "validate Chromium cookie store {} before decryption",
                cookie_store_path.display()
            )
        })?;
    let config = get_browser_config(rookie_name);
    let cookies = rookie::chromium_based(config, snapshot.path().to_path_buf(), Some(domains))
        .map_err(|error| anyhow::anyhow!("{error}"))
        .with_context(|| {
            format!(
                "rookie read failed for {rookie_name} at {}",
                cookie_store_path.display()
            )
        })?;
    Ok(cookies.into_iter().map(convert_rookie_cookie).collect())
}

/// Check that `path` is a well-formed SQLite cookie store with `table_name`.
/// In a process that must not parse a foreign file the check runs in the
/// foreign-database helper ([`VALIDATE_COOKIE_STORE_OPERATION`]).
fn validate_sqlite_cookie_store(path: &Path, table_name: &str, label: &str) -> Result<()> {
    ah_foreign_helper::run_or_inline(
        VALIDATE_COOKIE_STORE_OPERATION,
        (path.to_path_buf(), table_name.to_owned(), label.to_owned()),
        |(path, table_name, label): (std::path::PathBuf, String, String)| {
            validate_sqlite_cookie_store_in_process(&path, &table_name, &label)
        },
    )
}

/// [`validate_sqlite_cookie_store`] in this process: what the helper runs.
pub(crate) fn validate_sqlite_cookie_store_in_process(
    path: &Path,
    table_name: &str,
    label: &str,
) -> Result<()> {
    // A browser's store is a foreign file: open it with the untrusted-database
    // hardening, whose `quick_check` rejects a malformed file before the
    // importer reads anything from it (see `ah-foreign-sqlite`). The check
    // creates and writes no file in the source profile: a plain read-only
    // open of a WAL-mode store would create its missing `-wal`/`-shm` files
    // and write the WAL index into an existing `-shm`
    // (<https://www.sqlite.org/wal.html#readonly>).
    let connection = open_foreign_sqlite(path, ForeignOpenOptions::new().without_side_files())
        .with_context(|| format!("failed to open {label} cookie store {}", path.display()))?;
    let exists: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table_name],
            |row| row.get(0),
        )
        .with_context(|| format!("failed to inspect {label} cookie store {}", path.display()))?;
    if exists == 0 {
        bail!(
            "{label} cookie store is missing the expected {table_name} table: {}",
            path.display()
        );
    }
    Ok(())
}

fn validate_safari_cookie_store(path: &Path) -> Result<()> {
    let mut header = [0u8; 4];
    let mut file = std::fs::File::open(path)
        .with_context(|| format!("failed to open Safari cookie store {}", path.display()))?;
    file.read_exact(&mut header)
        .with_context(|| format!("failed to read Safari cookie store {}", path.display()))?;
    if !matches!(&header, b"cook" | b"COOK") {
        bail!(
            "Safari cookie store has an unexpected header and will not be imported: {}",
            path.display()
        );
    }
    Ok(())
}

fn ensure_private_directory_root(path: &Path, label: &str) -> Result<std::path::PathBuf> {
    let real_path = ensure_directory_root(path, label)?;
    tighten_private_directory_permissions(&real_path)?;
    Ok(real_path)
}

fn ensure_directory_root(path: &Path, label: &str) -> Result<std::path::PathBuf> {
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("failed to inspect {label} {}", path.display()))?;
    if metadata.file_type().is_symlink() {
        bail!(
            "{label} must not resolve through a symbolic link: {}",
            path.display()
        );
    }
    if !metadata.is_dir() {
        bail!("{label} must be a directory: {}", path.display());
    }
    std::fs::canonicalize(path)
        .with_context(|| format!("failed to canonicalize {}", path.display()))
}

fn ensure_private_directory_child(
    parent_dir: &Path,
    child_name: &str,
) -> Result<std::path::PathBuf> {
    let child_path = parent_dir.join(child_name);
    if child_path.exists() {
        let metadata = std::fs::symlink_metadata(&child_path)
            .with_context(|| format!("failed to inspect {}", child_path.display()))?;
        if metadata.file_type().is_symlink() {
            bail!("{child_name} directory must not resolve through a symbolic link");
        }
        if !metadata.is_dir() {
            bail!("{child_name} path must be a directory inside the managed profile");
        }
    } else {
        std::fs::create_dir(&child_path)
            .with_context(|| format!("failed to create {}", child_path.display()))?;
    }
    tighten_private_directory_permissions(&child_path)?;

    let real_child = std::fs::canonicalize(&child_path)
        .with_context(|| format!("failed to canonicalize {}", child_path.display()))?;
    ensure_path_within(
        parent_dir,
        &real_child,
        &format!("{child_name} directory"),
        "managed profile directory",
    )?;
    Ok(real_child)
}

fn ensure_path_within(
    base_dir: &Path,
    candidate_path: &Path,
    candidate_label: &str,
    base_label: &str,
) -> Result<()> {
    let relative = candidate_path
        .strip_prefix(base_dir)
        .map_err(|_| anyhow!("{candidate_label} must stay inside the {base_label}"))?;
    if relative
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        bail!("{candidate_label} must stay inside the {base_label}");
    }
    Ok(())
}

#[cfg(unix)]
fn tighten_private_directory_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(path)
        .with_context(|| format!("failed to inspect private directory {}", path.display()))?;
    if !metadata.is_dir() {
        bail!(
            "private directory path must be a directory: {}",
            path.display()
        );
    }

    let mut permissions = metadata.permissions();
    permissions.set_mode(0o700);
    std::fs::set_permissions(path, permissions).with_context(|| {
        format!(
            "failed to restrict managed browser directory permissions for {}",
            path.display()
        )
    })?;
    Ok(())
}

#[cfg(not(unix))]
fn tighten_private_directory_permissions(path: &Path) -> Result<()> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("failed to inspect private directory {}", path.display()))?;
    if !metadata.is_dir() {
        bail!(
            "private directory path must be a directory: {}",
            path.display()
        );
    }
    Ok(())
}

fn tighten_imported_chromium_artifacts(target_dir: &Path) -> Result<()> {
    tighten_private_file_if_present(target_dir, &PathBuf::from("Local State"))?;
    tighten_private_file_if_present(target_dir, &PathBuf::from("Default/Preferences"))?;
    tighten_private_file_if_present(target_dir, &PathBuf::from("Default/Cookies"))?;
    tighten_private_file_if_present(target_dir, &PathBuf::from("Default/Network/Cookies"))?;
    Ok(())
}

fn tighten_private_file_if_present(base_dir: &Path, relative_path: &Path) -> Result<()> {
    let candidate = base_dir.join(relative_path);
    if !candidate.exists() {
        return Ok(());
    }

    let metadata = std::fs::symlink_metadata(&candidate)
        .with_context(|| format!("failed to inspect imported file {}", candidate.display()))?;
    if metadata.file_type().is_symlink() {
        bail!(
            "imported browser file must not resolve through a symbolic link: {}",
            candidate.display()
        );
    }
    if !metadata.is_file() {
        bail!(
            "imported browser file must be a regular file inside the managed profile: {}",
            candidate.display()
        );
    }

    let real_candidate = std::fs::canonicalize(&candidate)
        .with_context(|| format!("failed to canonicalize {}", candidate.display()))?;
    ensure_path_within(
        base_dir,
        &real_candidate,
        "imported browser file",
        "managed profile directory",
    )?;
    tighten_private_file_permissions(&real_candidate)
}

#[cfg(unix)]
fn tighten_private_file_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(path)
        .with_context(|| format!("failed to inspect private file {}", path.display()))?;
    if !metadata.is_file() {
        bail!(
            "private file path must be a regular file: {}",
            path.display()
        );
    }

    let mut permissions = metadata.permissions();
    permissions.set_mode(0o600);
    std::fs::set_permissions(path, permissions)
        .with_context(|| format!("failed to restrict file permissions for {}", path.display()))?;
    Ok(())
}

#[cfg(not(unix))]
fn tighten_private_file_permissions(path: &Path) -> Result<()> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("failed to inspect private file {}", path.display()))?;
    if !metadata.is_file() {
        bail!(
            "private file path must be a regular file: {}",
            path.display()
        );
    }
    Ok(())
}

fn format_skip_reasons(reasons: Vec<String>) -> String {
    if reasons.is_empty() {
        "browser-session import skipped".to_string()
    } else {
        format!("browser-session import skipped: {}", reasons.join("; "))
    }
}

struct CandidateProfile<'a> {
    browser: &'a ah_browser_detect::BrowserSurveyEntry,
    profile: &'a BrowserProfileSurvey,
}

impl CandidateProfile<'_> {
    fn label(&self) -> String {
        format!(
            "{}/{}",
            self.browser.display_name, self.profile.profile_name
        )
    }
}

fn sorted_profiles(survey: &BrowserSurvey) -> Vec<CandidateProfile<'_>> {
    let mut profiles: Vec<_> = survey
        .browsers
        .iter()
        .flat_map(|browser| {
            browser
                .profiles
                .iter()
                .map(move |profile| CandidateProfile { browser, profile })
        })
        .collect();
    profiles.sort_by(|left, right| {
        match right.browser.is_default.cmp(&left.browser.is_default) {
            Ordering::Equal => {}
            ordering => return ordering,
        }
        match browser_family_rank(left.browser.family)
            .cmp(&browser_family_rank(right.browser.family))
        {
            Ordering::Equal => {}
            ordering => return ordering,
        }
        match left.browser.display_name.cmp(&right.browser.display_name) {
            Ordering::Equal => {}
            ordering => return ordering,
        }
        left.profile.profile_name.cmp(&right.profile.profile_name)
    });
    profiles
}

fn browser_family_rank(family: SurveyBrowserFamily) -> u8 {
    match family {
        SurveyBrowserFamily::Chromium => 0,
        SurveyBrowserFamily::Firefox => 1,
        SurveyBrowserFamily::Safari => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_browser_detect::{BrowserSurveyEntry, ImportCapability};
    use anyhow::anyhow;
    use rusqlite::{Connection, params};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[derive(Default)]
    struct MockBackend {
        cookies: std::collections::HashMap<PathBuf, Vec<Cookie>>,
        failures: std::collections::HashMap<PathBuf, String>,
    }

    impl MockBackend {
        fn with_cookies(mut self, path: PathBuf, cookies: Vec<Cookie>) -> Self {
            self.cookies.insert(path, cookies);
            self
        }

        fn with_failure(mut self, path: PathBuf, error: &str) -> Self {
            self.failures.insert(path, error.to_string());
            self
        }
    }

    impl CookieBackend for MockBackend {
        fn read_chromium_cookies(
            &self,
            _browser_id: BrowserId,
            cookie_store_path: &Path,
            _domains: &[&str],
        ) -> Result<Vec<Cookie>> {
            if let Some(error) = self.failures.get(cookie_store_path) {
                return Err(anyhow!(error.clone()));
            }
            self.cookies
                .get(cookie_store_path)
                .cloned()
                .ok_or_else(|| anyhow!("missing mock cookie payload"))
        }

        fn read_safari_cookies(
            &self,
            cookie_store_path: &Path,
            _domains: &[&str],
        ) -> Result<Vec<Cookie>> {
            if let Some(error) = self.failures.get(cookie_store_path) {
                return Err(anyhow!(error.clone()));
            }
            self.cookies
                .get(cookie_store_path)
                .cloned()
                .ok_or_else(|| anyhow!("missing mock cookie payload"))
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn valid_session_check_rejects_expired_cookies() {
        let spec = session_spec(ChatService::ChatGpt);
        assert!(!has_valid_session_cookie(
            &[Cookie {
                domain: ".chatgpt.com".to_string(),
                name: "__Secure-next-auth.session-token".to_string(),
                path: "/".to_string(),
                value: CookieValue::Plaintext("token".to_string()),
                expires: CookieExpiry::AtUnixSeconds(1),
                secure: true,
                http_only: true,
                same_site: browser_credentials_migration::SameSite::Lax,
                created: 0,
                last_accessed: 0,
            }],
            spec
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn importer_uses_mock_backend_for_v11_candidates() {
        let fixture = ImportFixture::new();
        let v11_path = fixture.create_chromium_profile(
            "Profile 1",
            CookieStoreScheme::ChromiumV11 {
                keyring: Some(ah_browser_detect::LinuxKeyringBackend::GnomeLibsecret),
            },
            &[],
        );
        let survey = fixture.survey_for_profile(
            BrowserId::Chrome,
            SurveyBrowserFamily::Chromium,
            "Google Chrome",
            false,
            "Profile 1",
            fixture.profile_dir("Profile 1"),
            v11_path.clone(),
            CookieStoreScheme::ChromiumV11 {
                keyring: Some(ah_browser_detect::LinuxKeyringBackend::GnomeLibsecret),
            },
            ImportCapability {
                can_import: true,
                blocked_by: None,
            },
        );
        let backend = MockBackend::default().with_cookies(
            v11_path,
            vec![Cookie {
                domain: ".claude.ai".to_string(),
                name: "sessionKey".to_string(),
                path: "/".to_string(),
                value: CookieValue::Plaintext("value".to_string()),
                expires: CookieExpiry::Session,
                secure: true,
                http_only: true,
                same_site: browser_credentials_migration::SameSite::Lax,
                created: 0,
                last_accessed: 0,
            }],
        );

        let importer = SessionImporter { backend };
        let result = importer
            .import_session(ChatService::Claude, fixture.target_root.path(), &survey)
            .expect("import result");

        assert!(result.imported);
        let target =
            ChromiumCookieStore::new(fixture.target_root.path().join("browsers").join("chromium"));
        let cookies = target.read_cookies(&[".claude.ai"]).expect("read target cookies");
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].name, "sessionKey");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn importer_uses_mock_backend_for_macos_keychain_candidates() {
        let fixture = ImportFixture::new();
        let macos_path = fixture.create_chromium_profile(
            "Default",
            CookieStoreScheme::ChromiumMacosKeychain,
            &[],
        );
        let survey = fixture.survey_for_profile(
            BrowserId::Chrome,
            SurveyBrowserFamily::Chromium,
            "Google Chrome",
            true,
            "Default",
            fixture.profile_dir("Default"),
            macos_path.clone(),
            CookieStoreScheme::ChromiumMacosKeychain,
            ImportCapability {
                can_import: true,
                blocked_by: None,
            },
        );
        let backend = MockBackend::default().with_cookies(
            macos_path,
            vec![Cookie {
                domain: ".chatgpt.com".to_string(),
                name: "__Secure-next-auth.session-token".to_string(),
                path: "/".to_string(),
                value: CookieValue::Plaintext("chatgpt-session".to_string()),
                expires: CookieExpiry::Session,
                secure: true,
                http_only: true,
                same_site: browser_credentials_migration::SameSite::Lax,
                created: 0,
                last_accessed: 0,
            }],
        );

        let importer = SessionImporter { backend };
        let result = importer
            .import_session(ChatService::ChatGpt, fixture.target_root.path(), &survey)
            .expect("import result");

        assert!(result.imported);
        let chromium_root = fixture.target_root.path().join("browsers").join("chromium");
        let cookie_db = find_imported_cookie_store(&chromium_root).expect("imported cookie db");
        let cookie_names =
            read_chromium_cookie_names(&cookie_db, ".chatgpt.com").expect("read target cookies");
        assert_eq!(cookie_names, vec!["__Secure-next-auth.session-token"]);

        #[cfg(unix)]
        {
            let mode =
                std::fs::metadata(&cookie_db).expect("cookie db metadata").permissions().mode()
                    & 0o777;
            assert_eq!(mode, 0o600, "expected mode 0600, got 0o{mode:o}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn importer_fails_closed_when_v11_backend_cannot_read_store() {
        let fixture = ImportFixture::new();
        let v11_path = fixture.create_chromium_profile(
            "Profile 1",
            CookieStoreScheme::ChromiumV11 {
                keyring: Some(ah_browser_detect::LinuxKeyringBackend::Kwallet),
            },
            &[],
        );
        let survey = fixture.survey_for_profile(
            BrowserId::Chromium,
            SurveyBrowserFamily::Chromium,
            "Chromium",
            true,
            "Profile 1",
            fixture.profile_dir("Profile 1"),
            v11_path.clone(),
            CookieStoreScheme::ChromiumV11 {
                keyring: Some(ah_browser_detect::LinuxKeyringBackend::Kwallet),
            },
            ImportCapability {
                can_import: true,
                blocked_by: None,
            },
        );
        let backend = MockBackend::default().with_failure(v11_path, "locked keyring");

        let importer = SessionImporter { backend };
        let result = importer
            .import_session(ChatService::Gemini, fixture.target_root.path(), &survey)
            .expect("import result");

        assert!(!result.imported);
        assert!(
            result
                .skipped_reason
                .as_deref()
                .is_some_and(|message| message.contains("locked keyring"))
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn importer_rejects_incomplete_gemini_session_cookie_set() {
        let fixture = ImportFixture::new();
        let v11_path = fixture.create_chromium_profile(
            "Profile 1",
            CookieStoreScheme::ChromiumV11 {
                keyring: Some(ah_browser_detect::LinuxKeyringBackend::GnomeLibsecret),
            },
            &[],
        );
        let survey = fixture.survey_for_profile(
            BrowserId::Chrome,
            SurveyBrowserFamily::Chromium,
            "Google Chrome",
            true,
            "Profile 1",
            fixture.profile_dir("Profile 1"),
            v11_path.clone(),
            CookieStoreScheme::ChromiumV11 {
                keyring: Some(ah_browser_detect::LinuxKeyringBackend::GnomeLibsecret),
            },
            ImportCapability {
                can_import: true,
                blocked_by: None,
            },
        );
        let backend = MockBackend::default().with_cookies(
            v11_path,
            vec![Cookie {
                domain: ".google.com".to_string(),
                name: "SID".to_string(),
                path: "/".to_string(),
                value: CookieValue::Plaintext("value".to_string()),
                expires: CookieExpiry::Session,
                secure: true,
                http_only: true,
                same_site: browser_credentials_migration::SameSite::Lax,
                created: 0,
                last_accessed: 0,
            }],
        );

        let importer = SessionImporter { backend };
        let result = importer
            .import_session(ChatService::Gemini, fixture.target_root.path(), &survey)
            .expect("import result");

        assert!(!result.imported);
        assert!(
            result.skipped_reason.as_deref().is_some_and(
                |message| message.contains("no valid unexpired gemini session cookies")
            )
        );

        let chromium_root = fixture.target_root.path().join("browsers").join("chromium");
        let cookie_names = find_imported_cookie_store(&chromium_root)
            .map(|cookie_db| read_chromium_cookie_names(&cookie_db, ".google.com"))
            .transpose()
            .expect("read target cookies after rejected import")
            .unwrap_or_default();
        assert!(
            cookie_names.is_empty(),
            "fail-closed import should not write partial Gemini cookies"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn importer_continues_to_later_candidate_after_read_failure() {
        let fixture = ImportFixture::new();
        let blocked_path = fixture.create_chromium_profile(
            "Default",
            CookieStoreScheme::ChromiumV11 {
                keyring: Some(ah_browser_detect::LinuxKeyringBackend::Kwallet),
            },
            &[],
        );
        let fallback_path = fixture.create_chromium_profile(
            "Profile 1",
            CookieStoreScheme::ChromiumV11 {
                keyring: Some(ah_browser_detect::LinuxKeyringBackend::GnomeLibsecret),
            },
            &[],
        );
        let survey = BrowserSurvey {
            browsers: vec![BrowserSurveyEntry {
                id: BrowserId::Chromium,
                family: SurveyBrowserFamily::Chromium,
                display_name: "Chromium".to_string(),
                binary_path: fixture.temp.path().join("bin/chromium"),
                version: "1".to_string(),
                is_default: true,
                profiles: vec![
                    BrowserProfileSurvey {
                        profile_name: "Default".to_string(),
                        profile_dir: fixture.profile_dir("Default"),
                        cookie_store_path: blocked_path.clone(),
                        oscrypt: CookieStoreScheme::ChromiumV11 {
                            keyring: Some(ah_browser_detect::LinuxKeyringBackend::Kwallet),
                        },
                        import_capability: ImportCapability {
                            can_import: true,
                            blocked_by: None,
                        },
                    },
                    BrowserProfileSurvey {
                        profile_name: "Profile 1".to_string(),
                        profile_dir: fixture.profile_dir("Profile 1"),
                        cookie_store_path: fallback_path.clone(),
                        oscrypt: CookieStoreScheme::ChromiumV11 {
                            keyring: Some(ah_browser_detect::LinuxKeyringBackend::GnomeLibsecret),
                        },
                        import_capability: ImportCapability {
                            can_import: true,
                            blocked_by: None,
                        },
                    },
                ],
            }],
        };
        let backend = MockBackend::default()
            .with_failure(blocked_path, "locked keyring")
            .with_cookies(
                fallback_path,
                vec![Cookie {
                    domain: ".claude.ai".to_string(),
                    name: "sessionKey".to_string(),
                    path: "/".to_string(),
                    value: CookieValue::Plaintext("fallback-session".to_string()),
                    expires: CookieExpiry::Session,
                    secure: true,
                    http_only: true,
                    same_site: browser_credentials_migration::SameSite::Lax,
                    created: 0,
                    last_accessed: 0,
                }],
            );

        let importer = SessionImporter { backend };
        let result = importer
            .import_session(ChatService::Claude, fixture.target_root.path(), &survey)
            .expect("import result");

        assert!(
            result.imported,
            "best-effort import should continue past unreadable candidates"
        );
        let target =
            ChromiumCookieStore::new(fixture.target_root.path().join("browsers").join("chromium"));
        let cookies = target.read_cookies(&[".claude.ai"]).expect("read target cookies");
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].name, "sessionKey");
        match &cookies[0].value {
            CookieValue::Plaintext(value) => assert_eq!(value, "fallback-session"),
            other => panic!("expected plaintext cookie, got {}", other.summary()),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn importer_fails_closed_when_safari_requires_full_disk_access() {
        let fixture = ImportFixture::new();
        let safari_path = fixture.source_root.join("safari/Cookies.binarycookies");
        std::fs::create_dir_all(safari_path.parent().expect("safari parent"))
            .expect("mkdir safari");
        std::fs::write(&safari_path, b"COOK").expect("safari fixture");

        let survey = fixture.survey_for_profile(
            BrowserId::Safari,
            SurveyBrowserFamily::Safari,
            "Safari",
            true,
            "Default",
            fixture.source_root.join("safari"),
            safari_path,
            CookieStoreScheme::SafariBinaryCookies,
            ImportCapability {
                can_import: false,
                blocked_by: Some(ImportBlocker::FullDiskAccessRequired),
            },
        );

        let importer = SessionImporter {
            backend: MockBackend::default(),
        };
        let result = importer
            .import_session(ChatService::ChatGpt, fixture.target_root.path(), &survey)
            .expect("import result");

        assert!(!result.imported);
        assert!(
            result
                .skipped_reason
                .as_deref()
                .is_some_and(|message| message.contains("full disk access required"))
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn importer_rejects_symlinked_target_browser_dir() {
        let fixture = ImportFixture::new();
        let profile_path = fixture.create_chromium_profile(
            "Default",
            CookieStoreScheme::ChromiumMacosKeychain,
            &[],
        );
        let survey = fixture.survey_for_profile(
            BrowserId::Chrome,
            SurveyBrowserFamily::Chromium,
            "Google Chrome",
            true,
            "Default",
            fixture.profile_dir("Default"),
            profile_path.clone(),
            CookieStoreScheme::ChromiumMacosKeychain,
            ImportCapability {
                can_import: true,
                blocked_by: None,
            },
        );
        let outside_dir = fixture.target_root.path().join("outside");
        std::fs::create_dir_all(&outside_dir).expect("outside dir");
        std::os::unix::fs::symlink(&outside_dir, fixture.target_root.path().join("browsers"))
            .expect("symlink browsers");

        let backend = MockBackend::default().with_cookies(
            profile_path,
            vec![Cookie {
                domain: ".chatgpt.com".to_string(),
                name: "__Secure-next-auth.session-token".to_string(),
                path: "/".to_string(),
                value: CookieValue::Plaintext("chatgpt-session".to_string()),
                expires: CookieExpiry::Session,
                secure: true,
                http_only: true,
                same_site: browser_credentials_migration::SameSite::Lax,
                created: 0,
                last_accessed: 0,
            }],
        );

        let importer = SessionImporter { backend };
        let error = importer
            .import_session(ChatService::ChatGpt, fixture.target_root.path(), &survey)
            .expect_err("must reject symlinked managed target");
        assert!(error.to_string().contains("symbolic link"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn importer_skips_candidates_with_cookie_store_outside_profile_dir() {
        let fixture = ImportFixture::new();
        let profile_dir = fixture.profile_dir("Default");
        std::fs::create_dir_all(&profile_dir).expect("profile dir");
        let outside_dir = fixture.temp.path().join("outside");
        std::fs::create_dir_all(&outside_dir).expect("outside dir");
        let outside_cookie_path = outside_dir.join("Cookies");
        std::fs::write(&outside_cookie_path, b"not a sqlite db").expect("outside cookie store");

        let survey = fixture.survey_for_profile(
            BrowserId::Chrome,
            SurveyBrowserFamily::Chromium,
            "Google Chrome",
            true,
            "Default",
            profile_dir,
            outside_cookie_path,
            CookieStoreScheme::ChromiumMacosKeychain,
            ImportCapability {
                can_import: true,
                blocked_by: None,
            },
        );

        let importer = SessionImporter {
            backend: MockBackend::default(),
        };
        let result = importer
            .import_session(ChatService::ChatGpt, fixture.target_root.path(), &survey)
            .expect("import result");

        assert!(!result.imported);
        assert!(result.skipped_reason.as_deref().is_some_and(|message| {
            message.contains("unsafe cookie-store path")
                && message.contains("must stay inside the browser profile directory")
        }));
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn importer_skips_candidates_with_symlinked_cookie_store_paths() {
        let fixture = ImportFixture::new();
        let profile_dir = fixture.profile_dir("Default");
        std::fs::create_dir_all(&profile_dir).expect("profile dir");
        let outside_dir = fixture.temp.path().join("outside-symlink-source");
        std::fs::create_dir_all(&outside_dir).expect("outside dir");
        let real_cookie_store = outside_dir.join("Cookies");
        let conn = Connection::open(&real_cookie_store).expect("open source sqlite db");
        conn.execute("CREATE TABLE cookies (id INTEGER PRIMARY KEY)", [])
            .expect("create source sqlite schema");
        let symlink_cookie_store = profile_dir.join("Cookies");
        std::os::unix::fs::symlink(&real_cookie_store, &symlink_cookie_store)
            .expect("symlink cookie store");

        let survey = fixture.survey_for_profile(
            BrowserId::Chrome,
            SurveyBrowserFamily::Chromium,
            "Google Chrome",
            true,
            "Default",
            profile_dir,
            symlink_cookie_store,
            CookieStoreScheme::ChromiumMacosKeychain,
            ImportCapability {
                can_import: true,
                blocked_by: None,
            },
        );

        let importer = SessionImporter {
            backend: MockBackend::default(),
        };
        let result = importer
            .import_session(ChatService::ChatGpt, fixture.target_root.path(), &survey)
            .expect("import result");

        assert!(!result.imported);
        assert!(result.skipped_reason.as_deref().is_some_and(|message| {
            message.contains("unsafe cookie-store path") && message.contains("symbolic link")
        }));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn importer_skips_non_cookie_sqlite_stores_even_inside_profile_dir() {
        let fixture = ImportFixture::new();
        let profile_dir = fixture.profile_dir("Default");
        std::fs::create_dir_all(&profile_dir).expect("profile dir");
        let fake_cookie_store = profile_dir.join("Cookies");
        let conn = Connection::open(&fake_cookie_store).expect("open fake sqlite db");
        conn.execute("CREATE TABLE not_cookies (id INTEGER PRIMARY KEY)", [])
            .expect("create unrelated schema");

        let survey = fixture.survey_for_profile(
            BrowserId::Chrome,
            SurveyBrowserFamily::Chromium,
            "Google Chrome",
            true,
            "Default",
            profile_dir,
            fake_cookie_store.clone(),
            CookieStoreScheme::ChromiumMacosKeychain,
            ImportCapability {
                can_import: true,
                blocked_by: None,
            },
        );

        let backend = MockBackend::default().with_cookies(
            fake_cookie_store,
            vec![Cookie {
                domain: ".chatgpt.com".to_string(),
                name: "__Secure-next-auth.session-token".to_string(),
                path: "/".to_string(),
                value: CookieValue::Plaintext("chatgpt-session".to_string()),
                expires: CookieExpiry::Session,
                secure: true,
                http_only: true,
                same_site: browser_credentials_migration::SameSite::Lax,
                created: 0,
                last_accessed: 0,
            }],
        );

        let importer = SessionImporter { backend };
        let result = importer
            .import_session(ChatService::ChatGpt, fixture.target_root.path(), &survey)
            .expect("import result");

        assert!(!result.imported);
        assert!(result.skipped_reason.as_deref().is_some_and(|message| {
            message.contains("unsafe cookie-store path")
                && message.contains("missing the expected cookies table")
        }));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn importer_skips_invalid_safari_cookie_store_headers() {
        let fixture = ImportFixture::new();
        let safari_dir = fixture.source_root.join("safari");
        std::fs::create_dir_all(&safari_dir).expect("safari dir");
        let safari_cookie_store = safari_dir.join("Cookies.binarycookies");
        std::fs::write(&safari_cookie_store, b"NOPE-not-a-cookie-store")
            .expect("write invalid safari store");

        let survey = fixture.survey_for_profile(
            BrowserId::Safari,
            SurveyBrowserFamily::Safari,
            "Safari",
            true,
            "Default",
            safari_dir,
            safari_cookie_store.clone(),
            CookieStoreScheme::SafariBinaryCookies,
            ImportCapability {
                can_import: true,
                blocked_by: None,
            },
        );

        let backend = MockBackend::default().with_cookies(
            safari_cookie_store,
            vec![Cookie {
                domain: ".chatgpt.com".to_string(),
                name: "__Secure-next-auth.session-token".to_string(),
                path: "/".to_string(),
                value: CookieValue::Plaintext("chatgpt-session".to_string()),
                expires: CookieExpiry::Session,
                secure: true,
                http_only: true,
                same_site: browser_credentials_migration::SameSite::Lax,
                created: 0,
                last_accessed: 0,
            }],
        );

        let importer = SessionImporter { backend };
        let result = importer
            .import_session(ChatService::ChatGpt, fixture.target_root.path(), &survey)
            .expect("import result");

        assert!(!result.imported);
        assert!(result.skipped_reason.as_deref().is_some_and(|message| {
            message.contains("unsafe cookie-store path") && message.contains("unexpected header")
        }));
    }

    fn find_imported_cookie_store(chromium_root: &Path) -> Option<PathBuf> {
        [
            chromium_root.join("Cookies"),
            chromium_root.join("Default/Cookies"),
            chromium_root.join("Default/Network/Cookies"),
        ]
        .into_iter()
        .find(|path| path.is_file())
    }

    fn read_chromium_cookie_names(cookie_db: &Path, domain: &str) -> Result<Vec<String>> {
        let connection = Connection::open(cookie_db)
            .with_context(|| format!("open imported cookie db {}", cookie_db.display()))?;
        let mut statement = connection
            .prepare("SELECT name FROM cookies WHERE host_key = ?1 ORDER BY name")
            .with_context(|| format!("query imported cookie db {}", cookie_db.display()))?;
        let rows = statement.query_map([domain], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    struct ImportFixture {
        temp: TempDir,
        source_root: PathBuf,
        target_root: TempDir,
    }

    impl ImportFixture {
        fn new() -> Self {
            let temp = TempDir::new().expect("tempdir");
            let source_root = temp.path().join("source");
            std::fs::create_dir_all(&source_root).expect("source root");
            let target_root = TempDir::new().expect("target");
            Self {
                temp,
                source_root,
                target_root,
            }
        }

        fn profile_dir(&self, profile_name: &str) -> PathBuf {
            self.source_root.join(profile_name)
        }

        #[allow(clippy::type_complexity)]
        fn create_chromium_profile(
            &self,
            profile_name: &str,
            scheme: CookieStoreScheme,
            cookies: &[(&str, &str, &str, i64, Option<Vec<u8>>)],
        ) -> PathBuf {
            let profile_dir = self.profile_dir(profile_name);
            let db_path = match scheme {
                CookieStoreScheme::ChromiumBasic
                | CookieStoreScheme::ChromiumV11 { .. }
                | CookieStoreScheme::ChromiumMacosKeychain => profile_dir.join("Cookies"),
                CookieStoreScheme::FirefoxSqlitePlaintext
                | CookieStoreScheme::SafariBinaryCookies => unreachable!(),
            };
            if let Some(parent) = db_path.parent() {
                std::fs::create_dir_all(parent).expect("chromium dir");
            }
            let conn = Connection::open(&db_path).expect("open chromium db");
            conn.execute_batch(
                "CREATE TABLE cookies (
                    creation_utc INTEGER NOT NULL,
                    host_key TEXT NOT NULL,
                    top_frame_site_key TEXT NOT NULL DEFAULT '',
                    name TEXT NOT NULL,
                    value TEXT NOT NULL DEFAULT '',
                    encrypted_value BLOB NOT NULL DEFAULT x'',
                    path TEXT NOT NULL DEFAULT '/',
                    expires_utc INTEGER NOT NULL DEFAULT 0,
                    is_secure INTEGER NOT NULL DEFAULT 0,
                    is_httponly INTEGER NOT NULL DEFAULT 0,
                    last_access_utc INTEGER NOT NULL DEFAULT 0,
                    has_expires INTEGER NOT NULL DEFAULT 1,
                    is_persistent INTEGER NOT NULL DEFAULT 1,
                    priority INTEGER NOT NULL DEFAULT 1,
                    samesite INTEGER NOT NULL DEFAULT -1,
                    source_scheme INTEGER NOT NULL DEFAULT 0,
                    source_port INTEGER NOT NULL DEFAULT -1,
                    last_update_utc INTEGER NOT NULL DEFAULT 0,
                    source_type INTEGER NOT NULL DEFAULT 0,
                    has_cross_site_ancestor INTEGER NOT NULL DEFAULT 0
                );",
            )
            .expect("schema");
            for (host, name, value, expires, encrypted) in cookies {
                conn.execute(
                    "INSERT INTO cookies (
                        creation_utc, host_key, name, value, encrypted_value, path, expires_utc,
                        is_secure, is_httponly, last_access_utc, has_expires, is_persistent,
                        priority, samesite, source_scheme, source_port, last_update_utc,
                        source_type, has_cross_site_ancestor
                    ) VALUES (?1, ?2, ?3, ?4, ?5, '/', ?6, 1, 1, 0, 1, 1, 1, 1, 2, -1, 0, 0, 0)",
                    params![
                        0i64,
                        host,
                        name,
                        value,
                        encrypted.clone().unwrap_or_default(),
                        *expires
                    ],
                )
                .expect("cookie");
            }
            db_path
        }

        #[allow(clippy::too_many_arguments)]
        fn survey_for_profile(
            &self,
            browser_id: BrowserId,
            family: SurveyBrowserFamily,
            display_name: &str,
            is_default: bool,
            profile_name: &str,
            profile_dir: PathBuf,
            cookie_store_path: PathBuf,
            oscrypt: CookieStoreScheme,
            import_capability: ImportCapability,
        ) -> BrowserSurvey {
            BrowserSurvey {
                browsers: vec![BrowserSurveyEntry {
                    id: browser_id,
                    family,
                    display_name: display_name.to_string(),
                    binary_path: self.temp.path().join("bin/browser"),
                    version: "1".to_string(),
                    is_default,
                    profiles: vec![BrowserProfileSurvey {
                        profile_name: profile_name.to_string(),
                        profile_dir,
                        cookie_store_path,
                        oscrypt,
                        import_capability,
                    }],
                }],
            }
        }
    }

    /// SDS2: the source-store validation opens the store with the
    /// untrusted-database hardening, so a file that is not a database is
    /// refused by `quick_check`, before any reader touches it.
    #[test]
    #[serial_test::parallel(env)]
    fn source_store_validation_refuses_non_database_through_hardened_open() {
        let temp = TempDir::new().expect("temp dir");
        let store = temp.path().join("Cookies");
        std::fs::write(&store, b"invented non-database bytes ".repeat(300)).expect("write");

        let error = validate_sqlite_cookie_store(&store, "cookies", "Chromium")
            .expect_err("a non-database store must be refused");
        let message = format!("{error:#}");
        assert!(
            message.contains("quick_check"),
            "unexpected error: {message}"
        );
    }

    /// SDS2: `rookie` opens its file without any of the untrusted-database
    /// settings, so it is only ever handed a validated private copy. A store
    /// that fails validation never reaches rookie: the error is the
    /// snapshot's, not rookie's.
    #[test]
    #[serial_test::parallel(env)]
    fn rookie_backend_validates_store_before_rookie_reads_it() {
        let temp = TempDir::new().expect("temp dir");
        let store = temp.path().join("Cookies");
        std::fs::write(&store, b"invented non-database bytes ".repeat(300)).expect("write");

        let error = RookieCookieBackend
            .read_chromium_cookies(BrowserId::Chromium, &store, &[".example.test"])
            .expect_err("an invalid store must be refused");
        let message = format!("{error:#}");
        assert!(
            message.contains("before decryption") && message.contains("quick_check"),
            "unexpected error: {message}"
        );
    }

    /// The importer's check of a source store creates and writes no file in
    /// the source profile: it is driven over a WAL-mode Chromium `Cookies`
    /// and Firefox `cookies.sqlite` with no side files, with stray empty
    /// ones, and with a crashed writer's `-wal` and `-shm`, and the profile
    /// tree must be byte for byte, size and mtime what it was. A plain
    /// read-only open creates the missing `-wal`/`-shm` and writes the WAL
    /// index into an existing `-shm` (<https://www.sqlite.org/wal.html#readonly>).
    #[test]
    #[serial_test::parallel(env)]
    fn source_store_check_leaves_wal_cookie_stores_untouched() {
        use ah_foreign_sqlite::test_support::{TestLog, assert_reads_leave_store_untouched};

        let cases = [
            (
                "Cookies",
                "CREATE TABLE cookies (host_key TEXT NOT NULL, name TEXT NOT NULL);
                 INSERT INTO cookies VALUES ('.example.test', 'invented-session');",
                CookieStoreScheme::ChromiumBasic,
            ),
            (
                "cookies.sqlite",
                "CREATE TABLE moz_cookies (host TEXT, name TEXT);
                 INSERT INTO moz_cookies VALUES ('.example.test', 'invented-session');",
                CookieStoreScheme::FirefoxSqlitePlaintext,
            ),
        ];
        let mut log = TestLog::new("import_source_store_check_leaves_wal_store_untouched");
        let root = TempDir::new().expect("temp dir");
        for (store, sql, scheme) in cases {
            assert_reads_leave_store_untouched(
                &root.path().join(store),
                Path::new(store),
                sql,
                &mut log,
                |profile| {
                    validate_cookie_store_format(&profile.join(store), &scheme)
                        .expect("the source store passes the check");
                },
            );
        }
    }
}
