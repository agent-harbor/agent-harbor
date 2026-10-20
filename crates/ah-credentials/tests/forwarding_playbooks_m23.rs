// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential-Automation M23 (CM5 part A): the Tier-1 forwarding-playbook
//! framework (`specs/Email-Login-Link-Forwarding.md` § 4 "Tier-1 Playbook
//! Contract").
//!
//! The real `PlaybookRunner`, `GmailUiPlaybook`, `GmailApiPlaybook`,
//! `ForwardingSetupSession`, `ConfirmationFollower` and scope gate run against
//! the hermetic mock Gmail (`ah_cred_test_server::webmail`) over real HTTP on
//! loopback; the forwarding-confirmation mail is taken through the real
//! correlation engine (`PendingLinkStore` + `PolledLinkInbox`: sender
//! allowlist, window, single use).
//!
//! # Fakes, and why each is justified
//!
//! * **The mail provider** is the mock Gmail of `ah-cred-test-server`. A real
//!   Gmail account cannot be used in CI (no test accounts, anti-automation,
//!   and the operator's accounts are out of bounds); the mock renders the
//!   labels the playbook's locators address, applies Google's API
//!   restrictions, and scripts the step-up challenge.
//! * **The browser** is the hermetic `FormBrowser` (`test-support`), the only
//!   hidden-window browser, which loads loopback URLs only. A visible browser
//!   cannot run headless CI; the window policy it would be subject to is
//!   tested directly (`test_forwarding_playbook_hidden_window_refused_for_real_provider`).
//! * **The login mailbox** is `InMemoryChannel`: the `LoginMailChannel` seam
//!   over the in-memory correlation engine, so these framework tests need no
//!   database. The mail the mock "sends" is handed to that engine as already
//!   DKIM-authenticated by its sender domain; DKIM/DMARC verification and the
//!   database-backed mailboxes are covered by the inbound tests, and the two
//!   named M23 verification tests
//!   (`ah-rest-server/tests/email_forwarding_playbooks.rs`) run the same
//!   playbooks through the real inbound message API and login mailboxes.
//! * **The operator** is `ScriptedPrompter`, which completes, ignores or
//!   cancels a step-up the way a person at the window would.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cred_test_server::webmail::{
    OutboundKind, OutboundMail, SERVICE_ACCOUNT_TEST_PRIVATE_KEY_PEM, SettingsTab, StepUpTrigger,
    WebmailConfig, WebmailHandle, WorkspaceDelegation, serve_webmail,
};
use ah_credentials::email_link::{
    InboundEmail, InboxError, LoginLinkInbox, PendingLinkStore, PolledLinkInbox,
    RecordingInboundSource, ResolvedLink,
};
use ah_credentials::forwarding_setup::browser::{BrowserError, ElementInfo, FormBrowser};
use ah_credentials::forwarding_setup::gmail_api::{SCOPE_SETTINGS_BASIC, SCOPE_SETTINGS_SHARING};
use ah_credentials::forwarding_setup::{
    AppliedChange, ConfirmationFollower, ForwardingConfirmation, ForwardingSetupSession, GmailApi,
    GmailApiPlaybook, GmailUiLocators, GmailUiPlaybook, HermeticEndpoint, Locator, MailProvider,
    OperatorPrompter, PlaybookError, PlaybookRunner, PlaybookTarget, RunnerConfig, ScopeViolation,
    ServiceAccountKey, SetupBrowser, SetupCancel, SetupFailure, SetupReport, SetupRequest,
    StepKind, StepOutcome, StepUpPrompt, parse_gmail_filter_row,
};
use ah_credentials::login_mail_channel::{LoginMailChannel, LoginMailChannelError, PendingLogin};
use ah_credentials::login_sender_profiles::LoginSenderProfiles;
use ah_credentials::test_utils::TestLog;
use chrono::Utc;
use uuid::Uuid;
use zeroize::Zeroizing;

const INBOUND: &str = "owner.login-fixturetoken1234@mail.example.test";
const ACCOUNT: &str = "mailbox-fixture";
const CLAUDE_SENDER: &str = "mail.anthropic.com";

fn claude_domains() -> Vec<String> {
    vec![CLAUDE_SENDER.to_string()]
}

/// The login mailbox over the in-memory correlation engine (header: Fakes).
#[derive(Default)]
struct InMemoryChannel {
    store: PendingLinkStore,
    source: RecordingInboundSource,
    opened: Mutex<Vec<(Uuid, String)>>,
    closed: Mutex<HashSet<Uuid>>,
}

impl InMemoryChannel {
    fn opened_profiles(&self) -> Vec<String> {
        self.opened.lock().unwrap().iter().map(|(_, p)| p.clone()).collect()
    }

    /// Whether any login this channel opened is still open.
    fn any_open(&self) -> bool {
        let closed = self.closed.lock().unwrap();
        self.opened
            .lock()
            .unwrap()
            .iter()
            .any(|(nonce, _)| self.store.is_open(*nonce) && !closed.contains(nonce))
    }

    fn deliver(&self, mail: &OutboundMail) {
        let domain = mail.from.rsplit('@').next().unwrap_or_default().to_string();
        self.source.deliver(InboundEmail {
            authenticated_domain: Some(domain),
            from: mail.from.clone(),
            subject: mail.subject.clone(),
            body: mail.body.clone(),
            received_at: Utc::now(),
        });
    }
}

#[async_trait::async_trait]
impl LoginMailChannel for InMemoryChannel {
    async fn open(
        &self,
        profile: &str,
        ttl: Option<Duration>,
    ) -> Result<PendingLogin, LoginMailChannelError> {
        let profiles = LoginSenderProfiles::built_in();
        let Some(found) = profiles.get(profile) else {
            return Err(LoginMailChannelError::Rejected(
                "unknown-sender-profile".into(),
            ));
        };
        let ttl = chrono::Duration::from_std(ttl.unwrap_or(Duration::from_secs(300))).unwrap();
        let now = Utc::now();
        let nonce = self.store.open(ACCOUNT, found.sender_domains.clone(), None, ttl, now);
        self.opened.lock().unwrap().push((nonce, profile.to_string()));
        Ok(PendingLogin {
            nonce,
            profile: profile.to_string(),
            sender_domains: found.sender_domains.clone(),
            expires_at: now + ttl,
        })
    }

