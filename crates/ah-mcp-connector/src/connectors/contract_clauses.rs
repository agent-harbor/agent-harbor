// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Clause diffing of a counterparty contract against a playbook (M6,
//! `specs/Department-SaaS-Connectors.md` § Legal and knowledge connector
//! handlers): the pure functions behind the `legal.clauses.diff` read tool of
//! the `docusign-pandadoc` connector, which sends nothing.
//!
//! The default playbook is the commercial-terms template that ships with
//! Agent Harbor (`ah-lib/templates/Commercial-Terms-Quote-And-SLA.md`,
//! compiled in as [`DEFAULT_PLAYBOOK`]); a call may give its own playbook
//! Markdown instead (a company's standard MSA, a DPA template).
//!
//! The comparison is structural, then textual:
//!
//! 1. [`split_clauses`] cuts each Markdown text into clauses at its clause
//!    headings ([`ClauseSplit`]).
//! 2. [`clause_diff`] pairs each playbook clause with the document clause
//!    whose heading shares the most significant words, and reports the
//!    playbook clauses the document lacks (`missing`) and the document
//!    clauses no playbook clause covers (`extra`).
//! 3. For each pair it diffs the clause bodies line by line (a longest
//!    common subsequence over whitespace-normalised lines) and renders the
//!    result as a CriticMarkup redline (<https://criticmarkup.com/spec.php>):
//!    `{--playbook line--}` and `{++document line++}`.
//!
//! It finds where a contract departs from the playbook's structure and
//! wording; it does not judge what a departure means, which is the agent's
//! and the approver's work.

use std::collections::BTreeSet;

use serde_json::{Value, json};

/// The playbook used when a call gives none.
pub const DEFAULT_PLAYBOOK: &str =
    include_str!("../../../../ah-lib/templates/Commercial-Terms-Quote-And-SLA.md");

/// The name [`DEFAULT_PLAYBOOK`] is reported under.
pub const DEFAULT_PLAYBOOK_NAME: &str = "ah-lib/templates/Commercial-Terms-Quote-And-SLA.md";

/// The least heading-word overlap for two clauses to be paired: the shared
/// significant words over the smaller heading's word count.
pub const MIN_MATCH_SCORE: f64 = 0.5;

/// The most body lines of one clause that are diffed line by line; a longer
/// pair is reported with its line counts only (`diffed: false`), keeping the
/// quadratic diff bounded.
pub const MAX_DIFF_LINES: usize = 1500;

/// Words that carry no meaning in a clause heading.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "as", "at", "by", "for", "from", "in", "into", "of", "on", "or", "the",
    "their", "to", "with", "your", "our", "its", "this", "that", "section", "article", "clause",
    "schedule", "annex", "exhibit",
];

/// One clause: its heading as written, the significant words of the heading
/// it is matched by, and its non-blank body lines, whitespace-normalised.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clause {
    /// The heading text without its `#` marks.
    pub heading: String,
    /// The heading's significant words ([`heading_words`]).
    pub words: BTreeSet<String>,
    /// The body lines.
    pub lines: Vec<String>,
}

/// A Markdown text cut into clauses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClauseSplit {
    /// The document title: a first heading that is the only one at the
    /// shallowest level, with deeper headings after it.
    pub title: Option<String>,
    /// The lines before the first clause heading (after the title).
    pub preamble: Vec<String>,
    /// The clauses, in order.
    pub clauses: Vec<Clause>,
    /// Whether the text had clause headings at all; without them the whole
    /// body is one clause with an empty heading.
    pub segmented: bool,
}

/// An ATX heading (`## Fees`): its level and text, or `None`.
/// <https://spec.commonmark.org/0.31.2/#atx-headings>
fn atx_heading(line: &str) -> Option<(usize, String)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let level = rest.len() - rest.trim_start_matches('#').len();
    if !(1..=6).contains(&level) {
        return None;
    }
    let after = &rest[level..];
    if !(after.is_empty() || after.starts_with([' ', '\t'])) {
        return None;
    }
    // A closing sequence of `#` preceded by a space is not part of the text.
    let text = after.trim();
    let text = match text.trim_end_matches('#') {
        stripped
            if stripped.len() < text.len() && (stripped.is_empty() || stripped.ends_with(' ')) =>
        {
            stripped.trim_end()
        }
        _ => text,
    };
    Some((level, text.to_string()))
}

