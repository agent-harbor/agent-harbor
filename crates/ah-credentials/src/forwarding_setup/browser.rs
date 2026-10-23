// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The browser a playbook drives (`specs/Email-Login-Link-Forwarding.md` § 4,
//! "Step model", "Visible-window requirement" and "Visible-window browser
//! backend").
//!
//! [`SetupBrowser`] is the small action vocabulary the settings-UI playbooks
//! need — navigate, fill, check, select, click, wait for an element, read the
//! elements a [`Locator`] matches, and the window operations the runner needs
//! (bring to front, prove it is visible). Nothing in it returns a page's
//! markup, cookies or storage: [`PageSnapshot`] carries the URL and the
//! headings only, and [`ElementInfo`] the role, name, capped text and form
//! state of the elements one locator matches (spec, "What the backend never
//! reads").
//!
//! The production backend is `ElectronSetupBrowser` in `ah-cli`: a headed
//! real Chromium on the operator's display, driven by the Electron automation
//! host. [`FormBrowser`] (feature `test-support`) is the hermetic backend: it
//! performs the requests a browser would perform against the server-rendered
//! mock web-mail UIs of `ah-cred-test-server`, resolves locators against the
//! markup it loaded ([`super::dom`]), and is the only [`WindowMode::Hidden`]
//! browser. It refuses every non-loopback URL, so it cannot be pointed at a
//! real provider even by mistake.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::html::Locator;
use super::outline::{ElementRef, FoundText, Outline, RefAction};
use super::target::WindowMode;

/// The most text [`ElementInfo::text`] carries, in bytes.
pub const MAX_ELEMENT_TEXT: usize = 2048;
/// The smallest window that counts as visible (spec, "Visibility evidence").
pub const MIN_VISIBLE_WIDTH: u32 = 400;
/// See [`MIN_VISIBLE_WIDTH`].
pub const MIN_VISIBLE_HEIGHT: u32 = 300;
/// The most elements one [`SetupBrowser::query`] reports; more is
/// [`BrowserError::TooMany`] (the automation host's `MAX_QUERY_ELEMENTS`).
pub const MAX_QUERY_ELEMENTS: usize = 200;

/// The active page as the playbook may see it: its URL and the text of its
/// headings (elements with the `heading` role), which step-up page markers
/// match. Never the markup.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PageSnapshot {
    /// The page URL after redirects.
    pub url: String,
    /// The text of each heading, in document order.
    #[serde(default)]
    pub headings: Vec<String>,
}

impl std::fmt::Debug for PageSnapshot {
    // A heading could quote the inbound address; print the count only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageSnapshot")
            .field("url", &self.url)
            .field("headings", &self.headings.len())
            .finish()
    }
}

/// One option of a select element.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementOption {
    /// The option's value.
    pub value: String,
    /// Its label (the `label` attribute or its text).
    pub label: String,
    /// Whether it is selected.
    pub selected: bool,
}

/// What `query` reports about one matched element (spec, "Scoped queries"):
/// never its markup.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementInfo {
    /// The ARIA role (empty when it has none).
    #[serde(default)]
    pub role: String,
    /// The accessible name.
    #[serde(default)]
    pub name: String,
    /// The whitespace-collapsed text content, at most [`MAX_ELEMENT_TEXT`]
    /// bytes.
    #[serde(default)]
    pub text: String,
    /// Whether [`Self::text`] was cut. A reader that must see the whole text
    /// to decide a security property refuses a truncated one.
    #[serde(default)]
    pub text_truncated: bool,
    /// The value of a form control.
    #[serde(default)]
    pub value: Option<String>,
    /// The checked state of a radio button or checkbox.
    #[serde(default)]
    pub checked: Option<bool>,
    /// Whether the control is disabled.
    #[serde(default)]
    pub disabled: bool,
    /// A select's options.
    #[serde(default)]
    pub options: Vec<ElementOption>,
}

impl std::fmt::Debug for ElementInfo {
    // Text, values and options can carry the inbound address: sizes only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElementInfo")
            .field("role", &self.role)
            .field("name_len", &self.name.len())
            .field("text_len", &self.text.len())
            .field("text_truncated", &self.text_truncated)
            .field("has_value", &self.value.is_some())
            .field("checked", &self.checked)
            .field("disabled", &self.disabled)
            .field("options", &self.options.len())
            .finish()
    }
}

/// A rectangle in device-independent pixels: a window's outer bounds or a
/// display's work area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WindowBounds {
    /// The left edge (may be negative on a multi-monitor desktop).
    pub left: i64,
    /// The top edge.
    pub top: i64,
    /// The width.
    pub width: i64,
    /// The height.
    pub height: i64,
}

impl WindowBounds {
    /// The width and height of the intersection of `self` and `other` (zero
    /// when they do not intersect).
    pub fn overlap(&self, other: &WindowBounds) -> (i64, i64) {
        let width =
            (self.left + self.width).min(other.left + other.width) - self.left.max(other.left);
        let height =
            (self.top + self.height).min(other.top + other.height) - self.top.max(other.top);
        (width.max(0), height.max(0))
    }
}