    async fn take(&self, nonce: Uuid) -> Result<Option<ResolvedLink>, LoginMailChannelError> {
        if self.closed.lock().unwrap().contains(&nonce) || !self.store.is_open(nonce) {
            return Err(LoginMailChannelError::Gone {
                reason: "pending-login-gone".into(),
            });
        }
        match PolledLinkInbox::new(&self.source, &self.store)
            .take_link(ACCOUNT, Utc::now())
            .await
        {
            Ok(resolved) => Ok(Some(resolved)),
            // Refused mail (wrong sender, …) is dropped, like dispatch does.
            Err(InboxError::Empty | InboxError::Refused(_)) => Ok(None),
            Err(other) => Err(LoginMailChannelError::Unavailable(other.to_string())),
        }
    }

    async fn close(&self, nonce: Uuid) -> Result<bool, LoginMailChannelError> {
        Ok(self.closed.lock().unwrap().insert(nonce))
    }
}

/// What the scripted operator does at a step-up prompt.
#[derive(Clone)]
enum OnStepUp {
    /// Complete it in the window after a short delay.
    Complete(Arc<WebmailHandle>),
    /// Walk away.
    Ignore,
    /// Press Ctrl-C.
    Cancel(SetupCancel),
}

/// The operator (header: Fakes).
struct ScriptedPrompter {
    on_step_up: OnStepUp,
    /// Run on a notice (the consumer API path's "add the address").
    on_notice: Option<Arc<dyn Fn() + Send + Sync>>,
    events: Mutex<Vec<String>>,
}

impl ScriptedPrompter {
    fn new(on_step_up: OnStepUp) -> Self {
        Self {
            on_step_up,
            on_notice: None,
            events: Mutex::default(),
        }
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl OperatorPrompter for ScriptedPrompter {
    async fn step_up_required(&self, prompt: &StepUpPrompt) {
        assert!(
            prompt.instructions.contains("browser window"),
            "{}",
            prompt.instructions
        );
        assert!(!prompt.instructions.contains(INBOUND));
        self.events.lock().unwrap().push(format!(
            "step-up-required:{}:{}",
            prompt.step,
            prompt.kind.as_str()
        ));
        match &self.on_step_up {
            OnStepUp::Complete(mock) => {
                let mock = Arc::clone(mock);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    mock.complete_step_up();
                });
            }
            OnStepUp::Ignore => {}
            OnStepUp::Cancel(cancel) => cancel.cancel(),
        }
    }

    async fn step_up_cleared(&self, prompt: &StepUpPrompt) {
        self.events.lock().unwrap().push(format!("step-up-cleared:{}", prompt.step));
    }

    async fn notice(&self, _message: &str) {
        self.events.lock().unwrap().push("notice".into());
        if let Some(action) = &self.on_notice {
            action();
        }
    }
}

/// The mock, a relay of its outbox into the login mailbox (as the internet
/// would deliver it), and a record of everything it sent.
struct Fixture {
    mock: Arc<WebmailHandle>,
    channel: Arc<InMemoryChannel>,
    sent: Arc<Mutex<Vec<OutboundMail>>>,
    _relay: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn start(config: WebmailConfig) -> Self {
        let mock = Arc::new(
            serve_webmail(SocketAddr::from(([127, 0, 0, 1], 0)), config)
                .await
                .expect("mock"),
        );
        let channel = Arc::new(InMemoryChannel::default());
        let sent: Arc<Mutex<Vec<OutboundMail>>> = Arc::default();
        let mut outbox = mock.take_outbox();
        let relay = {
            let (channel, sent) = (Arc::clone(&channel), Arc::clone(&sent));
            tokio::spawn(async move {
                while let Some(mail) = outbox.recv().await {
                    if mail.to.eq_ignore_ascii_case(INBOUND) {
                        channel.deliver(&mail);
                    }
                    sent.lock().unwrap().push(mail);
                }
            })
        };
        Self {
            mock,
            channel,
            sent,
            _relay: relay,
        }
    }

    fn target(&self) -> PlaybookTarget {
        PlaybookTarget::hermetic(&self.mock.base).expect("loopback target")
    }

    fn request(&self) -> SetupRequest {
        SetupRequest {
            inbound: INBOUND.to_string(),
            sender_domains: claude_domains(),
            target: self.target(),
        }
    }

    fn confirmations_sent(&self) -> usize {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.kind == OutboundKind::ForwardingConfirmation)
            .count()
    }
}

fn fast_config(step_up_timeout: Duration) -> RunnerConfig {
    RunnerConfig {
        poll_interval: Duration::from_millis(100),
        step_up_timeout,
        confirmation_timeout: Duration::from_secs(20),
        max_step_ups_per_step: 3,
        confirmation_ttl: Some(Duration::from_secs(120)),
    }
}

async fn run_gmail_ui(
    fixture: &Fixture,
    browser: &dyn SetupBrowser,
    prompter: &ScriptedPrompter,
    cancel: SetupCancel,
    config: RunnerConfig,
) -> Result<SetupReport, Box<SetupFailure>> {
    let playbook = GmailUiPlaybook::new(MailProvider::ConsumerGmail).unwrap();
    PlaybookRunner::new(fixture.channel.as_ref(), prompter)
        .unwrap()
        .with_browser(browser)
        .with_cancel(cancel)
        .with_config(config)
        .run(&playbook, &fixture.request())
        .await
}

fn outcomes(transcript: &[ah_credentials::forwarding_setup::StepRecord]) -> Vec<String> {
    transcript
        .iter()
        .map(|r| {
            let outcome = match &r.outcome {
                StepOutcome::Done => "done".to_string(),
                StepOutcome::AlreadySatisfied => "already-satisfied".to_string(),
                StepOutcome::StepUpCleared(kind) => format!("step-up-cleared:{}", kind.as_str()),
            };
            format!("{}:{}:{outcome}", r.step, r.kind.as_str())
        })
        .collect()
}

