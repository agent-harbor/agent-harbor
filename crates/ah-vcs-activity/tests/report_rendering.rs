// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The report's text rendering as a pure function
//! (`specs/VCS-Activity-Metrics.md` § "Series"; `ah vcs-activity show`;
//! `ah_vcs_activity::report`), over reports built by hand.
//!
//! * `vam_show_groups_by_every_documented_label`: `--by` accepts `repo`,
//!   `author`, `file_type` and `file-type`, and nothing else.
//! * `vam_rows_without_file_types_show_commits_and_merges_even_when_zero`:
//!   grouped without `file_type`, every row shows its commits and merges,
//!   `0` when the row has lines only; grouped by `file_type`, neither.
//!
//! # Mocks
//!
//! None: the reports are values, as a pass stores them.

use std::collections::BTreeMap;

use ah_domain_types::telemetry_badge::BadgeWindow;
use ah_vcs_activity::report::{GroupBy, LINES, Report, Series, group, render_text};

/// A series `name` with `labels` and `value`.
fn series(name: &str, labels: &[(&str, &str)], value: u64) -> Series {
    Series {
        name: name.into(),
        labels: labels
            .iter()
            .map(|(label, value)| (label.to_string(), value.to_string()))
            .collect::<BTreeMap<_, _>>(),
        value,
    }
}

/// `--by` accepts the three labels, `file_type` in both spellings, and
/// refuses anything else.
#[test]
fn vam_show_groups_by_every_documented_label() {
    assert_eq!(GroupBy::parse("repo"), Some(GroupBy::Repo));
    assert_eq!(GroupBy::parse("author"), Some(GroupBy::Author));
    assert_eq!(GroupBy::parse("file_type"), Some(GroupBy::FileType));
    assert_eq!(GroupBy::parse("file-type"), Some(GroupBy::FileType));
    for refused in ["", "repos", "Repo", "window", "change"] {
        assert_eq!(GroupBy::parse(refused), None, "{refused:?}");
    }
}

/// Grouped without `file_type`, a row always shows commits and merges (`0`
/// when it has lines only); grouped by `file_type` it shows neither, since a
/// change spans several file types.
#[test]
fn vam_rows_without_file_types_show_commits_and_merges_even_when_zero() {
    let pair = [
        ("repo", "github.com/acme/w"),
        ("author", "alice@example.com"),
    ];
    let lines = |kind: &str, value: u64| {
        let mut labels = pair.to_vec();
        labels.extend([("file_type", "rust"), ("change", kind), ("window", "7d")]);
        series(LINES, &labels, value)
    };
    let report = Report {
        series: vec![lines("added", 4), lines("removed", 2), lines("edited", 1)],
        ..Report::default()
    };

    let rows = group(
        &report,
        BadgeWindow::Days7,
        &[GroupBy::Repo, GroupBy::Author],
    );
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.key, vec!["github.com/acme/w", "alice@example.com"]);
    assert_eq!((row.commits, row.merges), (Some(0), Some(0)));
    assert_eq!((row.added, row.removed, row.edited), (4, 2, 1));
    let text = render_text(
        &report,
        BadgeWindow::Days7,
        &[GroupBy::Repo, GroupBy::Author],
    );
    assert!(
        text.ends_with("github.com/acme/w\talice@example.com\t0\t0\t4\t2\t1\n"),
        "{text}"
    );

    let rows = group(&report, BadgeWindow::Days7, &[GroupBy::FileType]);
    assert_eq!(
        (rows[0].key.clone(), rows[0].commits, rows[0].merges),
        (vec!["rust".to_string()], None, None)
    );
    let text = render_text(&report, BadgeWindow::Days7, &[GroupBy::FileType]);
    assert!(text.ends_with("rust\t-\t-\t4\t2\t1\n"), "{text}");
}
