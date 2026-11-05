// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser usage-page fixtures (`specs/Account-Limits-Dashboard.md`
//! § Collectors, "Rank 4: browser pages"; milestone AL13 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Stand-ins for the providers' web usage pages, which the daemon's browser
//! collector reads through `ah browser run-script` in a real browser. They
//! live under [`BASE_PATH`]: a test points `AH_BROWSER_USAGE_BASE_URL` at
//! `http://<addr>/browser-usage/`, and the usage runtime resolves every page
//! and JSON route relative to it, as it resolves them against
//! `https://claude.ai/` and the other origins in a shipped build.
//!
//! Per site:
//!
//! | Site    | Page                     | JSON route (fetched from the page)                                     |
//! | ------- | ------------------------ | ---------------------------------------------------------------------- |
//! | Claude  | `settings/usage`         | `api/organizations`, then `api/organizations/{org}/usage`              |
//! | ChatGPT | `codex/settings/usage`   | `api/auth/session` (an access token), then `backend-api/wham/usage`    |
//! | Cursor  | `dashboard`              | `api/auth/me` (a user id), then `api/usage?user=<id>`                  |
//! | Grok    | the base itself          | `POST rest/rate-limits`                                                |
//!
//! Each site answers its [`PageMode`]: the page and its JSON
//! ([`PageMode::Normal`]), the page without its JSON route
//! ([`PageMode::NoJson`], the DOM fallback; Grok then has no source), an
//! unknown layout ([`PageMode::Drifted`]) or unknown JSON
//! ([`PageMode::DriftedJson`]), a redirect to a login page
//! ([`PageMode::SignedOut`]), or a throttled JSON route
//! ([`PageMode::Throttled`], `429` with `Retry-After`) or page
//! ([`PageMode::ThrottledPage`]). The DOM meters state the same windows as
//! the JSON, so a test can show both routes read the same.
//!
//! The login page records every input event and form submission
//! ([`BrowserUsageReport::login_events`], [`BrowserUsageReport::login_submissions`]):
//! its script reports `input`, `keydown`, `change`, `focus`, `click` and
//! `submit` events synchronously, so an event a collector caused is recorded
//! before the collector's next step. A collector must leave both empty.
//!
//! Values, identifiers and the email address are invented
//! ([`BROWSER_PAGE_MARKERS`] are on the pages and in the JSON, in members a
//! parser must never keep).

use std::collections::BTreeMap;

use axum::{
    Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::AppState;

/// Where the pages live; `AH_BROWSER_USAGE_BASE_URL` is `http://<addr>` plus
/// this.
pub const BASE_PATH: &str = "/browser-usage/";

/// Invented identifiers the pages and JSON carry where no parser may keep
/// them: a test proves none reaches an error, a log or the store.
pub const BROWSER_PAGE_MARKERS: &[&str] = &[
    "browser-fixture-al13@example.test",
    "Fixture Org AL13",
    "org-fixture-al13-0001",
    "user_fixture_al13_0001",
];

/// The access token the ChatGPT session answers; the usage route requires it
/// as the bearer. Invented, and never surfaced by a collector.
pub const CHATGPT_SESSION_ACCESS_TOKEN: &str = "invented-chatgpt-web-session-al13";

/// One site of the fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSite {
    /// claude.ai.
    Claude,
    /// chatgpt.com.
    Chatgpt,
    /// cursor.com.
    Cursor,
    /// grok.com.
    Grok,
}

impl BrowserSite {
    /// The key its counts are kept under.
    pub fn as_str(self) -> &'static str {
        match self {
            BrowserSite::Claude => "claude",
            BrowserSite::Chatgpt => "chatgpt",
            BrowserSite::Cursor => "cursor",
            BrowserSite::Grok => "grok",
        }
    }
}

