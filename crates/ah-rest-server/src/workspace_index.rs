// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's in-memory index of a hosted checkout's issue files and AREQ
//! cards (`specs/Agentic-Issue-Tracking.md` § The Daemon's In-Memory Index).
//!
//! The files stay the source of truth: the index is derived, held in memory
//! only, and never stale. Every read first re-stats the indexed directories
//! (`issues/`, `specs/`, `milestones/`) and re-parses only the files whose
//! modification time or length changed, so the cost of a read is a directory
//! walk plus the changed files, never a re-read of the corpus. One index per
//! checkout root, behind its own lock, so concurrent readers wait for one
//! refresh instead of each doing their own.
//!
//! Issues follow `ah-lib/specs/Issue-Files.md` (the drawer's four required
//! properties and the `:status:` vocabulary). AREQs follow the AREQ ledger's
//! rules (`ah_areq_ledger`): a card is a `### <NS>-AREQ<n>` heading, its
//! status tag and the milestones that cite it decide its stage up to
//! `implemented` (`specs/Manager-Agent.md` FM-AREQ42).

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use ah_areq_ledger::card::{StatusTag, parse_cards, split_areq_id};
use ah_areq_ledger::milestones::{Milestone, parse_milestones};
use ah_rest_api_contract::workspace_index::{
    WorkspaceAreq, WorkspaceAreqCounts, WorkspaceAreqDetail, WorkspaceAreqList,
    WorkspaceAreqMilestone, WorkspaceAreqSection, WorkspaceAreqStatus, WorkspaceIndexSummary,
    WorkspaceIssue, WorkspaceIssueCounts, WorkspaceIssueDetail, WorkspaceIssueList,
    WorkspaceIssueStatus,
};
use chrono::Utc;

/// At most this many files of each kind are indexed.
pub const MAX_FILES: usize = 5_000;
/// An indexed file is read up to this many bytes.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// A detail's text is capped at this many bytes.
pub const MAX_DETAIL_BYTES: usize = 256 * 1024;
/// A spec section is capped at this many lines.
pub const MAX_SECTION_LINES: usize = 400;

type Stamp = (Option<SystemTime>, u64);

struct Entry<T> {
    stamp: Stamp,
    value: T,
}

/// One spec file's cards, with each heading's line and raw status tag, and
/// the number of AREQ headings that are not cards.
struct SpecFile {
    cards: Vec<CardAt>,
    uncarded: u64,
}

struct CardAt {
    id: String,
    title: String,
    tag: Option<StatusTag>,
    raw_tag: Option<String>,
    body: String,
    line: u64,
}

/// What a refresh found.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RefreshStats {
    /// Files read and parsed by this refresh (0 when nothing changed).
    pub parsed: usize,
    /// Files dropped because they disappeared.
    pub removed: usize,
}

/// The ready work of one checkout (`specs/Fleet-Capacity.md` § Signal 3,
/// decided 2026-11-27: read from this index), what the fleet balance's
/// backlog supply counts (`specs/Fleet-Balance/Balance-Model.md` § Backlog
/// supply `B`). One session per ready milestone and per ready issue.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckoutReadyWork {
    /// Ready milestones, by their `:requires:` list (sorted, without
    /// repeats; empty for a milestone that requires nothing).
    pub milestones: BTreeMap<Vec<String>, u32>,
    /// `issues/*.org` whose `:status:` is `open`: ready, unclaimed, and with
    /// no requirements (issue files carry none), so in the pool `any`.
    pub open_issues: u32,
    /// `issues/*.org` whose `:status:` is `filed` or `provisional`: they wait
    /// for the operator's confirmation or decision, so they are the
    /// snapshot's `waiting_on_operator.issues`, not ready work.
    pub waiting_issues: u32,
}

/// The milestone statuses that make a milestone ready once its dependencies
/// are complete (Fleet-Capacity.md § Signal 3).
const READY_MILESTONE_STATUSES: [&str; 3] = ["planned", "in_progress", "partially_completed"];

