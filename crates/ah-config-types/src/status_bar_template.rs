// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The status row's templates: `tui.status-bar.template` and the per-view
//! `template-native-live`, `template-post-record` and `template-activity`
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ8, SVSB-AREQ15,
//! § Configuration).
//!
//! ```toml
//! [tui.status-bar]
//! template = "{leader} {help:90} {spacer} {model} {cost:20} {context} {repo-stats.ci:10}"
//! template-activity = "{cost} {spacer} {context} {switch}"
//! ```
//!
//! A template is widget names in braces, in order. Between two entries it may
//! write text, which belongs to the entry before it (SVSB-AREQ20, the
//! operator's decision of 2026-12-09: the default templates begin
//! `{leader:5} then {new:20}`); `{{` and `}}` write a brace in it. A
//! name is one of the built-in widgets ([`BUILT_IN_WIDGETS`]), `spacer` (at
//! most twice: the left, centre and right groups of SVSB-AREQ14), or a
//! contributed widget `<plugin-id>.<widget-id>`. A widget may carry its
//! priority after a colon, an integer from 0 to 99 (SVSB-AREQ15): when the
//! row is too narrow the lowest priority gives up its space first, so a
//! higher priority is kept longer; without one a widget has its
//! [`default_priority`]. This module is the one grammar: `config-core`
//! reports a template's faults through it when a configuration layer loads
//! (so `ah config` names the key and its file), and the session viewer parses
//! the same text through it.
//!
//! The priorities replaced the `tiers` and `drop-order` keys (the operator's
//! decision of 2026-12-02); [`take_retired_keys`] turns either into a fault
//! that names the replacement.
//!
//! Whether a contributed name belongs to an enabled Extension is not known to
//! the configuration loader; the viewer checks it against the widgets its
//! plugins declare (see `ah_tui::view::status_bar`).

use std::fmt;

/// The built-in widget names, in the order of the widget table of
/// `specs/Session-Viewer-Status-Bar.md` § Configuration.
pub const BUILT_IN_WIDGETS: &[&str] = &[
    "inbox",
    "next",
    "new",
    "help",
    "model",
    "halts",
    "changes",
    "cost",
    "cost-rate",
    "runway",
    "shared",
    "context",
    "tools",
    "switch",
    "acp",
    "leader",
];

/// The template entry between two groups: the first ends the left group, the
/// second (when there is one) the centre group (SVSB-AREQ14).
pub const SPACER: &str = "spacer";

/// How many `{spacer}`s a template may have: three groups at most.
pub const MAX_SPACERS: usize = 2;

/// The keys of `[tui.status-bar]` that hold a template: one for every view,
/// then the per-view keys, which win over it.
pub const TEMPLATE_KEYS: &[&str] = &[
    "template",
    "template-native-live",
    "template-post-record",
    "template-activity",
];

/// The keys of `[tui.status-bar]` the priorities replaced (SVSB-AREQ15).
pub const RETIRED_KEYS: &[&str] = &["tiers", "drop-order"];

/// The highest priority a template entry may carry; the lowest is 0.
pub const MAX_PRIORITY: u8 = 99;

/// The default priority of a contributed widget (SVSB § "When the row is
/// too narrow"): below every built-in indicator, above every shortcut.
pub const CONTRIBUTED_PRIORITY: u8 = 45;

/// The default priorities of the built-in widgets, the table of SVSB § "When
/// the row is too narrow". They reproduce the drop order the row had before
/// SVSB-AREQ15: the contextual shortcuts, then the global ones, then the
/// indicators, the inbox widgets last of all.
const DEFAULT_PRIORITIES: &[(&str, u8)] = &[
    ("leader", 5),
    ("tools", 10),
    ("new", 20),
    ("acp", 30),
    ("switch", 35),
    ("help", 40),
    ("cost-rate", 50),
    ("runway", 55),
    ("shared", 60),
    ("changes", 65),
    ("halts", 70),
    ("model", 75),
    ("cost", 80),
    ("context", 85),
    ("next", 90),
    ("inbox", 95),
];

/// The priority a widget named `name` has when its template entry writes
/// none: a built-in widget's from the table, a contributed widget's
/// [`CONTRIBUTED_PRIORITY`]; `None` for `spacer` and an unknown name.
pub fn default_priority(name: &str) -> Option<u8> {
    DEFAULT_PRIORITIES
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, priority)| *priority)
        .or_else(|| is_contributed_name(name).then_some(CONTRIBUTED_PRIORITY))
}