/// What one site answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum PageMode {
    /// The page and its JSON route.
    #[default]
    Normal,
    /// The page; its JSON route answers 404.
    NoJson,
    /// A page of an unknown layout; the JSON route answers 404.
    Drifted,
    /// The page; its JSON route answers an unknown shape.
    DriftedJson,
    /// The page redirects to the login page; the JSON routes answer 401.
    SignedOut,
    /// The page; its JSON route answers 429 with `Retry-After`.
    Throttled {
        /// The `Retry-After` seconds.
        retry_after_secs: u64,
    },
    /// The page itself answers 429.
    ThrottledPage,
    /// Milestone AL48: claude.ai as a verified account's page might look
    /// (invented, modelled on [`PageMode::Normal`]): the JSON has no
    /// `five_hour` member and no `session` entry in `limits[]`
    /// ([`claude_usage_json_verified`]), and the page draws no "Current
    /// session" bar. Other sites answer as [`PageMode::Normal`].
    Verified,
    /// [`PageMode::Verified`]'s page with its JSON route answering 404: the
    /// DOM fallback, without the "Current session" bar.
    VerifiedNoJson,
    /// Milestone AL50: the page, with its JSON carrying its windows only in
    /// `limits[]`, neither `five_hour` nor `seven_day`
    /// ([`claude_usage_json_limits_only`]; invented). Other sites answer as
    /// [`PageMode::Normal`].
    LimitsOnly,
    /// Milestone AL50: the page, with its JSON carrying an empty `limits[]`
    /// and no window member ([`claude_usage_json_limits_empty`]): "no
    /// subscription windows". Other sites answer as [`PageMode::Normal`].
    LimitsEmpty,
}

/// What each site answers; an unset site is [`PageMode::Normal`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserUsageScript {
    /// The mode per site.
    #[serde(default)]
    pub modes: BTreeMap<BrowserSite, PageMode>,
}

impl BrowserUsageScript {
    /// This script with `site` answering `mode`.
    pub fn with(mut self, site: BrowserSite, mode: PageMode) -> Self {
        self.modes.insert(site, mode);
        self
    }
}

/// What the fixture served.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserUsageReport {
    /// Usage-page loads per site.
    pub page_loads: BTreeMap<String, u64>,
    /// JSON-route requests per site (every step of a plan counts).
    pub json_calls: BTreeMap<String, u64>,
    /// Login-page loads.
    pub login_page_loads: u64,
    /// The input events the login page saw, by type, in order.
    pub login_events: Vec<String>,
    /// Form submissions the login page received.
    pub login_submissions: u64,
}

/// The fixture's state.
#[derive(Debug, Default)]
pub(crate) struct BrowserUsageState {
    pub(crate) script: BrowserUsageScript,
    pub(crate) report: BrowserUsageReport,
}

impl BrowserUsageState {
    fn mode(&self, site: BrowserSite) -> PageMode {
        self.script.modes.get(&site).copied().unwrap_or_default()
    }
}

/// The invented resets the pages state: the 5-hour window, the week, the
/// billing cycle. Fixed instants, so the JSON and the DOM agree.
pub const FIVE_HOUR_RESET: &str = "2026-10-24T15:00:00Z";
/// The weekly reset.
pub const WEEK_RESET: &str = "2026-10-29T09:00:00Z";
/// The Cursor billing cycle's start; the cycle ends a month later.
pub const CURSOR_CYCLE_START: &str = "2026-10-01T00:00:00Z";
/// The Cursor billing cycle's end.
pub const CURSOR_CYCLE_END: &str = "2026-11-01T00:00:00Z";

/// claude.ai's usage JSON: the OAuth usage layout.
pub fn claude_usage_json() -> Value {
    json!({
        "five_hour": {"utilization": 37.0, "resets_at": FIVE_HOUR_RESET},
        "seven_day": {"utilization": 12.0, "resets_at": WEEK_RESET},
        "seven_day_opus": {"utilization": 5.0, "resets_at": WEEK_RESET},
        "seven_day_oauth_apps": null,
        "extra_usage": null,
        "organization_name": "Fixture Org AL13"
    })
}

