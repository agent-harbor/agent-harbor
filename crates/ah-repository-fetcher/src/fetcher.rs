// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fetcher: registered remotes, rounds, the published model and its
//! change notifications (`specs/Repository-State-Fetcher.md` § "A round",
//! "The published model").

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_local_db::{
    BackoffSettings, CheckoutRemote, Database, RemoteRecord, RemoteRegistration, RemoteState,
    RemoteTier, RepositoryFetcherStore, RoundOutcome, RoundRecorded,
};
use tokio::sync::broadcast;
use tracing::warn;

use crate::egress::{Egress, remote_target};
use crate::git::{GitRunner, RepositoryUrlPolicy};
use crate::mirror::{LockOutcome, Mirror, MirrorLocation, transport_settings};
use crate::remote::{RemoteKey, is_ssh_url, read_checkout_remote, without_password};
use crate::round::{Probe, classify, mirror_tips, missing_agent_reason, parse_probe};

/// How the fetcher runs its rounds. [`FetcherSettings::daemon`] has the
/// defaults of `[repository-fetcher]` on a user's machine
/// (`specs/Configuration.md` § "[repository-fetcher] Section"); the
/// configuration keys are wired in RSF-M1 stage 4.
#[derive(Debug, Clone)]
pub struct FetcherSettings {
    /// The Git executable (a path, or a name looked up on `PATH`).
    pub git_program: PathBuf,
    /// Which URLs may be fetched, with whose credentials.
    pub url_policy: RepositoryUrlPolicy,
    /// The multi-tenant vetting and pinning ([`RepositoryUrlPolicy::NetworkOnly`]).
    pub egress: Egress,
    /// The environment the fetcher treats as its process's own (the daemon's
    /// start-up environment); `None` reads the process environment.
    pub base_environment: Option<Arc<Vec<(OsString, OsString)>>>,
    /// Where anonymous rounds make their isolated homes.
    pub scratch_root: PathBuf,
    /// An active remote's interval (`interval`).
    pub interval: Duration,
    /// The longest backoff (`max-backoff`).
    pub max_backoff: Duration,
    /// The probe's limit (`probe-timeout`); also the longest wait for a
    /// mirror's lock.
    pub probe_timeout: Duration,
    /// The fetch's limit (`fetch-timeout`).
    pub fetch_timeout: Duration,
}

impl FetcherSettings {
    /// A user's machine: the user's own credentials, 5 minutes, 1 hour
    /// maximum backoff, a 60 s probe and a 10 min fetch limit.
    pub fn daemon(scratch_root: impl Into<PathBuf>) -> Self {
        Self {
            git_program: PathBuf::from("git"),
            url_policy: RepositoryUrlPolicy::AnyUrl,
            egress: Egress::default(),
            base_environment: None,
            scratch_root: scratch_root.into(),
            interval: Duration::from_secs(5 * 60),
            max_backoff: Duration::from_secs(60 * 60),
            probe_timeout: Duration::from_secs(60),
            fetch_timeout: Duration::from_secs(10 * 60),
        }
    }
}

/// A remote the fetcher knows how to fetch: its identity, every URL the
/// checkouts give for it (with any credential they carry, in memory only) and
/// the checkouts whose transport settings its mirror carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSpec {
    /// The owning organization.
    pub org_id: String,
    /// The remote's identifier ([`RemoteKey::remote_id`]).
    pub remote_id: String,
    /// The remote's identity.
    pub key: RemoteKey,
    /// The URLs to fetch from, in the order they were first seen.
    pub fetch_urls: Vec<String>,
    /// The checkouts naming it, in path order.
    pub checkouts: Vec<PathBuf>,
}

/// A value before and after a round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change<T> {
    /// Before.
    pub old: T,
    /// After.
    pub new: T,
}

/// One branch's change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchChange {
    /// The branch (without `refs/heads/`).
    pub branch: String,
    /// Its old tip, `None` when it is new.
    pub old: Option<String>,
    /// Its new tip, `None` when it was deleted.
    pub new: Option<String>,
}

/// A remote's model changed: sent after the round's transaction commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteChanged {
    /// The organization.
    pub org_id: String,
    /// The remote.
    pub remote_id: String,
    /// The model's generation after the change.
    pub generation: i64,
    /// The default branch (equal before and after when it did not change).
    pub default_branch: Change<Option<String>>,
    /// The default branch's tip.
    pub default_tip: Change<Option<String>>,
    /// Every branch created, moved or deleted.
    pub branches: Vec<BranchChange>,
}

