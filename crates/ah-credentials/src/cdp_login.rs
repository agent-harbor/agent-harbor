// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A [`LoginTransport`] that drives a real Chromium over the Chrome DevTools
//! Protocol (Credential-Automation M2, "Provider login in a real browser";
//! spec `specs/Credential-Automation.md` § "Product Path: `ah credentials
//! login`").
//!
//! The provider login adapters of [`crate::provider_login`] are written against
//! the transport-agnostic [`LoginTransport`]. [`HttpLoginTransport`] stands in
//! for a browser in hermetic Rust tests; this module is the browser itself: it
//! starts Chromium on the operator's profile (the launch, the DevTools client
//! and the trusted-click primitive are [`crate::cdp_mint`]'s, reused rather than
//! duplicated), attaches to one tab and implements
//!
//! * `navigate`: `Page.navigate`, wait for the new document, read it back as a
//!   [`PageDocument`] (final URL after redirects, the DOM as the browser
//!   serialized it; a JSON or plain-text document is returned as its raw text,
//!   like the body an HTTP client would see);
//! * `submit_form`: find the page's first form, check it posts to the address
//!   the adapter named, then **fill it in as a person would** (click a text
//!   field, type the value with trusted key events, tick a checkbox, click the
//!   submit button the adapter's field names) and wait for the resulting page;
//! * `session_cookies`: the cookies the browser would send to the vendor
//!   origin(s) the transport was scoped to, and no others.
//!
//! # Posture
//!
//! [`CdpLoginTransport::launch`] applies [`LoginBrowserPosture`]: the
//! `AutomationControlled` Blink feature is off, `--enable-automation` is never
//! passed, the user agent the browser reports is cleaned of `HeadlessChrome` /
//! `Electron/` tokens and presented through `Emulation.setUserAgentOverride`,
//! and every login host is on the proxy bypass list. It suppresses those signals
//! and fakes nothing else: a vendor that still refuses the browser shows its
//! refusal page, which the adapters turn into a typed stop (or, for Google, an
//! escalation). Client-hint brand headers are not rewritten.
//!
//! # What this transport never does
//!
//! * It never reads or writes a browser's saved-password store, never exports a
//!   passkey and never uses `Network.setCookies`: the only cookie call is the
//!   read-only, URL-scoped `Network.getCookies`.
//! * It types only the values the caller handed `submit_form`. The names of the
//!   fields it typed into (never the values) are recorded
//!   ([`CdpLoginTransport::typed_fields`]) so a caller can show that a Google
//!   sign-in was left to the operator.
//! * It does not call the OAuth token endpoint from the browser. The code
//!   exchange is the CLI's back channel (RFC 6749 section 3.2), so a request
//!   carrying `grant_type` to an allow-listed origin goes over plain HTTP and
//!   nothing else ever leaves the browser's form path: a form submission that
//!   the page does not accept is refused, never re-routed.
//!
//! # Secrets
//!
//! Page content and typed values are never put in an error or a log line: errors
//! name the step or the field, not what the page or the caller held. URLs are
//! not reported either, because an OAuth redirect carries the authorization code
//! in its query.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

use crate::cdp_mint::{
    BrowserLaunch, Cdp, CdpMintError, LaunchedBrowser, attach_first_page, click_selector,
};
use crate::error::{Error, Result};
use crate::login_driver::{HttpLoginTransport, LoginTransport, PageDocument, SessionCookie};
use crate::login_posture::LoginBrowserPosture;
use crate::provider_login::{EscalationReason, EscalationRequest, OperatorEscalation};

fn browser_error(error: CdpMintError) -> Error {
    Error::LoginFlow(format!("login browser: {error}"))
}

fn flow_error(what: impl Into<String>) -> Error {
    Error::LoginFlow(what.into())
}

/// Marks the element a script is about to type into.
const FIELD_ATTR: &str = "data-ah-target";
/// Marks the control that submits the form.
const SUBMIT_ATTR: &str = "data-ah-submit";

