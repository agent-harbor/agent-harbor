// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public telemetry badge shared types (`specs/Public-Telemetry-Badges.md`).
//!
//! Three groups of types live here because three crates that do not depend on
//! each other all speak them: `ah-local-db` stores them, `ah-analytics`
//! derives and rolls them up, and `ah-rest-server` serves them.
//!
//! - [`TelemetryBadgeConfig`] and [`TelemetryBadgeVisibility`]: a user's
//!   badge settings (§ "Configuration Schema"). Everything defaults to off:
//!   the badge is disabled and every category is hidden until the user opts
//!   in (§ "Privacy & Opt-In Controls").
//! - [`BadgeCommitObservation`] and [`BadgePullRequestObservation`]: one
//!   session's record of a commit or request it attributed, as validated by
//!   `ah-analytics` from the session's events and fed to the per-user ledger.
//! - [`BadgeLedgerCommit`] and [`BadgeLedgerPullRequest`]: the deduplicated
//!   per-user ledger rows (§ "Server-Side Verification & Deduplication").
//! - [`BadgeOrgExclusions`] and [`BadgeOrgInclusion`]: which organizations
//!   feed a user's badge (§ "Badge Scope Across Organizations"): every
//!   organization the user's sessions ran in, except those that opted out of
//!   badges and those the user hid from their badge.
//!
//! **Privacy.** The observation and ledger types carry `repo_fingerprint` and
//! `project_fingerprint`. Those are unsalted hashes of guessable names
//! (§ "Privacy & Redaction Rules", item 4) and are private data: they exist
//! here only as deduplication and counting keys and must never be copied into
//! any public output.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

/// Seconds in a day, the unit of the badge's rolling windows.
pub const SECONDS_PER_DAY: u64 = 86_400;

/// How far apart, in first observations, two ledger rows of one repository
/// with the same commit message may be for a row without a patch id to be
/// counted as the other's duplicate (§ "Commit & PR Deduplication Ledger",
/// "Commits without a patch id"): 14 days, inclusive.
pub const BADGE_MESSAGE_MATCH_WINDOW_SECS: u64 = 14 * SECONDS_PER_DAY;

/// The longest badge handle, in characters (a GitHub login's limit, so a
/// user can keep their forge handle).
pub const BADGE_HANDLE_MAX_CHARS: usize = 39;

/// `handle` in the one form a badge handle is stored and looked up in
/// (§ "Configuration Schema", `handle`), or `None` when it is not a handle:
/// 1 to [`BADGE_HANDLE_MAX_CHARS`] ASCII letters, digits, `-` and `_`,
/// starting with a letter or digit, lowercased. Lowercasing makes `Zah` and
/// `zah` one handle, so no user can take a look-alike of another's badge
/// address; the narrow alphabet keeps the handle a single URL path segment
/// that needs no encoding.
pub fn normalize_badge_handle(handle: &str) -> Option<String> {
    let valid = !handle.is_empty()
        && handle.len() <= BADGE_HANDLE_MAX_CHARS
        && handle.bytes().next().is_some_and(|first| first.is_ascii_alphanumeric())
        && handle
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    valid.then(|| handle.to_ascii_lowercase())
}

/// One of the badge's rolling windows (§ "Rolling Windows").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum BadgeWindow {
    /// `[now - 7 days, now]`.
    #[serde(rename = "7d")]
    Days7,
    /// `[now - 30 days, now]`.
    #[serde(rename = "30d")]
    Days30,
    /// `[now - 90 days, now]`.
    #[serde(rename = "90d")]
    Days90,
}

impl BadgeWindow {
    /// Every window, shortest first.
    pub const ALL: [BadgeWindow; 3] = [Self::Days7, Self::Days30, Self::Days90];

    /// The stable label (`7d`, `30d`, `90d`), the query-parameter and JSON
    /// spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Days7 => "7d",
            Self::Days30 => "30d",
            Self::Days90 => "90d",
        }
    }

    /// Parse a label written by [`Self::as_str`].
    pub fn parse(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|window| window.as_str() == label)
    }

    /// The window's length in seconds.
    pub fn seconds(self) -> u64 {
        let days = match self {
            Self::Days7 => 7,
            Self::Days30 => 30,
            Self::Days90 => 90,
        };
        days * SECONDS_PER_DAY
    }

    /// Whether `timestamp` (Unix seconds) lies in this window anchored at
    /// `anchor`: `[anchor - length, anchor]`, both ends inclusive.
    pub fn contains(self, anchor: u64, timestamp: u64) -> bool {
        timestamp <= anchor && timestamp >= anchor.saturating_sub(self.seconds())
    }
}

