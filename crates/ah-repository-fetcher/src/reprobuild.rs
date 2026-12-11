// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **The Reprobuild clone-cache mirror location**
//! (`specs/Repository-State-Fetcher.md` § "Reprobuild clone-cache mode").
//!
//! Reprobuild keeps one bare clone per upstream repository in a per-user
//! **pool**, `<root>/<host>/<owner>/<repo>.git`, which its workspace
//! checkouts borrow objects from (`objects/info/alternates`). With
//! `mirror-location = "reprobuild-clones"` the fetcher uses an existing pool
//! as the remote's mirror, which saves the initial download and the disk of
//! a second copy, under rules that leave the pool exactly as Reprobuild
//! keeps it:
//!
//! * **No maintenance, no configuration.** Nothing here runs `gc`,
//!   `repack`, `prune`, `maintenance`, `commit-graph write` or
//!   `multi-pack-index` in a pool, deletes a pack, the pool or its lock file,
//!   or writes the pool's configuration, `repro/` directory or hooks. Every
//!   Git process carries `-c gc.auto=0 -c maintenance.auto=false`
//!   ([`GitRunner::command`]), every one under the pool's lock also `-c
//!   fetch.writeCommitGraph=false` ([`POOL_PROCESS_CONFIG`]), and the
//!   fetches also `--no-auto-gc --no-auto-maintenance`. Retention deletes
//!   only the fetcher's own refs.
//! * **Only the fetcher's refs.** Its namespace in a pool is
//!   `refs/agent-harbor/rsf/<fetcher-id>/<org>` ([`ReprobuildClones::namespace`]):
//!   branches at `<N>/heads/*`, retained commits at `<N>/keep/…`. The fetch
//!   is `fetch --refmap= --prune … origin +refs/heads/*:<N>/heads/*`: the
//!   empty `--refmap=` keeps Git from updating the refs the pool's own
//!   `remote.origin.fetch` maps (`+refs/heads/*:refs/heads/*`), and `--prune`
//!   with an explicit refspec prunes only what its destination matches
//!   (<https://git-scm.com/docs/git-fetch#Documentation/git-fetch.txt---prune>).
//!   No `--filter`: a filter on a promisor remote that has none configured
//!   would be recorded as `remote.origin.partialclonefilter`. In a
//!   blob-less pool ([`pool_is_blob_less`]) the fetch is blob-less too, the
//!   filter declared for that one process
//!   (`-c remote.origin.partialclonefilter=blob:none`,
//!   [`POOL_LAZY_FETCH_CONFIG`]): an unfiltered fetch there is answered with
//!   a thin pack whose deltas may be based on blobs the pool lacks, which
//!   `GIT_NO_LAZY_FETCH` makes fatal ("unresolved deltas left after
//!   unpacking"). A full pool keeps the unfiltered fetch.
//! * **Only an existing, matching pool.** For a remote with a canonical
//!   form, the candidates are Reprobuild's slug of each URL the checkouts
//!   give ([`url_slug`], Reprobuild's `urlSlug`) and the canonical form
//!   itself; a candidate is used only when it is a bare repository the
//!   daemon's user owns, whose `remote.origin.url` has the remote's canonical
//!   form (the slug is not injective) and whose `extensions.partialClone` is
//!   `origin`. Otherwise the remote gets a daemon-owned mirror
//!   ([`DaemonMirrors`]). The choice is made at every round
//!   ([`MirrorLocation::select`]), so a pool that appears later is adopted.
//! * **Reprobuild's lock.** Every write holds Reprobuild's per-entry lock,
//!   the sibling file `<pool>.repro-lock` ([`pool_lock_path`]): an exclusive
//!   `flock(2)` on Unix, an open with no sharing (`dwShareMode = 0`) on
//!   Windows, as Reprobuild takes it (`acquireVcsFileLock` in
//!   `libs/repro_workspace_vcs/src/shared_clones.nim`); on Unix the file is
//!   opened without following a symbolic link there (`O_NOFOLLOW`), which is
//!   not a lock Reprobuild made. It is waited for at
//!   most the round's lock wait and otherwise the round is **deferred**
//!   ([`LockOutcome::Deferred`]). Probes and reads take no lock. A process
//!   run under the lock is limited to [`POOL_HOLD_LIMIT`] and ended with
//!   `SIGTERM` first ([`POOL_TERMINATION_GRACE`]), so the fetcher never
//!   holds a pool longer than Reprobuild's own bounded waiters wait, and a
//!   killed Git does not leave `packed-refs.lock` behind ([`in_pool`]).
//! * **Reads.** Every read runs with `GIT_NO_LAZY_FETCH=1`; a read that must
//!   fetch missing blobs takes the lock and declares
//!   `-c remote.origin.partialclonefilter=blob:none` for that process
//!   ([`POOL_LAZY_FETCH_CONFIG`]), which leaves Git nothing to record in the
//!   pool's configuration.
//!
//! The fetcher remembers which pools it uses in its own state directory
//! (`<daemon root>/.reprobuild-pools/<org>/<remote id>`, a path no
//! organization id can name), so that after `mirror-retention` without use it
//! deletes its refs there; the objects they held leave the pool on
//! Reprobuild's maintenance, on its terms.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use ah_local_db::MirrorKind;

use crate::fetcher::RemoteSpec;
use crate::git::GitRunner;
use crate::mirror::{
    DaemonMirrors, LockOutcome, Mirror, MirrorLocation, MirrorLock, TransportSettings,
    create_private_dir, unix_now,
};
use crate::remote::is_local_url;

