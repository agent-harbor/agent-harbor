// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A feedback request's free-form tags (`specs/Agent-Feedback.md` § Tags,
//! AFB-REQ8): the rules every tag list the server is given goes through, at
//! creation and on every change, and the change body of
//! `PATCH /api/v1/tasks/{taskId}/feedback/{feedbackId}/tags` and
//! `PATCH /api/v1/sessions/{sessionId}/feedback/{requestId}/tags`.
//!
//! The rules live here, in the contract crate, so the server that enforces
//! them and the clients that want to explain a refusal before sending agree on
//! one definition.

use serde::{Deserialize, Serialize};

use crate::inbox_search::{is_inbox_whitespace, trim_inbox_whitespace};

/// The most tags one request carries after normalization.
pub const FEEDBACK_TAGS_MAX: usize = 32;

/// The longest tag, in UTF-8 bytes, after trimming.
pub const FEEDBACK_TAG_MAX_BYTES: usize = 128;

/// The Unicode general category `Cf` (format characters: bidirectional
/// controls, zero-width characters, the soft hyphen, the byte-order mark, tag
/// characters...), as of Unicode 16.0.
///
/// Spelled out here rather than taken from a Unicode-properties crate so the
/// contract crate keeps its dependency set. The source is the Unicode
/// Character Database, `DerivedGeneralCategory.txt`, the `Cf` block:
/// <https://www.unicode.org/Public/16.0.0/ucd/extracted/DerivedGeneralCategory.txt>.
/// A later Unicode version that adds a `Cf` code point is a one-line change.
const FORMAT_CHARACTERS: &[(char, char)] = &[
    ('\u{00AD}', '\u{00AD}'),
    ('\u{0600}', '\u{0605}'),
    ('\u{061C}', '\u{061C}'),
    ('\u{06DD}', '\u{06DD}'),
    ('\u{070F}', '\u{070F}'),
    ('\u{0890}', '\u{0891}'),
    ('\u{08E2}', '\u{08E2}'),
    ('\u{180E}', '\u{180E}'),
    ('\u{200B}', '\u{200F}'),
    ('\u{202A}', '\u{202E}'),
    ('\u{2060}', '\u{2064}'),
    ('\u{2066}', '\u{206F}'),
    ('\u{FEFF}', '\u{FEFF}'),
    ('\u{FFF9}', '\u{FFFB}'),
    ('\u{110BD}', '\u{110BD}'),
    ('\u{110CD}', '\u{110CD}'),
    ('\u{13430}', '\u{1343F}'),
    ('\u{1BCA0}', '\u{1BCA3}'),
    ('\u{1D173}', '\u{1D17A}'),
    ('\u{E0001}', '\u{E0001}'),
    ('\u{E0020}', '\u{E007F}'),
];

/// Whether `c` is one a tag may not hold: a control character (`Cc`), a
/// format character (`Cf`: a bidirectional override or isolate could make a
/// tag display as another, a zero-width one could make two tags look alike),
/// or a line or paragraph separator (`Zl` U+2028, `Zp` U+2029, which break a
/// row as a newline does).
fn is_refused_tag_char(c: char) -> bool {
    c.is_control()
        || c == '\u{2028}'
        || c == '\u{2029}'
        || FORMAT_CHARACTERS.iter().any(|&(first, last)| (first..=last).contains(&c))
}