/// How the window's position is decided (spec, "Visible-window hardening",
/// "Wayland").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowPlacement {
    /// The browser positions its window in global desktop coordinates (X11,
    /// including Xvfb, macOS, Windows): the on-screen check applies. The
    /// default, so evidence that does not say is checked.
    #[default]
    Global,
    /// A Wayland compositor places the window (xdg-shell has no position
    /// request, <https://wayland.app/protocols/xdg-shell>): the on-screen
    /// check does not apply.
    Compositor,
}

/// What the browser proved about its window (spec, "Visibility evidence"
/// and, for part B, "Visible-window hardening").
///
/// Every field the host reports is raw data; [`Self::is_visible`] decides on
/// the numbers and strings alone, so a host bug that reports a verdict (such
/// as [`Self::on_screen`]) cannot pass a production run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisibilityEvidence {
    /// The browser was launched headed, and neither [`Self::product`] nor
    /// [`Self::user_agent`] reports headless mode (the host's verdict;
    /// [`Self::is_visible`] checks the strings again).
    pub headed: bool,
    /// The window state CDP `Browser.getWindowForTarget` reported:
    /// `normal`, `maximized`, `fullscreen` or `minimized`.
    pub window_state: String,
    /// The window's outer width in pixels.
    pub width: u32,
    /// The window's outer height in pixels.
    pub height: u32,
    /// `document.visibilityState` of the page after `bringToFront`, read
    /// without the Page Visibility override.
    pub visibility_state: String,
    /// Whether the backend restored the window once before this evidence.
    #[serde(default)]
    pub restore_attempted: bool,
    /// Part B: the window's outer bounds (`left`, `top`, `width`, `height`
    /// of CDP `Browser.getWindowForTarget`). `None` fails the on-screen check
    /// for [`WindowPlacement::Global`].
    #[serde(default)]
    pub bounds: Option<WindowBounds>,
    /// Part B: the work area of every connected display (Electron
    /// `screen.getAllDisplays()`,
    /// <https://www.electronjs.org/docs/latest/api/screen#screengetalldisplays>).
    #[serde(default)]
    pub work_areas: Vec<WindowBounds>,
    /// Part B: the page's `screen.availLeft`, `availTop`, `availWidth` and
    /// `availHeight` (<https://drafts.csswg.org/cssom-view/#the-screen-interface>):
    /// the fallback screen when the host reports no display.
    #[serde(default)]
    pub page_screen: Option<WindowBounds>,
    /// Part B: whether the window's position is the browser's to decide.
    #[serde(default)]
    pub placement: WindowPlacement,
    /// Part B: whether the host moved the window back on-screen before this
    /// evidence (the second `Browser.setWindowBounds` call of the repair).
    #[serde(default)]
    pub moved: bool,
    /// Part B: the host's own on-screen verdict, reported for the operator
    /// and never trusted: [`Self::is_visible`] recomputes it.
    #[serde(default)]
    pub on_screen: Option<bool>,
    /// Part B: CDP `Browser.getVersion` `product` (`Chrome/…`, or
    /// `HeadlessChrome/…` in headless mode,
    /// <https://chromedevtools.github.io/devtools-protocol/tot/Browser/#method-getVersion>).
    /// Read at the browser level, so no page script can change it. `None`
    /// is not visible: the headed check needs it.
    #[serde(default)]
    pub product: Option<String>,
    /// Part B: CDP `Browser.getVersion` `userAgent`.
    #[serde(default)]
    pub user_agent: Option<String>,
}

/// The marker Chromium's headless mode puts in `Browser.getVersion`'s
/// `product` and `userAgent`.
const HEADLESS_MARKER: &str = "HeadlessChrome";

impl VisibilityEvidence {
    /// The evidence of a browser with no window at all.
    pub fn hidden() -> Self {
        Self {
            headed: false,
            window_state: "none".to_string(),
            width: 0,
            height: 0,
            visibility_state: "hidden".to_string(),
            restore_attempted: false,
            bounds: None,
            work_areas: Vec::new(),
            page_screen: None,
            placement: WindowPlacement::Global,
            moved: false,
            on_screen: None,
            product: None,
            user_agent: None,
        }
    }

    /// Whether the browser runs headed: the host says so, it reported its
    /// product, and neither the product nor the user agent names Chromium's
    /// headless mode.
    pub fn runs_headed(&self) -> bool {
        self.headed
            && self.product.as_deref().is_some_and(|p| !p.trim().is_empty())
            && ![self.product.as_deref(), self.user_agent.as_deref()]
                .into_iter()
                .flatten()
                .any(|s| s.contains(HEADLESS_MARKER))
    }

    /// The screens the window must overlap: the host's work areas, or the
    /// page's screen when the host reported no display.
    fn screens(&self) -> Vec<WindowBounds> {
        if self.work_areas.is_empty() {
            self.page_screen.into_iter().collect()
        } else {
            self.work_areas.clone()
        }
    }

