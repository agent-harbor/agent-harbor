// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The report of a pass and its renderings (`specs/VCS-Activity-Metrics.md`
//! § "Series"; `ah vcs-activity show|status`).
//!
//! A [`Report`] is the series of § "Series" as one pass computed them, with
//! the pass's backlog, skips and per-remote status. The consumer stores it
//! in the daemon's database after each pass; `ah vcs-activity show` renders
//! it as text, JSON or the Prometheus exposition format
//! (<https://prometheus.io/docs/instrumenting/exposition_formats/>), which a
//! node-exporter textfile collector reads. The rendering is pure: what the
//! Prometheus form prints is exactly the local counts, under the names and
//! label names every export surface uses.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ah_domain_types::telemetry_badge::BadgeWindow;
use serde::{Deserialize, Serialize};

use crate::count::Counts;

/// The version of the counting rules, exported as
/// `ah_vcs_activity_info{counting_rules="2"}` and recorded with every cached
/// commit. Version 2 (VAM-M3) attributes commits through the author registry
/// and caches each commit's signing key; a row read under version 1 has no
/// signing key and is read again.
pub const COUNTING_RULES_VERSION: i64 = 2;

/// A kind of changed line (the `change` label).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// Lines added beyond those replaced.
    Added,
    /// Lines removed beyond those replaced.
    Removed,
    /// Lines replaced in place.
    Edited,
}

impl ChangeKind {
    /// Every kind.
    pub const ALL: [ChangeKind; 3] = [Self::Added, Self::Removed, Self::Edited];

    /// The label value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Edited => "edited",
        }
    }
}

/// The lines of one file type: added, removed, edited.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindCounts {
    /// Added.
    pub added: u64,
    /// Removed.
    pub removed: u64,
    /// Edited.
    pub edited: u64,
}

impl KindCounts {
    /// The count of `kind`.
    pub fn get(&self, kind: ChangeKind) -> u64 {
        match kind {
            ChangeKind::Added => self.added,
            ChangeKind::Removed => self.removed,
            ChangeKind::Edited => self.edited,
        }
    }
}

/// A commit's lines by file type, as the cache stores them (a JSON object of
/// file type to [`KindCounts`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LineCounts(pub BTreeMap<String, KindCounts>);

/// One series and its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Series {
    /// The Prometheus name (`ah_vcs_author_commits`).
    pub name: String,
    /// The labels, by name.
    pub labels: BTreeMap<String, String>,
    /// The value.
    pub value: u64,
}

/// What a pass read of one counted remote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteStatus {
    /// Its canonical form.
    pub repo: String,
    /// The fetcher's organization and remote id.
    pub org_id: String,
    /// The fetcher's remote id.
    pub remote_id: String,
    /// `daemon` or `reprobuild_pool`.
    pub mirror_kind: String,
    /// Branches walked.
    pub branches: usize,
    /// Commits reachable in the 90-day window.
    pub commits_in_window: usize,
    /// The size of a daemon-owned mirror's object store, in bytes: an upper
    /// bound of the blob disk the lazy reads cost. `None` for a Reprobuild
    /// pool, whose objects are Reprobuild's.
    pub objects_bytes: Option<u64>,
    /// Why the remote could not be walked this pass, if so.
    pub error: Option<String>,
}

/// A `(repo, author)` pair left out of the export by `max-series`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedPair {
    /// The `repo` label.
    pub repo: String,
    /// The `author` label.
    pub author: String,
    /// Its series not exported.
    pub series: u64,
}

/// A counted commit whose features named two authors
/// (`ah vcs-activity authors conflicts`; spec § "Resolution"). Local only:
/// never exported.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityConflict {
    /// The `repo` label it is counted under.
    pub repo: String,
    /// The commit id.
    pub commit_id: String,
    /// The author it is counted for, and the kind of feature that decided.
    pub author: String,
    /// That feature's kind (`ssh_key`, `openpgp_key`, `forge_account`, `email`).
    pub decided_by: String,
    /// The other author a later feature named.
    pub other_author: String,
    /// That feature's kind.
    pub other_feature: String,
}

