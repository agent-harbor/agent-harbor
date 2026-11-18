// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AREQ records in the workspace root repository (`specs/Manager-Agent.md`
//! `FM-AREQ43`):
//!
//! - `.ah/areqs/proposed/<slug>.org`: a proposal, which carries the proposed
//!   text until approval moves it into its spec file;
//! - `.ah/areqs/<repo>/<ID>.org`: what the Manager keeps about a committed
//!   AREQ (initiative, milestones, sessions, conversation, origin). It is a
//!   pointer file, never a copy of the AREQ's text.
//!
//! A record is an Org file: `#+TITLE:`, one property drawer, and for a
//! proposal a `* Text` heading whose body is the proposed card text
//! (Markdown, kept verbatim to the end of the file). Every property value is
//! one line; a list property separates its values with `; `.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

/// The records directory, relative to the workspace root.
pub const RECORDS_DIR: &str = ".ah/areqs";
/// The proposals subdirectory of [`RECORDS_DIR`].
pub const PROPOSED_DIR: &str = "proposed";

const TEXT_HEADING: &str = "* Text";
const LIST_SEPARATOR: &str = "; ";

/// What a record's `:STATE:` says. A tracking record of a committed AREQ has
/// [`RecordState::Tracking`]; its stage comes from its spec file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordState {
    Proposed,
    Approved,
    Rejected,
    Withdrawn,
    Tracking,
}

impl RecordState {
    fn as_str(self) -> &'static str {
        match self {
            RecordState::Proposed => "proposed",
            RecordState::Approved => "approved",
            RecordState::Rejected => "rejected",
            RecordState::Withdrawn => "withdrawn",
            RecordState::Tracking => "tracking",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "proposed" => RecordState::Proposed,
            "approved" => RecordState::Approved,
            "rejected" => RecordState::Rejected,
            "withdrawn" => RecordState::Withdrawn,
            "tracking" => RecordState::Tracking,
            _ => return None,
        })
    }
}

/// Which file a record is.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum RecordKey {
    /// `.ah/areqs/proposed/<slug>.org`.
    Proposal { slug: String },
    /// `.ah/areqs/<repo>/<ID>.org`.
    Tracking { repo: String, id: String },
}

impl RecordKey {
    /// The ledger key of the AREQ this record is about
    /// (`proposal:<slug>` or `<repo>:<ID>`).
    pub fn ledger_key(&self) -> String {
        match self {
            RecordKey::Proposal { slug } => format!("proposal:{slug}"),
            RecordKey::Tracking { repo, id } => format!("{repo}:{id}"),
        }
    }

    /// The record's path relative to the records directory.
    pub fn relative_path(&self) -> PathBuf {
        match self {
            RecordKey::Proposal { slug } => Path::new(PROPOSED_DIR).join(format!("{slug}.org")),
            RecordKey::Tracking { repo, id } => Path::new(repo).join(format!("{id}.org")),
        }
    }
}

/// The landing of an approved proposal's spec edit, as the record keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordLanding {
    /// `pending`, `queued`, `landed`, `pr_open`, `merged` or `failed`.
    pub state: String,
    pub branch: Option<String>,
    /// `land_queue` or `pull_request`.
    pub via: Option<String>,
    pub url: Option<String>,
    pub message: Option<String>,
}

/// One AREQ record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AreqRecord {
    pub key: RecordKey,
    pub state: RecordState,
    /// The repository whose spec file governs the AREQ.
    pub repo: String,
    /// The governing spec file, relative to `repo`.
    pub spec: Option<String>,
    /// The namespace a proposal's id will be numbered in.
    pub namespace: Option<String>,
    /// The proposal's title (a tracking record: empty).
    pub title: String,
    /// The proposal's text (a tracking record: empty).
    pub text: String,
    pub proposed_at: Option<DateTime<Utc>>,
    pub proposed_by: Option<String>,
    pub conversation: Option<String>,
    pub initiative: Option<String>,
    /// `milestones/<Plan>.milestones.org (<ID>)` entries.
    pub milestones: Vec<String>,
    pub sessions: Vec<String>,
    pub origin: Option<String>,
    pub approved_at: Option<DateTime<Utc>>,
    pub assigned_id: Option<String>,
    pub landing: Option<RecordLanding>,
    pub rejected_at: Option<DateTime<Utc>>,
    pub reject_reason: Option<String>,
    pub withdrawn_at: Option<DateTime<Utc>>,
    pub withdraw_reason: Option<String>,
}

