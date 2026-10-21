// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hermetic mock of Outlook on the web's rule settings, Microsoft Graph's
//! inbox rules and the Microsoft identity platform's device-code sign-in,
//! for the M23 part B Outlook / Microsoft 365 playbook
//! (`specs/Email-Login-Link-Forwarding.md` § 4, "Outlook / Microsoft 365
//! playbook (part B)").
//!
//! # What it models
//!
//! * **Settings → Mail → Rules** (server-rendered, no JavaScript): a
//!   "Rules" region with "Add new rule" and one row per rule — its name, a
//!   `switch` (checked when the rule is on) and an "Expand rule <name>"
//!   control that shows the rule's "Conditions", "Actions" and "Exceptions"
//!   lists (one rule expanded at a time, `?expand=<id>`). "Add new rule"
//!   opens the editor: "Name your rule", "Select a condition" and its
//!   "Condition value", "Select an action" and its "Action value", "Stop
//!   processing more rules", "Save". Outlook on the web adds each condition
//!   value and each recipient with Enter; without JavaScript the mock models
//!   that with the form's implicit submission (Enter in a picker posts the
//!   form through its hidden first "add" button, and the editor comes back
//!   with the value listed under "Condition values" or "Action values").
//!   Text typed and not added with Enter is not a value, as in Outlook.
//! * **Settings → Mail → Forwarding**: the "Enable forwarding" switch and
//!   "Forward my email to". On Outlook.com opening it is a step-up
//!   ([`OutlookStepUp::OnForwardingPage`]), as Microsoft re-verifies the owner.
//! * **Sign-in and step-up**: a signed-out session is sent to a "Sign in"
//!   page (`/login.srf` for a personal account, `/login.microsoftonline.com/
//!   common/login` for a work account); the identity verification is at
//!   `/proofs/Verify` ("Verify your identity"). Both reload themselves every
//!   second and clear when the stand-in for the person completes them.
//! * **Graph** `GET` / `POST /v1.0/me/mailFolders/inbox/messageRules`, with
//!   bearer tokens (the token-file token of [`OutlookConfig`], or one the
//!   device-code flow issued) whose scopes must include
//!   `MailboxSettings.ReadWrite` (`403 ErrorAccessDenied` otherwise), and
//!   `senderContains` returned upper-cased, as Microsoft's example shows.
//! * **Device-code sign-in** (RFC 8628) at
//!   `/{consumers|organizations}/oauth2/v2.0/devicecode` and `…/token`,
//!   answering polls from a script ([`DevicePoll`]) and recording the scopes
//!   requested and the time of every poll.
//! * **Mail flow** ([`OutlookHandle::simulate_incoming`]): enabled rules in
//!   sequence order; a redirect keeps the original sender, a forward re-sends
//!   as the owner; a tenant that blocks external forwarding
//!   ([`OutlookHandle::set_external_forwarding_blocked`]) relays nothing
//!   external and bounces `5.7.520` to the owner instead.
//!
//! No page carries a `data-*` attribute. Every account, address and token is
//! invented; nothing leaves loopback.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::{
    Form, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{OutboundKind, OutboundMail, continue_param, escape, page, refreshing_page, see_other};

/// The scope a Graph token needs for inbox rules.
pub const MAILBOX_SETTINGS_READWRITE: &str =
    "https://graph.microsoft.com/MailboxSettings.ReadWrite";
/// The bounce text of a tenant that blocks external forwarding.
pub const EXTERNAL_FORWARDING_BOUNCE: &str = "5.7.520 Access denied, Your organization does not \
     allow external forwarding. Please contact your administrator for further assistance. \
     AS(7555)";

const RULES: &str = "/owa/mail/options/mail/rules";
const FORWARDING: &str = "/owa/mail/options/mail/forwarding";

/// Which kind of Microsoft account the mock mailbox is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockMicrosoftAccount {
    /// Outlook.com (`consumers`).
    Personal,
    /// Microsoft 365 (`organizations`).
    Work,
}

/// The mock mailbox's identity and credentials.
#[derive(Debug, Clone)]
pub struct OutlookConfig {
    /// The account's own address.
    pub account_email: String,
    /// Personal or work.
    pub account: MockMicrosoftAccount,
    /// A Graph token the operator obtained elsewhere (`--graph-access-token-file`).
    pub graph_token: String,
    /// The scopes that token was granted.
    pub graph_token_scopes: Vec<String>,
    /// The application (client) id the device-code endpoints accept.
    pub client_id: String,
}

impl Default for OutlookConfig {
    fn default() -> Self {
        Self {
            account_email: "owner@outlook.example".to_string(),
            account: MockMicrosoftAccount::Personal,
            graph_token: "graph-token-fixture".to_string(),
            graph_token_scopes: vec![MAILBOX_SETTINGS_READWRITE.to_string()],
            client_id: "00000000-0000-4000-8000-00000000c1d0".to_string(),
        }
    }
}

