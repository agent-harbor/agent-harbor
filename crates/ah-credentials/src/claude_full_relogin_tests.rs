// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the unattended re-login of a held Claude full login.
//!
//! # Mocks, and why each is needed
//!
//! - **The provider** is the in-process hermetic mock `ah-cred-test-server`
//!   (`claude_oauth`), shared with the mint's unit tests
//!   ([`crate::claude_full_login::tests::Provider`]). It revokes token
//!   families on demand, which a real Claude account cannot be made to do,
//!   and no test may present a token to Anthropic.
//! - **The browser** is [`Scripted`], a [`ReloginDriver`] whose mint is the
//!   mint unit tests' plain-HTTP consent stand-in and whose email sign-in
//!   flips the mock's signed-in account (or fails as told). These tests are
//!   about the order of the steps, the account check and custody; the real
//!   browser path (CDP consent, the headed email-login window, the mail
//!   channel) is covered end to end by
//!   `crates/ah-cli/tests/credentials_full_login_cld_m1.rs`.
//! - **The credential store** is a real registry in a temporary directory
//!   with an invented vault device id.

use super::*;
use crate::claude_full_login::tests::{Behaviour, HttpConsent, Provider, Store, alice, bob};
use crate::claude_full_login::{DEFAULT_LAUNCH_MARGIN, account_fingerprint, mint_full_login};
use crate::types::AccountStatus;
use ah_cred_test_server::claude_oauth::ClaudeOauthAccount;
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// What the email sign-in of [`Scripted`] does.
#[derive(Clone)]
enum SignIn {
    /// Signs the mock in to this account.
    As(ClaudeOauthAccount),
    /// Reports the profile already signed in and changes nothing.
    AlreadySignedIn,
    /// Fails with this code.
    Fails(&'static str),
}

/// The scripted [`ReloginDriver`] (module header).
struct Scripted<'a> {
    provider: &'a Provider,
    sign_in: SignIn,
    /// How many mints answer `ReauthRequired` before the consent page (the
    /// live claude.ai sends a signed-in profile to `/login?reauth=1`).
    reauth_mints: usize,
    calls: Arc<Mutex<Vec<&'static str>>>,
}

impl<'a> Scripted<'a> {
    fn new(provider: &'a Provider, sign_in: SignIn) -> Self {
        Self {
            provider,
            sign_in,
            reauth_mints: 0,
            calls: Arc::default(),
        }
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl ReloginDriver for Scripted<'_> {
    async fn mint(
        &mut self,
        request: &FullLoginRequest,
    ) -> Result<MintedFullLogin, FullLoginError> {
        self.calls.lock().unwrap().push("mint");
        if self.reauth_mints > 0 {
            self.reauth_mints -= 1;
            return Err(FullLoginError::ReauthRequired(
                "the sign-in page of the mock".to_string(),
            ));
        }
        mint_full_login(&mut HttpConsent::new(Behaviour::Honest), request).await
    }

    async fn sign_in(&mut self, force: bool) -> Result<SignInOutcome, SignInFailure> {
        self.calls
            .lock()
            .unwrap()
            .push(if force { "sign-in-forced" } else { "sign-in" });
        match &self.sign_in {
            SignIn::As(account) => {
                self.provider.sign_in(Some(account.clone()));
                Ok(SignInOutcome::SignedIn)
            }
            SignIn::AlreadySignedIn => Ok(SignInOutcome::AlreadySignedIn),
            SignIn::Fails(code) => Err(SignInFailure {
                code: (*code).to_string(),
                message: "no sign-in mail arrived".to_string(),
            }),
        }
    }
}

/// A held full login of alice under `work`, whose token family the provider
/// then revokes (the refresh token is refused from now on).
async fn dead_held_login(provider: &Provider, store: &Store) -> (Account, Value) {
    let minted = mint_full_login(
        &mut HttpConsent::new(Behaviour::Honest),
        &provider.request(),
    )
    .await
    .expect("mint");
    let (held, _) = store_full_login(&store.config, "work", &minted, false).await.unwrap();
    provider.state.revoke_claude_oauth_families();
    // A launch's refresh meets the refusal and records the dead login.
    let error = materialize(
        &store.config,
        &held,
        &config_dir(store),
        ALWAYS_DUE,
        &provider.endpoints().refresh_endpoints(None).unwrap(),
    )
    .await
    .unwrap_err();
    assert!(needs_relogin(&error), "{error}");
    assert_eq!(store.entry("work").await.status, AccountStatus::Expired);
    let stored = store.stored("work").await;
    (held, stored)
}

fn config_dir(store: &Store) -> std::path::PathBuf {
    store._dir.path().join("claude-config/work")
}

/// A margin that makes every token due, so materialize always refreshes.
const ALWAYS_DUE: Duration = Duration::from_secs(48 * 3600);

/// `expired_session_relogs_through_email_channel` (CLD-M1), at the library
/// level: a dead held login, a signed-out profile, the email sign-in, a
/// second mint, a re-authentication and a working materialization.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dead_login_relogs_through_the_email_channel_and_materializes() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    let (held, before) = dead_held_login(&provider, &store).await;
    let endpoints = provider.endpoints().refresh_endpoints(None).unwrap();
    let dir = config_dir(&store);

