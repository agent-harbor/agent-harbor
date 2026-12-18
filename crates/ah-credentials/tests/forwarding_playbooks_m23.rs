// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential-Automation M23 (CM5 parts A, B and C): the Tier-1
//! forwarding-playbook framework (`specs/Email-Login-Link-Forwarding.md` § 4
//! "Tier-1 Playbook Contract"), and the part B Outlook / Microsoft 365 and
//! Yahoo Mail playbooks, and the part C Fastmail and Proton Mail playbooks.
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
//! * **Part B providers** are the Outlook-on-the-web / Microsoft Graph /
//!   device-code mock and the Yahoo-like mock of `ah-cred-test-server`, for
//!   the same reasons as the Gmail mock: no real Microsoft or Yahoo account
//!   may be used, and the mocks script what a test needs (a tenant that blocks
//!   external forwarding, the three filter-editor variants, the device-code
//!   poll answers).
//! * **`ProductionAsMock`** (Yahoo only) is a browser that reports a visible
//!   window and loads the mock for Yahoo's production start page. The
//!   `forward-path-unconfirmed` refusal applies to a **production** target
//!   only, and a production target refuses the hidden `FormBrowser` (as it
//!   must); this wrapper lets that decision run against the mock's real
//!   filter editor. It reads nothing the `FormBrowser` would not.
//! * **Part C providers** are the Fastmail-like and Proton-like mocks of
//!   `ah-cred-test-server`, for the same reasons: no real Fastmail or Proton
//!   account may be used, and the mocks script what a test needs (Fastmail's
//!   re-authentication before saving, Proton's free plan, an editor without
//!   a sender condition, Proton's password prompt and its invitation to the
//!   destination).
//! * **The delivery probe** of the tenant-policy test asks the mock to
//!   deliver a message from the login sender and waits for the relay to hand
//!   it to the login mailbox: the production probe (a harmless Claude
//!   login-code request) belongs to the interactive live verification.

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
    StepKind, StepOutcome, StepUpKind, StepUpPrompt, parse_gmail_filter_row,
};
use ah_credentials::login_mail_channel::{LoginMailChannel, LoginMailChannelError, PendingLogin};
use ah_credentials::login_sender_profiles::{
    LoginSenderProfiles, YAHOO_FORWARDING_CONFIRMATION_PROFILE, is_forwarding_confirmation_profile,
};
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
            recipients: Vec::new(),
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

/// Completes a step-up of the given kind at a part B mock.
type CompleteAt = Arc<dyn Fn(StepUpKind) + Send + Sync>;

/// What the scripted operator does at a step-up prompt.
#[derive(Clone)]
enum OnStepUp {
    /// Complete it in the window after a short delay.
    Complete(Arc<WebmailHandle>),
    /// Complete it at a part B mock after a short delay.
    CompleteWith(CompleteAt),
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
            OnStepUp::CompleteWith(complete) => {
                let complete = Arc::clone(complete);
                let kind = prompt.kind;
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    complete(kind);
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
    assert_eq!(
        parsed[0].sender_description().as_deref(),
        Some(CLAUDE_SENDER)
    );
    assert_eq!(parsed[0].forward_to.as_deref(), Some(INBOUND));
    assert_eq!(parsed[1].sender_description(), None);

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

    // CM5 part B: the Outlook-like and Yahoo-like mocks render no `data-*`
    // attribute either.
    use ah_cred_test_server::webmail::outlook::{
        MockRule, MockRuleAction, OutlookConfig, serve_outlook,
    };
    use ah_cred_test_server::webmail::yahoo::{
        YahooAction, YahooConfig, YahooEditor, YahooFilter, serve_yahoo,
    };
    let mut part_b: Vec<(String, reqwest::Response)> = Vec::new();
    let outlook = serve_outlook(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        OutlookConfig::default(),
    )
    .await
    .unwrap();
    let seeded = outlook.seed_rule(MockRule::new(
        "Login mail",
        &["@mail.anthropic.com"],
        MockRuleAction::Redirect,
        INBOUND,
    ));
    outlook.set_mailbox_forwarding(Some("backup@example.org"));
    for path in [
        "/owa/mail/options/mail/rules".to_string(),
        format!("/owa/mail/options/mail/rules?expand={}", seeded.id),
        "/owa/mail/options/mail/rules/new".to_string(),
        "/owa/mail/options/mail/forwarding".to_string(),
        "/proofs/Verify?continue=/owa/mail/options/mail/forwarding".to_string(),
        "/devicelogin".to_string(),
    ] {
        let response = client.get(format!("{}{path}", outlook.base)).send().await.unwrap();
        part_b.push((format!("outlook {path}"), response));
    }
    outlook.sign_out();
    let response = client
        .get(format!(
            "{}/login.srf?continue=/owa/mail/options/mail/rules",
            outlook.base
        ))
        .send()
        .await
        .unwrap();
    part_b.push(("outlook /login.srf".to_string(), response));
    for editor in [
        YahooEditor::FolderOnly,
        YahooEditor::ForwardNeedsMailbox,
        YahooEditor::ForwardVerifiesItself,
    ] {
        for mail_plus in [false, true] {
            let yahoo = serve_yahoo(
                SocketAddr::from(([127, 0, 0, 1], 0)),
                YahooConfig {
                    editor,
                    mail_plus,
                    ..YahooConfig::default()
                },
            )
            .await
            .unwrap();
            yahoo.seed_verified("backup@example.org");
            yahoo.seed_filter(YahooFilter {
                name: "Login mail".into(),
                from: Some(("contains".into(), "@mail.anthropic.com".into())),
                subject: None,
                action: YahooAction::Forward(INBOUND.into()),
            });
            for path in [
                "/yahoo/mail/",
                "/yahoo/mail/settings",
                "/yahoo/mail/settings/more",
                "/yahoo/mail/settings/more/mailboxes",
                "/yahoo/mail/settings/more/filters",
                "/yahoo/mail/settings/more/filters/new",
                "/account/challenge/password?done=/yahoo/mail/",
            ] {
                let response = client.get(format!("{}{path}", yahoo.base)).send().await.unwrap();
                part_b.push((
                    format!("yahoo {editor:?} plus={mail_plus} {path}"),
                    response,
                ));
            }
            yahoo.sign_out();
            let response = client
                .get(format!("{}/login.yahoo.com/?done=/yahoo/mail/", yahoo.base))
                .send()
                .await
                .unwrap();
            part_b.push(("yahoo /login.yahoo.com/".to_string(), response));
        }
    }
    let mut part_b_checked = 0;
    for (what, response) in part_b {
        assert!(
            response.status().is_success(),
            "{what}: {}",
            response.status()
        );
        let html = response.text().await.unwrap();
        assert!(html.contains("<h1>"), "{what} is a page");
        assert!(!html.contains("data-"), "{what} renders a data- attribute");
        part_b_checked += 1;
    }
    log.append(format!("part B pages: {part_b_checked}"));
    assert_eq!(part_b_checked, 7 + 6 * 8);

    // CM5 Tier 2 part T2A: the custom web-mail mock renders no mock-only
    // attribute either, in each variant and state (a pending and a confirmed
    // address, rules, forwarding of all mail, the security check, sign-in).
    use ah_cred_test_server::webmail::custom::{
        CustomRule, CustomStepUp, CustomVariant, CustomWebmailConfig, RuleCondition,
        serve_custom_webmail,
    };
    let mut tier2_checked = 0;
    for variant in [
        CustomVariant::default(),
        CustomVariant {
            injected_banner: true,
            forward_all_only: true,
            breaks_dkim: true,
        },
    ] {
        let custom = serve_custom_webmail(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            CustomWebmailConfig {
                variant,
                ..CustomWebmailConfig::default()
            },
        )
        .await
        .unwrap();
        custom.seed_confirmed_address(INBOUND);
        custom.seed_rule(CustomRule {
            name: "Agent Harbor login mail".into(),
            condition: RuleCondition::From("@mail.anthropic.com".into()),
            copy_to: Some(INBOUND.into()),
            other_action: None,
        });
        custom.set_forward_all(Some(INBOUND));
        // Each state's pages are fetched before the next state is set.
        let fetch = |path: String| {
            let client = client.clone();
            async move {
                let response = client.get(&path).send().await.unwrap();
                (path, response)
            }
        };
        let mut responses = Vec::new();
        for path in [
            "/lark/settings",
            "/lark/settings/routing",
            "/lark/settings/rules",
            "/lark/settings/rules/new",
        ] {
            responses.push(fetch(format!("{}{path}", custom.base)).await);
        }
        custom.set_step_up(CustomStepUp::OnSettingsArea);
        responses.push(
            fetch(format!(
                "{}/lark/verify?done=/lark/settings/rules",
                custom.base
            ))
            .await,
        );
        custom.sign_out();
        responses.push(
            fetch(format!(
                "{}/lark/signin?done=/lark/settings",
                custom.base.replace("127.0.0.1", "localhost")
            ))
            .await,
        );
        for (what, response) in responses {
            assert!(
                response.status().is_success(),
                "{what}: {}",
                response.status()
            );
            let html = response.text().await.unwrap();
            assert!(html.contains("<h1>"), "{what} is a page");
            assert!(
                !html.contains("data-"),
                "custom {what} renders a data- attribute"
            );
            tier2_checked += 1;
        }
    }
    log.append(format!("tier 2 pages: {tier2_checked}"));
    assert_eq!(tier2_checked, 12);
}

// ===========================================================================
// CM5 part B: Outlook / Microsoft 365 and Yahoo Mail
// ===========================================================================

mod part_b {
    use super::*;

