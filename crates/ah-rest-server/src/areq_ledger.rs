// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's AREQ ledger (`specs/Manager-Agent.md` § The AREQ Ledger,
//! `FM-AREQ39`..`FM-AREQ44`; `specs/REST-Service/API.md` § AREQ Ledger).
//!
//! The ledger is computed by `ah_areq_ledger` from the workspace's files,
//! branches and records. This service only decides **when** to recompute
//! (`FM-AREQ40`): at its first read, every `areq-ledger.refresh-interval`,
//! and right after a write through the API. It keeps the last result for the
//! readers in between. A missed recomputation delays a change by at most one
//! interval; it can never lose one, since each computation starts from the
//! workspace as it is.
//!
//! The one piece of state kept across computations is the stage clock (when
//! each AREQ entered its stage), persisted beside the server's database so
//! ages and the stuck flag survive a restart. Losing the file loses ages,
//! nothing else.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_areq_ledger::ops::OpError;
use ah_areq_ledger::{
    LedgerInput, LedgerPolicy, RolesSource, StageClock, WorkspaceReader, compute,
};
use ah_config_types::duration::parse_config_duration;
use ah_rest_api_contract::areq_ledger::{
    ActiveBranchListResponse, AreqLedgerError, AreqListResponse,
};
use chrono::Utc;
use tokio::sync::RwLock;

use crate::error::{ServerError, ServerResult};

/// `AH_AREQ_LEDGER_WORKSPACE_ROOT`: the workspace whose repositories and
/// Manager Journal the ledger reads.
pub const WORKSPACE_ROOT_ENV: &str = "AH_AREQ_LEDGER_WORKSPACE_ROOT";
/// `areq-ledger.stuck-after` (`specs/Configuration.md` § `[areq-ledger]`).
pub const STUCK_AFTER_ENV: &str = "AH_AREQ_LEDGER_STUCK_AFTER";
/// `areq-ledger.refresh-interval`.
pub const REFRESH_INTERVAL_ENV: &str = "AH_AREQ_LEDGER_REFRESH_INTERVAL";

/// How often the refresher checks whether a repository's refs moved.
pub const WATCH_INTERVAL: Duration = Duration::from_secs(15);
const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const DEFAULT_STUCK_AFTER: Duration = Duration::from_secs(3 * 24 * 3600);

/// The ledger's settings, as the embedding daemon resolves them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AreqLedgerSettings {
    /// The workspace root. `None` serves an empty, incomplete ledger that
    /// says why.
    pub workspace_root: Option<PathBuf>,
    pub stuck_after: Duration,
    pub refresh_interval: Duration,
    /// Where the stage clock is kept; `None` keeps it in memory only.
    pub clock_path: Option<PathBuf>,
}

impl Default for AreqLedgerSettings {
    fn default() -> Self {
        Self {
            workspace_root: None,
            stuck_after: DEFAULT_STUCK_AFTER,
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
            clock_path: None,
        }
    }
}

impl AreqLedgerSettings {
    /// From the environment. A malformed or zero duration is logged, naming
    /// its variable, and the default applies (`specs/Configuration.md`:
    /// it never keeps the server from starting).
    pub fn from_env() -> Self {
        let duration = |name: &str, default: Duration| match std::env::var(name) {
            Ok(raw) => match parse_config_duration(&raw) {
                Ok(value) if !value.is_zero() => value,
                Ok(_) | Err(_) => {
                    tracing::warn!(variable = name, value = %raw, "invalid duration; using the default");
                    default
                }
            },
            Err(_) => default,
        };
        Self {
            workspace_root: std::env::var_os(WORKSPACE_ROOT_ENV)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            stuck_after: duration(STUCK_AFTER_ENV, DEFAULT_STUCK_AFTER),
            refresh_interval: duration(REFRESH_INTERVAL_ENV, DEFAULT_REFRESH_INTERVAL),
            clock_path: None,
        }
    }
}

/// What the blocking computation owns.
struct Engine {
    reader: Option<WorkspaceReader>,
    clock: StageClock,
    clock_path: Option<PathBuf>,
    policy: LedgerPolicy,
    /// Counts computations, so a slow one cannot replace a newer result.
    generation: u64,
}

/// The newest computation's result.
struct Latest {
    generation: u64,
    ledger: Arc<AreqListResponse>,
    input: Arc<LedgerInput>,
}

