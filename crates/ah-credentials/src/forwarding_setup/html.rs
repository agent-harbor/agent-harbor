// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Locators and a minimal HTML reader for the forwarding playbooks
//! (`specs/Email-Login-Link-Forwarding.md` § 4, "Reading the settings pages"
//! and "Library changes").
//!
//! A playbook addresses elements with [`Locator`]s. The production forms are
//! the ones a person would use to describe an element, and the ones that
//! survive markup refactors of the provider's pages:
//!
//! * [`Locator::role`] / [`Locator::role_any`] — an ARIA role and an exact
//!   accessible name (<https://www.w3.org/TR/wai-aria-1.2/#role_definitions>,
//!   <https://www.w3.org/TR/accname-1.2/>), which the automation host maps to
//!   Playwright's `getByRole(role, { name, exact: true })`;
//! * [`Locator::label`] — the text of an element's label, mapped to
//!   `getByLabel(text, { exact: true })` (<https://playwright.dev/docs/locators>);
//! * [`Locator::within`] — either of them, scoped to the descendants of the
//!   elements another locator matches.
//!
//! These travel to the host as JSON ([`Locator::wire`]). The CSS form
//! ([`Locator::attr`]: a tag plus attribute equalities, the attribute-selector
//! subset of CSS, <https://www.w3.org/TR/selectors-4/#attribute-selectors>)
//! is kept for the hermetic mocks only and has no wire form, so a production
//! backend refuses it.
//!
//! The hermetic `FormBrowser` resolves every form against the markup of the
//! page it loaded ([`super::dom`]). The flat reader below ([`elements`],
//! [`form_submission`]) scans start tags, their attributes and the text up to
//! the next tag, and decodes the five predefined entities. It is not a
//! conforming HTML parser (<https://html.spec.whatwg.org/#parsing>), and does
//! not need to be: it reads pages the playbooks were written against (the
//! hermetic mocks, and the confirmation page `ConfirmationFollower`
//! submits), never arbitrary markup whose structure decides a security
//! property.

use reqwest::Url;

/// The longest accessible name or label a wire locator may carry.
pub const MAX_LOCATOR_TEXT: usize = 256;
/// How deeply `within` may nest.
pub const MAX_LOCATOR_DEPTH: usize = 4;

/// The ARIA roles a production locator may name: the implicit roles of the
/// controls, landmarks and table parts the settings pages use
/// (<https://www.w3.org/TR/html-aam-1.0/#html-element-role-mappings>), plus
/// `switch` (Outlook's rule toggles, <https://www.w3.org/TR/wai-aria-1.2/#switch>)
/// and `list` (a rule's conditions and actions) for part B.
pub const LOCATOR_ROLES: &[&str] = &[
    "button", "link", "textbox", "radio", "checkbox", "combobox", "option", "region", "heading",
    "dialog", "row", "cell", "listitem", "group", "switch", "list",
];

/// An element address (module documentation).
#[derive(Clone, PartialEq, Eq)]
pub struct Locator {
    kind: LocatorKind,
    within: Option<Box<Locator>>,
}

/// The three forms of a [`Locator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocatorKind {
    /// A tag name and attribute equalities (hermetic mocks only).
    Css {
        tag: Option<String>,
        attrs: Vec<(String, String)>,
    },
    /// A role and, when given, an exact (whitespace-normalized) accessible
    /// name.
    Role { role: String, name: Option<String> },
    /// The exact (whitespace-normalized) text of an element's label.
    Label(String),
}

