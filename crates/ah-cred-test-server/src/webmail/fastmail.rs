// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hermetic mock of Fastmail's Filters & Rules settings for the M23 part C
//! Fastmail playbook (`specs/Email-Login-Link-Forwarding.md` § 4, "Fastmail
//! playbook (part C)").
//!
//! # What it models
//!
//! * **Rules**: a "Rules" region with one row per rule, `<name> If
//!   <conditions> then <actions>` (conditions joined by `and` for "all" and
//!   `or` for "any"; `All messages`; actions joined by `; `), and "Create
//!   rule".
//! * **The rule editor**, in the two stages Fastmail's help documents
//!   (<https://www.fastmail.help/hc/en-us/articles/360058753434-Email-forwarding>:
//!   choose the condition, "Continue", then the action): first one
//!   condition ("Condition": "All messages", "From", "To/Cc/Bcc", "Subject",
//!   "Body", "Anywhere") and "Continue"; then its "Comparison" ("contains",
//!   "is", "begins with", "ends with") and "Condition value", one action
//!   ("Action": "Move to", "Mark read", "Pin", "Notify me", "Send a copy to",
//!   "Delete to trash", "Send to spam"; "Action value"), "Rule name", "Save"
//!   and "Cancel". "Send a copy to" needs an address and is active at once:
//!   Fastmail documents no confirmation of the destination.
//! * **Sign-in and step-up**: a signed-out session is sent to
//!   `/app.fastmail.com/login/` ("Log in"); saving a rule can be challenged
//!   with "Enter your password to continue" ([`FastmailStepUp`]), which does
//!   not save it. Both reload themselves every second.
//! * **Mail flow** ([`FastmailHandle::simulate_incoming`]): every rule whose
//!   conditions match sends a copy to each of its recipients. A value
//!   prefixed with `NOT` excludes.
//!
//! No page carries a `data-*` attribute. Every account and address is
//! invented; nothing leaves loopback.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::{
    Form, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use tokio::sync::mpsc;

use super::{OutboundKind, OutboundMail, continue_param, escape, page, refreshing_page, see_other};

const RULES: &str = "/fastmail/settings/filters";
const NEW_RULE: &str = "/fastmail/settings/filters/new";
const EDIT_RULE: &str = "/fastmail/settings/filters/edit";
const SAVE_RULE: &str = "/fastmail/settings/filters/save";
const SIGN_IN: &str = "/app.fastmail.com/login/";
const REAUTH: &str = "/fastmail/settings/reauth";

/// The condition fields of the editor.
pub const FIELDS: [&str; 6] = [
    "All messages",
    "From",
    "To/Cc/Bcc",
    "Subject",
    "Body",
    "Anywhere",
];
/// The comparisons of the editor.
pub const COMPARISONS: [&str; 4] = ["contains", "is", "begins with", "ends with"];
/// The actions of the editor.
pub const ACTIONS: [&str; 7] = [
    "Move to",
    "Mark read",
    "Pin",
    "Notify me",
    "Send a copy to",
    "Delete to trash",
    "Send to spam",
];

/// Which action the mock challenges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FastmailStepUp {
    /// Never.
    #[default]
    Never,
    /// Saving a rule.
    OnSaveRule,
}

/// One condition of a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastmailCondition {
    /// One of [`FIELDS`].
    pub field: String,
    /// One of [`COMPARISONS`] (empty for "All messages").
    pub comparison: String,
    /// The value (empty for "All messages").
    pub value: String,
}

impl FastmailCondition {
    /// `<field> <comparison> <value>`.
    pub fn new(field: &str, comparison: &str, value: &str) -> Self {
        Self {
            field: field.to_string(),
            comparison: comparison.to_string(),
            value: value.to_string(),
        }
    }

    /// "All messages".
    pub fn all_messages() -> Self {
        Self::new("All messages", "", "")
    }

    fn text(&self) -> String {
        if self.field == "All messages" {
            self.field.clone()
        } else {
            format!("{} {} {}", self.field, self.comparison, self.value)
        }
    }

