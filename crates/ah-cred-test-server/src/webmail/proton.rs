// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hermetic mock of Proton Mail's "Forward and auto-reply" settings for
//! the M23 part C Proton playbook (`specs/Email-Login-Link-Forwarding.md`
//! § 4, "Proton Mail playbook (part C)").
//!
//! # What it models
//!
//! * **Forward emails**: a "Forward emails" region. On a paid plan
//!   ([`ProtonConfig::paid`]) it lists the forwarding rules (a header row,
//!   then `<from> <to> <status>` and a "More actions for <to>" button whose
//!   menu offers "Edit conditions"), and "Add forwarding rule"; on a free plan
//!   it offers "Upgrade" instead, as Proton forwards on paid plans only.
//! * **The rule editor** (a dialog): "Forward from", "Forward to", "Add
//!   condition", which adds a "Condition <n>" group ("Condition type": "the
//!   subject", "the sender" (unless [`ProtonConfig::sender_condition`] is
//!   off), "the recipient", "the attachments"; "Comparator": "contains", "is
//!   exactly", "begins with", "ends with"; "Keyword"), "Match" ("all" /
//!   "any") once there are two conditions, "Save" and "Cancel". "Add
//!   condition" re-renders the dialog from the submitted form, as Proton's
//!   editor keeps what was typed. "Save" creates the rule ("Pending") and
//!   asks "Send confirmation email", which mails the destination an
//!   invitation (sender `no-reply@proton.me`, a link to
//!   `/proton/forwarding/accept/<token>` whose page has one "Accept
//!   forwarding" form); accepting makes the rule "Active". The edit dialog
//!   of an existing rule shows its conditions.
//! * **Sign-in and step-up**: a signed-out session is sent to
//!   `/account.proton.me/login` ("Sign in"); "Save" can be challenged with
//!   "Enter your password" ([`ProtonStepUp`]), which does not save. Both
//!   reload themselves every second.
//! * **Mail flow** ([`ProtonHandle::simulate_incoming`]): "Active" rules
//!   whose conditions match forward.
//!
//! No page carries a `data-*` attribute. Every account and address is
//! invented; nothing leaves loopback.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use tokio::sync::mpsc;

use super::{OutboundKind, OutboundMail, continue_param, escape, page, refreshing_page, see_other};

/// The sender of Proton's (mock) forwarding invitation.
pub const PROTON_INVITATION_SENDER: &str = "no-reply@proton.me";

const FORWARDING: &str = "/proton/u/0/mail/auto-reply";
const NEW_RULE: &str = "/proton/u/0/mail/auto-reply/forwarding/new";
const SUBMIT_RULE: &str = "/proton/u/0/mail/auto-reply/forwarding/submit";
const SIGN_IN: &str = "/account.proton.me/login";
const REAUTH: &str = "/proton/u/0/reauth";

/// The condition types of the editor (with the sender condition).
pub const CONDITION_TYPES: [&str; 4] = [
    "the subject",
    "the sender",
    "the recipient",
    "the attachments",
];
/// The comparators of the editor.
pub const COMPARATORS: [&str; 4] = ["contains", "is exactly", "begins with", "ends with"];

/// Which action the mock challenges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProtonStepUp {
    /// Never.
    #[default]
    Never,
    /// Saving a forwarding rule.
    OnSave,
}

/// The mock account.
#[derive(Debug, Clone)]
pub struct ProtonConfig {
    /// The account's own address.
    pub account_email: String,
    /// Whether the plan is paid (forwarding is offered).
    pub paid: bool,
    /// Whether the condition editor offers "the sender".
    pub sender_condition: bool,
}

impl Default for ProtonConfig {
    fn default() -> Self {
        Self {
            account_email: "owner@proton.example".to_string(),
            paid: true,
            sender_condition: true,
        }
    }
}

/// A rule's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtonRuleStatus {
    /// Accepted and forwarding.
    Active,
    /// Waiting for the destination.
    Pending,
    /// Paused by the owner.
    Paused,
    /// Declined by the destination.
    Declined,
}

impl ProtonRuleStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Pending => "Pending",
            Self::Paused => "Paused",
            Self::Declined => "Declined",
        }
    }
}

