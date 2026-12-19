// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A usage limit met at start moves a one-shot launch to the next account
//! (fleet bug FC10, requirement 2; `specs/Credentials-Management.md`
//! § Multi-Account Selection Policy, "A limit met at start").
//!
//! **Why the launch, not the proxy.** On the default launch path (the
//! transparent request-capture wrapper, which the dotfiles `ai --ah-lite`
//! launcher takes) the agent sends its own login: the wrapper only records
//! the provider's answers, it holds no other account's credential and never
//! substitutes one. Claude Code meets a spent weekly limit on its first
//! request as a `429` whose `anthropic-ratelimit-unified-*` headers say the
//! weekly window is `rejected`, prints "You've hit your weekly limit" and, in
//! `-p` mode, exits 1. Moving the session to another account inside the agent
//! needs the credential-switching shim's methods, which local mode does not
//! have yet (`specs/3rd-Party-Agents/Credential-Switching.md`: local mode and
//! Claude Code's M2 writer are deferred; M1′ waits on Q1). A limit met
//! **before the agent produced anything** loses nothing when the launch is
//! simply made again, so that is what this module decides.
//!
//! **The signal.** The wrapper's limit recorder writes the refused response's
//! windows to the daemon database before it exits (sink (a) of
//! `specs/Account-Limits-Dashboard.md` § Rank 1, which waits up to 2 s for its
//! writes). After the agent exits non-zero, [`limit_met_at_start`] reads that
//! store: the launch's account has a plan window at its limit with the reset
//! still ahead, observed during this launch, and the **first** observation
//! of that window during this launch was already the limit, so no request
//! succeeded on the account before it. Three things make that "first" hold
//! up: no other window of the account was observed earlier in the launch (one
//! response's windows share its observation time); the window had no history
//! row under its limit within the store's deduplication period before the
//! refusal (an answered request repeating that row would have left no row of
//! its own, `HISTORY_DEDUP_PERIOD_MS`); and the account's `overage` window was
//! not seen open in the launch (extra usage answered the requests, Claude
//! Code's `isUsingOverage`). When any of them fails nothing proves the agent
//! was refused before it did anything, and the launch is not made again.
//! That is the same knowledge the next
//! selection reads, so the re-made launch skips the account
//! (`AccountLimits::limited_until`) without being told which one to skip.
//!
//! **The move.** The launch is made again from its own argv (as a re-run in a
//! branch view or a delegated scope is), with exactly the environment it
//! started with (the launcher scrubs Agent Harbor's own variables before it
//! starts the agent and sets others on itself while preparing it; neither
//! reaches the re-made launch) and its assembled prompt handed over. A
//! launch whose stdin is a pipe or a file is not made again
//! ([`stdin_can_be_replayed`]): the first agent may have read it. A
//! continuation of the same
//! session id re-binds through the session's affinity, which no longer keeps
//! an account at its limit (`session_affinity::rebind_continuation`), so the
//! switch is recorded on the session row. Each move needs an account newly
//! known to be at its limit, so the moves end with the registry; they are
//! also capped at [`MAX_LIMIT_ROLLOVERS`].
//!
//! Not moved: a launch on an account named with `--account` (the user's
//! choice), an interactive launch (the agent shows the limit to the person at
//! it and keeps running), a launch whose agent got any answer before the
//! limit (or that cannot be shown not to have), a launch whose stdin may have
//! been read, a remote-mode launch (the proxy host rolls over, decision Q94),
//! and a launch that registered its own session row (`adopted_session_row`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ah_account_limits::{WindowKind, WindowStatus, WindowValues, account_id, latest_held_window};
use ah_credentials::AgentSoftware;
use ah_local_db::account_limits::HISTORY_DEDUP_PERIOD_MS;
use ah_local_db::{
    AccountLimitStore, DEFAULT_TENANT_ID, Database, HISTORY_READ_LIMIT, PoolConfig, WindowKey,
};
use anyhow::{Context, Result};

/// The private variable counting how many times this launch was already
/// moved to another account. Read and removed when a launch starts
/// ([`take_rollover_attempt`]); set on the re-made launch only.
pub const LIMIT_ROLLOVER_ATTEMPT_ENV: &str = "AH_INTERNAL_LIMIT_ROLLOVER_ATTEMPT";

/// At most this many moves per launch: a guard against a store that keeps
/// reporting new limits, not an expected bound (each move already needs an
/// account newly known to be at its limit).
pub const MAX_LIMIT_ROLLOVERS: u32 = 10;

