// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **The workspace feed's commit producer** (`specs/Workspace-Feed.md`
//! § "What the feed carries"; campaign milestone EP17; RSF-M2).
//!
//! The producer is a **consumer of the repository state fetcher**
//! ([`ah_repository_fetcher`], `specs/Repository-State-Fetcher.md`): it runs
//! no `git fetch` or `git ls-remote` of its own. The fetcher's rounds fetch
//! every branch of each enrolled workspace's repositories into its mirrors
//! and publish a model of each remote; the producer compares the branches a
//! workspace declares for a repository with the tips it last recorded, and
//! records into the workspace's log ([`ah_local_db::workspace_feed`]):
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
//! # When it records
//!
//! The consumer task ([`spawn_commit_sweep`]) records from the fetcher's
//! model at once, whenever the fetcher reports that a declared repository's
//! remote changed (`RemoteChanged`), and again every interval (the server
//! uses `repository-fetcher.interval`) and when those notifications lagged:
//! notifications are not durable, so the producer's own memory below is what
//! makes it miss nothing. [`CommitProducer::sweep`] asks the fetcher for a
//! round of each remote first, for a caller outside that task.
//!
//! # Exactly once, across restarts and force-pushes
//!
//! The producer's memory is the database, not the process: the last tip it
//! recorded per branch (`workspace_feed_refs`). One ref update — its new
//! commits, what they derive and the ref event — is appended in the same
//! transaction that moves that tip, guarded by the tip it expected
//! ([`WorkspaceFeedStore::record_ref_update`]), so a crash before the commit
//! records it on the next pass and a racing replica's duplicate is refused.
//! A commit's events carry its identity as their dedup key, so a commit that
//! becomes reachable again — through a second branch, or after a force-push
//! moves a branch back over it — is never recorded twice.
//!
//! "Newly reachable" is `git rev-list <new tip> --not <every recorded tip>`,
//! read in the fetcher's mirror through its [`MirrorReader`]: what the update
//! made reachable that no tracked branch already reached. The fetcher prunes
//! a branch the remote rewrites or deletes, and its mirror maintenance then
//! lets Git drop what no ref reaches, so the producer **keeps** every tip it
//! records in the mirror ([`FEED_CONSUMER`], one key per branch, the
//! previous tip released): a tip a force-push abandoned is still there as a
//! boundary of the update that abandons it.
//!
//! The first recording of a repository takes a **baseline** (records its
//! tips and appends nothing): history that existed before the repository was
//! tracked is not news.
//!
//! # Whose credentials, whose network
//!
//! The fetcher's. A single-tenant server's fetcher fetches as its operator
//! ([`RepositoryUrlPolicy::AnyUrl`]). A multi-tenant server's
//! ([`RepositoryUrlPolicy::NetworkOnly`]) lends its tenants neither the
//! server account's credentials nor its network position: every Git process
//! it runs, the producer's reads of its mirrors included, is anonymous; it
//! fetches https, http and git URLs only, under the transport allow-list,
//! from globally routable addresses unless `workspace-feed.fetch-allow`
//! admits the host ([`FETCH_ALLOW_KEY`]), pinned to the vetted addresses and
//! following no redirect; and a tenant's private repository is fetched only
//! with the credential reference its membership names, from that
//! organization's own credential store (`specs/Repository-State-Fetcher.md`
//! § "Credentials"). The producer validates each declaration under the same
//! policy ([`check_network_url`]) and runs its validation Git in the same
//! anonymous environment. A repository the fetcher cannot read is reported
//! unreachable, with the fetcher's reason, and nothing is recorded for it.
//!
//! # What declares the branches
//!
//! The producer takes its tracked repositories from a
//! [`TrackedRepositorySource`]. Which source a server uses is wiring, not
//! this module's concern; see [`spawn_commit_sweep`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::workspace_feed::kinds;
use ah_local_db::{
    Database, FeedArtifact, FeedClass, NewFeedEvent, RefMove, RefUpdateOutcome, RemoteState,
    WorkspaceFeedStore,
};
use async_trait::async_trait;
use serde_json::json;
use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use crate::milestone_parser::plan_facts;
use ah_repository_fetcher::remote::remote_key;
use ah_repository_fetcher::{
    Exclusions, GitRunner, MirrorReader, RepositoryEvent, RepositoryFetcher,
};

