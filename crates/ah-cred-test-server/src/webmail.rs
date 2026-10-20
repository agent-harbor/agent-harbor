// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hermetic mock of Gmail's forwarding settings — the settings UI, the
//! Gmail settings API and Google's service-account token endpoint — for the
//! M23 Tier-1 forwarding playbooks (`specs/Email-Login-Link-Forwarding.md`
//! § 4; the "mock web-mail forwarding settings" of the Credential-Automation
//! testing strategy).
//!
//! # What it models
//!
//! * **Settings UI** (server-rendered, no JavaScript): the Forwarding and
//!   POP/IMAP tab at `/gmail/settings/fwdandpop` (add a forwarding address
//!   through "Next" and "Proceed", "Re-send email", the "Disable forwarding"
//!   / "Forward a copy" radio group and "Save Changes"), and the Filters tab at
//!   `/gmail/settings/filters` ("Create a new filter", the From criterion, and
//!   the "Forward it to" action, which lists confirmed addresses only). The
//!   labels are the ones the playbook's `GmailUiLocators` address.
//! * **Step-up**: a scripted trigger ([`StepUpTrigger`]) answers the chosen
//!   action with a redirect to a "Verify it's you" page under
//!   `/v3/signin/challenge/pwd` and does **not** apply it, like Google. The
//!   challenge clears when the human completes it (the page's form, or
//!   [`WebmailHandle::complete_step_up`] standing in for the operator); the
//!   page then redirects to its `continue` URL.
//! * **Forwarding confirmation**: registering an address "mails" Gmail's
//!   confirmation (sender `forwarding-noreply@google.com`, a link to
//!   `/mail-settings/vf/<token>` whose page has one Confirm form) into the
//!   outbox ([`WebmailHandle::take_outbox`]); the test harness delivers it to
//!   the login mailbox, as the internet would.
//! * **Mail flow**: [`WebmailHandle::simulate_incoming`] evaluates the
//!   configured filters and forward-all for a message arriving at the
//!   account and puts every forwarded copy in the outbox.
//! * **Gmail API** under `/gmail/v1/users/{user}/settings/…`:
//!   `forwardingAddresses` (list, get, create, delete), `autoForwarding`
//!   (get, update) and `filters` (list, create), with Google's restriction
//!   that creating forwarding addresses and updating auto-forwarding needs a
//!   domain-wide delegated service-account token. `POST /oauth2/token`
//!   verifies an RS256 JWT-bearer assertion against the fixture public key
//!   and its `sub`, `aud` and scopes.
//!
//! Every account, address and key is invented; nothing leaves loopback.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::{
    Form, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// The fixture service-account private key (PKCS #8), invented for tests.
pub const SERVICE_ACCOUNT_TEST_PRIVATE_KEY_PEM: &str =
    include_str!("../fixtures/webmail-service-account-test-key.pem");
/// Its public key, which the mock token endpoint verifies assertions with.
pub const SERVICE_ACCOUNT_TEST_PUBLIC_KEY_PEM: &str =
    include_str!("../fixtures/webmail-service-account-test-key.pub.pem");
/// The sender of Gmail's forwarding confirmation.
pub const CONFIRMATION_SENDER: &str = "forwarding-noreply@google.com";

const SCOPE_SETTINGS_BASIC: &str = "https://www.googleapis.com/auth/gmail.settings.basic";
const SCOPE_SETTINGS_SHARING: &str = "https://www.googleapis.com/auth/gmail.settings.sharing";

/// The mock mailbox's identity and API credentials.
#[derive(Debug, Clone)]
pub struct WebmailConfig {
    /// The account's own address.
    pub account_email: String,
    /// The OAuth access token a consumer client holds (`gmail.settings.basic`).
    pub consumer_api_token: String,
    /// The Workspace delegation, when the mailbox is a Workspace user.
    pub workspace: Option<WorkspaceDelegation>,
}

/// A service account allowed to act as the Workspace user.
#[derive(Debug, Clone)]
pub struct WorkspaceDelegation {
    /// The service account's email (the assertion issuer).
    pub client_email: String,
}

impl Default for WebmailConfig {
    fn default() -> Self {
        Self {
            account_email: "owner@example.com".to_string(),
            consumer_api_token: "consumer-token-fixture".to_string(),
            workspace: None,
        }
    }
}

