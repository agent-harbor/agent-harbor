// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! Credential-Automation M23 / CM5: the live Claude email-login driver,
//! end to end against hermetic stand-ins (`specs/Email-Login-Link-Forwarding.md`
//! § "Claude Email-Login Driver (CM5)", "Testing the driver").
//!
//! The real `ah_credentials::claude_email_login::drive_claude_email_login`
//! signs a browser in to a Claude-like sign-in site through each real email
//! channel: `RestLoginMailChannel` over an in-process `ah-rest-server`
//! (SQLite; the signed inbound message API, DKIM / DMARC verification, purpose
//! dispatch and the login mailboxes), and `ImapLoginLinkInbox` over an
//! embedded IMAP server (scoped `EXAMINE` / `UID SEARCH` / `BODY.PEEK[]`,
//! whole-body DKIM). The browser is the hermetic `FormBrowser` with its cookie
//! jar, and — in `test_real_chromium_claude_email_login_end_to_end` — the
//! production `ElectronSetupBrowser`, a headed real Chromium over a managed
//! Agent Browser Profile (run it under `./scripts/xvfb-run-test.sh`).
//!
//! # Fakes, and why each is justified
//!
//! * **Claude's sign-in site** is `ah_cred_test_server::claude_login`: the
//!   real claude.ai cannot be used in tests (it needs a real account, would
//!   mail a real person, and rate-limits and bot-checks automated sign-ins),
//!   and no test may contact it. The mock reproduces the behaviour the driver
//!   depends on — the mail carries a link and a code, a link opened in the
//!   requesting browser context signs it in, another context gets a code for
//!   the requesting page, a human-check interstitial — with the labels the
//!   driver reads and no `data-*` attribute.
//! * **The account's mail provider and its sender-scoped forwarding filter**
//!   are the relay task: it takes each sign-in mail the mock "sends", signs it
//!   with the fixture DKIM key of the sender's domain (or, for the spoofing
//!   tests, does not, or signs it for an unaligned domain), and delivers it
//!   through the signed inbound message API to the login address, or into the
//!   IMAP mailbox. A real mail provider cannot be driven from a test; what
//!   arrives is real RFC 5322 mail with real signatures.
//! * **DNS** (`FixtureDns`): real DNS would tie the test to the network and to
//!   zones nobody can publish test keys in. The DKIM signatures are real.
//! * **The IMAP server** is the embedded fake-IMAP listener of the server's
//!   inbound-email tests (included by path): a real mailbox needs a provider
//!   account and the network.
//! * **The person at a human check** is the test's prompter completing the
//!   mock's check over HTTP once the driver prompts, as the person would in
//!   the window. Driving the window's input for a person would need a desktop
//!   input-injection stack and would test that stack, not the driver.
//! * **The probe trigger's requester** (`test_probe_trigger_driver_requests_sign_in_mail`)
//!   runs the real `request_sign_in_mail` in a `FormBrowser` instead of the
//!   production `ElectronSignInMailRequester`'s window, whose launch path the
//!   headed test covers.
//!
//! Every fixture value (accounts, addresses, keys) is invented. The test logs
//! record metadata only.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

#[path = "../../ah-rest-server/tests/email_fixtures/fake_imap.rs"]
mod fake_imap;
#[path = "../../ah-rest-server/tests/inbound_email_support/mod.rs"]
mod inbound_email_support;
#[path = "../../ah-rest-server/tests/login_mailboxes_support/mod.rs"]
mod login_mailboxes_support;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_bot_manager::adapters::email::authentication::InboundMailAuthenticator;
use ah_cli::credentials::email_forwarding::{LoginMailboxClient, RestLoginMailChannel, ServerAuth};
use ah_cli::credentials::email_forwarding_imap::{
    ImapLoginLinkInbox, ImapReadFactor, ImapReadSettings, ImapTlsArg, RecordingImapReadAudit,
};
use ah_cred_test_server::claude_login::{
    ClaudeLoginConfig, ClaudeLoginHandle, LinkContext, MailShape, SignInMail, serve_claude_login,
};
use ah_credentials::claude_email_login::{
    ClaudeLoginError, ClaudeLoginOptions, ClaudeSignInSite, CompletionShape, DriverProbeTrigger,
    LoginOutcome, SignInMailRequester, drive_claude_email_login, request_sign_in_mail,
};
use ah_credentials::forwarding_setup::browser::FormBrowser;
use ah_credentials::forwarding_setup::gate::{ProbeConfig, ProbeTarget, run_positive_probe};
use ah_credentials::forwarding_setup::{
    OperatorPrompter, OperatorQuestion, SetupCancel, SilentPrompter, StepUpPrompt,
};
use inbound_email_support::{
    DKIM_SELECTOR, FixtureDns, TestLog, dkim_key_record, dkim_sign, unsigned_message,
};
use login_mailboxes_support::*;
use reqwest::StatusCode;

const KEY: &str = "claude-login-key-8f2a61";
/// The account's address at Claude (invented).
const ALICE: &str = "alice@mail.example.test";
const IMAP_USER: &str = "alice@mail.example.test";
const IMAP_PASSWORD: &str = "fixture-app-password-9d3b";

/// How the relay delivers a sign-in mail (module documentation, "Fakes").
#[derive(Clone, Copy, PartialEq, Eq)]
enum Signing {
    /// DKIM-signed by the sender's own domain (what a forwarding filter that
    /// keeps the signature delivers).
    Aligned,
    /// No signature at all (a spoof).
    Unsigned,
    /// Signed, but by a domain that is not the `From:` domain (an
    /// unaligned signature: DMARC fails).
    Unaligned,
}

