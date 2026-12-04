// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Reading the model and the mirrors** (`specs/Repository-State-Fetcher.md`
//! § "Reading and subscribing").
//!
//! * [`RepositoryState`] is one organization's view of the model: snapshots
//!   read from the store, and the change notifications.
//! * [`MirrorReader`] runs read-only Git in a remote's mirror — `rev-list`,
//!   `merge-base`, `diff`, … — with the fetcher's no-prompt environment and
//!   time limit. It never reaches the network unless asked to
//!   ([`MirrorReader::fetching_missing_objects`]): every command runs with
//!   `GIT_NO_LAZY_FETCH=1`, so a blob-less mirror answers what it holds
//!   (<https://git-scm.com/docs/git#Documentation/git.txt-GITNOLAZYFETCH>).
//!   A consumer that must relate the remote to a checkout's own commits
//!   (ahead/behind, a head only in the checkout) adds the checkout's object
//!   directory as a **transient** alternate
//!   ([`MirrorReader::with_checkout_alternate`]): it is passed to each
//!   process as `GIT_ALTERNATE_OBJECT_DIRECTORIES`
//!   (<https://git-scm.com/docs/git#Documentation/git.txt-GITALTERNATEOBJECTDIRECTORIES>)
//!   and written to neither repository's configuration, so the mirror never
//!   depends on the checkout's objects.
//! * A **patch id** (`git patch-id --stable`,
//!   <https://git-scm.com/docs/git-patch-id>) reads a diff on its stdin, so
//!   it is not one of the commands a reader runs alone:
//!   [`MirrorReader::patch_ids`] runs a reading diff command in the mirror
//!   and pipes its output into `patch-id`, the one pipeline a reader runs.
//!
//! In a Reprobuild pool a reader that fetches missing objects holds the
//! pool's lock for each command, which runs limited and ended as
//! [`crate::reprobuild::in_pool`] says, and declares
//! `-c remote.origin.partialclonefilter=blob:none` on its command line
//! ([`crate::reprobuild::POOL_LAZY_FETCH_CONFIG`]), so Git's lazy fetch has
//! nothing to record in the pool's configuration
//! (`specs/Repository-State-Fetcher.md` § "Reprobuild clone-cache mode",
//! rule 7).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{Database, RemoteRecord, RepositoryFetcherStore};
use tokio::sync::broadcast;

use crate::fetcher::{RepositoryEvent, RepositoryFetcher, effective_ssh_command};
use crate::git::GitRunner;
use ah_local_db::MirrorKind;

use crate::mirror::{LockOutcome, Mirror, MirrorLocation};
use crate::reprobuild::{POOL_LAZY_FETCH_CONFIG, for_mirror};

/// One organization's view of the published model.
#[derive(Clone)]
pub struct RepositoryState {
    db: Arc<Database>,
    org_id: String,
    events: broadcast::Sender<RepositoryEvent>,
}

impl std::fmt::Debug for RepositoryState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepositoryState")
            .field("org_id", &self.org_id)
            .finish_non_exhaustive()
    }
}

impl RepositoryState {
    /// The organization.
    pub fn org_id(&self) -> &str {
        &self.org_id
    }