/// claude.ai's usage JSON for a verified account with no 5-hour limit
/// (milestone AL48; invented): [`claude_usage_json`] without `five_hour`, with
/// a `limits[]` that holds the per-model weekly entry and no `session` entry.
/// How a real verified account's body looks is unconfirmed (spec Open
/// Question 25); this is the one shape the parser reads as absent.
pub fn claude_usage_json_verified() -> Value {
    let mut body = claude_usage_json();
    let members = body.as_object_mut().expect("an object");
    members.remove("five_hour");
    members.insert(
        "limits".into(),
        json!([{"kind": "weekly_scoped", "group": "weekly", "percent": 5.0,
                "resets_at": WEEK_RESET, "severity": "normal", "is_active": false,
                "scope": {"model": {"display_name": "Opus"}}}]),
    );
    body
}

/// claude.ai's usage JSON with its windows only in `limits[]` (milestone
/// AL50; invented, shape only): a `session`, a `weekly` and a per-model
/// `weekly_scoped` entry with the values of [`claude_usage_json`], and one
/// entry of a kind no parser knows, which is skipped. The layout is **U**
/// until AL50's live capture.
pub fn claude_usage_json_limits_only() -> Value {
    json!({
        "limits": [
            {"kind": "session", "group": "session", "percent": 37.0,
             "resets_at": FIVE_HOUR_RESET, "severity": "normal", "is_active": true,
             "scope": null},
            {"kind": "weekly", "group": "weekly", "percent": 12.0,
             "resets_at": WEEK_RESET, "severity": "normal", "is_active": false,
             "scope": null},
            {"kind": "weekly_scoped", "group": "weekly", "percent": 5.0,
             "resets_at": WEEK_RESET, "severity": "normal", "is_active": false,
             "scope": {"model": {"display_name": "Opus"}}},
            {"kind": "fixture_unknown_kind", "group": "fixture", "percent": 99.0,
             "resets_at": WEEK_RESET, "severity": "normal", "is_active": false,
             "scope": null}
        ],
        "organization_name": "Fixture Org AL13"
    })
}

/// claude.ai's usage JSON with an empty `limits[]` and no window member
/// (milestone AL50; invented): "no subscription windows".
pub fn claude_usage_json_limits_empty() -> Value {
    json!({"limits": [], "organization_name": "Fixture Org AL13"})
}

/// chatgpt.com's `/backend-api/wham/usage`.
pub fn chatgpt_usage_json() -> Value {
    let five_hour_reset = 1_792_854_000; // 2026-10-24T15:00:00Z
    let week_reset = 1_793_264_400; // 2026-10-29T09:00:00Z
    json!({
        "plan_type": "plus",
        "email": "browser-fixture-al13@example.test",
        "rate_limit": {
            "allowed": true,
            "limit_reached": false,
            "primary_window": {"used_percent": 23, "limit_window_seconds": 18000,
                               "reset_at": five_hour_reset},
            "secondary_window": {"used_percent": 47, "limit_window_seconds": 604800,
                                 "reset_at": week_reset}
        },
        "credits": null,
        "additional_rate_limits": []
    })
}

/// cursor.com's `/api/usage`.
pub fn cursor_usage_json() -> Value {
    json!({
        "gpt-4": {"numRequests": 120, "numRequestsTotal": 131, "numTokens": 98000,
                  "maxRequestUsage": 500, "maxTokenUsage": null},
        "gpt-3.5-turbo": {"numRequests": 4, "numRequestsTotal": 4, "numTokens": 1200,
                          "maxRequestUsage": null, "maxTokenUsage": null},
        "startOfMonth": CURSOR_CYCLE_START,
        "userId": "user_fixture_al13_0001"
    })
}

/// grok.com's `POST /rest/rate-limits`.
pub fn grok_rate_limits_json() -> Value {
    json!({"windowSizeSeconds": 7200, "remainingQueries": 15, "totalQueries": 20})
}

