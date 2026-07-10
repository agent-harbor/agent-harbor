// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

use ah_browser_detect::{
    BrowserId, BrowserSurvey, CookieStoreScheme, ImportBlocker, MacosDetectionContext,
    StaticDefaultBrowserProbe, survey_with_macos_context,
};
use rusqlite::Connection;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

#[test]
fn browser_detect_enumerates_macos_fixtures() {
    let fixture = MacosFixture::new();
    let survey = survey_with_macos_context(&fixture.context()).expect("macos survey");

    assert_eq!(survey.browsers.len(), 6);

    let chrome = find_browser(&survey, BrowserId::Chrome);
    assert!(chrome.is_default);
    assert_eq!(chrome.version, "Google Chrome 126.0.6478.114");
    assert_eq!(
        chrome.profiles[0].cookie_store_path,
        fixture.chrome_profile().join("Network/Cookies")
    );
    assert_eq!(
        chrome.profiles[0].oscrypt,
        CookieStoreScheme::ChromiumMacosKeychain
    );

    let firefox = find_browser(&survey, BrowserId::Firefox);
    assert_eq!(firefox.version, "Mozilla Firefox 128.0");
    assert_eq!(firefox.profiles[0].profile_name, "default-release");
    assert_eq!(
        firefox.profiles[0].oscrypt,
        CookieStoreScheme::FirefoxSqlitePlaintext
    );

    let safari = find_browser(&survey, BrowserId::Safari);
    assert_eq!(safari.version, "Safari 17.5");
    assert_eq!(
        safari.profiles[0].oscrypt,
        CookieStoreScheme::SafariBinaryCookies
    );
    assert!(!safari.profiles[0].import_capability.can_import);
    assert_eq!(
        safari.profiles[0].import_capability.blocked_by,
        Some(ImportBlocker::FullDiskAccessRequired)
    );
}

#[test]
fn browser_detect_skips_firefox_when_profiles_ini_is_unreadable() {
    let fixture = MacosFixture::new();
    let firefox_ini = fixture.home_dir.join("Library/Application Support/Firefox/profiles.ini");
    let mut perms =
        fs::metadata(&firefox_ini).expect("firefox profiles.ini metadata").permissions();
    perms.set_mode(0o000);
    fs::set_permissions(&firefox_ini, perms).expect("chmod firefox profiles.ini");

    let survey = survey_with_macos_context(&fixture.context()).expect("macos survey");

    assert!(
        survey.browsers.iter().all(|browser| browser.id != BrowserId::Firefox),
        "Firefox should be skipped when profile discovery fails"
    );
    assert!(
        survey.browsers.iter().any(|browser| browser.id == BrowserId::Chrome),
        "other browsers should still be discoverable"
    );
}

#[test]
fn browser_detect_ignores_firefox_profiles_outside_root() {
    let fixture = MacosFixture::new().with_firefox_profile_outside_root();
    let survey = survey_with_macos_context(&fixture.context()).expect("macos survey");

    let firefox = find_browser(&survey, BrowserId::Firefox);
    assert_eq!(firefox.profiles.len(), 1);
    assert_eq!(firefox.profiles[0].profile_name, "default-release");
}

#[test]
fn browser_detect_ignores_firefox_profile_symlink_escape() {
    let fixture = MacosFixture::new().with_firefox_profile_symlink_escape();
    let survey = survey_with_macos_context(&fixture.context()).expect("macos survey");

    let firefox = find_browser(&survey, BrowserId::Firefox);
    assert_eq!(firefox.profiles.len(), 1);
    assert_eq!(firefox.profiles[0].profile_name, "default-release");
}

#[test]
fn browser_detect_ignores_firefox_profile_parent_dir_escape() {
    let fixture = MacosFixture::new().with_firefox_profile_parent_dir_escape();
    let survey = survey_with_macos_context(&fixture.context()).expect("macos survey");

    let firefox = find_browser(&survey, BrowserId::Firefox);
    assert_eq!(firefox.profiles.len(), 1);
    assert_eq!(firefox.profiles[0].profile_name, "default-release");
}

#[test]
fn browser_detect_prefers_network_cookie_store_when_both_paths_exist() {
    let fixture = MacosFixture::new().with_legacy_cookie_store_for_chrome();
    let survey = survey_with_macos_context(&fixture.context()).expect("macos survey");

    let chrome = find_browser(&survey, BrowserId::Chrome);
    assert_eq!(
        chrome.profiles[0].cookie_store_path,
        fixture.chrome_profile().join("Network/Cookies")
    );
}

