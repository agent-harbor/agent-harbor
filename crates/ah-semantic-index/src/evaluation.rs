// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Retrieval evaluation against our own specs (SI-AREQ5 of
//! `specs/Semantic-Index.md`).
//!
//! An [`EvalSet`] is a committed list of queries, each with the section of a
//! document that answers it, in one of three [`QueryClass`]es. [`evaluate`]
//! runs a [`Retriever`] (one search configuration) against the set and reports
//! recall@5 and recall@10 per class ([`Report`]). The keyword-only report is
//! the baseline the spec records ([`Baseline`]); a vector or hybrid
//! configuration must not fall below it on any class.
//!
//! Scoring is by document until the index returns chunks (SIE2): a [`Hit`]
//! without a section matches a target on its path alone, and a hit that names a
//! section must also name the target's. That keeps the evaluation set, which
//! already records sections, valid unchanged when chunking lands.
//!
//! The corpus is what `ah search reindex` indexes ([`load_corpus`]) minus the
//! `specs/Public/` mirror, which exposes every spec a second time (SI-AREQ4;
//! SIE2 makes the scanner itself list a document once). Without that
//! exclusion, mirror copies would fill the top results and the report would
//! measure that defect instead of the ranking.

use crate::scanner::{ScannedDocument, ScannerConfig, scan_documents};
use crate::{Result, SearchMode, SemanticIndex, SemanticIndexError, SqliteSemanticIndex};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

/// The cut-offs of the report, ascending. The last is how deep a retriever is
/// asked to search.
pub const CUTOFFS: [usize; 2] = [5, 10];

/// Heading of the section of `specs/Semantic-Index.md` that records the
/// keyword-only baseline ([`Baseline::from_spec`]).
pub const BASELINE_HEADING: &str = "Keyword-only baseline";

/// Prefix of the line that records the margin ([`Baseline::from_spec`]).
const MARGIN_PREFIX: &str = "Margin (natural_language, recall@10):";

/// What a query looks like; recall is reported per class because the classes
/// fail differently (keyword search is strong on identifiers and weak on
/// questions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryClass {
    /// A question or description in the asker's own words.
    NaturalLanguage,
    /// An identifier such as `FM-AREQ22`; the target section defines it.
    Identifier,
    /// A phrase quoted from the target section.
    ExactPhrase,
}

impl QueryClass {
    /// Every class, in report order.
    pub const ALL: [QueryClass; 3] = [
        QueryClass::NaturalLanguage,
        QueryClass::Identifier,
        QueryClass::ExactPhrase,
    ];

    /// The name used in the evaluation set and in the report.
    pub fn as_str(self) -> &'static str {
        match self {
            QueryClass::NaturalLanguage => "natural_language",
            QueryClass::Identifier => "identifier",
            QueryClass::ExactPhrase => "exact_phrase",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == name)
    }
}

/// The part of a document that answers a query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalTarget {
    /// Path of the document relative to the repository root.
    pub path: String,
    /// Text of the heading of the section (without the `#` marks).
    pub section: String,
}

/// One query of the evaluation set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalQuery {
    /// Unique, stable name (appears in reports).
    pub id: String,
    pub class: QueryClass,
    /// The query text exactly as it is given to the search.
    pub query: String,
    pub target: EvalTarget,
}

/// The committed evaluation set (`eval/queries.json` of this crate).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalSet {
    pub queries: Vec<EvalQuery>,
}

impl EvalSet {
    /// Parse an evaluation set from its JSON text.
    ///
    /// # Errors
    ///
    /// The text is not a valid evaluation set.
    pub fn from_json(text: &str) -> Result<Self> {
        Ok(serde_json::from_str(text)?)
    }

    /// Read the evaluation set at `path`.
    ///
    /// # Errors
    ///
    /// The file cannot be read or is not a valid evaluation set.
    pub fn load(path: &Path) -> Result<Self> {
        Self::from_json(&std::fs::read_to_string(path)?)
    }

