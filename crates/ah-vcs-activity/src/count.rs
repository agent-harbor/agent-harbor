// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The counting rules over what a pass read (`specs/VCS-Activity-Metrics.md`
//! § "Counting rules"): families, changes, representatives and the series.
//! Pure: no Git and no database, so every rule is checked on its own.
//!
//! 1. **Families.** Remotes that share a root commit are one family (a fork
//!    and its upstream); deduplication runs within a family.
//! 2. **Changes.** The non-merge commits of a family reachable in the
//!    window, merged by blinded patch id, then folded by the badges' message
//!    rule ([`ah_domain_types::telemetry_badge::message_duplicate_groups`])
//!    with the author date as the timestamp.
//! 3. **Representative.** A change's commit with the earliest author date,
//!    then the smallest commit id; its author, author date and lines are the
//!    change's. Its remote (the `repo` label) is, among the family's remotes
//!    whose branches reach the change, one whose default branch reaches it,
//!    else any; ties by the smallest canonical form.
//! 4. **Merges** are counted per author in their own series, deduplicated by
//!    commit id.
//! 5. **Author labels** ([`AuthorPolicy`]): the representative's author is
//!    labelled after deduplication, so an author whose label is not exported
//!    (`unresolved-authors = "drop"`, `include-authors`, `exclude-authors`)
//!    is still deduplicated against and never moves a change to another
//!    author. The representative's features (its signing key, the forge
//!    accounts of its no-reply addresses, its email after `.mailmap`) are
//!    resolved through the author registry ([`crate::registry`], VAM-M3): a
//!    registered author is labelled by its author key, an unregistered one
//!    per `unresolved-authors` (`"other"` folds every unknown author of a
//!    repository into the one label `_unresolved`). A counted commit whose
//!    features name two authors is an identity conflict. Every unregistered
//!    author is also listed with one sample commit ([`UnresolvedAuthor`]),
//!    for the forge import (VAM-M4) to ask the forge about.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use ah_config_types::vcs_activity_metrics::UnresolvedAuthors;
use ah_domain_types::telemetry_badge::{BadgeWindow, MessageFoldRow, message_duplicate_groups};

use crate::identity::SigningKey;
use crate::mailmap::Mailmap;
use crate::registry::{CommitFeatures, Registry};
use crate::report::{ChangeKind, IdentityConflict, LineCounts};

/// Seconds in a day.
const DAY: u64 = 86_400;

/// How far after the pass's `now` an author date may be and still count
/// (as `now`): clocks of the machines that commit drift (rule 7 of "Which
/// commits").
pub const FUTURE_SLACK_SECS: u64 = DAY;

/// One counted remote as a pass walked it.
#[derive(Debug, Clone, Default)]
pub struct CountedRemote {
    /// Its canonical form, the `repo` label.
    pub repo: String,
    /// The commits reachable from its branch tips in the walk.
    pub reachable: BTreeSet<String>,
    /// The commits reachable from its default branch's tip.
    pub default_reach: BTreeSet<String>,
    /// Its root commits (`rev-list --max-parents=0` over its tips).
    pub roots: BTreeSet<String>,
    /// Its `.mailmap` at the default-branch tip.
    pub mailmap: Mailmap,
}

/// What a pass knows of one commit (the cache's row).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitFacts {
    /// The commit id.
    pub commit_id: String,
    /// `%an`, before `.mailmap`.
    pub author_name: String,
    /// `%ae`, before `.mailmap`.
    pub author_email: String,
    /// `%at`, Unix seconds.
    pub author_date: i64,
    /// The number of parents.
    pub parents: i64,
    /// The blinded patch id.
    pub patch_id: Option<String>,
    /// The message digest.
    pub message_digest: Option<String>,
    /// The lines per file type.
    pub lines: LineCounts,
    /// `diff_too_large` when the commit is counted without lines.
    pub skipped: Option<String>,
    /// The signing key parsed from the commit's signature, if signed.
    pub signing_key: Option<SigningKey>,
}

