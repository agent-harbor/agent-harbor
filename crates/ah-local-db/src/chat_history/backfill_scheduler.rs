// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS11: the background chat-history backfill scheduler the daemon runs.
//!
//! When `[ask] backfill-history` is enabled the daemon sweeps each
//! `(provider, profile)` incrementally at the configured interval, with the
//! configured batch size, using the *same* backfill engine as `ah
//! chat-history backfill` (one iteration of its per-`(provider, profile)`
//! loop is one sweep). This module is that scheduler's decision core, kept
//! deliberately free of IO so it is driven deterministically in tests:
//!
//! - the clock is injected — every entry point takes `now` rather than reading
//!   the wall clock, so a test advances time without sleeping;
//! - the set of `(provider, profile)` and their auth/lock/throttle state is a
//!   [`ProfileSnapshot`] the daemon gathers (browser-profile discovery, the
//!   SDS4 lock, the SDS9 staleness probe, the §6.6 throttle window) and passes
//!   in — the scheduler reads no database and spawns no browser;
//! - running a sweep is the caller's job: [`Self::next_to_run`] hands back the
//!   next eligible target (respecting one-sweep-at-a-time per account), the
//!   caller runs the real engine, and [`Self::record_result`] feeds the
//!   outcome back and yields the [`BackfillOutcomeRecord`] to persist for `ah
//!   chat-history status` (deliverable 2).
//!
//! The three deliverables map onto the eligibility rules in
//! [`BackfillScheduler::poll`]:
//!
//! 1. *Enabled, at the interval, per profile.* With the setting off `poll`
//!    empties the pending set, so disabling stops scheduling at once and
//!    cancels anything already queued. With it on, a profile is scheduled once
//!    its interval has elapsed since its last sweep (a never-swept profile is
//!    due immediately).
//! 2. *One at a time per account, back off after throttling, record the
//!    outcome.* [`Self::next_to_run`] never returns two profiles of the same
//!    account while one is in flight; a throttled result (or a snapshot
//!    throttle window) holds the profile until the window passes; and
//!    [`Self::record_result`] returns the outcome record the daemon writes
//!    through [`super::EncryptedChatHistoryStore::record_backfill_sweep_report`].
//! 3. *Never while locked without spooling, never a stale/unauthenticated
//!    session until it is refreshed.* A snapshot that is `blocked_by_lock`
//!    (SDS4: history locked and sealed spooling unavailable), or whose `auth`
//!    is `NotAuthenticated`/`Stale`, is not scheduled. A profile whose *last
//!    recorded sweep* ended `not-authenticated` is held until its credential
//!    fingerprint changes (a refreshed session), even if a later snapshot
//!    optimistically reports it authenticated.
//!
//! The scheduler owns no `async` and touches no store; the daemon seam that
//! binds the real engine as the runner and persists each outcome is the live
//! wiring deferred with SDS3/SDS4's daemon cutover (see the milestone's
//! Outstanding Tasks).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};

use super::status::{BackfillOutcomeRecord, SweepReason};

/// One sweep target: a backfill provider (`claude`, `chatgpt`, `grok`, …) and
/// the browser profile whose session is swept.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProfileKey {
    pub provider: String,
    pub profile_name: String,
}

impl ProfileKey {
    /// Construct a key from owned or borrowed provider and profile names.
    pub fn new(provider: impl Into<String>, profile_name: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            profile_name: profile_name.into(),
        }
    }
}

/// The authentication state of a profile's provider session, as the daemon
/// reports it before a sweep (deliverable 3). In production
/// `NotAuthenticated`/`Stale` come from the SDS9 staleness probe and the last
/// recorded outcome; the scheduler never probes, it only reads this snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionAuth {
    /// The session looks usable; a sweep may run.
    Authenticated,
    /// The profile is signed out of the provider — never swept until refreshed.
    NotAuthenticated,
    /// The profile holds a stale copy of the session (SDS9) — never swept
    /// until refreshed.
    Stale,
}