    /// The on-screen rule (spec, "On-screen check"): for a
    /// [`WindowPlacement::Global`] window, its bounds must overlap one screen
    /// by at least [`MIN_VISIBLE_WIDTH`] × [`MIN_VISIBLE_HEIGHT`]. Missing
    /// bounds or screens fail. A [`WindowPlacement::Compositor`] window passes.
    pub fn is_on_screen(&self) -> bool {
        if self.placement == WindowPlacement::Compositor {
            return true;
        }
        let Some(bounds) = self.bounds else {
            return false;
        };
        self.screens().iter().any(|screen| {
            let (width, height) = bounds.overlap(screen);
            width >= i64::from(MIN_VISIBLE_WIDTH) && height >= i64::from(MIN_VISIBLE_HEIGHT)
        })
    }

    /// Whether every check of the spec holds: launched headed (and not
    /// headless by its own report), not minimized, at least 400 × 300, the
    /// page reports `visible`, and the window lies on a screen.
    pub fn is_visible(&self) -> bool {
        self.runs_headed()
            && matches!(
                self.window_state.as_str(),
                "normal" | "maximized" | "fullscreen"
            )
            && self.width >= MIN_VISIBLE_WIDTH
            && self.height >= MIN_VISIBLE_HEIGHT
            && self.visibility_state == "visible"
            && self.is_on_screen()
    }

    /// Why the evidence fails, for the operator (no secret in it: window
    /// coordinates and screen sizes are not secret).
    pub fn failure(&self) -> Option<String> {
        if self.is_visible() {
            return None;
        }
        let mut reasons = Vec::new();
        if !self.runs_headed() {
            reasons.push(if self.headed && self.product.is_none() {
                "the browser did not report its version, so it cannot be shown to run headed"
                    .to_string()
            } else {
                "the browser runs headless".to_string()
            });
        }
        if !matches!(
            self.window_state.as_str(),
            "normal" | "maximized" | "fullscreen"
        ) {
            reasons.push(format!("the window is {}", self.window_state));
        }
        if self.width < MIN_VISIBLE_WIDTH || self.height < MIN_VISIBLE_HEIGHT {
            reasons.push(format!(
                "the window is {}x{} (at least {MIN_VISIBLE_WIDTH}x{MIN_VISIBLE_HEIGHT} is needed)",
                self.width, self.height
            ));
        }
        if self.visibility_state != "visible" {
            reasons.push(format!("the page reports {}", self.visibility_state));
        }
        if !self.is_on_screen() {
            let screens = self
                .screens()
                .iter()
                .map(|s| format!("{}x{} at ({}, {})", s.width, s.height, s.left, s.top))
                .collect::<Vec<_>>();
            reasons.push(match self.bounds {
                None => "the window's position was not reported".to_string(),
                Some(b) if screens.is_empty() => format!(
                    "the window ({}x{} at ({}, {})) cannot be placed: no screen was reported",
                    b.width, b.height, b.left, b.top
                ),
                Some(b) => format!(
                    "the window lies outside every screen (window {}x{} at ({}, {}); screens {})",
                    b.width,
                    b.height,
                    b.left,
                    b.top,
                    screens.join(", ")
                ),
            });
        }
        Some(reasons.join("; "))
    }
}

/// Why a browser action failed. Never carries a typed value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BrowserError {
    /// No element matches the locator.
    #[error("no element matches {0}")]
    NotFound(String),
    /// Several elements match a locator an action needs exactly one of.
    #[error("several elements match {0}")]
    Ambiguous(String),
    /// The element cannot take the action (not a link or a submit control,
    /// not an input, …).
    #[error("element {0} cannot take this action")]
    WrongElement(String),
    /// The URL is not one this browser may load, or the active page is not on
    /// an origin this action may touch.
    #[error("refused to load {0}: {1}")]
    Refused(String, String),
    /// The page could not be loaded, or the browser failed.
    #[error("navigation failed: {0}")]
    Navigation(String),
    /// The operator closed the setup window (or the browser exited).
    #[error("the setup window was closed")]
    WindowClosed,
    /// More elements match than one query may report
    /// ([`MAX_QUERY_ELEMENTS`]): a reader that must see every match (a rule
    /// list) refuses rather than read part of it.
    #[error("more than {MAX_QUERY_ELEMENTS} elements match {0}")]
    TooMany(String),
    /// Tier 2: an element reference the latest outline did not assign, or
    /// whose element is gone (a navigation or a page update replaced it).
    #[error("element reference {0} is stale; read the outline again")]
    StaleReference(String),
    /// Tier 2: this backend does not implement the action.
    #[error("this setup browser does not implement {0}")]
    Unsupported(&'static str),
}

/// The browser a settings-UI playbook drives (module documentation).
#[async_trait::async_trait]
pub trait SetupBrowser: Send + Sync {
    /// The kind of window this browser shows.
    fn window_mode(&self) -> WindowMode;

    /// Navigate to `url`.
    async fn goto(&self, url: &str) -> Result<PageSnapshot, BrowserError>;