/// One entry of a parsed template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateEntry {
    /// A built-in widget, by its name in [`BUILT_IN_WIDGETS`].
    BuiltIn(&'static str),
    /// A contributed widget, `<plugin-id>.<widget-id>`.
    Contributed(String),
    /// `{spacer}`.
    Spacer,
}

/// One entry of a parsed template with the priority it wrote, if any
/// (SVSB-AREQ15), and the text written after it (SVSB-AREQ20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateItem {
    /// The widget, or `{spacer}`.
    pub entry: TemplateEntry,
    /// The priority after the colon; `None` when the entry writes none.
    pub priority: Option<u8>,
    /// The text between this entry and the next: trimmed, each run of
    /// whitespace one space, `{{` and `}}` a brace; `None` when there is
    /// none. Always `None` on `{spacer}`, which takes no text.
    pub text: Option<String>,
}

impl TemplateItem {
    /// The priority the widget has: the one written, else its default.
    /// `None` for `{spacer}`.
    pub fn effective_priority(&self) -> Option<u8> {
        self.priority.or_else(|| match &self.entry {
            TemplateEntry::Spacer => None,
            entry => default_priority(entry.name()),
        })
    }
}

impl TemplateEntry {
    /// The name the template wrote.
    pub fn name(&self) -> &str {
        match self {
            Self::BuiltIn(name) => name,
            Self::Contributed(name) => name,
            Self::Spacer => SPACER,
        }
    }
}

/// Why a template or a drop-order entry is rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateError {
    /// Text with no widget before it: before the first entry or right after
    /// a `{spacer}` (`then {leader}`), which would have nothing to be shown
    /// and dropped with (SVSB-AREQ20).
    TextWithoutWidget(String),
    /// A `{` without its `}`.
    UnclosedBrace,
    /// A `}` in text that is not doubled (`}}` writes one).
    UnmatchedCloseBrace,
    /// `{}`.
    EmptyName,
    /// A name that is neither built in, `spacer`, nor of the
    /// `<plugin-id>.<widget-id>` shape.
    UnknownWidget(String),
    /// A third `{spacer}`: a row has three groups at most.
    ThirdSpacer,
    /// A priority that is not an integer from 0 to 99, as written
    /// (`{cost:100}`).
    BadPriority(String),
    /// A priority on `{spacer}`, which takes no space to give up.
    SpacerPriority,
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TextWithoutWidget(text) => write!(f, "text `{text}` has no widget before it"),
            Self::UnclosedBrace => f.write_str("a `{` is not closed"),
            Self::UnmatchedCloseBrace => {
                f.write_str("a `}` in text is not doubled (write `}}` for a brace)")
            }
            Self::EmptyName => f.write_str("an empty `{}` names no widget"),
            Self::UnknownWidget(name) => write!(f, "unknown widget `{{{name}}}`"),
            Self::ThirdSpacer => f.write_str("`{spacer}` appears more than twice"),
            Self::BadPriority(entry) => write!(
                f,
                "the priority of `{entry}` is not an integer from 0 to {MAX_PRIORITY}"
            ),
            Self::SpacerPriority => f.write_str("`{spacer}` takes no priority"),
        }
    }
}

impl std::error::Error for TemplateError {}

/// The built-in name `name` is, as the `'static` entry of
/// [`BUILT_IN_WIDGETS`].
pub fn built_in(name: &str) -> Option<&'static str> {
    BUILT_IN_WIDGETS.iter().copied().find(|&known| known == name)
}

/// Whether `name` has the shape of a contributed widget,
/// `<plugin-id>.<widget-id>`: two or more dot-separated parts, each of ASCII
/// letters, digits, `-` and `_`. The widget id is the last part.
pub fn is_contributed_name(name: &str) -> bool {
    let mut parts = 0;
    for part in name.split('.') {
        if part.is_empty()
            || !part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return false;
        }
        parts += 1;
    }
    parts >= 2
}

/// Classify one widget name of a template.
fn entry_for(name: &str) -> Result<TemplateEntry, TemplateError> {
    if name.is_empty() {
        return Err(TemplateError::EmptyName);
    }
    if name == SPACER {
        return Ok(TemplateEntry::Spacer);
    }
    if let Some(known) = built_in(name) {
        return Ok(TemplateEntry::BuiltIn(known));
    }
    if is_contributed_name(name) {
        return Ok(TemplateEntry::Contributed(name.to_string()));
    }
    Err(TemplateError::UnknownWidget(name.to_string()))
}