// The URL policies and the Git environment constants moved to
// `ah-repository-fetcher` with the runner (RSF-M1); the feed's public names
// stay.
pub use ah_repository_fetcher::{
    ANONYMOUS_GIT_PASSED_VARIABLES, ANONYMOUS_GIT_SSH_COMMAND, FETCH_ALLOW_KEY, MIN_PINNING_GIT,
    NETWORK_GIT_ALLOW_PROTOCOL, NETWORK_PROTOCOL_ALLOW_LIST, NETWORK_URL_SCHEMES,
    RepositoryUrlPolicy, check_network_url,
};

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

/// The consumer name under which the feed keeps, in the fetcher's mirrors,
/// every tip it records (`specs/Repository-State-Fetcher.md` § "Workspace
/// feed commit producer").
pub const FEED_CONSUMER: &str = "workspace-feed";

/// The commit producer: a consumer of the repository state fetcher (module
/// documentation).
pub struct CommitProducer {
    db: Arc<Database>,
    fetcher: Arc<RepositoryFetcher>,
}

impl CommitProducer {
    /// A producer recording into `db` what `fetcher`'s model and mirrors
    /// show. Its URL policy, Git program and network vetting are the
    /// fetcher's ([`ah_repository_fetcher::FetcherSettings`]).
    pub fn new(db: Arc<Database>, fetcher: Arc<RepositoryFetcher>) -> Self {
        Self { db, fetcher }
    }

    /// The fetcher this producer consumes.
    pub fn fetcher(&self) -> &Arc<RepositoryFetcher> {
        &self.fetcher
    }

    fn policy(&self) -> RepositoryUrlPolicy {
        self.fetcher.settings().url_policy
    }

    /// Ask the fetcher for a round of each repository's remote now, then
    /// record what its model shows ([`Self::record`]). For a caller outside
    /// the consumer task ([`spawn_commit_sweep`]), which never asks for
    /// rounds itself: the fetcher's scheduler runs them. Every network
    /// command is the fetcher's own round; a repository whose declaration
    /// is malformed or not fetchable is not asked for, and is reported by
    /// the recording. A repository that fails (unreachable, malformed
    /// declaration) is reported and does not stop the others.
    pub async fn sweep(&self, repositories: &[TrackedRepository]) -> Vec<RepositorySweepReport> {
        self.refresh(repositories).await;
        self.record(repositories).await
    }

    /// One round of each distinct remote of `repositories` (module
    /// documentation, [`Self::sweep`]).
    async fn refresh(&self, repositories: &[TrackedRepository]) {
        let mut asked = BTreeSet::new();
        for repository in repositories {
            if repository.url.is_empty()
                || repository.url.starts_with('-')
                || (self.policy() == RepositoryUrlPolicy::NetworkOnly
                    && check_network_url(&repository.url).is_err())
                || !asked.insert((repository.org_id.clone(), repository.url.clone()))
            {
                continue;
            }
            let registered = self
                .fetcher
                .register_remote_url(&repository.org_id, &repository.url, &Exclusions::default())
                .await;
            match registered {
                Ok(Some(spec)) => {
                    if let Err(error) =
                        self.fetcher.run_round(&repository.org_id, &spec.remote_id).await
                    {
                        debug!(repository = %repository.repository, "workspace feed: the fetcher's round did not run: {error:#}");
                    }
                }
                Ok(None) => {}
                Err(error) => debug!(
                    repository = %repository.repository,
                    "workspace feed: the fetcher does not fetch the repository: {error:#}"
                ),
            }
        }
    }