/// One condition of a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtonCondition {
    /// One of [`CONDITION_TYPES`].
    pub kind: String,
    /// One of [`COMPARATORS`].
    pub comparator: String,
    /// The keyword.
    pub keyword: String,
}

impl ProtonCondition {
    /// `<kind> <comparator> <keyword>`.
    pub fn new(kind: &str, comparator: &str, keyword: &str) -> Self {
        Self {
            kind: kind.to_string(),
            comparator: comparator.to_string(),
            keyword: keyword.to_string(),
        }
    }

    fn matches(&self, from: &str, subject: &str) -> bool {
        let haystack = match self.kind.as_str() {
            "the sender" => from,
            "the subject" => subject,
            _ => return false,
        }
        .to_ascii_lowercase();
        let keyword = self.keyword.to_ascii_lowercase();
        match self.comparator.as_str() {
            "contains" => haystack.contains(&keyword),
            "is exactly" => haystack == keyword,
            "begins with" => haystack.starts_with(&keyword),
            "ends with" => haystack.ends_with(&keyword),
            _ => false,
        }
    }
}

/// A mock forwarding rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtonRule {
    /// The destination (lowercased).
    pub to: String,
    /// The conditions (none: everything is forwarded).
    pub conditions: Vec<ProtonCondition>,
    /// Whether any condition suffices.
    pub match_any: bool,
    /// The status.
    pub status: ProtonRuleStatus,
}

impl ProtonRule {
    fn matches(&self, from: &str, subject: &str) -> bool {
        if self.conditions.is_empty() {
            return true;
        }
        let mut hits = self.conditions.iter().map(|c| c.matches(from, subject));
        if self.match_any {
            hits.any(|h| h)
        } else {
            hits.all(|h| h)
        }
    }
}

#[derive(Debug, Default)]
struct Mailbox {
    /// The rules, with their invitation tokens.
    rules: Vec<(ProtonRule, String)>,
    invitations: u32,
    editor_opened: u32,
    signed_in: bool,
    sign_in_shown: u32,
    step_up: ProtonStepUp,
    step_up_cleared: bool,
    step_up_shown: u32,
}

struct Shared {
    config: ProtonConfig,
    base: String,
    mailbox: Mutex<Mailbox>,
    outbox: mpsc::UnboundedSender<OutboundMail>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Mailbox> {
        self.mailbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn condition_types(&self) -> Vec<&'static str> {
        CONDITION_TYPES
            .into_iter()
            .filter(|t| self.config.sender_condition || *t != "the sender")
            .collect()
    }
}

