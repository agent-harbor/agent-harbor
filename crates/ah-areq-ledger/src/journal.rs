// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who works on an AREQ, where no file says it yet (`specs/Manager-Agent.md`
//! `FM-AREQ43`): "the Manager records with `ah agent areq track`, which
//! appends a short journal entry (FM-AREQ26) naming the AREQ and the
//! sessions or milestones; the ledger reads the latest such entry until a
//! milestones file cites the AREQ."
//!
//! An entry is a Manager Journal file
//! (`<journal dir>/<YYYY>/<MM>/<YYYY-MM-DDTHH-MM-SSZ>-<slug>.org`, the form
//! `ah-lib/specs/manager-journal.schema.toml` validates): one heading
//! `AREQ tracking: <key>`, a drawer with `:SCOPE: repo`, `:REPOS:` and
//! `:REFS:` (the AREQ key, each milestone coordinate and `session:<alias>`),
//! and a two-line body. Each entry states the whole current set, so the
//! latest entry for an AREQ is its state and an entry written by `--remove`
//! simply leaves the removed ones out. Entries are appended, never edited
//! (`FM-AREQ22`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use ah_rest_api_contract::areq_ledger::AreqLedgerError;

/// The Manager Journal directory under the workspace root, the default
/// `manager-journal-dir` (`specs/Manager-Agent.md` `FM-AREQ22`).
pub const JOURNAL_DIR: &str = ".ah/manager-journal";
/// The heading prefix of a tracking entry.
pub const TRACKING_TITLE: &str = "AREQ tracking: ";
/// The `:REFS:` prefix of a session.
pub const SESSION_REF: &str = "session:";

/// The latest tracking of one AREQ.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tracking {
    /// The AREQ's ledger key, `<repo>:<ID>`.
    pub key: String,
    /// Milestone coordinates, `<milestones file> (<ID>)`.
    pub milestones: Vec<String>,
    /// Session aliases or ids.
    pub sessions: Vec<String>,
    /// The entry's file, relative to the workspace root.
    pub entry: String,
}

/// The entry file for `now` and `slug`.
fn entry_path(root: &Path, now: DateTime<Utc>, slug: &str) -> PathBuf {
    root.join(JOURNAL_DIR)
        .join(now.format("%Y").to_string())
        .join(now.format("%m").to_string())
        .join(format!("{}-{slug}.org", now.format("%Y-%m-%dT%H-%M-%SZ")))
}

/// A filename-safe slug of an AREQ key.
fn slug(key: &str) -> String {
    let mut out = String::from("areq-tracking-");
    for c in key.chars() {
        out.push(if c.is_ascii_alphanumeric() {
            c.to_ascii_lowercase()
        } else {
            '-'
        });
    }
    out
}

/// The entry text for `tracking`.
pub fn render(tracking: &Tracking, repo: &str) -> String {
    let mut refs = vec![tracking.key.clone()];
    refs.extend(tracking.milestones.iter().cloned());
    refs.extend(tracking.sessions.iter().map(|s| format!("{SESSION_REF}{s}")));
    let list = |items: &[String]| {
        if items.is_empty() {
            "none".to_string()
        } else {
            items.join(", ")
        }
    };
    format!(
        "* {TRACKING_TITLE}{key}\n  :PROPERTIES:\n  :SCOPE: repo\n  :REPOS: {repo}\n  :REFS: {refs}\n  :END:\n\n  Who works on {key} that no milestones file names yet (FM-AREQ43).\n  Milestones: {milestones}; sessions: {sessions}.\n",
        key = tracking.key,
        refs = refs.join(", "),
        milestones = list(&tracking.milestones),
        sessions = list(&tracking.sessions),
    )
}

/// Parse a tracking entry, `None` when the file is not one.
pub fn parse(content: &str) -> Option<Tracking> {
    let mut lines = content.lines();
    let key = lines
        .next()?
        .strip_prefix("* ")?
        .strip_prefix(TRACKING_TITLE)?
        .trim()
        .to_string();
    let refs = content
        .lines()
        .find_map(|l| l.trim().strip_prefix(":REFS:"))
        .unwrap_or_default();
    let mut tracking = Tracking {
        key: key.clone(),
        ..Tracking::default()
    };
    for item in refs.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        if item == key {
            continue;
        }
        match item.strip_prefix(SESSION_REF) {
            Some(session) => tracking.sessions.push(session.to_string()),
            None => tracking.milestones.push(item.to_string()),
        }
    }
    Some(tracking)
}

/// The latest tracking entry of every AREQ in the journal under `root`, by
/// key, and what could not be read. Entry files sort by their timestamped
/// names, so the last one read for a key is its latest.
pub fn read_tracking(root: &Path) -> (BTreeMap<String, Tracking>, Vec<AreqLedgerError>) {
    let mut files = Vec::new();
    let mut errors = Vec::new();
    collect_org_files(&root.join(JOURNAL_DIR), &mut files, &mut errors);
    files.sort();
    let mut latest = BTreeMap::new();
    for file in files {
        match std::fs::read_to_string(&file) {
            Ok(content) => {
                if let Some(mut tracking) = parse(&content) {
                    tracking.entry = file.strip_prefix(root).unwrap_or(&file).display().to_string();
                    latest.insert(tracking.key.clone(), tracking);
                }
            }
            Err(error) => errors.push(AreqLedgerError {
                repo: None,
                message: format!("{}: {error}", file.display()),
            }),
        }
    }
    (latest, errors)
}