/// One pass's counts and state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The pass's `now`, Unix seconds.
    pub computed_at: u64,
    /// [`crate::FILE_TYPE_MAP_VERSION`].
    pub file_type_map: i64,
    /// [`COUNTING_RULES_VERSION`].
    pub counting_rules: i64,
    /// Every series of § "Series" except the fixed ones, in name and label
    /// order.
    pub series: Vec<Series>,
    /// Commits in the window not yet counted, by reason (`backlog`,
    /// `blob_unavailable`).
    pub pending: BTreeMap<String, u64>,
    /// Commits counted without lines (`diff_too_large`) or not at all
    /// (`future_date`).
    pub skipped: BTreeMap<String, u64>,
    /// The remotes counted.
    pub remotes: Vec<RemoteStatus>,
    /// Series not exported because of `max-series`
    /// (`ah_vcs_activity_series_dropped`; [`Report::apply_series_bound`]).
    #[serde(default)]
    pub series_dropped: u64,
    /// The pairs those series belong to, most active first.
    #[serde(default)]
    pub dropped_pairs: Vec<DroppedPair>,
    /// Counted commits whose features named two authors
    /// (`ah_vcs_activity_identity_conflicts`).
    #[serde(default)]
    pub identity_conflicts: u64,
    /// Those commits (at most `count::MAX_LISTED_CONFLICTS`).
    #[serde(default)]
    pub conflicts: Vec<IdentityConflict>,
}

/// The `(repo, author)` pair a per-author series belongs to, if it is one.
pub fn pair_of(series: &Series) -> Option<(&str, &str)> {
    if !matches!(series.name.as_str(), COMMITS | LINES | MERGES) {
        return None;
    }
    Some((
        series.labels.get("repo")?.as_str(),
        series.labels.get("author")?.as_str(),
    ))
}

/// `ah_vcs_author_commits`.
pub const COMMITS: &str = "ah_vcs_author_commits";
/// `ah_vcs_author_lines`.
pub const LINES: &str = "ah_vcs_author_lines";
/// `ah_vcs_author_merges`.
pub const MERGES: &str = "ah_vcs_author_merges";

fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

impl Report {
    /// The report of `counts` at `now`.
    pub fn from_counts(now: u64, counts: &Counts) -> Self {
        let mut series = Vec::new();
        for ((repo, author, window), value) in &counts.commits {
            series.push(Series {
                name: COMMITS.into(),
                labels: labels(&[
                    ("repo", repo),
                    ("author", author),
                    ("window", window.as_str()),
                ]),
                value: *value,
            });
        }
        for ((repo, author, file_type, kind, window), value) in &counts.lines {
            series.push(Series {
                name: LINES.into(),
                labels: labels(&[
                    ("repo", repo),
                    ("author", author),
                    ("file_type", file_type),
                    ("change", kind.as_str()),
                    ("window", window.as_str()),
                ]),
                value: *value,
            });
        }
        for ((repo, author, window), value) in &counts.merges {
            series.push(Series {
                name: MERGES.into(),
                labels: labels(&[
                    ("repo", repo),
                    ("author", author),
                    ("window", window.as_str()),
                ]),
                value: *value,
            });
        }
        let mut skipped = BTreeMap::new();
        skipped.insert("diff_too_large".to_string(), counts.diff_too_large);
        skipped.insert("future_date".to_string(), 0);
        let mut pending = BTreeMap::new();
        pending.insert("backlog".to_string(), 0);
        pending.insert("blob_unavailable".to_string(), 0);
        Self {
            computed_at: now,
            file_type_map: crate::FILE_TYPE_MAP_VERSION,
            counting_rules: COUNTING_RULES_VERSION,
            series,
            pending,
            skipped,
            remotes: Vec::new(),
            series_dropped: 0,
            dropped_pairs: Vec::new(),
            identity_conflicts: counts.identity_conflicts,
            conflicts: counts.conflicts.clone(),
        }
    }