/// How a [`CdpLoginTransport`] is scoped.
#[derive(Debug, Clone)]
pub struct CdpLoginOptions {
    /// Bare login hosts kept out of any proxy (`--proxy-bypass-list`).
    pub login_hosts: Vec<String>,
    /// The vendor URLs whose cookies [`CdpLoginTransport::session_cookies`] may
    /// return. Cookies the browser would not send to one of these are never
    /// read.
    pub cookie_scope: Vec<Url>,
    /// Origins the OAuth token back channel may call (`scheme://host[:port]`).
    pub back_channel_origins: Vec<String>,
    /// How long a navigation or a submitted form may take to produce its page.
    pub navigation_timeout: Duration,
}

impl CdpLoginOptions {
    /// Options scoped to one vendor base URL: its host is a login host, its
    /// cookies are the capturable ones and its origin is the back channel.
    pub fn for_vendor_base(base: &Url) -> Result<Self> {
        let host = base
            .host_str()
            .ok_or_else(|| Error::Validation("the vendor base URL has no host".to_string()))?;
        Ok(Self {
            login_hosts: vec![host.to_string()],
            cookie_scope: vec![base.clone()],
            back_channel_origins: vec![base.origin().ascii_serialization()],
            navigation_timeout: Duration::from_secs(20),
        })
    }
}

struct Page {
    cdp: Cdp,
    session: String,
}

struct Shared {
    page: tokio::sync::Mutex<Option<Page>>,
    browser: tokio::sync::Mutex<Option<LaunchedBrowser>>,
    back_channel: HttpLoginTransport,
    options: CdpLoginOptions,
    cookies: Mutex<Vec<SessionCookie>>,
    /// In-scope pages the tab has shown (no query or fragment): a cookie with a
    /// narrow `Path` is only sent to such a page, so these are the URLs whose
    /// cookies are read.
    visited: Mutex<Vec<String>>,
    typed: Mutex<Vec<String>>,
    user_agent: String,
    headless: bool,
}

/// A [`LoginTransport`] over a real Chromium tab. Cheap to clone; clones drive
/// the same tab.
#[derive(Clone)]
pub struct CdpLoginTransport {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for CdpLoginTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CdpLoginTransport")
            .field("headless", &self.shared.headless)
            .finish_non_exhaustive()
    }
}

impl CdpLoginTransport {
    /// Start the browser described by `launch` with `posture` applied, and
    /// attach to its first tab.
    ///
    /// `launch.extra_args` are kept and the posture's flags are appended. The
    /// user agent the browser reports must be cleanable
    /// ([`LoginBrowserPosture::user_agent_for`]); otherwise the launch stops
    /// rather than present an invented identity.
    pub async fn launch(
        mut launch: BrowserLaunch,
        posture: &LoginBrowserPosture,
        options: CdpLoginOptions,
    ) -> Result<Self> {
        let hosts: Vec<&str> = options.login_hosts.iter().map(String::as_str).collect();
        launch.extra_args.extend(posture.launch_args(&hosts)?);
        let headless = launch.headless;
        let browser = LaunchedBrowser::launch(&launch).await.map_err(browser_error)?;
        match Self::attach(&browser, posture).await {
            Ok((page, user_agent)) => Ok(Self {
                shared: Arc::new(Shared {
                    page: tokio::sync::Mutex::new(Some(page)),
                    browser: tokio::sync::Mutex::new(Some(browser)),
                    back_channel: HttpLoginTransport::new()?,
                    options,
                    cookies: Mutex::new(Vec::new()),
                    visited: Mutex::new(Vec::new()),
                    typed: Mutex::new(Vec::new()),
                    user_agent,
                    headless,
                }),
            }),
            Err(error) => {
                browser.terminate().await;
                Err(error)
            }
        }
    }

    async fn attach(
        browser: &LaunchedBrowser,
        posture: &LoginBrowserPosture,
    ) -> Result<(Page, String)> {
        let mut cdp = Cdp::connect(&browser.ws_url).await.map_err(browser_error)?;
        let (_, session) = attach_first_page(&mut cdp).await.map_err(browser_error)?;
        let version =
            cdp.call("Browser.getVersion", json!({}), None).await.map_err(browser_error)?;
        let reported = version["userAgent"]
            .as_str()
            .ok_or_else(|| flow_error("the browser did not report a user agent"))?;
        let user_agent = posture.user_agent_for(reported)?;
        cdp.call(
            "Emulation.setUserAgentOverride",
            json!({ "userAgent": user_agent }),
            Some(&session),
        )
        .await
        .map_err(browser_error)?;
        Ok((Page { cdp, session }, user_agent))
    }

