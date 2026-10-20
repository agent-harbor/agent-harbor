// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential-Automation M23 (CM5 part A): the Tier-1 Gmail forwarding
//! playbooks through the production login mailboxes
//! (`specs/Email-Login-Link-Forwarding.md` § 4 "Tier-1 Playbook Contract").
//!
//! The real `PlaybookRunner` drives the Gmail playbooks against the hermetic
//! mock Gmail of `ah-cred-test-server`. The forwarding destination is a real
//! login address minted by a real server (`/api/v1/login-mailboxes`), and the
//! `ForwardingSetupSession` takes Gmail's forwarding confirmation through
//! `RestLoginMailChannel` after it arrived over the signed inbound message API
//! with DKIM / DMARC verification and purpose dispatch — the CM4 inbound.
//!
//! # Fakes, and why each is justified
//!
//! * **DNS** (`FixtureDns`): as in every inbound test, real DNS would tie the
//!   test to the network and to zones nobody can publish test keys in.
//! * **The mail provider** is the mock Gmail (settings UI, Gmail API and
//!   Google's token endpoint): a real Gmail or Workspace account cannot be
//!   used in CI, and the operator's accounts are out of bounds. Its labels and
//!   API restrictions are the ones the playbooks are written against.
//! * **The internet between Gmail and Agent Harbor** is the relay task: it
//!   DKIM-signs each message the mock sends to the login address with the
//!   fixture key of the sender's domain (`google.com` for the confirmation,
//!   `mail.anthropic.com` for forwarded login mail) and posts it to the
//!   inbound message API, which is what Gmail's outbound MTA and the inbound
//!   adapter would do.
//! * **The browser** (browser path) is the hermetic `FormBrowser`, the only
//!   hidden-window browser; it loads loopback URLs only. A visible browser
//!   cannot run in headless CI.
//! * **The operator** (consumer API path) is a prompter that adds the
//!   forwarding address in the mock's settings when told to, as the person
//!   would in their own browser.

mod inbound_email_support;
mod login_mailboxes_support;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::credentials::email_forwarding::{LoginMailboxClient, RestLoginMailChannel, ServerAuth};
use ah_cred_test_server::webmail::{
    OutboundKind, SERVICE_ACCOUNT_TEST_PRIVATE_KEY_PEM, WebmailConfig, WebmailHandle,
    WorkspaceDelegation, serve_webmail,
};
use ah_credentials::LoginMailChannel;
use ah_credentials::forwarding_setup::browser::FormBrowser;
use ah_credentials::forwarding_setup::gmail_api::{SCOPE_SETTINGS_BASIC, SCOPE_SETTINGS_SHARING};
use ah_credentials::forwarding_setup::{
    AppliedChange, DeliveryProbe, GmailApi, GmailApiPlaybook, GmailUiPlaybook, MailProvider,
    OperatorPrompter, PlaybookRunner, PlaybookTarget, RunnerConfig, ServiceAccountKey, SetupReport,
    SetupRequest, StepOutcome, StepUpPrompt,
};
use ah_local_db::TenantContext;
use inbound_email_support::{TestLog, dkim_sign, unsigned_message};
use login_mailboxes_support::*;
use zeroize::Zeroizing;

const KEY: &str = "fwd-playbook-key-81c2d4";

/// What the relay did with each message to the login address.
type Relayed = Arc<Mutex<Vec<(OutboundKind, String)>>>;

/// Deliver everything the mock sends to `address` through `server`'s inbound
/// message API (header: Fakes).
fn relay(
    mock: &WebmailHandle,
    server: Arc<Replica>,
    address: String,
) -> (Relayed, tokio::task::JoinHandle<()>) {
    let relayed: Relayed = Arc::default();
    let mut outbox = mock.take_outbox();
    let record = Arc::clone(&relayed);
    let task = tokio::spawn(async move {
        while let Some(mail) = outbox.recv().await {
            if !mail.to.eq_ignore_ascii_case(&address) {
                continue;
            }
            let domain = mail.from.rsplit('@').next().unwrap_or_default().to_string();
            let body = mail.body.replace('\n', "\r\n");
            let signed = dkim_sign(&unsigned_message(&mail.from, &mail.subject, &body), &domain);
            let outcome = server.deliver(&signed, &address).await;
            record.lock().unwrap().push((mail.kind, outcome));
        }
    });
    (relayed, task)
}

/// The operator (header: Fakes).
struct Operator {
    mock: Arc<WebmailHandle>,
    address: String,
    notices: Mutex<u32>,
}

