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
//! * **Settings UI** (server-rendered, no JavaScript), with the page
//!   structure and visible labels of Gmail's settings
//!   (`specs/Email-Login-Link-Forwarding.md` § 4, "Reading the settings
//!   pages"): `<label>` elements, `<input type="submit" value="…">`
//!   controls, a `Forwarding` region whose rows hold "Add a forwarding
//!   address", each pending address next to "Re-send email", and the
//!   "Disable forwarding" / "Forward a copy of incoming mail to" radio group
//!   with the combobox of confirmed addresses; the add dialog, whose "Next"
//!   opens the confirmation (Proceed, then the "OK" notice) as a popup window
//!   (a form with a `target`, which the hermetic `FormBrowser` follows in
//!   place); and a `Filters` region whose rows read "Matches: from:(…)" /
//!   "Do this: Forward to …", with "Create a new filter", the From criterion
//!   and the "Forward it to" action, which lists confirmed addresses only.
//!   It renders **no** `data-*` state attribute, so no reader can depend on
//!   markup only the mock has; the playbook's `GmailUiLocators` read it by
//!   role, accessible name and text, as they read Gmail.
//! * **Sign-in**: a signed-out session ([`WebmailHandle::sign_out`], as a
//!   throw-away browser profile starts) is redirected from every settings page
//!   to a "Sign in" page under `/v3/signin/identifier`.
//! * **Step-up**: a scripted trigger ([`StepUpTrigger`]) answers the chosen
//!   action with a redirect to a "Verify it's you" page under
//!   `/v3/signin/challenge/pwd` and does **not** apply it, like Google. The
//!   challenge (and the sign-in) clears when the human completes it (the
//!   page's form, or [`WebmailHandle::complete_step_up`] /
//!   [`WebmailHandle::complete_sign_in`] standing in for the operator); the
//!   page then redirects to its `continue` URL. Both pages reload themselves
//!   every second (`<meta http-equiv="refresh">`), so a real browser window
//!   moves on once the stand-in completes it over HTTP, as it would once the
//!   person completed it in the window.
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
//!
//! The part B providers have their own mocks in the submodules, built from
//! the same page helpers: [`outlook`] (Outlook on the web, Microsoft Graph
//! and the device-code sign-in) and [`yahoo`] (Yahoo Mail's settings and
//! filter editor); the part C providers too: [`fastmail`] (Fastmail's Filters
//! & Rules) and [`proton`] (Proton Mail's Forward and auto-reply settings). Tier 2 (part T2A) has
//! [`custom`]: a custom corporate web-mail that no playbook knows.

pub mod custom;
pub mod fastmail;
pub mod outlook;
pub mod proton;
pub mod yahoo;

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
    include_str!("../../fixtures/webmail-service-account-test-key.pem");
/// Its public key, which the mock token endpoint verifies assertions with.
pub const SERVICE_ACCOUNT_TEST_PUBLIC_KEY_PEM: &str =
    include_str!("../../fixtures/webmail-service-account-test-key.pub.pem");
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

/// A settings tab of the mock, for [`WebmailHandle::inject_row`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    /// Forwarding and POP/IMAP (the `Forwarding` region).
    Forwarding,
    /// Filters and Blocked Addresses (the `Filters` region).
    Filters,
}