    /// The user agent the vendor sees.
    pub fn user_agent(&self) -> &str {
        &self.shared.user_agent
    }

    /// Whether the browser runs without a window.
    pub fn is_headless(&self) -> bool {
        self.shared.headless
    }

    /// The names (never the values) of the form fields this transport typed
    /// into, in order. Empty when it never typed: the evidence that a sign-in
    /// was left to the operator.
    pub fn typed_fields(&self) -> Vec<String> {
        self.shared.typed.lock().expect("typed lock").clone()
    }

    /// Raise the tab to the front of the operator's screen.
    pub async fn bring_to_front(&self) -> Result<()> {
        let mut guard = self.shared.page.lock().await;
        let page = guard.as_mut().ok_or_else(closed)?;
        page.cdp
            .call("Page.bringToFront", json!({}), Some(&page.session))
            .await
            .map_err(browser_error)?;
        Ok(())
    }

    /// Re-read the cookie snapshot [`LoginTransport::session_cookies`] returns:
    /// the operator may have signed in since the last navigation.
    pub async fn refresh_cookies(&self) -> Result<()> {
        let mut guard = self.shared.page.lock().await;
        let page = guard.as_mut().ok_or_else(closed)?;
        self.refresh_cookies_in(page).await
    }

    /// End the browser. Safe to call twice.
    pub async fn close(&self) {
        if let Some(mut page) = self.shared.page.lock().await.take() {
            let _ = page.cdp.call("Browser.close", json!({}), None).await;
        }
        if let Some(browser) = self.shared.browser.lock().await.take() {
            browser.terminate().await;
        }
    }

    async fn refresh_cookies_in(&self, page: &mut Page) -> Result<()> {
        let scope = &self.shared.options.cookie_scope;
        if scope.is_empty() {
            return Ok(());
        }
        let hosts: Vec<&str> = scope.iter().filter_map(Url::host_str).collect();
        let mut urls: Vec<String> = scope.iter().map(|u| u.as_str().to_string()).collect();
        urls.extend(self.shared.visited.lock().expect("visited lock").iter().cloned());
        let reply = page
            .cdp
            .call(
                "Network.getCookies",
                json!({ "urls": urls }),
                Some(&page.session),
            )
            .await
            .map_err(browser_error)?;
        let cookies = reply["cookies"]
            .as_array()
            .map(|all| all.iter().filter_map(|c| cookie_from_cdp(c, &hosts)).collect())
            .unwrap_or_default();
        *self.shared.cookies.lock().expect("cookies lock") = cookies;
        Ok(())
    }

