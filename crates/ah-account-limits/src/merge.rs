// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which observation of a window is the latest (`specs/Account-Limits-Dashboard.md`
//! § Multi-device synchronization, "Merge rule").
//!
//! The same pure function runs on the server and on every device. Each
//! candidate row gets a [`MergeKey`] computed from that row alone, and the
//! row with the greatest key is the latest. Keys compare lexicographically
//! and observation ids are unique, so the keys form a strict total order on
//! rows: folding observations in any arrival order selects the same row.
//!
//! The key's components, most significant first:
//!
//! 1. **Window instance** ([`instance`]). For a kind with a fixed period,
//!    the bucket `floor(reset_at / bucket_ms)` of the row's reset time,
//!    capped at the *observation ceiling* `floor(observed_at / bucket_ms) + 1`.
//!    A **live limited** row (status `limited` with no reset time, or with a
//!    reset time after its observation) takes the ceiling itself. An **idle**
//!    row ([`is_idle`]: the provider's usage API read nothing used and no
//!    reset time; milestone AL44) takes its observation's own bucket, one
//!    below the ceiling. Any other row with no
//!    reset time that is not live limited takes [`NO_INSTANCE`]. A kind
//!    with no fixed period puts every row in instance 0.
//! 2. **Corrected `observed_at_ms`**, exactly.
//! 3. **Source rank** ([`crate::model::LimitSource::merge_rank`]).
//! 4. **`device_id`**, the lexically smaller winning.
//! 5. **`observation_id`**, the lexically smaller winning.
//!
//! Why the ceiling: every row's instance is at most the ceiling of its own
//! observation time, and the ceiling grows with observation time. So a live
//! limited row observed at `t` has an instance at least that of every row
//! observed before `t`, and wins any tie on component 2. A newer limited
//! reading is therefore never hidden by an older reading of the same window,
//! even when the limited reading has no reset time (a 429 without reset
//! headers) and the older one does. The previous rule gave such a row
//! instance -1, so an older `ok` row with a reset time kept winning and the
//! dashboard showed a limited account as available.
//!
//! The delayed-batch guard still holds: a reading of the previous window
//! instance resets at least one bucket before the current instance, and the
//! current instance's readings are observed after that reset, so their
//! ceiling and their reset bucket both exceed the old reading's instance.
//!
//! The price of the ceiling is bounded. A live limited row observed at `t`
//! outranks a later reading that is not live limited only when that
//! reading's reset falls before `E = (floor(t / bucket_ms) + 1) * bucket_ms`,
//! the end of the bucket in which the limited row was observed (that reading
//! has itself rolled over by `E`), or when it has no reset at all and is not
//! an idle reading observed at or after `E` (AL44). Every later reading
//! whose reset is at or after `E` outranks the limited row, and so does
//! every later idle reading observed at or after `E`; every reading of the
//! next window instance has such a reset, and every newer live limited
//! reading outranks it too. What this costs is a limit that lifts without a
//! reset: the later `ok` readings of that instance stay hidden until it
//! resets.

use std::cmp::{Ordering, Reverse};

use crate::model::{CredentialFacts, LimitSource, WindowStatus, WindowValues};

/// The instance of a row of a periodic kind that carries no reset time and is
/// neither live limited nor idle ([`is_idle`]): below every real instance, so
/// such a row never replaces one that has a reset time or is live limited.
pub const NO_INSTANCE: i64 = i64::MIN;

/// How far in the receiving database's future a corrected `observed_at` may
/// lie before the observation is flagged `future_skew` and kept out of the
/// latest rows (spec § Clock skew, "Future rows are held back").
pub const FUTURE_SKEW_TOLERANCE_MS: i64 = 60_000;

/// Whether an observation observed at `observed_at_ms` (skew-corrected) is
/// too far in the future of a database whose clock reads `now_ms` to become a
/// latest row. Such a row is stored in history with `future_skew = 1` and is
/// never a merge candidate.
pub fn is_future_skewed(observed_at_ms: i64, now_ms: i64) -> bool {
    observed_at_ms.saturating_sub(now_ms) > FUTURE_SKEW_TOLERANCE_MS
}

