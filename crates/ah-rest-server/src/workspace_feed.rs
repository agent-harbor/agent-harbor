// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **The workspace feed's commit producer** (`specs/Coordinator-Agent.md`
//! § "What it is fed"; campaign milestone EP17).
//!
//! On a periodic sweep the server fetches the branches a workspace declares
//! for each of its repositories, and records into the workspace's log
//! ([`ah_local_db::workspace_feed`]):
//!
//! * each **ref update** — a tracked branch created, advanced (a push; a
//!   force-push is flagged) or deleted — exactly once;
//! * each **newly reachable commit** exactly once, a merge commit as a merge;
//! * the **issue, plan and decision** events derived from the paths each new
//!   commit changes ([`derive_path_events`]): a file added to or deleted from
//!   `issues/`; a `:status:` or `:executive_summary:` change in
//!   `milestones/*.org`, compared through the shared milestone parser
//!   ([`crate::milestone_parser::plan_facts`]); an entry added to
//!   `specs/Glossary.md`; a file added under `specs/`. A change that is never
//!   committed is never an event.
//!
//! # Exactly once, across restarts and force-pushes
//!
//! The producer's memory is the database, not the process: the last tip it
//! recorded per branch (`workspace_feed_refs`). One ref update — its new
//! commits, what they derive and the ref event — is appended in the same
//! transaction that moves that tip, guarded by the tip it expected
//! ([`WorkspaceFeedStore::record_ref_update`]), so a crash before the commit
//! records it on the next sweep and a racing replica's duplicate is refused.
//! A commit's events carry its identity as their dedup key, so a commit that
//! becomes reachable again — through a second branch, or after a force-push
//! moves a branch back over it — is never recorded twice.
//!
//! "Newly reachable" is `git rev-list <new tip> --not <every recorded tip>`:
//! what the update made reachable that no tracked branch already reached.
//!
//! The first sweep of a repository takes a **baseline** (records its tips and
//! appends nothing): history that existed before the repository was tracked
//! is not news.
//!
//! # Git
//!
//! Each repository is fetched into a bare cache of the producer's own
//! (`<cache root>/<hash>.git`), with argv only (no shell), `--` before the
//! URL, no inherited `GIT_*` redirection, no credential prompts and automatic
//! garbage collection off (an old tip a force-push abandoned must stay
//! available as a `--not` boundary). The cache is a performance aid: deleting
//! it costs a re-fetch, and an abandoned tip the remote no longer has is then
//! skipped as a boundary (its commits stay deduplicated by identity).
//!
//! # What declares the branches
//!
//! The producer takes its tracked repositories from a
//! [`TrackedRepositorySource`]. Which source a server uses is wiring, not
//! this module's concern; see [`spawn_commit_sweep`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::workspace_feed::kinds;
use ah_local_db::{
    Database, FeedArtifact, FeedClass, NewFeedEvent, RefMove, RefUpdateOutcome, WorkspaceFeedStore,
};
use async_trait::async_trait;
use serde_json::json;
use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use crate::milestone_parser::plan_facts;

/// One repository of a workspace, with the branches the workspace declares
/// for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedRepository {
    /// The owning organization.
    pub org_id: String,
    /// The workspace (`ws_<ULID>`) whose log receives the events.
    pub workspace_uid: String,
    /// The repository's identifier within the workspace (events name it).
    pub repository: String,
    /// Where to fetch it from (a URL or a local path).
    pub url: String,
    /// The tracked branches: names (`main`) or patterns with `*` matching any
    /// run of characters, `/` included (`feature/*`), as Git refspec globs do
    /// (<https://git-scm.com/docs/git-fetch#_configured_remote_tracking_branches>).
    pub branches: Vec<String>,
}

/// Where the producer learns which repositories and branches to track.
#[async_trait]
pub trait TrackedRepositorySource: Send + Sync {
    /// Every repository to sweep now.
    async fn tracked_repositories(&self) -> anyhow::Result<Vec<TrackedRepository>>;
}

/// A fixed list of tracked repositories.
#[derive(Debug, Clone, Default)]
pub struct StaticTrackedRepositories(pub Vec<TrackedRepository>);

#[async_trait]
impl TrackedRepositorySource for StaticTrackedRepositories {
    async fn tracked_repositories(&self) -> anyhow::Result<Vec<TrackedRepository>> {
        Ok(self.0.clone())
    }
}

/// What one sweep of one repository did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositorySweep {
    /// The first observation: tips recorded, nothing appended.
    pub baselined: bool,
    /// Ref updates recorded by this sweep.
    pub ref_updates: usize,
    /// Events appended by this sweep (duplicates excluded).
    pub appended: usize,
    /// Ref updates another sweep had recorded first.
    pub stale: usize,
}

/// The sweep's report for one repository.
#[derive(Debug)]
pub struct RepositorySweepReport {
    /// The workspace.
    pub workspace_uid: String,
    /// The repository.
    pub repository: String,
    /// What happened, or why the repository could not be swept.
    pub outcome: anyhow::Result<RepositorySweep>,
}

