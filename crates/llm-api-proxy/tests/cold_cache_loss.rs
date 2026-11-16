// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cold Cache Loss (LSM4): LOSS-T-9 .. LOSS-T-12 of `specs/Loss-Metrics.md`.
//!
//! Mocks: none. Every turn goes through the real [`AccountCacheLedger`]
//! (`record_at`: the same recording path as `record`, with the completion time
//! given because a cache lifetime is minutes to an hour and the test cannot
//! wait), from a real Anthropic-shaped request body and a real usage-bearing
//! response body, with the real account tracker deciding which turns switched
//! accounts. The real classifier and the real exposition writer then read
//! the ledger. Rebuild tests persist the ledger to a real JSONL file and read
//! it back.
//!
//! The clock of every fixture starts at 2026-11-15T10:00:00Z. Token counts are
//! chosen so every expected loss is hand-computable with the ratios read 0.1,
//! 5-minute write 1.25 and 1-hour write 2.0:
//!
//! - 10,000 tokens, 5-minute write: 10000 * 1.25 - 10000 * 0.1 = 11,500
//! - 20,000 tokens, 1-hour write: 20000 * 2.0 - 20000 * 0.1 = 38,000
//! - 8,000 tokens, 5-minute write: 8000 * 1.25 - 8000 * 0.1 = 9,200

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, Utc};
use llm_api_proxy::{
    account_cache::{
        AccountCacheLedger, AccountCacheLedgerEntry, ObservedExchange, ResolvedCredential,
    },
    admin::PrometheusText,
    cold_cache_loss::{
        CacheLifetimeTable, CacheTier, ColdCacheLossSnapshot, ColdCacheLossTracker, ColdCause,
        NotLossReason, TurnClass, read_ledger_file,
    },
    remote::observability::render_cold_cache_loss,
};
use serde_json::json;

const MESSAGES: &str = "/v1/messages";
/// A path no dialect recognises: the provider, and so the lifetime, is not known.
const UNRECOGNISED: &str = "/v1/something-else";

fn t0() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-15T10:00:00Z")
        .expect("fixed instant")
        .with_timezone(&Utc)
}

/// A request whose cacheable prefix is the system block plus `files` file
/// blocks. The last block is the question, which a follow-up changes without
/// changing the prefix (the ledger fingerprints through the second-to-last
/// block).
fn request(files: usize, question: &str) -> Vec<u8> {
    let mut content: Vec<_> = (0..files)
        .map(|index| json!({"type": "text", "text": format!("contents of file number {index}")}))
        .collect();
    content.push(json!({"type": "text", "text": question}));
    serde_json::to_vec(&json!({
        "model": "claude-opus-4-7",
        "system": [{"type": "text", "text": "You are a careful coding agent."}],
        "messages": [{"role": "user", "content": content}],
    }))
    .expect("request json")
}

/// A response whose usage reports `read` cache-read tokens and cache writes in
/// each lifetime tier.
fn response(read: u64, write_5m: u64, write_1h: u64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "type": "message",
        "usage": {
            "input_tokens": 40,
            "cache_read_input_tokens": read,
            "cache_creation_input_tokens": write_5m + write_1h,
            "cache_creation": {
                "ephemeral_5m_input_tokens": write_5m,
                "ephemeral_1h_input_tokens": write_1h,
            },
            "output_tokens": 50,
        },
    }))
    .expect("response json")
}

/// One recorded exchange.
struct Turn<'a> {
    session: &'a str,
    account: &'a str,
    path: &'a str,
    at_secs: i64,
    status: u16,
    request: Vec<u8>,
    response: Vec<u8>,
}

impl<'a> Turn<'a> {
    fn ok(
        session: &'a str,
        account: &'a str,
        at_secs: i64,
        request: Vec<u8>,
        response: Vec<u8>,
    ) -> Self {
        Self {
            session,
            account,
            path: MESSAGES,
            at_secs,
            status: 200,
            request,
            response,
        }
    }

    fn on_path(mut self, path: &'a str) -> Self {
        self.path = path;
        self
    }

    fn with_status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }
}

