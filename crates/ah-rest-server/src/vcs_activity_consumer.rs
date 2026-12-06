// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **VCS activity metrics consumer** (`specs/VCS-Activity-Metrics.md`
//! § "Computation and cost"; milestones VAM-M1, VAM-M2 and VAM-M4): a consumer of the
//! repository state fetcher, started beside the badge periodic merge
//! detector on a single-tenant server (the per-user daemon included), the
//! pattern of `specs/Repository-State-Fetcher.md` § "Badge merge
//! detection".
//!
//! It runs the counting engine ([`ah_vcs_activity::Engine`]) in passes:
//!
//! * at start, and again when its notification receiver lagged;
//! * on a [`RepositoryEvent::RemoteChanged`] of a remote it counts (or of
//!   any remote it has not yet walked, which may be one to count),
//!   coalesced: at most one pass per `min-pass-interval`;
//! * at least hourly, so the windows slide when no remote changes.
//!
//! The engine fetches nothing: it reads the fetcher's mirrors through
//! `MirrorReader` only, whose lazy blob reads are the one network access a
//! pass can cause (VAM-AREQ8). Passes are background work and do not count
//! as daemon activity.
//!
//! **Multi-tenant servers.** A multi-tenant server never runs the consumer,
//! and refuses to start with `vcs-activity-metrics.enabled = true`
//! ([`check_vcs_activity_deployment`], the rule
//! [`crate::repository_fetcher::check_repository_fetcher_deployment`]
//! applies to `reprobuild-clones`) until a hosted design exists.
//!
//! **Export** (VAM-M2, § "Where the series are exported", item 1). With
//! `export = ["otlp"]` and the daemon's own exporter installed (its host
//! `[telemetry.otel]` table, `DaemonTelemetry`; never a session's table),
//! every pass's report is recorded as OTLP gauges
//! ([`ah_vcs_activity::OtlpRecorder`]) and recorded again every
//! `refresh-interval`, so a Prometheus backend keeps the series fresh
//! between passes.
//!
//! **Forge import** (VAM-M4, § "Forge import"). With `forge-import = true`,
//! every pass is followed by an import run ([`ah_vcs_activity::ForgeImporter`])
//! over the registry the pass used and the authors it could not resolve; the
//! importer asks only what is due (the self and keys lookups once a day, an
//! unknown email when it first appears), at most `forge-import-max-requests`
//! requests per forge, and stops a forge's run at its rate-limit headers. A
//! run that stored a feature calls for another pass (after
//! `min-pass-interval`), so the imported features take effect. It is the
//! one network access of the consumer's own; a multi-tenant server never
//! runs it (and refuses `forge-import = true`, below).
//!
//! **Privacy.** The counts stay in this machine's database (the report
//! `ah vcs-activity show` prints) unless the user turned export on in a host
//! file (export is off by default, decided 2026-11-26, Q10); nothing here
//! writes a badge table. Logs carry counts and the fetcher's remote ids,
//! never a repository name or an email.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_otel::TelemetryEmitter;
use ah_repository_fetcher::{FetcherService, RepositoryEvent};
use ah_vcs_activity::{
    Engine, EngineSettings, ForgeImporter, ImportSummary, OtlpRecorder, RecordSummary, Report,
};
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, info, warn};

use crate::DeploymentMode;

