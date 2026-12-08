// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The counting engine: one **pass** reads the repository state fetcher's
//! model and mirrors, caches what it read of each commit, and recomputes
//! every series (`specs/VCS-Activity-Metrics.md` § "Computation and cost").
//!
//! Per pass:
//!
//! 1. **Remotes.** Every remote of the fetcher's model with a canonical
//!    form that a checkout of this machine maps to or that no consumer
//!    interest alone brought in (so an enrolled workspace's remotes count),
//!    narrowed by `include-repos` and `exclude-repos`; the remotes of every
//!    organization once, by canonical form (the first organization's).
//! 2. **Walk** each remote whose model `generation` changed:
//!    `git rev-list --max-age=<now − 91 d>` over its branch tips (the
//!    committer-date limit reaches every commit authored in the window,
//!    rule 4 of "Which commits"), its default branch's reach, its root
//!    commits and its `.mailmap` at the default-branch tip.
//! 3. **Read** the uncached commits of the 90-day window, newest first, at
//!    most `max-commits-per-pass`, in batches of [`READ_BATCH`]: metadata
//!    and the zero-context patch in one `git log -p`, the blinded patch ids
//!    with the periodic merge detector's options
//!    ([`ah_badge_attribution::MIRROR_PATCH_LOG_OPTIONS`]), the
//!    `linguist-generated` / `linguist-vendored` / `linguist-documentation`
//!    attributes at the commit,
//!    and the signing key of each commit's own signature header (`git log
//!    --pretty=raw`, parsed by [`crate::identity`], never verified).
//!    The rest are `backlog`; a commit whose blobs cannot be read is
//!    `blob_unavailable` and retried next pass.
//! 4. **Count** from the cache ([`crate::count::count`]), each change's
//!    author resolved through the author registry ([`crate::registry`]),
//!    built afresh for the pass from the configured authors, the user's
//!    global `user.email` and `user.signingkey` (read with the fetcher's Git
//!    and environment) and the stored CLI rows; then store the report.
//!
//! **Git.** Every command runs through the fetcher's [`MirrorReader`]: its
//! fixed list of reading commands, the fetcher's no-prompt environment, its
//! reduced priority and time limits. The engine runs no network Git of its
//! own: only the reader's lazy blob reads
//! ([`MirrorReader::fetching_missing_objects`]) may reach the remote, under
//! the mirror's lock (in a Reprobuild pool, under the pool's lock with the
//! filter declared on the command line, RSF rule 7). A checkout mapped to
//! the remote is a transient alternate, so blobs the user already has are
//! read locally. Nothing is ever written to a checkout or to a pool's
//! configuration or refs.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::vcs_activity_metrics::{
    ConfiguredAuthor, ExportSurface, UnresolvedAuthors, VcsActivityMetricsSettings,
};
use ah_domain_types::telemetry_badge::BadgeWindow;
use ah_local_db::{
    Database, MirrorKind, RemoteRecord, RepositoryFetcherStore, VcsActivityCommit,
    VcsActivityStore, VcsAuthorStore,
};
use ah_repository_fetcher::{GitFailure, GitFailureKind, MirrorReader, RepositoryFetcher};
use tracing::{debug, warn};

use crate::count::{
    AuthorPolicy, CommitFacts, CountedRemote, UnresolvedAuthor, count, counted_date,
};
use crate::file_types::{FILE_TYPE_MAP_VERSION, LINGUIST_ATTRIBUTES, PathAttributes, file_type};
use crate::forge::ForgeImportSettings;
use crate::hunks::parse_patch;
use crate::identity::{FeatureKind, SigningKey, signature_headers, signing_key_of_signature};
use crate::mailmap::Mailmap;
use crate::registry::{Registry, read_self_identity};
use crate::report::{COUNTING_RULES_VERSION, KindCounts, LineCounts, RemoteStatus, Report};

/// The most commits one `git log` of a read names (spec § "Computation and
/// cost", "in batches of at most 200 commits per process"), so a command
/// line stays short and a Reprobuild pool's 60 s per-process limit is not
/// reached.
pub const READ_BATCH: usize = 200;

/// The most paths one `git check-attr` names.
const ATTRIBUTE_BATCH: usize = 500;

/// Seconds in a day.
const DAY: u64 = 86_400;

/// How far back a walk reaches: the 90-day window and one day of slack for
/// committer dates (rule 4 of "Which commits").
const WALK_HORIZON: u64 = 91 * DAY;

/// A cached commit no counted branch tip reached for this long is dropped.
const UNREACHED_RETENTION: u64 = 7 * DAY;