/// Where the relay delivers.
#[derive(Clone)]
enum Sink {
    /// The login address, through `server`'s inbound message API.
    Inbound {
        server: Arc<Replica>,
        owner: Api,
        account: String,
        address: String,
    },
    /// The IMAP mailbox.
    Imap(fake_imap::FakeImapState),
}

/// One relayed mail: the mail (tests compare its link and code with what
/// the driver did; never printed), whether a pending login was open when it
/// arrived, and the dispatch outcome.
#[derive(Clone)]
struct Relayed {
    mail: SignInMail,
    open_before: Option<bool>,
    outcome: String,
}

type RelayLog = Arc<Mutex<Vec<Relayed>>>;

fn raw_mail(mail: &SignInMail, signing: Signing) -> String {
    let domain = mail.from.rsplit('@').next().unwrap_or_default().to_string();
    let raw = unsigned_message(&mail.from, &mail.subject, &mail.body.replace('\n', "\r\n"));
    match signing {
        Signing::Aligned => dkim_sign(&raw, &domain),
        Signing::Unsigned => raw,
        Signing::Unaligned => dkim_sign(&raw, CHECK_SENDER),
    }
}

/// Deliver everything `mock` sends (module documentation, "Fakes").
fn relay(mock: &ClaudeLoginHandle, sink: Sink, signing: Signing) -> RelayLog {
    let mut outbox = mock.take_outbox();
    let log: RelayLog = Arc::default();
    let record = Arc::clone(&log);
    tokio::spawn(async move {
        while let Some(mail) = outbox.recv().await {
            // The filter forwards a moment later; the driver polls an empty
            // channel first.
            tokio::time::sleep(Duration::from_millis(300)).await;
            let raw = raw_mail(&mail, signing);
            let (open_before, outcome) = match &sink {
                Sink::Inbound {
                    server,
                    owner,
                    account,
                    address,
                } => {
                    let open = !owner.get(account).await.body["pendingLogin"].is_null();
                    (Some(open), server.deliver(&raw, address).await)
                }
                Sink::Imap(state) => {
                    state.inject_message(raw.as_bytes());
                    (None, "injected".to_string())
                }
            };
            record.lock().unwrap().push(Relayed {
                mail,
                open_before,
                outcome,
            });
        }
    });
    log
}

/// A server with one login mailbox, and the mock site.
struct InboundFixture {
    _shared: SharedDatabase,
    server: Arc<Replica>,
    owner: Api,
    account: String,
    address: String,
    mock: Arc<ClaudeLoginHandle>,
    site: ClaudeSignInSite,
}

impl InboundFixture {
    async fn start(account: &str, config: ClaudeLoginConfig) -> Self {
        let shared = SharedDatabase::sqlite();
        let server = Arc::new(
            Box::pin(Replica::start(&ServerSetup::single_user(
                &shared.database_path,
                &[(KEY, "claude-login-user")],
            )))
            .await,
        );
        let owner = server.api_key(KEY);
        let address = owner.setup_address(account).await;
        let mock = serve_claude_login(SocketAddr::from(([127, 0, 0, 1], 0)), config)
            .await
            .expect("the mock sign-in site");
        let site = ClaudeSignInSite::hermetic(&mock.base).expect("loopback");
        Self {
            _shared: shared,
            server,
            owner,
            account: account.to_string(),
            address,
            mock: Arc::new(mock),
            site,
        }
    }

    fn channel(&self) -> RestLoginMailChannel {
        let client = LoginMailboxClient::new(&self.server.base, ServerAuth::ApiKey(KEY.into()))
            .expect("client");
        RestLoginMailChannel::new(client, &self.account)
    }

    fn relay(&self, signing: Signing) -> RelayLog {
        relay(
            &self.mock,
            Sink::Inbound {
                server: Arc::clone(&self.server),
                owner: self.owner.clone(),
                account: self.account.clone(),
                address: self.address.clone(),
            },
            signing,
        )
    }

    async fn pending_login(&self) -> serde_json::Value {
        self.owner.get(&self.account).await.expect(StatusCode::OK).body["pendingLogin"].clone()
    }

    async fn consumed_audits(&self) -> usize {
        login_audit_rows(&self.server.db, &ah_local_db::TenantContext::default())
            .await
            .iter()
            .filter(|row| audit_key(row).0 == "email_login_link_consumed")
            .count()
    }
}

/// Fast options for `account` (a 60-second window, the server's minimum;
/// a take every half second stays well inside the routes' rate limit).
fn options(account: &str) -> ClaudeLoginOptions {
    let mut options = ClaudeLoginOptions::new(account, ALICE);
    options.window = Some(Duration::from_secs(60));
    options.poll_interval = Duration::from_millis(500);
    options.step_up_poll = Duration::from_millis(100);
    options
}

fn browser() -> FormBrowser {
    FormBrowser::with_cookies().expect("the hermetic browser")
}