fn record(ledger: &AccountCacheLedger, turn: &Turn<'_>) -> AccountCacheLedgerEntry {
    let credential = ResolvedCredential::resolve(None, Some(turn.account), &[]);
    ledger
        .record_at(
            ObservedExchange {
                session_id: turn.session,
                credential: &credential,
                origin_host: "api.anthropic.com",
                method: "POST",
                path: turn.path,
                status: turn.status,
                request_body: &turn.request,
                response_body: &turn.response,
                retry_after: None,
                latency_ms: 0,
            },
            t0() + Duration::seconds(turn.at_secs),
        )
        .expect("record exchange")
}

const MIN: i64 = 60;

/// The recorded fixture: every cause and every non-loss class. Returns the
/// turns in completion order.
fn fixture() -> Vec<Turn<'static>> {
    vec![
        // first-turn: the first served turn of a session is no loss.
        Turn::ok(
            "s-gap",
            "acct-a",
            0,
            request(2, "q1"),
            response(0, 10_000, 0),
        ),
        // gap (5m tier): resumed 6 minutes later (> 5), same prefix, read
        // nothing, rewrote 10,000 tokens. Loss 11,500.
        Turn::ok(
            "s-gap",
            "acct-a",
            6 * MIN,
            request(2, "q2"),
            response(0, 10_000, 0),
        ),
        // in-lifetime read: 1 minute later, the same prefix is read. No loss.
        Turn::ok(
            "s-gap",
            "acct-a",
            7 * MIN,
            request(2, "q3"),
            response(10_000, 0, 0),
        ),
        // new-prefix: a new file is appended before the question, so the
        // prefix differs. The cache was lost to expiry (gap 10 min) but the
        // prefix would not have been read anyway: no loss.
        Turn::ok(
            "s-new",
            "acct-a",
            0,
            request(2, "q1"),
            response(0, 5_000, 0),
        ),
        Turn::ok(
            "s-new",
            "acct-a",
            10 * MIN,
            request(3, "q2"),
            response(0, 6_000, 0),
        ),
        // gap (1h tier): 70 minutes (> 60) after a 1-hour write. Loss 38,000.
        Turn::ok(
            "s-1h",
            "acct-b",
            0,
            request(2, "q1"),
            response(0, 0, 20_000),
        ),
        Turn::ok(
            "s-1h",
            "acct-b",
            70 * MIN,
            request(2, "q2"),
            response(0, 0, 20_000),
        ),
        // unknown (inside lifetime, still cold): 30 minutes after a 1-hour
        // write is inside the 1-hour lifetime, yet nothing was read. The
        // ledger cannot explain it, so it is `unknown` and not `gap`. (Under
        // the 5-minute lifetime it would be a `gap`: LOSS-MUT-6.)
        Turn::ok(
            "s-inside",
            "acct-b",
            0,
            request(2, "q1"),
            response(0, 0, 20_000),
        ),
        Turn::ok(
            "s-inside",
            "acct-b",
            30 * MIN,
            request(2, "q2"),
            response(0, 0, 20_000),
        ),
        // unknown (lifetime not configured): a path no dialect recognises has
        // no provider, so no lifetime. 8,000 tokens, loss 9,200.
        Turn::ok(
            "s-nolife",
            "acct-c",
            0,
            request(2, "q1"),
            response(0, 8_000, 0),
        )
        .on_path(UNRECOGNISED),
        Turn::ok(
            "s-nolife",
            "acct-c",
            2 * MIN,
            request(2, "q2"),
            response(0, 8_000, 0),
        )
        .on_path(UNRECOGNISED),
        // account_switch: the session moves from acct-d to acct-e a minute
        // later with the prefix byte-identical; acct-e holds no cache. The gap
        // (1 min) is inside the lifetime, so only the switch explains it.
        // Loss 9,200, credited to the account that paid, acct-e.
        Turn::ok(
            "s-switch",
            "acct-d",
            0,
            request(2, "q1"),
            response(0, 8_000, 0),
        ),
        Turn::ok(
            "s-switch",
            "acct-e",
            MIN,
            request(2, "q2"),
            response(0, 8_000, 0),
        ),
        // nothing-was-warm: the previous turn wrote and read nothing (below
        // the cache minimum), so this write is first-time creation.
        Turn::ok(
            "s-cold-start",
            "acct-a",
            0,
            request(2, "q1"),
            response(0, 0, 0),
        ),
        Turn::ok(
            "s-cold-start",
            "acct-a",
            20 * MIN,
            request(2, "q2"),
            response(0, 10_000, 0),
        ),
        // not-served: a throttled turn reaches no cache and is no loss.
        Turn::ok(
            "s-throttled",
            "acct-a",
            0,
            request(2, "q1"),
            response(0, 10_000, 0),
        ),
        Turn::ok(
            "s-throttled",
            "acct-a",
            30 * MIN,
            request(2, "q2"),
            br#"{"error":{"type":"rate_limit_error"}}"#.to_vec(),
        )
        .with_status(429),
        // no-cache-write: the same prefix, nothing read, nothing written.
        Turn::ok(
            "s-nowrite",
            "acct-a",
            0,
            request(2, "q1"),
            response(0, 10_000, 0),
        ),
        Turn::ok(
            "s-nowrite",
            "acct-a",
            30 * MIN,
            request(2, "q2"),
            response(0, 0, 0),
        ),
    ]
}

