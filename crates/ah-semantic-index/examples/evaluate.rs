// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Run one search configuration against the committed evaluation set and
//! print recall@5 and recall@10 per query class (SI-AREQ5,
//! `specs/Semantic-Index.md`).
//!
//! ```text
//! cargo run -p ah-semantic-index --example evaluate -- [--root <repo>] [--set <queries.json>] \
//!     [--mode keyword|semantic|hybrid]... [--model <local model>] [--threads <n>] \
//!     [--weights <bm25>,<vector>]... [--fusion rrf|convex]... [--index-db <path>] \
//!     [--misses] [--ranks]
//! ```
//!
//! `--mode` and `--weights` may repeat: every combination is evaluated over
//! one index. `--index-db` keeps the index at that path and reuses it on the
//! next run (only chunks without a vector of the model are embedded), so a
//! sweep of fusion weights embeds the corpus once.
//!
//! The keyword table is what the spec records as the keyword-only baseline;
//! run this after a spec change that moved a rank and paste the new table.
//! `semantic` and `hybrid` embed the whole corpus with the local model
//! (`--model`, default all-MiniLM-L6-v2, downloaded once into the user cache)
//! using `--threads` ONNX Runtime threads.

use ah_semantic_index::SearchMode;
use ah_semantic_index::embedding::{
    DEFAULT_LOCAL_MODEL, EmbeddingSettings, default_model_cache_dir,
};
use ah_semantic_index::evaluation::{EvalSet, IndexRetriever, evaluate, index_corpus_with};
use ah_semantic_index::{FusionMethod, FusionWeights};
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Instant;

fn usage() -> ! {
    // Output goes through `Write`, not the print macros, which clippy.toml disallows.
    let _ = writeln!(
        std::io::stderr(),
        "usage: evaluate [--root <repo>] [--set <queries.json>] [--mode keyword|semantic|hybrid] \
         [--model <name>] [--threads <n>] [--weights <bm25>,<vector>]... [--fusion rrf|convex]... [--index-db <path>] \
         [--misses] [--ranks]"
    );
    std::process::exit(2);
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut root = PathBuf::from(".");
    let mut set_path: Option<PathBuf> = None;
    let mut modes: Vec<SearchMode> = Vec::new();
    let mut index_db: Option<PathBuf> = None;
    let mut model = DEFAULT_LOCAL_MODEL.to_string();
    let mut threads: Option<usize> = None;
    let mut all_weights: Vec<FusionWeights> = Vec::new();
    let mut methods: Vec<FusionMethod> = Vec::new();
    let mut show_misses = false;
    let mut show_ranks = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| usage());
        match arg.as_str() {
            "--root" => root = PathBuf::from(value()),
            "--set" => set_path = Some(PathBuf::from(value())),
            "--mode" => modes.push(match value().as_str() {
                "keyword" => SearchMode::Keyword,
                "semantic" => SearchMode::Semantic,
                "hybrid" => SearchMode::Hybrid,
                _ => usage(),
            }),
            "--model" => model = value(),
            "--threads" => threads = Some(value().parse().unwrap_or_else(|_| usage())),
            "--weights" => {
                let text = value();
                let (b, v) = text.split_once(',').unwrap_or_else(|| usage());
                all_weights.push(FusionWeights {
                    bm25: b.parse().unwrap_or_else(|_| usage()),
                    vector: v.parse().unwrap_or_else(|_| usage()),
                });
            }
            "--index-db" => index_db = Some(PathBuf::from(value())),
            "--fusion" => methods.push(match value().as_str() {
                "rrf" => FusionMethod::Rrf,
                "convex" => FusionMethod::Convex,
                _ => usage(),
            }),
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

    if modes.is_empty() {
        modes.push(SearchMode::Keyword);
    }
    if all_weights.is_empty() {
        all_weights.push(FusionWeights::default());
    }
    if methods.is_empty() {
        methods.push(FusionMethod::default());
    }
    let provider = if modes.iter().all(|m| *m == SearchMode::Keyword) {
        None
    } else {
        let settings = EmbeddingSettings::Local {
            model: model.clone(),
            cache_dir: default_model_cache_dir(),
            threads,
        };
        Some(settings.build()?)
    };
    let model_id = provider.as_ref().map(|p| p.model_id().to_string());
    let dir = tempfile::tempdir()?;
    let db = index_db.unwrap_or_else(|| dir.path().join("index.db"));
    let started = Instant::now();
    let mut index = index_corpus_with(&root, &db, provider).await?;
    let indexed = started.elapsed();

    let mut out = std::io::stdout().lock();
    for mode in &modes {
        // Weights change nothing outside hybrid fusion.
        let hybrid = *mode == SearchMode::Hybrid;
        let weights_of_mode: &[FusionWeights] = if hybrid {
            &all_weights
        } else {
            &all_weights[..1]
        };
        let methods_of_mode: &[FusionMethod] = if hybrid { &methods } else { &methods[..1] };
        for (method, weights) in
            methods_of_mode.iter().flat_map(|m| weights_of_mode.iter().map(move |w| (m, w)))
        {
            index = index.with_fusion_weights(*weights)?.with_fusion_method(*method);
            let report = evaluate(&set, &IndexRetriever::new(&index, *mode)?).await?;
            write!(out, "{} queries, mode {mode:?}", set.queries.len())?;
            if let Some(model_id) = &model_id {
                write!(out, ", {model_id}")?;
            }
            if *mode == SearchMode::Hybrid {
                write!(
                    out,
                    ", {method:?} weights {}/{}",
                    weights.bm25, weights.vector
                )?;
            }
            writeln!(out, " (indexed in {:.0} s)\n", indexed.as_secs_f64())?;
            write!(out, "{}", report.to_markdown())?;
            if show_misses {
                writeln!(out, "\nNot found within the top 10:")?;
                for o in report.outcomes.iter().filter(|o| o.rank.is_none()) {
                    writeln!(out, "  {} ({})", o.id, o.class.as_str())?;
                }
            }
            if show_ranks {
                // Each query's rank and where its target is, to see which
                // queries a change moved (`-` is not within the top 10).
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
            writeln!(out)?;
        }
    }
    Ok(())
}