/// Which action the mock answers with an identity verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutlookStepUp {
    /// Never.
    #[default]
    Never,
    /// Opening the Forwarding page (Outlook.com does this).
    OnForwardingPage,
    /// Saving a new rule.
    OnSaveRule,
}

/// How a rule sends mail to its recipients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockRuleAction {
    /// "Redirect to" / `redirectTo`.
    Redirect,
    /// "Forward to" / `forwardTo`.
    Forward,
    /// "Forward as attachment to" / `forwardAsAttachmentTo`.
    ForwardAsAttachment,
}

impl MockRuleAction {
    fn label(self) -> &'static str {
        match self {
            Self::Redirect => "Redirect to",
            Self::Forward => "Forward to",
            Self::ForwardAsAttachment => "Forward as attachment to",
        }
    }

    fn graph_key(self) -> &'static str {
        match self {
            Self::Redirect => "redirectTo",
            Self::Forward => "forwardTo",
            Self::ForwardAsAttachment => "forwardAsAttachmentTo",
        }
    }
}

/// An inbox rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockRule {
    /// The id.
    pub id: String,
    /// The name.
    pub name: String,
    /// Whether it is on.
    pub enabled: bool,
    /// Its place in the list.
    pub sequence: i64,
    /// `senderContains`, as entered.
    pub sender_contains: Vec<String>,
    /// `fromAddresses`.
    pub from_addresses: Vec<String>,
    /// `subjectContains`.
    pub subject_contains: Vec<String>,
    /// The action, if the rule forwards.
    pub action: Option<MockRuleAction>,
    /// Its recipients.
    pub to: Vec<String>,
    /// "Stop processing more rules".
    pub stop_processing: bool,
    /// Extra action lines the rules page shows verbatim (how a test makes
    /// the page drift from what the playbook understands).
    pub raw_actions: Vec<String>,
}

impl MockRule {
    /// A rule named `name` that sends mail whose sender address includes any
    /// of `sender_contains` to `to` with `action`.
    pub fn new(name: &str, sender_contains: &[&str], action: MockRuleAction, to: &str) -> Self {
        Self {
            id: String::new(),
            name: name.to_string(),
            enabled: true,
            sequence: 0,
            sender_contains: sender_contains.iter().map(|s| s.to_string()).collect(),
            from_addresses: Vec::new(),
            subject_contains: Vec::new(),
            action: Some(action),
            to: vec![to.to_ascii_lowercase()],
            stop_processing: false,
            raw_actions: Vec::new(),
        }
    }

    fn graph_json(&self) -> Value {
        let mut conditions = json!({});
        if !self.sender_contains.is_empty() {
            // Graph returns senderContains upper-cased (its documented example).
            conditions["senderContains"] = json!(
                self.sender_contains.iter().map(|s| s.to_ascii_uppercase()).collect::<Vec<_>>()
            );
        }
        if !self.from_addresses.is_empty() {
            conditions["fromAddresses"] = json!(
                self.from_addresses
                    .iter()
                    .map(|a| json!({ "emailAddress": { "address": a } }))
                    .collect::<Vec<_>>()
            );
        }
        if !self.subject_contains.is_empty() {
            conditions["subjectContains"] = json!(self.subject_contains);
        }
        let mut actions = json!({ "stopProcessingRules": self.stop_processing });
        if let Some(action) = self.action {
            actions[action.graph_key()] = json!(
                self.to
                    .iter()
                    .map(|a| json!({ "emailAddress": { "address": a } }))
                    .collect::<Vec<_>>()
            );
        }
        json!({
            "id": self.id,
            "displayName": self.name,
            "sequence": self.sequence,
            "isEnabled": self.enabled,
            "conditions": conditions,
            "actions": actions,
        })
    }

    fn matches(&self, from: &str, subject: &str) -> bool {
        let from = from.to_ascii_lowercase();
        (self.sender_contains.is_empty()
            || self.sender_contains.iter().any(|s| from.contains(&s.to_ascii_lowercase())))
            && (self.from_addresses.is_empty()
                || self.from_addresses.iter().any(|a| a.eq_ignore_ascii_case(&from)))
            && (self.subject_contains.is_empty()
                || self
                    .subject_contains
                    .iter()
                    .any(|s| subject.to_ascii_lowercase().contains(&s.to_ascii_lowercase())))
    }
}

/// What the token endpoint answers to one device-code poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevicePoll {
    /// `authorization_pending`.
    Pending,
    /// `slow_down`.
    SlowDown,
    /// `authorization_declined`.
    Decline,
    /// `expired_token`.
    Expire,
    /// The token.
    Approve,
}

