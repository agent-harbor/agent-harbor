// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A small document tree for the hermetic `FormBrowser`
//! (`specs/Email-Login-Link-Forwarding.md` § 4, "Library changes").
//!
//! The production backend resolves role and label locators with
//! Playwright's `getByRole` / `getByLabel` in a real browser. The hermetic
//! browser resolves the same locators here, against the markup of the page it
//! loaded, so the playbooks run in milliseconds without a browser. The
//! real-backend hermetic test drives the same locators through Playwright
//! against the same mock, so a gap between the two implementations fails a
//! test instead of hiding.
//!
//! What is implemented, deliberately small:
//!
//! * **Tree building**: start and end tags, void elements, raw-text
//!   `script` / `style` / `title`, comments and doctypes skipped, and the
//!   implied end of `li`, `option`, `p`, `tr`, `td` and `th` when a sibling of
//!   the same kind starts. Enough for well-formed server-rendered markup; it
//!   is not the HTML parsing algorithm (<https://html.spec.whatwg.org/#parsing>).
//! * **Roles**: an explicit `role` attribute, else the implicit role of the
//!   element (<https://www.w3.org/TR/html-aam-1.0/#html-element-role-mappings>)
//!   for the elements settings pages use. A `section` is a `region` only when
//!   it has an accessible name, as in HTML-AAM.
//! * **Accessible names**, the subset of
//!   <https://www.w3.org/TR/accname-1.2/#computation-steps> the mocks need:
//!   `aria-labelledby`, `aria-label`, `<label for>` and wrapping labels
//!   (embedded controls excluded from the label text), a button input's
//!   `value`, `alt`, text content for roles that take their name from
//!   content, then `title`.
//! * **Hidden elements** (`hidden`, `aria-hidden="true"`, `<input
//!   type="hidden">`, and the document head) match no role or label locator,
//!   as Playwright excludes them.

use super::browser::{ElementInfo, ElementOption, MAX_ELEMENT_TEXT};
use super::html::{
    Element, Locator, LocatorKind, decode_entities, normalize_text, parse_start_tag,
};
use super::outline::{
    MAX_OUTLINE_NAME_CHARS, MAX_OUTLINE_OPTIONS, OutlineElement, cap_chars, is_outline_role,
};

/// Elements that never have content (<https://html.spec.whatwg.org/#void-elements>).
const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];

/// Elements whose content is raw text, not markup.
const RAW_TEXT_ELEMENTS: &[&str] = &["script", "style", "title", "textarea"];

/// Elements a sibling of the same kind implicitly closes.
const SELF_CLOSING_SIBLINGS: &[&str] = &["li", "option", "p", "tr", "td", "th"];

/// Roles whose accessible name comes from their content
/// (<https://www.w3.org/TR/wai-aria-1.2/#namefromcontent>).
const NAME_FROM_CONTENT: &[&str] = &[
    "button",
    "link",
    "heading",
    "cell",
    "columnheader",
    "row",
    "option",
    "tab",
    "menuitem",
    "checkbox",
    "radio",
    "switch",
    "treeitem",
    "tooltip",
];

#[derive(Debug, Clone)]
enum Child {
    Element(usize),
    Text(String),
}

#[derive(Debug, Clone)]
struct Node {
    tag: String,
    attrs: Vec<(String, String)>,
    offset: usize,
    parent: Option<usize>,
    children: Vec<Child>,
}

impl Node {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn has_attr(&self, name: &str) -> bool {
        self.attrs.iter().any(|(n, _)| n == name)
    }

    fn input_type(&self) -> String {
        self.attr("type").unwrap_or("text").to_ascii_lowercase()
    }
}

/// A parsed page (module documentation).
#[derive(Debug, Clone)]
pub struct Document {
    nodes: Vec<Node>,
    roots: Vec<Child>,
}