/// Why a message is in the outbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundKind {
    /// A provider's forwarding confirmation to a new forwarding address.
    ForwardingConfirmation,
    /// A copy of incoming mail forwarded by a filter or forward-all.
    Forwarded,
    /// A non-delivery report to the mailbox owner (part B: a Microsoft 365
    /// tenant that blocks external forwarding).
    Bounce,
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
    /// Whether the browser session is signed in (true unless a test signs
    /// it out, as a throw-away browser profile starts).
    signed_in: bool,
    sign_in_shown: u32,
    injected_rows: Vec<(SettingsTab, String)>,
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

    /// The rows a test injected into `tab`'s region.
    fn injected(&self, tab: SettingsTab) -> String {
        self.injected_rows
            .iter()
            .filter(|(t, _)| *t == tab)
            .map(|(_, row)| row.as_str())
            .collect()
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

    /// Sign the browser session out: every settings page then redirects to
    /// the sign-in page, as Gmail does for a browser profile that is not
    /// signed in (the throw-away profile of the visible-window backend).
    pub fn sign_out(&self) {
        self.shared.lock().signed_in = false;
    }

    /// Append the raw markup `row` (a `<tr>…</tr>`, or any markup) to the
    /// table of `tab`'s region: how a test simulates Gmail's pages drifting
    /// from what the playbook understands (a filter row it cannot parse, an
    /// address shown in an unexpected place, a duplicated control).
    pub fn inject_row(&self, tab: SettingsTab, row: &str) {
        self.shared.lock().injected_rows.push((tab, row.to_string()));
    }

    /// The operator signs in in the window.
    pub fn complete_sign_in(&self) {
        self.shared.lock().signed_in = true;
    }

    /// How many times the sign-in page was served to a signed-out session.
    pub fn sign_in_pages_served(&self) -> u32 {
        self.shared.lock().sign_in_shown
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
        .route("/gmail/settings/fwdandpop/resend", post(resend))
        .route("/gmail/settings/fwdandpop/save", post(save_forwarding))
        .route("/mail-settings/fwd/confirm", post(add_confirm_popup))
        .route("/mail-settings/fwd/proceed", post(add_proceed))
        .route("/gmail/settings/filters", get(filters_page))
        .route("/gmail/settings/filters/new", get(new_filter))
        .route("/gmail/settings/filters/new/actions", post(filter_actions))
        .route("/gmail/settings/filters/create", post(create_filter_ui))
        .route("/v3/signin/identifier", get(sign_in_page))
        .route("/v3/signin/identifier/complete", post(complete_sign_in))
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

/// A page whose `<h1>` is `title`.
fn page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body><h1>{title}</h1>{body}</body></html>"
    ))
}

/// A page that reloads itself every second, the way a browser window
/// showing a sign-in or challenge page moves on once the person completes it
/// (the test stands in for the person over HTTP; module documentation).
fn refreshing_page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"refresh\" content=\"1\"><title>{title}</title></head>\
         <body><h1>{title}</h1>{body}</body></html>"
    ))
}

/// The settings shell: the `Settings` heading and the tab links.
fn settings_page(body: &str) -> Html<String> {
    page(
        "Settings",
        &format!(
            "<nav aria-label=\"Settings tabs\">\
             <a href=\"/gmail/settings/fwdandpop\">Forwarding and POP/IMAP</a> \
             <a href=\"/gmail/settings/filters\">Filters and Blocked Addresses</a></nav>{body}"
        ),
    )
}

fn see_other(location: &str) -> Response {
    Redirect::to(location).into_response()
}