    /// Bound the per-author series to `max_series` (spec § "Cardinality"):
    /// whole `(repo, author)` pairs, never single series, ranked by their
    /// 90-day lines (every kind), then their 90-day commits (both
    /// descending), then `(repo, author)` in byte order, are kept in that
    /// order while their series fit; the first pair that does not fit and
    /// every pair after it are dropped, so the least active pairs go and
    /// every machine computing the same pairs drops the same ones. The
    /// dropped series are counted in [`Self::series_dropped`] and their
    /// pairs listed in [`Self::dropped_pairs`].
    pub fn apply_series_bound(&mut self, max_series: usize) {
        #[derive(Default)]
        struct Pair {
            lines: u64,
            commits: u64,
            series: u64,
        }
        let mut pairs: BTreeMap<(String, String), Pair> = BTreeMap::new();
        for series in &self.series {
            let Some((repo, author)) = pair_of(series) else {
                continue;
            };
            let pair = pairs.entry((repo.to_string(), author.to_string())).or_default();
            pair.series += 1;
            if series.labels.get("window").map(String::as_str) == Some(BadgeWindow::Days90.as_str())
            {
                match series.name.as_str() {
                    LINES => pair.lines += series.value,
                    COMMITS => pair.commits += series.value,
                    _ => {}
                }
            }
        }
        let mut ranked: Vec<((String, String), Pair)> = pairs.into_iter().collect();
        ranked.sort_by(|(a_key, a), (b_key, b)| {
            b.lines
                .cmp(&a.lines)
                .then_with(|| b.commits.cmp(&a.commits))
                .then_with(|| a_key.cmp(b_key))
        });
        let mut room = max_series as u64;
        let mut full = false;
        let mut dropped: std::collections::BTreeSet<(String, String)> = Default::default();
        self.series_dropped = 0;
        self.dropped_pairs.clear();
        for (key, pair) in ranked {
            if !full && pair.series <= room {
                room -= pair.series;
                continue;
            }
            full = true;
            self.series_dropped += pair.series;
            self.dropped_pairs.push(DroppedPair {
                repo: key.0.clone(),
                author: key.1.clone(),
                series: pair.series,
            });
            dropped.insert(key);
        }
        if !dropped.is_empty() {
            self.series.retain(|series| {
                pair_of(series).is_none_or(|(repo, author)| {
                    !dropped.contains(&(repo.to_string(), author.to_string()))
                })
            });
        }
    }

    /// The value of the series `name` with exactly `labels`, if exported.
    pub fn value(&self, name: &str, labels: &[(&str, &str)]) -> Option<u64> {
        let wanted: BTreeMap<String, String> = self::labels(labels);
        self.series
            .iter()
            .find(|series| series.name == name && series.labels == wanted)
            .map(|series| series.value)
    }

    /// The series of `window` only (every window when `None`).
    pub fn series_in(&self, window: Option<BadgeWindow>) -> impl Iterator<Item = &Series> {
        self.series.iter().filter(move |series| {
            window.is_none_or(|window| {
                series.labels.get("window").map(String::as_str) == Some(window.as_str())
            })
        })
    }
}

/// How `show` groups the text rendering's rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    /// One row per repository.
    Repo,
    /// One row per author.
    Author,
    /// One row per file type.
    FileType,
}

impl GroupBy {
    /// Parse `repo`, `author` or `file_type` (also `file-type`).
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "repo" => Some(Self::Repo),
            "author" => Some(Self::Author),
            "file_type" | "file-type" => Some(Self::FileType),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Repo => "repo",
            Self::Author => "author",
            Self::FileType => "file_type",
        }
    }
}

/// One row of the text rendering.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Row {
    /// The grouping labels' values, in `by` order.
    pub key: Vec<String>,
    /// Changes (no commits per file type: a change spans file types).
    pub commits: Option<u64>,
    /// Merges (as `commits`).
    pub merges: Option<u64>,
    /// Lines added, removed, edited.
    pub added: u64,
    /// Removed.
    pub removed: u64,
    /// Edited.
    pub edited: u64,
}