impl Engine {
    /// Read the workspace and compute the ledger, returning the input too
    /// (approval numbers from it).
    fn compute(&mut self) -> (AreqListResponse, LedgerInput) {
        let input = match self.reader.as_mut() {
            Some(reader) => reader.read(),
            None => LedgerInput {
                errors: vec![AreqLedgerError {
                    repo: None,
                    message: format!(
                        "no workspace root is configured for the AREQ ledger; set {WORKSPACE_ROOT_ENV}"
                    ),
                }],
                ..LedgerInput::default()
            },
        };
        let before = self.clock.clone();
        let ledger = compute(&input, &self.policy, &mut self.clock, Utc::now());
        if self.clock != before {
            self.save_clock();
        }
        (ledger, input)
    }

    fn save_clock(&self) {
        let Some(path) = &self.clock_path else { return };
        let result =
            serde_json::to_vec(&self.clock)
                .map_err(std::io::Error::other)
                .and_then(|bytes| {
                    let tmp = path.with_extension("json.tmp");
                    std::fs::write(&tmp, bytes)?;
                    std::fs::rename(&tmp, path)
                });
        if let Err(error) = result {
            tracing::warn!(path = %path.display(), %error, "could not save the AREQ stage clock");
        }
    }
}

fn load_clock(path: Option<&Path>) -> StageClock {
    let Some(path) = path else {
        return StageClock::default();
    };
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            tracing::warn!(path = %path.display(), %error, "unreadable AREQ stage clock; ages restart");
            StageClock::default()
        }),
        Err(_) => StageClock::default(),
    }
}

/// The ledger the REST API serves.
pub struct AreqLedgerService {
    settings: AreqLedgerSettings,
    engine: Arc<Mutex<Engine>>,
    /// The newest ledger and the workspace it was computed from.
    latest: RwLock<Option<Latest>>,
    /// Held across a write's read-decide-write, so two approvals never
    /// assign the same number.
    writes: tokio::sync::Mutex<()>,
    /// Where the branches of the server's live sessions come from
    /// (`FM-AREQ43`: a branch a live session works on is active), when the
    /// server has set one.
    session_branches: std::sync::RwLock<Option<SessionBranchSource>>,
    /// Woken when a recomputation changes which AREQs await approval: each
    /// is an inbox item (`specs/Inbox-Prioritization.md` § Inbox Items,
    /// `areq_approval`), so the inbox's readers refresh. Unset until the
    /// server connects it.
    wake: std::sync::RwLock<Option<Arc<tokio::sync::Notify>>>,
}

/// The keys of the AREQs awaiting approval in `ledger`, in order.
fn proposed_keys(ledger: &AreqListResponse) -> Vec<&str> {
    let mut keys: Vec<&str> = ledger
        .items
        .iter()
        .filter(|entry| entry.stage == ah_rest_api_contract::areq_ledger::AreqStage::Proposed)
        .map(|entry| entry.key.as_str())
        .collect();
    keys.sort_unstable();
    keys
}

/// The branches the server's live sessions work on, read at each
/// recomputation.
pub type SessionBranchSource =
    Arc<dyn Fn() -> futures::future::BoxFuture<'static, Vec<String>> + Send + Sync>;

impl std::fmt::Debug for AreqLedgerService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AreqLedgerService").field("settings", &self.settings).finish()
    }
}

impl AreqLedgerService {
    /// The service over the workspace's repositories as `repro ws
    /// branch-roles` lists them.
    pub fn new(settings: AreqLedgerSettings) -> Arc<Self> {
        Self::with_source(settings, RolesSource::Repro)
    }

    /// The service over exactly these repositories (a workspace with no
    /// `repro` metadata, and tests).
    pub fn with_roles(
        settings: AreqLedgerSettings,
        roles: Vec<ah_areq_ledger::source::RepoRoles>,
    ) -> Arc<Self> {
        Self::with_source(settings, RolesSource::Fixed(roles))
    }

