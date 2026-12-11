// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::{
    BrowserFamily, BrowserId, BrowserProfileSurvey, BrowserSurvey, BrowserSurveyEntry,
    CookieStoreScheme, DetectError, ImportBlocker, ImportCapability, LinuxKeyringBackend,
};
use glob::glob;
use rookie::config::{Browser as RookieBrowserConfig, get_browser_config};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use which::which_in;
use zbus::{
    blocking::Connection as ZbusConnection, zvariant::ObjectPath, zvariant::Value as ZValue,
};

pub trait KeyringProbe: Send + Sync {
    fn probe(&self, browser_id: BrowserId, crypt_name: &str) -> KeyringProbeResult;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyringProbeResult {
    Unavailable,
    MissingSecret,
    Available(LinuxKeyringBackend),
}

#[derive(Debug, Default)]
pub struct SystemKeyringProbe;

impl KeyringProbe for SystemKeyringProbe {
    fn probe(&self, _browser_id: BrowserId, crypt_name: &str) -> KeyringProbeResult {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            return KeyringProbeResult::Unavailable;
        }
        // A test run does not read the developer's browser secrets from the
        // Secret Service or KWallet unless it opted in; it sees no keyring.
        if let Some(refusal) = ah_domain_types::test_harness::os_keyring_refusal() {
            tracing::debug!("browser keyring probe: {refusal}");
            return KeyringProbeResult::Unavailable;
        }

        if libsecret_password(crypt_name).is_some() {
            return KeyringProbeResult::Available(LinuxKeyringBackend::GnomeLibsecret);
        }
        if kwallet_password(crypt_name).is_some() {
            return KeyringProbeResult::Available(LinuxKeyringBackend::Kwallet);
        }

        KeyringProbeResult::MissingSecret
    }
}

#[derive(Debug, Default)]
pub struct StaticKeyringProbe {
    results: HashMap<(BrowserId, String), KeyringProbeResult>,
}

impl StaticKeyringProbe {
    pub fn with_result(
        mut self,
        browser_id: BrowserId,
        crypt_name: &str,
        result: KeyringProbeResult,
    ) -> Self {
        self.results.insert((browser_id, crypt_name.to_string()), result);
        self
    }
}

impl KeyringProbe for StaticKeyringProbe {
    fn probe(&self, browser_id: BrowserId, crypt_name: &str) -> KeyringProbeResult {
        self.results
            .get(&(browser_id, crypt_name.to_string()))
            .copied()
            .unwrap_or(KeyringProbeResult::MissingSecret)
    }
}

pub struct LinuxDetectionContext<'a> {
    home_dir: PathBuf,
    xdg_config_home: PathBuf,
    path_env: OsString,
    keyring_probe: &'a dyn KeyringProbe,
}

impl<'a> LinuxDetectionContext<'a> {
    pub fn from_process_env(keyring_probe: &'a dyn KeyringProbe) -> Self {
        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir.join(".config"));
        let path_env = std::env::var_os("PATH").unwrap_or_default();
        Self {
            home_dir,
            xdg_config_home,
            path_env,
            keyring_probe,
        }
    }

    pub fn for_test(
        home_dir: PathBuf,
        xdg_config_home: PathBuf,
        path_env: OsString,
        keyring_probe: &'a dyn KeyringProbe,
    ) -> Self {
        Self {
            home_dir,
            xdg_config_home,
            path_env,
            keyring_probe,
        }
    }
}

struct BrowserSpec {
    id: BrowserId,
    family: BrowserFamily,
    display_name: &'static str,
    rookie_name: &'static str,
    binaries: &'static [&'static str],
    desktop_ids: &'static [&'static str],
}

