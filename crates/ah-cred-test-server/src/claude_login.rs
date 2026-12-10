// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hermetic mock of Claude's passwordless email sign-in, for the live Claude
//! email-login driver of Credential-Automation M23 / CM5
//! (`specs/Email-Login-Link-Forwarding.md` § "Claude Email-Login Driver
//! (CM5)", "Testing the driver").
//!
//! # What it models
//!
//! The shape the [Per-Provider Login Email Survey] records for Anthropic: the
//! sign-in page takes an email address, mails a **magic link and a 6-digit
//! verification code**, and shows a code-entry page on the requesting browser.
//! A link opened in the browser context that requested it signs that context
//! in; a link opened in a *different* context does not, and shows a code to
//! enter on the requesting page instead.
//!
//! * `GET /login` sets the browser-context cookie [`CONTEXT_COOKIE`] when the
//!   request carries none, and renders the sign-in page (an "Email" field and
//!   a "Continue with email" button) — or, when this context has a pending
//!   sign-in, the code-entry page ("Check your email", a "Verification code"
//!   field, a "Verify" button and "Use a different email", which starts over).
//!   A signed-in context is sent to `/new`, unless the page is the
//!   re-authentication page (`/login?reauth=1`), which claude.ai shows a
//!   signed-in browser when its authorize page wants a fresh sign-in.
//! * `POST /login/email` records a pending sign-in for the context and "mails"
//!   the sign-in message ([`SignInMail`]) into the outbox
//!   ([`ClaudeLoginHandle::take_outbox`]); the test harness delivers it to the
//!   account's email channel, as the account's mail provider and its
//!   sender-scoped forwarding filter would. The answer is the code-entry page.
//! * `GET /magic-link?token=…` signs the context in when it is the requesting
//!   one (session cookie [`SESSION_COOKIE`], a redirect to `/new`); for any
//!   other context ([`LinkContext::AlwaysForeign`] forces it) it renders "Use
//!   this code to sign in" with the code in a heading, and consumes nothing.
//! * `POST /login/verify` takes the code from the context's pending sign-in;
//!   a wrong code renders the code page again with "That code didn't work".
//! * `GET /new` is the signed-in page ("How can I help you today?"), or a
//!   redirect to `/login` without a valid session.
//! * **Human check**: [`ClaudeLoginHandle::require_human_check`] makes the
//!   sign-in page redirect to a Cloudflare-style interstitial ("Verify you are
//!   human") that reloads itself every second until
//!   [`ClaudeLoginHandle::complete_human_check`] (standing in for the person
//!   in the window) clears it. Nothing on it can be solved by a client.
//!
//! Every page renders the labels and accessible names the driver's
//! `ClaudeSignInLocators` read and **no** `data-*` attribute, so the driver
//! reads the mock as it reads claude.ai. Counters
//! ([`ClaudeLoginHandle::stats`]) let tests check what happened — mail
//! requests, link and code uses, sign-ins — without reading a secret.
//!
//! Every value is invented; nothing leaves loopback.
//!
//! [Per-Provider Login Email Survey]: ../../../specs/Email-Login-Link-Forwarding.md

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::{
    Form, Router,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use tokio::sync::mpsc;

/// The browser-context cookie (which browser asked for the sign-in).
pub const CONTEXT_COOKIE: &str = "anthropic-device-id";
/// The signed-in session cookie.
pub const SESSION_COOKIE: &str = "sessionKey";
/// The default sender of the sign-in mail (the `claude` sender profile's
/// domain).
pub const DEFAULT_SENDER: &str = "no-reply@mail.anthropic.com";
/// The subject of the sign-in mail.
pub const SIGN_IN_SUBJECT: &str = "Secure link to log in to Claude";

/// What the sign-in mail carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MailShape {
    /// A magic link and a 6-digit code (Claude's shape).
    #[default]
    LinkAndCode,
    /// A magic link only.
    LinkOnly,
    /// A 6-digit code only.
    CodeOnly,
}

/// How the magic link treats the browser that opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkContext {
    /// The requesting context is signed in; any other gets the code page.
    #[default]
    SameContextSignsIn,
    /// Every context gets the "use this code" page (the provider decided the
    /// link was opened elsewhere).
    AlwaysForeign,
    /// claude.ai's live shape (sampled 2026-12-10, m1-mini): every context,
    /// the requesting one included, gets "Use verification code to
    /// continue" with the code and a "Sign in here instead" button, which
    /// signs the opening context in (`POST /magic-link/sign-in-here`).
    CodePageWithSignInHere,
}

