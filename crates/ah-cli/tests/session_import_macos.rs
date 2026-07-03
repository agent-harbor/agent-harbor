// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "macos")]

use aes::Aes128;
use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use ah_browser_detect::{
    BrowserFamily, BrowserId, BrowserProfileSurvey, BrowserSurvey, BrowserSurveyEntry,
    CookieStoreScheme, ImportBlocker, ImportCapability,
};
use ah_cli::cloud_coding::ChatService;
use ah_cli::login_acquisition::{
    AcquisitionOutcome, ImportAttempt, InteractiveLoginRequest, InteractiveLoginResult,
    LoginAcquisitionOrchestrator, LoginAcquisitionRuntime, LoginAcquisitionTrigger, LoginCheck,
    LoginSurface, NoopProgressReporter, expected_session_domains, has_valid_imported_session,
};
use anyhow::{Result, bail};
use async_trait::async_trait;
use browser_credentials_migration::{CookieReader, chromium::ChromiumCookieStore};
use cbc::Encryptor;
use pbkdf2::pbkdf2_hmac;
use rusqlite::{Connection, params};
use sha1::Sha1;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const CHROMIUM_UNIX_EPOCH_OFFSET_MICROS: i64 = 11_644_473_600_000_000;
const FUTURE_COOKIE_EXPIRY_UNIX_SECS: i64 = 4_102_444_800;

#[test]
fn import_macos_chromium_safari_firefox() {
    let fixture = ImportFixture::new();
    let runtime = ImportHarnessRuntime::new(fixture.survey());
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let mut reporter = NoopProgressReporter;

    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let chatgpt = rt
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::ChatGpt,
                    fixture.target_profile_root(),
                    LoginAcquisitionTrigger::InitialAuthentication,
                    &mut reporter,
                )
                .await
        })
        .expect("chatgpt import succeeds");
    assert_imported(chatgpt, ChatService::ChatGpt);

    let claude = rt
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::Claude,
                    fixture.target_profile_root(),
                    LoginAcquisitionTrigger::InitialAuthentication,
                    &mut reporter,
                )
                .await
        })
        .expect("claude import succeeds");
    assert_imported(claude, ChatService::Claude);

    let target_store =
        ChromiumCookieStore::new(fixture.target_profile_root().join("browsers/chromium"));
    let target_cookies = target_store
        .read_cookies(&[".chatgpt.com", ".openai.com", ".claude.ai"])
        .expect("read target cookies");
    assert!(has_valid_imported_session(
        &target_cookies,
        ChatService::ChatGpt
    ));
    assert!(has_valid_imported_session(
        &target_cookies,
        ChatService::Claude
    ));
}

#[test]
fn import_macos_falls_back_past_blocked_safari_to_firefox() {
    let fixture = ImportFixture::new();
    fixture.expire_chrome_chatgpt_cookie();
    let runtime =
        ImportHarnessRuntime::new(fixture.survey_with_safari_default_and_chrome_expired());
    let orchestrator = LoginAcquisitionOrchestrator::new(runtime);
    let mut reporter = NoopProgressReporter;

    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let claude = rt
        .block_on(async {
            orchestrator
                .ensure_authenticated(
                    ChatService::Claude,
                    fixture.target_profile_root(),
                    LoginAcquisitionTrigger::InitialAuthentication,
                    &mut reporter,
                )
                .await
        })
        .expect("claude import succeeds via firefox fallback");

    assert_imported(claude, ChatService::Claude);

    let target_store =
        ChromiumCookieStore::new(fixture.target_profile_root().join("browsers/chromium"));
    let target_cookies = target_store
        .read_cookies(&[".chatgpt.com", ".openai.com", ".claude.ai"])
        .expect("read target cookies");
    assert!(
        !has_valid_imported_session(&target_cookies, ChatService::ChatGpt),
        "expired Chromium cookies should not be imported"
    );
    assert!(has_valid_imported_session(
        &target_cookies,
        ChatService::Claude
    ));
}

fn assert_imported(outcome: AcquisitionOutcome, service: ChatService) {
    assert_eq!(outcome.service, service);
    assert!(
        outcome.imported,
        "expected {service} session import to succeed"
    );
    assert!(
        outcome.browser.is_none(),
        "interactive fallback should not run"
    );
}

struct ImportHarnessRuntime {
    survey: BrowserSurvey,
    default_runtime: ah_cli::login_acquisition::DefaultLoginAcquisitionRuntime,
}

impl ImportHarnessRuntime {
    fn new(survey: BrowserSurvey) -> Self {
        Self {
            survey,
            default_runtime: ah_cli::login_acquisition::DefaultLoginAcquisitionRuntime::new(),
        }
    }
}