const BROWSER_SPECS: &[BrowserSpec] = &[
    BrowserSpec {
        id: BrowserId::Chrome,
        family: BrowserFamily::Chromium,
        display_name: "Google Chrome",
        rookie_name: "chrome",
        binaries: &["google-chrome", "google-chrome-stable"],
        desktop_ids: &[
            "google-chrome.desktop",
            "google-chrome-stable.desktop",
            "google-chrome-beta.desktop",
            "google-chrome-dev.desktop",
        ],
    },
    BrowserSpec {
        id: BrowserId::Chromium,
        family: BrowserFamily::Chromium,
        display_name: "Chromium",
        rookie_name: "chromium",
        binaries: &["chromium", "chromium-browser"],
        desktop_ids: &[
            "chromium.desktop",
            "chromium-browser.desktop",
            "org.chromium.Chromium.desktop",
        ],
    },
    BrowserSpec {
        id: BrowserId::Edge,
        family: BrowserFamily::Chromium,
        display_name: "Microsoft Edge",
        rookie_name: "edge",
        binaries: &["microsoft-edge", "microsoft-edge-stable"],
        desktop_ids: &[
            "microsoft-edge.desktop",
            "microsoft-edge-beta.desktop",
            "microsoft-edge-dev.desktop",
        ],
    },
    BrowserSpec {
        id: BrowserId::Brave,
        family: BrowserFamily::Chromium,
        display_name: "Brave",
        rookie_name: "brave",
        binaries: &["brave-browser", "brave"],
        desktop_ids: &["brave-browser.desktop", "brave-browser-beta.desktop"],
    },
    BrowserSpec {
        id: BrowserId::Firefox,
        family: BrowserFamily::Firefox,
        display_name: "Firefox",
        rookie_name: "firefox",
        binaries: &["firefox"],
        desktop_ids: &["firefox.desktop", "org.mozilla.firefox.desktop"],
    },
];

pub fn survey() -> Result<BrowserSurvey, DetectError> {
    let probe = SystemKeyringProbe;
    let ctx = LinuxDetectionContext::from_process_env(&probe);
    survey_with_context(&ctx)
}

pub fn survey_with_context(ctx: &LinuxDetectionContext<'_>) -> Result<BrowserSurvey, DetectError> {
    let default_desktop = default_browser_desktop_id(ctx);
    let mut browsers = Vec::new();

    for spec in BROWSER_SPECS {
        let Some(binary_path) = resolve_binary(spec, ctx) else {
            continue;
        };
        let version = match detect_version(&binary_path) {
            Ok(version) => version,
            Err(error) => {
                tracing::warn!(
                    browser = ?spec.id,
                    binary_path = %binary_path.display(),
                    %error,
                    "skipping browser with unreadable version output"
                );
                continue;
            }
        };
        let profiles = match spec.family {
            BrowserFamily::Chromium => discover_chromium_profiles(spec, ctx),
            BrowserFamily::Firefox => discover_firefox_profiles(ctx),
            BrowserFamily::Safari => Ok(Vec::new()),
        };
        let profiles = match profiles {
            Ok(profiles) => profiles,
            Err(error) => {
                tracing::warn!(
                    browser = ?spec.id,
                    binary_path = %binary_path.display(),
                    %error,
                    "skipping browser whose profile discovery failed"
                );
                continue;
            }
        };

        if profiles.is_empty() {
            continue;
        }

        let is_default = default_desktop
            .as_deref()
            .map(|desktop_id| spec.desktop_ids.contains(&desktop_id))
            .unwrap_or(false);

        browsers.push(BrowserSurveyEntry {
            id: spec.id,
            family: spec.family,
            display_name: spec.display_name.to_string(),
            binary_path,
            version,
            is_default,
            profiles,
        });
    }

    Ok(BrowserSurvey { browsers })
}