/// The engine's settings: the `[vcs-activity-metrics]` keys VAM-M1, VAM-M2
/// and VAM-M3 read, over the approved defaults (counting off, export off,
/// every repository and author, 2000 commits per pass, 5 minutes between
/// passes, series re-recorded every 60 s, 20000 series, unresolved authors
/// labelled by email, no configured author).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineSettings {
    /// `enabled` (default false).
    pub enabled: bool,
    /// `include-repos` (default `["**"]`).
    pub include_repos: Vec<String>,
    /// `exclude-repos` (default none).
    pub exclude_repos: Vec<String>,
    /// `max-commits-per-pass` (default 2000).
    pub max_commits_per_pass: usize,
    /// `min-pass-interval` (default 5 minutes).
    pub min_pass_interval: Duration,
    /// `export` (default none: nothing leaves the machine).
    pub export: Vec<ExportSurface>,
    /// `refresh-interval` (default 60 s).
    pub refresh_interval: Duration,
    /// `max-series` (default 20000).
    pub max_series: usize,
    /// `unresolved-authors` (default `email`).
    pub unresolved_authors: UnresolvedAuthors,
    /// `include-authors` (default `["*"]`).
    pub include_authors: Vec<String>,
    /// `exclude-authors` (default none).
    pub exclude_authors: Vec<String>,
    /// The `authors` tables: the registry's configuration source (default
    /// none).
    pub authors: Vec<ConfiguredAuthor>,
    /// The forge import's keys (VAM-M4; default off).
    pub forge_import: ForgeImportSettings,
}

/// The default `max-series` (spec § "Cardinality").
pub const DEFAULT_MAX_SERIES: usize = 20_000;

/// The default `refresh-interval` (spec § "Freshness").
pub const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            include_repos: vec!["**".to_string()],
            exclude_repos: Vec::new(),
            max_commits_per_pass: 2000,
            min_pass_interval: Duration::from_secs(5 * 60),
            export: Vec::new(),
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
            max_series: DEFAULT_MAX_SERIES,
            unresolved_authors: UnresolvedAuthors::Email,
            include_authors: vec!["*".to_string()],
            exclude_authors: Vec::new(),
            authors: Vec::new(),
            forge_import: ForgeImportSettings::default(),
        }
    }
}

impl EngineSettings {
    /// Check that every repository pattern is a well-formed glob; the error
    /// names the key (`vcs-activity-metrics.exclude-repos`) and the
    /// pattern. Every reader of `[vcs-activity-metrics]` runs it after the
    /// section's own validation, so a malformed pattern is refused, never
    /// dropped (a dropped exclusion would count what the user excluded).
    pub fn check_globs(&self) -> Result<(), (String, String)> {
        for (key, patterns) in [
            ("vcs-activity-metrics.include-repos", &self.include_repos),
            ("vcs-activity-metrics.exclude-repos", &self.exclude_repos),
            (
                "vcs-activity-metrics.include-authors",
                &self.include_authors,
            ),
            (
                "vcs-activity-metrics.exclude-authors",
                &self.exclude_authors,
            ),
        ] {
            for pattern in patterns {
                if let Err(error) = glob::Pattern::new(pattern) {
                    return Err((key.to_string(), format!("{pattern:?}: {error}")));
                }
            }
        }
        Ok(())
    }

    /// These settings with the validated section laid over them: a key it
    /// sets replaces the setting, the rest stand.
    pub fn with_config(self, settings: &VcsActivityMetricsSettings) -> Self {
        Self {
            enabled: settings.enabled.unwrap_or(self.enabled),
            include_repos: settings.include_repos.clone().unwrap_or(self.include_repos),
            exclude_repos: settings.exclude_repos.clone().unwrap_or(self.exclude_repos),
            max_commits_per_pass: settings
                .max_commits_per_pass
                .map_or(self.max_commits_per_pass, |bound| bound as usize),
            min_pass_interval: settings.min_pass_interval.unwrap_or(self.min_pass_interval),
            export: settings.export.clone().unwrap_or(self.export),
            refresh_interval: settings.refresh_interval.unwrap_or(self.refresh_interval),
            max_series: settings.max_series.map_or(self.max_series, |bound| bound as usize),
            unresolved_authors: settings.unresolved_authors.unwrap_or(self.unresolved_authors),
            include_authors: settings.include_authors.clone().unwrap_or(self.include_authors),
            exclude_authors: settings.exclude_authors.clone().unwrap_or(self.exclude_authors),
            authors: settings.authors.clone().unwrap_or(self.authors),
            forge_import: self.forge_import.with_config(settings),
        }
    }

    /// Whether the series go to the daemon's OTLP exporter.
    pub fn exports_otlp(&self) -> bool {
        self.export.contains(&ExportSurface::Otlp)
    }
}

/// How the repository globs match: the repository state fetcher's rule
/// (`*`, `?` and `[…]` never match a `/`; `**` matches any number of
/// components).
const GLOB_MATCH: glob::MatchOptions = glob::MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: false,
};

/// What the Git of a walk read of one remote.
#[derive(Debug, Clone, Default)]
struct Walked {
    /// Reachable commits: `(parents, author date)`.
    commits: BTreeMap<String, (usize, i64)>,
    default_reach: BTreeSet<String>,
    roots: BTreeSet<String>,
    mailmap: Mailmap,
}

/// A walked remote, as the engine remembers it between passes.
#[derive(Debug, Clone)]
struct Walk {
    generation: i64,
    record: RemoteRecord,
    checkout: Option<PathBuf>,
    branches: usize,
    walked: Walked,
}

type RemoteKey = (String, String);

