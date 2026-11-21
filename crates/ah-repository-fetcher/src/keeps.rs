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
//! round), `keep` copies it from a checkout that has it: it fetches, from the
//! checkout, a ref of the checkout that reaches the commit — read-only for the
//! checkout, whose `upload-pack` writes nothing — into a staging ref of the
//! mirror, pins the commit and deletes the staging ref. Every write holds the
//! mirror's lock. `release` drops a key's commits; a commit no key holds any
//! more is unpinned and leaves the mirror at its next maintenance (a commit
//! copied from a checkout; in a blob-less mirror Git's repack keeps every
//! object fetched from the promisor remote whatever reaches it).

use std::path::Path;
use std::time::Duration;

use ah_local_db::{InterestRecord, RepositoryFetcherStore};

use crate::fetcher::{RepositoryFetcher, secs};
use crate::git::GitRunner;
use crate::mirror::{LockOutcome, Mirror, MirrorLocation, transport_settings};

/// What [`RepositoryFetcher::keep`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepOutcome {
    /// The mirror held the commit; it is now pinned.
    Pinned,
    /// The commit was copied from the checkout, then pinned.
    CopiedFromCheckout,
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

/// Pin `commit` in `mirror` under the lock, copying it from `source` when
/// the mirror lacks it.
#[allow(clippy::too_many_arguments)]
fn pin(
    location: &dyn MirrorLocation,
    local: &GitRunner,
    fetch: &GitRunner,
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
    let peeled = format!("{commit}^{{commit}}");
    let mirror_dir = Some(mirror.path.as_path());
    let mut outcome = KeepOutcome::Pinned;
    if !local.ok(mirror_dir, &["cat-file", "-e", &peeled]) {
        let Some(source) = source else {
            anyhow::bail!("the mirror lacks {commit} and no checkout was named to copy it from");
        };
        let source = std::fs::canonicalize(source)
            .map_err(|error| anyhow::anyhow!("cannot resolve {}: {error}", source.display()))?;
        let reference = reaching_ref(local, &source, commit)?;
        let staging = format!("{}/staging/{consumer}/{commit}", mirror.namespace);
        let source_arg = source.to_string_lossy().into_owned();
        // https://git-scm.com/docs/git-fetch: no tags, no FETCH_HEAD, no
        // automatic gc; `--refmap=` keeps the mirror's configured refspec out.
        fetch.text(
            mirror_dir,
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-gc",
                "--no-recurse-submodules",
                "--refmap=",
                "--",
                &source_arg,
                &format!("+{reference}:{staging}"),
            ],
        )?;
        let copied = local.ok(mirror_dir, &["cat-file", "-e", &peeled]);
        // The staging ref only carried the objects in; the pin below holds
        // the commit.
        if copied {
            local.text(
                mirror_dir,
                &["update-ref", &keep_ref(mirror, consumer, commit), commit],
            )?;
        }
        local.text(mirror_dir, &["update-ref", "-d", &staging])?;
        if !copied {
            anyhow::bail!(
                "{commit} did not reach the mirror from {}",
                source.display()
            );
        }
        outcome = KeepOutcome::CopiedFromCheckout;
    } else {
        local.text(
            mirror_dir,
            &["update-ref", &keep_ref(mirror, consumer, commit), commit],
        )?;
    }
    Ok(outcome)
}

impl RepositoryFetcher {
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
        let mirror = self.location.mirror_for(org_id, remote_id)?;
        let local = self
            .base_runner()
            .with_timeout(self.settings.probe_timeout)
            .with_env("GIT_NO_LAZY_FETCH", "1");
        let fetch = local.clone().with_timeout(self.settings.fetch_timeout);
        let location = self.location.clone();
        let lock_wait = self.settings.probe_timeout;
        let checkouts = self.spec(org_id, remote_id).map(|spec| spec.checkouts).unwrap_or_default();
        let (consumer_owned, commit_owned) = (consumer.to_string(), commit.to_string());
        let source = source_checkout.map(Path::to_path_buf);
        let outcome = tokio::task::spawn_blocking(move || {
            pin(
                &*location,
                &local,
                &fetch,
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
        let unheld = RepositoryFetcherStore::new(self.db.pool())
            .release_keep(org_id, remote_id, consumer, key)
            .await?;
        if unheld.is_empty() {
            return Ok(unheld);
        }
        let mirror = self.location.mirror_for(org_id, remote_id)?;
        if !mirror.path.join("HEAD").is_file() {
            return Ok(unheld);
        }
        let local = self.base_runner().with_timeout(self.settings.probe_timeout);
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
