// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cold Cache Loss (LSM4): LOSS-T-9 .. LOSS-T-12, LOSS-T-15 and the CCL half of
//! LOSS-T-6 of `specs/Loss-Metrics.md`; LSM8: LOSS-T-17 (the class counter and
//! the offline report, run through the real `llm-api-proxy` binary).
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
        COLD_CACHE_CHECKPOINT_FILE, COLD_CACHE_LEDGER_FILE, COLD_CACHE_OLDER_SEGMENT_FILE,
        CacheLifetimeTable, CacheTier, ColdCacheFeed, ColdCacheLabels, ColdCacheLossSnapshot,
        ColdCacheLossTracker, ColdCause, MAX_NAMED_ACCOUNTS, MAX_SERIES, NotLossReason, OTHER,
        Retention, TURN_CLASSES, TurnClass, read_ledger_file, report_ledger, report_state_dir,
    },
    remote::observability::{render_cold_cache_classes, render_cold_cache_loss},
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
    // LOSS-INV3 / LOSS-T-6 (CCL): 67 accounts x 3 causes stays within 600
    // series across the three families together, and no label carries a
    // model, session, prompt or path. Every account gets all three causes,
    // the worst case.
    const ACCOUNTS: usize = 67;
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
        // Inside the 1-hour lifetime and still cold: `unknown`, on the same
        // agent as the others, so one account is one (agent, account) pair.
        turns.push(Turn::ok(
            unknown,
            acct,
            0,
            request(2, "q1"),
            response(0, 0, 10_000),
        ));
        turns.push(Turn::ok(
            unknown,
            acct,
            30 * MIN,
            request(2, "q2"),
            response(0, 0, 10_000),
        ));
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
    let (_, classes) = run(&turns, &mut tracker);
    let snapshot = tracker.snapshot();
    // Every account paid every cause (67 x 3 = 201 label sets unbounded), but
    // only MAX_NAMED_ACCOUNTS are named: the rest are folded into `other`.
    let named: BTreeSet<&str> = snapshot
        .series
        .iter()
        .map(|series| series.account.as_str())
        .filter(|account| *account != OTHER)
        .collect();
    assert_eq!(named.len(), MAX_NAMED_ACCOUNTS);
    assert!(
        snapshot
            .series
            .iter()
            .any(|series| series.account == OTHER && series.agent == OTHER),
        "the accounts beyond the bound are folded into other"
    );
    assert!(snapshot.series.len() <= (MAX_NAMED_ACCOUNTS + 1) * 3);
    // Admission follows the order in which pairs first paid a loss: account i
    // pays its gap loss, then its unknown loss, then (as the NEXT account) the
    // switch of session i-1, so acct-00..acct-63 are named and acct-64..66 are
    // folded. A named pair keeps its own series for every cause, including a
    // loss it pays after the folding began (acct-00 pays the switch of the
    // last session, the very last turn of the fixture), and the folded pair
    // holds exactly what the three folded accounts paid: 3 causes x 3
    // accounts = 9 turns, with 192 turns on the 64 named pairs.
    let turns_of = |wanted: &str, cause: ColdCause| -> u64 {
        snapshot
            .series
            .iter()
            .filter(|series| series.account == wanted && series.cause == cause)
            .map(|series| series.turns)
            .sum()
    };
    for index in 0..MAX_NAMED_ACCOUNTS {
        for cause in [ColdCause::Gap, ColdCause::Unknown, ColdCause::AccountSwitch] {
            assert_eq!(
                turns_of(&account(index), cause),
                1,
                "{} {cause:?}",
                account(index)
            );
        }
    }
    for index in MAX_NAMED_ACCOUNTS..ACCOUNTS {
        assert_eq!(
            turns_of(&account(index), ColdCause::Gap),
            0,
            "{} is folded, not named",
            account(index)
        );
    }
    for cause in [ColdCause::Gap, ColdCause::Unknown, ColdCause::AccountSwitch] {
        assert_eq!(turns_of(OTHER, cause), 3, "other {cause:?}");
    }

    let mut text = PrometheusText::new();
    render_cold_cache_loss(&mut text, &snapshot);
    let text = text.finish();
    let sample_lines: Vec<&str> = text.lines().filter(|line| !line.starts_with('#')).collect();
    // LOSS-INV3: at most 600 series for CCL AS A WHOLE, the three families
    // together, at the worst case of the fleet (67 accounts x 3 causes).
    assert_eq!(sample_lines.len(), snapshot.series.len() * 3);
    assert!(
        sample_lines.len() <= MAX_SERIES,
        "{} series across the three families",
        sample_lines.len()
    );
    for family in [
        "ah_llm_proxy_cold_cache_turns_total",
        "ah_llm_proxy_cold_cache_write_tokens_total",
        "ah_llm_proxy_cold_cache_loss_input_token_equivalents_total",
    ] {
        assert!(sample_lines.iter().any(|line| line.starts_with(family)));
    }
    // The fold drops nothing: the totals across series are exactly the sum of
    // the losses of the cold turns, which the classifier reported turn by turn.
    let cold_turns: Vec<_> = classes.iter().filter_map(cold).collect();
    assert_eq!(cold_turns.len(), ACCOUNTS * 3);
    assert_eq!(
        snapshot.series.iter().map(|series| series.turns).sum::<u64>(),
        cold_turns.len() as u64
    );
    assert_eq!(
        snapshot.series.iter().map(|series| series.write_tokens).sum::<u64>(),
        cold_turns.iter().map(|turn| turn.1).sum::<u64>()
    );
    // 134 turns of 10,000 5-minute tokens (10,000 * 1.25 - 10,000 * 0.1 =
    // 11,500 each) and 67 of 10,000 1-hour tokens (10,000 * 2.0 - 10,000 *
    // 0.1 = 19,000 each).
    assert_eq!(
        snapshot
            .series
            .iter()
            .map(|series| series.loss_input_token_equivalents)
            .sum::<f64>(),
        134.0 * 11_500.0 + 67.0 * 19_000.0
    );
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