/// A clock skew at or below this magnitude is not corrected (spec § Clock
/// skew, "Both sides apply the same correction": only `|skew| > 2 s`).
pub const SKEW_CORRECTION_THRESHOLD_MS: i64 = 2_000;

/// The correction a database applies for a device whose clock skew (this
/// database's clock minus the device's) is `clock_skew_ms`: the skew itself
/// above [`SKEW_CORRECTION_THRESHOLD_MS`], else `0`. The server applies it to
/// an ingested observation (milestone AL15) and a device to its own
/// observations with the skew the server acknowledged for them (milestone
/// AL16), so both sides compute the same corrected times.
pub fn skew_correction(clock_skew_ms: i64) -> i64 {
    if clock_skew_ms.saturating_abs() > SKEW_CORRECTION_THRESHOLD_MS {
        clock_skew_ms
    } else {
        0
    }
}

/// Whether a row is *live limited*: the provider said the window is limited,
/// and did not also say that the limit had already reset when it was
/// observed. A limited row whose reset time is at or before its observation
/// time is a stale reading of an instance that had already rolled over, and
/// is ordered like any other row with a reset time.
pub fn is_live_limited(values: &WindowValues) -> bool {
    values.status == WindowStatus::Limited
        && values.reset_at_ms.is_none_or(|reset_at_ms| reset_at_ms > values.observed_at_ms)
}

/// Component 1 of the merge key: the window instance a row belongs to. See
/// the module documentation for the rule and why it is shaped this way.
pub fn instance(values: &WindowValues) -> i64 {
    let Some(bucket_ms) = values.window_kind.bucket_ms() else {
        return 0;
    };
    // `div_euclid` floors, so times before the epoch bucket consistently.
    let ceiling = values.observed_at_ms.div_euclid(bucket_ms).saturating_add(1);
    if is_live_limited(values) {
        return ceiling;
    }
    match values.reset_at_ms {
        Some(reset_at_ms) => reset_at_ms.div_euclid(bucket_ms).min(ceiling),
        // An idle reading (milestone AL44): nothing used and no reset time,
        // the provider's answer while no instance of the window is open (the
        // Claude usage API's `{"utilization": 0.0, "resets_at": null}`). It
        // takes its observation's own bucket, one below the ceiling: every
        // instance that had already reset when it was observed is at most
        // that bucket, so the idle reading replaces a rolled-over row on
        // component 2; an instance still running in a later bucket, and a
        // live limited row within its own bucket, keep their row.
        None if is_idle(values) => ceiling.saturating_sub(1),
        None => NO_INSTANCE,
    }
}

/// Whether a row reads as an idle window: a reading of the provider's own
/// usage API ([`LimitSource::ProviderApi`]) that is not limited, has
/// `used_percent` exactly 0, and no reset time.
///
/// Only the usage API's answer says that no instance of the window is open:
/// it states a reset whenever one is. A header, a page or an agent's screen
/// may state no reset for a window that is running (the Grok page never
/// states one), so their 0 % is an ordinary reading without a reset
/// ([`NO_INSTANCE`]). Were it idle, it would outrank every later reading of
/// that source with a share, however much newer: an idle row ranks above
/// [`NO_INSTANCE`] at any age. No key can do better, since a row without a
/// reset may not outrank a running row with one, while an idle row must
/// outrank a rolled-over one: ordering a newer share above an older idle row
/// as well would make the order cyclic.
pub fn is_idle(values: &WindowValues) -> bool {
    values.source == LimitSource::ProviderApi
        && values.status != WindowStatus::Limited
        && values.reset_at_ms.is_none()
        && values.used_percent == Some(0.0)
}

/// The merge key of one window row; the greatest key is the latest row.
/// Field order is comparison order (derived `Ord` is lexicographic).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct MergeKey<'a> {
    /// Component 1: [`instance`].
    pub instance: i64,
    /// Component 2: the corrected observation time.
    pub observed_at_ms: i64,
    /// Component 3: [`crate::model::LimitSource::merge_rank`].
    pub source_rank: u8,
    /// Component 4: the smaller device id wins.
    pub device_id: Reverse<&'a str>,
    /// Component 5: the smaller observation id wins.
    pub observation_id: Reverse<&'a str>,
}