    /// Type `value` into the one input `locator` addresses.
    async fn fill(&self, locator: &Locator, value: &str) -> Result<(), BrowserError>;

    /// Check the one radio button or checkbox `locator` addresses.
    async fn check(&self, locator: &Locator) -> Result<(), BrowserError>;

    /// Select the option `value` of the one select `locator` addresses.
    async fn select(&self, locator: &Locator, value: &str) -> Result<(), BrowserError>;

    /// Click the one element `locator` addresses, wait for the page to
    /// settle, and return the page that results (which may be a popup the
    /// click opened).
    async fn click(&self, locator: &Locator) -> Result<PageSnapshot, BrowserError>;

    /// Press Enter in the one text input `locator` addresses (pickers such
    /// as Outlook on the web's rule conditions add the typed value that
    /// way), wait for the page to settle, and return the page that results.
    /// Enter is the only key: nothing the playbooks need takes another, and
    /// a narrower action is easier to audit.
    async fn press_enter(&self, locator: &Locator) -> Result<PageSnapshot, BrowserError>;

    /// The active page as it is now (a step-up wait polls this).
    async fn snapshot(&self) -> Result<PageSnapshot, BrowserError>;

    /// Whether `locator` matches at least one element of the active page
    /// within `timeout`.
    async fn wait_for(&self, locator: &Locator, timeout: Duration) -> Result<bool, BrowserError>;

    /// What every element `locator` matches on the active page reports;
    /// [`BrowserError::TooMany`] when more than [`MAX_QUERY_ELEMENTS`] match.
    async fn query(&self, locator: &Locator) -> Result<Vec<ElementInfo>, BrowserError>;

    /// Bring the window to the front (before a step-up prompt).
    async fn bring_to_front(&self) -> Result<(), BrowserError>;

    /// Prove the window is visible (spec, "Visibility evidence").
    async fn verify_visible(&self) -> Result<VisibilityEvidence, BrowserError>;

    /// Tier 2: the accessibility outline of the active page, assigning
    /// fresh references (`specs/Email-Login-Link-Forwarding.md` § 5,
    /// "Tools"; [`super::outline`]). The references of an earlier outline
    /// are invalid afterwards.
    async fn outline(&self) -> Result<Outline, BrowserError> {
        Err(BrowserError::Unsupported("outline"))
    }

    /// Tier 2: the whitespace-collapsed text of the element `reference`
    /// names, at most [`super::outline::MAX_READ_TEXT_BYTES`], and whether it
    /// was cut.
    async fn read_text(&self, _reference: &ElementRef) -> Result<(String, bool), BrowserError> {
        Err(BrowserError::Unsupported("read_text"))
    }

    /// Tier 2: perform `action` on the element `reference` names and return
    /// the page that results (after a click or Enter, once it settled).
    async fn act_on(
        &self,
        _reference: &ElementRef,
        _action: &RefAction,
    ) -> Result<PageSnapshot, BrowserError> {
        Err(BrowserError::Unsupported("act_on"))
    }

