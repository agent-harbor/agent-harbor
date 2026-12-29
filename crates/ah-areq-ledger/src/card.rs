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
    /// trimmed at both ends, without the `Origin:` paragraph.
    pub body: String,
    /// Provenance, approver, overrides and origin.
    pub marks: CardMarks,
}

/// Who stated an approved AREQ (`specs/Manager-Agent.md` `FM-AREQ50`,
/// "Provenance and attribution"): `[origin:developer]` or `[origin:agent]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    Developer,
    Agent,
}

/// A person and their role: `<person>/<role>`, or `<person>` alone in a
/// workspace with one user and no `[org]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub person: String,
    pub role: Option<String>,
}

impl Person {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() || text.contains(char::is_whitespace) {
            return None;
        }
        Some(match text.split_once('/') {
            Some((person, role)) => Self {
                person: person.to_string(),
                role: Some(role.to_string()),
            },
            None => Self {
                person: text.to_string(),
                role: None,
            },
        })
    }
}

/// Who approved a card: `[approved-by:<person>/<role>]` or
/// `[approved-by:policy:<value>]` (or the policy named by
/// `[status:approved by policy:<value>]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approver {
    Person {
        person: String,
        role: Option<String>,
    },
    Policy(String),
}

/// One `Overridden:` line (`FM-AREQ50`, "Overrides"). No spec fixes the
/// line's form beyond "who overrode whom, when, and the message"; the form
/// read here is `Overridden: <person>/<role> over <person>/<role>, <date>:
/// <message>`, and a line in any other form keeps its words as `message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Override {
    pub by: Option<Person>,
    pub over: Option<Person>,
    pub at: Option<String>,
    pub message: String,
}

/// The marks a card carries besides its status tag.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CardMarks {
    pub provenance: Option<Provenance>,
    pub approved_by: Option<Approver>,
    pub overrides: Vec<Override>,
    /// The `Origin:` paragraph after the heading, without the `Origin:`
    /// prefix (`FM-AREQ41`: "Origin: operator, <date>, conversation <C>",
    /// followed by the operator's words).
    pub origin: Option<String>,
    /// The conversation the `Origin:` line names.
    pub conversation: Option<String>,
    /// The last `Rejected: <YYYY-MM-DD>: <reason>` line.
    pub rejected: Option<DatedReason>,
    /// The last `Withdrawn: <YYYY-MM-DD>: <reason>` line.
    pub withdrawn: Option<DatedReason>,
}

/// A dated line a decision leaves on its card: `<YYYY-MM-DD>: <reason>`.
/// A line in another form keeps its words as `reason` and has no date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatedReason {
    pub date: Option<String>,
    pub reason: Option<String>,
}

impl DatedReason {
    fn parse(text: &str) -> Self {
        let text = text.trim();
        let dated = text.split_once(':').filter(|(date, _)| is_iso_date(date.trim()));
        match dated {
            Some((date, reason)) => Self {
                date: Some(date.trim().to_string()),
                reason: Some(reason.trim().to_string()).filter(|r| !r.is_empty()),
            },
            None if is_iso_date(text) => Self {
                date: Some(text.to_string()),
                reason: None,
            },
            None => Self {
                date: None,
                reason: Some(text.to_string()).filter(|r| !r.is_empty()),
            },
        }
    }
}

