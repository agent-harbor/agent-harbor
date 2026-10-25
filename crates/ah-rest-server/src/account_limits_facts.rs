// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keeps `account_credential_facts` current from local metadata
//! (`specs/Account-Limits-Dashboard.md` § `account_credential_facts`;
//! milestone AL6 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! The daemon's server holds the credential registry
//! ([`crate::config::ServerConfig::credential_registry`]) and knows its device
//! ([`crate::config::ServerConfig::account_limits_device_id`]). With both set,
//! [`spawn_credential_facts_deriver`] derives every registry account's facts
//! with `ah_credentials::account_limits::derive_registry_credential_facts`
//! and stores those that changed through the notifying store, so the
//! dashboard's SSE stream sends `credentials_updated` at once.
//!
//! **When.** At start, and whenever the registry or the stored credentials
//! change: `accounts.toml`, and every file under `keys/` (credentials,
//! factor sidecars, executor-scoped objects). That covers a vault sync
//! materializing an account, `ah credentials verify` (which writes its
//! telemetry to `accounts.toml`), a refresh or re-login (which rewrites the
//! credential), and an enrollment, whichever process made the change. The
//! files' sizes and modification times are compared once a second; nothing
//! is read until they change. The facts are also recomputed every
//! [`PERIODIC_RECOMPUTE`], because the signed-in state and the refresh
//! urgency depend on the time as well as on the files.
//!
//! **What is stored.** A derived row replaces this device's stored row only
//! when a column other than its observation time and id differs
//! (`ah_credentials::account_limits::same_facts`), so an unchanged
//! recomputation writes nothing and the stream stays quiet. The store's merge
//! rule still applies: a stored row observed later is kept.
//!
//! **A collector's verdict.** When the refresh scheduler's collector was
//! told by the provider that the account is signed out or its credential is
//! invalid (milestone AL10), that verdict replaces the derived `signed_in`
//! until the account's credential files change or a collector succeeds
//! again, so the periodic recomputation does not undo it.
//!
//! **A reported plan.** A plan tier a provider API collector recorded
//! (milestone AL12b) is kept while the local metadata names none and the
//! credential's kind is unchanged (`keep_reported_plan`).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ah_credentials::CredentialsConfig;
use ah_credentials::account_limits::{derive_registry_credential_facts, same_facts};
use ah_local_db::{AccountLimitStore, Database};

/// How often the registry's and credentials' file metadata is compared.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// How often the facts are recomputed although no file changed.
pub const PERIODIC_RECOMPUTE: Duration = Duration::from_secs(5 * 60);

/// The deepest directory level under `keys/` that is fingerprinted:
/// `keys/{account}/executors/{executor}/{agent}.json` is four levels down.
const MAX_KEYS_DEPTH: usize = 5;

/// The most files under `keys/` that are fingerprinted each second. A
/// registry holds a few files per account (one credential per agent, the
/// factor sidecars and seeds, executor-scoped objects), so this covers
/// thousands of accounts while bounding the once-a-second walk. Changes past
/// the bound are picked up by the periodic recomputation.
const MAX_WATCHED_FILES: usize = 20_000;

/// What [`recompute_credential_facts`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecomputeReport {
    /// Accounts derived.
    pub derived: usize,
    /// Rows stored because they changed.
    pub stored: usize,
}