#[test]
fn browser_detect_skips_browser_with_failed_version_probe() {
    let fixture = MacosFixture::new().with_broken_version_script("Brave Browser", "Brave Browser");
    let survey = survey_with_macos_context(&fixture.context()).expect("macos survey");

    assert_eq!(survey.browsers.len(), 5);
    assert!(!survey.browsers.iter().any(|browser| browser.id == BrowserId::Brave));
}

#[test]
#[cfg(not(target_os = "macos"))]
fn browser_detect_accepts_stderr_only_version_output() {
    let fixture = MacosFixture::new().with_stderr_version_script(
        "Firefox",
        "firefox",
        "Mozilla Firefox 128.0",
    );
    let survey = survey_with_macos_context(&fixture.context()).expect("macos survey");

    let firefox = find_browser(&survey, BrowserId::Firefox);
    assert_eq!(firefox.version, "Mozilla Firefox 128.0");
}

#[test]
fn browser_detect_skips_binaries_located_under_home() {
    let fixture = MacosFixture::new().with_home_app_override("Google Chrome", "Google Chrome");
    let survey = survey_with_macos_context(&fixture.context()).expect("macos survey");

    assert_eq!(survey.browsers.len(), 5);
    assert!(!survey.browsers.iter().any(|browser| browser.id == BrowserId::Chrome));
}

#[test]
fn browser_detect_discovers_legacy_safari_cookie_store_path() {
    let fixture = MacosFixture::new().with_legacy_safari_cookie_store_only();
    let survey = survey_with_macos_context(&fixture.context()).expect("macos survey");

    let safari = find_browser(&survey, BrowserId::Safari);
    assert_eq!(
        safari.profiles[0].cookie_store_path,
        fixture.home_dir.join("Library/Cookies/Cookies.binarycookies")
    );
    assert_eq!(
        safari.profiles[0].import_capability.blocked_by,
        Some(ImportBlocker::FullDiskAccessRequired)
    );
}

#[test]
fn browser_detect_falls_back_to_later_application_root_after_canonicalize_failure() {
    let fixture = MacosFixture::new()
        .with_broken_application_binary("Google Chrome", "Google Chrome")
        .with_alternate_root_version_script(
            "Google Chrome",
            "Google Chrome",
            "Google Chrome 126.0.6478.114",
        );
    let survey = survey_with_macos_context(&fixture.context_with_roots(vec![
        fixture.applications_dir.clone(),
        fixture.alternate_applications_dir.clone(),
        fixture.home_dir.join("Applications"),
    ]))
    .expect("macos survey");

    let chrome = find_browser(&survey, BrowserId::Chrome);
    assert_eq!(
        chrome.binary_path,
        fixture
            .alternate_applications_dir
            .join("Google Chrome.app/Contents/MacOS/Google Chrome")
    );
}

fn find_browser(survey: &BrowserSurvey, id: BrowserId) -> &ah_browser_detect::BrowserSurveyEntry {
    survey
        .browsers
        .iter()
        .find(|browser| browser.id == id)
        .expect("browser present")
}

struct MacosFixture {
    _temp: TempDir,
    home_dir: PathBuf,
    applications_dir: PathBuf,
    alternate_applications_dir: PathBuf,
    default_browser_probe: StaticDefaultBrowserProbe,
}

impl MacosFixture {
    fn new() -> Self {
        let temp = TempDir::new().expect("tempdir");
        let root = temp.path();
        let home_dir = root.join("home");
        let applications_dir = root.join("Applications");
        let alternate_applications_dir = root.join("Applications-2");
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&applications_dir).unwrap();
        fs::create_dir_all(&alternate_applications_dir).unwrap();
        fs::create_dir_all(home_dir.join("Applications")).unwrap();

