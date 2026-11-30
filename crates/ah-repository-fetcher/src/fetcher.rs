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

use crate::credentials::{RemoteCredentials, ServedCredential};
use crate::egress::{Egress, remote_target};
use crate::git::{GitRunner, RepositoryUrlPolicy, check_network_url};
use ah_local_db::MirrorKind;

use crate::egress::RemoteTarget;
use crate::mirror::{LockOutcome, Mirror, MirrorLocation, transport_settings};
use crate::remote::{
    CheckoutRemoteUrl, RemoteKey, is_ssh_url, read_checkout_remote, without_password,
};
use crate::reprobuild::in_pool;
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
    /// A dormant remote's interval (`dormant-interval`).
    pub dormant_interval: Duration,
    /// The longest backoff (`max-backoff`).
    pub max_backoff: Duration,
    /// The probe's limit (`probe-timeout`); also the longest wait for a
    /// mirror's lock.
    pub probe_timeout: Duration,
    /// The fetch's limit (`fetch-timeout`).
    pub fetch_timeout: Duration,
    /// Run every Git process of a round at reduced CPU and I/O priority
    /// (§ "Scheduling, limits, failure and offline", "Priority").
    pub low_priority: bool,
    /// The server's repository credentials, which a multi-tenant
    /// ([`RepositoryUrlPolicy::NetworkOnly`]) round asks for the credential
    /// reference its remote names (§ "Credentials", "Per-tenant
    /// credentials"; [`crate::credentials`]). Never used under
    /// [`RepositoryUrlPolicy::AnyUrl`], whose rounds fetch with the user's own
    /// credentials.
    pub credentials: Option<Arc<dyn RemoteCredentials>>,
}

impl FetcherSettings {
    /// A user's machine: the user's own credentials, 5 minutes (1 hour when
    /// dormant), 1 hour maximum backoff, a 60 s probe and a 10 min fetch
    /// limit, at reduced priority. [`crate::FetcherConfig::round_settings`]
    /// makes them from the configuration.
    pub fn daemon(scratch_root: impl Into<PathBuf>) -> Self {
        Self {
            git_program: PathBuf::from("git"),
            url_policy: RepositoryUrlPolicy::AnyUrl,
            egress: Egress::default(),
            base_environment: None,
            scratch_root: scratch_root.into(),
            interval: Duration::from_secs(5 * 60),
            dormant_interval: Duration::from_secs(60 * 60),
            max_backoff: Duration::from_secs(60 * 60),
            probe_timeout: Duration::from_secs(60),
            fetch_timeout: Duration::from_secs(10 * 60),
            low_priority: true,
            credentials: None,
        }
    }