/// Whether `line` opens or closes a fenced code block (headings inside one
/// are code, not headings).
fn is_fence(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("```") || trimmed.starts_with("~~~")
}

/// The significant words of a clause heading, used to pair clauses:
///
/// - only the part before a ` — `, ` – `, ` - ` or `:` separator, so a
///   playbook heading's gloss ("Pricing — on the buyer's cost driver")
///   does not dilute its subject, unless that part has no significant word
///   ("Section 5: Fees"), when the whole heading is used;
/// - lowercase ASCII-alphanumeric words of two or more characters, split on
///   everything else (Markdown emphasis and punctuation included);
/// - without numbering (`1.`, `4.2`, `IV.`), numbers and [`STOPWORDS`].
pub fn heading_words(heading: &str) -> BTreeSet<String> {
    let subject = [" — ", " – ", " - ", ":"]
        .iter()
        .filter_map(|separator| heading.find(separator))
        .min()
        .map_or(heading, |at| &heading[..at]);
    let words = significant_words(subject);
    if words.is_empty() {
        significant_words(heading)
    } else {
        words
    }
}

/// The words of `text` [`heading_words`] keeps.
fn significant_words(text: &str) -> BTreeSet<String> {
    let roman = |word: &str| {
        word.len() <= 4 && word.chars().all(|c| matches!(c, 'i' | 'v' | 'x' | 'l' | 'c'))
    };
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|word| word.len() >= 2)
        .filter(|word| !word.bytes().all(|b| b.is_ascii_digit()))
        .filter(|word| !roman(word))
        .filter(|word| !STOPWORDS.contains(&word.as_str()))
        .collect()
}

/// A body line with its whitespace collapsed, or `None` when blank.
fn normalise(line: &str) -> Option<String> {
    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

/// `markdown` cut into clauses. Pure.
///
/// Headings inside fenced code blocks are ignored. When the first heading
/// is the only heading at the shallowest level and other headings follow, it
/// is the title, and the
/// clause level is the shallowest level of the remaining headings;
/// otherwise the clause level is the shallowest level. A heading at the
/// clause level starts a clause; deeper headings stay in the clause body as
/// lines. Without any clause heading the whole body is one clause.
pub fn split_clauses(markdown: &str) -> ClauseSplit {
    let mut in_fence = false;
    let lines: Vec<(Option<(usize, String)>, &str)> = markdown
        .lines()
        .map(|line| {
            if is_fence(line) {
                in_fence = !in_fence;
                return (None, line);
            }
            (if in_fence { None } else { atx_heading(line) }, line)
        })
        .collect();
    let levels: Vec<usize> =
        lines.iter().filter_map(|(h, _)| h.as_ref().map(|(l, _)| *l)).collect();
    let shallowest = levels.iter().copied().min();
    let title_index = shallowest.and_then(|top| {
        let first = lines.iter().position(|(h, _)| h.is_some())?;
        let first_level = lines[first].0.as_ref()?.0;
        (first_level == top
            && levels.len() > 1
            && levels.iter().filter(|&&l| l == top).count() == 1)
            .then_some(first)
    });
    let clause_level = lines
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != title_index)
        .filter_map(|(_, (h, _))| h.as_ref().map(|(l, _)| *l))
        .min();
    let mut split = ClauseSplit {
        title: title_index.and_then(|i| lines[i].0.as_ref().map(|(_, t)| t.clone())),
        preamble: Vec::new(),
        clauses: Vec::new(),
        segmented: clause_level.is_some(),
    };
    for (index, (heading, line)) in lines.iter().enumerate() {
        if Some(index) == title_index {
            continue;
        }
        match heading {
            Some((level, text)) if Some(*level) == clause_level => split.clauses.push(Clause {
                heading: text.clone(),
                words: heading_words(text),
                lines: Vec::new(),
            }),
            _ => {
                let Some(normalised) = normalise(line) else {
                    continue;
                };
                match split.clauses.last_mut() {
                    Some(clause) => clause.lines.push(normalised),
                    None if clause_level.is_some() => split.preamble.push(normalised),
                    None => split.clauses.push(Clause {
                        heading: String::new(),
                        words: BTreeSet::new(),
                        lines: vec![normalised],
                    }),
                }
            }
        }
    }
    split
}