/// Which repository URLs the producer may fetch.
///
/// A multi-tenant server fetches what its tenants' workspaces declare, so a
/// declaration must not be able to make it read its own filesystem: a local
/// path or a `file://` URL would fetch whatever repository the server's
/// account can read, and record its history in a tenant's log. Such a server
/// takes network URLs only ([`check_network_url`]), and runs every Git
/// command that talks to the remote with the transport allow-list of
/// [`NETWORK_PROTOCOL_ALLOW_LIST`], so Git itself refuses any other
/// transport too. A single-tenant server's repositories are its operator's,
/// and local remotes are ordinary there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepositoryUrlPolicy {
    /// Any URL Git accepts, local paths and `file://` included.
    #[default]
    AnyUrl,
    /// Network URLs only: `https://`, `http://`, `ssh://`, `git://` and the
    /// scp-like `[user@]host:path`.
    NetworkOnly,
}

/// The URL schemes [`RepositoryUrlPolicy::NetworkOnly`] accepts, as Git
/// spells them (<https://git-scm.com/docs/git-clone#_git_urls>).
pub const NETWORK_URL_SCHEMES: [&str; 4] = ["https", "http", "ssh", "git"];

/// Git configuration that allows exactly the network transports and refuses
/// every other one (`file`, `ext`, remote helpers), passed as `-c` options
/// under [`RepositoryUrlPolicy::NetworkOnly`]
/// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-protocolallow>).
pub const NETWORK_PROTOCOL_ALLOW_LIST: [&str; 5] = [
    "protocol.allow=never",
    "protocol.https.allow=always",
    "protocol.http.allow=always",
    "protocol.ssh.allow=always",
    "protocol.git.allow=always",
];

/// The transports of [`NETWORK_PROTOCOL_ALLOW_LIST`] as `GIT_ALLOW_PROTOCOL`
/// spells them (colon-separated), which Git lets override `protocol.allow`.
pub const NETWORK_GIT_ALLOW_PROTOCOL: &str = "https:http:ssh:git";

/// Whether `url` is a network URL a multi-tenant server may fetch: one of
/// [`NETWORK_URL_SCHEMES`] with a host, or the scp-like `[user@]host:path`
/// (Git reads a colon before any slash as that form). A local path, a
/// `file://` URL, a Windows drive path, another scheme and Git's remote-helper
/// syntax `<transport>::<address>` (which can run a program) are refused.
pub fn check_network_url(url: &str) -> Result<(), String> {
    let refuse = |why: &str| Err(format!("repository URL {url:?} {why}"));
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return refuse("is empty or contains whitespace or control characters");
    }
    if url.contains("::") {
        return refuse("names a Git remote helper (`<transport>::<address>`)");
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        if !NETWORK_URL_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str()) {
            return refuse("is not an https, http, ssh or git URL");
        }
        let authority = rest.split('/').next().unwrap_or_default();
        if authority.rsplit('@').next().unwrap_or_default().is_empty() {
            return refuse("names no host");
        }
        return Ok(());
    }
    match url.split_once(':') {
        // `C:\repo` or `C:/repo`: Git reads a one-letter "host" as a drive.
        Some((host, _)) if host.len() == 1 && host.chars().all(|c| c.is_ascii_alphabetic()) => {
            refuse("is a local path")
        }
        Some((host, path))
            if !host.contains('/')
                && !path.is_empty()
                && !host.rsplit('@').next().unwrap_or_default().is_empty() =>
        {
            Ok(())
        }
        _ => refuse("is a local path"),
    }
}

/// The commit producer.
pub struct CommitProducer {
    db: Arc<Database>,
    cache_root: PathBuf,
    url_policy: RepositoryUrlPolicy,
}

impl CommitProducer {
    /// A producer recording into `db`, caching fetched repositories under
    /// `cache_root`.
    pub fn new(db: Arc<Database>, cache_root: impl Into<PathBuf>) -> Self {
        Self {
            db,
            cache_root: cache_root.into(),
            url_policy: RepositoryUrlPolicy::default(),
        }
    }

    /// The same producer, fetching only what `policy` allows.
    pub fn with_url_policy(mut self, policy: RepositoryUrlPolicy) -> Self {
        self.url_policy = policy;
        self
    }

    /// Sweep every repository once. A repository that fails (unreachable,
    /// malformed declaration) is reported and does not stop the others.
    pub async fn sweep(&self, repositories: &[TrackedRepository]) -> Vec<RepositorySweepReport> {
        let mut reports = Vec::with_capacity(repositories.len());
        for repository in repositories {
            let outcome = self.sweep_repository(repository).await;
            if let Err(error) = &outcome {
                warn!(
                    workspace = %repository.workspace_uid,
                    repository = %repository.repository,
                    "workspace feed: cannot sweep the repository: {error:#}"
                );
            }
            reports.push(RepositorySweepReport {
                workspace_uid: repository.workspace_uid.clone(),
                repository: repository.repository.clone(),
                outcome,
            });
        }
        reports
    }