/// The prefix of the fetcher's namespaces in a pool; the full namespace adds
/// the fetcher id and the organization ([`ReprobuildClones::namespace`]).
pub const POOL_NAMESPACE_PREFIX: &str = "refs/agent-harbor/rsf";

/// The suffix of Reprobuild's per-entry lock file, a sibling of the pool
/// (`cacheEntryLockPath` in Reprobuild's `shared_clones.nim`).
pub const POOL_LOCK_SUFFIX: &str = ".repro-lock";

/// The longest a process the fetcher runs under a pool's lock may run.
/// Reprobuild's bounded waiters for the lock give up after two minutes
/// (`VcsLockDefaultTimeoutMs`), and its own best-effort holder, the cache-ref
/// push, is limited to 60 seconds for that reason
/// (`reprobuild-pm` `spec/Shared-Clone-Pool-Integrity.md` §3.4); the fetcher
/// keeps the same bound, so a Reprobuild operation queued behind a round
/// outlasts it.
pub const POOL_HOLD_LIMIT: Duration = Duration::from_secs(60);

/// How long a process under a pool's lock is given, after `SIGTERM` at its
/// limit, to remove its lock files before the `SIGKILL` (Reprobuild's grace
/// for its cache-ref push).
pub const POOL_TERMINATION_GRACE: Duration = Duration::from_secs(3);

/// The configuration a read that lets Git fetch missing objects in a pool
/// declares for its one process (§ "Reprobuild clone-cache mode", rule 7),
/// and a round's fetch of a blob-less pool (rule 2): Git's lazy fetch, and a
/// fetch given `--filter`, otherwise record the filter in the pool's
/// configuration when none is set. Declared with `-c`, it is the default
/// filter of the promisor remote `origin` for that process alone, which Git
/// applies to the fetch and records nowhere (measured on Git 2.54.0: the
/// fetch requests `filter blob:none` and the configuration file is
/// unchanged; a `--filter=blob:none` on the command line is not needed, and
/// without the `-c` it writes the key).
pub const POOL_LAZY_FETCH_CONFIG: &str = "remote.origin.partialclonefilter=blob:none";

/// Whether `pool` is **blob-less**: it may lack objects that its commits
/// reach (§ "Reprobuild clone-cache mode", rule 2). Reads only: a
/// `git config --file` read of the pool's own configuration file and a
/// listing of `objects/pack`; nothing is written.
///
/// Either signal is enough:
///
/// * `remote.origin.partialclonefilter` is set. Git applies it to every
///   unfiltered fetch of `origin`, so the pool's refreshes are already
///   filtered; Reprobuild never writes the key itself, but Git's first lazy
///   fetch in a pool (Reprobuild's refill, or a stock lazy fetch) records it.
/// * a `*.promisor` file is in `objects/pack`. Git writes one beside every
///   pack it receives from a promisor remote under a filter, and it marks
///   the objects that pack references and lacks as promised, so it stays the
///   pool's own record that objects are missing after the key is gone
///   (`Documentation/technical/partial-clone.adoc`,
///   <https://git-scm.com/docs/partial-clone>). Reprobuild reads the same
///   file for the same question (`hasPromisorPacks` in `shared_clones.nim`).
///
/// `extensions.partialClone` and `remote.origin.promisor` are not signals:
/// Reprobuild gives every pool both (`reprobuild-pm`
/// `spec/Shared-Clone-Pool-Integrity.md` §3.1), full or not, and rule 3
/// requires the first. A pool whose directory cannot be listed answers
/// `false`, the fetch the fetcher ran before it asked.
pub fn pool_is_blob_less(git: &GitRunner, pool: &Path) -> bool {
    let config = pool.join("config").display().to_string();
    let declared = git
        .text(
            None,
            &[
                "config",
                "--file",
                &config,
                "--get",
                "remote.origin.partialclonefilter",
            ],
        )
        .is_ok_and(|filter| !filter.is_empty());
    declared
        || std::fs::read_dir(pool.join("objects/pack")).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().ends_with(".promisor"))
        })
}

/// The `-c` options before `fetch` in a round's fetch of `pool`: the filter
/// of a blob-less pool ([`pool_is_blob_less`]), declared for the process so
/// that Git records it nowhere, and nothing for a full pool.
fn pool_fetch_config(git: &GitRunner, pool: &Path) -> &'static [&'static str] {
    if pool_is_blob_less(git, pool) {
        &["-c", POOL_LAZY_FETCH_CONFIG]
    } else {
        &[]
    }
}

/// The configuration every process the fetcher runs under a pool's lock
/// declares (§ "Reprobuild clone-cache mode", rule 1): a fetch, and the lazy
/// fetch a read starts, otherwise write a commit-graph into the pool when the
/// user's own configuration sets `fetch.writeCommitGraph` and the pool's does
/// not override it (measured on Git 2.54.0;
/// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-fetchwriteCommitGraph>).
/// Reprobuild's pools set it to `false` themselves (`SharedBareSafetyConfig`
/// in Reprobuild's `shared_clones.nim`), but the fetcher does not depend on
/// a pool having been configured that way.
pub const POOL_PROCESS_CONFIG: &[&str] = &["fetch.writeCommitGraph=false"];

/// The file in the daemon's fetcher directory holding the fetcher id.
const FETCHER_ID_FILE: &str = ".fetcher-id";

/// The directory in the daemon's fetcher directory recording the pools in
/// use, one file per `(org, remote)`.
const POOL_REGISTRY_DIR: &str = ".reprobuild-pools";