    /// Tier 2, harness only (the scope gate's read-back; never sent to the
    /// model): the text of every record container of the active page whose
    /// rendered text (form-control values and select options excluded)
    /// contains `needle`, case-insensitively, at most
    /// [`super::outline::MAX_FOUND_TEXTS`]. A container is the nearest row,
    /// list item, group, article, dialog or named region around the text.
    async fn find_text(&self, _needle: &str) -> Result<Vec<FoundText>, BrowserError> {
        Err(BrowserError::Unsupported("find_text"))
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use form_browser::FormBrowser;

#[cfg(any(test, feature = "test-support"))]
mod form_browser {
    use std::sync::Mutex;
    use std::time::Duration;

    use reqwest::Url;

    use super::super::dom::Document;
    use super::super::html::{
        Element, FormEdits, FormMethod, Locator, default_button, form_submission, is_submitter,
    };
    use super::super::outline::{
        ElementRef, FoundText, MAX_FOUND_TEXTS, MAX_READ_TEXT_BYTES, Outline, RefAction,
        bound_elements, cap_bytes,
    };
    use super::super::target::is_loopback_url;
    use super::{
        BrowserError, ElementInfo, MAX_QUERY_ELEMENTS, PageSnapshot, SetupBrowser,
        VisibilityEvidence, WindowMode,
    };

    /// The hermetic test browser (module documentation of
    /// [`super`](crate::forwarding_setup::browser)). Test support only.
    pub struct FormBrowser {
        client: reqwest::Client,
        state: Mutex<State>,
        /// The cookie jar of [`FormBrowser::with_cookies`]: `None` for the
        /// default browser, which keeps no cookies.
        jar: Option<Mutex<CookieJar>>,
    }

    /// The cookies a [`FormBrowser::with_cookies`] browser holds, per
    /// `host:port` (a loopback mock has one origin per port): name and
    /// value only. Attributes other than `Max-Age=0` (deletion) are
    /// ignored, which is enough for the loopback mocks it serves.
    #[derive(Default)]
    struct CookieJar {
        by_host: std::collections::HashMap<String, Vec<(String, String)>>,
    }

    impl CookieJar {
        fn key(url: &Url) -> String {
            format!(
                "{}:{}",
                url.host_str().unwrap_or_default(),
                url.port_or_known_default().unwrap_or_default()
            )
        }

        /// The `Cookie` header value for `url`, if it has any cookie.
        fn header_for(&self, url: &Url) -> Option<String> {
            let cookies = self.by_host.get(&Self::key(url))?;
            (!cookies.is_empty()).then(|| {
                cookies.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ")
            })
        }

        /// Store the `Set-Cookie` headers of a response from `url`.
        fn store(&mut self, url: &Url, headers: &reqwest::header::HeaderMap) {
            let cookies = self.by_host.entry(Self::key(url)).or_default();
            for value in headers.get_all(reqwest::header::SET_COOKIE) {
                let Ok(value) = value.to_str() else { continue };
                let mut parts = value.split(';');
                let Some((name, val)) = parts.next().and_then(|p| p.trim().split_once('=')) else {
                    continue;
                };
                let deleted = parts.any(|attr| {
                    attr.trim()
                        .split_once('=')
                        .is_some_and(|(k, v)| k.eq_ignore_ascii_case("max-age") && v.trim() == "0")
                });
                cookies.retain(|(n, _)| n != name);
                if !deleted {
                    cookies.push((name.to_string(), val.to_string()));
                }
            }
        }
    }

    /// A loaded page: its URL, markup and tree.
    #[derive(Clone)]
    struct Loaded {
        url: String,
        html: String,
        doc: Document,
    }

    impl Loaded {
        fn snapshot(&self) -> PageSnapshot {
            PageSnapshot {
                url: self.url.clone(),
                headings: self.doc.headings(),
            }
        }
    }

    #[derive(Default)]
    struct State {
        page: Option<Loaded>,
        edits: FormEdits,
        /// Tier 2: the node of each reference of the latest outline (`e1` is
        /// index 0). Cleared by every page load.
        refs: Vec<usize>,
    }

    fn checked_url(url: &str) -> Result<Url, BrowserError> {
        let parsed =
            Url::parse(url).map_err(|e| BrowserError::Refused(url.to_string(), e.to_string()))?;
        if !is_loopback_url(&parsed) {
            return Err(BrowserError::Refused(
                url.to_string(),
                "the hidden hermetic browser loads loopback URLs only".to_string(),
            ));
        }
        Ok(parsed)
    }

    impl FormBrowser {
        /// A browser with an empty page. Redirects are followed only to
        /// loopback URLs.
        pub fn new() -> Result<Self, BrowserError> {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::custom(|attempt| {
                    if attempt.previous().len() > 10 || !is_loopback_url(attempt.url()) {
                        attempt.stop()
                    } else {
                        attempt.follow()
                    }
                }))
                .build()
                .map_err(|e| BrowserError::Navigation(e.to_string()))?;
            Ok(Self {
                client,
                state: Mutex::new(State::default()),
                jar: None,
            })
        }

        /// A browser that keeps cookies, like a real browser profile: it
        /// stores the `Set-Cookie` of every response (redirect hops
        /// included, so it follows redirects itself, loopback only) and
        /// sends them back to the same `host:port`. The sign-in mock that
        /// tells browser contexts apart by a cookie needs it (the Claude
        /// email-login driver's); the web-mail mocks do not.
        pub fn with_cookies() -> Result<Self, BrowserError> {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| BrowserError::Navigation(e.to_string()))?;
            Ok(Self {
                client,
                state: Mutex::new(State::default()),
                jar: Some(Mutex::new(CookieJar::default())),
            })
        }

        /// Send `request`: directly, or through the cookie jar, following
        /// redirects by hand (at most 10, loopback only; a 301, 302 or 303
        /// becomes a GET as browsers make it,
        /// <https://fetch.spec.whatwg.org/#http-redirect-fetch>).
        async fn send(
            &self,
            request: reqwest::RequestBuilder,
        ) -> Result<reqwest::Response, BrowserError> {
            let Some(jar) = &self.jar else {
                return request.send().await.map_err(|e| BrowserError::Navigation(e.to_string()));
            };
            let lock = || jar.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut request =
                request.build().map_err(|e| BrowserError::Navigation(e.to_string()))?;
            for _ in 0..=10 {
                let url = request.url().clone();
                let cookies = lock().header_for(&url);
                if let Some(value) =
                    cookies.and_then(|c| reqwest::header::HeaderValue::from_str(&c).ok())
                {
                    request.headers_mut().insert(reqwest::header::COOKIE, value);
                }
                let response = self
                    .client
                    .execute(request)
                    .await
                    .map_err(|e| BrowserError::Navigation(e.to_string()))?;
                lock().store(&url, response.headers());
                let status = response.status();
                if !status.is_redirection() {
                    return Ok(response);
                }
                if !matches!(status.as_u16(), 301..=303) {
                    return Err(BrowserError::Navigation(format!(
                        "{url} answered {}, which this browser does not follow",
                        status.as_u16()
                    )));
                }
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| {
                        BrowserError::Navigation(format!("{url} redirected without a Location"))
                    })?;
                let next =
                    url.join(location).map_err(|e| BrowserError::Navigation(e.to_string()))?;
                let next = checked_url(next.as_str())?;
                request = self
                    .client
                    .get(next)
                    .build()
                    .map_err(|e| BrowserError::Navigation(e.to_string()))?;
            }
            Err(BrowserError::Navigation("too many redirects".to_string()))
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        fn current(&self) -> Result<Loaded, BrowserError> {
            self.lock()
                .page
                .clone()
                .ok_or_else(|| BrowserError::Navigation("no page is loaded".to_string()))
        }

        async fn load(
            &self,
            request: reqwest::RequestBuilder,
        ) -> Result<PageSnapshot, BrowserError> {
            let response = self.send(request).await?;
            let url = response.url().to_string();
            checked_url(&url)?;
            let status = response.status();
            let html =
                response.text().await.map_err(|e| BrowserError::Navigation(e.to_string()))?;
            if status.is_server_error() || status.is_client_error() {
                return Err(BrowserError::Navigation(format!(
                    "{url} answered {}",
                    status.as_u16()
                )));
            }
            let doc = Document::parse(&html);
            let page = Loaded { url, html, doc };
            let snapshot = page.snapshot();
            let mut state = self.lock();
            state.page = Some(page);
            state.edits = FormEdits::default();
            state.refs.clear();
            Ok(snapshot)
        }

        /// The one element `locator` matches (strict, as Playwright is).
        fn single(&self, locator: &Locator) -> Result<(Loaded, Element), BrowserError> {
            let page = self.current()?;
            let matches = page.doc.resolve(locator);
            match matches.as_slice() {
                [] => Err(BrowserError::NotFound(locator.to_string())),
                [one] => {
                    let element = page.doc.element(*one);
                    Ok((page, element))
                }
                _ => Err(BrowserError::Ambiguous(locator.to_string())),
            }
        }

        /// The node `reference` names in the latest outline.
        fn by_ref(&self, reference: &ElementRef) -> Result<(Loaded, usize), BrowserError> {
            let stale = || BrowserError::StaleReference(reference.to_string());
            let index: usize = reference
                .as_str()
                .strip_prefix('e')
                .and_then(|n| n.parse().ok())
                .filter(|n| *n > 0)
                .ok_or_else(stale)?;
            let state = self.lock();
            let node = *state.refs.get(index - 1).ok_or_else(stale)?;
            let page = state.page.clone().ok_or_else(stale)?;
            Ok((page, node))
        }

        /// Submit `submitter`'s form with the edits made so far and load
        /// the answer (a click on it, or Enter in one of its fields).
        async fn submit(
            &self,
            page: &Loaded,
            page_url: &Url,
            submitter: &Element,
            what: &str,
        ) -> Result<PageSnapshot, BrowserError> {
            let edits = self.lock().edits.clone();
            // A form with a `target` opens a new window in a real browser;
            // this browser follows it in place.
            let submission = form_submission(&page.html, page_url, submitter, &edits)
                .ok_or_else(|| BrowserError::WrongElement(what.to_string()))?;
            let target = checked_url(submission.url.as_str())?;
            let request = match submission.method {
                FormMethod::Get => self.client.get(target).query(&submission.fields),
                FormMethod::Post => self.client.post(target).form(&submission.fields),
            };
            self.load(request).await
        }

        fn fill_element(
            &self,
            element: &Element,
            value: &str,
            what: &str,
        ) -> Result<(), BrowserError> {
            let name = match element.tag.as_str() {
                "input" | "textarea" => element.attr("name").map(str::to_string),
                _ => None,
            }
            .ok_or_else(|| BrowserError::WrongElement(what.to_string()))?;
            self.lock().edits.values.push((name, value.to_string()));
            Ok(())
        }

        fn check_element(
            &self,
            element: &Element,
            checked: bool,
            what: &str,
        ) -> Result<(), BrowserError> {
            let kind = element.attr("type").unwrap_or_default().to_ascii_lowercase();
            if element.tag != "input" || !matches!(kind.as_str(), "radio" | "checkbox") {
                return Err(BrowserError::WrongElement(what.to_string()));
            }
            // A radio button is unchecked by checking another.
            if kind == "radio" && !checked {
                return Err(BrowserError::WrongElement(what.to_string()));
            }
            let name = element
                .attr("name")
                .ok_or_else(|| BrowserError::WrongElement(what.to_string()))?
                .to_string();
            let value = element.attr("value").filter(|v| !v.is_empty()).unwrap_or("on").to_string();
            let mut state = self.lock();
            if kind == "radio" {
                state.edits.checked.push((name, value));
            } else {
                state.edits.set_checkbox(&name, &value, checked);
            }
            Ok(())
        }

        fn select_element(
            &self,
            element: &Element,
            value: &str,
            what: &str,
        ) -> Result<(), BrowserError> {
            if element.tag != "select" {
                return Err(BrowserError::WrongElement(what.to_string()));
            }
            let name = element
                .attr("name")
                .ok_or_else(|| BrowserError::WrongElement(what.to_string()))?
                .to_string();
            self.lock().edits.values.push((name, value.to_string()));
            Ok(())
        }

        async fn click_element(
            &self,
            page: &Loaded,
            element: &Element,
            what: &str,
        ) -> Result<PageSnapshot, BrowserError> {
            let page_url = checked_url(&page.url)?;
            if element.tag == "a" {
                let href = element
                    .attr("href")
                    .ok_or_else(|| BrowserError::WrongElement(what.to_string()))?;
                let target =
                    page_url.join(href).map_err(|e| BrowserError::Navigation(e.to_string()))?;
                let target = checked_url(target.as_str())?;
                return self.load(self.client.get(target)).await;
            }
            if !is_submitter(element) {
                return Err(BrowserError::WrongElement(what.to_string()));
            }
            self.submit(page, &page_url, element, what).await
        }

        async fn press_enter_element(
            &self,
            page: &Loaded,
            element: &Element,
            what: &str,
        ) -> Result<PageSnapshot, BrowserError> {
            // Enter in a text input of a server-rendered page is the form's
            // implicit submission through its default button
            // (<https://html.spec.whatwg.org/#implicit-submission>); a page
            // that models an "add with Enter" picker without JavaScript
            // reacts to that submission.
            let kind = element.attr("type").unwrap_or("text").to_ascii_lowercase();
            if element.tag != "input"
                || !matches!(
                    kind.as_str(),
                    "text" | "email" | "search" | "url" | "tel" | "password"
                )
            {
                return Err(BrowserError::WrongElement(what.to_string()));
            }
            let page_url = checked_url(&page.url)?;
            let button = default_button(&page.html, element)
                .ok_or_else(|| BrowserError::WrongElement(what.to_string()))?;
            self.submit(page, &page_url, &button, what).await
        }
    }