/// Normalize a tag list (`specs/Agent-Feedback.md` § Tags):
///
/// - each tag is trimmed of [`is_inbox_whitespace`], the inbox search's
///   whitespace (so the server and the WebUI trim and split alike); a tag
///   left empty is dropped;
/// - a tag holding a character of the Unicode categories `Cc` (control),
///   `Cf` (format), `Zl` (line separator) or `Zp` (paragraph separator) is
///   refused;
/// - a tag with `#` right after whitespace (`a #b`) is refused: the CLI and
///   the WebUI show tags as `#tag`, so it would read as two tags;
/// - a tag longer than [`FEEDBACK_TAG_MAX_BYTES`] is refused;
/// - duplicates compared ignoring case (Unicode lower case) are dropped,
///   keeping the first spelling and its place;
/// - more than [`FEEDBACK_TAGS_MAX`] tags after this is refused.
///
/// The refusal names the tag and the rule, for a `400`.
pub fn normalize_feedback_tags<I, S>(tags: I) -> Result<Vec<String>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for raw in tags {
        let tag = trim_inbox_whitespace(raw.as_ref());
        if tag.is_empty() {
            continue;
        }
        if let Some(c) = tag.chars().find(|&c| is_refused_tag_char(c)) {
            return Err(format!(
                "tag {tag:?} holds the control, format or separator character U+{:04X}; a tag is printable text",
                u32::from(c)
            ));
        }
        if tag
            .chars()
            .zip(tag.chars().skip(1))
            .any(|(before, c)| c == '#' && is_inbox_whitespace(before))
        {
            return Err(format!(
                "tag {tag:?} has `#` after whitespace, which would read as a second tag"
            ));
        }
        if tag.len() > FEEDBACK_TAG_MAX_BYTES {
            return Err(format!(
                "tag {tag:?} is {} bytes; a tag is at most {FEEDBACK_TAG_MAX_BYTES} bytes",
                tag.len()
            ));
        }
        if seen.insert(tag.to_lowercase()) {
            out.push(tag.to_string());
        }
    }
    if out.len() > FEEDBACK_TAGS_MAX {
        return Err(format!(
            "{} tags; a request carries at most {FEEDBACK_TAGS_MAX}",
            out.len()
        ));
    }
    Ok(out)
}

