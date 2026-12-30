// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Spec lint for `specs/Clickable-Identifiers.md`: design traces to the
//! authoritative requirements, and every requirement is served.
//!
//! `ah-lib/guides/Spec-Driven-Development.md` § "Authoritative Requirements vs.
//! Design", rule 5: "Each significant design element names the areqs it
//! serves (`Serves: AUTH-AREQ3`). Design that serves none is a finding:
//! either a requirement is missing or the design is unnecessary." The plan
//! `milestones/2026-11-16-Clickable-Identifiers.milestones.org` (CLK1) makes
//! that a test for this spec:
//!
//! - every design section carries a Serves line, `_Serves: CLK-AREQ<n>[,
//!   CLK-AREQ<m>…]._`, in its own body (before its first subsection);
//! - every id a Serves line names is a `### CLK-AREQ<n>:` heading of the
//!   spec's "Authoritative requirements" section;
//! - every requirement is named by at least one Serves line.
//!
//! Design sections are all `##`–`####` sections after the authoritative
//! requirements, except the sections that list files, tests and references
//! ([`NON_DESIGN_SECTIONS`], with their subsections).
//!
//! `test_spec_areq_coverage_checker_rejects_violations` proves the check can
//! fail: it applies one mutation per rule to the real spec text (drop a
//! section's Serves line, name a requirement that does not exist, stop
//! serving a requirement, garble a Serves line) and requires the checker to
//! report each. No mocks: both tests read the spec file itself.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// Top-level sections that are not design: their content is pointers to
/// code, tests and references, which serve nothing by themselves.
const NON_DESIGN_SECTIONS: &[&str] = &[
    "Key implementation files and integration tests",
    "Testing",
    "References",
];

const AREQ_SECTION: &str = "Requirements";
const NAMESPACE: &str = "CLK";

fn spec_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../specs/Clickable-Identifiers.md")
}

fn read_spec() -> String {
    let path = spec_path();
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// One heading and the body lines up to the next heading of any level.
#[derive(Debug)]
struct Section {
    level: usize,
    title: String,
    line: usize,
    body: Vec<String>,
}

/// Split markdown into sections, ignoring `#` lines inside fenced code.
fn sections(text: &str) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    let mut in_fence = false;
    for (index, line) in text.lines().enumerate() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
        let hashes = line.bytes().take_while(|b| *b == b'#').count();
        if !in_fence && hashes >= 1 && line[hashes..].starts_with(' ') {
            out.push(Section {
                level: hashes,
                title: line[hashes..].trim().to_string(),
                line: index + 1,
                body: Vec::new(),
            });
        } else if let Some(section) = out.last_mut() {
            section.body.push(line.to_string());
        }
    }
    out
}

/// Parse a Serves line: `_Serves: CLK-REQ1, CLK-AREQ3._`. `None` when the
/// line is not a Serves line at all; `Err` when it is one but malformed.
fn parse_serves(line: &str) -> Option<Result<Vec<u32>, String>> {
    let line = line.trim();
    let rest = line.strip_prefix("_Serves:")?;
    let Some(list) = rest.strip_suffix("._") else {
        return Some(Err(format!("Serves line does not end with `._`: {line:?}")));
    };
    let mut ids = Vec::new();
    for item in list.split(',') {
        let item = item.trim();
        let Some(n) = item
            .strip_prefix(NAMESPACE)
            .and_then(|r| r.strip_prefix("-REQ").or_else(|| r.strip_prefix("-AREQ")))
            .and_then(|n| n.parse::<u32>().ok())
        else {
            return Some(Err(format!(
                "not a {NAMESPACE}-REQ id: {item:?} in {line:?}"
            )));
        };
        ids.push(n);
    }
    Some(Ok(ids))
}