// ---------------------------------------------------------------------------
// LOSS-T-15: a real follow-up turn continues its predecessor
// ---------------------------------------------------------------------------

/// A conversation as the agent resends it: the system block, then
/// `exchanges` finished user/assistant exchanges, then one new user message.
/// Turn N+1 is turn N plus the assistant's answer and a new user message, so
/// the cacheable prefix of N is the start of N+1 but N+1's second-to-last
/// block is a different block (the case an equal-fingerprint rule misses).
/// `edit_first` rewrites the first user message, as an agent that edits
/// earlier context does.
fn conversation(exchanges: usize, edit_first: bool) -> Vec<u8> {
    let mut messages = Vec::new();
    for index in 0..exchanges {
        let first = if index == 0 && edit_first {
            " (edited)"
        } else {
            ""
        };
        messages.push(json!({"role": "user", "content": [
            {"type": "text", "text": format!("question number {index}{first}")}
        ]}));
        messages.push(json!({"role": "assistant", "content": [
            {"type": "text", "text": format!("answer number {index}")}
        ]}));
    }
    messages.push(json!({"role": "user", "content": [
        {"type": "text", "text": format!("question number {exchanges}")}
    ]}));
    serde_json::to_vec(&json!({
        "model": "claude-opus-4-7",
        "system": [{"type": "text", "text": "You are a careful coding agent."}],
        "messages": messages,
    }))
    .expect("conversation json")
}

#[test]
fn test_a_real_follow_up_turn_is_a_continuation() {
    let turns = vec![
        // 0: the first turn of the conversation.
        Turn::ok(
            "s-follow",
            "acct-a",
            0,
            conversation(0, false),
            response(0, 10_000, 0),
        ),
        // 1: a follow-up 6 minutes later (> 5) rewrites the whole cache: a gap
        // loss of 10,000 * 1.25 - 10,000 * 0.1 = 11,500.
        Turn::ok(
            "s-follow",
            "acct-a",
            6 * MIN,
            conversation(1, false),
            response(0, 10_000, 0),
        ),
        // 2: a follow-up a minute later reads the cache: inside the lifetime, no loss.
        Turn::ok(
            "s-follow",
            "acct-a",
            7 * MIN,
            conversation(2, false),
            response(10_000, 500, 0),
        ),
        // 3: another follow-up after 13 idle minutes rewrites 4,000 tokens: a gap loss
        // of 4,000 * 1.15 = 4,600 (the previous turn left a 5-minute write).
        Turn::ok(
            "s-follow",
            "acct-a",
            20 * MIN,
            conversation(3, false),
            response(0, 4_000, 0),
        ),
        // 4: the follow-up edits the first message (earlier content): a new
        // prefix, the old cache could not have been read.
        Turn::ok(
            "s-follow",
            "acct-a",
            40 * MIN,
            conversation(4, true),
            response(0, 12_000, 0),
        ),
        // 5/6: the session moves to another account with the history intact:
        // the account change explains the miss inside the lifetime.
        Turn::ok(
            "s-switch",
            "acct-a",
            0,
            conversation(0, false),
            response(0, 8_000, 0),
        ),
        Turn::ok(
            "s-switch",
            "acct-b",
            MIN,
            conversation(1, false),
            response(0, 8_000, 0),
        ),
    ];
    let mut tracker = ColdCacheLossTracker::new();
    let (entries, classes) = run(&turns, &mut tracker);

    assert_eq!(not_loss(&classes[0]), Some(NotLossReason::FirstTurn));
    assert_eq!(
        cold(&classes[1]),
        Some((ColdCause::Gap, 10_000, 11_500_000))
    );
    assert_eq!(not_loss(&classes[2]), Some(NotLossReason::CacheRead));
    assert_eq!(cold(&classes[3]), Some((ColdCause::Gap, 4_000, 4_600_000)));
    assert_eq!(not_loss(&classes[4]), Some(NotLossReason::NewPrefix));
    assert_eq!(not_loss(&classes[5]), Some(NotLossReason::FirstTurn));
    assert_eq!(
        cold(&classes[6]),
        Some((ColdCause::AccountSwitch, 8_000, 9_200_000))
    );

    // The reason the equal-fingerprint rule cannot see these: the ledger's
    // `prefix_fingerprint` of a follow-up never equals its predecessor's.
    assert_ne!(entries[0].prefix_fingerprint, entries[1].prefix_fingerprint);
    assert_ne!(entries[1].prefix_fingerprint, entries[2].prefix_fingerprint);
    // ... while the recorded chain tail of the follow-up holds it.
    assert!(
        entries[1]
            .prefix_chain_tail
            .contains(entries[0].prefix_chain_tail.last().expect("tip"))
    );
}