/// Derive the facts of every account of `registry` on `device_id` and store
/// those that differ from this device's stored row, in organization
/// `org_id`. Writes go through the notifying store of `database`.
pub async fn recompute_credential_facts(
    database: &Database,
    registry: &CredentialsConfig,
    device_id: &str,
    org_id: &str,
) -> anyhow::Result<RecomputeReport> {
    let now = chrono::Utc::now();
    let derived = derive_registry_credential_facts(registry, device_id, now)
        .await
        // Never the registry's own diagnostic: a TOML error can quote a line
        // of `accounts.toml`, which can hold a secret.
        .map_err(|_| anyhow::anyhow!("the credential account registry could not be loaded"))?;
    let store = AccountLimitStore::for_database(database);
    let stored_rows = store.credential_facts(org_id, None).await?;
    let collectors = store.collector_states(org_id).await?;
    let mut report = RecomputeReport {
        derived: derived.len(),
        stored: 0,
    };
    for mut facts in derived {
        if let Some(verdict) = collector_verdict(registry, &collectors, &facts.account_id) {
            facts.signed_in = verdict;
        }
        // What this recomputation would store over `stored`, this device's
        // row of the account: `None` when it would change nothing.
        let update = |stored: Option<&ah_account_limits::CredentialFacts>| {
            let mut update = facts.clone();
            keep_reported_plan(&mut update, stored);
            (!stored.is_some_and(|stored| same_facts(stored, &update))).then_some(update)
        };
        let stored = stored_rows.iter().find(|stored| {
            stored.account_id == facts.account_id && stored.device_id == facts.device_id
        });
        // The snapshot read above spares an unchanged account a write
        // transaction; a changed one is merged again on the locked row, so a
        // plan the refresh scheduler recorded since the snapshot is kept, not
        // blanked (milestone AL12b review).
        if update(stored).is_none() {
            continue;
        }
        if store
            .merge_credential_facts(
                org_id,
                &facts.account_id,
                &facts.device_id,
                now.timestamp_millis(),
                update,
            )
            .await?
        {
            report.stored += 1;
        }
    }
    Ok(report)
}

/// Keep the plan tier of `stored`, this device's stored row of the account,
/// when the local metadata names none and the credential is of the same kind
/// (milestone AL12b). A provider API collector records the plan its usage
/// answer names (ChatGPT's `plan_type`, the Code Assist tier), which the
/// stored credential of a Gemini login never states; without this, the next
/// recomputation would blank it until the following collection. A plan the
/// metadata does name (Claude's `subscriptionType`, a Codex id token's plan)
/// is taken as derived.
fn keep_reported_plan(
    derived: &mut ah_account_limits::CredentialFacts,
    stored: Option<&ah_account_limits::CredentialFacts>,
) {
    if derived.plan_tier.is_some() {
        return;
    }
    derived.plan_tier = stored
        .filter(|stored| {
            stored.account_id == derived.account_id
                && stored.device_id == derived.device_id
                && stored.credential_kind == derived.credential_kind
        })
        .and_then(|stored| stored.plan_tier.clone());
}

/// A refresh collector's verdict on `account_id`'s sign-in state (milestone
/// AL10): `signed_out` or `invalid` when a collector of the refresh scheduler
/// (`crate::account_limits::scheduler`) was told so by the provider at or
/// after the last change of the account's credential files, and no collector
/// succeeded after it. The provider's answer is better evidence than the
/// local metadata, so the periodic recomputation must not undo it; a
/// credential change (a re-login, a vault sync) makes the derived state
/// authoritative again at once.
fn collector_verdict(
    registry: &CredentialsConfig,
    collectors: &[ah_local_db::CollectorStateRow],
    account_id: &str,
) -> Option<ah_account_limits::SignedInState> {
    use ah_account_limits::{CollectorOutcome, SignedInState};
    let rows: Vec<_> = collectors.iter().filter(|row| row.account_id == account_id).collect();
    let (verdict_at, verdict) = rows
        .iter()
        .filter_map(|row| {
            let verdict = match row.last_outcome? {
                CollectorOutcome::SignedOut => SignedInState::SignedOut,
                CollectorOutcome::Invalid => SignedInState::Invalid,
                _ => return None,
            };
            Some((row.last_attempt_at_ms?, verdict))
        })
        .max_by_key(|(at, _)| *at)?;
    if rows.iter().any(|row| row.last_success_at_ms.is_some_and(|at| at > verdict_at)) {
        return None;
    }
    let name = account_id.split_once(':').map_or(account_id, |(_, name)| name);
    let (_, changed_at_ms) =
        crate::account_limits::scheduler::credential_files_fingerprint(registry, name);
    if changed_at_ms.is_some_and(|changed_at| changed_at > verdict_at) {
        return None;
    }
    Some(verdict)
}

