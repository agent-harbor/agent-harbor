// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stale-session check for `ah chat-history backfill`.
//!
//! A managed browser profile holds a *copy* of a provider session. The copy
//! goes stale when the browser it was imported from rotates its session
//! cookies (Google rotates `__Secure-1PSIDTS` while the browser is in use), or
//! when another device refreshed the profile and pushed it to the vault. A
//! stale copy and a signed-out account look the same to the provider, so when
//! a sweep ends `not-authenticated` this module compares the profile's newest
//! session-cookie creation time with the two other copies:
//!
//! - the vault's latest push of the profile (fetched from the relay and opened
//!   with the unlocked vault; the copy this device last synced when the relay
//!   cannot be reached), and
//! - the source browser's cookie store, on the device that recorded the
//!   `sourceBrowserProfile` provenance at import time (read-only; creation
//!   times are not encrypted, so no value is decrypted).
//!
//! A rotated cookie is set anew, so a newer creation time means a newer
//! session. Everything here is best effort: an unreachable or locked vault, a
//! missing provenance block or an unreadable cookie database becomes a note,
//! never an error. Specified in `specs/Encrypted-Chat-History-Database.md`
//! §6.5.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_browser_profiles::SourceBrowserProfile;
use ah_vault::Vault;
use ah_vault_sync_client::{VaultSyncTransport, WireObject, objectkind};
use browser_credentials_migration::{
    Cookie, CookieReader, chromium::ChromiumCookieStore, firefox::FirefoxCookieStore,
};
use chrono::{SecondsFormat, TimeZone, Utc};
use serde::Serialize;

use crate::config::ConfigResult;
use crate::credentials::vault_bridge::{self, BrowserProfileVaultPayload};
use crate::credentials::{sync, vault_unlock};

/// How long one relay fetch may take before the local vault copy is used.
const RELAY_TIMEOUT: Duration = Duration::from_secs(15);

const CHATGPT_DOMAINS: &[&str] = &["chatgpt.com", "openai.com"];
const CHATGPT_SESSION_COOKIES: &[&str] = &[
    "__Secure-next-auth.session-token",
    "__Secure-next-auth.session-token.0",
    "__Secure-next-auth.session-token.1",
];
const CLAUDE_DOMAINS: &[&str] = &["claude.ai"];
const CLAUDE_SESSION_COOKIES: &[&str] = &["sessionKey"];
const GOOGLE_DOMAINS: &[&str] = &["google.com"];
const GOOGLE_SESSION_COOKIES: &[&str] = &[
    "SID",
    "HSID",
    "SSID",
    "APISID",
    "SAPISID",
    "__Secure-1PSID",
    "__Secure-3PSID",
    "__Secure-1PSIDTS",
    "__Secure-3PSIDTS",
];
const GROK_DOMAINS: &[&str] = &["grok.com", "x.com"];
const GROK_SESSION_COOKIES: &[&str] = &["sso", "sso-rw", "auth_token"];

/// The provider's sign-in cookies: `(domains, names)`. Only these decide
/// staleness; a browser re-sets tracking cookies all the time, which says
/// nothing about the session.
type CookieSpec = (&'static [&'static str], &'static [&'static str]);

/// The provider's sign-in cookies: `(domains, names)` (see [`CookieSpec`]).
fn session_cookie_spec(provider: &str) -> Option<CookieSpec> {
    match provider {
        "chatgpt" => Some((CHATGPT_DOMAINS, CHATGPT_SESSION_COOKIES)),
        "claude" => Some((CLAUDE_DOMAINS, CLAUDE_SESSION_COOKIES)),
        "gemini" => Some((GOOGLE_DOMAINS, GOOGLE_SESSION_COOKIES)),
        "grok" => Some((GROK_DOMAINS, GROK_SESSION_COOKIES)),
        _ => None,
    }
}