/// Collapse runs of whitespace into one space and trim, as accessible-name
/// comparison does (<https://www.w3.org/TR/accname-1.2/#computation-steps>,
/// "flat string").
pub fn normalize_text(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Locator {
    /// The element with ARIA `role` whose accessible name is exactly `name`.
    pub fn role(role: &str, name: &str) -> Self {
        Self {
            kind: LocatorKind::Role {
                role: role.to_ascii_lowercase(),
                name: Some(normalize_text(name)),
            },
            within: None,
        }
    }

    /// Every element with ARIA `role`, whatever its name.
    pub fn role_any(role: &str) -> Self {
        Self {
            kind: LocatorKind::Role {
                role: role.to_ascii_lowercase(),
                name: None,
            },
            within: None,
        }
    }

    /// The element whose label (a `<label>`, `aria-labelledby` or
    /// `aria-label`) is exactly `text`.
    pub fn label(text: &str) -> Self {
        Self {
            kind: LocatorKind::Label(normalize_text(text)),
            within: None,
        }
    }

    /// A `tag` element whose `attr` is `value` (hermetic mocks only: it has no
    /// wire form).
    pub fn attr(tag: &str, attr: &str, value: &str) -> Self {
        Self {
            kind: LocatorKind::Css {
                tag: Some(tag.to_ascii_lowercase()),
                attrs: vec![(attr.to_ascii_lowercase(), value.to_string())],
            },
            within: None,
        }
    }

    /// This CSS locator narrowed by one more attribute equality (no effect on
    /// the role and label forms).
    pub fn and(mut self, attr: &str, value: &str) -> Self {
        if let LocatorKind::Css { attrs, .. } = &mut self.kind {
            attrs.push((attr.to_ascii_lowercase(), value.to_string()));
        }
        self
    }

    /// This locator, restricted to descendants of the elements `scope`
    /// matches. A locator that is already scoped is scoped further out.
    pub fn within(mut self, scope: Locator) -> Self {
        self.within = Some(Box::new(match self.within.take() {
            None => scope,
            Some(existing) => existing.within(scope),
        }));
        self
    }

    pub(crate) fn kind(&self) -> &LocatorKind {
        &self.kind
    }

    /// The text a person sees on the element this locator names: the
    /// accessible name of a role locator, or the label text of a label
    /// locator; `None` for an unnamed role or a CSS locator. The manual
    /// forwarding recipes (§ 6 of `specs/Email-Login-Link-Forwarding.md`)
    /// quote the playbooks' labels through it, so a label the live
    /// verification corrects is corrected in both.
    pub fn accessible_name(&self) -> Option<&str> {
        match &self.kind {
            LocatorKind::Role { name, .. } => name.as_deref(),
            LocatorKind::Label(text) => Some(text),
            LocatorKind::Css { .. } => None,
        }
    }

    pub(crate) fn scope(&self) -> Option<&Locator> {
        self.within.as_deref()
    }

    /// The CSS selector spelling of a CSS locator, with values escaped per
    /// <https://www.w3.org/TR/cssom-1/#serialize-a-string>; `None` for the
    /// role and label forms.
    pub fn css(&self) -> Option<String> {
        let LocatorKind::Css { tag, attrs } = &self.kind else {
            return None;
        };
        let mut out = tag.clone().unwrap_or_default();
        for (name, value) in attrs {
            let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
            out.push_str(&format!("[{name}=\"{escaped}\"]"));
        }
        Some(out)
    }

    /// The JSON form the automation host takes:
    /// `{"role": "button", "name": "Next", "within": {...}}` or
    /// `{"label": "From"}`. `Err` for a CSS locator (mock only), a role
    /// outside [`LOCATOR_ROLES`], text longer than [`MAX_LOCATOR_TEXT`] or
    /// nesting deeper than [`MAX_LOCATOR_DEPTH`].
    pub fn wire(&self) -> Result<serde_json::Value, String> {
        self.wire_at(0)
    }

    fn wire_at(&self, depth: usize) -> Result<serde_json::Value, String> {
        if depth >= MAX_LOCATOR_DEPTH {
            return Err("the locator nests too deeply".to_string());
        }
        let mut value = match &self.kind {
            LocatorKind::Css { .. } => {
                return Err(format!(
                    "{self} is a CSS locator, which only the hermetic test browser accepts"
                ));
            }
            LocatorKind::Role { role, name } => {
                if !LOCATOR_ROLES.contains(&role.as_str()) {
                    return Err(format!("the role {role:?} is not one a locator may name"));
                }
                let mut value = serde_json::json!({ "role": role });
                if let Some(name) = name {
                    if name.is_empty() || name.len() > MAX_LOCATOR_TEXT {
                        return Err("the accessible name is empty or too long".to_string());
                    }
                    value["name"] = serde_json::json!(name);
                }
                value
            }
            LocatorKind::Label(text) => {
                if text.is_empty() || text.len() > MAX_LOCATOR_TEXT {
                    return Err("the label is empty or too long".to_string());
                }
                serde_json::json!({ "label": text })
            }
        };
        if let Some(scope) = &self.within {
            value["within"] = scope.wire_at(depth + 1)?;
        }
        Ok(value)
    }

    /// Whether `element` matches a CSS locator. Always `false` for the role
    /// and label forms, which need the document tree ([`super::dom`]).
    pub fn matches(&self, element: &Element) -> bool {
        let LocatorKind::Css { tag, attrs } = &self.kind else {
            return false;
        };
        tag.as_deref().is_none_or(|tag| element.tag == tag)
            && attrs.iter().all(|(name, value)| element.attr(name) == Some(value.as_str()))
    }
}

impl std::fmt::Display for Locator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            LocatorKind::Css { .. } => f.write_str(&self.css().unwrap_or_default())?,
            LocatorKind::Role {
                role,
                name: Some(name),
            } => write!(f, "{role} {name:?}")?,
            LocatorKind::Role { role, name: None } => write!(f, "any {role}")?,
            LocatorKind::Label(text) => write!(f, "label {text:?}")?,
        }
        if let Some(scope) = &self.within {
            write!(f, " within {scope}")?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for Locator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Locator({self})")
    }
}

