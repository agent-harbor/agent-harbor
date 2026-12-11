// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Retained commits and consumer interest**
//! (`specs/Repository-State-Fetcher.md` § "Reading and subscribing",
//! "Which repositories" item 4).
//!
//! A round's fetch prunes `<N>/heads/*` as the remote deletes branches, and
//! the mirror's maintenance then lets Git drop what no ref reaches. A
//! consumer that needs a commit after its branch is gone (badges: a request's
//! head, deleted on merge; the feed: the tips it recorded) **keeps** it: the
//! fetcher pins it at `<N>/keep/<consumer>/<commit>`, a namespace no round
//! prunes, while any key of that consumer holds it. When the mirror lacks the
//! commit (a branch pushed only to a fork, a head deleted before the first
//! round), `keep` copies it from a checkout that has it. Every write holds the
//! mirror's lock. `release` drops a key's commits; a commit no key holds any
//! more is unpinned and leaves the mirror at its next maintenance (a commit
//! copied from a checkout; in a blob-less mirror Git's repack keeps every
//! object fetched from the promisor remote whatever reaches it).
//!
//! **The copy** (decided 2026-11-29 by the operator: as robust as possible,
//! working offline and spending no bandwidth where it can;
//! `issues/2026-11-24-a-keeps-copy-into-a-blob-less-mirror-fails-on-a-delta-against-a-blob-it-lacks.org`):
//!
//! 1. **From the checkout, whole** ([`copy_from`]). `git fetch-pack`
//!    without `--thin` asks the checkout for a ref of it that reaches the
//!    commit, read-only for the checkout (its `upload-pack` writes nothing).
//!    The pack is not thin, so no delta in it is based on an object the
//!    mirror lacks: a blob-less mirror lacks the old version of a changed
//!    file, and `git fetch`, which always asks for a thin pack, failed on it
//!    with "unresolved deltas left after unpacking". The pack is kept whole
//!    (`index-pack`, never `unpack-objects`), so a copy that fails leaves no
//!    object behind, and no ref is written until the commit is pinned.
//! 2. **From the upstream, only for what the checkout could not supply**
//!    ([`fetch_from_upstream`]). When the copy failed or left the closure
//!    incomplete (a blob-less checkout lacks blobs its own promisor remote
//!    promised; a shallow checkout lacks the commits before its boundary),
//!    a mirror whose promisor remote is `origin` fetches the commit from it,
//!    under the lock already held, blob-less when the mirror is, with the
//!    filter declared on the command line so that nothing is recorded in a
//!    pool's configuration. A multi-tenant fetcher (`NetworkOnly`) never
//!    does: its mirrors are full and its fetches vetted.
//! 3. **Always verified** ([`holds_closure`]). A commit counts as held only
//!    when its whole closure is in the mirror (a blob-less mirror may lack
//!    only what its promisor remote promised), before the copy as after it.
//!    A commit object alone is not enough: a keep before this design copied
//!    with a thin pack that `unpack-objects` wrote as it went, so a failed
//!    copy left the commit loose without its contents, and that commit is
//!    copied again rather than pinned.
//!
//! **One at a time per remote.** `keep`, `release` and a round's re-pinning
//! hold the remote's keep guard ([`RepositoryFetcher::keep_guard`]) across
//! their store and mirror steps together. Without it a `keep` of a commit
//! under one key and a `release` of the same commit under another could
//! interleave as: the release finds no other key holding the commit and
//! drops its row, the keep pins the commit, the keep records its row, the
//! release deletes the pin — leaving a kept commit with no ref behind it,
//! which the next maintenance may drop.
//!
//! **Re-pinning.** A remote whose mirror changed location (a Reprobuild pool
//! adopted, or given up for a daemon-owned mirror) has its kept commits'
//! pins in the old mirror only. After each successful round the fetcher
//! pins, in the mirror it used, every kept commit that has no pin there,
//! copying the commit from the remote's other mirror
//! ([`MirrorLocation::keep_sources`]) when the mirror does not hold it, the
//! same way a keep copies from a checkout, the upstream included
//! ([`RepositoryFetcher::repin_kept_commits`]).
//!
//! In a Reprobuild pool every write holds the pool's lock and runs limited
//! and ended as [`crate::reprobuild::in_pool`] says. Every process runs with
//! `GIT_NO_LAZY_FETCH=1`: a lazy fetch would record a filter in a pool
//! (rule 7), and a source checkout may itself borrow from the pool, where a
//! lazy fetch would wait on the lock the keep holds. The source's
//! `upload-pack` sets the variable to 1 itself unless it is explicitly 0
//! (<https://git-scm.com/docs/git-upload-pack#_environment>), which no
//! process here sets it to.