/// The link path through the login mailbox: the pending login is open
/// before the mail is requested, the signed mail goes through the inbound
/// message API, the driver opens the link in the same browser, the session
/// cookie signs it in, the code is never used, and the take is audited once.
/// A second run finds the browser signed in and requests nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_claude_email_login_link_path_over_login_mailbox() {
    let mut log = TestLog::new("claude-email-login-link-path");
    let fixture = InboundFixture::start("claude-link", ClaudeLoginConfig::default()).await;
    let relayed = fixture.relay(Signing::Aligned);
    let channel = fixture.channel();
    let browser = browser();

    let report = drive_claude_email_login(
        &channel,
        &browser,
        &SilentPrompter,
        &SetupCancel::new(),
        &fixture.site,
        &options(&fixture.account),
    )
    .await
    .expect("the driver signs the browser in");
    log.record(format!(
        "report: {}",
        serde_json::to_string(&report).unwrap()
    ));
    assert_eq!(report.outcome, LoginOutcome::SignedIn);
    assert_eq!(report.shape, Some(CompletionShape::Link));
    assert_eq!(report.attempts, 1);
    assert_eq!(report.sender_domain.as_deref(), Some(CLAUDE_SENDER));
    assert_eq!(report.signed_in_path, "/new");

    let relayed = relayed.lock().unwrap().clone();
    assert_eq!(relayed.len(), 1);
    assert_eq!(
        relayed[0].mail.to, ALICE,
        "Claude mailed the account's address"
    );
    assert_eq!(
        relayed[0].open_before,
        Some(true),
        "opened before the request"
    );
    assert_eq!(relayed[0].outcome, "delivered");
    let stats = fixture.mock.stats();
    log.record(format!("mock: {stats:?}"));
    assert_eq!(stats.mail_requests, 1);
    assert_eq!(
        stats.link_sign_ins, 1,
        "signed in by the link, same context"
    );
    assert_eq!(
        stats.code_sign_ins + stats.rejected_codes,
        0,
        "no code entered"
    );
    assert_eq!(fixture.mock.session_count(), 1);
    assert!(fixture.pending_login().await.is_null(), "consumed");
    assert_eq!(fixture.consumed_audits().await, 1);

    // The session lives in the browser: a second run requests nothing.
    let again = drive_claude_email_login(
        &channel,
        &browser,
        &SilentPrompter,
        &SetupCancel::new(),
        &fixture.site,
        &options(&fixture.account),
    )
    .await
    .expect("already signed in");
    assert_eq!(again.outcome, LoginOutcome::AlreadySignedIn);
    assert_eq!(again.nonce, None);
    assert_eq!(fixture.mock.stats().mail_requests, 1);
    assert!(
        fixture.pending_login().await.is_null(),
        "nothing was opened"
    );

    // Forced (the consent page asked this profile to sign in again,
    // `ReauthRequired`): the signed-in home proves nothing, so the mail is
    // requested on the re-authentication page and the link signs in again.
    let mut forced = options(&fixture.account);
    forced.force_sign_in = true;
    let report = drive_claude_email_login(
        &channel,
        &browser,
        &SilentPrompter,
        &SetupCancel::new(),
        &fixture.site,
        &forced,
    )
    .await
    .expect("a forced sign-in");
    assert_eq!(report.outcome, LoginOutcome::SignedIn);
    assert_eq!(report.shape, Some(CompletionShape::Link));
    let stats = fixture.mock.stats();
    assert_eq!(stats.mail_requests, 2, "the forced run requested a mail");
    assert_eq!(stats.link_sign_ins, 2);
}

/// claude.ai's live link shape (sampled 2026-12-10): the magic link, even
/// in the requesting browser, answers with "Use verification code to
/// continue" and a "Sign in here instead" button; the driver presses it and
/// the browser is signed in, with no code typed. The mail is link-only, as
/// the real mail is. Falsifying mutation: removing the `sign_in_here_control`
/// branch sends the driver to the code page (`code-unavailable` or a code
/// sign-in), which fails the shape and counter assertions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_claude_email_login_sign_in_here_on_the_link_code_page() {
    let mut log = TestLog::new("claude-email-login-sign-in-here");
    let fixture = InboundFixture::start(
        "claude-here",
        ClaudeLoginConfig {
            mail_shape: MailShape::LinkOnly,
            link_context: LinkContext::CodePageWithSignInHere,
            ..ClaudeLoginConfig::default()
        },
    )
    .await;
    let _relayed = fixture.relay(Signing::Aligned);
    let channel = fixture.channel();
    let browser = browser();
    let report = drive_claude_email_login(
        &channel,
        &browser,
        &SilentPrompter,
        &SetupCancel::new(),
        &fixture.site,
        &options(&fixture.account),
    )
    .await
    .expect("signed in by Sign in here instead");
    log.record(format!(
        "report: {}",
        serde_json::to_string(&report).unwrap()
    ));
    assert_eq!(report.outcome, LoginOutcome::SignedIn);
    assert_eq!(report.shape, Some(CompletionShape::LinkThenSignInHere));
    let stats = fixture.mock.stats();
    log.record(format!("mock: {stats:?}"));
    assert_eq!(stats.sign_in_here, 1);
    assert_eq!(
        stats.code_sign_ins + stats.rejected_codes,
        0,
        "no code typed"
    );
    assert_eq!(fixture.mock.session_count(), 1);
}