/// One start tag of a page, with its attributes and the text after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    /// The lowercase tag name.
    pub tag: String,
    /// The attributes in source order, names lowercased, values decoded.
    pub attrs: Vec<(String, String)>,
    /// The decoded, trimmed text between this start tag and the next tag.
    pub text: String,
    /// The byte offset of the `<` that starts the tag.
    pub offset: usize,
}

impl Element {
    /// The value of attribute `name` (an attribute without a value reads as
    /// the empty string, as in the DOM).
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// Whether the boolean attribute `name` is present.
    pub fn has_attr(&self, name: &str) -> bool {
        self.attrs.iter().any(|(n, _)| n == name)
    }
}

/// Decode the predefined XML entities plus `&#39;` / `&#x27;` and `&nbsp;`.
pub(crate) fn decode_entities(raw: &str) -> String {
    raw.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", "\u{a0}")
        .replace("&amp;", "&")
}

/// Every start tag of `html`, in document order.
pub fn elements(html: &str) -> Vec<Element> {
    let bytes = html.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(rel) = html[i..].find('<') {
        let start = i + rel;
        i = start + 1;
        let Some(&next) = bytes.get(start + 1) else {
            break;
        };
        if !next.is_ascii_alphabetic() {
            continue; // an end tag, a comment, a doctype or a stray `<`
        }
        let (tag, attrs, end) = parse_start_tag(html, start);
        let text_end = html[end..].find('<').map_or(html.len(), |r| end + r);
        out.push(Element {
            tag,
            attrs,
            text: decode_entities(html[end..text_end].trim()),
            offset: start,
        });
        i = end;
    }
    out
}

/// Parse the start tag whose `<` is at `start`: its lowercase name, its
/// attributes, and the offset just past its `>`.
pub(crate) fn parse_start_tag(html: &str, start: usize) -> (String, Vec<(String, String)>, usize) {
    let bytes = html.as_bytes();
    let mut j = start + 1;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
        j += 1;
    }
    let tag = html[start + 1..j].to_ascii_lowercase();
    let (attrs, end) = parse_attributes(html, j);
    (tag, attrs, end)
}

/// Parse the attributes from `pos` to the end of the start tag; returns them
/// and the offset just past the closing `>`.
fn parse_attributes(html: &str, mut pos: usize) -> (Vec<(String, String)>, usize) {
    let bytes = html.as_bytes();
    let mut attrs = Vec::new();
    loop {
        while pos < bytes.len() && (bytes[pos].is_ascii_whitespace() || bytes[pos] == b'/') {
            pos += 1;
        }
        if pos >= bytes.len() {
            return (attrs, pos);
        }
        if bytes[pos] == b'>' {
            return (attrs, pos + 1);
        }
        let name_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'=' | b'>' | b'/')
        {
            pos += 1;
        }
        let name = html[name_start..pos].to_ascii_lowercase();
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let mut value = String::new();
        if pos < bytes.len() && bytes[pos] == b'=' {
            pos += 1;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < bytes.len() && matches!(bytes[pos], b'"' | b'\'') {
                let quote = bytes[pos] as char;
                let value_start = pos + 1;
                let value_end =
                    html[value_start..].find(quote).map_or(html.len(), |r| value_start + r);
                value = decode_entities(&html[value_start..value_end]);
                pos = (value_end + 1).min(html.len());
            } else {
                let value_start = pos;
                while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'>' {
                    pos += 1;
                }
                value = decode_entities(&html[value_start..pos]);
            }
        }
        if !name.is_empty() {
            attrs.push((name, value));
        }
    }
}

/// Every element of `html` that the CSS locator `locator` matches (the role
/// and label forms match nothing here; see [`super::dom::Document`]).
pub fn find(html: &str, locator: &Locator) -> Vec<Element> {
    elements(html).into_iter().filter(|e| locator.matches(e)).collect()
}

