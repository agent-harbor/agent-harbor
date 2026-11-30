// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Which repositories** the fetcher fetches
//! (`specs/Repository-State-Fetcher.md` § "Which repositories").
//!
//! The set is recomputed by the scheduler ([`crate::FetcherService`]) from
//! four sources, then deduplicated by remote within an organization:
//!
//! 1. **Enrolled workspaces**: every repository of each enrolled workspace's
//!    closure ([`EnrolledRepository`]), all branches. Planning a closure runs
//!    the workspace's project materializer, which the REST server owns, so
//!    the server supplies these through [`RepositorySetSource`].
//! 2. **Known checkouts** (daemon only): the catalog's repositories and the
//!    workspaces of tasks and sessions, expanded to the workspace's member
//!    repositories by the workspace detection rules
//!    ([`CheckoutCandidate`], also supplied by the server, which owns the
//!    detection). A checkout that no longer exists is dropped and its
//!    mappings forgotten; its mirror stays until `mirror-retention`.
//! 3. **For each checkout, the remotes that matter**
//!    ([`crate::remote::remotes_that_matter`]): the identity remote and the
//!    branches' upstream and push remotes.
//! 4. **Consumer interest**: every live interest (the store).
//!
//! `exclude` ([`Exclusions`]) then removes remotes by canonical form or local
//! path, and checkouts by path. A remote named only by a repository's own
//! committed configuration is never added.
//!
//! **Tiers.** A remote is **active** when a checkout of it was used (a
//! session ran in it, a task was updated, the catalog recorded an access)
//! within `active-window`, when it is an enrolled workspace's repository, or
//! when a consumer registered interest; otherwise it is **dormant**.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_local_db::{RemoteTier, RepositoryFetcherStore};
use async_trait::async_trait;
use tracing::debug;

use crate::fetcher::{RemoteSpec, RepositoryFetcher};
use crate::remote::{
    RemoteKey, is_local_url, read_checkout_remote, remote_key, remotes_that_matter,
};

/// A checkout the daemon knows (§ "Which repositories", item 2), already
/// expanded to one member repository of its workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutCandidate {
    /// The owning organization.
    pub org_id: String,
    /// The member repository's working directory.
    pub path: PathBuf,
    /// The workspace root it belongs to, when detected.
    pub workspace_root: Option<PathBuf>,
    /// The enrolled workspace's id, when the workspace is enrolled.
    pub workspace_id: Option<String>,
    /// When the checkout (or its workspace) was last used, in Unix seconds.
    pub last_used_unix: Option<i64>,
}

/// One repository of an enrolled workspace's closure (§ "Which repositories",
/// item 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrolledRepository {
    /// The owning organization.
    pub org_id: String,
    /// The enrolled workspace.
    pub workspace_id: String,
    /// The repository's URL, as the materializer reports it.
    pub url: String,
    /// The credential reference the membership names for it, if any (never
    /// a secret): a multi-tenant fetcher fetches the remote with the secret
    /// the server's credential store keeps under it for the repository's own
    /// organization (`specs/Repository-State-Fetcher.md` § "Credentials",
    /// "Per-tenant credentials"; [`crate::credentials`]).
    pub credential: Option<String>,
}

/// What the set is computed from, apart from the fetcher's own store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetInputs {
    /// Known checkouts, expanded to member repositories.
    pub checkouts: Vec<CheckoutCandidate>,
    /// Paths a source recorded that no longer exist, as `(org, path)`: their
    /// checkout mappings are forgotten.
    pub vanished: Vec<(String, PathBuf)>,
    /// Enrolled workspaces' repositories.
    pub enrolled: Vec<EnrolledRepository>,
}

/// Where the repository set comes from: the REST server implements it over
/// its catalog, its records of tasks and sessions, the workspace detection
/// rules and the project materializers.
#[async_trait]
pub trait RepositorySetSource: Send + Sync {
    /// The checkouts and enrolled repositories now.
    async fn inputs(&self) -> anyhow::Result<SetInputs>;