#[test]
fn test_a_ledger_without_the_fingerprint_chain_classifies_by_equal_fingerprints() {
    // A ledger written before the chain tail existed: the field is absent
    // from its JSON and reads as empty. A follow-up cannot then be matched,
    // and is a new prefix, never an invented loss (LOSS-INV1); a resend of the
    // same history still matches by equal fingerprints.
    let ledger = AccountCacheLedger::in_memory();
    let strip = |entry: AccountCacheLedgerEntry| {
        let mut value = serde_json::to_value(&entry).expect("entry json");
        value.as_object_mut().expect("object").remove("prefix_chain_tail");
        serde_json::from_value::<AccountCacheLedgerEntry>(value).expect("old-format entry")
    };
    let first = strip(record(
        &ledger,
        &Turn::ok(
            "s-old",
            "acct-a",
            0,
            conversation(0, false),
            response(0, 10_000, 0),
        ),
    ));
    assert!(first.prefix_chain_tail.is_empty());
    let follow_up = strip(record(
        &ledger,
        &Turn::ok(
            "s-old",
            "acct-a",
            6 * MIN,
            conversation(1, false),
            response(0, 10_000, 0),
        ),
    ));
    let mut tracker = ColdCacheLossTracker::new();
    tracker.observe(&first).expect("first");
    let class = tracker.observe(&follow_up).expect("follow-up");
    assert_eq!(not_loss(&class), Some(NotLossReason::NewPrefix));

    let resend = strip(record(
        &ledger,
        &Turn::ok(
            "s-old",
            "acct-a",
            12 * MIN,
            conversation(1, false),
            response(0, 10_000, 0),
        ),
    ));
    let class = tracker.observe(&resend).expect("resend");
    assert_eq!(cold(&class).map(|turn| turn.0), Some(ColdCause::Gap));
}

// ---------------------------------------------------------------------------
// The live feed over a persisted ledger
// ---------------------------------------------------------------------------

/// LOSS-T-24 (LOSS-AREQ7): a feed reopened over a ledger that holds one cold
/// turn exports that series, in all three families, and every turn class at
/// 0 at its first scrape (the restored counters are the process' baseline,
/// not a value the series is born at), and 1 after one more cold turn. The
/// lifetime counters it restored are the ones the first process held.
#[test]
fn test_a_reopened_feed_exports_the_cold_cache_counters_from_zero() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cold-cache-ledger.jsonl");
    let send = |feed: &ColdCacheFeed, turn: &Turn<'_>| {
        let credential = ResolvedCredential::resolve(None, Some(turn.account), &[]);
        feed.record_at(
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
        .expect("record")
    };
    let gap_turn = |feed: &ColdCacheFeed, exchanges: usize, at: i64| {
        send(
            feed,
            &Turn::ok(
                "s",
                "acct-a",
                at,
                conversation(exchanges, false),
                response(0, 10_000, 0),
            ),
        )
    };
    let first = ColdCacheFeed::open(&path, CacheLifetimeTable::default()).expect("open");
    gap_turn(&first, 0, 0);
    let class = gap_turn(&first, 1, 6 * MIN);
    assert_eq!(cold(&class).map(|turn| turn.0), Some(ColdCause::Gap));
    let held = first.snapshot();
    // Vacuity guard: the first process exported the cold turn it counted.
    assert_eq!(held.series.len(), 1);
    assert_eq!(held.series[0].turns, 1);
    drop(first);

    let second = ColdCacheFeed::open(&path, CacheLifetimeTable::default()).expect("reopen");
    assert_eq!(
        second.lifetime_snapshot(),
        held,
        "the restart restores the counters"
    );
    let exported = second.snapshot();
    assert_eq!(
        exported.series.len(),
        1,
        "the restored series is exported: {exported:?}"
    );
    let series = &exported.series[0];
    assert_eq!(series.cause, ColdCause::Gap);
    assert_eq!(
        (
            series.turns,
            series.write_tokens,
            series.loss_input_token_equivalents
        ),
        (0, 0, 0.0),
        "a restored series starts at 0 in the new process"
    );
    assert_eq!(
        exported.classified,
        [0; TURN_CLASSES.len()],
        "every class starts at 0"
    );
    let mut text = PrometheusText::default();
    render_cold_cache_loss(&mut text, &exported);
    render_cold_cache_classes(&mut text, &exported);
    let text = text.finish();
    assert!(
        text.lines().any(
            |line| line.starts_with("ah_llm_proxy_cold_cache_turns_total{") && line.ends_with(" 0")
        ),
        "{text}"
    );

    // One more cold turn, after another gap: +1, which increase() sees.
    let class = gap_turn(&second, 2, 12 * MIN);
    assert_eq!(cold(&class).map(|turn| turn.0), Some(ColdCause::Gap));
    let after = second.snapshot();
    assert_eq!(after.series[0].turns, 1);
    assert_eq!(after.series[0].write_tokens, held.series[0].write_tokens);
    let cold_class = TURN_CLASSES.iter().position(|class| *class == "cold").expect("cold class");
    assert_eq!(after.classified[cold_class], 1);
    assert_eq!(second.lifetime_snapshot().series[0].turns, 2);
}

