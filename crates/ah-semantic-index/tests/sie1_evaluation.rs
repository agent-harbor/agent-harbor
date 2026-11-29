// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SIE1 (`milestones/2026-11-24-Semantic-Index-Embeddings.milestones.org`):
//! the retrieval evaluation and the keyword-only baseline of SI-AREQ5
//! (`specs/Semantic-Index.md`).
//!
//! Nothing here is mocked: the corpus is real files, scanned by the real
//! scanner, indexed by the real SQLite/FTS5 backend, and queried through the
//! real index. The fixture corpus is small so that the expected recall can be
//! worked out by hand; the baseline test runs the same code over this
//! repository's own specs.
//!
//! Each test writes its full output to a log file under
//! `CARGO_TARGET_TMPDIR` and prints the path and size only on failure.

use ah_semantic_index::SearchMode;
use ah_semantic_index::SemanticIndex;
use ah_semantic_index::evaluation::{
    Baseline, EvalSet, IndexRetriever, QueryClass, Report, evaluate, index_corpus,
};
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Write `text` to this test's log; the returned guard prints where it is if
/// the test panics.
struct Log {
    path: PathBuf,
}

impl Log {
    fn new(test: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}.log"));
        std::fs::write(&path, "").unwrap();
        Self { path }
    }

    fn write(&self, text: &str) {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&self.path).unwrap();
        writeln!(f, "{text}").unwrap();
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            // `Write`, not `eprintln!`: clippy.toml disallows the print macros.
            let _ = writeln!(
                std::io::stderr(),
                "log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// A repository whose `specs/` holds four documents with known answers, and
/// the `specs/Public` link back to `specs/` that this repository has.
fn fixture_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let specs = dir.path().join("specs");
    std::fs::create_dir_all(&specs).unwrap();
    let write = |name: &str, text: &str| std::fs::write(specs.join(name), text).unwrap();
    write(
        "Birds.md",
        "# Birds\n\n## Heron colony\n\nHerons nest in tall trees by the river.\n\n\
         ## Gull roost\n\nGulls roost on the harbour wall.\n",
    );
    write(
        "Tides.md",
        "# Tides\n\n## TIDE-AREQ1: Tables are published daily\n\nThe harbour office posts tables.\n\n\
         ## Spring tides\n\nSpring tides follow the new moon.\n",
    );
    write(
        "Boats.md",
        "# Boats\n\n## Mooring\n\nA boat must moor at a numbered berth.\n",
    );
    write(
        "Nets.md",
        "# Nets\n\n## Mending\n\nNets are mended with tarred twine.\n",
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(".", specs.join("Public")).unwrap();
    dir
}

/// Six queries with known outcomes over [`fixture_repo`].
///
/// - `nl-hit`: every word of the question occurs in the target, so keyword
///   search finds it.
/// - `nl-miss`: the question uses other words than the document ("birds" for
///   "herons"), which keyword search cannot bridge; this is the weakness that
///   embeddings are for.
/// - the identifier and both phrases occur verbatim.
fn fixture_set() -> EvalSet {
    EvalSet::from_json(
        r#"{ "queries": [
          { "id": "nl-hit", "class": "natural_language", "query": "herons nest in trees by the river",
            "target": { "path": "specs/Birds.md", "section": "Heron colony" } },
          { "id": "nl-miss", "class": "natural_language", "query": "where do the birds breed",
            "target": { "path": "specs/Birds.md", "section": "Heron colony" } },
          { "id": "id-1", "class": "identifier", "query": "TIDE-AREQ1",
            "target": { "path": "specs/Tides.md", "section": "TIDE-AREQ1: Tables are published daily" } },
          { "id": "ph-1", "class": "exact_phrase", "query": "tarred twine",
            "target": { "path": "specs/Nets.md", "section": "Mending" } },
          { "id": "ph-2", "class": "exact_phrase", "query": "numbered berth",
            "target": { "path": "specs/Boats.md", "section": "Mooring" } },
          { "id": "ph-3", "class": "exact_phrase", "query": "Spring tides",
            "target": { "path": "specs/Tides.md", "section": "Spring tides" } }
        ] }"#,
    )
    .unwrap()
}

