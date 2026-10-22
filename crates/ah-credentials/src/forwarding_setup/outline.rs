// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The read actions of the Tier-2 setup agent: the accessibility outline of
//! the active page, element references, and the reference-addressed actions
//! (`specs/Email-Login-Link-Forwarding.md` § 5, "Tools"; Credential-Automation
//! M23 part T2A).
//!
//! A Tier-1 playbook addresses elements with [`super::Locator`]s it was
//! written with. The Tier-2 agent does not know the page in advance, so it
//! reads an [`Outline`] — the page's path, its headings, and its landmarks,
//! record containers (rows, list items, groups) and interactive elements,
//! each with a short [`ElementRef`] (`e1`, `e2`, …) — and acts on those
//! references. The production backend builds the outline from Chrome
//! DevTools Protocol `Accessibility.getFullAXTree`
//! (<https://chromedevtools.github.io/devtools-protocol/tot/Accessibility/#method-getFullAXTree>)
//! and resolves a reference to the DOM node it was built from
//! (`DOM.resolveNode`); the hermetic `FormBrowser` builds it from the markup
//! it loaded ([`super::dom`]).
//!
//! What an outline never carries: static paragraph text, markup, cookies,
//! storage, a screenshot, or the value of a password field. Every string is
//! capped ([`MAX_OUTLINE_NAME_CHARS`], [`MAX_OUTLINE_OPTIONS`]) and the whole
//! outline is bounded ([`MAX_OUTLINE_ELEMENTS`], [`MAX_OUTLINE_BYTES`]);
//! `truncated` says when more exists.
//!
//! [`FoundText`] is the answer of the harness-only text search
//! ([`super::SetupBrowser::find_text`]) the scope gate runs: the text of each
//! record container whose text contains a needle (the login address). It is
//! never sent to the model.

use serde::{Deserialize, Serialize};

use super::browser::ElementOption;

/// The most elements one outline lists.
pub const MAX_OUTLINE_ELEMENTS: usize = 400;
/// The most bytes one outline's elements serialize to (JSON).
pub const MAX_OUTLINE_BYTES: usize = 48 * 1024;
/// The longest accessible name an outline element carries, in characters.
pub const MAX_OUTLINE_NAME_CHARS: usize = 120;
/// The most options of one select an outline lists.
pub const MAX_OUTLINE_OPTIONS: usize = 50;
/// The most text [`super::SetupBrowser::read_text`] returns, in bytes.
pub const MAX_READ_TEXT_BYTES: usize = 2048;
/// The most hits [`super::SetupBrowser::find_text`] returns.
pub const MAX_FOUND_TEXTS: usize = 50;
/// The longest needle [`super::SetupBrowser::find_text`] accepts.
pub const MAX_FIND_NEEDLE_CHARS: usize = 256;

/// The roles an outline lists: landmarks, record containers, headings and
/// interactive elements (WAI-ARIA 1.2, <https://www.w3.org/TR/wai-aria-1.2/#role_definitions>).
/// Cells, tables, lists, options and generic containers are left out: a
/// row or list item carries their text, and a select lists its options.
pub const OUTLINE_ROLES: &[&str] = &[
    // Interactive.
    "button",
    "link",
    "textbox",
    "searchbox",
    "checkbox",
    "radio",
    "combobox",
    "listbox",
    "switch",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "tab",
    "spinbutton",
    "slider",
    // Headings.
    "heading",
    // Landmarks and dialogs.
    "main",
    "navigation",
    "region",
    "form",
    "banner",
    "contentinfo",
    "complementary",
    "search",
    "dialog",
    "alertdialog",
    // Record containers.
    "row",
    "listitem",
    "group",
];

/// Whether `role` is listed in an outline.
pub fn is_outline_role(role: &str) -> bool {
    OUTLINE_ROLES.contains(&role)
}

/// The roles a value is typed into.
pub fn is_text_entry_role(role: &str) -> bool {
    matches!(role, "textbox" | "searchbox" | "spinbutton" | "combobox")
}

/// A reference to an element of the latest outline (`e<N>`). Valid until the next navigation or
/// committing action (the backend refuses a stale one).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ElementRef(pub String);

impl ElementRef {
    /// `e<index>` (outline references are 1-based).
    pub fn outline(index: usize) -> Self {
        Self(format!("e{index}"))
    }

    /// Whether `raw` has the shape of a reference: `e` and 1-4 digits.
    /// Anything else is refused before it reaches a backend.
    pub fn is_valid(raw: &str) -> bool {
        let mut chars = raw.chars();
        chars.next() == Some('e')
            && (2..=5).contains(&raw.len())
            && chars.all(|c| c.is_ascii_digit())
    }

