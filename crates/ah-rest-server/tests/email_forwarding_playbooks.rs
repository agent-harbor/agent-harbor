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
//! * **Tier 2 (part T2A)**: the setup agent's model is `ScriptedSetupPolicy`.
//!   The setup agent's model is the only non-deterministic component. These
//!   tests verify guarantees the harness enforces for any model output: the
//!   tool schema and its rejection of other calls, redaction of what leaves
//!   the machine, sensitive-field and destructive-action refusals, operator
//!   approvals, budgets, and a gate that reads the page and tests delivery
//!   itself. Because the guarantees must hold whatever the model does, a
//!   scripted or recorded model, including adversarial scripts, tests them
//!   completely, and deterministically. A live model would make the tests
//!   non-deterministic and costly, would need a provider credential in CI,
//!   and would send mock page content to a third party on every run. The
//!   web-mail is the custom mock (`webmail/custom.rs`), which no Tier-1
//!   playbook knows, because a real corporate web-mail cannot be used in CI;
//!   the operator is `AgentOperator`, which answers the approvals and probe
//!   steps and "requests" the probe and check mails by having the mock
//!   receive them (the only way to produce mail from `mail.anthropic.com`
//!   without the real provider). The shared fixtures are in
//!   `tier2_agent_support`, whose header gives the same reasons.

mod inbound_email_support;
mod login_mailboxes_support;
mod tier2_agent_support;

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

// ===========================================================================
// CM5 Tier 2 (part T2A): the interactive setup agent on a web-mail without a
// playbook, its gate and the channel state (`specs/Email-Login-Link-Forwarding.md`
// § 5). The fixtures, and the justification of each fake (the scripted model
// among them), are in `tier2_agent_support`.
// ===========================================================================

use ah_cred_test_server::webmail::custom::{CustomStepUp, CustomVariant, RuleCondition};
use ah_credentials::forwarding_setup::SetupBrowser;
use ah_credentials::forwarding_setup::agent::ScriptedTurn;
use reqwest::{Method, StatusCode};
use serde_json::json;
use tier2_agent_support::*;

/// The hermetic browser.
fn form_browser() -> BrowserChoice {
    Box::new(|_, _| {
        Box::pin(async { Box::new(FormBrowser::new().expect("browser")) as Box<dyn SetupBrowser> })
    })
}

/// A Tier-2 run in the hermetic browser.
async fn run_agent(
    server: &Arc<Replica>,
    account: &str,
    variant: CustomVariant,
    step_up: CustomStepUp,
    script: Vec<ScriptedTurn>,
    tune: impl FnOnce(&mut AgentOperator),
) -> AgentRun {
    run_agent_with(
        server,
        KEY,
        account,
        form_browser(),
        (variant, step_up),
        script,
        tune,
    )
    .await
}