#[async_trait::async_trait]
impl OperatorPrompter for Operator {
    async fn step_up_required(&self, prompt: &StepUpPrompt) {
        panic!("no step-up is scripted ({})", prompt.step);
    }
    async fn step_up_cleared(&self, _prompt: &StepUpPrompt) {}
    async fn notice(&self, message: &str) {
        *self.notices.lock().unwrap() += 1;
        assert!(message.contains("Forwarding and POP/IMAP"), "{message}");
        // The person adds the address in their own browser.
        self.mock.add_forwarding_address_as_user(&self.address);
    }
}

/// The end-to-end probe: a Claude login mail arriving at the account must be
/// forwarded and reach the login mailbox (a claude pending login takes it).
struct ClaudeMailProbe<'a> {
    mock: &'a WebmailHandle,
    channel: &'a RestLoginMailChannel,
}

#[async_trait::async_trait]
impl DeliveryProbe for ClaudeMailProbe<'_> {
    async fn probe(&self) -> Result<(), String> {
        let pending = self
            .channel
            .open("claude", Some(Duration::from_secs(120)))
            .await
            .map_err(|e| e.to_string())?;
        let link = fresh_link();
        let forwarded = self.mock.simulate_incoming(
            &format!("no-reply@{CLAUDE_SENDER}"),
            LOGIN_SUBJECT,
            &format!("Click {link} to sign in."),
        );
        if forwarded.len() != 1 {
            return Err(format!("forwarded to {} destinations", forwarded.len()));
        }
        for _ in 0..100 {
            match self.channel.take(pending.nonce).await.map_err(|e| e.to_string())? {
                Some(resolved) if resolved.url.as_deref() == Some(link.as_str()) => return Ok(()),
                Some(_) => return Err("another link arrived".into()),
                None => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
        Err("the probe mail did not reach the login mailbox".into())
    }
}

fn config() -> RunnerConfig {
    RunnerConfig {
        poll_interval: Duration::from_millis(200),
        step_up_timeout: Duration::from_secs(30),
        confirmation_timeout: Duration::from_secs(30),
        max_step_ups_per_step: 3,
        confirmation_ttl: Some(Duration::from_secs(120)),
    }
}

/// Mail from senders other than the Claude profile's never leaves the
/// account; Claude login mail does, and is taken from the login mailbox.
async fn assert_only_provider_mail_forwarded(
    mock: &WebmailHandle,
    channel: &RestLoginMailChannel,
    address: &str,
    relayed: &Relayed,
) {
    for other in [
        "billing@bank.example",
        "alerts@google.com",
        "no-reply@anthropic.com.example.org",
        "friend@gmail.com",
    ] {
        assert!(
            mock.simulate_incoming(other, "Hello", "Nothing for Agent Harbor.").is_empty(),
            "mail from {other} must not be forwarded"
        );
    }
    let pending = channel.open("claude", Some(Duration::from_secs(120))).await.expect("open");
    let link = fresh_link();
    assert_eq!(
        mock.simulate_incoming(
            &format!("no-reply@{CLAUDE_SENDER}"),
            LOGIN_SUBJECT,
            &format!("Click {link} to sign in.")
        ),
        [address.to_ascii_lowercase()]
    );
    let mut taken = None;
    for _ in 0..100 {
        if let Some(resolved) = channel.take(pending.nonce).await.expect("take") {
            taken = Some(resolved);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        taken.expect("forwarded login mail taken").url.as_deref(),
        Some(link.as_str())
    );
    let forwarded: Vec<_> = relayed
        .lock()
        .unwrap()
        .iter()
        .filter(|(kind, _)| *kind == OutboundKind::Forwarded)
        .map(|(_, outcome)| outcome.clone())
        .collect();
    assert!(forwarded.iter().all(|o| o == "delivered"), "{forwarded:?}");
}

fn assert_scoped_settings(mock: &WebmailHandle, address: &str) {
    let settings = mock.settings();
    assert_eq!(
        settings.auto_forward, None,
        "global forwarding stays disabled"
    );
    assert_eq!(settings.addresses.len(), 1);
    assert!(settings.addresses[0].verified);
    assert_eq!(settings.filters.len(), 1);
    assert_eq!(settings.filters[0].from.as_deref(), Some(CLAUDE_SENDER));
    assert_eq!(settings.filters[0].forward, address.to_ascii_lowercase());
}

fn transcript(report: &SetupReport) -> Vec<String> {
    report
        .transcript
        .iter()
        .map(|r| {
            let outcome = match r.outcome {
                StepOutcome::Done => "done",
                StepOutcome::AlreadySatisfied => "already-satisfied",
                StepOutcome::StepUpCleared(_) => "step-up-cleared",
            };
            format!("{}:{outcome}", r.step)
        })
        .collect()
}

/// M23 verification: against the mocked Gmail API, a personal account's
/// setup waits for the user-added forwarding address, auto-confirms it from
/// the CM4 inbound, and creates a filter that forwards only
/// `from:mail.anthropic.com`; for a Workspace domain the delegated service
/// account also creates the forwarding address. No other mail is forwarded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_gmail_forwarding_rule_forwards_only_provider_mail() {
    let mut log = TestLog::new("gmail-forwarding-rule-forwards-only-provider-mail");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "playbook-user")],
        )))
        .await,
    );
    let owner = server.api_key(KEY);
    let client = || {
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.to_string())).expect("client")
    };

    // --- Personal Gmail: the operator adds the address; the API does the rest.
    let account = "gmail-personal";
    let address = owner.setup_address(account).await;
    let mock = Arc::new(
        serve_webmail(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            WebmailConfig::default(),
        )
        .await
        .expect("mock gmail"),
    );
    let (relayed, _relay) = relay(&mock, Arc::clone(&server), address.clone());
    let channel = RestLoginMailChannel::new(client(), account);
    let target = PlaybookTarget::hermetic(&mock.base).expect("loopback");
    let api = GmailApi::new(
        &target,
        "me",
        Zeroizing::new("consumer-token-fixture".into()),
    )
    .expect("api");
    let operator = Operator {
        mock: Arc::clone(&mock),
        address: address.clone(),
        notices: Mutex::new(0),
    };
    let probe = ClaudeMailProbe {
        mock: &mock,
        channel: &channel,
    };
    let request = SetupRequest {
        inbound: address.clone(),
        sender_domains: vec![CLAUDE_SENDER.to_string()],
        target: target.clone(),
    };
    let report = PlaybookRunner::new(&channel, &operator)
        .expect("runner")
        .with_probe(&probe)
        .with_config(config())
        .run(&GmailApiPlaybook::consumer(api), &request)
        .await
        .unwrap_or_else(|failure| panic!("{}", failure.summary()));
    log.record(format!(
        "personal: {:?}; relayed: {:?}",
        transcript(&report),
        relayed.lock().unwrap()
    ));
    assert_eq!(
        *operator.notices.lock().unwrap(),
        1,
        "the operator was asked once"
    );
    assert_eq!(
        report.applied,
        [
            AppliedChange::ForwardingAddressConfirmed,
            AppliedChange::SenderFilterCreated
        ],
        "the operator registered the address; Agent Harbor confirmed it and made the filter"
    );
    assert!(report.scope.delivery_probed);
    assert_eq!(
        relayed.lock().unwrap().first().cloned(),
        Some((
            OutboundKind::ForwardingConfirmation,
            "delivered".to_string()
        )),
        "the confirmation arrived over the inbound message API and was held"
    );
    assert_scoped_settings(&mock, &address);
    assert_only_provider_mail_forwarded(&mock, &channel, &address, &relayed).await;

    // --- Google Workspace: the delegated service account creates the address.
    let account = "gmail-workspace";
    let address = owner.setup_address(account).await;
    let user = "owner@workspace.example.com";
    let client_email = "forwarding-setup@fixture-project.iam.example.com";
    let mock = Arc::new(
        serve_webmail(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            WebmailConfig {
                account_email: user.to_string(),
                workspace: Some(WorkspaceDelegation {
                    client_email: client_email.to_string(),
                }),
                ..WebmailConfig::default()
            },
        )
        .await
        .expect("mock workspace"),
    );
    let (relayed, _relay) = relay(&mock, Arc::clone(&server), address.clone());
    let channel = RestLoginMailChannel::new(client(), account);
    let target = PlaybookTarget::hermetic(&mock.base).expect("loopback");
    let key = ServiceAccountKey::from_json(
        &serde_json::json!({
            "type": "service_account",
            "client_email": client_email,
            "private_key": SERVICE_ACCOUNT_TEST_PRIVATE_KEY_PEM,
            "token_uri": format!("{}/oauth2/token", mock.base),
        })
        .to_string(),
    )
    .expect("key");
    let token = key
        .delegated_access_token(
            user,
            &[SCOPE_SETTINGS_BASIC, SCOPE_SETTINGS_SHARING],
            &target,
        )
        .await
        .expect("delegated token");
    let api = GmailApi::new(&target, user, token).expect("api");
    let operator = Operator {
        mock: Arc::clone(&mock),
        address: address.clone(),
        notices: Mutex::new(0),
    };
    let request = SetupRequest {
        inbound: address.clone(),
        sender_domains: vec![CLAUDE_SENDER.to_string()],
        target,
    };
    let report = PlaybookRunner::new(&channel, &operator)
        .expect("runner")
        .with_config(config())
        .run(&GmailApiPlaybook::workspace(api), &request)
        .await
        .unwrap_or_else(|failure| panic!("{}", failure.summary()));
    log.record(format!(
        "workspace: {:?}; relayed: {:?}",
        transcript(&report),
        relayed.lock().unwrap()
    ));
    assert_eq!(*operator.notices.lock().unwrap(), 0, "zero-touch");
    assert_eq!(
        report.applied,
        [
            AppliedChange::ForwardingAddressRegistered,
            AppliedChange::ForwardingAddressConfirmed,
            AppliedChange::SenderFilterCreated
        ]
    );
    assert_scoped_settings(&mock, &address);
    assert_only_provider_mail_forwarded(&mock, &channel, &address, &relayed).await;

    // The takes are audited without any secret.
    let rows = login_audit_rows(&server.db, &TenantContext::default()).await;
    assert!(!rows.is_empty());
    for row in &rows {
        assert_secret_free(
            "login-mailbox audit row",
            &audit_text(row),
            &[&address, &token_of(&address)],
        );
    }
}