/// Every violation of the three rules, as readable messages (empty: none).
fn check(text: &str) -> Vec<String> {
    let all = sections(text);
    let mut problems = Vec::new();

    let Some(areq_index) = all
        .iter()
        .position(|s| s.level == 2 && s.title.eq_ignore_ascii_case(AREQ_SECTION))
    else {
        return vec![format!("no `## {AREQ_SECTION}` section")];
    };
    let mut areqs = BTreeSet::new();
    let mut design_start = all.len();
    for (index, section) in all.iter().enumerate().skip(areq_index + 1) {
        if section.level <= 2 {
            design_start = index;
            break;
        }
        if let Some(n) = section
            .title
            .strip_prefix(&format!("{NAMESPACE}-REQ"))
            .or_else(|| section.title.strip_prefix(&format!("{NAMESPACE}-AREQ")))
            .and_then(|r| r.split(':').next())
            .and_then(|n| n.parse::<u32>().ok())
        {
            areqs.insert(n);
        }
    }
    if areqs.is_empty() {
        problems.push(format!(
            "no `### {NAMESPACE}-REQ<n>:` headings under `## {AREQ_SECTION}`"
        ));
    }

    let mut served: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    let mut skipping_level: Option<usize> = None;
    let mut design_sections = 0;
    for section in &all[design_start..] {
        if let Some(level) = skipping_level {
            if section.level > level {
                continue;
            }
            skipping_level = None;
        }
        if section.level == 2 && NON_DESIGN_SECTIONS.contains(&section.title.as_str()) {
            skipping_level = Some(section.level);
            continue;
        }
        if section.level > 4 {
            continue;
        }
        design_sections += 1;
        let mut found = false;
        for line in &section.body {
            match parse_serves(line) {
                None => {}
                Some(Err(e)) => problems.push(format!(
                    "line {} section {:?}: {e}",
                    section.line, section.title
                )),
                Some(Ok(ids)) => {
                    found = true;
                    for n in ids {
                        if !areqs.contains(&n) {
                            problems.push(format!(
                                "section {:?} (line {}) serves {NAMESPACE}-REQ{n}, which the spec does not define",
                                section.title, section.line
                            ));
                        }
                        served.entry(n).or_default().push(section.title.clone());
                    }
                }
            }
        }
        if !found {
            problems.push(format!(
                "design section {:?} (line {}) has no `_Serves: {NAMESPACE}-REQ<n>._` line",
                section.title, section.line
            ));
        }
    }
    if design_sections == 0 {
        problems.push("no design sections found".to_string());
    }
    for n in &areqs {
        if !served.contains_key(n) {
            problems.push(format!("{NAMESPACE}-REQ{n} is served by no design section"));
        }
    }
    problems
}

/// A log file unique to this run, per the repository's test guidelines.
fn write_log(test: &str, lines: &[String]) -> String {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{test}-{}.log", std::process::id()));
    let _ = std::fs::write(&path, lines.join("\n"));
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    format!("{} ({size} bytes)", path.display())
}

#[test]
fn test_spec_design_sections_serve_requirements() {
    let text = read_spec();
    let problems = check(&text);
    let log = write_log("test_spec_design_sections_serve_requirements", &problems);
    assert!(
        problems.is_empty(),
        "{} has {} traceability problem(s):\n  {}\nlog: {log}",
        spec_path().display(),
        problems.len(),
        problems.join("\n  ")
    );
}

#[test]
fn test_spec_areq_coverage_checker_rejects_violations() {
    let text = read_spec();
    assert!(
        check(&text).is_empty(),
        "run test_spec_design_sections_serve_requirements first"
    );

    let serves_lines: Vec<&str> =
        text.lines().filter(|l| l.trim_start().starts_with("_Serves:")).collect();
    assert!(
        serves_lines.len() >= 5,
        "the spec has too few Serves lines to mutate"
    );

    // 1. A design section loses its Serves line.
    let first = serves_lines[0];
    let dropped = text.replacen(&format!("{first}\n"), "", 1);
    assert!(
        check(&dropped).iter().any(|p| p.contains("has no `_Serves")),
        "dropping a Serves line went unnoticed"
    );

    // 2. A Serves line names a requirement that does not exist.
    let unknown = text.replacen(first, &first.replacen("._", ", CLK-REQ999._", 1), 1);
    assert!(
        check(&unknown)
            .iter()
            .any(|p| p.contains("CLK-REQ999, which the spec does not define")),
        "an unknown requirement id went unnoticed"
    );

    // 3. No design section serves CLK-REQ8 any more.
    let mut unserved = String::new();
    for line in text.lines() {
        if line.trim_start().starts_with("_Serves:") && line.contains("CLK-REQ8") {
            let ids: Vec<&str> = line
                .trim()
                .trim_start_matches("_Serves:")
                .trim_end_matches("._")
                .split(',')
                .map(str::trim)
                .filter(|id| *id != "CLK-REQ8")
                .collect();
            let replacement = if ids.is_empty() {
                "CLK-REQ1".to_string()
            } else {
                ids.join(", ")
            };
            unserved.push_str(&format!("_Serves: {replacement}._\n"));
        } else {
            unserved.push_str(line);
            unserved.push('\n');
        }
    }
    assert!(
        check(&unserved).iter().any(|p| p == "CLK-REQ8 is served by no design section"),
        "an unserved requirement went unnoticed"
    );

    // 4. A garbled Serves line.
    let garbled = text.replacen(first, &first.replacen("._", "", 1), 1);
    assert!(
        check(&garbled).iter().any(|p| p.contains("does not end with")),
        "a malformed Serves line went unnoticed"
    );
}