    fn store(&self) -> RepositoryFetcherStore<'_> {
        RepositoryFetcherStore::new(self.db.pool())
    }

    /// Every remote's model.
    pub async fn remotes(&self) -> anyhow::Result<Vec<RemoteRecord>> {
        Ok(self.store().remotes(&self.org_id).await?)
    }

    /// One remote's model.
    pub async fn remote(&self, remote_id: &str) -> anyhow::Result<Option<RemoteRecord>> {
        Ok(self.store().remote(&self.org_id, remote_id).await?)
    }

    /// One remote's branches and their tips.
    pub async fn branches(&self, remote_id: &str) -> anyhow::Result<BTreeMap<String, String>> {
        Ok(self.store().branches(&self.org_id, remote_id).await?)
    }

    /// The remote a checkout's named remote maps to.
    pub async fn remote_for_checkout(
        &self,
        checkout: &Path,
        remote_name: &str,
    ) -> anyhow::Result<Option<RemoteRecord>> {
        let store = self.store();
        let Some(remote_id) = store
            .remote_for_checkout(&self.org_id, &checkout.to_string_lossy(), remote_name)
            .await?
        else {
            return Ok(None);
        };
        Ok(store.remote(&self.org_id, &remote_id).await?)
    }

    /// The remotes with canonical form `canonical`.
    pub async fn by_canonical(&self, canonical: &str) -> anyhow::Result<Vec<RemoteRecord>> {
        Ok(self.store().by_canonical(&self.org_id, canonical).await?)
    }

    /// Change notifications from now on. The channel carries every
    /// organization's events; a consumer keeps those whose `org_id` is its
    /// own. Notifications are not durable: a consumer that must not miss one
    /// keeps the last generation it processed and reconciles against the
    /// store when it starts and when its receiver lags.
    pub fn subscribe(&self) -> broadcast::Receiver<RepositoryEvent> {
        self.events.subscribe()
    }
}

/// The Git commands a [`MirrorReader`] runs: ones that read a repository
/// and write nothing to it (a lazy blob fetch aside, which only
/// [`MirrorReader::fetching_missing_objects`] allows).
///
/// `check-attr` (<https://git-scm.com/docs/git-check-attr>) reads the
/// attributes of paths; with `--source=<tree-ish>` (Git 2.40 or later) it
/// reads the `.gitattributes` files of that commit's tree instead of a work
/// tree, which a bare mirror has none of. VCS activity metrics read
/// `linguist-generated`, `linguist-vendored` and `linguist-documentation`
/// with it
/// (`specs/VCS-Activity-Metrics.md` § "Generated, vendored and lock files").
const READ_ONLY_COMMANDS: &[&str] = &[
    "cat-file",
    "check-attr",
    "cherry",
    "describe",
    "diff",
    "diff-tree",
    "for-each-ref",
    "log",
    "ls-tree",
    "merge-base",
    "name-rev",
    "rev-list",
    "rev-parse",
    "show",
    "show-ref",
];

/// Options of the [`READ_ONLY_COMMANDS`] that would make one write a file or
/// read outside the mirror, which a [`MirrorReader`] refuses wherever they
/// appear: `--output=<file>` makes the diff and log family write their
/// output to a file
/// (<https://git-scm.com/docs/git-diff#Documentation/git-diff.txt---outputltfilegt>),
/// and `--no-index` makes `diff` compare two arbitrary paths instead of
/// objects (<https://git-scm.com/docs/git-diff#Documentation/git-diff.txt-gitdiffoptions--no-index--ltpathgtltpathgt>).
/// A consumer passing a ref or path it did not validate cannot turn a read
/// into a write this way.
const REFUSED_OPTIONS: &[&str] = &["--output", "--no-index"];

/// Whether `arg` names one of the [`REFUSED_OPTIONS`], alone or as
/// `<option>=<value>`, in full or abbreviated: Git's option parser accepts
/// any unambiguous prefix of a long option (`--outp=<file>`;
/// <https://git-scm.com/docs/gitcli#_enhanced_option_parser>).
fn refused_option(arg: &str) -> bool {
    names_option(arg, REFUSED_OPTIONS)
}

/// Whether `arg` names one of `options`, alone or as `<option>=<value>`, in
/// full or abbreviated ([`refused_option`]).
fn names_option(arg: &str, options: &[&str]) -> bool {
    let name = arg.split_once('=').map_or(arg, |(name, _)| name);
    name.len() > 2
        && name.starts_with("--")
        && options.iter().any(|option| option.starts_with(name))
}

/// The commands whose output [`MirrorReader::patch_ids`] pipes into
/// `git patch-id`.
const PATCH_DIFF_COMMANDS: &[&str] = &["diff", "diff-tree", "log", "show"];