/// The merge key of a window row (spec merge rule).
pub fn merge_key(values: &WindowValues) -> MergeKey<'_> {
    MergeKey {
        instance: instance(values),
        observed_at_ms: values.observed_at_ms,
        source_rank: values.source.merge_rank(),
        device_id: Reverse(values.device_id.as_str()),
        observation_id: Reverse(values.observation_id.as_str()),
    }
}

/// Whether `incoming` replaces `current` as the latest row of their window:
/// its key is strictly greater. A row never replaces itself.
pub fn replaces(current: &WindowValues, incoming: &WindowValues) -> bool {
    merge_key(incoming).cmp(&merge_key(current)) == Ordering::Greater
}

/// The latest of `candidates` (rows of one window, `future_skew` rows already
/// excluded), or `None` for an empty set.
pub fn latest<'a, I>(candidates: I) -> Option<&'a WindowValues>
where
    I: IntoIterator<Item = &'a WindowValues>,
{
    candidates.into_iter().max_by(|a, b| merge_key(a).cmp(&merge_key(b)))
}

/// The merge key of a credential-facts row: the window rule without the
/// instance component (facts have no reset time).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FactsKey<'a> {
    /// The corrected observation time.
    pub observed_at_ms: i64,
    /// [`crate::model::LimitSource::merge_rank`].
    pub source_rank: u8,
    /// The smaller device id wins.
    pub device_id: Reverse<&'a str>,
    /// The smaller observation id wins.
    pub observation_id: Reverse<&'a str>,
}

/// The merge key of a credential-facts row.
pub fn facts_key(facts: &CredentialFacts) -> FactsKey<'_> {
    FactsKey {
        observed_at_ms: facts.observed_at_ms,
        source_rank: facts.source.merge_rank(),
        device_id: Reverse(facts.device_id.as_str()),
        observation_id: Reverse(facts.observation_id.as_str()),
    }
}