/// Which action the mock answers with a step-up challenge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StepUpTrigger {
    /// Never challenge.
    #[default]
    Never,
    /// Challenge "Next" in the add-a-forwarding-address dialog.
    OnAddForwardingAddress,
    /// Challenge the final "Create filter".
    OnCreateFilter,
}

/// Why a message is in the outbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundKind {
    /// Gmail's forwarding confirmation to a new forwarding address.
    ForwardingConfirmation,
    /// A copy of incoming mail forwarded by a filter or forward-all.
    Forwarded,
}

/// A message the mock "sends".
#[derive(Debug, Clone)]
pub struct OutboundMail {
    /// Why.
    pub kind: OutboundKind,
    /// The envelope recipient.
    pub to: String,
    /// The `From:` address (the original sender for forwarded mail).
    pub from: String,
    /// The subject.
    pub subject: String,
    /// The plain-text body.
    pub body: String,
}

/// A registered forwarding address, a filter, and the mailbox they live in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockForwardingAddress {
    /// The address.
    pub email: String,
    /// Whether it was confirmed.
    pub verified: bool,
    token: String,
}

/// A mock filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockFilter {
    /// The id.
    pub id: String,
    /// The From criterion.
    pub from: Option<String>,
    /// The forwarding destination.
    pub forward: String,
}

#[derive(Debug, Default)]
struct Mailbox {
    addresses: Vec<MockForwardingAddress>,
    auto_forward: Option<String>,
    filters: Vec<MockFilter>,
    step_up: StepUpTrigger,
    step_up_cleared: bool,
    step_up_shown: u32,
    issued_tokens: Vec<String>,
    next_id: u64,
}

impl Mailbox {
    fn id(&mut self) -> String {
        self.next_id += 1;
        format!("fixture-{}", self.next_id)
    }

    fn is_verified(&self, email: &str) -> bool {
        self.addresses.iter().any(|a| a.verified && a.email.eq_ignore_ascii_case(email))
    }

    fn challenge(&mut self, action: StepUpTrigger) -> bool {
        self.step_up == action && !self.step_up_cleared
    }
}

struct Shared {
    config: WebmailConfig,
    base: String,
    mailbox: Mutex<Mailbox>,
    outbox: mpsc::UnboundedSender<OutboundMail>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Mailbox> {
        self.mailbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Register `email` as pending and mail its confirmation.
    fn register(&self, email: &str) {
        let token = uuid_like();
        {
            let mut mailbox = self.lock();
            mailbox.addresses.retain(|a| !a.email.eq_ignore_ascii_case(email));
            mailbox.addresses.push(MockForwardingAddress {
                email: email.to_ascii_lowercase(),
                verified: false,
                token: token.clone(),
            });
        }
        self.send_confirmation(email, &token);
    }

    fn send_confirmation(&self, email: &str, token: &str) {
        let account = &self.config.account_email;
        let body = format!(
            "{account} has requested to automatically forward mail to your email address \
             {email}.\n\nTo allow {account} to automatically forward mail to your address, \
             please click the link below to confirm the request:\n\n{}/mail-settings/vf/{token}\n\n\
             If you do not approve this request, no further action is required.\n",
            self.base
        );
        let _ = self.outbox.send(OutboundMail {
            kind: OutboundKind::ForwardingConfirmation,
            to: email.to_string(),
            from: CONFIRMATION_SENDER.to_string(),
            subject: format!("Gmail Forwarding Confirmation - Receive Mail from {account}"),
            body,
        });
    }
}

/// A random hex token (not security relevant: a fixture link token).
fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("vf{nanos:x}x{n:x}")
}

/// The running mock and its test controls.
pub struct WebmailHandle {
    shared: Arc<Shared>,
    outbox: Mutex<Option<mpsc::UnboundedReceiver<OutboundMail>>>,
    /// The mock's base URL (`http://127.0.0.1:<port>`).
    pub base: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for WebmailHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What the mailbox's forwarding settings are now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxSettings {
    /// The forwarding addresses.
    pub addresses: Vec<MockForwardingAddress>,
    /// Forward-all's destination, when on.
    pub auto_forward: Option<String>,
    /// The filters.
    pub filters: Vec<MockFilter>,
}

impl WebmailHandle {
    /// The outbox (once): confirmation and forwarded mail, in send order.
    pub fn take_outbox(&self) -> mpsc::UnboundedReceiver<OutboundMail> {
        self.outbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("the outbox is taken once")
    }