/// The files whose change triggers a recomputation: the registry and every
/// regular file under `keys/`, except lock and temporary files (their names
/// start with `.`), at most [`MAX_WATCHED_FILES`] of them and at most
/// [`MAX_KEYS_DEPTH`] directories down. Symbolic links are not followed, so a
/// link cycle cannot make the walk unbounded.
fn watched_paths(registry: &CredentialsConfig) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(accounts) = registry.accounts_file() {
        paths.push(accounts);
    }
    if let Ok(keys) = registry.keys_dir() {
        collect_files(&keys, 0, &mut paths);
    }
    paths.sort();
    paths
}

fn collect_files(directory: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_KEYS_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() > MAX_WATCHED_FILES {
            return;
        }
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_files(&entry.path(), depth + 1, out);
        } else if file_type.is_file() {
            out.push(entry.path());
        }
    }
}

/// A fingerprint of the watched files' paths, sizes and modification times.
/// Only file metadata is read, never a file's contents.
fn fingerprint(registry: &CredentialsConfig) -> u64 {
    let mut hasher = DefaultHasher::new();
    for path in watched_paths(registry) {
        path.hash(&mut hasher);
        match std::fs::metadata(&path) {
            Ok(metadata) => {
                metadata.len().hash(&mut hasher);
                metadata
                    .modified()
                    .ok()
                    .and_then(|modified| modified.duration_since(SystemTime::UNIX_EPOCH).ok())
                    .hash(&mut hasher);
            }
            Err(_) => 0_u8.hash(&mut hasher),
        }
    }
    hasher.finish()
}

async fn fingerprint_off_thread(registry: &CredentialsConfig) -> Option<u64> {
    let registry = registry.clone();
    tokio::task::spawn_blocking(move || fingerprint(&registry)).await.ok()
}