impl SessionAuth {
    /// Whether a sweep must not run for this session until it is refreshed.
    fn blocks_sweep(self) -> bool {
        matches!(self, Self::NotAuthenticated | Self::Stale)
    }
}

/// The per-profile facts the scheduler needs each tick — a snapshot the daemon
/// gathers and injects. The scheduler performs no IO to build it, which is
/// what keeps the decision logic testable with a fake clock and fake state.
#[derive(Debug, Clone)]
pub struct ProfileSnapshot {
    /// The provider and profile.
    pub key: ProfileKey,
    /// The account a sweep of this profile reads. Sweeps of the same account
    /// never overlap (deliverable 2). `None` when no account id is known yet,
    /// in which case the profile is its own account for serialization.
    pub account_key: Option<String>,
    /// The pre-sweep authentication state (deliverable 3).
    pub auth: SessionAuth,
    /// An opaque fingerprint of the profile's provider credentials that
    /// changes when the session is refreshed (deliverable 3 "until it is
    /// refreshed"). In production a hash of, or the newest creation time of,
    /// the session cookies (`chat_history_staleness`); any value whose change
    /// means "the credentials changed" works.
    pub credential_fingerprint: String,
    /// SDS4: history is locked and this daemon cannot spool sealed writes, so
    /// a sweep must not run (deliverable 3). False when history is unlocked, or
    /// locked but sealed spooling is available.
    pub blocked_by_lock: bool,
    /// The open throttle window from the store (§6.6), if the daemon read one
    /// while building the snapshot: the scheduler backs off until it passes.
    pub throttled_until: Option<DateTime<Utc>>,
}

impl ProfileSnapshot {
    /// The account whose sweeps must be serialized: the explicit account key,
    /// or the profile itself when no account id is known yet.
    fn account_lane(&self) -> AccountLane {
        match &self.account_key {
            Some(key) => AccountLane::Account(self.key.provider.clone(), key.clone()),
            None => AccountLane::Profile(self.key.clone()),
        }
    }
}

/// The unit that is swept one-at-a-time: a real account where one is known,
/// else the profile. Two profiles of the same provider account share a lane.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum AccountLane {
    Account(String, String),
    Profile(ProfileKey),
}

/// The scheduler's configuration, built at the daemon seam from `[ask]`
/// (`backfill-history`, `backfill-interval-secs`, `backfill-batch-limit`).
#[derive(Debug, Clone, Copy)]
pub struct SchedulerConfig {
    /// `[ask] backfill-history`. Off by default; the daemon reconfigures the
    /// scheduler when the setting changes, and an off scheduler schedules
    /// nothing and cancels pending sweeps on its next [`BackfillScheduler::poll`].
    pub enabled: bool,
    /// `[ask] backfill-interval-secs`: the least time between two sweeps of one
    /// profile.
    pub interval: Duration,
    /// `[ask] backfill-batch-limit`: conversations fetched per sweep, handed to
    /// the runner.
    pub batch_limit: usize,
}

impl SchedulerConfig {
    /// A disabled configuration (the product default, since `[ask]
    /// backfill-history` defaults to `false`).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            interval: Duration::seconds(900),
            batch_limit: 50,
        }
    }
}

/// The outcome of one sweep the runner performed, fed back to the scheduler.
/// Mirrors the engine's reason/outcome: `reason == None` is `ok`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepResult {
    /// Why the sweep did not end `ok`, or `None` for `ok`
    /// ([`SweepReason`], shared with `ah chat-history status`).
    pub reason: Option<SweepReason>,
    /// A new throttle window the provider imposed, if any (§6.6): the
    /// scheduler backs the profile off until it passes.
    pub throttled_until: Option<DateTime<Utc>>,
    /// The account id the sweep obtained, if any — recorded for status's
    /// profile attribution (§7.1).
    pub account_key: Option<String>,
    /// The limit a `timed-out`/`browser-unreachable` sweep ran under, kept in
    /// the status record.
    pub timeout_secs: Option<u64>,
    /// The sweep's error; only its first line is kept by the status record.
    pub error: Option<String>,
}