    /// Script which action is challenged (and reset the challenge).
    pub fn set_step_up(&self, trigger: StepUpTrigger) {
        let mut mailbox = self.shared.lock();
        mailbox.step_up = trigger;
        mailbox.step_up_cleared = false;
    }

    /// The operator completes the challenge in the window.
    pub fn complete_step_up(&self) {
        self.shared.lock().step_up_cleared = true;
    }

    /// How many times the challenge page was served.
    pub fn step_up_pages_served(&self) -> u32 {
        self.shared.lock().step_up_shown
    }

    /// The user adds `email` as a forwarding address in the UI themselves.
    pub fn add_forwarding_address_as_user(&self, email: &str) {
        self.shared.register(email);
    }

    /// Seed a confirmed forwarding address.
    pub fn seed_confirmed_address(&self, email: &str) {
        let mut mailbox = self.shared.lock();
        mailbox.addresses.push(MockForwardingAddress {
            email: email.to_ascii_lowercase(),
            verified: true,
            token: uuid_like(),
        });
    }

    /// Seed a filter.
    pub fn seed_filter(&self, from: Option<&str>, forward: &str) {
        let mut mailbox = self.shared.lock();
        let id = mailbox.id();
        mailbox.filters.push(MockFilter {
            id,
            from: from.map(str::to_string),
            forward: forward.to_ascii_lowercase(),
        });
    }

    /// Turn forward-all on (to `to`) or off.
    pub fn set_auto_forward(&self, to: Option<&str>) {
        self.shared.lock().auto_forward = to.map(str::to_ascii_lowercase);
    }

    /// The current settings.
    pub fn settings(&self) -> MailboxSettings {
        let mailbox = self.shared.lock();
        MailboxSettings {
            addresses: mailbox.addresses.clone(),
            auto_forward: mailbox.auto_forward.clone(),
            filters: mailbox.filters.clone(),
        }
    }

    /// A message from `from` arrives at the account: every forwarded copy
    /// goes to the outbox, and the destinations are returned.
    pub fn simulate_incoming(&self, from: &str, subject: &str, body: &str) -> Vec<String> {
        let domain = from.rsplit('@').next().unwrap_or_default().to_ascii_lowercase();
        let mut destinations = Vec::new();
        {
            let mailbox = self.shared.lock();
            for filter in &mailbox.filters {
                if filter.from.as_deref().is_some_and(|c| criterion_matches(c, &domain))
                    && mailbox.is_verified(&filter.forward)
                    && !destinations.contains(&filter.forward)
                {
                    destinations.push(filter.forward.clone());
                }
            }
            if let Some(to) = &mailbox.auto_forward {
                if mailbox.is_verified(to) && !destinations.contains(to) {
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

/// Gmail-style `from:` matching: any listed term whose domain is the
/// sender's domain or a parent of it.
fn criterion_matches(criterion: &str, sender_domain: &str) -> bool {
    criterion
        .split(|c: char| c.is_whitespace() || matches!(c, '{' | '}' | '(' | ')' | '|' | ','))
        .filter(|t| !t.is_empty() && *t != "OR")
        .map(|t| t.trim_start_matches("*@").trim_start_matches('@').to_ascii_lowercase())
        .any(|d| sender_domain == d || sender_domain.ends_with(&format!(".{d}")))
}

/// Start the mock on `addr` (use port 0).
pub async fn serve_webmail(
    addr: SocketAddr,
    config: WebmailConfig,
) -> anyhow::Result<WebmailHandle> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    let base = format!("http://{local}");
    let (tx, rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        config,
        base: base.clone(),
        mailbox: Mutex::new(Mailbox::default()),
        outbox: tx,
    });
    let router = router(Arc::clone(&shared));
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(WebmailHandle {
        shared,
        outbox: Mutex::new(Some(rx)),
        base,
        task,
    })
}

type AppState = Arc<Shared>;

fn router(state: AppState) -> Router {
    Router::new()
        .route("/gmail/settings/fwdandpop", get(fwdandpop))
        .route("/gmail/settings/fwdandpop/add-start", post(add_start))
        .route("/gmail/settings/fwdandpop/add", post(add_next))
        .route("/gmail/settings/fwdandpop/proceed", post(add_proceed))
        .route("/gmail/settings/fwdandpop/resend", post(resend))
        .route("/gmail/settings/fwdandpop/save", post(save_forwarding))
        .route("/gmail/settings/filters", get(filters_page))
        .route("/gmail/settings/filters/new", get(new_filter))
        .route("/gmail/settings/filters/new/actions", post(filter_actions))
        .route("/gmail/settings/filters/create", post(create_filter_ui))
        .route("/v3/signin/challenge/pwd", get(challenge))
        .route(
            "/v3/signin/challenge/pwd/complete",
            post(complete_challenge),
        )
        .route("/mail-settings/vf/:token", get(confirm_page).post(confirm))
        .route("/mail-settings/confirmed", get(confirmed))
        .route(
            "/gmail/v1/users/:user/settings/forwardingAddresses",
            get(api_list_addresses).post(api_create_address),
        )
        .route(
            "/gmail/v1/users/:user/settings/forwardingAddresses/:email",
            get(api_get_address).delete(api_delete_address),
        )
        .route(
            "/gmail/v1/users/:user/settings/autoForwarding",
            get(api_get_auto).put(api_put_auto),
        )
        .route(
            "/gmail/v1/users/:user/settings/filters",
            get(api_list_filters).post(api_create_filter),
        )
        .route("/oauth2/token", post(token))
        .with_state(state)
}

fn escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        "<!doctype html><html><head><title>{title}</title></head><body><h1>{title}</h1>{body}</body></html>"
    ))
}