/// How far before the agent's start an observation still counts as made
/// during the launch: the recorder stamps observations with the same host
/// clock, so this only absorbs the millisecond rounding of the two stamps.
const LAUNCH_START_SLACK_MS: i64 = 1_000;

/// A process environment kept for a re-made launch. Its `Debug` names only
/// how many variables it holds: the environment may carry the user's own
/// secrets, and the launch state that holds it is debug-printed.
#[derive(Clone, Default)]
pub struct LaunchEnvironment(Vec<(OsString, OsString)>);

impl std::fmt::Debug for LaunchEnvironment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LaunchEnvironment({} variables)", self.0.len())
    }
}

/// This process's environment now, for [`LimitRolloverWatch::launch_env`]:
/// taken when `ah agent start` begins, before the launch changes it.
pub fn launch_environment() -> LaunchEnvironment {
    LaunchEnvironment(std::env::vars_os().collect())
}

/// The moves this launch already made, from [`LIMIT_ROLLOVER_ATTEMPT_ENV`],
/// which is removed so that nothing the launch starts inherits it.
pub fn take_rollover_attempt() -> u32 {
    let attempt = std::env::var(LIMIT_ROLLOVER_ATTEMPT_ENV)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    // Safety: read once at the start of `ah agent start`, before it starts
    // the threads or children that read the environment.
    unsafe { std::env::remove_var(LIMIT_ROLLOVER_ATTEMPT_ENV) };
    attempt
}

/// What a one-shot launch on an implicitly chosen account needs to move to
/// the next account when the agent meets a limit at start.
#[derive(Debug, Clone)]
pub struct LimitRolloverWatch {
    /// The launch's agent.
    pub agent: AgentSoftware,
    /// The stored account the launch runs on (chosen, not named).
    pub account: String,
    /// The daemon database the launch's limit recorder writes to; `None`
    /// when the launch records no limits.
    pub database: Option<PathBuf>,
    /// The device's credential store, where the launch's capture wrapper
    /// records an organization refusal (`specs/Credentials-Management.md`
    /// § Accounts their organization refuses, rule 6); `None` when it records
    /// none.
    pub credentials_dir: Option<PathBuf>,
    /// The moves this launch already made.
    pub attempt: u32,
    /// This process's whole environment as the launch started with it
    /// ([`launch_environment`]). The re-made launch gets exactly this, not
    /// the environment the launch left behind: the launcher scrubs Agent
    /// Harbor's own variables before it starts the agent, and it sets others
    /// on itself while it prepares the agent (capture routes, secret
    /// shielding), which belong to the attempt that met the limit.
    pub launch_env: LaunchEnvironment,
    /// The assembled prompt's hand-over to the re-made launch.
    pub prompt_handoff: Option<(OsString, OsString)>,
}

impl LimitRolloverWatch {
    /// The limit this launch's agent met at start, when the launch should be
    /// made again on the next account: `exit_code` is non-zero, the move
    /// budget is not spent, and [`limit_met_at_start`] finds the limit.
    /// `started_at_ms` is when the agent was started.
    pub async fn limit_to_roll_over(
        &self,
        exit_code: i32,
        started_at_ms: i64,
    ) -> Option<WindowValues> {
        if exit_code == 0 || self.attempt >= MAX_LIMIT_ROLLOVERS {
            return None;
        }
        let database = self.database.as_ref()?;
        let id = account_id(self.agent, &self.account);
        let now_ms = chrono::Utc::now().timestamp_millis();
        match limit_met_at_start(database, &id, started_at_ms, now_ms).await {
            Ok(limit) => limit,
            Err(error) => {
                tracing::warn!(
                    account = %self.account,
                    "Could not read the account limits store after the agent failed; \
                     not moving the launch to another account: {error:#}"
                );
                None
            }
        }
    }