    // The launch sees the dead login and, without a driver, opens nothing.
    let error = materialize_or_relogin(&store.config, &held, &dir, ALWAYS_DUE, &endpoints, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ReloginError::FullLogin(e) if needs_relogin(e)),
        "{error}"
    );
    assert_eq!(store.entry("work").await.status, AccountStatus::Expired);
    assert!(!dir.join(crate::claude_full_login::CREDENTIALS_FILE).exists());

    // The browser session has expired too.
    provider.sign_in(None);
    let mut driver = Scripted::new(&provider, SignIn::As(alice()));
    let request = provider.request();
    let (materialized, report) = materialize_or_relogin(
        &store.config,
        &held,
        &dir,
        ALWAYS_DUE,
        &endpoints,
        Some((&mut driver, &request)),
    )
    .await
    .expect("re-login");
    assert_eq!(driver.calls(), ["mint", "sign-in", "mint"]);
    let report = report.expect("a re-login ran");
    assert!(report.signed_in_by_email);
    assert_eq!(report.outcome, StoreOutcome::Reauthenticated);
    assert_eq!(
        report.account_fingerprint,
        short_fingerprint(&account_fingerprint(&alice().account_uuid))
    );

    let entry = store.entry("work").await;
    assert_eq!(entry.status, AccountStatus::Active);
    assert!(entry.holder.as_ref().unwrap().last_refresh_error.is_empty());
    let after = store.stored("work").await;
    assert_ne!(
        after["claudeAiOauth"]["refreshToken"], before["claudeAiOauth"]["refreshToken"],
        "a new token family"
    );
    let written: Value =
        serde_json::from_slice(&std::fs::read(&materialized.credentials_file).unwrap()).unwrap();
    assert_eq!(
        written["claudeAiOauth"]["refreshToken"],
        crate::claude_full_login::REFRESH_TOKEN_PLACEHOLDER
    );
    let access = written["claudeAiOauth"]["accessToken"].as_str().unwrap();
    assert_eq!(provider.sessions_status(access).await, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_in_profile_relogs_without_mail() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    dead_held_login(&provider, &store).await;
    let mut driver = Scripted::new(&provider, SignIn::Fails("must-not-run"));
    let report = relogin(&store.config, "work", &mut driver, &provider.request())
        .await
        .expect("re-login");
    assert_eq!(driver.calls(), ["mint"]);
    assert!(!report.signed_in_by_email);
    assert_eq!(report.outcome, StoreOutcome::Reauthenticated);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sign_in_to_another_account_stores_nothing() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    let (_, before) = dead_held_login(&provider, &store).await;
    provider.sign_in(None);
    let mut driver = Scripted::new(&provider, SignIn::As(bob()));
    let error = relogin(&store.config, "work", &mut driver, &provider.request())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "wrong-account", "{error}");
    assert_eq!(driver.calls(), ["mint", "sign-in", "mint"]);
    assert_eq!(store.stored("work").await, before, "nothing was stored");
    // The account stays dead for the next attempt.
    assert_eq!(store.entry("work").await.status, AccountStatus::Expired);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_email_sign_in_stores_nothing() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    let (_, before) = dead_held_login(&provider, &store).await;
    provider.sign_in(None);
    let mut driver = Scripted::new(&provider, SignIn::Fails("no-login-mail"));
    let error = relogin(&store.config, "work", &mut driver, &provider.request())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "sign-in-no-login-mail", "{error}");
    assert_eq!(driver.calls(), ["mint", "sign-in"]);
    assert_eq!(store.stored("work").await, before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disagreeing_pages_are_not_retried() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    dead_held_login(&provider, &store).await;
    provider.sign_in(None);
    let mut driver = Scripted::new(&provider, SignIn::AlreadySignedIn);
    let error = relogin(&store.config, "work", &mut driver, &provider.request())
        .await
        .unwrap_err();
    assert_eq!(error, ReloginError::StillSignedOut);
    assert_eq!(driver.calls(), ["mint", "sign-in"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relogin_checks_custody_and_the_account_before_any_browser() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    dead_held_login(&provider, &store).await;

    // An assertion naming another account than the one recorded.
    let mut request = provider.request();
    request.expected_account = Some(account_fingerprint(&bob().account_uuid));
    let mut driver = Scripted::new(&provider, SignIn::As(alice()));
    let error = relogin(&store.config, "work", &mut driver, &request).await.unwrap_err();
    assert_eq!(error.code(), "wrong-account", "{error}");
    assert!(driver.calls().is_empty());

    // No such account.
    let error = relogin(&store.config, "nobody", &mut driver, &provider.request())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "not-held", "{error}");

    // Held by another device.
    let mut registry = load_registry(&store.config).await.unwrap();
    registry
        .accounts
        .iter_mut()
        .find(|a| a.name == "work")
        .unwrap()
        .holder
        .as_mut()
        .unwrap()
        .device = "another-device".into();
    crate::storage::save_registry(&store.config, &registry).await.unwrap();
    let error = relogin(&store.config, "work", &mut driver, &provider.request())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "not-held", "{error}");
    assert!(driver.calls().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_login_materializes_without_the_driver() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    let minted = mint_full_login(
        &mut HttpConsent::new(Behaviour::Honest),
        &provider.request(),
    )
    .await
    .unwrap();
    let (held, _) = store_full_login(&store.config, "work", &minted, false).await.unwrap();
    let mut driver = Scripted::new(&provider, SignIn::Fails("must-not-run"));
    let request = provider.request();
    let (_, report) = materialize_or_relogin(
        &store.config,
        &held,
        &config_dir(&store),
        DEFAULT_LAUNCH_MARGIN,
        &provider.endpoints().refresh_endpoints(None).unwrap(),
        Some((&mut driver, &request)),
    )
    .await
    .unwrap();
    assert!(report.is_none());
    assert!(driver.calls().is_empty());
}

#[test]
fn only_permanent_refresh_failures_need_a_relogin() {
    use crate::held::HeldFailure;
    let refresh = |failure| FullLoginError::Refresh(failure);
    assert!(needs_relogin(&refresh(HeldFailure::NeedsLogin {
        reason: "invalid_grant".into()
    })));
    assert!(needs_relogin(&refresh(HeldFailure::ReuseDetected)));
    assert!(!needs_relogin(&refresh(HeldFailure::RefreshUnavailable {
        retry_after: Duration::from_secs(60),
        reason: "timeout".into(),
    })));
    assert!(!needs_relogin(&FullLoginError::NoVaultDevice));
    // Operator decision 2026-11-26: no trusted device is enrolled, so a
    // trusted-device refusal is reported, never answered with a re-login.
    assert!(!needs_relogin(&refresh(
        HeldFailure::TrustedDeviceRequired {
            refusal: "untrusted_device".into()
        }
    )));
    assert!(!needs_relogin(&FullLoginError::TrustedDeviceRequired(
        "untrusted_device".into()
    )));
}

/// Review finding 5 of PR 713 (cloud-mgr's question 6): a re-login that
/// keeps failing cannot loop against claude.ai or the mail channel. After a
/// failed attempt the next waits (15 minutes, doubling to 24 hours), the
/// operator's reset clears the wait but not the mail count, and at most three
/// login mails are requested per account in any 24 hours.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_relogin_backs_off_and_caps_the_login_mail() {
    assert_eq!(relogin_backoff(0), Duration::ZERO);
    assert_eq!(relogin_backoff(1), Duration::from_secs(15 * 60));
    assert_eq!(relogin_backoff(2), Duration::from_secs(30 * 60));
    assert_eq!(relogin_backoff(7), Duration::from_secs(16 * 3600));
    assert_eq!(relogin_backoff(8), RELOGIN_BACKOFF_MAX);
    assert_eq!(relogin_backoff(u32::MAX), RELOGIN_BACKOFF_MAX);

    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    let (held, _) = dead_held_login(&provider, &store).await;
    provider.sign_in(None);

    // 1. The first attempt fails at the mail step and is recorded.
    let mut driver = Scripted::new(&provider, SignIn::Fails("no-login-mail"));
    let error = relogin(&store.config, "work", &mut driver, &provider.request())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "sign-in-no-login-mail");
    let attempts = read_relogin_attempts(&store.config, &held).await;
    assert_eq!(attempts.consecutive_failures, 1);
    assert_eq!(attempts.email_sign_ins.len(), 1);

    // 2. A launch right after it opens no browser: the backoff refuses it,
    //    through materialize_or_relogin too.
    let mut driver = Scripted::new(&provider, SignIn::As(alice()));
    let error = relogin(&store.config, "work", &mut driver, &provider.request())
        .await
        .unwrap_err();
    assert!(
        matches!(error, ReloginError::Backoff { failures: 1, .. }),
        "{error}"
    );
    assert_eq!(error.code(), "relogin-backoff");
    let request = provider.request();
    let error = materialize_or_relogin(
        &store.config,
        &held,
        &config_dir(&store),
        ALWAYS_DUE,
        &provider.endpoints().refresh_endpoints(None).unwrap(),
        Some((&mut driver, &request)),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), "relogin-backoff");
    assert!(driver.calls().is_empty(), "no browser, no mail");
    let path = relogin_attempts_path(&store.config, &held).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(!std::fs::read_to_string(&path).unwrap().contains("sk-ant"));

    // 3. Three mails already requested today: the reset clears the wait, but
    //    the cap refuses a fourth mail, and that refusal is not a failure.
    let mut attempts = read_relogin_attempts(&store.config, &held).await;
    let now = Utc::now();
    attempts.email_sign_ins = vec![
        now - chrono::Duration::hours(25),
        now - chrono::Duration::hours(3),
        now - chrono::Duration::hours(2),
        now - chrono::Duration::hours(1),
    ];
    std::fs::write(&path, serde_json::to_vec(&attempts).unwrap()).unwrap();
    reset_relogin_backoff(&store.config, &held).await.unwrap();
    let mut driver = Scripted::new(&provider, SignIn::As(alice()));
    let error = relogin(&store.config, "work", &mut driver, &provider.request())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "relogin-mail-cap", "{error}");
    assert_eq!(
        driver.calls(),
        ["mint"],
        "the mint saw the profile signed out; no mail"
    );
    let after = read_relogin_attempts(&store.config, &held).await;
    assert_eq!(after.consecutive_failures, 0);
    assert_eq!(
        after.email_sign_ins.len(),
        3,
        "the 25-hour-old one left the window"
    );

    // 4. Once a mail slot is free the re-login succeeds and clears the record
    //    of failures.
    attempts.email_sign_ins = vec![now - chrono::Duration::hours(1)];
    attempts.consecutive_failures = 0;
    attempts.last_failure_at = None;
    std::fs::write(&path, serde_json::to_vec(&attempts).unwrap()).unwrap();
    let report = relogin(&store.config, "work", &mut driver, &provider.request())
        .await
        .expect("re-login");
    assert!(report.signed_in_by_email);
    let after = read_relogin_attempts(&store.config, &held).await;
    assert_eq!(after.consecutive_failures, 0);
    assert_eq!(after.email_sign_ins.len(), 2);
}