/// Whether `host_key` (`.google.com`, `gemini.google.com`) is `domain` or one
/// of its subdomains.
fn host_matches(host_key: &str, domain: &str) -> bool {
    let host = host_key.trim_start_matches('.').to_ascii_lowercase();
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// The newest creation time (Unix seconds) among `provider`'s session cookies
/// in `cookies`, if it has any.
pub(crate) fn newest_session_cookie(provider: &str, cookies: &[Cookie]) -> Option<i64> {
    let (domains, names) = session_cookie_spec(provider)?;
    cookies
        .iter()
        .filter(|c| c.created > 0)
        .filter(|c| names.contains(&c.name.as_str()))
        .filter(|c| domains.iter().any(|d| host_matches(&c.domain, d)))
        .map(|c| c.created)
        .max()
}

/// Read `provider`'s cookies from a cookie store without decrypting them.
fn read_provider_cookies(reader: &dyn CookieReader, provider: &str) -> Result<Vec<Cookie>, String> {
    let Some((domains, _)) = session_cookie_spec(provider) else {
        return Ok(Vec::new());
    };
    let filters: Vec<String> = domains.iter().map(|d| format!(".{d}")).collect();
    let refs: Vec<&str> = filters.iter().map(String::as_str).collect();
    reader.read_cookies(&refs).map_err(|e| e.to_string())
}

/// The managed profile's own cookie databases (`browsers/chromium/Default`,
/// then `browsers/chromium`), as the vault payload reads them.
fn managed_profile_cookies(profile_dir: &Path, provider: &str) -> Result<Vec<Cookie>, String> {
    let chromium_root = profile_dir.join("browsers").join("chromium");
    let mut cookies = Vec::new();
    let mut read_any = false;
    for dir in [chromium_root.join("Default"), chromium_root] {
        let store = ChromiumCookieStore::new(&dir);
        if !store.is_accessible() {
            continue;
        }
        read_any = true;
        cookies.extend(read_provider_cookies(&store, provider)?);
    }
    if read_any {
        Ok(cookies)
    } else {
        Err("the profile has no Chromium cookie database".to_string())
    }
}

fn format_unix(ts: i64) -> String {
    Utc.timestamp_opt(ts, 0)
        .single()
        .map(|d| d.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_else(|| ts.to_string())
}

/// `stale`, `current` or `unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StalenessState {
    /// Another copy holds a newer session cookie than the profile.
    Stale,
    /// At least one copy was compared and none is newer: the account itself
    /// is signed out and needs a new sign-in.
    Current,
    /// No copy could be compared.
    Unknown,
}

/// Which other copy of the session was compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionCopy {
    /// The vault's latest push of the profile.
    Vault,
    /// The browser the cookies were imported from.
    SourceBrowser,
}

/// A copy that holds a newer session than the profile, and how to refresh from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewerCopy {
    pub copy: SessionCopy,
    pub newest_session_cookie_at: String,
    pub refresh_command: String,
}

/// The `staleness` block of a `not-authenticated` sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStaleness {
    pub state: StalenessState,
    /// The managed profile to refresh.
    pub profile: String,
    pub profile_newest_session_cookie_at: Option<String>,
    pub newer_copies: Vec<NewerCopy>,
    /// Why a copy could not be compared, or where it was read from.
    pub notes: Vec<String>,
}

impl SessionStaleness {
    /// One line for the text report.
    pub fn summary(&self) -> String {
        match self.state {
            StalenessState::Stale => {
                let copies: Vec<String> = self
                    .newer_copies
                    .iter()
                    .map(|c| {
                        let which = match c.copy {
                            SessionCopy::Vault => "the vault",
                            SessionCopy::SourceBrowser => "the source browser",
                        };
                        format!(
                            "{which} holds a session cookie from {} (the profile's newest: {}); \
                             refresh with: {}",
                            c.newest_session_cookie_at,
                            self.profile_newest_session_cookie_at.as_deref().unwrap_or("none"),
                            c.refresh_command
                        )
                    })
                    .collect();
                format!(
                    "session is stale for profile '{}': {}",
                    self.profile,
                    copies.join("; ")
                )
            }
            StalenessState::Current => format!(
                "session is not stale (no other copy holds a newer one): \
                 sign profile '{}' in again",
                self.profile
            ),
            StalenessState::Unknown => format!(
                "staleness unknown for profile '{}': {}",
                self.profile,
                if self.notes.is_empty() {
                    "no copy could be compared".to_string()
                } else {
                    self.notes.join("; ")
                }
            ),
        }
    }
}