    /// Wait for the document a navigation or a click started, then read it.
    ///
    /// A marker set on the old `window` disappears with the old document, so a
    /// still-loading previous page is never mistaken for the new one. With
    /// `must_navigate` false, a page that never navigates (an inline validation
    /// error) is read as it stands once the timeout passes.
    async fn settle_and_read(&self, page: &mut Page, must_navigate: bool) -> Result<PageDocument> {
        let deadline = Instant::now() + self.shared.options.navigation_timeout;
        let mut settled = false;
        while Instant::now() < deadline {
            if let Ok(state) = page.cdp.evaluate(&page.session, STATE_SCRIPT).await {
                if state["ready"] == "complete" && state["marker"] == false {
                    settled = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        if !settled && must_navigate {
            return Err(flow_error(
                "the browser did not finish loading the page in time",
            ));
        }
        let document =
            page.cdp.evaluate(&page.session, READ_SCRIPT).await.map_err(browser_error)?;
        let final_url = document["url"].as_str().unwrap_or_default().to_string();
        if !(final_url.starts_with("http://") || final_url.starts_with("https://")) {
            // `chrome-error://` is a failed load; `about:blank` is no load at all.
            return Err(flow_error("the browser could not load the page"));
        }
        let content_type = document["contentType"].as_str().unwrap_or_default();
        let html = if content_type.contains("json") || content_type == "text/plain" {
            document["text"].as_str().unwrap_or_default().to_string()
        } else {
            document["html"].as_str().unwrap_or_default().to_string()
        };
        self.remember_visited(&final_url);
        self.refresh_cookies_in(page).await?;
        Ok(PageDocument { final_url, html })
    }

    /// Remember `url` (without query or fragment) when its host is in the cookie
    /// scope.
    fn remember_visited(&self, url: &str) {
        let Ok(mut parsed) = Url::parse(url) else {
            return;
        };
        let hosts: Vec<&str> =
            self.shared.options.cookie_scope.iter().filter_map(Url::host_str).collect();
        if !parsed.host_str().is_some_and(|h| cookie_in_scope(h, &hosts)) {
            return;
        }
        parsed.set_query(None);
        parsed.set_fragment(None);
        let mut visited = self.shared.visited.lock().expect("visited lock");
        if visited.len() < 64 && !visited.iter().any(|v| v == parsed.as_str()) {
            visited.push(parsed.into());
        }
    }

    async fn mark_navigation(page: &mut Page) {
        // The page may be a failed-load document that refuses scripts.
        let _ = page
            .cdp
            .evaluate(&page.session, "(() => { window.__ahNavMarker = true; })()")
            .await;
    }

    /// Fill `fields` into the page's first form as a person would, then submit.
    async fn fill_and_submit(&self, page: &mut Page, fields: &[(&str, &str)]) -> Result<()> {
        let mut explicit_submitter = false;
        for (name, value) in fields {
            if self.fill_field(page, name, value).await? == FieldOutcome::Submitter {
                explicit_submitter = true;
            }
        }
        if !explicit_submitter {
            let found = page
                .cdp
                .evaluate(&page.session, &mark_default_submit_script())
                .await
                .map_err(browser_error)?;
            if found != true {
                return Err(flow_error("the sign-in form has no submit button"));
            }
        }
        Self::mark_navigation(page).await;
        click_selector(
            &mut page.cdp,
            &page.session,
            &format!("[{SUBMIT_ATTR}=\"1\"]"),
            "the form's submit button",
        )
        .await
        .map_err(browser_error)
    }

    async fn fill_field(&self, page: &mut Page, name: &str, value: &str) -> Result<FieldOutcome> {
        let described = page
            .cdp
            .evaluate(&page.session, &describe_field_script(name, value))
            .await
            .map_err(browser_error)?;
        let kind = described["kind"].as_str().unwrap_or("missing");
        let field_selector = format!("[{FIELD_ATTR}=\"1\"]");
        let outcome = match kind {
            "missing" | "noform" => {
                return Err(flow_error(format!("the form has no field named '{name}'")));
            }
            "missing-value" => {
                return Err(flow_error(format!(
                    "the form has no control for field '{name}' with the requested value"
                )));
            }
            "submit" => return Ok(FieldOutcome::Submitter),
            "hidden" => {
                // A hidden field is the page's own state (flow id, anti-forgery
                // token): left alone unless the adapter really changes it.
                if described["attr"].as_str() != Some(value) {
                    let set = format!(
                        "(() => {{ const e = document.querySelector('[{FIELD_ATTR}=\"1\"]'); \
                         e.value = {}; }})()",
                        json_string(value)
                    );
                    page.cdp.evaluate(&page.session, &set).await.map_err(browser_error)?;
                }
                FieldOutcome::Done
            }
            "checkbox" => {
                let wanted = matches!(value, "on" | "true" | "1" | "checked")
                    || described["value"].as_str() == Some(value);
                if wanted != (described["checked"] == true) {
                    click_selector(&mut page.cdp, &page.session, &field_selector, "a checkbox")
                        .await
                        .map_err(browser_error)?;
                }
                FieldOutcome::Done
            }
            "radio" => {
                if described["checked"] != true {
                    click_selector(
                        &mut page.cdp,
                        &page.session,
                        &field_selector,
                        "a radio button",
                    )
                    .await
                    .map_err(browser_error)?;
                }
                FieldOutcome::Done
            }
            "select-one" => {
                let set = format!(
                    "(() => {{ const e = document.querySelector('[{FIELD_ATTR}=\"1\"]'); \
                     e.value = {}; e.dispatchEvent(new Event('input', {{ bubbles: true }})); \
                     e.dispatchEvent(new Event('change', {{ bubbles: true }})); \
                     return e.value; }})()",
                    json_string(value)
                );
                let now = page.cdp.evaluate(&page.session, &set).await.map_err(browser_error)?;
                if now.as_str() != Some(value) {
                    return Err(flow_error(format!(
                        "field '{name}' does not offer that choice"
                    )));
                }
                FieldOutcome::Done
            }
            "text" | "password" | "email" | "search" | "tel" | "url" | "number" | "textarea" => {
                if described["disabled"] == true || described["readOnly"] == true {
                    return Err(flow_error(format!("field '{name}' cannot be edited")));
                }
                self.type_into(page, name, value, &field_selector).await?;
                FieldOutcome::Done
            }
            other => {
                return Err(flow_error(format!(
                    "field '{name}' is a '{other}' control, which this transport does not fill"
                )));
            }
        };
        let clear = format!(
            "(() => document.querySelectorAll('[{FIELD_ATTR}]').forEach(\
             e => e.removeAttribute('{FIELD_ATTR}')))()"
        );
        page.cdp.evaluate(&page.session, &clear).await.map_err(browser_error)?;
        Ok(outcome)
    }

    /// Click into a text field, replace what it holds and type `value` with
    /// trusted key events.
    async fn type_into(
        &self,
        page: &mut Page,
        name: &str,
        value: &str,
        selector: &str,
    ) -> Result<()> {
        if value.chars().any(char::is_control) {
            return Err(flow_error(format!(
                "field '{name}' was given a control character"
            )));
        }
        click_selector(
            &mut page.cdp,
            &page.session,
            selector,
            &format!("field '{name}'"),
        )
        .await
        .map_err(browser_error)?;
        let select = format!(
            "(() => {{ const e = document.querySelector('[{FIELD_ATTR}=\"1\"]'); \
             e.focus(); e.select(); if ({empty}) {{ e.value = ''; \
             e.dispatchEvent(new Event('input', {{ bubbles: true }})); }} }})()",
            empty = value.is_empty()
        );
        page.cdp.evaluate(&page.session, &select).await.map_err(browser_error)?;
        for ch in value.chars() {
            let text = ch.to_string();
            page.cdp
                .call(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyDown", "text": text, "unmodifiedText": text, "key": text }),
                    Some(&page.session),
                )
                .await
                .map_err(browser_error)?;
            page.cdp
                .call(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyUp", "key": text }),
                    Some(&page.session),
                )
                .await
                .map_err(browser_error)?;
        }
        // The page may rewrite or reject keystrokes (input masks, autofill
        // scripts); a field that did not take the value is a failed step, not
        // something to submit.
        let length = page
            .cdp
            .evaluate(
                &page.session,
                &format!("(() => document.querySelector('[{FIELD_ATTR}=\"1\"]').value.length)()"),
            )
            .await
            .map_err(browser_error)?;
        if length.as_u64() != Some(value.chars().count() as u64) {
            return Err(flow_error(format!(
                "field '{name}' did not take the typed value"
            )));
        }
        let mut typed = self.shared.typed.lock().expect("typed lock");
        if !typed.iter().any(|t| t == name) {
            typed.push(name.to_string());
        }
        Ok(())
    }
}

fn closed() -> Error {
    flow_error("the login browser has been closed")
}

#[derive(Debug, PartialEq, Eq)]
enum FieldOutcome {
    Done,
    Submitter,
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string serializes")
}

/// What `STATE_SCRIPT` reports: `ready` is `document.readyState`; `marker` is
/// whether the pre-navigation marker of the OLD document is still there.
const STATE_SCRIPT: &str =
    "(() => ({ ready: document.readyState, marker: window.__ahNavMarker === true }))()";

const READ_SCRIPT: &str = "(() => ({ url: location.href, contentType: document.contentType, \
     html: document.documentElement ? document.documentElement.outerHTML : '', \
     text: document.body ? document.body.innerText : '' }))()";

/// Mark the control that submits the first form, when the adapter named none.
fn mark_default_submit_script() -> String {
    format!(
        "(() => {{ const f = document.forms[0]; if (!f) return false; \
         const b = f.querySelector('button[type=submit], input[type=submit], button:not([type])'); \
         if (!b) return false; b.setAttribute('{SUBMIT_ATTR}', '1'); return true; }})()"
    )
}

/// Find the form control called `name` and mark it; describe what it is.
///
/// A submit button named `name` is chosen by its `value` (a consent page has
/// `decision=allow` and `decision=deny` buttons) and marked as the submitter.
fn describe_field_script(name: &str, want: &str) -> String {
    format!(
        "((name, want) => {{
           const f = document.forms[0]; if (!f) return {{ kind: 'noform' }};
           const els = Array.from(f.elements).filter(e => e.name === name);
           if (!els.length) return {{ kind: 'missing' }};
           const isSubmit = e => (e.tagName === 'BUTTON' || e.tagName === 'INPUT') && e.type === 'submit';
           const submits = els.filter(isSubmit);
           if (submits.length) {{
             const s = submits.find(e => e.value === want);
             if (!s) return {{ kind: 'missing-value' }};
             s.setAttribute('{SUBMIT_ATTR}', '1'); return {{ kind: 'submit' }};
           }}
           let e = els[0];
           if (e.tagName === 'INPUT' && e.type === 'radio') {{
             e = els.find(r => r.value === want);
             if (!e) return {{ kind: 'missing-value' }};
           }}
           e.setAttribute('{FIELD_ATTR}', '1');
           const kind = e.tagName === 'INPUT' ? e.type : e.tagName.toLowerCase() === 'select' ? e.type : e.tagName.toLowerCase();
           return {{ kind, attr: e.getAttribute('value'), value: e.value, checked: !!e.checked,
                    disabled: !!e.disabled, readOnly: !!e.readOnly }};
         }})({}, {})",
        json_string(name),
        json_string(want)
    )
}