use std::path::Path;
use std::time::Duration;

use ah_local_db::{InterestRecord, RepositoryFetcherStore};

use crate::fetcher::{RepositoryFetcher, effective_ssh_command, naming_without_password, secs};
use crate::git::{GitRunner, RepositoryUrlPolicy};
use crate::mirror::{LockOutcome, Mirror, MirrorLocation, UNSET_ORIGIN_URL, transport_settings};
use crate::remote::without_password;
use crate::reprobuild::{POOL_LAZY_FETCH_CONFIG, for_mirror, pool_is_blob_less};

/// What [`RepositoryFetcher::keep`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepOutcome {
    /// The mirror held the commit; it is now pinned.
    Pinned,
    /// The commit was copied from the checkout, then pinned.
    CopiedFromCheckout,
    /// The checkout could not supply the commit's whole contents; what it
    /// lacked was fetched from the remote's upstream, then the commit was
    /// pinned.
    CompletedFromUpstream,
}

/// Whether `consumer` can name a ref component: 1 to 64 lowercase ASCII
/// letters, digits, `-` and `_`, starting with a letter or digit.
fn valid_consumer(consumer: &str) -> bool {
    !consumer.is_empty()
        && consumer.len() <= 64
        && consumer
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && consumer
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Whether `commit` is a full lowercase object id (SHA-1 or SHA-256).
fn valid_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64)
        && commit.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The ref a kept commit is pinned at.
fn keep_ref(mirror: &Mirror, consumer: &str, commit: &str) -> String {
    format!("{}/keep/{consumer}/{commit}", mirror.namespace)
}

/// The ref of `checkout` that reaches `commit`: the first of its refs that
/// contains it, else `HEAD` when that does; read-only.
fn reaching_ref(git: &GitRunner, checkout: &Path, commit: &str) -> anyhow::Result<String> {
    let refs = git.text(
        Some(checkout),
        &["for-each-ref", "--format=%(refname)", "--contains", commit],
    )?;
    if let Some(reference) = refs.lines().map(str::trim).find(|line| !line.is_empty()) {
        return Ok(reference.to_string());
    }
    if git.ok(
        Some(checkout),
        &["merge-base", "--is-ancestor", commit, "HEAD"],
    ) {
        return Ok("HEAD".to_string());
    }
    anyhow::bail!("no ref of {} reaches {commit}", checkout.display())
}

/// Whether `mirror` holds `commit` with its whole closure (module
/// documentation, "The copy", 3): the commit object, and every object it
/// reaches that no ref of the fetcher's `<N>/heads/` reaches, with no lazy
/// fetch (`git` carries `GIT_NO_LAZY_FETCH=1`). `--missing=allow-promisor`
/// lets a blob-less mirror lack an object its promisor remote promised (one
/// a promisor pack refers to) and nothing else
/// (<https://git-scm.com/docs/git-rev-list#Documentation/git-rev-list.txt---missingltmissing-actiongt>).
/// The commit object is checked on its own because `rev-list` passes over a
/// missing commit named on its command line under that option (measured on
/// Git 2.54.0). The branches' closures are complete, as Git's own
/// connectivity check after a fetch takes every ref's to be; other refs,
/// the pins among them, are not trusted, since a keep before this check
/// could pin an incomplete commit.
fn holds_closure(git: &GitRunner, mirror: &Mirror, commit: &str) -> bool {
    let dir = Some(mirror.path.as_path());
    git.ok(dir, &["cat-file", "-e", &format!("{commit}^{{commit}}")])
        && git.ok(
            dir,
            &[
                "rev-list",
                "--quiet",
                "--objects",
                "--missing=allow-promisor",
                commit,
                "--not",
                &format!("--glob={}/heads/*", mirror.namespace),
            ],
        )
}