    #[async_trait::async_trait]
    impl SetupBrowser for FormBrowser {
        fn window_mode(&self) -> WindowMode {
            WindowMode::Hidden
        }

        async fn goto(&self, url: &str) -> Result<PageSnapshot, BrowserError> {
            let url = checked_url(url)?;
            self.load(self.client.get(url)).await
        }

        async fn fill(&self, locator: &Locator, value: &str) -> Result<(), BrowserError> {
            let (_, element) = self.single(locator)?;
            self.fill_element(&element, value, &locator.to_string())
        }

        async fn check(&self, locator: &Locator) -> Result<(), BrowserError> {
            let (_, element) = self.single(locator)?;
            self.check_element(&element, true, &locator.to_string())
        }

        async fn select(&self, locator: &Locator, value: &str) -> Result<(), BrowserError> {
            let (_, element) = self.single(locator)?;
            self.select_element(&element, value, &locator.to_string())
        }

        async fn click(&self, locator: &Locator) -> Result<PageSnapshot, BrowserError> {
            let (page, element) = self.single(locator)?;
            self.click_element(&page, &element, &locator.to_string()).await
        }

        async fn press_enter(&self, locator: &Locator) -> Result<PageSnapshot, BrowserError> {
            let (page, element) = self.single(locator)?;
            self.press_enter_element(&page, &element, &locator.to_string()).await
        }

