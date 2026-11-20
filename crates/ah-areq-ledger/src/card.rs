// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AREQ requirement cards and AREQ id citations.
//!
//! A card is a `### <NS>-AREQ<n>` heading and the lines up to the next
//! heading of any level (`specs/Task-Details-Review-Sidebar.md` § Derivation
//! rules; the same rule `ah-rest-server`'s review record applies). The
//! heading may carry a status tag (`specs/Manager-Agent.md` `FM-AREQ42`):
//! `[status:proposed]`, `[status:approved]`, `[status:rejected]`,
//! `[status:withdrawn]` or `[status:superseded by <ID>]`.

use std::collections::BTreeSet;

/// The status tag written on a card's heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusTag {
    Proposed,
    Approved,
    Rejected,
    Withdrawn,
    /// `[status:superseded by <ID>]`; the id when one is named.
    Superseded(Option<String>),
}

/// One requirement card of a spec file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// `<NS>-AREQ<n>`.
    pub id: String,
    /// `<NS>`.
    pub namespace: String,
    /// `<n>`.
    pub number: u64,
    /// The heading text after the id, without separators or the status tag.
    pub title: String,
    pub tag: Option<StatusTag>,
    /// The lines between the heading and the next heading, blank lines
    /// trimmed at both ends.
    pub body: String,
}

/// Split an AREQ id into its namespace and number, if it is one:
/// an uppercase-or-digit namespace, the literal `-AREQ`, then digits.
pub fn split_areq_id(token: &str) -> Option<(&str, u64)> {
    let (namespace, number) = token.split_once("-AREQ")?;
    let valid_namespace = !namespace.is_empty()
        && namespace.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    let valid_number = !number.is_empty() && number.chars().all(|c| c.is_ascii_digit());
    if !(valid_namespace && valid_number) {
        return None;
    }
    Some((namespace, number.parse().ok()?))
}

/// The cards of a Markdown spec file, in file order. An id that appears
/// twice keeps its first card, as the review record does.
pub fn parse_cards(content: &str) -> Vec<Card> {
    let mut cards: Vec<Card> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut open: Option<(Card, Vec<&str>)> = None;
    let mut in_fence = false;

    let mut close = |open: &mut Option<(Card, Vec<&str>)>, cards: &mut Vec<Card>| {
        if let Some((mut card, body)) = open.take() {
            card.body = trim_blank_lines(&body);
            if seen.insert(card.id.clone()) {
                cards.push(card);
            }
        }
    };

    for line in content.lines() {
        // A `#` inside a fenced code block is not a heading.
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
        if !in_fence && line.starts_with('#') {
            close(&mut open, &mut cards);
            if let Some(card) = parse_heading(line) {
                open = Some((card, Vec::new()));
            }
            continue;
        }
        if let Some((_, body)) = open.as_mut() {
            body.push(line);
        }
    }
    close(&mut open, &mut cards);
    cards
}

/// A `### <ID>[: ]<title> [status:…]` heading as a card without its body.
fn parse_heading(line: &str) -> Option<Card> {
    let rest = line.strip_prefix("### ")?;
    let token_end = rest.find(|c: char| c == ':' || c.is_whitespace()).unwrap_or(rest.len());
    let id = &rest[..token_end];
    let (namespace, number) = split_areq_id(id)?;
    let (remainder, tag) = take_status_tag(&rest[token_end..]);
    let title = remainder.trim().trim_start_matches([':', '-', '—', '–']).trim().to_string();
    Some(Card {
        id: id.to_string(),
        namespace: namespace.to_string(),
        number,
        title,
        tag,
        body: String::new(),
    })
}

/// Remove a `[status:…]` tag from heading text, returning the rest and the tag.
fn take_status_tag(text: &str) -> (String, Option<StatusTag>) {
    let Some(start) = text.find("[status:") else {
        return (text.to_string(), None);
    };
    let Some(len) = text[start..].find(']') else {
        return (text.to_string(), None);
    };
    let inner = text[start + "[status:".len()..start + len].trim();
    let tag = match inner {
        "proposed" => Some(StatusTag::Proposed),
        "approved" => Some(StatusTag::Approved),
        "rejected" => Some(StatusTag::Rejected),
        "withdrawn" => Some(StatusTag::Withdrawn),
        other => other.strip_prefix("superseded").map(|by| {
            let by = by.trim().trim_start_matches("by").trim();
            StatusTag::Superseded(split_areq_id(by).map(|_| by.to_string()))
        }),
    };
    let rest = format!("{}{}", &text[..start], &text[start + len + 1..]);
    (rest, tag)
}

fn trim_blank_lines(lines: &[&str]) -> String {
    let start = lines.iter().position(|l| !l.trim().is_empty()).unwrap_or(lines.len());
    let end = lines.iter().rposition(|l| !l.trim().is_empty()).map_or(start, |i| i + 1);
    lines[start..end].join("\n")
}

/// The longest range `<NS>-AREQ<a>`..`<NS>-AREQ<b>` that is expanded into
/// each id between; a wider one is taken as its two ends only, since no
/// spec writes such a range and a typo should not cite a thousand ids.
const MAX_RANGE: u64 = 200;