impl AreqRecord {
    /// A new, empty record of `key` in `state` for `repo`.
    pub fn new(key: RecordKey, state: RecordState, repo: impl Into<String>) -> Self {
        Self {
            key,
            state,
            repo: repo.into(),
            spec: None,
            namespace: None,
            title: String::new(),
            text: String::new(),
            proposed_at: None,
            proposed_by: None,
            conversation: None,
            initiative: None,
            milestones: Vec::new(),
            sessions: Vec::new(),
            origin: None,
            approved_at: None,
            assigned_id: None,
            landing: None,
            rejected_at: None,
            reject_reason: None,
            withdrawn_at: None,
            withdraw_reason: None,
        }
    }

    /// The record as an Org file.
    pub fn render(&self) -> String {
        let mut props: Vec<(&str, String)> = vec![("STATE", self.state.as_str().to_string())];
        let mut put = |name: &'static str, value: Option<String>| {
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                props.push((name, one_line(&value)));
            }
        };
        put("REPO", Some(self.repo.clone()));
        put("SPEC", self.spec.clone());
        put("NAMESPACE", self.namespace.clone());
        put("PROPOSED_AT", self.proposed_at.map(rfc3339));
        put("PROPOSED_BY", self.proposed_by.clone());
        put("CONVERSATION", self.conversation.clone());
        put("INITIATIVE", self.initiative.clone());
        put("MILESTONES", join_list(&self.milestones));
        put("SESSIONS", join_list(&self.sessions));
        put("ORIGIN", self.origin.clone());
        put("APPROVED_AT", self.approved_at.map(rfc3339));
        put("ASSIGNED_ID", self.assigned_id.clone());
        if let Some(landing) = &self.landing {
            put("LANDING_STATE", Some(landing.state.clone()));
            put("LANDING_BRANCH", landing.branch.clone());
            put("LANDING_VIA", landing.via.clone());
            put("LANDING_URL", landing.url.clone());
            put("LANDING_MESSAGE", landing.message.clone());
        }
        put("REJECTED_AT", self.rejected_at.map(rfc3339));
        put("REJECT_REASON", self.reject_reason.clone());
        put("WITHDRAWN_AT", self.withdrawn_at.map(rfc3339));
        put("WITHDRAW_REASON", self.withdraw_reason.clone());

        let title = match &self.key {
            RecordKey::Proposal { .. } => one_line(&self.title),
            RecordKey::Tracking { id, .. } => id.clone(),
        };
        let mut out = format!("#+TITLE: {title}\n:PROPERTIES:\n");
        for (name, value) in props {
            out.push_str(&format!(":{name}: {value}\n"));
        }
        out.push_str(":END:\n");
        if matches!(self.key, RecordKey::Proposal { .. }) {
            out.push('\n');
            out.push_str(TEXT_HEADING);
            out.push('\n');
            out.push_str(self.text.trim_end());
            out.push('\n');
        }
        out
    }

    /// Parse the record at `key` from its file content.
    pub fn parse(key: RecordKey, content: &str) -> Result<Self, String> {
        let mut title = String::new();
        let mut props: BTreeMap<String, String> = BTreeMap::new();
        let mut in_drawer = false;
        let mut text_lines: Option<Vec<&str>> = None;
        for line in content.lines() {
            if let Some(lines) = text_lines.as_mut() {
                lines.push(line);
                continue;
            }
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("#+TITLE:") {
                title = rest.trim().to_string();
            } else if trimmed == ":PROPERTIES:" {
                in_drawer = true;
            } else if trimmed == ":END:" {
                in_drawer = false;
            } else if in_drawer {
                let Some((name, value)) = trimmed.strip_prefix(':').and_then(|r| r.split_once(':'))
                else {
                    return Err(format!("malformed property line `{trimmed}`"));
                };
                props.insert(name.to_string(), value.trim().to_string());
            } else if line == TEXT_HEADING {
                text_lines = Some(Vec::new());
            }
        }
        let state_value = props.get("STATE").ok_or("missing :STATE:")?;
        let state = RecordState::parse(state_value)
            .ok_or_else(|| format!("unknown :STATE: `{state_value}`"))?;
        let repo = match props.get("REPO") {
            Some(repo) => repo.clone(),
            None => match &key {
                RecordKey::Tracking { repo, .. } => repo.clone(),
                RecordKey::Proposal { .. } => return Err("missing :REPO:".to_string()),
            },
        };
        let get = |name: &str| props.get(name).filter(|v| !v.is_empty()).cloned();
        let time = |name: &str| -> Result<Option<DateTime<Utc>>, String> {
            get(name)
                .map(|v| {
                    DateTime::parse_from_rfc3339(&v)
                        .map(|t| t.with_timezone(&Utc))
                        .map_err(|e| format!(":{name}: `{v}`: {e}"))
                })
                .transpose()
        };
        let landing = get("LANDING_STATE").map(|state| RecordLanding {
            state,
            branch: get("LANDING_BRANCH"),
            via: get("LANDING_VIA"),
            url: get("LANDING_URL"),
            message: get("LANDING_MESSAGE"),
        });
        let is_proposal = matches!(key, RecordKey::Proposal { .. });
        Ok(Self {
            state,
            repo,
            spec: get("SPEC"),
            namespace: get("NAMESPACE"),
            title: if is_proposal { title } else { String::new() },
            text: text_lines.map(|lines| lines.join("\n").trim().to_string()).unwrap_or_default(),
            proposed_at: time("PROPOSED_AT")?,
            proposed_by: get("PROPOSED_BY"),
            conversation: get("CONVERSATION"),
            initiative: get("INITIATIVE"),
            milestones: split_list(get("MILESTONES")),
            sessions: split_list(get("SESSIONS")),
            origin: get("ORIGIN"),
            approved_at: time("APPROVED_AT")?,
            assigned_id: get("ASSIGNED_ID"),
            landing,
            rejected_at: time("REJECTED_AT")?,
            reject_reason: get("REJECT_REASON"),
            withdrawn_at: time("WITHDRAWN_AT")?,
            withdraw_reason: get("WITHDRAW_REASON"),
            key,
        })
    }
}

