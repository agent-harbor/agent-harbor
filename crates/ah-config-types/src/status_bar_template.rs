// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The status row's templates and drop order: `tui.status-bar.template`,
//! the per-view `template-native-live`, `template-post-record` and
//! `template-activity`, and `tui.status-bar.drop-order`
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ8, § Configuration).
//!
//! ```toml
//! [tui.status-bar]
//! template = "{halts} {cost} {cost-rate} {spacer} {context} {leader}"
//! template-activity = "{cost} {spacer} {context} {switch}"
//! drop-order = ["repo-stats.ci", "cost-rate", "runway", "changes", "halts", "cost", "context"]
//! ```
//!
//! A template is widget names in braces, in order, separated by spaces. A
//! name is one of the built-in widgets ([`BUILT_IN_WIDGETS`]), `spacer` (at
//! most twice: the left, centre and right groups of SVSB-AREQ14), or a
//! contributed widget `<plugin-id>.<widget-id>`. This module
//! is the one grammar: `config-core` reports a template's faults through it
//! when a configuration layer loads (so `ah config` names the key and its
//! file), and the session viewer parses the same text through it.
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

/// The key of `[tui.status-bar]` that holds the drop order.
pub const DROP_ORDER_KEY: &str = "drop-order";

/// The key of `[tui.status-bar]` that overrides the shortcut widgets' tiers
/// (SVSB-AREQ14).
pub const TIERS_KEY: &str = "tiers";

/// The built-in shortcut widgets, the ones with a tier (SVSB-AREQ14): the
/// global `inbox`, `next`, `new` and `help`, the contextual `tools`,
/// `switch` and `leader`, and `acp`, which takes the switch's place.
pub const SHORTCUT_WIDGETS: &[&str] = &[
    "inbox", "next", "new", "help", "tools", "switch", "acp", "leader",
];

/// The tiers a shortcut widget may have: 1 (dropped last) to 3 (dropped
/// first).
pub const TIERS: std::ops::RangeInclusive<u8> = 1..=3;

/// The tier `tiers = { <name> = <tier> }` gives the widget `name`, when the
/// entry is valid: `name` a built-in shortcut widget or a contributed one
/// (which becomes a shortcut), `tier` 1 to 3.
pub fn parse_tier_entry(name: &str, tier: i64) -> Result<u8, String> {
    if !SHORTCUT_WIDGETS.contains(&name) && !is_contributed_name(name) {
        return Err(format!(
            "`{name}` is not a shortcut widget (one of {}, or a contributed widget)",
            SHORTCUT_WIDGETS.join(", ")
        ));
    }
    u8::try_from(tier)
        .ok()
        .filter(|tier| TIERS.contains(tier))
        .ok_or_else(|| format!("the tier of `{name}` is {tier}, not 1, 2 or 3"))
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
    /// Text outside braces (`{halts}, {cost}`, `cost`).
    TextOutsideBraces(String),
    /// A `{` without its `}`.
    UnclosedBrace,
    /// `{}`.
    EmptyName,
    /// A name that is neither built in, `spacer`, nor of the
    /// `<plugin-id>.<widget-id>` shape.
    UnknownWidget(String),
    /// A third `{spacer}`: a row has three groups at most.
    ThirdSpacer,
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TextOutsideBraces(text) => write!(f, "text outside braces: `{text}`"),
            Self::UnclosedBrace => f.write_str("a `{` is not closed"),
            Self::EmptyName => f.write_str("an empty `{}` names no widget"),
            Self::UnknownWidget(name) => write!(f, "unknown widget `{{{name}}}`"),
            Self::ThirdSpacer => f.write_str("`{spacer}` appears more than twice"),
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

/// Parse a template: widget names in braces, in order, separated by
/// whitespace. A widget named twice is kept once, at its first place
/// (SVSB-AREQ8, § Configuration); a third `{spacer}`, text outside braces
/// or an unknown name is an error. An empty template is valid (an empty row).
/// One `{spacer}` gives the two-group layout, two the three groups of
/// SVSB-AREQ14.
pub fn parse_template(text: &str) -> Result<Vec<TemplateEntry>, TemplateError> {
    let mut entries: Vec<TemplateEntry> = Vec::new();
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let Some(after_open) = rest.strip_prefix('{') else {
            let stray: String = rest.chars().take_while(|ch| !ch.is_whitespace()).collect();
            return Err(TemplateError::TextOutsideBraces(stray));
        };
        let Some(close) = after_open.find('}') else {
            return Err(TemplateError::UnclosedBrace);
        };
        let name = after_open[..close].trim();
        let entry = entry_for(name)?;
        if entry == TemplateEntry::Spacer {
            if entries.iter().filter(|known| **known == TemplateEntry::Spacer).count()
                >= MAX_SPACERS
            {
                return Err(TemplateError::ThirdSpacer);
            }
            entries.push(entry);
        } else if !entries.contains(&entry) {
            entries.push(entry);
        }
        rest = &after_open[close + 1..];
        // Entries are separated by whitespace: `{a}{b}` or `{a}x` is text
        // outside braces.
        match rest.chars().next() {
            None => {}
            Some(ch) if ch.is_whitespace() => rest = rest.trim_start(),
            Some(_) => {
                let stray: String = rest.chars().take_while(|ch| !ch.is_whitespace()).collect();
                return Err(TemplateError::TextOutsideBraces(stray));
            }
        }
    }
    Ok(entries)
}