/// `true` when a cookie of `domain` is one the browser would send to a host in
/// `hosts` (RFC 6265 section 5.1.3 domain-match, with the cookie's leading dot
/// ignored). A cookie of an unrelated or sibling host is outside the capture
/// scope.
pub fn cookie_in_scope(domain: &str, hosts: &[&str]) -> bool {
    let domain = domain.trim_start_matches('.').to_ascii_lowercase();
    !domain.is_empty()
        && hosts.iter().any(|host| {
            let host = host.to_ascii_lowercase();
            host == domain || host.ends_with(&format!(".{domain}"))
        })
}

/// A CDP cookie object as a [`SessionCookie`], or `None` when it falls outside
/// the capture scope.
fn cookie_from_cdp(cookie: &Value, hosts: &[&str]) -> Option<SessionCookie> {
    let domain = cookie["domain"].as_str()?;
    if !cookie_in_scope(domain, hosts) {
        return None;
    }
    let expires = if cookie["session"] == true {
        None
    } else {
        cookie["expires"]
            .as_f64()
            .filter(|seconds| *seconds > 0.0)
            .and_then(|seconds| DateTime::<Utc>::from_timestamp(seconds as i64, 0))
    };
    Some(SessionCookie {
        name: cookie["name"].as_str()?.to_string(),
        value: cookie["value"].as_str()?.to_string(),
        domain: domain.to_string(),
        path: cookie["path"].as_str().unwrap_or("/").to_string(),
        secure: cookie["secure"] == true,
        http_only: cookie["httpOnly"] == true,
        expires,
    })
}