    fn matches(&self, from: &str, subject: &str, body: &str) -> bool {
        let haystack = match self.field.as_str() {
            "All messages" => return true,
            "From" => from,
            "Subject" => subject,
            "Body" => body,
            "Anywhere" => return [from, subject, body].iter().any(|h| self.compare(h)),
            _ => return false,
        };
        self.compare(haystack)
    }

    fn compare(&self, haystack: &str) -> bool {
        let haystack = haystack.to_ascii_lowercase();
        let (negated, value) = match self.value.strip_prefix("NOT ") {
            Some(rest) => (true, rest.to_ascii_lowercase()),
            None => (false, self.value.to_ascii_lowercase()),
        };
        let hit = match self.comparison.as_str() {
            "contains" => haystack.contains(&value),
            "is" => haystack == value,
            "begins with" => haystack.starts_with(&value),
            "ends with" => haystack.ends_with(&value),
            _ => false,
        };
        hit != negated
    }
}

/// A mock rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastmailRule {
    /// The name.
    pub name: String,
    /// The conditions.
    pub conditions: Vec<FastmailCondition>,
    /// Whether any condition suffices ("any") rather than all.
    pub match_any: bool,
    /// The recipients of "Send a copy to".
    pub copy_to: Vec<String>,
    /// The other actions, as listed ("Move to Archive", …).
    pub other_actions: Vec<String>,
}

impl FastmailRule {
    fn summary(&self) -> String {
        let joiner = if self.match_any { " or " } else { " and " };
        let conditions: Vec<String> = self.conditions.iter().map(FastmailCondition::text).collect();
        let mut actions = self.other_actions.clone();
        if !self.copy_to.is_empty() {
            actions.push(format!("Send a copy to {}", self.copy_to.join(", ")));
        }
        format!("If {} then {}", conditions.join(joiner), actions.join("; "))
    }

    fn matches(&self, from: &str, subject: &str, body: &str) -> bool {
        let mut hits = self.conditions.iter().map(|c| c.matches(from, subject, body));
        if self.match_any {
            hits.any(|h| h)
        } else {
            hits.all(|h| h)
        }
    }
}

#[derive(Debug, Default)]
struct Mailbox {
    rules: Vec<FastmailRule>,
    editor_opened: u32,
    signed_in: bool,
    sign_in_shown: u32,
    step_up: FastmailStepUp,
    step_up_cleared: bool,
    step_up_shown: u32,
}

