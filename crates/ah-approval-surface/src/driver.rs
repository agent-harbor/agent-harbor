// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The page the surface shows, as the guard sees it.
//!
//! [`PageDriver`] is the small set of things Agent Harbor can do to the page of
//! an approval request's surface: read the page's address and its form
//! controls, navigate, click, and set a control's value. Notably there is no
//! raw keyboard input and no script evaluation: the only way to put text into
//! the page is [`PageDriver::set_value`], which the guard
//! ([`crate::guard::GuardedSurface`]) calls only for a control it has
//! classified. [`crate::cdp::CdpPageDriver`] drives a real Chromium through the
//! Chrome DevTools Protocol.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::field::FieldDescriptor;

/// Why the page could not be read or driven. Messages never carry a value that
/// was being set.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DriverError {
    /// The browser could not be reached.
    #[error("the surface's browser could not be reached: {0}")]
    Connect(String),
    /// The browser is within reach of another process of the user (dumpable
    /// or traced), so it is not driven (APR-AREQ6,
    /// [`crate::nodump::confirm_surface_browser`]).
    #[error(
        "the surface's browser is not out of reach of the user's other processes (APR-AREQ6), \
         so it is not driven: {0}"
    )]
    Exposed(String),
    /// The browser answered something the driver does not understand, or an
    /// error.
    #[error("the surface's browser failed: {0}")]
    Protocol(String),
    /// The browser did not answer in time.
    #[error("the surface's browser did not answer in time")]
    Timeout,
    /// The selector matched nothing.
    #[error("no element matches '{0}'")]
    NoSuchElement(String),
    /// The selector matched more than one element, so the field it names is
    /// not known.
    #[error("'{selector}' matches {count} elements; a selector must name exactly one")]
    AmbiguousSelector {
        /// The selector.
        selector: String,
        /// How many elements matched.
        count: usize,
    },
    /// The selector is not valid CSS.
    #[error("'{0}' is not a valid selector")]
    InvalidSelector(String),
    /// The element is not a form control.
    #[error("'{0}' is not a form control")]
    NotAField(String),
    /// The control is not what it was when the guard classified it.
    #[error("'{0}' changed while the action ran; nothing was entered")]
    FieldChanged(String),
    /// A `<select>` has no option for the value.
    #[error("'{0}' has no option for the value")]
    NoSuchOption(String),
}

/// What clicking an element would do, as far as the guard needs to know.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClickTarget {
    /// Lowercase tag of the element.
    pub tag: String,
    /// The element submits a form (a submit `<button>`, an `<input
    /// type=submit|image>`) that is in a form.
    pub submits_form: bool,
    /// Every form control of the form the click would submit.
    pub form_fields: Vec<FieldDescriptor>,
}

/// The page of an approval request's surface.
#[async_trait]
pub trait PageDriver: Send {
    /// The page's current address.
    async fn url(&mut self) -> Result<String, DriverError>;

    /// Load `url` and wait for the page to finish loading.
    async fn navigate(&mut self, url: &str) -> Result<(), DriverError>;

    /// Every visible-or-not form control of the page's main frame that takes
    /// input (not buttons, checkboxes, radios, files or hidden inputs), each
    /// with a selector that names exactly it.
    async fn fields(&mut self) -> Result<Vec<FieldDescriptor>, DriverError>;

    /// The control `selector` names; an error unless it names exactly one form
    /// control.
    async fn describe(&mut self, selector: &str) -> Result<FieldDescriptor, DriverError>;

    /// What clicking `selector` would do; an error unless it names exactly one
    /// element.
    async fn click_target(&mut self, selector: &str) -> Result<ClickTarget, DriverError>;

    /// Click `selector`.
    async fn click(&mut self, selector: &str) -> Result<(), DriverError>;

    /// Set the value of the control `selector` names to `value`, in one step
    /// that first re-reads the control and gives up unless it is still
    /// `expected` (so the control the guard classified is the control that
    /// receives the value). For a `<select>`, `value` is matched against the
    /// options' values and texts.
    async fn set_value(
        &mut self,
        selector: &str,
        value: &str,
        expected: &FieldDescriptor,
    ) -> Result<(), DriverError>;
}