/// The running mock and its test controls.
pub struct ProtonHandle {
    shared: Arc<Shared>,
    outbox: Mutex<Option<mpsc::UnboundedReceiver<OutboundMail>>>,
    /// The mock's base URL.
    pub base: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ProtonHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ProtonHandle {
    /// The outbox (once).
    pub fn take_outbox(&self) -> mpsc::UnboundedReceiver<OutboundMail> {
        self.outbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("the outbox is taken once")
    }

    /// Sign the browser session out.
    pub fn sign_out(&self) {
        self.shared.lock().signed_in = false;
    }

    /// The person signs in in the window.
    pub fn complete_sign_in(&self) {
        self.shared.lock().signed_in = true;
    }

    /// Script which action is challenged (and reset the challenge).
    pub fn set_step_up(&self, trigger: ProtonStepUp) {
        let mut mailbox = self.shared.lock();
        mailbox.step_up = trigger;
        mailbox.step_up_cleared = false;
    }

    /// The person completes the challenge in the window.
    pub fn complete_step_up(&self) {
        self.shared.lock().step_up_cleared = true;
    }

    /// How many times the challenge was served.
    pub fn step_up_pages_served(&self) -> u32 {
        self.shared.lock().step_up_shown
    }

    /// How many times the sign-in page was served.
    pub fn sign_in_pages_served(&self) -> u32 {
        self.shared.lock().sign_in_shown
    }

    /// How many times the rule editor was opened for a new rule.
    pub fn editor_opened(&self) -> u32 {
        self.shared.lock().editor_opened
    }

    /// How many invitations were mailed.
    pub fn invitations_sent(&self) -> u32 {
        self.shared.lock().invitations
    }

    /// Seed a rule.
    pub fn seed_rule(&self, rule: ProtonRule) {
        self.shared.lock().rules.push((rule, super::uuid_like()));
    }

    /// The rules.
    pub fn rules(&self) -> Vec<ProtonRule> {
        self.shared.lock().rules.iter().map(|(r, _)| r.clone()).collect()
    }

    /// A message from `from` arrives: forwarded copies go to the outbox and
    /// their destinations are returned.
    pub fn simulate_incoming(&self, from: &str, subject: &str, body: &str) -> Vec<String> {
        let mut destinations: Vec<String> = Vec::new();
        for (rule, _) in &self.shared.lock().rules {
            if rule.status == ProtonRuleStatus::Active
                && rule.matches(from, subject)
                && !destinations.contains(&rule.to)
            {
                destinations.push(rule.to.clone());
            }
        }
        for to in &destinations {
            let _ = self.shared.outbox.send(OutboundMail {
                kind: OutboundKind::Forwarded,
                to: to.clone(),
                from: from.to_string(),
                subject: subject.to_string(),
                body: body.to_string(),
            });
        }
        destinations
    }
}

/// Start the mock on `addr` (use port 0).
pub async fn serve_proton(addr: SocketAddr, config: ProtonConfig) -> anyhow::Result<ProtonHandle> {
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
    Ok(ProtonHandle {
        shared,
        outbox: Mutex::new(Some(rx)),
        base,
        task,
    })
}

type AppState = Arc<Shared>;

fn router(state: AppState) -> Router {
    Router::new()
        .route(FORWARDING, get(forwarding_page))
        .route(NEW_RULE, get(new_rule))
        .route(SUBMIT_RULE, post(submit_rule))
        .route(
            "/proton/u/0/mail/auto-reply/forwarding/:index/edit",
            get(edit_rule),
        )
        .route(
            "/proton/u/0/mail/auto-reply/forwarding/:index/send",
            post(send_invitation),
        )
        .route(
            "/proton/forwarding/accept/:token",
            get(accept_page).post(accept),
        )
        .route(SIGN_IN, get(sign_in_page))
        .route("/account.proton.me/login/complete", post(complete_sign_in))
        .route(REAUTH, get(reauth_page))
        .route("/proton/u/0/reauth/complete", post(complete_reauth))
        .with_state(state)
}

#[derive(Deserialize)]
struct DoneQuery {
    #[serde(default)]
    done: String,
}

fn local_done(raw: &str) -> &str {
    if raw.starts_with('/') && !raw.starts_with("//") {
        raw
    } else {
        FORWARDING
    }
}

fn require_sign_in(state: &Shared, done: &str) -> Option<Response> {
    if state.lock().signed_in {
        return None;
    }
    Some(see_other(&format!(
        "{SIGN_IN}?done={}",
        continue_param(done)
    )))
}

fn select(name: &str, label: &str, values: &[&str], selected: &str) -> String {
    let options: String = values
        .iter()
        .map(|v| {
            let mark = if *v == selected { " selected" } else { "" };
            format!("<option value=\"{v}\"{mark}>{v}</option>")
        })
        .collect();
    format!("<select name=\"{name}\" aria-label=\"{label}\">{options}</select>")
}

#[derive(Deserialize)]
struct MenuQuery {
    #[serde(default)]
    menu: Option<usize>,
}

async fn forwarding_page(
    State(state): State<AppState>,
    Query(query): Query<MenuQuery>,
) -> Response {
    if let Some(redirect) = require_sign_in(&state, FORWARDING) {
        return redirect;
    }
    let account = escape(&state.config.account_email);
    let body = if state.config.paid {
        let mailbox = state.lock();
        let rows: String = mailbox
            .rules
            .iter()
            .enumerate()
            .map(|(index, (rule, _))| {
                let to = escape(&rule.to);
                let menu = if query.menu == Some(index) {
                    format!(
                        "<div><a role=\"button\" \
                         href=\"/proton/u/0/mail/auto-reply/forwarding/{index}/edit\">Edit \
                         conditions</a></div>"
                    )
                } else {
                    String::new()
                };
                format!(
                    "<tr><td>{account}</td><td>{to}</td><td>{}</td><td>\
                     <a role=\"button\" aria-label=\"More actions for {to}\" \
                     href=\"{FORWARDING}?menu={index}\">&#8943;</a>{menu}</td></tr>",
                    rule.status.label()
                )
            })
            .collect();
        format!(
            "<table><tr><th>Forward from</th><th>Forward to</th><th>Status</th><th>Actions</th></tr>\
             {rows}</table><a role=\"button\" href=\"{NEW_RULE}\">Add forwarding rule</a>"
        )
    } else {
        "<p>Forward your emails to another address with a paid plan.</p>\
         <a href=\"/proton/upgrade\">Upgrade</a>"
            .to_string()
    };
    page(
        "Forward and auto-reply",
        &format!(
            "<section aria-labelledby=\"fwd-heading\"><h2 id=\"fwd-heading\">Forward emails</h2>\
             {body}</section>"
        ),
    )
    .into_response()
}

/// The editor's state, as rendered and as submitted.
#[derive(Debug, Default)]
struct Editor {
    to: String,
    conditions: Vec<ProtonCondition>,
    match_any: bool,
}

impl Editor {
    /// Read the submitted form (`kind<n>`, `cmp<n>`, `kw<n>` for n = 1..).
    fn from_form(fields: &[(String, String)]) -> Self {
        let get = |name: &str| {
            fields
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let mut conditions = Vec::new();
        for n in 1.. {
            if !fields.iter().any(|(k, _)| *k == format!("kind{n}")) {
                break;
            }
            conditions.push(ProtonCondition::new(
                &get(&format!("kind{n}")),
                &get(&format!("cmp{n}")),
                get(&format!("kw{n}")).trim(),
            ));
        }
        Self {
            to: get("to").trim().to_ascii_lowercase(),
            conditions,
            match_any: get("match") == "any",
        }
    }

    fn render(&self, state: &Shared, title: &str, action: &str) -> Response {
        let types = state.condition_types();
        let groups: String = self
            .conditions
            .iter()
            .enumerate()
            .map(|(index, c)| {
                let n = index + 1;
                format!(
                    "<fieldset aria-label=\"Condition {n}\">{} {} \
                     <input type=\"text\" name=\"kw{n}\" aria-label=\"Keyword\" value=\"{}\">\
                     </fieldset>",
                    select(&format!("kind{n}"), "Condition type", &types, &c.kind),
                    select(
                        &format!("cmp{n}"),
                        "Comparator",
                        &COMPARATORS,
                        &c.comparator
                    ),
                    escape(&c.keyword)
                )
            })
            .collect();
        let match_mode = if self.conditions.len() > 1 {
            format!(
                "<div>{}</div>",
                select(
                    "match",
                    "Match",
                    &["all", "any"],
                    if self.match_any { "any" } else { "all" }
                )
            )
        } else {
            String::new()
        };
        let account = escape(&state.config.account_email);
        page(
            "Forward and auto-reply",
            &format!(
                "<div role=\"dialog\" aria-label=\"{title}\"><h2>{title}</h2>\
                 <form method=\"post\" action=\"{action}\">\
                 <div><label for=\"f-from\">Forward from</label> \
                 <select id=\"f-from\" name=\"from\"><option value=\"{account}\">{account}</option></select></div>\
                 <div><label for=\"f-to\">Forward to</label> \
                 <input type=\"email\" id=\"f-to\" name=\"to\" value=\"{}\"></div>\
                 {groups}{match_mode}\
                 <input type=\"submit\" name=\"op\" value=\"Add condition\"> \
                 <input type=\"submit\" name=\"op\" value=\"Save\"> \
                 <a role=\"button\" href=\"{FORWARDING}\">Cancel</a></form></div>",
                escape(&self.to)
            ),
        )
        .into_response()
    }
}

async fn new_rule(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FORWARDING) {
        return redirect;
    }
    if !state.config.paid {
        return (StatusCode::FORBIDDEN, page("Upgrade to forward", "")).into_response();
    }
    state.lock().editor_opened += 1;
    Editor::default().render(&state, "Add forwarding rule", SUBMIT_RULE)
}

async fn edit_rule(State(state): State<AppState>, Path(index): Path<usize>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FORWARDING) {
        return redirect;
    }
    let Some(rule) = state.lock().rules.get(index).map(|(r, _)| r.clone()) else {
        return (StatusCode::NOT_FOUND, page("No such rule", "")).into_response();
    };
    // Editing an existing rule is not needed by any test: its form saves
    // nowhere, and the playbook only reads it and cancels.
    Editor {
        to: rule.to,
        conditions: rule.conditions,
        match_any: rule.match_any,
    }
    .render(&state, "Edit conditions", FORWARDING)
}