/// `url` with its fragment removed, for comparing a form action with the
/// address an adapter asked to submit to.
fn without_fragment(url: &str) -> Option<String> {
    let mut parsed = Url::parse(url).ok()?;
    parsed.set_fragment(None);
    Some(parsed.into())
}

impl LoginTransport for CdpLoginTransport {
    async fn navigate(&self, url: &str) -> Result<PageDocument> {
        let parsed = Url::parse(url).map_err(|_| flow_error("invalid login URL"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(flow_error(
                "the login browser only navigates to http(s) pages",
            ));
        }
        let mut guard = self.shared.page.lock().await;
        let page = guard.as_mut().ok_or_else(closed)?;
        Self::mark_navigation(page).await;
        let reply = page
            .cdp
            .call("Page.navigate", json!({ "url": url }), Some(&page.session))
            .await
            .map_err(browser_error)?;
        if reply.get("errorText").is_some() {
            // The reason text can name the URL, which may carry a code.
            return Err(flow_error("the browser could not load the page"));
        }
        self.settle_and_read(page, true).await
    }

    async fn submit_form(&self, url: &str, form: &[(&str, &str)]) -> Result<PageDocument> {
        let target = without_fragment(url).ok_or_else(|| flow_error("invalid form action"))?;
        let mut guard = self.shared.page.lock().await;
        let page = guard.as_mut().ok_or_else(closed)?;
        let action = page
            .cdp
            .evaluate(
                &page.session,
                "(() => document.forms[0] ? document.forms[0].action : null)()",
            )
            .await
            .map_err(browser_error)?;
        let page_posts_here =
            action.as_str().and_then(without_fragment).as_deref() == Some(target.as_str());
        if page_posts_here {
            self.fill_and_submit(page, form).await?;
            return self.settle_and_read(page, false).await;
        }

        // Not a form the page offers. The only other request an adapter makes
        // is the OAuth token request, which a CLI makes itself and a browser
        // never does; anything else is refused instead of being sent anywhere.
        let origin = Url::parse(&target).map(|u| u.origin().ascii_serialization()).ok();
        let is_token_request = form.iter().any(|(name, _)| *name == "grant_type");
        let allowed = origin
            .as_deref()
            .is_some_and(|o| self.shared.options.back_channel_origins.iter().any(|a| a == o));
        if is_token_request && allowed {
            drop(guard);
            return self.shared.back_channel.submit_form(&target, form).await;
        }
        Err(flow_error(
            "the page has no form that posts to the requested address; not submitting the \
             fields anywhere else",
        ))
    }

    fn session_cookies(&self) -> Vec<SessionCookie> {
        self.shared.cookies.lock().expect("cookies lock").clone()
    }
}

// ---------------------------------------------------------------------------
// Loopback redirect listener
// ---------------------------------------------------------------------------

/// The CLI's own OAuth redirect listener (RFC 8252 section 7.3): a loopback
/// socket that answers the browser's redirect with a short page, so the tab
/// ends on the registered redirect URI and the adapter reads the authorization
/// code from its URL. It serves no content from the request and keeps nothing.
#[derive(Debug)]
pub struct LoopbackRedirectListener {
    port: u16,
    task: tokio::task::JoinHandle<()>,
}

const REDIRECT_PAGE: &str = "<!doctype html><meta charset=\"utf-8\"><title>Agent Harbor</title>\
     <p data-testid=\"ah-login-complete\">Sign-in received. You can close this tab.</p>";

impl LoopbackRedirectListener {
    /// Listen on `127.0.0.1:port`; port 0 picks a free one ([`Self::port`]).
    pub async fn bind(port: u16) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port)).await.map_err(|e| {
            flow_error(format!(
                "cannot listen for the OAuth redirect on 127.0.0.1:{port}: {e} \
                 (is another login already waiting on that port?)"
            ))
        })?;
        let port = listener
            .local_addr()
            .map_err(|e| flow_error(format!("redirect listener address: {e}")))?
            .port();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    // Read the request head and discard it: the browser's URL
                    // is read from the tab, not from here.
                    let mut head = [0u8; 4096];
                    let _ =
                        tokio::time::timeout(Duration::from_secs(2), stream.read(&mut head)).await;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                        REDIRECT_PAGE.len(),
                        REDIRECT_PAGE
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Ok(Self { port, task })
    }

    /// The bound port.
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for LoopbackRedirectListener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ---------------------------------------------------------------------------
// Operator escalation
// ---------------------------------------------------------------------------