/// The index of one checkout.
pub struct WorkspaceIndex {
    root: PathBuf,
    issues: BTreeMap<String, Entry<WorkspaceIssue>>,
    legacy_markdown: u64,
    issues_truncated: bool,
    specs: BTreeMap<String, Entry<SpecFile>>,
    specs_truncated: bool,
    milestones: BTreeMap<String, Entry<Vec<Milestone>>>,
    revision: String,
}

static INDEXES: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<WorkspaceIndex>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The process's index for `root`, created empty on first use.
pub fn index_for(root: &Path) -> Arc<Mutex<WorkspaceIndex>> {
    let mut indexes = INDEXES.lock().unwrap_or_else(|e| e.into_inner());
    indexes
        .entry(root.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(WorkspaceIndex::new(root))))
        .clone()
}

fn stamp(meta: &fs::Metadata) -> Stamp {
    (meta.modified().ok(), meta.len())
}

fn read_capped(path: &Path, cap: u64) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path).ok()?.take(cap).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Regular files under `dir` (symlinks are not followed: `specs/Public` is a
/// loop), as root-relative `/`-separated paths, up to `MAX_FILES + 1`.
fn walk(root: &Path, dir: &str, accept: &dyn Fn(&str) -> bool) -> Vec<(String, fs::Metadata)> {
    let mut out = Vec::new();
    let mut stack = vec![root.join(dir)];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                let Ok(rel) = entry.path().strip_prefix(root).map(Path::to_path_buf) else {
                    continue;
                };
                let rel = rel.to_string_lossy().replace('\\', "/");
                if accept(&rel) {
                    out.push((rel, meta));
                    if out.len() > MAX_FILES {
                        return out;
                    }
                }
            }
        }
    }
    out
}

/// Bring `map` up to date with `found`, parsing only new or changed files.
fn sync<T>(
    root: &Path,
    map: &mut BTreeMap<String, Entry<T>>,
    mut found: Vec<(String, fs::Metadata)>,
    parse: &dyn Fn(&str, &str) -> T,
    stats: &mut RefreshStats,
) -> bool {
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let truncated = found.len() > MAX_FILES;
    found.truncate(MAX_FILES);
    let keep: std::collections::BTreeSet<&str> = found.iter().map(|(p, _)| p.as_str()).collect();
    let before = map.len();
    map.retain(|path, _| keep.contains(path.as_str()));
    stats.removed += before - map.len();
    for (path, meta) in &found {
        let current = stamp(meta);
        if map.get(path).is_some_and(|entry| entry.stamp == current) {
            continue;
        }
        let text = read_capped(&root.join(path), MAX_FILE_BYTES).unwrap_or_default();
        stats.parsed += 1;
        map.insert(
            path.clone(),
            Entry {
                stamp: current,
                value: parse(path, &text),
            },
        );
    }
    truncated
}

fn drawer_value(text: &str, name: &str) -> Option<String> {
    let key = format!(":{name}:");
    text.lines().find_map(|line| {
        let value = line.trim_start().strip_prefix(&key)?.trim();
        (!value.is_empty()).then(|| value.to_string())
    })
}

fn parse_issue(path: &str, text: &str) -> WorkspaceIssue {
    let file = path.rsplit('/').next().unwrap_or(path);
    let name = file.strip_suffix(".org").unwrap_or(file).to_string();
    let title = text
        .lines()
        .find_map(|l| {
            let lower = l.to_ascii_lowercase();
            lower.starts_with("#+title:").then(|| l["#+title:".len()..].trim().to_string())
        })
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| name.clone());
    let status_text = drawer_value(text, "status");
    WorkspaceIssue {
        status: WorkspaceIssueStatus::from_property(status_text.as_deref()),
        status_text,
        recorded: drawer_value(text, "recorded"),
        observed_in: drawer_value(text, "observed_in"),
        area: drawer_value(text, "area"),
        path: path.to_string(),
        title,
        name,
    }
}