async fn keyword_report(root: &Path, db: &Path, set: &EvalSet) -> (Report, usize) {
    let index = index_corpus(root, db).await.unwrap();
    let retriever = IndexRetriever::new(&index, SearchMode::Keyword).unwrap();
    let report = evaluate(set, &retriever).await.unwrap();
    (report, index.document_count().await.unwrap())
}

fn committed_set_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("eval/queries.json")
}

#[tokio::test]
async fn sie1_evaluation_reports_recall_per_query_class() {
    let log = Log::new("sie1_evaluation_reports_recall_per_query_class");
    let repo = fixture_repo();
    assert_eq!(fixture_set().problems(repo.path()), Vec::<String>::new());

    let db = repo.path().join("index.db");
    let (report, documents) = keyword_report(repo.path(), &db, &fixture_set()).await;
    log.write(&report.to_markdown());
    log.write(&format!("{:?}", report.outcomes));

    // The mirror link must not have added documents: four files, four
    // documents, whatever the scanner does with `specs/Public`.
    assert_eq!(documents, 4, "the mirror copies are not indexed");

    let nl = report.class_recall(QueryClass::NaturalLanguage);
    assert_eq!(
        (nl.queries, nl.hits_at_5, nl.hits_at_10),
        (2, 1, 1),
        "nl-miss must stay a miss"
    );
    let id = report.class_recall(QueryClass::Identifier);
    assert_eq!((id.queries, id.hits_at_5, id.hits_at_10), (1, 1, 1));
    let ph = report.class_recall(QueryClass::ExactPhrase);
    assert_eq!((ph.queries, ph.hits_at_5, ph.hits_at_10), (3, 3, 3));

    let rank = |id: &str| report.outcomes.iter().find(|o| o.id == id).unwrap().rank;
    assert_eq!(rank("nl-hit"), Some(1));
    assert_eq!(rank("nl-miss"), None);

    // Negative control: the same search results score as a miss when the
    // target is another document, so a hit is a hit on the target and not on
    // anything the search returned.
    let mut retargeted = fixture_set();
    let q = retargeted.queries.iter_mut().find(|q| q.id == "nl-hit").unwrap();
    q.target.path = "specs/Nets.md".into();
    q.target.section = "Mending".into();
    let (report, _) = keyword_report(repo.path(), &db, &retargeted).await;
    let rank = |id: &str| report.outcomes.iter().find(|o| o.id == id).unwrap().rank;
    assert_eq!(
        rank("nl-hit"),
        None,
        "a hit elsewhere is not a hit on the target"
    );
    assert_eq!(rank("ph-1"), Some(1), "the other queries are unaffected");
}

#[tokio::test]
async fn sie1_the_committed_set_is_sound_against_the_specs() {
    let set = EvalSet::load(&committed_set_path()).unwrap();
    let problems = set.problems(&repo_root());
    assert!(
        problems.is_empty(),
        "stale evaluation set:\n{}",
        problems.join("\n")
    );
    for class in QueryClass::ALL {
        let n = set.queries.iter().filter(|q| q.class == class).count();
        assert!(
            n >= 10,
            "{class:?} has only {n} queries; recall on fewer is noise"
        );
    }
}

#[tokio::test]
async fn sie1_keyword_baseline_is_recorded() {
    let log = Log::new("sie1_keyword_baseline_is_recorded");
    let root = repo_root();
    let spec = std::fs::read_to_string(root.join("specs/Semantic-Index.md")).unwrap();
    let baseline = Baseline::from_spec(&spec).unwrap();
    let set = EvalSet::load(&committed_set_path()).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let (report, documents) = keyword_report(&root, &dir.path().join("index.db"), &set).await;
    log.write(&format!("{documents} documents\n{}", report.to_markdown()));
    assert!(
        documents > 100,
        "the corpus is the repository's specs; found {documents}"
    );

    assert!(
        baseline.equals_report(&report),
        "specs/Semantic-Index.md records a different keyword-only baseline than a fresh run.\n\
         Re-record it (`cargo run -p ah-semantic-index --example evaluate`) when a spec change \
         moved a rank.\nfresh run:\n{}",
        report.to_markdown()
    );
    assert!(
        baseline.margin > 0.0,
        "the margin natural-language queries must exceed is recorded"
    );
}