    fn cache_path(&self, repository: &TrackedRepository) -> PathBuf {
        let mut digest = Sha256::new();
        // The organization is part of the key, as it is of every feed table's
        // key: two organizations never share a fetch cache.
        for part in [
            &repository.org_id,
            &repository.workspace_uid,
            &repository.repository,
            &repository.url,
        ] {
            digest.update(part.len().to_be_bytes());
            digest.update(part.as_bytes());
        }
        self.cache_root.join(format!("{}.git", hex::encode(&digest.finalize()[..16])))
    }

    /// Sweep one repository.
    pub async fn sweep_repository(
        &self,
        repository: &TrackedRepository,
    ) -> anyhow::Result<RepositorySweep> {
        let cache = self.cache_path(repository);
        let fetch_target = repository.clone();
        let fetch_cache = cache.clone();
        let policy = self.url_policy;
        // Validation runs `git check-ref-format`, so it belongs off the runtime
        // threads with the fetch.
        let current = blocking(move || {
            validate_declaration(&fetch_target, policy)?;
            fetch_tracked_branches(&fetch_cache, &fetch_target, policy)
        })
        .await?;

        let store = WorkspaceFeedStore::new(self.db.pool());
        let uid = &repository.workspace_uid;
        let name = &repository.repository;
        if !store.is_baselined(&repository.org_id, uid, name).await? {
            let baselined = store
                .record_baseline(&repository.org_id, uid, name, &repository.url, &current)
                .await?;
            debug!(workspace = %uid, repository = %name, baselined, "workspace feed: baseline");
            return Ok(RepositorySweep {
                baselined,
                ..RepositorySweep::default()
            });
        }

        let recorded = store.ref_tips(&repository.org_id, uid, name).await?;
        // Only branches the declaration still matches are compared: a branch
        // dropped from the declaration stops being tracked, it is not deleted.
        let mut names: BTreeSet<&String> = current.keys().collect();
        names.extend(
            recorded
                .keys()
                .filter(|branch| repository.branches.iter().any(|p| glob_matches(p, branch))),
        );
        let mut sweep = RepositorySweep::default();
        for branch in names {
            let old = recorded.get(branch).cloned();
            let new = current.get(branch).cloned();
            if old == new {
                continue;
            }
            // Every recorded tip is a boundary: what any tracked branch already
            // reached is not newly reachable. Re-read per update, because the
            // previous update of this sweep moved one.
            let boundaries: Vec<String> =
                store.ref_tips(&repository.org_id, uid, name).await?.into_values().collect();
            let plan_cache = cache.clone();
            let (old_tip, new_tip) = (old.clone(), new.clone());
            let candidates = blocking(move || {
                plan_ref_update(
                    &plan_cache,
                    old_tip.as_deref(),
                    new_tip.as_deref(),
                    &boundaries,
                )
            })
            .await?;
            // Derive path events only for commits not yet recorded (a commit
            // reachable again after a force-push, or through another branch,
            // already has its events).
            let commit_keys: Vec<String> =
                candidates.commits.iter().map(|c| commit_dedup_key(name, &c.sha)).collect();
            let already = store.recorded_keys(&repository.org_id, uid, &commit_keys).await?;
            let fresh: Vec<CommitInfo> = candidates
                .commits
                .into_iter()
                .filter(|c| !already.contains(&commit_dedup_key(name, &c.sha)))
                .collect();
            let derive_cache = cache.clone();
            let derive_repository = repository.clone();
            let derive_branch = branch.clone();
            let mut events = blocking(move || {
                let mut events = Vec::new();
                for commit in &fresh {
                    events.push(commit_event(&derive_repository, &derive_branch, commit));
                    if commit.parents.len() <= 1 {
                        let changes = changed_paths(&derive_cache, commit)?;
                        let read = |commit: &CommitInfo, revision: Revision, path: &str| {
                            read_blob(&derive_cache, commit, revision, path)
                        };
                        for derived in derive_path_events(&changes, read, commit)? {
                            events.push(derived.into_event(&derive_repository.repository, commit));
                        }
                    }
                }
                Ok(events)
            })
            .await?;
            events.push(ref_event(
                repository,
                branch,
                old.as_deref(),
                new.as_deref(),
                candidates.forced,
            ));
            match store
                .record_ref_update(
                    &repository.org_id,
                    uid,
                    &RefMove {
                        repository: name,
                        ref_name: branch,
                        expected: old.as_deref(),
                        new: new.as_deref(),
                    },
                    &events,
                )
                .await?
            {
                RefUpdateOutcome::Applied(outcomes) => {
                    sweep.ref_updates += 1;
                    sweep.appended += outcomes.iter().filter(|o| o.seq().is_some()).count();
                }
                RefUpdateOutcome::Stale => sweep.stale += 1,
            }
        }
        Ok(sweep)
    }
}