fn see_other(location: &str) -> Response {
    Redirect::to(location).into_response()
}

fn step_up_redirect(continue_to: &str) -> Response {
    see_other(&format!("/v3/signin/challenge/pwd?continue={continue_to}"))
}

async fn fwdandpop(State(state): State<AppState>) -> Html<String> {
    let mailbox = state.lock();
    let mut list = String::new();
    for address in &mailbox.addresses {
        let email = escape(&address.email);
        let status = if address.verified {
            "accepted"
        } else {
            "pending"
        };
        list.push_str(&format!(
            "<li data-forwarding-address=\"{email}\" data-verification=\"{status}\">{email}"
        ));
        if !address.verified {
            list.push_str(&format!(
                "<form method=\"post\" action=\"/gmail/settings/fwdandpop/resend\">\
                 <button type=\"submit\" name=\"address\" value=\"{email}\" aria-label=\"Re-send email\">Re-send email</button></form>"
            ));
        }
        list.push_str("</li>");
    }
    let forward_all = mailbox.auto_forward.is_some();
    let mut options = String::new();
    for address in mailbox.addresses.iter().filter(|a| a.verified) {
        let selected = if mailbox.auto_forward.as_deref() == Some(address.email.as_str()) {
            " selected"
        } else {
            ""
        };
        let email = escape(&address.email);
        options.push_str(&format!(
            "<option value=\"{email}\"{selected}>{email}</option>"
        ));
    }
    let (off, on) = if forward_all {
        ("", " checked")
    } else {
        (" checked", "")
    };
    page(
        "Forwarding and POP/IMAP",
        &format!(
            "<section aria-label=\"Forwarding\">\
             <form method=\"post\" action=\"/gmail/settings/fwdandpop/add-start\">\
             <button type=\"submit\" aria-label=\"Add a forwarding address\">Add a forwarding address</button></form>\
             <ul aria-label=\"Forwarding addresses\">{list}</ul>\
             <form method=\"post\" action=\"/gmail/settings/fwdandpop/save\">\
             <input type=\"radio\" name=\"sx_em\" value=\"0\" aria-label=\"Disable forwarding\"{off}>\
             <input type=\"radio\" name=\"sx_em\" value=\"1\" aria-label=\"Forward a copy of incoming mail to\"{on}>\
             <select name=\"sx_fwd\" aria-label=\"Forwarding destination\">{options}</select>\
             <button type=\"submit\" aria-label=\"Save Changes\">Save Changes</button></form>\
             </section>"
        ),
    )
}

async fn add_start() -> Html<String> {
    page(
        "Add a forwarding address",
        "<form method=\"post\" action=\"/gmail/settings/fwdandpop/add\">\
         <label>Please enter a new forwarding email address:</label>\
         <input type=\"email\" name=\"address\" aria-label=\"Forwarding email address\" value=\"\">\
         <button type=\"submit\" aria-label=\"Next\">Next</button></form>",
    )
}