/// `runner` for a process the fetcher runs while it holds a pool's lock:
/// limited to [`POOL_HOLD_LIMIT`] (or less, when the runner's own limit is
/// shorter), ended gracefully ([`POOL_TERMINATION_GRACE`]) and declaring
/// [`POOL_PROCESS_CONFIG`].
pub fn in_pool(runner: GitRunner) -> GitRunner {
    let limit = runner.timeout().map_or(POOL_HOLD_LIMIT, |own| own.min(POOL_HOLD_LIMIT));
    let mut runner = runner.with_timeout(limit).with_termination_grace(POOL_TERMINATION_GRACE);
    for option in POOL_PROCESS_CONFIG {
        if !runner.extra_config().iter().any(|declared| declared == option) {
            runner = runner.with_config(*option);
        }
    }
    runner
}

/// [`in_pool`] when `mirror` is a pool, else `runner` unchanged.
pub fn for_mirror(runner: GitRunner, mirror: &Mirror) -> GitRunner {
    if mirror.kind == MirrorKind::ReprobuildPool {
        in_pool(runner)
    } else {
        runner
    }
}

/// Reprobuild's lock file of `pool`: `<pool>.repro-lock`, beside it.
pub fn pool_lock_path(pool: &Path) -> PathBuf {
    let mut name = pool.as_os_str().to_os_string();
    name.push(POOL_LOCK_SUFFIX);
    PathBuf::from(name)
}

/// The clones root, in Reprobuild's resolution order (`resolveCacheRoot` in
/// `shared_clones.nim`; `reprobuild-pm` `spec/Workspace-And-Develop-Mode.md`
/// § "Cache-root resolution order"), read from `var` (the daemon's own
/// environment): `REPRO_WORKSPACE_CLONES` verbatim, then
/// `$XDG_CACHE_HOME/reprobuild/clones`, then on Windows
/// `%LOCALAPPDATA%\reprobuild\clones`, then `~/.cache/reprobuild/clones`
/// (on Windows `%USERPROFILE%\.cache\…` when `HOME` is unset). Reprobuild's
/// per-drive rule for a Windows workspace on another drive depends on a
/// workspace and is not applied. `None` when no variable names a home.
pub fn resolve_clones_root(
    var: impl Fn(&str) -> Option<OsString>,
    windows: bool,
) -> Option<PathBuf> {
    let set = |name: &str| var(name).filter(|value| !value.is_empty());
    if let Some(explicit) = set("REPRO_WORKSPACE_CLONES") {
        return Some(PathBuf::from(explicit));
    }
    if let Some(xdg) = set("XDG_CACHE_HOME") {
        return Some(PathBuf::from(xdg).join("reprobuild").join("clones"));
    }
    if windows {
        if let Some(local) = set("LOCALAPPDATA") {
            return Some(PathBuf::from(local).join("reprobuild").join("clones"));
        }
    }
    let home = set("HOME").or_else(|| if windows { set("USERPROFILE") } else { None })?;
    Some(PathBuf::from(home).join(".cache").join("reprobuild").join("clones"))
}

/// One path segment as Reprobuild names it (`sanitizeSlugSegment`): ASCII
/// letters, digits, `-`, `.` and `_` kept, every other byte `_`, and a
/// segment of dots only made all `_` (so `..` cannot navigate).
fn sanitize_slug_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    let mut dots_only = !segment.is_empty();
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_') {
            out.push(char::from(byte));
            if byte != b'.' {
                dots_only = false;
            }
        } else {
            out.push('_');
            dots_only = false;
        }
    }
    if dots_only {
        out = "_".repeat(out.len());
    }
    out
}

/// Reprobuild's pool name for a fetch URL (`urlSlug` over
/// `decomposeRemoteUrl` in `shared_clones.nim`): the host (user info and
/// port dropped; `_local_` for a path), then the URL's path segments, each
/// sanitized, joined with `/`, then `.git`; a trailing `/` and `.git` are
/// trimmed first. `https://github.com/org/repo.git` and
/// `git@github.com:org/repo.git` are both `github.com/org/repo.git`.
pub fn url_slug(url: &str) -> String {
    let mut normalized = url.trim();
    while let Some(stripped) = normalized.strip_suffix('/') {
        normalized = stripped;
    }
    if normalized.to_ascii_lowercase().ends_with(".git") {
        normalized = &normalized[..normalized.len() - 4];
    }
    let (host, path): (String, &str) = if let Some(at) = normalized.find("://") {
        let after = &normalized[at + 3..];
        let (authority, path) = match after.find('/') {
            Some(slash) => (&after[..slash], &after[slash + 1..]),
            None => (after, ""),
        };
        let authority = authority.split_once('@').map_or(authority, |(_, rest)| rest);
        let host = authority.split_once(':').map_or(authority, |(host, _)| host);
        let host = if host.is_empty() { "_local_" } else { host };
        (host.to_string(), path)
    } else if normalized.contains('@') && normalized.contains(':') && !normalized.starts_with('/') {
        // scp-like `[user@]host:path`: the text after the colon is a path.
        let rest = normalized.split_once('@').map_or(normalized, |(_, rest)| rest);
        match rest.split_once(':') {
            Some((host, path)) => (host.to_string(), path),
            None => (rest.to_string(), ""),
        }
    } else {
        ("_local_".to_string(), normalized)
    };
    let mut segments = Vec::new();
    if !host.is_empty() {
        segments.push(sanitize_slug_segment(&host));
    }
    segments.extend(path.split('/').filter(|raw| !raw.is_empty()).map(sanitize_slug_segment));
    if segments.is_empty() {
        segments.push("_empty_".to_string());
    }
    format!("{}.git", segments.join("/"))
}