/// The badge's colour scheme (§ "Query Parameters").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BadgeTheme {
    /// The `#0B0F19` slate palette.
    Dark,
    /// The `#F8FAFC` paper palette.
    Light,
}

impl BadgeTheme {
    /// The stable label (`dark`, `light`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// Parse a label written by [`Self::as_str`].
    pub fn parse(label: &str) -> Option<Self> {
        [Self::Dark, Self::Light].into_iter().find(|theme| theme.as_str() == label)
    }
}

/// Which metric categories a user's public badge shows (§ "Configuration
/// Schema", `visibility`). Every flag defaults to `false`: a category the user
/// has not opted into is hidden, never shown by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetryBadgeVisibility {
    /// The distinct active project and repository counts (header subtitle).
    pub expose_project_and_repo_counts: bool,
    /// LLM token totals (Cards 1 and 2).
    pub expose_token_counts: bool,
    /// The cached / input / output split of the token totals (Card 1).
    pub expose_token_breakdown: bool,
    /// The agent families used (Card 2).
    pub expose_agent_families: bool,
    /// Autonomous session runs (Card 3).
    pub expose_autonomous_sessions: bool,
    /// Anti-halting recoveries (Card 3 sub-label).
    pub expose_prevented_halts: bool,
    /// Deep-research briefs and their providers (Card 4).
    pub expose_deep_research: bool,
    /// Commits, requests and line deltas (Cards 5 to 7).
    pub expose_git_throughput: bool,
    /// Tracked code, documentation and test totals (Card 8).
    pub expose_codebase_totals: bool,
}

/// A user's public badge configuration (§ "Configuration Schema
/// (`TelemetryBadgeConfig`)"), stored in `user_telemetry_badge_configs`.
///
/// [`Default`] is the configuration of every user who never saved one:
/// disabled, with no handle and every category hidden.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetryBadgeConfig {
    /// Whether the public badge is served at all. `false` by default.
    pub enabled: bool,
    /// The public handle the badge URL names; `None` until the user picks one.
    pub handle: Option<String>,
    /// The window the badge highlights when the URL names none.
    pub default_window: BadgeWindow,
    /// The theme the badge uses when the URL names none.
    pub default_theme: BadgeTheme,
    /// Count only the requests a forge webhook confirmed merged
    /// ([`BadgeLedgerPullRequest::forge_verified`], § "Optional Forge Webhook
    /// Verification"): when set, a request no webhook confirmed counts
    /// nowhere on the badge ([`Self::counts_pull_request`]). `false` by
    /// default.
    pub require_forge_verified_commits: bool,
    /// The per-category opt-ins.
    pub visibility: TelemetryBadgeVisibility,
    /// Organizations the user hid from their badge (§ "Badge Scope Across
    /// Organizations"): sessions of a hidden organization never feed the
    /// badge. Empty by default (every organization the user worked in feeds
    /// it unless that organization opted out). Kept sorted and without
    /// duplicates by [`Self::normalized_hidden_org_ids`]. Private: never part
    /// of any public output.
    pub hidden_org_ids: Vec<String>,
}

impl TelemetryBadgeConfig {
    /// [`Self::hidden_org_ids`] trimmed, without blanks, sorted and
    /// deduplicated: the form the store saves, so two saves of the same set
    /// compare equal.
    pub fn normalized_hidden_org_ids(&self) -> Vec<String> {
        self.hidden_org_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Whether `request` counts on this badge: every request of a feeding
    /// organization does, except that with
    /// [`Self::require_forge_verified_commits`] only a request a forge webhook
    /// confirmed merged does (§ "Optional Forge Webhook Verification"). A
    /// confirmed request is always `merged`, so the badge's request counters
    /// then count forge-confirmed merged requests alone.
    pub fn counts_pull_request(&self, request: &BadgeLedgerPullRequest) -> bool {
        !self.require_forge_verified_commits || request.forge_verified
    }
}

impl Default for TelemetryBadgeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            handle: None,
            default_window: BadgeWindow::Days7,
            default_theme: BadgeTheme::Dark,
            require_forge_verified_commits: false,
            visibility: TelemetryBadgeVisibility::default(),
            hidden_org_ids: Vec::new(),
        }
    }
}