/// A remote's state changed while its model did not (`ok` → `offline`, a
/// first failure, a recovery that found nothing new).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteStatusChanged {
    /// The organization.
    pub org_id: String,
    /// The remote.
    pub remote_id: String,
    /// The state before.
    pub old: RemoteState,
    /// The state after.
    pub new: RemoteState,
    /// The failure's reason, for a failed state.
    pub error: Option<String>,
}

/// A change notification. Not durable: a consumer that must not miss one
/// keeps the last generation it processed and reconciles against the store
/// (§ "Reading and subscribing").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositoryEvent {
    /// The model changed.
    RemoteChanged(RemoteChanged),
    /// Only the state changed.
    RemoteStatusChanged(RemoteStatusChanged),
}

/// What one round did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoundReport {
    /// The round ran and its result was recorded.
    Recorded {
        /// Whether it fetched (the probe differed from the mirror).
        fetched: bool,
        /// What was committed.
        recorded: Box<RoundRecorded>,
    },
    /// The mirror's owner held it; nothing was written and the round waits
    /// for the next pass (not a failure).
    Deferred(String),
}

/// What the blocking half of a round observed.
enum Observed {
    Success {
        probe: Probe,
        tips: BTreeMap<String, String>,
        fetched: bool,
        url: String,
    },
    Failure {
        state: RemoteState,
        reason: String,
    },
    Deferred(String),
}

/// The repository state fetcher (one per daemon or server).
pub struct RepositoryFetcher {
    db: Arc<Database>,
    location: Arc<dyn MirrorLocation>,
    settings: FetcherSettings,
    events: broadcast::Sender<RepositoryEvent>,
    known: Mutex<BTreeMap<(String, String), RemoteSpec>>,
}

impl std::fmt::Debug for RepositoryFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepositoryFetcher")
            .field("location", &self.location)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// How many notifications a slow subscriber may fall behind before it lags.
const EVENT_CAPACITY: usize = 256;

/// Replace every URL of `urls` that appears in `text` with its redacted form,
/// so a credential a URL carries never reaches the store or a log.
fn scrub_urls(text: &str, urls: &[String]) -> String {
    let mut scrubbed = text.to_string();
    for url in urls {
        let redacted = ah_git_remote_identity::redact_user_info(url);
        if redacted != *url {
            scrubbed = scrubbed.replace(url.as_str(), &redacted);
        }
    }
    scrubbed
}

impl RepositoryFetcher {
    /// A fetcher recording into `db`, fetching into `location`.
    pub fn new(
        db: Arc<Database>,
        location: Arc<dyn MirrorLocation>,
        settings: FetcherSettings,
    ) -> Self {
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        Self {
            db,
            location,
            settings,
            events,
            known: Mutex::new(BTreeMap::new()),
        }
    }