/// The engine's memory between passes (the walks); the cache is durable.
#[derive(Default)]
struct EngineState {
    walks: HashMap<RemoteKey, Walk>,
    /// Every remote of the model the last pass considered, counted or not.
    considered: HashSet<RemoteKey>,
    /// The authors the last pass could not resolve (for the forge import).
    unresolved: Vec<UnresolvedAuthor>,
}

/// The counting engine (module documentation).
pub struct Engine {
    db: Arc<Database>,
    fetcher: Arc<RepositoryFetcher>,
    settings: EngineSettings,
    include: Vec<glob::Pattern>,
    exclude: Vec<glob::Pattern>,
    authors: AuthorPolicy,
    state: tokio::sync::Mutex<EngineState>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

fn compile(patterns: &[String]) -> anyhow::Result<Vec<glob::Pattern>> {
    patterns
        .iter()
        .map(|pattern| {
            glob::Pattern::new(pattern)
                .map_err(|error| anyhow::anyhow!("repository pattern {pattern:?}: {error}"))
        })
        .collect()
}

/// Whether `error` is a Git read ended for printing too much.
fn too_large(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<GitFailure>()
        .is_some_and(|failure| failure.kind == GitFailureKind::OutputTooLarge)
}

fn is_object_id(text: &str) -> bool {
    ah_badge_attribution::is_object_id(text)
}

impl Engine {
    /// An engine over `db` (the fetcher's model and the cache) reading the
    /// mirrors of `fetcher`. A malformed repository glob is an error.
    pub fn new(
        db: Arc<Database>,
        fetcher: Arc<RepositoryFetcher>,
        settings: EngineSettings,
    ) -> anyhow::Result<Self> {
        let include = compile(&settings.include_repos)?;
        let exclude = compile(&settings.exclude_repos)?;
        let authors = AuthorPolicy::new(
            settings.unresolved_authors,
            &settings.include_authors,
            &settings.exclude_authors,
        )?;
        Ok(Self {
            db,
            fetcher,
            settings,
            include,
            exclude,
            authors,
            state: tokio::sync::Mutex::new(EngineState::default()),
        })
    }

    /// The settings.
    pub fn settings(&self) -> &EngineSettings {
        &self.settings
    }

    /// Whether the last pass counted the fetcher's remote `remote_id` of
    /// `org_id`.
    pub async fn counts(&self, org_id: &str, remote_id: &str) -> bool {
        self.state
            .lock()
            .await
            .walks
            .contains_key(&(org_id.to_string(), remote_id.to_string()))
    }

    /// Whether a `RemoteChanged` of `remote_id` calls for a pass: the remote
    /// is counted, or the last pass did not consider it (a remote new to the
    /// model may be one to count). A remote the last pass considered and did
    /// not count (excluded, or present only through another consumer's
    /// interest) does not.
    pub async fn wants_pass_for(&self, org_id: &str, remote_id: &str) -> bool {
        let key = (org_id.to_string(), remote_id.to_string());
        let state = self.state.lock().await;
        state.walks.contains_key(&key) || !state.considered.contains(&key)
    }

    fn selected(&self, canonical: &str) -> bool {
        self.include.iter().any(|pattern| pattern.matches_with(canonical, GLOB_MATCH))
            && !self.exclude.iter().any(|pattern| pattern.matches_with(canonical, GLOB_MATCH))
    }

    /// The counted remotes (module documentation, step 1), each with the
    /// first existing checkout mapped to it.
    async fn counted_remotes(
        &self,
    ) -> anyhow::Result<(Vec<(RemoteRecord, Option<PathBuf>)>, HashSet<RemoteKey>)> {
        let store = RepositoryFetcherStore::new(self.db.pool());
        let mut orgs = store.org_ids().await?;
        orgs.sort();
        let interests: HashSet<RemoteKey> = store
            .live_interests()
            .await?
            .into_iter()
            .map(|interest| (interest.org_id, interest.remote_id))
            .collect();
        let mut by_canonical: BTreeMap<String, (RemoteRecord, Option<PathBuf>)> = BTreeMap::new();
        let mut considered = HashSet::new();
        for org in &orgs {
            for record in store.remotes(org).await? {
                considered.insert((org.clone(), record.remote_id.clone()));
                let Some(canonical) = record.canonical_remote.clone() else {
                    continue;
                };
                if by_canonical.contains_key(&canonical) || !self.selected(&canonical) {
                    continue;
                }
                let mappings = store.checkouts_of_remote(org, &record.remote_id).await?;
                let mapped = !mappings.is_empty();
                let checkouts: Vec<PathBuf> = mappings
                    .into_iter()
                    .map(|checkout| PathBuf::from(checkout.checkout_path))
                    .filter(|path| path.exists())
                    .collect();
                if !mapped && interests.contains(&(org.clone(), record.remote_id.clone())) {
                    // Present only through a consumer's interest (source 4).
                    continue;
                }
                by_canonical.insert(canonical, (record, checkouts.into_iter().next()));
            }
        }
        Ok((by_canonical.into_values().collect(), considered))
    }