/// Whether `incoming` facts replace `current` facts of the same account and
/// device.
pub fn facts_replace(current: &CredentialFacts, incoming: &CredentialFacts) -> bool {
    facts_key(incoming) > facts_key(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LimitProvider, ObservationId, WindowKind};
    use proptest::prelude::*;

    const HOUR_MS: i64 = 3_600_000;
    const FIVE_HOURS_MS: i64 = 5 * HOUR_MS;

    /// A rolling_5h row with invented identifiers.
    fn row(
        status: WindowStatus,
        reset_at_ms: Option<i64>,
        observed_at_ms: i64,
        source: LimitSource,
        device_id: &str,
        id_seed: &str,
    ) -> WindowValues {
        WindowValues {
            account_id: "claude:work-a".into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: None,
            used_percent: Some(40.0),
            used: None,
            limit_value: None,
            unit: None,
            status,
            reset_at_ms,
            window_seconds: Some(18_000),
            observed_at_ms,
            source,
            source_detail: None,
            device_id: device_id.into(),
            observation_id: ObservationId::derived(observed_at_ms.max(0), id_seed.as_bytes()),
        }
    }

    fn ok(reset_at_ms: Option<i64>, observed_at_ms: i64, seed: &str) -> WindowValues {
        row(
            WindowStatus::Ok,
            reset_at_ms,
            observed_at_ms,
            LimitSource::ProxyHeader,
            "dev-a",
            seed,
        )
    }

    fn limited(reset_at_ms: Option<i64>, observed_at_ms: i64, seed: &str) -> WindowValues {
        row(
            WindowStatus::Limited,
            reset_at_ms,
            observed_at_ms,
            LimitSource::ProxyHeader,
            "dev-a",
            seed,
        )
    }

    /// The store's incremental rule: keep the current row unless the incoming
    /// one's key is greater.
    fn fold<'a>(rows: impl IntoIterator<Item = &'a WindowValues>) -> Option<&'a WindowValues> {
        let mut current: Option<&WindowValues> = None;
        for incoming in rows {
            current = match current {
                Some(current) if !replaces(current, incoming) => Some(current),
                _ => Some(incoming),
            };
        }
        current
    }

    fn permutations<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
        if items.len() <= 1 {
            return vec![items.to_vec()];
        }
        let mut out = Vec::new();
        for index in 0..items.len() {
            let mut rest = items.to_vec();
            let head = rest.remove(index);
            for mut tail in permutations(&rest) {
                tail.insert(0, head.clone());
                out.push(tail);
            }
        }
        out
    }

    #[test]
    fn test_merge_key_prefers_newer_window_instance_over_later_observation() {
        // The current instance resets at T; a delayed reading of the previous
        // instance (reset one period earlier) arrives with a later
        // observed_at, as a skewed or late batch from an offline executor.
        let t = 100 * FIVE_HOURS_MS + 2 * HOUR_MS;
        let current = ok(Some(t), t - HOUR_MS, "current");
        let delayed = ok(Some(t - FIVE_HOURS_MS), t - HOUR_MS / 2, "delayed");
        assert!(
            delayed.observed_at_ms > current.observed_at_ms,
            "fixture: delayed is later"
        );
        assert!(
            !replaces(&current, &delayed),
            "the previous instance never wins"
        );
        assert!(
            replaces(&delayed, &current),
            "the current instance replaces it"
        );

        // Within one instance the later observation wins.
        let later = ok(Some(t), t - HOUR_MS / 4, "later");
        assert!(replaces(&current, &later));
        assert!(!replaces(&later, &current));

        // Equal times fall to source rank …
        let api = row(
            WindowStatus::Ok,
            Some(t),
            t - HOUR_MS,
            LimitSource::ProviderApi,
            "dev-z",
            "api",
        );
        assert!(
            replaces(&current, &api),
            "provider_api outranks proxy_header"
        );
        assert!(!replaces(&api, &current));

        // … then the smaller device id …
        let dev_b = row(
            WindowStatus::Ok,
            Some(t),
            t - HOUR_MS,
            LimitSource::ProxyHeader,
            "dev-b",
            "b",
        );
        assert!(!replaces(&current, &dev_b), "dev-a < dev-b, so dev-a stays");
        assert!(replaces(&dev_b, &current));

        // … then the smaller observation id.
        let twin = row(
            WindowStatus::Ok,
            Some(t),
            t - HOUR_MS,
            LimitSource::ProxyHeader,
            "dev-a",
            "twin",
        );
        let (small, large) = if twin.observation_id < current.observation_id {
            (&twin, &current)
        } else {
            (&current, &twin)
        };
        assert!(replaces(large, small));
        assert!(!replaces(small, large));
        assert!(!replaces(&current, &current), "a row never replaces itself");
    }

    #[test]
    fn test_merge_key_resolves_the_al0_non_transitive_counterexample() {
        // A, B and C of one rolling_5h window, resets 0 s, 100 s and 200 s
        // after a bucket boundary, observed in the order C, B, A.
        let base = 40 * FIVE_HOURS_MS;
        let a = ok(Some(base), base - 1_000, "A");
        let b = ok(Some(base + 100_000), base - 2_000, "B");
        let c = ok(Some(base + 200_000), base - 3_000, "C");
        let rows = [a.clone(), b.clone(), c.clone()];
        let winners: Vec<String> = permutations(&rows)
            .iter()
            .map(|order| fold(order.iter()).expect("non-empty").observation_id.to_string())
            .collect();
        assert_eq!(winners.len(), 6);
        assert!(
            winners.iter().all(|winner| winner == &winners[0]),
            "{winners:?}"
        );
        assert_eq!(
            latest(rows.iter()).map(|w| &w.observation_id),
            Some(&a.observation_id)
        );

        // Non-vacuity: the AL0 rule (compare resets only when they differ by
        // more than 120 s, otherwise the later observation wins) is
        // order-dependent on the same rows.
        let al0_replaces = |current: &WindowValues, incoming: &WindowValues| match (
            current.reset_at_ms,
            incoming.reset_at_ms,
        ) {
            (Some(x), Some(y)) if x.abs_diff(y) > 120_000 => y > x,
            _ => incoming.observed_at_ms > current.observed_at_ms,
        };
        let al0_winners: std::collections::BTreeSet<String> = permutations(&rows)
            .iter()
            .map(|order| {
                let mut current = &order[0];
                for incoming in &order[1..] {
                    if al0_replaces(current, incoming) {
                        current = incoming;
                    }
                }
                current.observation_id.to_string()
            })
            .collect();
        assert!(
            al0_winners.len() > 1,
            "the AL0 rule should disagree across orders"
        );
    }

    #[test]
    fn test_merge_key_newer_limited_without_reset_replaces_older_ok_with_reset() {
        // An ok reading with a reset time, then a 429 that says the window
        // is limited but gives no reset time.
        let t = 70 * FIVE_HOURS_MS + 3 * HOUR_MS;
        let older_ok = ok(Some(t + 2 * HOUR_MS), t, "ok");
        let newer_limited = limited(None, t + 10 * 60_000, "429");
        assert!(replaces(&older_ok, &newer_limited));
        assert!(!replaces(&newer_limited, &older_ok));
        for order in permutations(&[older_ok.clone(), newer_limited.clone()]) {
            assert_eq!(fold(order.iter()), Some(&newer_limited));
        }

        // The same holds for every kind with a fixed period, whichever bucket
        // the older row's reset falls in.
        for kind in [
            WindowKind::PerMinute,
            WindowKind::Rolling5h,
            WindowKind::Daily,
            WindowKind::Weekly,
            WindowKind::Monthly,
        ] {
            let bucket = kind.bucket_ms().expect("periodic");
            for reset_offset in [1, bucket / 3, bucket - 1, bucket] {
                let mut old = older_ok.clone();
                old.window_kind = kind;
                old.reset_at_ms = Some(old.observed_at_ms + reset_offset);
                let mut new = newer_limited.clone();
                new.window_kind = kind;
                new.observed_at_ms = old.observed_at_ms + 1;
                assert!(replaces(&old, &new), "{kind}: offset {reset_offset}");
            }
        }
    }

    #[test]
    fn test_merge_key_newer_limited_is_not_hidden_by_older_rows_of_a_later_reset_bucket() {
        // The reset times of one instance straddle a bucket boundary (a
        // relative reset converted on two clocks): the older ok row's reset is
        // in the later bucket, the newer limited row's in the earlier one.
        let boundary = 90 * FIVE_HOURS_MS;
        let older_ok = ok(Some(boundary + 5_000), boundary - HOUR_MS, "ok");
        let newer_limited = limited(Some(boundary - 5_000), boundary - HOUR_MS + 60_000, "lim");
        assert!(replaces(&older_ok, &newer_limited));
        assert!(!replaces(&newer_limited, &older_ok));
    }

    #[test]
    fn test_merge_key_live_limited_row_yields_to_the_next_instance_and_later_buckets() {
        let t = 50 * FIVE_HOURS_MS + HOUR_MS; // one hour into a bucket
        let limited_no_reset = limited(None, t, "429");
        let bucket_end = 51 * FIVE_HOURS_MS;

        // A later ok reading of the same instance whose reset is past the end
        // of the limited row's bucket replaces it.
        let later_ok = ok(Some(bucket_end + HOUR_MS), t + HOUR_MS, "later");
        assert!(replaces(&limited_no_reset, &later_ok));

        // A later ok reading whose reset lies before that bucket end does not:
        // this is the bounded price of the rule, and that reading has rolled
        // over by the bucket end.
        let masked = ok(Some(bucket_end - HOUR_MS), t + HOUR_MS, "masked");
        assert!(!replaces(&limited_no_reset, &masked));

        // Every reading observed at or after the bucket end replaces it.
        let after_end = ok(Some(bucket_end + 4 * HOUR_MS), bucket_end, "after");
        assert!(replaces(&limited_no_reset, &after_end));

        // A newer limited reading without reset replaces an older one.
        let newer_429 = limited(None, t + 1, "429-b");
        assert!(replaces(&limited_no_reset, &newer_429));

        // A non-limited row without a reset never replaces a row that has one.
        let no_reset_ok = ok(None, t + 2 * HOUR_MS, "no-reset");
        assert!(!replaces(&later_ok, &no_reset_ok));
        assert_eq!(instance(&no_reset_ok), NO_INSTANCE);

        // A limited row whose reset had already passed when observed is a
        // stale reading and is ordered by its reset like any other row.
        let stale_limited = limited(Some(t - 10 * HOUR_MS), t + 3 * HOUR_MS, "stale");
        assert!(!is_live_limited(&stale_limited));
        assert!(!replaces(&later_ok, &stale_limited));
    }

    /// A rolling_5h reading of nothing used with no reset time: the window
    /// is idle (no instance is open), as the Claude usage API answers
    /// `{"utilization": 0.0, "resets_at": null}` between windows.
    fn idle(observed_at_ms: i64, seed: &str) -> WindowValues {
        WindowValues {
            used_percent: Some(0.0),
            source: LimitSource::ProviderApi,
            ..ok(None, observed_at_ms, seed)
        }
    }

    /// A 0 % reading without a reset from a source other than the usage API
    /// is not idle: a page that never states a reset (Grok's) reads 0 % at
    /// the start of a window, and a later reading of it with a share must
    /// replace that row. Were it idle, the 0 % row would outrank every later
    /// share of that source for good (the review of AL44; the AL18 prune
    /// test's six weekly rows, the first at 0 %, showed it).
    #[test]
    fn test_al44_a_zero_share_from_a_header_or_page_is_not_idle() {
        let t = 60 * FIVE_HOURS_MS + HOUR_MS;
        for source in LimitSource::ALL {
            let zero = WindowValues {
                used_percent: Some(0.0),
                source: *source,
                ..ok(None, t, "zero")
            };
            let later_share = WindowValues {
                source: *source,
                ..ok(None, t + 20 * FIVE_HOURS_MS, "later-share")
            };
            let idle = *source == LimitSource::ProviderApi;
            assert_eq!(is_idle(&zero), idle, "{source:?}");
            assert_eq!(
                instance(&zero),
                if idle {
                    t.div_euclid(FIVE_HOURS_MS)
                } else {
                    NO_INSTANCE
                },
                "{source:?}"
            );
            if !idle {
                assert!(replaces(&zero, &later_share), "{source:?}");
                assert!(!replaces(&later_share, &zero), "{source:?}");
            }
        }
    }

    #[test]
    fn test_al44_an_idle_reading_replaces_a_rolled_over_row_but_no_live_window() {
        // A reading with a reset two hours after it was observed; the window
        // then rolled over, and a refresh an hour after the reset reads it
        // idle. Before AL44 the idle reading took `NO_INSTANCE` and never
        // replaced the rolled-over row, so the row stayed "reset since" (and
        // aged into stale) whatever a refresh read.
        let t = 60 * FIVE_HOURS_MS + HOUR_MS;
        let reset = t + 2 * HOUR_MS;
        let rolled = ok(Some(reset), t, "rolled");
        let after_reset = idle(reset + HOUR_MS, "idle-after");
        assert!(replaces(&rolled, &after_reset));
        assert!(!replaces(&after_reset, &rolled));
        for order in permutations(&[rolled.clone(), after_reset.clone()]) {
            assert_eq!(fold(order.iter()), Some(&after_reset));
        }
        // Its instance is its observation's own bucket, one below the ceiling.
        assert_eq!(
            instance(&after_reset),
            (reset + HOUR_MS).div_euclid(FIVE_HOURS_MS)
        );

        // A delayed idle reading observed before the stored row does not
        // replace it (the delayed-batch guard).
        let delayed = idle(t - HOUR_MS, "idle-delayed");
        assert!(!replaces(&rolled, &delayed));

        // A running window whose reset falls in a later bucket than the idle
        // reading's observation keeps its row until that bucket.
        let boundary = 61 * FIVE_HOURS_MS;
        let running = ok(Some(boundary + HOUR_MS), boundary - 2 * HOUR_MS, "running");
        assert!(!replaces(&running, &idle(boundary - HOUR_MS, "idle-early")));

        // A live limited row holds through its own bucket: an idle reading
        // does not lift a limit before the bucket ends.
        let held = limited(Some(boundary + HOUR_MS), boundary - 2 * HOUR_MS, "held");
        assert!(!replaces(&held, &idle(boundary - HOUR_MS, "idle-held")));
        assert!(replaces(
            &held,
            &idle(boundary + 2 * HOUR_MS, "idle-after-held")
        ));

        // Negative control: a share above 0 with no reset is still
        // `NO_INSTANCE` (a source that states no reset never hides one).
        assert_eq!(instance(&ok(None, reset + HOUR_MS, "share")), NO_INSTANCE);
        assert!(!replaces(&rolled, &ok(None, reset + HOUR_MS, "share")));
    }

    /// Idle against idle orders by observation time; idle against a share
    /// with no reset time (`NO_INSTANCE`) always ranks the idle row higher,
    /// in whichever order they were observed, as a row with a reset does
    /// (AL44). Both orders are total: folding in any order picks one row.
    #[test]
    fn test_al44_idle_orders_against_idle_and_a_share_without_reset() {
        let t = 60 * FIVE_HOURS_MS + HOUR_MS;
        let first = idle(t, "idle-first");
        let second = idle(t + 6 * HOUR_MS, "idle-second");
        assert!(replaces(&first, &second));
        assert!(!replaces(&second, &first));
        let same_time = idle(t, "idle-same-time");
        assert_ne!(replaces(&first, &same_time), replaces(&same_time, &first));

        let older_share = ok(None, t - HOUR_MS, "share-older");
        let newer_share = ok(None, t + HOUR_MS, "share-newer");
        assert!(replaces(&older_share, &first));
        assert!(!replaces(&first, &newer_share));
        for order in permutations(&[first.clone(), second.clone(), newer_share.clone()]) {
            assert_eq!(fold(order.iter()), Some(&second));
        }
        // A reading with no share at all is not idle.
        let no_share = WindowValues {
            used_percent: None,
            ..ok(None, t, "no-share")
        };
        assert!(!is_idle(&no_share));
        assert_eq!(instance(&no_share), NO_INSTANCE);
    }

    #[test]
    fn kinds_without_a_period_order_by_observation_time() {
        let mut credits_old = ok(Some(5), 1_000, "old");
        credits_old.window_kind = WindowKind::Credits;
        let mut credits_new = ok(None, 2_000, "new");
        credits_new.window_kind = WindowKind::Credits;
        assert_eq!(instance(&credits_old), 0);
        assert!(replaces(&credits_old, &credits_new));
    }

    #[test]
    fn future_skew_tolerance_is_sixty_seconds() {
        assert!(!is_future_skewed(1_060_000, 1_000_000));
        assert!(is_future_skewed(1_060_001, 1_000_000));
        assert!(!is_future_skewed(i64::MIN, i64::MAX));
    }

    /// A generated row of one window: kind, optional reset, status, time,
    /// source, device and future-skew flag, with times drawn from a small
    /// range so equal `observed_at` values and shared buckets are common.
    fn arb_row(kind: WindowKind) -> impl Strategy<Value = (WindowValues, bool)> {
        (
            prop::option::of(0i64..12),
            prop::sample::select(WindowStatus::ALL.to_vec()),
            0i64..12,
            prop::sample::select(LimitSource::ALL.to_vec()),
            prop::sample::select(vec!["dev-a", "dev-b", "dev-c"]),
            any::<u64>(),
            prop::bool::weighted(0.2),
            // 0 % makes idle rows (AL44) common; `None` is a reading with
            // no share.
            prop::sample::select(vec![Some(0.0), Some(40.0), None]),
        )
            .prop_map(
                move |(reset, status, observed, source, device, seed, future, used)| {
                    // Steps of a fifth of the bucket (or of a minute) put several
                    // rows in one bucket and some across boundaries.
                    let step = kind.bucket_ms().unwrap_or(60_000) / 5;
                    let mut values = row(
                        status,
                        reset.map(|r| r * step),
                        observed * step,
                        source,
                        device,
                        &seed.to_string(),
                    );
                    values.window_kind = kind;
                    values.used_percent = used;
                    (values, future)
                },
            )
    }

    fn arb_window() -> impl Strategy<Value = Vec<(WindowValues, bool)>> {
        prop::sample::select(WindowKind::ALL.to_vec())
            .prop_flat_map(|kind| prop::collection::vec(arb_row(kind), 1..6))
            // Unique observation ids, as in production.
            .prop_map(|rows| {
                rows.into_iter()
                    .enumerate()
                    .map(|(index, (mut values, future))| {
                        let seed = format!("{index}-{}", values.observation_id);
                        values.observation_id =
                            ObservationId::derived(values.observed_at_ms, seed.as_bytes());
                        (values, future)
                    })
                    .collect()
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn test_merge_key_is_order_independent(rows in arb_window()) {
            // future_skew rows are not candidates.
            let candidates: Vec<WindowValues> =
                rows.iter().filter(|(_, future)| !future).map(|(v, _)| v.clone()).collect();
            let expected = latest(candidates.iter()).map(|w| w.observation_id.clone());
            for order in permutations(&candidates) {
                let winner = fold(order.iter()).map(|w| w.observation_id.clone());
                prop_assert_eq!(&winner, &expected);
            }
        }

        #[test]
        fn test_merge_key_newer_live_limited_row_is_never_hidden(rows in arb_window()) {
            let candidates: Vec<WindowValues> = rows.into_iter().map(|(v, _)| v).collect();
            let winner = latest(candidates.iter()).expect("non-empty");
            for row in &candidates {
                if is_live_limited(row) && row.observed_at_ms > winner.observed_at_ms {
                    prop_assert!(
                        false,
                        "a live limited row observed at {} lost to a row observed at {}",
                        row.observed_at_ms,
                        winner.observed_at_ms
                    );
                }
            }
        }

        /// The bounded cost stated in the module documentation and the spec,
        /// exactly: against a later reading, a live limited row `L` of a
        /// periodic kind loses when that reading is live limited or resets
        /// at or after `E`, and wins otherwise.
        #[test]
        fn test_merge_key_live_limited_cost_is_exactly_bounded(rows in arb_window()) {
            let candidates: Vec<WindowValues> = rows.into_iter().map(|(v, _)| v).collect();
            for limited_row in candidates.iter().filter(|row| is_live_limited(row)) {
                let Some(bucket_ms) = limited_row.window_kind.bucket_ms() else {
                    continue;
                };
                let end = (limited_row.observed_at_ms.div_euclid(bucket_ms) + 1) * bucket_ms;
                for later in candidates
                    .iter()
                    .filter(|row| row.observed_at_ms > limited_row.observed_at_ms)
                {
                    // An idle reading (AL44) takes its observation's own
                    // bucket, so it wins once it is observed at or after `E`.
                    let later_wins = is_live_limited(later)
                        || later.reset_at_ms.is_some_and(|reset_at_ms| reset_at_ms >= end)
                        || (is_idle(later) && later.observed_at_ms >= end);
                    prop_assert_eq!(
                        replaces(limited_row, later),
                        later_wins,
                        "limited {:?} vs later {:?}",
                        limited_row,
                        later
                    );
                }
            }
        }

        /// The idle instance (AL44), exactly: against a row `R` observed
        /// after it, an idle row `I` of a periodic kind wins only when `R`
        /// is neither live limited nor idle and either states no reset
        /// (`NO_INSTANCE`) or resets in a bucket before the one `I` was
        /// observed in. So a delayed idle reading never hides a newer live
        /// limited row, a newer idle row, or a newer row of a window still
        /// open (by its own reset) when the idle reading was taken.
        #[test]
        fn test_merge_key_idle_row_against_a_later_row_is_exactly_bounded(rows in arb_window()) {
            let candidates: Vec<WindowValues> = rows.into_iter().map(|(v, _)| v).collect();
            for idle_row in candidates.iter().filter(|row| is_idle(row)) {
                let Some(bucket_ms) = idle_row.window_kind.bucket_ms() else {
                    continue;
                };
                let idle_bucket = idle_row.observed_at_ms.div_euclid(bucket_ms);
                for later in candidates
                    .iter()
                    .filter(|row| row.observed_at_ms > idle_row.observed_at_ms)
                {
                    let idle_wins = !is_live_limited(later)
                        && !is_idle(later)
                        && later.reset_at_ms.is_none_or(|reset_at_ms| {
                            reset_at_ms.div_euclid(bucket_ms) < idle_bucket
                        });
                    prop_assert_eq!(
                        replaces(later, idle_row),
                        idle_wins,
                        "idle {:?} vs later {:?}",
                        idle_row,
                        later
                    );
                }
            }
        }
    }
}