        write_version_script(
            &applications_dir.join("Google Chrome.app/Contents/MacOS/Google Chrome"),
            "Google Chrome 126.0.6478.114",
        );
        write_version_script(
            &applications_dir.join("Chromium.app/Contents/MacOS/Chromium"),
            "Chromium 125.0.6422.141",
        );
        write_version_script(
            &applications_dir.join("Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
            "Microsoft Edge 124.0.2478.97",
        );
        write_version_script(
            &applications_dir.join("Brave Browser.app/Contents/MacOS/Brave Browser"),
            "Brave Browser 127.1.67.134",
        );
        write_version_script(
            &applications_dir.join("Firefox.app/Contents/MacOS/firefox"),
            "Mozilla Firefox 128.0",
        );
        write_version_script(
            &applications_dir.join("Safari.app/Contents/MacOS/Safari"),
            "Safari 17.5",
        );

        let chrome_profile = home_dir.join("Library/Application Support/Google/Chrome/Default");
        create_chromium_cookie_db(&chrome_profile.join("Network/Cookies"));
        create_chromium_cookie_db(
            &home_dir.join("Library/Application Support/Chromium/Profile 1/Cookies"),
        );
        create_chromium_cookie_db(
            &home_dir.join("Library/Application Support/Microsoft Edge/Default/Cookies"),
        );
        create_chromium_cookie_db(
            &home_dir
                .join("Library/Application Support/BraveSoftware/Brave-Browser/Default/Cookies"),
        );

        let firefox_root = home_dir.join("Library/Application Support/Firefox");
        let firefox_profile = firefox_root.join("fixture.default-release");
        fs::create_dir_all(&firefox_profile).unwrap();
        fs::write(
            firefox_root.join("profiles.ini"),
            "[Profile0]\nName=default-release\nIsRelative=1\nPath=fixture.default-release\nDefault=1\n",
        )
        .unwrap();
        create_firefox_cookie_db(&firefox_profile.join("cookies.sqlite"));

        let safari_cookie_path = home_dir
            .join("Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies");
        fs::create_dir_all(safari_cookie_path.parent().expect("safari parent")).unwrap();
        fs::write(&safari_cookie_path, b"COOK\0\0\0\0").unwrap();
        let mut perms = fs::metadata(&safari_cookie_path).unwrap().permissions();
        perms.set_mode(0o000);
        fs::set_permissions(&safari_cookie_path, perms).unwrap();

        Self {
            _temp: temp,
            home_dir,
            applications_dir,
            alternate_applications_dir,
            default_browser_probe: StaticDefaultBrowserProbe::default()
                .with_default_browser("com.google.Chrome"),
        }
    }

    fn chrome_profile(&self) -> PathBuf {
        self.home_dir.join("Library/Application Support/Google/Chrome/Default")
    }

    fn context(&self) -> MacosDetectionContext<'_> {
        self.context_with_roots(vec![
            self.applications_dir.clone(),
            self.home_dir.join("Applications"),
        ])
    }

    fn context_with_roots(&self, applications_roots: Vec<PathBuf>) -> MacosDetectionContext<'_> {
        MacosDetectionContext::for_test(
            self.home_dir.clone(),
            applications_roots,
            &self.default_browser_probe,
        )
    }

    fn with_firefox_profile_outside_root(self) -> Self {
        let outside_profile = self.home_dir.join("outside-firefox-profile");
        fs::create_dir_all(&outside_profile).unwrap();
        create_firefox_cookie_db(&outside_profile.join("cookies.sqlite"));

        let firefox_root = self.home_dir.join("Library/Application Support/Firefox");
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

        let firefox_root = self.home_dir.join("Library/Application Support/Firefox");
        symlink(&outside_profile, firefox_root.join("escape-link")).unwrap();
        fs::write(
            firefox_root.join("profiles.ini"),
            "[Profile0]\nName=default-release\nIsRelative=1\nPath=fixture.default-release\nDefault=1\n\
             [Profile1]\nName=escaped-link\nIsRelative=1\nPath=escape-link\n",
        )
        .unwrap();
        self
    }

    fn with_firefox_profile_parent_dir_escape(self) -> Self {
        let outside_profile = self.home_dir.join("outside-firefox-parent-escape");
        fs::create_dir_all(&outside_profile).unwrap();
        create_firefox_cookie_db(&outside_profile.join("cookies.sqlite"));

        let firefox_root = self.home_dir.join("Library/Application Support/Firefox");
        fs::write(
            firefox_root.join("profiles.ini"),
            "[Profile0]\nName=default-release\nIsRelative=1\nPath=fixture.default-release\nDefault=1\n\
             [Profile1]\nName=escaped-parent\nIsRelative=1\nPath=../outside-firefox-parent-escape\n",
        )
        .unwrap();
        self
    }

    fn with_legacy_cookie_store_for_chrome(self) -> Self {
        create_chromium_cookie_db(&self.chrome_profile().join("Cookies"));
        self
    }

    fn with_broken_version_script(self, app_name: &str, binary_name: &str) -> Self {
        let binary_path = self
            .applications_dir
            .join(format!("{app_name}.app/Contents/MacOS/{binary_name}"));
        write_script(&binary_path, "#!/bin/sh\nexit 1\n");
        remove_info_plist(&binary_path);
        self
    }

    fn with_broken_application_binary(self, app_name: &str, binary_name: &str) -> Self {
        write_broken_symlink(
            &self
                .applications_dir
                .join(format!("{app_name}.app/Contents/MacOS/{binary_name}")),
        );
        self
    }

    fn with_alternate_root_version_script(
        self,
        app_name: &str,
        binary_name: &str,
        version: &str,
    ) -> Self {
        write_version_script(
            &self
                .alternate_applications_dir
                .join(format!("{app_name}.app/Contents/MacOS/{binary_name}")),
            version,
        );
        self
    }

    #[cfg(not(target_os = "macos"))]
    fn with_stderr_version_script(self, app_name: &str, binary_name: &str, version: &str) -> Self {
        write_script(
            &self
                .applications_dir
                .join(format!("{app_name}.app/Contents/MacOS/{binary_name}")),
            &format!("#!/bin/sh\necho '{version}' 1>&2\n"),
        );
        self
    }

    fn with_home_app_override(self, app_name: &str, binary_name: &str) -> Self {
        let root_binary = self
            .applications_dir
            .join(format!("{app_name}.app/Contents/MacOS/{binary_name}"));
        fs::remove_file(&root_binary).unwrap();
        let home_binary = self.home_dir.join(format!(
            "Applications/{app_name}.app/Contents/MacOS/{binary_name}"
        ));
        write_version_script(&home_binary, "Google Chrome 126.0.6478.114");
        self
    }

    fn with_legacy_safari_cookie_store_only(self) -> Self {
        let container_cookie_path = self
            .home_dir
            .join("Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies");
        fs::remove_file(&container_cookie_path).unwrap();

        let legacy_cookie_path = self.home_dir.join("Library/Cookies/Cookies.binarycookies");
        fs::create_dir_all(legacy_cookie_path.parent().expect("legacy safari parent")).unwrap();
        fs::write(&legacy_cookie_path, b"COOK\0\0\0\0").unwrap();
        let mut perms = fs::metadata(&legacy_cookie_path).unwrap().permissions();
        perms.set_mode(0o000);
        fs::set_permissions(&legacy_cookie_path, perms).unwrap();
        self
    }
}