/// Parse a priority written after a widget's name: ASCII digits only, 0 to
/// [`MAX_PRIORITY`].
fn parse_priority(text: &str) -> Option<u8> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u8>().ok().filter(|priority| *priority <= MAX_PRIORITY)
}

/// Reads text between entries up to the next `{` that opens an entry
/// (SVSB-AREQ20): `{{` and `}}` are a brace, a lone `}` is an error.
/// Returns the text as written (braces unescaped) and the rest, which is
/// empty or starts at the opening `{`.
fn take_text(text: &str) -> Result<(String, &str), TemplateError> {
    let mut out = String::new();
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        match ch {
            '{' if text[at + 1..].starts_with('{') => {
                out.push('{');
                chars.next();
            }
            '{' => return Ok((out, &text[at..])),
            '}' if text[at + 1..].starts_with('}') => {
                out.push('}');
                chars.next();
            }
            '}' => return Err(TemplateError::UnmatchedCloseBrace),
            other => out.push(other),
        }
    }
    Ok((out, ""))
}

/// The text as the row draws it: trimmed, each run of whitespace one space;
/// `None` when nothing is left.
fn normalized_text(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// Parse a template with each entry's priority (SVSB-AREQ15) and the text
/// after it (SVSB-AREQ20): widget names in braces, in order, each optionally
/// followed by a colon and its priority (`{cost:80}`; spaces around the
/// name, the colon and the number are allowed), and between two entries any
/// text, which belongs to the entry before it. A widget named twice is kept
/// once, at its first place with the priority and the text written there
/// (SVSB-AREQ8, § Configuration); a third `{spacer}`, a priority on
/// `{spacer}`, a priority out of 0 to 99, text before the first entry or
/// right after a `{spacer}`, a `}` not doubled in text, or an unknown name is
/// an error. An empty template is valid (an empty row). One `{spacer}` gives
/// the two-group layout, two the three groups of SVSB-AREQ14.
pub fn parse_prioritized_template(text: &str) -> Result<Vec<TemplateItem>, TemplateError> {
    /// What the text being read belongs to.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Before {
        /// Nothing: the template's start, or a `{spacer}`.
        NoWidget,
        /// The last item kept.
        Kept,
        /// A widget named a second time, which is not kept: its text goes
        /// with it.
        Repeated,
    }
    let mut items: Vec<TemplateItem> = Vec::new();
    let mut before = Before::NoWidget;
    let mut rest = text;
    loop {
        let (written, after) = take_text(rest)?;
        if let Some(words) = normalized_text(&written) {
            match (before, items.last_mut()) {
                (Before::Kept, Some(last)) => last.text = Some(words),
                (Before::Repeated, _) => {}
                _ => return Err(TemplateError::TextWithoutWidget(words)),
            }
        }
        let Some(after_open) = after.strip_prefix('{') else {
            break;
        };
        let Some(close) = after_open.find('}') else {
            return Err(TemplateError::UnclosedBrace);
        };
        let inside = &after_open[..close];
        let (name, priority) = match inside.split_once(':') {
            None => (inside.trim(), None),
            Some((name, priority)) => (name.trim(), Some(priority.trim())),
        };
        let entry = entry_for(name)?;
        let priority = match priority {
            None => None,
            Some(_) if entry == TemplateEntry::Spacer => {
                return Err(TemplateError::SpacerPriority);
            }
            Some(written) => Some(
                parse_priority(written)
                    .ok_or_else(|| TemplateError::BadPriority(format!("{{{name}:{written}}}")))?,
            ),
        };
        if entry == TemplateEntry::Spacer {
            if items.iter().filter(|known| known.entry == TemplateEntry::Spacer).count()
                >= MAX_SPACERS
            {
                return Err(TemplateError::ThirdSpacer);
            }
            items.push(TemplateItem {
                entry,
                priority,
                text: None,
            });
            before = Before::NoWidget;
        } else if items.iter().any(|known| known.entry == entry) {
            before = Before::Repeated;
        } else {
            items.push(TemplateItem {
                entry,
                priority,
                text: None,
            });
            before = Before::Kept;
        }
        rest = &after_open[close + 1..];
    }
    Ok(items)
}