impl SweepResult {
    /// An `ok` result.
    pub fn ok() -> Self {
        Self::default()
    }

    /// A result carrying one reason (and no throttle window or account).
    pub fn with_reason(reason: SweepReason) -> Self {
        Self {
            reason: Some(reason),
            ..Self::default()
        }
    }
}

/// What the scheduler remembers about one profile between ticks. Held in
/// memory for the life of the daemon; nothing here is persisted (the durable
/// record is the store's, written from [`BackfillScheduler::record_result`]'s
/// return).
#[derive(Debug, Clone, Default)]
struct ProfileMemory {
    /// When this profile was last swept (its interval counts from here).
    last_sweep_at: Option<DateTime<Utc>>,
    /// Whether the last recorded sweep ended `not-authenticated`. While true
    /// the profile is held until its credentials change (deliverable 3).
    last_was_not_authenticated: bool,
    /// The credential fingerprint seen at the sweep that recorded
    /// `not-authenticated`: the profile is eligible again once the current
    /// fingerprint differs from this.
    fingerprint_at_not_auth: Option<String>,
    /// A throttle window a sweep result imposed (§6.6), independent of the
    /// snapshot's window.
    throttled_until: Option<DateTime<Utc>>,
}

/// The background backfill scheduler (SDS11). See the module docs.
#[derive(Debug)]
pub struct BackfillScheduler {
    config: SchedulerConfig,
    /// Per-profile memory, by key.
    memory: BTreeMap<ProfileKey, ProfileMemory>,
    /// Profiles due to sweep, recomputed by [`Self::poll`]. Draining this
    /// through [`Self::next_to_run`] runs them; disabling clears it.
    pending: BTreeSet<ProfileKey>,
    /// Account lanes with a sweep in flight: at most one sweep per lane runs
    /// at a time (deliverable 2).
    in_flight: BTreeSet<AccountLane>,
    /// The account lane of each in-flight profile, so [`Self::record_result`]
    /// can release it without the snapshot.
    lane_of_in_flight: BTreeMap<ProfileKey, AccountLane>,
}

impl BackfillScheduler {
    /// A scheduler with the given configuration and empty memory.
    pub fn new(config: SchedulerConfig) -> Self {
        Self {
            config,
            memory: BTreeMap::new(),
            pending: BTreeSet::new(),
            in_flight: BTreeSet::new(),
            lane_of_in_flight: BTreeMap::new(),
        }
    }

    /// Whether background backfill is currently enabled.
    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    /// The configured sweep batch size, handed to the runner.
    pub fn batch_limit(&self) -> usize {
        self.config.batch_limit
    }

    /// Reconfigure the scheduler (e.g. the operator toggled `[ask]
    /// backfill-history` or changed the interval). Disabling takes effect on
    /// the next [`Self::poll`], which clears the pending set; the per-profile
    /// memory is kept so re-enabling resumes each profile's interval rather
    /// than sweeping everything at once.
    pub fn reconfigure(&mut self, config: SchedulerConfig) {
        self.config = config;
    }

    /// Recompute the set of profiles due to sweep now, from `snapshots` and
    /// the scheduler's memory. Returns the pending set.
    ///
    /// With the setting off the pending set is emptied — disabling cancels
    /// pending sweeps at once (deliverable 1). Otherwise a profile is pending
    /// when every eligibility rule in the module docs holds; a profile that
    /// has become ineligible (throttled, signed out, locked, swept within the
    /// interval) is removed from the set, so a stale pending entry cannot
    /// linger.
    ///
    /// A profile already in flight is never re-added while its sweep runs.
    pub fn poll(
        &mut self,
        now: DateTime<Utc>,
        snapshots: &[ProfileSnapshot],
    ) -> &BTreeSet<ProfileKey> {
        if !self.config.enabled {
            // Disabling stops scheduling at once and cancels queued sweeps.
            self.pending.clear();
            return &self.pending;
        }
        let mut eligible: BTreeSet<ProfileKey> = BTreeSet::new();
        for snapshot in snapshots {
            if self.lane_of_in_flight.contains_key(&snapshot.key) {
                // A sweep is already running for this profile; leave it be.
                continue;
            }
            if self.is_eligible(now, snapshot) {
                eligible.insert(snapshot.key.clone());
            }
        }
        // Drop anything no longer eligible, then add the current eligible set,
        // but never disturb an in-flight profile's absence from `pending`.
        self.pending.retain(|key| eligible.contains(key));
        self.pending.extend(eligible);
        &self.pending
    }