        async fn snapshot(&self) -> Result<PageSnapshot, BrowserError> {
            // A server-rendered page changes only when it is fetched again;
            // a live DOM would simply be read.
            let current = self.current()?;
            let url = checked_url(&current.url)?;
            self.load(self.client.get(url)).await
        }

        async fn wait_for(
            &self,
            locator: &Locator,
            _timeout: Duration,
        ) -> Result<bool, BrowserError> {
            // The loaded markup does not change while waiting.
            Ok(!self.current()?.doc.resolve(locator).is_empty())
        }

        async fn query(&self, locator: &Locator) -> Result<Vec<ElementInfo>, BrowserError> {
            let page = self.current()?;
            let matches = page.doc.resolve(locator);
            if matches.len() > MAX_QUERY_ELEMENTS {
                return Err(BrowserError::TooMany(locator.to_string()));
            }
            Ok(matches.into_iter().map(|id| page.doc.info(id)).collect())
        }

        async fn bring_to_front(&self) -> Result<(), BrowserError> {
            Ok(())
        }

        async fn verify_visible(&self) -> Result<VisibilityEvidence, BrowserError> {
            // The hidden browser has no window: the honest answer.
            Ok(VisibilityEvidence::hidden())
        }

        async fn outline(&self) -> Result<Outline, BrowserError> {
            let page = self.current()?;
            let nodes = page.doc.outline_nodes();
            let (elements, truncated) = bound_elements(
                nodes
                    .iter()
                    .enumerate()
                    .map(|(index, (_, element))| {
                        let mut element = element.clone();
                        element.reference = ElementRef::outline(index + 1);
                        element
                    })
                    .collect(),
            );
            let refs: Vec<usize> = nodes.iter().take(elements.len()).map(|(id, _)| *id).collect();
            self.lock().refs = refs;
            Ok(Outline {
                url: page.url.clone(),
                headings: page.doc.headings(),
                elements,
                truncated,
            })
        }

