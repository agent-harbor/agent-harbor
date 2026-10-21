// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hermetic mock of Yahoo Mail's settings for the M23 part B Yahoo
//! playbook (`specs/Email-Login-Link-Forwarding.md` § 4, "Yahoo Mail
//! playbook (part B)").
//!
//! # What it models
//!
//! * **Navigation**: the mail start page links "Settings", which links "More
//!   Settings", which links "Mailboxes" and "Filters".
//! * **Mailboxes → Forwarding** of the primary mailbox: without Yahoo Mail
//!   Plus, a "Forwarding" region that offers "Upgrade to Mail Plus"; with it,
//!   the "Forward incoming email" switch, "Forwarding address" and "Verify",
//!   whose submission (verifying an address there turns forwarding of **all**
//!   mail on, as Yahoo documents) the mock counts
//!   ([`YahooHandle::mailbox_writes`]) so a test can prove the playbook never
//!   writes it.
//! * **Filters**: a "Filters" region with one row per filter, `<name> If
//!   <criteria> then <action>`, and "Add new filters", which opens the editor:
//!   "Filter name", the "From" operator and "From text", and an "Action"
//!   group in one of three variants ([`YahooEditor`]): folder moves only; a
//!   "Forward to" limited to addresses verified for mailbox-wide forwarding;
//!   or a "Forward to" that takes an address ("Forward to address") and
//!   mails it a verification. "Save" and "Cancel".
//! * **Verification**: a forward filter's new destination is "mailed" a
//!   verification (sender `verify@yahoo.com`, a link to
//!   `/yahoo/forward/verify/<token>` whose page has one Confirm form); the
//!   filter shows "(verification pending)" until it is confirmed.
//! * **Sign-in and step-up**: a signed-out session is sent to
//!   `/login.yahoo.com/` ("Sign in"); saving a filter can be challenged at
//!   `/account/challenge/password` ([`YahooStepUp`]). Both reload themselves
//!   every second.
//! * **Mail flow** ([`YahooHandle::simulate_incoming`]): forward filters to
//!   verified destinations, and mailbox-wide forwarding when on.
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

/// The sender of Yahoo's (mock) forwarding verification.
pub const YAHOO_VERIFICATION_SENDER: &str = "verify@yahoo.com";

const START: &str = "/yahoo/mail/";
const SETTINGS: &str = "/yahoo/mail/settings";
const MORE: &str = "/yahoo/mail/settings/more";
const MAILBOXES: &str = "/yahoo/mail/settings/more/mailboxes";
const FILTERS: &str = "/yahoo/mail/settings/more/filters";
const NEW_FILTER: &str = "/yahoo/mail/settings/more/filters/new";
const SIGN_IN: &str = "/login.yahoo.com/";
const CHALLENGE: &str = "/account/challenge/password";

/// What the filter editor's action group offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum YahooEditor {
    /// "Move to folder" only (what Yahoo documents).
    #[default]
    FolderOnly,
    /// "Forward to" one of the addresses verified for mailbox-wide
    /// forwarding (a list), besides the folder move.
    ForwardNeedsMailbox,
    /// "Forward to" any address, which Yahoo verifies by mail, besides the
    /// folder move.
    ForwardVerifiesItself,
}

/// Which action the mock challenges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum YahooStepUp {
    /// Never.
    #[default]
    Never,
    /// Saving a filter.
    OnSaveFilter,
}

/// The mock mailbox's identity and plan.
#[derive(Debug, Clone)]
pub struct YahooConfig {
    /// The account's own address.
    pub account_email: String,
    /// The editor variant.
    pub editor: YahooEditor,
    /// Whether the account has Yahoo Mail Plus (mailbox-wide forwarding).
    pub mail_plus: bool,
}

impl Default for YahooConfig {
    fn default() -> Self {
        Self {
            account_email: "owner@yahoo.example".to_string(),
            editor: YahooEditor::FolderOnly,
            mail_plus: false,
        }
    }
}

/// A filter's action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YahooAction {
    /// Move to this folder.
    Folder(String),
    /// Forward to this address.
    Forward(String),
}

/// A mock filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YahooFilter {
    /// The name.
    pub name: String,
    /// The "From" operator (`contains`, `is`, …) and text, if any.
    pub from: Option<(String, String)>,
    /// The "Subject contains" text, if any.
    pub subject: Option<String>,
    /// The action.
    pub action: YahooAction,
}