    /// Whether `snapshot` is eligible to be swept at `now` (the module docs'
    /// three deliverables).
    fn is_eligible(&self, now: DateTime<Utc>, snapshot: &ProfileSnapshot) -> bool {
        // Deliverable 3: never while history is locked without spooling.
        if snapshot.blocked_by_lock {
            return false;
        }
        // Deliverable 3: never for a session reported stale or not signed in.
        if snapshot.auth.blocks_sweep() {
            return false;
        }
        let memory = self.memory.get(&snapshot.key);
        // Deliverable 3 / the required test: a profile whose last recorded
        // sweep ended not-authenticated is held until its credentials change.
        if let Some(memory) = memory {
            if memory.last_was_not_authenticated
                && memory.fingerprint_at_not_auth.as_deref()
                    == Some(snapshot.credential_fingerprint.as_str())
            {
                return false;
            }
        }
        // Deliverable 2: back off while a throttle window is open, from either
        // the snapshot (the store's §6.6 window) or a sweep result.
        let throttled_until = max_opt(
            snapshot.throttled_until,
            memory.and_then(|m| m.throttled_until),
        );
        if let Some(until) = throttled_until {
            if until > now {
                return false;
            }
        }
        // Deliverable 1: at the configured interval. A never-swept profile is
        // due immediately; otherwise its interval must have elapsed.
        match memory.and_then(|m| m.last_sweep_at) {
            Some(last) => now - last >= self.config.interval,
            None => true,
        }
    }

    /// Hand back the next pending profile to sweep, marking its account lane
    /// in flight so no other profile of the same account is returned until
    /// [`Self::record_result`] releases it (deliverable 2). The caller runs
    /// the real engine for the returned key, then calls `record_result`.
    ///
    /// `snapshots` is the same slice passed to the matching [`Self::poll`], so
    /// the account lane is read without the scheduler holding onto it.
    /// Returns `None` when nothing remains runnable (the pending set is empty
    /// or every remaining profile shares an in-flight account).
    pub fn next_to_run(&mut self, snapshots: &[ProfileSnapshot]) -> Option<ProfileKey> {
        let lanes: BTreeMap<&ProfileKey, AccountLane> =
            snapshots.iter().map(|s| (&s.key, s.account_lane())).collect();
        // `pending` is a BTreeSet, so iteration is deterministic (by key).
        let next = self.pending.iter().find(|key| {
            lanes
                .get(key)
                .map(|lane| !self.in_flight.contains(lane))
                // A pending profile missing from the snapshot cannot be placed
                // in a lane; skip it until the next poll reconciles it.
                .unwrap_or(false)
        })?;
        let next = next.clone();
        let lane = lanes.get(&next).expect("found above").clone();
        self.pending.remove(&next);
        self.in_flight.insert(lane.clone());
        self.lane_of_in_flight.insert(next.clone(), lane);
        Some(next)
    }