#[derive(Debug, Default)]
struct Mailbox {
    rules: Vec<MockRule>,
    mailbox_forwarding: Option<String>,
    signed_in: bool,
    sign_in_shown: u32,
    step_up: OutlookStepUp,
    step_up_cleared: bool,
    step_up_shown: u32,
    external_forwarding_blocked: bool,
    device_script: Vec<DevicePoll>,
    device_scopes: Vec<String>,
    device_code: Option<(String, String)>,
    poll_times: Vec<Instant>,
    issued: Vec<(String, Vec<String>)>,
    graph_posts: u32,
    next_id: u64,
}

impl Mailbox {
    fn id(&mut self) -> String {
        self.next_id += 1;
        format!("rule-fixture-{}", self.next_id)
    }

    fn push_rule(&mut self, mut rule: MockRule) -> MockRule {
        if rule.id.is_empty() {
            rule.id = self.id();
        }
        if rule.sequence == 0 {
            rule.sequence = self.rules.iter().map(|r| r.sequence).max().unwrap_or(0) + 1;
        }
        self.rules.push(rule.clone());
        rule
    }

    fn challenge(&mut self, action: OutlookStepUp) -> bool {
        self.step_up == action && !self.step_up_cleared
    }
}

struct Shared {
    config: OutlookConfig,
    base: String,
    mailbox: Mutex<Mailbox>,
    outbox: mpsc::UnboundedSender<OutboundMail>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Mailbox> {
        self.mailbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn account_domain(&self) -> String {
        self.config
            .account_email
            .rsplit('@')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
    }
}

/// The running mock and its test controls.
pub struct OutlookHandle {
    shared: Arc<Shared>,
    outbox: Mutex<Option<mpsc::UnboundedReceiver<OutboundMail>>>,
    /// The mock's base URL (`http://127.0.0.1:<port>`).
    pub base: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for OutlookHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl OutlookHandle {
    /// The outbox (once).
    pub fn take_outbox(&self) -> mpsc::UnboundedReceiver<OutboundMail> {
        self.outbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("the outbox is taken once")
    }

    /// Sign the browser session out (a throw-away profile starts so).
    pub fn sign_out(&self) {
        self.shared.lock().signed_in = false;
    }

    /// The person signs in in the window.
    pub fn complete_sign_in(&self) {
        self.shared.lock().signed_in = true;
    }

    /// Script which action is challenged (and reset the challenge).
    pub fn set_step_up(&self, trigger: OutlookStepUp) {
        let mut mailbox = self.shared.lock();
        mailbox.step_up = trigger;
        mailbox.step_up_cleared = false;
    }

    /// The person completes the identity verification in the window.
    pub fn complete_step_up(&self) {
        self.shared.lock().step_up_cleared = true;
    }

    /// How many times the sign-in page was served to a signed-out session.
    pub fn sign_in_pages_served(&self) -> u32 {
        self.shared.lock().sign_in_shown
    }

    /// How many times the identity verification was served.
    pub fn step_up_pages_served(&self) -> u32 {
        self.shared.lock().step_up_shown
    }

    /// Seed a rule (its id and sequence are assigned when empty).
    pub fn seed_rule(&self, rule: MockRule) -> MockRule {
        self.shared.lock().push_rule(rule)
    }

    /// The rules, in sequence order.
    pub fn rules(&self) -> Vec<MockRule> {
        let mut rules = self.shared.lock().rules.clone();
        rules.sort_by_key(|r| r.sequence);
        rules
    }

    /// Turn mailbox forwarding on (to `to`) or off.
    pub fn set_mailbox_forwarding(&self, to: Option<&str>) {
        self.shared.lock().mailbox_forwarding = to.map(str::to_ascii_lowercase);
    }

    /// The tenant blocks (or allows) automatic external forwarding.
    pub fn set_external_forwarding_blocked(&self, blocked: bool) {
        self.shared.lock().external_forwarding_blocked = blocked;
    }

    /// Script the token endpoint's answers to the next device-code polls
    /// (after the script, polls are approved).
    pub fn script_device_polls(&self, polls: &[DevicePoll]) {
        self.shared.lock().device_script = polls.to_vec();
    }

    /// The scopes each device-code request asked for.
    pub fn device_code_scopes(&self) -> Vec<String> {
        self.shared.lock().device_scopes.clone()
    }

    /// When each token poll arrived.
    pub fn token_poll_times(&self) -> Vec<Instant> {
        self.shared.lock().poll_times.clone()
    }

    /// How many rules were created through Graph.
    pub fn graph_rule_posts(&self) -> u32 {
        self.shared.lock().graph_posts
    }

    /// A message from `from` arrives: the rules (and mailbox forwarding)
    /// act on it, every resulting message goes to the outbox, and the
    /// destinations it was relayed to are returned.
    pub fn simulate_incoming(&self, from: &str, subject: &str, body: &str) -> Vec<String> {
        let owner = self.shared.config.account_email.clone();
        let own_domain = self.shared.account_domain();
        let mut messages = Vec::new();
        let mut relayed = Vec::new();
        {
            let mailbox = self.shared.lock();
            let mut rules = mailbox.rules.clone();
            rules.sort_by_key(|r| r.sequence);
            let mut sends: Vec<(MockRuleAction, String)> = Vec::new();
            for rule in rules.iter().filter(|r| r.enabled && r.matches(from, subject)) {
                if let Some(action) = rule.action {
                    sends.extend(rule.to.iter().map(|to| (action, to.clone())));
                }
                if rule.stop_processing {
                    break;
                }
            }
            if let Some(to) = &mailbox.mailbox_forwarding {
                sends.push((MockRuleAction::Forward, to.clone()));
            }
            for (action, to) in sends {
                let external = !to.ends_with(&format!("@{own_domain}"));
                if external && mailbox.external_forwarding_blocked {
                    messages.push(OutboundMail {
                        kind: OutboundKind::Bounce,
                        to: owner.clone(),
                        from: format!("postmaster@{own_domain}"),
                        subject: format!("Undeliverable: {subject}"),
                        body: format!(
                            "Delivery has failed to {to}.\n\n{EXTERNAL_FORWARDING_BOUNCE}\n"
                        ),
                    });
                    continue;
                }
                let (sender, subject) = match action {
                    MockRuleAction::Redirect => (from.to_string(), subject.to_string()),
                    _ => (owner.clone(), format!("FW: {subject}")),
                };
                relayed.push(to.clone());
                messages.push(OutboundMail {
                    kind: OutboundKind::Forwarded,
                    to,
                    from: sender,
                    subject,
                    body: body.to_string(),
                });
            }
        }
        for message in messages {
            let _ = self.shared.outbox.send(message);
        }
        relayed
    }
}

/// Start the mock on `addr` (use port 0).
pub async fn serve_outlook(
    addr: SocketAddr,
    config: OutlookConfig,
) -> anyhow::Result<OutlookHandle> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let base = format!("http://{}", listener.local_addr()?);
    let (tx, rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        config,
        base: base.clone(),
        mailbox: Mutex::new(Mailbox {
            signed_in: true,
            ..Mailbox::default()
        }),
        outbox: tx,
    });
    let router = router(Arc::clone(&shared));
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(OutlookHandle {
        shared,
        outbox: Mutex::new(Some(rx)),
        base,
        task,
    })
}