    /// Everything wrong with the set measured against the documents under
    /// `root`; empty when it is sound. A set that names a section that no
    /// longer exists scores every configuration as missing it, so it is
    /// checked rather than trusted:
    ///
    /// - ids are unique and queries are not blank;
    /// - the target document exists and has the target heading;
    /// - an `identifier` query's section contains the identifier, and an
    ///   `exact_phrase` query's section contains the phrase.
    pub fn problems(&self, root: &Path) -> Vec<String> {
        let mut problems = Vec::new();
        let mut seen = BTreeSet::new();
        for q in &self.queries {
            if !seen.insert(q.id.as_str()) {
                problems.push(format!("{}: the id is used twice", q.id));
            }
            if q.query.trim().is_empty() {
                problems.push(format!("{}: the query is blank", q.id));
            }
            let content = match std::fs::read_to_string(root.join(&q.target.path)) {
                Ok(content) => content,
                Err(e) => {
                    problems.push(format!("{}: cannot read {}: {e}", q.id, q.target.path));
                    continue;
                }
            };
            let Some(section) = section_text(&content, &q.target.section) else {
                problems.push(format!(
                    "{}: {} has no heading {:?}",
                    q.id, q.target.path, q.target.section
                ));
                continue;
            };
            let section = section.to_lowercase();
            match q.class {
                QueryClass::Identifier | QueryClass::ExactPhrase
                    if !section.contains(&q.query.trim().to_lowercase()) =>
                {
                    problems.push(format!(
                        "{}: the section {:?} of {} does not contain {:?}",
                        q.id, q.target.section, q.target.path, q.query
                    ));
                }
                _ => {}
            }
        }
        problems
    }
}

/// The text of the section of a Markdown document whose heading is `heading`,
/// from the heading line up to the next heading of the same or a higher level
/// (so subsections belong to their section). `#` lines inside code fences are
/// not headings. `None` when the document has no such heading.
pub fn section_text<'a>(markdown: &'a str, heading: &str) -> Option<&'a str> {
    let mut in_fence = false;
    let mut start: Option<(usize, usize)> = None; // (byte offset, level)
    let mut offset = 0;
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
        } else if !in_fence {
            if let Some((level, text)) = heading_of(line) {
                match start {
                    Some((from, started_level)) if level <= started_level => {
                        return Some(&markdown[from..offset]);
                    }
                    None if text == heading => start = Some((offset, level)),
                    _ => {}
                }
            }
        }
        offset += line.len();
    }
    start.map(|(from, _)| &markdown[from..])
}

/// `(level, text)` of an ATX heading line (`## Text`), else `None`.
fn heading_of(line: &str) -> Option<(usize, &str)> {
    let line = line.trim_end();
    let level = line.bytes().take_while(|b| *b == b'#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let text = line[level..].strip_prefix(' ')?;
    Some((level, text.trim()))
}

/// One retrieved place in a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Path of the document relative to the repository root.
    pub path: String,
    /// Heading text of the section, once the index returns chunks (SIE2).
    pub section: Option<String>,
}

impl Hit {
    /// Whether this hit is the place `target` names (see the module comment
    /// for how a missing section is treated).
    pub fn matches(&self, target: &EvalTarget) -> bool {
        self.path == target.path && self.section.as_deref().is_none_or(|s| s == target.section)
    }
}

/// One search configuration under evaluation.
#[allow(async_fn_in_trait)]
pub trait Retriever {
    /// The best `depth` hits for `query`, best first, each place once.
    async fn retrieve(&self, query: &str, depth: usize) -> Result<Vec<Hit>>;
}

/// A [`SemanticIndex`] queried in one [`SearchMode`] with the options `ah
/// search` uses by default.
pub struct IndexRetriever<'a, I: SemanticIndex> {
    index: &'a I,
    mode: SearchMode,
}