/// Whether `org_id` can name a ref component and a directory (as
/// [`DaemonMirrors`] requires of it).
fn safe_org(org_id: &str) -> bool {
    !org_id.is_empty()
        && org_id.len() <= 128
        && org_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether `remote_id` is a fetcher remote id (hex).
fn safe_remote(remote_id: &str) -> bool {
    !remote_id.is_empty()
        && remote_id.len() <= 64
        && remote_id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether the daemon's user owns the entry `metadata` describes (Unix: its
/// owner is `daemon_uid`, else the effective user). Elsewhere Git's own
/// ownership check (`safe.directory`) applies when the pool is read.
fn owned_by_daemon_user(metadata: &std::fs::Metadata, daemon_uid: Option<u32>) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        metadata.uid() == daemon_uid.unwrap_or_else(|| unsafe { libc::geteuid() })
    }
    #[cfg(not(unix))]
    {
        let _ = (metadata, daemon_uid);
        true
    }
}

/// The Reprobuild clone cache as the remote's mirror, with daemon-owned
/// mirrors for every remote that has no usable pool (module documentation).
#[derive(Debug)]
pub struct ReprobuildClones {
    root: PathBuf,
    daemon: DaemonMirrors,
    fetcher_id: String,
    /// The mirror each `(org, remote)` used at its latest selection.
    selected: Mutex<BTreeMap<(String, String), Mirror>>,
    /// The user a pool must belong to (Unix); `None` is the effective user.
    daemon_uid: Option<u32>,
}

impl ReprobuildClones {
    /// The pools under `clones_root` (the `…/reprobuild/clones` directory),
    /// with `daemon` for every remote without one. The fetcher id is read
    /// from `<daemon root>/.fetcher-id`, or generated (16 random hex digits)
    /// and written there once.
    pub fn new(clones_root: impl Into<PathBuf>, daemon: DaemonMirrors) -> anyhow::Result<Self> {
        let fetcher_id = load_or_create_fetcher_id(daemon.root())?;
        Ok(Self {
            root: clones_root.into(),
            daemon,
            fetcher_id,
            selected: Mutex::new(BTreeMap::new()),
            daemon_uid: None,
        })
    }

    /// Judge a pool's owner as if the daemon ran as the user `uid` (Unix).
    ///
    /// For tests only: a test cannot make a directory another user owns
    /// without privileges (`chown(2)` needs `CAP_CHOWN`), so it names another
    /// daemon user instead, and the fetcher still reads every candidate's
    /// real owner from the file system. Production never calls it: the
    /// daemon's user is its effective user.
    #[doc(hidden)]
    #[must_use]
    pub fn judging_ownership_as(mut self, uid: u32) -> Self {
        self.daemon_uid = Some(uid);
        self
    }

    /// The clones root.
    pub fn clones_root(&self) -> &Path {
        &self.root
    }

    /// This fetcher's id, which names its refs in every pool.
    pub fn fetcher_id(&self) -> &str {
        &self.fetcher_id
    }

    /// The daemon-owned mirrors of remotes without a pool.
    pub fn daemon_mirrors(&self) -> &DaemonMirrors {
        &self.daemon
    }

    /// The fetcher's namespace for `org_id` in a pool:
    /// `refs/agent-harbor/rsf/<fetcher-id>/<org>`. The organization is part
    /// of it because two organizations' remotes may resolve to one pool, and
    /// two organizations never share fetcher refs (as they never share a
    /// daemon-owned mirror).
    pub fn namespace(&self, org_id: &str) -> String {
        format!("{POOL_NAMESPACE_PREFIX}/{}/{org_id}", self.fetcher_id)
    }

    fn registry_dir(&self, org_id: &str) -> PathBuf {
        self.daemon.root().join(POOL_REGISTRY_DIR).join(org_id)
    }

    /// Record that `(org, remote)` uses `pool` now.
    fn record_use(&self, org_id: &str, remote_id: &str, pool: &Path) -> anyhow::Result<()> {
        let dir = self.registry_dir(org_id);
        create_private_dir(&dir)?;
        let entry = dir.join(remote_id);
        let staged = dir.join(format!(".{remote_id}.new"));
        std::fs::write(&staged, format!("{}\n{}\n", unix_now(), pool.display()))
            .map_err(|error| anyhow::anyhow!("cannot write {}: {error}", staged.display()))?;
        std::fs::rename(&staged, &entry)
            .map_err(|error| anyhow::anyhow!("cannot replace {}: {error}", entry.display()))
    }

    /// The recorded pools of `org_id`: remote id → (last use, pool).
    fn recorded(&self, org_id: &str) -> BTreeMap<String, (u64, PathBuf)> {
        let mut recorded = BTreeMap::new();
        let Ok(entries) = std::fs::read_dir(self.registry_dir(org_id)) else {
            return recorded;
        };
        for entry in entries.flatten() {
            let Some(remote_id) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !safe_remote(&remote_id) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let mut lines = text.lines();
            let (Some(at), Some(pool)) = (lines.next(), lines.next()) else {
                continue;
            };
            if let Ok(at) = at.trim().parse() {
                recorded.insert(remote_id, (at, PathBuf::from(pool)));
            }
        }
        recorded
    }

    fn pool_mirror(&self, org_id: &str, pool: PathBuf) -> Mirror {
        Mirror {
            path: pool,
            namespace: self.namespace(org_id),
            kind: MirrorKind::ReprobuildPool,
        }
    }