/// Run the producer every `interval` over what `source` declares, until the
/// returned task is aborted. The first sweep runs at once.
pub fn spawn_commit_sweep(
    producer: Arc<CommitProducer>,
    source: Arc<dyn TrackedRepositorySource>,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match source.tracked_repositories().await {
                Ok(repositories) => {
                    producer.sweep(&repositories).await;
                }
                Err(error) => {
                    warn!("workspace feed: cannot list the tracked repositories: {error:#}");
                }
            }
        }
    })
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))?
}

// ---------------------------------------------------------------------------
// Declarations and patterns
// ---------------------------------------------------------------------------

fn validate_declaration(
    repository: &TrackedRepository,
    policy: RepositoryUrlPolicy,
) -> anyhow::Result<()> {
    if repository.workspace_uid.is_empty() || repository.repository.is_empty() {
        anyhow::bail!("a tracked repository needs a workspace and an identifier");
    }
    if repository.url.is_empty() || repository.url.starts_with('-') {
        anyhow::bail!("repository {} has an invalid URL", repository.repository);
    }
    if policy == RepositoryUrlPolicy::NetworkOnly {
        check_network_url(&repository.url).map_err(|why| {
            anyhow::anyhow!(
                "repository {} is not fetched by this server: {why}",
                repository.repository
            )
        })?;
    }
    if repository.branches.is_empty() {
        anyhow::bail!("repository {} declares no branches", repository.repository);
    }
    for pattern in &repository.branches {
        let valid = !pattern.is_empty()
            && !pattern.starts_with('-')
            && pattern.matches('*').count() <= 1
            && git_ok(
                None,
                &[
                    "check-ref-format",
                    "--allow-onelevel",
                    "--refspec-pattern",
                    &format!("refs/heads/{pattern}"),
                ],
            );
        if !valid {
            anyhow::bail!(
                "repository {} declares an invalid branch {pattern:?}",
                repository.repository
            );
        }
    }
    Ok(())
}

/// Whether `branch` matches `pattern`, where `*` matches any run of
/// characters (`/` included), as in a Git refspec glob.
pub fn glob_matches(pattern: &str, branch: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == branch,
        Some((prefix, suffix)) => {
            branch.len() >= prefix.len() + suffix.len()
                && branch.starts_with(prefix)
                && branch.ends_with(suffix)
        }
    }
}

// ---------------------------------------------------------------------------
// Git
// ---------------------------------------------------------------------------

/// Variables that point Git at a repository other than the one named.
const REDIRECTING_VARIABLES: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

fn git_command(dir: Option<&Path>, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    if let Some(dir) = dir {
        command.arg("-C").arg(dir);
    }
    // No automatic gc: abandoned tips must stay available as boundaries.
    // https://git-scm.com/docs/git-config#Documentation/git-config.txt-gcauto
    command.args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"]).args(args);
    for variable in REDIRECTING_VARIABLES {
        command.env_remove(variable);
    }
    command.env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    command
}

fn git_bytes(dir: Option<&Path>, args: &[&str]) -> anyhow::Result<Vec<u8>> {
    run_git(git_command(dir, args), args)
}