/// The mock's behaviour.
#[derive(Debug, Clone)]
pub struct ClaudeLoginConfig {
    /// The `From:` of the sign-in mail.
    pub sender: String,
    /// What the mail carries.
    pub mail_shape: MailShape,
    /// How the link treats the opening browser.
    pub link_context: LinkContext,
    /// Whether a sign-in request mails anything (`false` models mail that
    /// never arrives).
    pub send_mail: bool,
    /// The base of the magic link (default: the mock's own origin). A test
    /// sets another origin to model a link that points off the site.
    pub link_base: Option<String>,
    /// When set, a valid magic link answers with a redirect to this URL
    /// (consuming nothing), modelling a link on the site that leads off it.
    pub link_redirect: Option<String>,
}

impl Default for ClaudeLoginConfig {
    fn default() -> Self {
        Self {
            sender: DEFAULT_SENDER.to_string(),
            mail_shape: MailShape::LinkAndCode,
            link_context: LinkContext::SameContextSignsIn,
            send_mail: true,
            link_base: None,
            link_redirect: None,
        }
    }
}

/// One sign-in mail the mock "sent".
#[derive(Clone)]
pub struct SignInMail {
    /// The envelope recipient (the account's address).
    pub to: String,
    /// The `From:` address.
    pub from: String,
    /// The subject.
    pub subject: String,
    /// The plain-text body (carries the link and/or the code).
    pub body: String,
    /// The magic link it carries, if any (tests compare against it; never
    /// printed).
    pub link: Option<String>,
    /// The code it carries.
    pub code: String,
}

impl std::fmt::Debug for SignInMail {
    // The link and the code are bearer secrets: lengths only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignInMail")
            .field("from", &self.from)
            .field("subject", &self.subject)
            .field("has_link", &self.link.is_some())
            .finish_non_exhaustive()
    }
}

/// What happened at the mock (no secret).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeLoginStats {
    /// Sign-in mails requested (`POST /login/email`).
    pub mail_requests: u32,
    /// Magic links opened by the requesting context (signed in).
    pub link_sign_ins: u32,
    /// Magic links opened by another context (the code page shown).
    pub foreign_link_opens: u32,
    /// Unknown or used links opened.
    pub rejected_links: u32,
    /// Correct codes entered (signed in).
    pub code_sign_ins: u32,
    /// Wrong codes entered.
    pub rejected_codes: u32,
    /// Signed-in page loads with a valid session.
    pub signed_in_page_loads: u32,
    /// Human-check interstitials served.
    pub human_check_pages: u32,
    /// Valid magic links answered with the configured off-site redirect.
    pub redirected_links: u32,
    /// Sign-ins by "Sign in here instead" on the link's code page.
    pub sign_in_here: u32,
}

#[derive(Debug, Clone)]
struct PendingSignIn {
    email: String,
    token: String,
    code: String,
}

#[derive(Default)]
struct MockState {
    config: ClaudeLoginConfig,
    /// Pending sign-ins by browser context.
    pending: HashMap<String, PendingSignIn>,
    /// Valid sessions (session value -> account address).
    sessions: HashMap<String, String>,
    human_check: bool,
    stats: ClaudeLoginStats,
}

struct Shared {
    base: String,
    state: Mutex<MockState>,
    outbox: mpsc::UnboundedSender<SignInMail>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A running mock.
pub struct ClaudeLoginHandle {
    /// The mock's base URL (`http://127.0.0.1:<port>`).
    pub base: String,
    shared: Arc<Shared>,
    outbox: Mutex<Option<mpsc::UnboundedReceiver<SignInMail>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ClaudeLoginHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ClaudeLoginHandle {
    /// The sign-in mails the mock sends, once.
    pub fn take_outbox(&self) -> mpsc::UnboundedReceiver<SignInMail> {
        self.outbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("the outbox is taken once")
    }

    /// Replace the mock's behaviour.
    pub fn configure(&self, config: ClaudeLoginConfig) {
        self.shared.lock().config = config;
    }

    /// Make the sign-in page show the human check until it is completed.
    pub fn require_human_check(&self) {
        self.shared.lock().human_check = true;
    }

    /// The person in the window completed the human check.
    pub fn complete_human_check(&self) {
        self.shared.lock().human_check = false;
    }

    /// Sign every context out (the session expired at the provider).
    pub fn expire_sessions(&self) {
        let mut state = self.shared.lock();
        state.sessions.clear();
        state.pending.clear();
    }

    /// What happened so far.
    pub fn stats(&self) -> ClaudeLoginStats {
        self.shared.lock().stats.clone()
    }

    /// The number of signed-in sessions.
    pub fn session_count(&self) -> usize {
        self.shared.lock().sessions.len()
    }

    /// A probe of [`Self::session_count`] that outlives a borrow of the
    /// handle (it holds the mock's state, not the server task).
    pub fn session_probe(&self) -> impl Fn() -> usize + Send + Sync + 'static {
        let shared = Arc::clone(&self.shared);
        move || shared.lock().sessions.len()
    }