/// The code paths: a code-only mail is entered on the requesting page; a
/// link the provider treats as opened in another browser context answers
/// with a code, which the driver enters on the requesting page (the code of
/// the mail; with a link-only mail, the one the page shows).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_claude_email_login_code_path() {
    let mut log = TestLog::new("claude-email-login-code-path");
    for (shape, context, expected) in [
        (
            MailShape::CodeOnly,
            LinkContext::SameContextSignsIn,
            CompletionShape::Code,
        ),
        (
            MailShape::LinkAndCode,
            LinkContext::AlwaysForeign,
            CompletionShape::LinkThenCode,
        ),
        (
            MailShape::LinkOnly,
            LinkContext::AlwaysForeign,
            CompletionShape::LinkThenCode,
        ),
    ] {
        let fixture = InboundFixture::start(
            "claude-code",
            ClaudeLoginConfig {
                mail_shape: shape,
                link_context: context,
                ..ClaudeLoginConfig::default()
            },
        )
        .await;
        let _relayed = fixture.relay(Signing::Aligned);
        let report = drive_claude_email_login(
            &fixture.channel(),
            &browser(),
            &SilentPrompter,
            &SetupCancel::new(),
            &fixture.site,
            &options(&fixture.account),
        )
        .await
        .expect("signed in with the code");
        let stats = fixture.mock.stats();
        log.record(format!(
            "{shape:?}/{context:?}: {:?}; {stats:?}",
            report.shape
        ));
        assert_eq!(report.shape, Some(expected), "{shape:?}/{context:?}");
        assert_eq!(stats.code_sign_ins, 1, "{shape:?}/{context:?}");
        assert_eq!(stats.rejected_codes, 0);
        assert_eq!(stats.link_sign_ins, 0);
        assert_eq!(
            stats.foreign_link_opens,
            u32::from(context == LinkContext::AlwaysForeign)
        );
        assert_eq!(fixture.mock.session_count(), 1);
    }
}

/// The IMAP-read path: the inbox connects only while the pending login is
/// open, takes the signed sign-in mail the relay put in the mailbox after
/// the request, and the driver signs in; the server log shows read-only,
/// scoped commands only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_claude_email_login_imap_read_path() {
    let mut log = TestLog::new("claude-email-login-imap-read");
    let (imap, inbox, mock, site) = imap_fixture(ClaudeLoginConfig::default()).await;
    // An earlier, still signed sign-in mail already in the mailbox is the
    // baseline, never this login's (were it taken, its link is off the
    // site and the run would fail with `link-off-origin`).
    imap.state.inject_message(login_mail(CLAUDE_SENDER, &fresh_link()).as_bytes());
    let _relayed = relay(&mock, Sink::Imap(imap.state.clone()), Signing::Aligned);
    assert!(imap.state.sessions().is_empty(), "nothing connected yet");

    let mut opts = options("claude-imap");
    opts.window = Some(Duration::from_secs(30));
    let report = drive_claude_email_login(
        &inbox,
        &browser(),
        &SilentPrompter,
        &SetupCancel::new(),
        &site,
        &opts,
    )
    .await
    .expect("signed in over IMAP read");
    log.record(format!(
        "report: {}",
        serde_json::to_string(&report).unwrap()
    ));
    assert_eq!(report.shape, Some(CompletionShape::Link));
    assert!(!inbox.has_pending().await, "consumed");
    let commands: Vec<String> = imap.state.commands().into_iter().map(|c| c.line).collect();
    log.record(format!("imap commands:\n{}", commands.join("\n")));
    assert!(commands.iter().any(|c| c.contains("EXAMINE")));
    for refused in ["SELECT", "STORE", "EXPUNGE", "SEARCH ALL", "BODY[]"] {
        assert!(
            !commands.iter().any(|c| c.to_ascii_uppercase().contains(refused)),
            "no {refused}"
        );
    }
    let stats = mock.stats();
    assert_eq!(stats.mail_requests, 1);
    assert_eq!(stats.link_sign_ins, 1);
}

/// The IMAP server, a verified inbox over it, the mock and its site.
async fn imap_fixture(
    config: ClaudeLoginConfig,
) -> (
    fake_imap::FakeImapServer,
    ImapLoginLinkInbox,
    ClaudeLoginHandle,
    ClaudeSignInSite,
) {
    let imap = fake_imap::FakeImapServer::start(IMAP_USER, IMAP_PASSWORD).await;
    let dns = Arc::new(FixtureDns::default());
    for sender in [CLAUDE_SENDER, CHECK_SENDER] {
        dns.publish(
            &format!("{DKIM_SELECTOR}._domainkey.{sender}"),
            &dkim_key_record(),
        );
    }
    let factor = ImapReadFactor {
        settings: ImapReadSettings {
            host: "127.0.0.1".to_string(),
            port: imap.port,
            tls: ImapTlsArg::None,
            user: IMAP_USER.to_string(),
            folders: vec!["INBOX".to_string()],
            sender_profiles: vec!["claude".to_string()],
        },
        password: zeroize::Zeroizing::new(IMAP_PASSWORD.to_string()),
    };
    let inbox = ImapLoginLinkInbox::new(
        "claude-imap",
        factor,
        None,
        InboundMailAuthenticator::new(dns),
        Arc::new(RecordingImapReadAudit::default()),
        true,
    );
    let mock = serve_claude_login(SocketAddr::from(([127, 0, 0, 1], 0)), config)
        .await
        .expect("the mock sign-in site");
    let site = ClaudeSignInSite::hermetic(&mock.base).expect("loopback");
    (imap, inbox, mock, site)
}

