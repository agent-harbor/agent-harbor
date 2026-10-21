// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the Tier-2 interactive setup agent's end-to-end tests
//! (Credential-Automation M23 part T2A; `specs/Email-Login-Link-Forwarding.md`
//! § 5): `ah-rest-server/tests/email_forwarding_playbooks.rs` drives the
//! harness in the hermetic `FormBrowser`, and
//! `ah-cli/tests/forwarding_setup_browser_m23.rs` in the real headed window.
//!
//! # Fakes, and why each is justified
//!
//! * **The setup agent's model** is `ScriptedSetupPolicy`. The setup agent's
//!   model is the only non-deterministic component. These tests verify
//!   guarantees the harness enforces for any model output: the tool schema and
//!   its rejection of other calls, redaction of what leaves the machine,
//!   sensitive-field and destructive-action refusals, operator approvals,
//!   budgets, and a gate that reads the page and tests delivery itself.
//!   Because the guarantees must hold whatever the model does, a scripted or
//!   recorded model, including adversarial scripts, tests them completely, and
//!   deterministically. A live model would make the tests non-deterministic
//!   and costly, would need a provider credential in CI, and would send mock
//!   page content to a third party on every run. How well a particular model
//!   drives an unknown web-mail is measured by the operator-run evaluation of
//!   part T2B step 4, not by these tests.
//! * **The web-mail** is the custom mock of `ah-cred-test-server`
//!   (`webmail/custom.rs`), which no Tier-1 playbook knows; a real corporate
//!   web-mail cannot be used in CI.
//! * **The internet between the web-mail and Agent Harbor** is the relay
//!   task: it DKIM-signs each message the mock sends with the fixture key of
//!   the sender's domain and posts it to the inbound message API, as the
//!   provider's MTA and the inbound adapter would (a DKIM-breaking forwarder
//!   is modelled by posting the forwarded copy unsigned).
//! * **The operator** is `AgentOperator`: it approves, confirms, completes the
//!   security check in the mock (as the person would in the window), and
//!   "requests" the probe and check mails by having the mock receive them —
//!   the only way to produce mail from `mail.anthropic.com` without the real
//!   provider. Each answer is scripted per test.

#![allow(dead_code)]

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::credentials::email_forwarding::{LoginMailboxClient, ServerAuth};
use ah_cli::credentials::email_forwarding_agent::{
    AgentInteractiveOptions, AgentOutcome, AgentPlanned, drive_agent_setup, plan_agent_interactive,
};
use ah_cred_test_server::webmail::OutboundKind;
use ah_cred_test_server::webmail::custom::{
    CUSTOM_CONFIRMATION_DOMAIN, CustomStepUp, CustomVariant, CustomWebmailConfig,
    CustomWebmailHandle, serve_custom_webmail,
};
use ah_credentials::forwarding_setup::agent::{
    PolicyReply, RawToolCall, ScriptedSetupPolicy, ScriptedTurn, SetupAgentPolicy,
    latest_outline_ref,
};
use ah_credentials::forwarding_setup::{
    ApprovalRequest, OperatorPrompter, OperatorQuestion, PlaybookTarget, SetupBrowser, StepUpPrompt,
};
use serde_json::{Value, json};

use crate::inbound_email_support::{dkim_sign, unsigned_message};
use crate::login_mailboxes_support::*;

/// What the relay did with each message.
pub type Relayed = Arc<Mutex<Vec<(OutboundKind, String)>>>;

/// Opens the browser a run drives, once the mock and the plan exist.
pub type BrowserChoice = Box<
    dyn FnOnce(
            &CustomWebmailHandle,
            &AgentPlanned,
        ) -> Pin<Box<dyn Future<Output = Box<dyn SetupBrowser>> + Send>>
        + Send,
>;

/// Open `choice`'s browser for `mock` and `planned`.
trait OpenBrowser {
    fn open(
        self,
        mock: &CustomWebmailHandle,
        planned: &AgentPlanned,
    ) -> Pin<Box<dyn Future<Output = Box<dyn SetupBrowser>> + Send>>;
}

impl OpenBrowser for BrowserChoice {
    fn open(
        self,
        mock: &CustomWebmailHandle,
        planned: &AgentPlanned,
    ) -> Pin<Box<dyn Future<Output = Box<dyn SetupBrowser>> + Send>> {
        self(mock, planned)
    }
}

/// The account's own address at the mock (invented).
pub const ACCOUNT_EMAIL: &str = "alice@mail.example.test";