async fn submit_rule(
    State(state): State<AppState>,
    Form(fields): Form<Vec<(String, String)>>,
) -> Response {
    if let Some(redirect) = require_sign_in(&state, FORWARDING) {
        return redirect;
    }
    let op = fields.iter().find(|(k, _)| k == "op").map(|(_, v)| v.as_str()).unwrap_or("");
    let mut editor = Editor::from_form(&fields);
    let bad = |what: &str| (StatusCode::BAD_REQUEST, page(what, "")).into_response();
    let types = state.condition_types();
    for condition in &editor.conditions {
        if !types.contains(&condition.kind.as_str())
            || !COMPARATORS.contains(&condition.comparator.as_str())
        {
            return bad("Choose a condition");
        }
    }
    match op {
        "Add condition" => {
            editor.conditions.push(ProtonCondition::new(types[0], COMPARATORS[0], ""));
            editor.render(&state, "Add forwarding rule", SUBMIT_RULE)
        }
        "Save" => {
            {
                let mailbox = state.lock();
                if mailbox.step_up == ProtonStepUp::OnSave && !mailbox.step_up_cleared {
                    // Proton asks for the password first; nothing is saved.
                    return see_other(&format!("{REAUTH}?done={}", continue_param(FORWARDING)));
                }
            }
            if !editor.to.contains('@') {
                return bad("Enter the address to forward to");
            }
            if editor.conditions.iter().any(|c| c.keyword.is_empty()) {
                return bad("Enter a keyword");
            }
            let index = {
                let mut mailbox = state.lock();
                mailbox.rules.push((
                    ProtonRule {
                        to: editor.to.clone(),
                        conditions: editor.conditions,
                        match_any: editor.match_any,
                        status: ProtonRuleStatus::Pending,
                    },
                    super::uuid_like(),
                ));
                mailbox.rules.len() - 1
            };
            page(
                "Forward and auto-reply",
                &format!(
                    "<div role=\"dialog\" aria-label=\"Confirm forwarding\">\
                     <h2>Confirm forwarding</h2>\
                     <p>We'll ask the recipient to accept forwarded emails.</p>\
                     <form method=\"post\" \
                     action=\"/proton/u/0/mail/auto-reply/forwarding/{index}/send\">\
                     <input type=\"submit\" value=\"Send confirmation email\"></form></div>"
                ),
            )
            .into_response()
        }
        _ => bad("Unknown action"),
    }
}