/// Review finding 5 of PR 713: two launchers that meet the same dead login at
/// once run one re-login, not two interleaved ones minting two token
/// families: the second waits on the account's re-login lock, finds the login
/// replaced, and only materializes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_launchers_run_one_relogin() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    let (held, _) = dead_held_login(&provider, &store).await;
    provider.sign_in(None);
    let endpoints = provider.endpoints().refresh_endpoints(None).unwrap();
    let request = provider.request();
    let mut first = Scripted::new(&provider, SignIn::As(alice()));
    let mut second = Scripted::new(&provider, SignIn::As(alice()));
    let dir_a = store._dir.path().join("claude-config/a");
    let dir_b = store._dir.path().join("claude-config/b");
    let (a, b) = tokio::join!(
        materialize_or_relogin(
            &store.config,
            &held,
            &dir_a,
            DEFAULT_LAUNCH_MARGIN,
            &endpoints,
            Some((&mut first, &request)),
        ),
        materialize_or_relogin(
            &store.config,
            &held,
            &dir_b,
            DEFAULT_LAUNCH_MARGIN,
            &endpoints,
            Some((&mut second, &request)),
        ),
    );
    let (_, report_a) = a.expect("first launcher");
    let (_, report_b) = b.expect("second launcher");
    assert_eq!(
        usize::from(report_a.is_some()) + usize::from(report_b.is_some()),
        1,
        "exactly one re-login ran"
    );
    let sign_ins = [first.calls(), second.calls()]
        .iter()
        .flatten()
        .filter(|call| **call == "sign-in")
        .count();
    assert_eq!(sign_ins, 1, "one login mail");
    assert_eq!(
        read_relogin_attempts(&store.config, &held).await.email_sign_ins.len(),
        1
    );
}