/// The value of the selected option of `select` (an element of `html`): the
/// option carrying `selected`, else the first option, as a browser does.
pub fn selected_option(html: &str, select: &Element) -> Option<String> {
    let close = html[select.offset..]
        .to_ascii_lowercase()
        .find("</select")
        .map_or(html.len(), |r| select.offset + r);
    let options: Vec<Element> = elements(&html[..close])
        .into_iter()
        .filter(|o| o.tag == "option" && o.offset > select.offset)
        .collect();
    options
        .iter()
        .find(|o| o.has_attr("selected"))
        .or(options.first())
        .map(|o| o.attr("value").map(str::to_string).unwrap_or_else(|| o.text.clone()))
}

/// How a form is submitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormMethod {
    /// `method="get"` (the default).
    Get,
    /// `method="post"`.
    Post,
}

/// A form submission a click on a submit control produces
/// (<https://html.spec.whatwg.org/#form-submission-algorithm>, the subset
/// used here: `application/x-www-form-urlencoded`, successful controls only).
#[derive(Clone, PartialEq, Eq)]
pub struct FormSubmission {
    /// The method.
    pub method: FormMethod,
    /// The resolved action URL.
    pub url: Url,
    /// The successful controls, in document order.
    pub fields: Vec<(String, String)>,
}