/// A step-up during the forwarding-address registration is detected, the
/// operator is prompted, and after it clears the interrupted step re-runs
/// from its start and the whole playbook completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_forwarding_playbook_step_up_pause_resumes() {
    let log = TestLog::new("test_forwarding_playbook_step_up_pause_resumes");
    let fixture = Fixture::start(WebmailConfig::default()).await;
    fixture.mock.set_step_up(StepUpTrigger::OnAddForwardingAddress);
    let browser = FormBrowser::new().unwrap();
    let prompter = ScriptedPrompter::new(OnStepUp::Complete(Arc::clone(&fixture.mock)));

    let report = run_gmail_ui(
        &fixture,
        &browser,
        &prompter,
        SetupCancel::new(),
        fast_config(Duration::from_secs(20)),
    )
    .await
    .unwrap_or_else(|failure| panic!("{}", failure.summary()));
    let transcript = outcomes(&report.transcript);
    log.append(format!(
        "transcript: {transcript:?}; events: {:?}",
        prompter.events()
    ));

    assert_eq!(
        transcript,
        [
            "pre-change-step-up-checkpoint:step-up:already-satisfied",
            "register-forwarding-address:step-up:step-up-cleared:password",
            "register-forwarding-address:browser:done",
            "await-confirmation:await-confirmation:done",
            "keep-global-forwarding-disabled:browser:already-satisfied",
            "create-sender-filter:browser:done",
            "verify-scope:verify:done",
        ]
    );
    assert_eq!(
        prompter.events(),
        [
            "step-up-required:register-forwarding-address:password",
            "step-up-cleared:register-forwarding-address"
        ]
    );
    assert_eq!(
        report.applied,
        [
            AppliedChange::ForwardingAddressRegistered,
            AppliedChange::ForwardingAddressConfirmed,
            AppliedChange::SenderFilterCreated
        ]
    );
    assert_eq!(report.scope.scoped_filters, 1);
    assert!(!report.scope.global_forwarding_elsewhere);

    let settings = fixture.mock.settings();
    assert_eq!(
        settings.addresses.len(),
        1,
        "registered once despite the re-run"
    );
    assert!(settings.addresses[0].verified);
    assert_eq!(settings.auto_forward, None, "global forwarding stays off");
    assert_eq!(settings.filters.len(), 1);
    assert_eq!(settings.filters[0].from.as_deref(), Some(CLAUDE_SENDER));
    assert_eq!(settings.filters[0].forward, INBOUND);
    assert_eq!(fixture.confirmations_sent(), 1);
    assert!(fixture.mock.step_up_pages_served() >= 1);
    assert_eq!(
        fixture.channel.opened_profiles(),
        ["google-forwarding-confirmation"]
    );
    assert!(
        !fixture.channel.any_open(),
        "the confirmation login was consumed"
    );
}

/// A step-up the operator never completes times out. Interrupting the
/// registration leaves nothing at the provider; interrupting the filter
/// leaves exactly the confirmed address, and the report says so. A re-run
/// after the operator completes the challenge finishes without repeating
/// what was done.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_forwarding_playbook_step_up_timeout_reports_residue() {
    let log = TestLog::new("test_forwarding_playbook_step_up_timeout_reports_residue");

    // Leg 1: the registration is challenged.
    let fixture = Fixture::start(WebmailConfig::default()).await;
    fixture.mock.set_step_up(StepUpTrigger::OnAddForwardingAddress);
    let browser = FormBrowser::new().unwrap();
    let prompter = ScriptedPrompter::new(OnStepUp::Ignore);
    let failure = run_gmail_ui(
        &fixture,
        &browser,
        &prompter,
        SetupCancel::new(),
        fast_config(Duration::from_millis(1500)),
    )
    .await
    .expect_err("the step-up is never completed");
    log.append(failure.summary());
    assert_eq!(
        failure.error,
        PlaybookError::StepUpTimedOut("register-forwarding-address")
    );
    assert!(failure.applied.is_empty());
    assert!(
        failure.confirmation_login_closed,
        "the opened confirmation login is closed"
    );
    assert!(!fixture.channel.any_open());
    assert!(failure.summary().contains("Nothing was changed"));
    let settings = fixture.mock.settings();
    assert!(settings.addresses.is_empty() && settings.filters.is_empty());
    assert_eq!(settings.auto_forward, None);

    // Leg 2: the filter is challenged.
    let fixture = Fixture::start(WebmailConfig::default()).await;
    fixture.mock.set_step_up(StepUpTrigger::OnCreateFilter);
    let browser = FormBrowser::new().unwrap();
    let failure = run_gmail_ui(
        &fixture,
        &browser,
        &prompter,
        SetupCancel::new(),
        fast_config(Duration::from_millis(1500)),
    )
    .await
    .expect_err("the step-up is never completed");
    log.append(failure.summary());
    assert_eq!(
        failure.error,
        PlaybookError::StepUpTimedOut("create-sender-filter")
    );
    assert_eq!(
        failure.applied,
        [
            AppliedChange::ForwardingAddressRegistered,
            AppliedChange::ForwardingAddressConfirmed
        ]
    );
    assert!(
        !failure.confirmation_login_closed,
        "it was consumed, nothing left to close"
    );
    assert!(!fixture.channel.any_open());
    let summary = failure.summary();
    assert!(summary.contains("forwarding-address-registered"));
    assert!(summary.contains("nothing is forwarded to it until a filter uses it"));
    assert!(!summary.contains(INBOUND));
    let settings = fixture.mock.settings();
    assert_eq!(settings.addresses.len(), 1);
    assert!(settings.addresses[0].verified);
    assert!(settings.filters.is_empty(), "nothing is forwarded yet");

    // The operator completes the challenge later; a re-run is idempotent.
    fixture.mock.complete_step_up();
    let prompter = ScriptedPrompter::new(OnStepUp::Ignore);
    let report = run_gmail_ui(
        &fixture,
        &browser,
        &prompter,
        SetupCancel::new(),
        fast_config(Duration::from_secs(5)),
    )
    .await
    .unwrap_or_else(|failure| panic!("{}", failure.summary()));
    log.append(format!("re-run: {:?}", outcomes(&report.transcript)));
    assert_eq!(report.applied, [AppliedChange::SenderFilterCreated]);
    assert!(
        outcomes(&report.transcript)
            .contains(&"register-forwarding-address:browser:already-satisfied".to_string())
    );
    assert_eq!(fixture.mock.settings().addresses.len(), 1);
    assert_eq!(fixture.mock.settings().filters.len(), 1);
    assert_eq!(fixture.confirmations_sent(), 1, "no second confirmation");
}

