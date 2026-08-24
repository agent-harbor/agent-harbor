// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Two parsers, one format: hold them to the same answer.
//!
//! `.milestones.org` is read by two implementations — the Rust one in
//! `crates/ah-cli/src/milestone.rs`, which backs `ah milestone` and `ah
//! implement`'s selection, and the TypeScript one in
//! `js-libs/milestones-file`, which backs every loop driver. Nothing held them
//! to the same answer, and by M28 they had drifted in both directions on files
//! that ship in this repository:
//!
//!   * fourteen campaign plans — every one whose milestones are named `CM0`,
//!     `SW1`, `E.1`, `AG0`, `CFG1`, `CU0`, `F.1`, `EX0`, `IP-M0`, `A.1`, `OT1`,
//!     `X0`, `S.1` or `FM1` — were a full plan to TypeScript and EMPTY to Rust,
//!     which required a literal `M` followed by a digit;
//!   * nineteen were a full plan to Rust and a hard `Maximum call stack size
//!     exceeded` to TypeScript, whose org dependency recursed once per token.
//!
//! Both are fixed. This test is what stops either from coming back: it parses
//! every `.milestones.org` under `specs/Public/` with BOTH implementations and
//! requires the same milestones, in the same order, with the same ids and the
//! same statuses.
//!
//! What it deliberately does NOT compare is titles. The TypeScript parser reads
//! the headline through the org AST, which strips inline emphasis, so a heading
//! written `** M28: =ah implement= can read a real plan file` reaches it without
//! the `=` markers that Rust's raw title keeps. That is a rendering difference
//! with no consequence for which milestone runs; ids and statuses are what
//! selection and the completion gate act on.
//!
//! See `specs/Public/ah-workflow-commands.milestones.org` → M28.

#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/ah-cli has a workspace root two levels up")
        .to_path_buf()
}

fn campaign_plans(root: &Path) -> Vec<PathBuf> {
    let mut plans: Vec<PathBuf> = std::fs::read_dir(root.join("specs/Public"))
        .expect("specs/Public exists")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".milestones.org"))
        })
        .collect();
    plans.sort();
    plans
}