fn collect_org_files(dir: &Path, out: &mut Vec<PathBuf>, errors: &mut Vec<AreqLedgerError>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        // No journal yet: nothing is tracked.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            errors.push(AreqLedgerError {
                repo: None,
                message: format!("{}: {error}", dir.display()),
            });
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_org_files(&path, out, errors);
        } else if path.extension().is_some_and(|e| e == "org") {
            out.push(path);
        }
    }
}

/// A Manager Journal entry in the form the journal schema validates: one
/// heading, a drawer of `:SCOPE:` (`fleet`, `campaign` or `repo`),
/// `:CAMPAIGN:` (campaign scope), `:REPOS:` (repo scope) and `:REFS:`, and a
/// 2-6 line pointer-rich body (`specs/Manager-Agent.md` `FM-AREQ22`,
/// `FM-AREQ26`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub title: String,
    pub scope: String,
    pub campaign: Option<String>,
    pub repos: Vec<String>,
    /// Artifact coordinates; none may contain a comma.
    pub refs: Vec<String>,
    /// The body lines, 2 to 6.
    pub body: Vec<String>,
}

impl Entry {
    /// The entry as Org text.
    pub fn render(&self) -> String {
        let mut out = format!(
            "* {}\n  :PROPERTIES:\n  :SCOPE: {}\n",
            self.title.trim(),
            self.scope
        );
        if let Some(campaign) = &self.campaign {
            out.push_str(&format!("  :CAMPAIGN: {campaign}\n"));
        }
        if !self.repos.is_empty() {
            out.push_str(&format!("  :REPOS: {}\n", self.repos.join(", ")));
        }
        out.push_str(&format!("  :REFS: {}\n  :END:\n\n", self.refs.join(", ")));
        for line in &self.body {
            out.push_str(&format!("  {}\n", line.trim()));
        }
        out
    }
}

/// Append `entry` to the journal under `root`, dated `now`, named by `slug`
/// (made filename-safe); a name already taken gets a numeric suffix.
pub fn append_entry(
    root: &Path,
    entry: &Entry,
    slug: &str,
    now: DateTime<Utc>,
) -> std::io::Result<PathBuf> {
    let base: String = slug
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let mut path = entry_path(root, now, &base);
    let mut n = 2;
    while path.exists() {
        path = entry_path(root, now, &format!("{base}-{n}"));
        n += 1;
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, entry.render())?;
    Ok(path)
}

/// Append a tracking entry for `tracking` (the whole current set), dated
/// `now`, and return its path. A file of that name already there (two
/// entries for one AREQ in one second) gets a numeric suffix.
pub fn append(
    root: &Path,
    tracking: &Tracking,
    repo: &str,
    now: DateTime<Utc>,
) -> std::io::Result<PathBuf> {
    let base = slug(&tracking.key);
    let mut path = entry_path(root, now, &base);
    let mut n = 2;
    while path.exists() {
        path = entry_path(root, now, &format!("{base}-{n}"));
        n += 1;
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, render(tracking, repo))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(second: u32) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(&format!("2026-11-24T09:00:{second:02}Z"))
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn an_entry_round_trips_and_the_latest_one_wins() {
        let dir = tempfile::tempdir().unwrap();
        let first = Tracking {
            key: "agent-harbor:FM-AREQ39".into(),
            milestones: vec!["milestones/Plan.milestones.org (FM15)".into()],
            sessions: vec!["ux-ledger".into()],
            entry: String::new(),
        };
        let path = append(dir.path(), &first, "agent-harbor", at(1)).unwrap();
        assert!(path.ends_with(
            ".ah/manager-journal/2026/11/2026-11-24T09-00-01Z-areq-tracking-agent-harbor-fm-areq39.org"
        ));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(":REFS: agent-harbor:FM-AREQ39, milestones/Plan.milestones.org (FM15), session:ux-ledger\n"));
        // The later entry, without the session, is the state.
        let second = Tracking {
            sessions: vec![],
            ..first.clone()
        };
        append(dir.path(), &second, "agent-harbor", at(2)).unwrap();
        let (latest, errors) = read_tracking(dir.path());
        assert!(errors.is_empty());
        let tracked = &latest["agent-harbor:FM-AREQ39"];
        assert_eq!(tracked.sessions, Vec::<String>::new());
        assert_eq!(tracked.milestones, first.milestones);
    }

    #[test]
    fn other_journal_entries_and_a_missing_journal_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_tracking(dir.path()).0.is_empty());
        let other = dir.path().join(JOURNAL_DIR).join("2026/11/2026-11-24T00-00-00Z-other.org");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(
            &other,
            "* Something else\n  :PROPERTIES:\n  :SCOPE: fleet\n  :REFS: x\n  :END:\n",
        )
        .unwrap();
        assert!(read_tracking(dir.path()).0.is_empty());
    }

    #[test]
    fn the_entry_has_only_the_properties_the_journal_schema_allows() {
        let text = render(
            &Tracking {
                key: "r:A-AREQ1".into(),
                ..Tracking::default()
            },
            "r",
        );
        for line in text
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with(':') && *l != ":PROPERTIES:" && *l != ":END:")
        {
            let key = line[1..].split(':').next().unwrap();
            assert!(["SCOPE", "REPOS", "REFS"].contains(&key), "{line}");
        }
        // A two-line body (the schema wants 2-6).
        let body = text
            .lines()
            .skip_while(|l| !l.contains(":END:"))
            .skip(1)
            .filter(|l| !l.trim().is_empty())
            .count();
        assert_eq!(body, 2);
    }
}