/// Copy, from the repository at `source`, its ref `reference` with every
/// object it reaches that the mirror lacks (module documentation, "The
/// copy", 1). `git fetch-pack` without `--thin` gets a pack whose deltas are
/// all based on objects inside it
/// (<https://git-scm.com/docs/git-fetch-pack#Documentation/git-fetch-pack.txt---thin>);
/// `--keep` stores it as a pack through `index-pack`, which writes nothing
/// until the whole pack is in, and `fetch.unpackLimit=0` keeps `fetch-pack`
/// from also marking that pack with a `.keep` file nobody would remove
/// (measured on Git 2.54.0), which would lock it against every later
/// repack. `fetch-pack` updates no ref, writes no `FETCH_HEAD` and starts no
/// maintenance.
fn copy_from(
    fetch: &GitRunner,
    mirror: &Mirror,
    source: &Path,
    reference: &str,
) -> anyhow::Result<()> {
    let source_arg = source.to_string_lossy().into_owned();
    fetch.text(
        Some(&mirror.path),
        &[
            "-c",
            "fetch.unpackLimit=0",
            "fetch-pack",
            "--quiet",
            "--no-progress",
            "--keep",
            &source_arg,
            reference,
        ],
    )?;
    Ok(())
}

/// What a keep needs to fetch from the remote's upstream (module
/// documentation, "The copy", 2): the round's runner (the daemon's
/// environment, no prompt, the fetch timeout, `GIT_NO_LAZY_FETCH=1`) and the
/// remote's fetch URLs, whose passwords the mirror's configuration does not
/// hold. `None` on a multi-tenant fetcher.
#[derive(Debug, Clone)]
pub(crate) struct Upstream {
    runner: GitRunner,
    fetch_urls: Vec<String>,
}

/// Fetch `commit` from `mirror`'s promisor remote `origin` (module
/// documentation, "The copy", 2), with the transport a round uses: the
/// effective SSH command, the copied transport settings the mirror's
/// configuration includes, and the password of a URL passed to this process
/// alone. A blob-less mirror is fetched blob-less with
/// `-c remote.origin.partialclonefilter=blob:none` before `fetch`, as a
/// round of a blob-less pool is (§ "Reprobuild clone-cache mode", rule 2):
/// no blob is sent, so no delta is based on a blob the mirror lacks, the
/// commit's blobs stay promised, and Git records no filter. A full pool is
/// fetched unfiltered, as its rounds are. The fetch negotiates with the
/// mirror's refs, so it sends what the mirror lacks of the commit, writes no
/// ref (`--refmap=` and no destination) and no `FETCH_HEAD`.
fn fetch_from_upstream(
    upstream: &Upstream,
    local: &GitRunner,
    mirror: &Mirror,
    commit: &str,
) -> anyhow::Result<()> {
    let dir = Some(mirror.path.as_path());
    let promisor = local.text(dir, &["config", "--get", "extensions.partialClone"]);
    if promisor.as_deref().ok() != Some("origin") {
        anyhow::bail!("the mirror has no promisor remote to fetch the rest from");
    }
    let url = local.text(dir, &["config", "--get", "remote.origin.url"]).unwrap_or_default();
    if url.is_empty() || url == UNSET_ORIGIN_URL {
        anyhow::bail!("no round has fetched the mirror's upstream yet");
    }
    let mut runner = upstream
        .runner
        .clone()
        .with_ssh_command(&effective_ssh_command(local, &mirror.path));
    if let Some(full) = upstream
        .fetch_urls
        .iter()
        .find(|candidate| without_password(candidate).as_deref() == Some(url.as_str()))
    {
        runner = naming_without_password(runner, full).0;
    }
    let runner = for_mirror(runner, mirror);
    let mut args: Vec<&str> = Vec::new();
    if pool_is_blob_less(local, &mirror.path) {
        args.extend(["-c", POOL_LAZY_FETCH_CONFIG]);
    }
    args.extend([
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        "--no-auto-gc",
        "--no-auto-maintenance",
        "--no-recurse-submodules",
        "--refmap=",
        "origin",
        commit,
    ]);
    runner.text(dir, &args)?;
    Ok(())
}