fn write_version_script(path: &Path, version: &str) {
    write_script(path, &format!("#!/bin/sh\necho '{version}'\n"));
    write_info_plist(path, version);
}

fn write_script(path: &Path, script: &str) {
    fs::create_dir_all(path.parent().expect("binary parent")).unwrap();
    fs::write(path, script).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

fn write_info_plist(binary_path: &Path, version: &str) {
    let contents_dir =
        binary_path.parent().and_then(Path::parent).expect("bundle Contents directory");
    fs::create_dir_all(contents_dir).unwrap();
    fs::write(
        contents_dir.join("Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleShortVersionString</key>
  <string>{version}</string>
</dict>
</plist>
"#
        ),
    )
    .unwrap();
}

fn remove_info_plist(binary_path: &Path) {
    let plist_path = binary_path
        .parent()
        .and_then(Path::parent)
        .expect("bundle Contents directory")
        .join("Info.plist");
    let _ = fs::remove_file(plist_path);
}

fn write_broken_symlink(path: &Path) {
    fs::create_dir_all(path.parent().expect("binary parent")).unwrap();
    let _ = fs::remove_file(path);
    symlink(Path::new("/definitely/missing/browser-binary"), path).unwrap();
    remove_info_plist(path);
}

fn create_chromium_cookie_db(path: &Path) {
    fs::create_dir_all(path.parent().expect("chromium db parent")).unwrap();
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
            has_expires INTEGER NOT NULL DEFAULT 0,
            is_persistent INTEGER NOT NULL DEFAULT 0,
            priority INTEGER NOT NULL DEFAULT 1,
            samesite INTEGER NOT NULL DEFAULT -1,
            source_scheme INTEGER NOT NULL DEFAULT 2,
            source_port INTEGER NOT NULL DEFAULT -1,
            last_update_utc INTEGER NOT NULL DEFAULT 0,
            source_type INTEGER NOT NULL DEFAULT 0,
            has_cross_site_ancestor INTEGER NOT NULL DEFAULT 0
        );",
    )
    .unwrap();
}

fn create_firefox_cookie_db(path: &Path) {
    fs::create_dir_all(path.parent().expect("firefox db parent")).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE moz_cookies (
            id INTEGER PRIMARY KEY,
            originAttributes TEXT NOT NULL DEFAULT '',
            name TEXT NOT NULL,
            value TEXT NOT NULL,
            host TEXT NOT NULL,
            path TEXT NOT NULL,
            expiry INTEGER NOT NULL,
            lastAccessed INTEGER NOT NULL DEFAULT 0,
            creationTime INTEGER NOT NULL DEFAULT 0,
            isSecure INTEGER NOT NULL DEFAULT 0,
            isHttpOnly INTEGER NOT NULL DEFAULT 0,
            inBrowserElement INTEGER NOT NULL DEFAULT 0,
            sameSite INTEGER NOT NULL DEFAULT 0,
            rawSameSite INTEGER NOT NULL DEFAULT 0,
            schemeMap INTEGER NOT NULL DEFAULT 0
        );",
    )
    .unwrap();
}