/// LOSS-T-25 (LOSS-AREQ3, LOSS-AREQ7): on a fresh state directory the first
/// scrape exports every served account's cold-cache series (three families,
/// three causes) at 0, and the first cold turn is then a rise of 1 that
/// `increase()` sees; 65 served accounts are bounded at 585 series, 64 by
/// name and the `other` pair.
#[test]
fn test_a_fresh_feed_declares_every_served_account_at_zero() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cold-cache-ledger.jsonl");
    let feed = ColdCacheFeed::open(&path, CacheLifetimeTable::default()).expect("open");
    let served = |names: &[&str]| -> Vec<ColdCacheLabels> {
        names
            .iter()
            .map(|name| ColdCacheLabels {
                agent: "claude".to_string(),
                account: (*name).to_string(),
            })
            .collect()
    };
    feed.declare(served(&["acct-a", "acct-b"]));
    let first = feed.snapshot();
    // Two accounts x three causes, every value 0, before any turn.
    assert_eq!(first.series.len(), 6, "{first:?}");
    assert!(first.series.iter().all(|series| series.turns == 0
        && series.write_tokens == 0
        && series.loss_input_token_equivalents == 0.0));
    let mut text = PrometheusText::new();
    render_cold_cache_loss(&mut text, &first);
    let text = text.finish();
    for family in [
        "ah_llm_proxy_cold_cache_turns_total",
        "ah_llm_proxy_cold_cache_write_tokens_total",
        "ah_llm_proxy_cold_cache_loss_input_token_equivalents_total",
    ] {
        for cause in ["gap", "account_switch", "unknown"] {
            let line =
                format!("{family}{{agent=\"claude\",account=\"acct-a\",cause=\"{cause}\"}} 0");
            assert!(
                text.lines().any(|candidate| candidate == line),
                "{line} in\n{text}"
            );
        }
    }

    // The first cold turn of acct-a: a rise of 1 from the declared 0.
    let credential = ResolvedCredential::resolve(None, Some("acct-a"), &[]);
    let record = |at: i64, request: Vec<u8>| {
        feed.record_at(
            ObservedExchange {
                session_id: "s",
                credential: &credential,
                origin_host: "api.anthropic.com",
                method: "POST",
                path: MESSAGES,
                status: 200,
                request_body: &request,
                response_body: &response(0, 10_000, 0),
                retry_after: None,
                latency_ms: 0,
            },
            t0() + Duration::seconds(at),
        )
        .expect("record")
    };
    record(0, conversation(0, false));
    let class = record(6 * MIN, conversation(1, false));
    assert_eq!(cold(&class).map(|turn| turn.0), Some(ColdCause::Gap));
    let after = feed.snapshot();
    let gap = |snapshot: &ColdCacheLossSnapshot| {
        snapshot
            .series
            .iter()
            .find(|series| series.account == "acct-a" && series.cause == ColdCause::Gap)
            .map(|series| series.turns)
    };
    // increase() over the two scrapes: the series existed at 0, so the rise is
    // the whole turn (a series born at 1 would show no increase).
    assert_eq!(gap(&first), Some(0));
    assert_eq!(gap(&after), Some(1));
    assert_eq!(
        after.series.len(),
        6,
        "the declared set did not grow: {after:?}"
    );

    // The bound: 65 served accounts are 64 named pairs and `other`, 585 series.
    let many: Vec<String> = (0..65).map(|index| format!("acct-{index:02}")).collect();
    let bounded = ColdCacheFeed::in_memory();
    bounded.declare(served(&many.iter().map(String::as_str).collect::<Vec<_>>()));
    let snapshot = bounded.snapshot();
    assert_eq!(
        snapshot.series.len() * 3,
        585,
        "{} label sets",
        snapshot.series.len()
    );
    assert_eq!(
        snapshot.series.iter().filter(|series| series.account == OTHER).count(),
        3
    );
}