/// The longest time between two passes, so the windows slide even when no
/// counted remote changes (spec § "Computation and cost", "When").
pub const MAX_PASS_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Refuse `vcs-activity-metrics.enabled = true` on a multi-tenant server:
/// the counts are one host's, and a hosted computation (tenant credentials,
/// per-tenant registries) is a later spec (`specs/VCS-Activity-Metrics.md`
/// § "Non-goals" and § "Computation and cost", "Where").
pub fn check_vcs_activity_deployment(
    settings: Option<&EngineSettings>,
    mode: DeploymentMode,
) -> Result<(), String> {
    if matches!(mode, DeploymentMode::MultiTenant)
        && settings.is_some_and(|s| s.forge_import.enabled)
    {
        return Err(
            "vcs-activity-metrics.forge-import = true is refused on a multi-tenant server: the \
             forge import asks forges about one host's authors with that host's token and has \
             no hosted design yet (specs/VCS-Activity-Metrics.md, Forge import)"
                .to_string(),
        );
    }
    if matches!(mode, DeploymentMode::MultiTenant) && settings.is_some_and(|s| s.enabled) {
        return Err(
            "vcs-activity-metrics.enabled = true is refused on a multi-tenant server: VCS \
             activity metrics count one host's repositories and authors and have no hosted \
             design yet (specs/VCS-Activity-Metrics.md, Computation and cost)"
                .to_string(),
        );
    }
    Ok(())
}

/// The consumer (module documentation).
pub struct VcsActivityConsumer {
    engine: Engine,
    service: Arc<FetcherService>,
    /// The OTLP recorder, when `export` includes `otlp` and the daemon's
    /// exporter is installed.
    otlp: Option<OtlpRecorder>,
    /// The last pass's report, recorded again every `refresh-interval`.
    latest: std::sync::Mutex<Option<Report>>,
    /// The forge import, when `forge-import = true`.
    forge: Option<ForgeImporter>,
}

impl std::fmt::Debug for VcsActivityConsumer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VcsActivityConsumer")
            .field("engine", &self.engine)
            .field("otlp", &self.otlp.is_some())
            .finish_non_exhaustive()
    }
}

/// Seconds since the Unix epoch.
fn unix_now() -> u64 {
    ah_badge_attribution::unix_now()
}

impl VcsActivityConsumer {
    /// A consumer of `service` counting with `settings`, its cache and
    /// report in `db` (the fetcher's database). A malformed repository glob
    /// is an error.
    pub fn new(
        db: Arc<ah_local_db::Database>,
        service: Arc<FetcherService>,
        settings: EngineSettings,
    ) -> anyhow::Result<Self> {
        let forge = if settings.forge_import.enabled {
            Some(ForgeImporter::new(
                Arc::clone(&db),
                settings.forge_import.clone(),
            )?)
        } else {
            None
        };
        let engine = Engine::new(db, Arc::clone(service.fetcher()), settings)?;
        Ok(Self {
            engine,
            service,
            otlp: None,
            latest: std::sync::Mutex::new(None),
            forge,
        })
    }

    /// Export through `emitter`, the daemon's host emitter
    /// (`DaemonTelemetry`), when the settings' `export` includes `otlp`;
    /// otherwise, and when `emitter` is `None` (no `[telemetry.otel]`
    /// exporter in the host's configuration), nothing is recorded.
    pub fn with_otlp(mut self, emitter: Option<TelemetryEmitter>) -> Self {
        let settings = self.engine.settings();
        self.otlp = match emitter {
            Some(emitter) if settings.exports_otlp() => {
                Some(OtlpRecorder::new(emitter, settings.max_series))
            }
            None if settings.exports_otlp() => {
                info!(
                    "vcs activity: export = [\"otlp\"] is set but the daemon has no \
                     [telemetry.otel] exporter; nothing is exported"
                );
                None
            }
            _ => None,
        };
        self
    }

    /// Whether the series are exported over OTLP.
    pub fn exports_otlp(&self) -> bool {
        self.otlp.is_some()
    }

    /// The engine.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Run one pass now, and record its report when exporting.
    pub async fn pass(&self) -> anyhow::Result<Report> {
        let report = self.engine.pass(unix_now()).await?;
        if self.engine.settings().enabled {
            *self.latest.lock().unwrap_or_else(|p| p.into_inner()) = Some(report.clone());
            self.refresh();
        }
        Ok(report)
    }

    /// Record the last pass's report again (the `refresh-interval` timer).
    /// `None` when nothing is exported or no pass completed yet.
    pub fn refresh(&self) -> Option<RecordSummary> {
        let recorder = self.otlp.as_ref()?;
        let latest = self.latest.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
        Some(recorder.record(&latest))
    }