/// Parse one drop-order entry: a built-in widget or a contributed one, by
/// name without braces. `spacer` takes no space to give up and is unknown
/// here.
pub fn parse_drop_order_name(name: &str) -> Result<TemplateEntry, TemplateError> {
    match entry_for(name.trim())? {
        TemplateEntry::Spacer => Err(TemplateError::UnknownWidget(SPACER.to_string())),
        entry => Ok(entry),
    }
}

/// The faults of the `[tui.status-bar]` template, tier and drop-order keys
/// of one configuration layer `json`, as `(dotted key, problem)` pairs: each
/// template that does not parse, each tier that names no shortcut widget or
/// is not 1 to 3, and each drop-order entry that names no widget. Values of the wrong type are the schema's to report.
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
    let mut faults = Vec::new();
    for key in TEMPLATE_KEYS {
        if let Some(text) = section.get(*key).and_then(serde_json::Value::as_str) {
            if let Err(error) = parse_template(text) {
                faults.push((
                    format!("tui.status-bar.{key}"),
                    format!("the template is rejected: {error}"),
                ));
            }
        }
    }
    if let Some(tiers) = section.get(TIERS_KEY).and_then(serde_json::Value::as_object) {
        for (name, tier) in tiers {
            // A tier of the wrong type is the schema's to report.
            if let Some(tier) = tier.as_i64() {
                if let Err(problem) = parse_tier_entry(name, tier) {
                    faults.push((
                        format!("tui.status-bar.{TIERS_KEY}.{name}"),
                        format!("the tier is rejected: {problem}"),
                    ));
                }
            }
        }
    }
    if let Some(names) = section.get(DROP_ORDER_KEY).and_then(serde_json::Value::as_array) {
        for (index, name) in names.iter().enumerate() {
            if let Some(name) = name.as_str() {
                if let Err(error) = parse_drop_order_name(name) {
                    faults.push((
                        format!("tui.status-bar.{DROP_ORDER_KEY}.{index}"),
                        format!("the drop order is rejected: {error}"),
                    ));
                }
            }
        }
    }
    faults
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_template_parses_in_order_and_keeps_a_repeated_widget_once() {
        assert_eq!(
            parse_template("  {cost} {spacer}\t{context}  {cost} repo").unwrap_err(),
            TemplateError::TextOutsideBraces("repo".to_string())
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
                "{cost}{context}",
                TemplateError::TextOutsideBraces("{context}".to_string()),
            ),
            (
                "{cost}, {context}",
                TemplateError::TextOutsideBraces(",".to_string()),
            ),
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

    #[test]
    fn a_tier_names_a_shortcut_widget_and_is_one_to_three() {
        assert_eq!(parse_tier_entry("tools", 2), Ok(2));
        assert_eq!(parse_tier_entry("repo-stats.ci", 3), Ok(3));
        assert!(
            parse_tier_entry("cost", 1).is_err(),
            "an indicator has no tier"
        );
        assert!(parse_tier_entry("help", 0).is_err());
        assert!(parse_tier_entry("help", 4).is_err());
        let json = serde_json::json!({
            "tui": { "status-bar": { "tiers": { "tools": 2, "context": 1, "next": 9 } } }
        });
        let keys: Vec<String> = layer_faults(&json).into_iter().map(|(key, _)| key).collect();
        assert_eq!(
            keys,
            ["tui.status-bar.tiers.context", "tui.status-bar.tiers.next"]
        );
    }

    #[test]
    fn layer_faults_name_the_key_and_the_widget() {
        let json = serde_json::json!({
            "tui": { "status-bar": {
                "template": "{halts} {nope}",
                "template-activity": "{spacer} {spacer} {spacer}",
                "template-post-record": "{halts} {spacer} {context}",
                "drop-order": ["cost-rate", "spacer", "x.y", "zap"],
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
                    "tui.status-bar.template-activity".to_string(),
                    "the template is rejected: `{spacer}` appears more than twice".to_string()
                ),
                (
                    "tui.status-bar.drop-order.1".to_string(),
                    "the drop order is rejected: unknown widget `{spacer}`".to_string()
                ),
                (
                    "tui.status-bar.drop-order.3".to_string(),
                    "the drop order is rejected: unknown widget `{zap}`".to_string()
                ),
            ]
        );
        assert!(layer_faults(&serde_json::json!({})).is_empty());
    }
}