struct Shared {
    mailbox: Mutex<Mailbox>,
    outbox: mpsc::UnboundedSender<OutboundMail>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Mailbox> {
        self.mailbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The running mock and its test controls.
pub struct FastmailHandle {
    shared: Arc<Shared>,
    outbox: Mutex<Option<mpsc::UnboundedReceiver<OutboundMail>>>,
    /// The mock's base URL.
    pub base: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FastmailHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FastmailHandle {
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
    pub fn set_step_up(&self, trigger: FastmailStepUp) {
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

    /// How many times the rule editor was opened.
    pub fn editor_opened(&self) -> u32 {
        self.shared.lock().editor_opened
    }

    /// Seed a rule.
    pub fn seed_rule(&self, rule: FastmailRule) {
        self.shared.lock().rules.push(rule);
    }

    /// The rules.
    pub fn rules(&self) -> Vec<FastmailRule> {
        self.shared.lock().rules.clone()
    }

    /// A message from `from` arrives: copies go to the outbox and their
    /// destinations are returned.
    pub fn simulate_incoming(&self, from: &str, subject: &str, body: &str) -> Vec<String> {
        let mut destinations: Vec<String> = Vec::new();
        for rule in &self.shared.lock().rules {
            if rule.matches(from, subject, body) {
                for to in &rule.copy_to {
                    if !destinations.contains(to) {
                        destinations.push(to.clone());
                    }
                }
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
pub async fn serve_fastmail(addr: SocketAddr) -> anyhow::Result<FastmailHandle> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let base = format!("http://{}", listener.local_addr()?);
    let (tx, rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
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
    Ok(FastmailHandle {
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
        .route(NEW_RULE, get(new_rule))
        .route(EDIT_RULE, get(edit_rule))
        .route(SAVE_RULE, post(save_rule))
        .route(SIGN_IN, get(sign_in_page))
        .route("/app.fastmail.com/login/complete", post(complete_sign_in))
        .route(REAUTH, get(reauth_page))
        .route("/fastmail/settings/reauth/complete", post(complete_reauth))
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
        RULES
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

fn options(values: &[&str]) -> String {
    values.iter().map(|v| format!("<option value=\"{v}\">{v}</option>")).collect()
}

async fn rules_page(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, RULES) {
        return redirect;
    }
    let rows: String = state
        .lock()
        .rules
        .iter()
        .map(|rule| {
            format!(
                "<tr><td>{}</td><td>{}</td></tr>",
                escape(&rule.name),
                escape(&rule.summary())
            )
        })
        .collect();
    page(
        "Filters & Rules",
        &format!(
            "<section aria-labelledby=\"rules-heading\"><h2 id=\"rules-heading\">Rules</h2>\
             <table>{rows}</table>\
             <a role=\"button\" href=\"{NEW_RULE}\">Create rule</a></section>"
        ),
    )
    .into_response()
}

async fn new_rule(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, RULES) {
        return redirect;
    }
    state.lock().editor_opened += 1;
    // The first stage: the condition, then "Continue" (Fastmail's help,
    // module documentation).
    page(
        "Filters & Rules",
        &format!(
            "<div role=\"dialog\" aria-label=\"Create rule\">\
             <form method=\"get\" action=\"{EDIT_RULE}\">\
             <div><select name=\"field\" aria-label=\"Condition\">{}</select></div>\
             <input type=\"submit\" value=\"Continue\"> \
             <a role=\"button\" href=\"{RULES}\">Cancel</a></form></div>",
            options(&FIELDS)
        ),
    )
    .into_response()
}

#[derive(Deserialize)]
struct FieldQuery {
    #[serde(default)]
    field: String,
}

/// The second stage: the chosen condition's comparison and value, the
/// action, the name, "Save".
async fn edit_rule(State(state): State<AppState>, Query(query): Query<FieldQuery>) -> Response {
    if let Some(redirect) = require_sign_in(&state, RULES) {
        return redirect;
    }
    if !FIELDS.contains(&query.field.as_str()) {
        return (StatusCode::BAD_REQUEST, page("Choose a condition", "")).into_response();
    }
    let condition = if query.field == "All messages" {
        String::new()
    } else {
        format!(
            "<select name=\"comparison\" aria-label=\"Comparison\">{}</select> \
             <input type=\"text\" name=\"value\" aria-label=\"Condition value\" value=\"\">",
            options(&COMPARISONS)
        )
    };
    page(
        "Filters & Rules",
        &format!(
            "<div role=\"dialog\" aria-label=\"Create rule\">\
             <form method=\"post\" action=\"{SAVE_RULE}\">\
             <input type=\"hidden\" name=\"field\" value=\"{field}\">\
             <div><p>{field}</p> {condition}</div>\
             <div><select name=\"action\" aria-label=\"Action\">{}</select> \
             <input type=\"text\" name=\"action_value\" aria-label=\"Action value\" value=\"\"></div>\
             <div><label for=\"r-name\">Rule name</label> \
             <input type=\"text\" id=\"r-name\" name=\"name\" value=\"\"></div>\
             <input type=\"submit\" value=\"Save\"> \
             <a role=\"button\" href=\"{RULES}\">Cancel</a></form></div>",
            options(&ACTIONS),
            field = escape(&query.field),
        ),
    )
    .into_response()
}

#[derive(Deserialize)]
struct RuleForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    field: String,
    #[serde(default)]
    comparison: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    action: String,
    #[serde(default)]
    action_value: String,
}

async fn save_rule(State(state): State<AppState>, Form(form): Form<RuleForm>) -> Response {
    if let Some(redirect) = require_sign_in(&state, RULES) {
        return redirect;
    }
    {
        let mailbox = state.lock();
        if mailbox.step_up == FastmailStepUp::OnSaveRule && !mailbox.step_up_cleared {
            // Like Fastmail's re-authentication: nothing is saved.
            return see_other(&format!("{REAUTH}?done={}", continue_param(RULES)));
        }
    }
    let bad = |what: &str| (StatusCode::BAD_REQUEST, page(what, "")).into_response();
    if form.name.trim().is_empty() {
        return bad("Name the rule");
    }
    let condition = if form.field == "All messages" {
        FastmailCondition::all_messages()
    } else if FIELDS.contains(&form.field.as_str())
        && COMPARISONS.contains(&form.comparison.as_str())
        && !form.value.trim().is_empty()
    {
        FastmailCondition::new(&form.field, &form.comparison, form.value.trim())
    } else {
        return bad("Complete the condition");
    };
    let (copy_to, other_actions) = match form.action.as_str() {
        "Send a copy to" => {
            let to = form.action_value.trim().to_ascii_lowercase();
            if !to.contains('@') {
                return bad("Enter an address to send a copy to");
            }
            (vec![to], Vec::new())
        }
        action if ACTIONS.contains(&action) => {
            let value = form.action_value.trim();
            let text = if value.is_empty() {
                action.to_string()
            } else {
                format!("{action} {value}")
            };
            (Vec::new(), vec![text])
        }
        _ => return bad("Choose an action"),
    };
    state.lock().rules.push(FastmailRule {
        name: form.name.trim().to_string(),
        conditions: vec![condition],
        match_any: false,
        copy_to,
        other_actions,
    });
    see_other(RULES)
}

async fn sign_in_page(State(state): State<AppState>, Query(query): Query<DoneQuery>) -> Response {
    let mut mailbox = state.lock();
    let done = local_done(&query.done);
    if mailbox.signed_in {
        return see_other(done);
    }
    mailbox.sign_in_shown += 1;
    refreshing_page(
        "Log in",
        &format!(
            "<form method=\"post\" action=\"/app.fastmail.com/login/complete?done={}\">\
             <label for=\"username\">Email address</label>\
             <input type=\"text\" id=\"username\" name=\"username\" value=\"\">\
             <input type=\"submit\" value=\"Continue\"></form>",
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
        "Enter your password to continue",
        &format!(
            "<form method=\"post\" action=\"/fastmail/settings/reauth/complete?done={}\">\
             <label for=\"password\">Password</label>\
             <input type=\"password\" id=\"password\" name=\"password\">\
             <input type=\"submit\" value=\"Continue\"></form>",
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
    fn rules_match_and_summarize_like_fastmail() {
        let rule = FastmailRule {
            name: "x".into(),
            conditions: vec![
                FastmailCondition::new("From", "contains", "@mail.anthropic.com"),
                FastmailCondition::new("Subject", "contains", "code"),
            ],
            match_any: true,
            copy_to: vec!["a@example.org".into()],
            other_actions: vec!["Move to Login".into()],
        };
        assert_eq!(
            rule.summary(),
            "If From contains @mail.anthropic.com or Subject contains code then Move to Login; \
             Send a copy to a@example.org"
        );
        assert!(rule.matches("friend@example.org", "your code", ""));
        let all = FastmailRule {
            match_any: false,
            ..rule
        };
        assert!(!all.matches("friend@example.org", "your code", ""));
        assert!(all.matches("no-reply@mail.anthropic.com", "your code", ""));
        let not = FastmailCondition::new("From", "contains", "NOT @mail.anthropic.com");
        assert!(not.matches("friend@example.org", "", ""));
        assert!(!not.matches("x@mail.anthropic.com", "", ""));
    }
}