    /// Whether this launch should be made again on the next account because
    /// its account's organization refused the agent's login during it
    /// (`specs/Credentials-Management.md` § Accounts their organization
    /// refuses, rule 6): `exit_code` is non-zero, the move budget is not
    /// spent, and the credential store holds a refusal of the account (after
    /// importing a sandboxed session's marker) whose latest refusal was at
    /// or after `started_at_ms`, when the agent was started. A refusal
    /// refuses every request, so the agent produced nothing on the account.
    pub async fn refusal_to_roll_over(&self, exit_code: i32, started_at_ms: i64) -> bool {
        if exit_code == 0 || self.attempt >= MAX_LIMIT_ROLLOVERS {
            return false;
        }
        let Some(credentials_dir) = self.credentials_dir.as_ref() else {
            return false;
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        match ah_credentials::account_health::import_organization_refusal_markers(
            credentials_dir,
            now_ms,
        )
        .await
        {
            Ok(import) => {
                for why in &import.dropped {
                    tracing::warn!("organization refusal markers: dropped {why}");
                }
            }
            Err(error) => {
                tracing::warn!(%error, "could not import organization refusal markers");
            }
        }
        let id = account_id(self.agent, &self.account);
        ah_credentials::account_health::organization_refusals(credentials_dir)
            .get(&id)
            .and_then(|record| record.unhealthy_at_ms)
            .is_some_and(|refused_at| {
                refused_at >= started_at_ms.saturating_sub(LAUNCH_START_SLACK_MS)
            })
    }

    /// The command that makes this launch again: this executable with this
    /// process's arguments, the environment the launch started with, the
    /// prompt hand-over and the next move count.
    pub fn rerun_command(&self) -> Result<std::process::Command> {
        let exe = std::env::current_exe().context("resolving the ah executable to re-run")?;
        let mut command = std::process::Command::new(exe);
        command.args(std::env::args_os().skip(1));
        command.env_clear();
        command.envs(self.launch_env.0.iter().map(|(name, value)| (name, value)));
        if let Some((key, value)) = &self.prompt_handoff {
            command.env(key, value);
        }
        command.env(LIMIT_ROLLOVER_ATTEMPT_ENV, (self.attempt + 1).to_string());
        #[cfg(unix)]
        // Closes with this process, which only waits for the re-run from here.
        std::mem::forget(
            ah_proc_contain::launch_secrets::hand_to_rerun(&mut command)
                .context("handing the launch's secrets to the re-run")?,
        );
        Ok(command)
    }
}

/// Whether the launch's account `account_id` met a usage limit at start: in
/// the daemon database at `database`, its plan window that holds at `now_ms`
/// with the latest reset (`latest_held_window`, the availability rule) was
/// observed at or after `started_at_ms`, and the first observation of that
/// window since `started_at_ms` already reported it at its limit. Returns
/// that window, or `None` (no limit, a limit known from before the launch,
/// or a limit met after the agent had been answered).
pub async fn limit_met_at_start(
    database: &Path,
    account_id: &str,
    started_at_ms: i64,
    now_ms: i64,
) -> Result<Option<WindowValues>> {
    if !database.is_file() {
        return Ok(None);
    }
    // Bounded (`crate::run_sessions::LAUNCH_DATABASE_LOCK_WAIT`): a launch
    // goes on without this answer rather than wait on another process's
    // migration of the database.
    let db = Database::open_sqlite_path_with_migration_lock_wait(
        database,
        &PoolConfig::default(),
        ah_local_db::MigrationLockWait::AtMost(crate::run_sessions::launch_database_lock_wait()),
    )
    .await
    .with_context(|| format!("opening {}", database.display()))?;
    let result = limit_met_at_start_in(
        &AccountLimitStore::new(db.pool()),
        account_id,
        started_at_ms.saturating_sub(LAUNCH_START_SLACK_MS),
        now_ms,
    )
    .await;
    db.close().await;
    result
}

async fn limit_met_at_start_in(
    store: &AccountLimitStore<'_>,
    account_id: &str,
    since_ms: i64,
    now_ms: i64,
) -> Result<Option<WindowValues>> {
    let latest: Vec<WindowValues> = store
        .latest_windows(DEFAULT_TENANT_ID, Some(account_id))
        .await
        .context("reading the account's limit windows")?
        .into_iter()
        .map(|row| row.values)
        .collect();
    let Some(held) = latest_held_window(&latest, now_ms) else {
        return Ok(None);
    };
    if held.observed_at_ms < since_ms {
        // Known before this launch: nothing new was learned, and moving
        // would not change the next choice.
        return Ok(None);
    }
    // Extra usage served the requests: the plan window is spent, but the
    // provider answered (Claude Code's `isUsingOverage`: an `overage` window
    // `allowed` / `allowed_warning` beside a `rejected` plan window). The
    // agent ran; whatever made it fail, it was not refused.
    let overage_served = latest.iter().any(|window| {
        window.window_kind == WindowKind::Overage
            && window.scope.is_empty()
            && window.observed_at_ms >= since_ms
            && matches!(window.status, WindowStatus::Ok | WindowStatus::Warning)
    });
    if overage_served {
        return Ok(None);
    }
    // The held window's history from one deduplication period before the
    // launch: the store keeps an observation equal to the window's latest row
    // out of history while the newest history row is younger than
    // `HISTORY_DEDUP_PERIOD_MS`, so an answered request of this launch whose
    // values repeated a row from just before it leaves no row of its own.
    let rows = store
        .history(
            DEFAULT_TENANT_ID,
            WindowKey {
                account_id,
                window_kind: held.window_kind,
                scope: &held.scope,
            },
            Some(since_ms.saturating_sub(HISTORY_DEDUP_PERIOD_MS)),
            HISTORY_READ_LIMIT,
        )
        .await
        .context("reading the limit window's history")?;
    let (before, during): (Vec<_>, Vec<_>) =
        rows.iter().partition(|row| row.observation.values.observed_at_ms < since_ms);
    let Some(first) = during.first() else {
        return Ok(None);
    };
    if first.observation.values.status != WindowStatus::Limited {
        // The window was first seen under its limit in this launch: a request
        // was answered before the limit.
        return Ok(None);
    }
    let refused_at_ms = first.observation.values.observed_at_ms;
    if before.last().is_some_and(|row| {
        row.observation.values.status != WindowStatus::Limited
            && refused_at_ms.saturating_sub(row.observation.values.observed_at_ms)
                < HISTORY_DEDUP_PERIOD_MS
    }) {
        // An answered request of this launch could have repeated that row
        // and been deduplicated out of history: nothing proves the refusal
        // was the first answer, so the launch is not made again.
        return Ok(None);
    }
    // Any other window of the account observed during the launch before the
    // refusal is an earlier answer (one response's windows share its
    // observation time).
    for window in &latest {
        if window.window_kind == held.window_kind && window.scope == held.scope {
            continue;
        }
        let earliest = store
            .history(DEFAULT_TENANT_ID, WindowKey::of(window), Some(since_ms), 1)
            .await
            .context("reading the account's limit history")?;
        if earliest
            .first()
            .is_some_and(|row| row.observation.values.observed_at_ms < refused_at_ms)
        {
            return Ok(None);
        }
    }
    Ok(Some(held.clone()))
}

/// Whether this process's stdin can be given to a re-made launch as it was
/// given to the first: a terminal, a character device such as `/dev/null`,
/// or no stdin at all. A pipe, a socket or a file may have been read by the
/// agent that met the limit, and a re-made launch would run without that
/// input (`cat notes | ah claude -p "summarize"` would answer a different
/// question), so such a launch is not made again.
///
/// This is the stdin of the process that runs the agent. Under the session
/// recorder (the default local launch) that is the recorder's terminal, and a
/// pipe given to the outer `ah` never reaches the agent in either attempt;
/// a launch that runs the agent directly shares its stdin with it, and this
/// check is what keeps such a launch from losing its input.
pub fn stdin_can_be_replayed() -> bool {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd as _;
        input_can_be_replayed(std::io::stdin().as_fd())
    }
    #[cfg(not(unix))]
    {
        use std::io::IsTerminal as _;
        std::io::stdin().is_terminal()
    }
}