/// What a session did to a pull/merge request, as the ledger records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BadgePullRequestAction {
    /// The session opened the request.
    Opened,
    /// The session pushed to or edited a request.
    Updated,
    /// The session merged the request.
    Merged,
    /// A session's checkout showed the request merged into its repository's
    /// default branch (§ "Merges observed in Git"). Like `Updated` it only
    /// changes a request the ledger already has: it marks the observer's own
    /// row merged when the observed head is one the row's user produced or
    /// last saw, and never admits a request.
    MergeObserved,
}

impl BadgePullRequestAction {
    /// The stable lowercase label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::Updated => "updated",
            Self::Merged => "merged",
            Self::MergeObserved => "merge_observed",
        }
    }
}

/// One session's attribution of one commit, validated and ready for the
/// per-user ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeCommitObservation {
    /// The session that attributed the commit.
    pub session_id: String,
    /// 64 lowercase hex characters. Private (module documentation).
    pub repo_fingerprint: String,
    /// 64 lowercase hex characters. Private (module documentation).
    pub project_fingerprint: String,
    /// The commit id (40 or 64 lowercase hex characters).
    pub commit_sha: String,
    /// The commit's blinded patch id (64 lowercase hex characters), `None`
    /// for a commit without one (a merge, an empty commit).
    pub patch_id_sha256: Option<String>,
    /// The private digest of the commit's message (64 lowercase hex
    /// characters), `None` for an empty message or a producer that predates
    /// it. Private (module documentation).
    pub message_digest_sha256: Option<String>,
    /// Added lines.
    pub lines_added: u64,
    /// Removed lines.
    pub lines_removed: u64,
    /// Net documentation line delta.
    pub doc_lines_delta: i64,
    /// When the session observed the commit, Unix seconds.
    pub observed_at: u64,
}

/// One session's attribution of an action on a pull/merge request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgePullRequestObservation {
    /// The session that acted on the request.
    pub session_id: String,
    /// 64 lowercase hex characters. Private (module documentation).
    pub repo_fingerprint: String,
    /// The forge (`github`, `gitlab`, `gitea`, `other`).
    pub forge_kind: String,
    /// The request's number (never 0).
    pub pr_number: u64,
    /// The head commit the session saw, when known.
    pub head_sha: Option<String>,
    /// What the session did.
    pub action: BadgePullRequestAction,
    /// When the session acted, Unix seconds.
    pub observed_at: u64,
}

/// A forge's signed statement that a pull/merge request was merged (§
/// "Optional Forge Webhook Verification"), reduced to what the ledger keys on.
///
/// Built from a verified GitHub `pull_request` (`closed`, `merged = true`) or
/// GitLab `merge_request` (`merge`) webhook. It confirms ledger rows that
/// Agent Harbor sessions already recorded and never creates one: a request no
/// session recorded is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeForgeMerge {
    /// The fingerprint of the request's repository, computed from the
    /// payload's canonical remote exactly as sessions compute it. 64
    /// lowercase hex characters. Private (module documentation).
    pub repo_fingerprint: String,
    /// The forge (`github` or `gitlab`).
    pub forge_kind: String,
    /// The request's number (GitHub `number`, GitLab `iid`; never 0).
    pub pr_number: u64,
    /// The head commit the forge merged (40 or 64 lowercase hex characters):
    /// a row matches only when a session of its user produced or last saw
    /// that commit.
    pub head_sha: String,
    /// When the forge merged the request, Unix seconds.
    pub merged_at: u64,
}

/// A merge the periodic detector observed in Git for one badge owner,
/// recorded in no session (`specs/Public-Telemetry-Badges.md` §2 item 2,
/// "Session-less merge observations"), reduced to what the ledger keys on.
/// It goes through the same update-only rule as a session's
/// `merge_observed`: it can only mark the owner's own row of the request
/// merged, at a head the owner's sessions produced or last saw on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeSessionLessMerge {
    /// The fingerprint of the request's repository (64 lowercase hex
    /// characters). Private (module documentation).
    pub repo_fingerprint: String,
    /// The forge label (`github`, `gitlab`, `gitea`, `other`).
    pub forge_kind: String,
    /// The request's number (never 0).
    pub pr_number: u64,
    /// The head commit the detector checked (40 or 64 lowercase hex
    /// characters).
    pub head_sha: String,
    /// When the fetch round that showed the merge confirmed it, Unix
    /// seconds (on a server, never later than the request's receipt).
    pub observed_at: u64,
}