#[derive(Deserialize)]
struct AddressForm {
    #[serde(default)]
    address: String,
}

async fn add_next(State(state): State<AppState>, Form(form): Form<AddressForm>) -> Response {
    if state.lock().challenge(StepUpTrigger::OnAddForwardingAddress) {
        return step_up_redirect("/gmail/settings/fwdandpop");
    }
    if !form.address.contains('@') {
        return (StatusCode::BAD_REQUEST, page("Invalid address", "")).into_response();
    }
    let address = escape(&form.address);
    page(
        "Confirm forwarding address",
        &format!(
            "<p>Forwarding mail to {address}</p>\
             <form method=\"post\" action=\"/gmail/settings/fwdandpop/proceed\">\
             <input type=\"hidden\" name=\"address\" value=\"{address}\">\
             <button type=\"submit\" aria-label=\"Proceed\">Proceed</button></form>"
        ),
    )
    .into_response()
}

async fn add_proceed(State(state): State<AppState>, Form(form): Form<AddressForm>) -> Response {
    if !form.address.contains('@') {
        return (StatusCode::BAD_REQUEST, page("Invalid address", "")).into_response();
    }
    state.register(&form.address);
    see_other("/gmail/settings/fwdandpop")
}

async fn resend(State(state): State<AppState>, Form(form): Form<AddressForm>) -> Response {
    let token = state
        .lock()
        .addresses
        .iter()
        .find(|a| !a.verified && a.email.eq_ignore_ascii_case(&form.address))
        .map(|a| a.token.clone());
    match token {
        Some(token) => {
            state.send_confirmation(&form.address, &token);
            see_other("/gmail/settings/fwdandpop")
        }
        None => (StatusCode::BAD_REQUEST, page("Nothing to re-send", "")).into_response(),
    }
}

#[derive(Deserialize)]
struct SaveForm {
    #[serde(default)]
    sx_em: String,
    #[serde(default)]
    sx_fwd: String,
}

async fn save_forwarding(State(state): State<AppState>, Form(form): Form<SaveForm>) -> Response {
    let mut mailbox = state.lock();
    if form.sx_em == "1" {
        if !mailbox.is_verified(&form.sx_fwd) {
            return (StatusCode::BAD_REQUEST, page("Unverified address", "")).into_response();
        }
        mailbox.auto_forward = Some(form.sx_fwd.to_ascii_lowercase());
    } else {
        mailbox.auto_forward = None;
    }
    see_other("/gmail/settings/fwdandpop")
}

async fn filters_page(State(state): State<AppState>) -> Html<String> {
    let mailbox = state.lock();
    let mut list = String::new();
    for filter in &mailbox.filters {
        list.push_str(&format!(
            "<li data-filter-id=\"{}\" data-filter-from=\"{}\" data-filter-forward=\"{}\">Matches: from:{} → Forward to {}</li>",
            escape(&filter.id),
            escape(filter.from.as_deref().unwrap_or_default()),
            escape(&filter.forward),
            escape(filter.from.as_deref().unwrap_or_default()),
            escape(&filter.forward),
        ));
    }
    page(
        "Filters and Blocked Addresses",
        &format!(
            "<section aria-label=\"Filters\"><ul>{list}</ul>\
             <a href=\"/gmail/settings/filters/new\" aria-label=\"Create a new filter\">Create a new filter</a></section>"
        ),
    )
}

async fn new_filter() -> Html<String> {
    page(
        "Create a new filter",
        "<form method=\"post\" action=\"/gmail/settings/filters/new/actions\">\
         <input type=\"text\" name=\"from\" aria-label=\"From\" value=\"\">\
         <input type=\"text\" name=\"has_words\" aria-label=\"Has the words\" value=\"\">\
         <button type=\"submit\" aria-label=\"Create filter\">Create filter</button></form>",
    )
}

#[derive(Deserialize)]
struct CriteriaForm {
    #[serde(default)]
    from: String,
    #[serde(default)]
    has_words: String,
}