/// `(index, level)` of every heading outside fenced code.
fn headings(lines: &[&str]) -> Vec<(usize, usize)> {
    let mut fence = false;
    let mut out = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with("```") {
            fence = !fence;
            continue;
        }
        if fence || !line.starts_with('#') {
            continue;
        }
        let level = line.chars().take_while(|c| *c == '#').count();
        if line[level..].starts_with(' ') {
            out.push((index, level));
        }
    }
    out
}

fn heading_id(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches('#').trim_start();
    let end = rest.find(|c: char| c == ':' || c.is_whitespace()).unwrap_or(rest.len());
    let token = &rest[..end];
    split_areq_id(token).map(|_| token)
}

fn raw_tag(line: &str) -> Option<String> {
    let start = line.find("[status:")?;
    let len = line[start..].find(']')?;
    Some(line[start + "[status:".len()..start + len].trim().to_string())
}

fn parse_spec(_path: &str, text: &str) -> SpecFile {
    let lines: Vec<&str> = text.lines().collect();
    let mut first_line: HashMap<String, (u64, Option<String>)> = HashMap::new();
    let mut uncarded = 0;
    for (index, level) in headings(&lines) {
        let Some(id) = heading_id(lines[index]) else {
            continue;
        };
        if level != 3 {
            uncarded += 1;
            continue;
        }
        first_line
            .entry(id.to_string())
            .or_insert(((index + 1) as u64, raw_tag(lines[index])));
    }
    let cards = parse_cards(text)
        .into_iter()
        .filter_map(|card| {
            let (line, raw) = first_line.get(&card.id)?.clone();
            Some(CardAt {
                title: card.title.trim_end_matches('`').trim().to_string(),
                tag: card.tag,
                raw_tag: raw,
                body: card.body,
                line,
                id: card.id,
            })
        })
        .collect();
    SpecFile { cards, uncarded }
}

fn areq_status(tag: Option<&StatusTag>, cites: &[(&str, &Milestone)]) -> WorkspaceAreqStatus {
    match tag {
        Some(StatusTag::Proposed) => WorkspaceAreqStatus::Proposed,
        Some(StatusTag::Rejected) => WorkspaceAreqStatus::Rejected,
        Some(StatusTag::Withdrawn) => WorkspaceAreqStatus::Withdrawn,
        Some(StatusTag::Superseded(_)) => WorkspaceAreqStatus::Superseded,
        Some(StatusTag::Approved) | None if cites.is_empty() => WorkspaceAreqStatus::Approved,
        Some(StatusTag::Approved) | None => {
            if cites.iter().all(|(_, m)| m.is_completed()) {
                WorkspaceAreqStatus::Implemented
            } else {
                WorkspaceAreqStatus::Planned
            }
        }
    }
}