/// The rows of `report` in `window`, summed over every label but `by`
/// (rows in key order). Commits and merges are shown only when `by` does
/// not include `file_type`, since one change spans several file types.
pub fn group(report: &Report, window: BadgeWindow, by: &[GroupBy]) -> Vec<Row> {
    let with_types = by.contains(&GroupBy::FileType);
    let mut rows: BTreeMap<Vec<String>, Row> = BTreeMap::new();
    for series in report.series_in(Some(window)) {
        if with_types && series.name != LINES {
            continue;
        }
        let key: Vec<String> = by
            .iter()
            .map(|group| series.labels.get(group.label()).cloned().unwrap_or_default())
            .collect();
        let row = rows.entry(key.clone()).or_insert_with(|| Row {
            key,
            commits: (!with_types).then_some(0),
            merges: (!with_types).then_some(0),
            ..Row::default()
        });
        match series.name.as_str() {
            COMMITS => *row.commits.get_or_insert(0) += series.value,
            MERGES => *row.merges.get_or_insert(0) += series.value,
            LINES => match series.labels.get("change").map(String::as_str) {
                Some("added") => row.added += series.value,
                Some("removed") => row.removed += series.value,
                Some("edited") => row.edited += series.value,
                _ => {}
            },
            _ => {}
        }
    }
    rows.into_values().collect()
}

/// The text rendering: a header and one line per row.
pub fn render_text(report: &Report, window: BadgeWindow, by: &[GroupBy]) -> String {
    let mut out = String::new();
    let rows = group(report, window, by);
    let header: Vec<&str> = by.iter().map(|group| group.label()).collect();
    let _ = writeln!(
        out,
        "{}\tcommits\tmerges\tadded\tremoved\tedited\t(window {})",
        header.join("\t"),
        window.as_str()
    );
    for row in rows {
        let show = |value: Option<u64>| value.map_or("-".to_string(), |v| v.to_string());
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}",
            row.key.join("\t"),
            show(row.commits),
            show(row.merges),
            row.added,
            row.removed,
            row.edited
        );
    }
    out
}

/// A label value escaped for the exposition format: `\`, `"` and newline.
fn escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

/// `HELP` text of each family.
const HELP: [(&str, &str); 9] = [
    (
        COMMITS,
        "Changes (non-merge, deduplicated) whose representative is the author's, in repo, authored in the window",
    ),
    (
        LINES,
        "Lines of those changes, by file type and change kind",
    ),
    (
        MERGES,
        "Merge commits authored in the window, deduplicated by commit id",
    ),
    (
        "ah_vcs_activity_info",
        "The versions of the file-type map and of the counting rules",
    ),
    (
        "ah_vcs_activity_pending_commits",
        "Commits in the 90-day window not yet counted; non-zero means the other series are lower bounds",
    ),
    (
        "ah_vcs_activity_skipped_commits",
        "Commits in the window counted without lines (diff_too_large) or not at all (future_date)",
    ),
    (
        "ah_vcs_activity_identity_conflicts",
        "Counted commits whose features named two authors",
    ),
    (
        "ah_vcs_activity_series_dropped",
        "Series not exported at the last pass because of max-series",
    ),
    (
        "ah_vcs_activity_last_pass_timestamp_seconds",
        "Unix time of the last completed pass",
    ),
];

/// The JSON document of `ah vcs-activity show --format json`: the pass's
/// time and versions, its series (of `window` only, when given), what is
/// pending and skipped, and the series `max-series` dropped. The OTLP export
/// carries exactly these series.
pub fn render_json(report: &Report, window: Option<BadgeWindow>) -> serde_json::Value {
    let series: Vec<&Series> = report.series_in(window).collect();
    serde_json::json!({
        "computed_at": report.computed_at,
        "file_type_map": report.file_type_map,
        "counting_rules": report.counting_rules,
        "series": series,
        "pending": report.pending,
        "skipped": report.skipped,
        "series_dropped": report.series_dropped,
        "identity_conflicts": report.identity_conflicts,
    })
}