async fn filter_actions(
    State(state): State<AppState>,
    Form(form): Form<CriteriaForm>,
) -> Html<String> {
    let mailbox = state.lock();
    let options: String = mailbox
        .addresses
        .iter()
        .filter(|a| a.verified)
        .map(|a| {
            let email = escape(&a.email);
            format!("<option value=\"{email}\">{email}</option>")
        })
        .collect();
    // Gmail offers "Forward it to" only when a confirmed address exists.
    let forward = if options.is_empty() {
        "<p>To forward, add a forwarding address first.</p>".to_string()
    } else {
        format!(
            "<input type=\"checkbox\" name=\"forward\" value=\"1\" aria-label=\"Forward it to\">\
             <select name=\"forward_to\" aria-label=\"Forward it to address\">{options}</select>"
        )
    };
    page(
        "When a message is an exact match for your search criteria",
        &format!(
            "<form method=\"post\" action=\"/gmail/settings/filters/create\">\
             <input type=\"hidden\" name=\"from\" value=\"{}\">\
             <input type=\"hidden\" name=\"has_words\" value=\"{}\">\
             {forward}\
             <button type=\"submit\" aria-label=\"Create filter\">Create filter</button></form>",
            escape(&form.from),
            escape(&form.has_words),
        ),
    )
}

#[derive(Deserialize)]
struct CreateFilterForm {
    #[serde(default)]
    from: String,
    #[serde(default)]
    forward: String,
    #[serde(default)]
    forward_to: String,
}

async fn create_filter_ui(
    State(state): State<AppState>,
    Form(form): Form<CreateFilterForm>,
) -> Response {
    let mut mailbox = state.lock();
    if mailbox.challenge(StepUpTrigger::OnCreateFilter) {
        return step_up_redirect("/gmail/settings/filters");
    }
    if form.forward != "1" || !mailbox.is_verified(&form.forward_to) {
        return (
            StatusCode::BAD_REQUEST,
            page("The filter must forward to a confirmed address", ""),
        )
            .into_response();
    }
    let id = mailbox.id();
    mailbox.filters.push(MockFilter {
        id,
        from: Some(form.from).filter(|f| !f.is_empty()),
        forward: form.forward_to.to_ascii_lowercase(),
    });
    see_other("/gmail/settings/filters")
}

#[derive(Deserialize)]
struct ContinueQuery {
    #[serde(default, rename = "continue")]
    continue_to: String,
}

/// Only local paths are followed after a challenge.
fn local_continue(raw: &str) -> &str {
    if raw.starts_with('/') && !raw.starts_with("//") {
        raw
    } else {
        "/gmail/settings/fwdandpop"
    }
}

async fn challenge(State(state): State<AppState>, Query(query): Query<ContinueQuery>) -> Response {
    let mut mailbox = state.lock();
    if mailbox.step_up_cleared {
        return see_other(local_continue(&query.continue_to));
    }
    mailbox.step_up_shown += 1;
    page(
        "Verify it's you",
        &format!(
            "<p>To continue, first verify it's you.</p>\
             <form method=\"post\" action=\"/v3/signin/challenge/pwd/complete?continue={}\">\
             <input type=\"password\" name=\"Passwd\" aria-label=\"Enter your password\">\
             <button type=\"submit\" aria-label=\"Next\">Next</button></form>",
            escape(local_continue(&query.continue_to))
        ),
    )
    .into_response()
}

async fn complete_challenge(
    State(state): State<AppState>,
    Query(query): Query<ContinueQuery>,
) -> Response {
    state.lock().step_up_cleared = true;
    see_other(local_continue(&query.continue_to))
}

async fn confirm_page(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    let known = state.lock().addresses.iter().any(|a| a.token == token);
    if !known {
        return (StatusCode::NOT_FOUND, page("Invalid confirmation link", "")).into_response();
    }
    page(
        "Confirm forwarding",
        &format!(
            "<p>Confirm forwarding mail from {}?</p>\
             <form method=\"post\" action=\"/mail-settings/vf/{}\">\
             <button type=\"submit\" aria-label=\"Confirm\">Confirm</button></form>",
            escape(&state.config.account_email),
            escape(&token)
        ),
    )
    .into_response()
}

async fn confirm(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    let mut mailbox = state.lock();
    match mailbox.addresses.iter_mut().find(|a| a.token == token) {
        Some(address) => {
            address.verified = true;
            see_other("/mail-settings/confirmed")
        }
        None => (StatusCode::NOT_FOUND, page("Invalid confirmation link", "")).into_response(),
    }
}

async fn confirmed() -> Html<String> {
    page("Confirmation Success!", "<p>Forwarding is confirmed.</p>")
}