    /// The reader of `record`'s mirror, with `checkout` as a transient
    /// alternate when it can be added.
    fn reader(
        &self,
        record: &RemoteRecord,
        checkout: Option<&Path>,
    ) -> anyhow::Result<MirrorReader> {
        let reader = self.fetcher.mirror_reader(&record.org_id, &record.remote_id)?;
        Ok(match checkout {
            Some(checkout) => match reader.clone().with_checkout_alternate(checkout) {
                Ok(with) => with,
                Err(error) => {
                    debug!(
                        remote = record.remote_id,
                        "vcs activity: no checkout alternate: {error:#}"
                    );
                    reader
                }
            },
            None => reader,
        })
    }

    /// The authors the last pass could not resolve, each with a sample
    /// commit: what the forge import asks about.
    pub async fn unresolved(&self) -> Vec<UnresolvedAuthor> {
        self.state.lock().await.unresolved.clone()
    }

    /// The author registry as a pass builds it (module documentation, step
    /// 4): the configured authors, the self source read now with the
    /// fetcher's Git and environment, and the stored rows.
    pub async fn registry(&self) -> anyhow::Result<Registry> {
        let settings = self.fetcher.settings();
        let git = settings.git_program.clone();
        let environment = settings.base_environment.clone();
        let own = tokio::task::spawn_blocking(move || read_self_identity(&git, environment))
            .await
            .map_err(|error| anyhow::anyhow!("self identity worker failed: {error}"))?;
        let store = VcsAuthorStore::new(self.db.pool());
        let authors = store.authors().await?;
        let features = store.features().await?;
        Ok(Registry::build(
            &self.settings.authors,
            &own,
            &authors,
            &features,
        ))
    }