    /// Feed back the result of a sweep the caller ran for `key`, updating the
    /// scheduler's memory and releasing the account lane, and return the
    /// [`BackfillOutcomeRecord`] the daemon persists through
    /// [`super::EncryptedChatHistoryStore::record_backfill_sweep_report`] so
    /// the outcome shows in `ah chat-history status` (deliverable 2).
    ///
    /// `credential_fingerprint` is the profile's fingerprint at the time of
    /// the sweep (from the snapshot), remembered so a `not-authenticated`
    /// profile is released only once its credentials change.
    pub fn record_result(
        &mut self,
        key: &ProfileKey,
        now: DateTime<Utc>,
        credential_fingerprint: &str,
        result: &SweepResult,
    ) -> BackfillOutcomeRecord {
        // Release the account lane this sweep held.
        if let Some(lane) = self.lane_of_in_flight.remove(key) {
            self.in_flight.remove(&lane);
        }
        self.pending.remove(key);

        let memory = self.memory.entry(key.clone()).or_default();
        memory.last_sweep_at = Some(now);
        // A not-authenticated outcome holds the profile until its credentials
        // change (deliverable 3). Any other outcome clears the hold, so a
        // refreshed-then-succeeded profile resumes its interval.
        if result.reason == Some(SweepReason::SignedOut) {
            memory.last_was_not_authenticated = true;
            memory.fingerprint_at_not_auth = Some(credential_fingerprint.to_string());
        } else {
            memory.last_was_not_authenticated = false;
            memory.fingerprint_at_not_auth = None;
        }
        // Back off after throttling; clear a stale window on any other outcome.
        memory.throttled_until = result.throttled_until;

        BackfillOutcomeRecord {
            outcome_at: now,
            reason: result.reason,
            timeout_secs: result.timeout_secs,
            error: result.error.clone(),
            account_key: result.account_key.clone(),
        }
    }
}

/// The later of two optional times (`None` is "no window").
fn max_opt(a: Option<DateTime<Utc>>, b: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_enabled(interval_secs: i64) -> SchedulerConfig {
        SchedulerConfig {
            enabled: true,
            interval: Duration::seconds(interval_secs),
            batch_limit: 25,
        }
    }

    fn snapshot(provider: &str, profile: &str) -> ProfileSnapshot {
        ProfileSnapshot {
            key: ProfileKey::new(provider, profile),
            account_key: Some(format!("id:{provider}-{profile}")),
            auth: SessionAuth::Authenticated,
            credential_fingerprint: "fp-1".to_string(),
            blocked_by_lock: false,
            throttled_until: None,
        }
    }

    fn t(secs: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    #[test]
    fn locked_history_without_spool_is_never_scheduled() {
        // Deliverable 3 / SDS4: a locked-without-spool profile is not swept.
        let mut sched = BackfillScheduler::new(cfg_enabled(60));
        let mut snap = snapshot("claude", "work");
        snap.blocked_by_lock = true;
        assert!(sched.poll(t(0), std::slice::from_ref(&snap)).is_empty());
    }

    #[test]
    fn an_open_throttle_window_backs_the_profile_off() {
        // Deliverable 2: back off after throttling; resume once it passes.
        let mut sched = BackfillScheduler::new(cfg_enabled(60));
        let mut snap = snapshot("chatgpt", "work");
        snap.throttled_until = Some(t(100));
        assert!(sched.poll(t(0), std::slice::from_ref(&snap)).is_empty());
        snap.throttled_until = Some(t(100));
        assert!(sched.poll(t(200), std::slice::from_ref(&snap)).contains(&snap.key));
    }

    #[test]
    fn one_sweep_at_a_time_per_account() {
        // Deliverable 2: two profiles of the same account do not overlap.
        let mut sched = BackfillScheduler::new(cfg_enabled(60));
        let mut a = snapshot("claude", "profile-a");
        let mut b = snapshot("claude", "profile-b");
        a.account_key = Some("id:shared".to_string());
        b.account_key = Some("id:shared".to_string());
        let snaps = vec![a.clone(), b.clone()];
        assert_eq!(sched.poll(t(0), &snaps).len(), 2);
        let first = sched.next_to_run(&snaps).expect("one runnable");
        // The second profile shares the account lane, so nothing else runs.
        assert!(sched.next_to_run(&snaps).is_none());
        sched.record_result(&first, t(1), "fp-1", &SweepResult::ok());
        // Once the first sweep is recorded the lane frees and the second runs.
        let second = sched.next_to_run(&snaps).expect("second runnable");
        assert_ne!(first, second);
    }
}