    fn with_source(settings: AreqLedgerSettings, roles: RolesSource) -> Arc<Self> {
        let policy = LedgerPolicy {
            stuck_after: chrono::Duration::from_std(settings.stuck_after)
                .unwrap_or_else(|_| chrono::Duration::days(3)),
            ..LedgerPolicy::default()
        };
        let engine = Engine {
            reader: settings.workspace_root.clone().map(|root| WorkspaceReader::new(root, roles)),
            clock: load_clock(settings.clock_path.as_deref()),
            clock_path: settings.clock_path.clone(),
            policy,
            generation: 0,
        };
        Arc::new(Self {
            settings,
            engine: Arc::new(Mutex::new(engine)),
            latest: RwLock::new(None),
            writes: tokio::sync::Mutex::new(()),
            session_branches: std::sync::RwLock::new(None),
            wake: std::sync::RwLock::new(None),
        })
    }

    /// Read the branches of the server's live sessions from `source` at each
    /// recomputation, so a branch a live session works on is active
    /// (`FM-AREQ43`).
    /// Wakes `signal` whenever a recomputation (a refresh, or the one after
    /// a write) changes which AREQs await approval: the inbox tracker's
    /// change signal, which the inbox's stream waits on.
    pub fn wake_on_change(&self, signal: Arc<tokio::sync::Notify>) {
        *self.wake.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(signal);
    }

    pub fn set_session_branch_source(&self, source: SessionBranchSource) {
        *self.session_branches.write().unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(source);
    }

    pub fn settings(&self) -> &AreqLedgerSettings {
        &self.settings
    }

    /// The workspace root, or a `409` naming the setting.
    pub fn workspace_root(&self) -> ServerResult<&Path> {
        self.settings.workspace_root.as_deref().ok_or_else(|| {
            ServerError::Conflict(format!(
                "no workspace root is configured for the AREQ ledger; set {WORKSPACE_ROOT_ENV}"
            ))
        })
    }

    /// Recompute now and keep the result.
    pub async fn refresh(&self) -> ServerResult<Arc<AreqListResponse>> {
        Ok(self.refresh_with_input().await?.0)
    }

    async fn refresh_with_input(&self) -> ServerResult<(Arc<AreqListResponse>, LedgerInput)> {
        let source = self
            .session_branches
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let session_branches = match source {
            Some(source) => Some(source().await),
            None => None,
        };
        let engine = self.engine.clone();
        let (generation, ledger, input) = tokio::task::spawn_blocking(move || {
            let mut engine = engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let (Some(branches), Some(reader)) = (session_branches, engine.reader.as_mut()) {
                reader.set_session_branches(branches);
            }
            engine.generation += 1;
            let (ledger, input) = engine.compute();
            (engine.generation, ledger, input)
        })
        .await
        .map_err(|error| {
            ServerError::Internal(format!("the AREQ ledger computation failed: {error}"))
        })?;
        let ledger = Arc::new(ledger);
        let mut latest = self.latest.write().await;
        // Computations run one at a time but may store out of order on a
        // loaded host: keep the newest.
        if latest.as_ref().is_none_or(|l| l.generation < generation) {
            // Before the first computation no reader saw any AREQ awaiting
            // approval, so the first one is a change only when it finds
            // some. Waking on an empty first ledger woke every reader of the
            // inbox signal at server start for nothing; the fleet balance's
            // aggregator then sampled twice at start-up (FBAL-M4 finding,
            // `fleet_balance_live::test_start_up_samples_once`).
            let changed = match latest.as_ref() {
                Some(l) => proposed_keys(&l.ledger) != proposed_keys(&ledger),
                None => !proposed_keys(&ledger).is_empty(),
            };
            *latest = Some(Latest {
                generation,
                ledger: ledger.clone(),
                input: Arc::new(input.clone()),
            });
            if changed {
                let signal =
                    self.wake.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
                if let Some(signal) = signal {
                    signal.notify_waiters();
                }
            }
        }
        Ok((ledger, input))
    }

    /// The last computed ledger, computing it on first use.
    pub async fn current(&self) -> ServerResult<Arc<AreqListResponse>> {
        if let Some(ledger) = self.latest.read().await.as_ref().map(|l| l.ledger.clone()) {
            return Ok(ledger);
        }
        self.refresh().await
    }

    /// The active branches and their campaigns (`FM-AREQ43`;
    /// `specs/REST-Service/API.md` § Active branches), from the workspace as
    /// the last ledger computation read it.
    pub async fn active_branches(
        &self,
        states: ah_areq_ledger::active_branches::BranchStates,
    ) -> ServerResult<ActiveBranchListResponse> {
        self.current().await?;
        let (ledger, input) = match self.latest.read().await.as_ref() {
            Some(latest) => (latest.ledger.clone(), latest.input.clone()),
            None => {
                return Err(ServerError::Internal(
                    "the AREQ ledger is not computed".into(),
                ));
            }
        };
        Ok(ah_areq_ledger::active_branches::active_branches(
            &input,
            &ledger,
            Utc::now(),
            states,
        ))
    }