/// Cancelling at a step-up prompt stops the run at once and reports exactly
/// what was left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_forwarding_playbook_cancel_reports_residue() {
    let log = TestLog::new("test_forwarding_playbook_cancel_reports_residue");
    let fixture = Fixture::start(WebmailConfig::default()).await;
    fixture.mock.set_step_up(StepUpTrigger::OnCreateFilter);
    let browser = FormBrowser::new().unwrap();
    let cancel = SetupCancel::new();
    let prompter = ScriptedPrompter::new(OnStepUp::Cancel(cancel.clone()));
    let started = std::time::Instant::now();
    let failure = run_gmail_ui(
        &fixture,
        &browser,
        &prompter,
        cancel,
        fast_config(Duration::from_secs(60)),
    )
    .await
    .expect_err("cancelled");
    log.append(failure.summary());
    assert_eq!(failure.error, PlaybookError::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "cancel does not wait for the timeout"
    );
    assert_eq!(
        failure.applied,
        [
            AppliedChange::ForwardingAddressRegistered,
            AppliedChange::ForwardingAddressConfirmed
        ]
    );
    assert!(fixture.mock.settings().filters.is_empty());
    assert!(!fixture.channel.any_open());
}

/// Hidden mode can only be used against a hermetic mock: the runner refuses
/// a hidden browser with a production target before it opens anything, the
/// hidden browser refuses real URLs, and a hermetic target refuses
/// non-loopback hosts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_forwarding_playbook_hidden_window_refused_for_real_provider() {
    let log = TestLog::new("test_forwarding_playbook_hidden_window_refused_for_real_provider");
    let channel = InMemoryChannel::default();
    let prompter = ScriptedPrompter::new(OnStepUp::Ignore);
    let browser = FormBrowser::new().unwrap();
    for provider in [MailProvider::ConsumerGmail, MailProvider::GoogleWorkspace] {
        let playbook = GmailUiPlaybook::new(provider).unwrap();
        let failure = PlaybookRunner::new(&channel, &prompter)
            .unwrap()
            .with_browser(&browser)
            .run(
                &playbook,
                &SetupRequest {
                    inbound: INBOUND.to_string(),
                    sender_domains: claude_domains(),
                    target: PlaybookTarget::Production,
                },
            )
            .await
            .expect_err("hidden + production is refused");
        log.append(failure.summary());
        assert_eq!(failure.error, PlaybookError::HiddenWindowRefused);
        assert!(failure.transcript.is_empty() && failure.applied.is_empty());
    }
    assert!(channel.opened_profiles().is_empty(), "nothing was opened");

    // The hidden browser cannot reach a real provider on its own either.
    assert!(
        browser
            .goto("https://mail.google.com/mail/u/0/#settings/fwdandpop")
            .await
            .is_err()
    );
    // A hermetic target is loopback only.
    for host in [
        "https://mail.google.com",
        "http://mail.google.com.127.0.0.1.example",
    ] {
        assert!(matches!(
            HermeticEndpoint::new(host),
            Err(PlaybookError::InvalidTarget(_))
        ));
    }
    // A settings-UI playbook without a browser does not run.
    let failure = PlaybookRunner::new(&channel, &prompter)
        .unwrap()
        .run(
            &GmailUiPlaybook::new(MailProvider::ConsumerGmail).unwrap(),
            &SetupRequest {
                inbound: INBOUND.to_string(),
                sender_domains: claude_domains(),
                target: PlaybookTarget::Production,
            },
        )
        .await
        .expect_err("no browser");
    assert_eq!(failure.error, PlaybookError::BrowserRequired);
}