/// A mint that meets the reauth page (`ReauthRequired`: the profile looks
/// signed in, but the authorize page wants a fresh sign-in) forces the email
/// sign-in, then mints again and stores the login. Falsifying mutation:
/// passing `force = false` (or leaving `ReauthRequired` out of the match)
/// fails the call sequence or the relogin.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reauth_page_forces_the_email_sign_in_and_mints_again() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    dead_held_login(&provider, &store).await;
    let mut driver = Scripted::new(&provider, SignIn::As(alice()));
    driver.reauth_mints = 1;
    let report = relogin(&store.config, "work", &mut driver, &provider.request())
        .await
        .expect("the forced sign-in lets the second mint reach consent");
    assert!(report.signed_in_by_email);
    assert_eq!(driver.calls(), ["mint", "sign-in-forced", "mint"]);
}

/// A reauth page that is still there after the forced sign-in is not
/// retried: the run ends as still signed out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reauth_page_after_the_sign_in_is_not_retried() {
    let provider = Provider::start(Some(alice())).await;
    let store = Store::new();
    dead_held_login(&provider, &store).await;
    let mut driver = Scripted::new(&provider, SignIn::As(alice()));
    driver.reauth_mints = 2;
    let error = relogin(&store.config, "work", &mut driver, &provider.request())
        .await
        .unwrap_err();
    assert_eq!(error, ReloginError::StillSignedOut);
    assert_eq!(driver.calls(), ["mint", "sign-in-forced", "mint"]);
}