// ---------------------------------------------------------------------------
// Gmail API
// ---------------------------------------------------------------------------

/// Who a bearer token is.
#[derive(PartialEq, Eq)]
enum Caller {
    Consumer,
    Delegated,
}

fn api_error(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "code": status.as_u16(), "message": message } })),
    )
        .into_response()
}

/// The caller of an API request, or the refusal (status and Google-style
/// message) to answer with.
fn authorize(
    state: &Shared,
    headers: &HeaderMap,
    user: &str,
) -> Result<Caller, (StatusCode, &'static str)> {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or((StatusCode::UNAUTHORIZED, "Login Required"))?;
    let caller = if token == state.config.consumer_api_token {
        Caller::Consumer
    } else if state.lock().issued_tokens.iter().any(|t| t == token) {
        Caller::Delegated
    } else {
        return Err((StatusCode::UNAUTHORIZED, "Invalid Credentials"));
    };
    if user != "me" && !user.eq_ignore_ascii_case(&state.config.account_email) {
        return Err((StatusCode::FORBIDDEN, "Delegation denied"));
    }
    Ok(caller)
}

fn delegation_required() -> Response {
    api_error(
        StatusCode::FORBIDDEN,
        "Access restricted to service accounts that have been delegated domain-wide authority",
    )
}

fn address_json(address: &MockForwardingAddress) -> Value {
    json!({
        "forwardingEmail": address.email,
        "verificationStatus": if address.verified { "accepted" } else { "pending" },
    })
}

async fn api_list_addresses(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user): Path<String>,
) -> Response {
    if let Err((status, message)) = authorize(&state, &headers, &user) {
        return api_error(status, message);
    }
    let list: Vec<Value> = state.lock().addresses.iter().map(address_json).collect();
    Json(json!({ "forwardingAddresses": list })).into_response()
}

async fn api_get_address(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((user, email)): Path<(String, String)>,
) -> Response {
    if let Err((status, message)) = authorize(&state, &headers, &user) {
        return api_error(status, message);
    }
    match state.lock().addresses.iter().find(|a| a.email.eq_ignore_ascii_case(&email)) {
        Some(address) => Json(address_json(address)).into_response(),
        None => api_error(StatusCode::NOT_FOUND, "Not Found"),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateAddressBody {
    forwarding_email: String,
}

async fn api_create_address(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user): Path<String>,
    Json(body): Json<CreateAddressBody>,
) -> Response {
    match authorize(&state, &headers, &user) {
        Err((status, message)) => return api_error(status, message),
        Ok(Caller::Consumer) => return delegation_required(),
        Ok(Caller::Delegated) => {}
    }
    if state
        .lock()
        .addresses
        .iter()
        .any(|a| a.email.eq_ignore_ascii_case(&body.forwarding_email))
    {
        return api_error(StatusCode::CONFLICT, "Already exists");
    }
    state.register(&body.forwarding_email);
    let mailbox = state.lock();
    let address = mailbox
        .addresses
        .iter()
        .find(|a| a.email.eq_ignore_ascii_case(&body.forwarding_email))
        .map(address_json)
        .unwrap_or(Value::Null);
    Json(address).into_response()
}

async fn api_delete_address(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((user, email)): Path<(String, String)>,
) -> Response {
    match authorize(&state, &headers, &user) {
        Err((status, message)) => return api_error(status, message),
        Ok(Caller::Consumer) => return delegation_required(),
        Ok(Caller::Delegated) => {}
    }
    state.lock().addresses.retain(|a| !a.email.eq_ignore_ascii_case(&email));
    StatusCode::NO_CONTENT.into_response()
}

async fn api_get_auto(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user): Path<String>,
) -> Response {
    if let Err((status, message)) = authorize(&state, &headers, &user) {
        return api_error(status, message);
    }
    let mailbox = state.lock();
    match &mailbox.auto_forward {
        Some(to) => {
            Json(json!({ "enabled": true, "emailAddress": to, "disposition": "leaveInInbox" }))
        }
        None => Json(json!({ "enabled": false })),
    }
    .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutoBody {
    enabled: bool,
    #[serde(default)]
    email_address: Option<String>,
}

async fn api_put_auto(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user): Path<String>,
    Json(body): Json<AutoBody>,
) -> Response {
    match authorize(&state, &headers, &user) {
        Err((status, message)) => return api_error(status, message),
        Ok(Caller::Consumer) => return delegation_required(),
        Ok(Caller::Delegated) => {}
    }
    let mut mailbox = state.lock();
    mailbox.auto_forward = if body.enabled {
        body.email_address.map(|e| e.to_ascii_lowercase())
    } else {
        None
    };
    Json(json!({ "enabled": mailbox.auto_forward.is_some() })).into_response()
}