type AppState = Arc<Shared>;

fn router(state: AppState) -> Router {
    Router::new()
        .route(RULES, get(rules_page))
        .route("/owa/mail/options/mail/rules/new", get(new_rule))
        .route("/owa/mail/options/mail/rules/save", post(save_rule))
        .route(FORWARDING, get(forwarding_page))
        .route("/login.srf", get(sign_in_page))
        .route("/login.srf/complete", post(complete_sign_in))
        .route("/login.microsoftonline.com/common/login", get(sign_in_page))
        .route(
            "/login.microsoftonline.com/common/login/complete",
            post(complete_sign_in),
        )
        .route("/proofs/Verify", get(identity_page))
        .route("/proofs/Verify/complete", post(complete_identity))
        .route(
            "/v1.0/me/mailFolders/inbox/messageRules",
            get(graph_list).post(graph_create),
        )
        .route("/:tenant/oauth2/v2.0/devicecode", post(device_code))
        .route("/:tenant/oauth2/v2.0/token", post(token))
        .route("/devicelogin", get(device_login_page))
        .with_state(state)
}

#[derive(Deserialize)]
struct ContinueQuery {
    #[serde(default, rename = "continue")]
    continue_to: String,
}

fn local_continue(raw: &str) -> &str {
    if raw.starts_with('/') && !raw.starts_with("//") {
        raw
    } else {
        RULES
    }
}

fn sign_in_path(state: &Shared) -> &'static str {
    match state.config.account {
        MockMicrosoftAccount::Personal => "/login.srf",
        MockMicrosoftAccount::Work => "/login.microsoftonline.com/common/login",
    }
}

fn require_sign_in(state: &Shared, continue_to: &str) -> Option<Response> {
    if state.lock().signed_in {
        return None;
    }
    Some(see_other(&format!(
        "{}?continue={}",
        sign_in_path(state),
        continue_param(continue_to)
    )))
}

fn identity_redirect(continue_to: &str) -> Response {
    see_other(&format!(
        "/proofs/Verify?continue={}",
        continue_param(continue_to)
    ))
}

/// The Settings dialog of Outlook on the web around `body`.
fn settings_page(body: &str) -> Response {
    page(
        "Settings",
        &format!(
            "<div role=\"dialog\" aria-label=\"Settings\">\
             <nav aria-label=\"Mail settings\"><a href=\"{RULES}\">Rules</a> \
             <a href=\"{FORWARDING}\">Forwarding</a></nav>{body}</div>"
        ),
    )
    .into_response()
}