/// No mail arrives (the mock never sends): the driver requests the mail
/// twice (one resend), closes each pending login when its window ends, and
/// fails with `no-login-mail`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_claude_email_login_times_out_and_closes() {
    let mut log = TestLog::new("claude-email-login-timeout");
    let (imap, inbox, mock, site) = imap_fixture(ClaudeLoginConfig {
        send_mail: false,
        ..ClaudeLoginConfig::default()
    })
    .await;
    let mut opts = options("claude-imap");
    opts.window = Some(Duration::from_secs(2));
    opts.attempts = 2;
    let started = std::time::Instant::now();
    let error = drive_claude_email_login(
        &inbox,
        &browser(),
        &SilentPrompter,
        &SetupCancel::new(),
        &site,
        &opts,
    )
    .await
    .expect_err("no mail");
    log.record(format!("error after {:?}: {error}", started.elapsed()));
    assert_eq!(error, ClaudeLoginError::NoLoginMail { attempts: 2 });
    assert_eq!(error.code(), "no-login-mail");
    assert_eq!(mock.stats().mail_requests, 2, "one resend");
    assert!(!inbox.has_pending().await, "the last login was closed");
    assert_eq!(mock.session_count(), 0);
    drop(imap);
}

/// Spoofed mail is refused: an unsigned mail and one signed by an unaligned
/// domain are dropped at dispatch, so the driver never takes a link (it is
/// cancelled a few seconds after the drop, instead of waiting out the
/// server's 60-second minimum window; the timeout path is
/// `test_claude_email_login_times_out_and_closes`) and the spoofed links are
/// never opened. A genuinely signed mail whose link points off the site is
/// taken but its link is not loaded (`link-off-origin`); one whose link is on
/// the site but redirects off it fails the same way, with nothing read from
/// or entered on the page it led to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_claude_email_login_refuses_spoofed_mail() {
    let mut log = TestLog::new("claude-email-login-spoofed");
    for signing in [Signing::Unsigned, Signing::Unaligned] {
        let fixture = InboundFixture::start("claude-spoof", ClaudeLoginConfig::default()).await;
        let relayed = fixture.relay(signing);
        let mut opts = options(&fixture.account);
        opts.attempts = 1;
        let cancel = SetupCancel::new();
        let watcher = {
            let (relayed, cancel) = (Arc::clone(&relayed), cancel.clone());
            tokio::spawn(async move {
                for _ in 0..200 {
                    if !relayed.lock().unwrap().is_empty() {
                        // Several takes after the drop.
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                cancel.cancel();
            })
        };
        let error = drive_claude_email_login(
            &fixture.channel(),
            &browser(),
            &SilentPrompter,
            &cancel,
            &fixture.site,
            &opts,
        )
        .await
        .expect_err("spoofed mail is not consumed");
        watcher.await.expect("join");
        let outcomes: Vec<String> =
            relayed.lock().unwrap().iter().map(|r| r.outcome.clone()).collect();
        log.record(format!(
            "dispatch outcomes: {outcomes:?}; error: {}",
            error.code()
        ));
        assert_eq!(error.code(), "cancelled", "no mail was ever taken");
        assert_eq!(outcomes.len(), 1);
        assert_ne!(outcomes[0], "delivered", "dropped at dispatch");
        let stats = fixture.mock.stats();
        assert_eq!(
            stats.link_sign_ins + stats.foreign_link_opens + stats.rejected_links,
            0
        );
        assert_eq!(fixture.mock.session_count(), 0);
        assert!(fixture.pending_login().await.is_null(), "closed");
        assert_eq!(fixture.consumed_audits().await, 0);
    }

    // A signed mail whose link is on another origin.
    let fixture = InboundFixture::start(
        "claude-offsite",
        ClaudeLoginConfig {
            link_base: Some("http://127.0.0.1:9".to_string()),
            ..ClaudeLoginConfig::default()
        },
    )
    .await;
    let _relayed = fixture.relay(Signing::Aligned);
    let browser = browser();
    let error = drive_claude_email_login(
        &fixture.channel(),
        &browser,
        &SilentPrompter,
        &SetupCancel::new(),
        &fixture.site,
        &options(&fixture.account),
    )
    .await
    .expect_err("an off-site link is not opened");
    log.record(format!("off-site: {error}"));
    assert_eq!(error.code(), "link-off-origin");
    assert!(
        !error.to_string().contains("127.0.0.1:9"),
        "the link is not quoted"
    );
    assert_eq!(fixture.mock.session_count(), 0);

    // A signed mail whose link is on the site but redirects off it (to
    // another loopback origin that serves a sign-in form and a code page):
    // the driver reads nothing there, enters nothing there, and the site's
    // session is not created.
    let elsewhere = serve_claude_login(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        ClaudeLoginConfig {
            send_mail: false,
            ..ClaudeLoginConfig::default()
        },
    )
    .await
    .expect("the off-site page");
    let fixture = InboundFixture::start(
        "claude-redirect",
        ClaudeLoginConfig {
            link_redirect: Some(format!("{}/login", elsewhere.base)),
            ..ClaudeLoginConfig::default()
        },
    )
    .await;
    let _relayed = fixture.relay(Signing::Aligned);
    let error = drive_claude_email_login(
        &fixture.channel(),
        &FormBrowser::with_cookies().expect("the hermetic browser"),
        &SilentPrompter,
        &SetupCancel::new(),
        &fixture.site,
        &options(&fixture.account),
    )
    .await
    .expect_err("a link that leads off the site does not sign in");
    log.record(format!("redirected off-site: {error}"));
    assert_eq!(error.code(), "link-off-origin");
    assert!(
        matches!(error, ClaudeLoginError::LinkLeftOrigin(_)),
        "{error:?}"
    );
    assert!(
        !error.to_string().contains(&elsewhere.base),
        "the target is not quoted"
    );
    assert_eq!(
        fixture.mock.stats().redirected_links,
        1,
        "the link was followed once"
    );
    let off_site = elsewhere.stats();
    assert_eq!(
        off_site.mail_requests + off_site.code_sign_ins + off_site.rejected_codes,
        0
    );
    assert_eq!(fixture.mock.session_count(), 0);
    assert_eq!(elsewhere.session_count(), 0);
}

/// A newer pending login of the same mailbox (another device's re-login)
/// supersedes the driver's: its take gets `410`, it fails with
/// `pending-login-gone` and does not request another mail (the newer login
/// owns the mailbox).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_claude_email_login_superseded_pending_login() {
    let mut log = TestLog::new("claude-email-login-superseded");
    let fixture = InboundFixture::start(
        "claude-superseded",
        ClaudeLoginConfig {
            send_mail: false,
            ..ClaudeLoginConfig::default()
        },
    )
    .await;
    let owner = fixture.owner.clone();
    let account = fixture.account.clone();
    let supersede = tokio::spawn(async move {
        // Once the driver's login is open, another device opens its own.
        for _ in 0..100 {
            if !owner.get(&account).await.body["pendingLogin"].is_null() {
                tokio::time::sleep(Duration::from_millis(300)).await;
                return owner.open_nonce(&account, "claude").await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the driver never opened a login");
    });
    let error = drive_claude_email_login(
        &fixture.channel(),
        &browser(),
        &SilentPrompter,
        &SetupCancel::new(),
        &fixture.site,
        &options(&fixture.account),
    )
    .await
    .expect_err("superseded");
    let newer = supersede.await.expect("join");
    log.record(format!("error: {error}"));
    assert_eq!(error.code(), "pending-login-gone");
    assert_eq!(fixture.mock.stats().mail_requests, 1, "no resend");
    assert_eq!(
        fixture.pending_login().await["nonce"],
        serde_json::json!(newer),
        "the newer login is left open"
    );
}

/// A prompter that records what it was told and completes the mock's human
/// check, as the person in the window would.
struct HumanAtTheWindow {
    mock: Arc<ClaudeLoginHandle>,
    prompts: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl OperatorPrompter for HumanAtTheWindow {
    async fn step_up_required(&self, prompt: &StepUpPrompt) {
        self.prompts.lock().unwrap().push(prompt.instructions.clone());
        let mock = Arc::clone(&self.mock);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            mock.complete_human_check();
        });
    }

    async fn step_up_cleared(&self, _prompt: &StepUpPrompt) {}

    async fn notice(&self, message: &str) {
        self.prompts.lock().unwrap().push(message.to_string());
    }
}

/// A human check pauses an attended run for the operator (the driver never
/// answers it) and the run resumes once it clears; an unattended run ends
/// with `step-up-required` and leaves no pending login.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_claude_email_login_step_up_pauses_for_human_check() {
    let mut log = TestLog::new("claude-email-login-step-up");
    let fixture = InboundFixture::start("claude-check", ClaudeLoginConfig::default()).await;
    let _relayed = fixture.relay(Signing::Aligned);
    let mock = Arc::clone(&fixture.mock);
    mock.require_human_check();

    // Unattended first: nothing is requested.
    let error = drive_claude_email_login(
        &fixture.channel(),
        &browser(),
        &SilentPrompter,
        &SetupCancel::new(),
        &fixture.site,
        &options(&fixture.account),
    )
    .await
    .expect_err("unattended");
    log.record(format!("unattended: {error}"));
    assert_eq!(error.code(), "step-up-required");
    assert!(fixture.pending_login().await.is_null());
    assert_eq!(mock.stats().mail_requests, 0);

    // Attended: the operator completes it.
    let human = HumanAtTheWindow {
        mock: Arc::clone(&mock),
        prompts: Mutex::default(),
    };
    let mut opts = options(&fixture.account);
    opts.step_up_timeout = Some(Duration::from_secs(20));
    let report = drive_claude_email_login(
        &fixture.channel(),
        &browser(),
        &human,
        &SetupCancel::new(),
        &fixture.site,
        &opts,
    )
    .await
    .expect("signed in after the check");
    let prompts = human.prompts.lock().unwrap().clone();
    log.record(format!("prompts: {prompts:?}; report: {report:?}"));
    assert_eq!(report.step_ups, ["unknown"]);
    assert!(prompts.iter().any(|p| p.contains("never solves")));
    assert!(mock.stats().human_check_pages >= 1);
    assert_eq!(report.outcome, LoginOutcome::SignedIn);
}

