// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M2: the Grafana recipes (`specs/VCS-Activity-Metrics.md` VAM-AREQ2,
//! § "Grafana recipes"), shipped as public documentation in
//! `docs/guides/vcs-activity/`.
//!
//! * `vam_recording_rules_dedupe_two_machines`: the real `promtool` checks
//!   the recording rules and runs `tests/vcs-activity/recording_rules_test.yaml`,
//!   two machines' expositions of one repository, one of them a fetch
//!   behind: `max` across instances removes the duplicates and `sum` over
//!   any label is a total.
//! * `vam_exposition_and_dashboard_use_the_exported_names`: the exposition
//!   `ah vcs-activity show --format prometheus` prints passes
//!   `promtool check metrics`, and every query of the dashboard reads only
//!   the recording rules' series or the exported families.
//!
//! No stand-ins: `promtool` is the dev shell's (`prometheus.cli`). These
//! tests fail, never skip, without it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_domain_types::telemetry_badge::BadgeWindow;
use ah_vcs_activity::count::Counts;
use ah_vcs_activity::report::{ChangeKind, Report, render_prometheus};

/// The repository root.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

/// Run `promtool` with `args` (and `stdin`), answering its combined output;
/// panics unless it succeeds.
fn promtool(args: &[&str], stdin: Option<&str>) -> String {
    let mut child = Command::new("promtool")
        .args(args)
        .current_dir(root())
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("promtool runs (the dev shell carries it: prometheus.cli)");
    if let Some(text) = stdin {
        use std::io::Write as _;
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(text.as_bytes())
            .expect("write stdin");
    }
    let output = ah_process_output::ReliableWaitWithOutput::reliable_wait_with_output(child)
        .expect("promtool output");
    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "promtool {args:?} failed: {report}"
    );
    report
}

#[test]
fn vam_recording_rules_dedupe_two_machines() {
    let checked = promtool(
        &[
            "check",
            "rules",
            "docs/guides/vcs-activity/recording-rules.yaml",
        ],
        None,
    );
    assert!(checked.contains("3 rules found"), "{checked}");
    let tested = promtool(
        &[
            "test",
            "rules",
            "tests/vcs-activity/recording_rules_test.yaml",
        ],
        None,
    );
    assert!(tested.contains("SUCCESS"), "{tested}");
}

/// A report with one pair's series and the fixed series.
fn sample_report() -> Report {
    let mut counts = Counts::default();
    for window in BadgeWindow::ALL {
        counts.commits.insert(
            (
                "github.com/acme/widget".into(),
                "alice@example.com".into(),
                window,
            ),
            2,
        );
        counts.merges.insert(
            (
                "github.com/acme/widget".into(),
                "alice@example.com".into(),
                window,
            ),
            0,
        );
        counts.lines.insert(
            (
                "github.com/acme/widget".into(),
                "alice@example.com".into(),
                "rust".into(),
                ChangeKind::Edited,
                window,
            ),
            3,
        );
    }
    Report::from_counts(1_700_000_000, &counts)
}

#[test]
fn vam_exposition_and_dashboard_use_the_exported_names() {
    let exposition = render_prometheus(&sample_report(), None);
    // `check metrics` lints too; it exits non-zero only on a format error
    // or a lint finding, and names each.
    promtool(&["check", "metrics"], Some(&exposition));

    let text =
        std::fs::read_to_string(root().join("docs/guides/vcs-activity/grafana-dashboard.json"))
            .expect("the dashboard");
    let dashboard: serde_json::Value = serde_json::from_str(&text).expect("the dashboard is JSON");
    let mut queries: Vec<String> = Vec::new();
    for panel in dashboard["panels"].as_array().expect("panels") {
        for target in panel["targets"].as_array().expect("targets") {
            queries.push(target["expr"].as_str().expect("expr").to_string());
        }
    }
    for variable in dashboard["templating"]["list"].as_array().expect("variables") {
        if let Some(query) = variable["definition"].as_str() {
            queries.push(query.to_string());
        }
    }
    assert!(queries.len() >= 8, "{queries:?}");
    let known = [
        "ah_vcs:author_commits:dedup",
        "ah_vcs:author_lines:dedup",
        "ah_vcs:author_lines_by_type:sum",
        "ah_vcs_author_commits",
        "ah_vcs_author_lines",
        "ah_vcs_author_merges",
        "ah_vcs_activity_info",
        "ah_vcs_activity_pending_commits",
        "ah_vcs_activity_skipped_commits",
        "ah_vcs_activity_identity_conflicts",
        "ah_vcs_activity_series_dropped",
        "ah_vcs_activity_last_pass_timestamp_seconds",
    ];
    for query in &queries {
        // Every metric name the query reads (an identifier starting
        // `ah_vcs`) is a recording rule's or an exported family's, and
        // every exported family name the query reads is in the exposition.
        let names: Vec<&str> = query
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
            .filter(|word| word.starts_with("ah_vcs"))
            .collect();
        assert!(!names.is_empty(), "{query}");
        for name in names {
            assert!(known.contains(&name), "{query}: unknown series {name}");
            if !name.contains(':') {
                assert!(
                    exposition.contains(&format!("# TYPE {name} gauge")),
                    "{query}: {name} is not exported"
                );
            }
        }
    }
}