#[derive(Debug, Default)]
struct Mailbox {
    filters: Vec<YahooFilter>,
    verified: Vec<String>,
    pending: Vec<(String, String)>,
    mailbox_forwarding: Option<String>,
    mailbox_writes: u32,
    editor_opened: u32,
    signed_in: bool,
    sign_in_shown: u32,
    step_up: YahooStepUp,
    step_up_cleared: bool,
    step_up_shown: u32,
}

impl Mailbox {
    fn is_verified(&self, email: &str) -> bool {
        self.verified.iter().any(|v| v.eq_ignore_ascii_case(email))
    }
}

struct Shared {
    config: YahooConfig,
    base: String,
    mailbox: Mutex<Mailbox>,
    outbox: mpsc::UnboundedSender<OutboundMail>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Mailbox> {
        self.mailbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Mail a verification to `email` unless it is verified or pending.
    fn request_verification(&self, email: &str) {
        let token = format!("yv{}", super::uuid_like());
        {
            let mut mailbox = self.lock();
            if mailbox.is_verified(email)
                || mailbox.pending.iter().any(|(e, _)| e.eq_ignore_ascii_case(email))
            {
                return;
            }
            mailbox.pending.push((email.to_ascii_lowercase(), token.clone()));
        }
        let account = &self.config.account_email;
        let _ = self.outbox.send(OutboundMail {
            kind: OutboundKind::ForwardingConfirmation,
            to: email.to_string(),
            from: YAHOO_VERIFICATION_SENDER.to_string(),
            subject: "Verify your forwarding address".to_string(),
            body: format!(
                "{account} wants to forward some of their mail to {email}.\n\nTo allow it, \
                 verify this address:\n\n{}/yahoo/forward/verify/{token}\n\nIf you did not \
                 expect this, ignore this message.\n",
                self.base
            ),
        });
    }
}

/// The running mock and its test controls.
pub struct YahooHandle {
    shared: Arc<Shared>,
    outbox: Mutex<Option<mpsc::UnboundedReceiver<OutboundMail>>>,
    /// The mock's base URL.
    pub base: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for YahooHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl YahooHandle {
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
    pub fn set_step_up(&self, trigger: YahooStepUp) {
        let mut mailbox = self.shared.lock();
        mailbox.step_up = trigger;
        mailbox.step_up_cleared = false;
    }

    /// The person completes the challenge in the window.
    pub fn complete_step_up(&self) {
        self.shared.lock().step_up_cleared = true;
    }

    /// How many times the sign-in page was served.
    pub fn sign_in_pages_served(&self) -> u32 {
        self.shared.lock().sign_in_shown
    }

    /// How many times the challenge was served.
    pub fn step_up_pages_served(&self) -> u32 {
        self.shared.lock().step_up_shown
    }

    /// Seed a filter.
    pub fn seed_filter(&self, filter: YahooFilter) {
        self.shared.lock().filters.push(filter);
    }

    /// Seed a verified destination.
    pub fn seed_verified(&self, email: &str) {
        self.shared.lock().verified.push(email.to_ascii_lowercase());
    }

    /// Turn mailbox-wide forwarding on (to a verified `to`) or off.
    pub fn set_mailbox_forwarding(&self, to: Option<&str>) {
        let mut mailbox = self.shared.lock();
        if let Some(to) = to {
            if !mailbox.is_verified(to) {
                mailbox.verified.push(to.to_ascii_lowercase());
            }
        }
        mailbox.mailbox_forwarding = to.map(str::to_ascii_lowercase);
    }

    /// The filters.
    pub fn filters(&self) -> Vec<YahooFilter> {
        self.shared.lock().filters.clone()
    }

    /// The verified destinations.
    pub fn verified(&self) -> Vec<String> {
        self.shared.lock().verified.clone()
    }

    /// Mailbox-wide forwarding's destination, when on.
    pub fn mailbox_forwarding(&self) -> Option<String> {
        self.shared.lock().mailbox_forwarding.clone()
    }

    /// How many times the Mailboxes → Forwarding form was submitted.
    pub fn mailbox_writes(&self) -> u32 {
        self.shared.lock().mailbox_writes
    }

    /// How many times the filter editor was opened.
    pub fn editor_opened(&self) -> u32 {
        self.shared.lock().editor_opened
    }

    /// A message from `from` arrives: forwarded copies go to the outbox and
    /// their destinations are returned.
    pub fn simulate_incoming(&self, from: &str, subject: &str, body: &str) -> Vec<String> {
        let mut destinations = Vec::new();
        {
            let mailbox = self.shared.lock();
            for filter in &mailbox.filters {
                let YahooAction::Forward(to) = &filter.action else {
                    continue;
                };
                let from_ok = match &filter.from {
                    Some((op, text)) if op == "contains" => {
                        from.to_ascii_lowercase().contains(&text.to_ascii_lowercase())
                    }
                    Some((op, text)) if op == "is" => from.eq_ignore_ascii_case(text),
                    Some(_) => false,
                    None => true,
                };
                let subject_ok = filter
                    .subject
                    .as_ref()
                    .is_none_or(|s| subject.to_ascii_lowercase().contains(&s.to_ascii_lowercase()));
                if from_ok && subject_ok && mailbox.is_verified(to) && !destinations.contains(to) {
                    destinations.push(to.clone());
                }
            }
            if let Some(to) = &mailbox.mailbox_forwarding {
                if !destinations.contains(to) {
                    destinations.push(to.clone());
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
pub async fn serve_yahoo(addr: SocketAddr, config: YahooConfig) -> anyhow::Result<YahooHandle> {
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
    Ok(YahooHandle {
        shared,
        outbox: Mutex::new(Some(rx)),
        base,
        task,
    })
}

type AppState = Arc<Shared>;

fn router(state: AppState) -> Router {
    Router::new()
        .route(START, get(start_page))
        .route(SETTINGS, get(settings_page))
        .route(MORE, get(more_page))
        .route(MAILBOXES, get(mailboxes_page))
        .route(
            "/yahoo/mail/settings/more/mailboxes/forwarding",
            post(mailbox_forwarding),
        )
        .route(FILTERS, get(filters_page))
        .route(NEW_FILTER, get(new_filter))
        .route("/yahoo/mail/settings/more/filters/save", post(save_filter))
        .route(
            "/yahoo/forward/verify/:token",
            get(verify_page).post(verify),
        )
        .route(SIGN_IN, get(sign_in_page))
        .route("/login.yahoo.com/complete", post(complete_sign_in))
        .route(CHALLENGE, get(challenge_page))
        .route(
            "/account/challenge/password/complete",
            post(complete_challenge),
        )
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
        START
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

/// A Yahoo Mail page whose `<h1>` is `title`.
fn yahoo_page(title: &str, body: &str) -> Response {
    page(title, body).into_response()
}

async fn start_page(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, START) {
        return redirect;
    }
    yahoo_page(
        "Inbox",
        &format!(
            "<nav aria-label=\"Mail\"><a href=\"{SETTINGS}\">Settings</a></nav><p>No new mail.</p>"
        ),
    )
}

async fn settings_page(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, SETTINGS) {
        return redirect;
    }
    yahoo_page(
        "Quick settings",
        &format!("<p>Theme, layout and more.</p><a href=\"{MORE}\">More Settings</a>"),
    )
}

/// The More Settings shell: its tab links and `body`.
fn more_shell(title: &str, body: &str) -> Response {
    yahoo_page(
        title,
        &format!(
            "<nav aria-label=\"More Settings\"><a href=\"{MAILBOXES}\">Mailboxes</a> \
             <a href=\"{FILTERS}\">Filters</a></nav>{body}"
        ),
    )
}

async fn more_page(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, MORE) {
        return redirect;
    }
    more_shell("More Settings", "<p>Choose a category.</p>")
}

async fn mailboxes_page(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, MAILBOXES) {
        return redirect;
    }
    let mailbox = state.lock();
    let forwarding = if state.config.mail_plus {
        let (checked, value) = match &mailbox.mailbox_forwarding {
            Some(to) => (" checked", escape(to)),
            None => ("", String::new()),
        };
        format!(
            "<form method=\"post\" action=\"/yahoo/mail/settings/more/mailboxes/forwarding\">\
             <div><input type=\"checkbox\" role=\"switch\" id=\"fw-on\" name=\"on\" value=\"1\"{checked}> \
             <label for=\"fw-on\">Forward incoming email</label></div>\
             <div><label for=\"fw-to\">Forwarding address</label> \
             <input type=\"email\" id=\"fw-to\" name=\"address\" value=\"{value}\"></div>\
             <input type=\"submit\" value=\"Verify\"></form>"
        )
    } else {
        "<p>Forwarding is a Yahoo Mail Plus feature.</p>\
         <a href=\"/yahoo/mail/upgrade\">Upgrade to Mail Plus</a>"
            .to_string()
    };
    drop(mailbox);
    more_shell(
        "Mailboxes",
        &format!(
            "<h2>{}</h2><section aria-labelledby=\"fw-heading\">\
             <h3 id=\"fw-heading\">Forwarding</h3>{forwarding}</section>",
            escape(&state.config.account_email)
        ),
    )
}

#[derive(Deserialize)]
struct MailboxForm {
    #[serde(default)]
    address: String,
}

async fn mailbox_forwarding(
    State(state): State<AppState>,
    Form(form): Form<MailboxForm>,
) -> Response {
    if let Some(redirect) = require_sign_in(&state, MAILBOXES) {
        return redirect;
    }
    state.lock().mailbox_writes += 1;
    if form.address.contains('@') {
        // Verifying an address here is what turns forwarding of all mail on.
        state.request_verification(&form.address);
    }
    see_other(MAILBOXES)
}

fn filter_text(filter: &YahooFilter, verified: bool) -> String {
    let mut criteria = Vec::new();
    if let Some((op, text)) = &filter.from {
        criteria.push(format!("From {op} {text}"));
    }
    if let Some(subject) = &filter.subject {
        criteria.push(format!("Subject contains {subject}"));
    }
    let action = match &filter.action {
        YahooAction::Folder(folder) => format!("Move to folder {folder}"),
        YahooAction::Forward(to) => format!(
            "Forward to {to} ({})",
            if verified {
                "verified"
            } else {
                "verification pending"
            }
        ),
    };
    format!("If {} then {action}", criteria.join(" and "))
}

async fn filters_page(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FILTERS) {
        return redirect;
    }
    let mailbox = state.lock();
    let rows: String = mailbox
        .filters
        .iter()
        .map(|filter| {
            let verified = match &filter.action {
                YahooAction::Forward(to) => mailbox.is_verified(to),
                YahooAction::Folder(_) => false,
            };
            format!(
                "<tr><td>{}</td><td>{}</td></tr>",
                escape(&filter.name),
                escape(&filter_text(filter, verified))
            )
        })
        .collect();
    drop(mailbox);
    more_shell(
        "Filters",
        &format!(
            "<section aria-labelledby=\"filters-heading\"><h2 id=\"filters-heading\">Filters</h2>\
             <table>{rows}</table>\
             <a role=\"button\" href=\"{NEW_FILTER}\">Add new filters</a></section>"
        ),
    )
}

async fn new_filter(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FILTERS) {
        return redirect;
    }
    let verified_options: String = {
        let mut mailbox = state.lock();
        mailbox.editor_opened += 1;
        mailbox
            .verified
            .iter()
            .map(|v| format!("<option value=\"{0}\">{0}</option>", escape(v)))
            .collect()
    };
    let folder = "<div><input type=\"radio\" id=\"a-folder\" name=\"action\" value=\"folder\" checked> \
                  <label for=\"a-folder\">Move to folder</label> \
                  <select name=\"folder\" aria-label=\"Folder\"><option value=\"Inbox\">Inbox</option>\
                  <option value=\"Archive\">Archive</option></select></div>";
    let forward = match state.config.editor {
        YahooEditor::FolderOnly => String::new(),
        YahooEditor::ForwardNeedsMailbox => format!(
            "<div><input type=\"radio\" id=\"a-forward\" name=\"action\" value=\"forward\"> \
             <label for=\"a-forward\">Forward to</label> \
             <select name=\"forward_to\" aria-label=\"Forward to address\">{verified_options}</select> \
             <p>Only addresses verified in Mailboxes can be used.</p></div>"
        ),
        YahooEditor::ForwardVerifiesItself => "<div><input type=\"radio\" id=\"a-forward\" \
             name=\"action\" value=\"forward\"> <label for=\"a-forward\">Forward to</label> \
             <label for=\"a-forward-to\">Forward to address</label> \
             <input type=\"email\" id=\"a-forward-to\" name=\"forward_to\" value=\"\"> \
             <p>We'll send a verification email to this address.</p></div>"
            .to_string(),
    };
    let operators: String = [
        "contains",
        "does not contain",
        "is",
        "begins with",
        "ends with",
    ]
    .iter()
    .map(|op| format!("<option value=\"{op}\">{op}</option>"))
    .collect();
    more_shell(
        "Filters",
        &format!(
            "<div role=\"dialog\" aria-label=\"Add new filters\">\
             <form method=\"post\" action=\"/yahoo/mail/settings/more/filters/save\">\
             <div><label for=\"f-name\">Filter name</label> <input type=\"text\" id=\"f-name\" name=\"name\" value=\"\"></div>\
             <div><select name=\"from_op\" aria-label=\"From\">{operators}</select> \
             <input type=\"text\" name=\"from_text\" aria-label=\"From text\" value=\"\"></div>\
             <div><select name=\"subject_op\" aria-label=\"Subject\">{operators}</select> \
             <input type=\"text\" name=\"subject_text\" aria-label=\"Subject text\" value=\"\"></div>\
             <fieldset aria-label=\"Action\">{folder}{forward}</fieldset>\
             <input type=\"submit\" value=\"Save\"> \
             <a role=\"button\" href=\"{FILTERS}\">Cancel</a></form></div>"
        ),
    )
}

#[derive(Deserialize)]
struct FilterForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    from_op: String,
    #[serde(default)]
    from_text: String,
    #[serde(default)]
    subject_text: String,
    #[serde(default)]
    action: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    forward_to: String,
}

async fn save_filter(State(state): State<AppState>, Form(form): Form<FilterForm>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FILTERS) {
        return redirect;
    }
    {
        let mailbox = state.lock();
        if mailbox.step_up == YahooStepUp::OnSaveFilter && !mailbox.step_up_cleared {
            return see_other(&format!("{CHALLENGE}?done={}", continue_param(FILTERS)));
        }
    }
    let bad = |what: &str| (StatusCode::BAD_REQUEST, page(what, "")).into_response();
    if form.name.trim().is_empty() {
        return bad("Name the filter");
    }
    let action = if form.action == "forward" {
        match state.config.editor {
            YahooEditor::FolderOnly => return bad("Choose an action"),
            _ if !form.forward_to.contains('@') => return bad("Choose a forwarding address"),
            YahooEditor::ForwardNeedsMailbox => {
                if !state.lock().is_verified(&form.forward_to) {
                    return bad("Verify the address in Mailboxes first");
                }
                YahooAction::Forward(form.forward_to.to_ascii_lowercase())
            }
            YahooEditor::ForwardVerifiesItself => {
                state.request_verification(&form.forward_to);
                YahooAction::Forward(form.forward_to.to_ascii_lowercase())
            }
        }
    } else {
        YahooAction::Folder(if form.folder.is_empty() {
            "Inbox".to_string()
        } else {
            form.folder.clone()
        })
    };
    let from = (!form.from_text.trim().is_empty())
        .then(|| (form.from_op.clone(), form.from_text.trim().to_string()));
    let subject =
        (!form.subject_text.trim().is_empty()).then(|| form.subject_text.trim().to_string());
    if from.is_none() && subject.is_none() {
        return bad("Add a condition");
    }
    state.lock().filters.push(YahooFilter {
        name: form.name.trim().to_string(),
        from,
        subject,
        action,
    });
    see_other(FILTERS)
}