/// One other copy of the session that could be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Comparison {
    pub(crate) copy: SessionCopy,
    /// Newest session-cookie creation time in that copy (`None`: it has none).
    pub(crate) newest: Option<i64>,
    pub(crate) refresh_command: String,
}

/// Decide staleness from the profile's newest session cookie (`local`) and
/// the copies that could be read. Pure, so the rule is unit-tested on its own.
pub(crate) fn assess(
    profile: &str,
    local: Option<i64>,
    comparisons: &[Comparison],
    notes: Vec<String>,
) -> SessionStaleness {
    let newer_copies: Vec<NewerCopy> = comparisons
        .iter()
        .filter_map(|c| {
            let newest = c.newest?;
            let newer = match local {
                Some(local) => newest > local,
                None => true,
            };
            newer.then(|| NewerCopy {
                copy: c.copy,
                newest_session_cookie_at: format_unix(newest),
                refresh_command: c.refresh_command.clone(),
            })
        })
        .collect();
    let state = if !newer_copies.is_empty() {
        StalenessState::Stale
    } else if !comparisons.is_empty() {
        StalenessState::Current
    } else {
        StalenessState::Unknown
    };
    SessionStaleness {
        state,
        profile: profile.to_string(),
        profile_newest_session_cookie_at: local.map(format_unix),
        newer_copies,
        notes,
    }
}

/// Quote `value` for a POSIX shell command line when it needs it.
pub(crate) fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value.chars().all(|c| c.is_ascii_alphanumeric() || "@._-/:+=".contains(c))
    {
        value.to_string()
    } else {
        // Inside double quotes a POSIX shell still expands `$` and backquotes,
        // so those are escaped along with `\` and `"`.
        let mut quoted = String::with_capacity(value.len() + 2);
        quoted.push('"');
        for c in value.chars() {
            if matches!(c, '\\' | '"' | '$' | '`') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('"');
        quoted
    }
}

/// The import that refreshes `profile` from `source`.
pub(crate) fn import_command(profile: &str, source: &SourceBrowserProfile) -> String {
    format!(
        "ah browser-profiles import-cookies --profile {} --from {}",
        shell_quote(profile),
        shell_quote(&format!("{}:{}", source.browser_id, source.display_name))
    )
}

/// The unlocked vault and the relay transport, set up once per run.
struct VaultAccess {
    vault: Vault,
    /// `(server, transport)`, or why the relay cannot be used.
    relay: Result<(String, VaultSyncTransport), String>,
}

/// What the vault holds for one profile.
#[derive(Clone)]
struct VaultProfileCopy {
    /// `None`: the vault holds no copy of this profile.
    payload: Option<BrowserProfileVaultPayload>,
    /// Where it was read from, when that deserves a note.
    note: Option<String>,
}

/// Runs the stale-session check for the sweeps of one backfill run, opening
/// the vault and resolving the relay at most once, and fetching each
/// profile's vault copy at most once.
pub struct StalenessProbe<'a> {
    config: &'a ConfigResult,
    vault_server: Option<String>,
    access: Option<Result<VaultAccess, String>>,
    copies: BTreeMap<String, Result<VaultProfileCopy, String>>,
}

impl<'a> StalenessProbe<'a> {
    /// `vault_server` is `--vault-server` (default: the server `ah credentials
    /// push` uses).
    pub fn new(config: &'a ConfigResult, vault_server: Option<String>) -> Self {
        Self {
            config,
            vault_server,
            access: None,
            copies: BTreeMap::new(),
        }
    }