/// Copy `commit` into `mirror` from the ref `reference` of `source`, then
/// fetch from the upstream what that copy left missing, verifying after
/// each step (module documentation, "The copy"). The caller holds the lock
/// and found that the mirror does not hold the commit.
fn copy_commit(
    local: &GitRunner,
    fetch: &GitRunner,
    upstream: Option<&Upstream>,
    mirror: &Mirror,
    commit: &str,
    source: &Path,
    reference: &str,
) -> anyhow::Result<KeepOutcome> {
    let copied = copy_from(fetch, mirror, source, reference);
    if holds_closure(fetch, mirror, commit) {
        return Ok(KeepOutcome::CopiedFromCheckout);
    }
    let copy_failure = match copied {
        Ok(()) => "the copy left its closure incomplete".to_string(),
        Err(error) => format!("{error:#}"),
    };
    let Some(upstream) = upstream else {
        anyhow::bail!(
            "{commit} did not reach the mirror whole from {}: {copy_failure}",
            source.display()
        );
    };
    let fetched = fetch_from_upstream(upstream, local, mirror, commit);
    if holds_closure(fetch, mirror, commit) {
        return Ok(KeepOutcome::CompletedFromUpstream);
    }
    let fetch_failure = match fetched {
        Ok(()) => "the fetch left its closure incomplete".to_string(),
        Err(error) => format!("{error:#}"),
    };
    anyhow::bail!(
        "{commit} did not reach the mirror whole from {} ({copy_failure}) nor from the \
         upstream ({fetch_failure})",
        source.display()
    )
}

/// Pin `commit` in `mirror` under the lock, copying it from `source` when
/// the mirror does not hold it whole.
#[allow(clippy::too_many_arguments)]
fn pin(
    location: &dyn MirrorLocation,
    local: &GitRunner,
    fetch: &GitRunner,
    upstream: Option<&Upstream>,
    mirror: &Mirror,
    lock_wait: Duration,
    consumer: &str,
    commit: &str,
    source: Option<&Path>,
    checkouts: &[std::path::PathBuf],
) -> anyhow::Result<KeepOutcome> {
    let _lock = match location.lock(mirror, lock_wait)? {
        LockOutcome::Acquired(lock) => lock,
        LockOutcome::Deferred(reason) => anyhow::bail!("the mirror is busy: {reason}"),
    };
    if !mirror.path.join("HEAD").is_file() {
        location.prepare(local, mirror, &transport_settings(local, checkouts))?;
    }
    let mut outcome = KeepOutcome::Pinned;
    if !holds_closure(fetch, mirror, commit) {
        let Some(source) = source else {
            anyhow::bail!(
                "the mirror lacks {commit} or part of what it reaches, and no checkout was \
                 named to copy it from"
            );
        };
        let source = std::fs::canonicalize(source)
            .map_err(|error| anyhow::anyhow!("cannot resolve {}: {error}", source.display()))?;
        let reference = reaching_ref(local, &source, commit)?;
        outcome = copy_commit(local, fetch, upstream, mirror, commit, &source, &reference)?;
    }
    local.text(
        Some(&mirror.path),
        &["update-ref", &keep_ref(mirror, consumer, commit), commit],
    )?;
    Ok(outcome)
}