fn filter_json(filter: &MockFilter) -> Value {
    let mut criteria = json!({});
    if let Some(from) = &filter.from {
        criteria["from"] = json!(from);
    }
    json!({ "id": filter.id, "criteria": criteria, "action": { "forward": filter.forward } })
}

async fn api_list_filters(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user): Path<String>,
) -> Response {
    if let Err((status, message)) = authorize(&state, &headers, &user) {
        return api_error(status, message);
    }
    let list: Vec<Value> = state.lock().filters.iter().map(filter_json).collect();
    if list.is_empty() {
        // The real API omits the field when there are no filters.
        return Json(json!({})).into_response();
    }
    Json(json!({ "filter": list })).into_response()
}

async fn api_create_filter(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err((status, message)) = authorize(&state, &headers, &user) {
        return api_error(status, message);
    }
    let forward = body["action"]["forward"].as_str().unwrap_or_default().to_string();
    let mut mailbox = state.lock();
    if !mailbox.is_verified(&forward) {
        return api_error(StatusCode::BAD_REQUEST, "Unverified forwarding address");
    }
    let id = mailbox.id();
    let filter = MockFilter {
        id,
        from: body["criteria"]["from"].as_str().filter(|s| !s.is_empty()).map(str::to_string),
        forward: forward.to_ascii_lowercase(),
    };
    let value = filter_json(&filter);
    mailbox.filters.push(filter);
    Json(value).into_response()
}

#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    assertion: String,
}

#[derive(Deserialize)]
struct AssertionClaims {
    iss: String,
    sub: String,
    scope: String,
}

async fn token(State(state): State<AppState>, Form(form): Form<TokenForm>) -> Response {
    let refuse = |reason: &str| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_grant", "error_description": reason })),
        )
            .into_response()
    };
    if form.grant_type != "urn:ietf:params:oauth:grant-type:jwt-bearer" {
        return refuse("unsupported grant type");
    }
    let Some(delegation) = &state.config.workspace else {
        return refuse("no service account is delegated for this mailbox");
    };
    let key = match jsonwebtoken::DecodingKey::from_rsa_pem(
        SERVICE_ACCOUNT_TEST_PUBLIC_KEY_PEM.as_bytes(),
    ) {
        Ok(key) => key,
        Err(_) => return refuse("fixture key unreadable"),
    };
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
    validation.set_audience(&[format!("{}/oauth2/token", state.base)]);
    validation.set_issuer(&[delegation.client_email.as_str()]);
    let claims = match jsonwebtoken::decode::<AssertionClaims>(&form.assertion, &key, &validation) {
        Ok(data) => data.claims,
        Err(error) => return refuse(&format!("invalid assertion: {error}")),
    };
    if claims.iss != delegation.client_email
        || !claims.sub.eq_ignore_ascii_case(&state.config.account_email)
    {
        return refuse("the service account may not act as this user");
    }
    let scopes: Vec<&str> = claims.scope.split_whitespace().collect();
    if !scopes.contains(&SCOPE_SETTINGS_BASIC) || !scopes.contains(&SCOPE_SETTINGS_SHARING) {
        return refuse("the delegation does not grant the Gmail settings scopes");
    }
    let token = format!("ws-token-{}", uuid_like());
    state.lock().issued_tokens.push(token.clone());
    Json(json!({ "access_token": token, "expires_in": 3600, "token_type": "Bearer" }))
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_criteria_match_like_gmail() {
        assert!(criterion_matches(
            "mail.anthropic.com",
            "mail.anthropic.com"
        ));
        assert!(criterion_matches("anthropic.com", "mail.anthropic.com"));
        assert!(criterion_matches(
            "{a.example mail.anthropic.com}",
            "mail.anthropic.com"
        ));
        assert!(!criterion_matches("mail.anthropic.com", "anthropic.com"));
        assert!(!criterion_matches(
            "mail.anthropic.com",
            "notmail.anthropic.com.example"
        ));
    }
}