/// Tracing output (every level), the report, the errors and the
/// operator's prompts of a successful run and a failing one carry neither
/// the account's address, the login address or its token, the link, the
/// code, nor the session cookie.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_claude_email_login_never_logs_secrets() {
    let captured = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(captured.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber)
        .expect("the test owns its process's subscriber");
    let mut log = TestLog::new("claude-email-login-secrets");

    let fixture = InboundFixture::start(
        "claude-secrets",
        ClaudeLoginConfig {
            link_context: LinkContext::AlwaysForeign,
            ..ClaudeLoginConfig::default()
        },
    )
    .await;
    let relayed = fixture.relay(Signing::Aligned);
    let human = HumanAtTheWindow {
        mock: Arc::clone(&fixture.mock),
        prompts: Mutex::default(),
    };
    let report = drive_claude_email_login(
        &fixture.channel(),
        &browser(),
        &human,
        &SetupCancel::new(),
        &fixture.site,
        &options(&fixture.account),
    )
    .await
    .expect("signed in");
    let mut outputs = vec![
        serde_json::to_string(&report).unwrap(),
        format!("{report:?}"),
        format!("{:?}", options(&fixture.account)),
    ];
    // A failing run: a wrong-shape site (no sign-in field) and an off-site
    // link.
    let offsite = InboundFixture::start(
        "claude-secrets-offsite",
        ClaudeLoginConfig {
            link_base: Some("http://127.0.0.1:9".to_string()),
            ..ClaudeLoginConfig::default()
        },
    )
    .await;
    let offsite_relayed = offsite.relay(Signing::Aligned);
    let error = drive_claude_email_login(
        &offsite.channel(),
        &browser(),
        &human,
        &SetupCancel::new(),
        &offsite.site,
        &options(&offsite.account),
    )
    .await
    .expect_err("off-site");
    outputs.push(error.to_string());
    outputs.push(format!("{error:?}"));
    outputs.extend(human.prompts.lock().unwrap().iter().cloned());
    outputs.push(captured.text());

    let mut secrets = vec![
        ALICE.to_string(),
        fixture.address.clone(),
        token_of(&fixture.address),
        offsite.address.clone(),
        token_of(&offsite.address),
    ];
    secrets.extend(fixture.mock.session_values());
    for relayed in relayed.lock().unwrap().iter().chain(offsite_relayed.lock().unwrap().iter()) {
        secrets.extend(relayed.mail.link.clone());
        secrets.push(relayed.mail.code.clone());
    }
    assert!(secrets.len() >= 9, "the secrets under test exist");
    log.record(format!(
        "checked {} outputs ({} bytes of tracing) against {} secrets",
        outputs.len(),
        captured.text().len(),
        secrets.len()
    ));
    for output in &outputs {
        for secret in &secrets {
            assert!(
                !output.contains(secret.as_str()),
                "a secret leaked into an output"
            );
        }
    }
    assert!(
        captured.text().contains("pending login opened"),
        "tracing was captured"
    );
}