/// The counts of one pass, before rendering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    /// `ah_vcs_author_commits` by `(repo, author, window)`.
    pub commits: BTreeMap<(String, String, BadgeWindow), u64>,
    /// `ah_vcs_author_lines` by `(repo, author, file_type, change, window)`.
    pub lines: BTreeMap<(String, String, String, ChangeKind, BadgeWindow), u64>,
    /// `ah_vcs_author_merges` by `(repo, author, window)`.
    pub merges: BTreeMap<(String, String, BadgeWindow), u64>,
    /// Changes counted without lines because their diff was too large.
    pub diff_too_large: u64,
    /// Counted commits (changes' representatives and merges) whose features
    /// named two authors (`ah_vcs_activity_identity_conflicts`).
    pub identity_conflicts: u64,
    /// Those commits, at most [`MAX_LISTED_CONFLICTS`] of them.
    pub conflicts: Vec<IdentityConflict>,
    /// The counted commits' authors the registry did not resolve, by
    /// (mailmapped, normalized) email, at most [`MAX_UNRESOLVED_AUTHORS`];
    /// never exported.
    pub unresolved: BTreeMap<String, UnresolvedAuthor>,
}

/// An author a pass could not resolve: what the forge import asks the forge
/// about (`specs/VCS-Activity-Metrics.md` § "Forge import", "when a pass
/// finds an unknown email").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnresolvedAuthor {
    /// The email after `.mailmap`, normalized.
    pub email: String,
    /// The `repo` label of the first counted commit seen with it.
    pub repo: String,
    /// That commit (the sample a forge is asked about).
    pub commit_id: String,
    /// The email as that commit carries it, before `.mailmap`.
    pub raw_email: String,
    /// How many counted commits carry it (the import asks about the most
    /// active first).
    pub commits: u64,
}

/// The most unresolved authors a pass lists: bounded like the conflicts, so
/// a repository with thousands of contributors cannot grow the list without
/// end (the import asks at most `forge-import-max-requests` a run anyway).
pub const MAX_UNRESOLVED_AUTHORS: usize = 10_000;

/// The most identity conflicts a pass lists (the count is exact): enough to
/// find the features to fix, bounded so a misconfigured registry cannot
/// grow the stored report without end.
pub const MAX_LISTED_CONFLICTS: usize = 1000;

