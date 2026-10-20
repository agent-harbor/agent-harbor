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
use super::target::WindowMode;

/// The most text [`ElementInfo::text`] carries, in bytes.
pub const MAX_ELEMENT_TEXT: usize = 2048;
/// The smallest window that counts as visible (spec, "Visibility evidence").
pub const MIN_VISIBLE_WIDTH: u32 = 400;
/// See [`MIN_VISIBLE_WIDTH`].
pub const MIN_VISIBLE_HEIGHT: u32 = 300;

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

/// What the browser proved about its window (spec, "Visibility evidence").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisibilityEvidence {
    /// The browser was launched headed.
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
}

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
        }
    }

    /// Whether every check of the spec holds: launched headed, not
    /// minimized, at least 400 × 300, and the page reports `visible`.
    pub fn is_visible(&self) -> bool {
        self.headed
            && matches!(
                self.window_state.as_str(),
                "normal" | "maximized" | "fullscreen"
            )
            && self.width >= MIN_VISIBLE_WIDTH
            && self.height >= MIN_VISIBLE_HEIGHT
            && self.visibility_state == "visible"
    }

    /// Why the evidence fails, for the operator (no secret in it).
    pub fn failure(&self) -> Option<String> {
        if self.is_visible() {
            return None;
        }
        let mut reasons = Vec::new();
        if !self.headed {
            reasons.push("the browser is not headed".to_string());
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

    /// The active page as it is now (a step-up wait polls this).
    async fn snapshot(&self) -> Result<PageSnapshot, BrowserError>;

    /// Whether `locator` matches at least one element of the active page
    /// within `timeout`.
    async fn wait_for(&self, locator: &Locator, timeout: Duration) -> Result<bool, BrowserError>;

    /// What every element `locator` matches on the active page reports.
    async fn query(&self, locator: &Locator) -> Result<Vec<ElementInfo>, BrowserError>;

    /// Bring the window to the front (before a step-up prompt).
    async fn bring_to_front(&self) -> Result<(), BrowserError>;

    /// Prove the window is visible (spec, "Visibility evidence").
    async fn verify_visible(&self) -> Result<VisibilityEvidence, BrowserError>;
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
        Element, FormEdits, FormMethod, Locator, form_submission, is_submitter,
    };
    use super::super::target::is_loopback_url;
    use super::{
        BrowserError, ElementInfo, PageSnapshot, SetupBrowser, VisibilityEvidence, WindowMode,
    };

    /// The hermetic test browser (module documentation of
    /// [`super`](crate::forwarding_setup::browser)). Test support only.
    pub struct FormBrowser {
        client: reqwest::Client,
        state: Mutex<State>,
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
            })
        }

        fn current(&self) -> Result<Loaded, BrowserError> {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .page
                .clone()
                .ok_or_else(|| BrowserError::Navigation("no page is loaded".to_string()))
        }

        async fn load(
            &self,
            request: reqwest::RequestBuilder,
        ) -> Result<PageSnapshot, BrowserError> {
            let response =
                request.send().await.map_err(|e| BrowserError::Navigation(e.to_string()))?;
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
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.page = Some(page);
            state.edits = FormEdits::default();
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
            let name = match element.tag.as_str() {
                "input" | "textarea" => element.attr("name").map(str::to_string),
                _ => None,
            }
            .ok_or_else(|| BrowserError::WrongElement(locator.to_string()))?;
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.edits.values.push((name, value.to_string()));
            Ok(())
        }

        async fn check(&self, locator: &Locator) -> Result<(), BrowserError> {
            let (_, element) = self.single(locator)?;
            let kind = element.attr("type").unwrap_or_default().to_ascii_lowercase();
            if element.tag != "input" || !matches!(kind.as_str(), "radio" | "checkbox") {
                return Err(BrowserError::WrongElement(locator.to_string()));
            }
            let name = element
                .attr("name")
                .ok_or_else(|| BrowserError::WrongElement(locator.to_string()))?
                .to_string();
            let value = element.attr("value").filter(|v| !v.is_empty()).unwrap_or("on").to_string();
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.edits.checked.push((name, value));
            Ok(())
        }

        async fn select(&self, locator: &Locator, value: &str) -> Result<(), BrowserError> {
            let (_, element) = self.single(locator)?;
            if element.tag != "select" {
                return Err(BrowserError::WrongElement(locator.to_string()));
            }
            let name = element
                .attr("name")
                .ok_or_else(|| BrowserError::WrongElement(locator.to_string()))?
                .to_string();
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.edits.values.push((name, value.to_string()));
            Ok(())
        }

        async fn click(&self, locator: &Locator) -> Result<PageSnapshot, BrowserError> {
            let (page, element) = self.single(locator)?;
            let page_url = checked_url(&page.url)?;
            if element.tag == "a" {
                let href = element
                    .attr("href")
                    .ok_or_else(|| BrowserError::WrongElement(locator.to_string()))?;
                let target =
                    page_url.join(href).map_err(|e| BrowserError::Navigation(e.to_string()))?;
                let target = checked_url(target.as_str())?;
                return self.load(self.client.get(target)).await;
            }
            if !is_submitter(&element) {
                return Err(BrowserError::WrongElement(locator.to_string()));
            }
            let edits = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .edits
                .clone();
            // A form with a `target` opens a new window in a real browser;
            // this browser follows it in place.
            let submission = form_submission(&page.html, &page_url, &element, &edits)
                .ok_or_else(|| BrowserError::WrongElement(locator.to_string()))?;
            let target = checked_url(submission.url.as_str())?;
            let request = match submission.method {
                FormMethod::Get => self.client.get(target).query(&submission.fields),
                FormMethod::Post => self.client.post(target).form(&submission.fields),
            };
            self.load(request).await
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
            Ok(page.doc.resolve(locator).into_iter().map(|id| page.doc.info(id)).collect())
        }

        async fn bring_to_front(&self) -> Result<(), BrowserError> {
            Ok(())
        }

        async fn verify_visible(&self) -> Result<VisibilityEvidence, BrowserError> {
            // The hidden browser has no window: the honest answer.
            Ok(VisibilityEvidence::hidden())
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

    #[test]
    fn visibility_evidence_follows_the_spec() {
        let visible = VisibilityEvidence {
            headed: true,
            window_state: "normal".into(),
            width: 1280,
            height: 900,
            visibility_state: "visible".into(),
            restore_attempted: false,
        };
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
}
