// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Locators and a minimal HTML reader for the forwarding playbooks
//! (`specs/Email-Login-Link-Forwarding.md` § 4 "Tier-1 Playbook Contract").
//!
//! A playbook addresses elements with [`Locator`]s: a tag name plus attribute
//! equalities, which is the attribute-selector subset of CSS
//! (<https://www.w3.org/TR/selectors-4/#attribute-selectors>). A browser
//! backend that speaks CSS (Playwright, `ah browser`) receives
//! [`Locator::css`]; the hermetic test browser and every observer resolve the
//! same locator against a page snapshot with [`find`].
//!
//! The reader is deliberately small: it scans start tags, their attributes and
//! the text up to the next tag, and decodes the five predefined entities. It
//! is not a conforming HTML parser (<https://html.spec.whatwg.org/#parsing>),
//! and does not need to be: it reads pages the playbooks were written against
//! (the hermetic mocks, and snapshots a browser serializes), never arbitrary
//! markup whose structure decides a security property.

use reqwest::Url;

/// An element address: an optional tag name and attribute equalities, all of
/// which must hold. The CSS spelling is `tag[a="x"][b="y"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locator {
    tag: Option<String>,
    attrs: Vec<(String, String)>,
}

impl Locator {
    /// Any element whose `aria-label` is `label` — the accessible-name hook
    /// the playbooks prefer, because it survives markup refactors.
    pub fn aria(label: &str) -> Self {
        Self {
            tag: None,
            attrs: vec![("aria-label".to_string(), label.to_string())],
        }
    }

    /// A `tag` element whose `attr` is `value`.
    pub fn attr(tag: &str, attr: &str, value: &str) -> Self {
        Self {
            tag: Some(tag.to_ascii_lowercase()),
            attrs: vec![(attr.to_ascii_lowercase(), value.to_string())],
        }
    }

    /// This locator narrowed by one more attribute equality.
    pub fn and(mut self, attr: &str, value: &str) -> Self {
        self.attrs.push((attr.to_ascii_lowercase(), value.to_string()));
        self
    }

    /// The CSS selector spelling, with values escaped per
    /// <https://www.w3.org/TR/cssom-1/#serialize-a-string>.
    pub fn css(&self) -> String {
        let mut out = self.tag.clone().unwrap_or_default();
        for (name, value) in &self.attrs {
            let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
            out.push_str(&format!("[{name}=\"{escaped}\"]"));
        }
        out
    }

    /// Whether `element` matches.
    pub fn matches(&self, element: &Element) -> bool {
        self.tag.as_deref().is_none_or(|tag| element.tag == tag)
            && self
                .attrs
                .iter()
                .all(|(name, value)| element.attr(name) == Some(value.as_str()))
    }
}

impl std::fmt::Display for Locator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.css())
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

/// Decode the predefined XML entities plus `&#39;` / `&#x27;`.
fn decode_entities(raw: &str) -> String {
    raw.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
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
        let mut j = start + 1;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
            j += 1;
        }
        let tag = html[start + 1..j].to_ascii_lowercase();
        let (attrs, end) = parse_attributes(html, j);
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

/// Every element of `html` that `locator` matches.
pub fn find(html: &str, locator: &Locator) -> Vec<Element> {
    elements(html).into_iter().filter(|e| locator.matches(e)).collect()
}

/// Every `tag` element of `html` that carries attribute `attr`.
pub fn with_attr(html: &str, tag: &str, attr: &str) -> Vec<Element> {
    elements(html)
        .into_iter()
        .filter(|e| e.tag == tag && e.has_attr(attr))
        .collect()
}

/// The visible text of `html` (tags removed, entities decoded, whitespace
/// collapsed), for page-marker checks.
pub fn visible_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    decode_entities(&out).split_whitespace().collect::<Vec<_>>().join(" ")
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
}

impl FormEdits {
    fn value_of(&self, name: &str) -> Option<&str> {
        self.values.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn checked_value_of(&self, name: &str) -> Option<&str> {
        self.checked.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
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
    fn locators_match_and_spell_css() {
        let locator = Locator::attr("input", "name", "mode").and("value", "1");
        assert_eq!(locator.css(), r#"input[name="mode"][value="1"]"#);
        let found = find(PAGE, &locator);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].attr("aria-label"), Some("On"));
        assert_eq!(
            find(PAGE, &Locator::aria("Next page"))[0].attr("href"),
            Some("/next")
        );
        assert_eq!(
            Locator::aria(r#"say "hi""#).css(),
            r#"[aria-label="say \"hi\""]"#
        );
        assert!(visible_text(PAGE).contains("Settings"));
    }

    #[test]
    fn form_submission_applies_defaults_and_edits() {
        let url = Url::parse("http://127.0.0.1:9/page").unwrap();
        let save = &find(PAGE, &Locator::aria("Save"))[0];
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
        };
        let edited = form_submission(PAGE, &url, save, &edits).unwrap();
        assert!(edited.fields.contains(&("address".into(), "x@example.org".into())));
        assert!(edited.fields.contains(&("mode".into(), "1".into())));
        assert!(!edited.fields.contains(&("mode".into(), "0".into())));
        assert!(edited.fields.contains(&("forward".into(), "1".into())));
        assert!(edited.fields.contains(&("to".into(), "a@example.org".into())));
        let link = &find(PAGE, &Locator::aria("Next page"))[0];
        assert!(form_submission(PAGE, &url, link, &edits).is_none());
        assert!(!format!("{edited:?}").contains("x@example.org"));
    }
}