/// The TypeScript parser's view of every plan, as `{file: [["id","status"],…]}`.
///
/// Run in ONE node process rather than one per file: the point of the exercise
/// is that these files are large, and paying node's startup eighty-four times
/// would make the test slow enough that someone would be tempted to delete it.
fn typescript_milestones(root: &Path) -> serde_json::Value {
    let parser = root.join("js-libs/milestones-file/dist/index.js");
    assert!(
        parser.exists(),
        "the TypeScript parser is not built at {}.\n\
         Build it with `just build-loop-driver` (or `cd js-libs/milestones-file && npx tsc`).\n\
         This test compares the two parsers, so a missing one is a failure, not a skip.",
        parser.display()
    );

    let script_dir = tempfile::tempdir().expect("create a temp dir for the driver script");
    let script = script_dir.path().join("dump-milestones.mjs");
    std::fs::write(
        &script,
        r#"
import * as fs from 'node:fs';
import * as path from 'node:path';
import { pathToFileURL } from 'node:url';

const [parserPath, specsDir] = process.argv.slice(2);
const { parseStatusFile } = await import(pathToFileURL(parserPath).href);

const out = {};
for (const name of fs.readdirSync(specsDir).sort()) {
  if (!name.endsWith('.milestones.org')) continue;
  const content = fs.readFileSync(path.join(specsDir, name), 'utf-8');
  const plan = parseStatusFile(content, { requireProseSections: false });
  out[name] = plan.milestones.map(m => [m.id, m.status]);
}
process.stdout.write(JSON.stringify(out));
"#,
    )
    .expect("write the driver script");

    let output = Command::new("node")
        .arg(&script)
        .arg(&parser)
        .arg(root.join("specs/Public"))
        .output()
        .expect("run node; it is a prerequisite of the loop drivers this parser serves");

    assert!(
        output.status.success(),
        "the TypeScript parser failed on specs/Public:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    serde_json::from_slice(&output.stdout).expect("the driver script emits JSON")
}

/// Every `.milestones.org` in `specs/Public/` parses to the same milestones
/// under both implementations.
///
/// Before M28 this failed on thirty-three of the eighty-four files, in two
/// different directions — see the module comment.
#[test]
fn milestone_parser_conformance_specs_public() {
    let root = repo_root();
    let plans = campaign_plans(&root);
    assert!(
        plans.len() > 50,
        "expected the campaign plans under specs/Public, found {}",
        plans.len()
    );

    let typescript = typescript_milestones(&root);
    let mut disagreements = Vec::new();

    for plan in &plans {
        let name = plan.file_name().unwrap().to_string_lossy().to_string();

        let rust = match ah_cli::milestone::parse_milestones_from_file(plan) {
            Ok(milestones) => {
                milestones.iter().map(|m| (m.id.clone(), m.status.clone())).collect::<Vec<_>>()
            }
            Err(err) => {
                disagreements.push(format!("{name}: the Rust parser failed: {err}"));
                continue;
            }
        };

        let ts = typescript.get(&name).and_then(|value| value.as_array()).map(|rows| {
            rows.iter()
                .map(|row| {
                    let pair = row.as_array().expect("[id, status]");
                    (
                        pair[0].as_str().unwrap_or_default().to_string(),
                        pair[1].as_str().unwrap_or_default().to_string(),
                    )
                })
                .collect::<Vec<_>>()
        });

        let Some(ts) = ts else {
            disagreements.push(format!("{name}: the TypeScript parser produced no entry"));
            continue;
        };

        if rust != ts {
            disagreements.push(format!("{name}:\n    rust: {rust:?}\n    ts:   {ts:?}"));
        }
    }

    assert!(
        disagreements.is_empty(),
        "the Rust and TypeScript milestone parsers disagree on {} of {} plans:\n{}",
        disagreements.len(),
        plans.len(),
        disagreements.join("\n")
    );
}

/// The milestone-id rule itself, pinned against the TypeScript regex it now
/// mirrors — because the conformance sweep above can only catch shapes that
/// happen to occur in `specs/Public/` today.
#[test]
fn milestone_ids_accept_every_prefix_this_repository_uses() {
    let root = repo_root();
    let plan = root.join("specs/Public/Agent-Capability-Model.milestones.org");
    let milestones =
        ah_cli::milestone::parse_milestones_from_file(&plan).expect("parse the plan file");

    // `CM0`-style ids: a plan the Rust parser used to report as having no
    // milestones at all, while `ah implement` was happy to be pointed at it.
    assert!(
        !milestones.is_empty(),
        "Agent-Capability-Model.milestones.org has CM-prefixed milestones and must not read as empty"
    );
    assert!(
        milestones.iter().any(|m| m.id == "CM0"),
        "expected CM0 among {:?}",
        milestones.iter().map(|m| &m.id).collect::<Vec<_>>()
    );

    // A hyphen-prefixed id, from the Iterative-Planning campaign.
    let ip = root.join("specs/Public/Iterative-Planning.milestones.org");
    let ip_milestones =
        ah_cli::milestone::parse_milestones_from_file(&ip).expect("parse the plan file");
    assert!(
        ip_milestones.iter().any(|m| m.id == "IP-M0"),
        "expected IP-M0 among {:?}",
        ip_milestones.iter().map(|m| &m.id).collect::<Vec<_>>()
    );

    // And the rule still refuses ordinary prose headings, which is the whole
    // reason it demands a digit.
    let prose = "#+TITLE: T\n\n* Milestones\n\n** Deliverables\n\n** Overview: what this is\n";
    assert!(
        ah_cli::milestone::parse_milestones(prose).is_empty(),
        "prose headings must not be mistaken for milestones"
    );
}