/// Run a prepared Git command (`args` names it in the error): its stdout, or
/// its stderr as the error.
fn run_git(mut command: Command, args: &[&str]) -> anyhow::Result<Vec<u8>> {
    let output = command.output().map_err(|error| anyhow::anyhow!("cannot run git: {error}"))?;
    if !output.status.success() {
        anyhow::bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

fn git(dir: Option<&Path>, args: &[&str]) -> anyhow::Result<String> {
    Ok(String::from_utf8_lossy(&git_bytes(dir, args)?).trim().to_string())
}

/// Run a Git command that talks to the remote, under `policy`. Under
/// [`RepositoryUrlPolicy::NetworkOnly`] the transport allow-list is passed
/// both as `-c` options and as `GIT_ALLOW_PROTOCOL`: when that variable is in
/// the server's environment Git lets it override `protocol.allow`, so it is
/// set here rather than inherited
/// (<https://git-scm.com/docs/git#Documentation/git.txt-GITALLOWPROTOCOL>).
fn git_remote(cache: &Path, args: &[&str], policy: RepositoryUrlPolicy) -> anyhow::Result<String> {
    let (command, full) = remote_command(cache, args, policy);
    let stdout = run_git(command, &full)?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

/// The command [`git_remote`] runs, with its full arguments.
fn remote_command<'a>(
    cache: &Path,
    args: &[&'a str],
    policy: RepositoryUrlPolicy,
) -> (Command, Vec<&'a str>) {
    let mut full: Vec<&'a str> = Vec::new();
    if policy == RepositoryUrlPolicy::NetworkOnly {
        full.extend(NETWORK_PROTOCOL_ALLOW_LIST.iter().flat_map(|option| ["-c", *option]));
    }
    full.extend(args);
    let mut command = git_command(Some(cache), &full);
    if policy == RepositoryUrlPolicy::NetworkOnly {
        command.env("GIT_ALLOW_PROTOCOL", NETWORK_GIT_ALLOW_PROTOCOL);
    }
    (command, full)
}

fn git_ok(dir: Option<&Path>, args: &[&str]) -> bool {
    git_command(dir, args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Fetch the declared branches into the cache and answer their tips.
fn fetch_tracked_branches(
    cache: &Path,
    repository: &TrackedRepository,
    policy: RepositoryUrlPolicy,
) -> anyhow::Result<BTreeMap<String, String>> {
    if !cache.join("HEAD").is_file() {
        let parent = cache.parent().ok_or_else(|| anyhow::anyhow!("cache has no parent"))?;
        std::fs::create_dir_all(parent)?;
        git(
            Some(parent),
            &["init", "--quiet", "--bare", &cache.display().to_string()],
        )?;
    }
    // `ls-remote` lists what exists, so a declared branch that does not exist
    // (yet, or any more) is simply absent rather than a fetch error. It and
    // the fetch are the two commands that talk to the remote, so both run
    // under the URL policy.
    let advertised = git_remote(
        cache,
        &["ls-remote", "--heads", "--", repository.url.as_str()],
        policy,
    )?;
    let mut matched = Vec::new();
    for line in advertised.lines() {
        let Some((_, reference)) = line.split_once('\t') else {
            continue;
        };
        let Some(branch) = reference.strip_prefix("refs/heads/") else {
            continue;
        };
        if repository.branches.iter().any(|pattern| glob_matches(pattern, branch)) {
            matched.push(branch.to_string());
        }
    }
    let mut tips = BTreeMap::new();
    if matched.is_empty() {
        return Ok(tips);
    }
    let refspecs: Vec<String> =
        matched.iter().map(|b| format!("+refs/heads/{b}:refs/feed/heads/{b}")).collect();
    let mut args = vec![
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        "--",
        repository.url.as_str(),
    ];
    args.extend(refspecs.iter().map(String::as_str));
    git_remote(cache, &args, policy)?;
    // The tips are what was fetched, not what `ls-remote` advertised a moment
    // earlier: the objects of a fetched tip are certainly in the cache.
    for branch in matched {
        let tip = git(
            Some(cache),
            &[
                "rev-parse",
                "--verify",
                &format!("refs/feed/heads/{branch}^{{commit}}"),
            ],
        )?;
        tips.insert(branch, tip);
    }
    Ok(tips)
}

/// A commit a ref update made reachable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    /// Its SHA.
    pub sha: String,
    /// Its parents' SHAs.
    pub parents: Vec<String>,
    /// The first line of its message.
    pub subject: String,
}

struct PlannedUpdate {
    commits: Vec<CommitInfo>,
    forced: bool,
}

fn commit_exists(cache: &Path, sha: &str) -> bool {
    git_ok(
        Some(cache),
        &["cat-file", "-e", &format!("{sha}^{{commit}}")],
    )
}

/// The commits `new` makes reachable beyond every recorded tip, oldest first,
/// and whether the update is a non-fast-forward.
fn plan_ref_update(
    cache: &Path,
    old: Option<&str>,
    new: Option<&str>,
    boundaries: &[String],
) -> anyhow::Result<PlannedUpdate> {
    let Some(new) = new else {
        return Ok(PlannedUpdate {
            commits: Vec::new(),
            forced: false,
        });
    };
    let forced = match old {
        Some(old) if commit_exists(cache, old) => {
            !git_ok(Some(cache), &["merge-base", "--is-ancestor", old, new])
        }
        _ => false,
    };
    // Records separated by RS (0x1e), fields by US (0x1f).
    let mut args: Vec<String> = vec![
        "log".into(),
        "--topo-order".into(),
        "--reverse".into(),
        "--format=%H%x1f%P%x1f%s%x1e".into(),
        new.to_string(),
    ];
    let present: Vec<&String> = boundaries.iter().filter(|tip| commit_exists(cache, tip)).collect();
    if !present.is_empty() {
        args.push("--not".into());
        args.extend(present.into_iter().cloned());
    }
    args.push("--".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = String::from_utf8(git_bytes(Some(cache), &refs)?)?;
    let commits = output
        .split('\x1e')
        .map(str::trim)
        .filter(|record| !record.is_empty())
        .map(|record| {
            let mut fields = record.split('\x1f');
            let sha = fields.next().unwrap_or_default().to_string();
            let parents = fields
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_string)
                .collect();
            let subject = fields.next().unwrap_or_default().to_string();
            CommitInfo {
                sha,
                parents,
                subject,
            }
        })
        .collect();
    Ok(PlannedUpdate { commits, forced })
}

/// How a commit changed a path, relative to its only parent (or to nothing,
/// for a root commit). Renames are reported as a deletion and an addition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathChange {
    /// The path appeared.
    Added,
    /// The path's content or mode changed.
    Modified,
    /// The path disappeared.
    Deleted,
}

fn changed_paths(cache: &Path, commit: &CommitInfo) -> anyhow::Result<Vec<(PathChange, String)>> {
    // `-z` keeps paths verbatim; `--root` diffs a root commit against nothing.
    // https://git-scm.com/docs/git-diff-tree
    let output = git_bytes(
        Some(cache),
        &[
            "diff-tree",
            "--no-commit-id",
            "--no-renames",
            "-r",
            "-z",
            "--name-status",
            "--root",
            &commit.sha,
        ],
    )?;
    let mut fields = output.split(|byte| *byte == 0).filter(|field| !field.is_empty());
    let mut changes = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        let change = match status.first() {
            Some(b'A') => PathChange::Added,
            Some(b'D') => PathChange::Deleted,
            Some(b'M') | Some(b'T') => PathChange::Modified,
            _ => continue,
        };
        changes.push((change, String::from_utf8_lossy(path).into_owned()));
    }
    Ok(changes)
}

/// Which revision of a path a derivation reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revision {
    /// The commit's only parent.
    Parent,
    /// The commit itself.
    Commit,
}

fn read_blob(
    cache: &Path,
    commit: &CommitInfo,
    revision: Revision,
    path: &str,
) -> anyhow::Result<String> {
    let object = match revision {
        Revision::Commit => format!("{}:{path}", commit.sha),
        Revision::Parent => match commit.parents.first() {
            Some(parent) => format!("{parent}:{path}"),
            None => return Ok(String::new()),
        },
    };
    Ok(
        String::from_utf8_lossy(&git_bytes(Some(cache), &["cat-file", "blob", &object])?)
            .into_owned(),
    )
}

// ---------------------------------------------------------------------------
// Derivation
// ---------------------------------------------------------------------------

/// An issue, plan or decision event a commit's changed paths derive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedEvent {
    /// Its class.
    pub class: FeedClass,
    /// Its kind.
    pub kind: &'static str,
    /// The path it names.
    pub path: String,
    /// The milestone it names, for a status transition.
    pub milestone_id: Option<String>,
    /// What distinguishes two events of one kind on one path of one commit
    /// (the milestone, the glossary term).
    pub discriminator: Option<String>,
    /// Kind-specific detail.
    pub payload: Option<serde_json::Value>,
}