/// Record `turns` in one ledger and classify each, in order.
fn run(
    turns: &[Turn<'_>],
    tracker: &mut ColdCacheLossTracker,
) -> (Vec<AccountCacheLedgerEntry>, Vec<TurnClass>) {
    let ledger = AccountCacheLedger::in_memory();
    let mut entries = Vec::new();
    let mut classes = Vec::new();
    for turn in turns {
        let entry = record(&ledger, turn);
        classes.push(tracker.observe(&entry).expect("observe"));
        entries.push(entry);
    }
    (entries, classes)
}

fn cold(class: &TurnClass) -> Option<(ColdCause, u64, u64)> {
    match class {
        TurnClass::Cold(turn) => Some((turn.cause, turn.write_tokens, turn.loss_milli_equivalents)),
        TurnClass::NotLoss(_) => None,
    }
}

fn not_loss(class: &TurnClass) -> Option<NotLossReason> {
    match class {
        TurnClass::NotLoss(reason) => Some(*reason),
        TurnClass::Cold(_) => None,
    }
}

#[test]
fn test_a_cold_resume_is_a_loss_and_a_new_prefix_is_not() {
    let turns = fixture();
    let mut tracker = ColdCacheLossTracker::new();
    let (_, classes) = run(&turns, &mut tracker);
    let by_index = |index: usize| &classes[index];

    // LOSS-T-9: the 5-minute resume after 6 minutes is a gap loss of 11,500.
    assert_eq!(
        cold(by_index(1)),
        Some((ColdCause::Gap, 10_000, 11_500_000))
    );
    // LOSS-T-11: the in-lifetime read, the new prefix, and the first turn.
    assert_eq!(not_loss(by_index(0)), Some(NotLossReason::FirstTurn));
    assert_eq!(not_loss(by_index(2)), Some(NotLossReason::CacheRead));
    assert_eq!(not_loss(by_index(3)), Some(NotLossReason::FirstTurn));
    assert_eq!(not_loss(by_index(4)), Some(NotLossReason::NewPrefix));
    // The 1-hour tier: gap 70 minutes, loss 38,000.
    assert_eq!(
        cold(by_index(6)),
        Some((ColdCause::Gap, 20_000, 38_000_000))
    );
    // Inside the 1-hour lifetime, yet cold: unknown, never gap.
    assert_eq!(
        cold(by_index(8)),
        Some((ColdCause::Unknown, 20_000, 38_000_000))
    );
    // No configured lifetime for the provider: unknown (LOSS-INV1).
    assert_eq!(
        cold(by_index(10)),
        Some((ColdCause::Unknown, 8_000, 9_200_000))
    );
    // LOSS-T-10: the first turn on a new account after a switch.
    assert_eq!(
        cold(by_index(12)),
        Some((ColdCause::AccountSwitch, 8_000, 9_200_000))
    );
    // The remaining non-loss classes.
    assert_eq!(not_loss(by_index(13)), Some(NotLossReason::FirstTurn));
    assert_eq!(not_loss(by_index(14)), Some(NotLossReason::NothingWasWarm));
    assert_eq!(not_loss(by_index(16)), Some(NotLossReason::NotServed));
    assert_eq!(not_loss(by_index(18)), Some(NotLossReason::NoCacheWrite));

    // Vacuity guard: the fixture really holds every cause and every non-loss
    // class, so the assertions above cannot pass over an empty classifier.
    let causes: BTreeSet<ColdCause> = classes.iter().filter_map(cold).map(|c| c.0).collect();
    assert_eq!(
        causes,
        BTreeSet::from([ColdCause::Gap, ColdCause::AccountSwitch, ColdCause::Unknown])
    );
    let reasons: BTreeSet<String> = classes
        .iter()
        .filter_map(not_loss)
        .map(|reason| format!("{reason:?}"))
        .collect();
    for needed in [
        "FirstTurn",
        "NewPrefix",
        "CacheRead",
        "NothingWasWarm",
        "NotServed",
        "NoCacheWrite",
    ] {
        assert!(
            reasons.contains(needed),
            "fixture lacks non-loss class {needed}: {reasons:?}"
        );
    }
    assert!(
        classes.iter().filter_map(cold).count() >= 5,
        "the fixture must hold several losses"
    );
}

#[test]
fn test_the_loss_equals_the_hand_computed_input_token_equivalents() {
    let mut tracker = ColdCacheLossTracker::new();
    run(&fixture(), &mut tracker);
    let snapshot = tracker.snapshot();
    let find = |account: &str, cause: ColdCause| {
        snapshot
            .series
            .iter()
            .find(|series| series.account == account && series.cause == cause)
            .unwrap_or_else(|| panic!("no series for {account} {cause:?}: {snapshot:?}"))
    };

    // acct-a gap: 10000 * 1.25 - 10000 * 0.1 = 12500 - 1000 = 11500.
    let gap_a = find("acct-a", ColdCause::Gap);
    assert_eq!((gap_a.turns, gap_a.write_tokens), (1, 10_000));
    assert_eq!(gap_a.loss_input_token_equivalents, 11_500.0);
    // acct-b gap (1h): 20000 * 2.0 - 20000 * 0.1 = 40000 - 2000 = 38000.
    let gap_b = find("acct-b", ColdCause::Gap);
    assert_eq!((gap_b.turns, gap_b.write_tokens), (1, 20_000));
    assert_eq!(gap_b.loss_input_token_equivalents, 38_000.0);
    // acct-b unknown (inside the 1h lifetime): also 38000.
    assert_eq!(
        find("acct-b", ColdCause::Unknown).loss_input_token_equivalents,
        38_000.0
    );
    // acct-c unknown (no lifetime): 8000 * 1.25 - 8000 * 0.1 = 10000 - 800 = 9200.
    let unknown_c = find("acct-c", ColdCause::Unknown);
    assert_eq!(unknown_c.loss_input_token_equivalents, 9_200.0);
    // acct-e account_switch: 9200, credited to the account that paid.
    assert_eq!(
        find("acct-e", ColdCause::AccountSwitch).loss_input_token_equivalents,
        9_200.0
    );
    // acct-d paid for no loss.
    assert!(snapshot.series.iter().all(|series| series.account != "acct-d"));
    // Five series, no other: the non-loss classes added nothing (LOSS-MUT-5).
    assert_eq!(snapshot.series.len(), 5, "{snapshot:?}");
    let total_turns: u64 = snapshot.series.iter().map(|series| series.turns).sum();
    assert_eq!(total_turns, 5);
}

#[test]
fn test_the_exporter_text_carries_the_series_with_type_lines() {
    let mut tracker = ColdCacheLossTracker::new();
    run(&fixture(), &mut tracker);
    let mut text = PrometheusText::new();
    render_cold_cache_loss(&mut text, &tracker.snapshot());
    let text = text.finish();

    for family in [
        "ah_llm_proxy_cold_cache_turns_total",
        "ah_llm_proxy_cold_cache_write_tokens_total",
        "ah_llm_proxy_cold_cache_loss_input_token_equivalents_total",
    ] {
        assert!(
            text.contains(&format!("# TYPE {family} counter")),
            "{family}\n{text}"
        );
        assert!(
            text.contains(&format!("# HELP {family} ")),
            "{family}\n{text}"
        );
    }
    for line in [
        "ah_llm_proxy_cold_cache_turns_total{agent=\"claude\",account=\"acct-a\",cause=\"gap\"} 1",
        "ah_llm_proxy_cold_cache_write_tokens_total{agent=\"claude\",account=\"acct-b\",cause=\"gap\"} 20000",
        "ah_llm_proxy_cold_cache_loss_input_token_equivalents_total{agent=\"claude\",account=\"acct-a\",cause=\"gap\"} 11500",
        "ah_llm_proxy_cold_cache_loss_input_token_equivalents_total{agent=\"claude\",account=\"acct-b\",cause=\"gap\"} 38000",
        "ah_llm_proxy_cold_cache_loss_input_token_equivalents_total{agent=\"unknown\",account=\"acct-c\",cause=\"unknown\"} 9200",
        "ah_llm_proxy_cold_cache_loss_input_token_equivalents_total{agent=\"claude\",account=\"acct-e\",cause=\"account_switch\"} 9200",
    ] {
        assert!(
            text.lines().any(|candidate| candidate == line),
            "missing {line}\n{text}"
        );
    }
}

#[test]
fn test_an_unconfigured_lifetime_never_gives_cause_gap() {
    // LOSS-T-12 / LOSS-INV1. The same fixture over an empty table: every
    // cold turn that is not an account switch is `unknown`, however long the
    // gap, and a switch stays a switch.
    let mut tracker = ColdCacheLossTracker::from_entries(&[], CacheLifetimeTable::empty())
        .expect("empty tracker");
    let (_, classes) = run(&fixture(), &mut tracker);
    let causes: Vec<ColdCause> = classes.iter().filter_map(cold).map(|c| c.0).collect();
    assert_eq!(causes.len(), 5);
    assert!(!causes.contains(&ColdCause::Gap), "{causes:?}");
    assert_eq!(
        causes.iter().filter(|c| **c == ColdCause::AccountSwitch).count(),
        1
    );
    assert_eq!(
        causes.iter().filter(|c| **c == ColdCause::Unknown).count(),
        4
    );

    // A table that configures only the 5-minute tier cannot call a 1-hour
    // entry's gap: that tier has no lifetime.
    let only_5m = CacheLifetimeTable::empty().with(
        "anthropic",
        CacheTier::Write5m,
        std::time::Duration::from_secs(300),
    );
    let mut tracker = ColdCacheLossTracker::from_entries(&[], only_5m).expect("tracker");
    let (_, classes) = run(&fixture(), &mut tracker);
    assert_eq!(
        cold(&classes[1]).map(|c| c.0),
        Some(ColdCause::Gap),
        "5m is configured"
    );
    assert_eq!(
        cold(&classes[6]).map(|c| c.0),
        Some(ColdCause::Unknown),
        "1h is not"
    );
}

#[test]
fn test_the_lifetime_tier_decides_the_gap_cause() {
    // LOSS-MUT-6 target, in both directions: the same 400-second gap is a gap
    // loss on the 5-minute tier and not on the 1-hour tier.
    let pair = |session: &'static str, write_5m: u64, write_1h: u64| {
        vec![
            Turn::ok(
                session,
                "acct-a",
                0,
                request(2, "q1"),
                response(0, write_5m, write_1h),
            ),
            Turn::ok(
                session,
                "acct-a",
                400,
                request(2, "q2"),
                response(0, write_5m, write_1h),
            ),
        ]
    };
    let mut tracker = ColdCacheLossTracker::new();
    let (_, five) = run(&pair("s5", 10_000, 0), &mut tracker);
    assert_eq!(cold(&five[1]).map(|c| c.0), Some(ColdCause::Gap));
    let mut tracker = ColdCacheLossTracker::new();
    let (_, hour) = run(&pair("s1", 0, 10_000), &mut tracker);
    assert_eq!(cold(&hour[1]).map(|c| c.0), Some(ColdCause::Unknown));
}