fn resolve_binary(spec: &BrowserSpec, ctx: &LinuxDetectionContext<'_>) -> Option<PathBuf> {
    spec.binaries.iter().find_map(|binary| {
        let resolved = which_in(binary, Some(&ctx.path_env), &ctx.home_dir)
            .ok()
            .or_else(|| which_in(binary, None::<&OsStr>, &ctx.home_dir).ok())?;
        let canonical = fs::canonicalize(&resolved).ok()?;
        if canonical.starts_with(&ctx.home_dir) {
            tracing::warn!(
                browser = ?spec.id,
                binary_path = %canonical.display(),
                "skipping browser binary located under HOME"
            );
            return None;
        }
        Some(canonical)
    })
}

fn detect_version(binary_path: &Path) -> Result<String, DetectError> {
    let mut probe = Command::new(binary_path);
    probe.env_clear().arg("--version");
    let output = crate::probe_version_output(probe)?;
    if !output.status.success() {
        return Err(DetectError::Config(format!(
            "version command failed for {} with status {}",
            binary_path.display(),
            output.status
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let raw = if stdout.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    let version = raw.lines().next().unwrap_or_default().trim();
    if version.is_empty() {
        return Err(DetectError::Config(format!(
            "version command produced no output for {}",
            binary_path.display()
        )));
    }
    Ok(version.to_string())
}

fn discover_chromium_profiles(
    spec: &BrowserSpec,
    ctx: &LinuxDetectionContext<'_>,
) -> Result<Vec<BrowserProfileSurvey>, DetectError> {
    let config = get_browser_config(spec.rookie_name);
    let crypt_name = config.unix_crypt_name.as_deref().unwrap_or("chromium").to_string();

    let mut profiles = BTreeMap::<PathBuf, BrowserProfileSurvey>::new();
    for rookie_cookie_path in expand_rookie_paths(config, ctx)? {
        for cookie_path in chromium_cookie_candidates(&rookie_cookie_path) {
            let Some(profile_dir) = chromium_profile_dir_from_cookie_path(&cookie_path) else {
                continue;
            };
            if !profile_dir.exists() || !cookie_path.exists() {
                continue;
            }
            let profile_name = profile_dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Default")
                .to_string();
            let (oscrypt, import_capability) =
                classify_chromium_store(spec.id, &cookie_path, &crypt_name, ctx.keyring_probe)?;
            profiles.entry(profile_dir.clone()).or_insert(BrowserProfileSurvey {
                profile_name,
                profile_dir,
                cookie_store_path: cookie_path,
                oscrypt,
                import_capability,
            });
        }
    }

    Ok(profiles.into_values().collect())
}

fn chromium_cookie_candidates(rookie_cookie_path: &Path) -> Vec<PathBuf> {
    if rookie_cookie_path.file_name().and_then(|name| name.to_str()) == Some("Cookies") {
        if let Some(parent) = rookie_cookie_path.parent() {
            let network_cookie_path = parent.join("Network").join("Cookies");
            if network_cookie_path.exists() {
                return vec![network_cookie_path, rookie_cookie_path.to_path_buf()];
            }
        }
    }
    vec![rookie_cookie_path.to_path_buf()]
}

fn discover_firefox_profiles(
    ctx: &LinuxDetectionContext<'_>,
) -> Result<Vec<BrowserProfileSurvey>, DetectError> {
    let config = get_browser_config("firefox");
    let mut profiles = BTreeMap::<PathBuf, BrowserProfileSurvey>::new();
    let mut profile_names = BTreeMap::<PathBuf, String>::new();
    let mut candidate_roots = BTreeSet::<PathBuf>::new();
    let mut direct_cookie_paths = Vec::<PathBuf>::new();

    for rookie_path in expand_rookie_paths(config, ctx)? {
        if rookie_path.file_name().and_then(|name| name.to_str()) == Some("cookies.sqlite") {
            direct_cookie_paths.push(rookie_path.clone());
        }

        let search_from = if rookie_path.is_dir() {
            rookie_path.as_path()
        } else {
            rookie_path.parent().unwrap_or(rookie_path.as_path())
        };

        for ancestor in search_from.ancestors() {
            if ancestor.join("profiles.ini").exists() {
                candidate_roots.insert(ancestor.to_path_buf());
                break;
            }
        }
    }

    for root in candidate_roots {
        let ini_path = root.join("profiles.ini");
        for (profile_name, profile_dir) in parse_firefox_profiles(&root, &ini_path)? {
            profile_names.insert(profile_dir, profile_name);
        }
    }

    for (profile_dir, profile_name) in &profile_names {
        let cookie_store_path = profile_dir.join("cookies.sqlite");
        if !cookie_store_path.exists() {
            continue;
        }
        profiles
            .entry(profile_dir.clone())
            .or_insert_with(|| firefox_profile_survey(profile_name.clone(), profile_dir.clone()));
    }

    for cookie_store_path in direct_cookie_paths {
        let Some(profile_dir) = cookie_store_path.parent() else {
            continue;
        };
        if !cookie_store_path.exists() {
            continue;
        }
        let profile_dir = profile_dir.to_path_buf();
        let profile_name = profile_names.get(&profile_dir).cloned().unwrap_or_else(|| {
            profile_dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("default")
                .to_string()
        });
        profiles.entry(profile_dir.clone()).or_insert_with(|| BrowserProfileSurvey {
            profile_name,
            profile_dir,
            cookie_store_path,
            oscrypt: CookieStoreScheme::FirefoxSqlitePlaintext,
            import_capability: ImportCapability {
                can_import: true,
                blocked_by: None,
            },
        });
    }

    Ok(profiles.into_values().collect())
}

fn firefox_profile_survey(profile_name: String, profile_dir: PathBuf) -> BrowserProfileSurvey {
    BrowserProfileSurvey {
        profile_name,
        cookie_store_path: profile_dir.join("cookies.sqlite"),
        profile_dir,
        oscrypt: CookieStoreScheme::FirefoxSqlitePlaintext,
        import_capability: ImportCapability {
            can_import: true,
            blocked_by: None,
        },
    }
}

fn expand_rookie_paths(
    config: &RookieBrowserConfig,
    ctx: &LinuxDetectionContext<'_>,
) -> Result<Vec<PathBuf>, DetectError> {
    let channels = config.channels.clone().unwrap_or_else(|| vec!["".to_string()]);
    let mut paths = Vec::new();
    for pattern in &config.paths {
        for channel in &channels {
            for expanded in
                rookie_pattern_variants(pattern, channel, &ctx.home_dir, &ctx.xdg_config_home)
            {
                for entry in
                    glob(&expanded).map_err(|err| DetectError::Config(err.msg.to_string()))?
                {
                    let entry = entry.map_err(|err| DetectError::Config(err.to_string()))?;
                    paths.push(entry);
                }
            }
        }
    }
    Ok(paths)
}

fn rookie_pattern_variants(
    pattern: &str,
    channel: &str,
    home_dir: &Path,
    xdg_config_home: &Path,
) -> Vec<String> {
    let expanded = pattern
        .replace("{channel}", channel)
        .replace('~', &home_dir.to_string_lossy())
        .replace("$HOME", &home_dir.to_string_lossy());
    let xdg_expanded = rewrite_xdg_config_prefix(&expanded, home_dir, xdg_config_home);

    let mut variants = vec![expanded];
    if xdg_expanded != variants[0] {
        variants.push(xdg_expanded);
    }

    let mut with_network_paths = Vec::with_capacity(variants.len() * 2);
    for variant in variants {
        with_network_paths.push(variant.clone());
        if let Some(prefix) = variant.strip_suffix("/Cookies") {
            with_network_paths.push(format!("{prefix}/Network/Cookies"));
        }
    }
    with_network_paths
}

fn rewrite_xdg_config_prefix(expanded: &str, home_dir: &Path, xdg_config_home: &Path) -> String {
    let default_config_home = home_dir.join(".config");
    let default_prefix = default_config_home.to_string_lossy();
    if let Some(suffix) = expanded.strip_prefix(default_prefix.as_ref()) {
        return format!("{}{suffix}", xdg_config_home.to_string_lossy());
    }
    expanded.to_string()
}

fn chromium_profile_dir_from_cookie_path(cookie_path: &Path) -> Option<PathBuf> {
    let parent = cookie_path.parent()?;
    if parent.file_name().and_then(|name| name.to_str()) == Some("Network") {
        parent.parent().map(Path::to_path_buf)
    } else {
        Some(parent.to_path_buf())
    }
}

fn classify_chromium_store(
    browser_id: BrowserId,
    cookie_db_path: &Path,
    crypt_name: &str,
    keyring_probe: &dyn KeyringProbe,
) -> Result<(CookieStoreScheme, ImportCapability), DetectError> {
    // A browser's store is a foreign file: open it with the untrusted-database
    // hardening (see `ah-foreign-sqlite`), creating and writing no file in the
    // profile (a plain read-only open of a WAL-mode store would create its
    // missing `-wal`/`-shm` files and write the WAL index into an existing
    // `-shm`, <https://www.sqlite.org/wal.html#readonly>).
    // In a process that must not parse a foreign file (the daemon, SDS3) the
    // read runs in the foreign-database helper; the keyring probe below does
    // not parse the store and stays here.
    let saw_v11 = crate::chromium_store_uses_v11(cookie_db_path)?;

    if saw_v11 {
        match keyring_probe.probe(browser_id, crypt_name) {
            KeyringProbeResult::Available(keyring) => Ok((
                CookieStoreScheme::ChromiumV11 {
                    keyring: Some(keyring),
                },
                ImportCapability {
                    can_import: true,
                    blocked_by: None,
                },
            )),
            KeyringProbeResult::Unavailable => Ok((
                CookieStoreScheme::ChromiumV11 { keyring: None },
                ImportCapability {
                    can_import: false,
                    blocked_by: Some(ImportBlocker::KeyringUnavailable),
                },
            )),
            KeyringProbeResult::MissingSecret => Ok((
                CookieStoreScheme::ChromiumV11 { keyring: None },
                ImportCapability {
                    can_import: false,
                    blocked_by: Some(ImportBlocker::V11WithoutSecret),
                },
            )),
        }
    } else {
        Ok((
            CookieStoreScheme::ChromiumBasic,
            ImportCapability {
                can_import: true,
                blocked_by: None,
            },
        ))
    }
}

fn parse_firefox_profiles(
    firefox_root: &Path,
    ini_path: &Path,
) -> Result<Vec<(String, PathBuf)>, DetectError> {
    let content = fs::read_to_string(ini_path)?;
    let mut current_name: Option<String> = None;
    let mut current_path: Option<String> = None;
    let mut current_relative = true;
    let mut profiles = Vec::new();

    let flush = |name: &mut Option<String>,
                 path: &mut Option<String>,
                 relative: bool,
                 profiles: &mut Vec<(String, PathBuf)>| {
        if let (Some(profile_name), Some(profile_path)) = (name.take(), path.take()) {
            let Some(candidate) =
                resolve_firefox_profile_path(firefox_root, &profile_path, relative)
            else {
                tracing::warn!(
                    profile_name,
                    profile_path,
                    "ignoring firefox profile entry outside firefox root"
                );
                return;
            };
            profiles.push((profile_name, candidate));
        }
    };

    for line in content.lines().map(str::trim) {
        if line.starts_with('[') {
            flush(
                &mut current_name,
                &mut current_path,
                current_relative,
                &mut profiles,
            );
            current_relative = true;
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            match key.trim() {
                "Name" => current_name = Some(value.trim().to_string()),
                "Path" => current_path = Some(value.trim().to_string()),
                "IsRelative" => current_relative = value.trim() == "1",
                _ => {}
            }
        }
    }

    flush(
        &mut current_name,
        &mut current_path,
        current_relative,
        &mut profiles,
    );
    Ok(profiles)
}

fn resolve_firefox_profile_path(
    firefox_root: &Path,
    profile_path: &str,
    relative: bool,
) -> Option<PathBuf> {
    let lexical_root = normalize_path(firefox_root);
    let lexical_candidate = if relative {
        normalize_path(&lexical_root.join(profile_path))
    } else {
        normalize_path(Path::new(profile_path))
    };

    if !lexical_candidate.starts_with(&lexical_root) {
        return None;
    }

    let canonical_root = fs::canonicalize(&lexical_root).ok();
    let canonical_candidate = fs::canonicalize(&lexical_candidate).ok();

    match (canonical_root, canonical_candidate) {
        (Some(root), Some(candidate)) if candidate.starts_with(&root) => Some(candidate),
        (Some(_), Some(_)) => None,
        _ => Some(lexical_candidate),
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                let _ = normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

fn default_browser_desktop_id(ctx: &LinuxDetectionContext<'_>) -> Option<String> {
    for path in [
        ctx.xdg_config_home.join("mimeapps.list"),
        ctx.home_dir.join(".local/share/applications/mimeapps.list"),
    ] {
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        let mut in_default_section = false;
        for line in content.lines().map(str::trim) {
            if line.starts_with('[') {
                in_default_section = line == "[Default Applications]";
                continue;
            }
            if !in_default_section || line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("x-scheme-handler/http=") {
                return rest.split(';').next().map(str::to_string);
            }
            if let Some(rest) = line.strip_prefix("x-scheme-handler/https=") {
                return rest.split(';').next().map(str::to_string);
            }
        }
    }
    None
}

type SecretResponse<'a> = (ObjectPath<'a>, Vec<u8>, Vec<u8>, String);

fn libsecret_password(crypt_name: &str) -> Option<String> {
    let connection = ZbusConnection::session().ok()?;
    for schema in [
        "chrome_libsecret_os_crypt_password_v2",
        "chrome_libsecret_os_crypt_password_v1",
    ] {
        let mut content = HashMap::<&str, &str>::new();
        content.insert("xdg:schema", schema);
        content.insert("application", crypt_name);
        let reply = connection
            .call_method(
                Some("org.freedesktop.secrets"),
                "/org/freedesktop/secrets",
                Some("org.freedesktop.Secret.Service"),
                "SearchItems",
                &content,
            )
            .ok()?;
        let (reply_paths, _): (Vec<ObjectPath>, Vec<ObjectPath>) = reply.body().ok()?;
        let Some(path) = reply_paths.first() else {
            continue;
        };

        let unlock = connection
            .call_method(
                Some("org.freedesktop.secrets"),
                "/org/freedesktop/secrets",
                Some("org.freedesktop.Secret.Service"),
                "Unlock",
                &vec![path],
            )
            .ok()?;
        let unlocked: (Vec<ObjectPath>, ObjectPath) = unlock.body().ok()?;
        let object_path = unlocked.0.first()?;

        let session_reply = connection
            .call_method(
                Some("org.freedesktop.secrets"),
                "/org/freedesktop/secrets",
                Some("org.freedesktop.Secret.Service"),
                "OpenSession",
                &("plain", ZValue::new("")),
            )
            .ok()?;
        let session: (ZValue, ObjectPath) = session_reply.body().ok()?;

        let secrets_reply = connection
            .call_method(
                Some("org.freedesktop.secrets"),
                "/org/freedesktop/secrets",
                Some("org.freedesktop.Secret.Service"),
                "GetSecrets",
                &(vec![object_path], session.1),
            )
            .ok()?;
        let reply: HashMap<ObjectPath, SecretResponse<'_>> = secrets_reply.body().ok()?;
        let secret = reply.get(object_path)?.2.clone();
        return String::from_utf8(secret).ok();
    }
    None
}

fn kwallet_password(crypt_name: &str) -> Option<String> {
    let connection = ZbusConnection::session().ok()?;
    let folder = format!("{} Keys", capitalize(crypt_name));
    let key = format!("{} Safe Storage", capitalize(crypt_name));

    let network_wallet: String = connection
        .call_method(
            Some("org.kde.kwalletd5"),
            "/modules/kwalletd5",
            Some("org.kde.KWallet"),
            "networkWallet",
            &(),
        )
        .ok()?
        .body()
        .ok()?;

    let handle: i32 = connection
        .call_method(
            Some("org.kde.kwalletd5"),
            "/modules/kwalletd5",
            Some("org.kde.KWallet"),
            "open",
            &(network_wallet.clone(), 0_i64, "agent-harbor"),
        )
        .ok()?
        .body()
        .ok()?;

    let password: String = connection
        .call_method(
            Some("org.kde.kwalletd5"),
            "/modules/kwalletd5",
            Some("org.kde.KWallet"),
            "readPassword",
            &(handle, folder, key, "agent-harbor"),
        )
        .ok()?
        .body()
        .ok()?;

    let _ = connection.call_method(
        Some("org.kde.kwalletd5"),
        "/modules/kwalletd5",
        Some("org.kde.KWallet"),
        "close",
        &(network_wallet, false),
    );
    Some(password)
}

fn capitalize(s: &str) -> Cow<'_, str> {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => Cow::Owned(first.to_uppercase().collect::<String>() + chars.as_str()),
        None => Cow::Borrowed(""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SDS2: the classifier opens a browser's store with the untrusted-database
    /// hardening, so a file that is not a database is refused by `quick_check`
    /// (an unhardened open would only fail later, in the query, as a plain
    /// SQLite error).
    #[test]
    fn test_classify_refuses_non_database_store_through_hardened_open() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = dir.path().join("Cookies");
        fs::write(&store, b"invented non-database bytes ".repeat(300)).expect("write");

        let error = classify_chromium_store(
            BrowserId::Chrome,
            &store,
            "chrome",
            &StaticKeyringProbe::default(),
        )
        .expect_err("a non-database store must be refused");
        assert!(
            matches!(
                error,
                DetectError::ForeignDb(
                    ah_foreign_sqlite::ForeignSqliteError::IntegrityCheckFailed { .. }
                )
            ),
            "{error}"
        );
    }

    /// The classifier creates and writes no file in the profile: it is
    /// driven over a WAL-mode `Cookies` store with no side files, with stray
    /// empty ones, and with a crashed writer's `-wal` and `-shm`, and the
    /// profile tree must be byte for byte, size and mtime what it was. A plain
    /// read-only open creates the missing `-wal`/`-shm` and writes the WAL
    /// index into an existing `-shm` (<https://www.sqlite.org/wal.html#readonly>).
    #[test]
    fn test_classify_leaves_wal_cookie_store_untouched() {
        use ah_foreign_sqlite::test_support::{TestLog, assert_reads_leave_store_untouched};

        let mut log = TestLog::new("classify_chromium_store_leaves_wal_store_untouched");
        let root = tempfile::TempDir::new().expect("temp dir");
        assert_reads_leave_store_untouched(
            root.path(),
            Path::new("Default/Cookies"),
            "CREATE TABLE cookies (host_key TEXT NOT NULL, encrypted_value BLOB NOT NULL);
             INSERT INTO cookies VALUES ('.example.test', x'7631300000');",
            &mut log,
            |profile| {
                // An invented `v10` value: classified as the basic scheme,
                // which proves the store was opened and queried.
                let (scheme, _) = classify_chromium_store(
                    BrowserId::Chrome,
                    &profile.join("Default/Cookies"),
                    "chrome",
                    &StaticKeyringProbe::default(),
                )
                .expect("classify the store");
                assert!(
                    matches!(scheme, CookieStoreScheme::ChromiumBasic),
                    "{scheme:?}"
                );
            },
        );
    }
}