impl DerivedEvent {
    fn into_event(self, repository: &str, commit: &CommitInfo) -> NewFeedEvent {
        let dedup_key = format!(
            "derived:{repository}:{}:{}:{}:{}",
            commit.sha,
            self.kind,
            self.path,
            self.discriminator.as_deref().unwrap_or("")
        );
        NewFeedEvent {
            class: self.class,
            kind: self.kind.to_string(),
            artifact: FeedArtifact {
                repository: Some(repository.to_string()),
                commit_sha: Some(commit.sha.clone()),
                path: Some(self.path),
                milestone_id: self.milestone_id,
                ..FeedArtifact::default()
            },
            payload: self.payload,
            dedup_key,
            observed_at: None,
        }
    }
}

/// The glossary whose entry additions are decision events.
pub const GLOSSARY_PATH: &str = "specs/Glossary.md";

/// Whether `path` is a milestone file the plan class watches:
/// `milestones/<name>.org`, directly under `milestones/`.
fn is_milestone_file(path: &str) -> bool {
    path.strip_prefix("milestones/")
        .is_some_and(|name| !name.contains('/') && name.ends_with(".org"))
}

/// The terms a glossary defines: each `**Term**` line and each `### Term`
/// heading (`specs/Glossary.md` uses both forms).
pub fn glossary_terms(content: &str) -> BTreeSet<String> {
    content
        .lines()
        .filter_map(|line| {
            let line = line.trim_end();
            if let Some(term) = line.strip_prefix("### ") {
                return Some(term.trim().to_string());
            }
            line.strip_prefix("**")
                .and_then(|rest| rest.strip_suffix("**"))
                .filter(|term| !term.is_empty() && !term.contains("**"))
                .map(|term| term.trim().to_string())
        })
        .collect()
}