    /// The session cookie values (tests check none of them appears in a log).
    pub fn session_values(&self) -> Vec<String> {
        self.shared.lock().sessions.keys().cloned().collect()
    }
}

/// Start the mock on `addr` (use port 0).
pub async fn serve_claude_login(
    addr: SocketAddr,
    config: ClaudeLoginConfig,
) -> anyhow::Result<ClaudeLoginHandle> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let base = format!("http://{}", listener.local_addr()?);
    let (tx, rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        base: base.clone(),
        state: Mutex::new(MockState {
            config,
            ..MockState::default()
        }),
        outbox: tx,
    });
    let router = Router::new()
        .route("/login", get(login_page))
        .route("/login/email", post(request_mail))
        .route("/login/verify", post(verify_code))
        .route("/login/restart", post(restart))
        .route("/magic-link", get(magic_link))
        .route("/magic-link/sign-in-here", post(sign_in_here))
        .route("/challenge", get(challenge))
        .route("/new", get(signed_in_page))
        .with_state(Arc::clone(&shared));
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(ClaudeLoginHandle {
        base,
        shared,
        outbox: Mutex::new(Some(rx)),
        task,
    })
}

type AppState = Arc<Shared>;

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    OsRng.fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn random_code() -> String {
    format!("{:06}", OsRng.next_u32() % 1_000_000)
}

fn escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.to_string())
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body><main><h1>{title}</h1>{body}</main></body></html>"
    )
}

/// The browser context of a request, and a `Set-Cookie` for a new one.
fn context_of(headers: &HeaderMap) -> (String, Option<HeaderValue>) {
    match cookie(headers, CONTEXT_COOKIE) {
        Some(context) => (context, None),
        None => {
            let context = random_hex(16);
            let set = HeaderValue::from_str(&format!(
                "{CONTEXT_COOKIE}={context}; Path=/; SameSite=Lax; Max-Age=31536000"
            ))
            .ok();
            (context, set)
        }
    }
}