    /// Record each repository from the fetcher's model and mirror, asking
    /// for no round. A repository that fails is reported and does not stop
    /// the others.
    pub async fn record(&self, repositories: &[TrackedRepository]) -> Vec<RepositorySweepReport> {
        let mut reports = Vec::with_capacity(repositories.len());
        for repository in repositories {
            let outcome = self.record_repository(repository).await;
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

    /// Sweep what `declarations` lists ([`Self::sweep`]: a round of each
    /// remote, then the recording), and report the workspaces it could not
    /// plan next to the repositories it did: a workspace that is not swept
    /// is part of the sweep's result, not an absence in it.
    pub async fn sweep_declarations(&self, declarations: &TrackedDeclarations) -> SweepReport {
        SweepReport {
            repositories: self.sweep(&declarations.repositories).await,
            unswept: declarations.unswept.clone(),
        }
    }

    /// [`Self::sweep_declarations`] from the fetcher's model alone
    /// ([`Self::record`]): the consumer task's pass.
    pub async fn record_declarations(&self, declarations: &TrackedDeclarations) -> SweepReport {
        SweepReport {
            repositories: self.record(&declarations.repositories).await,
            unswept: declarations.unswept.clone(),
        }
    }

    /// Sweep one repository: a round of its remote, then the recording.
    pub async fn sweep_repository(
        &self,
        repository: &TrackedRepository,
    ) -> anyhow::Result<RepositorySweep> {
        self.refresh(std::slice::from_ref(repository)).await;
        self.record_repository(repository).await
    }

    /// Record one repository from the fetcher's model and mirror (module
    /// documentation): its first recording takes a baseline; a later one
    /// records each tracked branch whose tip the model moved.
    pub async fn record_repository(
        &self,
        repository: &TrackedRepository,
    ) -> anyhow::Result<RepositorySweep> {
        let settings = self.fetcher.settings();
        let (program, policy, scratch) = (
            settings.git_program.clone(),
            settings.url_policy,
            settings.scratch_root.clone(),
        );
        // Validation runs `git check-ref-format` (local), off the runtime
        // threads, in the environment the policy prescribes; the isolated
        // home of an anonymous one is removed when the closure returns.
        let checked = repository.clone();
        blocking(move || {
            let (git, _home) = GitRunner::for_policy(program, policy, &scratch)?;
            validate_declaration(&git, &checked)
        })
        .await?;
        let name = &repository.repository;
        let org = &repository.org_id;
        let remote_id = remote_id_of(&repository.url).map_err(|error| {
            anyhow::anyhow!("repository {name} has no remote the fetcher can identify: {error:#}")
        })?;
        let model = self.fetcher.remote(org, &remote_id).await?.ok_or_else(|| {
            anyhow::anyhow!(
                "repository {name} has not been fetched yet: the repository state fetcher has no \
                 model of its remote {remote_id}"
            )
        })?;
        match model.state {
            RemoteState::Ok => {}
            RemoteState::Pending => anyhow::bail!(
                "repository {name} has not been fetched yet: the repository state fetcher has \
                 not completed a round of it"
            ),
            state => {
                let reason = model.last_error.as_deref().unwrap_or("no reason recorded");
                if policy == RepositoryUrlPolicy::NetworkOnly {
                    anyhow::bail!(
                        "repository {name} is unreachable: this multi-tenant server fetches \
                         without credentials of its own, so only a public repository or one \
                         whose credential reference the organization's store holds can be \
                         swept ({}): {reason}",
                        state.as_str()
                    );
                }
                anyhow::bail!(
                    "repository {name} is unreachable ({}): {reason}",
                    state.as_str()
                );
            }
        }
        let current: BTreeMap<String, String> = self
            .fetcher
            .branches(org, &remote_id)
            .await?
            .into_iter()
            .filter(|(branch, _)| repository.branches.iter().any(|p| glob_matches(p, branch)))
            .collect();
        // The mirror holds every tip the model names (a round reads the tips
        // back from it before committing them); checked, so a model whose
        // mirror was lost is reported rather than read past.
        let reader =
            {
                let fetcher = Arc::clone(&self.fetcher);
                let (org, id, tips) = (org.clone(), remote_id.clone(), current.clone());
                blocking(move || {
                    let reader = fetcher.mirror_reader(&org, &id)?;
                    for (branch, tip) in &tips {
                        reader
                        .text(&["rev-parse", "--verify", "--quiet", &format!("{tip}^{{commit}}")])
                        .map_err(|error| {
                            anyhow::anyhow!(
                                "the fetcher's mirror does not hold {branch}'s tip {tip}: {error:#}"
                            )
                        })?;
                    }
                    Ok(reader)
                })
                .await?
            };

        let store = WorkspaceFeedStore::new(self.db.pool());
        let uid = &repository.workspace_uid;
        if !store.is_baselined(org, uid, name).await? {
            let baselined =
                store.record_baseline(org, uid, name, &repository.url, &current).await?;
            debug!(workspace = %uid, repository = %name, baselined, "workspace feed: baseline");
            if baselined {
                for (branch, tip) in &current {
                    self.move_keep(repository, &remote_id, branch, Some(tip)).await;
                }
            }
            return Ok(RepositorySweep {
                baselined,
                ..RepositorySweep::default()
            });
        }

        let recorded = store.ref_tips(org, uid, name).await?;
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
            // previous update of this sweep moved one. The feed keeps each of
            // them in the mirror, so a tip a force-push abandoned is still
            // there to bound the walk.
            let boundaries: Vec<String> =
                store.ref_tips(org, uid, name).await?.into_values().collect();
            let plan_reader = reader.clone();
            let (old_tip, new_tip) = (old.clone(), new.clone());
            let candidates = blocking(move || {
                plan_ref_update(
                    &plan_reader,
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
            let already = store.recorded_keys(org, uid, &commit_keys).await?;
            let fresh: Vec<CommitInfo> = candidates
                .commits
                .into_iter()
                .filter(|c| !already.contains(&commit_dedup_key(name, &c.sha)))
                .collect();
            let derive_reader = reader.clone();
            let derive_repository = repository.clone();
            let derive_branch = branch.clone();
            let mut events = blocking(move || {
                // A blob a derivation reads (a milestone file, the glossary)
                // may be missing from a blob-less mirror (a user's machine):
                // that one read may fetch it, under the mirror's lock. A
                // multi-tenant fetcher's reader never does (its mirrors are
                // full).
                let blobs = derive_reader.clone().fetching_missing_objects(true);
                let mut events = Vec::new();
                for commit in &fresh {
                    events.push(commit_event(&derive_repository, &derive_branch, commit));
                    if commit.parents.len() <= 1 {
                        let changes = changed_paths(&derive_reader, commit)?;
                        let read = |commit: &CommitInfo, revision: Revision, path: &str| {
                            read_blob(&blobs, commit, revision, path)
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
                    org,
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
                    self.move_keep(repository, &remote_id, branch, new.as_deref()).await;
                }
                RefUpdateOutcome::Stale => sweep.stale += 1,
            }
        }
        Ok(sweep)
    }

    /// Keep `tip` (the tip just recorded for `branch`) in the remote's mirror
    /// under this branch's key, releasing the tip the key held before; with
    /// no tip (a deleted branch), only release. The fetcher prunes a branch
    /// a remote deletes or rewrites and its maintenance then lets Git drop
    /// what no ref reaches, so the feed pins every tip it records: each is a
    /// `--not` boundary of the next update. Best effort: a keep that fails is
    /// logged, and an update whose boundary is gone then records again, by
    /// identity at most once, commits a walk bounded by it would have
    /// skipped.
    async fn move_keep(
        &self,
        repository: &TrackedRepository,
        remote_id: &str,
        branch: &str,
        tip: Option<&str>,
    ) {
        let key = feed_keep_key(repository, branch);
        let org = &repository.org_id;
        if let Err(error) = self.fetcher.release(org, remote_id, FEED_CONSUMER, &key).await {
            warn!(repository = %repository.repository, branch, "workspace feed: cannot release a recorded tip: {error:#}");
        }
        if let Some(tip) = tip {
            if let Err(error) =
                self.fetcher.keep(org, remote_id, FEED_CONSUMER, tip, &key, None).await
            {
                warn!(repository = %repository.repository, branch, tip, "workspace feed: cannot keep a recorded tip: {error:#}");
            }
        }
    }
}

/// The key under which the feed keeps one branch's recorded tip: a digest of
/// the organization, workspace, repository and branch, so the fetcher's
/// tables hold none of them in the clear.
fn feed_keep_key(repository: &TrackedRepository, branch: &str) -> String {
    let mut digest = Sha256::new();
    for part in [
        repository.org_id.as_str(),
        repository.workspace_uid.as_str(),
        repository.repository.as_str(),
        branch,
    ] {
        digest.update(part.len().to_be_bytes());
        digest.update(part.as_bytes());
    }
    hex::encode(&digest.finalize()[..16])
}

/// The fetcher's identifier of the remote `url` names, as the fetcher's
/// repository set registers an enrolled repository's URL
/// ([`RepositoryFetcher::register_remote_url`]).
fn remote_id_of(url: &str) -> anyhow::Result<String> {
    Ok(remote_key(url, url, Path::new("/"))?.0.remote_id())
}

/// Record what `source` declares from the fetcher's model at once, then
/// whenever the fetcher reports that a declared repository's remote changed
/// (its `RemoteChanged` notification), and again every `interval` and when
/// the notifications lagged, until the returned task is aborted
/// (`specs/Workspace-Feed.md` § "What the feed carries"). The consumer asks
/// for no round and runs no network command: the fetcher's scheduler fetches.
pub fn spawn_commit_sweep(
    producer: Arc<CommitProducer>,
    source: Arc<dyn TrackedRepositorySource>,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    spawn_commit_sweep_notifying(producer, source, interval, None)
}

/// [`spawn_commit_sweep`], waking `swept` after every pass that ran (a
/// permit is stored when nobody waits, so a pass that ends while its
/// listener is busy is not lost). The named starting-point maintenance
/// worker listens: it reads the heads each pass recorded
/// (`specs/Named-Starting-Points.md` § "Preparation", "Tracked-ref
/// maintenance").
pub fn spawn_commit_sweep_notifying(
    producer: Arc<CommitProducer>,
    source: Arc<dyn TrackedRepositorySource>,
    interval: Duration,
    swept: Option<Arc<tokio::sync::Notify>>,
) -> tokio::task::JoinHandle<()> {
    // Subscribed before the first pass, so no change after it is missed.
    let mut events = producer.fetcher().subscribe();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The last declarations, with each repository's remote, for the
        // passes a notification starts.
        let mut declared: Option<Declared> = None;
        loop {
            let changed = tokio::select! {
                _ = ticker.tick() => None,
                event = events.recv() => match event {
                    Ok(RepositoryEvent::RemoteChanged(changed)) => {
                        Some((changed.org_id, changed.remote_id))
                    }
                    Ok(RepositoryEvent::RemoteStatusChanged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                        debug!(missed, "workspace feed: fetcher notifications lagged; a full pass");
                        None
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                },
            };
            let ran = match changed {
                None => match declare(source.as_ref()).await {
                    Some(fresh) => {
                        // The source logged why each workspace is unswept.
                        producer.record_declarations(&fresh.0).await;
                        declared = Some(fresh);
                        true
                    }
                    None => false,
                },
                Some(remote) => {
                    let mut repositories = declared
                        .as_ref()
                        .map(|declared| repositories_of(declared, &remote))
                        .unwrap_or_default();
                    if repositories.is_empty() {
                        // A remote the last declarations did not name (a
                        // workspace enrolled since): declare again.
                        if let Some(fresh) = declare(source.as_ref()).await {
                            repositories = repositories_of(&fresh, &remote);
                            declared = Some(fresh);
                        }
                    }
                    if !repositories.is_empty() {
                        producer.record(&repositories).await;
                    }
                    !repositories.is_empty()
                }
            };
            if ran {
                if let Some(swept) = &swept {
                    swept.notify_one();
                }
            }
        }
    })
}

/// A source's declarations, and each declared repository's remote as
/// `(org, remote id)` in the same order (`None` when its URL names none).
type Declared = (TrackedDeclarations, Vec<Option<(String, String)>>);

/// `source`'s declarations, each repository with its remote's
/// `(org, remote id)` (`None` when its URL names none); `None` (logged) when
/// the source fails.
async fn declare(source: &dyn TrackedRepositorySource) -> Option<Declared> {
    match source.declarations().await {
        Ok(declarations) => {
            let remotes = declarations
                .repositories
                .iter()
                .map(|repository| {
                    remote_id_of(&repository.url).ok().map(|id| (repository.org_id.clone(), id))
                })
                .collect();
            Some((declarations, remotes))
        }
        Err(error) => {
            warn!("workspace feed: cannot list the tracked repositories: {error:#}");
            None
        }
    }
}

/// The declared repositories whose remote is `remote`.
fn repositories_of(declared: &Declared, remote: &(String, String)) -> Vec<TrackedRepository> {
    declared
        .0
        .repositories
        .iter()
        .zip(&declared.1)
        .filter(|(_, of)| of.as_ref() == Some(remote))
        .map(|(repository, _)| repository.clone())
        .collect()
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
// Reading the fetcher's mirror (the runner, the URL policies and the egress
// vetting live in `ah-repository-fetcher`, RSF-M1)
// ---------------------------------------------------------------------------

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

/// The commits `new` makes reachable beyond every recorded tip, oldest first,
/// and whether the update is a non-fast-forward.
fn plan_ref_update(
    reader: &MirrorReader,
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
    // Not forced when the old tip is unknown: without it nothing can be
    // compared (`contains` answers unknown).
    let forced = match old {
        Some(old) => reader.contains(new, old)? == Some(false),
        None => false,
    };
    // Records separated by RS (0x1e), fields by US (0x1f).
    let mut args: Vec<String> = vec![
        "log".into(),
        "--topo-order".into(),
        "--reverse".into(),
        "--format=%H%x1f%P%x1f%s%x1e".into(),
        new.to_string(),
    ];
    let present: Vec<&String> = boundaries.iter().filter(|tip| reader.has_commit(tip)).collect();
    if !present.is_empty() {
        args.push("--not".into());
        args.extend(present.into_iter().cloned());
    }
    args.push("--".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = String::from_utf8(reader.bytes(&refs)?)?;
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
    reader: &MirrorReader,
    commit: &CommitInfo,
) -> anyhow::Result<Vec<(PathChange, String)>> {
    // `-z` keeps paths verbatim; `--root` diffs a root commit against nothing.
    // https://git-scm.com/docs/git-diff-tree
    let output = reader.bytes(&[
        "diff-tree",
        "--no-commit-id",
        "--no-renames",
        "-r",
        "-z",
        "--name-status",
        "--root",
        &commit.sha,
    ])?;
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
    reader: &MirrorReader,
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
    Ok(String::from_utf8_lossy(&reader.bytes(&["cat-file", "blob", &object])?).into_owned())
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