/// `tag` as a terminal may print it: every character a tag may not hold
/// (`Cc`, `Cf`, `Zl`, `Zp`) written as `\u{XXXX}`, so a tag from a server
/// that did not enforce these rules cannot move the cursor, recolour or clear
/// the screen, or reorder the text around it. A tag the rules accept prints
/// unchanged.
pub fn escape_tag_for_display(tag: &str) -> String {
    let mut out = String::with_capacity(tag.len());
    for c in tag.chars() {
        if is_refused_tag_char(c) {
            out.push_str(&format!("\\u{{{:04X}}}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

/// Tags another server sent (a connected server's items in a daemon's merged
/// inbox, a hand-off target's request mirrored here, a forwarded tags change's
/// answer), made safe to show here whatever that server allowed: an older or
/// untrusted server may send tags these rules would refuse, such as a terminal
/// escape sequence. Never refuses, since the item is still shown:
///
/// - every character a tag may not hold (`Cc`, `Cf`, `Zl`, `Zp`) is removed;
/// - each tag is then trimmed, cut to [`FEEDBACK_TAG_MAX_BYTES`] at a
///   character boundary, and dropped when empty or when it has `#` right
///   after [`is_inbox_whitespace`];
/// - duplicates ignoring case are dropped, keeping the first;
/// - at most [`FEEDBACK_TAGS_MAX`] are kept.
pub fn sanitize_remote_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for raw in tags {
        let printable: String = raw.chars().filter(|&c| !is_refused_tag_char(c)).collect();
        let mut tag = trim_inbox_whitespace(&printable);
        if tag.len() > FEEDBACK_TAG_MAX_BYTES {
            let mut end = FEEDBACK_TAG_MAX_BYTES;
            while !tag.is_char_boundary(end) {
                end -= 1;
            }
            tag = trim_inbox_whitespace(&tag[..end]);
        }
        let has_hash_after_ws = tag
            .chars()
            .zip(tag.chars().skip(1))
            .any(|(before, c)| c == '#' && is_inbox_whitespace(before));
        if tag.is_empty() || has_hash_after_ws || !seen.insert(tag.to_lowercase()) {
            continue;
        }
        out.push(tag.to_string());
        if out.len() == FEEDBACK_TAGS_MAX {
            break;
        }
    }
    out
}

/// The body of the tags routes: what to do to a request's tags.
///
/// Applied in this order: `clear` (empties the list) or `set` (replaces it),
/// then `remove`, then `add` ([`FeedbackTagsChange::apply`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FeedbackTagsChange {
    /// Tags appended in order; a duplicate (ignoring case) is dropped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add: Vec<String>,
    /// Tags removed, each compared ignoring case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<String>,
    /// The tags the request carries instead of its own (before `remove` and
    /// `add`). `Some(vec![])` is a replacement with nothing, as `clear` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<Vec<String>>,
    /// Remove every tag (before `remove` and `add`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear: bool,
}

impl FeedbackTagsChange {
    /// Refuse a body that is not one change: `set` with `clear`, or no
    /// operation at all.
    pub fn validate(&self) -> Result<(), String> {
        if self.clear && self.set.is_some() {
            return Err("`set` and `clear` exclude each other".to_string());
        }
        if !self.clear && self.set.is_none() && self.add.is_empty() && self.remove.is_empty() {
            return Err(
                "a tags change names at least one of `add`, `remove`, `set` or `clear`".to_string(),
            );
        }
        Ok(())
    }

    /// The tags a request carrying `current` carries after this change,
    /// normalized ([`normalize_feedback_tags`]); a refusal names why.
    pub fn apply(&self, current: &[String]) -> Result<Vec<String>, String> {
        self.validate()?;
        let mut tags: Vec<String> = if self.clear {
            Vec::new()
        } else if let Some(set) = &self.set {
            normalize_feedback_tags(set)?
        } else {
            current.to_vec()
        };
        if !self.remove.is_empty() {
            let removed: std::collections::HashSet<String> = self
                .remove
                .iter()
                .map(|tag| trim_inbox_whitespace(tag).to_lowercase())
                .collect();
            tags.retain(|tag| !removed.contains(&tag.to_lowercase()));
        }
        tags.extend(self.add.iter().cloned());
        normalize_feedback_tags(tags)
    }
}

/// The answer of the tags routes: the request and the tags it carries after
/// the change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FeedbackTagsResponse {
    pub id: String,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub tags: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(list: &[&str]) -> Vec<String> {
        list.iter().map(|tag| (*tag).to_string()).collect()
    }

    #[test]
    fn normalization_trims_drops_empty_and_case_duplicates_keeping_the_first() {
        assert_eq!(
            normalize_feedback_tags([
                "  bios ",
                "",
                "  ",
                "BIOS",
                "sitting-at:workstation",
                "Bios"
            ])
            .unwrap(),
            tags(&["bios", "sitting-at:workstation"])
        );
        // The case given is kept, and so is a Unicode spelling.
        assert_eq!(
            normalize_feedback_tags(["Release-Gate", "ÄRGER", "ärger"]).unwrap(),
            tags(&["Release-Gate", "ÄRGER"])
        );
    }

    #[test]
    fn normalization_refuses_control_characters_long_tags_and_too_many() {
        let control = normalize_feedback_tags(["ok", "bad\u{7}tag"]).unwrap_err();
        assert!(control.contains("U+0007"), "{control}");
        let newline = normalize_feedback_tags(["two\nlines"]).unwrap_err();
        assert!(newline.contains("U+000A"), "{newline}");

        let at_limit = "x".repeat(FEEDBACK_TAG_MAX_BYTES);
        assert_eq!(
            normalize_feedback_tags([&at_limit]).unwrap(),
            vec![at_limit.clone()]
        );
        let long = normalize_feedback_tags([format!("{at_limit}y")]).unwrap_err();
        assert!(long.contains("at most 128 bytes"), "{long}");

        let max: Vec<String> = (0..FEEDBACK_TAGS_MAX).map(|n| format!("t{n}")).collect();
        assert_eq!(
            normalize_feedback_tags(&max).unwrap().len(),
            FEEDBACK_TAGS_MAX
        );
        let mut over = max.clone();
        over.push("one-more".into());
        let refused = normalize_feedback_tags(&over).unwrap_err();
        assert!(refused.contains("at most 32"), "{refused}");
        // Duplicates do not count against the limit.
        let mut dup = max;
        dup.push("T0".into());
        assert_eq!(
            normalize_feedback_tags(&dup).unwrap().len(),
            FEEDBACK_TAGS_MAX
        );
    }

    #[test]
    fn normalization_refuses_format_and_separator_characters() {
        // Cf (bidi embeddings, overrides, isolates and marks; zero-width and
        // invisible characters; the soft hyphen; the byte-order mark; tag
        // characters), Zl and Zp, each inside a tag.
        for c in [
            '\u{202A}',
            '\u{202B}',
            '\u{202C}',
            '\u{202D}',
            '\u{202E}',
            '\u{2066}',
            '\u{2067}',
            '\u{2068}',
            '\u{2069}',
            '\u{200E}',
            '\u{200F}',
            '\u{061C}',
            '\u{200B}',
            '\u{200C}',
            '\u{200D}',
            '\u{FEFF}',
            '\u{00AD}',
            '\u{2060}',
            '\u{2061}',
            '\u{2062}',
            '\u{2063}',
            '\u{2064}',
            '\u{180E}',
            '\u{E0001}',
            '\u{E0041}',
            '\u{2028}',
            '\u{2029}',
            '\u{0085}',
            '\u{009F}',
        ] {
            let tag = format!("bios{c}gate");
            let refused = normalize_feedback_tags([tag.as_str()]).unwrap_err();
            assert!(
                refused.contains(&format!("U+{:04X}", u32::from(c))),
                "U+{:04X}: {refused}",
                u32::from(c)
            );
        }
        // Line and paragraph separators (U+2028, U+2029) are not in is_inbox_whitespace,
        // so they are not trimmed off the ends and are refused even at the ends.
        for tag in ["\u{2028}bios", "bios\u{2029}"] {
            let refused = normalize_feedback_tags([tag]).unwrap_err();
            assert!(
                refused.contains("U+2028") || refused.contains("U+2029"),
                "{tag:?}: {refused}"
            );
        }
        // Negative controls: printable non-ASCII text, a space, symbols.
        assert_eq!(
            normalize_feedback_tags([
                "日本語",
                "sitting at desk",
                "c#",
                "a#b",
                "ärger·x",
                "emoji🙂"
            ])
            .unwrap(),
            tags(&[
                "日本語",
                "sitting at desk",
                "c#",
                "a#b",
                "ärger·x",
                "emoji🙂"
            ])
        );
    }

    #[test]
    fn a_tag_prints_with_what_it_may_not_hold_escaped() {
        assert_eq!(escape_tag_for_display("bios"), "bios");
        assert_eq!(escape_tag_for_display("sitting at:desk"), "sitting at:desk");
        assert_eq!(
            escape_tag_for_display("\u{1b}[2Jx\u{202E}y\u{2028}"),
            "\\u{001B}[2Jx\\u{202E}y\\u{2028}"
        );
    }

    #[test]
    fn remote_tags_lose_what_a_tag_may_not_hold_and_are_never_refused() {
        let remote = [
            "\u{1b}[31mred\u{1b}[0m".to_string(),
            "bi\u{202E}os".to_string(),
            "a\u{2028}b".to_string(),
            "\u{200B}".to_string(),
            "BIOS".to_string(),
            "bios".to_string(),
            "  spaced  ".to_string(),
            "a #b".to_string(),
        ];
        assert_eq!(
            sanitize_remote_tags(&remote),
            tags(&["[31mred[0m", "bios", "ab", "spaced"]),
            "escapes, overrides and separators removed; an emptied tag and a case duplicate dropped"
        );
        // Long and many: cut at a character boundary, and at most the cap.
        let long = "é".repeat(100);
        let cut = sanitize_remote_tags(&[long]);
        assert!(cut[0].len() <= FEEDBACK_TAG_MAX_BYTES && cut[0].chars().all(|c| c == 'é'));
        let many: Vec<String> = (0..50).map(|n| format!("t{n}")).collect();
        assert_eq!(sanitize_remote_tags(&many).len(), FEEDBACK_TAGS_MAX);
        // What the rules accept passes unchanged.
        assert_eq!(
            sanitize_remote_tags(&tags(&["sitting-at:workstation"])),
            tags(&["sitting-at:workstation"])
        );
    }

    #[test]
    fn normalization_trims_the_inbox_search_whitespace_only() {
        // The space separators are trimmed, as the search splits at them.
        assert_eq!(
            normalize_feedback_tags(["\u{3000}bios\u{00A0}", "\u{2003}gate\t"]).unwrap(),
            tags(&["bios", "gate"])
        );
        // U+0085 and U+FEFF are not trimmed (Rust's `trim` would take the
        // first, JavaScript's the second): they stay, and are refused.
        for tag in ["\u{0085}bios", "bios\u{FEFF}"] {
            let refused = normalize_feedback_tags([tag]).unwrap_err();
            assert!(
                refused.contains("U+0085") || refused.contains("U+FEFF"),
                "{tag:?}: {refused}"
            );
        }
    }

    #[test]
    fn normalization_refuses_a_hash_after_whitespace() {
        for tag in [
            "a #b",
            "release gate #2",
            "x\u{00A0}#y",
            "a\u{2003}#b",
            "a\u{3000}#b",
        ] {
            let refused = normalize_feedback_tags([tag]).unwrap_err();
            assert!(refused.contains("after whitespace"), "{tag:?}: {refused}");
        }
        let tab_hash = normalize_feedback_tags(["a\t#b"]).unwrap_err();
        assert!(tab_hash.contains("U+0009"), "{tab_hash}");
        // Negative controls: a `#` not after whitespace inside the tag (one
        // that leads the tag once it is trimmed is not after whitespace).
        assert_eq!(
            normalize_feedback_tags(["  #bios", "b#", "c# d"]).unwrap(),
            tags(&["#bios", "b#", "c# d"])
        );
    }

    #[test]
    fn a_change_applies_clear_or_set_then_remove_then_add() {
        let current = tags(&["bios", "release-gate"]);
        let add = FeedbackTagsChange {
            add: tags(&["sitting-at:workstation", "BIOS"]),
            ..Default::default()
        };
        assert_eq!(
            add.apply(&current).unwrap(),
            tags(&["bios", "release-gate", "sitting-at:workstation"])
        );
        let remove = FeedbackTagsChange {
            remove: tags(&[" BIOS "]),
            ..Default::default()
        };
        assert_eq!(remove.apply(&current).unwrap(), tags(&["release-gate"]));
        let set = FeedbackTagsChange {
            set: Some(tags(&["a", "b", "c"])),
            remove: tags(&["b"]),
            add: tags(&["d"]),
            ..Default::default()
        };
        assert_eq!(set.apply(&current).unwrap(), tags(&["a", "c", "d"]));
        let clear = FeedbackTagsChange {
            clear: true,
            add: tags(&["fresh"]),
            ..Default::default()
        };
        assert_eq!(clear.apply(&current).unwrap(), tags(&["fresh"]));
        // Removing and adding the same tag re-adds it at the end.
        let move_last = FeedbackTagsChange {
            remove: tags(&["bios"]),
            add: tags(&["bios"]),
            ..Default::default()
        };
        assert_eq!(
            move_last.apply(&current).unwrap(),
            tags(&["release-gate", "bios"])
        );
    }

    #[test]
    fn a_change_that_is_not_one_is_refused() {
        assert!(FeedbackTagsChange::default().apply(&[]).is_err());
        let both = FeedbackTagsChange {
            set: Some(vec![]),
            clear: true,
            ..Default::default()
        };
        assert!(both.validate().unwrap_err().contains("exclude"));
        let bad_add = FeedbackTagsChange {
            add: tags(&["bad\u{0}"]),
            ..Default::default()
        };
        assert!(bad_add.apply(&[]).is_err());
        // An empty `set` is a replacement with nothing.
        let empty_set = FeedbackTagsChange {
            set: Some(vec![]),
            ..Default::default()
        };
        assert_eq!(
            empty_set.apply(&tags(&["x"])).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_change_body_is_camel_case_and_refuses_unknown_fields() {
        let change: FeedbackTagsChange =
            serde_json::from_str(r#"{"add":["a"],"remove":["b"],"clear":false}"#).unwrap();
        assert_eq!(change.add, tags(&["a"]));
        assert!(serde_json::from_str::<FeedbackTagsChange>(r#"{"tags":["a"]}"#).is_err());
    }
}