/// `continue_to` with every character outside the path alphabet escaped, for
/// a `continue` query parameter.
fn continue_param(continue_to: &str) -> String {
    continue_to
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

fn step_up_redirect(continue_to: &str) -> Response {
    see_other(&format!(
        "/v3/signin/challenge/pwd?continue={}",
        continue_param(continue_to)
    ))
}

/// The redirect to the sign-in page when the session is signed out.
fn require_sign_in(state: &Shared, continue_to: &str) -> Option<Response> {
    if state.lock().signed_in {
        return None;
    }
    Some(see_other(&format!(
        "/v3/signin/identifier?continue={}",
        continue_param(continue_to)
    )))
}

const FWDANDPOP: &str = "/gmail/settings/fwdandpop";
const FILTERS: &str = "/gmail/settings/filters";

async fn fwdandpop(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FWDANDPOP) {
        return redirect;
    }
    let mailbox = state.lock();
    let mut rows = String::from(
        "<tr><td><form method=\"post\" action=\"/gmail/settings/fwdandpop/add-start\">\
         <input type=\"submit\" value=\"Add a forwarding address\"></form></td></tr>",
    );
    // A pending address: Gmail names it next to "Verify" and "Re-send email".
    for address in mailbox.addresses.iter().filter(|a| !a.verified) {
        let email = escape(&address.email);
        rows.push_str(&format!(
            "<tr><td>Verify <b>{email}</b> \
             <form method=\"post\" action=\"/gmail/settings/fwdandpop/resend\">\
             <input type=\"hidden\" name=\"address\" value=\"{email}\">\
             <button type=\"submit\">Re-send email</button></form></td></tr>"
        ));
    }
    // The forwarding options appear once a confirmed address exists; the
    // combobox offers confirmed addresses only.
    let confirmed: Vec<&MockForwardingAddress> =
        mailbox.addresses.iter().filter(|a| a.verified).collect();
    if !confirmed.is_empty() {
        let forward_all = mailbox.auto_forward.is_some();
        let options: String = confirmed
            .iter()
            .map(|address| {
                let selected = if mailbox.auto_forward.as_deref() == Some(address.email.as_str()) {
                    " selected"
                } else {
                    ""
                };
                let email = escape(&address.email);
                format!("<option value=\"{email}\"{selected}>{email}</option>")
            })
            .collect();
        let (off, on) = if forward_all {
            ("", " checked")
        } else {
            (" checked", "")
        };
        rows.push_str(&format!(
            "<tr><td><form method=\"post\" action=\"/gmail/settings/fwdandpop/save\">\
             <div><input type=\"radio\" id=\"sx_em_0\" name=\"sx_em\" value=\"0\"{off}>\
             <label for=\"sx_em_0\">Disable forwarding</label></div>\
             <div><input type=\"radio\" id=\"sx_em_1\" name=\"sx_em\" value=\"1\"{on}>\
             <label id=\"sx_em_1_label\" for=\"sx_em_1\">Forward a copy of incoming mail to</label> \
             <select name=\"sx_fwd\" aria-labelledby=\"sx_em_1_label\">{options}</select> \
             and keep Gmail's copy in the Inbox</div>\
             <input type=\"submit\" value=\"Save Changes\"></form></td></tr>"
        ));
    }
    rows.push_str(&mailbox.injected(SettingsTab::Forwarding));
    settings_page(&format!(
        "<section aria-labelledby=\"fwd-heading\"><h2 id=\"fwd-heading\">Forwarding</h2>\
         <table>{rows}</table></section>"
    ))
    .into_response()
}

async fn add_start(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FWDANDPOP) {
        return redirect;
    }
    // Gmail's modal dialog; its "Next" opens the confirmation in a popup
    // window on the settings-dialog origin (here a `target` form).
    settings_page(
        "<div role=\"dialog\" aria-labelledby=\"add-heading\">\
         <h2 id=\"add-heading\">Add a forwarding address</h2>\
         <form method=\"post\" action=\"/mail-settings/fwd/confirm\" target=\"_blank\">\
         <label for=\"fwd-address\">Please enter a new forwarding email address:</label>\
         <input type=\"email\" id=\"fwd-address\" name=\"address\" value=\"\">\
         <input type=\"submit\" value=\"Next\"> <a href=\"/gmail/settings/fwdandpop\">Cancel</a>\
         </form></div>",
    )
    .into_response()
}

#[derive(Deserialize)]
struct AddressForm {
    #[serde(default)]
    address: String,
}

async fn add_confirm_popup(
    State(state): State<AppState>,
    Form(form): Form<AddressForm>,
) -> Response {
    if let Some(redirect) = require_sign_in(&state, FWDANDPOP) {
        return redirect;
    }
    if state.lock().challenge(StepUpTrigger::OnAddForwardingAddress) {
        return step_up_redirect(FWDANDPOP);
    }
    if !form.address.contains('@') {
        return (StatusCode::BAD_REQUEST, page("Invalid address", "")).into_response();
    }
    let address = escape(&form.address);
    page(
        "Confirm forwarding address",
        &format!(
            "<p>Forwarding mail to {address}</p>\
             <form method=\"post\" action=\"/mail-settings/fwd/proceed\">\
             <input type=\"hidden\" name=\"address\" value=\"{address}\">\
             <input type=\"submit\" value=\"Proceed\"> <input type=\"button\" value=\"Cancel\">\
             </form>"
        ),
    )
    .into_response()
}