    /// Whether `candidate` is a pool the fetcher may use for a remote of
    /// canonical form `canonical` (module documentation). Reads only.
    fn usable_pool(&self, git: &GitRunner, candidate: &Path, canonical: &str) -> bool {
        // The entry itself, not what a link points at.
        let Ok(metadata) = std::fs::symlink_metadata(candidate) else {
            return false;
        };
        if !metadata.is_dir() || !owned_by_daemon_user(&metadata, self.daemon_uid) {
            return false;
        }
        let config = candidate.join("config");
        if !config.is_file() || !candidate.join("HEAD").is_file() {
            return false;
        }
        let config_arg = config.display().to_string();
        let read =
            |key: &str| git.text(None, &["config", "--file", &config_arg, "--get", key]).ok();
        let same_repository = read("remote.origin.url")
            .and_then(|url| ah_git_remote_identity::canonicalize_remote(&url))
            .is_some_and(|found| found == canonical);
        let promisor_origin = read("extensions.partialClone").is_some_and(|name| name == "origin");
        if !same_repository || !promisor_origin {
            return false;
        }
        // A bare repository whose Git directory is the candidate itself, not
        // one Git finds above it (the search stops at the candidate's parent).
        let ceiling = candidate.parent().map(Path::as_os_str).unwrap_or_default().to_os_string();
        let bounded = git.clone().with_env("GIT_CEILING_DIRECTORIES", ceiling);
        let bare = bounded
            .text(Some(candidate), &["rev-parse", "--is-bare-repository"])
            .is_ok_and(|answer| answer == "true");
        let git_dir = bounded
            .text(Some(candidate), &["rev-parse", "--absolute-git-dir"])
            .ok()
            .and_then(|dir| std::fs::canonicalize(dir).ok());
        bare && git_dir.is_some() && git_dir == std::fs::canonicalize(candidate).ok()
    }

    /// The candidate pool paths of `spec` (module documentation), in order,
    /// without repeats.
    fn candidates(&self, spec: &RemoteSpec) -> Vec<PathBuf> {
        let Some(canonical) = spec.key.canonical() else {
            return Vec::new();
        };
        let mut seen = BTreeSet::new();
        let mut candidates = Vec::new();
        let slugs = spec
            .written_urls
            .iter()
            .chain(&spec.fetch_urls)
            .filter(|url| !is_local_url(url))
            .map(|url| url_slug(url))
            .chain(std::iter::once(format!("{canonical}.git")));
        for slug in slugs {
            // `url_slug` keeps no `..` segment; refuse anything absolute or
            // navigating all the same, so a candidate stays under the root.
            let relative = Path::new(&slug);
            if relative.is_absolute()
                || relative
                    .components()
                    .any(|part| !matches!(part, std::path::Component::Normal(_)))
            {
                continue;
            }
            if seen.insert(slug.clone()) {
                candidates.push(self.root.join(relative));
            }
        }
        candidates
    }

    /// Take Reprobuild's lock of `pool`, polling until `wait` has passed.
    fn lock_pool(pool: &Path, wait: Duration) -> anyhow::Result<LockOutcome> {
        let path = pool_lock_path(pool);
        let deadline = std::time::Instant::now() + wait;
        loop {
            match try_lock_pool(&path)? {
                Some(file) => return Ok(LockOutcome::Acquired(MirrorLock::holding(file))),
                None if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                None => {
                    return Ok(LockOutcome::Deferred(format!(
                        "Reprobuild holds the clone cache {} ({}); the round waits for the next pass",
                        pool.display(),
                        path.display()
                    )));
                }
            }
        }
    }

    /// Delete every ref under `namespace` in `pool`, in one transaction, under
    /// its lock (taken without waiting). Answers whether it ran (the lock was
    /// free).
    fn delete_namespace(git: &GitRunner, pool: &Path, namespace: &str) -> anyhow::Result<bool> {
        let _lock = match Self::lock_pool(pool, Duration::ZERO)? {
            LockOutcome::Acquired(lock) => lock,
            LockOutcome::Deferred(_) => return Ok(false),
        };
        let git = in_pool(git.clone().with_env("GIT_NO_LAZY_FETCH", "1"));
        let refs = git.text(
            Some(pool),
            &[
                "for-each-ref",
                "--format=%(refname)",
                &format!("{namespace}/"),
            ],
        )?;
        let mut commands = String::new();
        for reference in refs.lines().map(str::trim).filter(|line| !line.is_empty()) {
            commands.push_str(&format!("delete {reference}\n"));
        }
        if !commands.is_empty() {
            // https://git-scm.com/docs/git-update-ref#_description: one
            // transaction for every deletion.
            git.bytes_with_input(
                Some(pool),
                &["update-ref", "--no-deref", "--stdin"],
                commands.into_bytes(),
            )?;
        }
        Ok(true)
    }
}