/// The routes, merged into [`crate::build_router`].
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/browser-usage/settings/usage", get(claude_page))
        .route("/browser-usage/codex/settings/usage", get(chatgpt_page))
        .route("/browser-usage/dashboard", get(cursor_page))
        .route("/browser-usage/", get(grok_page))
        .route("/browser-usage/login", get(login_page).post(login_submit))
        .route("/browser-usage/__fixture/login-event", post(login_event))
        .route(
            "/browser-usage/api/organizations",
            get(claude_organizations),
        )
        .route(
            "/browser-usage/api/organizations/:org/usage",
            get(claude_usage),
        )
        .route("/browser-usage/api/auth/session", get(chatgpt_session))
        .route("/browser-usage/backend-api/wham/usage", get(chatgpt_usage))
        .route("/browser-usage/api/auth/me", get(cursor_me))
        .route("/browser-usage/api/usage", get(cursor_usage))
        .route("/browser-usage/rest/rate-limits", post(grok_rate_limits))
        .route("/api/browser-usage/script", post(set_script))
        .route("/api/browser-usage/report", get(report))
}

impl AppState {
    /// Script the browser usage pages and reset what they recorded.
    pub fn set_browser_usage_script(&self, script: BrowserUsageScript) {
        self.with_browser_usage(|state| {
            state.script = script;
            state.report = BrowserUsageReport::default();
        });
    }

    /// What the browser usage pages served and recorded.
    pub fn browser_usage_report(&self) -> BrowserUsageReport {
        self.with_browser_usage(|state| state.report.clone())
    }
}

async fn set_script(
    State(app): State<AppState>,
    body: axum::Json<BrowserUsageScript>,
) -> StatusCode {
    app.set_browser_usage_script(body.0);
    StatusCode::NO_CONTENT
}

async fn report(State(app): State<AppState>) -> axum::Json<BrowserUsageReport> {
    axum::Json(app.browser_usage_report())
}

// ---------------------------------------------------------------------------
// Pages.
// ---------------------------------------------------------------------------

/// A page load of `site`: its mode, counted.
fn page_mode(app: &AppState, site: BrowserSite) -> PageMode {
    app.with_browser_usage(|state| {
        *state.report.page_loads.entry(site.as_str().to_string()).or_default() += 1;
        state.mode(site)
    })
}

fn page(site: BrowserSite, mode: PageMode, meters: &str) -> Response {
    match mode {
        PageMode::SignedOut => Redirect::to("/browser-usage/login").into_response(),
        PageMode::ThrottledPage => (
            StatusCode::TOO_MANY_REQUESTS,
            Html("<html><body><h1>Too many requests</h1></body></html>"),
        )
            .into_response(),
        PageMode::Drifted => Html(format!(
            "<html><head><title>{site:?}</title></head><body><main>\
             <section class=\"usage-v9\"><span class=\"pct\">42%</span>\
             <span>browser-fixture-al13@example.test</span></section></main></body></html>"
        ))
        .into_response(),
        _ => Html(format!(
            "<html><head><title>{site:?} usage</title></head><body>\
             <header><span class=\"account\">browser-fixture-al13@example.test</span>\
             <span class=\"org\">Fixture Org AL13</span></header>\
             <main data-testid=\"usage-page\">{meters}</main></body></html>"
        ))
        .into_response(),
    }
}

async fn claude_page(State(app): State<AppState>) -> Response {
    let mode = page_mode(&app, BrowserSite::Claude);
    // Milestone AL48: a verified account's page draws no "Current session"
    // bar; its weekly meters are the same.
    let session = if matches!(mode, PageMode::Verified | PageMode::VerifiedNoJson) {
        String::new()
    } else {
        format!(
            "<div data-testid=\"usage-meter\" data-window-seconds=\"18000\" \
             aria-label=\"Current session\">5-hour session \
             <div role=\"progressbar\" aria-valuenow=\"37\" aria-valuemax=\"100\"></div>\
             <time datetime=\"{FIVE_HOUR_RESET}\">resets soon</time></div>"
        )
    };
    page(
        BrowserSite::Claude,
        mode,
        &format!(
            "{session}<div data-testid=\"usage-meter\" data-window-seconds=\"604800\" \
             aria-label=\"Weekly limit\">All models \
             <div role=\"progressbar\" aria-valuenow=\"12\" aria-valuemax=\"100\"></div>\
             <time datetime=\"{WEEK_RESET}\">resets next week</time></div>\
             <div data-testid=\"usage-meter\" data-window-seconds=\"604800\" \
             data-model=\"Opus\">Opus only \
             <div role=\"progressbar\" aria-valuenow=\"5\" aria-valuemax=\"100\"></div>\
             <time datetime=\"{WEEK_RESET}\">resets next week</time></div>"
        ),
    )
}