/// The verification gate fails a rule that is not sender-scoped and global
/// forwarding to the login address, and the playbook leaves the operator's
/// own filters alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_forwarding_scope_gate_rejects_unscoped_rule_and_global_forwarding() {
    let log =
        TestLog::new("test_forwarding_scope_gate_rejects_unscoped_rule_and_global_forwarding");

    // A pre-existing unscoped filter to the login address: the playbook adds
    // its scoped filter, and the gate still fails on the unscoped one.
    for (unscoped, expected_from) in [
        (None, None),
        (
            Some("mail.anthropic.com OR gmail.com"),
            Some("mail.anthropic.com OR gmail.com"),
        ),
        (Some("anthropic.com"), Some("anthropic.com")),
    ] {
        let fixture = Fixture::start(WebmailConfig::default()).await;
        fixture.mock.seed_confirmed_address(INBOUND);
        fixture.mock.seed_filter(unscoped, INBOUND);
        let browser = FormBrowser::new().unwrap();
        let prompter = ScriptedPrompter::new(OnStepUp::Ignore);
        let failure = run_gmail_ui(
            &fixture,
            &browser,
            &prompter,
            SetupCancel::new(),
            fast_config(Duration::from_secs(5)),
        )
        .await
        .expect_err("the gate fails");
        log.append(failure.summary());
        assert_eq!(
            failure.error,
            PlaybookError::ScopeViolations(vec![ScopeViolation::FilterNotSenderScoped {
                from: expected_from.map(str::to_string)
            }])
        );
        assert_eq!(failure.applied, [AppliedChange::SenderFilterCreated]);
        let settings = fixture.mock.settings();
        assert_eq!(
            settings.filters.len(),
            2,
            "the operator's filter is not deleted"
        );
        assert_eq!(
            fixture.channel.opened_profiles().len(),
            0,
            "already confirmed"
        );
    }

    // Global forwarding to the login address, on a path that cannot turn it
    // off (consumer Gmail API): the gate fails.
    let fixture = Fixture::start(WebmailConfig::default()).await;
    fixture.mock.seed_confirmed_address(INBOUND);
    fixture.mock.seed_filter(Some(CLAUDE_SENDER), INBOUND);
    fixture.mock.set_auto_forward(Some(INBOUND));
    let api = GmailApi::new(
        &fixture.target(),
        "me",
        Zeroizing::new("consumer-token-fixture".to_string()),
    )
    .unwrap();
    let prompter = ScriptedPrompter::new(OnStepUp::Ignore);
    let failure = PlaybookRunner::new(fixture.channel.as_ref(), &prompter)
        .unwrap()
        .with_config(fast_config(Duration::from_secs(5)))
        .run(&GmailApiPlaybook::consumer(api), &fixture.request())
        .await
        .expect_err("global forwarding to the login address");
    log.append(failure.summary());
    assert_eq!(
        failure.error,
        PlaybookError::ScopeViolations(vec![ScopeViolation::GlobalForwardingToInbound])
    );
    assert!(failure.applied.is_empty());

    // The settings-UI playbook turns it off instead, and passes.
    let browser = FormBrowser::new().unwrap();
    let report = run_gmail_ui(
        &fixture,
        &browser,
        &prompter,
        SetupCancel::new(),
        fast_config(Duration::from_secs(5)),
    )
    .await
    .unwrap_or_else(|failure| panic!("{}", failure.summary()));
    assert_eq!(report.applied, [AppliedChange::GlobalForwardingDisabled]);
    assert_eq!(fixture.mock.settings().auto_forward, None);

    // Forward-all to the operator's own other address is theirs: left on,
    // noted, and the gate passes.
    fixture.mock.seed_confirmed_address("backup@example.org");
    fixture.mock.set_auto_forward(Some("backup@example.org"));
    let report = run_gmail_ui(
        &fixture,
        &browser,
        &prompter,
        SetupCancel::new(),
        fast_config(Duration::from_secs(5)),
    )
    .await
    .unwrap_or_else(|failure| panic!("{}", failure.summary()));
    assert!(report.applied.is_empty());
    assert!(report.scope.global_forwarding_elsewhere);
    assert_eq!(
        fixture.mock.settings().auto_forward.as_deref(),
        Some("backup@example.org")
    );
}

/// Google Workspace with domain-wide delegation: a signed service-account
/// assertion yields a delegated token, the playbook creates the forwarding
/// address, confirms it from the login mailbox, turns off forward-all that
/// targeted the address, creates the sender-scoped filter and passes the
/// gate. A consumer token cannot create forwarding addresses, and a
/// delegation for another user is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_workspace_api_playbook_creates_address_and_scoped_filter() {
    let log = TestLog::new("test_workspace_api_playbook_creates_address_and_scoped_filter");
    let user = "owner@workspace.example.com";
    let client_email = "forwarding-setup@fixture-project.iam.example.com";
    let fixture = Fixture::start(WebmailConfig {
        account_email: user.to_string(),
        workspace: Some(WorkspaceDelegation {
            client_email: client_email.to_string(),
        }),
        ..WebmailConfig::default()
    })
    .await;
    // A misconfiguration the playbook must clean up: forward-all already
    // points at the login address (it takes effect once it is confirmed).
    fixture.mock.set_auto_forward(Some(INBOUND));
    let target = fixture.target();
    let key = ServiceAccountKey::from_json(
        &serde_json::json!({
            "type": "service_account",
            "client_email": client_email,
            "private_key": SERVICE_ACCOUNT_TEST_PRIVATE_KEY_PEM,
            "token_uri": format!("{}/oauth2/token", fixture.mock.base),
        })
        .to_string(),
    )
    .unwrap();
    assert!(!format!("{key:?}").contains("PRIVATE KEY"));

    // Delegation for another user is refused by the token endpoint.
    let refused = key
        .delegated_access_token(
            "someone-else@workspace.example.com",
            &[SCOPE_SETTINGS_BASIC, SCOPE_SETTINGS_SHARING],
            &target,
        )
        .await
        .expect_err("not this user");
    log.append(format!("other user: {refused}"));
    // A consumer token cannot call forwardingAddresses.create.
    let consumer = GmailApi::new(
        &target,
        "me",
        Zeroizing::new("consumer-token-fixture".into()),
    )
    .unwrap();
    let error = consumer.create_forwarding_address(INBOUND).await.expect_err("restricted");
    assert!(
        error.to_string().contains("delegated domain-wide authority"),
        "{error}"
    );
    // The production token endpoint is the only one a production run accepts.
    let foreign = ServiceAccountKey::from_json(
        &serde_json::json!({
            "type": "service_account",
            "client_email": client_email,
            "private_key": SERVICE_ACCOUNT_TEST_PRIVATE_KEY_PEM,
            "token_uri": "https://token.attacker.example/token",
        })
        .to_string(),
    )
    .unwrap();
    assert!(matches!(
        foreign
            .delegated_access_token(user, &[SCOPE_SETTINGS_BASIC], &PlaybookTarget::Production)
            .await,
        Err(PlaybookError::Invalid(_))
    ));

    let token = key
        .delegated_access_token(
            user,
            &[SCOPE_SETTINGS_BASIC, SCOPE_SETTINGS_SHARING],
            &target,
        )
        .await
        .expect("delegated token");
    let api = GmailApi::new(&target, user, token).unwrap();
    let prompter = ScriptedPrompter::new(OnStepUp::Ignore);
    let report = PlaybookRunner::new(fixture.channel.as_ref(), &prompter)
        .unwrap()
        .with_config(fast_config(Duration::from_secs(5)))
        .run(&GmailApiPlaybook::workspace(api), &fixture.request())
        .await
        .unwrap_or_else(|failure| panic!("{}", failure.summary()));
    log.append(format!("transcript: {:?}", outcomes(&report.transcript)));
    assert_eq!(
        report.applied,
        [
            AppliedChange::ForwardingAddressRegistered,
            AppliedChange::ForwardingAddressConfirmed,
            AppliedChange::GlobalForwardingDisabled,
            AppliedChange::SenderFilterCreated
        ]
    );
    assert!(report.transcript.iter().all(|r| r.kind != StepKind::StepUp));
    assert!(
        prompter.events().is_empty(),
        "zero-touch: no operator prompt"
    );
    let settings = fixture.mock.settings();
    assert_eq!(settings.auto_forward, None);
    assert_eq!(settings.addresses.len(), 1);
    assert!(settings.addresses[0].verified);
    assert_eq!(settings.filters.len(), 1);
    assert_eq!(settings.filters[0].from.as_deref(), Some(CLAUDE_SENDER));
    assert_eq!(fixture.confirmations_sent(), 1);

    // No other mail is forwarded.
    assert_eq!(
        fixture.mock.simulate_incoming("billing@bank.example", "Statement", "hello"),
        Vec::<String>::new()
    );
    assert_eq!(
        fixture.mock.simulate_incoming("no-reply@mail.anthropic.com", "Sign in", "link"),
        [INBOUND]
    );
}