/// How the operator is told to act, and how the run learns they are done.
///
/// The production implementation writes the message to the operator's terminal
/// and waits for them to confirm; it never reads what they typed into the
/// browser.
pub trait OperatorPrompt: Send + Sync {
    /// Show `message` and return once the operator confirms. An operator who is
    /// not there (no terminal, closed input) is
    /// [`Error::OperatorLoginRequired`].
    fn wait_for_operator<'a>(
        &'a self,
        message: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;
}

/// [`OperatorEscalation`] over the visible tab of a [`CdpLoginTransport`]: bring
/// the sign-in page to the front, tell the operator, wait, then let the adapter
/// look again (it re-reads the page and the cookies itself).
///
/// The transport is only ever asked to navigate and read here; the operator
/// types their own Google credential into their own window.
#[derive(Debug, Clone)]
pub struct CdpOperatorEscalation<P> {
    transport: CdpLoginTransport,
    prompt: P,
    requests: Arc<AtomicU32>,
}

impl<P> CdpOperatorEscalation<P> {
    /// An escalation that shows the sign-in in `transport`'s tab and waits on
    /// `prompt`.
    pub fn new(transport: CdpLoginTransport, prompt: P) -> Self {
        Self {
            transport,
            prompt,
            requests: Arc::new(AtomicU32::new(0)),
        }
    }