    /// Change notifications, from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<RepositoryEvent> {
        self.events.subscribe()
    }

    /// The settings.
    pub fn settings(&self) -> &FetcherSettings {
        &self.settings
    }

    /// The single-tenant runner every round starts from: the daemon's
    /// environment, no prompt.
    fn base_runner(&self) -> GitRunner {
        let mut runner = GitRunner::inherited(&self.settings.git_program).without_prompts();
        if let Some(environment) = &self.settings.base_environment {
            runner = runner.with_base_environment(environment.clone());
        }
        runner
    }

    /// Read `checkout`'s remote `remote_name`, register its remote and map
    /// the checkout to it (§ "Which repositories", item 3). Reads the
    /// checkout only.
    pub async fn register_checkout(
        &self,
        org_id: &str,
        checkout: &Path,
        remote_name: &str,
        workspace_root: Option<&Path>,
        workspace_id: Option<&str>,
    ) -> anyhow::Result<RemoteSpec> {
        let runner = self.base_runner().with_timeout(self.settings.probe_timeout);
        let (path, name) = (checkout.to_path_buf(), remote_name.to_string());
        let read = tokio::task::spawn_blocking(move || read_checkout_remote(&runner, &path, &name))
            .await
            .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))??;
        let remote_id = read.key.remote_id();
        let spec = {
            let mut known = self.known.lock().map_err(|_| anyhow::anyhow!("poisoned"))?;
            let spec = known.entry((org_id.to_string(), remote_id.clone())).or_insert_with(|| {
                RemoteSpec {
                    org_id: org_id.to_string(),
                    remote_id: remote_id.clone(),
                    key: read.key.clone(),
                    fetch_urls: Vec::new(),
                    checkouts: Vec::new(),
                }
            });
            if !spec.fetch_urls.contains(&read.effective_url) {
                spec.fetch_urls.push(read.effective_url.clone());
            }
            if !spec.checkouts.contains(&read.checkout) {
                spec.checkouts.push(read.checkout.clone());
                spec.checkouts.sort();
            }
            spec.clone()
        };
        self.store_spec(&spec).await?;
        RepositoryFetcherStore::new(self.db.pool())
            .map_checkout_remote(
                org_id,
                &CheckoutRemote {
                    checkout_path: checkout.to_string_lossy().into_owned(),
                    remote_name: remote_name.to_string(),
                    remote_id,
                    workspace_root: workspace_root.map(|root| root.to_string_lossy().into_owned()),
                    workspace_id: workspace_id.map(str::to_string),
                    last_seen_at: String::new(),
                },
            )
            .await?;
        Ok(spec)
    }

    /// Register a remote known other than through a checkout (an enrolled
    /// workspace's repository, a consumer's interest): `url` fetched as is.
    pub async fn register_url(
        &self,
        org_id: &str,
        key: RemoteKey,
        url: &str,
    ) -> anyhow::Result<RemoteSpec> {
        if url.is_empty() || url.starts_with('-') {
            anyhow::bail!("invalid remote URL");
        }
        let remote_id = key.remote_id();
        let spec = {
            let mut known = self.known.lock().map_err(|_| anyhow::anyhow!("poisoned"))?;
            let spec = known.entry((org_id.to_string(), remote_id.clone())).or_insert_with(|| {
                RemoteSpec {
                    org_id: org_id.to_string(),
                    remote_id,
                    key,
                    fetch_urls: Vec::new(),
                    checkouts: Vec::new(),
                }
            });
            if !spec.fetch_urls.iter().any(|known| known == url) {
                spec.fetch_urls.push(url.to_string());
            }
            spec.clone()
        };
        self.store_spec(&spec).await?;
        Ok(spec)
    }

    async fn store_spec(&self, spec: &RemoteSpec) -> anyhow::Result<RemoteRecord> {
        let mirror = self.location.mirror_for(&spec.org_id, &spec.remote_id)?;
        let redacted: Vec<String> = spec
            .fetch_urls
            .iter()
            .map(|url| ah_git_remote_identity::redact_user_info(url))
            .collect();
        let display = redacted.first().cloned().unwrap_or_default();
        Ok(RepositoryFetcherStore::new(self.db.pool())
            .register_remote(
                &spec.org_id,
                &RemoteRegistration {
                    remote_id: &spec.remote_id,
                    canonical_remote: spec.key.canonical(),
                    display_url: &display,
                    fetch_urls: &redacted,
                    mirror_kind: mirror.kind,
                    tier: RemoteTier::Active,
                },
            )
            .await?)
    }

    /// Every remote this fetcher knows for `org_id`.
    pub fn known_remotes(&self, org_id: &str) -> Vec<RemoteSpec> {
        self.known
            .lock()
            .map(|known| known.values().filter(|spec| spec.org_id == org_id).cloned().collect())
            .unwrap_or_default()
    }

    /// The mirror of a remote.
    pub fn mirror(&self, org_id: &str, remote_id: &str) -> anyhow::Result<Mirror> {
        self.location.mirror_for(org_id, remote_id)
    }

    /// Run one round of a registered remote: probe, fetch when the probe
    /// differs from the mirror, read back, commit the model in one
    /// transaction, then notify.
    pub async fn run_round(&self, org_id: &str, remote_id: &str) -> anyhow::Result<RoundReport> {
        let spec = self
            .known
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?
            .get(&(org_id.to_string(), remote_id.to_string()))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("remote {remote_id} is not registered"))?;
        let store = RepositoryFetcherStore::new(self.db.pool());
        let last_url = store.remote(org_id, remote_id).await?.and_then(|r| r.last_fetch_url);
        let location = self.location.clone();
        let settings = self.settings.clone();
        let base = self.base_runner();
        let blocking_spec = spec.clone();
        let observed = tokio::task::spawn_blocking(move || {
            observe(
                &*location,
                &settings,
                base,
                &blocking_spec,
                last_url.as_deref(),
            )
        })
        .await
        .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))??;
        let backoff = |state: RemoteState| BackoffSettings {
            interval_secs: secs(self.settings.interval),
            max_backoff_secs: secs(self.settings.max_backoff),
            straight_to_max: matches!(state, RemoteState::AuthRequired | RemoteState::NotFound),
        };
        let (outcome, fetched) = match observed {
            Observed::Deferred(reason) => return Ok(RoundReport::Deferred(reason)),
            Observed::Success {
                probe,
                tips,
                fetched,
                url,
            } => (
                RoundOutcome::Success {
                    default_branch: probe.default_branch,
                    tips,
                    fetch_url: Some(ah_git_remote_identity::redact_user_info(&url)),
                    next_due_in_secs: secs(self.settings.interval),
                },
                fetched,
            ),
            Observed::Failure { state, reason } => {
                warn!(remote = %remote_id, state = state.as_str(), "repository fetcher: {reason}");
                (
                    RoundOutcome::Failure {
                        state,
                        error: reason,
                        backoff: backoff(state),
                    },
                    false,
                )
            }
        };
        let recorded = store.record_round(org_id, remote_id, &outcome).await?;
        self.notify(&recorded);
        Ok(RoundReport::Recorded {
            fetched,
            recorded: Box::new(recorded),
        })
    }

    /// Send the round's notification, after its commit.
    fn notify(&self, recorded: &RoundRecorded) {
        let record = &recorded.record;
        let event = if recorded.model_changed() {
            let (old_branch, new_branch) = recorded
                .default_branch
                .clone()
                .unwrap_or((record.default_branch.clone(), record.default_branch.clone()));
            let (old_tip, new_tip) = recorded
                .default_tip
                .clone()
                .unwrap_or((record.default_tip.clone(), record.default_tip.clone()));
            RepositoryEvent::RemoteChanged(RemoteChanged {
                org_id: record.org_id.clone(),
                remote_id: record.remote_id.clone(),
                generation: record.generation,
                default_branch: Change {
                    old: old_branch,
                    new: new_branch,
                },
                default_tip: Change {
                    old: old_tip,
                    new: new_tip,
                },
                branches: recorded
                    .branches
                    .iter()
                    .map(|change| BranchChange {
                        branch: change.branch.clone(),
                        old: change.old.clone(),
                        new: change.new.clone(),
                    })
                    .collect(),
            })
        } else if let Some((old, new)) = recorded.state {
            RepositoryEvent::RemoteStatusChanged(RemoteStatusChanged {
                org_id: record.org_id.clone(),
                remote_id: record.remote_id.clone(),
                old,
                new,
                error: record.last_error.clone(),
            })
        } else {
            return;
        };
        // No subscriber is not an error: notifications are not durable.
        let _ = self.events.send(event);
    }

    /// Retire the mirrors of `org_id` whose remotes are not in `keep` and
    /// were last used longer than `retention` ago, with their models.
    pub async fn retire_unused(
        &self,
        org_id: &str,
        keep: &std::collections::BTreeSet<String>,
        retention: Duration,
    ) -> anyhow::Result<Vec<String>> {
        let location = self.location.clone();
        let (org, keep_ids) = (org_id.to_string(), keep.clone());
        let retired =
            tokio::task::spawn_blocking(move || location.retire_unused(&org, &keep_ids, retention))
                .await
                .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))??;
        let store = RepositoryFetcherStore::new(self.db.pool());
        for remote_id in &retired {
            store.delete_remote(org_id, remote_id).await?;
            if let Ok(mut known) = self.known.lock() {
                known.remove(&(org_id.to_string(), remote_id.clone()));
            }
        }
        Ok(retired)
    }

    /// One remote's model.
    pub async fn remote(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> anyhow::Result<Option<RemoteRecord>> {
        Ok(RepositoryFetcherStore::new(self.db.pool()).remote(org_id, remote_id).await?)
    }

    /// Every remote's model.
    pub async fn remotes(&self, org_id: &str) -> anyhow::Result<Vec<RemoteRecord>> {
        Ok(RepositoryFetcherStore::new(self.db.pool()).remotes(org_id).await?)
    }

    /// One remote's branches.
    pub async fn branches(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> anyhow::Result<BTreeMap<String, String>> {
        Ok(RepositoryFetcherStore::new(self.db.pool()).branches(org_id, remote_id).await?)
    }

    /// The remotes with a canonical form.
    pub async fn by_canonical(
        &self,
        org_id: &str,
        canonical: &str,
    ) -> anyhow::Result<Vec<RemoteRecord>> {
        Ok(RepositoryFetcherStore::new(self.db.pool())
            .by_canonical(org_id, canonical)
            .await?)
    }

    /// The remote a checkout's named remote maps to.
    pub async fn remote_for_checkout(
        &self,
        org_id: &str,
        checkout: &Path,
        remote_name: &str,
    ) -> anyhow::Result<Option<RemoteRecord>> {
        let store = RepositoryFetcherStore::new(self.db.pool());
        let Some(remote_id) = store
            .remote_for_checkout(org_id, &checkout.to_string_lossy(), remote_name)
            .await?
        else {
            return Ok(None);
        };
        Ok(store.remote(org_id, &remote_id).await?)
    }
}

/// Whole seconds of `duration`, saturated into the store's range.
fn secs(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// The effective SSH command of the mirror's Git: `GIT_SSH_COMMAND` of the
/// daemon's environment, else the mirror's `core.sshCommand` (its own
/// configuration, the copied transport settings and the user's global
/// configuration), else `GIT_SSH`, else `ssh` — Git's own order
/// (<https://git-scm.com/docs/git#Documentation/git.txt-GITSSHCOMMAND>).
fn effective_ssh_command(git: &GitRunner, mirror: &Path) -> String {
    if let Some(command) = git.base_var("GIT_SSH_COMMAND").filter(|c| !c.is_empty()) {
        return command.to_string_lossy().into_owned();
    }
    if let Ok(command) = git.text(Some(mirror), &["config", "--get", "core.sshCommand"]) {
        if !command.is_empty() {
            return command;
        }
    }
    if let Some(program) = git.base_var("GIT_SSH").filter(|p| !p.is_empty()) {
        // A program, not a command line: quote it for the shell Git runs
        // GIT_SSH_COMMAND with.
        return format!("'{}'", program.to_string_lossy().replace('\'', r"'\''"));
    }
    "ssh".to_string()
}

/// How a remote command names `url` without putting a password on its
/// command line, where any user of the machine could read it
/// (`/proc/<pid>/cmdline`): the URL without its password, and `runner`
/// mapping that URL back to the full one for its processes alone, as an
/// `insteadOf` in their environment (`GIT_CONFIG_COUNT`, which the no-prompt
/// layer otherwise removes;
/// <https://git-scm.com/docs/git-config#ENVIRONMENT>,
/// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-urlltbasegtinsteadOf>).
/// A URL without a password is named as is, by the unchanged runner.
fn naming_without_password(runner: GitRunner, url: &str) -> (GitRunner, String) {
    match without_password(url) {
        Some(stored) => (
            runner
                .with_env("GIT_CONFIG_COUNT", "1")
                .with_env("GIT_CONFIG_KEY_0", format!("url.{url}.insteadOf"))
                .with_env("GIT_CONFIG_VALUE_0", stored.clone()),
            stored,
        ),
        None => (runner, url.to_string()),
    }
}

/// The blocking half of a round (module documentation of [`crate::round`]).
fn observe(
    location: &dyn MirrorLocation,
    settings: &FetcherSettings,
    base: GitRunner,
    spec: &RemoteSpec,
    last_url: Option<&str>,
) -> anyhow::Result<Observed> {
    let (base, _anonymous_home) = match settings.url_policy {
        RepositoryUrlPolicy::AnyUrl => (base, None),
        RepositoryUrlPolicy::NetworkOnly => {
            let (runner, home) = GitRunner::for_policy(
                settings.git_program.clone(),
                RepositoryUrlPolicy::NetworkOnly,
                &settings.scratch_root,
            )?;
            (runner.without_prompts(), home)
        }
    };
    // The URL that last succeeded first, then the others in order.
    let mut urls = spec.fetch_urls.clone();
    if let Some(last) = last_url {
        if let Some(index) = urls
            .iter()
            .position(|url| ah_git_remote_identity::redact_user_info(url) == last)
        {
            let preferred = urls.remove(index);
            urls.insert(0, preferred);
        }
    }
    if urls.is_empty() {
        return Ok(Observed::Failure {
            state: RemoteState::Error,
            reason: "the remote has no URL to fetch from".to_string(),
        });
    }
    let label = spec
        .key
        .canonical()
        .map(str::to_string)
        .unwrap_or_else(|| spec.remote_id.clone());
    // Vetted before the mirror is touched (multi-tenant): a refused remote
    // leaves nothing behind.
    let mut failures: Vec<(String, anyhow::Error)> = Vec::new();
    let mut targets = Vec::new();
    for url in &urls {
        match remote_target(&base, url, &label, &settings.egress) {
            Ok(target) => targets.push((url.clone(), target)),
            Err(error) => failures.push((url.clone(), error)),
        }
    }
    if targets.is_empty() {
        return Ok(failure(&failures, &urls, &base));
    }
    let mirror = location.mirror_for(&spec.org_id, &spec.remote_id)?;
    let _lock = match location.lock(&mirror, settings.probe_timeout)? {
        LockOutcome::Acquired(lock) => lock,
        LockOutcome::Deferred(reason) => return Ok(Observed::Deferred(reason)),
    };
    let local = base
        .clone()
        .with_timeout(settings.probe_timeout)
        .with_env("GIT_NO_LAZY_FETCH", "1");
    // A multi-tenant server lends tenants nothing of a checkout's.
    let transport = match settings.url_policy {
        RepositoryUrlPolicy::AnyUrl => transport_settings(&local, &spec.checkouts),
        RepositoryUrlPolicy::NetworkOnly => Vec::new(),
    };
    location.prepare(&local, &mirror, &transport)?;
    let remote = match settings.url_policy {
        RepositoryUrlPolicy::AnyUrl => {
            base.clone().with_ssh_command(&effective_ssh_command(&local, &mirror.path))
        }
        RepositoryUrlPolicy::NetworkOnly => base.clone(),
    };

    let mut chosen = None;
    for (url, target) in targets {
        let (probe_runner, named) = naming_without_password(
            remote.clone().with_timeout(settings.probe_timeout),
            &target.url,
        );
        match probe_runner.remote(
            &mirror.path,
            &target,
            &[
                "ls-remote",
                "--symref",
                "--",
                named.as_str(),
                "HEAD",
                "refs/heads/*",
            ],
        ) {
            Ok(listed) => {
                chosen = Some((url, target, parse_probe(&listed)));
                break;
            }
            Err(error) => failures.push((url, error)),
        }
    }
    let Some((url, target, probe)) = chosen else {
        return Ok(failure(&failures, &urls, &base));
    };

    let prefix = mirror.heads_prefix();
    let mut tips = mirror_tips(&local, &mirror.path, &prefix)?;
    let fetched = probe.tips != tips;
    if fetched {
        let args = location.fetch_args(&local, &mirror, &target.url)?;
        // The mirror's configuration names the URL without its password
        // (`fetch_args`); this one process maps it back to the full URL.
        let (fetch_runner, _) = naming_without_password(
            remote.clone().with_timeout(settings.fetch_timeout),
            &target.url,
        );
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        if let Err(error) = fetch_runner.remote(&mirror.path, &target, &arg_refs) {
            return Ok(failure(&[(url, error)], &urls, &base));
        }
        tips = mirror_tips(&local, &mirror.path, &prefix)?;
    }
    if let Err(error) = location.after_round(&local, &mirror) {
        // Maintenance is best effort; the round's result stands.
        warn!(mirror = %mirror.path.display(), "repository fetcher: mirror upkeep failed: {error:#}");
    }
    Ok(Observed::Success {
        probe,
        tips,
        fetched,
        url,
    })
}

/// The failure of a round whose every URL failed: the first URL's class, with
/// every URL's reason (credentials scrubbed), and for an SSH remote that Git
/// refused on a daemon without a usable agent, the missing agent named first.
fn failure(failures: &[(String, anyhow::Error)], urls: &[String], git: &GitRunner) -> Observed {
    let Some((first_url, first_error)) = failures.first() else {
        return Observed::Failure {
            state: RemoteState::Error,
            reason: "no URL was tried".into(),
        };
    };
    let state = classify(first_error);
    let mut reason = failures
        .iter()
        .map(|(url, error)| {
            format!(
                "{}: {error:#}",
                ah_git_remote_identity::redact_user_info(url)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    if state == RemoteState::AuthRequired
        && git.policy() == RepositoryUrlPolicy::AnyUrl
        && is_ssh_url(first_url)
    {
        if let Some(agent) = missing_agent_reason(git.base_var("SSH_AUTH_SOCK").as_deref()) {
            reason = format!("{agent}. Git: {reason}");
        }
    }
    Observed::Failure {
        state,
        reason: scrub_urls(&reason, urls),
    }
}
