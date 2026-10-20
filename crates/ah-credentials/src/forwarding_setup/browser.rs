// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The browser a playbook drives (`specs/Email-Login-Link-Forwarding.md` § 4,
//! "Step model" and "Visible-window requirement").
//!
//! [`SetupBrowser`] is the small action vocabulary the settings-UI playbooks
//! need — navigate, fill, check, select, click, and read the current page —
//! addressed by [`Locator`]s. A production backend drives a visible window
//! (the operator's browser profile or a visible managed window) and passes
//! [`Locator::css`] to its automation engine; that backend is not part of
//! M23 part A (see the spec's status note).
//!
//! [`FormBrowser`] (feature `test-support`) is the hermetic backend: it
//! performs the requests a browser would perform against the server-rendered
//! mock web-mail UIs of `ah-cred-test-server`, and it is the only
//! [`WindowMode::Hidden`] browser. It refuses every non-loopback URL, so it
//! cannot be pointed at a real provider even by mistake.

use super::html::{self, Element, Locator};
use super::target::WindowMode;

/// The current page as the browser sees it: its URL and serialized markup.
#[derive(Clone, PartialEq, Eq)]
pub struct PageSnapshot {
    /// The page URL after redirects.
    pub url: String,
    /// The serialized markup (`document.documentElement.outerHTML` for a
    /// real browser).
    pub html: String,
}

impl std::fmt::Debug for PageSnapshot {
    // The markup can carry the inbound address; print its size only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageSnapshot")
            .field("url", &self.url)
            .field("html_len", &self.html.len())
            .finish()
    }
}

impl PageSnapshot {
    /// Every element `locator` matches.
    pub fn find(&self, locator: &Locator) -> Vec<Element> {
        html::find(&self.html, locator)
    }

    /// Whether `locator` matches anything.
    pub fn has(&self, locator: &Locator) -> bool {
        !self.find(locator).is_empty()
    }

    /// The visible text (for page markers).
    pub fn visible_text(&self) -> String {
        html::visible_text(&self.html)
    }
}

/// Why a browser action failed. Never carries a typed value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BrowserError {
    /// No element matches the locator.
    #[error("no element matches {0}")]
    NotFound(String),
    /// The element cannot take the action (not a link or a submit control,
    /// not an input, …).
    #[error("element {0} cannot take this action")]
    WrongElement(String),
    /// The URL is not one this browser may load.
    #[error("refused to load {0}: {1}")]
    Refused(String, String),
    /// The page could not be loaded.
    #[error("navigation failed: {0}")]
    Navigation(String),
}

/// The browser a settings-UI playbook drives (module documentation).
#[async_trait::async_trait]
pub trait SetupBrowser: Send + Sync {
    /// The kind of window this browser shows.
    fn window_mode(&self) -> WindowMode;

    /// Navigate to `url`.
    async fn goto(&self, url: &str) -> Result<PageSnapshot, BrowserError>;

    /// Type `value` into the input `locator` addresses.
    async fn fill(&self, locator: &Locator, value: &str) -> Result<(), BrowserError>;

    /// Check the radio button or checkbox `locator` addresses.
    async fn check(&self, locator: &Locator) -> Result<(), BrowserError>;

    /// Select the option `value` of the select `locator` addresses.
    async fn select(&self, locator: &Locator, value: &str) -> Result<(), BrowserError>;

    /// Click the link or submit control `locator` addresses, and return the
    /// page that results.
    async fn click(&self, locator: &Locator) -> Result<PageSnapshot, BrowserError>;

    /// The current page as it is now (a step-up wait polls this).
    async fn snapshot(&self) -> Result<PageSnapshot, BrowserError>;
}

#[cfg(any(test, feature = "test-support"))]
pub use form_browser::FormBrowser;

#[cfg(any(test, feature = "test-support"))]
mod form_browser {
    use std::sync::Mutex;

    use reqwest::Url;

    use super::super::html::{FormEdits, FormMethod, Locator, form_submission, is_submitter};
    use super::super::target::is_loopback_url;
    use super::{BrowserError, PageSnapshot, SetupBrowser, WindowMode};

    /// The hermetic test browser (module documentation of
    /// [`super`](crate::forwarding_setup::browser)). Test support only.
    pub struct FormBrowser {
        client: reqwest::Client,
        state: Mutex<State>,
    }

    #[derive(Default)]
    struct State {
        page: Option<PageSnapshot>,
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

        fn current(&self) -> Result<PageSnapshot, BrowserError> {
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
            let page = PageSnapshot { url, html };
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.page = Some(page.clone());
            state.edits = FormEdits::default();
            Ok(page)
        }

        fn single(
            &self,
            locator: &Locator,
        ) -> Result<(PageSnapshot, super::Element), BrowserError> {
            let page = self.current()?;
            let element = page
                .find(locator)
                .into_iter()
                .next()
                .ok_or_else(|| BrowserError::NotFound(locator.css()))?;
            Ok((page, element))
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
            .ok_or_else(|| BrowserError::WrongElement(locator.css()))?;
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.edits.values.push((name, value.to_string()));
            Ok(())
        }

        async fn check(&self, locator: &Locator) -> Result<(), BrowserError> {
            let (_, element) = self.single(locator)?;
            let kind = element.attr("type").unwrap_or_default().to_ascii_lowercase();
            if element.tag != "input" || !matches!(kind.as_str(), "radio" | "checkbox") {
                return Err(BrowserError::WrongElement(locator.css()));
            }
            let name = element
                .attr("name")
                .ok_or_else(|| BrowserError::WrongElement(locator.css()))?
                .to_string();
            let value = element.attr("value").filter(|v| !v.is_empty()).unwrap_or("on").to_string();
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.edits.checked.push((name, value));
            Ok(())
        }

        async fn select(&self, locator: &Locator, value: &str) -> Result<(), BrowserError> {
            let (_, element) = self.single(locator)?;
            if element.tag != "select" {
                return Err(BrowserError::WrongElement(locator.css()));
            }
            let name = element
                .attr("name")
                .ok_or_else(|| BrowserError::WrongElement(locator.css()))?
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
                    .ok_or_else(|| BrowserError::WrongElement(locator.css()))?;
                let target =
                    page_url.join(href).map_err(|e| BrowserError::Navigation(e.to_string()))?;
                let target = checked_url(target.as_str())?;
                return self.load(self.client.get(target)).await;
            }
            if !is_submitter(&element) {
                return Err(BrowserError::WrongElement(locator.css()));
            }
            let edits = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .edits
                .clone();
            let submission = form_submission(&page.html, &page_url, &element, &edits)
                .ok_or_else(|| BrowserError::WrongElement(locator.css()))?;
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_hidden_browser_refuses_real_providers() {
        let browser = FormBrowser::new().unwrap();
        assert_eq!(browser.window_mode(), WindowMode::Hidden);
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
}