/// The blocking half of [`RepositoryFetcher::repin_kept_commits`].
#[allow(clippy::too_many_arguments)]
fn repin(
    location: &dyn MirrorLocation,
    local: &GitRunner,
    fetch: &GitRunner,
    upstream: Option<&Upstream>,
    org_id: &str,
    remote_id: &str,
    mirror: &Mirror,
    lock_wait: Duration,
    kept: &[(String, String)],
) -> anyhow::Result<()> {
    let dir = Some(mirror.path.as_path());
    let pinned = local.text(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("{}/keep/", mirror.namespace),
        ],
    )?;
    let pinned: std::collections::BTreeSet<&str> = pinned.lines().map(str::trim).collect();
    let missing: Vec<&(String, String)> = kept
        .iter()
        .filter(|(consumer, commit)| !pinned.contains(keep_ref(mirror, consumer, commit).as_str()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let _lock = match location.lock(mirror, lock_wait)? {
        LockOutcome::Acquired(lock) => lock,
        LockOutcome::Deferred(_) => return Ok(()),
    };
    let sources = location.keep_sources(org_id, remote_id, mirror);
    for (consumer, commit) in missing {
        let mut held = holds_closure(fetch, mirror, commit);
        let mut copied_from_a_source = false;
        if !held {
            // From another mirror of the remote that pins it, whole.
            for source in &sources {
                let source_ref = keep_ref(source, consumer, commit);
                if !local.ok(
                    Some(&source.path),
                    &["rev-parse", "--verify", "--quiet", &source_ref],
                ) {
                    continue;
                }
                copied_from_a_source = true;
                if let Err(error) = copy_from(fetch, mirror, &source.path, &source_ref) {
                    tracing::debug!(
                        remote = %remote_id,
                        source = %source.path.display(),
                        "repository fetcher: copying a kept commit failed: {error:#}"
                    );
                }
                held = holds_closure(fetch, mirror, commit);
                if held {
                    break;
                }
            }
        }
        // Then from the upstream, for what the other mirrors could not
        // supply (a shallow or blob-less source).
        if !held && copied_from_a_source {
            if let Some(upstream) = upstream {
                if let Err(error) = fetch_from_upstream(upstream, local, mirror, commit) {
                    tracing::debug!(
                        remote = %remote_id,
                        "repository fetcher: completing a kept commit from the upstream failed: {error:#}"
                    );
                }
                held = holds_closure(fetch, mirror, commit);
            }
        }
        if held {
            local.text(
                dir,
                &["update-ref", &keep_ref(mirror, consumer, commit), commit],
            )?;
        } else {
            tracing::warn!(
                remote = %remote_id,
                commit = %commit,
                "repository fetcher: a kept commit is in no mirror of the remote; it stays unpinned"
            );
        }
    }
    Ok(())
}

impl RepositoryFetcher {
    /// What a keep or a re-pinning needs to fetch from the upstream ([`Upstream`]),
    /// given the remote's fetch URLs when this fetcher knows them; `None` on
    /// a multi-tenant fetcher, which never fetches outside its vetted rounds.
    fn upstream(&self, fetch_urls: Option<Vec<String>>) -> Option<Upstream> {
        if self.settings.url_policy != RepositoryUrlPolicy::AnyUrl {
            return None;
        }
        // A single-tenant runner (the daemon's own environment) is always
        // made; only a multi-tenant one, which never gets here, can fail.
        let runner = self.base_runner().ok()?;
        Some(Upstream {
            runner: runner
                .with_timeout(self.settings.fetch_timeout)
                .with_env("GIT_NO_LAZY_FETCH", "1"),
            fetch_urls: fetch_urls.unwrap_or_default(),
        })
    }

    /// Keep `commit` in a registered remote's mirror for `consumer` under
    /// `key` (module documentation), copying it from `source_checkout` when
    /// the mirror lacks it.
    pub async fn keep(
        &self,
        org_id: &str,
        remote_id: &str,
        consumer: &str,
        commit: &str,
        key: &str,
        source_checkout: Option<&Path>,
    ) -> anyhow::Result<KeepOutcome> {
        if !valid_consumer(consumer) {
            anyhow::bail!("{consumer:?} cannot name a consumer");
        }
        if !valid_commit(commit) {
            anyhow::bail!("{commit:?} is not a full commit id");
        }
        if key.is_empty() {
            anyhow::bail!("a keep needs a key");
        }
        let store = RepositoryFetcherStore::new(self.db.pool());
        if store.remote(org_id, remote_id).await?.is_none() {
            anyhow::bail!("remote {remote_id} is not registered");
        }
        let guard = self.keep_guard(org_id, remote_id);
        let _serialized = guard.lock().await;
        let mirror = self.current_mirror_async(org_id, remote_id).await?;
        let local = for_mirror(
            self.base_runner()?
                .with_timeout(self.settings.probe_timeout)
                .with_env("GIT_NO_LAZY_FETCH", "1"),
            &mirror,
        );
        let fetch = for_mirror(
            local.clone().with_timeout(self.settings.fetch_timeout),
            &mirror,
        );
        let location = self.location.clone();
        let lock_wait = self.settings.probe_timeout;
        let spec = self.spec(org_id, remote_id);
        let upstream = self.upstream(spec.as_ref().map(|spec| spec.fetch_urls.clone()));
        let checkouts = spec.map(|spec| spec.checkouts).unwrap_or_default();
        let (consumer_owned, commit_owned) = (consumer.to_string(), commit.to_string());
        let source = source_checkout.map(Path::to_path_buf);
        let outcome = tokio::task::spawn_blocking(move || {
            pin(
                &*location,
                &local,
                &fetch,
                upstream.as_ref(),
                &mirror,
                lock_wait,
                &consumer_owned,
                &commit_owned,
                source.as_deref(),
                &checkouts,
            )
        })
        .await
        .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))??;
        store.record_keep(org_id, remote_id, consumer, key, commit).await?;
        Ok(outcome)
    }

    /// Release every commit `consumer` keeps in a remote under `key`, and
    /// unpin those no key of `consumer` holds any more; answers them.
    pub async fn release(
        &self,
        org_id: &str,
        remote_id: &str,
        consumer: &str,
        key: &str,
    ) -> anyhow::Result<Vec<String>> {
        if !valid_consumer(consumer) {
            anyhow::bail!("{consumer:?} cannot name a consumer");
        }
        let guard = self.keep_guard(org_id, remote_id);
        let _serialized = guard.lock().await;
        let unheld = RepositoryFetcherStore::new(self.db.pool())
            .release_keep(org_id, remote_id, consumer, key)
            .await?;
        if unheld.is_empty() {
            return Ok(unheld);
        }
        let mirror = self.current_mirror_async(org_id, remote_id).await?;
        if !mirror.path.join("HEAD").is_file() {
            return Ok(unheld);
        }
        let local = for_mirror(
            self.base_runner()?
                .with_timeout(self.settings.probe_timeout)
                .with_env("GIT_NO_LAZY_FETCH", "1"),
            &mirror,
        );
        let location = self.location.clone();
        let lock_wait = self.settings.probe_timeout;
        let (consumer, commits) = (consumer.to_string(), unheld.clone());
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let _lock = match location.lock(&mirror, lock_wait)? {
                LockOutcome::Acquired(lock) => lock,
                LockOutcome::Deferred(reason) => anyhow::bail!("the mirror is busy: {reason}"),
            };
            for commit in &commits {
                local.text(
                    Some(&mirror.path),
                    &["update-ref", "-d", &keep_ref(&mirror, &consumer, commit)],
                )?;
            }
            Ok(())
        })
        .await
        .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))??;
        Ok(unheld)
    }

    /// Pin, in `mirror` (the one a round just used), every commit the remote
    /// keeps that has no pin there (module documentation, "Re-pinning"),
    /// under the keep guard. A commit neither `mirror` nor any other mirror
    /// of the remote holds stays unpinned (and recorded) until one does; a
    /// mirror whose owner holds it is re-pinned at a later round.
    pub(crate) async fn repin_kept_commits(
        &self,
        org_id: &str,
        remote_id: &str,
        mirror: &Mirror,
    ) -> anyhow::Result<()> {
        let guard = self.keep_guard(org_id, remote_id);
        let _serialized = guard.lock().await;
        let mut kept: Vec<(String, String)> = RepositoryFetcherStore::new(self.db.pool())
            .keeps(org_id, remote_id)
            .await?
            .into_iter()
            .map(|keep| (keep.consumer, keep.commit_id))
            .collect();
        kept.sort();
        kept.dedup();
        if kept.is_empty() {
            return Ok(());
        }
        let local = for_mirror(
            self.base_runner()?
                .with_timeout(self.settings.probe_timeout)
                .with_env("GIT_NO_LAZY_FETCH", "1"),
            mirror,
        );
        let fetch = for_mirror(
            local.clone().with_timeout(self.settings.fetch_timeout),
            mirror,
        );
        let upstream = self.upstream(self.spec(org_id, remote_id).map(|spec| spec.fetch_urls));
        let location = self.location.clone();
        let lock_wait = self.settings.probe_timeout;
        let (org, remote, mirror) = (org_id.to_string(), remote_id.to_string(), mirror.clone());
        tokio::task::spawn_blocking(move || {
            repin(
                &*location,
                &local,
                &fetch,
                upstream.as_ref(),
                &org,
                &remote,
                &mirror,
                lock_wait,
                &kept,
            )
        })
        .await
        .map_err(|error| anyhow::anyhow!("git worker failed: {error}"))?
    }

    /// Register (or renew) `consumer`'s interest `key` in a registered
    /// remote, for `ttl`.
    pub async fn register_interest(
        &self,
        org_id: &str,
        remote_id: &str,
        consumer: &str,
        key: &str,
        ttl: Duration,
    ) -> anyhow::Result<InterestRecord> {
        if !valid_consumer(consumer) {
            anyhow::bail!("{consumer:?} cannot name a consumer");
        }
        if key.is_empty() {
            anyhow::bail!("an interest needs a key");
        }
        Ok(RepositoryFetcherStore::new(self.db.pool())
            .register_interest(org_id, remote_id, consumer, key, secs(ttl))
            .await?)
    }

    /// The live (unexpired) interests `consumer` holds in `org_id`'s remotes,
    /// for a capability layer that bounds a consumer's interests (the
    /// fetcher itself has no per-consumer cap; `repositories.read` counts
    /// a plugin's, `specs/Repository-State-Fetcher.md` § "Promotion monitor").
    pub async fn live_interests_of(
        &self,
        org_id: &str,
        consumer: &str,
    ) -> anyhow::Result<Vec<InterestRecord>> {
        let mut interests = self.live_interests_in(org_id).await?;
        interests.retain(|interest| interest.consumer == consumer);
        Ok(interests)
    }

    /// Every live (unexpired) interest any consumer holds in `org_id`'s
    /// remotes: whom to tell when one of them changes (`repositories.read`
    /// sends its change notices to the plugins holding one,
    /// `specs/Repository-State-Fetcher.md` § "Promotion monitor, part two").
    pub async fn live_interests_in(&self, org_id: &str) -> anyhow::Result<Vec<InterestRecord>> {
        Ok(RepositoryFetcherStore::new(self.db.pool())
            .live_interests()
            .await?
            .into_iter()
            .filter(|interest| interest.org_id == org_id)
            .collect())
    }

    /// Withdraw `consumer`'s interest `key` in a remote.
    pub async fn release_interest(
        &self,
        org_id: &str,
        remote_id: &str,
        consumer: &str,
        key: &str,
    ) -> anyhow::Result<bool> {
        Ok(RepositoryFetcherStore::new(self.db.pool())
            .release_interest(org_id, remote_id, consumer, key)
            .await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumers_and_commits_are_validated() {
        assert!(valid_consumer("badges") && valid_consumer("workspace-feed_1"));
        for bad in ["", "-x", "Badges", "a/b", "a..b", &"x".repeat(65)] {
            assert!(!valid_consumer(bad), "{bad}");
        }
        assert!(valid_commit(&"a".repeat(40)) && valid_commit(&"0".repeat(64)));
        assert!(!valid_commit("HEAD") && !valid_commit(&"A".repeat(40)));
    }
}