    /// Check whether the signed-out session of `profile_name` (in
    /// `profile_dir`) for `provider` is a stale copy.
    pub async fn assess(
        &mut self,
        profile_name: &str,
        profile_dir: &Path,
        provider: &str,
    ) -> SessionStaleness {
        let mut notes = Vec::new();
        let mut comparisons = Vec::new();

        let local = match managed_profile_cookies(profile_dir, provider) {
            Ok(cookies) => newest_session_cookie(provider, &cookies),
            Err(reason) => {
                notes.push(format!("profile: {reason}"));
                None
            }
        };

        match self.vault_copy(profile_name).await {
            Ok(copy) => {
                if let Some(note) = copy.note {
                    notes.push(format!("vault: {note}"));
                }
                match copy.payload {
                    Some(payload) => comparisons.push(Comparison {
                        copy: SessionCopy::Vault,
                        newest: newest_session_cookie(provider, &payload.cookies),
                        refresh_command: "ah credentials pull".to_string(),
                    }),
                    None => notes.push("vault: it holds no copy of this profile".to_string()),
                }
            }
            Err(reason) => notes.push(format!("vault: staleness unknown ({reason})")),
        }

        match source_browser_comparison(profile_name, profile_dir, provider) {
            Ok(comparison) => comparisons.push(comparison),
            Err(reason) => notes.push(format!("source browser: {reason}")),
        }

        assess(profile_name, local, &comparisons, notes)
    }

    /// Open the vault and resolve the relay, once.
    fn access(&mut self) -> Result<&mut VaultAccess, String> {
        if self.access.is_none() {
            self.access = Some(open_vault_access(self.config, self.vault_server.as_deref()));
        }
        match self.access.as_mut() {
            Some(Ok(access)) => Ok(access),
            Some(Err(reason)) => Err(reason.clone()),
            None => Err("the vault was not opened".to_string()),
        }
    }

    /// The vault's copy of `profile_name`, fetched once per run.
    async fn vault_copy(&mut self, profile_name: &str) -> Result<VaultProfileCopy, String> {
        if let Some(cached) = self.copies.get(profile_name) {
            return cached.clone();
        }
        let result = match self.access() {
            Ok(access) => fetch_vault_copy(access, profile_name).await,
            Err(reason) => Err(reason),
        };
        self.copies.insert(profile_name.to_string(), result.clone());
        result
    }
}

impl Drop for VaultAccess {
    fn drop(&mut self) {
        self.vault.lock();
    }
}

/// Open and unlock this device's vault without prompting, and resolve the
/// relay transport the way `ah credentials push` does.
fn open_vault_access(
    config: &ConfigResult,
    vault_server: Option<&str>,
) -> Result<VaultAccess, String> {
    let credentials_dir: PathBuf = crate::login::credentials_dir(config)
        .map_err(|e| format!("cannot resolve the credentials directory: {e:#}"))?;
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        return Err("no vault on this device".to_string());
    }
    match vault_unlock::try_unlock_vault(&mut vault, None, vault_unlock::PromptPolicy::Never) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return Err(
                "the vault is locked (set AH_VAULT_PASSPHRASE or enroll the OS keystore)"
                    .to_string(),
            );
        }
        Err(e) => return Err(format!("cannot unlock the vault: {e:#}")),
    }
    let relay =
        sync::sync_transport(vault_server, config, &credentials_dir).map_err(|e| format!("{e:#}"));
    Ok(VaultAccess { vault, relay })
}