/// The Prometheus exposition format of `report` (the series of `window`
/// only, when given; the fixed series always): every family as a gauge.
pub fn render_prometheus(report: &Report, window: Option<BadgeWindow>) -> String {
    let mut families: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let sample = |labels: &BTreeMap<String, String>, value: u64| -> String {
        let rendered: Vec<String> = labels
            .iter()
            .map(|(name, value)| format!("{name}=\"{}\"", escape(value)))
            .collect();
        if rendered.is_empty() {
            format!(" {value}")
        } else {
            format!("{{{}}} {value}", rendered.join(","))
        }
    };
    for series in report.series_in(window) {
        families
            .entry(match series.name.as_str() {
                COMMITS => COMMITS,
                LINES => LINES,
                _ => MERGES,
            })
            .or_default()
            .push(sample(&series.labels, series.value));
    }
    let mut info = BTreeMap::new();
    info.insert(
        "counting_rules".to_string(),
        report.counting_rules.to_string(),
    );
    info.insert(
        "file_type_map".to_string(),
        report.file_type_map.to_string(),
    );
    families.entry("ah_vcs_activity_info").or_default().push(sample(&info, 1));
    for (reason, value) in &report.pending {
        let labels = [("reason".to_string(), reason.clone())].into_iter().collect();
        families
            .entry("ah_vcs_activity_pending_commits")
            .or_default()
            .push(sample(&labels, *value));
    }
    for (reason, value) in &report.skipped {
        let labels = [("reason".to_string(), reason.clone())].into_iter().collect();
        families
            .entry("ah_vcs_activity_skipped_commits")
            .or_default()
            .push(sample(&labels, *value));
    }
    let none = BTreeMap::new();
    families
        .entry("ah_vcs_activity_identity_conflicts")
        .or_default()
        .push(sample(&none, report.identity_conflicts));
    families
        .entry("ah_vcs_activity_series_dropped")
        .or_default()
        .push(sample(&none, report.series_dropped));
    families
        .entry("ah_vcs_activity_last_pass_timestamp_seconds")
        .or_default()
        .push(sample(&none, report.computed_at));
    let mut out = String::new();
    for (name, help) in HELP {
        let Some(samples) = families.get(name) else {
            continue;
        };
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} gauge");
        for sample in samples {
            let _ = writeln!(out, "{name}{sample}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Report {
        let mut counts = Counts::default();
        counts.commits.insert(
            (
                "github.com/a/b".into(),
                "al\"ice@x.io".into(),
                BadgeWindow::Days7,
            ),
            2,
        );
        counts.lines.insert(
            (
                "github.com/a/b".into(),
                "al\"ice@x.io".into(),
                "rust".into(),
                ChangeKind::Edited,
                BadgeWindow::Days7,
            ),
            3,
        );
        counts.lines.insert(
            (
                "github.com/a/b".into(),
                "al\"ice@x.io".into(),
                "rust".into(),
                ChangeKind::Added,
                BadgeWindow::Days30,
            ),
            4,
        );
        Report::from_counts(1_700_000_000, &counts)
    }

    #[test]
    fn the_exposition_is_the_counts_under_their_names() {
        let text = render_prometheus(&report(), Some(BadgeWindow::Days7));
        assert!(
            text.contains("# TYPE ah_vcs_author_commits gauge\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "ah_vcs_author_commits{author=\"al\\\"ice@x.io\",repo=\"github.com/a/b\",window=\"7d\"} 2\n"
            ),
            "{text}"
        );
        assert!(text.contains("change=\"edited\""), "{text}");
        assert!(!text.contains("window=\"30d\""), "{text}");
        assert!(
            text.contains("ah_vcs_activity_info{counting_rules=\"2\",file_type_map=\"2\"} 1\n"),
            "{text}"
        );
        assert!(text.contains("ah_vcs_activity_last_pass_timestamp_seconds 1700000000\n"));
        assert!(text.contains("ah_vcs_activity_skipped_commits{reason=\"future_date\"} 0\n"));
    }

    #[test]
    fn grouping_sums_over_the_other_labels() {
        let rows = group(&report(), BadgeWindow::Days7, &[GroupBy::Repo]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].commits, Some(2));
        assert_eq!(rows[0].edited, 3);
        let rows = group(&report(), BadgeWindow::Days30, &[GroupBy::FileType]);
        assert_eq!(rows[0].key, vec!["rust".to_string()]);
        assert_eq!((rows[0].added, rows[0].commits), (4, None));
    }
}