    /// The interval of a remote of `tier`.
    pub fn interval_of(&self, tier: RemoteTier) -> Duration {
        match tier {
            RemoteTier::Active => self.interval,
            RemoteTier::Dormant => self.dormant_interval,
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
    /// The URLs as the checkouts write them (`remote.<name>.url`, before any
    /// `insteadOf`), in the order they were first seen: what a Reprobuild
    /// pool is named after (§ "Reprobuild clone-cache mode", rule 3).
    pub written_urls: Vec<String>,
    /// The checkouts naming it, in path order.
    pub checkouts: Vec<PathBuf>,
    /// The credential references its organization's workspaces name for it
    /// (never secrets), in name order: a multi-tenant round fetches with the
    /// first one the server's credential store serves (§ "Credentials",
    /// "Per-tenant credentials").
    pub credentials: Vec<String>,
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
#[derive(Debug)]
pub(crate) enum Observed {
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

/// What one round observed, before it is recorded: the scheduler decides
/// whether a failure to connect is the machine being offline before it is
/// recorded (§ "Offline").
#[derive(Debug)]
pub(crate) struct RoundObservation {
    pub(crate) org_id: String,
    pub(crate) remote_id: String,
    pub(crate) tier: RemoteTier,
    pub(crate) observed: Observed,
}

impl RoundObservation {
    /// The round could not connect (name resolution, connection refused or
    /// reset): what an offline machine's rounds answer.
    pub(crate) fn is_connectivity_failure(&self) -> bool {
        matches!(
            self.observed,
            Observed::Failure {
                state: RemoteState::Unreachable,
                ..
            }
        )
    }

    /// The round reached the remote: it succeeded, or the remote itself
    /// refused it (`auth_required`, `not_found`). Evidence that the machine
    /// is online.
    pub(crate) fn reached_remote(&self) -> bool {
        match &self.observed {
            Observed::Success { .. } => true,
            Observed::Failure { state, .. } => {
                matches!(state, RemoteState::AuthRequired | RemoteState::NotFound)
            }
            Observed::Deferred(_) => false,
        }
    }
}

/// One remote's keep guard ([`RepositoryFetcher::keep_guard`]).
pub(crate) type KeepGuard = Arc<tokio::sync::Mutex<()>>;

/// The repository state fetcher (one per daemon or server).
pub struct RepositoryFetcher {
    pub(crate) db: Arc<Database>,
    pub(crate) location: Arc<dyn MirrorLocation>,
    pub(crate) settings: FetcherSettings,
    pub(crate) events: broadcast::Sender<RepositoryEvent>,
    pub(crate) known: Mutex<BTreeMap<(String, String), RemoteSpec>>,
    /// One guard per `(org, remote)` that `keep`, `release` and a round's
    /// re-pinning of kept commits hold for their whole run, store and mirror
    /// together, so the store's keeps and the mirror's pins cannot disagree
    /// (`crate::keeps`).
    pub(crate) keep_guards: Mutex<BTreeMap<(String, String), KeepGuard>>,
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
            keep_guards: Mutex::new(BTreeMap::new()),
        }
    }

    /// The keep guard of `(org_id, remote_id)` (field documentation).
    pub(crate) fn keep_guard(&self, org_id: &str, remote_id: &str) -> KeepGuard {
        let mut guards = self.keep_guards.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(guards.entry((org_id.to_string(), remote_id.to_string())).or_default())
    }

    /// The mirror a registered remote uses now: chosen afresh from its spec
    /// when this fetcher knows it ([`MirrorLocation::select`]), else the
    /// location's last choice. Reads only; blocks on Git.
    pub(crate) fn current_mirror(&self, org_id: &str, remote_id: &str) -> anyhow::Result<Mirror> {
        match self.spec(org_id, remote_id) {
            Some(spec) => {
                let local = self
                    .base_runner()?
                    .with_timeout(self.settings.probe_timeout)
                    .with_env("GIT_NO_LAZY_FETCH", "1");
                self.location.select(&local, &spec)
            }
            None => self.location.mirror_for(org_id, remote_id),
        }
    }

    /// [`Self::current_mirror`] from an asynchronous context, for a remote
    /// known in this process or stored by an earlier one.
    pub(crate) async fn current_mirror_async(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> anyhow::Result<Mirror> {
        let spec = self.spec_or_stored(org_id, remote_id).await?;
        let location = self.location.clone();
        let local = self
            .base_runner()?
            .with_timeout(self.settings.probe_timeout)
            .with_env("GIT_NO_LAZY_FETCH", "1");
        let (org, remote) = (org_id.to_string(), remote_id.to_string());
        tokio::task::spawn_blocking(move || match spec {
            Some(spec) => location.select(&local, &spec),
            None => location.mirror_for(&org, &remote),
        })
        .await
        .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))?
    }

    /// Change notifications, from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<RepositoryEvent> {
        self.events.subscribe()
    }

    /// The settings.
    pub fn settings(&self) -> &FetcherSettings {
        &self.settings
    }