async fn send_invitation(State(state): State<AppState>, Path(index): Path<usize>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FORWARDING) {
        return redirect;
    }
    let (to, token) = {
        let mut mailbox = state.lock();
        let Some((rule, token)) = mailbox.rules.get(index).cloned() else {
            return (StatusCode::NOT_FOUND, page("No such rule", "")).into_response();
        };
        mailbox.invitations += 1;
        (rule.to, token)
    };
    let account = &state.config.account_email;
    let _ = state.outbox.send(OutboundMail {
        kind: OutboundKind::ForwardingConfirmation,
        to: to.clone(),
        from: PROTON_INVITATION_SENDER.to_string(),
        subject: format!("{account} wants to forward emails to you"),
        body: format!(
            "{account} would like to forward emails to {to}.\n\nTo receive them, accept \
             forwarding:\n\n{}/proton/forwarding/accept/{token}\n\nIf you do not want them, \
             ignore this message.\n",
            state.base
        ),
    });
    see_other(FORWARDING)
}

async fn accept_page(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    let known = state.lock().rules.iter().any(|(_, t)| *t == token);
    if !known {
        return (StatusCode::NOT_FOUND, page("Invalid invitation", "")).into_response();
    }
    page(
        "Accept forwarding",
        &format!(
            "<p>{} would like to forward emails to you.</p>\
             <form method=\"post\" action=\"/proton/forwarding/accept/{}\">\
             <input type=\"submit\" value=\"Accept forwarding\"></form>",
            escape(&state.config.account_email),
            escape(&token)
        ),
    )
    .into_response()
}