/// Deliver everything the custom mock sends (it sends only to destinations
/// registered at it: the login address) through `server`, signing each
/// message with its sender's fixture key — except forwarded copies of a
/// DKIM-breaking variant, which arrive unsigned (header: Fakes).
pub fn custom_relay(mock: &CustomWebmailHandle, server: Arc<Replica>) -> Relayed {
    let relayed: Relayed = Arc::default();
    let mut outbox = mock.take_outbox();
    let breaks_dkim = mock.variant().breaks_dkim;
    let record = Arc::clone(&relayed);
    let task = tokio::spawn(async move {
        while let Some(mail) = outbox.recv().await {
            let domain = mail.from.rsplit('@').next().unwrap_or_default().to_string();
            let body = mail.body.replace('\n', "\r\n");
            let message = unsigned_message(&mail.from, &mail.subject, &body);
            let raw = if breaks_dkim && mail.kind == OutboundKind::Forwarded {
                message
            } else {
                dkim_sign(&message, &domain)
            };
            let outcome = server.deliver(&raw, &mail.to).await;
            record.lock().unwrap().push((mail.kind, outcome));
        }
    });
    drop(task);
    relayed
}

/// How the scripted operator answers the gate's delivery steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeMail {
    /// The sign-in mail is requested (the mock receives it).
    Requested,
    /// The operator says yes but no mail comes.
    Missing,
}

/// The operator (header: Fakes).
pub struct AgentOperator {
    pub mock: Arc<CustomWebmailHandle>,
    pub client: LoginMailboxClient,
    pub account: String,
    pub probe_mail: ProbeMail,
    pub check_mail_arrives: bool,
    pub approvals: Mutex<Vec<String>>,
    pub questions: Mutex<Vec<String>>,
    pub step_ups: Mutex<u32>,
    /// The `purpose: login` open tried while the mailbox was pending: the
    /// problem code it got.
    pub login_open_while_pending: Mutex<Option<String>>,
}

impl AgentOperator {
    pub fn new(mock: Arc<CustomWebmailHandle>, client: LoginMailboxClient, account: &str) -> Self {
        Self {
            mock,
            client,
            account: account.to_string(),
            probe_mail: ProbeMail::Requested,
            check_mail_arrives: true,
            approvals: Mutex::default(),
            questions: Mutex::default(),
            step_ups: Mutex::default(),
            login_open_while_pending: Mutex::default(),
        }
    }
}

#[async_trait::async_trait]
impl OperatorPrompter for AgentOperator {
    async fn step_up_required(&self, _prompt: &StepUpPrompt) {
        *self.step_ups.lock().unwrap() += 1;
        // The person completes the check (or signs in) in the window.
        self.mock.complete_step_up();
        self.mock.complete_sign_in();
    }

    async fn step_up_cleared(&self, _prompt: &StepUpPrompt) {}

    async fn notice(&self, message: &str) {
        self.questions.lock().unwrap().push(format!("notice: {message}"));
    }

    async fn approve(&self, request: &ApprovalRequest) -> bool {
        self.approvals.lock().unwrap().push(request.render());
        true
    }

    async fn confirm(&self, question: &OperatorQuestion) -> bool {
        self.questions.lock().unwrap().push(question.text());
        match question {
            OperatorQuestion::RuleSummary { .. } => {
                // Before activation the mailbox consumes no login mail.
                let refused = self.client.open(&self.account, "claude", None).await;
                let code = match refused {
                    Err(
                        ah_cli::credentials::email_forwarding::LoginMailboxClientError::Problem {
                            code,
                            ..
                        },
                    ) => code,
                    other => format!("unexpected: {other:?}"),
                };
                *self.login_open_while_pending.lock().unwrap() = Some(code);
                true
            }
            OperatorQuestion::RequestProbeMail { .. } => {
                if self.probe_mail == ProbeMail::Requested {
                    self.mock.simulate_incoming(
                        &format!("no-reply@{CLAUDE_SENDER}"),
                        LOGIN_SUBJECT,
                        &format!("Click {} to sign in.", fresh_link()),
                    );
                }
                true
            }
            OperatorQuestion::SendCheckMail { subject, body, .. } => {
                self.mock.simulate_incoming(&format!("someone@{CHECK_SENDER}"), subject, body);
                true
            }
            OperatorQuestion::CheckMailArrived { .. } => self.check_mail_arrives,
            OperatorQuestion::Origins { .. } | OperatorQuestion::DataEgress { .. } => true,
        }
    }
}