/// Derive the issue, plan and decision events of one non-merge commit from
/// its changed paths. `read(revision, path)` answers a path's content at the
/// commit or at its parent.
pub fn derive_path_events(
    changes: &[(PathChange, String)],
    mut read: impl FnMut(&CommitInfo, Revision, &str) -> anyhow::Result<String>,
    commit: &CommitInfo,
) -> anyhow::Result<Vec<DerivedEvent>> {
    let mut events = Vec::new();
    for (change, path) in changes {
        if path.starts_with("issues/") {
            let kind = match change {
                PathChange::Added => Some(kinds::ISSUE_OPENED),
                PathChange::Deleted => Some(kinds::ISSUE_CLOSED),
                PathChange::Modified => None,
            };
            if let Some(kind) = kind {
                events.push(DerivedEvent {
                    class: FeedClass::Issue,
                    kind,
                    path: path.clone(),
                    milestone_id: None,
                    discriminator: None,
                    payload: None,
                });
            }
        }
        if is_milestone_file(path) && *change != PathChange::Deleted {
            let before = match change {
                PathChange::Added => String::new(),
                _ => read(commit, Revision::Parent, path)?,
            };
            let after = read(commit, Revision::Commit, path)?;
            let (before, after) = (plan_facts(&before), plan_facts(&after));
            let previous: BTreeMap<&str, &str> = before
                .statuses
                .iter()
                .map(|(id, status)| (id.as_str(), status.as_str()))
                .collect();
            for (id, status) in &after.statuses {
                if let Some(from) = previous.get(id.as_str()).filter(|from| *from != status) {
                    events.push(DerivedEvent {
                        class: FeedClass::Plan,
                        kind: kinds::MILESTONE_STATUS,
                        path: path.clone(),
                        milestone_id: Some(id.clone()),
                        discriminator: Some(id.clone()),
                        payload: Some(json!({ "from": from, "to": status })),
                    });
                }
            }
            if after.executive_summary.is_some()
                && before.executive_summary != after.executive_summary
            {
                events.push(DerivedEvent {
                    class: FeedClass::Plan,
                    kind: kinds::EXECUTIVE_SUMMARY,
                    path: path.clone(),
                    milestone_id: None,
                    discriminator: None,
                    payload: Some(json!({
                        "from": before.executive_summary,
                        "to": after.executive_summary,
                    })),
                });
            }
        }
        if path == GLOSSARY_PATH && *change != PathChange::Deleted {
            let before = match change {
                PathChange::Added => BTreeSet::new(),
                _ => glossary_terms(&read(commit, Revision::Parent, path)?),
            };
            for term in glossary_terms(&read(commit, Revision::Commit, path)?).difference(&before) {
                events.push(DerivedEvent {
                    class: FeedClass::Decision,
                    kind: kinds::GLOSSARY_ENTRY,
                    path: path.clone(),
                    milestone_id: None,
                    discriminator: Some(term.clone()),
                    payload: Some(json!({ "term": term })),
                });
            }
        }
        if path.starts_with("specs/") && *change == PathChange::Added {
            events.push(DerivedEvent {
                class: FeedClass::Decision,
                kind: kinds::SPEC_ADDED,
                path: path.clone(),
                milestone_id: None,
                discriminator: None,
                payload: None,
            });
        }
    }
    Ok(events)
}

fn commit_dedup_key(repository: &str, sha: &str) -> String {
    format!("commit:{repository}:{sha}")
}

fn commit_event(repository: &TrackedRepository, branch: &str, commit: &CommitInfo) -> NewFeedEvent {
    NewFeedEvent {
        class: FeedClass::VersionControl,
        kind: if commit.parents.len() > 1 {
            kinds::MERGE
        } else {
            kinds::COMMIT
        }
        .to_string(),
        artifact: FeedArtifact {
            repository: Some(repository.repository.clone()),
            ref_name: Some(branch.to_string()),
            commit_sha: Some(commit.sha.clone()),
            ..FeedArtifact::default()
        },
        payload: Some(json!({ "parents": commit.parents, "subject": commit.subject })),
        dedup_key: commit_dedup_key(&repository.repository, &commit.sha),
        observed_at: None,
    }
}