#[test]
fn test_the_feed_rebuilds_its_counters_from_the_persisted_ledger() {
    // LOSS-INV2 for CCL: a process that restarts replays its ledger file, so
    // its lifetime counters carry on from what the earlier process held, and the
    // account tracker it rebuilt still sees a session's account change.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cold-cache-ledger.jsonl");
    let send = |feed: &ColdCacheFeed, turn: &Turn<'_>| {
        let credential = ResolvedCredential::resolve(None, Some(turn.account), &[]);
        feed.record_at(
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
        .expect("record")
    };
    let first = ColdCacheFeed::open(&path, CacheLifetimeTable::default()).expect("open");
    assert!(first.snapshot().is_empty(), "nothing before any turn");
    send(
        &first,
        &Turn::ok(
            "s",
            "acct-a",
            0,
            conversation(0, false),
            response(0, 10_000, 0),
        ),
    );
    let class = send(
        &first,
        &Turn::ok(
            "s",
            "acct-a",
            6 * MIN,
            conversation(1, false),
            response(0, 10_000, 0),
        ),
    );
    assert_eq!(cold(&class).map(|turn| turn.0), Some(ColdCause::Gap));
    let before = first.snapshot();
    assert_eq!(before.series.len(), 1);
    drop(first);

    // Restart: the counters are rebuilt from the file before any new turn.
    let second = ColdCacheFeed::open(&path, CacheLifetimeTable::default()).expect("reopen");
    assert_eq!(second.lifetime_snapshot(), before);
    // The sequence continues and the session's account is remembered: the
    // first turn after the restart, on another account, is a switch.
    let class = send(
        &second,
        &Turn::ok(
            "s",
            "acct-b",
            7 * MIN,
            conversation(2, false),
            response(0, 6_000, 0),
        ),
    );
    assert_eq!(
        cold(&class).map(|turn| turn.0),
        Some(ColdCause::AccountSwitch)
    );
    let after = second.snapshot();
    assert_eq!(after.series.len(), 2);
    let lines = std::fs::read_to_string(&path).expect("ledger").lines().count();
    assert_eq!(lines, 3, "the ledger appends, never truncates");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o077, 0, "the ledger is owner-only");
    }
}

#[test]
fn test_a_torn_last_ledger_line_is_ignored_and_a_damaged_ledger_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ledger.jsonl");
    let feed = ColdCacheFeed::open(&path, CacheLifetimeTable::default()).expect("open");
    let credential = ResolvedCredential::resolve(None, Some("acct-a"), &[]);
    let (req, resp) = (conversation(0, false), response(0, 10_000, 0));
    feed.record_at(
        ObservedExchange {
            session_id: "s",
            credential: &credential,
            origin_host: "api.anthropic.com",
            method: "POST",
            path: MESSAGES,
            status: 200,
            request_body: &req,
            response_body: &resp,
            retry_after: None,
            latency_ms: 0,
        },
        t0(),
    )
    .expect("record");
    drop(feed);
    let good = std::fs::read_to_string(&path).expect("ledger");

    // An unfinished write at the end (a crash) is ignored, and the next entry
    // starts on its own line.
    std::fs::write(&path, format!("{good}{{\"seq\":2,\"recorded_a")).expect("torn");
    let feed = ColdCacheFeed::open(&path, CacheLifetimeTable::default()).expect("torn tail ok");
    drop(feed);
    assert_eq!(read_ledger_file(&path).expect("readable again").len(), 1);

    // A complete entry that only lacks its newline is an entry the counters
    // already include: it is kept and terminated, not cut.
    std::fs::write(&path, good.trim_end_matches('\n')).expect("unterminated");
    let feed = ColdCacheFeed::open(&path, CacheLifetimeTable::default()).expect("open");
    drop(feed);
    assert_eq!(read_ledger_file(&path).expect("readable").len(), 1);
    assert_eq!(std::fs::read_to_string(&path).expect("ledger"), good);

    // A damaged line in the middle is an error, and the file is untouched.
    let damaged = format!("{good}not json\n{good}");
    std::fs::write(&path, &damaged).expect("damaged");
    let error = ColdCacheFeed::open(&path, CacheLifetimeTable::default()).expect_err("refused");
    assert!(error.to_string().contains("ledger line 2"), "{error}");
    assert_eq!(std::fs::read_to_string(&path).expect("ledger"), damaged);
}

// ---------------------------------------------------------------------------
// LSM8: the class counter and the offline report (LOSS-T-17)
// ---------------------------------------------------------------------------

/// A side request an agent sends between the turns of its main conversation
/// (a title or summary call, a sub-agent): its own system prompt, so it never
/// continues the main conversation, nor the main conversation it.
fn side_request(index: usize) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "model": "claude-haiku-4-5",
        "system": [{"type": "text", "text": "Write a five-word title for this conversation."}],
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": format!("summarise request {index}")}
        ]}],
    }))
    .expect("side request json")
}

/// The `class` samples of the class family in `text`, in label order.
fn class_samples(text: &str) -> Vec<(String, f64)> {
    let family = "ah_llm_proxy_cold_cache_classified_turns_total{class=\"";
    text.lines()
        .filter_map(|line| line.strip_prefix(family))
        .map(|rest| {
            let (class, value) = rest.split_once("\"} ").expect("one label and a value");
            (class.to_string(), value.parse().expect("a number"))
        })
        .collect()
}