    /// The reference as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ElementRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// One element of an [`Outline`].
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineElement {
    /// The reference actions name it by.
    pub reference: ElementRef,
    /// The ARIA role (one of [`OUTLINE_ROLES`]).
    pub role: String,
    /// The accessible name, at most [`MAX_OUTLINE_NAME_CHARS`] characters.
    #[serde(default)]
    pub name: String,
    /// The value of a form control (never of a password field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The checked state of a checkbox, radio button or switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    /// The selected state of a tab or option-like element.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    /// The expanded state of a disclosure or combobox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    /// Whether the control is disabled.
    #[serde(default)]
    pub disabled: bool,
    /// A select's options (at most [`MAX_OUTLINE_OPTIONS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ElementOption>,
    /// The `type` attribute of an `input` (raw, lowercase), which the
    /// harness's sensitive-field rule reads. Not sent to the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_type: Option<String>,
    /// The `autocomplete` attribute of a form control (raw, lowercase), for
    /// the same rule. Not sent to the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autocomplete: Option<String>,
}

impl std::fmt::Debug for OutlineElement {
    // Names and values can carry the login address: sizes only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutlineElement")
            .field("reference", &self.reference)
            .field("role", &self.role)
            .field("name_len", &self.name.len())
            .field("has_value", &self.value.is_some())
            .field("checked", &self.checked)
            .field("disabled", &self.disabled)
            .field("options", &self.options.len())
            .finish()
    }
}

/// The active page as the Tier-2 agent may read it (module documentation).
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outline {
    /// The page URL after redirects (the harness strips the query and the
    /// fragment before anything leaves it).
    pub url: String,
    /// The text of each heading, in document order.
    #[serde(default)]
    pub headings: Vec<String>,
    /// The listed elements, in document order.
    #[serde(default)]
    pub elements: Vec<OutlineElement>,
    /// Whether more elements exist than the outline lists.
    #[serde(default)]
    pub truncated: bool,
}

impl std::fmt::Debug for Outline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outline")
            .field("url", &self.url)
            .field("headings", &self.headings.len())
            .field("elements", &self.elements.len())
            .field("truncated", &self.truncated)
            .finish()
    }
}

impl Outline {
    /// The element with `reference`.
    pub fn element(&self, reference: &ElementRef) -> Option<&OutlineElement> {
        self.elements.iter().find(|e| &e.reference == reference)
    }
}

/// An action on a referenced element. `Fill` carries a value the harness
/// chose (a slot's value or the confirmation code), never the model's text.
#[derive(Clone, PartialEq, Eq)]
pub enum RefAction {
    /// Click it.
    Click,
    /// Press Enter in it.
    PressEnter,
    /// Set a checkbox, radio button or switch.
    Check(bool),
    /// Choose the option with this value.
    Select(String),
    /// Type this value (replacing what is there).
    Fill(String),
}

impl RefAction {
    /// The stable name of the action (logs and wire format).
    pub fn name(&self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::PressEnter => "press",
            Self::Check(true) => "check",
            Self::Check(false) => "uncheck",
            Self::Select(_) => "select",
            Self::Fill(_) => "fill",
        }
    }

    /// Whether the action may navigate (the backend then waits for the page
    /// to settle and the harness invalidates the references).
    pub fn may_navigate(&self) -> bool {
        matches!(self, Self::Click | Self::PressEnter)
    }
}

impl std::fmt::Debug for RefAction {
    // A fill value can be the login address or the confirmation code.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fill(_) => f.write_str("Fill(<redacted>)"),
            Self::Select(_) => f.write_str("Select(<redacted>)"),
            other => f.write_str(other.name()),
        }
    }
}

/// One hit of the harness-only text search: the text of a record container
/// whose text contains the needle (module documentation). Never sent to the
/// model.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundText {
    /// The container's role (empty when it has none).
    #[serde(default)]
    pub role: String,
    /// Its whitespace-collapsed text, at most [`MAX_READ_TEXT_BYTES`].
    pub text: String,
    /// Whether the text was cut.
    #[serde(default)]
    pub truncated: bool,
}

impl std::fmt::Debug for FoundText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FoundText")
            .field("role", &self.role)
            .field("text_len", &self.text.len())
            .field("truncated", &self.truncated)
            .finish()
    }
}

/// The step-up lexicon of the sensitive-field rule
/// (`specs/Email-Login-Link-Forwarding.md` § 5, "Rules the harness enforces",
/// rule 1): a text box whose accessible name contains one of these is the
/// operator's to fill, unless a forwarding confirmation code is pending.
pub const STEP_UP_FIELD_LEXICON: &[&str] = &[
    "password",
    "passcode",
    "one-time",
    "one time",
    "verification code",
    "security code",
    "2fa",
    "two-step",
    "two step",
    "two-factor",
    "authenticator",
];