impl WorkspaceIndex {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            issues: BTreeMap::new(),
            legacy_markdown: 0,
            issues_truncated: false,
            specs: BTreeMap::new(),
            specs_truncated: false,
            milestones: BTreeMap::new(),
            revision: String::new(),
        }
    }

    /// Re-stat the indexed directories and re-parse what changed.
    pub fn refresh(&mut self) -> RefreshStats {
        let root = self.root.clone();
        let mut stats = RefreshStats::default();

        let mut issue_files = Vec::new();
        let mut legacy = 0;
        if let Ok(entries) = fs::read_dir(root.join("issues")) {
            for entry in entries.flatten() {
                let Ok(meta) = entry.path().symlink_metadata() else {
                    continue;
                };
                let name = entry.file_name().to_string_lossy().into_owned();
                if !meta.is_file() {
                    continue;
                }
                if name.ends_with(".org") {
                    issue_files.push((format!("issues/{name}"), meta));
                } else if name.ends_with(".md") {
                    legacy += 1;
                }
            }
        }
        self.legacy_markdown = legacy;
        self.issues_truncated = sync(
            &root,
            &mut self.issues,
            issue_files,
            &parse_issue,
            &mut stats,
        );

        let specs = walk(&root, "specs", &|p| p.ends_with(".md"));
        self.specs_truncated = sync(&root, &mut self.specs, specs, &parse_spec, &mut stats);

        let plans = walk(&root, "milestones", &|p| p.ends_with(".milestones.org"));
        sync(
            &root,
            &mut self.milestones,
            plans,
            &|_, text| parse_milestones(text),
            &mut stats,
        );

        let mut hasher = DefaultHasher::new();
        for (path, entry) in self
            .issues
            .iter()
            .map(|(p, e)| (p, e.stamp))
            .chain(self.specs.iter().map(|(p, e)| (p, e.stamp)))
            .chain(self.milestones.iter().map(|(p, e)| (p, e.stamp)))
        {
            path.hash(&mut hasher);
            entry.hash(&mut hasher);
        }
        self.revision = format!("{:016x}", hasher.finish());
        stats
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// Every issue, newest recorded first.
    pub fn issues(&self) -> WorkspaceIssueList {
        let mut items: Vec<WorkspaceIssue> =
            self.issues.values().map(|e| e.value.clone()).collect();
        items.sort_by(|a, b| b.recorded.cmp(&a.recorded).then_with(|| a.name.cmp(&b.name)));
        WorkspaceIssueList {
            revision: self.revision.clone(),
            computed_at: Utc::now(),
            items,
            truncated: self.issues_truncated,
        }
    }

    /// One issue with its org source; `None` when no indexed file has that name.
    pub fn issue(&self, name: &str) -> Option<WorkspaceIssueDetail> {
        let issue = self.issues.get(&format!("issues/{name}.org"))?.value.clone();
        let text = read_capped(&self.root.join(&issue.path), MAX_FILE_BYTES).unwrap_or_default();
        let truncated = text.len() > MAX_DETAIL_BYTES;
        let mut text = text;
        if truncated {
            let mut cut = MAX_DETAIL_BYTES;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
        }
        Some(WorkspaceIssueDetail {
            issue,
            text,
            truncated,
        })
    }

    /// Every card, in id order; an id carded twice keeps its first card in path order.
    pub fn areqs(&self) -> WorkspaceAreqList {
        let milestones: Vec<(&str, &Milestone)> = self
            .milestones
            .iter()
            .flat_map(|(file, e)| e.value.iter().map(move |m| (file.as_str(), m)))
            .collect();
        let mut seen = std::collections::BTreeSet::new();
        let mut items = Vec::new();
        for (spec_path, entry) in &self.specs {
            for card in &entry.value.cards {
                if !seen.insert(card.id.clone()) {
                    continue;
                }
                let card_key = split_areq_id(&card.id);
                let cites: Vec<(&str, &Milestone)> = milestones
                    .iter()
                    .copied()
                    .filter(|(_, m)| {
                        m.cites.contains(&card.id)
                            || card_key.is_some_and(|ck| {
                                m.cites.iter().any(|c| split_areq_id(c) == Some(ck))
                            })
                    })
                    .collect();
                let status = areq_status(card.tag.as_ref(), &cites);
                items.push(WorkspaceAreq {
                    id: card.id.clone(),
                    title: card.title.clone(),
                    spec_path: spec_path.clone(),
                    line: card.line,
                    status,
                    status_tag: card.raw_tag.clone(),
                    outstanding: status.is_outstanding(),
                    text: card.body.clone(),
                    milestones: cites
                        .iter()
                        .map(|(file, m)| WorkspaceAreqMilestone {
                            file: (*file).to_string(),
                            id: m.id.clone(),
                            title: m.title.clone(),
                            status: m.status.clone(),
                        })
                        .collect(),
                });
            }
        }
        items.sort_by(|a, b| {
            let key = |id: &str| split_areq_id(id).map(|(ns, n)| (ns.to_string(), n));
            key(&a.id).cmp(&key(&b.id))
        });
        WorkspaceAreqList {
            revision: self.revision.clone(),
            computed_at: Utc::now(),
            items,
            truncated: self.specs_truncated,
        }
    }

    /// One card with the spec section around it; `None` when no card has that id.
    pub fn areq(&self, id: &str) -> Option<WorkspaceAreqDetail> {
        let target_key = split_areq_id(id);
        let areq =
            self.areqs().items.into_iter().find(|a| {
                a.id == id || (target_key.is_some() && split_areq_id(&a.id) == target_key)
            })?;
        let text =
            read_capped(&self.root.join(&areq.spec_path), MAX_FILE_BYTES).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let all = headings(&lines);
        let card_at = (areq.line as usize).saturating_sub(1);
        let enclosing = all.iter().rev().find(|(i, level)| *i < card_at && *level < 3).copied();
        let (start, level) = enclosing.unwrap_or((0, 0));
        let end = all
            .iter()
            .find(|(i, l)| *i > card_at && *l <= level)
            .map_or(lines.len(), |(i, _)| *i);
        let section_lines = &lines[start..end.max(start)];
        let section = WorkspaceAreqSection {
            heading: enclosing
                .map(|(i, _)| lines[i].trim_start_matches('#').trim().to_string())
                .unwrap_or_else(|| areq.spec_path.clone()),
            start_line: (start + 1) as u64,
            text: section_lines
                .iter()
                .take(MAX_SECTION_LINES)
                .copied()
                .collect::<Vec<_>>()
                .join("\n"),
            truncated: section_lines.len() > MAX_SECTION_LINES,
        };
        Some(WorkspaceAreqDetail { areq, section })
    }

    /// The checkout's ready work (Fleet-Capacity.md § Signal 3), from what
    /// the last [`refresh`](Self::refresh) indexed; it reads no file.
    ///
    /// A milestone is ready when its status is `planned`, `in_progress` or
    /// `partially_completed` and every `:depends_on:` id names a `completed`
    /// milestone **of the same file**; an id the file does not define is not
    /// complete. Cross-file prerequisites (`:external_prereqs:`) are not
    /// read. An issue is counted by its `:status:`: `open` is ready,
    /// `filed` and `provisional` wait on the operator, `in_progress` (claimed)
    /// and non-conforming statuses are neither, and legacy `.md` issues are
    /// not indexed, so they are neither too.
    ///
    /// Known limits (Balance-Model.md § Backlog supply `B`, FBAL-M2):
    /// - "the plans the fleet manager oversees" is read as **every plan in the
    ///   checkout**: no plan is excluded for having no manager, or another;
    /// - initiatives (an approved plan with no `:manager:`) are not counted:
    ///   only milestones and issues are;
    /// - issue files carry no priority, so `fleet.balance.issue-priority-floor`
    ///   cannot apply and every `open` issue counts.
    pub fn ready_work(&self) -> CheckoutReadyWork {
        let mut work = CheckoutReadyWork::default();
        for plan in self.milestones.values() {
            // Dependencies resolve within the file: `:depends_on:` names
            // milestones of the same plan (Milestones-Files.md).
            let completed: std::collections::BTreeSet<&str> =
                plan.value.iter().filter(|m| m.is_completed()).map(|m| m.id.as_str()).collect();
            for milestone in &plan.value {
                let ready = READY_MILESTONE_STATUSES.contains(&milestone.status.as_str())
                    && milestone.depends_on.iter().all(|id| completed.contains(id.as_str()));
                if ready {
                    let mut requires = milestone.requires.clone();
                    requires.sort();
                    requires.dedup();
                    *work.milestones.entry(requires).or_default() += 1;
                }
            }
        }
        for issue in self.issues.values() {
            match issue.value.status {
                WorkspaceIssueStatus::Open => work.open_issues += 1,
                WorkspaceIssueStatus::Filed | WorkspaceIssueStatus::Provisional => {
                    work.waiting_issues += 1;
                }
                // Claimed by a session, or not in the vocabulary.
                WorkspaceIssueStatus::InProgress | WorkspaceIssueStatus::Nonconforming => {}
            }
        }
        work
    }

    /// The counts the workspace selector shows.
    pub fn summary(&self, workspace_id: &str) -> WorkspaceIndexSummary {
        let mut issue_counts: BTreeMap<String, u64> =
            WorkspaceIssueStatus::ALL.iter().map(|s| (s.as_str().to_string(), 0)).collect();
        for entry in self.issues.values() {
            *issue_counts.entry(entry.value.status.as_str().to_string()).or_default() += 1;
        }
        let areqs = self.areqs().items;
        let mut areq_counts: BTreeMap<String, u64> =
            WorkspaceAreqStatus::ALL.iter().map(|s| (s.as_str().to_string(), 0)).collect();
        for areq in &areqs {
            *areq_counts.entry(areq.status.as_str().to_string()).or_default() += 1;
        }
        WorkspaceIndexSummary {
            workspace_id: workspace_id.to_string(),
            revision: self.revision.clone(),
            computed_at: Utc::now(),
            issues: WorkspaceIssueCounts {
                live: self.issues.values().filter(|e| e.value.status.is_live()).count() as u64,
                total: self.issues.len() as u64,
                by_status: issue_counts,
                legacy_markdown: self.legacy_markdown,
            },
            areqs: WorkspaceAreqCounts {
                outstanding: areqs.iter().filter(|a| a.outstanding).count() as u64,
                total: areqs.len() as u64,
                by_status: areq_counts,
                uncarded: self.specs.values().map(|e| e.value.uncarded).sum(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_status_is_the_first_token_of_its_status_property() {
        let issue = |status: &str| {
            parse_issue(
                "issues/x.org",
                &format!(
                    "#+TITLE: A title\n* Issue\n  :PROPERTIES:\n  :status: {status}\n  :END:\n"
                ),
            )
        };
        assert_eq!(issue("open").status, WorkspaceIssueStatus::Open);
        assert_eq!(
            issue("in-progress: waiting").status,
            WorkspaceIssueStatus::InProgress
        );
        assert_eq!(issue("Filed.").status, WorkspaceIssueStatus::Filed);
        assert_eq!(
            issue("provisional (needs a repro)").status,
            WorkspaceIssueStatus::Provisional
        );
        let fixed = issue("fixed in 1234");
        assert_eq!(fixed.status, WorkspaceIssueStatus::Nonconforming);
        assert_eq!(fixed.status_text.as_deref(), Some("fixed in 1234"));
        assert_eq!(fixed.title, "A title");
        assert_eq!(fixed.name, "x");
        let untitled = parse_issue("issues/no-props.org", "no properties at all\n");
        assert_eq!(untitled.status, WorkspaceIssueStatus::Nonconforming);
        assert_eq!(untitled.title, "no-props");
    }

    #[test]
    fn areq_status_follows_the_tag_then_the_citing_milestones() {
        let plan = parse_milestones(
            "* Milestones\n** M1: Done\n   :PROPERTIES:\n   :status: completed\n   :END:\n\
             ** M2: Open\n   :PROPERTIES:\n   :status: active\n   :END:\n",
        );
        let (done, open) = (&plan[0], &plan[1]);
        assert_eq!(areq_status(None, &[]), WorkspaceAreqStatus::Approved);
        assert_eq!(
            areq_status(Some(&StatusTag::Approved), &[]),
            WorkspaceAreqStatus::Approved
        );
        assert_eq!(
            areq_status(None, &[("p", done)]),
            WorkspaceAreqStatus::Implemented
        );
        assert_eq!(
            areq_status(None, &[("p", done), ("p", open)]),
            WorkspaceAreqStatus::Planned
        );
        assert_eq!(
            areq_status(Some(&StatusTag::Proposed), &[("p", done)]),
            WorkspaceAreqStatus::Proposed
        );
        assert_eq!(
            areq_status(Some(&StatusTag::Rejected), &[]),
            WorkspaceAreqStatus::Rejected
        );
        assert_eq!(
            areq_status(Some(&StatusTag::Withdrawn), &[]),
            WorkspaceAreqStatus::Withdrawn
        );
    }

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    fn issue_file(status: &str) -> String {
        format!(
            "#+TITLE: An issue\n* Issue\n  :PROPERTIES:\n  :status: {status}\n  \
             :recorded: 2026-11-27\n  :observed_in: x @ 0\n  :area: y\n  :END:\n"
        )
    }

    /// Fleet-Capacity.md § Signal 3 over a checkout: of four milestones,
    /// the completed one, the one blocked by an incomplete dependency and the
    /// one blocked by an unknown id are not ready; the ready ones are grouped
    /// by their `:requires:`; issues count by status, and legacy `.md` issues
    /// not at all.
    #[test]
    fn ready_work_counts_ready_milestones_by_requirements_and_issues_by_status() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        write(
            root,
            "milestones/2026-11-27-Fixture.milestones.org",
            "#+TITLE: Fixture Milestones\n* Milestones\n\
             ** M1: Done\n   :PROPERTIES:\n   :status: completed\n   :depends_on: none\n   :END:\n\
             ** M2: Ready\n   :PROPERTIES:\n   :status: planned\n   :depends_on: M1\n   :END:\n\
             ** M3: Blocked\n   :PROPERTIES:\n   :status: planned\n   :depends_on: M1, M2\n   :END:\n\
             ** M4: On a Mac\n   :PROPERTIES:\n   :status: in_progress\n   :depends_on: M1\n   \
             :requires: os.macos\n   :END:\n",
        );
        // A second plan: a partially completed milestone with no
        // dependencies is ready; one depending on an id this file does not
        // define is not (M1 above is another file's); a `superseded` one is
        // not either.
        write(
            root,
            "milestones/sub/2026-11-27-Other.milestones.org",
            "* Milestones\n\
             ** O1: Half done\n   :PROPERTIES:\n   :status: partially_completed\n   :END:\n\
             ** O2: Elsewhere\n   :PROPERTIES:\n   :status: planned\n   :depends_on: M1\n   :END:\n\
             ** O3: Gone\n   :PROPERTIES:\n   :status: superseded\n   :END:\n",
        );
        for (name, status) in [
            ("2026-11-27-open", "open"),
            ("2026-11-27-open-noted", "open (narrowed to x)"),
            ("2026-11-27-claimed", "in_progress"),
            ("2026-11-27-filed", "filed"),
            ("2026-11-27-provisional", "provisional"),
            ("2026-11-27-fixed", "fixed in 1234"),
        ] {
            write(root, &format!("issues/{name}.org"), &issue_file(status));
        }
        write(root, "issues/2026-10-01-legacy.md", "# :status: open\n");

        let mut index = WorkspaceIndex::new(root);
        index.refresh();
        let ready = index.ready_work();
        assert_eq!(
            ready,
            CheckoutReadyWork {
                milestones: BTreeMap::from([(Vec::new(), 2), (vec!["os.macos".to_string()], 1),]),
                open_issues: 2,
                waiting_issues: 2,
            }
        );
        // Pure over the index: completing M2 changes nothing until a refresh.
        write(
            root,
            "milestones/2026-11-27-Fixture.milestones.org",
            "* Milestones\n** M1: Done\n   :PROPERTIES:\n   :status: completed\n   :END:\n",
        );
        assert_eq!(index.ready_work(), ready);
    }

    /// The dependency rule of Fleet-Capacity.md § Signal 3: a milestone is
    /// ready only when **every** `:depends_on:` id is completed, so one
    /// completed dependency out of two is not enough; a milestone with no
    /// dependencies is ready. Each milestone carries its own `:requires:`
    /// tag, so the groups name exactly which milestones were counted and a
    /// wrong verdict on one cannot be offset by a wrong verdict on another.
    #[test]
    fn a_milestone_is_ready_only_when_all_its_dependencies_are_completed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let plan = |d2_status: &str| {
            format!(
                "* Milestones\n\
                 ** D1: Done\n   :PROPERTIES:\n   :status: completed\n   :END:\n\
                 ** D2: Dependency\n   :PROPERTIES:\n   :status: {d2_status}\n   \
                 :requires: tag.d2\n   :END:\n\
                 ** X: Needs both\n   :PROPERTIES:\n   :status: planned\n   \
                 :depends_on: D1, D2\n   :requires: tag.both\n   :END:\n\
                 ** Z: Needs nothing\n   :PROPERTIES:\n   :status: planned\n   \
                 :requires: tag.none\n   :END:\n"
            )
        };
        let group = |tag: &str| (vec![tag.to_string()], 1);
        let rel = "milestones/deps.milestones.org";

        // D2 still planned: X waits on it; D2 itself and Z are ready.
        write(dir.path(), rel, &plan("planned"));
        let mut index = WorkspaceIndex::new(dir.path());
        index.refresh();
        assert_eq!(
            index.ready_work().milestones,
            BTreeMap::from([group("tag.d2"), group("tag.none")]),
            "one completed dependency of two does not make X ready"
        );

        // D2 completed: both of X's dependencies are, so X is ready.
        // A fresh index, so the verdict does not rest on change detection.
        write(dir.path(), rel, &plan("completed"));
        let mut index = WorkspaceIndex::new(dir.path());
        index.refresh();
        assert_eq!(
            index.ready_work().milestones,
            BTreeMap::from([group("tag.both"), group("tag.none")]),
            "with both dependencies completed X is ready"
        );
    }

    /// The `:requires:` list is a set: two spellings of one list are one group.
    #[test]
    fn ready_milestones_group_by_their_requirement_set() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(
            dir.path(),
            "milestones/p.milestones.org",
            "* Milestones\n\
             ** A1: x\n   :PROPERTIES:\n   :status: planned\n   :requires: os.linux, gpu.cuda\n   :END:\n\
             ** A2: y\n   :PROPERTIES:\n   :status: planned\n   :requires: gpu.cuda os.linux gpu.cuda\n   :END:\n",
        );
        let mut index = WorkspaceIndex::new(dir.path());
        index.refresh();
        assert_eq!(
            index.ready_work().milestones,
            BTreeMap::from([(vec!["gpu.cuda".to_string(), "os.linux".to_string()], 2)])
        );
    }

    #[test]
    fn only_level_three_headings_are_cards_and_others_count_as_uncarded() {
        let spec = parse_spec(
            "specs/x.md",
            "# T\n\n### XX-AREQ1: One `[status:approved]`\n\nBody one.\n\n\
             #### XX-AREQ2: Too deep\n\nBody.\n\n```\n### XX-AREQ3: in code\n```\n",
        );
        assert_eq!(
            spec.cards.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["XX-AREQ1"]
        );
        assert_eq!(spec.cards[0].line, 3);
        assert_eq!(spec.uncarded, 1);
    }

    #[test]
    fn cross_form_milestone_citations_and_lookup_match_without_collision() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(
            dir.path(),
            "specs/x.md",
            "# Spec\n\n## Requirements\n\n### WSIX-REQ1: First `[status:approved]`\n\nBody 1.\n\n### WSIX-REQ2: Second `[status:approved]`\n\nBody 2.\n",
        );
        write(
            dir.path(),
            "milestones/p.milestones.org",
            "* Milestones\n\n** M1: legacy citation\n   :PROPERTIES:\n   :status: in_progress\n   :END:\n   Implements WSIX-AREQ1 and OTHER-AREQ2.\n",
        );
        let mut index = WorkspaceIndex::new(dir.path());
        index.refresh();
        let list = index.areqs();
        let r1 = list.items.iter().find(|a| a.id == "WSIX-REQ1").expect("WSIX-REQ1");
        let r2 = list.items.iter().find(|a| a.id == "WSIX-REQ2").expect("WSIX-REQ2");
        assert_eq!(
            r1.milestones.len(),
            1,
            "legacy WSIX-AREQ1 citation attaches to WSIX-REQ1"
        );
        assert_eq!(r1.milestones[0].id, "M1");
        assert_eq!(
            r2.milestones.len(),
            0,
            "OTHER-AREQ2 and WSIX-AREQ1 must not match WSIX-REQ2"
        );
        assert_eq!(
            index.areq("WSIX-AREQ1").map(|d| d.areq.id),
            Some("WSIX-REQ1".into())
        );
        assert!(index.areq("WSIX-AREQ99").is_none());
    }
}
