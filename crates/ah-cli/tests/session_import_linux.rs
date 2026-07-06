// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "linux")]

use ah_browser_detect::{
    BrowserFamily, BrowserId, BrowserProfileSurvey, BrowserSurvey, BrowserSurveyEntry,
    CookieStoreScheme, ImportCapability,
};
use ah_cli::cloud_coding::ChatService;
use ah_cli::login_acquisition::{
    EnsureAuthOutcome, ImportAttempt, InteractiveLoginRequest, InteractiveLoginResult,
    LoginAcquisitionOrchestrator, LoginAcquisitionRuntime, LoginAcquisitionTrigger, LoginCheck,
    LoginSurface, NoopProgressReporter, expected_session_domains, has_valid_imported_session,
};
use anyhow::{Result, bail};
use async_trait::async_trait;
use browser_credentials_migration::{Cookie, CookieReader, chromium::ChromiumCookieStore};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

#[test]
fn import_linux_chromium_firefox_fixtures() {
    let fixture = ImportFixture::new();
    let survey = fixture.survey();
    let runtime = ImportHarnessRuntime::new(survey);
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
    assert!(has_valid_session(&target_cookies, ChatService::ChatGpt));
    assert!(has_valid_session(&target_cookies, ChatService::Claude));
}

fn assert_imported(outcome: EnsureAuthOutcome, service: ChatService) {
    // The fast path's session import must recover an authenticated session, so
    // no LoginRequest is raised (the M1 fallback tail never runs).
    let outcome = match outcome {
        EnsureAuthOutcome::Authenticated(acq) => acq,
        EnsureAuthOutcome::LoginRequestRaised(id) => {
            panic!("expected {service} import to authenticate, but a login request {id} was raised")
        }
    };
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
        let cookies = target_store.read_cookies(service_domains(service))?;
        let authenticated = has_valid_session(&cookies, service);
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

    async fn raise_login_request(
        &self,
        _service: ChatService,
        _profile_path: &Path,
        _trigger: LoginAcquisitionTrigger,
        _surface: LoginSurface,
    ) -> Result<String> {
        bail!("raising a login request should not be needed in this fixture test")
    }

    async fn poll_login_request_until_done(
        &self,
        _request_id: &str,
        _timeout: std::time::Duration,
    ) -> Result<()> {
        bail!("polling a login request should not be needed in this fixture test")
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
            &chrome_profile.join("Cookies"),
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
                BrowserSurveyEntry {
                    id: BrowserId::Chrome,
                    family: BrowserFamily::Chromium,
                    display_name: "Google Chrome".to_string(),
                    binary_path: PathBuf::from("/usr/bin/google-chrome"),
                    version: "126.0.0.0".to_string(),
                    is_default: true,
                    profiles: vec![BrowserProfileSurvey {
                        profile_name: "Default".to_string(),
                        profile_dir: self.source_root.join("chrome/Default"),
                        cookie_store_path: self.source_root.join("chrome/Default/Cookies"),
                        oscrypt: CookieStoreScheme::ChromiumBasic,
                        import_capability: ImportCapability {
                            can_import: true,
                            blocked_by: None,
                        },
                    }],
                },
                BrowserSurveyEntry {
                    id: BrowserId::Firefox,
                    family: BrowserFamily::Firefox,
                    display_name: "Firefox".to_string(),
                    binary_path: PathBuf::from("/usr/bin/firefox"),
                    version: "128.0".to_string(),
                    is_default: false,
                    profiles: vec![BrowserProfileSurvey {
                        profile_name: "default-release".to_string(),
                        profile_dir: self.source_root.join("firefox/default-release"),
                        cookie_store_path: self
                            .source_root
                            .join("firefox/default-release/cookies.sqlite"),
                        oscrypt: CookieStoreScheme::FirefoxSqlitePlaintext,
                        import_capability: ImportCapability {
                            can_import: true,
                            blocked_by: None,
                        },
                    }],
                },
            ],
        }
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
    .expect("chromium schema");

    for (host, name, value) in cookies {
        conn.execute(
            "INSERT INTO cookies (
                creation_utc, host_key, name, value, encrypted_value, path, expires_utc,
                is_secure, is_httponly, last_access_utc, has_expires, is_persistent,
                priority, samesite, source_scheme, source_port, last_update_utc,
                source_type, has_cross_site_ancestor
            ) VALUES (?1, ?2, ?3, ?4, x'', '/', 0, 1, 1, 0, 0, 0, 1, 1, 2, -1, 0, 0, 0)",
            params![0i64, host, name, value],
        )
        .expect("insert chromium cookie");
    }
}

fn create_firefox_cookie_db(path: &Path, cookies: &[(&str, &str, &str)]) {
    std::fs::create_dir_all(path.parent().expect("firefox db parent")).expect("mkdir firefox");
    let conn = Connection::open(path).expect("open firefox db");
    conn.execute_batch(
        "CREATE TABLE moz_cookies (
            host TEXT NOT NULL,
            name TEXT NOT NULL,
            value TEXT NOT NULL,
            path TEXT NOT NULL DEFAULT '/',
            expiry INTEGER NOT NULL DEFAULT 0,
            isSecure INTEGER NOT NULL DEFAULT 1,
            isHttpOnly INTEGER NOT NULL DEFAULT 1,
            sameSite INTEGER NOT NULL DEFAULT 1,
            creationTime INTEGER NOT NULL DEFAULT 0,
            lastAccessed INTEGER NOT NULL DEFAULT 0
        );",
    )
    .expect("firefox schema");

    for (host, name, value) in cookies {
        conn.execute(
            "INSERT INTO moz_cookies (
                host, name, value, path, expiry, isSecure, isHttpOnly, sameSite,
                creationTime, lastAccessed
            ) VALUES (?1, ?2, ?3, '/', 0, 1, 1, 1, 0, 0)",
            params![host, name, value],
        )
        .expect("insert firefox cookie");
    }
}

fn service_domains(service: ChatService) -> &'static [&'static str] {
    expected_session_domains(service)
}

fn has_valid_session(cookies: &[Cookie], service: ChatService) -> bool {
    has_valid_imported_session(cookies, service)
}