/// The `autocomplete` tokens that mark a credential field
/// (<https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#autofill>).
pub const CREDENTIAL_AUTOCOMPLETE: &[&str] = &["current-password", "new-password", "one-time-code"];

/// Whether `element` is sensitive (rule 1): a password `input`, a control
/// whose `autocomplete` names a credential, or a text box whose accessible
/// name matches the step-up lexicon while no forwarding confirmation code is
/// pending. The rule lives here, once, for every backend: the backends report
/// the raw `type` and `autocomplete`, and the harness decides.
pub fn is_sensitive(element: &OutlineElement, confirmation_code_pending: bool) -> bool {
    if element.input_type.as_deref() == Some("password") {
        return true;
    }
    if let Some(tokens) = element.autocomplete.as_deref() {
        if tokens.split_whitespace().any(|t| CREDENTIAL_AUTOCOMPLETE.contains(&t)) {
            return true;
        }
    }
    if confirmation_code_pending || !is_text_entry_role(&element.role) {
        return false;
    }
    let name = element.name.to_lowercase();
    STEP_UP_FIELD_LEXICON.iter().any(|word| name.contains(word))
}

/// `text` cut to at most `max_chars` characters.
pub fn cap_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// `text` cut to at most `max_bytes` bytes on a character boundary, and
/// whether it was cut.
pub fn cap_bytes(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

/// Apply the outline bounds to `elements` (module documentation): at most
/// [`MAX_OUTLINE_ELEMENTS`] and [`MAX_OUTLINE_BYTES`] of JSON. Returns the
/// kept elements and whether any was dropped.
pub fn bound_elements(elements: Vec<OutlineElement>) -> (Vec<OutlineElement>, bool) {
    let mut kept = Vec::new();
    let mut bytes = 0usize;
    let total = elements.len();
    for element in elements {
        if kept.len() >= MAX_OUTLINE_ELEMENTS {
            break;
        }
        let size = serde_json::to_vec(&element).map(|v| v.len()).unwrap_or(usize::MAX);
        if bytes.saturating_add(size) > MAX_OUTLINE_BYTES {
            break;
        }
        bytes += size;
        kept.push(element);
    }
    let truncated = kept.len() < total;
    (kept, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn textbox(name: &str) -> OutlineElement {
        OutlineElement {
            reference: ElementRef::outline(1),
            role: "textbox".into(),
            name: name.into(),
            ..OutlineElement::default()
        }
    }

    #[test]
    fn sensitive_fields_follow_rule_one() {
        let mut password = textbox("Your secret");
        password.input_type = Some("password".into());
        assert!(is_sensitive(&password, true), "a password input always is");
        let mut otp = textbox("Code");
        otp.autocomplete = Some("one-time-code".into());
        assert!(
            is_sensitive(&otp, true),
            "autocomplete one-time-code always is"
        );
        let code = textbox("Verification code");
        assert!(is_sensitive(&code, false), "a 2FA-named box is");
        assert!(
            !is_sensitive(&code, true),
            "but not while a forwarding confirmation code is pending"
        );
        assert!(!is_sensitive(&textbox("Send to"), false));
        let mut button = textbox("Enter your password");
        button.role = "button".into();
        assert!(!is_sensitive(&button, false), "only text boxes by name");
    }

    #[test]
    fn references_have_a_closed_shape() {
        for ok in ["e1", "e400", "e9999"] {
            assert!(ElementRef::is_valid(ok), "{ok}");
        }
        for bad in ["", "e", "x1", "t3", "e1a", "e12345", "E1", "e-1", "t 1"] {
            assert!(!ElementRef::is_valid(bad), "{bad}");
        }
    }

    #[test]
    fn outlines_are_bounded() {
        let many: Vec<OutlineElement> = (1..=MAX_OUTLINE_ELEMENTS + 5)
            .map(|i| OutlineElement {
                reference: ElementRef::outline(i),
                role: "button".into(),
                name: "x".into(),
                ..OutlineElement::default()
            })
            .collect();
        let (kept, truncated) = bound_elements(many);
        assert!(truncated && kept.len() == MAX_OUTLINE_ELEMENTS);
        let big: Vec<OutlineElement> = (1..=200)
            .map(|i| OutlineElement {
                reference: ElementRef::outline(i),
                role: "button".into(),
                name: "n".repeat(MAX_OUTLINE_NAME_CHARS),
                value: Some("v".repeat(400)),
                ..OutlineElement::default()
            })
            .collect();
        let (kept, truncated) = bound_elements(big);
        assert!(truncated && kept.len() < 200);
        assert_eq!(cap_bytes("éé", 3), ("é".to_string(), true));
        let element = textbox("alice.login-secret@example.test");
        assert!(!format!("{element:?}").contains("secret"));
        assert!(!format!("{:?}", RefAction::Fill("123456".into())).contains("123456"));
    }
}
