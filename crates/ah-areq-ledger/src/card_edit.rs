// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Editing AREQ cards in a spec file's text (`specs/Manager-Agent.md`
//! `FM-AREQ41`, `FM-AREQ50`, § Approving, rewording and rejecting). Every
//! AREQ is a card in its governing spec file, so every write is an edit of
//! that text:
//!
//! - a proposal adds a card, after the last card of its namespace, with its
//!   status tags and its `Origin:` paragraph ([`insert_card`]);
//! - Approve, Reject and Withdraw change the heading's tags in place
//!   ([`retag_card`]) and may add a dated line naming the reason
//!   ([`append_card_line`]);
//! - an inline edit replaces the card's title or text and keeps its
//!   `Origin:` paragraph ([`reword_card`]).
//!
//! These are pure functions on the file's text; `crate::spec_edit` commits
//! the result.

use crate::card::{Person, parse_cards, split_areq_id};

/// The status a card is written or changed to, with the marks that go with
/// it on the heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardStatus {
    /// `[status:proposed]`: waits for the operator.
    Proposed,
    /// An agent approved it under the policy `<value>`:
    /// `[status:approved by policy:<v>] [origin:agent] [approved-by:policy:<v>]`.
    ApprovedByPolicy(String),
    /// The operator approved or confirmed it:
    /// `[status:approved] [origin:developer] [approved-by:<person>/<role>]`.
    ApprovedByOperator(Person),
    /// `[status:rejected]`.
    Rejected,
    /// `[status:withdrawn]`.
    Withdrawn,
}

impl CardStatus {
    /// The heading tags for this status.
    pub fn tags(&self) -> String {
        match self {
            CardStatus::Proposed => "[status:proposed]".to_string(),
            CardStatus::ApprovedByPolicy(policy) => format!(
                "[status:approved by policy:{policy}] [origin:agent] [approved-by:policy:{policy}]"
            ),
            CardStatus::ApprovedByOperator(person) => {
                let who = match &person.role {
                    Some(role) => format!("{}/{role}", person.person),
                    None => person.person.clone(),
                };
                format!("[status:approved] [origin:developer] [approved-by:{who}]")
            }
            CardStatus::Rejected => "[status:rejected]".to_string(),
            CardStatus::Withdrawn => "[status:withdrawn]".to_string(),
        }
    }
}

/// A new card: what `ah agent areq propose` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCard {
    pub id: String,
    pub title: String,
    pub status: CardStatus,
    /// The `Origin:` line after `Origin: `, e.g. `operator, 2026-11-24,
    /// conversation conv_1`.
    pub origin: String,
    /// The operator's words it came from, quoted under the origin line.
    pub words: Option<String>,
    pub text: String,
}

impl NewCard {
    /// The card as Markdown, ending with one newline.
    pub fn render(&self) -> String {
        let mut out = format!(
            "### {}: {} {}\n\nOrigin: {}\n",
            self.id,
            self.title.trim(),
            self.status.tags(),
            self.origin.trim()
        );
        if let Some(words) = self.words.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
            out.push_str(words);
            out.push('\n');
        }
        out.push('\n');
        out.push_str(self.text.trim());
        out.push('\n');
        out
    }
}

/// Why a card edit cannot be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    #[error("no card `{0}` in the file")]
    NoCard(String),
    #[error("`{0}` is already a card in the file")]
    Exists(String),
    #[error("{0}")]
    Invalid(String),
}

/// The line range `[heading, end)` of card `id`: its heading line and every
/// line up to the next heading of any level outside a code fence (the card
/// rule of `crate::card`).
fn card_span(lines: &[&str], id: &str) -> Option<(usize, usize)> {
    let mut in_fence = false;
    let mut start = None;
    for (i, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
        if in_fence || !line.starts_with('#') {
            continue;
        }
        if let Some(start) = start {
            return Some((start, i));
        }
        let token = line
            .strip_prefix("### ")
            .and_then(|rest| rest.split(|c: char| c == ':' || c.is_whitespace()).next());
        if token == Some(id)
            || (split_areq_id(id).is_some() && token.and_then(split_areq_id) == split_areq_id(id))
        {
            start = Some(i);
        }
    }
    start.map(|s| (s, lines.len()))
}