/// The most bytes of diff [`MirrorReader::patch_ids`] reads and pipes into
/// `git patch-id` by default ([`MirrorReader::with_patch_diff_limit`]): far
/// more than a pull request's commits print, and a bound on what a diff of a
/// huge commit or a long `log -p` holds in the daemon's memory.
pub const PATCH_DIFF_LIMIT: usize = 64 * 1024 * 1024;

/// Options [`MirrorReader::patch_ids`] also refuses: they undo the
/// `--no-ext-diff` and `--no-textconv` it passes first (the last of the two
/// wins), and would let the diff run a program the configuration or the
/// attributes name (`diff.external`, `GIT_EXTERNAL_DIFF`, a
/// `diff.<driver>.textconv`;
/// <https://git-scm.com/docs/git-diff#Documentation/git-diff.txt---ext-diff>,
/// <https://git-scm.com/docs/gitattributes#_performing_text_diffs_of_binary_files>).
const PATCH_REFUSED_OPTIONS: &[&str] = &["--ext-diff", "--textconv"];

/// Whether `arg` is one of the [`PATCH_REFUSED_OPTIONS`], in full or
/// abbreviated. `--text` is an option of its own (treat every file as
/// text), not an abbreviation of `--textconv`: Git takes an exact name
/// before a prefix (<https://git-scm.com/docs/gitcli#_enhanced_option_parser>).
fn patch_refused_option(arg: &str) -> bool {
    let name = arg.split_once('=').map_or(arg, |(name, _)| name);
    name != "--text" && names_option(arg, PATCH_REFUSED_OPTIONS)
}

/// Lazy fetching of missing objects for one reader.
#[derive(Debug, Clone)]
struct LazyFetch {
    runner: GitRunner,
    location: Arc<dyn MirrorLocation>,
    lock_wait: Duration,
}

/// One head compared with a base by [`MirrorReader::compare`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadComparison {
    /// The commits the head has and the base lacks.
    pub ahead: u64,
    /// The commits the base has and the head lacks.
    pub behind: u64,
    /// The head's committer date, strict ISO 8601 (`%cI`).
    pub committed_at: String,
}

/// Read-only Git in one remote's mirror (module documentation). Its methods
/// block; call them from a blocking context (`spawn_blocking`).
#[derive(Debug, Clone)]
pub struct MirrorReader {
    mirror: Mirror,
    runner: GitRunner,
    lazy: LazyFetch,
    lazy_enabled: bool,
    /// Whether [`Self::fetching_missing_objects`] may enable lazy fetching:
    /// never in a multi-tenant fetcher's mirror, whose fetches are vetted and
    /// address-pinned per round, which a promisor fetch would bypass (its
    /// mirrors are full, so it has nothing to fetch lazily either).
    lazy_allowed: bool,
    alternate: Option<PathBuf>,
    patch_diff_limit: usize,
}

impl MirrorReader {
    /// The mirror's path.
    pub fn path(&self) -> &Path {
        &self.mirror.path
    }

    /// The fetcher's ref namespace in it (`N`): branches are under
    /// `<N>/heads/`.
    pub fn namespace(&self) -> &str {
        &self.mirror.namespace
    }