/// The latest pushed copy of `profile_name` from the relay, or this device's
/// last synced copy when the relay cannot be reached.
async fn fetch_vault_copy(
    access: &mut VaultAccess,
    profile_name: &str,
) -> Result<VaultProfileCopy, String> {
    let id = vault_bridge::browser_profile_object_id(profile_name);
    let relay_failure = match &access.relay {
        Ok((server, transport)) => {
            match tokio::time::timeout(RELAY_TIMEOUT, transport.get_object(&id)).await {
                Ok(Ok(Some(response))) => {
                    return open_relay_object(&mut access.vault, &response.ciphertext)
                        .map(|payload| VaultProfileCopy {
                            payload: Some(payload),
                            note: None,
                        })
                        .map_err(|reason| format!("the copy on {server}: {reason}"));
                }
                Ok(Ok(None)) => {
                    return Ok(VaultProfileCopy {
                        payload: None,
                        note: None,
                    });
                }
                Ok(Err(e)) => format!("cannot reach {server} ({e})"),
                Err(_) => format!(
                    "{server} did not answer within {}s",
                    RELAY_TIMEOUT.as_secs()
                ),
            }
        }
        Err(reason) => format!("no vault relay to ask ({reason})"),
    };
    match vault_bridge::open_browser_profile_payload(&mut access.vault, &id) {
        Ok(payload) => Ok(VaultProfileCopy {
            payload,
            note: Some(format!(
                "{relay_failure}; compared the copy this device last synced"
            )),
        }),
        Err(e) => Err(format!("{relay_failure}; and the local copy: {e:#}")),
    }
}

/// Decode and open a relay object as a browser-profile payload.
fn open_relay_object(
    vault: &mut Vault,
    ciphertext: &str,
) -> Result<BrowserProfileVaultPayload, String> {
    match objectkind::decode(ciphertext).map_err(|e| e.to_string())? {
        WireObject::Personal(object) => {
            let plaintext = vault.open_sealed_object(&object).map_err(|e| {
                format!("cannot open it (is this device enrolled in the same vault?): {e}")
            })?;
            BrowserProfileVaultPayload::parse(&plaintext)
                .ok_or_else(|| "it is not a browser-profile envelope".to_string())
        }
        WireObject::Shared(_) => {
            Err("it is a team-shared object, not a personal profile".to_string())
        }
    }
}