/// `spec` with `card` inserted after the last card of its namespace, before
/// whatever heading follows that card; appended at the end when the file has
/// no card of the namespace.
pub fn insert_card(spec: &str, card: &NewCard) -> Result<String, EditError> {
    let (namespace, _) = split_areq_id(&card.id)
        .ok_or_else(|| EditError::Invalid(format!("`{}` is not an AREQ id", card.id)))?;
    if parse_cards(spec).iter().any(|c| c.id == card.id) {
        return Err(EditError::Exists(card.id.clone()));
    }
    let block = card.render();
    let lines: Vec<&str> = spec.split_inclusive('\n').collect();
    let after_last = parse_cards(spec)
        .iter()
        .rev()
        .find(|c| c.namespace == namespace)
        .and_then(|last| card_span(&lines, &last.id))
        .map(|(_, end)| end);
    Ok(match after_last {
        Some(at) if at < lines.len() => {
            let mut out: String = lines[..at].concat();
            if !out.ends_with("\n\n") {
                out.push('\n');
            }
            out.push_str(&block);
            out.push('\n');
            out.push_str(&lines[at..].concat());
            out
        }
        _ => {
            let mut out = spec.trim_end_matches('\n').to_string();
            out.push_str("\n\n");
            out.push_str(&block);
            out
        }
    })
}

/// The heading tags `retag_card` replaces: status, provenance and approver.
const REPLACED_TAGS: &[&str] = &["[status:", "[origin:", "[approved-by:"];

