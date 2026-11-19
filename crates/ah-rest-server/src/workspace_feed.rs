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
//! ## Whose credentials
//!
//! A single-tenant server ([`RepositoryUrlPolicy::AnyUrl`]) fetches as its
//! operator: Git runs in the server account's environment, with its
//! configuration, credential helpers, `~/.netrc`, SSH identities and agent,
//! because the repositories are the operator's own.
//!
//! A multi-tenant server ([`RepositoryUrlPolicy::NetworkOnly`]) fetches URLs
//! its tenants declare, so it must never lend them the server account's
//! credentials: a tenant naming a private repository the server can read
//! would otherwise receive its history in their log. **Every** Git process of
//! its sweep — the cache's `init`, `ls-remote`, `fetch` and the local reads —
//! runs from an empty environment that inherits only
//! [`ANONYMOUS_GIT_PASSED_VARIABLES`] (`PATH`, the locale, TLS trust anchors,
//! the egress proxy), with `HOME` and `XDG_CONFIG_HOME` in a fresh, empty,
//! private directory removed after the sweep, no system or global Git
//! configuration (`GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`),
//! `credential.helper` and `http.extraHeader` reset, `http.emptyAuth` off and
//! no Kerberos ticket cache, no askpass program and no prompt, no SSH agent,
//! and an SSH command that offers no identity and trusts no host key
//! ([`ANONYMOUS_GIT_SSH_COMMAND`]). The transport allow-list is still applied
//! with `-c` and `GIT_ALLOW_PROTOCOL`, and it admits https, http and git only:
//! SSH always authenticates, so an anonymous SSH fetch could reach nothing.
//! Such a server therefore sweeps public repositories only. A repository that
//! needs a credential fails visibly: the sweep logs it and reports it as
//! unreachable, with Git's reason, and records nothing for it. Scoped
//! repository credentials, released for one tenant's repository by the
//! admission path planned with Workspace-and-Execution-Profiles WA5, will
//! make private repositories reachable; until then nothing releases one to
//! the sweep.
//!
//! ## Whose network
//!
//! A single-tenant server fetches its operator's repositories from wherever
//! they are, with Git's own redirect handling.
//!
//! A multi-tenant server must not lend its tenants its network position
//! either (`specs/Hosted-Tenant-Isolation.md` § "The server's network
//! position"): a tenant URL naming a loopback service, an internal anonymous
//! Git server or the cloud metadata address would otherwise be fetched from
//! inside the server's network (SSRF). Before the network commands of a
//! repository's sweep run, its host is resolved **once**, through the
//! producer's [`HostResolver`] (the system resolver unless
//! [`CommitProducer::with_resolver`] says otherwise), and every address is
//! vetted by the server's outbound address policy
//! ([`crate::outbound_address::vet_host`]): a non-global address that the
//! operator's allow-list ([`FETCH_ALLOW_KEY`],
//! [`CommitProducer::with_fetch_allow_list`]) does not admit makes the
//! repository unreachable, with the host, the address and its class in the
//! reason the sweep logs and reports; no request is sent and nothing is
//! recorded. Both network commands (`ls-remote`, `fetch`) are then pinned to
//! the vetted addresses, so a DNS answer that changes after the check (DNS
//! rebinding) cannot reach a refused address: `http.curloptResolve` for
//! `http`/`https` (Git 2.34 or later, [`MIN_PINNING_GIT`], checked once per
//! producer: an older Git would ignore the option silently, so it fetches
//! nothing), the vetted address in place of the host name for `git://`. And
//! they follow no redirect (`http.followRedirects=false`, which also refuses
//! `http-alternates`), because a redirect's destination is chosen by the
//! remote after the check and would be connected to unpinned; a remote that
//! redirects (a renamed repository, say) is reported unreachable. Through an
//! operator's egress proxy the proxy connects and resolves, so the pin binds
//! direct connections only and the proxy's own policy must refuse
//! non-global destinations.
//!
//! # What declares the branches
//!
//! The producer takes its tracked repositories from a
//! [`TrackedRepositorySource`]. Which source a server uses is wiring, not
//! this module's concern; see [`spawn_commit_sweep`].

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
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
use crate::outbound_address::{HostResolver, OutboundAllowList, SystemResolver, vet_host};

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

/// A workspace the source could not plan, and so could not declare any
/// repository of: its materializer is not one the server can run, its
/// membership cannot be planned, or its recorded resolution cannot be read.
/// Reported by every sweep until it is fixed, never dropped silently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsweptWorkspace {
    /// The owning organization.
    pub org_id: String,
    /// The workspace (`ws_<ULID>`).
    pub workspace_uid: String,
    /// The materializer the workspace names (`None`: the built-in plain Git
    /// one).
    pub materializer: Option<String>,
    /// Why it is not swept.
    pub reason: String,
}

/// What a source declares for one sweep: the repositories to sweep, and the
/// workspaces it could not plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackedDeclarations {
    /// Every repository to sweep now.
    pub repositories: Vec<TrackedRepository>,
    /// The workspaces that are not swept, and why.
    pub unswept: Vec<UnsweptWorkspace>,
}

/// Where the producer learns which repositories and branches to track.
#[async_trait]
pub trait TrackedRepositorySource: Send + Sync {
    /// Every repository to sweep now.
    async fn tracked_repositories(&self) -> anyhow::Result<Vec<TrackedRepository>>;