impl<'a, I: SemanticIndex> IndexRetriever<'a, I> {
    /// Query `index` in `mode`.
    ///
    /// # Errors
    ///
    /// `mode` is not [`SearchMode::Keyword`]: the index has no embedding
    /// provider attached outside tests until SIE3, so its other modes fall
    /// back to keyword search, and a report that said "hybrid" would be a
    /// keyword report (SI-AREQ1: never silently drop to keywords).
    pub fn new(index: &'a I, mode: SearchMode) -> Result<Self> {
        if mode != SearchMode::Keyword {
            return Err(SemanticIndexError::Other(format!(
                "{mode:?} evaluation needs an embedding provider attached to the index (SIE3); \
                 only keyword mode can be evaluated"
            )));
        }
        Ok(Self { index, mode })
    }
}

impl<I: SemanticIndex> Retriever for IndexRetriever<'_, I> {
    async fn retrieve(&self, query: &str, depth: usize) -> Result<Vec<Hit>> {
        let options = crate::QueryOptions {
            limit: Some(depth),
            mode: self.mode,
            ..Default::default()
        };
        let mut hits: Vec<Hit> = Vec::new();
        for result in self.index.query(query, &options).await? {
            let hit = Hit {
                path: result.document.source_path,
                section: None,
            };
            if !hits.contains(&hit) {
                hits.push(hit);
            }
        }
        Ok(hits)
    }
}

/// How one query fared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryOutcome {
    pub id: String,
    pub class: QueryClass,
    /// 1-based rank of the first hit on the target within the searched depth.
    pub rank: Option<usize>,
}

/// Queries answered within the cut-offs, for one class.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassRecall {
    pub queries: usize,
    pub hits_at_5: usize,
    pub hits_at_10: usize,
}

impl ClassRecall {
    /// Recall at `cutoff` (one of [`CUTOFFS`]) as a fraction, `0.0` for a
    /// class with no queries.
    pub fn recall(&self, cutoff: usize) -> f64 {
        let hits = if cutoff == 5 {
            self.hits_at_5
        } else {
            self.hits_at_10
        };
        if self.queries == 0 {
            0.0
        } else {
            hits as f64 / self.queries as f64
        }
    }
}

/// The result of evaluating one configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub outcomes: Vec<QueryOutcome>,
}

impl Report {
    /// Recall of one class.
    pub fn class_recall(&self, class: QueryClass) -> ClassRecall {
        let mut recall = ClassRecall::default();
        for o in self.outcomes.iter().filter(|o| o.class == class) {
            recall.queries += 1;
            recall.hits_at_5 += usize::from(o.rank.is_some_and(|r| r <= 5));
            recall.hits_at_10 += usize::from(o.rank.is_some_and(|r| r <= 10));
        }
        recall
    }

    /// The report as the Markdown table the spec records ([`Baseline`]).
    pub fn to_markdown(&self) -> String {
        let mut out =
            String::from("| Query class | Queries | Recall@5 | Recall@10 |\n|---|---|---|---|\n");
        for class in QueryClass::ALL {
            let r = self.class_recall(class);
            let _ = writeln!(
                out,
                "| {} | {} | {}/{} ({:.2}) | {}/{} ({:.2}) |",
                class.as_str(),
                r.queries,
                r.hits_at_5,
                r.queries,
                r.recall(5),
                r.hits_at_10,
                r.queries,
                r.recall(10),
            );
        }
        out
    }
}

/// Run every query of `set` through `retriever`.
///
/// # Errors
///
/// The retriever fails on a query.
pub async fn evaluate<R: Retriever>(set: &EvalSet, retriever: &R) -> Result<Report> {
    let depth = CUTOFFS[CUTOFFS.len() - 1];
    let mut outcomes = Vec::with_capacity(set.queries.len());
    for q in &set.queries {
        let hits = retriever.retrieve(&q.query, depth).await?;
        let rank = hits.iter().take(depth).position(|h| h.matches(&q.target)).map(|i| i + 1);
        outcomes.push(QueryOutcome {
            id: q.id.clone(),
            class: q.class,
            rank,
        });
    }
    Ok(Report { outcomes })
}

/// Whether a document of the corpus is a second copy of another one, reached
/// through the `specs/Public` link that points back at `specs/`.
pub fn is_mirror_copy(path: &str) -> bool {
    path.replace('\\', "/").starts_with("specs/Public/")
}