/// A `ForwardingSetupSession` never opens with a login profile, never takes
/// login mail, and a confirmation link off the provider's origins is never
/// opened.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_forwarding_setup_session_refuses_login_profiles_and_foreign_links() {
    let log =
        TestLog::new("test_forwarding_setup_session_refuses_login_profiles_and_foreign_links");
    let channel = InMemoryChannel::default();
    for profile in ["claude", "openai", "cursor"] {
        assert_eq!(
            ForwardingSetupSession::open_for_profile(&channel, profile, None)
                .await
                .unwrap_err(),
            PlaybookError::NotAConfirmationProfile(profile.to_string())
        );
    }
    assert!(channel.opened_profiles().is_empty());
    assert!(matches!(
        ForwardingSetupSession::open(&channel, MailProvider::OutlookM365, None).await,
        Err(PlaybookError::NoConfirmationProfile(
            MailProvider::OutlookM365
        ))
    ));

    // A Claude login mail reaching the login address during setup is not the
    // session's to take.
    let mut session = ForwardingSetupSession::open(&channel, MailProvider::ConsumerGmail, None)
        .await
        .unwrap();
    channel.deliver(&OutboundMail {
        kind: OutboundKind::Forwarded,
        to: INBOUND.to_string(),
        from: "no-reply@mail.anthropic.com".to_string(),
        subject: "Sign in".to_string(),
        body: "Click https://claude.example.test/magic-link#fixture to sign in.".to_string(),
    });
    assert_eq!(
        session
            .wait(
                Duration::from_millis(600),
                Duration::from_millis(100),
                &SetupCancel::new()
            )
            .await
            .unwrap_err(),
        PlaybookError::ConfirmationTimedOut
    );
    assert!(session.close().await);
    assert!(!channel.any_open());

    // Links are trusted only on the provider's confirmation origins.
    let confirmation = |link: &str| ForwardingConfirmation {
        link: Some(link.to_string()),
        code: None,
        sender_domain: "google.com".to_string(),
    };
    let production = PlaybookTarget::Production;
    assert_eq!(
        confirmation("https://mail-settings.google.com/mail/vf-fixture")
            .trusted_link(MailProvider::ConsumerGmail, &production),
        Ok(Some("https://mail-settings.google.com/mail/vf-fixture"))
    );
    for foreign in [
        "https://mail-settings.google.com.attacker.example/vf",
        "http://mail-settings.google.com/mail/vf-fixture",
        "https://attacker.example/mail-settings.google.com",
    ] {
        assert_eq!(
            confirmation(foreign).trusted_link(MailProvider::ConsumerGmail, &production),
            Err(PlaybookError::UntrustedConfirmationLink),
            "{foreign}"
        );
        assert_eq!(
            ConfirmationFollower::new()
                .unwrap()
                .follow(foreign, MailProvider::ConsumerGmail, &production)
                .await,
            Err(PlaybookError::UntrustedConfirmationLink)
        );
    }
    let debug = format!(
        "{:?}",
        confirmation("https://mail-settings.google.com/mail/vf-secret")
    );
    assert!(!debug.contains("vf-secret"), "{debug}");
    log.append("refusals verified");
}

/// A loopback HTTP server that answers every request with `response` and
/// counts the connections it accepted. Raw sockets rather than the mock
/// Gmail, because the test needs a server that redirects off-origin and one
/// that must never be reached.
async fn canned_http_server(
    response: impl Fn(SocketAddr) -> String + Send + Sync + 'static,
) -> (SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let _ = socket.write_all(response(addr).as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (addr, hits)
}

/// The `ConfirmationFollower` never leaves the provider's confirmation
/// origins, even through a redirect (the off-origin URL is never
/// requested), and its errors never carry the link, which is bearer
/// material.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_confirmation_follower_stays_on_provider_origins() {
    let log = TestLog::new("test_confirmation_follower_stays_on_provider_origins");
    let (elsewhere, elsewhere_hits) = canned_http_server(|_| {
        "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok".to_string()
    })
    .await;
    let (provider, provider_hits) = canned_http_server(move |_| {
        format!(
            "HTTP/1.1 302 Found\r\nlocation: http://{elsewhere}/landing\r\ncontent-length: \
             0\r\nconnection: close\r\n\r\n"
        )
    })
    .await;
    let target = PlaybookTarget::hermetic(&format!("http://{provider}")).unwrap();
    let follower = ConfirmationFollower::new().unwrap();
    let link = format!("http://{provider}/mail-settings/vf/secret-fixture-token");
    assert_eq!(
        follower.follow(&link, MailProvider::ConsumerGmail, &target).await,
        Err(PlaybookError::UntrustedConfirmationLink)
    );
    assert_eq!(
        provider_hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the link itself was opened"
    );
    assert_eq!(
        elsewhere_hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the off-origin redirect target was never requested"
    );

    // A transport failure names what failed, not the link.
    let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap();
    let target = PlaybookTarget::hermetic(&format!("http://{closed}")).unwrap();
    let link = format!("http://{closed}/mail-settings/vf/secret-fixture-token");
    let error = follower
        .follow(&link, MailProvider::ConsumerGmail, &target)
        .await
        .expect_err("nothing listens there");
    log.append(format!("transport error: {error}"));
    assert!(matches!(error, PlaybookError::Confirmation(_)), "{error:?}");
    assert!(
        !error.to_string().contains("secret-fixture-token"),
        "{error}"
    );
}