/// [`parse_prioritized_template`] without the priorities: the entries in
/// order.
pub fn parse_template(text: &str) -> Result<Vec<TemplateEntry>, TemplateError> {
    parse_prioritized_template(text).map(|items| items.into_iter().map(|item| item.entry).collect())
}

/// The problem [`take_retired_keys`] reports for a retired `key`.
fn retired_problem(key: &str) -> String {
    format!(
        "tui.status-bar.{key} is no longer read: give each widget a priority in the template \
         instead, e.g. {{tools:10}} (a higher priority is kept longer)"
    )
}

/// Remove the retired `tiers` and `drop-order` keys from the
/// `[tui.status-bar]` table of one configuration layer `json`, returning a
/// `(dotted key, problem)` fault for each, whatever its value
/// (SVSB-AREQ15, § Configuration). The keys are removed so that the schema,
/// which no longer knows them, does not report the same key again as an
/// unexpected one: the fault that names the replacement is the one the user
/// needs.
pub fn take_retired_keys(json: &mut serde_json::Value) -> Vec<(String, String)> {
    let Some(section) = json
        .get_mut("tui")
        .and_then(|tui| tui.get_mut("status-bar"))
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Vec::new();
    };
    RETIRED_KEYS
        .iter()
        .filter(|key| section.remove(**key).is_some())
        .map(|key| (format!("tui.status-bar.{key}"), retired_problem(key)))
        .collect()
}