#[test]
fn test_the_gap_runs_from_request_start_not_completion() {
    // The lifetime is measured from the START of the request that last wrote
    // the entry (Anthropic.md section 1). A first turn that streamed for 4
    // minutes and completes at +4:00 started at +0:00; a follow-up that
    // started at +5:30 (completed +5:31 after a 1 s answer) is 330 s after the
    // first start: a gap. Measured completion-to-completion it would be 91 s.
    let ledger = AccountCacheLedger::in_memory();
    let credential = ResolvedCredential::resolve(None, Some("acct-a"), &[]);
    let send = |at_secs: i64, latency_ms: u64, question: &str| {
        let req = request(2, question);
        let resp = response(0, 10_000, 0);
        ledger
            .record_at(
                ObservedExchange {
                    session_id: "s-latency",
                    credential: &credential,
                    origin_host: "api.anthropic.com",
                    method: "POST",
                    path: MESSAGES,
                    status: 200,
                    request_body: &req,
                    response_body: &resp,
                    retry_after: None,
                    latency_ms,
                },
                t0() + Duration::seconds(at_secs),
            )
            .expect("record")
    };
    let first = send(240, 240_000, "q1");
    let second = send(331, 1_000, "q2");
    let mut tracker = ColdCacheLossTracker::new();
    tracker.observe(&first).expect("first");
    let class = tracker.observe(&second).expect("second");
    assert_eq!(cold(&class).map(|c| c.0), Some(ColdCause::Gap));
}