async fn chatgpt_page(State(app): State<AppState>) -> Response {
    let mode = page_mode(&app, BrowserSite::Chatgpt);
    page(
        BrowserSite::Chatgpt,
        mode,
        &format!(
            "<section><h2 id=\"five\">5 hour usage limit</h2>\
             <div role=\"progressbar\" aria-labelledby=\"five\" aria-valuenow=\"23\" \
             aria-valuemax=\"100\"><time datetime=\"{FIVE_HOUR_RESET}\">later</time></div>\
             </section><section><h2 id=\"week\">Weekly usage limit</h2>\
             <div role=\"progressbar\" aria-labelledby=\"week\" aria-valuenow=\"47\" \
             aria-valuemax=\"100\"><time datetime=\"{WEEK_RESET}\">next week</time></div>\
             </section>"
        ),
    )
}

async fn cursor_page(State(app): State<AppState>) -> Response {
    let mode = page_mode(&app, BrowserSite::Cursor);
    page(
        BrowserSite::Cursor,
        mode,
        &format!(
            "<div data-testid=\"usage-meter\" data-model=\"gpt-4\">Monthly fast requests \
             <progress value=\"120\" max=\"500\"></progress>\
             <time datetime=\"{CURSOR_CYCLE_END}\">cycle end</time></div>\
             <div data-testid=\"usage-meter\" data-model=\"gpt-3.5-turbo\" \
             data-messages-used=\"4\">Monthly requests, no cap \
             <time datetime=\"{CURSOR_CYCLE_END}\">cycle end</time></div>"
        ),
    )
}

async fn grok_page(State(app): State<AppState>) -> Response {
    let mode = page_mode(&app, BrowserSite::Grok);
    // grok.com shows no usage meter; its limits come from the JSON alone.
    page(
        BrowserSite::Grok,
        mode,
        "<div class=\"chat\">Ask anything</div>",
    )
}

/// The login page: a form, and a script that reports every input event and
/// the submission synchronously.
async fn login_page(State(app): State<AppState>) -> Html<&'static str> {
    app.with_browser_usage(|state| state.report.login_page_loads += 1);
    Html(
        "<html><head><title>Log in</title></head><body>\
         <form id=\"login\" method=\"post\" action=\"/browser-usage/login\">\
         <input type=\"email\" name=\"email\" data-testid=\"email\" autocomplete=\"username\">\
         <input type=\"password\" name=\"password\" autocomplete=\"current-password\">\
         <button type=\"submit\" data-testid=\"continue\">Log in</button></form>\
         <script>\
         function report(type){try{var x=new XMLHttpRequest();\
         x.open('POST','/browser-usage/__fixture/login-event',false);x.send(type);}catch(e){}}\
         ['input','keydown','change','focus','click'].forEach(function(t){\
         document.addEventListener(t,function(){report(t);},true);});\
         document.getElementById('login').addEventListener('submit',function(){report('submit');},true);\
         </script></body></html>",
    )
}

async fn login_submit(State(app): State<AppState>) -> Html<&'static str> {
    app.with_browser_usage(|state| state.report.login_submissions += 1);
    Html("<html><body>Fixture login refused.</body></html>")
}

async fn login_event(State(app): State<AppState>, body: String) -> StatusCode {
    // Only the event's type is kept, never anything typed.
    let kind = match body.as_str() {
        "input" | "keydown" | "change" | "focus" | "click" | "submit" => body,
        _ => "other".to_string(),
    };
    app.with_browser_usage(|state| state.report.login_events.push(kind));
    StatusCode::NO_CONTENT
}

// ---------------------------------------------------------------------------
// JSON routes.
// ---------------------------------------------------------------------------