fn ref_event(
    repository: &TrackedRepository,
    branch: &str,
    old: Option<&str>,
    new: Option<&str>,
    forced: bool,
) -> NewFeedEvent {
    let kind = match (old, new) {
        (None, Some(_)) => kinds::BRANCH_CREATED,
        (Some(_), None) => kinds::BRANCH_DELETED,
        _ => kinds::BRANCH_ADVANCED,
    };
    NewFeedEvent {
        class: FeedClass::VersionControl,
        kind: kind.to_string(),
        artifact: FeedArtifact {
            repository: Some(repository.repository.clone()),
            ref_name: Some(branch.to_string()),
            commit_sha: new.or(old).map(str::to_string),
            ..FeedArtifact::default()
        },
        payload: Some(json!({ "from": old, "to": new, "forced": forced })),
        // The ref update is made exactly-once by the guarded tip move, not by
        // this key: a branch may legitimately move A→B, B→A and A→B again,
        // and each move is an event.
        dedup_key: format!(
            "ref:{}:{branch}:{}",
            repository.repository,
            uuid::Uuid::new_v4()
        ),
        observed_at: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A multi-tenant server fetches network URLs only: local paths,
    /// `file://`, Windows drives, other schemes and remote helpers are
    /// refused; the network forms Git accepts pass.
    #[test]
    fn network_only_refuses_local_and_helper_urls() {
        for url in [
            "https://git.example.invalid/acme/app.git",
            "HTTPS://git.example.invalid/app.git",
            "http://git.example.invalid/app.git",
            "ssh://git@git.example.invalid/acme/app.git",
            "git://git.example.invalid/app.git",
            "git@git.example.invalid:acme/app.git",
            "git.example.invalid:acme/app.git",
        ] {
            assert!(check_network_url(url).is_ok(), "{url} refused");
        }
        for url in [
            "",
            "/srv/git/app.git",
            "./app.git",
            "../app.git",
            "app.git",
            "file:///srv/git/app.git",
            "FILE:///srv/git/app.git",
            "file://localhost/srv/git/app.git",
            "C:\\repos\\app.git",
            "c:/repos/app.git",
            "ext::sh -c touch% /tmp/pwned",
            "fd::17",
            "ftp://git.example.invalid/app.git",
            "https:///app.git",
            "ssh://git@/app.git",
            "/srv/git/a:b.git",
            "host:",
            "https://git.example.invalid/a b.git",
        ] {
            assert!(check_network_url(url).is_err(), "{url} accepted");
        }
    }

    /// The declaration check applies the policy: a local URL is refused under
    /// `NetworkOnly` and accepted under `AnyUrl`.
    #[test]
    fn declarations_follow_the_url_policy() {
        let repository = TrackedRepository {
            org_id: "org".into(),
            workspace_uid: "ws_A".into(),
            repository: "app".into(),
            url: "/srv/git/app.git".into(),
            branches: vec!["main".into()],
        };
        assert!(validate_declaration(&repository, RepositoryUrlPolicy::AnyUrl).is_ok());
        let error = validate_declaration(&repository, RepositoryUrlPolicy::NetworkOnly)
            .expect_err("a local URL is refused");
        assert!(error.to_string().contains("is a local path"), "{error}");
    }

    /// The commands that talk to the remote carry the transport allow-list
    /// under `NetworkOnly`, both as `-c` options and as `GIT_ALLOW_PROTOCOL`
    /// (which, inherited from the server's environment, would otherwise
    /// override `protocol.allow`); under `AnyUrl` they carry neither, so an
    /// operator's own setting stays in force.
    #[test]
    fn remote_commands_pin_the_transport_allow_list() {
        let cache = Path::new("/nonexistent-cache");
        let (command, full) = remote_command(
            cache,
            &["ls-remote", "--", "u"],
            RepositoryUrlPolicy::NetworkOnly,
        );
        assert!(full.contains(&"protocol.allow=never"), "{full:?}");
        assert_eq!(full[full.len() - 3..], ["ls-remote", "--", "u"]);
        let allowed: Vec<_> = command
            .get_envs()
            .filter(|(key, _)| *key == "GIT_ALLOW_PROTOCOL")
            .map(|(_, value)| value.map(|v| v.to_os_string()))
            .collect();
        assert_eq!(allowed, vec![Some(NETWORK_GIT_ALLOW_PROTOCOL.into())]);

        let (command, full) = remote_command(
            cache,
            &["ls-remote", "--", "u"],
            RepositoryUrlPolicy::AnyUrl,
        );
        assert_eq!(full, ["ls-remote", "--", "u"]);
        assert!(command.get_envs().all(|(key, _)| key != "GIT_ALLOW_PROTOCOL"));
    }

    /// Git itself refuses a `file://` remote under `NetworkOnly`, past the
    /// textual URL check (which a declaration normally meets first), and
    /// fetches it under `AnyUrl`.
    #[test]
    fn network_only_git_refuses_the_file_transport() {
        let dir = tempfile::tempdir().expect("tempdir");
        let remote = dir.path().join("remote.git");
        git(
            None,
            &["init", "--quiet", "--bare", &remote.display().to_string()],
        )
        .expect("init");
        let url = format!("file://{}", remote.display());
        let refused = remote_command(
            dir.path(),
            &["ls-remote", "--heads", "--", &url],
            RepositoryUrlPolicy::NetworkOnly,
        );
        let error = run_git(refused.0, &refused.1).expect_err("file transport refused");
        assert!(
            error.to_string().contains("transport 'file' not allowed"),
            "{error}"
        );
        let allowed = remote_command(
            dir.path(),
            &["ls-remote", "--heads", "--", &url],
            RepositoryUrlPolicy::AnyUrl,
        );
        run_git(allowed.0, &allowed.1).expect("negative control: AnyUrl lists the remote");
    }

    fn commit() -> CommitInfo {
        CommitInfo {
            sha: "c".into(),
            parents: vec!["p".into()],
            subject: "s".into(),
        }
    }

    #[test]
    fn globs_match_like_refspec_patterns() {
        assert!(glob_matches("main", "main"));
        assert!(!glob_matches("main", "main2"));
        assert!(glob_matches("feature/*", "feature/a/b"));
        assert!(!glob_matches("feature/*", "feature"));
        assert!(glob_matches("*", "anything/at/all"));
    }

    #[test]
    fn glossary_terms_are_bold_lines_and_third_level_headings() {
        let terms = glossary_terms(
            "# Glossary\n## Section\n**Session**\n- **Definition**: x\n### Team Key\n",
        );
        assert_eq!(
            terms.into_iter().collect::<Vec<_>>(),
            vec!["Session".to_string(), "Team Key".to_string()]
        );
    }

    #[test]
    fn a_modified_issue_and_a_deleted_milestone_file_derive_nothing() {
        let changes = vec![
            (PathChange::Modified, "issues/a.md".to_string()),
            (PathChange::Deleted, "milestones/x.org".to_string()),
            (PathChange::Modified, "specs/Other.md".to_string()),
            (PathChange::Added, "milestones/nested/y.org".to_string()),
        ];
        let events =
            derive_path_events(&changes, |_, _, _| Ok(String::new()), &commit()).expect("derive");
        assert!(events.is_empty(), "{events:?}");
    }
}