fn rfc3339(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Property values are one line: newlines become spaces.
fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn join_list(values: &[String]) -> Option<String> {
    (!values.is_empty()).then(|| values.join(LIST_SEPARATOR))
}

fn split_list(value: Option<String>) -> Vec<String> {
    value
        .map(|v| {
            v.split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// A record that could not be read, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordError {
    pub path: PathBuf,
    pub message: String,
}

/// The records under `<workspace_root>/.ah/areqs`, sorted by key, and the
/// files that could not be read. A missing directory is no records.
pub fn read_records(workspace_root: &Path) -> (Vec<AreqRecord>, Vec<RecordError>) {
    let dir = workspace_root.join(RECORDS_DIR);
    let mut records = Vec::new();
    let mut errors = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return (records, errors);
    };
    for entry in entries.flatten() {
        let sub = entry.path();
        if !sub.is_dir() {
            continue;
        }
        let Some(group) = sub.file_name().and_then(|n| n.to_str()).map(String::from) else {
            continue;
        };
        let Ok(files) = std::fs::read_dir(&sub) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            let Some(stem) = path
                .extension()
                .filter(|e| *e == "org")
                .and_then(|_| path.file_stem())
                .and_then(|s| s.to_str())
            else {
                continue;
            };
            let key = if group == PROPOSED_DIR {
                RecordKey::Proposal {
                    slug: stem.to_string(),
                }
            } else {
                RecordKey::Tracking {
                    repo: group.clone(),
                    id: stem.to_string(),
                }
            };
            match std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|content| AreqRecord::parse(key, &content))
            {
                Ok(record) => records.push(record),
                Err(message) => errors.push(RecordError { path, message }),
            }
        }
    }
    records.sort_by(|a, b| a.key.cmp(&b.key));
    (records, errors)
}

/// Write `record` under `<workspace_root>/.ah/areqs`, atomically (a
/// temporary file renamed over the old one), creating its directory.
pub fn write_record(workspace_root: &Path, record: &AreqRecord) -> io::Result<PathBuf> {
    let path = workspace_root.join(RECORDS_DIR).join(record.key.relative_path());
    let dir = path.parent().ok_or_else(|| io::Error::other("record path has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("record"),
        std::process::id()
    ));
    std::fs::write(&tmp, record.render())?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// The lock every record write holds for its read-modify-write, across
/// processes: the server and the `ah agent areq` commands both write
/// `.ah/areqs`, and without it a `track` that read a proposal before an
/// approval would save it back over the approval. Released on drop.
pub struct RecordsLock {
    _file: std::fs::File,
}

/// Take the records lock, `<workspace_root>/.ah/areqs/.lock`, waiting for
/// another writer to finish.
pub fn lock_records(workspace_root: &Path) -> io::Result<RecordsLock> {
    use fs2::FileExt as _;
    let dir = workspace_root.join(RECORDS_DIR);
    std::fs::create_dir_all(&dir)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".lock"))?;
    file.lock_exclusive()?;
    Ok(RecordsLock { _file: file })
}