/// Load `path` of the mock in `browser` and return what `locator` matches.
async fn query_mock(
    browser: &FormBrowser,
    mock: &WebmailHandle,
    path: &str,
    locator: &Locator,
) -> Vec<ElementInfo> {
    browser.goto(&format!("{}{path}", mock.base)).await.expect("load the mock page");
    browser.query(locator).await.expect("query")
}

/// CM5 part A2: the Gmail playbook reads the forwarding state the way Gmail
/// shows it — confirmed addresses from the options of the "Forward a copy of
/// incoming mail to" combobox, pending ones from the row with "Re-send
/// email", global forwarding from the radio buttons, filters from the
/// "Matches:" / "Do this:" rows — and refuses (`unexpected-page`) instead of
/// guessing when a row or the Forwarding section mentions the login address
/// in a way it cannot read, and when a control it must use once appears
/// twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_gmail_settings_reader_reads_realistic_markup_and_fails_closed() {
    let log = TestLog::new("test_gmail_settings_reader_reads_realistic_markup_and_fails_closed");

    // --- The reads, through the playbook's own locators.
    let fixture = Fixture::start(WebmailConfig::default()).await;
    fixture.mock.seed_confirmed_address(INBOUND);
    fixture.mock.seed_confirmed_address("backup@example.org");
    fixture.mock.add_forwarding_address_as_user("pending@example.org");
    fixture.mock.set_auto_forward(Some("backup@example.org"));
    fixture.mock.seed_filter(Some(CLAUDE_SENDER), INBOUND);
    fixture.mock.seed_filter(None, "backup@example.org");
    let browser = FormBrowser::new().unwrap();
    let mock = fixture.mock.as_ref();
    let fwd = "/gmail/settings/fwdandpop";

    let combobox = query_mock(&browser, mock, fwd, &GmailUiLocators::forward_copy_target()).await;
    assert_eq!(combobox.len(), 1);
    let mut confirmed: Vec<_> = combobox[0].options.iter().map(|o| o.value.clone()).collect();
    confirmed.sort();
    assert_eq!(confirmed, ["backup@example.org", INBOUND]);
    assert_eq!(combobox[0].value.as_deref(), Some("backup@example.org"));
    let pending: Vec<_> = browser
        .query(&GmailUiLocators::forwarding_rows())
        .await
        .unwrap()
        .into_iter()
        .filter(|row| row.text.contains("Re-send email"))
        .collect();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].text.contains("pending@example.org"));
    let copy = browser.query(&GmailUiLocators::forward_copy()).await.unwrap();
    let disable = browser.query(&GmailUiLocators::disable_forwarding()).await.unwrap();
    assert_eq!(
        (copy[0].checked, disable[0].checked),
        (Some(true), Some(false))
    );
    let rows = query_mock(
        &browser,
        mock,
        "/gmail/settings/filters",
        &GmailUiLocators::filter_rows(),
    )
    .await;
    let parsed: Vec<_> = rows.iter().filter_map(|r| parse_gmail_filter_row(&r.text)).collect();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].from.as_deref(), Some(CLAUDE_SENDER));
    assert_eq!(parsed[0].forward_to.as_deref(), Some(INBOUND));
    assert_eq!(parsed[1].from, None);

    // The whole playbook reads the same state: everything is in place, the
    // other forward-all is noted, and nothing is changed.
    let prompter = ScriptedPrompter::new(OnStepUp::Ignore);
    let report = run_gmail_ui(
        &fixture,
        &browser,
        &prompter,
        SetupCancel::new(),
        fast_config(Duration::from_secs(5)),
    )
    .await
    .unwrap_or_else(|failure| panic!("{}", failure.summary()));
    log.append(format!("read: {:?}", outcomes(&report.transcript)));
    assert!(report.applied.is_empty());
    assert_eq!(report.scope.scoped_filters, 1);
    assert!(report.scope.global_forwarding_elsewhere);

    // A pending login address is read as pending: the playbook asks Gmail to
    // re-send the confirmation instead of adding the address again.
    let fixture = Fixture::start(WebmailConfig::default()).await;
    fixture.mock.add_forwarding_address_as_user(INBOUND);
    let report = run_gmail_ui(
        &fixture,
        &FormBrowser::new().unwrap(),
        &prompter,
        SetupCancel::new(),
        fast_config(Duration::from_secs(5)),
    )
    .await
    .unwrap_or_else(|failure| panic!("{}", failure.summary()));
    log.append(format!("pending: {:?}", outcomes(&report.transcript)));
    assert_eq!(
        report.applied,
        [
            AppliedChange::ForwardingAddressConfirmed,
            AppliedChange::SenderFilterCreated
        ]
    );
    assert_eq!(
        fixture.mock.settings().addresses.len(),
        1,
        "not added twice"
    );
    assert_eq!(
        fixture.confirmations_sent(),
        2,
        "the user's, then the re-send"
    );

    // --- Fail closed: what cannot be read is refused before anything changes.
    let unreadable = [
        (
            SettingsTab::Filters,
            format!("<tr><td>Forwards to {INBOUND} when the moon is full</td></tr>"),
            "a filter row naming the login address that does not parse",
            true,
        ),
        (
            SettingsTab::Filters,
            format!("<tr><td>Matches: from:(x.example Do this: Forward to {INBOUND}</td></tr>"),
            "a malformed sender criterion",
            true,
        ),
        (
            SettingsTab::Filters,
            format!("<tr><td>Matches: to:({INBOUND})</td><td>Do this: Skip Inbox</td></tr>"),
            "a filter row naming the login address other than as its destination",
            true,
        ),
        (
            SettingsTab::Forwarding,
            format!("<tr><td>Forwarding to {INBOUND} is paused</td></tr>"),
            "the login address outside the combobox and the pending rows",
            false,
        ),
        (
            SettingsTab::Forwarding,
            "<tr><td><input type=\"radio\" id=\"y0\" name=\"y\"><label for=\"y0\">Disable \
             forwarding</label> <input type=\"radio\" id=\"y1\" name=\"y\" checked><label \
             for=\"y1\">Forward a copy of incoming mail to</label></td></tr>"
                .to_string(),
            "forward-all on without a readable destination",
            false,
        ),
        (
            SettingsTab::Forwarding,
            "<tr><td><input type=\"radio\" id=\"x\" name=\"x\"><label for=\"x\">Disable \
             forwarding</label></td></tr>"
                .to_string(),
            "a duplicated forwarding option",
            true,
        ),
    ];
    for (tab, row, what, inbound_confirmed) in unreadable {
        let fixture = Fixture::start(WebmailConfig::default()).await;
        if inbound_confirmed {
            fixture.mock.seed_confirmed_address(INBOUND);
        }
        fixture.mock.inject_row(tab, &row);
        let failure = run_gmail_ui(
            &fixture,
            &FormBrowser::new().unwrap(),
            &prompter,
            SetupCancel::new(),
            fast_config(Duration::from_secs(5)),
        )
        .await
        .expect_err(what);
        log.append(format!("{what}: {}", failure.summary()));
        assert!(
            matches!(failure.error, PlaybookError::Page(_)),
            "{what}: {:?}",
            failure.error
        );
        assert_eq!(failure.error.code(), "unexpected-page");
        assert!(failure.applied.is_empty(), "{what}");
        assert!(!failure.summary().contains(INBOUND), "{what}");
        assert!(fixture.mock.settings().filters.is_empty(), "{what}");
    }

    // A control an action needs exactly once, shown twice, is refused rather
    // than clicked at random.
    let fixture = Fixture::start(WebmailConfig::default()).await;
    fixture.mock.inject_row(
        SettingsTab::Forwarding,
        "<tr><td><form method=\"post\" action=\"/gmail/settings/fwdandpop/add-start\">\
         <input type=\"submit\" value=\"Add a forwarding address\"></form></td></tr>",
    );
    let failure = run_gmail_ui(
        &fixture,
        &FormBrowser::new().unwrap(),
        &prompter,
        SetupCancel::new(),
        fast_config(Duration::from_secs(5)),
    )
    .await
    .expect_err("ambiguous");
    log.append(format!("ambiguous: {}", failure.summary()));
    assert!(
        matches!(
            failure.error,
            PlaybookError::Browser(BrowserError::Ambiguous(_))
        ),
        "{:?}",
        failure.error
    );
    assert!(failure.applied.is_empty());
    assert!(fixture.mock.settings().addresses.is_empty());
}