/// A JSON-route request of `site`: its answer when the mode decides it
/// (`Some`), or `None` for the route's own body. Counted.
fn json_gate(app: &AppState, site: BrowserSite) -> Option<Response> {
    let mode = app.with_browser_usage(|state| {
        *state.report.json_calls.entry(site.as_str().to_string()).or_default() += 1;
        state.mode(site)
    });
    match mode {
        PageMode::Normal
        | PageMode::ThrottledPage
        | PageMode::Verified
        | PageMode::LimitsOnly
        | PageMode::LimitsEmpty => None,
        PageMode::NoJson | PageMode::Drifted | PageMode::VerifiedNoJson => Some(
            (
                StatusCode::NOT_FOUND,
                axum::Json(json!({"error": "not_found"})),
            )
                .into_response(),
        ),
        PageMode::DriftedJson => Some(
            axum::Json(json!({"usage_v9": {"meters": [{"name": "session", "pct": "42%"}]}}))
                .into_response(),
        ),
        PageMode::SignedOut => Some(
            (
                StatusCode::UNAUTHORIZED,
                axum::Json(json!({"error": "unauthenticated"})),
            )
                .into_response(),
        ),
        PageMode::Throttled { retry_after_secs } => Some(
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, retry_after_secs.to_string())],
                axum::Json(json!({"error": "rate_limited"})),
            )
                .into_response(),
        ),
    }
}

async fn claude_organizations(State(app): State<AppState>) -> Response {
    json_gate(&app, BrowserSite::Claude).unwrap_or_else(|| {
        axum::Json(json!([{"uuid": "org-fixture-al13-0001", "name": "Fixture Org AL13"}]))
            .into_response()
    })
}

async fn claude_usage(State(app): State<AppState>, Path(org): Path<String>) -> Response {
    if let Some(answer) = json_gate(&app, BrowserSite::Claude) {
        return answer;
    }
    if org != "org-fixture-al13-0001" {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(json!({"error": "no_such_org"})),
        )
            .into_response();
    }
    let mode = app.with_browser_usage(|state| state.mode(BrowserSite::Claude));
    axum::Json(match mode {
        PageMode::Verified => claude_usage_json_verified(),
        PageMode::LimitsOnly => claude_usage_json_limits_only(),
        PageMode::LimitsEmpty => claude_usage_json_limits_empty(),
        _ => claude_usage_json(),
    })
    .into_response()
}

async fn chatgpt_session(State(app): State<AppState>) -> Response {
    json_gate(&app, BrowserSite::Chatgpt).unwrap_or_else(|| {
        axum::Json(json!({
            "user": {"email": "browser-fixture-al13@example.test"},
            "accessToken": CHATGPT_SESSION_ACCESS_TOKEN
        }))
        .into_response()
    })
}

async fn chatgpt_usage(State(app): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(answer) = json_gate(&app, BrowserSite::Chatgpt) {
        return answer;
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if bearer != Some(CHATGPT_SESSION_ACCESS_TOKEN) {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({"error": "no_bearer"})),
        )
            .into_response();
    }
    axum::Json(chatgpt_usage_json()).into_response()
}

async fn cursor_me(State(app): State<AppState>) -> Response {
    json_gate(&app, BrowserSite::Cursor).unwrap_or_else(|| {
        axum::Json(json!({"sub": "user_fixture_al13_0001",
                          "email": "browser-fixture-al13@example.test"}))
        .into_response()
    })
}

#[derive(Deserialize)]
struct CursorUsageQuery {
    user: Option<String>,
}

async fn cursor_usage(
    State(app): State<AppState>,
    Query(query): Query<CursorUsageQuery>,
) -> Response {
    if let Some(answer) = json_gate(&app, BrowserSite::Cursor) {
        return answer;
    }
    if query.user.as_deref() != Some("user_fixture_al13_0001") {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"error": "no_user"})),
        )
            .into_response();
    }
    axum::Json(cursor_usage_json()).into_response()
}

async fn grok_rate_limits(State(app): State<AppState>) -> Response {
    json_gate(&app, BrowserSite::Grok)
        .unwrap_or_else(|| axum::Json(grok_rate_limits_json()).into_response())
}