/// `YYYY-MM-DD`.
fn is_iso_date(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// The line prefix of a rejection's reason.
pub const REJECTED_LINE: &str = "Rejected:";
/// The line prefix of a withdrawal's reason.
pub const WITHDRAWN_LINE: &str = "Withdrawn:";

/// Split an AREQ id into its namespace and number, if it is one:
/// an uppercase-or-digit namespace, the literal `-AREQ`, then digits.
pub fn split_areq_id(token: &str) -> Option<(&str, u64)> {
    let (namespace, number) = token.split_once("-REQ").or_else(|| token.split_once("-AREQ"))?;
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
            card.body = read_body(&body, &mut card.marks);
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

/// A `### <ID>[: ]<title> [status:…] [origin:…] [approved-by:…]` heading as
/// a card without its body.
fn parse_heading(line: &str) -> Option<Card> {
    let rest = line.strip_prefix("### ")?;
    let token_end = rest.find(|c: char| c == ':' || c.is_whitespace()).unwrap_or(rest.len());
    let id = &rest[..token_end];
    let (namespace, number) = split_areq_id(id)?;
    let (remainder, tag, marks) = take_tags(&rest[token_end..]);
    let title = remainder.trim().trim_start_matches([':', '-', '—', '–']).trim().to_string();
    Some(Card {
        id: id.to_string(),
        namespace: namespace.to_string(),
        number,
        title,
        tag,
        body: String::new(),
        marks,
    })
}

/// The tags a heading may carry, by their opening text.
const STATUS_TAG: &str = "[status:";
const ORIGIN_TAG: &str = "[origin:";
const APPROVED_BY_TAG: &str = "[approved-by:";
/// `[status:approved by policy:<value>]`'s inner prefix.
const BY_POLICY: &str = "approved by policy:";

/// Remove the status, origin and approver tags from heading text (each may
/// be wrapped in backticks, as spec files write them), returning the rest,
/// the status tag and the marks.
fn take_tags(text: &str) -> (String, Option<StatusTag>, CardMarks) {
    let mut rest = text.to_string();
    let mut tag = None;
    let mut marks = CardMarks::default();
    let mut policy_status = None;
    for opener in [STATUS_TAG, ORIGIN_TAG, APPROVED_BY_TAG] {
        let Some(start) = rest.find(opener) else {
            continue;
        };
        let Some(len) = rest[start..].find(']') else {
            continue;
        };
        let inner = rest[start + opener.len()..start + len].trim().to_string();
        match opener {
            STATUS_TAG => {
                tag = parse_status(&inner);
                policy_status = inner.strip_prefix(BY_POLICY).map(|v| v.trim().to_string());
            }
            ORIGIN_TAG => {
                marks.provenance = match inner.as_str() {
                    "developer" => Some(Provenance::Developer),
                    "agent" => Some(Provenance::Agent),
                    _ => None,
                }
            }
            _ => {
                marks.approved_by = match inner.strip_prefix("policy:") {
                    Some(value) => Some(Approver::Policy(value.trim().to_string())),
                    None => Person::parse(&inner).map(|p| Approver::Person {
                        person: p.person,
                        role: p.role,
                    }),
                }
            }
        }
        // The tag, with the backticks around it when it is written as code.
        let (mut from, mut to) = (start, start + len + 1);
        if rest[..from].ends_with('`') && rest[to..].starts_with('`') {
            from -= 1;
            to += 1;
        }
        rest.replace_range(from..to, "");
    }
    if marks.approved_by.is_none() {
        marks.approved_by = policy_status.map(Approver::Policy);
    }
    (rest, tag, marks)
}

/// The inside of a `[status:…]` tag.
fn parse_status(inner: &str) -> Option<StatusTag> {
    match inner {
        "proposed" => Some(StatusTag::Proposed),
        "approved" => Some(StatusTag::Approved),
        "rejected" => Some(StatusTag::Rejected),
        "withdrawn" => Some(StatusTag::Withdrawn),
        other if other.starts_with(BY_POLICY) => Some(StatusTag::Approved),
        other => other.strip_prefix("superseded").map(|by| {
            let by = by.trim().trim_start_matches("by").trim();
            StatusTag::Superseded(split_areq_id(by).map(|_| by.to_string()))
        }),
    }
}

/// The `Origin:` line that opens a card's body.
const ORIGIN_LINE: &str = "Origin:";
/// The line prefix of an override.
const OVERRIDDEN_LINE: &str = "Overridden:";

/// Split a card's body lines into its text and marks: the `Origin:`
/// paragraph (the first paragraph, when it starts with `Origin:`) and every
/// `Overridden:` line, which stays in the text as the card's history.
fn read_body(lines: &[&str], marks: &mut CardMarks) -> String {
    let first = lines.iter().position(|l| !l.trim().is_empty()).unwrap_or(lines.len());
    let mut text_from = first;
    if let Some(origin) = lines.get(first).and_then(|l| l.trim().strip_prefix(ORIGIN_LINE)) {
        let end = lines[first..]
            .iter()
            .position(|l| l.trim().is_empty())
            .map_or(lines.len(), |i| first + i);
        let mut paragraph = vec![origin.trim()];
        paragraph.extend(lines[first + 1..end].iter().map(|l| l.trim()));
        let origin = paragraph.join("\n");
        marks.conversation = conversation_named(&origin);
        marks.origin = Some(origin);
        text_from = end;
    }
    marks.overrides = lines[text_from..]
        .iter()
        .filter_map(|l| l.trim().strip_prefix(OVERRIDDEN_LINE))
        .map(parse_override)
        .collect();
    let last_dated = |prefix: &str| {
        lines[text_from..]
            .iter()
            .rev()
            .find_map(|l| l.trim().strip_prefix(prefix))
            .map(DatedReason::parse)
    };
    marks.rejected = last_dated(REJECTED_LINE);
    marks.withdrawn = last_dated(WITHDRAWN_LINE);
    trim_blank_lines(&lines[text_from..])
}

/// The id after `conversation ` in an origin line.
fn conversation_named(origin: &str) -> Option<String> {
    let first_line = origin.lines().next()?;
    let (_, after) = first_line.split_once("conversation ")?;
    let id: String = after
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!id.is_empty()).then_some(id)
}

/// `<person>/<role> over <person>/<role>, <date>: <message>`, or the words
/// alone.
fn parse_override(text: &str) -> Override {
    let text = text.trim();
    let structured = (|| {
        let (who, message) = text.split_once(": ")?;
        let (people, at) = who.rsplit_once(", ")?;
        let (by, over) = people.split_once(" over ")?;
        Some(Override {
            by: Some(Person::parse(by)?),
            over: Some(Person::parse(over)?),
            at: Some(at.trim().to_string()),
            message: message.trim().to_string(),
        })
    })();
    structured.unwrap_or_else(|| Override {
        by: None,
        over: None,
        at: None,
        message: text.to_string(),
    })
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
    for (index, (start, end, marker_tag, namespace, number)) in found.iter().enumerate() {
        ids.insert(text[*start..*end].to_string());
        if let Some((next_start, _, _, next_namespace, next_number)) = found.get(index + 1) {
            let between = &text[*end..*next_start];
            let is_range = between.trim_matches(|c| c == '`' || c == '=' || c == ' ') == "..";
            if is_range
                && next_namespace == namespace
                && next_number > number
                && next_number - number <= MAX_RANGE
            {
                for n in number + 1..*next_number {
                    ids.insert(format!("{namespace}{marker_tag}{n}"));
                }
            }
        }
    }
    ids
}

/// `(start, end, marker_tag, namespace, number)` of each REQ / legacy AREQ id token in `text`.
fn find_ids(text: &str) -> Vec<(usize, usize, &'static str, String, u64)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut search = 0;
    let mut cached_req: Option<usize> = text.find("-REQ");
    let mut cached_areq: Option<usize> = text.find("-AREQ");
    while search < text.len() {
        if cached_req.is_some_and(|pos| pos < search) {
            cached_req = text[search..].find("-REQ").map(|o| search + o);
        }
        if cached_areq.is_some_and(|pos| pos < search) {
            cached_areq = text[search..].find("-AREQ").map(|o| search + o);
        }
        let Some((marker, marker_tag)) = (match (cached_req, cached_areq) {
            (Some(r), Some(a)) => Some(if r <= a { (r, "-REQ") } else { (a, "-AREQ") }),
            (Some(r), None) => Some((r, "-REQ")),
            (None, Some(a)) => Some((a, "-AREQ")),
            (None, None) => None,
        }) else {
            break;
        };
        let mut start = marker;
        while start > 0
            && (bytes[start - 1].is_ascii_uppercase() || bytes[start - 1].is_ascii_digit())
        {
            start -= 1;
        }
        let mut end = marker + marker_tag.len();
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        let glued =
            start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'-');
        if let Some((namespace, number)) = split_areq_id(&text[start..end]).filter(|_| !glued) {
            found.push((start, end, marker_tag, namespace.to_string(), number));
        }
        search = marker + marker_tag.len();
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
    fn a_tag_in_backticks_leaves_no_backticks_in_the_title() {
        let cards = parse_cards("### WSIX-AREQ1: Counts in the popup `[status:proposed]`\n");
        assert_eq!(cards[0].title, "Counts in the popup");
        assert_eq!(cards[0].tag, Some(StatusTag::Proposed));
    }

    #[test]
    fn an_operator_approved_card_carries_provenance_and_approver() {
        let cards = parse_cards(
            "### FM-AREQ9: T [status:approved] [origin:developer] [approved-by:zahary/founder]\n\nText.\n",
        );
        let card = &cards[0];
        assert_eq!(card.title, "T");
        assert_eq!(card.tag, Some(StatusTag::Approved));
        assert_eq!(card.marks.provenance, Some(Provenance::Developer));
        assert_eq!(
            card.marks.approved_by,
            Some(Approver::Person {
                person: "zahary".into(),
                role: Some("founder".into())
            })
        );
        // One user and no [org]: the person alone.
        let cards = parse_cards("### FM-AREQ9: T [status:approved] [approved-by:zahary]\n");
        assert_eq!(
            cards[0].marks.approved_by,
            Some(Approver::Person {
                person: "zahary".into(),
                role: None
            })
        );
    }

    #[test]
    fn a_policy_approved_card_is_approved_and_attributed_to_the_policy() {
        let cards = parse_cards(
            "### FM-AREQ9: T [status:approved by policy:judgement] [origin:agent] [approved-by:policy:judgement]\n",
        );
        let card = &cards[0];
        assert_eq!(card.title, "T");
        assert_eq!(card.tag, Some(StatusTag::Approved));
        assert_eq!(card.marks.provenance, Some(Provenance::Agent));
        assert_eq!(
            card.marks.approved_by,
            Some(Approver::Policy("judgement".into()))
        );
        // The status alone names the policy.
        let cards = parse_cards("### FM-AREQ9: T [status:approved by policy:automatic]\n");
        assert_eq!(cards[0].tag, Some(StatusTag::Approved));
        assert_eq!(
            cards[0].marks.approved_by,
            Some(Approver::Policy("automatic".into()))
        );
    }

    #[test]
    fn the_origin_paragraph_names_the_conversation_and_leaves_the_text() {
        let text = "### FM-AREQ9: T [status:proposed]\n\nOrigin: operator, 2026-11-18, conversation conv_01ab\n\"I'd like the AREQs to show up.\"\n\nThe ledger shows proposed AREQs.\n";
        let card = &parse_cards(text)[0];
        assert_eq!(
            card.marks.origin.as_deref(),
            Some(
                "operator, 2026-11-18, conversation conv_01ab\n\"I'd like the AREQs to show up.\""
            )
        );
        assert_eq!(card.marks.conversation.as_deref(), Some("conv_01ab"));
        assert_eq!(card.body, "The ledger shows proposed AREQs.");
        // No conversation named: the origin alone.
        let card = &parse_cards("### X-AREQ1: T\n\nOrigin: operator, 2026-11-23.\n\nBody.\n")[0];
        assert_eq!(card.marks.origin.as_deref(), Some("operator, 2026-11-23."));
        assert_eq!(card.marks.conversation, None);
        assert_eq!(card.body, "Body.");
    }

    #[test]
    fn overridden_lines_are_read_and_stay_in_the_text() {
        let text = "### FM-AREQ9: T [status:approved] [approved-by:zahary/founder]\n\nNew text.\n\nOverridden: zahary/founder over ivan/developer, 2026-11-20: \"Use the queue.\"\nOverridden: something free-form\n";
        let card = &parse_cards(text)[0];
        assert_eq!(card.marks.overrides.len(), 2);
        let first = &card.marks.overrides[0];
        assert_eq!(
            first.by,
            Some(Person {
                person: "zahary".into(),
                role: Some("founder".into())
            })
        );
        assert_eq!(
            first.over,
            Some(Person {
                person: "ivan".into(),
                role: Some("developer".into())
            })
        );
        assert_eq!(first.at.as_deref(), Some("2026-11-20"));
        assert_eq!(first.message, "\"Use the queue.\"");
        // A line in no recognised form keeps its words as the message.
        let second = &card.marks.overrides[1];
        assert_eq!((second.by.as_ref(), second.at.as_ref()), (None, None));
        assert_eq!(second.message, "something free-form");
        assert!(card.body.contains("Overridden: zahary/founder"));
    }

    #[test]
    fn rejected_and_withdrawn_lines_give_their_date_and_reason() {
        let text = "### X-AREQ1: T [status:rejected]\n\nText.\n\nRejected: 2026-11-24: not now\n";
        let card = &parse_cards(text)[0];
        assert_eq!(
            card.marks.rejected,
            Some(DatedReason {
                date: Some("2026-11-24".into()),
                reason: Some("not now".into())
            })
        );
        assert_eq!(card.marks.withdrawn, None);
        // A date alone, and a line in another form.
        let card = &parse_cards("### X-AREQ1: T\n\nWithdrawn: 2026-11-24\n")[0];
        assert_eq!(card.marks.withdrawn.as_ref().unwrap().reason, None);
        let card = &parse_cards("### X-AREQ1: T\n\nRejected: because: reasons\n")[0];
        let rejected = card.marks.rejected.as_ref().unwrap();
        assert_eq!(
            (rejected.date.as_ref(), rejected.reason.as_deref()),
            (None, Some("because: reasons"))
        );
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

    #[test]
    fn req_headings_and_ranges_parse_alongside_legacy_areq() {
        let cards =
            parse_cards("### FM-REQ39: Every requirement is followed [status:approved]\n\nBody.\n");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "FM-REQ39");
        assert_eq!(cards[0].namespace, "FM");
        assert_eq!(cards[0].number, 39);
        let ids = cited_ids("(`FM-REQ39`..`FM-REQ41`) and =CLK-REQ5=");
        let expected: BTreeSet<String> = ["FM-REQ39", "FM-REQ40", "FM-REQ41", "CLK-REQ5"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(ids, expected);
    }
}