    /// The runner every Git process of the fetcher starts from, no prompt,
    /// at reduced priority unless turned off. Single-tenant
    /// ([`RepositoryUrlPolicy::AnyUrl`]): the daemon's environment. A
    /// multi-tenant fetcher ([`RepositoryUrlPolicy::NetworkOnly`]) runs
    /// **every** Git process anonymously, its local reads and writes of a
    /// mirror too, as the workspace feed always did: from an empty
    /// environment with a fresh isolated home that the runner and its clones
    /// own and that is removed when the last of them drops
    /// ([`GitRunner::anonymous_in`]). Fails only when that home cannot be
    /// made.
    pub(crate) fn base_runner(&self) -> anyhow::Result<GitRunner> {
        let mut runner = match self.settings.url_policy {
            RepositoryUrlPolicy::AnyUrl => GitRunner::inherited(&self.settings.git_program),
            RepositoryUrlPolicy::NetworkOnly => {
                GitRunner::anonymous_in(&self.settings.git_program, &self.settings.scratch_root)?
            }
        }
        .without_prompts();
        if let Some(environment) = &self.settings.base_environment {
            runner = runner.with_base_environment(environment.clone());
        }
        if self.settings.low_priority {
            runner = runner.at_low_priority();
        }
        Ok(runner)
    }

    /// The variable `name` of the environment the fetcher treats as its
    /// process's own (the daemon's start-up environment, else the process's).
    pub(crate) fn environment_var(&self, name: &str) -> Option<OsString> {
        match &self.settings.base_environment {
            Some(environment) => environment
                .iter()
                .find(|(key, _)| key.as_os_str() == std::ffi::OsStr::new(name))
                .map(|(_, value)| value.clone()),
            None => std::env::var_os(name),
        }
    }