/// Compare with the source browser recorded in the profile's metadata, when
/// that browser is on this device.
fn source_browser_comparison(
    profile_name: &str,
    profile_dir: &Path,
    provider: &str,
) -> Result<Comparison, String> {
    let metadata = agent_browser_profiles::load_profile(profile_dir)
        .map_err(|e| format!("cannot read the profile metadata ({e})"))?
        .metadata;
    let source = metadata.source_browser_profile().ok_or_else(|| {
        "no sourceBrowserProfile recorded (the profile was not filled by import-cookies)"
            .to_string()
    })?;
    let refresh_command = import_command(profile_name, &source);
    let this_device = gethostname::gethostname().to_string_lossy().trim().to_string();
    let other_device = source.device.as_deref().filter(|d| !d.is_empty() && *d != this_device);
    if let Some(device) = other_device {
        return Err(format!(
            "the source browser {}:{} is on device '{device}'; refresh there with \
             `{refresh_command}` and `ah credentials push`, then `ah credentials pull` here",
            source.browser_id, source.display_name
        ));
    }
    let source_dir = Path::new(&source.profile_dir);
    if !source_dir.is_dir() {
        return Err(format!(
            "the source profile directory {} is not on this device",
            source_dir.display()
        ));
    }
    let cookies = match source.browser_family.as_deref() {
        Some("firefox") => read_provider_cookies(&FirefoxCookieStore::new(source_dir), provider),
        _ => read_provider_cookies(&ChromiumCookieStore::new(source_dir), provider),
    }
    .map_err(|e| {
        format!(
            "cannot read {}:{}'s cookies ({e})",
            source.browser_id, source.display_name
        )
    })?;
    Ok(Comparison {
        copy: SessionCopy::SourceBrowser,
        newest: newest_session_cookie(provider, &cookies),
        refresh_command,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use browser_credentials_migration::{CookieExpiry, CookieValue, SameSite};

    fn cookie(domain: &str, name: &str, created: i64) -> Cookie {
        Cookie {
            domain: domain.to_string(),
            name: name.to_string(),
            path: "/".to_string(),
            value: CookieValue::Plaintext("v".to_string()),
            expires: CookieExpiry::Session,
            secure: true,
            http_only: true,
            same_site: SameSite::Lax,
            created,
            last_accessed: created,
        }
    }

    fn comparison(copy: SessionCopy, newest: Option<i64>) -> Comparison {
        Comparison {
            copy,
            newest,
            refresh_command: format!("refresh-from-{copy:?}"),
        }
    }

    /// Only the provider's sign-in cookies count: a newer tracking cookie or a
    /// cookie of another site does not make a copy newer.
    #[test]
    #[serial_test::parallel(env)]
    fn newest_session_cookie_ignores_other_cookies() {
        let cookies = [
            cookie(".google.com", "__Secure-1PSIDTS", 1_000),
            cookie(".google.com", "NID", 9_000),
            cookie(".example.test", "SID", 9_000),
            cookie("gemini.google.com", "SID", 2_000),
        ];
        assert_eq!(newest_session_cookie("gemini", &cookies), Some(2_000));
        assert_eq!(newest_session_cookie("claude", &cookies), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_newer_vault_copy_is_stale() {
        let s = assess(
            "p",
            Some(1_000),
            &[
                comparison(SessionCopy::Vault, Some(2_000)),
                comparison(SessionCopy::SourceBrowser, Some(1_000)),
            ],
            Vec::new(),
        );
        assert_eq!(s.state, StalenessState::Stale);
        assert_eq!(s.newer_copies.len(), 1);
        assert_eq!(s.newer_copies[0].copy, SessionCopy::Vault);
        assert!(
            s.summary().contains("refresh-from-Vault"),
            "{}",
            s.summary()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_newer_source_browser_is_stale() {
        let s = assess(
            "p",
            Some(1_000),
            &[comparison(SessionCopy::SourceBrowser, Some(1_001))],
            vec!["vault: staleness unknown (no vault on this device)".to_string()],
        );
        assert_eq!(s.state, StalenessState::Stale);
        assert_eq!(s.newer_copies[0].copy, SessionCopy::SourceBrowser);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn equal_or_older_copies_are_current() {
        let s = assess(
            "p",
            Some(1_000),
            &[
                comparison(SessionCopy::Vault, Some(1_000)),
                comparison(SessionCopy::SourceBrowser, Some(500)),
            ],
            Vec::new(),
        );
        assert_eq!(s.state, StalenessState::Current);
        assert!(s.newer_copies.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn nothing_compared_is_unknown() {
        let s = assess("p", Some(1_000), &[], vec!["vault: locked".to_string()]);
        assert_eq!(s.state, StalenessState::Unknown);
        assert!(s.summary().contains("vault: locked"), "{}", s.summary());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_copy_with_a_session_the_profile_lacks_is_stale() {
        let s = assess(
            "p",
            None,
            &[comparison(SessionCopy::Vault, Some(5))],
            Vec::new(),
        );
        assert_eq!(s.state, StalenessState::Stale);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn import_command_quotes_browser_names() {
        let source = SourceBrowserProfile {
            browser_id: "Google Chrome".to_string(),
            display_name: "Profile 1".to_string(),
            profile_dir: "/tmp/x".to_string(),
            browser_family: None,
            device: None,
            imported_at: None,
        };
        assert_eq!(
            import_command("dana.example@example.test", &source),
            "ah browser-profiles import-cookies --profile dana.example@example.test \
             --from \"Google Chrome:Profile 1\""
        );
    }

    /// A value a shell would expand inside double quotes stays literal.
    #[test]
    #[serial_test::parallel(env)]
    fn shell_quote_escapes_expansions() {
        assert_eq!(
            shell_quote("Work $HOME `x` \"q\" \\"),
            r#""Work \$HOME \`x\` \"q\" \\""#
        );
        assert_eq!(
            shell_quote("plain-name@example.test"),
            "plain-name@example.test"
        );
        assert_eq!(shell_quote(""), "\"\"");
    }
}