/// CM5 part A2: no page of the Gmail mock carries a `data-*` attribute (in
/// particular no `data-forwarding-*`, `data-verification` or `data-filter-*`
/// state), so no reader can depend on markup only the mock renders.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_webmail_mock_renders_no_mock_only_attributes() {
    let log = TestLog::new("test_webmail_mock_renders_no_mock_only_attributes");
    let fixture = Fixture::start(WebmailConfig::default()).await;
    let mock = &fixture.mock;
    mock.seed_confirmed_address(INBOUND);
    mock.add_forwarding_address_as_user("pending@example.org");
    mock.set_auto_forward(Some(INBOUND));
    mock.seed_filter(Some(CLAUDE_SENDER), INBOUND);
    mock.seed_filter(None, INBOUND);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = &mock.base;
    let form = [("address", "new@example.org"), ("from", CLAUDE_SENDER)];
    let mut pages = Vec::new();
    for path in [
        "/gmail/settings/fwdandpop",
        "/gmail/settings/filters",
        "/gmail/settings/filters/new",
        "/v3/signin/challenge/pwd?continue=/gmail/settings/fwdandpop",
    ] {
        pages.push((
            path,
            client.get(format!("{base}{path}")).send().await.unwrap(),
        ));
    }
    for path in [
        "/gmail/settings/fwdandpop/add-start",
        "/mail-settings/fwd/confirm",
        "/gmail/settings/filters/new/actions",
    ] {
        pages.push((
            path,
            client.post(format!("{base}{path}")).form(&form).send().await.unwrap(),
        ));
    }
    mock.sign_out();
    pages.push((
        "/v3/signin/identifier",
        client
            .get(format!(
                "{base}/v3/signin/identifier?continue=/gmail/settings/fwdandpop"
            ))
            .send()
            .await
            .unwrap(),
    ));
    // Proceed last: it registers (and "mails") the new address.
    mock.complete_sign_in();
    pages.push((
        "/mail-settings/fwd/proceed",
        client
            .post(format!("{base}/mail-settings/fwd/proceed"))
            .form(&form)
            .send()
            .await
            .unwrap(),
    ));
    let mut checked = 0;
    for (path, response) in pages {
        assert!(
            response.status().is_success(),
            "{path}: {}",
            response.status()
        );
        let html = response.text().await.unwrap();
        log.append(format!("{path}: {} bytes", html.len()));
        assert!(html.contains("<h1>"), "{path} is a page");
        for forbidden in [
            "data-forwarding",
            "data-verification",
            "data-filter",
            "data-",
        ] {
            assert!(!html.contains(forbidden), "{path} renders {forbidden}");
        }
        checked += 1;
    }
    assert_eq!(checked, 9);
}