/// A deduplicated commit of one user's ledger (`badge_attributed_commits`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BadgeLedgerCommit {
    /// The organization the row is counted under. As stored, the
    /// organization of its first recorded observation (`None` for a row an
    /// older build wrote without one); as the badge counts it, the
    /// organization of its earliest observation that feeds the badge, whose
    /// time and line counts the row then carries (§2 "Organization of a
    /// row"). Private.
    pub org_id: Option<String>,
    /// 64 lowercase hex characters. Private (module documentation).
    pub repo_fingerprint: String,
    /// 64 lowercase hex characters. Private (module documentation).
    pub project_fingerprint: String,
    /// The commit id of the most recently observed form of the commit (a
    /// rebase moves it to the rebased commit).
    pub commit_sha: String,
    /// The blinded patch id, when the commit has one.
    pub patch_id_sha256: Option<String>,
    /// The private digest of the commit's message, once any observation
    /// carried one: what [`fold_message_duplicates`] matches a
    /// row without a patch id by. Private (module documentation).
    pub message_digest_sha256: Option<String>,
    /// The session that first attributed the commit.
    pub first_session_id: String,
    /// When any session first observed the commit (any of its forms), Unix
    /// seconds. The windows count a commit at this time.
    pub first_observed_at: u64,
    /// When a session last observed the commit, Unix seconds.
    pub last_observed_at: u64,
    /// Added lines, as first observed.
    pub lines_added: u64,
    /// Removed lines, as first observed.
    pub lines_removed: u64,
    /// Net documentation line delta, as first observed.
    pub doc_lines_delta: i64,
}

/// A commit row the message rule of [`message_duplicate_groups`] can fold
/// (§ "Commit & PR Deduplication Ledger", "Commits without a patch id";
/// `specs/VCS-Activity-Metrics.md` § "Deduplication"): the badge ledger's
/// [`BadgeLedgerCommit`] and the VCS activity metrics' cached commits both
/// implement it, so the same change is recognized the same way in both.
pub trait MessageFoldRow {
    /// The rows that may match each other: a badge ledger row's
    /// `repo_fingerprint`, a VCS activity commit's family of remotes.
    fn fold_scope(&self) -> &str;
    /// The blinded patch id, when the commit has one.
    fn fold_patch_id(&self) -> Option<&str>;
    /// The private message digest, when the commit has one.
    fn fold_message_digest(&self) -> Option<&str>;
    /// The time the window of [`BADGE_MESSAGE_MATCH_WINDOW_SECS`] is
    /// measured in, Unix seconds: the badge ledger's `first_observed_at`, the
    /// VCS activity metrics' author date.
    fn fold_timestamp(&self) -> u64;
    /// The commit id, the last tie-break of the rank.
    fn fold_commit_id(&self) -> &str;
}

impl MessageFoldRow for BadgeLedgerCommit {
    fn fold_scope(&self) -> &str {
        &self.repo_fingerprint
    }

    fn fold_patch_id(&self) -> Option<&str> {
        self.patch_id_sha256.as_deref()
    }

    fn fold_message_digest(&self) -> Option<&str> {
        self.message_digest_sha256.as_deref()
    }

    fn fold_timestamp(&self) -> u64 {
        self.first_observed_at
    }

    fn fold_commit_id(&self) -> &str {
        &self.commit_sha
    }
}

/// One commit counted by the message rule ([`message_duplicate_groups`]):
/// the row that absorbed the others, and every member (itself included), in
/// the input's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageFoldGroup {
    /// The index of the absorbing row.
    pub root: usize,
    /// The indices of every row it stands for, `root` included, ascending.
    pub members: Vec<usize>,
}