/// Keep the facts of `registry`'s accounts on `device_id` current in
/// `database`, organization `org_id`, until the task is aborted. A failed
/// recomputation is logged and retried at the next change or period.
pub fn spawn_credential_facts_deriver(
    database: Arc<Database>,
    registry: CredentialsConfig,
    device_id: String,
    org_id: String,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_fingerprint = None;
        let mut last_recompute: Option<tokio::time::Instant> = None;
        loop {
            let current = fingerprint_off_thread(&registry).await;
            let changed = current != last_fingerprint;
            let due = last_recompute.is_none_or(|at| at.elapsed() >= PERIODIC_RECOMPUTE);
            if changed || due {
                match recompute_credential_facts(&database, &registry, &device_id, &org_id).await {
                    Ok(report) => {
                        if report.stored > 0 {
                            tracing::debug!(
                                derived = report.derived,
                                stored = report.stored,
                                "account limits: credential facts recomputed"
                            );
                        }
                    }
                    // The registry's error is replaced by a fixed message in
                    // `recompute_credential_facts`; a database error names no
                    // credential.
                    Err(error) => tracing::warn!(
                        error = %format!("{error:#}"),
                        "account limits: credential facts could not be recomputed"
                    ),
                }
                // A failure is retried at the next change or period, not every
                // second.
                last_fingerprint = current;
                last_recompute = Some(tokio::time::Instant::now());
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The once-a-second walk lists the registry and the credential files,
    /// skips lock and temporary files, does not follow a symbolic-link cycle
    /// and stops at the depth bound; a rewrite changes the fingerprint.
    #[test]
    #[serial_test::parallel(env)]
    fn watched_paths_are_bounded_and_skip_links_and_temporary_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let registry = CredentialsConfig {
            storage_path: Some(dir.path().join("credentials")),
            ..Default::default()
        };
        let keys = registry.keys_dir().expect("keys");
        let account = keys.join("work");
        std::fs::create_dir_all(account.join("two-factor")).expect("dirs");
        std::fs::write(registry.accounts_file().expect("accounts"), "x").expect("registry");
        std::fs::write(account.join("claude.json"), "{}").expect("credential");
        std::fs::write(account.join("two-factor/phone.meta.json"), "{}").expect("sidecar");
        std::fs::write(account.join(".claude.json.lock"), "").expect("lock");
        // Deeper than any credential lives.
        let deep = keys.join("a/b/c/d/e/f/g");
        std::fs::create_dir_all(&deep).expect("deep");
        std::fs::write(deep.join("too-deep.json"), "{}").expect("deep file");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&keys, account.join("loop")).expect("link cycle");

        let paths = watched_paths(&registry);
        let relative: Vec<String> = paths
            .iter()
            .map(|path| {
                path.strip_prefix(dir.path()).expect("under the root").display().to_string()
            })
            .collect();
        assert_eq!(
            relative,
            [
                "credentials/accounts.toml",
                "credentials/keys/work/claude.json",
                "credentials/keys/work/two-factor/phone.meta.json",
            ]
        );

        let before = fingerprint(&registry);
        assert_eq!(before, fingerprint(&registry), "nothing changed");
        std::fs::write(account.join("claude.json"), "{\"rewritten\":true}").expect("rewrite");
        assert_ne!(before, fingerprint(&registry), "a rewrite is seen");
    }

    fn collector_row(
        outcome: ah_account_limits::CollectorOutcome,
        at: i64,
    ) -> ah_local_db::CollectorStateRow {
        ah_local_db::CollectorStateRow {
            account_id: "claude:work".into(),
            collector: "anthropic.oauth_usage".into(),
            next_due_at_ms: None,
            last_attempt_at_ms: Some(at),
            last_success_at_ms: None,
            consecutive_failures: 1,
            backoff_until_ms: None,
            last_outcome: Some(outcome),
            last_error_code: None,
            updated_at_ms: at,
            refused_requests: Vec::new(),
            last_variant: None,
            exercise: Default::default(),
        }
    }

    /// A collector's signed-out verdict holds until the credential files
    /// change or a collector succeeds after it.
    #[test]
    #[serial_test::parallel(env)]
    fn collector_verdict_holds_until_the_credential_changes() {
        use ah_account_limits::{CollectorOutcome, SignedInState};
        let dir = tempfile::tempdir().expect("tempdir");
        let registry = CredentialsConfig {
            storage_path: Some(dir.path().join("credentials")),
            ..Default::default()
        };
        let account = registry.keys_dir().expect("keys").join("work");
        std::fs::create_dir_all(&account).expect("dirs");
        std::fs::write(account.join("claude.json"), "{}").expect("credential");
        let (_, changed_at) =
            crate::account_limits::scheduler::credential_files_fingerprint(&registry, "work");
        let changed_at = changed_at.expect("a modification time");

        let after = collector_row(CollectorOutcome::SignedOut, changed_at + 1_000);
        assert_eq!(
            collector_verdict(&registry, std::slice::from_ref(&after), "claude:work"),
            Some(SignedInState::SignedOut)
        );
        let invalid = collector_row(CollectorOutcome::Invalid, changed_at + 2_000);
        assert_eq!(
            collector_verdict(&registry, &[after.clone(), invalid], "claude:work"),
            Some(SignedInState::Invalid),
            "the newest verdict wins"
        );
        // The credential was rewritten after the verdict: the derived state wins.
        let before = collector_row(CollectorOutcome::SignedOut, changed_at - 1_000);
        assert_eq!(collector_verdict(&registry, &[before], "claude:work"), None);
        // A later success lifts it.
        let mut succeeded = collector_row(CollectorOutcome::Ok, changed_at + 5_000);
        succeeded.collector = "browser.page".into();
        succeeded.last_success_at_ms = Some(changed_at + 5_000);
        assert_eq!(
            collector_verdict(&registry, &[after.clone(), succeeded], "claude:work"),
            None
        );
        // Another account's verdict does not apply.
        assert_eq!(collector_verdict(&registry, &[after], "claude:other"), None);
    }
}