fn with_cookie(mut response: Response, set: Option<HeaderValue>) -> Response {
    if let Some(value) = set {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

fn signed_in(state: &MockState, headers: &HeaderMap) -> bool {
    cookie(headers, SESSION_COOKIE).is_some_and(|session| state.sessions.contains_key(&session))
}

fn sign_in_form() -> String {
    "<form method=\"post\" action=\"/login/email\">\
       <label for=\"email\">Email</label>\
       <input id=\"email\" name=\"email\" type=\"email\" autocomplete=\"email\">\
       <button type=\"submit\">Continue with email</button>\
     </form>"
        .to_string()
}

fn code_form(notice: Option<&str>) -> String {
    let notice = notice.map(|n| format!("<h2>{n}</h2>")).unwrap_or_default();
    format!(
        "{notice}<p>We sent a sign-in link and a verification code to your email.</p>\
         <form method=\"post\" action=\"/login/verify\">\
           <label for=\"code\">Verification code</label>\
           <input id=\"code\" name=\"code\" type=\"text\" inputmode=\"numeric\" \
                  autocomplete=\"one-time-code\">\
           <button type=\"submit\">Verify</button>\
         </form>\
         <form method=\"post\" action=\"/login/restart\">\
           <button type=\"submit\">Use a different email</button>\
         </form>"
    )
}

/// `GET /login`'s query: `reauth=1` asks a signed-in context to sign in
/// again.
#[derive(Deserialize, Default)]
struct LoginQuery {
    #[serde(default)]
    reauth: Option<String>,
}

async fn login_page(
    State(shared): State<AppState>,
    Query(query): Query<LoginQuery>,
    headers: HeaderMap,
) -> Response {
    let (context, set) = context_of(&headers);
    let reauth = query.reauth.as_deref() == Some("1");
    let state = shared.lock();
    if state.human_check {
        drop(state);
        return with_cookie(
            Redirect::to("/challenge?continue=/login").into_response(),
            set,
        );
    }
    if signed_in(&state, &headers) && !reauth {
        return with_cookie(Redirect::to("/new").into_response(), set);
    }
    let body = if state.pending.contains_key(&context) {
        page("Check your email", &code_form(None))
    } else {
        page("Log in to Claude", &sign_in_form())
    };
    with_cookie(Html(body).into_response(), set)
}

#[derive(Deserialize)]
struct EmailForm {
    #[serde(default)]
    email: String,
}

async fn request_mail(
    State(shared): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<EmailForm>,
) -> Response {
    let (context, set) = context_of(&headers);
    let email = form.email.trim().to_string();
    if !email.contains('@') {
        return with_cookie(
            Html(page(
                "Log in to Claude",
                &format!("<h2>Enter a valid email address</h2>{}", sign_in_form()),
            ))
            .into_response(),
            set,
        );
    }
    let mut state = shared.lock();
    state.stats.mail_requests += 1;
    let pending = PendingSignIn {
        email: email.clone(),
        token: random_hex(16),
        code: random_code(),
    };
    let link_base = state.config.link_base.clone().unwrap_or_else(|| shared.base.clone());
    let link = format!("{link_base}/magic-link?token={}", pending.token);
    let (body, mailed_link) = match state.config.mail_shape {
        MailShape::LinkAndCode => (
            format!(
                "Click the link below to sign in to Claude.\n\n{link}\n\nOr enter this \
                 verification code on the sign-in page: {}\n\nThis link expires in 1 hour.",
                pending.code
            ),
            Some(link),
        ),
        MailShape::LinkOnly => (
            format!(
                "Click the link below to sign in to Claude.\n\n{link}\n\nThis link expires in \
                 1 hour."
            ),
            Some(link),
        ),
        MailShape::CodeOnly => (
            format!(
                "Enter this verification code on the sign-in page: {}\n\nIt expires in 1 hour.",
                pending.code
            ),
            None,
        ),
    };
    if state.config.send_mail {
        let _ = shared.outbox.send(SignInMail {
            to: email,
            from: state.config.sender.clone(),
            subject: SIGN_IN_SUBJECT.to_string(),
            body,
            link: mailed_link,
            code: pending.code.clone(),
        });
    }
    state.pending.insert(context, pending);
    with_cookie(
        Html(page("Check your email", &code_form(None))).into_response(),
        set,
    )
}

/// Sign `context` in: a new session cookie and the signed-in page.
fn sign_in(state: &mut MockState, context: &str, set: Option<HeaderValue>) -> Response {
    let Some(pending) = state.pending.remove(context) else {
        return with_cookie(Redirect::to("/login").into_response(), set);
    };
    let session = random_hex(24);
    state.sessions.insert(session.clone(), pending.email);
    let mut response = with_cookie(Redirect::to("/new").into_response(), set);
    if let Ok(value) = HeaderValue::from_str(&format!(
        "{SESSION_COOKIE}={session}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000"
    )) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

#[derive(Deserialize)]
struct LinkQuery {
    #[serde(default)]
    token: String,
}

async fn magic_link(
    State(shared): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<LinkQuery>,
) -> Response {
    let (context, set) = context_of(&headers);
    let mut state = shared.lock();
    let owner = state
        .pending
        .iter()
        .find(|(_, pending)| !query.token.is_empty() && pending.token == query.token)
        .map(|(owner, pending)| (owner.clone(), pending.code.clone()));
    let Some((owner, code)) = owner else {
        state.stats.rejected_links += 1;
        return with_cookie(
            Html(page(
                "This link has expired",
                "<p>Request a new sign-in link from the sign-in page.</p>",
            ))
            .into_response(),
            set,
        );
    };
    if let Some(target) = state.config.link_redirect.clone() {
        state.stats.redirected_links += 1;
        return with_cookie(Redirect::to(&target).into_response(), set);
    }
    if owner == context && state.config.link_context == LinkContext::SameContextSignsIn {
        state.stats.link_sign_ins += 1;
        return sign_in(&mut state, &context, set);
    }
    state.stats.foreign_link_opens += 1;
    if state.config.link_context == LinkContext::CodePageWithSignInHere {
        return with_cookie(
            Html(page(
                "Use verification code to continue",
                &format!(
                    "<p>Enter this verification code where you first tried to sign in</p>\
                     <p>{}</p>\
                     <form method=\"post\" action=\"/magic-link/sign-in-here\">\
                       <input type=\"hidden\" name=\"token\" value=\"{}\">\
                       <button type=\"submit\">Sign in here instead</button>\
                     </form>",
                    escape(&code),
                    escape(&query.token)
                ),
            ))
            .into_response(),
            set,
        );
    }
    with_cookie(
        Html(page(
            "Use this code to sign in",
            &format!(
                "<p>This link was opened in a different browser. Enter this code on the page \
                 where you asked to sign in:</p><h2>{}</h2>",
                escape(&code)
            ),
        ))
        .into_response(),
        set,
    )
}

/// `POST /magic-link/sign-in-here`: the code page's "Sign in here instead"
/// signs the opening context in with the link's pending sign-in.
async fn sign_in_here(
    State(shared): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<LinkQuery>,
) -> Response {
    let (_, set) = context_of(&headers);
    let mut state = shared.lock();
    let owner = state
        .pending
        .iter()
        .find(|(_, pending)| !form.token.is_empty() && pending.token == form.token)
        .map(|(owner, _)| owner.clone());
    let Some(owner) = owner else {
        state.stats.rejected_links += 1;
        return with_cookie(
            Html(page(
                "This link has expired",
                "<p>Request a new sign-in link from the sign-in page.</p>",
            ))
            .into_response(),
            set,
        );
    };
    state.stats.sign_in_here += 1;
    sign_in(&mut state, &owner, set)
}

#[derive(Deserialize)]
struct CodeForm {
    #[serde(default)]
    code: String,
}

async fn verify_code(
    State(shared): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CodeForm>,
) -> Response {
    let (context, set) = context_of(&headers);
    let mut state = shared.lock();
    let matches = state
        .pending
        .get(&context)
        .is_some_and(|pending| !form.code.is_empty() && pending.code == form.code.trim());
    if matches {
        state.stats.code_sign_ins += 1;
        return sign_in(&mut state, &context, set);
    }
    state.stats.rejected_codes += 1;
    let body = if state.pending.contains_key(&context) {
        page(
            "Check your email",
            &code_form(Some("That code didn't work")),
        )
    } else {
        page("Log in to Claude", &sign_in_form())
    };
    with_cookie(Html(body).into_response(), set)
}

#[derive(Deserialize)]
struct ContinueQuery {
    #[serde(rename = "continue", default)]
    continue_to: String,
}

async fn challenge(State(shared): State<AppState>, Query(query): Query<ContinueQuery>) -> Response {
    let mut state = shared.lock();
    if !state.human_check {
        let target = if query.continue_to.starts_with('/') && !query.continue_to.starts_with("//") {
            query.continue_to
        } else {
            "/login".to_string()
        };
        return Redirect::to(&target).into_response();
    }
    state.stats.human_check_pages += 1;
    Html(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"refresh\" content=\"1\"><title>Just a moment...</title></head>\
         <body><main><h1>Verify you are human</h1>\
         <p>Complete the check in this window to continue.</p></main></body></html>"
            .to_string(),
    )
    .into_response()
}

async fn signed_in_page(State(shared): State<AppState>, headers: HeaderMap) -> Response {
    let mut state = shared.lock();
    if !signed_in(&state, &headers) {
        return Redirect::to("/login").into_response();
    }
    state.stats.signed_in_page_loads += 1;
    Html(page(
        "How can I help you today?",
        "<nav aria-label=\"Account\"><button type=\"button\">Account menu</button></nav>\
         <form><label for=\"prompt\">Message Claude</label><textarea id=\"prompt\"></textarea>\
         </form>",
    ))
    .into_response()
}

/// "Use a different email": forget this context's pending sign-in (its mail
/// stays valid for nobody) and show the sign-in form again.
async fn restart(State(shared): State<AppState>, headers: HeaderMap) -> Response {
    let (context, set) = context_of(&headers);
    shared.lock().pending.remove(&context);
    with_cookie(Redirect::to("/login").into_response(), set)
}