/// LOSS-T-17 (`specs/Loss-Metrics.md` LOSS-AREQ4). One session interleaves a
/// side request into its main conversation, as agents do, and goes through
/// every class. The class counter counts each turn once, under the class a
/// hand-count gives, and is written at 0 for all seven classes before any
/// turn; the feed rebuilt from the persisted ledger has the same counts; and
/// the offline report, through the library and through the real binary,
/// prints them, the cold turn by cause, and the one `new_prefix` turn an
/// earlier turn of the session explains (the main turn that followed the side
/// request).
#[test]
fn test_every_turn_is_counted_under_its_class() {
    // Before any turn: seven series, all 0.
    let mut empty = PrometheusText::new();
    render_cold_cache_classes(&mut empty, &ColdCacheLossSnapshot::default());
    let empty = empty.finish();
    assert!(
        empty.contains("# TYPE ah_llm_proxy_cold_cache_classified_turns_total counter"),
        "{empty}"
    );
    assert_eq!(
        class_samples(&empty),
        TURN_CLASSES.iter().map(|class| (class.to_string(), 0.0)).collect::<Vec<_>>()
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(COLD_CACHE_LEDGER_FILE);
    let ledger = AccountCacheLedger::create(&path).expect("create the ledger");
    let turns = [
        // 0 first_turn: the main conversation starts and writes its cache.
        Turn::ok(
            "s-mix",
            "acct-a",
            0,
            conversation(0, false),
            response(0, 10_000, 0),
        ),
        // 1 new_prefix: a side request; nothing earlier in the session continues into it.
        Turn::ok(
            "s-mix",
            "acct-a",
            30,
            side_request(1),
            response(0, 2_000, 0),
        ),
        // 2 new_prefix: the main follow-up's predecessor is the side request, but it
        //   continues turn 0, which left its cache: the one turn the report explains.
        Turn::ok(
            "s-mix",
            "acct-a",
            6 * MIN,
            conversation(1, false),
            response(0, 10_000, 0),
        ),
        // 3 cache_read: the next follow-up reads its cache.
        Turn::ok(
            "s-mix",
            "acct-a",
            7 * MIN,
            conversation(2, false),
            response(10_000, 500, 0),
        ),
        // 4 no_cache_write: a follow-up that neither reads nor writes the cache.
        Turn::ok(
            "s-mix",
            "acct-a",
            8 * MIN,
            conversation(3, false),
            response(0, 0, 0),
        ),
        // 5 not_served: the provider refuses the next one.
        Turn::ok(
            "s-mix",
            "acct-a",
            9 * MIN,
            conversation(4, false),
            response(0, 0, 0),
        )
        .with_status(500),
        // 6 nothing_was_warm: its served predecessor (4) left nothing cached.
        Turn::ok(
            "s-mix",
            "acct-a",
            30 * MIN,
            conversation(5, false),
            response(0, 4_000, 0),
        ),
        // 7 cold, cause gap: 20 idle minutes past the 5-minute write of turn 6.
        Turn::ok(
            "s-mix",
            "acct-a",
            50 * MIN,
            conversation(6, false),
            response(0, 4_000, 0),
        ),
    ];
    let mut tracker = ColdCacheLossTracker::new();
    let classes: Vec<TurnClass> = turns
        .iter()
        .map(|turn| tracker.observe(&record(&ledger, turn)).expect("observe"))
        .collect();
    let labels: Vec<&str> = classes.iter().map(TurnClass::class_label).collect();
    assert_eq!(
        labels,
        [
            "first_turn",
            "new_prefix",
            "new_prefix",
            "cache_read",
            "no_cache_write",
            "not_served",
            "nothing_was_warm",
            "cold",
        ]
    );
    // Vacuity guard: the fixture reaches every class, so a class the counter
    // drops shows as a wrong count.
    let reached: BTreeSet<&str> = labels.iter().copied().collect();
    assert_eq!(
        reached,
        TURN_CLASSES.iter().copied().collect::<BTreeSet<_>>()
    );
    let expected: [u64; 7] = [1, 1, 1, 2, 1, 1, 1];
    assert_eq!(tracker.snapshot().classified, expected);

    // The exporter writes the counts.
    let mut text = PrometheusText::new();
    render_cold_cache_classes(&mut text, &tracker.snapshot());
    let text = text.finish();
    assert_eq!(
        class_samples(&text),
        TURN_CLASSES
            .iter()
            .zip(expected)
            .map(|(class, count)| (class.to_string(), count as f64))
            .collect::<Vec<_>>()
    );
    drop(ledger);

    // A restarted proxy rebuilds the same lifetime counts from the file, and
    // exports them from 0 (LOSS-AREQ7: the restored counts are its baseline).
    let feed = ColdCacheFeed::open(&path, CacheLifetimeTable::default()).expect("open the feed");
    assert_eq!(feed.lifetime_snapshot().classified, expected);
    assert_eq!(feed.snapshot().classified, [0; 7]);
    drop(feed);

    // The offline report, through the library.
    let report = report_ledger(
        std::io::BufReader::new(std::fs::File::open(&path).expect("open the ledger")),
        CacheLifetimeTable::default(),
    )
    .expect("report");
    assert_eq!(report.entries, 8);
    assert_eq!(report.sessions, 1);
    assert_eq!(
        report.classified,
        TURN_CLASSES
            .iter()
            .copied()
            .zip(expected)
            .collect::<std::collections::BTreeMap<_, _>>()
    );
    let gap = report.cold_by_cause.get("gap").expect("the cold turn's cause");
    assert_eq!((gap.turns, gap.write_tokens), (1, 4_000));
    // Turn 2 extends turn 0 (behind the side request); against turn 0 it is a
    // gap loss: 6 minutes past a 5-minute write, nothing read.
    assert_eq!(report.new_prefix_with_an_earlier_match, 1);
    assert_eq!(report.new_prefix_reclassified["cold"], 1);
    assert_eq!(report.new_prefix_reclassified.values().sum::<u64>(), 1);

    // ... and through the real binary, as the operator runs it.
    use ah_process_output::ReliableOutput as _;
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"))
        .args(["cold-cache-ledger", "report", "--json", "--state-dir"])
        .arg(dir.path())
        .reliable_output()
        .expect("run llm-api-proxy cold-cache-ledger report");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("the report is JSON");
    assert_eq!(printed, serde_json::to_value(&report).expect("report json"));
}

/// LOSS-T-17, the report's look-back (LOSS-AREQ4): a `new_prefix` turn is
/// matched against the 7 served turns before the immediately preceding one,
/// no further; a refused turn takes no place in that window; and a match that
/// left nothing cached is still reported, reclassified as `nothing_was_warm`.
#[test]
fn test_the_report_looks_back_seven_turns_before_the_previous_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(COLD_CACHE_LEDGER_FILE);
    let ledger = AccountCacheLedger::create(&path).expect("create the ledger");
    let mut turns = Vec::new();
    // s-in: the main turn, 7 served side requests and a refused one, then the
    // follow-up: the main turn is the 8th served turn back, inside the window.
    turns.push(Turn::ok(
        "s-in",
        "acct-a",
        0,
        conversation(0, false),
        response(0, 10_000, 0),
    ));
    for index in 1..=7 {
        turns.push(Turn::ok(
            "s-in",
            "acct-a",
            10 * index,
            side_request(index as usize),
            response(0, 0, 0),
        ));
    }
    turns.push(Turn::ok("s-in", "acct-a", 80, side_request(8), response(0, 0, 0)).with_status(500));
    turns.push(Turn::ok(
        "s-in",
        "acct-a",
        6 * MIN,
        conversation(1, false),
        response(0, 10_000, 0),
    ));
    // s-out: 8 served side requests push the main turn out of the window.
    turns.push(Turn::ok(
        "s-out",
        "acct-a",
        0,
        conversation(0, false),
        response(0, 10_000, 0),
    ));
    for index in 1..=8 {
        turns.push(Turn::ok(
            "s-out",
            "acct-a",
            10 * index,
            side_request(index as usize),
            response(0, 0, 0),
        ));
    }
    turns.push(Turn::ok(
        "s-out",
        "acct-a",
        6 * MIN,
        conversation(1, false),
        response(0, 10_000, 0),
    ));
    // s-cold: the matched main turn cached nothing.
    turns.push(Turn::ok(
        "s-cold",
        "acct-a",
        0,
        conversation(0, false),
        response(0, 0, 0),
    ));
    turns.push(Turn::ok(
        "s-cold",
        "acct-a",
        10,
        side_request(1),
        response(0, 0, 0),
    ));
    turns.push(Turn::ok(
        "s-cold",
        "acct-a",
        6 * MIN,
        conversation(1, false),
        response(0, 10_000, 0),
    ));
    // Completion order across sessions does not matter to the report, which
    // keys by session; the ledger numbers them in this order.
    for turn in &turns {
        record(&ledger, turn);
    }
    drop(ledger);

    let report = report_ledger(
        std::io::BufReader::new(std::fs::File::open(&path).expect("open the ledger")),
        CacheLifetimeTable::default(),
    )
    .expect("report");
    // Vacuity guard: the three follow-ups are `new_prefix` under today's rule.
    assert!(report.classified["new_prefix"] >= 3, "{report:?}");
    assert_eq!(report.new_prefix_with_an_earlier_match, 2, "{report:?}");
    assert_eq!(report.new_prefix_reclassified["cold"], 1, "{report:?}");
    assert_eq!(
        report.new_prefix_reclassified["nothing_was_warm"], 1,
        "{report:?}"
    );
    assert_eq!(
        report.new_prefix_reclassified.values().sum::<u64>(),
        2,
        "{report:?}"
    );
}