/// Read one record by key; `Ok(None)` when it does not exist.
pub fn read_record(workspace_root: &Path, key: &RecordKey) -> Result<Option<AreqRecord>, String> {
    let path = workspace_root.join(RECORDS_DIR).join(key.relative_path());
    match std::fs::read_to_string(&path) {
        Ok(content) => AreqRecord::parse(key.clone(), &content).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// A file-name slug of `title`: lowercase ASCII letters and digits joined by
/// single `-`, at most 60 characters; `areq` when nothing is left.
pub fn slugify(title: &str) -> String {
    let mut slug = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 60 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-').to_string();
    if slug.is_empty() {
        "areq".to_string()
    } else {
        slug
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn a_proposal_round_trips_with_its_markdown_text() {
        let mut record = AreqRecord::new(
            RecordKey::Proposal {
                slug: "ledger-in-tui".into(),
            },
            RecordState::Proposed,
            "agent-harbor",
        );
        record.spec = Some("specs/TUI-PRD.md".into());
        record.namespace = Some("TUI".into());
        record.title = "The ledger\nin the TUI".into();
        record.text = "* a Markdown list item\n\n:NOT: a property\n### not a heading".into();
        record.proposed_at = Some(at("2026-11-18T01:00:00Z"));
        record.milestones = vec!["milestones/A.milestones.org (M1)".into(), "b (M2)".into()];
        record.landing = Some(RecordLanding {
            state: "pending".into(),
            ..Default::default()
        });
        let rendered = record.render();
        assert!(rendered.starts_with("#+TITLE: The ledger in the TUI\n"));
        let parsed = AreqRecord::parse(record.key.clone(), &rendered).unwrap();
        assert_eq!(parsed.title, "The ledger in the TUI");
        assert_eq!(parsed.text, record.text);
        assert_eq!(parsed.milestones, record.milestones);
        assert_eq!(parsed.proposed_at, record.proposed_at);
        assert_eq!(parsed.landing.unwrap().state, "pending");
    }

    #[test]
    fn a_tracking_record_takes_its_repo_from_its_directory() {
        let key = RecordKey::Tracking {
            repo: "infra".into(),
            id: "INF-AREQ3".into(),
        };
        let parsed = AreqRecord::parse(
            key,
            ":PROPERTIES:\n:STATE: tracking\n:SESSIONS: a; b\n:END:\n",
        )
        .unwrap();
        assert_eq!(parsed.repo, "infra");
        assert_eq!(parsed.sessions, vec!["a", "b"]);
        assert_eq!(parsed.text, "");
    }

    #[test]
    fn malformed_records_are_errors_not_defaults() {
        let key = RecordKey::Proposal { slug: "x".into() };
        assert!(AreqRecord::parse(key.clone(), ":PROPERTIES:\n:END:\n").is_err());
        assert!(AreqRecord::parse(key.clone(), ":PROPERTIES:\n:STATE: maybe\n:END:\n").is_err());
        assert!(
            AreqRecord::parse(
                key,
                ":PROPERTIES:\n:STATE: proposed\n:REPO: r\n:PROPOSED_AT: soon\n:END:\n"
            )
            .is_err()
        );
    }

    #[test]
    fn records_are_written_atomically_and_read_back_from_the_tree() {
        let root = tempfile::tempdir().unwrap();
        let mut proposal = AreqRecord::new(
            RecordKey::Proposal { slug: "p".into() },
            RecordState::Proposed,
            "r",
        );
        proposal.title = "P".into();
        write_record(root.path(), &proposal).unwrap();
        let tracking = AreqRecord::new(
            RecordKey::Tracking {
                repo: "r".into(),
                id: "X-AREQ1".into(),
            },
            RecordState::Tracking,
            "r",
        );
        write_record(root.path(), &tracking).unwrap();
        std::fs::write(
            root.path().join(RECORDS_DIR).join("r").join("bad.org"),
            "junk",
        )
        .unwrap();
        let (records, errors) = read_records(root.path());
        assert_eq!(records.len(), 2);
        assert_eq!(errors.len(), 1);
        assert_eq!(
            read_record(root.path(), &proposal.key).unwrap(),
            Some(proposal)
        );
    }

    #[test]
    fn slugs_are_short_ascii_and_never_empty() {
        assert_eq!(
            slugify("The AREQ ledger, in the TUI!"),
            "the-areq-ledger-in-the-tui"
        );
        assert_eq!(slugify("—"), "areq");
        assert!(slugify(&"x".repeat(100)).len() <= 60);
    }
}