        async fn read_text(&self, reference: &ElementRef) -> Result<(String, bool), BrowserError> {
            let (page, node) = self.by_ref(reference)?;
            Ok(cap_bytes(&page.doc.text_content(node), MAX_READ_TEXT_BYTES))
        }

        async fn act_on(
            &self,
            reference: &ElementRef,
            action: &RefAction,
        ) -> Result<PageSnapshot, BrowserError> {
            let (page, node) = self.by_ref(reference)?;
            let element = page.doc.element(node);
            let what = reference.to_string();
            match action {
                RefAction::Click => self.click_element(&page, &element, &what).await,
                RefAction::PressEnter => self.press_enter_element(&page, &element, &what).await,
                RefAction::Check(checked) => {
                    self.check_element(&element, *checked, &what)?;
                    Ok(page.snapshot())
                }
                RefAction::Select(value) => {
                    self.select_element(&element, value, &what)?;
                    Ok(page.snapshot())
                }
                RefAction::Fill(value) => {
                    self.fill_element(&element, value, &what)?;
                    Ok(page.snapshot())
                }
            }
        }

        async fn find_text(&self, needle: &str) -> Result<Vec<FoundText>, BrowserError> {
            let page = self.current()?;
            Ok(page
                .doc
                .find_text_containers(needle)
                .into_iter()
                .take(MAX_FOUND_TEXTS)
                .map(|id| {
                    let (text, truncated) =
                        cap_bytes(&page.doc.text_content(id), MAX_READ_TEXT_BYTES);
                    FoundText {
                        role: page.doc.role(id).unwrap_or_default(),
                        text,
                        truncated,
                    }
                })
                .collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_hidden_browser_refuses_real_providers() {
        let browser = FormBrowser::new().unwrap();
        assert_eq!(browser.window_mode(), WindowMode::Hidden);
        assert!(!browser.verify_visible().await.unwrap().is_visible());
        for url in [
            "https://mail.google.com/mail/u/0/#settings/fwdandpop",
            "http://192.0.2.1/",
            "https://127.0.0.1.example.org/",
        ] {
            assert!(
                matches!(browser.goto(url).await, Err(BrowserError::Refused(..))),
                "{url}"
            );
        }
    }

    /// Visible evidence of a 1280 x 900 window on a 1920 x 1080 screen.
    fn visible_evidence() -> VisibilityEvidence {
        VisibilityEvidence {
            headed: true,
            window_state: "normal".into(),
            width: 1280,
            height: 900,
            visibility_state: "visible".into(),
            restore_attempted: false,
            bounds: Some(WindowBounds {
                left: 100,
                top: 50,
                width: 1280,
                height: 900,
            }),
            work_areas: vec![WindowBounds {
                left: 0,
                top: 0,
                width: 1920,
                height: 1080,
            }],
            page_screen: None,
            placement: WindowPlacement::Global,
            moved: false,
            on_screen: Some(true),
            product: Some("Chrome/141.0.0.0".into()),
            user_agent: Some(
                "Mozilla/5.0 (X11; Linux x86_64) Chrome/141.0.0.0 Safari/537.36".into(),
            ),
        }
    }

    #[test]
    fn visibility_evidence_follows_the_spec() {
        let visible = visible_evidence();
        assert!(visible.is_visible() && visible.failure().is_none());
        for broken in [
            VisibilityEvidence {
                headed: false,
                ..visible.clone()
            },
            VisibilityEvidence {
                window_state: "minimized".into(),
                ..visible.clone()
            },
            VisibilityEvidence {
                width: 399,
                ..visible.clone()
            },
            VisibilityEvidence {
                height: 299,
                ..visible.clone()
            },
            VisibilityEvidence {
                visibility_state: "hidden".into(),
                ..visible.clone()
            },
            VisibilityEvidence {
                product: None,
                ..visible.clone()
            },
            VisibilityEvidence {
                bounds: None,
                ..visible.clone()
            },
        ] {
            assert!(!broken.is_visible());
            assert!(broken.failure().is_some());
        }
        let info = ElementInfo {
            text: "owner.login-secret@example.test".into(),
            ..ElementInfo::default()
        };
        assert!(!format!("{info:?}").contains("secret"));
    }

    #[test]
    fn rectangles_overlap_like_rectangles() {
        let screen = WindowBounds {
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
        };
        let inside = WindowBounds {
            left: 10,
            top: 10,
            width: 800,
            height: 600,
        };
        assert_eq!(inside.overlap(&screen), (800, 600));
        let half_off = WindowBounds {
            left: 1700,
            top: 900,
            width: 800,
            height: 600,
        };
        assert_eq!(half_off.overlap(&screen), (220, 180));
        let far = WindowBounds {
            left: -5000,
            top: -5000,
            width: 800,
            height: 600,
        };
        assert_eq!(far.overlap(&screen), (0, 0));
    }
}