    /// The member repositories of the workspace `path` belongs to (or of
    /// `path` itself), for a nudge of `path`'s remotes (§ "Nudges").
    async fn expand(&self, org_id: &str, path: &Path) -> anyhow::Result<Vec<CheckoutCandidate>>;
}

/// A remote in the set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetMember {
    /// The owning organization.
    pub org_id: String,
    /// The remote.
    pub remote_id: String,
    /// Its tier.
    pub tier: RemoteTier,
    /// The host its rounds count against (`max-per-host`), `None` for a local
    /// path.
    pub host: Option<String>,
    /// Whether any of its URLs reaches it over the network (an offline
    /// machine stops these; local-path remotes keep being fetched).
    pub network: bool,
}

impl SetMember {
    /// The member for a registered spec, at `tier`.
    pub(crate) fn of(spec: &RemoteSpec, tier: RemoteTier) -> Self {
        Self {
            org_id: spec.org_id.clone(),
            remote_id: spec.remote_id.clone(),
            tier,
            host: spec.key.host().map(str::to_string),
            network: spec.fetch_urls.iter().any(|url| !is_local_url(url)),
        }
    }

    /// Raise the tier to `tier` when it is active.
    fn promote(&mut self, tier: RemoteTier) {
        if tier == RemoteTier::Active {
            self.tier = RemoteTier::Active;
        }
    }
}

/// The repository set: every remote by `(org, remote)`.
pub type RepositorySet = BTreeMap<(String, String), SetMember>;

/// The `exclude` globs (§ "Which repositories"; `specs/Configuration.md`
/// `repository-fetcher.exclude`). A pattern is matched against a remote's
/// canonical form (`github.com/org/*`), a local-path remote's path, and a
/// checkout's path (`~/scratch/**`); a leading `~/` is the user's home. `*`,
/// `?` and `[…]` never match a `/`; `**` as a whole path component matches
/// any number of components (<https://docs.rs/glob/0.3/glob/struct.Pattern.html>).
#[derive(Debug, Clone, Default)]
pub struct Exclusions {
    patterns: Vec<glob::Pattern>,
}

/// How exclusion globs match.
const EXCLUDE_MATCH: glob::MatchOptions = glob::MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: false,
};