#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("captured logs").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl CapturedLogs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("captured logs")).into_owned()
    }
}

/// The hermetic stand-in for `ElectronSignInMailRequester` (module
/// documentation, "Fakes"): the real `request_sign_in_mail` in a
/// `FormBrowser`.
struct FormRequester {
    site: ClaudeSignInSite,
}

#[async_trait::async_trait]
impl SignInMailRequester for FormRequester {
    async fn request_sign_in_mail(&self) -> Result<(), ClaudeLoginError> {
        request_sign_in_mail(
            &browser(),
            &SilentPrompter,
            &SetupCancel::new(),
            &self.site,
            ALICE,
            None,
        )
        .await
    }
}

/// The operator of the probe: answers nothing (the driver trigger must
/// answer the request question itself).
struct NobodyAtTheTerminal {
    asked: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl OperatorPrompter for NobodyAtTheTerminal {
    async fn step_up_required(&self, _prompt: &StepUpPrompt) {}
    async fn step_up_cleared(&self, _prompt: &StepUpPrompt) {}
    async fn notice(&self, message: &str) {
        self.asked.lock().unwrap().push(message.to_string());
    }
    async fn confirm(&self, question: &OperatorQuestion) -> bool {
        self.asked.lock().unwrap().push(question.text());
        false
    }
}

/// `--probe-trigger driver`: the Tier-2 gate's positive probe opens its
/// probe login, the driver trigger requests Claude's sign-in mail (the
/// operator is not asked), the forwarded mail passes the probe, and its link
/// and code are wiped unread: the browser is never signed in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_probe_trigger_driver_requests_sign_in_mail() {
    let mut log = TestLog::new("claude-email-login-probe-trigger");
    let fixture = InboundFixture::start("claude-probe", ClaudeLoginConfig::default()).await;
    let relayed = fixture.relay(Signing::Aligned);
    let channel = fixture.channel();
    let operator = NobodyAtTheTerminal {
        asked: Mutex::default(),
    };
    let requester = FormRequester {
        site: fixture.site.clone(),
    };
    let trigger = DriverProbeTrigger::new(&operator, &requester);
    let domains = vec![CLAUDE_SENDER.to_string()];
    let record = run_positive_probe(
        &channel,
        &trigger,
        &SetupCancel::new(),
        &ProbeConfig {
            probe_timeout: Duration::from_secs(30),
            negative_window: Duration::from_secs(1),
            poll_interval: Duration::from_millis(100),
        },
        &ProbeTarget {
            login_profile: "claude",
            sender_domains: &domains,
            expected_domains: domains.clone(),
            account_email: Some(ALICE),
            site: "webmail.example.test",
        },
    )
    .await
    .expect("the probe passes");
    let asked = operator.asked.lock().unwrap().clone();
    log.record(format!("probe: {record:?}; told: {asked:?}"));
    assert_eq!(record.outcome, "passed");
    assert!(
        asked.iter().all(|a| !a.starts_with("Delivery check")),
        "the operator was not asked to request the mail"
    );
    assert!(asked.iter().any(|a| a.contains("email-login driver requested")));
    assert_eq!(relayed.lock().unwrap().len(), 1);
    let stats = fixture.mock.stats();
    assert_eq!(stats.mail_requests, 1);
    assert_eq!(
        stats.link_sign_ins + stats.foreign_link_opens + stats.code_sign_ins,
        0,
        "the probe's link and code were never used"
    );
    assert!(fixture.pending_login().await.is_null());
}