/// Every AREQ id cited in `text`, with ranges written
/// `` `FM-AREQ39`..`FM-AREQ44` `` (or with Org `=` markup, or bare)
/// expanded into each id between.
pub fn cited_ids(text: &str) -> BTreeSet<String> {
    let found = find_ids(text);
    let mut ids = BTreeSet::new();
    for (index, (_, end, namespace, number)) in found.iter().enumerate() {
        ids.insert(format!("{namespace}-AREQ{number}"));
        if let Some((next_start, _, next_namespace, next_number)) = found.get(index + 1) {
            let between = &text[*end..*next_start];
            let is_range = between.trim_matches(|c| c == '`' || c == '=' || c == ' ') == "..";
            if is_range
                && next_namespace == namespace
                && next_number > number
                && next_number - number <= MAX_RANGE
            {
                for n in number + 1..*next_number {
                    ids.insert(format!("{namespace}-AREQ{n}"));
                }
            }
        }
    }
    ids
}

/// `(start, end, namespace, number)` of each AREQ id token in `text`.
fn find_ids(text: &str) -> Vec<(usize, usize, String, u64)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut search = 0;
    while let Some(offset) = text[search..].find("-AREQ") {
        let marker = search + offset;
        // The namespace runs back from the marker over uppercase letters and digits.
        let mut start = marker;
        while start > 0
            && (bytes[start - 1].is_ascii_uppercase() || bytes[start - 1].is_ascii_digit())
        {
            start -= 1;
        }
        let mut end = marker + "-AREQ".len();
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        // A token glued to a preceding letter of another word (`xFM-AREQ1`)
        // or with no digits is not an id.
        let glued =
            start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'-');
        if let Some((namespace, number)) = split_areq_id(&text[start..end]).filter(|_| !glued) {
            found.push((start, end, namespace.to_string(), number));
        }
        search = marker + "-AREQ".len();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_carry_title_tag_and_trimmed_body() {
        let text = "# Spec\n\n### FM-AREQ39: Every requirement is followed\n\nBody one.\n\nBody two.\n\n### FM-AREQ40: Level-triggered [status:approved]\nB\n## Next\nprose\n### FM-AREQ41 — Proposed one [status:proposed]\n";
        let cards = parse_cards(text);
        assert_eq!(cards.len(), 3);
        assert_eq!(cards[0].id, "FM-AREQ39");
        assert_eq!(cards[0].namespace, "FM");
        assert_eq!(cards[0].number, 39);
        assert_eq!(cards[0].title, "Every requirement is followed");
        assert_eq!(cards[0].tag, None);
        assert_eq!(cards[0].body, "Body one.\n\nBody two.");
        assert_eq!(cards[1].title, "Level-triggered");
        assert_eq!(cards[1].tag, Some(StatusTag::Approved));
        assert_eq!(cards[1].body, "B");
        assert_eq!(cards[2].title, "Proposed one");
        assert_eq!(cards[2].tag, Some(StatusTag::Proposed));
    }

    #[test]
    fn superseded_tag_names_its_successor() {
        let cards = parse_cards("### X-AREQ1: Old [status:superseded by X-AREQ7]\n");
        assert_eq!(
            cards[0].tag,
            Some(StatusTag::Superseded(Some("X-AREQ7".into())))
        );
        assert_eq!(cards[0].title, "Old");
    }

    #[test]
    fn headings_in_code_fences_and_malformed_ids_are_not_cards() {
        let text = "```text\n### FM-AREQ1: in a fence\n```\n### fm-AREQ2: lower\n### FM-AREQ: none\n#### FM-AREQ3: level four\n### FM-AREQ4\n";
        let ids: Vec<_> = parse_cards(text).into_iter().map(|c| c.id).collect();
        assert_eq!(ids, vec!["FM-AREQ4"]);
    }

    #[test]
    fn first_card_of_a_duplicated_id_wins() {
        let cards = parse_cards("### A-AREQ1: first\nx\n### A-AREQ1: second\ny\n");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].title, "first");
    }

    #[test]
    fn cited_ids_expand_ranges_in_markdown_and_org_markup() {
        let ids =
            cited_ids("(`FM-AREQ39`..`FM-AREQ42`) and =RS-AREQ9=..=RS-AREQ10=, also WHOME-AREQ1");
        let expected: BTreeSet<String> = [
            "FM-AREQ39",
            "FM-AREQ40",
            "FM-AREQ41",
            "FM-AREQ42",
            "RS-AREQ9",
            "RS-AREQ10",
            "WHOME-AREQ1",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(ids, expected);
    }

    #[test]
    fn cited_ids_do_not_expand_across_namespaces_backwards_or_huge_ranges() {
        let ids = cited_ids("A-AREQ1..B-AREQ3, C-AREQ5..C-AREQ2, D-AREQ1..D-AREQ900");
        assert_eq!(ids.len(), 6);
        assert!(!ids.contains("D-AREQ2"));
    }

    #[test]
    fn cited_ids_ignore_tokens_glued_to_words() {
        assert!(cited_ids("xFM-AREQ1 and AB-C-AREQ2").is_empty());
    }
}