impl Exclusions {
    /// Compile `patterns`, expanding a leading `~/` to `home`. A malformed
    /// pattern is an error naming it.
    pub fn new(patterns: &[String], home: Option<&Path>) -> anyhow::Result<Self> {
        let patterns = patterns
            .iter()
            .map(|pattern| {
                let expanded = match (pattern.strip_prefix("~/"), home) {
                    (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
                    (Some(_), None) => {
                        anyhow::bail!("exclude pattern {pattern:?} needs a home directory")
                    }
                    (None, _) => pattern.clone(),
                };
                glob::Pattern::new(&expanded)
                    .map_err(|error| anyhow::anyhow!("exclude pattern {pattern:?}: {error}"))
            })
            .collect::<anyhow::Result<_>>()?;
        Ok(Self { patterns })
    }

    fn matches(&self, text: &str) -> bool {
        self.patterns.iter().any(|pattern| pattern.matches_with(text, EXCLUDE_MATCH))
    }

    /// Whether the remote is excluded.
    pub fn excludes_remote(&self, key: &RemoteKey) -> bool {
        match key {
            RemoteKey::Canonical(canonical) => self.matches(canonical),
            RemoteKey::LocalPath(path) => self.matches(&path.to_string_lossy()),
        }
    }

    /// Whether the checkout at `path` is excluded (it contributes no remote).
    pub fn excludes_path(&self, path: &Path) -> bool {
        self.matches(&path.to_string_lossy())
    }
}

/// Whether a checkout last used at `last_used_unix` is active now.
fn recently_used(last_used_unix: Option<i64>, active_window: Duration, now_unix: i64) -> bool {
    let window = i64::try_from(active_window.as_secs()).unwrap_or(i64::MAX);
    last_used_unix.is_some_and(|used| now_unix.saturating_sub(used) <= window)
}

/// Seconds since the Unix epoch, now.
pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

impl RepositoryFetcher {
    /// Register every remote that matters of the checkout `candidate`
    /// (§ "Which repositories", item 3) that `exclusions` admits, and answer
    /// their specs. A checkout that cannot be read contributes nothing.
    pub async fn register_checkout_remotes(
        &self,
        candidate: &CheckoutCandidate,
        exclusions: &Exclusions,
    ) -> Vec<RemoteSpec> {
        if exclusions.excludes_path(&candidate.path) {
            return Vec::new();
        }
        let runner = match self.base_runner() {
            Ok(runner) => runner.with_timeout(self.settings.probe_timeout),
            Err(error) => {
                debug!(checkout = %candidate.path.display(), "repository fetcher: cannot read the checkout: {error:#}");
                return Vec::new();
            }
        };
        let path = candidate.path.clone();
        // Read every remote that matters first, so an excluded remote is
        // never registered (it gets no model row).
        let read = tokio::task::spawn_blocking(move || {
            remotes_that_matter(&runner, &path).map(|names| {
                names
                    .into_iter()
                    .map(|name| {
                        let read = read_checkout_remote(&runner, &path, &name);
                        (name, read)
                    })
                    .collect::<Vec<_>>()
            })
        })
        .await;
        let reads = match read {
            Ok(Ok(reads)) => reads,
            Ok(Err(error)) => {
                debug!(checkout = %candidate.path.display(), "repository fetcher: cannot read the checkout's remotes: {error:#}");
                return Vec::new();
            }
            Err(error) => {
                debug!("repository fetcher: git worker failed: {error}");
                return Vec::new();
            }
        };
        let mut specs = Vec::new();
        for (name, read) in reads {
            let registered = match read {
                Ok(read) if exclusions.excludes_remote(&read.key) => continue,
                Ok(read) => {
                    self.register_checkout_read(
                        &candidate.org_id,
                        read,
                        candidate.workspace_root.as_deref(),
                        candidate.workspace_id.as_deref(),
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            match registered {
                Ok(spec) => specs.push(spec),
                Err(error) => debug!(
                    checkout = %candidate.path.display(),
                    remote = %name,
                    "repository fetcher: remote not registered: {error:#}"
                ),
            }
        }
        specs
    }

    /// Register a remote known by URL alone (an enrolled workspace's
    /// repository), unless `exclusions` excludes it. A local path is taken as
    /// is; a URL naming a remote helper or nothing Git can fetch is refused.
    pub async fn register_remote_url(
        &self,
        org_id: &str,
        url: &str,
        exclusions: &Exclusions,
    ) -> anyhow::Result<Option<RemoteSpec>> {
        self.register_remote_url_with_credential(org_id, url, None, exclusions).await
    }

    /// [`Self::register_remote_url`], with the credential reference the
    /// repository's membership names ([`EnrolledRepository::credential`]).
    pub async fn register_remote_url_with_credential(
        &self,
        org_id: &str,
        url: &str,
        credential: Option<&str>,
        exclusions: &Exclusions,
    ) -> anyhow::Result<Option<RemoteSpec>> {
        let (key, fetch_url) = remote_key(url, url, Path::new("/"))?;
        if exclusions.excludes_remote(&key) {
            return Ok(None);
        }
        self.register_url_with_credential(org_id, key, &fetch_url, credential)
            .await
            .map(Some)
    }

    /// Compute the repository set from `inputs` and the store's live
    /// interests (module documentation), registering every remote in it,
    /// forgetting the mappings of vanished checkouts and moving each remote
    /// to its tier in the store.
    pub async fn compute_set(
        &self,
        inputs: &SetInputs,
        exclusions: &Exclusions,
        active_window: Duration,
    ) -> anyhow::Result<RepositorySet> {
        let store = RepositoryFetcherStore::new(self.db.pool());
        let now = unix_now();
        let mut set = RepositorySet::new();
        let mut admit = |spec: &RemoteSpec, tier: RemoteTier| {
            set.entry((spec.org_id.clone(), spec.remote_id.clone()))
                .and_modify(|member| member.promote(tier))
                .or_insert_with(|| SetMember::of(spec, tier));
        };
        for (org_id, path) in &inputs.vanished {
            store.forget_checkout(org_id, &path.to_string_lossy()).await?;
        }
        for candidate in &inputs.checkouts {
            let tier = if recently_used(candidate.last_used_unix, active_window, now) {
                RemoteTier::Active
            } else {
                RemoteTier::Dormant
            };
            for spec in self.register_checkout_remotes(candidate, exclusions).await {
                admit(&spec, tier);
            }
        }
        for repository in &inputs.enrolled {
            match self
                .register_remote_url_with_credential(
                    &repository.org_id,
                    &repository.url,
                    repository.credential.as_deref(),
                    exclusions,
                )
                .await
            {
                Ok(Some(spec)) => admit(&spec, RemoteTier::Active),
                Ok(None) => {}
                Err(error) => debug!(
                    workspace = %repository.workspace_id,
                    "repository fetcher: an enrolled repository is not fetched: {error:#}"
                ),
            }
        }
        for interest in store.live_interests().await? {
            if let Some(spec) = self.spec_or_stored(&interest.org_id, &interest.remote_id).await? {
                if !exclusions.excludes_remote(&spec.key) {
                    admit(&spec, RemoteTier::Active);
                }
            }
        }
        for member in set.values() {
            store.set_tier(&member.org_id, &member.remote_id, member.tier).await?;
        }
        Ok(set)
    }

    /// The spec of a remote this fetcher knows, or, for one registered by an
    /// earlier run (a consumer's interest outlives the process), one rebuilt
    /// from the store: its identity and its stored URLs (user info removed,
    /// so a URL's password is not among them until a checkout registers it
    /// again).
    pub(crate) async fn spec_or_stored(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> anyhow::Result<Option<RemoteSpec>> {
        if let Some(spec) = self.spec(org_id, remote_id) {
            return Ok(Some(spec));
        }
        let Some(record) =
            RepositoryFetcherStore::new(self.db.pool()).remote(org_id, remote_id).await?
        else {
            return Ok(None);
        };
        let mut spec = None;
        for url in &record.fetch_urls {
            let Ok((derived, fetch_url)) = remote_key(url, url, Path::new("/")) else {
                continue;
            };
            // The stored canonical form is the identity (a network URL a
            // rewrite pointed at a local copy keeps it); a local path's is
            // its path.
            let key = match &record.canonical_remote {
                Some(canonical) => RemoteKey::Canonical(canonical.clone()),
                None => derived,
            };
            if key.remote_id() != remote_id {
                continue;
            }
            spec = Some(self.register_url(org_id, key, &fetch_url).await?);
        }
        Ok(spec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusions_match_canonical_forms_and_paths() {
        let exclusions = Exclusions::new(
            &[
                "github.com/some-org/*".to_string(),
                "~/scratch/**".to_string(),
                "/srv/mirrors/*.git".to_string(),
            ],
            Some(Path::new("/home/u")),
        )
        .expect("valid");
        assert!(exclusions.excludes_remote(&RemoteKey::Canonical("github.com/some-org/x".into())));
        assert!(
            !exclusions.excludes_remote(&RemoteKey::Canonical("github.com/some-org/x/y".into())),
            "* does not cross a /"
        );
        assert!(!exclusions.excludes_remote(&RemoteKey::Canonical("github.com/other/x".into())));
        assert!(exclusions.excludes_path(Path::new("/home/u/scratch/a/b")));
        assert!(!exclusions.excludes_path(Path::new("/home/u/code/a")));
        assert!(exclusions.excludes_remote(&RemoteKey::LocalPath("/srv/mirrors/w.git".into())));
        assert!(Exclusions::new(&["[".to_string()], None).is_err());
        assert!(Exclusions::new(&["~/x".to_string()], None).is_err());
    }

    #[test]
    fn a_checkout_is_active_within_the_window() {
        let window = Duration::from_secs(100);
        assert!(recently_used(Some(950), window, 1000));
        assert!(!recently_used(Some(800), window, 1000));
        assert!(!recently_used(None, window, 1000));
    }
}