async fn add_proceed(State(state): State<AppState>, Form(form): Form<AddressForm>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FWDANDPOP) {
        return redirect;
    }
    if !form.address.contains('@') {
        return (StatusCode::BAD_REQUEST, page("Invalid address", "")).into_response();
    }
    state.register(&form.address);
    page(
        "Confirmation code sent",
        "<p>A confirmation code has been sent to verify permission.</p>\
         <form method=\"get\" action=\"/gmail/settings/fwdandpop\">\
         <input type=\"submit\" value=\"OK\"></form>",
    )
    .into_response()
}

async fn resend(State(state): State<AppState>, Form(form): Form<AddressForm>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FWDANDPOP) {
        return redirect;
    }
    let token = state
        .lock()
        .addresses
        .iter()
        .find(|a| !a.verified && a.email.eq_ignore_ascii_case(&form.address))
        .map(|a| a.token.clone());
    match token {
        Some(token) => {
            state.send_confirmation(&form.address, &token);
            see_other(FWDANDPOP)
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
    if let Some(redirect) = require_sign_in(&state, FWDANDPOP) {
        return redirect;
    }
    let mut mailbox = state.lock();
    if form.sx_em == "1" {
        if !mailbox.is_verified(&form.sx_fwd) {
            return (StatusCode::BAD_REQUEST, page("Unverified address", "")).into_response();
        }
        mailbox.auto_forward = Some(form.sx_fwd.to_ascii_lowercase());
    } else {
        mailbox.auto_forward = None;
    }
    see_other(FWDANDPOP)
}

async fn filters_page(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FILTERS) {
        return redirect;
    }
    let mailbox = state.lock();
    let mut rows = String::new();
    for filter in &mailbox.filters {
        // Gmail shows the criteria after "Matches:" (a `from:` term in
        // parentheses) and the actions after "Do this:".
        let criteria = match filter.from.as_deref() {
            Some(from) => format!("from:({})", escape(from)),
            None => "has:attachment".to_string(),
        };
        rows.push_str(&format!(
            "<tr><td>Matches: <b>{criteria}</b></td> \
              <td>Do this: Forward to {}</td> \
             <td><a href=\"/gmail/settings/filters\">edit</a> \
             <a href=\"/gmail/settings/filters\">delete</a></td></tr>",
            escape(&filter.forward),
        ));
    }
    rows.push_str(&mailbox.injected(SettingsTab::Filters));
    settings_page(&format!(
        "<section aria-labelledby=\"filters-heading\"><h2 id=\"filters-heading\">Filters</h2>\
         <p>The following filters are applied to all incoming mail:</p>\
         <table>{rows}</table>\
         <a href=\"/gmail/settings/filters/new\">Create a new filter</a></section>"
    ))
    .into_response()
}

async fn new_filter(State(state): State<AppState>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FILTERS) {
        return redirect;
    }
    settings_page(
        "<div role=\"dialog\" aria-label=\"Search options\">\
         <form method=\"post\" action=\"/gmail/settings/filters/new/actions\">\
         <div><label for=\"f-from\">From</label> <input type=\"text\" id=\"f-from\" name=\"from\" value=\"\"></div>\
         <div><label for=\"f-to\">To</label> <input type=\"text\" id=\"f-to\" name=\"to\" value=\"\"></div>\
         <div><label for=\"f-subject\">Subject</label> <input type=\"text\" id=\"f-subject\" name=\"subject\" value=\"\"></div>\
         <div><label for=\"f-has\">Has the words</label> <input type=\"text\" id=\"f-has\" name=\"has_words\" value=\"\"></div>\
         <input type=\"submit\" value=\"Create filter\"></form></div>",
    )
    .into_response()
}