/// The faults of the `[tui.status-bar]` template keys of one configuration
/// layer `json`, as `(dotted key, problem)` pairs: each template that does not
/// parse (an unknown name, a third `{spacer}`, text with no widget before
/// it, a `}` not doubled in text, a bad priority). Values of the wrong type are the schema's to report, and the
/// retired keys [`take_retired_keys`]'s.
///
/// The problem quotes the offending widget name: SVSB-AREQ8 requires the
/// error to name it, and a widget name is not a secret.
pub fn layer_faults(json: &serde_json::Value) -> Vec<(String, String)> {
    let Some(section) = json
        .get("tui")
        .and_then(|tui| tui.get("status-bar"))
        .and_then(serde_json::Value::as_object)
    else {
        return Vec::new();
    };
    TEMPLATE_KEYS
        .iter()
        .filter_map(|key| {
            let text = section.get(*key)?.as_str()?;
            let error = parse_template(text).err()?;
            Some((
                format!("tui.status-bar.{key}"),
                format!("the template is rejected: {error}"),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_template_parses_in_order_and_keeps_a_repeated_widget_once() {
        assert_eq!(
            parse_template("  {cost} {spacer}\t{context}  {cost} repo").unwrap(),
            vec![
                TemplateEntry::BuiltIn("cost"),
                TemplateEntry::Spacer,
                TemplateEntry::BuiltIn("context"),
            ],
            "`repo` is the text of the repeated `{{cost}}`, dropped with it"
        );
        assert_eq!(
            parse_template("{cost} {spacer} {context} {cost} {repo-stats.ci}").unwrap(),
            vec![
                TemplateEntry::BuiltIn("cost"),
                TemplateEntry::Spacer,
                TemplateEntry::BuiltIn("context"),
                TemplateEntry::Contributed("repo-stats.ci".to_string()),
            ]
        );
        assert_eq!(parse_template("").unwrap(), Vec::new());
        // Two spacers: three groups (SVSB-AREQ14).
        assert_eq!(
            parse_template("{inbox} {next} {spacer} {model} {spacer} {spacer}").unwrap_err(),
            TemplateError::ThirdSpacer
        );
        assert_eq!(
            parse_template(
                "{inbox} {next} {new} {help} {spacer} {model} {spacer} {tools} {leader}"
            )
            .unwrap(),
            vec![
                TemplateEntry::BuiltIn("inbox"),
                TemplateEntry::BuiltIn("next"),
                TemplateEntry::BuiltIn("new"),
                TemplateEntry::BuiltIn("help"),
                TemplateEntry::Spacer,
                TemplateEntry::BuiltIn("model"),
                TemplateEntry::Spacer,
                TemplateEntry::BuiltIn("tools"),
                TemplateEntry::BuiltIn("leader"),
            ]
        );
        assert_eq!(
            parse_template("{ halts }").unwrap(),
            vec![TemplateEntry::BuiltIn("halts")]
        );
    }

    #[test]
    fn every_malformed_template_is_rejected_with_its_reason() {
        let cases: &[(&str, TemplateError)] = &[
            (
                "{cost} {bogus}",
                TemplateError::UnknownWidget("bogus".to_string()),
            ),
            (
                "{spacer} {cost} {spacer} {context} {spacer}",
                TemplateError::ThirdSpacer,
            ),
            (
                "cost {context}",
                TemplateError::TextWithoutWidget("cost".to_string()),
            ),
            ("{cost} }", TemplateError::UnmatchedCloseBrace),
            ("{cost", TemplateError::UnclosedBrace),
            ("{}", TemplateError::EmptyName),
            ("{.ci}", TemplateError::UnknownWidget(".ci".to_string())),
            ("{a b}", TemplateError::UnknownWidget("a b".to_string())),
        ];
        for (text, expected) in cases {
            assert_eq!(&parse_template(text).unwrap_err(), expected, "{text}");
        }
    }

    #[test]
    fn contributed_names_have_a_plugin_and_a_widget_part() {
        for name in ["repo-stats.ci", "a.b", "acme.ci.badge", "p_1.w-2"] {
            assert!(is_contributed_name(name), "{name}");
        }
        for name in ["ci", "a.", ".b", "a..b", "a.b c", "a/b.c"] {
            assert!(!is_contributed_name(name), "{name}");
        }
    }

    /// M17 (SVSB-AREQ20, the operator's decision of 2026-12-09): text between
    /// entries belongs to the entry before it.
    #[test]
    fn m17_template_text_grammar() {
        let parsed = parse_prioritized_template(
            "{leader:5}  then\t {new:20} {help} {cost} so  far\n{spacer} {context} {{x}} {halts}",
        )
        .unwrap();
        let texts: Vec<(&str, Option<&str>)> =
            parsed.iter().map(|item| (item.entry.name(), item.text.as_deref())).collect();
        assert_eq!(
            texts,
            [
                ("leader", Some("then")),
                ("new", None),
                ("help", None),
                ("cost", Some("so far")),
                ("spacer", None),
                ("context", Some("{x}")),
                ("halts", None),
            ],
            "trimmed, one space per whitespace run, braces doubled"
        );
        assert_eq!(parsed[0].priority, Some(5), "the priority is still read");
        // Adjacent entries have no text between them.
        assert_eq!(
            parse_template("{cost}{context}").unwrap(),
            vec![
                TemplateEntry::BuiltIn("cost"),
                TemplateEntry::BuiltIn("context")
            ]
        );
        // A widget named twice is kept at its first place, and the text of
        // the second one goes with it.
        let twice = parse_prioritized_template("{cost} a {halts} {cost} b").unwrap();
        assert_eq!(twice.len(), 2);
        assert_eq!(twice[0].text.as_deref(), Some("a"));
        assert_eq!(twice[1].text, None);
        // Text with no widget before it, and a `}` not doubled.
        let bad = |text: &str| parse_prioritized_template(text).unwrap_err();
        assert_eq!(
            bad("then {leader}"),
            TemplateError::TextWithoutWidget("then".to_string())
        );
        assert_eq!(
            bad("{cost} {spacer} so {context}"),
            TemplateError::TextWithoutWidget("so".to_string())
        );
        assert_eq!(bad("{cost} a } b"), TemplateError::UnmatchedCloseBrace);
        assert_eq!(
            bad("then {leader}").to_string(),
            "text `then` has no widget before it"
        );
        // Every default template parses (the viewer's own copies are in
        // `ah_tui::view::status_bar`).
        assert_eq!(
            parse_prioritized_template("{leader:5} then {new:20} {help:40} {spacer} {model:75}")
                .unwrap()[0]
                .text
                .as_deref(),
            Some("then")
        );
    }

    /// M16 (SVSB-AREQ15): a widget's priority after a colon.
    #[test]
    fn m16_priority_grammar() {
        let item = |entry: TemplateEntry, priority: Option<u8>| TemplateItem {
            entry,
            priority,
            text: None,
        };
        assert_eq!(
            parse_prioritized_template(
                "{cost:80} { context : 7 } {repo-stats.ci:0} {spacer} {help} {cost:3}"
            )
            .unwrap(),
            vec![
                item(TemplateEntry::BuiltIn("cost"), Some(80)),
                item(TemplateEntry::BuiltIn("context"), Some(7)),
                item(
                    TemplateEntry::Contributed("repo-stats.ci".to_string()),
                    Some(0)
                ),
                item(TemplateEntry::Spacer, None),
                item(TemplateEntry::BuiltIn("help"), None),
            ],
            "a widget named twice keeps its first priority"
        );
        assert_eq!(
            parse_prioritized_template("{inbox:99}").unwrap()[0].priority,
            Some(99)
        );
        let bad = |text: &str| parse_prioritized_template(text).unwrap_err();
        for (text, written) in [
            ("{cost:100}", "{cost:100}"),
            ("{cost:-1}", "{cost:-1}"),
            ("{cost:x}", "{cost:x}"),
            ("{cost:}", "{cost:}"),
            ("{cost:+5}", "{cost:+5}"),
            ("{cost:1:2}", "{cost:1:2}"),
        ] {
            assert_eq!(
                bad(text),
                TemplateError::BadPriority(written.to_string()),
                "{text}"
            );
        }
        assert_eq!(bad("{spacer:3}"), TemplateError::SpacerPriority);
        assert_eq!(
            bad("{cost:100}").to_string(),
            "the priority of `{cost:100}` is not an integer from 0 to 99"
        );
        assert_eq!(
            bad("{bogus:3}"),
            TemplateError::UnknownWidget("bogus".to_string())
        );
    }

    /// M16 (SVSB-AREQ15): the default priorities of § "When the row is too
    /// narrow", and an entry's effective priority.
    #[test]
    fn m16_default_priorities() {
        let order: Vec<&str> = {
            let mut names: Vec<&str> = BUILT_IN_WIDGETS.to_vec();
            names.sort_by_key(|name| default_priority(name).expect("every built-in has one"));
            names
        };
        assert_eq!(
            order,
            [
                "leader",
                "tools",
                "new",
                "acp",
                "switch",
                "help",
                "cost-rate",
                "runway",
                "shared",
                "changes",
                "halts",
                "model",
                "cost",
                "context",
                "next",
                "inbox"
            ]
        );
        assert_eq!(default_priority("ops.deploy"), Some(CONTRIBUTED_PRIORITY));
        assert_eq!(default_priority("spacer"), None);
        assert_eq!(default_priority("bogus"), None);
        let items = parse_prioritized_template("{cost} {cost-rate:1} {spacer}").unwrap();
        let effective: Vec<_> = items.iter().map(TemplateItem::effective_priority).collect();
        assert_eq!(effective, [Some(80), Some(1), None]);
    }

    /// M16 (SVSB-AREQ15): the retired keys are taken out of the layer, each
    /// with a fault naming the replacement, whatever their value.
    #[test]
    fn m16_retired_keys_are_taken_with_a_fault() {
        let mut json = serde_json::json!({
            "tui": { "status-bar": {
                "template": "{cost} {spacer} {context}",
                "tiers": { "tools": 2 },
                "drop-order": "cost",
            }}
        });
        let faults = take_retired_keys(&mut json);
        let keys: Vec<&str> = faults.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(keys, ["tui.status-bar.tiers", "tui.status-bar.drop-order"]);
        assert!(faults.iter().all(|(_, problem)| problem.contains("a priority in the template")));
        assert_eq!(
            json,
            serde_json::json!({ "tui": { "status-bar": { "template": "{cost} {spacer} {context}" } } })
        );
        assert!(take_retired_keys(&mut json).is_empty());
        assert!(take_retired_keys(&mut serde_json::json!({ "tui": 3 })).is_empty());
    }

    #[test]
    fn layer_faults_name_the_key_and_the_widget() {
        let json = serde_json::json!({
            "tui": { "status-bar": {
                "template": "{halts} {nope}",
                "template-activity": "{spacer} {spacer} {spacer}",
                "template-post-record": "{halts:70} {spacer} {context}",
                "template-native-live": "{halts:700}",
            }}
        });
        let faults = layer_faults(&json);
        assert_eq!(
            faults,
            vec![
                (
                    "tui.status-bar.template".to_string(),
                    "the template is rejected: unknown widget `{nope}`".to_string()
                ),
                (
                    "tui.status-bar.template-native-live".to_string(),
                    "the template is rejected: the priority of `{halts:700}` is not an integer \
                     from 0 to 99"
                        .to_string()
                ),
                (
                    "tui.status-bar.template-activity".to_string(),
                    "the template is rejected: `{spacer}` appears more than twice".to_string()
                ),
            ]
        );
        assert!(layer_faults(&serde_json::json!({})).is_empty());
    }
}