#[derive(Deserialize)]
struct ExpandQuery {
    #[serde(default)]
    expand: String,
}

/// One rule's summary lists, as the expanded row shows them.
fn rule_summary(rule: &MockRule) -> String {
    let mut conditions = Vec::new();
    if !rule.sender_contains.is_empty() {
        conditions.push(format!(
            "Sender address includes {}",
            rule.sender_contains.join(" or ")
        ));
    }
    if !rule.from_addresses.is_empty() {
        conditions.push(format!("From {}", rule.from_addresses.join(" or ")));
    }
    if !rule.subject_contains.is_empty() {
        conditions.push(format!(
            "Subject includes {}",
            rule.subject_contains.join(" or ")
        ));
    }
    let mut actions = Vec::new();
    if let Some(action) = rule.action {
        actions.push(format!("{} {}", action.label(), rule.to.join("; ")));
    }
    actions.extend(rule.raw_actions.iter().cloned());
    if rule.stop_processing {
        actions.push("Stop processing more rules".to_string());
    }
    let list = |label: &str, items: &[String]| {
        if items.is_empty() {
            return String::new();
        }
        let items: String = items.iter().map(|i| format!("<li>{}</li>", escape(i))).collect();
        format!("<ul aria-label=\"{label}\">{items}</ul>")
    };
    format!(
        "<td>{}{}</td>",
        list("Conditions", &conditions),
        list("Actions", &actions)
    )
}

async fn rules_page(State(state): State<AppState>, Query(query): Query<ExpandQuery>) -> Response {
    if let Some(redirect) = require_sign_in(&state, RULES) {
        return redirect;
    }
    let mut rules = state.lock().rules.clone();
    rules.sort_by_key(|r| r.sequence);
    let rows: String = rules
        .iter()
        .map(|rule| {
            let name = escape(&rule.name);
            let checked = if rule.enabled { " checked" } else { "" };
            let summary = if rule.id == query.expand {
                rule_summary(rule)
            } else {
                String::new()
            };
            format!(
                "<tr><td>{name}</td>\
                 <td><input type=\"checkbox\" role=\"switch\" aria-label=\"Turn on {name}\"{checked}></td>\
                 <td><a role=\"button\" aria-label=\"Expand rule {name}\" href=\"{RULES}?expand={}\">v</a></td>\
                 {summary}</tr>",
                escape(&rule.id)
            )
        })
        .collect();
    settings_page(&format!(
        "<section aria-labelledby=\"rules-heading\"><h2 id=\"rules-heading\">Rules</h2>\
         <p>Create rules to tell Outlook how to handle incoming email messages.</p>\
         <a role=\"button\" href=\"/owa/mail/options/mail/rules/new\">Add new rule</a>\
         <table>{rows}</table></section>"
    ))
}

/// The rule editor's state between submissions: what the person typed and
/// chose, and the values each picker has added so far.
#[derive(Default, Deserialize)]
struct RuleForm {
    /// `add` (Enter in a picker: the form's default button) or `save`.
    #[serde(default)]
    op: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    condition: String,
    /// The text typed into "Condition value" and not yet added.
    #[serde(default)]
    condition_value: String,
    /// The values added to the condition, space-separated (a value has no
    /// whitespace in this mock).
    #[serde(default)]
    condition_values: String,
    #[serde(default)]
    action: String,
    /// The text typed into "Action value" and not yet added.
    #[serde(default)]
    action_value: String,
    /// The recipients added to the action, space-separated.
    #[serde(default)]
    action_values: String,
    #[serde(default)]
    stop: String,
}

fn values(raw: &str) -> Vec<String> {
    raw.split_whitespace().map(str::to_string).collect()
}

/// A picker's typed text as the one value Enter adds (`None` when blank).
/// Like Outlook on the web, the picker adds what was typed as one value; it
/// does not split a typed list.
fn typed_value(raw: &str) -> Option<String> {
    let value = raw.trim();
    (!value.is_empty() && !value.contains(char::is_whitespace)).then(|| value.to_string())
}