impl std::fmt::Debug for FormSubmission {
    // Field values can carry the inbound address; print names only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FormSubmission")
            .field("method", &self.method)
            .field("url", &self.url.as_str())
            .field(
                "fields",
                &self.fields.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// What the page's user changed before submitting: typed values, checked
/// radios and checkboxes, and selected options, keyed by control name.
#[derive(Debug, Default, Clone)]
pub struct FormEdits {
    /// `name → value` for text inputs and selects.
    pub values: Vec<(String, String)>,
    /// `name → value` of the radio or checkbox the user checked.
    pub checked: Vec<(String, String)>,
    /// `name → value` of the checkbox the user unchecked (Tier 2: a
    /// `check(ref, false)`). An uncheck after a check of the same box wins,
    /// and the other way round ([`Self::set_checkbox`]).
    pub unchecked: Vec<(String, String)>,
}

impl FormEdits {
    fn value_of(&self, name: &str) -> Option<&str> {
        self.values.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn checked_value_of(&self, name: &str) -> Option<&str> {
        self.checked.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn is_unchecked(&self, name: &str, value: &str) -> bool {
        self.unchecked.iter().any(|(n, v)| n == name && v == value)
    }

    /// Record that the checkbox `name` / `value` was set to `checked`.
    pub fn set_checkbox(&mut self, name: &str, value: &str, checked: bool) {
        let entry = (name.to_string(), value.to_string());
        self.checked.retain(|e| e != &entry);
        self.unchecked.retain(|e| e != &entry);
        if checked {
            self.checked.push(entry);
        } else {
            self.unchecked.push(entry);
        }
    }
}

/// The byte range of every `<form>` element of `html`.
fn form_ranges(html: &str) -> Vec<(Element, usize)> {
    let lower = html.to_ascii_lowercase();
    elements(html)
        .into_iter()
        .filter(|e| e.tag == "form")
        .map(|form| {
            let end = lower[form.offset..].find("</form").map_or(html.len(), |r| form.offset + r);
            (form, end)
        })
        .collect()
}

/// The submission a click on `submitter` (a submit button or input of
/// `html`, loaded from `page_url`) produces, with `edits` applied. `None` when
/// `submitter` is not inside a form.
pub fn form_submission(
    html: &str,
    page_url: &Url,
    submitter: &Element,
    edits: &FormEdits,
) -> Option<FormSubmission> {
    let (form, end) = form_ranges(html)
        .into_iter()
        .filter(|(form, end)| form.offset < submitter.offset && submitter.offset < *end)
        .max_by_key(|(form, _)| form.offset)?;
    let method = match form.attr("method").map(str::to_ascii_lowercase).as_deref() {
        Some("post") => FormMethod::Post,
        _ => FormMethod::Get,
    };
    let url = match form.attr("action").filter(|a| !a.is_empty()) {
        Some(action) => page_url.join(action).ok()?,
        None => page_url.clone(),
    };
    let mut fields = Vec::new();
    let controls: Vec<Element> = elements(&html[..end])
        .into_iter()
        .filter(|e| e.offset > form.offset && e.offset < end)
        .collect();
    let mut index = 0;
    while index < controls.len() {
        let control = &controls[index];
        index += 1;
        let Some(name) = control.attr("name").filter(|n| !n.is_empty()) else {
            continue;
        };
        if control.has_attr("disabled") {
            continue;
        }
        match control.tag.as_str() {
            "input" => {
                let kind = control.attr("type").unwrap_or("text").to_ascii_lowercase();
                let value = control.attr("value").unwrap_or_default();
                match kind.as_str() {
                    "radio" | "checkbox" => {
                        let default_on = if kind == "checkbox" { "on" } else { "" };
                        let value = if value.is_empty() { default_on } else { value };
                        let checked = match edits.checked_value_of(name) {
                            // A radio group has one checked member; an edit
                            // replaces the default.
                            Some(chosen) if kind == "radio" => chosen == value,
                            _ if edits.is_unchecked(name, value) => false,
                            Some(chosen) => chosen == value || control.has_attr("checked"),
                            None => control.has_attr("checked"),
                        };
                        if checked {
                            fields.push((name.to_string(), value.to_string()));
                        }
                    }
                    "submit" | "button" | "image" | "reset" => {
                        if control.offset == submitter.offset {
                            fields.push((name.to_string(), value.to_string()));
                        }
                    }
                    _ => {
                        let value = edits.value_of(name).unwrap_or(value);
                        fields.push((name.to_string(), value.to_string()));
                    }
                }
            }
            "button" => {
                if control.offset == submitter.offset {
                    let value = control.attr("value").unwrap_or_default();
                    fields.push((name.to_string(), value.to_string()));
                }
            }
            "select" => {
                let chosen = match edits.value_of(name) {
                    Some(value) => Some(value.to_string()),
                    None => selected_option(&html[..end], control),
                };
                if let Some(value) = chosen {
                    fields.push((name.to_string(), value));
                }
            }
            "textarea" => {
                let value = edits.value_of(name).map_or(control.text.clone(), str::to_string);
                fields.push((name.to_string(), value));
            }
            _ => {}
        }
    }
    Some(FormSubmission {
        method,
        url,
        fields,
    })
}

/// The default button of the form `field` (an element of `html`) belongs to:
/// the first submit button of that form in tree order, which pressing Enter
/// in a text field activates ("implicit submission",
/// <https://html.spec.whatwg.org/#implicit-submission>). `None` when `field`
/// is in no form or the form has no submit button (the spec's form without a
/// default button is not modelled: nothing here needs it).
pub fn default_button(html: &str, field: &Element) -> Option<Element> {
    let (form, end) = form_ranges(html)
        .into_iter()
        .filter(|(form, end)| form.offset < field.offset && field.offset < *end)
        .max_by_key(|(form, _)| form.offset)?;
    elements(&html[..end])
        .into_iter()
        .filter(|e| e.offset > form.offset)
        .find(is_submitter)
        .filter(|button| !button.has_attr("disabled"))
}

/// Whether `element` submits its form when clicked.
pub fn is_submitter(element: &Element) -> bool {
    match element.tag.as_str() {
        "button" => element.attr("type").is_none_or(|t| t.eq_ignore_ascii_case("submit")),
        "input" => element
            .attr("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("submit") || t.eq_ignore_ascii_case("image")),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!doctype html><h1>Settings</h1>
<form method="post" action="/save">
  <input type="hidden" name="token" value="t&amp;1">
  <input type="email" name="address" aria-label="Address" value="">
  <input type="radio" name="mode" value="0" aria-label="Off" checked>
  <input type="radio" name="mode" value="1" aria-label="On">
  <input type="checkbox" name="forward" value="1" aria-label="Forward it">
  <select name="to" aria-label="To"><option value="a@example.org">a</option><option value="b@example.org" selected>b</option></select>
  <button type="submit" name="op" value="save" aria-label="Save">Save</button>
</form>
<a href="/next" aria-label="Next page">Next</a>"#;

    #[test]
    fn css_locators_match_and_spell_css() {
        let locator = Locator::attr("input", "name", "mode").and("value", "1");
        assert_eq!(locator.css().unwrap(), r#"input[name="mode"][value="1"]"#);
        let found = find(PAGE, &locator);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].attr("aria-label"), Some("On"));
        assert_eq!(
            Locator::attr("a", "aria-label", r#"say "hi""#).css().unwrap(),
            r#"a[aria-label="say \"hi\""]"#
        );
        // A CSS locator has no wire form: production backends refuse it.
        assert!(locator.wire().is_err());
    }

    #[test]
    fn role_and_label_locators_have_a_bounded_wire_form() {
        let dialog = Locator::role("dialog", "Add a forwarding address");
        let next = Locator::role("button", "  Next ").within(dialog.clone());
        assert_eq!(
            next.wire().unwrap(),
            serde_json::json!({
                "role": "button",
                "name": "Next",
                "within": { "role": "dialog", "name": "Add a forwarding address" }
            })
        );
        assert_eq!(
            Locator::label("From").wire().unwrap(),
            serde_json::json!({ "label": "From" })
        );
        assert_eq!(
            Locator::role_any("row").wire().unwrap(),
            serde_json::json!({ "role": "row" })
        );
        assert_eq!(
            next.to_string(),
            r#"button "Next" within dialog "Add a forwarding address""#
        );
        // Unknown roles, oversized text and deep nesting are refused.
        assert!(Locator::role("script", "x").wire().is_err());
        assert!(Locator::label(&"x".repeat(MAX_LOCATOR_TEXT + 1)).wire().is_err());
        let mut deep = Locator::role_any("row");
        for _ in 0..MAX_LOCATOR_DEPTH {
            deep = Locator::role_any("cell").within(deep);
        }
        assert!(deep.wire().is_err());
        // `within` on a scoped locator scopes it further out.
        let nested = Locator::role_any("row")
            .within(Locator::role("region", "Filters"))
            .within(Locator::role("dialog", "Settings"));
        assert_eq!(
            nested.to_string(),
            r#"any row within region "Filters" within dialog "Settings""#
        );
    }

    #[test]
    fn form_submission_applies_defaults_and_edits() {
        let url = Url::parse("http://127.0.0.1:9/page").unwrap();
        let save = &find(PAGE, &Locator::attr("button", "aria-label", "Save"))[0];
        assert!(is_submitter(save));
        let plain = form_submission(PAGE, &url, save, &FormEdits::default()).unwrap();
        assert_eq!(plain.method, FormMethod::Post);
        assert_eq!(plain.url.as_str(), "http://127.0.0.1:9/save");
        assert_eq!(
            plain.fields,
            [
                ("token".into(), "t&1".into()),
                ("address".into(), String::new()),
                ("mode".into(), "0".into()),
                ("to".into(), "b@example.org".into()),
                ("op".into(), "save".into()),
            ]
        );
        let edits = FormEdits {
            values: vec![
                ("address".into(), "x@example.org".into()),
                ("to".into(), "a@example.org".into()),
            ],
            checked: vec![("mode".into(), "1".into()), ("forward".into(), "1".into())],
            unchecked: Vec::new(),
        };
        let edited = form_submission(PAGE, &url, save, &edits).unwrap();
        assert!(edited.fields.contains(&("address".into(), "x@example.org".into())));
        assert!(edited.fields.contains(&("mode".into(), "1".into())));
        assert!(!edited.fields.contains(&("mode".into(), "0".into())));
        assert!(edited.fields.contains(&("forward".into(), "1".into())));
        assert!(edited.fields.contains(&("to".into(), "a@example.org".into())));
        let link = &find(PAGE, &Locator::attr("a", "aria-label", "Next page"))[0];
        assert!(form_submission(PAGE, &url, link, &edits).is_none());
        assert!(!format!("{edited:?}").contains("x@example.org"));
    }

    #[test]
    fn enter_activates_the_first_submit_button_of_the_form() {
        let address = &find(PAGE, &Locator::attr("input", "name", "address"))[0];
        let save = default_button(PAGE, address).expect("the form's default button");
        assert_eq!(save.attr("value"), Some("save"));
        // The first submit button wins, even when a later one is the
        // visible "Save"; a disabled one blocks implicit submission.
        let two = r#"<form method="post"><input name="v" aria-label="Value">
<button name="op" value="add" hidden>Add</button><button name="op" value="save">Save</button></form>
<form><input name="w" aria-label="Other"><button disabled>Go</button></form>
<input name="loose" aria-label="Loose">"#;
        let value = &find(two, &Locator::attr("input", "name", "v"))[0];
        assert_eq!(
            default_button(two, value).unwrap().attr("value"),
            Some("add")
        );
        let other = &find(two, &Locator::attr("input", "name", "w"))[0];
        assert!(default_button(two, other).is_none());
        let loose = &find(two, &Locator::attr("input", "name", "loose"))[0];
        assert!(default_button(two, loose).is_none());
    }
}