#[async_trait]
impl LoginAcquisitionRuntime for ImportHarnessRuntime {
    async fn verify_login(&self, service: ChatService, profile_path: &Path) -> Result<LoginCheck> {
        let target_dir = profile_path.join("browsers/chromium");
        let target_store = ChromiumCookieStore::new(&target_dir);
        if !target_store.is_accessible() {
            return Ok(LoginCheck {
                authenticated: false,
                username: None,
                status: "logged-out".to_string(),
            });
        }
        let cookies = target_store.read_cookies(expected_session_domains(service))?;
        let authenticated = has_valid_imported_session(&cookies, service);
        Ok(LoginCheck {
            authenticated,
            username: None,
            status: if authenticated {
                "authenticated".to_string()
            } else {
                "logged-out".to_string()
            },
        })
    }

    async fn survey_browsers(&self) -> Result<BrowserSurvey> {
        Ok(self.survey.clone())
    }

    async fn select_login_surface(&self) -> Result<LoginSurface> {
        Ok(LoginSurface::RemoteView)
    }

    async fn import_session(
        &self,
        service: ChatService,
        profile_path: &Path,
        survey: &BrowserSurvey,
    ) -> Result<ImportAttempt> {
        self.default_runtime.import_session(service, profile_path, survey).await
    }

    async fn acquire_interactively(
        &self,
        _request: InteractiveLoginRequest,
    ) -> Result<InteractiveLoginResult> {
        bail!("interactive fallback should not be needed in this fixture test")
    }
}

struct ImportFixture {
    _temp: TempDir,
    source_root: PathBuf,
    target_root: PathBuf,
}

impl ImportFixture {
    fn new() -> Self {
        let temp = TempDir::new().expect("tempdir");
        let source_root = temp.path().join("source");
        let target_root = temp.path().join("target-profile");
        std::fs::create_dir_all(&source_root).expect("source root");
        std::fs::create_dir_all(&target_root).expect("target root");

        let chrome_profile = source_root.join("chrome/Default");
        create_chromium_cookie_db(
            &chrome_profile.join("Network/Cookies"),
            &[(
                ".chatgpt.com",
                "__Secure-next-auth.session-token",
                "chatgpt-session",
            )],
        );

        let firefox_profile = source_root.join("firefox/default-release");
        create_firefox_cookie_db(
            &firefox_profile.join("cookies.sqlite"),
            &[(".claude.ai", "sessionKey", "claude-session")],
        );

        let safari_cookie_path = source_root.join("safari/Cookies.binarycookies");
        std::fs::create_dir_all(safari_cookie_path.parent().expect("safari parent"))
            .expect("mkdir safari");
        std::fs::write(&safari_cookie_path, b"COOK").expect("safari fixture");

        Self {
            _temp: temp,
            source_root,
            target_root,
        }
    }

    fn target_profile_root(&self) -> PathBuf {
        self.target_root.clone()
    }

    fn survey(&self) -> BrowserSurvey {
        BrowserSurvey {
            browsers: vec![
                self.chrome_entry(true),
                self.safari_entry(false),
                self.firefox_entry(false),
            ],
        }
    }

    fn survey_with_safari_default_and_chrome_expired(&self) -> BrowserSurvey {
        BrowserSurvey {
            browsers: vec![
                self.safari_entry(true),
                self.chrome_entry(false),
                self.firefox_entry(false),
            ],
        }
    }

    fn chrome_entry(&self, is_default: bool) -> BrowserSurveyEntry {
        BrowserSurveyEntry {
            id: BrowserId::Chrome,
            family: BrowserFamily::Chromium,
            display_name: "Google Chrome".to_string(),
            binary_path: PathBuf::from(
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            ),
            version: "126.0.0.0".to_string(),
            is_default,
            profiles: vec![BrowserProfileSurvey {
                profile_name: "Default".to_string(),
                profile_dir: self.source_root.join("chrome/Default"),
                cookie_store_path: self.source_root.join("chrome/Default/Network/Cookies"),
                oscrypt: CookieStoreScheme::ChromiumMacosKeychain,
                import_capability: ImportCapability {
                    can_import: true,
                    blocked_by: None,
                },
            }],
        }
    }

    fn safari_entry(&self, is_default: bool) -> BrowserSurveyEntry {
        BrowserSurveyEntry {
            id: BrowserId::Safari,
            family: BrowserFamily::Safari,
            display_name: "Safari".to_string(),
            binary_path: PathBuf::from("/Applications/Safari.app/Contents/MacOS/Safari"),
            version: "17.5".to_string(),
            is_default,
            profiles: vec![BrowserProfileSurvey {
                profile_name: "Default".to_string(),
                profile_dir: self.source_root.join("safari"),
                cookie_store_path: self.source_root.join("safari/Cookies.binarycookies"),
                oscrypt: CookieStoreScheme::SafariBinaryCookies,
                import_capability: ImportCapability {
                    can_import: false,
                    blocked_by: Some(ImportBlocker::FullDiskAccessRequired),
                },
            }],
        }
    }