impl Document {
    /// Build the tree of `html`.
    pub fn parse(html: &str) -> Self {
        let bytes = html.as_bytes();
        let mut doc = Document {
            nodes: Vec::new(),
            roots: Vec::new(),
        };
        let mut stack: Vec<usize> = Vec::new();
        let mut i = 0;
        while i < html.len() {
            let Some(rel) = html[i..].find('<') else {
                doc.push_text(&stack, &html[i..]);
                break;
            };
            let start = i + rel;
            if start > i {
                doc.push_text(&stack, &html[i..start]);
            }
            let next = bytes.get(start + 1).copied();
            if html[start..].starts_with("<!--") {
                i = html[start + 4..].find("-->").map_or(html.len(), |r| start + 4 + r + 3);
                continue;
            }
            match next {
                Some(b'!') | Some(b'?') => {
                    i = html[start..].find('>').map_or(html.len(), |r| start + r + 1);
                }
                Some(b'/') => {
                    let name_start = start + 2;
                    let mut j = name_start;
                    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-')
                    {
                        j += 1;
                    }
                    let tag = html[name_start..j].to_ascii_lowercase();
                    if let Some(pos) = stack.iter().rposition(|&n| doc.nodes[n].tag == tag) {
                        stack.truncate(pos);
                    }
                    i = html[j..].find('>').map_or(html.len(), |r| j + r + 1);
                }
                Some(c) if c.is_ascii_alphabetic() => {
                    let (tag, attrs, end) = parse_start_tag(html, start);
                    if SELF_CLOSING_SIBLINGS.contains(&tag.as_str()) {
                        if let Some(&top) = stack.last() {
                            let top_tag = doc.nodes[top].tag.as_str();
                            let closes = top_tag == tag
                                || (tag == "tr" && matches!(top_tag, "td" | "th"))
                                || (matches!(tag.as_str(), "td" | "th")
                                    && matches!(top_tag, "td" | "th"));
                            if closes {
                                stack.pop();
                                if tag == "tr" {
                                    if let Some(&tr) = stack.last() {
                                        if doc.nodes[tr].tag == "tr" {
                                            stack.pop();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let id = doc.nodes.len();
                    doc.nodes.push(Node {
                        tag: tag.clone(),
                        attrs,
                        offset: start,
                        parent: stack.last().copied(),
                        children: Vec::new(),
                    });
                    match stack.last() {
                        Some(&parent) => doc.nodes[parent].children.push(Child::Element(id)),
                        None => doc.roots.push(Child::Element(id)),
                    }
                    i = end;
                    let self_closed = html[..end].ends_with("/>");
                    if VOID_ELEMENTS.contains(&tag.as_str()) || self_closed {
                        continue;
                    }
                    if RAW_TEXT_ELEMENTS.contains(&tag.as_str()) {
                        let close = format!("</{tag}");
                        let content_end = html[end..]
                            .to_ascii_lowercase()
                            .find(&close)
                            .map_or(html.len(), |r| end + r);
                        if tag == "textarea" || tag == "title" {
                            let text = decode_entities(&html[end..content_end]);
                            doc.nodes[id].children.push(Child::Text(text));
                        }
                        i = html[content_end..]
                            .find('>')
                            .map_or(html.len(), |r| content_end + r + 1);
                        continue;
                    }
                    stack.push(id);
                }
                _ => {
                    // A stray `<`: text.
                    doc.push_text(&stack, "<");
                    i = start + 1;
                }
            }
        }
        doc
    }

    fn push_text(&mut self, stack: &[usize], raw: &str) {
        if raw.is_empty() {
            return;
        }
        let text = Child::Text(decode_entities(raw));
        match stack.last() {
            Some(&parent) => self.nodes[parent].children.push(text),
            None => self.roots.push(text),
        }
    }

    /// Every element in document order.
    fn all(&self) -> impl Iterator<Item = usize> + '_ {
        0..self.nodes.len()
    }

    fn descendants(&self, id: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut pending: Vec<usize> = self.nodes[id]
            .children
            .iter()
            .rev()
            .filter_map(|c| match c {
                Child::Element(e) => Some(*e),
                Child::Text(_) => None,
            })
            .collect();
        while let Some(next) = pending.pop() {
            out.push(next);
            for child in self.nodes[next].children.iter().rev() {
                if let Child::Element(e) = child {
                    pending.push(*e);
                }
            }
        }
        out
    }

    fn is_ancestor(&self, ancestor: usize, mut id: usize) -> bool {
        while let Some(parent) = self.nodes[id].parent {
            if parent == ancestor {
                return true;
            }
            id = parent;
        }
        false
    }

    fn by_id(&self, html_id: &str) -> Option<usize> {
        self.all().find(|&n| self.nodes[n].attr("id") == Some(html_id))
    }

    /// The flat [`Element`] of node `id`, for the form-submission reader.
    pub fn element(&self, id: usize) -> Element {
        let node = &self.nodes[id];
        let text = node
            .children
            .iter()
            .find_map(|c| match c {
                Child::Text(t) => Some(t.trim().to_string()),
                Child::Element(_) => None,
            })
            .unwrap_or_default();
        Element {
            tag: node.tag.clone(),
            attrs: node.attrs.clone(),
            text,
            offset: node.offset,
        }
    }

    /// Whether node `id` is hidden from the accessibility tree.
    fn is_hidden(&self, id: usize) -> bool {
        let node = &self.nodes[id];
        if node.tag == "input" && node.input_type() == "hidden" {
            return true;
        }
        let mut current = Some(id);
        while let Some(n) = current {
            let node = &self.nodes[n];
            if node.has_attr("hidden")
                || node.attr("aria-hidden") == Some("true")
                || matches!(node.tag.as_str(), "head" | "script" | "style" | "template")
            {
                return true;
            }
            current = node.parent;
        }
        false
    }

    /// The text content of node `id` (whitespace not yet collapsed).
    /// `skip_controls` leaves out embedded form controls, as a label's text
    /// does in the accessible-name computation.
    fn raw_text(&self, id: usize, skip_controls: bool, out: &mut String) {
        for child in &self.nodes[id].children {
            match child {
                Child::Text(text) => out.push_str(text),
                Child::Element(e) => {
                    let tag = self.nodes[*e].tag.as_str();
                    if matches!(tag, "script" | "style") {
                        continue;
                    }
                    if skip_controls && matches!(tag, "input" | "select" | "textarea" | "button") {
                        continue;
                    }
                    out.push(' ');
                    self.raw_text(*e, skip_controls, out);
                    out.push(' ');
                }
            }
        }
    }

    /// The whitespace-collapsed text content of node `id`.
    pub fn text_content(&self, id: usize) -> String {
        let mut out = String::new();
        self.raw_text(id, false, &mut out);
        normalize_text(&out)
    }

    fn label_text(&self, id: usize) -> String {
        let mut out = String::new();
        self.raw_text(id, true, &mut out);
        normalize_text(&out)
    }

    /// The ARIA role of node `id` (module documentation).
    pub fn role(&self, id: usize) -> Option<String> {
        let node = &self.nodes[id];
        if let Some(explicit) = node.attr("role").and_then(|r| r.split_whitespace().next()) {
            return Some(explicit.to_ascii_lowercase());
        }
        let role = match node.tag.as_str() {
            "a" | "area" if node.has_attr("href") => "link",
            "button" => "button",
            "input" => match node.input_type().as_str() {
                "button" | "submit" | "reset" | "image" => "button",
                "checkbox" => "checkbox",
                "radio" => "radio",
                "text" | "email" | "tel" | "url" | "" => "textbox",
                "search" => "searchbox",
                "number" => "spinbutton",
                "range" => "slider",
                _ => return None,
            },
            "textarea" => "textbox",
            "select" => {
                let size = node.attr("size").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                if node.has_attr("multiple") || size > 1 {
                    "listbox"
                } else {
                    "combobox"
                }
            }
            "option" => "option",
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading",
            "section" if self.has_author_name(id) => "region",
            "dialog" => "dialog",
            "tr" => "row",
            "td" => "cell",
            "th" => "columnheader",
            "li" => "listitem",
            "ul" | "ol" => "list",
            "table" => "table",
            "fieldset" => "group",
            "nav" => "navigation",
            "main" => "main",
            "form" if self.has_author_name(id) => "form",
            "img" if node.attr("alt").is_some_and(|a| !a.is_empty()) => "img",
            _ => return None,
        };
        Some(role.to_string())
    }

    fn has_author_name(&self, id: usize) -> bool {
        let node = &self.nodes[id];
        node.attr("aria-label").is_some_and(|l| !l.trim().is_empty())
            || node.attr("aria-labelledby").is_some_and(|l| !l.trim().is_empty())
    }

    fn labelledby_text(&self, id: usize) -> Option<String> {
        let ids = self.nodes[id].attr("aria-labelledby")?;
        let text = ids
            .split_whitespace()
            .filter_map(|ref_id| self.by_id(ref_id))
            .map(|n| self.label_text(n))
            .collect::<Vec<_>>()
            .join(" ");
        Some(normalize_text(&text)).filter(|t| !t.is_empty())
    }

    /// The texts of the `<label>` elements of a labelable control.
    fn html_labels(&self, id: usize) -> Vec<String> {
        let node = &self.nodes[id];
        if !matches!(
            node.tag.as_str(),
            "input" | "select" | "textarea" | "button" | "meter" | "output" | "progress"
        ) {
            return Vec::new();
        }
        let mut labels = Vec::new();
        if let Some(html_id) = node.attr("id").filter(|i| !i.is_empty()) {
            for n in self.all() {
                if self.nodes[n].tag == "label" && self.nodes[n].attr("for") == Some(html_id) {
                    labels.push(self.label_text(n));
                }
            }
        }
        let mut current = node.parent;
        while let Some(p) = current {
            if self.nodes[p].tag == "label" && !self.nodes[p].has_attr("for") {
                labels.push(self.label_text(p));
                break;
            }
            current = self.nodes[p].parent;
        }
        labels.retain(|l| !l.is_empty());
        labels
    }

    /// The accessible name of node `id` (module documentation).
    pub fn accessible_name(&self, id: usize) -> String {
        if let Some(text) = self.labelledby_text(id) {
            return text;
        }
        let node = &self.nodes[id];
        if let Some(label) = node.attr("aria-label").map(normalize_text).filter(|l| !l.is_empty()) {
            return label;
        }
        let is_button_input = node.tag == "input"
            && matches!(
                node.input_type().as_str(),
                "button" | "submit" | "reset" | "image"
            );
        if !is_button_input {
            if let Some(label) = self.html_labels(id).into_iter().next() {
                return label;
            }
        }
        if node.tag == "input" {
            match node.input_type().as_str() {
                "button" | "submit" | "reset" => {
                    let value = node.attr("value").map(normalize_text).unwrap_or_default();
                    if !value.is_empty() {
                        return value;
                    }
                    match node.input_type().as_str() {
                        "submit" => return "Submit".to_string(),
                        "reset" => return "Reset".to_string(),
                        _ => {}
                    }
                }
                "image" => {
                    if let Some(alt) = node.attr("alt") {
                        return normalize_text(alt);
                    }
                }
                _ => {}
            }
        }
        if node.tag == "img" {
            if let Some(alt) = node.attr("alt") {
                return normalize_text(alt);
            }
        }
        if let Some(role) = self.role(id) {
            if NAME_FROM_CONTENT.contains(&role.as_str()) && node.tag != "input" {
                let text = self.text_content(id);
                if !text.is_empty() {
                    return text;
                }
            }
        }
        node.attr("title").map(normalize_text).unwrap_or_default()
    }

    /// Every label of node `id`, as Playwright's `getByLabel` sees them:
    /// `aria-labelledby`, `<label>` elements, then `aria-label`.
    fn labels(&self, id: usize) -> Vec<String> {
        let mut labels = Vec::new();
        if let Some(text) = self.labelledby_text(id) {
            labels.push(text);
        }
        labels.extend(self.html_labels(id));
        if let Some(label) =
            self.nodes[id].attr("aria-label").map(normalize_text).filter(|l| !l.is_empty())
        {
            labels.push(label);
        }
        labels
    }

    /// Every element `locator` matches, in document order.
    pub fn resolve(&self, locator: &Locator) -> Vec<usize> {
        let candidates: Vec<usize> = match locator.scope() {
            None => self.all().collect(),
            Some(scope) => {
                let scopes = self.resolve(scope);
                self.all().filter(|&n| scopes.iter().any(|&s| self.is_ancestor(s, n))).collect()
            }
        };
        candidates.into_iter().filter(|&n| self.matches(n, locator)).collect()
    }

    fn matches(&self, id: usize, locator: &Locator) -> bool {
        match locator.kind() {
            LocatorKind::Css { .. } => locator.matches(&self.element(id)),
            LocatorKind::Role { role, name } => {
                !self.is_hidden(id)
                    && self.role(id).as_deref() == Some(role.as_str())
                    && name.as_ref().is_none_or(|name| self.accessible_name(id) == *name)
            }
            LocatorKind::Label(text) => {
                !self.is_hidden(id) && self.labels(id).iter().any(|l| l == text)
            }
        }
    }

    fn options(&self, select: usize) -> Vec<ElementOption> {
        let options: Vec<usize> = self
            .descendants(select)
            .into_iter()
            .filter(|&n| self.nodes[n].tag == "option")
            .collect();
        let explicit = options.iter().any(|&o| self.nodes[o].has_attr("selected"));
        options
            .iter()
            .enumerate()
            .map(|(index, &o)| {
                let node = &self.nodes[o];
                let text = self.text_content(o);
                ElementOption {
                    value: node.attr("value").map(str::to_string).unwrap_or_else(|| text.clone()),
                    label: node.attr("label").map(normalize_text).unwrap_or(text),
                    // A single select with no `selected` option selects its
                    // first, as a browser does.
                    selected: if explicit {
                        node.has_attr("selected")
                    } else {
                        index == 0
                    },
                }
            })
            .collect()
    }

    /// What `query` reports for node `id` (see [`ElementInfo`]).
    pub fn info(&self, id: usize) -> ElementInfo {
        let node = &self.nodes[id];
        let full_text = self.text_content(id);
        let (text, text_truncated) = cap_text(&full_text);
        let options = if node.tag == "select" {
            self.options(id)
        } else {
            Vec::new()
        };
        let value = match node.tag.as_str() {
            "input" => Some(node.attr("value").unwrap_or_default().to_string()),
            "textarea" => Some(full_text.clone()),
            "select" => options.iter().find(|o| o.selected).map(|o| o.value.clone()),
            _ => None,
        };
        let checked = (node.tag == "input"
            && matches!(node.input_type().as_str(), "radio" | "checkbox"))
        .then(|| node.has_attr("checked"));
        ElementInfo {
            role: self.role(id).unwrap_or_default(),
            name: self.accessible_name(id),
            text,
            text_truncated,
            value,
            checked,
            disabled: node.has_attr("disabled"),
            options,
        }
    }

    /// The role node `id` has in a Tier-2 outline: its ARIA role, and
    /// `textbox` for a password input (which has no ARIA role, but which
    /// Chromium's accessibility tree exposes as a text field, and which the
    /// sensitive-field rule must see).
    fn outline_role(&self, id: usize) -> Option<String> {
        let node = &self.nodes[id];
        if node.tag == "input" && node.input_type() == "password" {
            return Some("textbox".to_string());
        }
        self.role(id)
    }

    fn aria_state(&self, id: usize, name: &str) -> Option<bool> {
        match self.nodes[id].attr(name) {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        }
    }

    /// The elements of a Tier-2 outline, in document order, without their
    /// references ([`super::outline`]; the browser assigns those and applies
    /// the bounds).
    pub fn outline_nodes(&self) -> Vec<(usize, OutlineElement)> {
        let mut out = Vec::new();
        for id in self.all() {
            if self.is_hidden(id) {
                continue;
            }
            let Some(role) = self.outline_role(id) else {
                continue;
            };
            if !is_outline_role(&role) {
                continue;
            }
            let node = &self.nodes[id];
            let input_type = (node.tag == "input").then(|| node.input_type());
            let options: Vec<ElementOption> = if node.tag == "select" {
                self.options(id).into_iter().take(MAX_OUTLINE_OPTIONS).collect()
            } else {
                Vec::new()
            };
            let value = match node.tag.as_str() {
                "input" => match input_type.as_deref() {
                    // Never the value of a password field; buttons and
                    // checkable inputs have no typed value.
                    Some(
                        "password" | "checkbox" | "radio" | "submit" | "button" | "reset" | "image"
                        | "hidden",
                    ) => None,
                    _ => Some(node.attr("value").unwrap_or_default().to_string()),
                },
                "textarea" => Some(self.text_content(id)),
                "select" => options.iter().find(|o| o.selected).map(|o| o.value.clone()),
                _ => None,
            };
            let checked = if node.tag == "input"
                && matches!(input_type.as_deref(), Some("checkbox" | "radio"))
            {
                Some(node.has_attr("checked"))
            } else {
                self.aria_state(id, "aria-checked")
            };
            // A record container without an accessible name is named by its
            // text, as the production backend does.
            let mut name = self.accessible_name(id);
            if name.is_empty() && matches!(role.as_str(), "row" | "listitem" | "group") {
                name = self.text_content(id);
            }
            out.push((
                id,
                OutlineElement {
                    reference: super::outline::ElementRef(String::new()),
                    role,
                    name: cap_chars(&name, MAX_OUTLINE_NAME_CHARS),
                    value,
                    checked,
                    selected: self.aria_state(id, "aria-selected"),
                    expanded: self.aria_state(id, "aria-expanded"),
                    disabled: node.has_attr("disabled")
                        || self.aria_state(id, "aria-disabled") == Some(true),
                    options,
                    input_type,
                    autocomplete: node.attr("autocomplete").map(|a| a.trim().to_ascii_lowercase()),
                },
            ));
        }
        out
    }

    /// Whether node `id` is, or is inside, a form control whose text is a
    /// value (`select`, `option`, `textarea`) rather than page text.
    fn inside_value_control(&self, id: usize) -> bool {
        let mut current = Some(id);
        while let Some(n) = current {
            if matches!(self.nodes[n].tag.as_str(), "select" | "option" | "textarea") {
                return true;
            }
            current = self.nodes[n].parent;
        }
        false
    }

    /// The nearest record container of node `id` (itself included): a row,
    /// list item, group, article, dialog or named region; `id` itself when
    /// there is none.
    fn record_container(&self, id: usize) -> usize {
        let mut current = Some(id);
        while let Some(n) = current {
            let container = matches!(
                self.nodes[n].tag.as_str(),
                "tr" | "li" | "fieldset" | "article" | "dialog"
            ) || matches!(
                self.role(n).as_deref(),
                Some("row" | "listitem" | "group" | "article" | "dialog" | "region")
            );
            if container {
                return n;
            }
            current = self.nodes[n].parent;
        }
        id
    }

    /// The record containers whose page text (not form-control values)
    /// contains `needle`, case-insensitively, in document order, without
    /// duplicates (the Tier-2 harness-only text search).
    pub fn find_text_containers(&self, needle: &str) -> Vec<usize> {
        let needle = needle.to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for id in self.all() {
            if self.is_hidden(id) || self.inside_value_control(id) {
                continue;
            }
            let own: String = self.nodes[id]
                .children
                .iter()
                .filter_map(|c| match c {
                    Child::Text(text) => Some(text.as_str()),
                    Child::Element(_) => None,
                })
                .collect::<Vec<_>>()
                .join(" ");
            if normalize_text(&own).to_lowercase().contains(&needle) {
                let container = self.record_container(id);
                if !out.contains(&container) {
                    out.push(container);
                }
            }
        }
        out
    }

    /// The text of every heading of the page, in document order.
    pub fn headings(&self) -> Vec<String> {
        self.all()
            .filter(|&n| !self.is_hidden(n) && self.role(n).as_deref() == Some("heading"))
            .map(|n| self.text_content(n))
            .filter(|t| !t.is_empty())
            .collect()
    }
}

/// `text` cut to at most [`MAX_ELEMENT_TEXT`] bytes on a character
/// boundary, and whether it was cut.
pub fn cap_text(text: &str) -> (String, bool) {
    if text.len() <= MAX_ELEMENT_TEXT {
        return (text.to_string(), false);
    }
    let mut end = MAX_ELEMENT_TEXT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!doctype html><html><head><title>Settings</title></head><body>
<h1>Forwarding and POP/IMAP</h1>
<section aria-labelledby="fwd-h"><h2 id="fwd-h">Forwarding</h2>
<table>
<tr><td><form method="post" action="/add"><input type="submit" value="Add a forwarding address"></form></td></tr>
<tr><td>Verify <b>pending@example.org</b> <button type="submit">Re-send email</button></td></tr>
<tr><td><input type="radio" id="off" name="m" value="0" checked><label for="off">Disable forwarding</label></td></tr>
<tr><td><input type="radio" id="on" name="m" value="1"><label id="on-l" for="on">Forward a copy of incoming mail to</label>
<select name="t" aria-labelledby="on-l"><option value="a@example.org">a@example.org</option><option value="b@example.org" selected>b@example.org</option></select></td></tr>
</table></section>
<section><h2>Unnamed</h2></section>
<label>From <input type="text" name="from"></label>
<input type="hidden" name="secret" aria-label="Hidden">
<div hidden><button>Ghost</button></div>
<a href="/f">Create a new filter</a>
</body></html>"#;

    #[test]
    fn roles_names_and_scopes_resolve_like_a_browser() {
        let doc = Document::parse(PAGE);
        let region = Locator::role("region", "Forwarding");
        assert_eq!(doc.resolve(&region).len(), 1);
        // An unnamed section is no region.
        assert_eq!(doc.resolve(&Locator::role_any("region")).len(), 1);
        assert_eq!(
            doc.resolve(&Locator::role("button", "Add a forwarding address")).len(),
            1
        );
        assert_eq!(
            doc.resolve(&Locator::role("radio", "Disable forwarding")).len(),
            1
        );
        let combo = doc.resolve(&Locator::role(
            "combobox",
            "Forward a copy of incoming mail to",
        ));
        assert_eq!(combo.len(), 1);
        let info = doc.info(combo[0]);
        assert_eq!(info.value.as_deref(), Some("b@example.org"));
        assert_eq!(info.options.len(), 2);
        assert!(info.options[1].selected && !info.options[0].selected);
        let rows = doc.resolve(&Locator::role_any("row").within(region.clone()));
        assert_eq!(rows.len(), 4);
        assert!(doc.info(rows[1]).text.contains("pending@example.org"));
        assert!(doc.info(rows[1]).text.contains("Re-send email"));
        assert_eq!(doc.resolve(&Locator::label("From")).len(), 1);
        assert_eq!(
            doc.resolve(&Locator::role("link", "Create a new filter")).len(),
            1
        );
        // Hidden elements match nothing.
        assert!(doc.resolve(&Locator::label("Hidden")).is_empty());
        assert!(doc.resolve(&Locator::role("button", "Ghost")).is_empty());
        // Out of scope.
        assert!(
            doc.resolve(&Locator::role("link", "Create a new filter").within(region))
                .is_empty()
        );
        assert_eq!(
            doc.headings(),
            ["Forwarding and POP/IMAP", "Forwarding", "Unnamed"]
        );
        let radio = doc.resolve(&Locator::role("radio", "Disable forwarding"))[0];
        assert_eq!(doc.info(radio).checked, Some(true));
    }

    #[test]
    fn text_is_capped_on_a_character_boundary() {
        let long = "é".repeat(MAX_ELEMENT_TEXT);
        let (cut, truncated) = cap_text(&long);
        assert!(truncated && cut.len() <= MAX_ELEMENT_TEXT && cut.chars().all(|c| c == 'é'));
        assert_eq!(cap_text("short"), ("short".to_string(), false));
    }
}