/// How well two headings match: the shared words over the smaller heading's
/// word count (0 when either has none).
fn match_score(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let smaller = a.len().min(b.len());
    if smaller == 0 {
        return 0.0;
    }
    a.intersection(b).count() as f64 / smaller as f64
}

/// One line of a line diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffLine {
    /// In both.
    Same(String),
    /// In the playbook only.
    Removed(String),
    /// In the document only.
    Added(String),
}

/// The line diff of `old` to `new`: a longest common subsequence, with each
/// run of removals before the additions it is replaced by. Pure.
pub fn line_diff(old: &[String], new: &[String]) -> Vec<DiffLine> {
    let (n, m) = (old.len(), new.len());
    // lcs[i][j]: the LCS length of old[i..] and new[j..].
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if old[i] == new[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::with_capacity(n.max(m));
    while i < n || j < m {
        if i < n && j < m && old[i] == new[j] {
            out.push(DiffLine::Same(old[i].clone()));
            i += 1;
            j += 1;
        } else if i < n && (j == m || lcs[i + 1][j] >= lcs[i][j + 1]) {
            out.push(DiffLine::Removed(old[i].clone()));
            i += 1;
        } else {
            out.push(DiffLine::Added(new[j].clone()));
            j += 1;
        }
    }
    out
}

/// A line diff as a CriticMarkup redline, one line per diff line.
pub fn redline(diff: &[DiffLine]) -> String {
    diff.iter()
        .map(|line| match line {
            DiffLine::Same(text) => text.clone(),
            DiffLine::Removed(text) => format!("{{--{text}--}}"),
            DiffLine::Added(text) => format!("{{++{text}++}}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The clause diff of `document` against `playbook` (both Markdown). Pure.
///
/// Pairs are chosen greedily by descending [`match_score`] (ties: earlier
/// playbook clause, then earlier document clause), each clause in at most
/// one pair, and only at a score of at least [`MIN_MATCH_SCORE`]. The result
/// has, in playbook order, one entry per playbook clause (`matched` with
/// the document clause, its score, the counts of unchanged, removed and
/// added lines, and the redline; or `missing`), then one `extra` entry per
/// unpaired document clause in document order, and a `summary`.
pub fn clause_diff(playbook: &str, document: &str) -> Value {
    let playbook = split_clauses(playbook);
    let document = split_clauses(document);
    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for (p, playbook_clause) in playbook.clauses.iter().enumerate() {
        for (d, document_clause) in document.clauses.iter().enumerate() {
            let score = match_score(&playbook_clause.words, &document_clause.words);
            if score >= MIN_MATCH_SCORE {
                pairs.push((score, p, d));
            }
        }
    }
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut paired_playbook: Vec<Option<(usize, f64)>> = vec![None; playbook.clauses.len()];
    let mut paired_document = vec![false; document.clauses.len()];
    for (score, p, d) in pairs {
        if paired_playbook[p].is_none() && !paired_document[d] {
            paired_playbook[p] = Some((d, score));
            paired_document[d] = true;
        }
    }
    let mut clauses = Vec::new();
    let (mut matched, mut missing, mut changed) = (0usize, 0usize, 0usize);
    for (p, clause) in playbook.clauses.iter().enumerate() {
        match paired_playbook[p] {
            None => {
                missing += 1;
                clauses.push(json!({
                    "status": "missing",
                    "playbook_clause": clause.heading,
                    "document_clause": null,
                }));
            }
            Some((d, score)) => {
                matched += 1;
                let other = &document.clauses[d];
                let mut entry = json!({
                    "status": "matched",
                    "playbook_clause": clause.heading,
                    "document_clause": other.heading,
                    "match_score": format!("{score:.2}"),
                    "playbook_lines": clause.lines.len(),
                    "document_lines": other.lines.len(),
                });
                if clause.lines.len() > MAX_DIFF_LINES || other.lines.len() > MAX_DIFF_LINES {
                    entry["diffed"] = Value::Bool(false);
                    changed += 1;
                } else {
                    let diff = line_diff(&clause.lines, &other.lines);
                    let count =
                        |f: fn(&DiffLine) -> bool| diff.iter().filter(|line| f(line)).count();
                    let removed = count(|line| matches!(line, DiffLine::Removed(_)));
                    let added = count(|line| matches!(line, DiffLine::Added(_)));
                    if removed + added > 0 {
                        changed += 1;
                    }
                    entry["diffed"] = Value::Bool(true);
                    entry["unchanged_lines"] =
                        json!(count(|line| matches!(line, DiffLine::Same(_))));
                    entry["removed_lines"] = json!(removed);
                    entry["added_lines"] = json!(added);
                    entry["redline"] = Value::String(redline(&diff));
                }
                clauses.push(entry);
            }
        }
    }
    let mut extra = 0usize;
    for (d, clause) in document.clauses.iter().enumerate() {
        if !paired_document[d] {
            extra += 1;
            clauses.push(json!({
                "status": "extra",
                "playbook_clause": null,
                "document_clause": clause.heading,
                "document_lines": clause.lines.len(),
            }));
        }
    }
    json!({
        "playbook_title": playbook.title,
        "document_title": document.title,
        "document_segmented": document.segmented,
        "clauses": clauses,
        "summary": {
            "playbook_clauses": playbook.clauses.len(),
            "document_clauses": document.clauses.len(),
            "matched": matched,
            "changed": changed,
            "missing": missing,
            "extra": extra,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_default_playbook_has_its_six_commercial_clauses() {
        let split = split_clauses(DEFAULT_PLAYBOOK);
        assert_eq!(
            split.title.as_deref(),
            Some("Commercial Terms — Capped Quote + SLA — Template")
        );
        let headings: Vec<&str> = split.clauses.iter().map(|c| c.heading.as_str()).collect();
        assert_eq!(headings.len(), 6, "{headings:?}");
        assert!(headings[0].starts_with("1. Pricing"), "{headings:?}");
        assert!(headings[5].starts_with("6. Pilot"), "{headings:?}");
        assert!(
            !split.preamble.is_empty(),
            "the template's introduction is preamble"
        );
        let words: Vec<Vec<String>> =
            split.clauses.iter().map(|c| c.words.iter().cloned().collect()).collect();
        assert_eq!(words[0], ["pricing"]);
        assert_eq!(words[2], ["sla"]);
        assert_eq!(words[3], ["clean", "exit"]);
        assert_eq!(words[4], ["assurance", "residency", "tenancy"]);
    }

    #[test]
    fn headings_and_fences_are_recognised_exactly() {
        assert_eq!(atx_heading("## Fees ##"), Some((2, "Fees".into())));
        assert_eq!(atx_heading("#Fees"), None);
        assert_eq!(atx_heading("    # code"), None);
        assert_eq!(atx_heading("####### seven"), None);
        assert_eq!(atx_heading("# C#"), Some((1, "C#".into())));
        let split = split_clauses(
            "# Title\n\nIntro\n\n## A\n\n```\n## not a heading\n```\n\n### Sub\n\ntext\n\n## B\n",
        );
        assert_eq!(split.title.as_deref(), Some("Title"));
        assert_eq!(split.preamble, ["Intro"]);
        assert_eq!(split.clauses.len(), 2);
        assert_eq!(
            split.clauses[0].lines,
            ["```", "## not a heading", "```", "### Sub", "text"]
        );
        let flat = split_clauses("Just   text\nmore");
        assert!(!flat.segmented);
        assert_eq!(flat.clauses[0].lines, ["Just text", "more"]);
        // Two top-level headings: no title, both are clauses.
        let two = split_clauses("# A\n# B\n");
        assert_eq!((two.title, two.clauses.len()), (None, 2));
        // A lone heading is a clause, not a title.
        let one = split_clauses("## Fees\n\nNet 30.\n");
        assert_eq!((one.title, one.clauses[0].heading.as_str()), (None, "Fees"));
    }

    #[test]
    fn heading_words_drop_numbering_glosses_and_stopwords() {
        let words = |h: &str| heading_words(h).into_iter().collect::<Vec<_>>();
        assert_eq!(
            words("4.2 Limitation of Liability"),
            ["liability", "limitation"]
        );
        assert_eq!(
            words("Article IV: Term and Termination"),
            ["term", "termination"]
        );
        assert_eq!(words("Section 5: Fees"), ["fees"]);
        assert_eq!(words("IV. Term and Termination"), ["term", "termination"]);
        assert_eq!(words("**Service Levels** - credits"), ["levels", "service"]);
    }

    #[test]
    fn the_line_diff_is_a_minimal_redline() {
        let old = lines(&["Fees are fixed.", "Net 30.", "No surcharge."]);
        let new = lines(&[
            "Fees are fixed.",
            "Net 60.",
            "No surcharge.",
            "Late fee 2%.",
        ]);
        let diff = line_diff(&old, &new);
        assert_eq!(
            redline(&diff),
            "Fees are fixed.\n{--Net 30.--}\n{++Net 60.++}\nNo surcharge.\n{++Late fee 2%.++}"
        );
        assert_eq!(line_diff(&[], &[]), []);
    }

    /// Clauses pair by heading words whatever their numbering and order;
    /// a changed body yields a redline, a playbook clause the document lacks
    /// is missing, and a document clause no playbook clause covers is extra.
    #[test]
    fn a_contract_is_diffed_clause_by_clause_against_the_playbook() {
        let playbook = "# Playbook\n\n## 1. Pricing\n\nOne flat cap.\nNo pass-through.\n\n\
                        ## 2. SLA — with teeth\n\nPenalties that sting.\n\n## 3. Clean exit\n\nFull export.\n";
        let document = "# Acme MSA\n\n## 7. Service Level Agreement (SLA)\n\nPenalties that sting.\n\n\
                        ## 2. Pricing and Fees\n\nOne flat cap.\nPass-through of third-party costs.\n\n\
                        ## 9. Governing Law\n\nDelaware.\n";
        let diff = clause_diff(playbook, document);
        assert_eq!(diff["playbook_title"], "Playbook");
        assert_eq!(diff["document_title"], "Acme MSA");
        let clauses = diff["clauses"].as_array().unwrap();
        assert_eq!(clauses.len(), 4);
        assert_eq!(clauses[0]["status"], "matched");
        assert_eq!(clauses[0]["document_clause"], "2. Pricing and Fees");
        assert_eq!(clauses[0]["match_score"], "1.00");
        assert_eq!(
            clauses[0]["redline"],
            "One flat cap.\n{--No pass-through.--}\n{++Pass-through of third-party costs.++}"
        );
        assert_eq!(
            (
                clauses[0]["removed_lines"].clone(),
                clauses[0]["added_lines"].clone()
            ),
            (json!(1), json!(1))
        );
        assert_eq!(
            clauses[1]["document_clause"],
            "7. Service Level Agreement (SLA)"
        );
        assert_eq!(clauses[1]["removed_lines"], 0);
        assert_eq!(
            clauses[2],
            json!({"status": "missing", "playbook_clause": "3. Clean exit", "document_clause": null})
        );
        assert_eq!(clauses[3]["status"], "extra");
        assert_eq!(clauses[3]["document_clause"], "9. Governing Law");
        assert_eq!(
            diff["summary"],
            json!({"playbook_clauses": 3, "document_clauses": 3, "matched": 2, "changed": 1, "missing": 1, "extra": 1})
        );
    }

    #[test]
    fn the_default_playbook_diffs_a_contract_without_a_title() {
        let diff = clause_diff(DEFAULT_PLAYBOOK, "## Fees\n\nx\n\n## Data residency\n\ny\n");
        let statuses: Vec<(&str, &str)> = diff["clauses"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["status"].as_str().unwrap(),
                    c["document_clause"].as_str().unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(statuses.iter().filter(|(s, _)| *s == "missing").count(), 5);
        assert!(
            statuses.contains(&("matched", "Data residency")),
            "{statuses:?}"
        );
        assert!(statuses.contains(&("extra", "Fees")), "{statuses:?}");
    }
}