    /// Every repository to sweep now, and the workspaces that are not swept.
    /// A source that plans workspaces through materializers overrides this;
    /// the default has nothing to report.
    async fn declarations(&self) -> anyhow::Result<TrackedDeclarations> {
        Ok(TrackedDeclarations {
            repositories: self.tracked_repositories().await?,
            unswept: Vec::new(),
        })
    }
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

/// One sweep's report: what happened to each repository, and the workspaces
/// that were not swept at all.
#[derive(Debug)]
pub struct SweepReport {
    /// The report of each repository swept.
    pub repositories: Vec<RepositorySweepReport>,
    /// The workspaces the source could not plan, with the reasons it logged.
    pub unswept: Vec<UnsweptWorkspace>,
}

/// Which repository URLs the producer may fetch, and with whose credentials.
///
/// A multi-tenant server fetches what its tenants' workspaces declare, so a
/// declaration must not be able to make it read what only the server may
/// read. Not its filesystem: a local path or a `file://` URL would fetch
/// whatever repository the server's account can read, and record its history
/// in a tenant's log. Nor its credentials: a URL naming a private repository
/// the server's account can read (through a credential helper,
/// `~/.git-credentials`, `~/.netrc`, an SSH identity or agent) would do the
/// same over the network — a confused deputy. Such a server takes anonymous
/// network URLs only ([`check_network_url`]), runs every Git command that
/// talks to the remote with the transport allow-list of
/// [`NETWORK_PROTOCOL_ALLOW_LIST`], so Git itself refuses any other
/// transport too, and runs every Git command of the sweep without ambient
/// credentials ("Git" in the module documentation). It reaches public
/// repositories only; one that needs a credential is reported unreachable.
/// A single-tenant server's repositories are its operator's: it fetches them
/// as its operator, with local remotes and the operator's credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepositoryUrlPolicy {
    /// Any URL Git accepts, local paths and `file://` included, fetched with
    /// the server account's own Git configuration and credentials.
    #[default]
    AnyUrl,
    /// Anonymous network URLs only: `https://`, `http://` and `git://`,
    /// fetched with no credential the server's account holds, from globally
    /// routable addresses only unless the operator allow-lists a host or
    /// network ("Whose network" in the module documentation).
    ///
    /// SSH (`ssh://` and the scp-like `[user@]host:path`) is refused: SSH
    /// always authenticates, so with no credential to offer it reaches no
    /// repository (forges refuse even public ones to an unauthenticated
    /// client), and the server has no trusted host key to verify a tenant's
    /// host against. Scoped repository credentials, released for one
    /// tenant's repository, are planned with the admission path that releases
    /// credential references (Workspace-and-Execution-Profiles WA5); they
    /// will make private repositories, SSH ones included, reachable.
    NetworkOnly,
}

/// The URL schemes [`RepositoryUrlPolicy::NetworkOnly`] accepts, as Git
/// spells them (<https://git-scm.com/docs/git-clone#_git_urls>).
pub const NETWORK_URL_SCHEMES: [&str; 3] = ["https", "http", "git"];

/// Git configuration that allows exactly the anonymous network transports
/// and refuses every other one (`ssh`, `file`, `ext`, remote helpers), passed
/// as `-c` options under [`RepositoryUrlPolicy::NetworkOnly`]
/// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-protocolallow>).
pub const NETWORK_PROTOCOL_ALLOW_LIST: [&str; 4] = [
    "protocol.allow=never",
    "protocol.https.allow=always",
    "protocol.http.allow=always",
    "protocol.git.allow=always",
];

/// The transports of [`NETWORK_PROTOCOL_ALLOW_LIST`] as `GIT_ALLOW_PROTOCOL`
/// spells them (colon-separated), which Git lets override `protocol.allow`.
pub const NETWORK_GIT_ALLOW_PROTOCOL: &str = "https:http:git";

/// Why [`check_network_url`] refuses an SSH URL (see
/// [`RepositoryUrlPolicy::NetworkOnly`]).
const SSH_REFUSED: &str = "uses SSH, which this multi-tenant server does not fetch: it fetches \
                           without credentials, so only a public https, http or git repository \
                           can be swept until scoped repository credentials exist";

/// Whether `url` is a network URL a multi-tenant server may fetch: one of
/// [`NETWORK_URL_SCHEMES`] with a host. A local path, a `file://` URL, a
/// Windows drive path, an SSH URL (`ssh://`, or the scp-like
/// `[user@]host:path` Git reads from a colon before any slash; see
/// [`RepositoryUrlPolicy::NetworkOnly`]), another scheme and Git's
/// remote-helper syntax `<transport>::<address>` (which can run a program)
/// are refused.
pub fn check_network_url(url: &str) -> Result<(), String> {
    let refuse = |why: &str| Err(format!("repository URL {url:?} {why}"));
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return refuse("is empty or contains whitespace or control characters");
    }
    if url.contains("::") {
        return refuse("names a Git remote helper (`<transport>::<address>`)");
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if scheme == "ssh" {
            return refuse(SSH_REFUSED);
        }
        if !NETWORK_URL_SCHEMES.contains(&scheme.as_str()) {
            return refuse("is not an https, http or git URL");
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
        // The scp-like `[user@]host:path` is SSH.
        Some((host, path))
            if !host.contains('/')
                && !path.is_empty()
                && !host.rsplit('@').next().unwrap_or_default().is_empty() =>
        {
            refuse(SSH_REFUSED)
        }
        _ => refuse("is a local path"),
    }
}

/// The commit producer.
pub struct CommitProducer {
    db: Arc<Database>,
    cache_root: PathBuf,
    url_policy: RepositoryUrlPolicy,
    git_program: PathBuf,
    egress: Egress,
}

impl CommitProducer {
    /// A producer recording into `db`, caching fetched repositories under
    /// `cache_root`.
    pub fn new(db: Arc<Database>, cache_root: impl Into<PathBuf>) -> Self {
        Self {
            db,
            cache_root: cache_root.into(),
            url_policy: RepositoryUrlPolicy::default(),
            git_program: PathBuf::from("git"),
            egress: Egress {
                allow: OutboundAllowList::none(),
                resolver: Arc::new(SystemResolver),
                pinning: Arc::new(OnceLock::new()),
            },
        }
    }

    /// The same producer, fetching only what `policy` allows, with the
    /// credentials it allows.
    pub fn with_url_policy(mut self, policy: RepositoryUrlPolicy) -> Self {
        self.url_policy = policy;
        self
    }

