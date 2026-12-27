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
//! A [`Hit`] from the index names the heading path of its chunk, and answers a
//! target when the target's section is on that path: a hit in a subsection is
//! inside the section. A hit before the first heading answers no section. A
//! retriever that ranks whole documents (no heading path) answers a target on
//! its path alone.
//!
//! The corpus is what `ah search reindex` indexes ([`load_corpus`]); the
//! scanner lists a document once although the `specs/Public` link exposes it
//! a second time (SI-AREQ4).

use crate::chunking::{Markup, headings, section_text};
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
            let markup = Markup::of_path(&q.target.path);
            let Some(section) = section_text(markup, &content, &q.target.section) else {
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

/// One retrieved place in a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Path of the document relative to the repository root.
    pub path: String,
    /// Headings from the top of the document down to the hit's section;
    /// empty before the first heading. `None` for a retriever that ranks
    /// whole documents.
    pub heading_path: Option<Vec<String>>,
}

impl Hit {
    /// Whether this hit is in the place `target` names (see the module
    /// comment).
    pub fn matches(&self, target: &EvalTarget) -> bool {
        self.path == target.path
            && self.heading_path.as_ref().is_none_or(|p| p.contains(&target.section))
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
    /// `mode` ranks by vectors and `index` has no embedding provider: its
    /// queries would rank by keywords, and a report that said "hybrid" would
    /// be a keyword report (SI-AREQ1: never silently drop to keywords).
    pub fn new(index: &'a I, mode: SearchMode) -> Result<Self> {
        if mode != SearchMode::Keyword && !index.has_embedding_provider() {
            return Err(SemanticIndexError::Other(format!(
                "{mode:?} evaluation needs an embedding provider attached to the index"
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
        let report = self.index.query_with_report(query, &options).await?;
        // A query that fell back to keywords is not a measurement of the mode
        // asked for: the whole evaluation fails rather than score it.
        if let Some(reason) = report.keyword_only {
            return Err(SemanticIndexError::Other(format!(
                "{:?} evaluation of {query:?}: {reason}",
                self.mode
            )));
        }
        let mut hits: Vec<Hit> = Vec::new();
        for result in report.results {
            let hit = Hit {
                path: result.document.source_path,
                heading_path: Some(result.section.map(|s| s.heading_path).unwrap_or_default()),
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

/// The documents `ah search reindex` indexes under `root`, each once.
pub fn load_corpus(root: &Path) -> Vec<ScannedDocument> {
    scan_documents(&ScannerConfig::new(root))
}

/// A keyword-only index of the corpus under `root`, stored at `db_path`.
///
/// # Errors
///
/// The database cannot be created or written.
pub async fn index_corpus(root: &Path, db_path: &Path) -> Result<SqliteSemanticIndex> {
    index_corpus_with(root, db_path, None).await
}

/// [`index_corpus`] with `provider` attached, so every chunk gets a vector.
///
/// # Errors
///
/// The database cannot be created or written, or a chunk could not be
/// embedded (an evaluation over a partly embedded corpus would not measure
/// the model).
pub async fn index_corpus_with(
    root: &Path,
    db_path: &Path,
    provider: Option<Box<dyn crate::EmbeddingProvider>>,
) -> Result<SqliteSemanticIndex> {
    let mut index = SqliteSemanticIndex::open(db_path).await?;
    if let Some(provider) = provider {
        index = index.with_embeddings(provider);
    }
    // `update` re-indexes only what changed, so an index kept from an
    // earlier run is reused and only its missing vectors are embedded.
    for doc in load_corpus(root) {
        index.update(&doc.meta, &doc.content).await?;
    }
    // Chunks whose batch failed while indexing get a second try here; a
    // provider that still fails is an error.
    index.refresh_embeddings()?;
    if let Some(coverage) = index.vector_coverage()? {
        if coverage.is_partial() {
            return Err(SemanticIndexError::Other(format!(
                "only {} of {} chunks have vectors of {} ({} refused: {})",
                coverage.embedded,
                coverage.chunks,
                coverage.model,
                coverage.rejected,
                coverage.rejection.as_deref().unwrap_or("-")
            )));
        }
    }
    Ok(index)
}

/// Heading of the section of `specs/Semantic-Index.md` that records the
/// result of the offline default: the local model with the default fusion, in
/// hybrid mode ([`RecordedResult::from_spec`]).
pub const OFFLINE_DEFAULT_HEADING: &str = "Offline default result";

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
        let (classes, margin) = recorded_section(spec, BASELINE_HEADING)?;
        Ok(Self {
            classes,
            margin: margin.ok_or_else(|| {
                SemanticIndexError::Other("baseline in the spec: margin line not found".into())
            })?,
        })
    }

    /// Whether `report` has the counts the baseline records.
    pub fn equals_report(&self, report: &Report) -> bool {
        classes_equal(&self.classes, report)
    }

    /// Where `report`, the result of a vector or hybrid configuration, misses
    /// the SI-AREQ5 target, one line per cell; empty when it meets it.
    ///
    /// The target, as `specs/Semantic-Index.md` words it under the baseline:
    /// natural-language recall@10 at least the baseline's plus
    /// [`Baseline::margin`], and every other cell (each class at each of
    /// [`CUTOFFS`]) at least the baseline's. A class the baseline does not
    /// record, or one with a different number of queries, is a shortfall too:
    /// the two results are then not of the same evaluation set.
    pub fn shortfalls(&self, report: &Report) -> Vec<String> {
        // The margin is an absolute fraction; compare with a tolerance far
        // below one query's share, so that `10/21 + 0.25` is not missed by
        // the rounding of the sum.
        const EPSILON: f64 = 1e-9;
        let mut missed = Vec::new();
        for class in QueryClass::ALL {
            let got = report.class_recall(class);
            let Some(base) = self.classes.get(&class) else {
                missed.push(format!("{}: the baseline records no row", class.as_str()));
                continue;
            };
            if base.queries != got.queries {
                missed.push(format!(
                    "{}: {} queries, the baseline was measured on {}",
                    class.as_str(),
                    got.queries,
                    base.queries
                ));
                continue;
            }
            for cutoff in CUTOFFS {
                let (have, floor) = (got.recall(cutoff), base.recall(cutoff));
                let target = cutoff == 10 && class == QueryClass::NaturalLanguage;
                let need = if target { floor + self.margin } else { floor };
                if have + EPSILON < need {
                    let why = if target {
                        format!(
                            "below the target {need:.2} (baseline {floor:.2} + margin {:.2})",
                            self.margin
                        )
                    } else {
                        format!("below the baseline {floor:.2}")
                    };
                    missed.push(format!(
                        "{} recall@{cutoff} {have:.2} is {why}",
                        class.as_str()
                    ));
                }
            }
        }
        missed
    }
}

/// A configuration's result as recorded in `specs/Semantic-Index.md`, in the
/// table format of [`Report::to_markdown`].
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedResult {
    pub classes: BTreeMap<QueryClass, ClassRecall>,
}

impl RecordedResult {
    /// Read the first table after the heading `heading`.
    ///
    /// # Errors
    ///
    /// The heading or a class row is missing or malformed.
    pub fn from_spec(spec: &str, heading: &str) -> Result<Self> {
        Ok(Self {
            classes: recorded_section(spec, heading)?.0,
        })
    }

    /// Whether `report` has the counts recorded.
    pub fn equals_report(&self, report: &Report) -> bool {
        classes_equal(&self.classes, report)
    }
}

fn classes_equal(classes: &BTreeMap<QueryClass, ClassRecall>, report: &Report) -> bool {
    QueryClass::ALL.iter().all(|c| classes.get(c) == Some(&report.class_recall(*c)))
}

/// The class rows of the table in the section headed `heading` (up to the
/// next heading of any level), and its margin line if it has one.
fn recorded_section(
    spec: &str,
    heading: &str,
) -> Result<(BTreeMap<QueryClass, ClassRecall>, Option<f64>)> {
    let bad = |what: &str| SemanticIndexError::Other(format!("{heading:?} in the spec: {what}"));
    let all = headings(Markup::Markdown, spec);
    let at = all
        .iter()
        .position(|h| h.text == heading)
        .ok_or_else(|| bad("heading not found"))?;
    let end = all.get(at + 1).map_or(spec.len(), |h| h.start);
    let body = &spec[all[at].start..end];
    let mut classes = BTreeMap::new();
    let mut margin = None;
    for line in body.lines().skip(1) {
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
                        hits_at_10: parse_hits(at10, queries).ok_or_else(|| bad("recall@10"))?,
                    },
                );
            }
        }
    }
    if classes.len() != QueryClass::ALL.len() {
        return Err(bad("a row is missing for a query class"));
    }
    Ok((classes, margin))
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
                    heading_path: None,
                },
                Hit {
                    path: q.target.path.clone(),
                    heading_path: None,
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

    /// A report with, per class (`class, queries, at5, at10`), `at5` queries
    /// at rank 1, then `at10 - at5` at rank 6, and the rest unanswered.
    fn report_with(rows: &[(QueryClass, usize, usize, usize)]) -> Report {
        let mut outcomes = Vec::new();
        for &(class, queries, at5, at10) in rows {
            for i in 0..queries {
                let rank = if i < at5 {
                    Some(1)
                } else if i < at10 {
                    Some(6)
                } else {
                    None
                };
                outcomes.push(QueryOutcome {
                    id: format!("{}{i}", class.as_str()),
                    class,
                    rank,
                });
            }
        }
        Report { outcomes }
    }

    /// A baseline shaped like the one `specs/Semantic-Index.md` records (a
    /// hand copy of its numbers when this test was written; the tests here
    /// check the comparison, not the recorded values).
    fn recorded_baseline() -> Baseline {
        let classes = [
            (QueryClass::NaturalLanguage, 21, 8, 10),
            (QueryClass::Identifier, 16, 16, 16),
            (QueryClass::ExactPhrase, 13, 13, 13),
        ];
        Baseline {
            classes: classes
                .into_iter()
                .map(|(class, queries, hits_at_5, hits_at_10)| {
                    (
                        class,
                        ClassRecall {
                            queries,
                            hits_at_5,
                            hits_at_10,
                        },
                    )
                })
                .collect(),
            margin: 0.25,
        }
    }

    #[test]
    fn shortfalls_name_every_cell_below_the_target() {
        use QueryClass::{ExactPhrase as Ph, Identifier as Id, NaturalLanguage as Nl};
        let baseline = recorded_baseline();

        // The baseline itself meets every floor but not the margin.
        let same = report_with(&[(Nl, 21, 8, 10), (Id, 16, 16, 16), (Ph, 13, 13, 13)]);
        assert_eq!(
            baseline.shortfalls(&same),
            vec![
                "natural_language recall@10 0.48 is below the target 0.73 \
                 (baseline 0.48 + margin 0.25)"
                    .to_string()
            ]
        );

        // 16/21 = 0.76 meets 10/21 + 0.25 = 0.73; 15/21 = 0.71 does not.
        let meets = report_with(&[(Nl, 21, 8, 16), (Id, 16, 16, 16), (Ph, 13, 13, 13)]);
        assert!(
            baseline.shortfalls(&meets).is_empty(),
            "{:?}",
            baseline.shortfalls(&meets)
        );
        let short = report_with(&[(Nl, 21, 8, 15), (Id, 16, 16, 16), (Ph, 13, 13, 13)]);
        assert_eq!(baseline.shortfalls(&short).len(), 1);

        // Every other cell is held to the baseline: recall@5 too, and of the
        // natural-language class as well.
        let lost = report_with(&[(Nl, 21, 7, 21), (Id, 16, 15, 16), (Ph, 13, 12, 12)]);
        assert_eq!(
            baseline.shortfalls(&lost),
            vec![
                "natural_language recall@5 0.33 is below the baseline 0.38".to_string(),
                "identifier recall@5 0.94 is below the baseline 1.00".to_string(),
                "exact_phrase recall@5 0.92 is below the baseline 1.00".to_string(),
                "exact_phrase recall@10 0.92 is below the baseline 1.00".to_string(),
            ]
        );

        // A result of another evaluation set is not compared.
        let other = report_with(&[(Nl, 20, 20, 20), (Id, 16, 16, 16), (Ph, 13, 13, 13)]);
        assert_eq!(
            baseline.shortfalls(&other),
            vec!["natural_language: 20 queries, the baseline was measured on 21".to_string()]
        );
    }

    #[test]
    fn a_result_exactly_at_the_target_meets_it() {
        use QueryClass::{ExactPhrase as Ph, Identifier as Id, NaturalLanguage as Nl};
        // 0.1 + 0.2 is 0.30000000000000004 in binary floating point, so 3/10
        // meets the target only through the comparison's tolerance.
        let mut baseline = recorded_baseline();
        let nl = ClassRecall {
            queries: 10,
            hits_at_5: 1,
            hits_at_10: 1,
        };
        baseline.classes.insert(Nl, nl);
        baseline.margin = 0.2;
        let at = report_with(&[(Nl, 10, 1, 3), (Id, 16, 16, 16), (Ph, 13, 13, 13)]);
        assert!(
            baseline.shortfalls(&at).is_empty(),
            "{:?}",
            baseline.shortfalls(&at)
        );
        let below = report_with(&[(Nl, 10, 1, 2), (Id, 16, 16, 16), (Ph, 13, 13, 13)]);
        assert_eq!(baseline.shortfalls(&below).len(), 1);
    }

    #[test]
    fn a_class_the_baseline_does_not_record_is_a_shortfall() {
        use QueryClass::{ExactPhrase as Ph, Identifier as Id, NaturalLanguage as Nl};
        let mut baseline = recorded_baseline();
        baseline.classes.remove(&Ph);
        let report = report_with(&[(Nl, 21, 21, 21), (Id, 16, 16, 16), (Ph, 13, 13, 13)]);
        assert_eq!(
            baseline.shortfalls(&report),
            vec!["exact_phrase: the baseline records no row".to_string()]
        );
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
    fn a_hit_answers_its_section_and_the_sections_above_it() {
        let target = EvalTarget {
            path: "p.md".into(),
            section: "S".into(),
        };
        let hit = |path: &str, headings: Option<&[&str]>| Hit {
            path: path.into(),
            heading_path: headings.map(|h| h.iter().map(|s| s.to_string()).collect()),
        };
        assert!(hit("p.md", None).matches(&target), "a whole-document hit");
        assert!(hit("p.md", Some(&["Top", "S"])).matches(&target));
        assert!(
            hit("p.md", Some(&["Top", "S", "Sub"])).matches(&target),
            "a subsection of S"
        );
        assert!(!hit("p.md", Some(&["Top", "T"])).matches(&target));
        assert!(
            !hit("p.md", Some(&[])).matches(&target),
            "the text before the first heading"
        );
        assert!(!hit("q.md", None).matches(&target));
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