/// The rule editor for `form`. Outlook on the web adds each condition value
/// and each recipient with Enter and shows it as a chip; without JavaScript
/// the mock models that with the form's implicit submission
/// (<https://html.spec.whatwg.org/#implicit-submission>): its first submit
/// button, hidden, is "add", so Enter in a picker posts the form and the
/// editor comes back with the value added. Text typed and not added with
/// Enter is not a value, as in Outlook: "Save" ignores it.
fn rule_editor(form: &RuleForm) -> Response {
    let options = |placeholder: &str, values: &[&str], chosen: &str| -> String {
        let mut out = format!("<option value=\"\">{placeholder}</option>");
        for value in values {
            let selected = if *value == chosen { " selected" } else { "" };
            out.push_str(&format!(
                "<option value=\"{value}\"{selected}>{value}</option>"
            ));
        }
        out
    };
    let chips = |label: &str, field: &str, raw: &str| -> String {
        let added = values(raw);
        let items: String = added.iter().map(|v| format!("<li>{}</li>", escape(v))).collect();
        format!(
            "<ul aria-label=\"{label}\">{items}</ul>\
             <input type=\"hidden\" name=\"{field}\" value=\"{}\">",
            escape(&added.join(" "))
        )
    };
    let checked = if form.stop == "1" { " checked" } else { "" };
    settings_page(&format!(
        "<section aria-labelledby=\"new-heading\"><h2 id=\"new-heading\">Add new rule</h2>\
         <form method=\"post\" action=\"/owa/mail/options/mail/rules/save\">\
         <button type=\"submit\" name=\"op\" value=\"add\" hidden>Add</button>\
         <div><label for=\"r-name\">Name your rule</label> <input type=\"text\" id=\"r-name\" name=\"name\" value=\"{}\"></div>\
         <div><label for=\"r-cond\">Select a condition</label> <select id=\"r-cond\" name=\"condition\">{}</select> \
         <label for=\"r-cond-v\">Condition value</label> <input type=\"text\" id=\"r-cond-v\" name=\"condition_value\" value=\"\">{}</div>\
         <div><label for=\"r-act\">Select an action</label> <select id=\"r-act\" name=\"action\">{}</select> \
         <label for=\"r-act-v\">Action value</label> <input type=\"text\" id=\"r-act-v\" name=\"action_value\" value=\"\">{}</div>\
         <div><input type=\"checkbox\" id=\"r-stop\" name=\"stop\" value=\"1\"{checked}> <label for=\"r-stop\">Stop processing more rules</label></div>\
         <button type=\"submit\" name=\"op\" value=\"save\">Save</button> <a href=\"{RULES}\">Discard</a></form></section>",
        escape(&form.name),
        options(
            "Choose a condition",
            &["Sender address includes", "From", "Subject includes"],
            &form.condition,
        ),
        chips(
            "Condition values",
            "condition_values",
            &form.condition_values
        ),
        options(
            "Choose an action",
            &[
                "Move to",
                "Forward to",
                "Forward as attachment to",
                "Redirect to"
            ],
            &form.action,
        ),
        chips("Action values", "action_values", &form.action_values),
    ))
}

async fn new_rule(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, RULES) {
        return redirect;
    }
    rule_editor(&RuleForm::default())
}

async fn save_rule(State(state): State<AppState>, Form(mut form): Form<RuleForm>) -> Response {
    if let Some(redirect) = require_sign_in(&state, RULES) {
        return redirect;
    }
    if form.op != "save" {
        // Enter in a picker: add what it holds, and show the editor again.
        for (typed, added) in [
            (&mut form.condition_value, &mut form.condition_values),
            (&mut form.action_value, &mut form.action_values),
        ] {
            if let Some(value) = typed_value(typed) {
                added.push(' ');
                added.push_str(&value);
            }
            typed.clear();
        }
        return rule_editor(&form);
    }
    let mut mailbox = state.lock();
    if mailbox.challenge(OutlookStepUp::OnSaveRule) {
        return identity_redirect(RULES);
    }
    let condition_values = values(&form.condition_values);
    let to: Vec<String> =
        values(&form.action_values).iter().map(|v| v.to_ascii_lowercase()).collect();
    let action = match form.action.as_str() {
        "Redirect to" => MockRuleAction::Redirect,
        "Forward to" => MockRuleAction::Forward,
        "Forward as attachment to" => MockRuleAction::ForwardAsAttachment,
        _ => {
            return (StatusCode::BAD_REQUEST, page("Choose an action", "")).into_response();
        }
    };
    if form.name.trim().is_empty() || condition_values.is_empty() || to.is_empty() {
        // Text typed without Enter was never added: the rule is incomplete.
        return (StatusCode::BAD_REQUEST, page("Complete the rule", "")).into_response();
    }
    let mut rule = MockRule {
        id: String::new(),
        name: form.name.trim().to_string(),
        enabled: true,
        sequence: 0,
        sender_contains: Vec::new(),
        from_addresses: Vec::new(),
        subject_contains: Vec::new(),
        action: Some(action),
        to,
        stop_processing: form.stop == "1",
        raw_actions: Vec::new(),
    };
    match form.condition.as_str() {
        "Sender address includes" => rule.sender_contains = condition_values,
        "From" => rule.from_addresses = condition_values,
        "Subject includes" => rule.subject_contains = condition_values,
        _ => {
            return (StatusCode::BAD_REQUEST, page("Choose a condition", "")).into_response();
        }
    }
    mailbox.push_rule(rule);
    see_other(RULES)
}