// ---------------------------------------------------------------------------
// Headed real Chromium
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod headed {
    use super::*;
    use ah_cli::credentials::email_login::record_signed_in;
    use ah_cli::credentials::setup_browser::{
        AgentSetupBrowserOptions, ElectronSetupBrowser, SetupDisplay, SetupProfile,
    };
    use ah_credentials::forwarding_setup::{SetupBrowser, WindowMode};

    /// Why the browser stack is missing on this host, if it is.
    fn missing_browser_stack() -> Option<String> {
        if let Err(error) = ah_core::nodejs_interpreter::find_electron_for_automation() {
            return Some(format!(
                "the Electron automation host is not built ({error}); run `just \
                 electron-build-dev`"
            ));
        }
        let browsers = [
            "google-chrome",
            "google-chrome-stable",
            "chromium-browser",
            "chromium",
            "brave-browser",
        ];
        if !browsers.iter().any(|b| which::which(b).is_ok()) {
            return Some(
                "no Chromium-family browser is on PATH (the dev shell provides chromium)"
                    .to_string(),
            );
        }
        None
    }

    async fn open(site: &ClaudeSignInSite, profile: &str) -> ElectronSetupBrowser {
        ElectronSetupBrowser::open_for_origins(AgentSetupBrowserOptions {
            settings_origins: vec![site.origin().to_string()],
            target: site.target().clone(),
            start_url: site.signed_in_url(),
            profile: SetupProfile::Managed(profile.to_string()),
            display: SetupDisplay::Hermetic,
        })
        .await
        .expect("the sign-in window opens")
    }

    /// The production `ElectronSetupBrowser` (a headed real Chromium over a
    /// managed Agent Browser Profile, the hermetic display) signs in to the
    /// mock through the login mailbox with the link; after the window closes,
    /// a new window over the same profile is already signed in (the session
    /// persisted in the profile's own cookie store), and the profile's
    /// metadata records the authenticated origin.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[serial_test::serial(env)]
    async fn test_real_chromium_claude_email_login_end_to_end() -> anyhow::Result<()> {
        let _env = env_snapshot::EnvSnapshot::take();
        if let Some(reason) = missing_browser_stack() {
            ci_skip_tracker::skip!(reason.as_str());
        }
        let mut log = TestLog::new("claude-email-login-real-chromium");
        let profiles = tempfile::tempdir()?;
        // Only this test of the binary uses Agent Browser Profiles.
        std::env::set_var(agent_browser_profiles::ENV_BASE_DIR, profiles.path());
        let profile = "claude-work";
        let profile_dir = profiles.path().join(profile);
        std::fs::create_dir_all(&profile_dir)?;
        agent_browser_profiles::ProfileMetadata {
            profile_name: profile.to_string(),
            ..agent_browser_profiles::ProfileMetadata::default()
        }
        .write_to(profile_dir.join(agent_browser_profiles::METADATA_FILE_NAME))?;

        let fixture = InboundFixture::start("claude-chromium", ClaudeLoginConfig::default()).await;
        let relayed = fixture.relay(Signing::Aligned);
        let browser = open(&fixture.site, profile).await;
        let evidence = browser.evidence().clone();
        log.record(format!("visibility evidence: {evidence:?}"));
        assert_eq!(browser.window_mode(), WindowMode::VisibleManaged);
        assert!(evidence.headed && evidence.is_visible(), "{evidence:?}");

        let mut opts = options(&fixture.account);
        opts.poll_interval = Duration::from_millis(250);
        let report = drive_claude_email_login(
            &fixture.channel(),
            &browser,
            &SilentPrompter,
            &SetupCancel::new(),
            &fixture.site,
            &opts,
        )
        .await;
        let _ = browser.close().await;
        let report = report.map_err(|e| anyhow::anyhow!("{e} ({})", e.code()))?;
        log.record(format!("report: {}", serde_json::to_string(&report)?));
        assert_eq!(report.outcome, LoginOutcome::SignedIn);
        assert_eq!(report.shape, Some(CompletionShape::Link));
        assert_eq!(relayed.lock().unwrap()[0].open_before, Some(true));
        assert_eq!(fixture.mock.stats().link_sign_ins, 1);
        record_signed_in(&profile_dir, fixture.site.origin(), ALICE)?;

        // The session persisted in the profile.
        let again = open(&fixture.site, profile).await;
        let second = drive_claude_email_login(
            &fixture.channel(),
            &again,
            &SilentPrompter,
            &SetupCancel::new(),
            &fixture.site,
            &opts,
        )
        .await;
        let _ = again.close().await;
        let second = second.map_err(|e| anyhow::anyhow!("{e} ({})", e.code()))?;
        log.record(format!("second: {}", serde_json::to_string(&second)?));
        assert_eq!(second.outcome, LoginOutcome::AlreadySignedIn);
        assert_eq!(
            fixture.mock.stats().mail_requests,
            1,
            "nothing requested again"
        );
        let metadata = agent_browser_profiles::load_profile(&profile_dir)?.metadata;
        assert!(metadata.authenticated_origins.contains_key(fixture.site.origin()));
        Ok(())
    }
}