    use ah_cred_test_server::webmail::outlook::{
        DevicePoll, EXTERNAL_FORWARDING_BOUNCE, MockMicrosoftAccount, MockRule, MockRuleAction,
        OutlookConfig, OutlookHandle, OutlookStepUp, serve_outlook,
    };
    use ah_cred_test_server::webmail::yahoo::{
        YahooAction, YahooConfig, YahooEditor, YahooFilter, YahooHandle, serve_yahoo,
    };
    use ah_credentials::forwarding_setup::UnavailableReason;
    use ah_credentials::forwarding_setup::graph_api::SCOPE_MAILBOX_SETTINGS_READWRITE;
    use ah_credentials::forwarding_setup::{
        DeliveryProbe, DeviceCodeSignIn, Fallback, ForwardAction, ForwardingAddress,
        ForwardingFilter, ForwardingModel, ForwardingState, GlobalForwarding, GraphApiPlaybook,
        GraphRules, GraphToken, MicrosoftAccount, OutlookUiPlaybook, PageSnapshot, Playbook,
        ScopeReport, SenderCondition, VisibilityEvidence, WindowBounds, WindowMode,
        YahooUiPlaybook, verify_scope,
    };
    use tokio::sync::mpsc;

    pub(super) const LOGIN_SENDER: &str = "no-reply@mail.anthropic.com";

    /// The relay of a part B mock's outbox into an in-memory login mailbox
    /// (as the internet would deliver it), and a record of everything sent.
    pub(super) struct Relay {
        pub(super) channel: Arc<InMemoryChannel>,
        pub(super) sent: Arc<Mutex<Vec<OutboundMail>>>,
        _task: tokio::task::JoinHandle<()>,
    }

    impl Relay {
        pub(super) fn start(mut outbox: mpsc::UnboundedReceiver<OutboundMail>) -> Self {
            let channel = Arc::new(InMemoryChannel::default());
            let sent: Arc<Mutex<Vec<OutboundMail>>> = Arc::default();
            let task = {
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
                channel,
                sent,
                _task: task,
            }
        }

        pub(super) fn sent_of(&self, kind: OutboundKind) -> Vec<OutboundMail> {
            self.sent.lock().unwrap().iter().filter(|m| m.kind == kind).cloned().collect()
        }
    }

    async fn outlook(config: OutlookConfig) -> (Arc<OutlookHandle>, Relay) {
        let mock = Arc::new(
            serve_outlook(SocketAddr::from(([127, 0, 0, 1], 0)), config)
                .await
                .expect("mock outlook"),
        );
        let relay = Relay::start(mock.take_outbox());
        (mock, relay)
    }

    async fn yahoo(config: YahooConfig) -> (Arc<YahooHandle>, Relay) {
        let mock = Arc::new(
            serve_yahoo(SocketAddr::from(([127, 0, 0, 1], 0)), config)
                .await
                .expect("mock yahoo"),
        );
        let relay = Relay::start(mock.take_outbox());
        (mock, relay)
    }

    pub(super) fn request(base: &str) -> SetupRequest {
        SetupRequest {
            inbound: INBOUND.to_string(),
            sender_domains: claude_domains(),
            target: PlaybookTarget::hermetic(base).expect("loopback"),
        }
    }

    fn graph_playbook(
        mock: &OutlookHandle,
        token: &str,
        account: MicrosoftAccount,
    ) -> GraphApiPlaybook {
        let target = PlaybookTarget::hermetic(&mock.base).unwrap();
        let rules = GraphRules::new(
            &target,
            GraphToken::new(Zeroizing::new(token.to_string())).unwrap(),
        )
        .unwrap();
        GraphApiPlaybook::new(rules, account)
    }

    pub(super) async fn run(
        playbook: &dyn Playbook,
        channel: &InMemoryChannel,
        browser: Option<&dyn SetupBrowser>,
        probe: Option<&dyn DeliveryProbe>,
        prompter: &ScriptedPrompter,
        request: &SetupRequest,
    ) -> Result<SetupReport, Box<SetupFailure>> {
        let mut runner = PlaybookRunner::new(channel, prompter)
            .unwrap()
            .with_config(fast_config(Duration::from_secs(20)));
        if let Some(browser) = browser {
            runner = runner.with_browser(browser);
        }
        if let Some(probe) = probe {
            runner = runner.with_probe(probe);
        }
        runner.run(playbook, request).await
    }

    fn other_rule() -> MockRule {
        MockRule {
            action: None,
            to: Vec::new(),
            subject_contains: vec!["newsletter".into()],
            raw_actions: vec!["Move to Newsletters".into()],
            ..MockRule::new(
                "Newsletters to a folder",
                &[],
                MockRuleAction::Redirect,
                "x@x",
            )
        }
    }