    /// The same producer, running `program` as Git: an absolute path, or a
    /// bare name looked up on `PATH` (the default is `git`). Every Git
    /// process of the sweep runs it, with the environment the URL policy
    /// prescribes.
    pub fn with_git_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.git_program = program.into();
        self.egress.pinning = Arc::new(OnceLock::new());
        self
    }

    /// The same producer, letting a [`RepositoryUrlPolicy::NetworkOnly`]
    /// sweep reach the non-global hosts and networks `allow` names (the
    /// server's `workspace-feed.fetch-allow`; see "Whose network" in the
    /// module documentation). Empty by default.
    pub fn with_fetch_allow_list(mut self, allow: OutboundAllowList) -> Self {
        self.egress.allow = allow;
        self
    }

    /// The same producer, resolving repository hosts through `resolver`
    /// rather than the system resolver. Only a
    /// [`RepositoryUrlPolicy::NetworkOnly`] sweep resolves hosts itself; its
    /// Git connects to the addresses this resolver answered and to no other.
    pub fn with_resolver(mut self, resolver: Arc<dyn HostResolver>) -> Self {
        self.egress.resolver = resolver;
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

    /// Sweep what `declarations` lists, and report the workspaces it could not
    /// plan next to the repositories it did: a workspace that is not swept is
    /// part of the sweep's result, not an absence in it.
    pub async fn sweep_declarations(&self, declarations: &TrackedDeclarations) -> SweepReport {
        SweepReport {
            repositories: self.sweep(&declarations.repositories).await,
            unswept: declarations.unswept.clone(),
        }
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
        let program = self.git_program.clone();
        let cache_root = self.cache_root.clone();
        let egress = self.egress.clone();
        // Validation runs `git check-ref-format`, so it belongs off the runtime
        // threads with the fetch. `_anonymous_home` keeps the isolated home of
        // an anonymous sweep alive (and empty) until every Git process of this
        // repository's sweep has run; it is removed when it drops.
        let (git, _anonymous_home, current) = blocking(move || {
            let (git, home) = GitRunner::for_policy(program, policy, &cache_root)?;
            validate_declaration(&git, &fetch_target)?;
            let current = fetch_tracked_branches(&git, &fetch_cache, &fetch_target, &egress)?;
            Ok((git, home, current))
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
            let plan_git = git.clone();
            let (old_tip, new_tip) = (old.clone(), new.clone());
            let candidates = blocking(move || {
                plan_ref_update(
                    &plan_git,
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
            let derive_git = git.clone();
            let derive_repository = repository.clone();
            let derive_branch = branch.clone();
            let mut events = blocking(move || {
                let mut events = Vec::new();
                for commit in &fresh {
                    events.push(commit_event(&derive_repository, &derive_branch, commit));
                    if commit.parents.len() <= 1 {
                        let changes = changed_paths(&derive_git, &derive_cache, commit)?;
                        let read = |commit: &CommitInfo, revision: Revision, path: &str| {
                            read_blob(&derive_git, &derive_cache, commit, revision, path)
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
    spawn_commit_sweep_notifying(producer, source, interval, None)
}

/// [`spawn_commit_sweep`], waking `swept` after every sweep that ran (a
/// permit is stored when nobody waits, so a sweep that ends while its
/// listener is busy is not lost). The named starting-point maintenance
/// worker listens: it reads the heads each sweep recorded
/// (`specs/Named-Starting-Points.md` § "Preparation", "Tracked-ref
/// maintenance").
pub fn spawn_commit_sweep_notifying(
    producer: Arc<CommitProducer>,
    source: Arc<dyn TrackedRepositorySource>,
    interval: Duration,
    swept: Option<Arc<tokio::sync::Notify>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match source.declarations().await {
                Ok(declarations) => {
                    // The source logged why each workspace is unswept.
                    producer.sweep_declarations(&declarations).await;
                    if let Some(swept) = &swept {
                        swept.notify_one();
                    }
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

fn validate_declaration(git: &GitRunner, repository: &TrackedRepository) -> anyhow::Result<()> {
    if repository.workspace_uid.is_empty() || repository.repository.is_empty() {
        anyhow::bail!("a tracked repository needs a workspace and an identifier");
    }
    if repository.url.is_empty() || repository.url.starts_with('-') {
        anyhow::bail!("repository {} has an invalid URL", repository.repository);
    }
    if git.policy() == RepositoryUrlPolicy::NetworkOnly {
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
            && git.ok(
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

/// The only variables an anonymous Git process inherits from the server's
/// environment: where programs are, the locale and time zone, the temporary
/// directory, the TLS trust anchors (on Nix hosts Git's libcurl finds them
/// only through these), the operator's egress proxy (the server's path to
/// the network, not a credential for any repository) and what a Windows
/// process needs to start at all. None of them names a credential, a Git
/// configuration source, a credential helper, an askpass program or an SSH
/// agent. (Names are compared exactly on Unix and case-insensitively on
/// Windows, so both spellings of the proxy variables are listed.)
pub const ANONYMOUS_GIT_PASSED_VARIABLES: &[&str] = &[
    "PATH",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TZ",
    "TMPDIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NIX_SSL_CERT_FILE",
    "CURL_CA_BUNDLE",
    "GIT_SSL_CAINFO",
    "GIT_SSL_CAPATH",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "SYSTEMROOT",
    "WINDIR",
    "PATHEXT",
    "TEMP",
    "TMP",
];

/// The SSH command of an anonymous Git process: no configuration file, no
/// identity (not even the defaults), no agent, no password or keyboard
/// prompt, and strict host-key checking against empty known-hosts files, so
/// it can authenticate to nothing and trusts no host
/// (<https://man.openbsd.org/ssh_config>). The anonymous transport allow-list
/// already refuses SSH ([`NETWORK_PROTOCOL_ALLOW_LIST`]); this is the second
/// wall, which also holds against an SSH that reads `~/.ssh` through the
/// password database rather than `HOME`.
pub const ANONYMOUS_GIT_SSH_COMMAND: &str = "ssh -F /dev/null -o IdentitiesOnly=yes \
     -o IdentityFile=none -o IdentityAgent=none -o PubkeyAuthentication=no \
     -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no \
     -o GSSAPIAuthentication=no -o BatchMode=yes -o StrictHostKeyChecking=yes \
     -o UserKnownHostsFile=/dev/null -o GlobalKnownHostsFile=/dev/null";

/// Configuration every anonymous Git process carries as `-c` options. Git
/// reads no configuration file but the repository's own then (the producer's
/// cache, which nothing but the producer writes), so these restate the
/// defaults as a second wall: no credential helper (an empty value resets the
/// list), no extra HTTP header (an empty value resets it), and no
/// "empty" Negotiate authentication, which would let libcurl offer an ambient
/// Kerberos ticket
/// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-credentialhelper>,
/// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpextraHeader>,
/// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpemptyAuth>).
const ANONYMOUS_GIT_CONFIG: [&str; 4] = [
    "credential.helper=",
    "http.extraHeader=",
    "http.emptyAuth=false",
    "core.askPass=",
];

/// The environment a Git process of the sweep runs in.
#[derive(Debug, Clone)]
enum GitEnvironment {
    /// The server account's own (single-tenant): its configuration and
    /// credentials, less the variables that redirect Git to another
    /// repository.
    Inherited,
    /// No ambient credentials (multi-tenant): built from an empty
    /// environment, with `home` (an empty directory the sweep owns) as `HOME`
    /// and `XDG_CONFIG_HOME`'s parent, no system or global configuration, no
    /// netrc, no SSH agent or identity and no prompt.
    Anonymous {
        /// The isolated, empty home directory.
        home: PathBuf,
    },
}

/// How the sweep runs Git: which executable, and in which environment. Every
/// Git process of a repository's sweep is made here, so none can miss the
/// environment its URL policy prescribes.
#[derive(Debug, Clone)]
struct GitRunner {
    program: PathBuf,
    environment: GitEnvironment,
}

impl GitRunner {
    /// A runner with the server's own environment.
    fn inherited(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            environment: GitEnvironment::Inherited,
        }
    }

    /// A runner with no ambient credentials, whose processes see `home` as
    /// their home directory.
    fn anonymous(program: impl Into<PathBuf>, home: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            environment: GitEnvironment::Anonymous { home: home.into() },
        }
    }

    /// The runner `policy` prescribes. Under
    /// [`RepositoryUrlPolicy::NetworkOnly`] it also makes the isolated home:
    /// a fresh, private (mode 0700), empty directory under `scratch_root`,
    /// which the caller keeps alive while the runner is used and which is
    /// removed when the returned guard drops. A fresh one per sweep, rather
    /// than a fixed path, means nothing a previous process left there can be
    /// read as configuration.
    fn for_policy(
        program: PathBuf,
        policy: RepositoryUrlPolicy,
        scratch_root: &Path,
    ) -> anyhow::Result<(Self, Option<tempfile::TempDir>)> {
        match policy {
            RepositoryUrlPolicy::AnyUrl => Ok((Self::inherited(program), None)),
            RepositoryUrlPolicy::NetworkOnly => {
                std::fs::create_dir_all(scratch_root).map_err(|error| {
                    anyhow::anyhow!("cannot create {}: {error}", scratch_root.display())
                })?;
                let home = tempfile::Builder::new()
                    .prefix(".anonymous-git-home-")
                    .tempdir_in(scratch_root)
                    .map_err(|error| {
                        anyhow::anyhow!("cannot create an isolated Git home: {error}")
                    })?;
                Ok((Self::anonymous(program, home.path()), Some(home)))
            }
        }
    }

    /// The URL policy this runner enforces.
    fn policy(&self) -> RepositoryUrlPolicy {
        match self.environment {
            GitEnvironment::Inherited => RepositoryUrlPolicy::AnyUrl,
            GitEnvironment::Anonymous { .. } => RepositoryUrlPolicy::NetworkOnly,
        }
    }

    /// A Git command in `dir` (or the current directory) with `args`, in this
    /// runner's environment.
    fn command(&self, dir: Option<&Path>, args: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        // A repository's hooks and configured helpers run under Git.
        ah_core::server_secrets::scrub_std(&mut command);
        if let Some(dir) = dir {
            command.arg("-C").arg(dir);
        }
        // No automatic gc: abandoned tips must stay available as boundaries.
        // https://git-scm.com/docs/git-config#Documentation/git-config.txt-gcauto
        command.args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"]);
        match &self.environment {
            GitEnvironment::Inherited => {
                for variable in REDIRECTING_VARIABLES {
                    command.env_remove(variable);
                }
            }
            GitEnvironment::Anonymous { home } => {
                for option in ANONYMOUS_GIT_CONFIG {
                    command.args(["-c", option]);
                }
                anonymous_environment(&mut command, home);
            }
        }
        command.args(args).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
        command
    }

    /// The stdout of a local Git command.
    fn bytes(&self, dir: Option<&Path>, args: &[&str]) -> anyhow::Result<Vec<u8>> {
        run_git(self.command(dir, args), args)
    }

    /// The trimmed stdout of a local Git command.
    fn text(&self, dir: Option<&Path>, args: &[&str]) -> anyhow::Result<String> {
        Ok(String::from_utf8_lossy(&self.bytes(dir, args)?).trim().to_string())
    }

    /// Whether a local Git command succeeds.
    fn ok(&self, dir: Option<&Path>, args: &[&str]) -> bool {
        self.command(dir, args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// Run a Git command that talks to the remote. Under
    /// [`RepositoryUrlPolicy::NetworkOnly`] the transport allow-list is passed
    /// both as `-c` options and as `GIT_ALLOW_PROTOCOL`: Git lets that
    /// variable override `protocol.allow`, so it is set here rather than left
    /// to the environment
    /// (<https://git-scm.com/docs/git#Documentation/git.txt-GITALLOWPROTOCOL>).
    ///
    /// `remote` is the vetted remote ([`RemoteTarget`]): its configuration —
    /// the connection pin and the redirect refusal of a `NetworkOnly` sweep —
    /// is passed as `-c` options before `args`, which name its URL.
    fn remote(&self, cache: &Path, remote: &RemoteTarget, args: &[&str]) -> anyhow::Result<String> {
        let (command, full) = self.remote_command(cache, &remote.config, args);
        let stdout = run_git(command, &full)?;
        Ok(String::from_utf8_lossy(&stdout).trim().to_string())
    }

    /// The command [`Self::remote`] runs, with its full arguments.
    fn remote_command(
        &self,
        cache: &Path,
        config: &[String],
        args: &[&str],
    ) -> (Command, Vec<String>) {
        let network_only = self.policy() == RepositoryUrlPolicy::NetworkOnly;
        let mut full: Vec<String> = Vec::new();
        if network_only {
            full.extend(
                NETWORK_PROTOCOL_ALLOW_LIST
                    .iter()
                    .flat_map(|option| ["-c".to_string(), (*option).to_string()]),
            );
        }
        full.extend(config.iter().flat_map(|option| ["-c".to_string(), option.clone()]));
        full.extend(args.iter().map(|arg| (*arg).to_string()));
        let full_refs: Vec<&str> = full.iter().map(String::as_str).collect();
        let mut command = self.command(Some(cache), &full_refs);
        if network_only {
            command.env("GIT_ALLOW_PROTOCOL", NETWORK_GIT_ALLOW_PROTOCOL);
        }
        (command, full)
    }
}

/// Give `command` the environment of an anonymous Git process, from a clean
/// slate: only [`ANONYMOUS_GIT_PASSED_VARIABLES`] are inherited, and the rest
/// is set here. With `HOME` and `XDG_CONFIG_HOME` inside the empty `home`,
/// `GIT_CONFIG_NOSYSTEM` and `GIT_CONFIG_GLOBAL=/dev/null`, Git reads no
/// configuration file but the repository's own, so no credential helper,
/// `~/.git-credentials` or `url.*.insteadOf` applies; libcurl finds no
/// `~/.netrc` in the empty home; `KRB5CCNAME` names a ticket cache that does
/// not exist; SSH runs as [`ANONYMOUS_GIT_SSH_COMMAND`]; and with no askpass
/// program, `SSH_ASKPASS_REQUIRE=never` and `GIT_TERMINAL_PROMPT=0`, a
/// request for a credential fails instead of being answered
/// (<https://git-scm.com/docs/git#_environment_variables>,
/// <https://git-scm.com/docs/gitcredentials>).
fn anonymous_environment(command: &mut Command, home: &Path) {
    command.env_clear();
    for name in ANONYMOUS_GIT_PASSED_VARIABLES {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_SSH_COMMAND", ANONYMOUS_GIT_SSH_COMMAND)
        .env("GIT_SSH_VARIANT", "ssh")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env(
            "KRB5CCNAME",
            format!("FILE:{}", home.join("no-kerberos-tickets").display()),
        );
}

/// Run a prepared Git command (`args` names it in the error): its stdout, or
/// its stderr as the error.
fn run_git<S: AsRef<str>>(mut command: Command, args: &[S]) -> anyhow::Result<Vec<u8>> {
    let output = command
        .reliable_output()
        .map_err(|error| anyhow::anyhow!("cannot run git: {error}"))?;
    if !output.status.success() {
        anyhow::bail!(
            "git {} failed: {}",
            args.iter().map(AsRef::as_ref).collect::<Vec<&str>>().join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

// ---------------------------------------------------------------------------
// Whose network: vetting and pinning the remote's addresses
// ---------------------------------------------------------------------------

/// The server configuration key that allow-lists non-global hosts and
/// networks for a multi-tenant sweep (`specs/Configuration.md`).
pub const FETCH_ALLOW_KEY: &str = "workspace-feed.fetch-allow";

/// The oldest Git with `http.curloptResolve` (Git 2.34,
/// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpcurloptResolve>),
/// which pins a multi-tenant sweep's connections to the vetted addresses.
/// An older Git ignores the option silently, so it must not run such a sweep.
pub const MIN_PINNING_GIT: (u32, u32) = (2, 34);

/// What a multi-tenant sweep may reach on the network, and how it resolves
/// host names (see "Whose network" in the module documentation).
#[derive(Clone)]
struct Egress {
    /// The operator's non-global exceptions.
    allow: OutboundAllowList,
    /// How repository hosts are resolved for vetting.
    resolver: Arc<dyn HostResolver>,
    /// Whether the producer's Git can pin connections ([`MIN_PINNING_GIT`]),
    /// asked once per producer and Git program.
    pinning: Arc<OnceLock<Result<(), String>>>,
}

/// The remote a sweep's network commands name: the URL to pass Git, and the
/// configuration that binds the connection to the vetted addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteTarget {
    /// The URL Git fetches.
    url: String,
    /// `-c` options for the network commands.
    config: Vec<String>,
}

impl RemoteTarget {
    /// The declared URL as is (a single-tenant sweep: no vetting, Git's own
    /// configuration in force).
    fn unvetted(url: &str) -> Self {
        Self {
            url: url.to_string(),
            config: Vec::new(),
        }
    }
}

/// Never follow an HTTP redirect, nor `http-alternates` (which Git treats as
/// redirects): the destination of a redirect is chosen by the remote, after
/// the vetting, and libcurl would resolve and connect to it unpinned
/// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpfollowRedirects>).
const NO_REDIRECTS: &str = "http.followRedirects=false";

/// Vet `url`'s host for a multi-tenant sweep and pin the connection to the
/// vetted addresses.
///
/// The host is resolved once, here, through the producer's resolver; the
/// fetch is refused when any address is non-global and not allow-listed
/// ([`crate::outbound_address::vet_host`]). Git then connects to exactly the
/// vetted addresses, so a DNS answer that changes before the connection (DNS
/// rebinding) cannot redirect it:
///
/// * `http`/`https`: the URL keeps its host name (TLS verification and
///   virtual hosting need it), and `http.curloptResolve=<host>:<port>:<addrs>`
///   seeds libcurl's resolver cache with the vetted addresses, which libcurl
///   uses instead of resolving the name
///   (<https://curl.se/libcurl/c/CURLOPT_RESOLVE.html>). The URL passed is
///   the one parsed here (normalized: lower-case, IDNA), so libcurl's host
///   is the pinned one;
/// * `git`: Git's own daemon transport resolves the name itself and has no
///   such option, so the URL's host is replaced by the first vetted address.
///   The daemon then receives the address, not the name, in its `host=`
///   request field (<https://git-scm.com/docs/gitprotocol-pack>), so a
///   daemon that serves virtual hosts by that name (`git daemon
///   --interpolated-path` with `%H`) answers for the address instead: such a
///   forge is reached over HTTP(S), which keeps the name.
///
/// Redirects are refused ([`NO_REDIRECTS`]). An IP literal is vetted as its
/// own address and needs no pin.
fn vet_remote(url: &str, egress: &Egress) -> Result<RemoteTarget, String> {
    let mut parsed =
        url::Url::parse(url).map_err(|error| format!("its URL cannot be parsed: {error}"))?;
    let host = parsed.host().map(|host| host.to_owned()).ok_or("its URL names no host")?;
    let git_daemon = parsed.scheme() == "git";
    // Git's daemon port (https://git-scm.com/docs/git-daemon); `url` knows
    // the HTTP defaults.
    let port = parsed
        .port_or_known_default()
        .or(git_daemon.then_some(9418))
        .ok_or("its URL names no port and its scheme has no default port")?;
    let addresses = vet_host(&host, port, &egress.allow, egress.resolver.as_ref())
        .map_err(|why| format!("{why} (`{FETCH_ALLOW_KEY}` in the server configuration)"))?;
    let mut config = vec![NO_REDIRECTS.to_string()];
    if let url::Host::Domain(name) = &host {
        if git_daemon {
            parsed
                .set_ip_host(addresses[0])
                .map_err(|()| "its URL cannot carry the vetted address".to_string())?;
        } else {
            let pinned: Vec<String> = addresses
                .iter()
                .map(|address| match address {
                    std::net::IpAddr::V4(v4) => v4.to_string(),
                    std::net::IpAddr::V6(v6) => format!("[{v6}]"),
                })
                .collect();
            let pinned = pinned.join(",");
            config.push(format!("http.curloptResolve={name}:{port}:{pinned}"));
            // libcurl matches a resolve entry by the exact name, trailing dot
            // included, but some libcurl versions strip a URL host's trailing
            // dot before the lookup. Pinning both spellings to the same
            // vetted addresses leaves neither lookup unpinned, whichever the
            // linked libcurl does.
            if let Some(bare) = name.strip_suffix('.') {
                config.push(format!("http.curloptResolve={bare}:{port}:{pinned}"));
            }
        }
    }
    Ok(RemoteTarget {
        url: parsed.to_string(),
        config,
    })
}

/// Whether `git` is at least [`MIN_PINNING_GIT`], from `git version`
/// ("git version 2.54.0", "git version 2.39.3 (Apple Git-145)",
/// "git version 2.45.1.windows.1").
fn check_pinning_git(git: &GitRunner) -> Result<(), String> {
    let version = git
        .text(None, &["version"])
        .map_err(|error| format!("cannot ask Git its version: {error:#}"))?;
    let numbers = version.strip_prefix("git version ").unwrap_or_default();
    let mut parts = numbers.split(['.', ' ']).map(|part| part.parse::<u32>());
    match (parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor))) if (major, minor) >= MIN_PINNING_GIT => Ok(()),
        (Some(Ok(_)), Some(Ok(_))) => Err(format!(
            "{version} cannot pin connections to vetted addresses (http.curloptResolve needs \
             Git {}.{} or later)",
            MIN_PINNING_GIT.0, MIN_PINNING_GIT.1
        )),
        _ => Err(format!("cannot read Git's version from {version:?}")),
    }
}

/// The remote `repository`'s network commands name: vetted and pinned under
/// [`RepositoryUrlPolicy::NetworkOnly`], the declared URL otherwise.
fn remote_target(
    git: &GitRunner,
    repository: &TrackedRepository,
    egress: &Egress,
) -> anyhow::Result<RemoteTarget> {
    if git.policy() != RepositoryUrlPolicy::NetworkOnly {
        return Ok(RemoteTarget::unvetted(&repository.url));
    }
    let refuse = |why: &str| {
        anyhow::anyhow!(
            "repository {} is unreachable: this multi-tenant server fetches only from globally \
             routable addresses: {why}",
            repository.repository
        )
    };
    egress
        .pinning
        .get_or_init(|| check_pinning_git(git))
        .as_ref()
        .map_err(|why| refuse(why))?;
    vet_remote(&repository.url, egress).map_err(|why| refuse(&why))
}

/// Fetch the declared branches into the cache and answer their tips.
fn fetch_tracked_branches(
    git: &GitRunner,
    cache: &Path,
    repository: &TrackedRepository,
    egress: &Egress,
) -> anyhow::Result<BTreeMap<String, String>> {
    // Vetted before the cache is touched: a refused repository leaves
    // nothing behind.
    let remote = remote_target(git, repository, egress)?;
    if !cache.join("HEAD").is_file() {
        let parent = cache.parent().ok_or_else(|| anyhow::anyhow!("cache has no parent"))?;
        std::fs::create_dir_all(parent)?;
        git.text(
            Some(parent),
            &["init", "--quiet", "--bare", &cache.display().to_string()],
        )?;
    }
    // A repository an anonymous sweep cannot read is reported as such, with
    // Git's own reason ("could not read Username ...", "Authentication
    // failed", a 401/403/404): a multi-tenant server holds no credential for
    // it, and must not say merely that the fetch failed.
    let unreachable = |error: anyhow::Error| {
        if git.policy() == RepositoryUrlPolicy::NetworkOnly {
            anyhow::anyhow!(
                "repository {} is unreachable: this multi-tenant server fetches without \
                 credentials, so only a public repository can be swept: {error:#}",
                repository.repository
            )
        } else {
            error
        }
    };
    // `ls-remote` lists what exists, so a declared branch that does not exist
    // (yet, or any more) is simply absent rather than a fetch error. It and
    // the fetch are the two commands that talk to the remote, so both run
    // under the URL policy's transport allow-list.
    let advertised = git
        .remote(
            cache,
            &remote,
            &["ls-remote", "--heads", "--", remote.url.as_str()],
        )
        .map_err(unreachable)?;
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
        remote.url.as_str(),
    ];
    args.extend(refspecs.iter().map(String::as_str));
    git.remote(cache, &remote, &args).map_err(unreachable)?;
    // The tips are what was fetched, not what `ls-remote` advertised a moment
    // earlier: the objects of a fetched tip are certainly in the cache.
    for branch in matched {
        let tip = git.text(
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

fn commit_exists(git: &GitRunner, cache: &Path, sha: &str) -> bool {
    git.ok(
        Some(cache),
        &["cat-file", "-e", &format!("{sha}^{{commit}}")],
    )
}

/// The commits `new` makes reachable beyond every recorded tip, oldest first,
/// and whether the update is a non-fast-forward.
fn plan_ref_update(
    git: &GitRunner,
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
        Some(old) if commit_exists(git, cache, old) => {
            !git.ok(Some(cache), &["merge-base", "--is-ancestor", old, new])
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
    let present: Vec<&String> =
        boundaries.iter().filter(|tip| commit_exists(git, cache, tip)).collect();
    if !present.is_empty() {
        args.push("--not".into());
        args.extend(present.into_iter().cloned());
    }
    args.push("--".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = String::from_utf8(git.bytes(Some(cache), &refs)?)?;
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

fn changed_paths(
    git: &GitRunner,
    cache: &Path,
    commit: &CommitInfo,
) -> anyhow::Result<Vec<(PathChange, String)>> {
    // `-z` keeps paths verbatim; `--root` diffs a root commit against nothing.
    // https://git-scm.com/docs/git-diff-tree
    let output = git.bytes(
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
    git: &GitRunner,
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
        String::from_utf8_lossy(&git.bytes(Some(cache), &["cat-file", "blob", &object])?)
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

    #[test]
    #[serial_test::parallel(env)]
    fn the_feeds_git_inherits_no_server_secret() {
        let command = GitRunner::inherited("git").command(None, &["status"]);
        assert!(ah_core::server_secrets::command_is_scrubbed(&command));
    }

    /// A multi-tenant server fetches anonymous network URLs only: local
    /// paths, `file://`, Windows drives, SSH, other schemes and remote helpers
    /// are refused; https, http and git URLs pass.
    #[test]
    #[serial_test::parallel(env)]
    fn network_only_refuses_local_and_helper_urls() {
        for url in [
            "https://git.example.invalid/acme/app.git",
            "HTTPS://git.example.invalid/app.git",
            "http://git.example.invalid/app.git",
            "git://git.example.invalid/app.git",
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
            "/srv/git/a:b.git",
            "host:",
            "https://git.example.invalid/a b.git",
        ] {
            assert!(check_network_url(url).is_err(), "{url} accepted");
        }
    }

    /// SSH URLs, `ssh://` and scp-like alike, are refused with the reason: a
    /// multi-tenant server fetches without credentials, and anonymous SSH
    /// reaches nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn network_only_refuses_ssh_urls() {
        for url in [
            "ssh://git@git.example.invalid/acme/app.git",
            "SSH://git.example.invalid/app.git",
            "ssh://git@/app.git",
            "git@git.example.invalid:acme/app.git",
            "git.example.invalid:acme/app.git",
        ] {
            let error = check_network_url(url).expect_err(url);
            assert!(
                error.contains("uses SSH") && error.contains("without credentials"),
                "{url}: {error}"
            );
        }
    }

    /// The declaration check applies the policy: a local URL is refused under
    /// `NetworkOnly` and accepted under `AnyUrl`.
    #[test]
    #[serial_test::parallel(env)]
    fn declarations_follow_the_url_policy() {
        let home = tempfile::tempdir().expect("tempdir");
        let repository = TrackedRepository {
            org_id: "org".into(),
            workspace_uid: "ws_A".into(),
            repository: "app".into(),
            url: "/srv/git/app.git".into(),
            branches: vec!["main".into()],
        };
        assert!(validate_declaration(&GitRunner::inherited("git"), &repository).is_ok());
        let error = validate_declaration(&GitRunner::anonymous("git", home.path()), &repository)
            .expect_err("a local URL is refused");
        assert!(error.to_string().contains("is a local path"), "{error}");
    }

    struct FixedResolver(Vec<std::net::IpAddr>);

    impl HostResolver for FixedResolver {
        fn resolve(&self, _host: &str, _port: u16) -> std::io::Result<Vec<std::net::IpAddr>> {
            Ok(self.0.clone())
        }
    }

    fn egress(answer: &[&str], allow: &[&str]) -> Egress {
        Egress {
            allow: OutboundAllowList::parse(allow).expect("allow-list"),
            resolver: Arc::new(FixedResolver(
                answer.iter().map(|a| a.parse().expect("address")).collect(),
            )),
            pinning: Arc::new(OnceLock::new()),
        }
    }

    /// A vetted remote pins every resolved address for the URL's host and
    /// port (IPv6 bracketed, as libcurl's resolve entries take it), keeps
    /// the host name for HTTP, replaces it with the vetted address for
    /// `git://`, needs no pin for an IP literal, normalizes the host it pins
    /// and refuses redirects in every case; a non-global answer is refused.
    #[test]
    #[serial_test::parallel(env)]
    fn vetted_remotes_pin_their_addresses_and_refuse_redirects() {
        let public = egress(&["140.82.112.3", "2606:50c0:8000::153"], &[]);
        let remote = vet_remote("https://GitHub.com/org/app.git", &public).expect("vetted");
        assert_eq!(remote.url, "https://github.com/org/app.git");
        assert_eq!(
            remote.config,
            [
                NO_REDIRECTS.to_string(),
                "http.curloptResolve=github.com:443:140.82.112.3,[2606:50c0:8000::153]".to_string()
            ]
        );
        let remote = vet_remote("http://example.org:8080/app.git", &public).expect("vetted");
        assert_eq!(
            remote.config[1],
            "http.curloptResolve=example.org:8080:140.82.112.3,[2606:50c0:8000::153]"
        );
        // A trailing-dot host is pinned under both spellings.
        let remote = vet_remote("https://example.org./app.git", &public).expect("vetted");
        assert_eq!(remote.url, "https://example.org./app.git");
        assert_eq!(
            remote.config[1..],
            [
                "http.curloptResolve=example.org.:443:140.82.112.3,[2606:50c0:8000::153]"
                    .to_string(),
                "http.curloptResolve=example.org:443:140.82.112.3,[2606:50c0:8000::153]"
                    .to_string()
            ]
        );

        let remote = vet_remote("git://example.org/app.git", &public).expect("vetted");
        assert_eq!(remote.url, "git://140.82.112.3/app.git");
        assert_eq!(remote.config, [NO_REDIRECTS.to_string()]);

        let remote = vet_remote("https://140.82.112.3/app.git", &public).expect("vetted");
        assert_eq!(remote.url, "https://140.82.112.3/app.git");
        assert_eq!(remote.config, [NO_REDIRECTS.to_string()]);

        let internal = egress(&["140.82.112.3", "10.0.0.5"], &[]);
        let error = vet_remote("https://mixed.example/app.git", &internal).unwrap_err();
        assert!(
            error.contains("10.0.0.5 (private") && error.contains(FETCH_ALLOW_KEY),
            "{error}"
        );
        for literal in [
            "http://169.254.169.254/latest/meta-data",
            "http://[::ffff:127.0.0.1]/app.git",
            "http://[fd00::1]/app.git",
            "http://0x7f.1/app.git",
            "http://2130706433/app.git",
            "http://127.1/app.git",
            "http://0177.0.0.1/app.git",
            "http://127.0.0.1./app.git",
            "http://forge.example@127.0.0.1/app.git",
            "http://forge.example%40x@127.0.0.1/app.git",
            "git://[::1]/app.git",
            "http://[64:ff9b::7f00:1]/app.git",
        ] {
            assert!(
                vet_remote(literal, &public).is_err(),
                "{literal} was admitted"
            );
        }
    }

    /// The pinning check reads Git's version, Apple's and Windows' spellings
    /// included, and refuses a Git older than 2.34.
    #[test]
    #[serial_test::parallel(env)]
    fn pinning_needs_git_2_34() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = |version: &str| {
            let path = dir.path().join(format!("git-{}", version.replace(' ', "_")));
            let script = format!("#!/bin/sh\necho 'git version {version}'\n");
            #[cfg(unix)]
            ah_test_process_tree::write_executable(&path, script).expect("fake git");
            #[cfg(not(unix))]
            std::fs::write(&path, script).expect("fake git");
            GitRunner::inherited(path)
        };
        if cfg!(unix) {
            for ok in [
                "2.34.0",
                "2.54.0",
                "2.39.3 (Apple Git-145)",
                "2.45.1.windows.1",
                "3.0.0",
            ] {
                assert!(check_pinning_git(&fake(ok)).is_ok(), "{ok}");
            }
            let error = check_pinning_git(&fake("2.33.8")).unwrap_err();
            assert!(error.contains("2.34"), "{error}");
            assert!(check_pinning_git(&fake("unknown")).is_err());
        }
        assert!(
            check_pinning_git(&GitRunner::inherited("git")).is_ok(),
            "the host's Git"
        );
    }

    /// The commands that talk to the remote carry the transport allow-list
    /// under `NetworkOnly`, both as `-c` options and as `GIT_ALLOW_PROTOCOL`
    /// (which would otherwise override `protocol.allow`); under `AnyUrl` they
    /// carry neither, so an operator's own setting stays in force.
    #[test]
    #[serial_test::parallel(env)]
    fn remote_commands_pin_the_transport_allow_list() {
        let cache = Path::new("/nonexistent-cache");
        let anonymous = GitRunner::anonymous("git", "/nonexistent-home");
        let (command, full) = anonymous.remote_command(cache, &[], &["ls-remote", "--", "u"]);
        assert!(full.iter().any(|a| a == "protocol.allow=never"), "{full:?}");
        assert!(
            !full.iter().any(|a| a == "protocol.ssh.allow=always"),
            "{full:?}"
        );
        assert_eq!(full[full.len() - 3..], ["ls-remote", "--", "u"]);
        let allowed: Vec<_> = command
            .get_envs()
            .filter(|(key, _)| *key == "GIT_ALLOW_PROTOCOL")
            .map(|(_, value)| value.map(|v| v.to_os_string()))
            .collect();
        assert_eq!(allowed, vec![Some(NETWORK_GIT_ALLOW_PROTOCOL.into())]);

        let (command, full) =
            GitRunner::inherited("git").remote_command(cache, &[], &["ls-remote", "--", "u"]);
        assert_eq!(full, ["ls-remote", "--", "u"]);
        assert!(command.get_envs().all(|(key, _)| key != "GIT_ALLOW_PROTOCOL"));
    }

    /// Git itself refuses a `file://` and an `ssh://` remote under
    /// `NetworkOnly`, past the textual URL check (which a declaration
    /// normally meets first), and fetches the `file://` one under `AnyUrl`.
    #[test]
    #[serial_test::parallel(env)]
    fn network_only_git_refuses_the_file_transport() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = tempfile::tempdir().expect("home");
        let remote = dir.path().join("remote.git");
        GitRunner::inherited("git")
            .text(
                None,
                &["init", "--quiet", "--bare", &remote.display().to_string()],
            )
            .expect("init");
        let anonymous = GitRunner::anonymous("git", home.path());
        let file_url = format!("file://{}", remote.display());
        // Port 9 (discard) on loopback: the transport check refuses it
        // before any connection is attempted.
        for (url, transport) in [
            (file_url.as_str(), "file"),
            ("ssh://git@127.0.0.1:9/app.git", "ssh"),
        ] {
            let refused =
                anonymous.remote_command(dir.path(), &[], &["ls-remote", "--heads", "--", url]);
            let error = run_git(refused.0, &refused.1).expect_err("transport refused");
            assert!(
                error.to_string().contains(&format!("transport '{transport}' not allowed")),
                "{url}: {error}"
            );
        }
        let allowed = GitRunner::inherited("git").remote_command(
            dir.path(),
            &[],
            &["ls-remote", "--heads", "--", &file_url],
        );
        run_git(allowed.0, &allowed.1).expect("negative control: AnyUrl lists the remote");
    }

    /// An anonymous Git process starts from an empty environment: a
    /// credential-bearing variable set on the command before the anonymous
    /// environment is applied (standing for one the server inherited) does
    /// not survive, and the isolation variables are set.
    #[test]
    #[serial_test::parallel(env)]
    fn anonymous_environment_starts_from_a_clean_slate() {
        let home = Path::new("/nonexistent-anonymous-home");
        let mut command = Command::new("git");
        for (name, value) in [
            ("SSH_AUTH_SOCK", "/run/agent.sock"),
            ("GIT_ASKPASS", "/bin/askpass"),
            ("SSH_ASKPASS", "/bin/askpass"),
            ("GIT_CONFIG_PARAMETERS", "'credential.helper'='store'"),
            ("GIT_CONFIG_COUNT", "1"),
            ("NETRC", "/home/server/.netrc"),
            ("XDG_CONFIG_HOME", "/home/server/.config"),
        ] {
            command.env(name, value);
        }
        anonymous_environment(&mut command, home);
        let envs: BTreeMap<String, Option<String>> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for name in [
            "SSH_AUTH_SOCK",
            "GIT_ASKPASS",
            "SSH_ASKPASS",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            "NETRC",
        ] {
            assert!(!envs.contains_key(name), "{name} survived: {envs:?}");
        }
        let set = |name: &str| envs.get(name).cloned().flatten();
        assert_eq!(set("HOME").as_deref(), Some(home.to_str().unwrap()));
        assert_eq!(
            set("XDG_CONFIG_HOME"),
            Some(home.join(".config").display().to_string())
        );
        assert_eq!(set("GIT_CONFIG_NOSYSTEM").as_deref(), Some("1"));
        assert_eq!(set("GIT_CONFIG_GLOBAL").as_deref(), Some("/dev/null"));
        assert_eq!(
            set("GIT_SSH_COMMAND").as_deref(),
            Some(ANONYMOUS_GIT_SSH_COMMAND)
        );
        for name in envs.keys() {
            assert!(
                ANONYMOUS_GIT_PASSED_VARIABLES.contains(&name.as_str())
                    || [
                        "HOME",
                        "XDG_CONFIG_HOME",
                        "GIT_CONFIG_NOSYSTEM",
                        "GIT_CONFIG_GLOBAL",
                        "GIT_SSH_COMMAND",
                        "GIT_SSH_VARIANT",
                        "SSH_ASKPASS_REQUIRE",
                        "KRB5CCNAME",
                    ]
                    .contains(&name.as_str()),
                "unexpected variable {name}"
            );
        }
    }

    fn commit() -> CommitInfo {
        CommitInfo {
            sha: "c".into(),
            parents: vec!["p".into()],
            subject: "s".into(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn globs_match_like_refspec_patterns() {
        assert!(glob_matches("main", "main"));
        assert!(!glob_matches("main", "main2"));
        assert!(glob_matches("feature/*", "feature/a/b"));
        assert!(!glob_matches("feature/*", "feature"));
        assert!(glob_matches("*", "anything/at/all"));
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
