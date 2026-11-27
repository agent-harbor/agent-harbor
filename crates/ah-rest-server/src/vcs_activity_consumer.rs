// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **VCS activity metrics consumer** (`specs/VCS-Activity-Metrics.md`
//! § "Computation and cost"; milestone VAM-M1): a consumer of the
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
//! **Privacy.** The counts stay in this machine's database (the report
//! `ah vcs-activity show` prints); VAM-M1 exports nothing, and nothing here
//! writes a badge table. Logs carry counts and the fetcher's remote ids,
//! never a repository name or an email.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_repository_fetcher::{FetcherService, RepositoryEvent};
use ah_vcs_activity::{Engine, EngineSettings, Report};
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
}

impl std::fmt::Debug for VcsActivityConsumer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VcsActivityConsumer")
            .field("engine", &self.engine)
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
        let engine = Engine::new(db, Arc::clone(service.fetcher()), settings)?;
        Ok(Self { engine, service })
    }

    /// The engine.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Run one pass now.
    pub async fn pass(&self) -> anyhow::Result<Report> {
        self.engine.pass(unix_now()).await
    }

    async fn pass_logged(&self) {
        match self.pass().await {
            Ok(report) => debug!(
                series = report.series.len(),
                remotes = report.remotes.len(),
                backlog = report.pending.get("backlog").copied().unwrap_or(0),
                "vcs activity: pass done"
            ),
            Err(error) => warn!("vcs activity: pass failed: {error:#}"),
        }
    }

    /// Run the consumer (module documentation).
    pub fn spawn(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut events = self.service.fetcher().subscribe();
            let min_interval = self.engine.settings().min_pass_interval;
            self.pass_logged().await;
            let mut last_pass = Instant::now();
            let mut dirty = false;
            loop {
                let due = if dirty {
                    last_pass + min_interval
                } else {
                    last_pass + MAX_PASS_INTERVAL
                };
                tokio::select! {
                    _ = tokio::time::sleep_until(due.into()) => {
                        self.pass_logged().await;
                        last_pass = Instant::now();
                        dirty = false;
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
        Ok(consumer) => Some(Arc::new(consumer).spawn()),
        Err(error) => {
            warn!("vcs activity: not started: {error:#}");
            None
        }
    }
}