    /// The same reader, also reading `checkout`'s objects for each command it
    /// runs (a transient alternate; module documentation). Reads the
    /// checkout's object directory once, read-only.
    pub fn with_checkout_alternate(mut self, checkout: &Path) -> anyhow::Result<Self> {
        let common = self.runner.text(
            Some(checkout),
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let objects = PathBuf::from(common).join("objects");
        if !objects.is_dir() {
            anyhow::bail!(
                "{} has no object directory at {}",
                checkout.display(),
                objects.display()
            );
        }
        let joined = std::env::join_paths([&objects])
            .map_err(|error| anyhow::anyhow!("cannot name {}: {error}", objects.display()))?;
        self.runner = self.runner.with_env("GIT_ALTERNATE_OBJECT_DIRECTORIES", joined.clone());
        self.lazy.runner =
            self.lazy.runner.clone().with_env("GIT_ALTERNATE_OBJECT_DIRECTORIES", joined);
        self.alternate = Some(objects);
        Ok(self)
    }

    /// The transient alternate this reader adds, when it has one.
    pub fn alternate(&self) -> Option<&Path> {
        self.alternate.as_deref()
    }

    /// Run `args` (a read-only Git command, `READ_ONLY_COMMANDS`, without any
    /// of the `REFUSED_OPTIONS`) in the mirror and answer its stdout.
    pub fn bytes(&self, args: &[&str]) -> anyhow::Result<Vec<u8>> {
        let command = args.first().copied().unwrap_or_default();
        if !READ_ONLY_COMMANDS.contains(&command) {
            anyhow::bail!("{command:?} is not a read-only Git command a mirror reader runs");
        }
        if let Some(option) = args.iter().skip(1).find(|arg| refused_option(arg)) {
            anyhow::bail!("a mirror reader does not run Git with {option:?}");
        }
        if !self.lazy_enabled {
            return self.runner.bytes(Some(&self.mirror.path), args);
        }
        // A lazy fetch writes objects: it holds the mirror's lock.
        let _lock = match self.lazy.location.lock(&self.mirror, self.lazy.lock_wait)? {
            LockOutcome::Acquired(lock) => lock,
            LockOutcome::Deferred(reason) => anyhow::bail!("{reason}"),
        };
        if self.mirror.kind == MirrorKind::ReprobuildPool {
            let mut declared: Vec<&str> = vec!["-c", POOL_LAZY_FETCH_CONFIG];
            declared.extend_from_slice(args);
            return self.lazy.runner.bytes(Some(&self.mirror.path), &declared);
        }
        self.lazy.runner.bytes(Some(&self.mirror.path), args)
    }

    /// The same reader, with `bytes` as the most diff [`Self::patch_ids`]
    /// reads ([`PATCH_DIFF_LIMIT`] by default).
    pub fn with_patch_diff_limit(mut self, bytes: usize) -> Self {
        self.patch_diff_limit = bytes;
        self
    }

    /// The stable patch ids (<https://git-scm.com/docs/git-patch-id>) of the
    /// diff `diff_args` prints: a reading diff command (`diff`, `diff-tree
    /// -p`, `log -p`, `show`), checked like [`Self::bytes`] and run in the
    /// mirror with `--no-ext-diff --no-textconv --no-color` (the diff Git
    /// itself computes; `--ext-diff` and `--textconv`, which would undo
    /// that, are refused), whose output is piped into `git patch-id
    /// --stable`.
    /// Answers `(patch id, commit id)` pairs in Git's order; the commit id
    /// is all zeros for a diff not of a commit. With
    /// [`Self::fetching_missing_objects`] the diff may fetch the blobs it
    /// needs (under the mirror's lock); `patch-id` reads only its stdin.
    /// A diff longer than [`Self::with_patch_diff_limit`] fails (the diff is
    /// ended there), so neither it nor `patch-id`'s input and output (a line
    /// per commit of it) can grow without bound.
    pub fn patch_ids(&self, diff_args: &[&str]) -> anyhow::Result<Vec<(String, String)>> {
        let diff = self.diff(diff_args)?;
        let ids = self.runner.clone().with_output_limit(self.patch_diff_limit).bytes_with_input(
            Some(&self.mirror.path),
            &["patch-id", "--stable"],
            diff,
        )?;
        Ok(String::from_utf8_lossy(&ids)
            .lines()
            .filter_map(|line| {
                let (patch, commit) = line.trim().split_once(' ')?;
                Some((patch.to_string(), commit.to_string()))
            })
            .collect())
    }

    /// The diff `diff_args` prints, checked and bounded as
    /// [`Self::patch_ids`] reads it: a reading diff command (`diff`,
    /// `diff-tree`, `log`, `show`) run in the mirror with `--no-ext-diff
    /// --no-textconv --no-color` (`--ext-diff` and `--textconv` refused), at
    /// most [`Self::with_patch_diff_limit`] bytes. A longer diff fails with
    /// a [`crate::GitFailure`] of kind
    /// [`crate::GitFailureKind::OutputTooLarge`], so a consumer can tell a
    /// commit too large to read from a read that failed. With
    /// [`Self::fetching_missing_objects`] the diff may fetch the blobs it
    /// needs (under the mirror's lock).
    pub fn diff(&self, diff_args: &[&str]) -> anyhow::Result<Vec<u8>> {
        let command = diff_args.first().copied().unwrap_or_default();
        if !PATCH_DIFF_COMMANDS.contains(&command) {
            anyhow::bail!("{command:?} is not a diff command a patch id is computed from");
        }
        if let Some(option) = diff_args.iter().skip(1).find(|arg| patch_refused_option(arg)) {
            anyhow::bail!("a patch id is not computed with {option:?}");
        }
        let mut args = vec![command, "--no-ext-diff", "--no-textconv", "--no-color"];
        args.extend_from_slice(&diff_args[1..]);
        let limit = self.patch_diff_limit;
        let mut limited = self.clone();
        limited.runner = limited.runner.with_output_limit(limit);
        limited.lazy.runner = limited.lazy.runner.with_output_limit(limit);
        limited.bytes(&args)
    }

    /// [`Self::bytes`], as trimmed text.
    pub fn text(&self, args: &[&str]) -> anyhow::Result<String> {
        Ok(String::from_utf8_lossy(&self.bytes(args)?).trim().to_string())
    }

    /// Whether the mirror (or the transient alternate) holds `commit`.
    pub fn has_commit(&self, commit: &str) -> bool {
        self.bytes(&["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_ok()
    }

    /// Whether `ancestor` is an ancestor of `descendant` (`merge-base
    /// --is-ancestor`); an error when either is missing.
    pub fn is_ancestor(&self, ancestor: &str, descendant: &str) -> anyhow::Result<bool> {
        for commit in [ancestor, descendant] {
            if !self.has_commit(commit) {
                anyhow::bail!("{commit} is not in the mirror");
            }
        }
        Ok(self.bytes(&["merge-base", "--is-ancestor", ancestor, descendant]).is_ok())
    }

    /// How far `a` and `b` have diverged: the commits reachable from `a` and
    /// not from `b`, and those reachable from `b` and not from `a` — the
    /// counts `git rev-list --left-right --count a...b` prints
    /// (<https://git-scm.com/docs/git-rev-list#Documentation/git-rev-list.txt---left-right>).
    /// **Unknown** (`Ok(None)`), not an error, when the mirror (with the
    /// transient alternate, when the reader has one) holds either commit
    /// not, so a consumer can tell "not fetched yet" from an answer; an error
    /// for a revision that is not one (empty, or an option) and for a read
    /// that failed. Neither side is fetched: every command runs without lazy
    /// fetching (`specs/Repository-State-Fetcher.md` § "Reading and
    /// subscribing").
    pub fn ahead_behind(&self, a: &str, b: &str) -> anyhow::Result<Option<(u64, u64)>> {
        if !self.holds_both(a, b)? {
            return Ok(None);
        }
        self.relation_reader().left_right(a, b).map(Some)
    }

    /// Whether `commit` is reachable from `tip` (`git merge-base
    /// --is-ancestor commit tip`, which exits 0 for yes and 1 for no;
    /// <https://git-scm.com/docs/git-merge-base#Documentation/git-merge-base.txt---is-ancestor>).
    /// A commit contains itself. **Unknown** (`Ok(None)`), not an error, when
    /// the mirror holds either commit not, as [`Self::ahead_behind`]; an
    /// error for a revision that is not one and for a read that failed
    /// otherwise.
    pub fn contains(&self, tip: &str, commit: &str) -> anyhow::Result<Option<bool>> {
        if !self.holds_both(tip, commit)? {
            return Ok(None);
        }
        match self.relation_reader().bytes(&["merge-base", "--is-ancestor", commit, tip]) {
            Ok(_) => Ok(Some(true)),
            Err(error) => match error.downcast_ref::<crate::GitFailure>() {
                Some(failure)
                    if failure.kind == crate::GitFailureKind::Exited
                        && failure.exit_code == Some(1) =>
                {
                    Ok(Some(false))
                }
                _ => Err(error),
            },
        }
    }

    /// Compare each of `heads` with `base`, as a promotion monitor asks
    /// (`specs/Repository-State-Fetcher.md` § "Promotion monitor, part two"):
    /// per head, in order, the commits it has that `base` lacks and the
    /// reverse (the left and right counts of `git rev-list --left-right
    /// --count head...base`,
    /// <https://git-scm.com/docs/git-rev-list#Documentation/git-rev-list.txt---left-right>)
    /// and its committer date in strict ISO 8601 (`%cI`,
    /// <https://git-scm.com/docs/git-log#Documentation/pretty-formats.txt-cI>).
    /// **Unknown** (`None`), not an error, for a head the mirror does not
    /// hold, and for every head when it does not hold `base`. An error for a
    /// revision that is not one (empty, or an option) and for a read that
    /// failed. Never fetches: every command runs without lazy fetching.
    ///
    /// Each head is a full commit id (a tip read from the model, or one a
    /// consumer validated), as is usual for `base`; a head named any other
    /// way answers unknown.
    ///
    /// The heads' presence and dates are read with one `git log --no-walk
    /// --ignore-missing` over all of them, so a comparison of many heads runs
    /// one command per head present, not three.
    pub fn compare(
        &self,
        base: &str,
        heads: &[&str],
    ) -> anyhow::Result<Vec<Option<HeadComparison>>> {
        for revision in heads.iter().copied().chain([base]) {
            if revision.is_empty() || revision.starts_with('-') {
                anyhow::bail!("{revision:?} is not a revision a mirror reader compares");
            }
        }
        let reader = self.relation_reader();
        if heads.is_empty() || !reader.has_commit(base) {
            return Ok(vec![None; heads.len()]);
        }
        // `--ignore-missing` skips a head the mirror lacks instead of failing
        // the whole command (https://git-scm.com/docs/git-log#Documentation/git-log.txt---ignore-missing);
        // `--no-walk=unsorted` prints each named commit once, without its
        // history.
        let mut unique: Vec<&str> = heads.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let mut args = vec![
            "log",
            "--no-walk=unsorted",
            "--ignore-missing",
            "--format=%H %cI",
        ];
        args.extend(unique.iter().copied());
        args.push("--");
        let dates: std::collections::HashMap<String, String> = reader
            .text(&args)?
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(commit, date)| (commit.to_string(), date.to_string()))
            .collect();
        heads
            .iter()
            .map(|head| {
                // A head is named by its full id (a model tip or a full commit
                // id), so `log` prints it as asked; anything else is not one
                // the mirror holds as named.
                let Some(committed_at) = dates.get(&head.to_ascii_lowercase()) else {
                    return Ok(None);
                };
                let (ahead, behind) = reader.left_right(head, base)?;
                Ok(Some(HeadComparison {
                    ahead,
                    behind,
                    committed_at: committed_at.clone(),
                }))
            })
            .collect()
    }

    /// The counts of `git rev-list --left-right --count a...b` (both held).
    fn left_right(&self, a: &str, b: &str) -> anyhow::Result<(u64, u64)> {
        let text = self.text(&[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{a}...{b}"),
            "--",
        ])?;
        let mut numbers = text.split_whitespace().map(str::parse::<u64>);
        match (numbers.next(), numbers.next(), numbers.next()) {
            (Some(Ok(left)), Some(Ok(right)), None) => Ok((left, right)),
            _ => anyhow::bail!("unexpected `rev-list --left-right --count` output {text:?}"),
        }
    }

    /// This reader without lazy fetching, whatever it was asked: a relation
    /// answers what the mirror holds.
    fn relation_reader(&self) -> Self {
        let mut reader = self.clone();
        reader.lazy_enabled = false;
        reader
    }

    /// Whether the mirror holds both commits; an error for a revision that
    /// is not one (empty, or starting with `-`, which Git would read as an
    /// option).
    fn holds_both(&self, a: &str, b: &str) -> anyhow::Result<bool> {
        for revision in [a, b] {
            if revision.is_empty() || revision.starts_with('-') {
                anyhow::bail!("{revision:?} is not a revision a mirror reader relates");
            }
        }
        let reader = self.relation_reader();
        Ok(reader.has_commit(a) && reader.has_commit(b))
    }

    /// The same reader, letting Git fetch objects the mirror lacks (a
    /// blob-less mirror's blobs, for a diff) from the remote when `lazy`,
    /// with the fetcher's no-prompt environment and the mirror's write lock
    /// held for each command; or not (the default). A multi-tenant
    /// fetcher's reader never fetches lazily, whatever it is asked.
    pub fn fetching_missing_objects(mut self, lazy: bool) -> Self {
        self.lazy_enabled = lazy && self.lazy_allowed;
        self
    }
}

impl RepositoryFetcher {
    /// One organization's view of the model.
    pub fn state(&self, org_id: &str) -> RepositoryState {
        RepositoryState {
            db: self.db.clone(),
            org_id: org_id.to_string(),
            events: self.events.clone(),
        }
    }

    /// A reader of a remote's mirror, which must exist (a round has run).
    /// It does not fetch missing objects unless
    /// [`MirrorReader::fetching_missing_objects`] keeps that enabled.
    pub fn mirror_reader(&self, org_id: &str, remote_id: &str) -> anyhow::Result<MirrorReader> {
        let mirror = self.current_mirror(org_id, remote_id)?;
        if !mirror.path.join("HEAD").is_file() {
            anyhow::bail!("remote {remote_id} has no mirror yet");
        }
        let base = self.base_runner()?.with_timeout(self.settings.probe_timeout);
        let runner = base.clone().with_env("GIT_NO_LAZY_FETCH", "1");
        let ssh = effective_ssh_command(&runner, &mirror.path);
        let lazy = LazyFetch {
            runner: for_mirror(
                base.with_ssh_command(&ssh).with_timeout(self.settings.fetch_timeout),
                &mirror,
            ),
            location: self.location.clone(),
            lock_wait: self.settings.probe_timeout,
        };
        Ok(MirrorReader {
            mirror,
            runner,
            lazy,
            lazy_enabled: false,
            lazy_allowed: self.settings.url_policy == crate::RepositoryUrlPolicy::AnyUrl,
            alternate: None,
            patch_diff_limit: PATCH_DIFF_LIMIT,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_that_write_files_or_read_paths_are_refused() {
        for refused in [
            "--output",
            "--output=/tmp/x",
            "--outp=/tmp/x",
            "--no-index",
            "--no-inde",
        ] {
            assert!(refused_option(refused), "{refused}");
        }
        for allowed in [
            "--outputs",
            "--output-indicator-new=+",
            "--oneline",
            "--no-indent-heuristic",
            "--",
            "refs/rsf/heads/main",
            "-o",
        ] {
            assert!(!refused_option(allowed), "{allowed}");
        }
    }

    #[test]
    fn options_that_run_a_diff_program_are_refused_for_patch_ids() {
        for refused in [
            "--ext-diff",
            "--ext",
            "--textconv",
            "--textc",
            "--textconv=yes",
        ] {
            assert!(patch_refused_option(refused), "{refused}");
        }
        for allowed in [
            "--text",
            "--no-ext-diff",
            "--no-textconv",
            "-p",
            "--root",
            "--stat",
        ] {
            assert!(!patch_refused_option(allowed), "{allowed}");
        }
    }
}