#[test]
fn test_counters_never_decrease_and_survive_the_ledger_being_rebuilt() {
    // LOSS-T-12. The ledger is persisted as JSONL; the process "restarts"
    // part-way and rebuilds its counters from the persisted file.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.jsonl");
    let ledger = AccountCacheLedger::create(&path).expect("ledger");
    let mut live = ColdCacheLossTracker::new();
    let mut previous = ColdCacheLossSnapshot::default();
    let mut midpoint = None;
    let turns = fixture();
    for (index, turn) in turns.iter().enumerate() {
        let entry = record(&ledger, turn);
        live.observe(&entry).expect("observe");
        let now = live.snapshot();
        assert_never_decreases(&previous, &now);
        previous = now;
        if index == 10 {
            midpoint = Some(previous.clone());
        }
    }
    let midpoint = midpoint.expect("midpoint");

    // Rebuild everything from the persisted file: identical counters.
    let persisted = read_ledger_file(&path).expect("read ledger");
    assert_eq!(persisted.len(), turns.len());
    let rebuilt = ColdCacheLossTracker::from_entries(&persisted, CacheLifetimeTable::default())
        .expect("rebuild");
    assert_eq!(rebuilt.snapshot(), live.snapshot());

    // Restart at the midpoint: rebuild from the first part of the file,
    // continue with the rest. Never below what was reported before.
    let mut restarted =
        ColdCacheLossTracker::from_entries(&persisted[..=10], CacheLifetimeTable::default())
            .expect("partial rebuild");
    assert_eq!(restarted.snapshot(), midpoint);
    for entry in &persisted[11..] {
        let before = restarted.snapshot();
        restarted.observe(entry).expect("continue");
        assert_never_decreases(&before, &restarted.snapshot());
    }
    assert_eq!(restarted.snapshot(), live.snapshot());
    assert!(
        !live.snapshot().is_empty(),
        "vacuity guard: the counters hold losses"
    );

    // A tier split survives the round trip through the file.
    assert!(persisted.iter().any(|entry| entry.cache_creation_1h_tokens == 20_000));
}

