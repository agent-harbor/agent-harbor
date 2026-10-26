// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "linux")]

use ah_browser_detect::{
    BrowserId, CookieStoreScheme, ImportBlocker, KeyringProbeResult, LinuxDetectionContext,
    StaticKeyringProbe, survey_with_context,
};
use rusqlite::{Connection, params};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tempfile::TempDir;

#[test]
fn browser_detect_enumerates_linux_fixtures() {
    let fixture = LinuxFixture::new();
    let survey = survey_with_context(&fixture.context()).expect("linux survey");

    assert_eq!(survey.browsers.len(), 5);

    let chrome = find_browser(&survey, BrowserId::Chrome);
    assert!(chrome.is_default);
    assert_eq!(chrome.version, "Google Chrome 126.0.6478.114");
    assert_eq!(chrome.binary_path, fixture.bin_dir.join("google-chrome"));
    assert_eq!(chrome.profiles.len(), 1);
    assert_eq!(chrome.profiles[0].profile_name, "Default");
    assert_eq!(chrome.profiles[0].profile_dir, fixture.chrome_profile());
    assert_eq!(
        chrome.profiles[0].cookie_store_path,
        fixture.chrome_profile().join("Cookies")
    );
    assert_eq!(chrome.profiles[0].oscrypt, CookieStoreScheme::ChromiumBasic);
    assert!(chrome.profiles[0].import_capability.can_import);

    let chromium = find_browser(&survey, BrowserId::Chromium);
    assert_eq!(chromium.version, "Chromium 125.0.6422.141");
    assert_eq!(chromium.profiles.len(), 1);
    assert_eq!(chromium.profiles[0].profile_name, "Profile 1");
    assert_eq!(
        chromium.profiles[0].oscrypt,
        CookieStoreScheme::ChromiumV11 {
            keyring: Some(ah_browser_detect::LinuxKeyringBackend::Kwallet),
        }
    );
    assert!(chromium.profiles[0].import_capability.can_import);

    let edge = find_browser(&survey, BrowserId::Edge);
    assert_eq!(edge.version, "Microsoft Edge 124.0.2478.97");
    assert_eq!(
        edge.profiles[0].import_capability.blocked_by,
        Some(ImportBlocker::KeyringUnavailable)
    );

    let brave = find_browser(&survey, BrowserId::Brave);
    assert_eq!(brave.version, "Brave Browser 127.1.67.134");
    assert_eq!(
        brave.profiles[0].import_capability.blocked_by,
        Some(ImportBlocker::V11WithoutSecret)
    );

    let firefox = find_browser(&survey, BrowserId::Firefox);
    assert_eq!(firefox.version, "Mozilla Firefox 128.0");
    assert_eq!(firefox.profiles.len(), 1);
    assert_eq!(firefox.profiles[0].profile_name, "default-release");
    assert_eq!(
        firefox.profiles[0].oscrypt,
        CookieStoreScheme::FirefoxSqlitePlaintext
    );
    assert!(firefox.profiles[0].import_capability.can_import);
}

#[test]
fn browser_detect_prefers_network_cookie_store_when_both_paths_exist() {
    let fixture = LinuxFixture::new().with_network_cookie_store_for_chrome();
    let survey = survey_with_context(&fixture.context()).expect("linux survey");

    let chrome = find_browser(&survey, BrowserId::Chrome);
    assert_eq!(
        chrome.profiles[0].cookie_store_path,
        fixture.chrome_profile().join("Network/Cookies")
    );
}

/// SDS2: a Chromium cookie store that the hardened open refuses (here, a file
/// that is not a database) drops that browser from the survey, and the other
/// browsers are still reported. The unit test
/// `test_classify_refuses_non_database_store_through_hardened_open` in
/// `src/linux.rs` proves the refusal comes from the hardening.
#[test]
fn browser_detect_skips_browser_whose_cookie_store_is_refused() {
    let fixture = LinuxFixture::new();
    fs::write(
        fixture.chrome_profile().join("Cookies"),
        b"invented non-database bytes ".repeat(300),
    )
    .expect("overwrite fixture cookie store");

    let survey = survey_with_context(&fixture.context()).expect("linux survey");
    assert!(
        !survey.browsers.iter().any(|browser| browser.id == BrowserId::Chrome),
        "the browser with the refused store must be skipped"
    );
    assert_eq!(
        survey.browsers.len(),
        4,
        "the other browsers are still reported"
    );
}

#[test]
fn browser_detect_honors_xdg_config_home_override() {
    let fixture = LinuxFixture::new().with_custom_xdg_config_home(".alt-config");
    let survey = survey_with_context(&fixture.context()).expect("linux survey");

    assert_eq!(survey.browsers.len(), 5);
    assert_eq!(
        find_browser(&survey, BrowserId::Chrome).profiles[0].profile_dir,
        fixture.chrome_profile()
    );
}