/// Group the rows the message rule counts as one commit (§ "Commit & PR
/// Deduplication Ledger", "Commits without a patch id"), one group per
/// commit counted, in the input's order of their absorbing rows.
///
/// A row with no patch id (one recorded before patch ids existed, a merge,
/// an empty commit, a commit whose patch id could not be read) cannot be
/// matched by change, so it is matched by message: it is a duplicate of
/// another row of the same [`MessageFoldRow::fold_scope`] with the same
/// message digest whose [`MessageFoldRow::fold_timestamp`] is at most
/// [`BADGE_MESSAGE_MATCH_WINDOW_SECS`] away from its own, and that ranks
/// before it. Rows rank by having a patch id (those first: their change is
/// already deduplicated by it), then by timestamp, then by commit id. Of the
/// candidates, the first in rank absorbs the row; a row absorbed by a row
/// that is itself absorbed belongs to that row's absorber, so a chain of
/// duplicates counts once. A row with a patch id is never absorbed, and a
/// row without a digest neither absorbs nor is absorbed: it counts once on
/// its own.
pub fn message_duplicate_groups<T: MessageFoldRow>(rows: &[T]) -> Vec<MessageFoldGroup> {
    fn rank<T: MessageFoldRow>(row: &T) -> (bool, u64, &str) {
        (
            row.fold_patch_id().is_none(),
            row.fold_timestamp(),
            row.fold_commit_id(),
        )
    }

    // Rows that can match by message, by scope and digest, best rank first.
    let mut groups: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        if let Some(digest) = row.fold_message_digest() {
            groups.entry((row.fold_scope(), digest)).or_default().push(index);
        }
    }
    // The row that absorbs each row, if any. It always ranks strictly
    // before the row it absorbs, so following absorbers terminates.
    let mut absorber: Vec<Option<usize>> = vec![None; rows.len()];
    for members in groups.values_mut() {
        members.sort_by(|a, b| rank(&rows[*a]).cmp(&rank(&rows[*b])));
        for (position, &index) in members.iter().enumerate() {
            let row = &rows[index];
            if row.fold_patch_id().is_some() {
                continue;
            }
            absorber[index] = members[..position].iter().copied().find(|&candidate| {
                rows[candidate].fold_timestamp().abs_diff(row.fold_timestamp())
                    <= BADGE_MESSAGE_MATCH_WINDOW_SECS
            });
        }
    }
    let root = |mut index: usize| {
        while let Some(next) = absorber[index] {
            index = next;
        }
        index
    };

    let mut members_of: HashMap<usize, Vec<usize>> = HashMap::new();
    for index in 0..rows.len() {
        members_of.entry(root(index)).or_default().push(index);
    }
    (0..rows.len())
        .filter(|index| absorber[*index].is_none())
        .map(|index| MessageFoldGroup {
            root: index,
            members: members_of.remove(&index).unwrap_or_else(|| vec![index]),
        })
        .collect()
}

/// Fold the rows of one user's ledger that the message rule counts as one
/// commit ([`message_duplicate_groups`], over each row's
/// `repo_fingerprint` and `first_observed_at`), returning one row per commit
/// counted, in the input's order.
///
/// The folded row is the absorbing row, read as if it had seen every
/// observation of what it absorbed, like a patch-id merge: the earliest
/// first and latest last observation times, and the line counts, first
/// session and organization of the member observed first (ties go to the
/// higher-ranked member). The ledger itself keeps every row, so the rule is
/// applied anew at every evaluation and a row a later observation gives a
/// digest or patch id is matched from then on.
pub fn fold_message_duplicates(commits: &[BadgeLedgerCommit]) -> Vec<BadgeLedgerCommit> {
    fn rank(commit: &BadgeLedgerCommit) -> (bool, u64, &str) {
        (
            commit.patch_id_sha256.is_none(),
            commit.first_observed_at,
            commit.commit_sha.as_str(),
        )
    }

    message_duplicate_groups(commits)
        .into_iter()
        .map(|group| {
            let commit = &commits[group.root];
            let mut folded = commit.clone();
            let earliest = group
                .members
                .iter()
                .map(|&member| &commits[member])
                .min_by(|a, b| {
                    a.first_observed_at
                        .cmp(&b.first_observed_at)
                        .then_with(|| rank(a).cmp(&rank(b)))
                })
                .unwrap_or(commit);
            folded.first_observed_at = earliest.first_observed_at;
            folded.last_observed_at = group
                .members
                .iter()
                .map(|&member| commits[member].last_observed_at)
                .max()
                .unwrap_or(commit.last_observed_at);
            folded.lines_added = earliest.lines_added;
            folded.lines_removed = earliest.lines_removed;
            folded.doc_lines_delta = earliest.doc_lines_delta;
            folded.first_session_id = earliest.first_session_id.clone();
            folded.org_id = earliest.org_id.clone();
            folded
        })
        .collect()
}