async fn forwarding_page(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FORWARDING) {
        return redirect;
    }
    let mut mailbox = state.lock();
    if mailbox.challenge(OutlookStepUp::OnForwardingPage) {
        return identity_redirect(FORWARDING);
    }
    let (checked, value) = match &mailbox.mailbox_forwarding {
        Some(to) => (" checked", escape(to)),
        None => ("", String::new()),
    };
    drop(mailbox);
    settings_page(&format!(
        "<section aria-labelledby=\"fwd-heading\"><h2 id=\"fwd-heading\">Forwarding</h2>\
         <p>You can forward your email to another account.</p>\
         <div><input type=\"checkbox\" role=\"switch\" id=\"fwd-on\"{checked}> \
         <label for=\"fwd-on\">Enable forwarding</label></div>\
         <div><label for=\"fwd-to\">Forward my email to</label> \
         <input type=\"email\" id=\"fwd-to\" value=\"{value}\"></div>\
         <div><input type=\"checkbox\" id=\"fwd-keep\"> <label for=\"fwd-keep\">Keep a copy of \
         forwarded messages</label></div></section>"
    ))
}

async fn sign_in_page(
    State(state): State<AppState>,
    Query(query): Query<ContinueQuery>,
) -> Response {
    let mut mailbox = state.lock();
    let continue_to = local_continue(&query.continue_to);
    if mailbox.signed_in {
        return see_other(continue_to);
    }
    mailbox.sign_in_shown += 1;
    drop(mailbox);
    refreshing_page(
        "Sign in",
        &format!(
            "<p>to continue to Outlook</p>\
             <form method=\"post\" action=\"{}/complete?continue={}\">\
             <label for=\"login\">Email, phone, or Skype</label>\
             <input type=\"email\" id=\"login\" name=\"login\" value=\"\">\
             <input type=\"submit\" value=\"Next\"></form>",
            sign_in_path(&state),
            continue_param(continue_to)
        ),
    )
    .into_response()
}

async fn complete_sign_in(
    State(state): State<AppState>,
    Query(query): Query<ContinueQuery>,
) -> Response {
    state.lock().signed_in = true;
    see_other(local_continue(&query.continue_to))
}

async fn identity_page(
    State(state): State<AppState>,
    Query(query): Query<ContinueQuery>,
) -> Response {
    let mut mailbox = state.lock();
    let continue_to = local_continue(&query.continue_to);
    if mailbox.step_up_cleared {
        return see_other(continue_to);
    }
    mailbox.step_up_shown += 1;
    refreshing_page(
        "Verify your identity",
        &format!(
            "<p>We'll send a code to your phone.</p>\
             <form method=\"post\" action=\"/proofs/Verify/complete?continue={}\">\
             <input type=\"submit\" value=\"Send code\"></form>",
            continue_param(continue_to)
        ),
    )
    .into_response()
}

async fn complete_identity(
    State(state): State<AppState>,
    Query(query): Query<ContinueQuery>,
) -> Response {
    state.lock().step_up_cleared = true;
    see_other(local_continue(&query.continue_to))
}

// ---------------------------------------------------------------------------
// Microsoft Graph
// ---------------------------------------------------------------------------

fn graph_error(status: StatusCode, code: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": "Access is denied. Check credentials and try again." } })),
    )
        .into_response()
}

/// The scopes of the bearer token, or `None` when the token is unknown.
fn graph_caller(state: &Shared, headers: &HeaderMap) -> Option<Vec<String>> {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))?;
    if token == state.config.graph_token {
        return Some(state.config.graph_token_scopes.clone());
    }
    state
        .lock()
        .issued
        .iter()
        .find(|(issued, _)| issued == token)
        .map(|(_, scopes)| scopes.clone())
}

/// The refusal of a rules request: `401` for an unknown token, `403` for one
/// without `MailboxSettings.ReadWrite`; `None` when it may proceed.
fn graph_refusal(state: &Shared, headers: &HeaderMap) -> Option<Response> {
    match graph_caller(state, headers) {
        None => Some(graph_error(
            StatusCode::UNAUTHORIZED,
            "InvalidAuthenticationToken",
        )),
        Some(scopes) if !may_write(&scopes) => {
            Some(graph_error(StatusCode::FORBIDDEN, "ErrorAccessDenied"))
        }
        Some(_) => None,
    }
}

fn may_write(scopes: &[String]) -> bool {
    scopes.iter().any(|s| s == MAILBOX_SETTINGS_READWRITE)
}

async fn graph_list(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(refusal) = graph_refusal(&state, &headers) {
        return refusal;
    }
    let mut rules = state.lock().rules.clone();
    rules.sort_by_key(|r| r.sequence);
    Json(json!({ "value": rules.iter().map(MockRule::graph_json).collect::<Vec<_>>() }))
        .into_response()
}