/// The documents `ah search reindex` indexes under `root`, each once.
pub fn load_corpus(root: &Path) -> Vec<ScannedDocument> {
    scan_documents(&ScannerConfig::new(root))
        .into_iter()
        .filter(|d| !is_mirror_copy(&d.meta.source_path))
        .collect()
}

/// A keyword-only index of the corpus under `root`, stored at `db_path`.
///
/// # Errors
///
/// The database cannot be created or written.
pub async fn index_corpus(root: &Path, db_path: &Path) -> Result<SqliteSemanticIndex> {
    let index = SqliteSemanticIndex::open(db_path).await?;
    for doc in load_corpus(root) {
        index.index_document(&doc.meta, &doc.content).await?;
    }
    Ok(index)
}

/// The keyword-only baseline as recorded in `specs/Semantic-Index.md`.
#[derive(Debug, Clone, PartialEq)]
pub struct Baseline {
    pub classes: BTreeMap<QueryClass, ClassRecall>,
    /// How far natural-language recall@10 of a vector or hybrid configuration
    /// must exceed the baseline's (absolute, as a fraction).
    pub margin: f64,
}

impl Baseline {
    /// Read the baseline from the spec text: the first table after the
    /// heading [`BASELINE_HEADING`], and the line that starts with
    /// `Margin (natural_language, recall@10):`.
    ///
    /// # Errors
    ///
    /// The heading, a class row or the margin is missing or malformed.
    pub fn from_spec(spec: &str) -> Result<Self> {
        let bad = |what: &str| SemanticIndexError::Other(format!("baseline in the spec: {what}"));
        let mut lines = spec.lines();
        lines
            .by_ref()
            .find(|l| heading_of(l).is_some_and(|(_, t)| t == BASELINE_HEADING))
            .ok_or_else(|| bad("heading not found"))?;
        let mut classes = BTreeMap::new();
        let mut margin = None;
        for line in lines {
            if heading_of(line).is_some() {
                break; // the next section
            }
            if let Some(rest) = line.strip_prefix(MARGIN_PREFIX) {
                margin = Some(
                    rest.trim()
                        .trim_end_matches('.')
                        .parse::<f64>()
                        .map_err(|_| bad("margin is not a number"))?,
                );
            } else if line.starts_with('|') {
                let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
                if let Some(class) = cells.first().and_then(|c| QueryClass::parse(c)) {
                    let [_, queries, at5, at10] = cells[..] else {
                        return Err(bad("a class row needs four cells"));
                    };
                    let queries: usize = queries.parse().map_err(|_| bad("query count"))?;
                    classes.insert(
                        class,
                        ClassRecall {
                            queries,
                            hits_at_5: parse_hits(at5, queries).ok_or_else(|| bad("recall@5"))?,
                            hits_at_10: parse_hits(at10, queries)
                                .ok_or_else(|| bad("recall@10"))?,
                        },
                    );
                }
            }
        }
        if classes.len() != QueryClass::ALL.len() {
            return Err(bad("a row is missing for a query class"));
        }
        Ok(Self {
            classes,
            margin: margin.ok_or_else(|| bad("margin line not found"))?,
        })
    }

    /// Whether `report` has the counts the baseline records.
    pub fn equals_report(&self, report: &Report) -> bool {
        QueryClass::ALL
            .iter()
            .all(|c| self.classes.get(c) == Some(&report.class_recall(*c)))
    }
}

