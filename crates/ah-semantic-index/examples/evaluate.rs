// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Run one search configuration against the committed evaluation set and
//! print recall@5 and recall@10 per query class (SI-AREQ5,
//! `specs/Semantic-Index.md`).
//!
//! ```text
//! cargo run -p ah-semantic-index --example evaluate -- [--root <repo>] [--set <queries.json>] \
//!     [--mode keyword] [--misses]
//! ```
//!
//! The output table is what the spec records as the keyword-only baseline;
//! run this after a spec change that moved a rank and paste the new table.
//! Only `keyword` can be evaluated until SIE3 attaches an embedding provider.

use ah_semantic_index::SearchMode;
use ah_semantic_index::evaluation::{EvalSet, IndexRetriever, evaluate, index_corpus};
use std::io::Write as _;
use std::path::PathBuf;

fn usage() -> ! {
    // Output goes through `Write`, not the print macros, which clippy.toml disallows.
    let _ = writeln!(
        std::io::stderr(),
        "usage: evaluate [--root <repo>] [--set <queries.json>] [--mode keyword] [--misses] [--ranks]"
    );
    std::process::exit(2);
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut root = PathBuf::from(".");
    let mut set_path: Option<PathBuf> = None;
    let mut mode = SearchMode::Keyword;
    let mut show_misses = false;
    let mut show_ranks = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => root = args.next().map(PathBuf::from).unwrap_or_else(|| usage()),
            "--set" => set_path = Some(args.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--mode" => {
                mode = match args.next().as_deref() {
                    Some("keyword") => SearchMode::Keyword,
                    Some("semantic") => SearchMode::Semantic,
                    Some("hybrid") => SearchMode::Hybrid,
                    _ => usage(),
                }
            }
            "--misses" => show_misses = true,
            "--ranks" => show_ranks = true,
            _ => usage(),
        }
    }
    let set_path =
        set_path.unwrap_or_else(|| root.join("crates/ah-semantic-index/eval/queries.json"));

    let set = EvalSet::load(&set_path)?;
    let problems = set.problems(&root);
    if !problems.is_empty() {
        return Err(format!("the evaluation set is stale:\n{}", problems.join("\n")).into());
    }

    let dir = tempfile::tempdir()?;
    let index = index_corpus(&root, &dir.path().join("index.db")).await?;
    let report = evaluate(&set, &IndexRetriever::new(&index, mode)?).await?;

    let mut out = std::io::stdout().lock();
    writeln!(out, "{} queries, mode {mode:?}\n", set.queries.len())?;
    write!(out, "{}", report.to_markdown())?;
    if show_misses {
        writeln!(out, "\nNot found within the top 10:")?;
        for o in report.outcomes.iter().filter(|o| o.rank.is_none()) {
            writeln!(out, "  {} ({})", o.id, o.class.as_str())?;
        }
    }
    if show_ranks {
        // Each query's rank and where its target is, to see which queries a
        // change moved (`-` is not within the top 10).
        writeln!(out, "\nRanks:")?;
        for (o, q) in report.outcomes.iter().zip(&set.queries) {
            let rank = o.rank.map_or_else(|| "-".to_string(), |r| r.to_string());
            writeln!(
                out,
                "  {:>2} {} {}#{}",
                rank, o.id, q.target.path, q.target.section
            )?;
        }
    }
    Ok(())
}