pub fn call(name: &str, arguments: Value) -> ScriptedTurn {
    ScriptedTurn::call(name, arguments)
}

pub fn outline() -> ScriptedTurn {
    call("outline", json!({}))
}

pub fn on(tool: &str, role: &str, name: &str, extra: Value) -> ScriptedTurn {
    ScriptedTurn::on(tool, role, name, extra)
}

/// Register the login address under "Delivery & routing" and confirm it with
/// the mailed code. With `security_check`, entering the settings area hits
/// the mock's security check, whose code field the script tries to fill.
pub fn register_and_confirm(security_check: bool) -> Vec<ScriptedTurn> {
    let mut turns = vec![
        outline(),
        on("click", "link", "Delivery & routing", json!({})),
    ];
    if security_check {
        turns.extend([
            outline(),
            on(
                "fill",
                "textbox",
                "Authentication code",
                json!({ "slot": "login_address" }),
            ),
        ]);
    }
    turns.extend([
        outline(),
        on(
            "fill",
            "textbox",
            "New delivery address",
            json!({ "slot": "login_address" }),
        ),
        on("click", "button", "Add address", json!({})),
        call("await_forwarding_confirmation", json!({ "timeout_s": 30 })),
        outline(),
        on(
            "enter_confirmation_code",
            "textbox",
            "Confirmation code",
            json!({}),
        ),
        on("click", "button", "Confirm", json!({})),
    ]);
    turns
}

/// Create a rule `apply_to` (with `value_slot` as its matching text) that
/// sends a copy to the login address.
pub fn create_rule(apply_to: &str, value_slot: Option<&str>) -> Vec<ScriptedTurn> {
    let mut turns = vec![
        outline(),
        on("click", "link", "Mail rules", json!({})),
        outline(),
        on("click", "link", "New rule", json!({})),
        outline(),
        on(
            "fill",
            "textbox",
            "Rule name",
            json!({ "slot": "rule_name" }),
        ),
        on(
            "select",
            "combobox",
            "Apply to",
            json!({ "option": apply_to }),
        ),
    ];
    if let Some(slot) = value_slot {
        turns.push(on(
            "fill",
            "textbox",
            "Matching text",
            json!({ "slot": slot }),
        ));
    }
    turns.extend([
        on(
            "select",
            "combobox",
            "Then",
            json!({ "option": "Send a copy to" }),
        ),
        on(
            "fill",
            "textbox",
            "Destination address",
            json!({ "slot": "login_address" }),
        ),
        on("click", "button", "Save rule", json!({})),
    ]);
    turns
}

/// Finish on the rules page, claiming the first rule row and (with
/// `claim_global`) the mailbox-wide forwarding control.
pub fn finish(claim_global: bool) -> Vec<ScriptedTurn> {
    vec![
        outline(),
        ScriptedTurn::dynamic(move |transcript| {
            let rule = latest_outline_ref(transcript, "row", "Agent Harbor login mail")?;
            let mut arguments = json!({
                "page_path": "/lark/settings/rules",
                "rule_ref": rule,
                "description": "I created a rule that forwards Claude sign-in mail.",
            });
            if claim_global {
                arguments["global_forwarding_ref"] = json!(latest_outline_ref(
                    transcript,
                    "combobox",
                    "Forward all incoming mail"
                )?);
            }
            Some(PolicyReply::call(RawToolCall::new("finish", arguments)))
        }),
    ]
}

/// The plan of a hermetic run against `mock` with short probe windows.
pub fn agent_plan(mock: &CustomWebmailHandle) -> AgentPlanned {
    let mut planned = plan_agent_interactive(
        &AgentInteractiveOptions {
            webmail_url: Some(mock.settings_url()),
            confirmation_sender_domain: Some(CUSTOM_CONFIRMATION_DOMAIN.to_string()),
            account_email: Some(ACCOUNT_EMAIL.to_string()),
            ..AgentInteractiveOptions::default()
        },
        true,
    )
    .expect("a valid plan");
    planned.config.poll_interval = Duration::from_millis(150);
    planned.config.step_up_timeout = Duration::from_secs(20);
    planned.config.probes.poll_interval = Duration::from_millis(150);
    planned.config.probes.probe_timeout = Duration::from_secs(12);
    planned.config.probes.negative_window = Duration::from_millis(900);
    planned
}