async fn graph_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Some(refusal) = graph_refusal(&state, &headers) {
        return refusal;
    }
    let strings = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    };
    let addresses = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v["emailAddress"]["address"].as_str())
                    .map(str::to_ascii_lowercase)
                    .collect()
            })
            .unwrap_or_default()
    };
    let actions = &body["actions"];
    let (action, to) = [
        MockRuleAction::Redirect,
        MockRuleAction::Forward,
        MockRuleAction::ForwardAsAttachment,
    ]
    .into_iter()
    .map(|a| (a, addresses(&actions[a.graph_key()])))
    .find(|(_, to)| !to.is_empty())
    .map_or((None, Vec::new()), |(a, to)| (Some(a), to));
    let Some(name) = body["displayName"].as_str().filter(|n| !n.is_empty()) else {
        return graph_error(StatusCode::BAD_REQUEST, "ErrorInvalidRequest");
    };
    let mut mailbox = state.lock();
    mailbox.graph_posts += 1;
    let rule = mailbox.push_rule(MockRule {
        id: String::new(),
        name: name.to_string(),
        enabled: body["isEnabled"].as_bool().unwrap_or(true),
        sequence: body["sequence"].as_i64().unwrap_or(0),
        sender_contains: strings(&body["conditions"]["senderContains"]),
        from_addresses: addresses(&body["conditions"]["fromAddresses"]),
        subject_contains: strings(&body["conditions"]["subjectContains"]),
        action,
        to,
        stop_processing: actions["stopProcessingRules"].as_bool().unwrap_or(false),
        raw_actions: Vec::new(),
    });
    (StatusCode::CREATED, Json(rule.graph_json())).into_response()
}

// ---------------------------------------------------------------------------
// Device-code sign-in (RFC 8628)
// ---------------------------------------------------------------------------

fn oauth_error(code: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": code, "error_description": format!("AADSTS fixture: {code}") })),
    )
        .into_response()
}

fn tenant_ok(state: &Shared, tenant: &str) -> bool {
    match state.config.account {
        MockMicrosoftAccount::Personal => tenant == "consumers",
        MockMicrosoftAccount::Work => tenant == "organizations",
    }
}

#[derive(Deserialize)]
struct DeviceCodeForm {
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    scope: String,
}

async fn device_code(
    State(state): State<AppState>,
    Path(tenant): Path<String>,
    Form(form): Form<DeviceCodeForm>,
) -> Response {
    if !tenant_ok(&state, &tenant) {
        return oauth_error("invalid_request");
    }
    if form.client_id != state.config.client_id {
        return oauth_error("unauthorized_client");
    }
    let device_code = format!("device-code-fixture-{}", super::uuid_like());
    let mut mailbox = state.lock();
    mailbox.device_scopes.push(form.scope.clone());
    mailbox.device_code = Some((device_code.clone(), form.scope));
    Json(json!({
        "device_code": device_code,
        "user_code": "FIXTURE42",
        "verification_uri": format!("{}/devicelogin", state.base),
        "expires_in": 900,
        "interval": 1,
        "message": "To sign in, use a web browser to open the page and enter the code.",
    }))
    .into_response()
}

#[derive(Deserialize)]
struct TokenForm {
    #[serde(default)]
    grant_type: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    device_code: String,
}

async fn token(
    State(state): State<AppState>,
    Path(tenant): Path<String>,
    Form(form): Form<TokenForm>,
) -> Response {
    if !tenant_ok(&state, &tenant)
        || form.grant_type != "urn:ietf:params:oauth:grant-type:device_code"
    {
        return oauth_error("invalid_request");
    }
    if form.client_id != state.config.client_id {
        return oauth_error("unauthorized_client");
    }
    let mut mailbox = state.lock();
    mailbox.poll_times.push(Instant::now());
    let Some((code, scope)) = mailbox.device_code.clone() else {
        return oauth_error("bad_verification_code");
    };
    if code != form.device_code {
        return oauth_error("bad_verification_code");
    }
    let next = if mailbox.device_script.is_empty() {
        DevicePoll::Approve
    } else {
        mailbox.device_script.remove(0)
    };
    match next {
        DevicePoll::Pending => oauth_error("authorization_pending"),
        DevicePoll::SlowDown => oauth_error("slow_down"),
        DevicePoll::Decline => oauth_error("authorization_declined"),
        DevicePoll::Expire => oauth_error("expired_token"),
        DevicePoll::Approve => {
            let token = format!("graph-issued-{}", super::uuid_like());
            let scopes: Vec<String> = scope.split_whitespace().map(str::to_string).collect();
            mailbox.issued.push((token.clone(), scopes));
            mailbox.device_code = None;
            Json(json!({
                "token_type": "Bearer",
                "scope": scope,
                "expires_in": 3600,
                "access_token": token,
            }))
            .into_response()
        }
    }
}

async fn device_login_page() -> Response {
    page(
        "Enter code",
        "<p>Enter the code displayed on your app or device.</p>",
    )
    .into_response()
}