fn assert_never_decreases(before: &ColdCacheLossSnapshot, after: &ColdCacheLossSnapshot) {
    for old in &before.series {
        let new = after
            .series
            .iter()
            .find(|series| {
                (&series.agent, &series.account, series.cause)
                    == (&old.agent, &old.account, old.cause)
            })
            .unwrap_or_else(|| panic!("series vanished: {old:?}"));
        assert!(new.turns >= old.turns, "{old:?} -> {new:?}");
        assert!(new.write_tokens >= old.write_tokens, "{old:?} -> {new:?}");
        assert!(
            new.loss_input_token_equivalents >= old.loss_input_token_equivalents,
            "{old:?} -> {new:?}"
        );
    }
}

#[test]
fn test_an_entry_observed_twice_or_out_of_order_is_refused() {
    let ledger = AccountCacheLedger::in_memory();
    let turns = fixture();
    let first = record(&ledger, &turns[0]);
    let second = record(&ledger, &turns[1]);
    let mut tracker = ColdCacheLossTracker::new();
    tracker.observe(&first).expect("first");
    tracker.observe(&second).expect("second");
    let before = tracker.snapshot();
    assert!(
        tracker.observe(&second).is_err(),
        "a repeat must not double count"
    );
    assert!(
        tracker.observe(&first).is_err(),
        "an earlier entry must not be replayed"
    );
    assert_eq!(tracker.snapshot(), before);
}