    /// Run a write on a blocking thread, then recompute so readers see it at
    /// once. The write gets the freshly read workspace (numbers and the
    /// card's newest write come from it).
    pub async fn write<T, F>(&self, write: F) -> ServerResult<(T, Arc<AreqListResponse>)>
    where
        T: Send + 'static,
        F: FnOnce(&Path, &LedgerInput) -> Result<T, OpError> + Send + 'static,
    {
        let root = self.workspace_root()?.to_path_buf();
        let _serialized = self.writes.lock().await;
        let (_, input) = self.refresh_with_input().await?;
        let written = tokio::task::spawn_blocking(move || write(&root, &input))
            .await
            .map_err(|error| ServerError::Internal(format!("the AREQ write failed: {error}")))?
            .map_err(op_error)?;
        let ledger = self.refresh().await?;
        Ok((written, ledger))
    }

    /// Recompute every `refresh-interval`, and sooner when a repository's
    /// refs move (a push, a fetch, a commit, a tag), for as long as the
    /// service lives (`FM-AREQ40`: events "only tell the server to
    /// recompute sooner"). The refs are checked every [`WATCH_INTERVAL`]
    /// with one `git for-each-ref` per repository
    /// ([`ah_areq_ledger::WorkspaceReader::fingerprint`]); writes recompute
    /// on their own ([`Self::write`]).
    pub fn start_refresher(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        let interval = self.settings.refresh_interval;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(WATCH_INTERVAL.min(interval));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut last_full: Option<std::time::Instant> = None;
            let mut seen: Option<String> = None;
            loop {
                ticker.tick().await;
                let Some(service) = weak.upgrade() else {
                    return;
                };
                let now = service.fingerprint().await;
                let due = last_full.is_none_or(|at| at.elapsed() >= interval);
                let moved = now.is_some() && now != seen;
                if !(due || moved) {
                    continue;
                }
                match service.refresh().await {
                    Ok(_) => last_full = Some(std::time::Instant::now()),
                    Err(error) => tracing::warn!(%error, "AREQ ledger refresh failed"),
                }
                // The refs as the recomputation left them: one push, one
                // recomputation.
                seen = service.fingerprint().await;
            }
        })
    }

    /// The workspace's refs digest, read under the engine's lock.
    async fn fingerprint(&self) -> Option<String> {
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            let engine = engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            engine.reader.as_ref().and_then(|reader| reader.fingerprint())
        })
        .await
        .ok()
        .flatten()
    }
}

/// Map a record operation's refusal onto the API's status codes.
pub fn op_error(error: OpError) -> ServerError {
    match error {
        OpError::NotFound(key) => ServerError::NotFound(format!("no AREQ `{key}`")),
        OpError::Conflict(message) => ServerError::Conflict(message),
        OpError::Invalid(message) => ServerError::BadRequest(message),
        OpError::Io(message) => ServerError::Internal(message),
    }
}

#[cfg(test)]
mod wake_tests {
    use super::*;
    use futures::FutureExt as _;

    /// The first computation of a ledger with no AREQ awaiting approval
    /// changes nothing the inbox shows, so it wakes no reader of the inbox
    /// signal. The order is explicit: the waiter is registered first, then
    /// the computation runs to its end, then the waiter is polled once.
    #[tokio::test]
    async fn test_an_empty_first_ledger_wakes_no_inbox_reader() {
        let service = AreqLedgerService::new(AreqLedgerSettings::default());
        let signal = Arc::new(tokio::sync::Notify::new());
        service.wake_on_change(Arc::clone(&signal));
        let woken = signal.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();

        let ledger = service.refresh().await.expect("an empty workspace computes");
        assert!(proposed_keys(&ledger).is_empty(), "nothing awaits approval");
        assert!(
            woken.as_mut().now_or_never().is_none(),
            "the first, empty ledger must not wake the inbox's readers"
        );
        // Nor does a recomputation that finds the same nothing.
        service.refresh().await.expect("recompute");
        assert!(woken.as_mut().now_or_never().is_none());
    }
}