/// The ledger state of a request (`opened` | `merged`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BadgePullRequestStatus {
    /// Opened by a session and not (yet) seen merged.
    Opened,
    /// Merged by a session, or confirmed merged by the forge (M3).
    Merged,
}

impl BadgePullRequestStatus {
    /// The stable lowercase label, the `status` column's value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::Merged => "merged",
        }
    }

    /// Parse a label written by [`Self::as_str`].
    pub fn parse(label: &str) -> Option<Self> {
        match label {
            "opened" => Some(Self::Opened),
            "merged" => Some(Self::Merged),
            _ => None,
        }
    }
}

/// A deduplicated request of one user's ledger (`badge_attributed_prs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BadgeLedgerPullRequest {
    /// The organization the row is counted under, as on
    /// [`BadgeLedgerCommit::org_id`]. Private.
    pub org_id: Option<String>,
    /// 64 lowercase hex characters. Private (module documentation).
    pub repo_fingerprint: String,
    /// The forge (`github`, `gitlab`, `gitea`, `other`).
    pub forge_kind: String,
    /// The request's number.
    pub pr_number: u64,
    /// The session that first opened or merged the request.
    pub first_session_id: String,
    /// The most recently observed head commit, when one was seen.
    pub latest_head_sha: Option<String>,
    /// The request's ledger state.
    pub status: BadgePullRequestStatus,
    /// Whether a forge webhook confirmed the merge ([`BadgeForgeMerge`]);
    /// `false` until then. A confirmed row is always `merged`.
    pub forge_verified: bool,
    /// When a session first opened it, Unix seconds.
    pub opened_at: Option<u64>,
    /// The earliest time a session merged it or the forge reported it
    /// merged, Unix seconds.
    pub merged_at: Option<u64>,
}

/// The organizations whose sessions do not feed one user's badge (§ "Badge
/// Scope Across Organizations"): those that opted out of badges, and those
/// the user hid from their badge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BadgeOrgExclusions {
    org_ids: BTreeSet<String>,
}

impl BadgeOrgExclusions {
    /// The union of the organizations that opted out and the ones the user
    /// hid.
    pub fn new<'a>(
        opted_out: impl IntoIterator<Item = &'a str>,
        hidden: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        Self {
            org_ids: opted_out.into_iter().chain(hidden).map(str::to_string).collect(),
        }
    }

    /// Whether sessions and ledger rows of `org_id` feed the badge. A row
    /// with no recorded organization (`None`) feeds nothing: it cannot be
    /// shown to belong to a feeding organization.
    pub fn feeds(&self, org_id: Option<&str>) -> bool {
        org_id.is_some_and(|org| !self.org_ids.contains(org))
    }

    /// The excluded organizations, sorted.
    pub fn org_ids(&self) -> impl Iterator<Item = &str> {
        self.org_ids.iter().map(String::as_str)
    }
}

/// One organization in the list a user's badge settings show (§ "Badge Scope
/// Across Organizations", "included organizations"): whether its sessions
/// feed the badge, and if not, why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BadgeOrgInclusion {
    /// The organization. Private: shown only to the user, never publicly.
    pub org_id: String,
    /// The organization opted out of badges: none of its sessions feed any
    /// badge, whatever the user chooses.
    pub opted_out: bool,
    /// The user hid it from their badge.
    pub hidden: bool,
    /// The user had sessions in it and is no longer a member of it (the
    /// hosted plane's memberships). Their sessions there still feed the badge
    /// unless the organization opted out or the user hid it. Always `false`
    /// where the deployment knows no memberships (a single-database
    /// deployment); absent from what an older build stored or sent.
    #[serde(default)]
    pub former_member: bool,
}