#[test]
fn test_the_label_sets_and_the_series_count_are_bounded() {
    // LOSS-INV3: about 35 accounts x 3 causes stays under 300 series, and no
    // label carries a model, session, prompt or path. Every account gets all
    // three causes, the worst case.
    const ACCOUNTS: usize = 35;
    let account = |index: usize| format!("acct-{index:02}");
    let mut turns: Vec<Turn<'static>> = Vec::new();
    let sessions: Vec<(String, String, String, String)> = (0..ACCOUNTS)
        .map(|i| {
            (
                format!("session-gap-{i}-SECRET-SESSION"),
                format!("session-unknown-{i}-SECRET-SESSION"),
                format!("session-switch-{i}-SECRET-SESSION"),
                account(i),
            )
        })
        .collect();
    // Leak the strings: the fixture's Turn borrows them for 'static.
    let leak = |text: &str| -> &'static str { Box::leak(text.to_string().into_boxed_str()) };
    for (i, (gap, unknown, switch, acct)) in sessions.iter().enumerate() {
        let (gap, unknown, switch, acct) = (leak(gap), leak(unknown), leak(switch), leak(acct));
        let next = leak(&account((i + 1) % ACCOUNTS));
        turns.push(Turn::ok(
            gap,
            acct,
            0,
            request(2, "q1"),
            response(0, 10_000, 0),
        ));
        turns.push(Turn::ok(
            gap,
            acct,
            6 * MIN,
            request(2, "q2"),
            response(0, 10_000, 0),
        ));
        turns.push(
            Turn::ok(unknown, acct, 0, request(2, "q1"), response(0, 10_000, 0))
                .on_path(UNRECOGNISED),
        );
        turns.push(
            Turn::ok(
                unknown,
                acct,
                6 * MIN,
                request(2, "q2"),
                response(0, 10_000, 0),
            )
            .on_path(UNRECOGNISED),
        );
        // The switch is paid by the NEXT account, which runs it.
        turns.push(Turn::ok(
            switch,
            acct,
            0,
            request(2, "q1"),
            response(0, 10_000, 0),
        ));
        turns.push(Turn::ok(
            switch,
            next,
            MIN,
            request(2, "q2"),
            response(0, 10_000, 0),
        ));
    }
    let mut tracker = ColdCacheLossTracker::new();
    run(&turns, &mut tracker);
    let snapshot = tracker.snapshot();
    // Every account has every cause: 35 x 3 = 105 series per family.
    assert_eq!(snapshot.series.len(), ACCOUNTS * 3);

    let mut text = PrometheusText::new();
    render_cold_cache_loss(&mut text, &snapshot);
    let text = text.finish();
    let sample_lines: Vec<&str> = text.lines().filter(|line| !line.starts_with('#')).collect();
    assert_eq!(
        sample_lines.len(),
        ACCOUNTS * 3 * 3,
        "three families of 105"
    );
    for family in [
        "ah_llm_proxy_cold_cache_turns_total",
        "ah_llm_proxy_cold_cache_write_tokens_total",
        "ah_llm_proxy_cold_cache_loss_input_token_equivalents_total",
    ] {
        let count = sample_lines.iter().filter(|line| line.starts_with(family)).count();
        assert!(count < 300, "{family} has {count} series");
    }
    for line in &sample_lines {
        let labels = line
            .split_once('{')
            .and_then(|(_, rest)| rest.split_once('}'))
            .map(|(labels, _)| labels)
            .expect("labelled sample");
        let names: Vec<&str> = labels
            .split(',')
            .map(|pair| pair.split_once('=').expect("label pair").0)
            .collect();
        assert_eq!(names, ["agent", "account", "cause"], "{line}");
        for forbidden in [
            "SECRET-SESSION",
            "claude-opus",
            "contents of file",
            "/v1/",
            "session",
        ] {
            assert!(!line.contains(forbidden), "{forbidden} leaked into {line}");
        }
    }
    let causes: BTreeSet<&str> = snapshot.series.iter().map(|s| s.cause.as_str()).collect();
    assert_eq!(causes, BTreeSet::from(["gap", "account_switch", "unknown"]));
}

#[test]
fn test_an_empty_snapshot_renders_nothing_so_existing_expositions_are_unchanged() {
    // A process with no account cache ledger (serve-remote today) must not
    // gain three empty families: tests/admin_surface.rs pins its family set.
    let mut text = PrometheusText::new();
    render_cold_cache_loss(&mut text, &ColdCacheLossSnapshot::default());
    assert_eq!(text.finish(), "");
}