/// M23 verification: against the hermetic mock web-mail settings UI, the
/// Tier-1 playbook registers the login address as a forwarding address,
/// completes the verification through `ForwardingSetupSession` when the
/// confirmation mail arrives at the inbound bridge, keeps global forwarding
/// disabled, and creates a sender-scoped (`from:mail.anthropic.com`)
/// forwarding rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_browser_automated_email_forwarding_confirms_and_creates_scoped_filter() {
    let mut log = TestLog::new("browser-automated-email-forwarding");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "playbook-user")],
        )))
        .await,
    );
    let owner = server.api_key(KEY);
    let account = "gmail-browser";
    let address = owner.setup_address(account).await;
    let mock = Arc::new(
        serve_webmail(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            WebmailConfig::default(),
        )
        .await
        .expect("mock gmail"),
    );
    let (relayed, _relay) = relay(&mock, Arc::clone(&server), address.clone());
    let channel = RestLoginMailChannel::new(
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.to_string())).expect("client"),
        account,
    );
    let target = PlaybookTarget::hermetic(&mock.base).expect("loopback");
    let browser = FormBrowser::new().expect("browser");
    let operator = Operator {
        mock: Arc::clone(&mock),
        address: address.clone(),
        notices: Mutex::new(0),
    };
    let probe = ClaudeMailProbe {
        mock: &mock,
        channel: &channel,
    };
    let request = SetupRequest {
        inbound: address.clone(),
        sender_domains: vec![CLAUDE_SENDER.to_string()],
        target,
    };
    let report = PlaybookRunner::new(&channel, &operator)
        .expect("runner")
        .with_browser(&browser)
        .with_probe(&probe)
        .with_config(config())
        .run(
            &GmailUiPlaybook::new(MailProvider::ConsumerGmail).expect("playbook"),
            &request,
        )
        .await
        .unwrap_or_else(|failure| panic!("{}", failure.summary()));
    log.record(format!(
        "transcript: {:?}; relayed: {:?}",
        transcript(&report),
        relayed.lock().unwrap()
    ));

    assert_eq!(
        transcript(&report),
        [
            "pre-change-step-up-checkpoint:already-satisfied",
            "register-forwarding-address:done",
            "await-confirmation:done",
            "keep-global-forwarding-disabled:already-satisfied",
            "create-sender-filter:done",
            "verify-scope:done",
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
    assert!(report.scope.delivery_probed);
    assert_eq!(*operator.notices.lock().unwrap(), 0);
    let relayed_now = relayed.lock().unwrap().clone();
    assert_eq!(
        relayed_now.first().cloned(),
        Some((
            OutboundKind::ForwardingConfirmation,
            "delivered".to_string()
        ))
    );
    assert_scoped_settings(&mock, &address);
    // The confirmation login was consumed: nothing is pending on the mailbox.
    assert!(owner.get(account).await.body["pendingLogin"].is_null());
    assert_only_provider_mail_forwarded(&mock, &channel, &address, &relayed).await;
}