async fn accept(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    let mut mailbox = state.lock();
    let Some((rule, _)) = mailbox.rules.iter_mut().find(|(_, t)| *t == token) else {
        return (StatusCode::NOT_FOUND, page("Invalid invitation", "")).into_response();
    };
    rule.status = ProtonRuleStatus::Active;
    page(
        "Forwarding accepted",
        "<p>You will receive forwarded emails.</p>",
    )
    .into_response()
}

async fn sign_in_page(State(state): State<AppState>, Query(query): Query<DoneQuery>) -> Response {
    let mut mailbox = state.lock();
    let done = local_done(&query.done);
    if mailbox.signed_in {
        return see_other(done);
    }
    mailbox.sign_in_shown += 1;
    refreshing_page(
        "Sign in",
        &format!(
            "<form method=\"post\" action=\"/account.proton.me/login/complete?done={}\">\
             <label for=\"username\">Email or username</label>\
             <input type=\"text\" id=\"username\" name=\"username\" value=\"\">\
             <input type=\"submit\" value=\"Sign in\"></form>",
            continue_param(done)
        ),
    )
    .into_response()
}

async fn complete_sign_in(
    State(state): State<AppState>,
    Query(query): Query<DoneQuery>,
) -> Response {
    state.lock().signed_in = true;
    see_other(local_done(&query.done))
}

async fn reauth_page(State(state): State<AppState>, Query(query): Query<DoneQuery>) -> Response {
    let mut mailbox = state.lock();
    let done = local_done(&query.done);
    if mailbox.step_up_cleared {
        return see_other(done);
    }
    mailbox.step_up_shown += 1;
    refreshing_page(
        "Enter your password",
        &format!(
            "<form method=\"post\" action=\"/proton/u/0/reauth/complete?done={}\">\
             <label for=\"password\">Password</label>\
             <input type=\"password\" id=\"password\" name=\"password\">\
             <input type=\"submit\" value=\"Authenticate\"></form>",
            continue_param(done)
        ),
    )
    .into_response()
}

async fn complete_reauth(
    State(state): State<AppState>,
    Query(query): Query<DoneQuery>,
) -> Response {
    state.lock().step_up_cleared = true;
    see_other(local_done(&query.done))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_match_like_proton() {
        let rule = ProtonRule {
            to: "a@example.org".into(),
            conditions: vec![
                ProtonCondition::new("the sender", "contains", "@mail.anthropic.com"),
                ProtonCondition::new("the subject", "contains", "code"),
            ],
            match_any: true,
            status: ProtonRuleStatus::Active,
        };
        assert!(rule.matches("friend@example.org", "your code"));
        let all = ProtonRule {
            match_any: false,
            ..rule.clone()
        };
        assert!(!all.matches("friend@example.org", "your code"));
        let everything = ProtonRule {
            conditions: Vec::new(),
            ..rule
        };
        assert!(everything.matches("friend@example.org", "hi"));
    }

    #[test]
    fn the_editor_reads_its_numbered_conditions() {
        let fields: Vec<(String, String)> = [
            ("to", "A@Example.org"),
            ("kind1", "the sender"),
            ("cmp1", "contains"),
            ("kw1", "@x.example"),
            ("kind2", "the subject"),
            ("cmp2", "contains"),
            ("kw2", "y"),
            ("match", "any"),
            ("op", "Save"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let editor = Editor::from_form(&fields);
        assert_eq!(editor.to, "a@example.org");
        assert_eq!(editor.conditions.len(), 2);
        assert!(editor.match_any);
    }
}