    /// CM5 part B (spec § 4, "Outlook / Microsoft 365 playbook", API
    /// variant): against the mock Graph, the playbook creates one enabled,
    /// sender-scoped redirect rule at the end of the list, needs no
    /// confirmation, and passes the rule-only gate with mailbox forwarding
    /// unchecked; a re-run is already satisfied; an existing forward rule is
    /// noted and left alone; a 403 is `provider-api` without the token or the
    /// address; the device-code sign-in polls by RFC 8628 and never asks for
    /// `offline_access`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_outlook_graph_playbook_creates_sender_scoped_rule() {
        let log = TestLog::new("test_outlook_graph_playbook_creates_sender_scoped_rule");
        let token = OutlookConfig::default().graph_token;
        let (mock, relay) = outlook(OutlookConfig::default()).await;
        let mut seeded = other_rule();
        seeded.sequence = 5;
        mock.seed_rule(seeded);
        let playbook = graph_playbook(&mock, &token, MicrosoftAccount::Personal);
        let prompter = ScriptedPrompter::new(OnStepUp::Ignore);
        let report = run(
            &playbook,
            &relay.channel,
            None,
            None,
            &prompter,
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        log.append(format!("first run: {:?}", outcomes(&report.transcript)));
        assert_eq!(
            outcomes(&report.transcript),
            ["create-redirect-rule:api:done", "verify-scope:verify:done"]
        );
        assert_eq!(report.applied, [AppliedChange::RedirectRuleCreated]);
        assert_eq!(report.scope.scoped_filters, 1);
        assert!(
            !report.scope.global_forwarding_checked,
            "Graph cannot read it"
        );
        assert!(report.notes.iter().any(|n| n.contains("cannot read mailbox forwarding")));
        assert!(
            !report.notes.iter().any(|n| n.contains("5.7.520")),
            "personal account"
        );
        assert!(
            relay.channel.opened_profiles().is_empty(),
            "no confirmation"
        );
        let rules = mock.rules();
        assert_eq!(rules.len(), 2);
        let created = &rules[1];
        assert_eq!(created.name, "Agent Harbor login mail");
        assert_eq!(created.sequence, 6, "after the last rule");
        assert!(created.enabled && !created.stop_processing);
        assert_eq!(created.sender_contains, ["@mail.anthropic.com"]);
        assert_eq!(created.action, Some(MockRuleAction::Redirect));
        assert_eq!(created.to, [INBOUND]);
        // The rule acts on login mail only, and keeps its sender.
        assert_eq!(
            mock.simulate_incoming(LOGIN_SENDER, "Sign in", "code"),
            [INBOUND]
        );
        assert!(mock.simulate_incoming("friend@example.org", "Hi", "x").is_empty());
        assert!(mock.simulate_incoming("x@notmail.anthropic.com", "Hi", "x").is_empty());

        // A re-run changes nothing.
        let again = run(
            &playbook,
            &relay.channel,
            None,
            None,
            &prompter,
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        assert_eq!(
            outcomes(&again.transcript),
            [
                "create-redirect-rule:api:already-satisfied",
                "verify-scope:verify:done"
            ]
        );
        assert!(again.applied.is_empty());
        assert_eq!(mock.graph_rule_posts(), 1);

        // An existing forward rule to the address does not satisfy the step:
        // the redirect rule is created beside it, the forward rule is left
        // as it was, and the report notes it.
        let (mock, relay) = outlook(OutlookConfig::default()).await;
        mock.seed_rule(MockRule::new(
            "my forward",
            &["@mail.anthropic.com"],
            MockRuleAction::Forward,
            INBOUND,
        ));
        let playbook = graph_playbook(&mock, &token, MicrosoftAccount::Personal);
        let report = run(
            &playbook,
            &relay.channel,
            None,
            None,
            &prompter,
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        assert_eq!(report.applied, [AppliedChange::RedirectRuleCreated]);
        assert!(report.notes.iter().any(|n| n.contains("forwards (rather than redirects)")));
        let rules = mock.rules();
        assert_eq!(rules[0].action, Some(MockRuleAction::Forward), "left alone");
        assert_eq!(rules[1].action, Some(MockRuleAction::Redirect));

        // A token without MailboxSettings.ReadWrite: 403, reported without
        // the token or the address.
        let (mock, relay) = outlook(OutlookConfig {
            graph_token: "graph-token-read-only-fixture".into(),
            graph_token_scopes: vec!["https://graph.microsoft.com/Mail.ReadBasic".into()],
            ..OutlookConfig::default()
        })
        .await;
        let playbook = graph_playbook(
            &mock,
            "graph-token-read-only-fixture",
            MicrosoftAccount::Personal,
        );
        let failure = run(
            &playbook,
            &relay.channel,
            None,
            None,
            &prompter,
            &request(&mock.base),
        )
        .await
        .expect_err("403");
        log.append(failure.summary());
        assert_eq!(failure.error.code(), "provider-api");
        let message = failure.error.to_string();
        assert!(
            message.contains("403") && message.contains("ErrorAccessDenied"),
            "{message}"
        );
        assert!(message.contains("MailboxSettings.ReadWrite"), "{message}");
        assert!(!failure.summary().contains("graph-token-read-only-fixture"));
        assert!(!failure.summary().contains(INBOUND));
        assert!(mock.rules().is_empty());

        // The device-code sign-in (RFC 8628).
        let (mock, _relay) = outlook(OutlookConfig::default()).await;
        let target = PlaybookTarget::hermetic(&mock.base).unwrap();
        let client_id = OutlookConfig::default().client_id;
        let unit = Duration::from_millis(50);
        let sign_in = DeviceCodeSignIn::new(&target, MicrosoftAccount::Personal, &client_id)
            .unwrap()
            .with_interval_unit(unit);
        mock.script_device_polls(&[
            DevicePoll::Pending,
            DevicePoll::SlowDown,
            DevicePoll::Pending,
            DevicePoll::Approve,
        ]);
        let grant = sign_in.start().await.expect("device code");
        assert_eq!(grant.user_code, "FIXTURE42");
        assert!(grant.verification_uri.ends_with("/devicelogin"));
        assert!(!format!("{grant:?}").contains("device-code-fixture"));
        let token = sign_in.poll(&grant, &SetupCancel::new()).await.expect("token");
        assert!(!format!("{token:?}").contains("graph-issued"));
        let polls = mock.token_poll_times();
        assert_eq!(polls.len(), 4);
        let gap = polls[2].duration_since(polls[1]);
        log.append(format!(
            "poll gaps: {:?}",
            polls.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>()
        ));
        assert!(gap >= unit * 6, "slow_down adds five intervals: {gap:?}");
        assert_eq!(
            mock.device_code_scopes(),
            [SCOPE_MAILBOX_SETTINGS_READWRITE],
            "no offline_access, no Mail.Read"
        );
        assert_eq!(
            DeviceCodeSignIn::requested_scope(),
            SCOPE_MAILBOX_SETTINGS_READWRITE
        );
        // The issued token lists the rules.
        let rules = GraphRules::new(&target, token).unwrap();
        assert!(rules.list_rules().await.expect("rules").is_empty());
        for (script, why) in [
            (vec![DevicePoll::Pending, DevicePoll::Decline], "declined"),
            (vec![DevicePoll::Expire], "expired"),
        ] {
            mock.script_device_polls(&script);
            let grant = sign_in.start().await.unwrap();
            let error = sign_in.poll(&grant, &SetupCancel::new()).await.unwrap_err();
            log.append(format!("{why}: {error}"));
            assert_eq!(error.code(), "graph-sign-in-failed", "{why}");
            assert!(error.to_string().contains(why), "{error}");
        }
        // Another app's client id is refused at the start.
        let foreign = DeviceCodeSignIn::new(
            &target,
            MicrosoftAccount::Personal,
            "11111111-2222-4333-8444-555555555555",
        )
        .unwrap();
        assert_eq!(
            foreign.start().await.unwrap_err().code(),
            "graph-sign-in-failed"
        );
        // A work account signs in at `organizations`, which a personal
        // mailbox's tenant refuses.
        let work = DeviceCodeSignIn::new(&target, MicrosoftAccount::Work, &client_id).unwrap();
        assert_eq!(
            work.start().await.unwrap_err().code(),
            "graph-sign-in-failed"
        );
    }

    fn rule(
        sender: Vec<SenderCondition>,
        action: ForwardAction,
        enabled: bool,
    ) -> ForwardingFilter {
        ForwardingFilter {
            sender,
            forward_to: Some(INBOUND.to_string()),
            action,
            enabled,
        }
    }

    fn contains(value: &str) -> SenderCondition {
        SenderCondition::Contains(value.to_string())
    }

    fn rule_only(
        filters: Vec<ForwardingFilter>,
        global: GlobalForwarding,
    ) -> Result<ScopeReport, Vec<ScopeViolation>> {
        verify_scope(
            &ForwardingState {
                addresses: Vec::new(),
                global,
                filters,
            },
            INBOUND,
            &claude_domains(),
            ForwardingModel::RuleOnly,
        )
    }

    /// CM5 part B (spec § 4, "Scope gate (Outlook)"): the rule-only gate.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_outlook_scope_gate_rule_only_model() {
        let log = TestLog::new("test_outlook_scope_gate_rule_only_model");
        let scoped = || {
            rule(
                vec![contains("@mail.anthropic.com")],
                ForwardAction::Redirect,
                true,
            )
        };
        // An enabled, scoped redirect passes, with no registered address;
        // Graph's upper-cased values compare case-insensitively.
        let report = rule_only(vec![scoped()], GlobalForwarding::Disabled).expect("passes");
        assert_eq!(report.scoped_filters, 1);
        assert!(report.global_forwarding_checked);
        let upper = rule(
            vec![contains("@MAIL.ANTHROPIC.COM")],
            ForwardAction::Redirect,
            true,
        );
        assert!(rule_only(vec![upper], GlobalForwarding::Disabled).is_ok());
        let unread = rule_only(vec![scoped()], GlobalForwarding::Unreadable).unwrap();
        assert!(
            !unread.global_forwarding_checked,
            "rule 2 reported unchecked"
        );

        // Rule 3: every rule that sends to the address is scoped.
        for (case, broad) in [
            (
                "bare domain",
                rule(
                    vec![contains("mail.anthropic.com")],
                    ForwardAction::Redirect,
                    true,
                ),
            ),
            (
                "lookalike domain",
                rule(
                    vec![contains("@mail.anthropic.com.attacker.example")],
                    ForwardAction::Redirect,
                    true,
                ),
            ),
            (
                "an extra unscoped senderContains member",
                rule(
                    vec![contains("@mail.anthropic.com"), contains("@gmail.com")],
                    ForwardAction::Redirect,
                    true,
                ),
            ),
            (
                "unscoped fromAddresses beside scoped senderContains",
                rule(
                    vec![
                        contains("@mail.anthropic.com"),
                        SenderCondition::Address("friend@example.org".into()),
                    ],
                    ForwardAction::Redirect,
                    true,
                ),
            ),
            (
                "only non-sender conditions",
                rule(Vec::new(), ForwardAction::Redirect, true),
            ),
            (
                "a disabled unscoped rule",
                rule(vec![contains("@gmail.com")], ForwardAction::Forward, false),
            ),
        ] {
            let violations =
                rule_only(vec![scoped(), broad], GlobalForwarding::Disabled).expect_err(case);
            log.append(format!("{case}: {violations:?}"));
            assert!(
                violations.iter().all(|v| v.code() == "filter-not-sender-scoped"),
                "{case}: {violations:?}"
            );
            assert_eq!(violations.len(), 1, "{case}");
        }
        // A scoped exact sender address is a scope.
        let exact = rule(
            vec![SenderCondition::Address(
                "no-reply@mail.anthropic.com".into(),
            )],
            ForwardAction::Redirect,
            true,
        );
        assert!(rule_only(vec![exact], GlobalForwarding::Disabled).is_ok());

        // Rule 1: an enabled redirect; a forward or an attachment does not
        // deliver a signed message, and a disabled redirect delivers nothing.
        for (case, only) in [
            (
                "forwardTo",
                rule(
                    vec![contains("@mail.anthropic.com")],
                    ForwardAction::Forward,
                    true,
                ),
            ),
            (
                "forwardAsAttachmentTo",
                rule(
                    vec![contains("@mail.anthropic.com")],
                    ForwardAction::ForwardAsAttachment,
                    true,
                ),
            ),
            (
                "a disabled redirect",
                rule(
                    vec![contains("@mail.anthropic.com")],
                    ForwardAction::Redirect,
                    false,
                ),
            ),
        ] {
            assert_eq!(
                rule_only(vec![only], GlobalForwarding::Disabled),
                Err(vec![ScopeViolation::NoFilterForwardsToInbound]),
                "{case}"
            );
        }
        // Rule 2: mailbox forwarding to the address fails.
        assert_eq!(
            rule_only(
                vec![scoped()],
                GlobalForwarding::Enabled { to: INBOUND.into() }
            ),
            Err(vec![ScopeViolation::GlobalForwardingToInbound])
        );

        // The registered-address gate is unchanged: a confirmed address and
        // an enabled, scoped filter; the address must be confirmed.
        let registered = |confirmed: bool| ForwardingState {
            addresses: vec![ForwardingAddress {
                email: INBOUND.into(),
                confirmed,
            }],
            global: GlobalForwarding::Disabled,
            filters: vec![ForwardingFilter::gmail(
                Some(CLAUDE_SENDER.into()),
                Some(INBOUND.into()),
            )],
        };
        assert!(
            verify_scope(
                &registered(true),
                INBOUND,
                &claude_domains(),
                ForwardingModel::RegisteredAddress
            )
            .is_ok()
        );
        assert_eq!(
            verify_scope(
                &registered(false),
                INBOUND,
                &claude_domains(),
                ForwardingModel::RegisteredAddress
            ),
            Err(vec![ScopeViolation::InboundNotConfirmed])
        );
        // Part C: Fastmail rules confirm no destination either.
        for provider in [MailProvider::OutlookM365, MailProvider::Fastmail] {
            assert_eq!(provider.forwarding_model(), ForwardingModel::RuleOnly);
        }
        for provider in [
            MailProvider::ConsumerGmail,
            MailProvider::GoogleWorkspace,
            MailProvider::YahooMail,
            MailProvider::ProtonMail,
        ] {
            assert_eq!(
                provider.forwarding_model(),
                ForwardingModel::RegisteredAddress
            );
        }

        // Through the mock Graph: its upper-cased senderContains is read and
        // passes the gate.
        let (mock, relay) = outlook(OutlookConfig::default()).await;
        mock.seed_rule(MockRule::new(
            "seeded",
            &["@mail.anthropic.com"],
            MockRuleAction::Redirect,
            INBOUND,
        ));
        let token = OutlookConfig::default().graph_token;
        let playbook = graph_playbook(&mock, &token, MicrosoftAccount::Personal);
        let report = run(
            &playbook,
            &relay.channel,
            None,
            None,
            &ScriptedPrompter::new(OnStepUp::Ignore),
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        assert!(
            report.applied.is_empty(),
            "the upper-cased rule satisfies it"
        );
    }

    /// The delivery probe of the tenant-policy test (header: Fakes).
    struct MockProbe {
        mock: Arc<OutlookHandle>,
        sent: Arc<Mutex<Vec<OutboundMail>>>,
    }

    #[async_trait::async_trait]
    impl DeliveryProbe for MockProbe {
        async fn probe(&self) -> Result<(), String> {
            self.mock.simulate_incoming(LOGIN_SENDER, "Your login code", "probe");
            for _ in 0..20 {
                let arrived = self.sent.lock().unwrap().iter().any(|m| {
                    m.kind == OutboundKind::Forwarded
                        && m.to.eq_ignore_ascii_case(INBOUND)
                        && m.from == LOGIN_SENDER
                });
                if arrived {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err("the probe mail did not reach the login mailbox".to_string())
        }
    }

    /// CM5 part B (spec § 4, "Microsoft 365 tenant policy").
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_outlook_tenant_blocks_external_forwarding_reports_policy() {
        let log = TestLog::new("test_outlook_tenant_blocks_external_forwarding_reports_policy");
        let work = OutlookConfig {
            account_email: "owner@contoso.example".into(),
            account: MockMicrosoftAccount::Work,
            ..OutlookConfig::default()
        };
        let token = work.graph_token.clone();
        let (mock, relay) = outlook(work.clone()).await;
        mock.set_external_forwarding_blocked(true);
        let playbook = graph_playbook(&mock, &token, MicrosoftAccount::Work);
        let probe = MockProbe {
            mock: Arc::clone(&mock),
            sent: Arc::clone(&relay.sent),
        };
        let prompter = ScriptedPrompter::new(OnStepUp::Ignore);
        let failure = run(
            &playbook,
            &relay.channel,
            None,
            Some(&probe),
            &prompter,
            &request(&mock.base),
        )
        .await
        .expect_err("the tenant blocks the redirect");
        let summary = failure.summary();
        log.append(&summary);
        let ScopeViolation::DeliveryProbeFailed(why) = (match &failure.error {
            PlaybookError::ScopeViolations(v) if v.len() == 1 => v[0].clone(),
            other => panic!("{other:?}"),
        }) else {
            panic!("{:?}", failure.error);
        };
        for needle in ["outbound spam policy", "remote domain", "5.7.520"] {
            assert!(why.contains(needle), "{needle} in {why}");
        }
        assert_eq!(failure.applied, [AppliedChange::RedirectRuleCreated]);
        assert!(
            summary.contains("delete the rule \"Agent Harbor login mail\""),
            "{summary}"
        );
        assert_eq!(failure.fallbacks, Fallback::ALL);
        for fallback in ["manual-relay", "change-login-address", "imap-read"] {
            assert!(summary.contains(fallback), "{fallback}");
        }
        assert!(failure.notes.iter().any(|n| n.contains("Automatic forwarding rules")));
        // The rule stays (inert); the tenant bounced the probe to the owner.
        assert_eq!(mock.rules().len(), 1);
        let bounces = relay.sent_of(OutboundKind::Bounce);
        assert_eq!(bounces.len(), 1);
        assert!(bounces[0].body.contains(EXTERNAL_FORWARDING_BOUNCE));
        assert!(relay.sent_of(OutboundKind::Forwarded).is_empty());
        // No mail is read: the token has MailboxSettings.ReadWrite only, the
        // sign-in asks for nothing else, and the mock serves no mail API.
        assert_eq!(work.graph_token_scopes, [SCOPE_MAILBOX_SETTINGS_READWRITE]);
        assert!(!DeviceCodeSignIn::requested_scope().contains("Mail.Read"));

        // An allowing tenant: the probe passes, and a work account's report
        // still carries the standing note.
        let (mock, relay) = outlook(work).await;
        let playbook = graph_playbook(&mock, &token, MicrosoftAccount::Work);
        let probe = MockProbe {
            mock: Arc::clone(&mock),
            sent: Arc::clone(&relay.sent),
        };
        let report = run(
            &playbook,
            &relay.channel,
            None,
            Some(&probe),
            &prompter,
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        assert!(report.scope.delivery_probed);
        assert!(report.notes.iter().any(|n| n.contains("5.7.520")));
        // A personal account has no tenant, and no such note.
        let (mock, relay) = outlook(OutlookConfig::default()).await;
        let playbook = graph_playbook(&mock, &token, MicrosoftAccount::Personal);
        let probe = MockProbe {
            mock: Arc::clone(&mock),
            sent: Arc::clone(&relay.sent),
        };
        let report = run(
            &playbook,
            &relay.channel,
            None,
            Some(&probe),
            &prompter,
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        assert!(report.scope.delivery_probed);
        assert!(!report.notes.iter().any(|n| n.contains("5.7.520")));
    }

    fn outlook_operator(mock: &Arc<OutlookHandle>) -> ScriptedPrompter {
        let mock = Arc::clone(mock);
        ScriptedPrompter::new(OnStepUp::CompleteWith(Arc::new(move |kind| match kind {
            StepUpKind::SignIn => mock.complete_sign_in(),
            _ => mock.complete_step_up(),
        })))
    }

    /// CM5 part B (spec § 4, "Outlook / Microsoft 365 playbook", browser
    /// variant, "Reading the rules page").
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_outlook_browser_playbook_against_mock_owa() {
        let log = TestLog::new("test_outlook_browser_playbook_against_mock_owa");
        let (mock, relay) = outlook(OutlookConfig::default()).await;
        mock.sign_out();
        mock.set_step_up(OutlookStepUp::OnForwardingPage);
        mock.seed_rule(other_rule());
        mock.seed_rule(MockRule::new(
            "Receipts to my archive",
            &["@shop.example"],
            MockRuleAction::Redirect,
            "archive@example.org",
        ));
        let before = mock.rules();
        let browser = FormBrowser::new().unwrap();
        let prompter = outlook_operator(&mock);
        let playbook = OutlookUiPlaybook::new(MicrosoftAccount::Personal);
        let report = run(
            &playbook,
            &relay.channel,
            Some(&browser),
            None,
            &prompter,
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}; {:?}", f.summary(), outcomes(&f.transcript)));
        let transcript = outcomes(&report.transcript);
        log.append(format!("{transcript:?}; events {:?}", prompter.events()));
        assert_eq!(
            transcript,
            [
                "observe:step-up:step-up-cleared:sign-in",
                "observe:step-up:step-up-cleared:unknown",
                "create-redirect-rule:browser:done",
                "verify-scope:verify:done",
            ]
        );
        assert_eq!(report.applied, [AppliedChange::RedirectRuleCreated]);
        assert!(
            report.scope.global_forwarding_checked,
            "the browser reads it"
        );
        assert!(mock.sign_in_pages_served() >= 1 && mock.step_up_pages_served() >= 1);
        let after = mock.rules();
        assert_eq!(after.len(), 3);
        assert_eq!(
            &after[..2],
            &before[..],
            "the operator's rules are not edited"
        );
        let created = &after[2];
        assert_eq!(created.name, "Agent Harbor login mail");
        assert_eq!(created.sender_contains, ["@mail.anthropic.com"]);
        assert_eq!(created.action, Some(MockRuleAction::Redirect));
        assert_eq!(created.to, [INBOUND]);
        assert!(created.enabled && !created.stop_processing);
        assert!(relay.channel.opened_profiles().is_empty());

        // The pickers take one value per Enter (as Outlook on the web's
        // do): a sender profile with several domains gets one value each.
        {
            let (mock, relay) = outlook(OutlookConfig::default()).await;
            let browser = FormBrowser::new().unwrap();
            let several = SetupRequest {
                sender_domains: vec!["mail.anthropic.com".into(), "tm.openai.com".into()],
                ..request(&mock.base)
            };
            run(
                &playbook,
                &relay.channel,
                Some(&browser),
                None,
                &ScriptedPrompter::new(OnStepUp::Ignore),
                &several,
            )
            .await
            .unwrap_or_else(|f| panic!("{}", f.summary()));
            let rules = mock.rules();
            assert_eq!(rules.len(), 1);
            assert_eq!(
                rules[0].sender_contains,
                ["@mail.anthropic.com", "@tm.openai.com"]
            );
            assert_eq!(rules[0].to, [INBOUND]);
            // The mock models the pickers faithfully: text typed and saved
            // without Enter is no value, so such a rule is refused and
            // nothing is created (a playbook that skipped Enter would fail).
            let saved = reqwest::Client::new()
                .post(format!("{}/owa/mail/options/mail/rules/save", mock.base))
                .form(&[
                    ("op", "save"),
                    ("name", "Typed, not added"),
                    ("condition", "Sender address includes"),
                    ("condition_value", "@mail.anthropic.com"),
                    ("action", "Redirect to"),
                    ("action_value", INBOUND),
                ])
                .send()
                .await
                .expect("post the editor");
            assert_eq!(saved.status(), reqwest::StatusCode::BAD_REQUEST);
            assert_eq!(mock.rules().len(), 1, "nothing was created");
        }

        // Mailbox forwarding to the login address fails the gate (the
        // browser variant reads it).
        mock.set_mailbox_forwarding(Some(INBOUND));
        let failure = run(
            &playbook,
            &relay.channel,
            Some(&browser),
            None,
            &prompter,
            &request(&mock.base),
        )
        .await
        .expect_err("mailbox forwarding to the address");
        assert_eq!(
            failure.error,
            PlaybookError::ScopeViolations(vec![ScopeViolation::GlobalForwardingToInbound])
        );

        // The reader fails closed (unexpected-page) and changes nothing.
        let unreadable = MockRule {
            action: None,
            to: Vec::new(),
            raw_actions: vec![format!("Redirect to {INBOUND} and keep a copy")],
            ..MockRule::new(
                "Odd rule",
                &["@mail.anthropic.com"],
                MockRuleAction::Redirect,
                "x@x",
            )
        };
        let elsewhere = MockRule {
            action: None,
            to: Vec::new(),
            raw_actions: vec![format!("Send a copy to {INBOUND}")],
            ..MockRule::new(
                "Copy rule",
                &["@mail.anthropic.com"],
                MockRuleAction::Redirect,
                "x@x",
            )
        };
        let twins = || {
            MockRule::new(
                "Twin",
                &["@a.example"],
                MockRuleAction::Redirect,
                "a@example.org",
            )
        };
        let cases: Vec<(&str, Vec<MockRule>)> = vec![
            (
                "an action that mentions the address and does not parse",
                vec![unreadable],
            ),
            (
                "the address named other than as a recipient",
                vec![elsewhere],
            ),
            (
                "two rules with one name (an ambiguous locator)",
                vec![twins(), twins()],
            ),
            (
                "more than 200 rules",
                (0..201)
                    .map(|i| {
                        MockRule::new(
                            &format!("Rule {i}"),
                            &["@a.example"],
                            MockRuleAction::Redirect,
                            "a@example.org",
                        )
                    })
                    .collect(),
            ),
        ];
        for (case, rules) in cases {
            let (mock, relay) = outlook(OutlookConfig::default()).await;
            for rule in rules {
                mock.seed_rule(rule);
            }
            let before = mock.rules();
            let failure = run(
                &playbook,
                &relay.channel,
                Some(&browser),
                None,
                &ScriptedPrompter::new(OnStepUp::Ignore),
                &request(&mock.base),
            )
            .await
            .expect_err(case);
            log.append(format!("{case}: {}", failure.summary()));
            assert_eq!(
                failure.error.code(),
                "unexpected-page",
                "{case}: {:?}",
                failure.error
            );
            assert!(failure.applied.is_empty(), "{case}");
            assert_eq!(mock.rules(), before, "{case}: nothing changed");
            assert!(!failure.summary().contains(INBOUND), "{case}");
        }
    }

    /// A browser that shows a (claimed) visible window and loads the mock
    /// for Yahoo's production start page (header: Fakes).
    struct ProductionAsMock {
        inner: FormBrowser,
        start: String,
    }

    #[async_trait::async_trait]
    impl SetupBrowser for ProductionAsMock {
        fn window_mode(&self) -> WindowMode {
            WindowMode::VisibleManaged
        }
        async fn goto(&self, url: &str) -> Result<PageSnapshot, BrowserError> {
            let url = if url == "https://mail.yahoo.com/" {
                self.start.as_str()
            } else {
                url
            };
            self.inner.goto(url).await
        }
        async fn fill(&self, l: &Locator, v: &str) -> Result<(), BrowserError> {
            self.inner.fill(l, v).await
        }
        async fn check(&self, l: &Locator) -> Result<(), BrowserError> {
            self.inner.check(l).await
        }
        async fn select(&self, l: &Locator, v: &str) -> Result<(), BrowserError> {
            self.inner.select(l, v).await
        }
        async fn click(&self, l: &Locator) -> Result<PageSnapshot, BrowserError> {
            self.inner.click(l).await
        }
        async fn press_enter(&self, l: &Locator) -> Result<PageSnapshot, BrowserError> {
            self.inner.press_enter(l).await
        }
        async fn snapshot(&self) -> Result<PageSnapshot, BrowserError> {
            self.inner.snapshot().await
        }
        async fn wait_for(&self, l: &Locator, t: Duration) -> Result<bool, BrowserError> {
            self.inner.wait_for(l, t).await
        }
        async fn query(&self, l: &Locator) -> Result<Vec<ElementInfo>, BrowserError> {
            self.inner.query(l).await
        }
        async fn bring_to_front(&self) -> Result<(), BrowserError> {
            Ok(())
        }
        async fn verify_visible(&self) -> Result<VisibilityEvidence, BrowserError> {
            Ok(VisibilityEvidence {
                headed: true,
                window_state: "normal".into(),
                width: 1280,
                height: 800,
                visibility_state: "visible".into(),
                bounds: Some(WindowBounds {
                    left: 0,
                    top: 0,
                    width: 1280,
                    height: 800,
                }),
                work_areas: vec![WindowBounds {
                    left: 0,
                    top: 0,
                    width: 1920,
                    height: 1080,
                }],
                product: Some("Chrome/141.0.0.0".into()),
                ..VisibilityEvidence::hidden()
            })
        }
    }

    fn yahoo_operator(mock: &Arc<YahooHandle>) -> ScriptedPrompter {
        let mock = Arc::clone(mock);
        ScriptedPrompter::new(OnStepUp::CompleteWith(Arc::new(move |kind| match kind {
            StepUpKind::SignIn => mock.complete_sign_in(),
            _ => mock.complete_step_up(),
        })))
    }

    /// CM5 part B (spec § 4, "Yahoo Mail playbook"): the per-sender forward
    /// path against the mock, and the refusals.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_yahoo_playbook_forwards_sender_only_or_refuses() {
        let log = TestLog::new("test_yahoo_playbook_forwards_sender_only_or_refuses");
        let verifies = YahooConfig {
            editor: YahooEditor::ForwardVerifiesItself,
            mail_plus: true,
            ..YahooConfig::default()
        };

        // Hermetic target, forward-verifies-itself: the scoped filter, the
        // verification through the session, the gate.
        let (mock, relay) = yahoo(verifies.clone()).await;
        mock.sign_out();
        let browser = FormBrowser::new().unwrap();
        let prompter = yahoo_operator(&mock);
        let report = run(
            &YahooUiPlaybook::new(),
            &relay.channel,
            Some(&browser),
            None,
            &prompter,
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}; {:?}", f.summary(), outcomes(&f.transcript)));
        let transcript = outcomes(&report.transcript);
        log.append(format!("forward path: {transcript:?}"));
        assert_eq!(
            transcript,
            [
                "observe:step-up:step-up-cleared:sign-in",
                "probe-filter-editor:browser:done",
                "create-forward-filter:browser:done",
                "await-confirmation:await-confirmation:done",
                "verify-scope:verify:done",
            ]
        );
        assert_eq!(
            report.applied,
            [
                AppliedChange::SenderFilterCreated,
                AppliedChange::ForwardingAddressConfirmed
            ]
        );
        let filters = mock.filters();
        assert_eq!(filters.len(), 1);
        assert_eq!(
            filters[0].from,
            Some(("contains".to_string(), "@mail.anthropic.com".to_string()))
        );
        assert_eq!(filters[0].action, YahooAction::Forward(INBOUND.to_string()));
        assert!(mock.verified().contains(&INBOUND.to_string()));
        assert_eq!(
            mock.mailbox_writes(),
            0,
            "the Mailboxes page is never written"
        );
        assert_eq!(mock.mailbox_forwarding(), None);
        assert_eq!(
            relay.channel.opened_profiles(),
            [YAHOO_FORWARDING_CONFIRMATION_PROFILE]
        );
        assert!(!relay.channel.any_open());
        assert_eq!(
            mock.simulate_incoming(LOGIN_SENDER, "Sign in", "x"),
            [INBOUND]
        );
        assert!(mock.simulate_incoming("friend@example.org", "Hi", "x").is_empty());

        // A production target with the same editor stops before any change:
        // the forward path is not confirmed live.
        let (mock, relay) = yahoo(verifies).await;
        let browser = ProductionAsMock {
            inner: FormBrowser::new().unwrap(),
            start: format!("{}/yahoo/mail/", mock.base),
        };
        let failure = run(
            &YahooUiPlaybook::new(),
            &relay.channel,
            Some(&browser),
            None,
            &ScriptedPrompter::new(OnStepUp::Ignore),
            &SetupRequest {
                inbound: INBOUND.to_string(),
                sender_domains: claude_domains(),
                target: PlaybookTarget::Production,
            },
        )
        .await
        .expect_err("unconfirmed forward path");
        log.append(failure.summary());
        assert_eq!(
            failure.error,
            PlaybookError::SenderScopedForwardingUnavailable {
                reason: UnavailableReason::ForwardPathUnconfirmed
            }
        );
        assert!(failure.applied.is_empty());
        assert_eq!(failure.fallbacks, Fallback::ALL);
        assert!(mock.filters().is_empty() && mock.editor_opened() >= 1);
        assert_eq!(mock.mailbox_writes(), 0);
        assert!(
            relay.channel.opened_profiles().is_empty(),
            "nothing to confirm"
        );

        // Forward-needs-mailbox-forwarding: refused, nothing changed.
        let (mock, relay) = yahoo(YahooConfig {
            editor: YahooEditor::ForwardNeedsMailbox,
            mail_plus: true,
            ..YahooConfig::default()
        })
        .await;
        mock.seed_verified("backup@example.org");
        let failure = run(
            &YahooUiPlaybook::new(),
            &relay.channel,
            Some(&FormBrowser::new().unwrap()),
            None,
            &ScriptedPrompter::new(OnStepUp::Ignore),
            &request(&mock.base),
        )
        .await
        .expect_err("needs mailbox forwarding");
        log.append(failure.summary());
        assert_eq!(
            failure.error,
            PlaybookError::SenderScopedForwardingUnavailable {
                reason: UnavailableReason::VerificationEnablesForwardAll
            }
        );
        assert!(failure.applied.is_empty() && mock.filters().is_empty());
        assert_eq!(mock.mailbox_writes(), 0);
        assert_eq!(mock.mailbox_forwarding(), None);

        // The confirmation profile is never a login sender, and a setup
        // session takes it.
        assert!(is_forwarding_confirmation_profile(
            YAHOO_FORWARDING_CONFIRMATION_PROFILE
        ));
        assert!(!is_forwarding_confirmation_profile("claude"));
        let channel = InMemoryChannel::default();
        let mut session = ForwardingSetupSession::open(&channel, MailProvider::YahooMail, None)
            .await
            .unwrap();
        assert_eq!(
            channel.opened_profiles(),
            [YAHOO_FORWARDING_CONFIRMATION_PROFILE]
        );
        assert!(session.close().await);
    }

    /// CM5 part B (spec § 4, "Yahoo Mail playbook" and "How a refusal offers
    /// the fallbacks").
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_yahoo_without_per_sender_forward_offers_fallbacks() {
        let log = TestLog::new("test_yahoo_without_per_sender_forward_offers_fallbacks");
        let (mock, relay) = yahoo(YahooConfig::default()).await;
        let mine = YahooFilter {
            name: "Receipts".into(),
            from: Some(("contains".into(), "@shop.example".into())),
            subject: None,
            action: YahooAction::Folder("Archive".into()),
        };
        mock.seed_filter(mine.clone());
        let failure = run(
            &YahooUiPlaybook::new(),
            &relay.channel,
            Some(&FormBrowser::new().unwrap()),
            None,
            &yahoo_operator(&mock),
            &request(&mock.base),
        )
        .await
        .expect_err("folder moves only");
        let summary = failure.summary();
        log.append(&summary);
        assert_eq!(
            failure.error,
            PlaybookError::SenderScopedForwardingUnavailable {
                reason: UnavailableReason::NoPerSenderForward
            }
        );
        assert_eq!(failure.error.code(), "sender-scoped-forwarding-unavailable");
        assert!(failure.error.to_string().contains("no-per-sender-forward"));
        assert!(failure.applied.is_empty());
        assert!(summary.contains("Nothing was changed"), "{summary}");
        assert_eq!(failure.fallbacks, Fallback::ALL);
        for (code, how) in [
            ("manual-relay", "ah credentials email-forwarding receive"),
            ("change-login-address", "change the login address"),
            ("imap-read", "IMAP"),
        ] {
            assert!(summary.contains(code) && summary.contains(how), "{code}");
        }
        assert!(!summary.contains("mailbox-wide forwarding to"));
        // Opened, read and cancelled: nothing saved anywhere.
        assert_eq!(mock.editor_opened(), 1);
        assert_eq!(mock.filters(), [mine]);
        assert_eq!(mock.mailbox_writes(), 0);
        assert!(relay.channel.opened_profiles().is_empty());
        assert!(
            failure.transcript.iter().all(|r| r.step != "create-forward-filter"),
            "{:?}",
            outcomes(&failure.transcript)
        );
    }
}

/// Credential-Automation M23 CM5 part C: the Fastmail and Proton Mail
/// playbooks (`specs/Email-Login-Link-Forwarding.md` § 4, "Fastmail playbook
/// (part C)" and "Proton Mail playbook (part C)"), against the Fastmail-like
/// and Proton-like mocks of `ah-cred-test-server` (header: Fakes).
mod part_c {
    use super::*;

    use super::part_b::{LOGIN_SENDER, Relay, request, run};
    use ah_cred_test_server::webmail::fastmail::{
        FastmailCondition, FastmailHandle, FastmailRule, FastmailStepUp, serve_fastmail,
    };
    use ah_cred_test_server::webmail::proton::{
        ProtonCondition, ProtonConfig, ProtonHandle, ProtonRule, ProtonRuleStatus, ProtonStepUp,
        serve_proton,
    };
    use ah_credentials::forwarding_setup::fastmail::FASTMAIL_FORWARDING_NOTE;
    use ah_credentials::forwarding_setup::proton::PROTON_ENCRYPTION_NOTE;
    use ah_credentials::forwarding_setup::{
        Fallback, FastmailUiPlaybook, ProtonUiPlaybook, UnavailableReason,
    };
    use ah_credentials::login_sender_profiles::PROTON_FORWARDING_CONFIRMATION_PROFILE;

    const OPENAI_SENDER: &str = "tm.openai.com";

    async fn fastmail() -> (Arc<FastmailHandle>, Relay) {
        let mock = Arc::new(
            serve_fastmail(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
                .expect("mock fastmail"),
        );
        let relay = Relay::start(mock.take_outbox());
        (mock, relay)
    }

    async fn proton(config: ProtonConfig) -> (Arc<ProtonHandle>, Relay) {
        let mock = Arc::new(
            serve_proton(SocketAddr::from(([127, 0, 0, 1], 0)), config)
                .await
                .expect("mock proton"),
        );
        let relay = Relay::start(mock.take_outbox());
        (mock, relay)
    }

    fn fastmail_operator(mock: &Arc<FastmailHandle>) -> ScriptedPrompter {
        let mock = Arc::clone(mock);
        ScriptedPrompter::new(OnStepUp::CompleteWith(Arc::new(move |kind| match kind {
            StepUpKind::SignIn => mock.complete_sign_in(),
            _ => mock.complete_step_up(),
        })))
    }

    fn proton_operator(mock: &Arc<ProtonHandle>) -> ScriptedPrompter {
        let mock = Arc::clone(mock);
        ScriptedPrompter::new(OnStepUp::CompleteWith(Arc::new(move |kind| match kind {
            StepUpKind::SignIn => mock.complete_sign_in(),
            _ => mock.complete_step_up(),
        })))
    }

    fn newsletters_rule() -> FastmailRule {
        FastmailRule {
            name: "Newsletters".into(),
            conditions: vec![FastmailCondition::new("Subject", "contains", "weekly")],
            match_any: false,
            copy_to: Vec::new(),
            other_actions: vec!["Move to Newsletters".into()],
        }
    }

    fn copy_rule(conditions: Vec<FastmailCondition>, match_any: bool) -> FastmailRule {
        FastmailRule {
            name: "Mine".into(),
            conditions,
            match_any,
            copy_to: vec![INBOUND.to_string()],
            other_actions: Vec::new(),
        }
    }

    /// CM5 part C (spec § 4, "Fastmail playbook"): against the Fastmail-like
    /// mock, the playbook signs in, passes the re-authentication Fastmail asks
    /// for before saving, and creates one "Send a copy to" rule per profile
    /// domain ("From contains @<domain>"); it needs no confirmation (no
    /// ForwardingSetupSession), leaves the operator's rules alone, passes the
    /// rule-only gate with mailbox forwarding reported unchecked, and a
    /// re-run is already satisfied; a second profile adds only its own rule.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_fastmail_playbook_creates_sender_scoped_redirect() {
        let log = TestLog::new("test_fastmail_playbook_creates_sender_scoped_redirect");
        let (mock, relay) = fastmail().await;
        mock.sign_out();
        mock.set_step_up(FastmailStepUp::OnSaveRule);
        mock.seed_rule(newsletters_rule());
        let browser = FormBrowser::new().unwrap();
        let prompter = fastmail_operator(&mock);
        let report = run(
            &FastmailUiPlaybook::new(),
            &relay.channel,
            Some(&browser),
            None,
            &prompter,
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}; {:?}", f.summary(), outcomes(&f.transcript)));
        let transcript = outcomes(&report.transcript);
        log.append(format!("fastmail: {transcript:?}; {:?}", prompter.events()));
        assert_eq!(
            transcript,
            [
                "observe:step-up:step-up-cleared:sign-in",
                "create-copy-rule:step-up:step-up-cleared:password",
                "create-copy-rule:browser:done",
                "verify-scope:verify:done",
            ]
        );
        assert_eq!(report.applied, [AppliedChange::RedirectRuleCreated]);
        assert!(!report.scope.global_forwarding_checked);
        assert_eq!(report.scope.scoped_filters, 1);
        assert_eq!(report.notes, [FASTMAIL_FORWARDING_NOTE]);
        assert!(mock.step_up_pages_served() >= 1);
        let rules = mock.rules();
        assert_eq!(rules.len(), 2);
        assert_eq!(
            rules[0],
            newsletters_rule(),
            "the operator's rule is untouched"
        );
        assert_eq!(rules[1].name, "Agent Harbor login mail");
        assert_eq!(
            rules[1].conditions,
            [FastmailCondition::new(
                "From",
                "contains",
                "@mail.anthropic.com"
            )]
        );
        assert_eq!(rules[1].copy_to, [INBOUND]);
        assert!(
            relay.channel.opened_profiles().is_empty(),
            "Fastmail rules need no confirmation"
        );
        assert_eq!(
            mock.simulate_incoming(LOGIN_SENDER, "Sign in", "x"),
            [INBOUND]
        );
        assert!(mock.simulate_incoming("friend@example.org", "Hi", "x").is_empty());
        assert!(
            mock.simulate_incoming("x@notmail.anthropic.com", "Hi", "x").is_empty(),
            "the leading @ keeps look-alike domains out"
        );

        // A re-run changes nothing.
        let again = run(
            &FastmailUiPlaybook::new(),
            &relay.channel,
            Some(&browser),
            None,
            &prompter,
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        assert_eq!(
            outcomes(&again.transcript),
            [
                "create-copy-rule:browser:already-satisfied",
                "verify-scope:verify:done"
            ]
        );
        assert!(again.applied.is_empty());

        // A second profile domain adds its own rule only.
        let mut two = request(&mock.base);
        two.sender_domains.push(OPENAI_SENDER.to_string());
        let wider = run(
            &FastmailUiPlaybook::new(),
            &relay.channel,
            Some(&browser),
            None,
            &prompter,
            &two,
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        assert_eq!(wider.applied, [AppliedChange::RedirectRuleCreated]);
        assert_eq!(wider.scope.scoped_filters, 2);
        let rules = mock.rules();
        assert_eq!(rules.len(), 3);
        assert_eq!(
            rules[2].conditions,
            [FastmailCondition::new("From", "contains", "@tm.openai.com")]
        );
        assert!(!format!("{report:?}").contains(INBOUND));
    }

    /// CM5 part C (spec § 4, "Scope gate (Fastmail and Proton)"): a rule
    /// that sends a copy to the login address without being sender-scoped
    /// fails the gate and is left in place; the reader fails closed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_fastmail_scope_gate_and_reader_fail_closed() {
        let log = TestLog::new("test_fastmail_scope_gate_and_reader_fail_closed");
        let sender = || FastmailCondition::new("From", "contains", "@mail.anthropic.com");
        for (case, rule) in [
            (
                "all messages",
                copy_rule(vec![FastmailCondition::all_messages()], false),
            ),
            (
                "any with a subject",
                copy_rule(
                    vec![
                        sender(),
                        FastmailCondition::new("Subject", "contains", "code"),
                    ],
                    true,
                ),
            ),
            (
                "bare domain",
                copy_rule(
                    vec![FastmailCondition::new(
                        "From",
                        "contains",
                        "mail.anthropic.com",
                    )],
                    false,
                ),
            ),
            (
                "negated",
                copy_rule(
                    vec![FastmailCondition::new(
                        "From",
                        "contains",
                        "NOT @mail.anthropic.com",
                    )],
                    false,
                ),
            ),
        ] {
            let (mock, relay) = fastmail().await;
            mock.seed_rule(rule.clone());
            let failure = run(
                &FastmailUiPlaybook::new(),
                &relay.channel,
                Some(&FormBrowser::new().unwrap()),
                None,
                &ScriptedPrompter::new(OnStepUp::Ignore),
                &request(&mock.base),
            )
            .await
            .expect_err(case);
            log.append(format!("{case}: {}", failure.summary()));
            let PlaybookError::ScopeViolations(violations) = &failure.error else {
                panic!("{case}: {:?}", failure.error);
            };
            assert!(
                violations
                    .iter()
                    .all(|v| matches!(v, ScopeViolation::FilterNotSenderScoped { .. })),
                "{case}: {violations:?}"
            );
            assert_eq!(failure.error.code(), "scope-violation");
            // The scoped rule was still created; the operator's rule stays.
            assert_eq!(failure.applied, [AppliedChange::RedirectRuleCreated]);
            assert_eq!(mock.rules()[0], rule, "{case}");
            assert!(!failure.summary().contains(INBOUND), "{case}");
        }
        // "all" with a subject only narrows: the gate passes.
        let (mock, relay) = fastmail().await;
        mock.seed_rule(copy_rule(
            vec![
                sender(),
                FastmailCondition::new("Subject", "contains", "code"),
            ],
            false,
        ));
        let report = run(
            &FastmailUiPlaybook::new(),
            &relay.channel,
            Some(&FormBrowser::new().unwrap()),
            None,
            &ScriptedPrompter::new(OnStepUp::Ignore),
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        assert!(
            report.applied.is_empty(),
            "the narrowed rule already scopes"
        );
        assert_eq!(report.scope.scoped_filters, 1);

        // The reader refuses what it cannot vouch for.
        for (case, rule) in [
            (
                "unknown condition",
                copy_rule(
                    vec![FastmailCondition::new("Header X-Test", "is", "1")],
                    false,
                ),
            ),
            (
                "the address in a condition",
                FastmailRule {
                    copy_to: vec!["backup@example.org".into()],
                    ..copy_rule(
                        vec![FastmailCondition::new("To/Cc/Bcc", "is", INBOUND)],
                        false,
                    )
                },
            ),
            // Review regression: a row cut before its recipients could hide
            // an "All messages" copy to the login address past the cut.
            (
                "a row cut before its recipients",
                FastmailRule {
                    name: "Long ".repeat(500),
                    ..copy_rule(vec![FastmailCondition::all_messages()], false)
                },
            ),
        ] {
            let (mock, relay) = fastmail().await;
            mock.seed_rule(rule);
            let failure = run(
                &FastmailUiPlaybook::new(),
                &relay.channel,
                Some(&FormBrowser::new().unwrap()),
                None,
                &ScriptedPrompter::new(OnStepUp::Ignore),
                &request(&mock.base),
            )
            .await
            .expect_err(case);
            log.append(format!("{case}: {}", failure.summary()));
            assert_eq!(failure.error.code(), "unexpected-page", "{case}");
            assert!(failure.applied.is_empty(), "{case}");
            assert_eq!(mock.rules().len(), 1, "{case}: nothing created");
        }
    }

    fn sender_condition(domain: &str) -> ProtonCondition {
        ProtonCondition::new("the sender", "contains", &format!("@{domain}"))
    }

    fn backup_rule() -> ProtonRule {
        ProtonRule {
            to: "backup@example.org".into(),
            conditions: vec![ProtonCondition::new("the subject", "contains", "invoice")],
            match_any: false,
            status: ProtonRuleStatus::Active,
        }
    }

    /// CM5 part C (spec § 4, "Proton Mail playbook"): the forwarding rule
    /// with sender conditions, accepted through the ForwardingSetupSession,
    /// and the refusals before any change.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_proton_playbook_forwards_sender_only_or_refuses() {
        let log = TestLog::new("test_proton_playbook_forwards_sender_only_or_refuses");

        // Paid plan: sign-in, the password prompt before saving, the rule,
        // the invitation taken and accepted, the gate.
        let (mock, relay) = proton(ProtonConfig::default()).await;
        mock.sign_out();
        mock.set_step_up(ProtonStepUp::OnSave);
        mock.seed_rule(backup_rule());
        let browser = FormBrowser::new().unwrap();
        let prompter = proton_operator(&mock);
        let report = run(
            &ProtonUiPlaybook::new(),
            &relay.channel,
            Some(&browser),
            None,
            &prompter,
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}; {:?}", f.summary(), outcomes(&f.transcript)));
        let transcript = outcomes(&report.transcript);
        log.append(format!("proton: {transcript:?}; {:?}", prompter.events()));
        assert_eq!(
            transcript,
            [
                "observe:step-up:step-up-cleared:sign-in",
                "check-forwarding:browser:done",
                "create-forwarding-rule:step-up:step-up-cleared:password",
                "create-forwarding-rule:browser:done",
                "await-confirmation:await-confirmation:done",
                "verify-scope:verify:done",
            ]
        );
        assert_eq!(
            report.applied,
            [
                AppliedChange::SenderFilterCreated,
                AppliedChange::ForwardingAddressConfirmed
            ]
        );
        assert!(report.scope.global_forwarding_checked);
        assert_eq!(report.notes, [PROTON_ENCRYPTION_NOTE]);
        let rules = mock.rules();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0], backup_rule(), "the operator's rule is untouched");
        assert_eq!(rules[1].to, INBOUND);
        assert_eq!(rules[1].conditions, [sender_condition(CLAUDE_SENDER)]);
        assert_eq!(rules[1].status, ProtonRuleStatus::Active);
        assert_eq!(mock.invitations_sent(), 1);
        assert_eq!(
            relay.channel.opened_profiles(),
            [PROTON_FORWARDING_CONFIRMATION_PROFILE]
        );
        assert!(!relay.channel.any_open());
        assert_eq!(
            mock.simulate_incoming(LOGIN_SENDER, "Sign in", "x"),
            [INBOUND]
        );
        assert!(
            mock.simulate_incoming("friend@example.org", "invoice", "x")
                .iter()
                .all(|d| d != INBOUND)
        );

        // A re-run is satisfied by the accepted rule.
        let again = run(
            &ProtonUiPlaybook::new(),
            &relay.channel,
            Some(&browser),
            None,
            &prompter,
            &request(&mock.base),
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        assert!(again.applied.is_empty());
        assert_eq!(mock.rules().len(), 2);

        // Two profile domains: one rule, two conditions, "any".
        let (mock, relay) = proton(ProtonConfig::default()).await;
        let mut two = request(&mock.base);
        two.sender_domains.push(OPENAI_SENDER.to_string());
        let report = run(
            &ProtonUiPlaybook::new(),
            &relay.channel,
            Some(&FormBrowser::new().unwrap()),
            None,
            &ScriptedPrompter::new(OnStepUp::Ignore),
            &two,
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        assert_eq!(report.scope.scoped_filters, 1);
        let rules = mock.rules();
        assert_eq!(
            rules[0].conditions,
            [
                sender_condition(CLAUDE_SENDER),
                sender_condition(OPENAI_SENDER)
            ]
        );
        assert!(rules[0].match_any);
        assert_eq!(
            mock.simulate_incoming("code@tm.openai.com", "x", "x"),
            [INBOUND]
        );

        // A free plan: refused before any change.
        let (mock, relay) = proton(ProtonConfig {
            paid: false,
            ..ProtonConfig::default()
        })
        .await;
        let failure = run(
            &ProtonUiPlaybook::new(),
            &relay.channel,
            Some(&FormBrowser::new().unwrap()),
            None,
            &ScriptedPrompter::new(OnStepUp::Ignore),
            &request(&mock.base),
        )
        .await
        .expect_err("free plan");
        log.append(failure.summary());
        assert_eq!(
            failure.error,
            PlaybookError::SenderScopedForwardingUnavailable {
                reason: UnavailableReason::ForwardingNeedsPaidPlan
            }
        );
        assert!(failure.error.to_string().contains("forwarding-needs-paid-plan"));
        assert!(failure.applied.is_empty() && mock.rules().is_empty());
        assert_eq!(failure.fallbacks, Fallback::ALL);
        assert_eq!(mock.editor_opened(), 0);
        assert!(relay.channel.opened_profiles().is_empty());

        // No sender condition: the editor is cancelled, nothing saved, the
        // confirmation login closed.
        let (mock, relay) = proton(ProtonConfig {
            sender_condition: false,
            ..ProtonConfig::default()
        })
        .await;
        let failure = run(
            &ProtonUiPlaybook::new(),
            &relay.channel,
            Some(&FormBrowser::new().unwrap()),
            None,
            &ScriptedPrompter::new(OnStepUp::Ignore),
            &request(&mock.base),
        )
        .await
        .expect_err("no sender condition");
        log.append(failure.summary());
        assert_eq!(
            failure.error,
            PlaybookError::SenderScopedForwardingUnavailable {
                reason: UnavailableReason::NoPerSenderForward
            }
        );
        assert!(failure.applied.is_empty() && mock.rules().is_empty());
        assert_eq!(mock.invitations_sent(), 0);
        assert_eq!(failure.fallbacks, Fallback::ALL);
        assert!(failure.confirmation_login_closed);
        assert!(!relay.channel.any_open());

        // A pending or declined rule to the login address is neither
        // duplicated nor edited.
        for status in [ProtonRuleStatus::Pending, ProtonRuleStatus::Declined] {
            let (mock, relay) = proton(ProtonConfig::default()).await;
            let unaccepted = ProtonRule {
                to: INBOUND.into(),
                conditions: vec![sender_condition(CLAUDE_SENDER)],
                match_any: false,
                status,
            };
            mock.seed_rule(unaccepted.clone());
            let failure = run(
                &ProtonUiPlaybook::new(),
                &relay.channel,
                Some(&FormBrowser::new().unwrap()),
                None,
                &ScriptedPrompter::new(OnStepUp::Ignore),
                &request(&mock.base),
            )
            .await
            .expect_err("unaccepted rule");
            log.append(failure.summary());
            assert_eq!(failure.error.code(), "unexpected-page", "{status:?}");
            assert!(failure.applied.is_empty(), "{status:?}");
            assert_eq!(mock.rules(), [unaccepted], "{status:?}");
            assert_eq!(mock.editor_opened(), 0, "{status:?}");
            assert!(!relay.channel.any_open());
        }

        // The confirmation profile is never a login sender, and a setup
        // session takes it.
        assert!(is_forwarding_confirmation_profile(
            PROTON_FORWARDING_CONFIRMATION_PROFILE
        ));
        let channel = InMemoryChannel::default();
        let mut session = ForwardingSetupSession::open(&channel, MailProvider::ProtonMail, None)
            .await
            .unwrap();
        assert_eq!(
            channel.opened_profiles(),
            [PROTON_FORWARDING_CONFIRMATION_PROFILE]
        );
        assert!(session.close().await);
        assert!(
            ForwardingSetupSession::open(&channel, MailProvider::Fastmail, None)
                .await
                .is_err(),
            "Fastmail has no confirmation profile"
        );
    }

    /// CM5 part C (spec § 4, "Scope gate (Fastmail and Proton)"): Proton
    /// rules to the login address that the gate refuses, and the reader's
    /// refusals.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_proton_scope_gate_and_reader_fail_closed() {
        let log = TestLog::new("test_proton_scope_gate_and_reader_fail_closed");
        let rule = |conditions: Vec<ProtonCondition>, match_any, status| ProtonRule {
            to: INBOUND.into(),
            conditions,
            match_any,
            status,
        };
        let subject = || ProtonCondition::new("the subject", "contains", "code");
        for (case, seeded, violation) in [
            (
                "no conditions",
                rule(Vec::new(), false, ProtonRuleStatus::Active),
                "filter-not-sender-scoped",
            ),
            (
                "any with a subject",
                rule(
                    vec![sender_condition(CLAUDE_SENDER), subject()],
                    true,
                    ProtonRuleStatus::Active,
                ),
                "filter-not-sender-scoped",
            ),
            (
                "ends with",
                rule(
                    vec![ProtonCondition::new(
                        "the sender",
                        "ends with",
                        "@mail.anthropic.com",
                    )],
                    false,
                    ProtonRuleStatus::Active,
                ),
                "filter-not-sender-scoped",
            ),
            (
                "paused",
                rule(
                    vec![sender_condition(CLAUDE_SENDER)],
                    false,
                    ProtonRuleStatus::Paused,
                ),
                "no-filter-forwards-to-inbound",
            ),
        ] {
            let (mock, relay) = proton(ProtonConfig::default()).await;
            mock.seed_rule(seeded.clone());
            let failure = run(
                &ProtonUiPlaybook::new(),
                &relay.channel,
                Some(&FormBrowser::new().unwrap()),
                None,
                &ScriptedPrompter::new(OnStepUp::Ignore),
                &request(&mock.base),
            )
            .await
            .expect_err(case);
            log.append(format!("{case}: {}", failure.summary()));
            let PlaybookError::ScopeViolations(violations) = &failure.error else {
                panic!("{case}: {:?}", failure.error);
            };
            assert_eq!(
                violations.iter().map(ScopeViolation::code).collect::<Vec<_>>(),
                [violation],
                "{case}"
            );
            assert!(
                failure.applied.is_empty(),
                "{case}: an accepted rule is never edited"
            );
            assert_eq!(mock.rules(), [seeded], "{case}");
            assert_eq!(mock.editor_opened(), 0, "{case}");
        }

        // "all" with a subject narrows: the gate passes.
        let (mock, relay) = proton(ProtonConfig::default()).await;
        mock.seed_rule(rule(
            vec![sender_condition(CLAUDE_SENDER), subject()],
            false,
            ProtonRuleStatus::Active,
        ));
        let mut two = request(&mock.base);
        two.sender_domains.push(OPENAI_SENDER.to_string());
        let report = run(
            &ProtonUiPlaybook::new(),
            &relay.channel,
            Some(&FormBrowser::new().unwrap()),
            None,
            &ScriptedPrompter::new(OnStepUp::Ignore),
            &two,
        )
        .await
        .unwrap_or_else(|f| panic!("{}", f.summary()));
        assert!(report.applied.is_empty());
        assert_eq!(report.notes.len(), 2, "{:?}", report.notes);
        assert!(report.notes[1].contains(OPENAI_SENDER));

        // Two rules to the login address cannot be told apart: refused.
        let (mock, relay) = proton(ProtonConfig::default()).await;
        for _ in 0..2 {
            mock.seed_rule(rule(
                vec![sender_condition(CLAUDE_SENDER)],
                false,
                ProtonRuleStatus::Active,
            ));
        }
        let failure = run(
            &ProtonUiPlaybook::new(),
            &relay.channel,
            Some(&FormBrowser::new().unwrap()),
            None,
            &ScriptedPrompter::new(OnStepUp::Ignore),
            &request(&mock.base),
        )
        .await
        .expect_err("two rules");
        log.append(failure.summary());
        assert_eq!(failure.error.code(), "unexpected-page");
        assert!(!failure.summary().contains(INBOUND));
    }

    /// CM5 part C: the Fastmail and Proton mocks render no mock-only state
    /// attributes either.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_part_c_mocks_render_no_mock_only_attributes() {
        let (fast, _relay) = fastmail().await;
        fast.seed_rule(newsletters_rule());
        let (prot, _relay2) = proton(ProtonConfig::default()).await;
        prot.seed_rule(backup_rule());
        let client = reqwest::Client::new();
        for url in [
            format!("{}/fastmail/settings/filters", fast.base),
            format!("{}/fastmail/settings/filters/new", fast.base),
            format!("{}/fastmail/settings/filters/edit?field=From", fast.base),
            format!(
                "{}/fastmail/settings/filters/edit?field=All+messages",
                fast.base
            ),
            format!("{}/proton/u/0/mail/auto-reply", prot.base),
            format!("{}/proton/u/0/mail/auto-reply?menu=0", prot.base),
            format!("{}/proton/u/0/mail/auto-reply/forwarding/new", prot.base),
            format!("{}/proton/u/0/mail/auto-reply/forwarding/0/edit", prot.base),
        ] {
            let html = client.get(&url).send().await.unwrap().text().await.unwrap();
            assert!(!html.contains("data-"), "{url}");
        }
    }
}