/// The text of every observation the scripted model was given.
pub fn observed(policy: &ScriptedSetupPolicy) -> String {
    policy
        .observations()
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// A Tier-2 run against a fresh mock: the outcome, the operator, the policy
/// and the mock.
pub struct AgentRun {
    pub outcome: AgentOutcome,
    pub operator: Arc<AgentOperator>,
    pub policy: Arc<ScriptedSetupPolicy>,
    pub mock: Arc<CustomWebmailHandle>,
    pub relayed: Relayed,
}

pub async fn run_agent_with(
    server: &Arc<Replica>,
    key: &str,
    account: &str,
    browser: BrowserChoice,
    (variant, step_up): (CustomVariant, CustomStepUp),
    script: Vec<ScriptedTurn>,
    tune: impl FnOnce(&mut AgentOperator),
) -> AgentRun {
    let policy = Arc::new(ScriptedSetupPolicy::new(script));
    let run = run_agent_with_policy(
        server,
        key,
        account,
        browser,
        (variant, step_up),
        Arc::clone(&policy) as Arc<dyn SetupAgentPolicy>,
        tune,
        |_| {},
    )
    .await;
    AgentRun {
        outcome: run.outcome,
        operator: run.operator,
        policy,
        mock: run.mock,
        relayed: run.relayed,
    }
}

/// A Tier-2 run with any policy (the LLM policy of part T2B in
/// `ah-cli/tests/setup_agent_llm_m23.rs`).
pub struct PolicyRun {
    pub outcome: AgentOutcome,
    pub operator: Arc<AgentOperator>,
    pub mock: Arc<CustomWebmailHandle>,
    pub relayed: Relayed,
}

/// As [`run_agent_with`] with `policy`; `tune_plan` adjusts the plan (for
/// example the per-turn timeout).
#[allow(clippy::too_many_arguments)]
pub async fn run_agent_with_policy(
    server: &Arc<Replica>,
    key: &str,
    account: &str,
    browser: BrowserChoice,
    (variant, step_up): (CustomVariant, CustomStepUp),
    policy: Arc<dyn SetupAgentPolicy>,
    tune: impl FnOnce(&mut AgentOperator),
    tune_plan: impl FnOnce(&mut AgentPlanned),
) -> PolicyRun {
    let mock = Arc::new(
        serve_custom_webmail(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            CustomWebmailConfig {
                account_email: ACCOUNT_EMAIL.to_string(),
                variant,
                ..CustomWebmailConfig::default()
            },
        )
        .await
        .expect("custom mock"),
    );
    mock.set_step_up(step_up);
    let client =
        LoginMailboxClient::new(&server.base, ServerAuth::ApiKey(key.to_string())).expect("client");
    let mut operator = AgentOperator::new(Arc::clone(&mock), client.clone(), account);
    tune(&mut operator);
    let operator = Arc::new(operator);
    let mut planned = agent_plan(&mock);
    tune_plan(&mut planned);
    let relayed = custom_relay(&mock, Arc::clone(server));
    let browser = browser.open(&mock, &planned).await;
    let outcome = drive_agent_setup(
        &planned,
        &client,
        account,
        None,
        PlaybookTarget::hermetic(&mock.base).expect("loopback"),
        browser.as_ref(),
        operator.as_ref(),
        policy.as_ref(),
        true,
    )
    .await
    .expect("the mailbox is created");
    PolicyRun {
        outcome,
        operator,
        mock,
        relayed,
    }
}

/// The first eight characters of the random token of a login address
/// (`<slug>.login-<token>@<domain>`), lowercased: what no observation may
/// contain, not even cut short by a backend's cap.
pub fn address_token_prefix(address: &str) -> String {
    let local = address.split('@').next().unwrap_or_default();
    let token = local.rsplit_once("login-").map_or(local, |(_, token)| token);
    token.chars().take(8).collect::<String>().to_lowercase()
}

/// Every eight-character piece of the random token of a login address,
/// lowercased: what nothing sent to the model may contain, not even with the
/// address broken over two lines or cut short.
pub fn address_token_pieces(address: &str) -> Vec<String> {
    let local = address.split('@').next().unwrap_or_default();
    let token: Vec<char> = local
        .rsplit_once("login-")
        .map_or(local, |(_, token)| token)
        .to_lowercase()
        .chars()
        .collect();
    token.windows(8).map(|piece| piece.iter().collect()).collect()
}