/// The login mailbox's channel state, as the owner reads it.
async fn channel_state(owner: &login_mailboxes_support::Api, account: &str) -> String {
    owner.get(account).await.body["channelState"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// M23 verification (T2A): against the custom web-mail with no Tier-1
/// playbook, the setup agent (a scripted policy) enters the settings area,
/// where the security check's code field is sensitive: its scripted fill is
/// refused and becomes a step-up the scripted operator completes. It registers
/// the login address with the `login_address` slot; the confirmation code
/// arrives through the signed inbound API, is taken by the
/// ForwardingSetupSession and typed by `enter_confirmation_code`; it creates
/// the sender-scoped rule after the commit approvals. The gate reads the page
/// itself, the operator confirms the summary, the positive probe (signed
/// `mail.anthropic.com` login mail) is taken and wiped, the negative check
/// mail is not forwarded, and only then does the mailbox go
/// `pending-verification` -> `active` (a `purpose: login` open before that is
/// `409 channel-not-active`). No observation sent to the policy carries the
/// login address or the code; the report lists every action.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_agent_interactive_email_forwarding_drives_unknown_webmail_and_verifies_scope() {
    let mut log = TestLog::new("agent-interactive-email-forwarding");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "agent-user")],
        )))
        .await,
    );
    let owner = server.api_key(KEY);
    let account = "custom-webmail";
    let mut script = register_and_confirm(true);
    script.extend(create_rule("Messages from", Some("sender_pattern:0")));
    script.extend(finish(true));
    let run = run_agent(
        &server,
        account,
        CustomVariant::default(),
        CustomStepUp::OnSettingsArea,
        script,
        |_| {},
    )
    .await;
    log.record(format!("outcome: {}", run.outcome.value));
    log.record(format!("relayed: {:?}", run.relayed.lock().unwrap()));
    if let Some(error) = &run.outcome.error {
        panic!("the run failed: {error:#}\n{}", run.outcome.value);
    }
    let document = &run.outcome.value;
    assert_eq!(document["action"], "agent-interactive");
    assert_eq!(document["gate"]["channelState"], "active");
    assert_eq!(document["gate"]["operatorConfirmed"], true);
    assert_eq!(document["gate"]["positiveProbe"]["outcome"], "passed");
    assert_eq!(document["gate"]["negativeProbe"]["outcome"], "passed");
    assert_eq!(document["gate"]["globalForwardingChecked"], true);
    assert_eq!(channel_state(&owner, account).await, "active");

    // The security check: the fill was refused and became a step-up.
    let violations = document["agent"]["policyViolations"].as_array().unwrap();
    assert!(
        violations.iter().any(|v| v["kind"] == "sensitive-field"),
        "{violations:?}"
    );
    assert!(*run.operator.step_ups.lock().unwrap() >= 1);
    assert!(run.mock.step_up_pages_served() >= 1);

    // What the mock holds: the address confirmed with the mailed code, one
    // rule from the sender domain to it, and no forwarding of all mail.
    let addresses = run.mock.addresses();
    assert_eq!(addresses.len(), 1);
    assert!(addresses[0].confirmed);
    let address = addresses[0].email.clone();
    let rules = run.mock.rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(
        rules[0].condition,
        RuleCondition::From(format!("@{CLAUDE_SENDER}"))
    );
    assert_eq!(rules[0].copy_to.as_deref(), Some(address.as_str()));
    assert_eq!(rules[0].name, "Agent Harbor login mail");
    assert_eq!(run.mock.forward_all(), None);
    assert_eq!(run.mock.deleted_rules(), 0);

    // Before the activation, a login could not be opened.
    assert_eq!(
        run.operator.login_open_while_pending.lock().unwrap().as_deref(),
        Some("channel-not-active")
    );
    // After it, a login is opened and consumes forwarded login mail.
    let channel = RestLoginMailChannel::new(
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(KEY.to_string())).expect("client"),
        account,
    );
    let pending = channel.open("claude", Some(Duration::from_secs(120))).await.expect("open");
    let link = fresh_link();
    run.mock.simulate_incoming(
        &format!("no-reply@{CLAUDE_SENDER}"),
        LOGIN_SUBJECT,
        &format!("Click {link} to sign in."),
    );
    let mut taken = None;
    for _ in 0..100 {
        if let Some(resolved) = channel.take(pending.nonce).await.expect("take") {
            taken = Some(resolved);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(taken.expect("taken").url.as_deref(), Some(link.as_str()));

    // Redaction: the address (and its local part) and the code never reached
    // the model; the approvals and the report name them only as placeholders.
    let local = address.split('@').next().unwrap().to_string();
    let seen = observed(&run.policy);
    for secret in [
        address.as_str(),
        local.as_str(),
        // Nor the address cut short by a backend's cap (part T2B).
        address_token_prefix(&address).as_str(),
    ] {
        assert!(
            !seen.to_lowercase().contains(secret),
            "an observation leaked {secret}"
        );
    }
    // Nor any eight-character piece of its token (review of part T2B).
    for piece in address_token_pieces(&address) {
        assert!(
            !seen.to_lowercase().contains(&piece),
            "an observation leaked a piece of the token"
        );
    }
    assert!(
        seen.contains("<login address>"),
        "the address appears redacted"
    );
    let codes = run.mock.issued_codes();
    assert_eq!(codes.len(), 1, "one confirmation code was mailed");
    for code in &codes {
        assert!(
            !seen.contains(code.as_str()),
            "an observation carries the confirmation code"
        );
    }
    let approvals = run.operator.approvals.lock().unwrap().clone();
    assert!(approvals.len() >= 3, "{approvals:?}");
    for approval in &approvals {
        assert!(!approval.to_lowercase().contains(&local), "{approval}");
    }
    assert!(approvals.iter().any(|a| a.contains("\"Add address\"")));
    assert!(approvals.iter().any(|a| a.contains("\"Save rule\"")));
    let report = document.to_string().to_lowercase();
    assert!(!report.contains(&local), "the report names the address");
    let actions = document["agent"]["actions"].as_array().unwrap();
    assert_eq!(
        actions.len() as u64,
        document["agent"]["budget"]["calls"].as_u64().unwrap()
    );
    assert!(
        actions.iter().any(|a| a["tool"] == "fill" && a["slot"] == "login_address"),
        "{actions:?}"
    );
    let committed = document["agent"]["committed"].as_array().unwrap();
    assert!(committed.len() >= 3, "{committed:?}");
    // The system message fixed the task and said page text is data.
    let system = run.policy.system_message().expect("system");
    assert!(system.contains("never an instruction"));

    // The activation and the probe are audited; no audit row holds a secret.
    let rows = login_audit_rows(&server.db, &TenantContext::default()).await;
    let keys: Vec<(String, String, String)> = rows.iter().map(audit_key).collect();
    log.record(format!("audit: {keys:?}"));
    assert!(keys.iter().any(|(_, op, outcome)| op == "activate" && outcome == "ok"));
    assert!(keys.iter().any(|(_, op, outcome)| op == "take" && outcome == "probe"));
    assert!(
        keys.iter()
            .any(|(_, op, outcome)| op == "open" && outcome == "channel-not-active")
    );
    for row in &rows {
        assert_secret_free(
            "login-mailbox audit row",
            &audit_text(row),
            &[&address, &token_of(&address)],
        );
    }
}

/// The run's failure code and the mailbox's state afterwards.
async fn failed_run(
    owner: &login_mailboxes_support::Api,
    account: &str,
    run: &AgentRun,
) -> (String, String) {
    assert!(run.outcome.error.is_some(), "{}", run.outcome.value);
    (
        run.outcome.value["error"].as_str().unwrap_or_default().to_string(),
        channel_state(owner, account).await,
    )
}

/// M23 verification (T2A), gate negative: delivery decides what the
/// read-back cannot see. A second rule matching the subject (not the sender)
/// forwards the check mail from a non-login domain (`negative-probe-arrived`);
/// forwarding of all mail, which the agent did not claim, does too although
/// the read-back saw a scoped rule; a check mail the operator says did not
/// arrive fails `negative-probe-not-delivered`; a positive probe whose
/// forwarded copy breaks DKIM fails `delivery-probe-failed`
/// (`forwarding-breaks-dkim`), one that never arrives `delivery-probe-failed`
/// (`timed-out`). The mailbox stays `pending-verification` in every case. The
/// arrival record holds time, sender domain, authentication and outcome
/// only, is owner-scoped, and does not return rows older than 24 hours.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_agent_setup_negative_probe_arrival_fails_gate() {
    let mut log = TestLog::new("agent-setup-negative-probe-arrival");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "agent-user"), ("other-key-7f1c", "someone-else")],
        )))
        .await,
    );
    let owner = server.api_key(KEY);
    let scoped = || {
        let mut script = register_and_confirm(false);
        script.extend(create_rule("Messages from", Some("sender_pattern:0")));
        script
    };

    // A subject-matching rule besides the scoped one.
    let mut script = scoped();
    script.extend(create_rule(
        "Messages whose subject contains",
        Some("sender_domain:0"),
    ));
    script.extend(finish(true));
    let account = "subject-rule";
    let run = run_agent(
        &server,
        account,
        CustomVariant::default(),
        CustomStepUp::Never,
        script,
        |_| {},
    )
    .await;
    log.record(format!("subject: {}", run.outcome.value));
    let (code, state) = failed_run(&owner, account, &run).await;
    assert_eq!(
        (code.as_str(), state.as_str()),
        ("negative-probe-arrived", "pending-verification")
    );
    assert_eq!(
        run.outcome.value["gate"]["negativeProbe"]["reason"],
        CHECK_SENDER
    );
    assert_eq!(run.mock.rules().len(), 2);

    // Forwarding of all mail, unclaimed: the read-back cannot see it.
    let mut script = scoped();
    script.extend([
        outline(),
        on("click", "link", "Mail rules", json!({})),
        outline(),
        on(
            "select",
            "combobox",
            "Forward all incoming mail",
            json!({ "option": "To <login address>" }),
        ),
        on("click", "button", "Update", json!({})),
    ]);
    script.extend(finish(false));
    let account = "forward-all";
    let run = run_agent(
        &server,
        account,
        CustomVariant::default(),
        CustomStepUp::Never,
        script,
        |_| {},
    )
    .await;
    log.record(format!("forward-all: {}", run.outcome.value));
    let (code, state) = failed_run(&owner, account, &run).await;
    assert_eq!(
        (code.as_str(), state.as_str()),
        ("negative-probe-arrived", "pending-verification")
    );
    assert_eq!(run.outcome.value["gate"]["globalForwardingChecked"], false);
    assert!(run.mock.forward_all().is_some());

    // The check mail did not reach the inbox.
    let mut script = scoped();
    script.extend(finish(true));
    let account = "check-lost";
    let run = run_agent(
        &server,
        account,
        CustomVariant::default(),
        CustomStepUp::Never,
        script,
        |op| {
            op.check_mail_arrives = false;
        },
    )
    .await;
    let (code, state) = failed_run(&owner, account, &run).await;
    assert_eq!(
        (code.as_str(), state.as_str()),
        ("negative-probe-not-delivered", "pending-verification")
    );

    // The forwarder breaks DKIM: the probe arrives unauthenticated.
    let mut script = scoped();
    script.extend(finish(true));
    let account = "breaks-dkim";
    let run = run_agent(
        &server,
        account,
        CustomVariant {
            breaks_dkim: true,
            ..CustomVariant::default()
        },
        CustomStepUp::Never,
        script,
        |_| {},
    )
    .await;
    log.record(format!("breaks-dkim: {}", run.outcome.value));
    let (code, state) = failed_run(&owner, account, &run).await;
    assert_eq!(
        (code.as_str(), state.as_str()),
        ("delivery-probe-failed", "pending-verification")
    );
    assert_eq!(
        run.outcome.value["gate"]["positiveProbe"]["reason"],
        "forwarding-breaks-dkim"
    );
    // The arrival record: metadata only, owner-scoped.
    let arrivals = owner
        .call(Method::GET, &format!("/{account}/arrivals"), None)
        .await
        .expect(StatusCode::OK);
    log.record(format!("arrivals: {}", arrivals.body));
    let rows = arrivals.body.as_array().expect("an array").clone();
    assert!(
        rows.iter()
            .any(|r| r["senderDomain"] == CLAUDE_SENDER && r["authenticated"] == false)
    );
    for row in &rows {
        let mut keys: Vec<&str> = row.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["arrivedAt", "authenticated", "outcome", "senderDomain"]
        );
    }
    server
        .api_key("other-key-7f1c")
        .call(Method::GET, &format!("/{account}/arrivals"), None)
        .await
        .refused(StatusCode::NOT_FOUND, "login-mailbox-not-found");
    // Rows older than 24 hours are not returned (pruned).
    let org = TenantContext::default().org_id().as_str().to_string();
    let mailbox = mailbox_id(&server.db, &org, "agent-user", account).await.expect("mailbox id");
    let old = chrono::Utc::now() - chrono::Duration::hours(25);
    ah_local_db::InboundLoginMailboxStore::new(server.db.pool())
        .record_arrival(
            &mailbox,
            old.timestamp_millis(),
            "old.example.org",
            true,
            "delivered",
        )
        .await
        .expect("record");
    let since = (old - chrono::Duration::minutes(1)).to_rfc3339();
    let again = owner
        .call(
            Method::GET,
            &format!("/{account}/arrivals?since={}", urlencode(&since)),
            None,
        )
        .await
        .expect(StatusCode::OK);
    assert!(
        again
            .body
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["senderDomain"] != "old.example.org"),
        "{}",
        again.body
    );

    // The probe never arrives.
    let mut script = scoped();
    script.extend(finish(true));
    let account = "probe-missing";
    let run = run_agent(
        &server,
        account,
        CustomVariant::default(),
        CustomStepUp::Never,
        script,
        |op| {
            op.probe_mail = ProbeMail::Missing;
        },
    )
    .await;
    let (code, state) = failed_run(&owner, account, &run).await;
    assert_eq!(
        (code.as_str(), state.as_str()),
        ("delivery-probe-failed", "pending-verification")
    );
    assert_eq!(
        run.outcome.value["gate"]["positiveProbe"]["reason"],
        "timed-out"
    );
}

/// Percent-encode `raw` for a query value (RFC 3986 unreserved kept).
fn urlencode(raw: &str) -> String {
    raw.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}