/// Try once to take the lock at `path` (Reprobuild's primitive, module
/// documentation): `Some(file)` holds it, `None` means another holder has it.
fn try_lock_pool(path: &Path) -> anyhow::Result<Option<File>> {
    #[cfg(unix)]
    {
        use fs2::FileExt as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        // Created as Reprobuild creates it (`O_CREAT | O_RDWR`, mode 0600);
        // std opens it close-on-exec, so no Git child inherits the lock.
        // `O_NOFOLLOW`: Reprobuild creates a regular file, so a symbolic link
        // there is not its lock, and following it would create or lock a
        // file elsewhere; the open fails instead (ELOOP) and the round with
        // it, writing nothing.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|error| anyhow::anyhow!("cannot open {}: {error}", path.display()))?;
        // `flock(LOCK_EX | LOCK_NB)`, the call Reprobuild makes.
        match file.try_lock_exclusive() {
            Ok(()) => Ok(Some(file)),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(error) if error.raw_os_error() == Some(libc::EWOULDBLOCK) => Ok(None),
            Err(error) => Err(anyhow::anyhow!("cannot lock {}: {error}", path.display())),
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        /// `ERROR_SHARING_VIOLATION`, `ERROR_LOCK_VIOLATION`: another holder.
        const BUSY: [i32; 2] = [32, 33];
        // Reprobuild's lock is the open itself, with no sharing.
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(path)
        {
            Ok(file) => Ok(Some(file)),
            Err(error) if error.raw_os_error().is_some_and(|code| BUSY.contains(&code)) => Ok(None),
            Err(error) => Err(anyhow::anyhow!("cannot open {}: {error}", path.display())),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        anyhow::bail!("Reprobuild clone caches are not supported on this platform")
    }
}

/// The fetcher id kept in `<root>/.fetcher-id`, created once: 16 lowercase
/// hex digits of a random UUID.
fn load_or_create_fetcher_id(root: &Path) -> anyhow::Result<String> {
    let valid = |id: &str| {
        id.len() == 16 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let path = root.join(FETCHER_ID_FILE);
    if let Ok(text) = std::fs::read_to_string(&path) {
        let id = text.trim();
        if valid(id) {
            return Ok(id.to_string());
        }
        anyhow::bail!("{} does not hold a fetcher id", path.display());
    }
    create_private_dir(root)?;
    let id: String = uuid::Uuid::new_v4().simple().to_string().chars().take(16).collect();
    // `create_new`: two fetchers starting at once keep whichever id was
    // written first.
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            use std::io::Write as _;
            file.write_all(format!("{id}\n").as_bytes())
                .map_err(|error| anyhow::anyhow!("cannot write {}: {error}", path.display()))?;
            Ok(id)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let text = std::fs::read_to_string(&path)
                .map_err(|error| anyhow::anyhow!("cannot read {}: {error}", path.display()))?;
            let id = text.trim();
            if valid(id) {
                Ok(id.to_string())
            } else {
                anyhow::bail!("{} does not hold a fetcher id", path.display())
            }
        }
        Err(error) => anyhow::bail!("cannot create {}: {error}", path.display()),
    }
}

impl MirrorLocation for ReprobuildClones {
    /// The mirror the remote's latest selection chose, else its daemon-owned
    /// mirror.
    fn mirror_for(&self, org_id: &str, remote_id: &str) -> anyhow::Result<Mirror> {
        let daemon = self.daemon.mirror_for(org_id, remote_id)?;
        let selected = self.selected.lock().ok().and_then(|selected| {
            selected.get(&(org_id.to_string(), remote_id.to_string())).cloned()
        });
        Ok(selected.unwrap_or(daemon))
    }

    fn select(&self, git: &GitRunner, spec: &RemoteSpec) -> anyhow::Result<Mirror> {
        let daemon = self.daemon.mirror_for(&spec.org_id, &spec.remote_id)?;
        if !safe_org(&spec.org_id) {
            anyhow::bail!("organization id {:?} cannot name fetcher refs", spec.org_id);
        }
        let chosen = spec.key.canonical().and_then(|canonical| {
            self.candidates(spec)
                .into_iter()
                .find(|candidate| self.usable_pool(git, candidate, canonical))
        });
        let mirror = match chosen {
            Some(pool) => {
                self.record_use(&spec.org_id, &spec.remote_id, &pool)?;
                self.pool_mirror(&spec.org_id, pool)
            }
            None => daemon,
        };
        if let Ok(mut selected) = self.selected.lock() {
            selected.insert(
                (spec.org_id.clone(), spec.remote_id.clone()),
                mirror.clone(),
            );
        }
        Ok(mirror)
    }

    fn lock(&self, mirror: &Mirror, wait: Duration) -> anyhow::Result<LockOutcome> {
        match mirror.kind {
            MirrorKind::ReprobuildPool => Self::lock_pool(&mirror.path, wait),
            MirrorKind::Daemon => self.daemon.lock(mirror, wait),
        }
    }

    /// A pool is used as it is: nothing is created or configured in it, and
    /// no checkout's transport settings are copied into it.
    fn prepare(
        &self,
        git: &GitRunner,
        mirror: &Mirror,
        transport: &TransportSettings,
    ) -> anyhow::Result<()> {
        match mirror.kind {
            MirrorKind::ReprobuildPool => Ok(()),
            MirrorKind::Daemon => self.daemon.prepare(git, mirror, transport),
        }
    }

    /// In a pool, `url` is not used: the fetch names the pool's own `origin`
    /// (§ "Reprobuild clone-cache mode", rules 2 and 6).
    fn fetch_args(
        &self,
        git: &GitRunner,
        mirror: &Mirror,
        url: &str,
    ) -> anyhow::Result<Vec<String>> {
        match mirror.kind {
            MirrorKind::Daemon => self.daemon.fetch_args(git, mirror, url),
            MirrorKind::ReprobuildPool => Ok(pool_fetch_config(git, &mirror.path)
                .iter()
                .copied()
                .chain([
                    "fetch",
                    "--quiet",
                    "--refmap=",
                    "--prune",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--no-auto-gc",
                    "--no-auto-maintenance",
                    "--no-recurse-submodules",
                    "origin",
                    &format!("+refs/heads/*:{}*", mirror.heads_prefix()),
                ])
                .map(|arg| arg.to_string())
                .collect()),
        }
    }

    /// A pool gets no maintenance from the fetcher; its use was recorded when
    /// it was selected.
    fn after_round(&self, git: &GitRunner, mirror: &Mirror) -> anyhow::Result<()> {
        match mirror.kind {
            MirrorKind::ReprobuildPool => Ok(()),
            MirrorKind::Daemon => self.daemon.after_round(git, mirror),
        }
    }

    fn keep_sources(&self, org_id: &str, remote_id: &str, current: &Mirror) -> Vec<Mirror> {
        let mut sources = Vec::new();
        if current.kind == MirrorKind::ReprobuildPool {
            if let Ok(daemon) = self.daemon.mirror_for(org_id, remote_id) {
                if daemon.path.join("HEAD").is_file() {
                    sources.push(daemon);
                }
            }
        } else if let Some((_, pool)) = self.recorded(org_id).remove(remote_id) {
            if pool.join("HEAD").is_file() {
                sources.push(self.pool_mirror(org_id, pool));
            }
        }
        sources
    }

    /// Retire, for `org_id`: the daemon-owned mirrors of remotes not in
    /// `keep`, and of remotes in `keep` that now use a pool, last used longer
    /// than `retention` ago; and the fetcher's refs in every pool a remote
    /// has not used for `retention` (a remote out of the set, or one that
    /// moved to a daemon-owned mirror), deleted under the pool's lock (a pool
    /// Reprobuild holds waits for the next check). Answers the remotes out of
    /// `keep` of which nothing is left anywhere, whose models are then
    /// deleted.
    fn retire_unused(
        &self,
        git: &GitRunner,
        org_id: &str,
        keep: &BTreeSet<String>,
        retention: Duration,
    ) -> anyhow::Result<Vec<String>> {
        if !safe_org(org_id) {
            anyhow::bail!("organization id {org_id:?} cannot name a mirror directory");
        }
        let selected: BTreeMap<String, Mirror> = self
            .selected
            .lock()
            .map(|selected| {
                selected
                    .iter()
                    .filter(|((org, _), _)| org == org_id)
                    .map(|((_, remote), mirror)| (remote.clone(), mirror.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let pooled: BTreeSet<String> = selected
            .iter()
            .filter(|(_, mirror)| mirror.kind == MirrorKind::ReprobuildPool)
            .map(|(remote, _)| remote.clone())
            .collect();
        // A daemon-owned mirror a pool replaced ages out like any unused one.
        let daemon_keep: BTreeSet<String> = keep.difference(&pooled).cloned().collect();
        let mut candidates: BTreeSet<String> = self
            .daemon
            .retire_unused(git, org_id, &daemon_keep, retention)?
            .into_iter()
            .collect();

        let now = unix_now();
        let namespace = self.namespace(org_id);
        for (remote_id, (last_used, pool)) in self.recorded(org_id) {
            let in_use = keep.contains(&remote_id)
                && selected.get(&remote_id).is_some_and(|mirror| mirror.path == pool);
            if in_use || now.saturating_sub(last_used) < retention.as_secs() {
                continue;
            }
            // A pool Reprobuild has since removed holds nothing of ours.
            if pool.join("HEAD").is_file() && !Self::delete_namespace(git, &pool, &namespace)? {
                continue;
            }
            let _ = std::fs::remove_file(self.registry_dir(org_id).join(&remote_id));
            candidates.insert(remote_id);
        }
        // A remote out of the set is gone once neither a pool entry nor a
        // daemon-owned mirror of it is left.
        let recorded = self.recorded(org_id);
        let retired: Vec<String> = candidates
            .into_iter()
            .filter(|remote| {
                !keep.contains(remote)
                    && !recorded.contains_key(remote)
                    && !self
                        .daemon
                        .mirror_for(org_id, remote)
                        .is_ok_and(|daemon| daemon.path.join("HEAD").is_file())
            })
            .collect();
        if let Ok(mut selected) = self.selected.lock() {
            selected.retain(|(org, remote), _| org != org_id || !retired.contains(remote));
        }
        Ok(retired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_reprobuilds() {
        for (url, slug) in [
            ("https://github.com/org/repo.git", "github.com/org/repo.git"),
            ("git@github.com:org/repo.git", "github.com/org/repo.git"),
            (
                "ssh://git@github.com:22/org/repo",
                "github.com/org/repo.git",
            ),
            (
                "https://user:pw@forge.test/acme/widget.git/",
                "forge.test/acme/widget.git",
            ),
            (
                "file:///tmp/origin-lib-a.git",
                "_local_/tmp/origin-lib-a.git",
            ),
            ("/tmp/origin-lib-a.git", "_local_/tmp/origin-lib-a.git"),
            ("https://h/../victim.git", "h/__/victim.git"),
            ("https://h/a:b/c d", "h/a_b/c_d.git"),
            ("https://h", "h.git"),
        ] {
            assert_eq!(url_slug(url), slug, "{url}");
        }
    }

    #[test]
    fn the_clones_root_follows_reprobuilds_order() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(value))
            }
        };
        assert_eq!(
            resolve_clones_root(
                env(&[("REPRO_WORKSPACE_CLONES", "/c"), ("XDG_CACHE_HOME", "/x")]),
                false
            ),
            Some(PathBuf::from("/c"))
        );
        assert_eq!(
            resolve_clones_root(env(&[("XDG_CACHE_HOME", "/x"), ("HOME", "/h")]), false),
            Some(PathBuf::from("/x/reprobuild/clones"))
        );
        assert_eq!(
            resolve_clones_root(env(&[("LOCALAPPDATA", "/l"), ("HOME", "/h")]), false),
            Some(PathBuf::from("/h/.cache/reprobuild/clones"))
        );
        assert_eq!(
            resolve_clones_root(env(&[("LOCALAPPDATA", "/l"), ("HOME", "/h")]), true),
            Some(PathBuf::from("/l/reprobuild/clones"))
        );
        assert_eq!(
            resolve_clones_root(env(&[("XDG_CACHE_HOME", "")]), false),
            None
        );
    }

    /// Every process under a pool's lock is capped at 60 s (or its own
    /// shorter limit), ended with `SIGTERM` and a 3 s grace, and declares
    /// the pool process configuration once; a daemon-owned mirror's runner
    /// is left as it is.
    #[test]
    fn a_process_under_a_pool_lock_is_bounded_and_writes_no_commit_graph() {
        let pool_mirror = |kind| Mirror {
            path: PathBuf::from("/c/forge.test/acme/widget.git"),
            namespace: "refs/agent-harbor/rsf/0123456789abcdef/org-a".to_string(),
            kind,
        };
        for (own, expected) in [
            (None, POOL_HOLD_LIMIT),
            (Some(Duration::from_secs(10)), Duration::from_secs(10)),
            (Some(Duration::from_secs(600)), POOL_HOLD_LIMIT),
        ] {
            let mut runner = GitRunner::inherited("git");
            if let Some(own) = own {
                runner = runner.with_timeout(own);
            }
            let bounded = for_mirror(in_pool(runner), &pool_mirror(MirrorKind::ReprobuildPool));
            assert_eq!(bounded.timeout(), Some(expected), "{own:?}");
            assert_eq!(bounded.termination_grace(), Some(POOL_TERMINATION_GRACE));
            assert_eq!(bounded.extra_config(), POOL_PROCESS_CONFIG, "declared once");
            let command = bounded.command(None, &["fetch"]);
            let args: Vec<String> =
                command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
            assert!(
                args.windows(2).any(|pair| pair == ["-c", "fetch.writeCommitGraph=false"]),
                "{args:?}"
            );
        }
        let daemon = for_mirror(
            GitRunner::inherited("git").with_timeout(Duration::from_secs(600)),
            &pool_mirror(MirrorKind::Daemon),
        );
        assert_eq!(daemon.timeout(), Some(Duration::from_secs(600)));
        assert_eq!(daemon.termination_grace(), None);
        assert!(daemon.extra_config().is_empty());
    }

    #[test]
    fn the_lock_file_is_a_sibling() {
        assert_eq!(
            pool_lock_path(Path::new("/c/forge.test/acme/widget.git")),
            PathBuf::from("/c/forge.test/acme/widget.git.repro-lock")
        );
    }

    /// Retention reads only the pool records the fetcher names, one per
    /// remote id (`<fetcher dir>/.reprobuild-pools/<org>/<remote id>`,
    /// § "Reprobuild clone-cache mode", rule 8): any other file in that
    /// directory is neither answered as a retired remote nor deleted,
    /// however old it claims to be.
    #[test]
    fn retention_reads_only_records_named_by_a_remote_id() {
        let dir = tempfile::tempdir().expect("tempdir");
        let daemon_root = dir.path().join("fetcher");
        let clones = ReprobuildClones::new(
            dir.path().join("clones"),
            DaemonMirrors::new(&daemon_root, crate::mirror::MirrorFilter::BlobNone),
        )
        .expect("clone caches");
        let records = daemon_root.join(".reprobuild-pools").join("org-a");
        std::fs::create_dir_all(&records).expect("records directory");
        let pool = dir.path().join("clones/forge.test/acme/widget.git");
        let stray = records.join("notes.txt");
        std::fs::write(&stray, format!("0\n{}\n", pool.display())).expect("stray file");

        let retired = clones
            .retire_unused(
                &GitRunner::inherited("git"),
                "org-a",
                &BTreeSet::new(),
                Duration::ZERO,
            )
            .expect("retirement");
        assert!(retired.is_empty(), "{retired:?}");
        assert!(
            stray.is_file(),
            "a file the fetcher did not name was deleted"
        );
    }

    /// The fetcher id (§ "Reprobuild clone-cache mode", rule 2) is a random
    /// 16-hex-character id generated once and kept in
    /// `<daemon root>/.fetcher-id`: a later construction (a restarted
    /// daemon) reads the same id back, and it names the fetcher's namespace
    /// in every pool. A file holding anything else is refused, not replaced.
    #[test]
    fn the_fetcher_id_is_generated_once_and_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let clones = |daemon_root: &Path| {
            ReprobuildClones::new(
                dir.path().join("clones"),
                DaemonMirrors::new(daemon_root, crate::mirror::MirrorFilter::BlobNone),
            )
        };
        let daemon_root = dir.path().join("fetcher");
        let first = clones(&daemon_root).expect("first construction");
        let id = first.fetcher_id().to_string();
        assert_eq!(id.len(), 16, "{id}");
        assert!(
            id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{id}"
        );
        let kept = std::fs::read_to_string(daemon_root.join(FETCHER_ID_FILE)).expect("id file");
        assert_eq!(kept, format!("{id}\n"));
        assert_eq!(
            first.namespace("org-a"),
            format!("{POOL_NAMESPACE_PREFIX}/{id}/org-a")
        );
        let restarted = clones(&daemon_root).expect("a later construction");
        assert_eq!(restarted.fetcher_id(), id, "the id is kept");

        let damaged = dir.path().join("damaged");
        std::fs::create_dir_all(&damaged).expect("mkdir");
        std::fs::write(damaged.join(FETCHER_ID_FILE), "not-an-id\n").expect("write");
        assert!(clones(&damaged).is_err(), "a file holding no id is refused");
        assert_eq!(
            std::fs::read_to_string(damaged.join(FETCHER_ID_FILE)).expect("still there"),
            "not-an-id\n"
        );
    }
}