    /// How many times the operator was asked to act.
    pub fn requests(&self) -> u32 {
        self.requests.load(Ordering::SeqCst)
    }
}

impl<P: OperatorPrompt> OperatorEscalation for CdpOperatorEscalation<P> {
    async fn request_operator_login(&self, request: &EscalationRequest) -> Result<()> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        self.transport.bring_to_front().await?;
        let why = match request.reason {
            EscalationReason::SignInRequired => "needs you to sign in",
            EscalationReason::AutomationRefused => {
                "did not accept the automated browser, so it needs you to sign in"
            }
        };
        let message = format!(
            "{provider} {why}. The browser window Agent Harbor opened is on the sign-in page: sign \
             in there yourself (Agent Harbor does not type a {provider} credential and does not \
             read what you enter), then press Enter here to continue.",
            provider = request.provider,
        );
        self.prompt.wait_for_operator(&message).await?;
        // The operator signed in in this tab; make the new session visible to
        // the capture that follows.
        self.transport.refresh_cookies().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_scope_is_the_vendor_host_and_its_parent_domains_only() {
        let hosts = ["accounts.vendor.test"];
        assert!(cookie_in_scope("accounts.vendor.test", &hosts));
        assert!(cookie_in_scope(".accounts.vendor.test", &hosts));
        // A cookie set for the parent domain is one the browser sends here.
        assert!(cookie_in_scope(".vendor.test", &hosts));
        // A sibling, a child, a lookalike and a suffix trick are not.
        assert!(!cookie_in_scope("mail.vendor.test", &hosts));
        assert!(!cookie_in_scope("deep.accounts.vendor.test", &hosts));
        assert!(!cookie_in_scope("accounts.vendor.test.evil.test", &hosts));
        assert!(!cookie_in_scope("evilvendor.test", &hosts));
        assert!(!cookie_in_scope("", &hosts));
        assert!(!cookie_in_scope("test", &["bank.example"]));
    }

    #[test]
    fn cdp_cookies_outside_the_scope_are_dropped() {
        let inside = json!({"name":"sid","value":"v","domain":"127.0.0.1","path":"/",
            "secure":false,"httpOnly":true,"session":true,"expires":-1});
        let outside = json!({"name":"other","value":"v","domain":"unrelated.test","path":"/"});
        let hosts = ["127.0.0.1"];
        let kept = cookie_from_cdp(&inside, &hosts).expect("in scope");
        assert!(kept.http_only && kept.expires.is_none());
        assert!(cookie_from_cdp(&outside, &hosts).is_none());
        let dated = json!({"name":"d","value":"v","domain":"127.0.0.1","expires":4_000_000_000.0});
        assert!(cookie_from_cdp(&dated, &hosts).unwrap().expires.is_some());
    }

    #[test]
    fn form_actions_compare_without_fragments() {
        assert_eq!(
            without_fragment("http://127.0.0.1:1/a?b=1#frag").as_deref(),
            Some("http://127.0.0.1:1/a?b=1")
        );
        assert!(without_fragment("not a url").is_none());
    }

    #[test]
    fn field_scripts_embed_names_and_values_as_json_strings() {
        // A quote or a backslash in a value must stay inside its string literal.
        let script = describe_field_script("pass\"word", "va\\l\"ue");
        assert!(script.contains(r#""pass\"word""#), "{script}");
        assert!(script.contains(r#""va\\l\"ue""#), "{script}");
    }

    #[tokio::test]
    async fn the_redirect_listener_answers_a_browser_and_stops_when_dropped() {
        let listener = LoopbackRedirectListener::bind(0).await.unwrap();
        let port = listener.port();
        let body = reqwest::get(format!(
            "http://127.0.0.1:{port}/auth/callback?code=x&state=y"
        ))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
        assert!(body.contains("ah-login-complete"), "{body}");
        // The page it serves never echoes the request.
        assert!(!body.contains("code=x"));
        drop(listener);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(reqwest::get(format!("http://127.0.0.1:{port}/")).await.is_err());
    }

    #[tokio::test]
    async fn a_busy_redirect_port_is_a_clear_error() {
        let first = LoopbackRedirectListener::bind(0).await.unwrap();
        let error = LoopbackRedirectListener::bind(first.port()).await.unwrap_err();
        assert!(error.to_string().contains("cannot listen"), "{error}");
    }
}