// ---------------------------------------------------------------------------
// LSM8: the ledger's retention (LOSS-T-18)
// ---------------------------------------------------------------------------

/// The files the feed keeps in `dir`, sorted.
fn state_files(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read the state directory")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// LOSS-T-18 (`specs/Loss-Metrics.md` LOSS-AREQ4). With a segment bound of a
/// few entries and the 7-day session retention:
///
/// - a ledger written before checkpoints existed is read whole once, as the
///   first segment, and rotated at once: the counters are what replaying it
///   gives, and it becomes the older segment;
/// - driven past the bound many times, the directory holds at most one
///   checkpoint and two segments, the older one within the bound;
/// - a restart after the rotations exports the same counters and classes as
///   before it, and the same as the report of the directory;
/// - a session idle for more than 7 days when a checkpoint is written is
///   forgotten: its next turn, which continues its conversation, is a
///   `first_turn`; a session that was active is not forgotten.
#[test]
fn test_the_ledger_rotates_and_a_restart_keeps_the_counters() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(COLD_CACHE_LEDGER_FILE);
    let day = 24 * 60 * MIN;

    // A ledger from before checkpoints: two sessions, a gap loss in one.
    let legacy = AccountCacheLedger::create(&path).expect("create the legacy ledger");
    let legacy_turns = [
        Turn::ok(
            "s-old",
            "acct-a",
            0,
            conversation(0, false),
            response(0, 10_000, 0),
        ),
        Turn::ok(
            "s-keep",
            "acct-a",
            10,
            conversation(0, false),
            response(0, 10_000, 0),
        ),
        Turn::ok(
            "s-keep",
            "acct-a",
            6 * MIN,
            conversation(1, false),
            response(0, 10_000, 0),
        ),
        Turn::ok(
            "s-old",
            "acct-a",
            7 * MIN,
            conversation(1, false),
            response(10_000, 500, 0),
        ),
    ];
    for turn in &legacy_turns {
        record(&legacy, turn);
    }
    drop(legacy);
    // The bound: one byte less than the legacy ledger, so it is rotated at
    // open, and a few entries' worth, so the turns below rotate many times.
    let legacy_len = std::fs::metadata(&path).expect("legacy size").len();
    let retention = Retention {
        segment_bytes: legacy_len - 1,
        idle_session: chrono::Duration::days(7),
    };
    let replayed = ColdCacheLossTracker::from_entries(
        &read_ledger_file(&path).expect("the legacy ledger"),
        CacheLifetimeTable::default(),
    )
    .expect("replay")
    .snapshot();
    // Vacuity guard: the legacy ledger holds a loss, so a checkpoint that
    // dropped the counters would show.
    assert_eq!(
        replayed.series.iter().map(|series| series.turns).sum::<u64>(),
        1
    );
    assert!(std::fs::metadata(&path).expect("legacy size").len() > retention.segment_bytes);

    let feed = ColdCacheFeed::open_with(&path, CacheLifetimeTable::default(), retention)
        .expect("open the legacy ledger");
    assert_eq!(
        feed.lifetime_snapshot(),
        replayed,
        "the legacy ledger is what the counters hold"
    );
    assert_eq!(
        state_files(dir.path()),
        // Sorted: `cold-cache-ledger.1.jsonl` comes before `cold-cache-ledger.jsonl`.
        [
            COLD_CACHE_CHECKPOINT_FILE,
            COLD_CACHE_OLDER_SEGMENT_FILE,
            COLD_CACHE_LEDGER_FILE
        ],
        "the legacy ledger was rotated at open"
    );
    assert_eq!(std::fs::metadata(&path).expect("new segment").len(), 0);

    // Eight days later, s-keep keeps working: one turn a minute, each reading
    // its cache, enough to pass the bound many times. s-old stays idle.
    let credential = ResolvedCredential::resolve(None, Some("acct-a"), &[]);
    let at = |secs: i64| t0() + Duration::seconds(secs);
    let record_on = |feed: &ColdCacheFeed, session: &str, index: usize, read: u64, secs: i64| {
        let request = conversation(index, false);
        let response = response(read, 10_000 - read.min(9_500), 0);
        feed.record_at(
            ObservedExchange {
                session_id: session,
                credential: &credential,
                origin_host: "api.anthropic.com",
                method: "POST",
                path: MESSAGES,
                status: 200,
                request_body: &request,
                response_body: &response,
                retry_after: None,
                latency_ms: 0,
            },
            at(secs),
        )
        .expect("record")
    };
    let mut recorded = 0;
    for index in 2..60 {
        record_on(&feed, "s-keep", index, 10_000, 8 * day + index as i64 * MIN);
        recorded += 1;
        let files = state_files(dir.path());
        assert!(
            files.len() <= 3,
            "at most a checkpoint and two segments: {files:?}"
        );
        assert!(
            std::fs::metadata(dir.path().join(COLD_CACHE_OLDER_SEGMENT_FILE))
                .expect("older segment")
                .len()
                <= retention.segment_bytes + legacy_len,
            "the older segment is within the bound plus one entry"
        );
    }
    // Vacuity guard: the current segment holds far fewer entries than were
    // recorded, so the segments rotated.
    assert!(read_ledger_file(&path).expect("segment").len() < recorded / 2);

    let before = feed.lifetime_snapshot();
    drop(feed);
    let restarted = ColdCacheFeed::open_with(&path, CacheLifetimeTable::default(), retention)
        .expect("restart after the rotations");
    assert_eq!(
        restarted.lifetime_snapshot(),
        before,
        "a restart keeps every counter and class"
    );
    let report = report_state_dir(dir.path(), CacheLifetimeTable::default()).expect("report");
    assert_eq!(
        report.classified,
        TURN_CLASSES
            .iter()
            .copied()
            .zip(before.classified)
            .collect::<std::collections::BTreeMap<_, _>>(),
        "the report counts what the exporter counts"
    );
    assert!(report.checkpoint_last_seq.is_some(), "{report:?}");

    // s-old was idle for 8 days when a checkpoint was written: forgotten, so
    // its next turn (it continues the conversation) is its first. s-keep's
    // next turn, 23 idle hours later, still continues its previous one: a gap.
    assert_eq!(
        record_on(&restarted, "s-old", 2, 0, 9 * day).class_label(),
        "first_turn",
        "an idle session is forgotten"
    );
    assert_eq!(
        record_on(&restarted, "s-keep", 60, 0, 9 * day).class_label(),
        "cold",
        "an active session is remembered"
    );
}