#[test]
fn browser_detect_falls_back_to_local_share_mimeapps_default() {
    let fixture = LinuxFixture::new()
        .without_xdg_mimeapps_default()
        .with_local_share_mimeapps_default("firefox.desktop");
    let survey = survey_with_context(&fixture.context()).expect("linux survey");

    assert!(find_browser(&survey, BrowserId::Firefox).is_default);
    assert!(!find_browser(&survey, BrowserId::Chrome).is_default);
}

#[test]
fn browser_detect_skips_browser_with_failed_version_probe() {
    let fixture = LinuxFixture::new().with_broken_version_script("brave-browser");
    let survey = survey_with_context(&fixture.context()).expect("linux survey");

    assert_eq!(survey.browsers.len(), 4);
    assert!(!survey.browsers.iter().any(|browser| browser.id == BrowserId::Brave));
}

#[test]
fn browser_detect_accepts_stderr_only_version_output() {
    let fixture =
        LinuxFixture::new().with_stderr_version_script("firefox", "Mozilla Firefox 128.0");
    let survey = survey_with_context(&fixture.context()).expect("linux survey");

    let firefox = find_browser(&survey, BrowserId::Firefox);
    assert_eq!(firefox.version, "Mozilla Firefox 128.0");
}

#[test]
fn browser_detect_skips_binaries_located_under_home() {
    let fixture = LinuxFixture::new().with_home_bin_override("google-chrome");
    let survey = survey_with_context(&fixture.context()).expect("linux survey");

    assert_eq!(survey.browsers.len(), 4);
    assert!(!survey.browsers.iter().any(|browser| browser.id == BrowserId::Chrome));
}

#[test]
fn browser_detect_ignores_firefox_profiles_outside_root() {
    let fixture = LinuxFixture::new().with_firefox_profile_outside_root();
    let survey = survey_with_context(&fixture.context()).expect("linux survey");

    let firefox = find_browser(&survey, BrowserId::Firefox);
    assert_eq!(firefox.profiles.len(), 1);
    assert_eq!(firefox.profiles[0].profile_name, "default-release");
}

#[test]
fn browser_detect_ignores_firefox_profile_symlink_escape() {
    let fixture = LinuxFixture::new().with_firefox_profile_symlink_escape();
    let survey = survey_with_context(&fixture.context()).expect("linux survey");

    let firefox = find_browser(&survey, BrowserId::Firefox);
    assert_eq!(firefox.profiles.len(), 1);
    assert_eq!(firefox.profiles[0].profile_name, "default-release");
}

#[test]
fn browser_detect_clears_environment_for_version_probe() {
    let _guard = env_lock().lock().unwrap();
    let fixture = LinuxFixture::new().with_env_sensitive_version_script("firefox");
    let _env_guard = TestEnvVar::set("AH_BROWSER_DETECT_TEST_SHOULD_BE_HIDDEN", "present");

    let survey = survey_with_context(&fixture.context()).expect("linux survey");

    let firefox = find_browser(&survey, BrowserId::Firefox);
    assert_eq!(firefox.version, "Mozilla Firefox 128.0");
}

fn find_browser(
    survey: &ah_browser_detect::BrowserSurvey,
    id: BrowserId,
) -> &ah_browser_detect::BrowserSurveyEntry {
    survey
        .browsers
        .iter()
        .find(|browser| browser.id == id)
        .expect("browser present")
}

struct LinuxFixture {
    _temp: TempDir,
    home_dir: PathBuf,
    xdg_config_home: PathBuf,
    bin_dir: PathBuf,
    path_env: OsString,
    keyring_probe: StaticKeyringProbe,
}