    fn firefox_entry(&self, is_default: bool) -> BrowserSurveyEntry {
        BrowserSurveyEntry {
            id: BrowserId::Firefox,
            family: BrowserFamily::Firefox,
            display_name: "Firefox".to_string(),
            binary_path: PathBuf::from("/Applications/Firefox.app/Contents/MacOS/firefox"),
            version: "128.0".to_string(),
            is_default,
            profiles: vec![BrowserProfileSurvey {
                profile_name: "default-release".to_string(),
                profile_dir: self.source_root.join("firefox/default-release"),
                cookie_store_path: self.source_root.join("firefox/default-release/cookies.sqlite"),
                oscrypt: CookieStoreScheme::FirefoxSqlitePlaintext,
                import_capability: ImportCapability {
                    can_import: true,
                    blocked_by: None,
                },
            }],
        }
    }

    fn expire_chrome_chatgpt_cookie(&self) {
        let cookie_db = self.source_root.join("chrome/Default/Network/Cookies");
        let conn = Connection::open(cookie_db).expect("open chromium db");
        conn.execute(
            "UPDATE cookies SET expires_utc = ?1 WHERE host_key = ?2 AND name = ?3",
            params![
                chromium_expires_utc_from_unix(1),
                ".chatgpt.com",
                "__Secure-next-auth.session-token"
            ],
        )
        .expect("expire chrome chatgpt cookie");
    }
}

fn create_chromium_cookie_db(path: &Path, cookies: &[(&str, &str, &str)]) {
    std::fs::create_dir_all(path.parent().expect("chromium db parent")).expect("mkdir chromium");
    let conn = Connection::open(path).expect("open chromium db");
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
    .expect("chromium schema");

    for (host, name, value) in cookies {
        let encrypted_value = encrypt_macos_chromium_cookie_value(value);
        conn.execute(
            "INSERT INTO cookies (
                creation_utc, host_key, name, value, encrypted_value, path, expires_utc,
                is_secure, is_httponly, last_access_utc, has_expires, is_persistent,
                priority, samesite, source_scheme, source_port, last_update_utc,
                source_type, has_cross_site_ancestor
            ) VALUES (?1, ?2, ?3, '', ?4, '/', ?5, 1, 1, 0, 1, 1, 1, 1, 2, -1, 0, 0, 0)",
            params![
                0i64,
                host,
                name,
                encrypted_value,
                chromium_expires_utc_from_unix(FUTURE_COOKIE_EXPIRY_UNIX_SECS)
            ],
        )
        .expect("insert chromium cookie");
    }
}

fn chromium_expires_utc_from_unix(unix_seconds: i64) -> i64 {
    CHROMIUM_UNIX_EPOCH_OFFSET_MICROS + unix_seconds.saturating_mul(1_000_000)
}

fn encrypt_macos_chromium_cookie_value(value: &str) -> Vec<u8> {
    let mut key = [0u8; 16];
    pbkdf2_hmac::<Sha1>(b"peanuts", b"saltysalt", 1003, &mut key);

    let iv = [b' '; 16];
    let cipher = Encryptor::<Aes128>::new(&key.into(), &iv.into());
    let mut plaintext = value.as_bytes().to_vec();
    let plaintext_len = plaintext.len();
    let block_size = 16;
    plaintext.resize(plaintext_len + block_size, 0);
    let ciphertext = cipher
        .encrypt_padded_mut::<Pkcs7>(&mut plaintext, plaintext_len)
        .expect("encrypt macOS chromium cookie fixture")
        .to_vec();

    let mut encoded = b"v10".to_vec();
    encoded.extend_from_slice(&ciphertext);
    encoded
}

fn create_firefox_cookie_db(path: &Path, cookies: &[(&str, &str, &str)]) {
    std::fs::create_dir_all(path.parent().expect("firefox db parent")).expect("mkdir firefox");
    let conn = Connection::open(path).expect("open firefox db");
    conn.execute_batch(
        "CREATE TABLE moz_cookies (
            id INTEGER PRIMARY KEY,
            originAttributes TEXT NOT NULL DEFAULT '',
            name TEXT NOT NULL,
            value TEXT NOT NULL,
            host TEXT NOT NULL,
            path TEXT NOT NULL DEFAULT '/',
            expiry INTEGER NOT NULL DEFAULT 0,
            lastAccessed INTEGER NOT NULL DEFAULT 0,
            creationTime INTEGER NOT NULL DEFAULT 0,
            isSecure INTEGER NOT NULL DEFAULT 1,
            isHttpOnly INTEGER NOT NULL DEFAULT 1,
            inBrowserElement INTEGER NOT NULL DEFAULT 0,
            sameSite INTEGER NOT NULL DEFAULT 1,
            rawSameSite INTEGER NOT NULL DEFAULT 1,
            schemeMap INTEGER NOT NULL DEFAULT 0
        );",
    )
    .expect("firefox schema");

    for (host, name, value) in cookies {
        conn.execute(
            "INSERT INTO moz_cookies (
                originAttributes, name, value, host, path, expiry, lastAccessed,
                creationTime, isSecure, isHttpOnly, sameSite, rawSameSite, schemeMap
            ) VALUES ('', ?1, ?2, ?3, '/', 4102444800, 0, 0, 1, 1, 1, 1, 0)",
            params![name, value, host],
        )
        .expect("insert firefox cookie");
    }
}