/// Remove every replaced tag (and the backticks around one written as code)
/// from heading text.
fn strip_tags(heading: &str) -> String {
    let mut text = heading.to_string();
    for opener in REPLACED_TAGS {
        while let Some(start) = text.find(opener) {
            let Some(len) = text[start..].find(']') else {
                break;
            };
            let (mut from, mut to) = (start, start + len + 1);
            if text[..from].ends_with('`') && text[to..].starts_with('`') {
                from -= 1;
                to += 1;
            }
            text.replace_range(from..to, "");
        }
    }
    // Collapse the spaces the removed tags leave behind.
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `spec` with card `id`'s status, provenance and approver tags replaced by
/// `status`'s; the title and the body are kept.
pub fn retag_card(spec: &str, id: &str, status: &CardStatus) -> Result<String, EditError> {
    let lines: Vec<&str> = spec.split_inclusive('\n').collect();
    let (start, _) = card_span(&lines, id).ok_or_else(|| EditError::NoCard(id.to_string()))?;
    let heading = lines[start].trim_end_matches('\n');
    let newline = if lines[start].ends_with('\n') {
        "\n"
    } else {
        ""
    };
    let new_heading = format!("{} {}{newline}", strip_tags(heading), status.tags());
    let mut out: String = lines[..start].concat();
    out.push_str(&new_heading);
    out.push_str(&lines[start + 1..].concat());
    Ok(out)
}

/// `spec` with `line` added as the last line of card `id`'s body (after a
/// blank line), e.g. `Rejected: 2026-11-24: <reason>`.
pub fn append_card_line(spec: &str, id: &str, line: &str) -> Result<String, EditError> {
    let line = line.trim();
    if line.is_empty() || line.contains('\n') {
        return Err(EditError::Invalid(
            "a card line is one non-empty line".to_string(),
        ));
    }
    let lines: Vec<&str> = spec.split_inclusive('\n').collect();
    let (start, end) = card_span(&lines, id).ok_or_else(|| EditError::NoCard(id.to_string()))?;
    // The body's last non-blank line.
    let last = (start..end).rev().find(|&i| !lines[i].trim().is_empty()).unwrap_or(start);
    let mut out: String = lines[..=last].concat();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push('\n');
    out.push_str(line);
    out.push('\n');
    let rest = lines[last + 1..].concat();
    if !rest.is_empty() && !rest.starts_with('\n') {
        out.push('\n');
    }
    out.push_str(&rest);
    Ok(out)
}

/// `spec` with card `id`'s title and/or text replaced. The text is the body
/// after the `Origin:` paragraph, which is kept, as are the heading's tags.
pub fn reword_card(
    spec: &str,
    id: &str,
    title: Option<&str>,
    text: Option<&str>,
) -> Result<String, EditError> {
    if title.is_some_and(|t| t.trim().is_empty()) || text.is_some_and(|t| t.trim().is_empty()) {
        return Err(EditError::Invalid(
            "the title and the text cannot be empty".to_string(),
        ));
    }
    let lines: Vec<&str> = spec.split_inclusive('\n').collect();
    let (start, end) = card_span(&lines, id).ok_or_else(|| EditError::NoCard(id.to_string()))?;
    let mut heading = lines[start].trim_end_matches('\n').to_string();
    if let Some(title) = title {
        let tags: Vec<String> = REPLACED_TAGS
            .iter()
            .filter_map(|opener| {
                let start = heading.find(opener)?;
                let len = heading[start..].find(']')?;
                Some(heading[start..start + len + 1].to_string())
            })
            .collect();
        heading = format!("### {id}: {}", title.trim());
        for tag in tags {
            heading.push(' ');
            heading.push_str(&tag);
        }
    }
    let body = &lines[start + 1..end];
    // The Origin: paragraph: the first paragraph, when it starts with Origin:.
    let first = body.iter().position(|l| !l.trim().is_empty()).unwrap_or(body.len());
    let keep = if body.get(first).is_some_and(|l| l.trim_start().starts_with("Origin:")) {
        body[first..]
            .iter()
            .position(|l| l.trim().is_empty())
            .map_or(body.len(), |i| first + i)
    } else {
        0
    };
    let mut out: String = lines[..start].concat();
    out.push_str(&heading);
    out.push('\n');
    match text {
        Some(text) => {
            let origin = body[..keep].concat();
            if !origin.trim().is_empty() {
                out.push('\n');
                out.push_str(origin.trim_start_matches('\n'));
            }
            out.push('\n');
            out.push_str(text.trim());
            out.push('\n');
            if end < lines.len() {
                out.push('\n');
            }
        }
        None => out.push_str(&body.concat()),
    }
    out.push_str(&lines[end..].concat());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::{Approver, Provenance, StatusTag};

    const SPEC: &str = "# S\n\n### A-AREQ1: one [status:proposed]\n\nOrigin: operator, 2026-11-24, conversation conv_1\n\"say one\"\n\nOne.\n\n### B-AREQ1: other\n\nOther.\n\n## Section\n\nprose\n";

    fn operator() -> Person {
        Person {
            person: "zahary".into(),
            role: Some("founder".into()),
        }
    }

    #[test]
    fn a_new_card_goes_after_the_last_of_its_namespace_and_reads_back() {
        let card = NewCard {
            id: "A-AREQ2".into(),
            title: "two".into(),
            status: CardStatus::Proposed,
            origin: "operator, 2026-11-24, conversation conv_2".into(),
            words: Some("\"say two\"".into()),
            text: "Two.".into(),
        };
        let out = insert_card(SPEC, &card).unwrap();
        assert!(out.contains("One.\n\n### A-AREQ2: two [status:proposed]\n\nOrigin: operator, 2026-11-24, conversation conv_2\n\"say two\"\n\nTwo.\n\n### B-AREQ1"), "{out}");
        let read = parse_cards(&out).into_iter().find(|c| c.id == "A-AREQ2").unwrap();
        assert_eq!(read.tag, Some(StatusTag::Proposed));
        assert_eq!(read.marks.conversation.as_deref(), Some("conv_2"));
        assert_eq!(read.body, "Two.");
        // Its id taken: refused.
        assert_eq!(
            insert_card(&out, &card),
            Err(EditError::Exists("A-AREQ2".into()))
        );
        // No card of the namespace yet: at the end.
        let c = NewCard {
            id: "C-AREQ1".into(),
            ..card
        };
        assert!(insert_card(SPEC, &c).unwrap().ends_with("prose\n\n### C-AREQ1: two [status:proposed]\n\nOrigin: operator, 2026-11-24, conversation conv_2\n\"say two\"\n\nTwo.\n"));
    }

    #[test]
    fn a_policy_approved_card_reads_back_as_agent_added() {
        let card = NewCard {
            id: "A-AREQ2".into(),
            title: "two".into(),
            status: CardStatus::ApprovedByPolicy("judgement".into()),
            origin: "operator, 2026-11-24".into(),
            words: None,
            text: "Two.".into(),
        };
        let out = insert_card(SPEC, &card).unwrap();
        let read = parse_cards(&out).into_iter().find(|c| c.id == "A-AREQ2").unwrap();
        assert_eq!(read.tag, Some(StatusTag::Approved));
        assert_eq!(read.marks.provenance, Some(Provenance::Agent));
        assert_eq!(
            read.marks.approved_by,
            Some(Approver::Policy("judgement".into()))
        );
        assert_eq!(read.title, "two");
    }

    #[test]
    fn approve_flips_the_marker_in_place_and_keeps_title_and_body() {
        let out = retag_card(SPEC, "A-AREQ1", &CardStatus::ApprovedByOperator(operator())).unwrap();
        assert!(out.contains("### A-AREQ1: one [status:approved] [origin:developer] [approved-by:zahary/founder]\n\nOrigin: operator"), "{out}");
        assert_eq!(out.lines().count(), SPEC.lines().count(), "nothing moves");
        let read = &parse_cards(&out)[0];
        assert_eq!(read.tag, Some(StatusTag::Approved));
        assert_eq!(read.marks.provenance, Some(Provenance::Developer));
        assert_eq!(read.body, "One.");
        // Confirming an agent-added card replaces its policy marks.
        let agent = "### A-AREQ1: one `[status:approved by policy:judgement]` [origin:agent] [approved-by:policy:judgement]\n\nOne.\n";
        let confirmed = retag_card(
            agent,
            "A-AREQ1",
            &CardStatus::ApprovedByOperator(operator()),
        )
        .unwrap();
        assert_eq!(
            confirmed,
            "### A-AREQ1: one [status:approved] [origin:developer] [approved-by:zahary/founder]\n\nOne.\n"
        );
        assert_eq!(
            retag_card(SPEC, "Z-AREQ9", &CardStatus::Rejected),
            Err(EditError::NoCard("Z-AREQ9".into()))
        );
    }

    #[test]
    fn reject_tags_the_card_and_adds_its_reason_line() {
        let tagged = retag_card(SPEC, "A-AREQ1", &CardStatus::Rejected).unwrap();
        let out = append_card_line(&tagged, "A-AREQ1", "Rejected: 2026-11-24: not now").unwrap();
        assert!(out.contains("### A-AREQ1: one [status:rejected]\n\nOrigin: operator, 2026-11-24, conversation conv_1\n\"say one\"\n\nOne.\n\nRejected: 2026-11-24: not now\n\n### B-AREQ1"), "{out}");
        // On the last card of a file, too.
        let last = append_card_line(
            "### X-AREQ1: x\n\nText.\n",
            "X-AREQ1",
            "Withdrawn: 2026-11-24: duplicate",
        )
        .unwrap();
        assert_eq!(
            last,
            "### X-AREQ1: x\n\nText.\n\nWithdrawn: 2026-11-24: duplicate\n"
        );
        assert!(append_card_line(SPEC, "A-AREQ1", "two\nlines").is_err());
    }

    #[test]
    fn reword_replaces_the_text_and_keeps_origin_and_tags() {
        let out = reword_card(SPEC, "A-AREQ1", Some("one, better"), Some("One, better.")).unwrap();
        assert!(out.contains("### A-AREQ1: one, better [status:proposed]\n\nOrigin: operator, 2026-11-24, conversation conv_1\n\"say one\"\n\nOne, better.\n\n### B-AREQ1"), "{out}");
        // Text only, on a card with no Origin: paragraph.
        let out = reword_card(SPEC, "B-AREQ1", None, Some("Other, better.")).unwrap();
        assert!(
            out.contains("### B-AREQ1: other\n\nOther, better.\n\n## Section"),
            "{out}"
        );
        // Title only keeps the body exactly.
        let out = reword_card(SPEC, "B-AREQ1", Some("renamed"), None).unwrap();
        assert!(
            out.contains("### B-AREQ1: renamed\n\nOther.\n\n## Section"),
            "{out}"
        );
        assert!(reword_card(SPEC, "A-AREQ1", None, Some("  ")).is_err());
    }

    #[test]
    fn headings_in_code_fences_are_not_cards_to_edit() {
        let spec = "```text\n### A-AREQ1: in a fence\n```\n\n### A-AREQ1: real [status:proposed]\n\nReal.\n";
        let out = retag_card(spec, "A-AREQ1", &CardStatus::Withdrawn).unwrap();
        assert!(out.starts_with("```text\n### A-AREQ1: in a fence\n```"));
        assert!(out.contains("### A-AREQ1: real [status:withdrawn]\n"));
    }

    #[test]
    fn cross_form_card_edits_match_namespace_and_number_without_collision() {
        // SPEC defines `### A-AREQ1:` and `### B-AREQ1:`; addressing by `A-REQ1` finds `A-AREQ1`
        // and rewrites its heading to `### A-REQ1:` without touching `### B-AREQ1:`.
        let out = reword_card(
            SPEC,
            "A-REQ1",
            Some("cross-form title"),
            Some("Cross-form body."),
        )
        .unwrap();
        assert!(
            out.contains("### A-REQ1: cross-form title [status:proposed]"),
            "{out}"
        );
        assert!(!out.contains("### A-AREQ1:"), "{out}");
        assert!(out.contains("Cross-form body."), "{out}");
        assert!(out.contains("### B-AREQ1:"), "sibling card untouched");

        // Addressing a `### P-REQ7:` card by legacy `P-AREQ7` also matches.
        let req_spec = "### P-REQ7: seven [status:proposed]\n\nSeven.\n";
        let tagged = retag_card(req_spec, "P-AREQ7", &CardStatus::Withdrawn).unwrap();
        assert!(
            tagged.contains("### P-REQ7: seven [status:withdrawn]"),
            "{tagged}"
        );

        // Negative controls: different number or different namespace must not match.
        assert_eq!(
            retag_card(SPEC, "A-REQ99", &CardStatus::Rejected),
            Err(EditError::NoCard("A-REQ99".into()))
        );
        assert_eq!(
            retag_card(SPEC, "Z-REQ1", &CardStatus::Rejected),
            Err(EditError::NoCard("Z-REQ1".into()))
        );
    }
}