impl BadgeOrgInclusion {
    /// Whether the organization's sessions feed the user's badge.
    pub fn included(&self) -> bool {
        !self.opted_out && !self.hidden
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_handles_normalize_to_one_lowercase_url_segment() {
        assert_eq!(normalize_badge_handle("zah").as_deref(), Some("zah"));
        assert_eq!(
            normalize_badge_handle("Zah_1-x").as_deref(),
            Some("zah_1-x")
        );
        let longest = "a".repeat(BADGE_HANDLE_MAX_CHARS);
        assert_eq!(normalize_badge_handle(&longest), Some(longest.clone()));
        for refused in [
            "",
            "-zah",
            "_zah",
            "za h",
            "zah/x",
            "zah.svg",
            "z\u{e9}",
            "<zah>",
            "zah\n",
            &"a".repeat(BADGE_HANDLE_MAX_CHARS + 1),
        ] {
            assert_eq!(normalize_badge_handle(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn forge_verified_requirement_narrows_the_counted_requests() {
        let request = |status, forge_verified| BadgeLedgerPullRequest {
            org_id: None,
            repo_fingerprint: "a".repeat(64),
            forge_kind: "github".into(),
            pr_number: 7,
            first_session_id: "s".into(),
            latest_head_sha: None,
            status,
            forge_verified,
            opened_at: Some(1),
            merged_at: None,
        };
        let opened = request(BadgePullRequestStatus::Opened, false);
        let merged = request(BadgePullRequestStatus::Merged, false);
        let confirmed = request(BadgePullRequestStatus::Merged, true);
        let default = TelemetryBadgeConfig::default();
        assert!(!default.require_forge_verified_commits);
        for counted in [&opened, &merged, &confirmed] {
            assert!(default.counts_pull_request(counted), "{counted:?}");
        }
        let strict = TelemetryBadgeConfig {
            require_forge_verified_commits: true,
            ..TelemetryBadgeConfig::default()
        };
        assert!(!strict.counts_pull_request(&opened));
        assert!(!strict.counts_pull_request(&merged));
        assert!(strict.counts_pull_request(&confirmed));
    }

    #[test]
    fn config_defaults_off_with_every_category_hidden() {
        let config = TelemetryBadgeConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.handle, None);
        assert_eq!(config.visibility, TelemetryBadgeVisibility::default());
        let json = serde_json::to_value(config.visibility).expect("json");
        let flags = json.as_object().expect("object");
        assert_eq!(flags.len(), 9, "the spec's nine categories");
        assert!(flags.values().all(|flag| flag == false));
        // A partial document (an older client) leaves the rest off.
        let parsed: TelemetryBadgeConfig =
            serde_json::from_str(r#"{"enabled":true,"visibility":{"expose_deep_research":true}}"#)
                .expect("parse");
        assert!(parsed.enabled);
        assert!(parsed.visibility.expose_deep_research);
        assert!(!parsed.visibility.expose_git_throughput);
        assert!(parsed.hidden_org_ids.is_empty(), "no organization hidden");
    }

    #[test]
    fn org_exclusions_and_hidden_org_normalization() {
        let exclusions = BadgeOrgExclusions::new(["org-opted-out"], ["org-hidden"]);
        assert!(exclusions.feeds(Some("org-a")));
        assert!(!exclusions.feeds(Some("org-opted-out")));
        assert!(!exclusions.feeds(Some("org-hidden")));
        assert!(
            !exclusions.feeds(None),
            "an unrecorded organization feeds nothing"
        );
        assert_eq!(
            exclusions.org_ids().collect::<Vec<_>>(),
            vec!["org-hidden", "org-opted-out"]
        );
        let config = TelemetryBadgeConfig {
            hidden_org_ids: vec![" b ".into(), "a".into(), "".into(), "b".into()],
            ..TelemetryBadgeConfig::default()
        };
        assert_eq!(config.normalized_hidden_org_ids(), vec!["a", "b"]);
        let listed = BadgeOrgInclusion {
            org_id: "a".into(),
            opted_out: false,
            hidden: true,
            former_member: false,
        };
        assert!(!listed.included());
    }

    #[test]
    fn windows_are_inclusive_and_round_trip() {
        let anchor = 100 * SECONDS_PER_DAY;
        let week = BadgeWindow::Days7;
        assert!(week.contains(anchor, anchor));
        assert!(week.contains(anchor, anchor - 7 * SECONDS_PER_DAY));
        assert!(!week.contains(anchor, anchor - 7 * SECONDS_PER_DAY - 1));
        assert!(!week.contains(anchor, anchor + 1), "the future is outside");
        for window in BadgeWindow::ALL {
            assert_eq!(BadgeWindow::parse(window.as_str()), Some(window));
            let json = serde_json::to_string(&window).expect("json");
            assert_eq!(json, format!("\"{}\"", window.as_str()));
        }
        assert_eq!(BadgeTheme::parse("light"), Some(BadgeTheme::Light));
        assert_eq!(BadgeTheme::parse("sepia"), None);
    }
}