/// The label of an author with no registry entry:
/// the normalized email (trimmed, lowercased) when it is made of RFC 5322
/// `atext` characters, `@` and `.` and at most 254 bytes, else `_invalid`
/// (`specs/VCS-Activity-Metrics.md` § "Label value";
/// <https://www.rfc-editor.org/rfc/rfc5322#section-3.2.3>).
pub fn author_label(email: &str) -> String {
    let normalized = email.trim().to_lowercase();
    let atext = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-/=?^_`{|}~".contains(c);
    let valid = !normalized.is_empty()
        && normalized.len() <= 254
        && normalized.chars().all(|c| atext(c) || c == '@' || c == '.');
    if valid {
        normalized
    } else {
        "_invalid".to_string()
    }
}

/// The label of every unresolved author under
/// `unresolved-authors = "other"`.
pub const UNRESOLVED_LABEL: &str = "_unresolved";

/// How the author globs match: `*`, `?` and `[…]` match any character, `/`
/// included (an email's local part may hold one), case-sensitively over the
/// label (labels are lowercase).
const AUTHOR_GLOB_MATCH: glob::MatchOptions = glob::MatchOptions {
    case_sensitive: true,
    require_literal_separator: false,
    require_literal_leading_dot: false,
};

/// Which author labels a pass exports (the author registry,
/// `unresolved-authors`, `include-authors`, `exclude-authors`; spec
/// § "Label value" and § "Privacy and export controls").
#[derive(Debug, Clone)]
pub struct AuthorPolicy {
    unresolved: UnresolvedAuthors,
    include: Vec<glob::Pattern>,
    exclude: Vec<glob::Pattern>,
    registry: Arc<Registry>,
}

impl Default for AuthorPolicy {
    /// Every author, by email (the defaults).
    fn default() -> Self {
        Self {
            unresolved: UnresolvedAuthors::Email,
            include: Vec::new(),
            exclude: Vec::new(),
            registry: Arc::default(),
        }
    }
}

impl AuthorPolicy {
    /// The policy of the three keys. A malformed glob is an error.
    pub fn new(
        unresolved: UnresolvedAuthors,
        include: &[String],
        exclude: &[String],
    ) -> anyhow::Result<Self> {
        let compile = |patterns: &[String]| -> anyhow::Result<Vec<glob::Pattern>> {
            patterns
                .iter()
                .map(|pattern| {
                    glob::Pattern::new(pattern)
                        .map_err(|error| anyhow::anyhow!("author pattern {pattern:?}: {error}"))
                })
                .collect()
        };
        Ok(Self {
            unresolved,
            include: compile(include)?,
            exclude: compile(exclude)?,
            registry: Arc::default(),
        })
    }

    /// This policy resolving authors through `registry`.
    pub fn with_registry(mut self, registry: Arc<Registry>) -> Self {
        self.registry = registry;
        self
    }

    /// The registry authors are resolved through.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// The exported label of an unregistered author whose (mailmapped)
    /// email is `email`, or `None` when the author is not exported
    /// ([`Self::label_of`] with no registered author).
    pub fn label(&self, email: &str) -> Option<String> {
        self.label_of(None, email)
    }

    /// The exported label of an author: `registered` (its author key) when
    /// the registry resolved it, else per `unresolved-authors` from its
    /// (mailmapped) `email`; `None` when the author is not exported.
    /// `include-authors` and `exclude-authors` match the label (an author
    /// key, an email, or `_unresolved` under `other`); an empty include list
    /// includes everyone, as `["*"]` does.
    pub fn label_of(&self, registered: Option<&str>, email: &str) -> Option<String> {
        let label = match (registered, self.unresolved) {
            (Some(key), _) => key.to_string(),
            (None, UnresolvedAuthors::Email) => author_label(email),
            (None, UnresolvedAuthors::Other) => UNRESOLVED_LABEL.to_string(),
            (None, UnresolvedAuthors::Drop) => return None,
        };
        let included = self.include.is_empty()
            || self.include.iter().any(|p| p.matches_with(&label, AUTHOR_GLOB_MATCH));
        let excluded = self.exclude.iter().any(|p| p.matches_with(&label, AUTHOR_GLOB_MATCH));
        (included && !excluded).then_some(label)
    }
}

/// The date a commit counts at, or `None` when it is not counted: dates up
/// to [`FUTURE_SLACK_SECS`] after `now` count as `now`; later ones and
/// dates before the epoch are not counted.
pub fn counted_date(author_date: i64, now: u64) -> Option<u64> {
    let date = u64::try_from(author_date).ok()?;
    if date > now.saturating_add(FUTURE_SLACK_SECS) {
        return None;
    }
    Some(date.min(now))
}

/// A row of the message fold: a patch-id group (by its earliest member) or a
/// commit without a patch id.
struct FoldRow<'a> {
    family: &'a str,
    patch_id: Option<&'a str>,
    digest: Option<&'a str>,
    date: u64,
    commit_id: &'a str,
}

impl MessageFoldRow for FoldRow<'_> {
    fn fold_scope(&self) -> &str {
        self.family
    }

    fn fold_patch_id(&self) -> Option<&str> {
        self.patch_id
    }

    fn fold_message_digest(&self) -> Option<&str> {
        self.digest
    }

    fn fold_timestamp(&self) -> u64 {
        self.date
    }

    fn fold_commit_id(&self) -> &str {
        self.commit_id
    }
}

/// The family of each remote (by index): the smallest `repo` of the remotes
/// it shares a root commit with, transitively.
fn families(remotes: &[CountedRemote]) -> Vec<String> {
    let mut parent: Vec<usize> = (0..remotes.len()).collect();
    fn find(parent: &mut [usize], mut index: usize) -> usize {
        while parent[index] != index {
            parent[index] = parent[parent[index]];
            index = parent[index];
        }
        index
    }
    let mut owner_of_root: HashMap<&str, usize> = HashMap::new();
    for (index, remote) in remotes.iter().enumerate() {
        for root in &remote.roots {
            match owner_of_root.get(root.as_str()) {
                Some(&other) => {
                    let (a, b) = (find(&mut parent, index), find(&mut parent, other));
                    parent[a.max(b)] = a.min(b);
                }
                None => {
                    owner_of_root.insert(root, index);
                }
            }
        }
    }
    let mut name: HashMap<usize, String> = HashMap::new();
    for (index, remote) in remotes.iter().enumerate() {
        let root = find(&mut parent, index);
        let entry = name.entry(root).or_insert_with(|| remote.repo.clone());
        if remote.repo < *entry {
            *entry = remote.repo.clone();
        }
    }
    (0..remotes.len())
        .map(|index| name[&find(&mut parent, index)].clone())
        .collect()
}

/// Count one pass at `now`: `remotes` as walked, `commits` the facts read of
/// their commits (a reachable commit with no facts is not counted: it is
/// pending, so the series are lower bounds), each change's author labelled
/// by `authors` (a change whose author is not exported is still a change:
/// it is deduplicated, then left out).
pub fn count(
    now: u64,
    remotes: &[CountedRemote],
    commits: &HashMap<String, CommitFacts>,
    authors: &AuthorPolicy,
) -> Counts {
    let family_of = families(remotes);
    let horizon = BadgeWindow::Days90;
    // The counted commits of each family, and the remotes reaching each.
    let mut family_commits: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut reached_by: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, remote) in remotes.iter().enumerate() {
        for commit in &remote.reachable {
            let Some(facts) = commits.get(commit) else {
                continue;
            };
            let Some(date) = counted_date(facts.author_date, now) else {
                continue;
            };
            if !horizon.contains(now, date) {
                continue;
            }
            family_commits.entry(family_of[index].as_str()).or_default().insert(commit);
            reached_by.entry(commit.as_str()).or_default().push(index);
        }
    }
    let date_of = |commit: &str| -> u64 {
        commits
            .get(commit)
            .and_then(|facts| counted_date(facts.author_date, now))
            .unwrap_or_default()
    };
    // The remote a set of commits is counted under (rule 3).
    let remote_of = |members: &[&str]| -> usize {
        let mut candidates: BTreeSet<usize> = BTreeSet::new();
        for member in members {
            candidates.extend(reached_by.get(member).into_iter().flatten().copied());
        }
        let by_default: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|&index| members.iter().any(|m| remotes[index].default_reach.contains(*m)))
            .collect();
        let pool = if by_default.is_empty() {
            candidates.into_iter().collect::<Vec<_>>()
        } else {
            by_default
        };
        pool.into_iter()
            .min_by(|a, b| remotes[*a].repo.cmp(&remotes[*b].repo))
            .unwrap_or(0)
    };
    // The label of a counted commit's author, resolved from its features
    // (the email after the counted remote's `.mailmap`); a conflict is
    // counted, and listed while the list has room.
    let mut identity_conflicts = 0u64;
    let mut conflicts: Vec<IdentityConflict> = Vec::new();
    let mut unresolved: BTreeMap<String, UnresolvedAuthor> = BTreeMap::new();
    let mut label_of = |facts: &CommitFacts, remote: usize| -> Option<String> {
        let email = remotes[remote].mailmap.email(&facts.author_name, &facts.author_email);
        let features = CommitFeatures::new(&facts.author_email, &email, facts.signing_key.clone());
        let resolution = authors.registry().resolve(&features);
        if resolution.author.is_none() && !features.email.is_empty() {
            let room = unresolved.len() < MAX_UNRESOLVED_AUTHORS;
            match unresolved.get_mut(&features.email) {
                Some(known) => known.commits += 1,
                None if room => {
                    unresolved.insert(
                        features.email.clone(),
                        UnresolvedAuthor {
                            email: features.email.clone(),
                            repo: remotes[remote].repo.clone(),
                            commit_id: facts.commit_id.clone(),
                            raw_email: facts.author_email.trim().to_string(),
                            commits: 1,
                        },
                    );
                }
                None => {}
            }
        }
        if let (Some((author, kind)), Some((other, other_kind))) =
            (&resolution.author, &resolution.conflict)
        {
            identity_conflicts += 1;
            if conflicts.len() < MAX_LISTED_CONFLICTS {
                conflicts.push(IdentityConflict {
                    repo: remotes[remote].repo.clone(),
                    commit_id: facts.commit_id.clone(),
                    author: author.clone(),
                    decided_by: kind.as_str().to_string(),
                    other_author: other.clone(),
                    other_feature: other_kind.as_str().to_string(),
                });
            }
        }
        authors.label_of(
            resolution.author.as_ref().map(|(key, _)| key.as_str()),
            &email,
        )
    };

    let mut counts = Counts::default();
    let mut pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut line_keys: BTreeSet<(String, String, String, ChangeKind)> = BTreeSet::new();
    for (family, members) in &family_commits {
        // Merges: their own series, by commit id.
        let (merges, changes): (Vec<&str>, Vec<&str>) =
            members.iter().copied().partition(|commit| commits[*commit].parents > 1);
        for merge in merges {
            let facts = &commits[merge];
            let remote = remote_of(&[merge]);
            let Some(author) = label_of(facts, remote) else {
                continue;
            };
            let key = (remotes[remote].repo.clone(), author);
            for window in BadgeWindow::ALL {
                if window.contains(now, date_of(merge)) {
                    *counts.merges.entry((key.0.clone(), key.1.clone(), window)).or_default() += 1;
                }
            }
            pairs.insert(key);
        }
        // Patch-id groups, each represented in the fold by its earliest
        // member; commits without a patch id stand alone.
        let mut by_patch: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut alone: Vec<&str> = Vec::new();
        for commit in changes {
            match commits[commit].patch_id.as_deref() {
                Some(patch) => by_patch.entry(patch).or_default().push(commit),
                None => alone.push(commit),
            }
        }
        fn earliest<'c>(group: &[&'c str], date_of: &dyn Fn(&str) -> u64) -> &'c str {
            group
                .iter()
                .copied()
                .min_by(|a, b| date_of(a).cmp(&date_of(b)).then_with(|| a.cmp(b)))
                .unwrap_or_default()
        }
        let mut groups: Vec<Vec<&str>> = by_patch.into_values().collect();
        groups.extend(alone.into_iter().map(|commit| vec![commit]));
        let rows: Vec<FoldRow<'_>> = groups
            .iter()
            .map(|group| {
                let first = earliest(group, &date_of);
                let facts = &commits[first];
                FoldRow {
                    family,
                    patch_id: facts.patch_id.as_deref(),
                    digest: facts.message_digest.as_deref(),
                    date: date_of(first),
                    commit_id: first,
                }
            })
            .collect();
        for folded in message_duplicate_groups(&rows) {
            let members: Vec<&str> =
                folded.members.iter().flat_map(|&row| groups[row].iter().copied()).collect();
            let representative = earliest(&members, &date_of);
            let facts = &commits[representative];
            let remote = remote_of(&members);
            let repo = remotes[remote].repo.clone();
            if facts.skipped.as_deref() == Some("diff_too_large") {
                counts.diff_too_large += 1;
            }
            let Some(author) = label_of(facts, remote) else {
                continue;
            };
            let date = date_of(representative);
            for (file_type, kinds) in &facts.lines.0 {
                for kind in ChangeKind::ALL {
                    if kinds.get(kind) > 0 {
                        line_keys.insert((repo.clone(), author.clone(), file_type.clone(), kind));
                    }
                }
            }
            for window in BadgeWindow::ALL {
                if !window.contains(now, date) {
                    continue;
                }
                *counts.commits.entry((repo.clone(), author.clone(), window)).or_default() += 1;
                for (file_type, kinds) in &facts.lines.0 {
                    for kind in ChangeKind::ALL {
                        let value = kinds.get(kind);
                        if value > 0 {
                            *counts
                                .lines
                                .entry((
                                    repo.clone(),
                                    author.clone(),
                                    file_type.clone(),
                                    kind,
                                    window,
                                ))
                                .or_default() += value;
                        }
                    }
                }
            }
            pairs.insert((repo, author));
        }
    }
    counts.identity_conflicts = identity_conflicts;
    counts.conflicts = conflicts;
    counts.unresolved = unresolved;
    // Zeros: every active pair has all three windows; every line series of
    // a pair has all three windows.
    for (repo, author) in &pairs {
        for window in BadgeWindow::ALL {
            counts.commits.entry((repo.clone(), author.clone(), window)).or_default();
            counts.merges.entry((repo.clone(), author.clone(), window)).or_default();
        }
    }
    for (repo, author, file_type, kind) in line_keys {
        for window in BadgeWindow::ALL {
            counts
                .lines
                .entry((
                    repo.clone(),
                    author.clone(),
                    file_type.clone(),
                    kind,
                    window,
                ))
                .or_default();
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn author_labels_are_normalized_emails_or_invalid() {
        assert_eq!(author_label(" Alice@Example.COM "), "alice@example.com");
        assert_eq!(author_label("a+b_c@x.io"), "a+b_c@x.io");
        assert_eq!(author_label("a b@x.io"), "_invalid");
        assert_eq!(author_label("\"quoted\"@x.io"), "_invalid");
        assert_eq!(author_label(""), "_invalid");
        assert_eq!(
            author_label(&format!("{}@x.io", "a".repeat(260))),
            "_invalid"
        );
    }

    #[test]
    fn the_author_policy_labels_drops_and_filters() {
        let policy = |unresolved, include: &[&str], exclude: &[&str]| {
            let strings = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            AuthorPolicy::new(unresolved, &strings(include), &strings(exclude)).expect("valid")
        };
        let email = policy(UnresolvedAuthors::Email, &["*"], &["bot@*"]);
        assert_eq!(email.label("Alice@X.io").as_deref(), Some("alice@x.io"));
        assert_eq!(email.label("bot@x.io"), None);
        assert_eq!(email.label("a/b@x.io").as_deref(), Some("a/b@x.io"));
        let other = policy(UnresolvedAuthors::Other, &["*"], &[]);
        assert_eq!(other.label("alice@x.io").as_deref(), Some(UNRESOLVED_LABEL));
        assert_eq!(
            policy(UnresolvedAuthors::Drop, &["*"], &[]).label("alice@x.io"),
            None
        );
        let acme = policy(UnresolvedAuthors::Email, &["*@acme.io"], &[]);
        assert_eq!(acme.label("bob@x.io"), None);
        assert_eq!(acme.label("bob@acme.io").as_deref(), Some("bob@acme.io"));
        assert!(AuthorPolicy::new(UnresolvedAuthors::Email, &["[a".into()], &[]).is_err());
    }

    #[test]
    fn dates_a_day_ahead_count_as_now_and_later_ones_not_at_all() {
        assert_eq!(counted_date(100, 1_000), Some(100));
        assert_eq!(counted_date(1_000 + 3_600, 1_000), Some(1_000));
        assert_eq!(counted_date(1_000 + 86_401, 1_000), None);
        assert_eq!(counted_date(-5, 1_000), None);
    }

    #[test]
    fn remotes_sharing_a_root_are_one_family() {
        let remote = |repo: &str, roots: &[&str]| CountedRemote {
            repo: repo.into(),
            roots: roots.iter().map(|r| r.to_string()).collect(),
            ..CountedRemote::default()
        };
        let names = families(&[
            remote("github.com/z/upstream", &["r1"]),
            remote("github.com/a/fork", &["r1"]),
            remote("github.com/m/other", &["r2"]),
            remote("github.com/b/merged", &["r2", "r1"]),
        ]);
        assert_eq!(names, vec!["github.com/a/fork"; 4]);
        let names = families(&[
            remote("github.com/z/upstream", &["r1"]),
            remote("github.com/m/other", &["r2"]),
        ]);
        assert_eq!(names, vec!["github.com/z/upstream", "github.com/m/other"]);
    }
}
