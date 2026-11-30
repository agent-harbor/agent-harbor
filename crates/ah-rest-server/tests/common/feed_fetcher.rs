// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The repository state fetcher a workspace feed test's producer consumes
//! (RSF-M2: the producer runs no `git fetch` or `git ls-remote` of its own;
//! `specs/Workspace-Feed.md` § "What the feed carries").
//!
//! A real `ah_repository_fetcher::RepositoryFetcher` with daemon-owned full
//! mirrors, as a server's are, under one directory the test owns, which is
//! also where its multi-tenant rounds make their isolated homes. The URL
//! policy, the operator's allow-list, the resolver and the Git program are
//! the fetcher's now, so a test that set them on the producer sets them
//! here: construction only. A test that runs the fetcher's own scheduler
//! ([`schedule`]) gives it its repositories through [`EnrolledSource`], the
//! one stand-in here: the server's set source plans enrolled workspaces
//! through their materializers, which those tests do not exercise (the
//! server end-to-end tests do).
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::Database;
use ah_repository_fetcher::{
    DaemonMirrors, FetcherSettings, MirrorFilter, RepositoryFetcher, RepositoryUrlPolicy,
};
use ah_rest_server::outbound_address::{HostResolver, OutboundAllowList};

/// A feed test's fetcher, built step by step.
pub struct FeedFetcher {
    db: Arc<Database>,
    root: PathBuf,
    settings: FetcherSettings,
    maintenance: Option<Duration>,
}

impl FeedFetcher {
    /// A single-tenant fetcher (the server account's own environment and
    /// credentials) with its mirrors under `root`.
    pub fn new(db: &Arc<Database>, root: &Path) -> Self {
        let mut settings = FetcherSettings::daemon(root);
        // A remote is due again a second after a round, when a test runs the
        // fetcher's scheduler ([`schedule`]); a round the test runs itself
        // ignores it.
        settings.interval = Duration::from_secs(1);
        Self {
            db: Arc::clone(db),
            root: root.to_path_buf(),
            settings,
            maintenance: None,
        }
    }

    /// Fetch as a multi-tenant server does ([`RepositoryUrlPolicy::NetworkOnly`]).
    pub fn network_only(mut self) -> Self {
        self.settings.url_policy = RepositoryUrlPolicy::NetworkOnly;
        self
    }

    /// The operator's `workspace-feed.fetch-allow`.
    pub fn allow(mut self, allow: OutboundAllowList) -> Self {
        self.settings.egress = self.settings.egress.with_allow_list(allow);
        self
    }

    /// Resolve repository hosts through `resolver`.
    pub fn resolver(mut self, resolver: Arc<dyn HostResolver>) -> Self {
        self.settings.egress = self.settings.egress.with_resolver(resolver);
        self
    }

    /// Run `program` as Git.
    pub fn git_program(mut self, program: &Path) -> Self {
        self.settings.git_program = program.to_path_buf();
        self.settings.egress = self.settings.egress.with_fresh_pinning_check();
        self
    }

    /// Maintain every mirror after every round (a day in production).
    pub fn maintained_every_round(mut self) -> Self {
        self.maintenance = Some(Duration::ZERO);
        self
    }

    /// The fetcher.
    pub fn build(self) -> Arc<RepositoryFetcher> {
        let mut mirrors = DaemonMirrors::new(&self.root, MirrorFilter::None);
        if let Some(interval) = self.maintenance {
            mirrors = mirrors.with_maintenance_interval(interval);
        }
        Arc::new(RepositoryFetcher::new(
            self.db,
            Arc::new(mirrors),
            self.settings,
        ))
    }
}

/// A repository set of fixed enrolled repositories: the stand-in for the
/// server's own set source (`ServerRepositorySet`, which plans enrolled
/// workspaces through their materializers) in a test that runs the
/// fetcher's scheduler over repositories it declares itself.
pub struct EnrolledSource(pub Vec<ah_repository_fetcher::EnrolledRepository>);

#[async_trait::async_trait]
impl ah_repository_fetcher::RepositorySetSource for EnrolledSource {
    async fn inputs(&self) -> anyhow::Result<ah_repository_fetcher::SetInputs> {
        Ok(ah_repository_fetcher::SetInputs {
            enrolled: self.0.clone(),
            ..ah_repository_fetcher::SetInputs::default()
        })
    }

    async fn expand(
        &self,
        _org_id: &str,
        _path: &Path,
    ) -> anyhow::Result<Vec<ah_repository_fetcher::CheckoutCandidate>> {
        Ok(Vec::new())
    }
}

/// Run `fetcher`'s scheduler over `repositories` (each an enrolled
/// workspace's repository) with a pass every `pass`, as a server's fetcher
/// runs beside its feed; each remote is due again a second after a round
/// (the interval [`FeedFetcher::new`] gives). The task runs until aborted.
pub fn schedule(
    fetcher: &Arc<RepositoryFetcher>,
    repositories: &[ah_rest_server::workspace_feed::TrackedRepository],
    pass: Duration,
) -> tokio::task::JoinHandle<()> {
    let enrolled = repositories
        .iter()
        .map(|repository| ah_repository_fetcher::EnrolledRepository {
            org_id: repository.org_id.clone(),
            workspace_id: repository.workspace_uid.clone(),
            url: repository.url.clone(),
            credential: None,
        })
        .collect();
    let config = ah_repository_fetcher::FetcherConfig {
        interval: Duration::from_secs(1),
        pass_interval: pass,
        set_refresh: pass,
        ..ah_repository_fetcher::FetcherConfig::server()
    };
    ah_repository_fetcher::FetcherService::new(
        Arc::clone(fetcher),
        Arc::new(EnrolledSource(enrolled)),
        config,
    )
    .expect("the fetcher's scheduler")
    .spawn()
}