async fn verify_page(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    let known = state.lock().pending.iter().any(|(_, t)| *t == token);
    if !known {
        return (StatusCode::NOT_FOUND, page("Invalid verification link", "")).into_response();
    }
    page(
        "Verify forwarding address",
        &format!(
            "<p>Allow {} to forward mail to this address?</p>\
             <form method=\"post\" action=\"/yahoo/forward/verify/{}\">\
             <input type=\"submit\" value=\"Confirm\"></form>",
            escape(&state.config.account_email),
            escape(&token)
        ),
    )
    .into_response()
}

async fn verify(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    let mut mailbox = state.lock();
    let Some(index) = mailbox.pending.iter().position(|(_, t)| *t == token) else {
        return (StatusCode::NOT_FOUND, page("Invalid verification link", "")).into_response();
    };
    let (email, _) = mailbox.pending.remove(index);
    mailbox.verified.push(email);
    page(
        "Address verified",
        "<p>Forwarding to this address is verified.</p>",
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
            "<p>using your Yahoo account</p>\
             <form method=\"post\" action=\"/login.yahoo.com/complete?done={}\">\
             <label for=\"username\">Username, email, or mobile</label>\
             <input type=\"text\" id=\"username\" name=\"username\" value=\"\">\
             <input type=\"submit\" value=\"Next\"></form>",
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

async fn challenge_page(State(state): State<AppState>, Query(query): Query<DoneQuery>) -> Response {
    let mut mailbox = state.lock();
    let done = local_done(&query.done);
    if mailbox.step_up_cleared {
        return see_other(done);
    }
    mailbox.step_up_shown += 1;
    refreshing_page(
        "For your security",
        &format!(
            "<p>Confirm your password to continue.</p>\
             <form method=\"post\" action=\"{CHALLENGE}/complete?done={}\">\
             <label for=\"password\">Password</label>\
             <input type=\"password\" id=\"password\" name=\"password\">\
             <input type=\"submit\" value=\"Next\"></form>",
            continue_param(done)
        ),
    )
    .into_response()
}

async fn complete_challenge(
    State(state): State<AppState>,
    Query(query): Query<DoneQuery>,
) -> Response {
    state.lock().step_up_cleared = true;
    see_other(local_done(&query.done))
}