/// The hit count of a `"H/N (0.xx)"` cell, requiring `N` to be `queries`.
fn parse_hits(cell: &str, queries: usize) -> Option<usize> {
    let (hits, rest) = cell.split_once('/')?;
    let total: usize = rest.split_whitespace().next()?.parse().ok()?;
    (total == queries).then_some(())?;
    hits.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // These tests use the real section parser, the real spec-table parser and
    // (in the integration tests) a real SQLite index over real files. The two
    // `Retriever` implementations below are not mocks of a dependency: they
    // are an oracle that always answers correctly and a retriever that never
    // answers, the two ends that a scorer must tell apart (a falsifying pair
    // for `evaluate`).
    struct Oracle(EvalSet);
    impl Retriever for Oracle {
        async fn retrieve(&self, query: &str, _depth: usize) -> Result<Vec<Hit>> {
            let q = self.0.queries.iter().find(|q| q.query == query).unwrap();
            Ok(vec![
                Hit {
                    path: "other.md".into(),
                    section: None,
                },
                Hit {
                    path: q.target.path.clone(),
                    section: None,
                },
            ])
        }
    }
    struct Silent;
    impl Retriever for Silent {
        async fn retrieve(&self, _query: &str, _depth: usize) -> Result<Vec<Hit>> {
            Ok(vec![])
        }
    }

    fn set() -> EvalSet {
        let q = |id: &str, class, query: &str, path: &str| EvalQuery {
            id: id.into(),
            class,
            query: query.into(),
            target: EvalTarget {
                path: path.into(),
                section: "S".into(),
            },
        };
        EvalSet {
            queries: vec![
                q("a", QueryClass::NaturalLanguage, "how a", "a.md"),
                q("b", QueryClass::NaturalLanguage, "how b", "b.md"),
                q("c", QueryClass::Identifier, "X-AREQ1", "c.md"),
            ],
        }
    }

    #[tokio::test]
    async fn oracle_scores_full_recall_and_silence_scores_none() {
        let set = set();
        let full = evaluate(&set, &Oracle(set.clone())).await.unwrap();
        for class in [QueryClass::NaturalLanguage, QueryClass::Identifier] {
            let r = full.class_recall(class);
            assert!(r.queries > 0, "vacuity guard: {class:?} has queries");
            assert_eq!((r.hits_at_5, r.hits_at_10), (r.queries, r.queries));
        }
        assert!(full.outcomes.iter().all(|o| o.rank == Some(2)));

        let none = evaluate(&set, &Silent).await.unwrap();
        assert_eq!(none.class_recall(QueryClass::NaturalLanguage).hits_at_10, 0);
        assert_eq!(none.class_recall(QueryClass::NaturalLanguage).queries, 2);
    }

    #[test]
    fn a_hit_beyond_five_counts_for_recall_at_ten_only() {
        let report = Report {
            outcomes: vec![
                QueryOutcome {
                    id: "x".into(),
                    class: QueryClass::ExactPhrase,
                    rank: Some(5),
                },
                QueryOutcome {
                    id: "y".into(),
                    class: QueryClass::ExactPhrase,
                    rank: Some(6),
                },
                QueryOutcome {
                    id: "z".into(),
                    class: QueryClass::ExactPhrase,
                    rank: None,
                },
            ],
        };
        let r = report.class_recall(QueryClass::ExactPhrase);
        assert_eq!((r.queries, r.hits_at_5, r.hits_at_10), (3, 1, 2));
    }

    #[test]
    fn hit_matching_requires_the_section_only_when_the_hit_names_one() {
        let target = EvalTarget {
            path: "p.md".into(),
            section: "S".into(),
        };
        let hit = |path: &str, section: Option<&str>| Hit {
            path: path.into(),
            section: section.map(Into::into),
        };
        assert!(hit("p.md", None).matches(&target));
        assert!(hit("p.md", Some("S")).matches(&target));
        assert!(!hit("p.md", Some("T")).matches(&target));
        assert!(!hit("q.md", None).matches(&target));
    }

    #[test]
    fn section_text_runs_to_the_next_heading_of_the_same_or_higher_level() {
        let md = "# T\n## A\nbody a\n### A1\nsub\n```\n## not a heading\n```\n## B\nbody b\n";
        let a = section_text(md, "A").unwrap();
        assert!(a.contains("body a") && a.contains("sub") && a.contains("not a heading"));
        assert!(!a.contains("body b"));
        assert_eq!(
            section_text(md, "A1").unwrap(),
            "### A1\nsub\n```\n## not a heading\n```\n"
        );
        assert!(section_text(md, "B").unwrap().ends_with("body b\n"));
        assert!(section_text(md, "missing").is_none());
        assert!(section_text(md, "not a heading").is_none());
    }

    #[test]
    fn problems_flags_a_stale_target_and_a_phrase_outside_its_section() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("d.md"),
            "# D\n## Alpha\nfind the needle here\n## Beta\nother\n",
        )
        .unwrap();
        let target = |section: &str| EvalTarget {
            path: "d.md".into(),
            section: section.into(),
        };
        let q = |id: &str, class, query: &str, section: &str| EvalQuery {
            id: id.into(),
            class,
            query: query.into(),
            target: target(section),
        };
        let good = EvalSet {
            queries: vec![
                q("ok", QueryClass::ExactPhrase, "the needle", "Alpha"),
                q("nl", QueryClass::NaturalLanguage, "where", "Beta"),
            ],
        };
        assert_eq!(good.problems(dir.path()), Vec::<String>::new());

        let bad = EvalSet {
            queries: vec![
                q("ok", QueryClass::ExactPhrase, "the needle", "Beta"), // phrase is in Alpha
                q("ok", QueryClass::NaturalLanguage, "", "Alpha"),      // duplicate id, blank
                q("gone", QueryClass::Identifier, "X-1", "Renamed"),    // no such heading
            ],
        };
        let problems = bad.problems(dir.path()).join("\n");
        assert!(problems.contains("does not contain"), "{problems}");
        assert!(problems.contains("used twice"), "{problems}");
        assert!(problems.contains("blank"), "{problems}");
        assert!(problems.contains("no heading"), "{problems}");
    }

    #[test]
    fn mirror_copies_are_recognised_but_a_file_named_public_is_not() {
        assert!(is_mirror_copy("specs/Public/Intents.md"));
        assert!(is_mirror_copy("specs\\Public\\Public\\Intents.md"));
        assert!(!is_mirror_copy("specs/Public-Telemetry-Badges.md"));
        assert!(!is_mirror_copy("specs/Intents.md"));
    }

    #[test]
    fn the_report_table_round_trips_through_the_spec_parser() {
        let report = Report {
            outcomes: vec![
                QueryOutcome {
                    id: "a".into(),
                    class: QueryClass::NaturalLanguage,
                    rank: Some(2),
                },
                QueryOutcome {
                    id: "b".into(),
                    class: QueryClass::NaturalLanguage,
                    rank: Some(8),
                },
                QueryOutcome {
                    id: "c".into(),
                    class: QueryClass::Identifier,
                    rank: Some(1),
                },
                QueryOutcome {
                    id: "d".into(),
                    class: QueryClass::ExactPhrase,
                    rank: None,
                },
            ],
        };
        let spec = format!(
            "# Spec\n\n#### {BASELINE_HEADING}\n\nMeasured somewhere.\n\n{}\n{MARGIN_PREFIX} 0.25.\n\n## Next\n",
            report.to_markdown()
        );
        let baseline = Baseline::from_spec(&spec).unwrap();
        assert!(baseline.equals_report(&report));
        assert_eq!(baseline.margin, 0.25);

        // Falsifying: one more hit changes the report, and the parser rejects
        // a baseline with a row missing, a changed total or no margin.
        let mut better = report.clone();
        better.outcomes[3].rank = Some(1);
        assert!(!baseline.equals_report(&better));
        assert!(Baseline::from_spec(&spec.replace("| exact_phrase", "| other")).is_err());
        assert!(Baseline::from_spec(&spec.replace("1/2 (0.50)", "1/3 (0.50)")).is_err());
        assert!(Baseline::from_spec(&spec.replace(MARGIN_PREFIX, "Margin:")).is_err());
        assert!(Baseline::from_spec("# Spec\nno baseline\n").is_err());
    }

    #[tokio::test]
    async fn only_keyword_mode_can_be_evaluated_today() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let index = SqliteSemanticIndex::open(tmp.path()).await.unwrap();
        assert!(IndexRetriever::new(&index, SearchMode::Keyword).is_ok());
        let err = IndexRetriever::new(&index, SearchMode::Hybrid).err().unwrap().to_string();
        assert!(err.contains("embedding provider"), "{err}");
    }
}