    /// The registered spec of a remote, when this fetcher knows it.
    pub(crate) fn spec(&self, org_id: &str, remote_id: &str) -> Option<RemoteSpec> {
        self.known
            .lock()
            .ok()?
            .get(&(org_id.to_string(), remote_id.to_string()))
            .cloned()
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
        let runner = self.base_runner()?.with_timeout(self.settings.probe_timeout);
        let (path, name) = (checkout.to_path_buf(), remote_name.to_string());
        let read = tokio::task::spawn_blocking(move || read_checkout_remote(&runner, &path, &name))
            .await
            .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))??;
        self.register_checkout_read(org_id, read, workspace_root, workspace_id).await
    }

    /// Register the remote `read` from a checkout and map the checkout to it.
    pub(crate) async fn register_checkout_read(
        &self,
        org_id: &str,
        read: CheckoutRemoteUrl,
        workspace_root: Option<&Path>,
        workspace_id: Option<&str>,
    ) -> anyhow::Result<RemoteSpec> {
        let remote_id = read.key.remote_id();
        let spec = {
            let mut known = self.known.lock().map_err(|_| anyhow::anyhow!("poisoned"))?;
            let spec = known.entry((org_id.to_string(), remote_id.clone())).or_insert_with(|| {
                RemoteSpec {
                    org_id: org_id.to_string(),
                    remote_id: remote_id.clone(),
                    key: read.key.clone(),
                    fetch_urls: Vec::new(),
                    written_urls: Vec::new(),
                    checkouts: Vec::new(),
                    credentials: Vec::new(),
                }
            });
            if !spec.fetch_urls.contains(&read.effective_url) {
                spec.fetch_urls.push(read.effective_url.clone());
            }
            if !spec.written_urls.contains(&read.configured_url) {
                spec.written_urls.push(read.configured_url.clone());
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
                    checkout_path: read.checkout.to_string_lossy().into_owned(),
                    remote_name: read.remote_name.clone(),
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
        self.register_url_with_credential(org_id, key, url, None).await
    }

    /// [`Self::register_url`], adding `credential` (a credential reference
    /// the remote's organization names for it, never a secret) to the
    /// references its multi-tenant rounds may be served
    /// ([`RemoteSpec::credentials`]). A multi-tenant fetcher refuses a URL it
    /// would never fetch ([`check_network_url`]: a local path, `file://`,
    /// SSH, a remote helper), so such a remote gets no model row.
    pub async fn register_url_with_credential(
        &self,
        org_id: &str,
        key: RemoteKey,
        url: &str,
        credential: Option<&str>,
    ) -> anyhow::Result<RemoteSpec> {
        if url.is_empty() || url.starts_with('-') {
            anyhow::bail!("invalid remote URL");
        }
        if self.settings.url_policy == RepositoryUrlPolicy::NetworkOnly {
            check_network_url(url)
                .map_err(|why| anyhow::anyhow!("not fetched by this server: {why}"))?;
        }
        if credential.is_some_and(|reference| reference.is_empty()) {
            anyhow::bail!("an empty credential reference");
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
                    written_urls: Vec::new(),
                    checkouts: Vec::new(),
                    credentials: Vec::new(),
                }
            });
            if !spec.fetch_urls.iter().any(|known| known == url) {
                spec.fetch_urls.push(url.to_string());
            }
            if !spec.written_urls.iter().any(|known| known == url) {
                spec.written_urls.push(url.to_string());
            }
            if let Some(reference) = credential {
                if !spec.credentials.iter().any(|known| known == reference) {
                    spec.credentials.push(reference.to_string());
                    spec.credentials.sort();
                }
            }
            spec.clone()
        };
        self.store_spec(&spec).await?;
        Ok(spec)
    }

    /// Store `spec`'s registration, with the mirror location the remote uses
    /// now.
    async fn store_spec(&self, spec: &RemoteSpec) -> anyhow::Result<RemoteRecord> {
        let location = self.location.clone();
        let local = self
            .base_runner()?
            .with_timeout(self.settings.probe_timeout)
            .with_env("GIT_NO_LAZY_FETCH", "1");
        let selecting = spec.clone();
        let mirror = tokio::task::spawn_blocking(move || location.select(&local, &selecting))
            .await
            .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))??;
        self.store_spec_with(spec, mirror.kind).await
    }

    /// Store `spec`'s registration with mirror location `kind`.
    async fn store_spec_with(
        &self,
        spec: &RemoteSpec,
        kind: MirrorKind,
    ) -> anyhow::Result<RemoteRecord> {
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
                    mirror_kind: kind,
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

    /// The mirror of a remote (the one it uses now, for a remote this
    /// fetcher knows). Blocks on Git when the location must look.
    pub fn mirror(&self, org_id: &str, remote_id: &str) -> anyhow::Result<Mirror> {
        self.current_mirror(org_id, remote_id)
    }

    /// Run one round of a registered remote: probe, fetch when the probe
    /// differs from the mirror, read back, commit the model in one
    /// transaction, then notify.
    pub async fn run_round(&self, org_id: &str, remote_id: &str) -> anyhow::Result<RoundReport> {
        let observation = self.observe_round(org_id, remote_id).await?;
        self.record_observation(observation).await
    }

    /// The Git half of a round ([`Self::run_round`]), recording nothing but
    /// the mirror location the round used, and re-pinning the commits the
    /// remote keeps when that mirror lacks their pins
    /// ([`Self::repin_kept_commits`]).
    pub(crate) async fn observe_round(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> anyhow::Result<RoundObservation> {
        let spec = self
            .known
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned"))?
            .get(&(org_id.to_string(), remote_id.to_string()))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("remote {remote_id} is not registered"))?;
        let store = RepositoryFetcherStore::new(self.db.pool());
        let record = store.remote(org_id, remote_id).await?;
        let tier = record.as_ref().map_or(RemoteTier::Active, |record| record.tier);
        let stored_kind = record.as_ref().map(|record| record.mirror_kind);
        let last_url = record.and_then(|record| record.last_fetch_url);
        let location = self.location.clone();
        let settings = self.settings.clone();
        let base = self.base_runner()?;
        let blocking_spec = spec.clone();
        let (observed, mirror) = tokio::task::spawn_blocking(move || {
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
        if let Some(mirror) = &mirror {
            // A pool adopted, or given up, since the last round.
            if stored_kind.is_some_and(|kind| kind != mirror.kind) {
                self.store_spec_with(&spec, mirror.kind).await?;
            }
            if matches!(observed, Observed::Success { .. }) {
                if let Err(error) = self.repin_kept_commits(org_id, remote_id, mirror).await {
                    warn!(remote = %remote_id, "repository fetcher: cannot re-pin kept commits: {error:#}");
                }
            }
        }
        Ok(RoundObservation {
            org_id: org_id.to_string(),
            remote_id: remote_id.to_string(),
            tier,
            observed,
        })
    }

    /// Record what a round observed ([`Self::observe_round`]) in one
    /// transaction, then notify. A success is next due one interval of the
    /// remote's tier from now, with ±10 % jitter so remotes do not
    /// synchronize; a failure backs off from that interval.
    pub(crate) async fn record_observation(
        &self,
        observation: RoundObservation,
    ) -> anyhow::Result<RoundReport> {
        let RoundObservation {
            org_id,
            remote_id,
            tier,
            observed,
        } = observation;
        let (org_id, remote_id) = (org_id.as_str(), remote_id.as_str());
        let store = RepositoryFetcherStore::new(self.db.pool());
        let interval = self.settings.interval_of(tier);
        let backoff = |state: RemoteState| BackoffSettings {
            interval_secs: secs(interval),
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
                    next_due_in_secs: jittered_secs(interval, remote_id),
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

    /// Record a failure the scheduler attributes to the machine being
    /// offline: state `offline`, no failure counted, the model kept
    /// (§ "Offline"). Anything but a failure is recorded as usual.
    pub(crate) async fn record_offline(
        &self,
        observation: RoundObservation,
    ) -> anyhow::Result<RoundReport> {
        let Observed::Failure { reason, .. } = &observation.observed else {
            return self.record_observation(observation).await;
        };
        let recorded = RepositoryFetcherStore::new(self.db.pool())
            .record_offline(&observation.org_id, &observation.remote_id, reason)
            .await?;
        self.notify(&recorded);
        Ok(RoundReport::Recorded {
            fetched: false,
            recorded: Box::new(recorded),
        })
    }

    /// Send the round's notification, after its commit.
    pub(crate) fn notify(&self, recorded: &RoundRecorded) {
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
        let git = self.base_runner()?.with_timeout(self.settings.probe_timeout);
        let retired = tokio::task::spawn_blocking(move || {
            location.retire_unused(&git, &org, &keep_ids, retention)
        })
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
pub(crate) fn secs(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// `interval` in whole seconds (at least one), moved by up to ±10 % so that
/// remotes registered together do not stay synchronized (§ "Scheduling,
/// limits, failure and offline"). The offset is drawn from a digest of the
/// remote and the current time, which needs no random-number generator and
/// differs between remotes and rounds.
fn jittered_secs(interval: Duration, remote_id: &str) -> i64 {
    use sha2::{Digest, Sha256};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let mut digest = Sha256::new();
    digest.update(remote_id.as_bytes());
    digest.update(nanos.to_le_bytes());
    let bytes = digest.finalize();
    let mut word = [0_u8; 8];
    word.copy_from_slice(&bytes[..8]);
    // A uniform value in [-0.1, 0.1].
    let unit = u64::from_le_bytes(word) as f64 / u64::MAX as f64;
    let factor = 1.0 + (unit * 0.2 - 0.1);
    let jittered = (interval.as_secs_f64() * factor).round();
    if jittered < 1.0 {
        1
    } else if jittered >= i64::MAX as f64 {
        i64::MAX
    } else {
        jittered as i64
    }
}

/// The effective SSH command of the mirror's Git: `GIT_SSH_COMMAND` of the
/// daemon's environment, else the mirror's `core.sshCommand` (its own
/// configuration, the copied transport settings and the user's global
/// configuration), else `GIT_SSH`, else `ssh` — Git's own order
/// (<https://git-scm.com/docs/git#Documentation/git.txt-GITSSHCOMMAND>).
pub(crate) fn effective_ssh_command(git: &GitRunner, mirror: &Path) -> String {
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
pub(crate) fn naming_without_password(runner: GitRunner, url: &str) -> (GitRunner, String) {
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

/// The blocking half of a round (module documentation of [`crate::round`]),
/// with the mirror it used (`None` when it reached none).
fn observe(
    location: &dyn MirrorLocation,
    settings: &FetcherSettings,
    base: GitRunner,
    spec: &RemoteSpec,
    last_url: Option<&str>,
) -> anyhow::Result<(Observed, Option<Mirror>)> {
    // `base` is the fetcher's runner ([`RepositoryFetcher::base_runner`]):
    // under `NetworkOnly` already anonymous, with an isolated home that
    // lives as long as this round's runners do.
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
        return Ok((
            Observed::Failure {
                state: RemoteState::Error,
                reason: "the remote has no URL to fetch from".to_string(),
            },
            None,
        ));
    }
    let local = base
        .clone()
        .with_timeout(settings.probe_timeout)
        .with_env("GIT_NO_LAZY_FETCH", "1");
    // Chosen at every round: a pool that appeared since is adopted (reads
    // only; a daemon-owned mirror is not created by choosing it).
    let mirror = location.select(&local, spec)?;
    if mirror.kind == MirrorKind::ReprobuildPool {
        if settings.url_policy != RepositoryUrlPolicy::AnyUrl {
            anyhow::bail!("a multi-tenant fetcher never uses a Reprobuild clone cache");
        }
        let observed = observe_pool(location, settings, &base, &local, &mirror)?;
        return Ok((observed, Some(mirror)));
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
        // A multi-tenant server fetches anonymous network URLs only: never
        // its own files, an SSH host or a remote helper (refused here before
        // the transport allow-list would refuse it in Git).
        if settings.url_policy == RepositoryUrlPolicy::NetworkOnly {
            if let Err(why) = check_network_url(url) {
                failures.push((
                    url.clone(),
                    anyhow::anyhow!("repository {label} is not fetched by this server: {why}"),
                ));
                continue;
            }
        }
        match remote_target(&base, url, &label, &settings.egress) {
            Ok(target) => targets.push((url.clone(), target)),
            Err(error) => failures.push((url.clone(), error)),
        }
    }
    if targets.is_empty() {
        return Ok((failure(&failures, &urls, &base), None));
    }
    // A tenant's credential reference (multi-tenant only, § "Credentials",
    // "Per-tenant credentials"): served to this round's network commands, for
    // its vetted URLs alone, after the anonymous runner reset
    // `credential.helper` (the target's `-c` options follow the runner's).
    let credential = match (settings.url_policy, &settings.credentials) {
        (RepositoryUrlPolicy::NetworkOnly, Some(source)) if !spec.credentials.is_empty() => {
            let vetted: Vec<String> =
                targets.iter().map(|(_, target)| target.url.clone()).collect();
            Some(RoundCredential::serve(source.as_ref(), spec, &vetted))
        }
        _ => None,
    };
    if let Some(RoundCredential::Served { served, .. }) = &credential {
        for (_, target) in &mut targets {
            target.config.extend(served.config().iter().cloned());
        }
    }
    let noted = |observed: Observed| match &credential {
        Some(credential) => credential.note_on(observed),
        None => observed,
    };
    let _lock = match location.lock(&mirror, settings.probe_timeout)? {
        LockOutcome::Acquired(lock) => lock,
        LockOutcome::Deferred(reason) => return Ok((Observed::Deferred(reason), Some(mirror))),
    };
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
        return Ok((noted(failure(&failures, &urls, &base)), Some(mirror)));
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
            return Ok((noted(failure(&[(url, error)], &urls, &base)), Some(mirror)));
        }
        tips = mirror_tips(&local, &mirror.path, &prefix)?;
    }
    if let Err(error) = location.after_round(&local, &mirror) {
        // Maintenance is best effort; the round's result stands.
        warn!(mirror = %mirror.path.display(), "repository fetcher: mirror upkeep failed: {error:#}");
    }
    Ok((
        Observed::Success {
            probe,
            tips,
            fetched,
            url,
        },
        Some(mirror),
    ))
}

/// The credential reference a multi-tenant round fetched with, or why it
/// fetched anonymously although its remote names one.
enum RoundCredential {
    /// `reference` is served to the round's network commands.
    Served {
        reference: String,
        served: ServedCredential,
    },
    /// No reference the remote names could be served (each reason names its
    /// reference); the round fetches anonymously.
    Unavailable { reasons: Vec<String> },
}

impl RoundCredential {
    /// Serve the first of the remote's references (in name order) that
    /// `source` serves for `vetted` URLs, in the remote's own organization.
    fn serve(source: &dyn RemoteCredentials, spec: &RemoteSpec, vetted: &[String]) -> Self {
        let mut reasons = Vec::new();
        for reference in &spec.credentials {
            match source.serve(&spec.org_id, reference, vetted) {
                Ok(served) => {
                    return Self::Served {
                        reference: reference.clone(),
                        served,
                    };
                }
                Err(why) => reasons.push(format!("credential reference {reference}: {why}")),
            }
        }
        Self::Unavailable { reasons }
    }

    /// `observed` with a failure's reason naming the reference, never a
    /// secret: Git was offered the reference and the remote still refused,
    /// or none could be served and the remote was fetched anonymously.
    fn note_on(&self, observed: Observed) -> Observed {
        let Observed::Failure { state, reason } = observed else {
            return observed;
        };
        let note = match self {
            Self::Served { reference, .. } => {
                format!("fetched with credential reference {reference} of the organization's store")
            }
            Self::Unavailable { reasons } => format!("{}; fetched anonymously", reasons.join("; ")),
        };
        Observed::Failure {
            state,
            reason: format!("{note}: {reason}"),
        }
    }
}

/// A round in a Reprobuild pool (§ "Reprobuild clone-cache mode", rules 2, 5
/// and 6): the probe asks the pool's own `origin` (no lock: a reader), and
/// only when its tips differ from the fetcher's `<N>/heads/*` is the pool's
/// lock taken — waiting at most `probe-timeout`, else the round is deferred —
/// for one fetch of `origin` into `<N>/heads/*`, limited and ended as every
/// process under a pool's lock is ([`in_pool`]). The URLs the checkouts name
/// are not tried; a failure is reported against the pool's URL, user info
/// removed. Nothing in the pool is created or configured; a blob-less pool
/// is fetched blob-less ([`crate::reprobuild::pool_is_blob_less`]).
fn observe_pool(
    location: &dyn MirrorLocation,
    settings: &FetcherSettings,
    base: &GitRunner,
    local: &GitRunner,
    mirror: &Mirror,
) -> anyhow::Result<Observed> {
    let pool = &mirror.path;
    let pool_url = local.text(Some(pool), &["config", "--get", "remote.origin.url"])?;
    let urls = [pool_url.clone()];
    let target = RemoteTarget::unvetted(&pool_url);
    let remote = base.clone().with_ssh_command(&effective_ssh_command(local, pool));
    let probe = match remote.clone().with_timeout(settings.probe_timeout).remote(
        pool,
        &target,
        &["ls-remote", "--symref", "origin", "HEAD", "refs/heads/*"],
    ) {
        Ok(listed) => parse_probe(&listed),
        Err(error) => return Ok(failure(&[(pool_url, error)], &urls, base)),
    };
    let prefix = mirror.heads_prefix();
    let mut tips = mirror_tips(local, pool, &prefix)?;
    let fetched = probe.tips != tips;
    if fetched {
        let _lock = match location.lock(mirror, settings.probe_timeout)? {
            LockOutcome::Acquired(lock) => lock,
            LockOutcome::Deferred(reason) => return Ok(Observed::Deferred(reason)),
        };
        let args = location.fetch_args(local, mirror, &pool_url)?;
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        // No lazy fetch inside the fetch: one would record a filter in the
        // pool's configuration (rule 7). A blob-less pool is fetched
        // blob-less instead, the filter declared on the command line
        // (`fetch_args`, rule 2), so no delta of the pack is based on a blob
        // the pool lacks.
        let fetch_runner =
            in_pool(remote.with_timeout(settings.fetch_timeout).with_env("GIT_NO_LAZY_FETCH", "1"));
        if let Err(error) = fetch_runner.remote(pool, &target, &arg_refs) {
            return Ok(failure(&[(pool_url, error)], &urls, base));
        }
        tips = mirror_tips(local, pool, &prefix)?;
    }
    if let Err(error) = location.after_round(local, mirror) {
        warn!(mirror = %pool.display(), "repository fetcher: clone-cache upkeep failed: {error:#}");
    }
    Ok(Observed::Success {
        probe,
        tips,
        fetched,
        url: pool_url,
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