impl LinuxFixture {
    fn new() -> Self {
        let temp = TempDir::new().expect("tempdir");
        let root = temp.path();
        let home_dir = root.join("home");
        let xdg_config_home = home_dir.join(".config");
        let bin_dir = root.join("bin");
        fs::create_dir_all(&xdg_config_home).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();

        write_version_script(
            &bin_dir.join("google-chrome"),
            "Google Chrome 126.0.6478.114",
        );
        write_version_script(&bin_dir.join("chromium"), "Chromium 125.0.6422.141");
        write_version_script(
            &bin_dir.join("microsoft-edge"),
            "Microsoft Edge 124.0.2478.97",
        );
        write_version_script(&bin_dir.join("brave-browser"), "Brave Browser 127.1.67.134");
        write_version_script(&bin_dir.join("firefox"), "Mozilla Firefox 128.0");

        fs::write(
            xdg_config_home.join("mimeapps.list"),
            "[Default Applications]\nx-scheme-handler/http=google-chrome.desktop;\n",
        )
        .unwrap();

        let chrome_profile = xdg_config_home.join("google-chrome/Default");
        let chromium_profile = xdg_config_home.join("chromium/Profile 1");
        let edge_profile = xdg_config_home.join("microsoft-edge/Default");
        let brave_profile = xdg_config_home.join("BraveSoftware/Brave-Browser/Default");
        let firefox_root = home_dir.join(".mozilla/firefox");
        let firefox_profile = firefox_root.join("fixture.default-release");

        create_chromium_cookie_db(&chrome_profile.join("Cookies"), Some("v10-cookie"));
        create_chromium_cookie_db(&chromium_profile.join("Cookies"), Some("v11-cookie"));
        create_chromium_cookie_db(&edge_profile.join("Network/Cookies"), Some("v11-cookie"));
        create_chromium_cookie_db(&brave_profile.join("Cookies"), Some("v11-cookie"));

        fs::create_dir_all(&firefox_profile).unwrap();
        fs::write(
            firefox_root.join("profiles.ini"),
            "[Profile0]\nName=default-release\nIsRelative=1\nPath=fixture.default-release\nDefault=1\n",
        )
        .unwrap();
        create_firefox_cookie_db(&firefox_profile.join("cookies.sqlite"));

        let keyring_probe = StaticKeyringProbe::default()
            .with_result(
                BrowserId::Chrome,
                "chrome",
                KeyringProbeResult::Available(
                    ah_browser_detect::LinuxKeyringBackend::GnomeLibsecret,
                ),
            )
            .with_result(
                BrowserId::Chromium,
                "chromium",
                KeyringProbeResult::Available(ah_browser_detect::LinuxKeyringBackend::Kwallet),
            )
            .with_result(BrowserId::Edge, "chromium", KeyringProbeResult::Unavailable)
            .with_result(BrowserId::Brave, "brave", KeyringProbeResult::MissingSecret);

        Self {
            _temp: temp,
            home_dir,
            xdg_config_home,
            bin_dir,
            path_env: OsString::new(),
            keyring_probe,
        }
        .refresh_path_env()
    }

    fn context(&self) -> LinuxDetectionContext<'_> {
        LinuxDetectionContext::for_test(
            self.home_dir.clone(),
            self.xdg_config_home.clone(),
            self.path_env.clone(),
            &self.keyring_probe,
        )
    }

    fn chrome_profile(&self) -> PathBuf {
        self.xdg_config_home.join("google-chrome/Default")
    }

    fn with_custom_xdg_config_home(mut self, relative_path: &str) -> Self {
        let custom_xdg_config_home = self.home_dir.join(relative_path);
        fs::rename(&self.xdg_config_home, &custom_xdg_config_home).unwrap();
        self.xdg_config_home = custom_xdg_config_home;
        self
    }

    fn without_xdg_mimeapps_default(self) -> Self {
        fs::remove_file(self.xdg_config_home.join("mimeapps.list")).unwrap();
        self
    }

    fn with_local_share_mimeapps_default(self, desktop_id: &str) -> Self {
        let path = self.home_dir.join(".local/share/applications/mimeapps.list");
        fs::create_dir_all(path.parent().expect("mimeapps parent")).unwrap();
        fs::write(
            path,
            format!("[Default Applications]\nx-scheme-handler/http={desktop_id};\n"),
        )
        .unwrap();
        self
    }

    fn with_broken_version_script(self, binary_name: &str) -> Self {
        write_failing_version_script(&self.bin_dir.join(binary_name));
        self
    }

    fn with_network_cookie_store_for_chrome(self) -> Self {
        create_chromium_cookie_db(
            &self.chrome_profile().join("Network/Cookies"),
            Some("v10-network-cookie"),
        );
        self
    }

    fn with_stderr_version_script(self, binary_name: &str, output: &str) -> Self {
        write_stderr_version_script(&self.bin_dir.join(binary_name), output);
        self
    }

    fn with_home_bin_override(mut self, binary_name: &str) -> Self {
        let home_bin_dir = self.home_dir.join("bin");
        fs::create_dir_all(&home_bin_dir).unwrap();
        fs::rename(
            self.bin_dir.join(binary_name),
            home_bin_dir.join(binary_name),
        )
        .unwrap();
        self.path_env = std::env::join_paths([home_bin_dir, self.bin_dir.clone()]).unwrap();
        self
    }

    fn with_firefox_profile_outside_root(self) -> Self {
        let outside_profile = self.home_dir.join("outside-firefox-profile");
        fs::create_dir_all(&outside_profile).unwrap();
        create_firefox_cookie_db(&outside_profile.join("cookies.sqlite"));

        let firefox_root = self.home_dir.join(".mozilla/firefox");
        fs::write(
            firefox_root.join("profiles.ini"),
            format!(
                "[Profile0]\nName=default-release\nIsRelative=1\nPath=fixture.default-release\nDefault=1\n\
                 [Profile1]\nName=escaped\nIsRelative=0\nPath={}\n",
                outside_profile.display()
            ),
        )
        .unwrap();
        self
    }

    fn with_firefox_profile_symlink_escape(self) -> Self {
        let outside_profile = self.home_dir.join("outside-firefox-symlink-profile");
        fs::create_dir_all(&outside_profile).unwrap();
        create_firefox_cookie_db(&outside_profile.join("cookies.sqlite"));

        let firefox_root = self.home_dir.join(".mozilla/firefox");
        symlink(&outside_profile, firefox_root.join("escape-link")).unwrap();
        fs::write(
            firefox_root.join("profiles.ini"),
            "[Profile0]\nName=default-release\nIsRelative=1\nPath=fixture.default-release\nDefault=1\n\
             [Profile1]\nName=escaped-link\nIsRelative=1\nPath=escape-link\n",
        )
        .unwrap();
        self
    }

    fn with_env_sensitive_version_script(self, binary_name: &str) -> Self {
        write_env_sensitive_version_script(
            &self.bin_dir.join(binary_name),
            "AH_BROWSER_DETECT_TEST_SHOULD_BE_HIDDEN",
            "Mozilla Firefox 128.0",
        );
        self
    }

    fn refresh_path_env(mut self) -> Self {
        self.path_env = OsString::from(self.bin_dir.as_os_str());
        self
    }
}

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct TestEnvVar {
    key: &'static str,
}