#[derive(Deserialize)]
struct CriteriaForm {
    #[serde(default)]
    from: String,
    #[serde(default)]
    has_words: String,
}

async fn filter_actions(State(state): State<AppState>, Form(form): Form<CriteriaForm>) -> Response {
    if let Some(redirect) = require_sign_in(&state, FILTERS) {
        return redirect;
    }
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
        "<div>Forward it to <a href=\"/gmail/settings/fwdandpop\">add forwarding address</a></div>"
            .to_string()
    } else {
        format!(
            "<div><input type=\"checkbox\" id=\"a-forward\" name=\"forward\" value=\"1\">\
             <label id=\"a-forward-label\" for=\"a-forward\">Forward it to</label> \
             <select name=\"forward_to\" aria-labelledby=\"a-forward-label\">{options}</select></div>"
        )
    };
    settings_page(&format!(
        "<div role=\"dialog\" aria-label=\"Filter actions\">\
         <p>When a message is an exact match for your search criteria:</p>\
         <form method=\"post\" action=\"/gmail/settings/filters/create\">\
         <input type=\"hidden\" name=\"from\" value=\"{}\">\
         <input type=\"hidden\" name=\"has_words\" value=\"{}\">\
         <div><input type=\"checkbox\" id=\"a-archive\" name=\"archive\" value=\"1\">\
         <label for=\"a-archive\">Skip the Inbox (Archive it)</label></div>\
         {forward}\
         <input type=\"submit\" value=\"Create filter\"></form></div>",
        escape(&form.from),
        escape(&form.has_words),
    ))
    .into_response()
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
    if let Some(redirect) = require_sign_in(&state, FILTERS) {
        return redirect;
    }
    let mut mailbox = state.lock();
    if mailbox.challenge(StepUpTrigger::OnCreateFilter) {
        return step_up_redirect(FILTERS);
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
    see_other(FILTERS)
}

#[derive(Deserialize)]
struct ContinueQuery {
    #[serde(default, rename = "continue")]
    continue_to: String,
}

/// Only local paths are followed after a sign-in or a challenge.
fn local_continue(raw: &str) -> &str {
    if raw.starts_with('/') && !raw.starts_with("//") {
        raw
    } else {
        FWDANDPOP
    }
}

async fn sign_in_page(
    State(state): State<AppState>,
    Query(query): Query<ContinueQuery>,
) -> Response {
    let mut mailbox = state.lock();
    if mailbox.signed_in {
        return see_other(local_continue(&query.continue_to));
    }
    mailbox.sign_in_shown += 1;
    refreshing_page(
        "Sign in",
        &format!(
            "<p>to continue to Gmail</p>\
             <form method=\"post\" action=\"/v3/signin/identifier/complete?continue={}\">\
             <label for=\"identifier\">Email or phone</label>\
             <input type=\"email\" id=\"identifier\" name=\"identifier\" value=\"\">\
             <input type=\"submit\" value=\"Next\"></form>",
            continue_param(local_continue(&query.continue_to))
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

async fn challenge(State(state): State<AppState>, Query(query): Query<ContinueQuery>) -> Response {
    let mut mailbox = state.lock();
    if mailbox.step_up_cleared {
        return see_other(local_continue(&query.continue_to));
    }
    mailbox.step_up_shown += 1;
    refreshing_page(
        "Verify it's you",
        &format!(
            "<p>To continue, first verify it's you.</p>\
             <form method=\"post\" action=\"/v3/signin/challenge/pwd/complete?continue={}\">\
             <label for=\"password\">Enter your password</label>\
             <input type=\"password\" id=\"password\" name=\"Passwd\">\
             <input type=\"submit\" value=\"Next\"></form>",
            continue_param(local_continue(&query.continue_to))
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
             <input type=\"submit\" value=\"Confirm\"></form>",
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