/// [`stdin_can_be_replayed`] for the descriptor `input`: a character device
/// (a terminal, `/dev/null`) or a closed descriptor can be given again; a
/// pipe, a socket or a regular file cannot.
#[cfg(unix)]
fn input_can_be_replayed(input: std::os::fd::BorrowedFd<'_>) -> bool {
    use std::os::unix::fs::FileTypeExt as _;
    let Ok(owned) = input.try_clone_to_owned() else {
        // No stdin (closed): nothing to read, nothing lost.
        return true;
    };
    std::fs::File::from(owned)
        .metadata()
        .is_ok_and(|metadata| metadata.file_type().is_char_device())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_account_limits::{
        HeaderFamily, LimitProvider, LimitSource, ObservedAccount, ResetBasis, WindowObservation,
        parse_limit_headers,
    };

    const NOW_MS: i64 = 1_800_000_000_000;
    const ACCOUNT: &str = "claude:fc10-fixture";

    /// The windows of one provider response carrying Claude's unified limit
    /// headers, as the capture wrapper's recorder records them, observed at
    /// `at_ms`.
    fn response_windows(
        at_ms: i64,
        weekly_status: &str,
        weekly_util: &str,
    ) -> Vec<WindowObservation> {
        let reset_5h = ((at_ms / 1000) + 3_600).to_string();
        let reset_7d = ((at_ms / 1000) + 2 * 86_400 + 22 * 3_600).to_string();
        windows_of(
            at_ms,
            &[
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-utilization", "0.10"),
                ("anthropic-ratelimit-unified-5h-reset", reset_5h.as_str()),
                ("anthropic-ratelimit-unified-7d-status", weekly_status),
                ("anthropic-ratelimit-unified-7d-utilization", weekly_util),
                ("anthropic-ratelimit-unified-7d-reset", reset_7d.as_str()),
            ],
        )
    }

    /// The windows of one provider response carrying `headers`, as the
    /// capture wrapper's recorder records them, observed at `at_ms`.
    fn windows_of(at_ms: i64, headers: &[(&str, &str)]) -> Vec<WindowObservation> {
        let windows = parse_limit_headers(
            LimitProvider::Anthropic,
            headers.iter().map(|(name, value)| (*name, *value)),
            at_ms,
        );
        assert!(
            windows.iter().any(|w| w.family == HeaderFamily::AnthropicUnified),
            "{windows:?}"
        );
        let observed = ObservedAccount {
            account_id: ACCOUNT.to_string(),
            agent: "claude".to_string(),
            limit_provider: LimitProvider::Anthropic,
        };
        windows
            .into_iter()
            .map(|window| {
                assert_eq!(window.reset_basis, ResetBasis::Absolute);
                let mut observation = window.into_observation(&observed, "fc10-device", at_ms);
                observation.values.source = LimitSource::ProxyHeader;
                observation
            })
            .collect()
    }

    async fn store_with(observations: &[WindowObservation]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        let db = Database::open_sqlite_path(&path, &PoolConfig::default())
            .await
            .expect("create the daemon database");
        let store = AccountLimitStore::new(db.pool());
        for observation in observations {
            store
                .record_observation(DEFAULT_TENANT_ID, observation, None, NOW_MS)
                .await
                .expect("record the observation");
        }
        db.close().await;
        (dir, path)
    }

    /// FC10, requirement 2: a `429` whose unified headers report the weekly
    /// window `rejected`, as the launch's first response, is a limit met at
    /// start; the same refusal after an answered request is not, nor is a
    /// limit known from before the launch, nor a response under the limit.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_weekly_refusal_on_the_first_request_is_a_limit_met_at_start() {
        let started = NOW_MS - 30_000;

        // The first response of the launch refuses: met at start.
        let (_dir, db) = store_with(&response_windows(NOW_MS - 20_000, "rejected", "1.0")).await;
        let limit = limit_met_at_start(&db, ACCOUNT, started, NOW_MS)
            .await
            .expect("read")
            .expect("a limit met at start");
        assert_eq!(limit.window_kind, ah_account_limits::WindowKind::Weekly);
        assert_eq!(limit.status, WindowStatus::Limited);

        // An answered request first, then the refusal: not at start.
        let mut both = response_windows(NOW_MS - 25_000, "allowed_warning", "0.99");
        both.extend(response_windows(NOW_MS - 20_000, "rejected", "1.0"));
        let (_dir, db) = store_with(&both).await;
        assert_eq!(
            limit_met_at_start(&db, ACCOUNT, started, NOW_MS).await.unwrap(),
            None
        );

        // Refused before this launch started: nothing new.
        let (_dir, db) = store_with(&response_windows(started - 60_000, "rejected", "1.0")).await;
        assert_eq!(
            limit_met_at_start(&db, ACCOUNT, started, NOW_MS).await.unwrap(),
            None
        );

        // Answered: no limit.
        let (_dir, db) = store_with(&response_windows(NOW_MS - 20_000, "allowed", "0.4")).await;
        assert_eq!(
            limit_met_at_start(&db, ACCOUNT, started, NOW_MS).await.unwrap(),
            None
        );

        // No database: no limit, no error.
        assert_eq!(
            limit_met_at_start(
                Path::new("/nonexistent/daemon.sqlite"),
                ACCOUNT,
                started,
                NOW_MS
            )
            .await
            .unwrap(),
            None
        );
    }

    /// The store keeps an observation equal to the window's latest row out
    /// of history for ten minutes (`HISTORY_DEDUP_PERIOD_MS`). An answered
    /// request of this launch that repeats a reading from five minutes before
    /// it therefore leaves no row, and the refusal after it is the first row
    /// of the launch: that is not proof of a limit met at start, and the
    /// launch is not made again (its agent may have run tools). A reading
    /// older than the period cannot hide an answer, so a refusal after it
    /// still counts.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_an_answer_the_store_deduplicated_is_not_a_limit_met_at_start() {
        let started = NOW_MS - 30_000;

        let mut hidden = response_windows(started - 5 * 60_000, "allowed_warning", "0.99");
        hidden.extend(response_windows(NOW_MS - 25_000, "allowed_warning", "0.99"));
        hidden.extend(response_windows(NOW_MS - 20_000, "rejected", "1.0"));
        let (_dir, db) = store_with(&hidden).await;
        assert_eq!(
            limit_met_at_start(&db, ACCOUNT, started, NOW_MS).await.unwrap(),
            None,
            "an answer equal to the reading before the launch leaves no row"
        );

        let mut old = response_windows(started - 11 * 60_000, "allowed_warning", "0.99");
        old.extend(response_windows(NOW_MS - 20_000, "rejected", "1.0"));
        let (_dir, db) = store_with(&old).await;
        assert!(
            limit_met_at_start(&db, ACCOUNT, started, NOW_MS).await.unwrap().is_some(),
            "a reading older than the deduplication period hides nothing"
        );
    }

    /// Another window of the account seen earlier in the launch is an
    /// earlier answer, even when the window that holds was not part of it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_an_earlier_answer_on_another_window_is_not_a_limit_met_at_start() {
        let started = NOW_MS - 30_000;
        let reset_5h = ((NOW_MS - 25_000) / 1000 + 3_600).to_string();
        let mut observations = windows_of(
            NOW_MS - 25_000,
            &[
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-utilization", "0.10"),
                ("anthropic-ratelimit-unified-5h-reset", reset_5h.as_str()),
            ],
        );
        observations.extend(response_windows(NOW_MS - 20_000, "rejected", "1.0"));
        let (_dir, db) = store_with(&observations).await;
        assert_eq!(
            limit_met_at_start(&db, ACCOUNT, started, NOW_MS).await.unwrap(),
            None
        );
    }

    /// A spent weekly window beside an open `overage` window is Claude Code's
    /// `isUsingOverage`: extra usage answered the request, so the agent ran
    /// and a failure after it is not a limit met at start.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_request_extra_usage_answered_is_not_a_limit_met_at_start() {
        let started = NOW_MS - 30_000;
        let at = NOW_MS - 20_000;
        let reset_7d = (at / 1000 + 2 * 86_400 + 22 * 3_600).to_string();
        let reset_overage = (at / 1000 + 20 * 86_400).to_string();
        let observations = windows_of(
            at,
            &[
                ("anthropic-ratelimit-unified-7d-status", "rejected"),
                ("anthropic-ratelimit-unified-7d-utilization", "1.0"),
                ("anthropic-ratelimit-unified-7d-reset", reset_7d.as_str()),
                ("anthropic-ratelimit-unified-overage-status", "allowed"),
                ("anthropic-ratelimit-unified-overage-utilization", "0.1"),
                (
                    "anthropic-ratelimit-unified-overage-reset",
                    reset_overage.as_str(),
                ),
            ],
        );
        let (_dir, db) = store_with(&observations).await;
        assert_eq!(
            limit_met_at_start(&db, ACCOUNT, started, NOW_MS).await.unwrap(),
            None
        );
    }

    /// Input that the agent may have consumed (a pipe, a regular file) is not
    /// replayable; `/dev/null`, which gives nothing, is.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_only_input_that_gives_nothing_back_can_be_replayed() {
        use std::os::fd::AsFd as _;
        let (reader, _writer) = std::io::pipe().expect("a pipe");
        assert!(!input_can_be_replayed(reader.as_fd()), "a pipe");
        let file = tempfile::tempfile().expect("a file");
        assert!(!input_can_be_replayed(file.as_fd()), "a regular file");
        let null = std::fs::File::open("/dev/null").expect("/dev/null");
        assert!(input_can_be_replayed(null.as_fd()), "/dev/null");
    }

    /// The kept environment never shows its values when the launch state
    /// holding it is debug-printed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_kept_environment_does_not_debug_print_its_values() {
        let environment = LaunchEnvironment(vec![(
            OsString::from("FC10_FIXTURE_SECRET"),
            OsString::from("invented-secret-value"),
        )]);
        let shown = format!("{environment:?}");
        assert!(!shown.contains("invented-secret-value"), "{shown}");
        assert!(!shown.contains("FC10_FIXTURE_SECRET"), "{shown}");
    }
}