impl TestEnvVar {
    fn set(key: &'static str, value: &str) -> Self {
        unsafe {
            env::set_var(key, value);
        }
        Self { key }
    }
}

impl Drop for TestEnvVar {
    fn drop(&mut self) {
        unsafe {
            env::remove_var(self.key);
        }
    }
}

fn write_version_script(path: &Path, output: &str) {
    fs::write(path, format!("#!/bin/sh\necho '{}'\n", output)).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

fn write_failing_version_script(path: &Path) {
    fs::write(path, "#!/bin/sh\nexit 1\n").unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

fn write_stderr_version_script(path: &Path, output: &str) {
    fs::write(path, format!("#!/bin/sh\necho '{output}' >&2\n")).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

fn write_env_sensitive_version_script(path: &Path, hidden_var: &str, output: &str) {
    fs::write(
        path,
        format!(
            "#!/bin/sh\nif [ -n \"${{{hidden_var}:-}}\" ]; then\n  exit 1\nfi\necho '{output}'\n"
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

fn create_chromium_cookie_db(path: &Path, encrypted_value: Option<&str>) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let conn = Connection::open(path).unwrap();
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
    .unwrap();
    let blob = encrypted_value.unwrap_or("").as_bytes().to_vec();
    conn.execute(
        "INSERT INTO cookies (
            creation_utc, host_key, name, value, encrypted_value, path, expires_utc,
            is_secure, is_httponly, last_access_utc, has_expires, is_persistent,
            priority, samesite, source_scheme, source_port, last_update_utc,
            source_type, has_cross_site_ancestor
        ) VALUES (?1, ?2, ?3, ?4, ?5, '/', 0, 0, 0, 0, 0, 0, 0, -1, 0, -1, 0, 0, 0)",
        params![0i64, ".example.com", "session", "", blob],
    )
    .unwrap();
}

fn create_firefox_cookie_db(path: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE moz_cookies (
            id INTEGER PRIMARY KEY,
            originAttributes TEXT NOT NULL DEFAULT '',
            name TEXT,
            value TEXT,
            host TEXT,
            path TEXT,
            expiry INTEGER,
            lastAccessed INTEGER,
            creationTime INTEGER,
            isSecure INTEGER,
            isHttpOnly INTEGER,
            inBrowserElement INTEGER DEFAULT 0,
            sameSite INTEGER DEFAULT 0,
            rawSameSite INTEGER DEFAULT 0,
            schemeMap INTEGER DEFAULT 0
        );
        INSERT INTO moz_cookies (
            host, name, value, path, expiry, lastAccessed, creationTime, isSecure, isHttpOnly
        ) VALUES ('.example.com', 'session', 'plain', '/', 0, 0, 0, 0, 0);",
    )
    .unwrap();
}