    /// Run one pass at `now` (Unix seconds) and store its report. A pass
    /// with counting disabled computes nothing and stores nothing.
    pub async fn pass(&self, now: u64) -> anyhow::Result<Report> {
        if !self.settings.enabled {
            return Ok(Report::default());
        }
        let (selected, considered) = self.counted_remotes().await?;
        let fetcher_store = RepositoryFetcherStore::new(self.db.pool());
        let cache = VcsActivityStore::new(self.db.pool());
        let mut state = self.state.lock().await;
        state.considered = considered;
        let keys: HashSet<RemoteKey> = selected
            .iter()
            .map(|(record, _)| (record.org_id.clone(), record.remote_id.clone()))
            .collect();
        state.walks.retain(|key, _| keys.contains(key));
        let since = now.saturating_sub(WALK_HORIZON);
        let mut statuses: Vec<RemoteStatus> = Vec::new();
        for (record, checkout) in selected {
            let key = (record.org_id.clone(), record.remote_id.clone());
            let mut status = RemoteStatus {
                repo: record.canonical_remote.clone().unwrap_or_default(),
                org_id: record.org_id.clone(),
                remote_id: record.remote_id.clone(),
                mirror_kind: record.mirror_kind.as_str().to_string(),
                ..RemoteStatus::default()
            };
            let reader = match self.reader(&record, checkout.as_deref()) {
                Ok(reader) => reader,
                Err(error) => {
                    status.error = Some(format!("{error:#}"));
                    statuses.push(status);
                    continue;
                }
            };
            let current =
                state.walks.get(&key).is_some_and(|walk| walk.generation == record.generation);
            if !current {
                let branches = fetcher_store.branches(&record.org_id, &record.remote_id).await?;
                let tips: BTreeSet<String> =
                    branches.values().filter(|tip| is_object_id(tip)).cloned().collect();
                let default_tip = record.default_tip.clone().filter(|tip| is_object_id(tip));
                let walking = reader.clone();
                let walked = tokio::task::spawn_blocking(move || {
                    walk_remote(&walking, &tips, default_tip.as_deref(), since)
                })
                .await
                .map_err(|error| anyhow::anyhow!("walk worker failed: {error}"))?;
                match walked {
                    Ok(walked) => {
                        let walk = Walk {
                            generation: record.generation,
                            record: record.clone(),
                            checkout: checkout.clone(),
                            branches: branches.len(),
                            walked,
                        };
                        state.walks.insert(key.clone(), walk);
                    }
                    Err(error) => {
                        warn!(
                            remote = record.remote_id,
                            "vcs activity: walk failed: {error:#}"
                        );
                        status.error = Some(format!("{error:#}"));
                    }
                }
            }
            if let Some(walk) = state.walks.get_mut(&key) {
                walk.record = record.clone();
                walk.checkout = checkout.clone();
                status.branches = walk.branches;
                status.commits_in_window = walk
                    .walked
                    .commits
                    .values()
                    .filter(|(_, date)| {
                        counted_date(*date, now)
                            .is_some_and(|date| BadgeWindow::Days90.contains(now, date))
                    })
                    .count();
            }
            if record.mirror_kind == MirrorKind::Daemon {
                let objects = reader.path().join("objects");
                status.objects_bytes =
                    tokio::task::spawn_blocking(move || directory_bytes(&objects)).await.ok();
            }
            statuses.push(status);
        }

        // Step 3: the uncached commits of the window, newest first.
        let orgs: BTreeSet<String> = state.walks.keys().map(|(org, _)| org.clone()).collect();
        let mut cached: HashSet<String> = HashSet::new();
        for org in &orgs {
            for row in cache.commits(org).await? {
                if current_version(&row) {
                    cached.insert(row.commit_id);
                }
            }
        }
        let mut future: BTreeSet<&str> = BTreeSet::new();
        let mut wanted: BTreeMap<&str, (i64, &RemoteKey)> = BTreeMap::new();
        let mut walk_keys: Vec<&RemoteKey> = state.walks.keys().collect();
        walk_keys.sort();
        for key in &walk_keys {
            for (commit, (_, date)) in &state.walks[*key].walked.commits {
                match counted_date(*date, now) {
                    None if *date > 0 => {
                        future.insert(commit);
                    }
                    Some(counted) if BadgeWindow::Days90.contains(now, counted) => {
                        if !cached.contains(commit) {
                            wanted.entry(commit).or_insert((*date, *key));
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut ordered: Vec<(&str, i64, &RemoteKey)> =
            wanted.into_iter().map(|(commit, (date, key))| (commit, date, key)).collect();
        ordered.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let backlog = ordered.len().saturating_sub(self.settings.max_commits_per_pass);
        ordered.truncate(self.settings.max_commits_per_pass);
        let mut by_remote: BTreeMap<&RemoteKey, Vec<String>> = BTreeMap::new();
        for (commit, _, key) in ordered {
            by_remote.entry(key).or_default().push(commit.to_string());
        }
        let mut unavailable = 0u64;
        for (key, commits) in by_remote {
            let walk = &state.walks[key];
            let reader = match self.reader(&walk.record, walk.checkout.as_deref()) {
                Ok(reader) => reader.fetching_missing_objects(true),
                Err(error) => {
                    warn!(remote = key.1, "vcs activity: no reader: {error:#}");
                    unavailable += commits.len() as u64;
                    continue;
                }
            };
            for batch in commits.chunks(READ_BATCH) {
                let batch = batch.to_vec();
                let reading = reader.clone();
                let org = key.0.clone();
                let outcomes =
                    tokio::task::spawn_blocking(move || read_commits(&reading, &batch, &org, now))
                        .await
                        .map_err(|error| anyhow::anyhow!("read worker failed: {error}"))?;
                let mut rows = Vec::new();
                for outcome in outcomes {
                    match outcome {
                        Read::Row(row) => rows.push(*row),
                        Read::Unavailable(commit, reason) => {
                            debug!(remote = key.1, commit, "vcs activity: unreadable: {reason}");
                            unavailable += 1;
                        }
                    }
                }
                cache.upsert_commits(&rows).await?;
            }
        }

        // Keep what the tips reach; forget what left the horizon.
        let reached: Vec<String> = state
            .walks
            .values()
            .flat_map(|walk| walk.walked.commits.keys().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let now_signed = i64::try_from(now).unwrap_or(i64::MAX);
        for org in &orgs {
            cache.mark_reached(org, &reached, now_signed).await?;
        }
        cache
            .prune(
                now_signed.saturating_sub(WALK_HORIZON as i64),
                now_signed.saturating_sub(UNREACHED_RETENTION as i64),
            )
            .await?;

        // Step 4: count from the cache.
        let mut facts: HashMap<String, CommitFacts> = HashMap::new();
        for org in &orgs {
            for row in cache.commits(org).await? {
                if current_version(&row) {
                    let commit_id = row.commit_id.clone();
                    facts.entry(commit_id).or_insert_with(|| facts_of(row));
                }
            }
        }
        let remotes: Vec<CountedRemote> = walk_keys
            .iter()
            .map(|key| {
                let walk = &state.walks[*key];
                CountedRemote {
                    repo: walk.record.canonical_remote.clone().unwrap_or_default(),
                    reachable: walk.walked.commits.keys().cloned().collect(),
                    default_reach: walk.walked.default_reach.clone(),
                    roots: walk.walked.roots.clone(),
                    mailmap: walk.walked.mailmap.clone(),
                }
            })
            .collect();
        let authors = self.authors.clone().with_registry(Arc::new(self.registry().await?));
        let counts = count(now, &remotes, &facts, &authors);
        let mut report = Report::from_counts(now, &counts);
        // The series bound (spec § "Cardinality"): whole pairs, least active
        // first; the report holds what the export surfaces carry.
        report.apply_series_bound(self.settings.max_series);
        report.pending.insert("backlog".into(), backlog as u64);
        report.pending.insert("blob_unavailable".into(), unavailable);
        report.skipped.insert("future_date".into(), future.len() as u64);
        state.unresolved = counts.unresolved.values().cloned().collect();
        report.remotes = statuses;
        cache.store_report(now_signed, &serde_json::to_value(&report)?).await?;
        Ok(report)
    }
}

/// Whether a cached row was read under the current versions.
fn current_version(row: &VcsActivityCommit) -> bool {
    row.file_type_map == FILE_TYPE_MAP_VERSION && row.counting_rules == COUNTING_RULES_VERSION
}

fn facts_of(row: VcsActivityCommit) -> CommitFacts {
    CommitFacts {
        commit_id: row.commit_id,
        author_name: row.author_name,
        author_email: row.author_email,
        author_date: row.author_date,
        parents: row.parents,
        patch_id: row.patch_id_sha256,
        message_digest: row.message_digest_sha256,
        lines: serde_json::from_value(row.lines).unwrap_or_default(),
        skipped: row.skipped,
        signing_key: match (row.signing_key_kind.as_deref(), row.signing_key) {
            (Some(kind), Some(value)) => FeatureKind::parse(kind).map(|kind| (kind, value)),
            _ => None,
        },
    }
}

/// The bytes of every file under `dir` (no link followed).
fn directory_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                total += entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            }
        }
    }
    total
}

/// Walk one remote (module documentation, step 2).
fn walk_remote(
    reader: &MirrorReader,
    tips: &BTreeSet<String>,
    default_tip: Option<&str>,
    since: u64,
) -> anyhow::Result<Walked> {
    let mut walk = Walked::default();
    if tips.is_empty() {
        return Ok(walk);
    }
    let max_age = format!("--max-age={since}");
    let mut args: Vec<&str> = vec!["rev-list", "--format=%H%x09%at%x09%P", &max_age];
    args.extend(tips.iter().map(String::as_str));
    args.push("--");
    for line in reader.text(&args)?.lines() {
        if line.starts_with("commit ") {
            continue;
        }
        let mut fields = line.split('\t');
        let (Some(commit), Some(date)) = (fields.next(), fields.next()) else {
            continue;
        };
        if !is_object_id(commit) {
            continue;
        }
        let parents = fields.next().map_or(0, |parents| parents.split_whitespace().count());
        let date: i64 = date.trim().parse().unwrap_or(0);
        walk.commits.insert(commit.to_string(), (parents, date));
    }
    let mut roots: Vec<&str> = vec!["rev-list", "--max-parents=0"];
    roots.extend(tips.iter().map(String::as_str));
    roots.push("--");
    walk.roots = reader
        .text(&roots)?
        .lines()
        .map(str::trim)
        .filter(|line| is_object_id(line))
        .map(str::to_string)
        .collect();
    if let Some(tip) = default_tip {
        walk.default_reach = reader
            .text(&["rev-list", &max_age, tip, "--"])?
            .lines()
            .map(str::trim)
            .filter(|line| is_object_id(line))
            .map(str::to_string)
            .collect();
        walk.mailmap = mailmap_at(reader, tip);
    }
    Ok(walk)
}

/// The `.mailmap` of `tip`'s tree, read lazily (its blob may not be in a
/// blob-less mirror); none when the tree has no `.mailmap` or it cannot be
/// read.
fn mailmap_at(reader: &MirrorReader, tip: &str) -> Mailmap {
    let spec = format!("{tip}:.mailmap");
    let Ok(blob) = reader.text(&["rev-parse", "--verify", "--quiet", &spec]) else {
        return Mailmap::default();
    };
    if !is_object_id(&blob) {
        return Mailmap::default();
    }
    match reader
        .clone()
        .fetching_missing_objects(true)
        .bytes(&["cat-file", "blob", &blob])
    {
        Ok(bytes) => Mailmap::parse(&String::from_utf8_lossy(&bytes)),
        Err(error) => {
            debug!("vcs activity: cannot read .mailmap: {error:#}");
            Mailmap::default()
        }
    }
}

/// What reading one commit gave.
enum Read {
    Row(Box<VcsActivityCommit>),
    Unavailable(String, String),
}

/// The commit header of [`LINES_LOG_OPTIONS`]: NUL-separated id, parents,
/// author date, name, email and raw message (Git messages hold no NUL).
const HEADER_FORMAT: &str = "--format=%x00%H%x00%P%x00%at%x00%an%x00%ae%x00%B%x00";

/// The `git log` options of the line read (spec § "Lines"): the badge
/// detector's option set with zero context, after `--no-walk=unsorted` and
/// the header format. `--no-show-signature` keeps a user's
/// `log.showSignature` from running a signature program.
const LINES_LOG_OPTIONS: [&str; 12] = [
    "--no-show-signature",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--no-relative",
    "--diff-algorithm=myers",
    "--unified=0",
    "--inter-hunk-context=0",
    "--ignore-submodules=all",
    "-r",
    "-M",
    "--root",
    "-p",
];

/// One commit's header and patch from the line read.
struct Logged {
    commit: String,
    parents: usize,
    date: i64,
    name: String,
    email: String,
    message: String,
    patch: String,
}

/// Parse the line read's output (or its header-only form).
fn parse_log(output: &[u8]) -> Vec<Logged> {
    let text = String::from_utf8_lossy(output);
    let mut fields = text.split('\0');
    let _ = fields.next();
    let mut logged = Vec::new();
    loop {
        let (Some(commit), Some(parents), Some(date), Some(name), Some(email), Some(message)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            break;
        };
        let patch = fields.next().unwrap_or_default();
        logged.push(Logged {
            commit: commit.trim().to_string(),
            parents: parents.split_whitespace().count(),
            date: date.trim().parse().unwrap_or(0),
            name: name.to_string(),
            email: email.to_string(),
            message: message.to_string(),
            patch: patch.to_string(),
        });
    }
    logged
}

/// `git log --no-walk=unsorted` of `commits` with `options`.
fn log_of(reader: &MirrorReader, commits: &[String], patch: bool) -> anyhow::Result<Vec<Logged>> {
    let mut args: Vec<&str> = vec!["log", "--no-walk=unsorted", HEADER_FORMAT];
    if patch {
        args.extend_from_slice(&LINES_LOG_OPTIONS);
    } else {
        args.push("--no-show-signature");
    }
    args.extend(commits.iter().map(String::as_str));
    args.push("--");
    let output = if patch {
        reader.diff(&args)?
    } else {
        reader.bytes(&args)?
    };
    let logged = parse_log(&output);
    let named: HashSet<&str> = commits.iter().map(String::as_str).collect();
    if logged.len() != commits.len()
        || logged.iter().any(|one| !named.contains(one.commit.as_str()))
    {
        anyhow::bail!("git log answered other commits than it was asked for");
    }
    Ok(logged)
}

/// The blinded patch ids of `commits` (non-merges), read as the periodic
/// merge detector reads them.
fn patch_ids_of(
    reader: &MirrorReader,
    commits: &[&str],
) -> anyhow::Result<HashMap<String, String>> {
    if commits.is_empty() {
        return Ok(HashMap::new());
    }
    let mut args: Vec<&str> = vec!["log"];
    args.extend_from_slice(&ah_badge_attribution::MIRROR_PATCH_LOG_OPTIONS);
    args.extend_from_slice(commits);
    args.push("--");
    let mut ids = HashMap::new();
    for (patch, commit) in reader.patch_ids(&args)? {
        if !is_object_id(&patch) || !commits.contains(&commit.as_str()) {
            anyhow::bail!("git patch-id printed an unexpected line");
        }
        ids.insert(commit, ah_badge_attribution::patch_id_digest(&patch));
    }
    Ok(ids)
}

/// The `linguist-generated`, `linguist-vendored` and `linguist-documentation`
/// attributes of `paths` in `commit`'s own tree (`git check-attr --source`,
/// <https://git-scm.com/docs/git-check-attr>).
fn attributes_of(
    reader: &MirrorReader,
    commit: &str,
    paths: &[String],
) -> anyhow::Result<HashMap<String, PathAttributes>> {
    let source = format!("--source={commit}");
    let mut attributes = HashMap::new();
    for chunk in paths.chunks(ATTRIBUTE_BATCH) {
        let mut args: Vec<&str> = vec!["check-attr", "-z", &source];
        args.extend_from_slice(&LINGUIST_ATTRIBUTES);
        args.push("--");
        args.extend(chunk.iter().map(String::as_str));
        let output = reader.bytes(&args)?;
        let text = String::from_utf8_lossy(&output);
        let fields: Vec<&str> = text.split('\0').collect();
        // `-z`: `<path> NUL <attribute> NUL <info> NUL`, one per attribute
        // per path, in the order asked.
        for (index, triple) in fields.chunks(3).enumerate() {
            let [_, attribute, info] = triple else {
                continue;
            };
            let Some(path) = chunk.get(index / LINGUIST_ATTRIBUTES.len()) else {
                continue;
            };
            let set = *info == "set" || *info == "true";
            let entry: &mut PathAttributes = attributes.entry(path.clone()).or_default();
            match *attribute {
                "linguist-generated" => entry.generated |= set,
                "linguist-vendored" => entry.vendored |= set,
                "linguist-documentation" => entry.documentation |= set,
                _ => {}
            }
        }
    }
    Ok(attributes)
}

/// The signing key of each of `commits` from its own signature header
/// (`git log --pretty=raw` prints a commit object's headers as stored,
/// `gpgsig` included, <https://git-scm.com/docs/pretty-formats>): parsed,
/// never verified, and no signature program runs (`--no-show-signature`).
fn signing_keys_of(
    reader: &MirrorReader,
    commits: &[String],
) -> anyhow::Result<HashMap<String, SigningKey>> {
    let mut args: Vec<&str> = vec![
        "log",
        "--no-walk=unsorted",
        "--pretty=raw",
        "--no-show-signature",
        "--no-decorate",
        "--no-mailmap",
    ];
    args.extend(commits.iter().map(String::as_str));
    args.push("--");
    let raw = reader.bytes(&args)?;
    Ok(signature_headers(&String::from_utf8_lossy(&raw))
        .into_iter()
        .filter_map(|(commit, header)| {
            header.and_then(|text| signing_key_of_signature(&text)).map(|key| (commit, key))
        })
        .collect())
}

/// The cache row of one logged commit.
fn row_of(
    org_id: &str,
    logged: &Logged,
    patch_id: Option<String>,
    lines: LineCounts,
    skipped: Option<&str>,
    signing_key: Option<&SigningKey>,
    now: i64,
) -> VcsActivityCommit {
    VcsActivityCommit {
        org_id: org_id.to_string(),
        commit_id: logged.commit.clone(),
        file_type_map: FILE_TYPE_MAP_VERSION,
        counting_rules: COUNTING_RULES_VERSION,
        author_name: logged.name.clone(),
        author_email: logged.email.clone(),
        author_date: logged.date,
        parents: logged.parents as i64,
        patch_id_sha256: patch_id,
        message_digest_sha256: ah_badge_attribution::commit_message_digest(&logged.message),
        lines: serde_json::to_value(&lines).unwrap_or_default(),
        skipped: skipped.map(str::to_string),
        cached_at: now,
        last_reached_at: now,
        signing_key_kind: signing_key.map(|(kind, _)| kind.as_str().to_string()),
        signing_key: signing_key.map(|(_, value)| value.clone()),
    }
}

/// Read `commits` (one batch): metadata and lines, patch ids, attributes.
fn read_batch(
    reader: &MirrorReader,
    commits: &[String],
    org_id: &str,
    now: i64,
) -> anyhow::Result<Vec<Read>> {
    let logged = log_of(reader, commits, true)?;
    let changes: Vec<&str> = logged
        .iter()
        .filter(|one| one.parents <= 1)
        .map(|one| one.commit.as_str())
        .collect();
    let signing_keys = signing_keys_of(reader, commits)?;
    let patch_ids = match patch_ids_of(reader, &changes) {
        Ok(ids) => ids,
        // A single commit whose -U3 patch is too large but whose zero-context
        // one was not: counted with its lines, without a patch id.
        Err(error) if changes.len() == 1 && too_large(&error) => HashMap::new(),
        Err(error) => return Err(error),
    };
    let mut reads = Vec::new();
    for one in &logged {
        let files = if one.parents > 1 {
            Vec::new()
        } else {
            parse_patch(&one.patch)
        };
        let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
        let attributes = if paths.is_empty() {
            HashMap::new()
        } else {
            attributes_of(reader, &one.commit, &paths)?
        };
        let mut lines = LineCounts::default();
        for file in &files {
            let kind = file_type(
                &file.path,
                attributes.get(&file.path).copied().unwrap_or_default(),
            );
            let counts: &mut KindCounts = lines.0.entry(kind.to_string()).or_default();
            counts.added += file.added;
            counts.removed += file.removed;
            counts.edited += file.edited;
        }
        let patch_id = patch_ids.get(&one.commit).cloned();
        reads.push(Read::Row(Box::new(row_of(
            org_id,
            one,
            patch_id,
            lines,
            None,
            signing_keys.get(&one.commit),
            now,
        ))));
    }
    Ok(reads)
}

/// Read `commits`, splitting a batch that fails until the failing commit is
/// alone: a commit whose diff is over the reader's bound is counted without
/// lines (`diff_too_large`); one that cannot be read otherwise is
/// unavailable this pass.
fn read_commits(reader: &MirrorReader, commits: &[String], org_id: &str, now: u64) -> Vec<Read> {
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    match read_batch(reader, commits, org_id, now) {
        Ok(reads) => reads,
        Err(_) if commits.len() > 1 => {
            let (left, right) = commits.split_at(commits.len() / 2);
            let mut reads = read_commits(reader, left, org_id, now as u64);
            reads.extend(read_commits(reader, right, org_id, now as u64));
            reads
        }
        Err(error) if too_large(&error) => match log_of(reader, commits, false) {
            Ok(logged) => {
                // The signature header is small; a commit whose diff is too
                // large keeps its signing key.
                let signing_keys = signing_keys_of(reader, commits).unwrap_or_default();
                logged
                    .iter()
                    .map(|one| {
                        Read::Row(Box::new(row_of(
                            org_id,
                            one,
                            None,
                            LineCounts::default(),
                            Some("diff_too_large"),
                            signing_keys.get(&one.commit),
                            now,
                        )))
                    })
                    .collect()
            }
            Err(error) => commits
                .iter()
                .map(|commit| Read::Unavailable(commit.clone(), format!("{error:#}")))
                .collect(),
        },
        Err(error) => commits
            .iter()
            .map(|commit| Read::Unavailable(commit.clone(), format!("{error:#}")))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_malformed_repository_glob_names_its_key() {
        let settings = EngineSettings {
            exclude_repos: vec!["github.com/[a".to_string()],
            ..EngineSettings::default()
        };
        let (key, message) = settings.check_globs().expect_err("refused");
        assert_eq!(key, "vcs-activity-metrics.exclude-repos");
        assert!(message.contains("github.com/[a"), "{message}");
        assert_eq!(EngineSettings::default().check_globs(), Ok(()));
    }

    #[test]
    fn the_log_output_splits_into_commits() {
        let id_a = "a".repeat(40);
        let id_b = "b".repeat(40);
        let output = format!(
            "\0{id_a}\0{id_b}\x001700000000\0Alice\0alice@x.io\0subject\n\nbody\n\0\n\ndiff --git a/x b/x\n\
             \0{id_b}\0\x001690000000\0Bob\0bob@x.io\0root\n\0\n"
        );
        let logged = parse_log(output.as_bytes());
        assert_eq!(logged.len(), 2);
        assert_eq!(logged[0].commit, id_a);
        assert_eq!(logged[0].parents, 1);
        assert_eq!(logged[0].date, 1_700_000_000);
        assert_eq!(logged[0].message, "subject\n\nbody\n");
        assert!(logged[0].patch.contains("diff --git"));
        assert_eq!(logged[1].parents, 0);
        assert_eq!(logged[1].email, "bob@x.io");
    }
}