    /// Run the forge import over the last pass's registry and unresolved
    /// authors; `None` when the import is off (module documentation).
    pub async fn import(&self) -> anyhow::Result<Option<ImportSummary>> {
        let Some(forge) = &self.forge else {
            return Ok(None);
        };
        let registry = self.engine.registry().await?;
        let unresolved = self.engine.unresolved().await;
        Ok(Some(forge.run(&registry, &unresolved, unix_now()).await))
    }

    /// A pass, then the forge import; answers whether the import stored a
    /// feature (so another pass is due).
    async fn pass_logged(&self) -> bool {
        match self.pass().await {
            Ok(report) => debug!(
                series = report.series.len(),
                remotes = report.remotes.len(),
                backlog = report.pending.get("backlog").copied().unwrap_or(0),
                "vcs activity: pass done"
            ),
            Err(error) => {
                warn!("vcs activity: pass failed: {error:#}");
                return false;
            }
        }
        match self.import().await {
            Ok(Some(summary)) => {
                debug!(
                    requests = summary.requests(),
                    stored = summary.stored(),
                    "vcs activity: forge import done"
                );
                summary.stored() > 0
            }
            Ok(None) => false,
            Err(error) => {
                warn!("vcs activity: forge import failed: {error:#}");
                false
            }
        }
    }

    /// Run the consumer (module documentation).
    pub fn spawn(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut events = self.service.fetcher().subscribe();
            let min_interval = self.engine.settings().min_pass_interval;
            // Re-records the last report between passes (no-op when nothing
            // is exported); the first tick is consumed, the pass records.
            let mut refresh = tokio::time::interval(self.engine.settings().refresh_interval);
            refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            refresh.tick().await;
            let mut dirty = self.pass_logged().await;
            let mut last_pass = Instant::now();
            loop {
                let due = if dirty {
                    last_pass + min_interval
                } else {
                    last_pass + MAX_PASS_INTERVAL
                };
                tokio::select! {
                    _ = refresh.tick(), if self.otlp.is_some() => {
                        self.refresh();
                    }
                    _ = tokio::time::sleep_until(due.into()) => {
                        // An import that stored features calls for one more
                        // pass, so they take effect.
                        dirty = self.pass_logged().await;
                        last_pass = Instant::now();
                    }
                    event = events.recv() => match event {
                        Ok(RepositoryEvent::RemoteChanged(changed)) => {
                            if self.engine.wants_pass_for(&changed.org_id, &changed.remote_id).await {
                                dirty = true;
                            }
                        }
                        Ok(RepositoryEvent::RemoteStatusChanged(_)) => {}
                        Err(RecvError::Lagged(_)) => dirty = true,
                        Err(RecvError::Closed) => break,
                    }
                }
            }
        })
    }
}

/// Start the consumer beside the repository state fetcher `service` when
/// counting is on, on a single-tenant server (the per-user daemon
/// included). `None` when counting is off (the default), when the
/// `[vcs-activity-metrics]` section was refused, and on a multi-tenant
/// server.
pub fn start_vcs_activity_consumer(
    state: &crate::state::AppState,
    service: &Arc<FetcherService>,
) -> Option<tokio::task::JoinHandle<()>> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant)
        || state.db.has_tenant_transaction_context()
    {
        info!("vcs activity: not started on a multi-tenant server");
        return None;
    }
    let Some(settings) = state.config.vcs_activity_metrics.clone() else {
        warn!(
            "vcs activity: not started; the [vcs-activity-metrics] configuration is refused (see \
             the earlier error naming the key)"
        );
        return None;
    };
    if !settings.enabled {
        return None;
    }
    match VcsActivityConsumer::new(
        Arc::clone(&state.background_db),
        Arc::clone(service),
        settings,
    ) {
        Ok(consumer) => {
            Some(Arc::new(consumer.with_otlp(state.config.vcs_activity_telemetry.clone())).spawn())
        }
        Err(error) => {
            warn!("vcs activity: not started: {error:#}");
            None
        }
    }
}
