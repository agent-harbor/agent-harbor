// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics **M7 D1** verification: every counted prevented-halt
//! episode lands in exactly one leaf, and the leaves' keys and names come from
//! one table in code that equals the spec's table. **M7 D2**: the absorbed
//! hold's reason picks `proxy.rate_limit` or `proxy.overload`, the Manager
//! continuation's kind picks `manager.answer` or `manager.continue`, and an
//! event recorded without them counts under the leaf it proves.
//!
//! Governing text: `specs/Prevented-Halts-Metric.md` PHM-AREQ2, § "Counted
//! Events" and § "Leaf counters and their names";
//! `milestones/Session-Analytics.milestones.org` M7 Verification
//! (`every_counted_source_event_maps_to_exactly_one_leaf`,
//! `leaf_names_come_from_one_table`).
//!
//! Mocks: none. The events are the real `SessionEvent` constructors the source
//! subsystems record with, the `stall_type` values come from the anti-halting
//! subsystem's own `stall_type_for`, and they are counted by the real
//! `PreventedHaltsDerivation` registered on the real `MetricProcessor`. The
//! spec table is read from the checked-in spec file itself.

use ah_analytics::prevented_halts::leaf;
use ah_analytics::{
    AnalyticsStore, Metric, MetricProcessor, PreventedHaltsDerivation, Scope, SessionContext,
    SessionPreventedHalts,
};
use ah_command_trace_server::anti_halting::stall_type_for;
use ah_hang_diag::BlockedCategory;
use ah_rest_api_contract::{
    AwaitingInputKind, ProxyHoldReason, SessionDeliverer, SessionEndOutcome, SessionEvent,
};
use std::io::Write as _;
use std::path::PathBuf;

/// A per-test log file (the repository's test-writing guideline: full output
/// goes to a file whose path a failure names, not to the console).
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-analytics-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        // A log write that fails must not mask the assertion being logged.
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    fn at(&self) -> String {
        format!("(log: {})", self.path.display())
    }
}

/// Every `BlockedCategory` the anti-halting subsystem can conclude. The
/// exhaustive `match` makes a new category a compile error here, so it cannot
/// reach `stall_type_for` without this test (and the leaf table) hearing of it.
fn all_blocked_categories() -> Vec<BlockedCategory> {
    let all = vec![
        BlockedCategory::Interactive,
        BlockedCategory::DeadlockOrContention,
        BlockedCategory::Network,
        BlockedCategory::WaitingForEvent,
        BlockedCategory::FileIO,
        BlockedCategory::ResourceWait,
        BlockedCategory::BusyLoop,
        BlockedCategory::Unknown,
    ];
    for category in &all {
        match category {
            BlockedCategory::Interactive
            | BlockedCategory::DeadlockOrContention
            | BlockedCategory::Network
            | BlockedCategory::WaitingForEvent
            | BlockedCategory::FileIO
            | BlockedCategory::ResourceWait
            | BlockedCategory::BusyLoop
            | BlockedCategory::Unknown => {}
        }
    }
    all
}

/// The per-leaf `PreventedHalt` counters of `session`, as `(leaf key, count)`
/// for every non-zero bucket.
fn leaf_counters(store: &AnalyticsStore, session: &str) -> Vec<(String, u64)> {
    let scope = Scope::Session(session.to_string());
    let mut counters: Vec<(String, u64)> = store
        .counters()
        .filter(|c| c.scope == scope && c.metric == Metric::PreventedHalt && c.value > 0)
        .map(|c| (c.bucket.clone(), c.value))
        .collect();
    counters.sort();
    counters
}

fn processor() -> MetricProcessor {
    let mut processor = MetricProcessor::empty();
    processor.register(Box::new(PreventedHaltsDerivation::new()));
    processor
}

/// One case: a counted source event and the leaf it must land in.
struct Case {
    what: String,
    event: SessionEvent,
    leaf: &'static str,
}

/// One event per row of § "Counted Events", with each `stall_type` the
/// anti-halting subsystem can record, an unrecognised one, and the safety
/// prompt.
fn counted_cases() -> Vec<Case> {
    let mut cases = vec![
        // The status that triggered the switch picks the leaf (PHM-AREQ3;
        // `rotation_trigger_status_picks_limit_or_auth` covers it).
        Case {
            what: "Credential rotation succeeded after a usage limit (429)".into(),
            event: SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 429, 10),
            leaf: "proxy.rotation_limit",
        },
        Case {
            what: "Credential rotation succeeded after a sign-in failure (401)".into(),
            event: SessionEvent::proxy_credential_rotated("req-1a", "anthropic", "acct-c", 401, 10),
            leaf: "proxy.rotation_auth",
        },
        // Recorded alone, as every producer did before M7 D2, the absorbed
        // hold does not say whether it was a rate limit or an overload, so it
        // counts under the leaf the event proves
        // (`absorbed_hold_reason_picks_rate_limit_or_overload` covers the
        // reason).
        Case {
            what: "Rate-limit absorbed, legacy (no reason recorded)".into(),
            event: SessionEvent::proxy_rate_limit_absorbed("req-2", 3, 4200, 11),
            leaf: "proxy.rate_limit",
        },
        Case {
            what: "Dispatcher restarted".into(),
            event: SessionEvent::dispatcher_restarted("camp-1", 1, 12),
            leaf: "loop.dispatcher_restart",
        },
        // Recorded alone, as every producer did before M7 D2, the Manager's
        // resume does not say whether it answered a question or followed a
        // turn end; it proves a Manager continuation, `manager.continue`
        // (`manager_continuation_kind_picks_answer_or_continue` covers the
        // kind).
        Case {
            what: "Session continued by the Manager, legacy (no kind recorded)".into(),
            event: SessionEvent::session_resumed(SessionDeliverer::Manager, 13),
            leaf: "manager.continue",
        },
        Case {
            what: "Safety prompt accepted behind the gate".into(),
            event: SessionEvent::anti_halting_resume_confirmed(
                "prompt-1",
                leaf::SAFETY_PROMPT_STALL_TYPE,
                14,
            ),
            leaf: "safety.prompt",
        },
        Case {
            what: "Anti-halting, unrecognised stall_type".into(),
            event: SessionEvent::anti_halting_resume_confirmed("iv-odd", "progress_timeout", 15),
            leaf: "stall.unknown",
        },
    ];
    for (n, category) in all_blocked_categories().into_iter().enumerate() {
        let stall_type = stall_type_for(category);
        let expected = match category {
            BlockedCategory::Interactive => "stall.interactive",
            BlockedCategory::DeadlockOrContention => "stall.deadlock",
            BlockedCategory::Network => "stall.network",
            BlockedCategory::WaitingForEvent => "stall.waiting_for_event",
            BlockedCategory::FileIO => "stall.file_io",
            BlockedCategory::ResourceWait => "stall.resource_wait",
            BlockedCategory::BusyLoop => "stall.busy_loop",
            BlockedCategory::Unknown => "stall.unknown",
        };
        cases.push(Case {
            what: format!("Anti-halting, {category:?} (stall_type {stall_type})"),
            event: SessionEvent::anti_halting_resume_confirmed(
                format!("iv-{n}"),
                stall_type,
                20 + n as u64,
            ),
            leaf: expected,
        });
    }
    cases
}

// ===========================================================================
// every_counted_source_event_maps_to_exactly_one_leaf
// ===========================================================================

/// For each row of Counted Events and each `stall_type`, the derivation puts
/// the episode in exactly one leaf — the one the spec table names — and the
/// leaf totals sum to the total the derivation has always counted on the same
/// input. Control: retried records of one episode still count once, and an
/// event that is no prevented halt lands in no leaf.
#[test]
fn every_counted_source_event_maps_to_exactly_one_leaf() {
    let mut log = TestLog::new("every_counted_source_event_maps_to_exactly_one_leaf");
    let cases = counted_cases();

    // Each event alone: exactly one non-zero leaf counter, the expected one.
    for case in &cases {
        let classified = PreventedHaltsDerivation::leaf_of(&case.event).map(|l| l.key);
        log.line(format!("{}: {:?} -> {classified:?}", case.what, case.event));
        assert_eq!(
            classified,
            Some(case.leaf),
            "{} classifies into {} {}",
            case.what,
            case.leaf,
            log.at()
        );
        assert!(
            leaf::find(case.leaf).is_some(),
            "{} is a key of the leaf table {}",
            case.leaf,
            log.at()
        );

        let mut store = AnalyticsStore::new();
        processor().process(
            &SessionContext::new("sess-one"),
            std::slice::from_ref(&case.event),
            &mut store,
        );
        assert_eq!(
            leaf_counters(&store, "sess-one"),
            vec![(leaf::counter_bucket(case.leaf), 1)],
            "{}: one episode is one count in exactly one leaf {}",
            case.what,
            log.at()
        );
    }

    // All of them together, each retried twice, plus events that are no
    // prevented halt (the control).
    let mut events = Vec::new();
    for case in &cases {
        events.push(case.event.clone());
        events.push(case.event.clone());
        events.push(case.event.clone());
    }
    events.extend([
        SessionEvent::session_resumed(SessionDeliverer::Human, 90),
        SessionEvent::session_resumed(SessionDeliverer::System, 91),
        SessionEvent::session_resumed(SessionDeliverer::Unknown, 92),
        SessionEvent::session_awaiting_input("fr-1", 93),
        SessionEvent::session_ended(SessionEndOutcome::Completed, 94),
        SessionEvent::prevented_halts(
            vec![ah_rest_api_contract::SessionPreventedHaltLeafCount::new(
                "stall.deadlock",
                7,
            )],
            95,
        ),
    ]);
    for not_counted in &events[events.len() - 6..] {
        assert_eq!(
            PreventedHaltsDerivation::leaf_of(not_counted),
            None,
            "{not_counted:?} is no prevented halt {}",
            log.at()
        );
    }

    let mut store = AnalyticsStore::new();
    processor().process(&SessionContext::new("sess-all"), &events, &mut store);
    let counters = leaf_counters(&store, "sess-all");
    log.line(format!("counters: {counters:?}"));

    // The existing total on the same input: the publication fold, which counts
    // first sightings of the dedup keys and knows nothing of leaves.
    let mut published = SessionPreventedHalts::new("sess-all");
    published.publish_history(&events);
    let leaf_total: u64 = counters.iter().map(|(_, n)| n).sum();
    assert_eq!(
        leaf_total,
        published.count(),
        "the total is the sum of the leaves {}",
        log.at()
    );
    // Every case is a distinct episode; its three records counted once.
    assert_eq!(
        leaf_total,
        cases.len() as u64,
        "retries count once {}",
        log.at()
    );

    let mut expected: Vec<(String, u64)> = Vec::new();
    for case in &cases {
        let bucket = leaf::counter_bucket(case.leaf);
        match expected.iter_mut().find(|(b, _)| *b == bucket) {
            Some((_, n)) => *n += 1,
            None => expected.push((bucket, 1)),
        }
    }
    expected.sort();
    assert_eq!(counters, expected, "per-leaf totals {}", log.at());
}

// ===========================================================================
// M7 D2: the recorded reason and kind pick the leaf
// ===========================================================================

/// One recorded episode (its events, in the order a producer writes them) and
/// the one leaf it must be counted in.
struct Episode {
    what: &'static str,
    events: Vec<SessionEvent>,
    leaf: Option<&'static str>,
}

/// Fold `episode` through the real processor (the store counter, keyed by
/// leaf) and the publication fold (the total), and check that it is one count
/// in exactly the expected leaf, or none at all.
fn assert_episode(log: &mut TestLog, episode: &Episode) {
    let session = "sess-d2";
    let mut store = AnalyticsStore::new();
    processor().process(&SessionContext::new(session), &episode.events, &mut store);
    let counters = leaf_counters(&store, session);
    let mut published = SessionPreventedHalts::new(session);
    published.publish_history(&episode.events);
    log.line(format!(
        "{}: {:?} -> counters {counters:?}, published {}",
        episode.what,
        episode.events,
        published.count()
    ));
    let expected: Vec<(String, u64)> =
        episode.leaf.map(|key| (leaf::counter_bucket(key), 1)).into_iter().collect();
    assert_eq!(
        counters,
        expected,
        "{}: counted in exactly this leaf {}",
        episode.what,
        log.at()
    );
    assert_eq!(
        published.count(),
        u64::from(episode.leaf.is_some()),
        "{}: the published total is the sum of the leaves {}",
        episode.what,
        log.at()
    );
}

/// An absorbed hold whose held answer was an overload counts as
/// `proxy.overload`, one that was a rate limit as `proxy.rate_limit`, and a
/// hold recorded without its reason (a recording made before the reason
/// existed, or a producer that does not know it) as `proxy.rate_limit`, the
/// cause the event alone proves. The reason refines the hold; it is never an
/// episode of its own, and the retries of one request still count once.
#[test]
fn absorbed_hold_reason_picks_rate_limit_or_overload() {
    let mut log = TestLog::new("absorbed_hold_reason_picks_rate_limit_or_overload");
    let overload = || {
        SessionEvent::proxy_rate_limit_absorbed_pair(
            "req-o",
            6,
            3150,
            ProxyHoldReason::Overload,
            40,
        )
    };
    let mut retried_overload = overload();
    retried_overload.push(SessionEvent::proxy_rate_limit_absorbed(
        "req-o", 7, 3200, 41,
    ));
    retried_overload.extend(overload());
    let episodes = [
        Episode {
            what: "overload (529 / server_is_overloaded)",
            events: overload(),
            leaf: Some(leaf::PROXY_OVERLOAD),
        },
        Episode {
            what: "rate limit (429)",
            events: SessionEvent::proxy_rate_limit_absorbed_pair(
                "req-r",
                2,
                1000,
                ProxyHoldReason::RateLimit,
                42,
            ),
            leaf: Some(leaf::PROXY_RATE_LIMIT),
        },
        Episode {
            what: "legacy hold without a reason",
            events: vec![SessionEvent::proxy_rate_limit_absorbed("req-l", 3, 900, 43)],
            leaf: Some(leaf::PROXY_RATE_LIMIT),
        },
        Episode {
            what: "overload, retried records of the same request",
            events: retried_overload,
            leaf: Some(leaf::PROXY_OVERLOAD),
        },
        Episode {
            what: "overload, the reason read before its hold",
            events: overload().into_iter().rev().collect(),
            leaf: Some(leaf::PROXY_OVERLOAD),
        },
        Episode {
            what: "a reason without its hold",
            events: vec![SessionEvent::proxy_rate_limit_absorbed_reason(
                "req-x",
                ProxyHoldReason::Overload,
                44,
            )],
            leaf: None,
        },
        Episode {
            what: "the reason of another request",
            events: vec![
                SessionEvent::proxy_rate_limit_absorbed("req-a", 1, 100, 45),
                SessionEvent::proxy_rate_limit_absorbed_reason(
                    "req-b",
                    ProxyHoldReason::Overload,
                    45,
                ),
            ],
            leaf: Some(leaf::PROXY_RATE_LIMIT),
        },
    ];
    for episode in &episodes {
        assert_episode(&mut log, episode);
    }
}

/// A Manager continuation whose delivery answered a question the session was
/// blocked on counts as `manager.answer`, one that followed a turn end as
/// `manager.continue`, and one recorded without its kind (a recording made
/// before the kind existed, or a delivery path that does not know it) as
/// `manager.continue`, the continuation the event alone proves. The kind of a
/// resume that is no Manager continuation counts nothing.
#[test]
fn manager_continuation_kind_picks_answer_or_continue() {
    let mut log = TestLog::new("manager_continuation_kind_picks_answer_or_continue");
    let resumed = |deliverer, kind, ts| {
        SessionEvent::session_resumed_pair(SessionEvent::session_resumed(deliverer, ts), kind)
    };
    let episodes = [
        Episode {
            what: "the Manager answered a blocked question",
            events: resumed(
                SessionDeliverer::Manager,
                AwaitingInputKind::QuestionPending,
                50,
            ),
            leaf: Some(leaf::MANAGER_ANSWER),
        },
        Episode {
            what: "the Manager continued after a turn end",
            events: resumed(SessionDeliverer::Manager, AwaitingInputKind::TurnEnded, 51),
            leaf: Some(leaf::MANAGER_CONTINUE),
        },
        Episode {
            what: "legacy Manager resume without a kind",
            events: vec![SessionEvent::session_resumed(SessionDeliverer::Manager, 52)],
            leaf: Some(leaf::MANAGER_CONTINUE),
        },
        Episode {
            what: "a Manager resume whose kind is unknown",
            events: resumed(SessionDeliverer::Manager, AwaitingInputKind::Unknown, 53),
            leaf: Some(leaf::MANAGER_CONTINUE),
        },
        Episode {
            what: "the Manager's answer, participant-attributed",
            events: SessionEvent::session_resumed_pair(
                SessionEvent::session_resumed_from(
                    &ah_rest_api_contract::Participant::from_deliverer(SessionDeliverer::Manager),
                    54,
                ),
                AwaitingInputKind::QuestionPending,
            ),
            leaf: Some(leaf::MANAGER_ANSWER),
        },
        Episode {
            what: "the Manager's answer, the kind read before its resume",
            events: resumed(
                SessionDeliverer::Manager,
                AwaitingInputKind::QuestionPending,
                55,
            )
            .into_iter()
            .rev()
            .collect(),
            leaf: Some(leaf::MANAGER_ANSWER),
        },
        Episode {
            what: "a person answered the question",
            events: resumed(
                SessionDeliverer::Human,
                AwaitingInputKind::QuestionPending,
                56,
            ),
            leaf: None,
        },
        Episode {
            what: "a kind without its resume",
            events: vec![SessionEvent::session_resumed_kind(
                AwaitingInputKind::QuestionPending,
                57,
            )],
            leaf: None,
        },
    ];
    for episode in &episodes {
        assert_episode(&mut log, episode);
    }
}

// ===========================================================================
// every_stall_type_is_named_by_the_leaf_table
// ===========================================================================

/// Each `stall_type` the anti-halting subsystem records has its own `stall.*`
/// leaf (only `unknown` lands in `stall.unknown`), so a new stall category
/// fails here until the spec table and the code table name it.
#[test]
fn every_stall_type_is_named_by_the_leaf_table() {
    let log = TestLog::new("every_stall_type_is_named_by_the_leaf_table");
    for category in all_blocked_categories() {
        let stall_type = stall_type_for(category);
        let leaf = leaf::for_stall_type(stall_type);
        assert_eq!(
            leaf.key,
            format!("stall.{stall_type}"),
            "{category:?} has a leaf of its own {}",
            log.at()
        );
        assert!(
            leaf::find(leaf.key).is_some(),
            "{} is in the table {}",
            leaf.key,
            log.at()
        );
    }
    assert_eq!(leaf::for_stall_type("no-such-stall").key, "stall.unknown");
    assert_eq!(
        leaf::for_stall_type(leaf::SAFETY_PROMPT_STALL_TYPE).key,
        "safety.prompt"
    );
}

// ===========================================================================
// leaf_names_come_from_one_table
// ===========================================================================

/// The spec file this crate's table copies (`specs/Prevented-Halts-Metric.md`).
fn spec_text() -> String {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../specs/Prevented-Halts-Metric.md");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read the spec at {}: {e}", path.display()))
}

/// The body of the spec's § "Leaf counters and their names", up to the next
/// heading of any level.
fn leaf_section(spec: &str) -> &str {
    let start = spec
        .find("\n## Leaf counters and their names\n")
        .expect("the spec has § Leaf counters and their names");
    let body = &spec[start + 1..];
    let body_start = body.find('\n').map_or(body.len(), |i| i + 1);
    let rest = &body[body_start..];
    let end = rest.find("\n#").map_or(rest.len(), |i| i + 1);
    &rest[..end]
}

/// `(key, name)` per row of the section's table, in order.
fn spec_leaf_rows(section: &str) -> Vec<(String, String)> {
    section
        .lines()
        .filter(|line| line.starts_with("| `"))
        .map(|line| {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            // cells[0] is the empty text before the first `|`.
            (cells[1].trim_matches('`').to_string(), cells[2].to_string())
        })
        .collect()
}

/// The text of the bullet in `section` that starts with `marker`, as one line.
fn spec_bullet<'a>(section: &'a str, marker: &str) -> String {
    let start = section
        .find(&format!("- {marker}"))
        .unwrap_or_else(|| panic!("the section has a `{marker}` rule"));
    let rest: &'a str = &section[start + 2..];
    let end = rest.find("\n- ").or_else(|| rest.find("\n\n")).unwrap_or(rest.len());
    rest[..end].split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `` `key` "Name" `` pairs of the Groups rule, in order.
fn spec_groups(groups_rule: &str) -> Vec<(String, String)> {
    let mut groups = Vec::new();
    let mut rest = groups_rule;
    while let Some(open) = rest.find('`') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('`') else { break };
        let key = &after[..close];
        let tail = after[close + 1..].trim_start();
        rest = &after[close + 1..];
        if let Some((name, _)) = tail.strip_prefix('"').and_then(|q| q.split_once('"')) {
            groups.push((key.to_string(), name.to_string()));
        }
    }
    groups
}

/// The leaf table in code equals the spec's table: the same keys, the same
/// names, in the same order; the same groups with the same names; and the
/// "Stuck commands" note says what the spec says it says.
///
/// This is the code-table half of the M7 verification of the same name. The
/// UI half — that the TUI and the WebUI render names only from the published
/// level or this table — is added by the deliverables that build those
/// surfaces (M7 D3–D5).
#[test]
fn leaf_names_come_from_one_table() {
    let mut log = TestLog::new("leaf_names_come_from_one_table");
    let spec = spec_text();
    let section = leaf_section(&spec);

    let spec_rows = spec_leaf_rows(section);
    let code_rows: Vec<(String, String)> =
        leaf::LEAVES.iter().map(|l| (l.key.to_string(), l.name.to_string())).collect();
    log.line(format!("spec rows: {spec_rows:?}"));
    log.line(format!("code rows: {code_rows:?}"));
    assert!(
        spec_rows.len() >= 16,
        "the spec table was parsed {}",
        log.at()
    );
    assert_eq!(code_rows, spec_rows, "keys, names and order {}", log.at());

    // Each leaf's group is its key's `<source>` part.
    for l in leaf::LEAVES {
        assert_eq!(
            Some(l.group),
            l.key.split_once('.').map(|(source, _)| source),
            "{} is in the group its key names {}",
            l.key,
            log.at()
        );
        assert_eq!(leaf::find(l.key), Some(l));
    }

    let groups_rule = spec_bullet(section, "**Groups.**");
    let spec_group_rows = spec_groups(&groups_rule);
    let code_group_rows: Vec<(String, String)> =
        leaf::GROUPS.iter().map(|g| (g.key.to_string(), g.name.to_string())).collect();
    log.line(format!("spec groups: {spec_group_rows:?}"));
    log.line(format!("code groups: {code_group_rows:?}"));
    assert!(
        spec_group_rows.len() >= 4,
        "the Groups rule was parsed {}",
        log.at()
    );
    assert_eq!(code_group_rows, spec_group_rows, "group names {}", log.at());

    // The note under "Stuck commands": the spec says what it says (after
    // "what Agent Harbor did: it "); the code says it with its subject.
    let said = groups_rule
        .split_once("what Agent Harbor did: it ")
        .map(|(_, said)| said.trim_end_matches('.'))
        .expect("the Groups rule says what the Stuck commands note says");
    let stall = leaf::GROUPS.iter().find(|g| g.key == "stall").expect("a stall group");
    assert_eq!(
        stall.note,
        Some(format!("Agent Harbor {said}.").as_str()),
        "the Stuck commands note {}",
        log.at()
    );
    assert_eq!(stall.note, Some(leaf::STUCK_COMMANDS_NOTE));
    for g in leaf::GROUPS.iter().filter(|g| g.key != "stall") {
        assert_eq!(
            g.note,
            None,
            "only Stuck commands carries a note {}",
            log.at()
        );
    }
}

// ===========================================================================
// M8: an account switch is counted as a usage limit or a sign-in failure
// ===========================================================================

/// A rotation counts as `proxy.rotation_limit` when a usage limit (`429`)
/// triggered it and as `proxy.rotation_auth` when a refused credential
/// (`401`, `403`) did (`specs/Prevented-Halts-Metric.md` PHM-AREQ3, rule "A
/// rotation's leaf is decided by the status that triggered it"). A status the
/// proxy never records still is not a usage limit. The retries of one switch
/// count once, and a switch of another request is another episode.
///
/// The second half ties the split to the proxy's own decision: for each
/// upstream answer the proxy switches accounts on — classified by the real
/// `classify_upstream_fault` and decided by the real `decide_rate_limit_action`
/// with an alternate account permitted — the lineage reason the proxy records
/// on `SessionAccountSwitched` (`RateLimit` or `AuthFailure`) is the reason the
/// leaf of a rotation recorded with that answer's status says. A control
/// answer the proxy does not switch on (an overload) is checked to be one.
#[test]
fn rotation_trigger_status_picks_limit_or_auth() {
    let mut log = TestLog::new("rotation_trigger_status_picks_limit_or_auth");
    let rotated = |request: &str, account: &str, status: u16, at: u64| {
        SessionEvent::proxy_credential_rotated(request, "anthropic", account, status, at)
    };
    let episodes = [
        Episode {
            what: "usage limit (429)",
            events: vec![rotated("req-l", "acct-b", 429, 50)],
            leaf: Some("proxy.rotation_limit"),
        },
        Episode {
            what: "credential refused (401)",
            events: vec![rotated("req-a", "acct-b", 401, 51)],
            leaf: Some("proxy.rotation_auth"),
        },
        Episode {
            what: "account-level refusal (403)",
            events: vec![rotated("req-f", "acct-b", 403, 52)],
            leaf: Some("proxy.rotation_auth"),
        },
        Episode {
            what: "a status the proxy never records (500) is no usage limit",
            events: vec![rotated("req-u", "acct-b", 500, 53)],
            leaf: Some("proxy.rotation_auth"),
        },
        Episode {
            what: "a status the proxy never records (402) is no usage limit",
            events: vec![rotated("req-p402", "acct-b", 402, 53)],
            leaf: Some("proxy.rotation_auth"),
        },
        Episode {
            what: "usage limit, retried records of the same switch",
            events: vec![
                rotated("req-r", "acct-c", 429, 54),
                rotated("req-r", "acct-c", 429, 55),
                rotated("req-r", "acct-c", 429, 56),
            ],
            leaf: Some("proxy.rotation_limit"),
        },
    ];
    for episode in &episodes {
        assert_episode(&mut log, episode);
    }
    // Negative control: two switches of different requests are two episodes,
    // one in each leaf.
    let mut store = AnalyticsStore::new();
    processor().process(
        &SessionContext::new("sess-two"),
        &[
            rotated("req-1", "acct-b", 429, 60),
            rotated("req-2", "acct-c", 403, 61),
        ],
        &mut store,
    );
    assert_eq!(
        leaf_counters(&store, "sess-two"),
        vec![
            (leaf::counter_bucket("proxy.rotation_auth"), 1),
            (leaf::counter_bucket("proxy.rotation_limit"), 1),
        ],
        "one switch of each cause {}",
        log.at()
    );
    // The retired key counts nothing.
    assert!(
        leaf::find("proxy.rotation").is_none(),
        "proxy.rotation is retired {}",
        log.at()
    );

    // The proxy's own decision agrees with the leaf.
    use ah_domain_types::AccountLineageReason;
    use llm_api_proxy::proxy::{RateLimitDecision, decide_rate_limit_action};
    use llm_api_proxy::rate_limit_wait::RateLimitWaitPolicy;
    use std::collections::HashMap;
    const NOW_MS: u64 = 1_800_000_000_000;
    // Never wait a limit out, so every limit with an alternate is a switch.
    let policy = RateLimitWaitPolicy {
        wait_out_up_to: std::time::Duration::ZERO,
        client_hold_limit: std::time::Duration::ZERO,
    };
    let headers = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
    };
    let switched_on = [
        (
            "usage limit without a reset",
            429,
            headers(&[]),
            r#"{"error":{"type":"rate_limit_error","message":"usage limit reached"}}"#,
        ),
        (
            "usage limit with Retry-After",
            429,
            headers(&[("Retry-After", "7200")]),
            r#"{"error":{"message":"You have hit your weekly limit"}}"#,
        ),
        (
            "bare 429 with no hint",
            429,
            headers(&[]),
            r#"{"error":{"message":"Too many requests"}}"#,
        ),
        (
            "expired token",
            401,
            headers(&[]),
            r#"{"error":{"type":"authentication_error"}}"#,
        ),
        (
            "suspended account",
            403,
            headers(&[]),
            r#"{"error":{"message":"This account is suspended"}}"#,
        ),
    ];
    for (what, status, headers, body) in &switched_on {
        let fault = ah_credentials::classify_upstream_fault(*status, headers, body, NOW_MS, None);
        let decision = decide_rate_limit_action(&fault, NOW_MS, &policy, true);
        log.line(format!("{what}: {status} -> {fault:?} -> {decision:?}"));
        let RateLimitDecision::SwitchAccount { reason } = decision else {
            panic!("{what}: the proxy switches accounts on it {}", log.at());
        };
        let expected = match reason {
            AccountLineageReason::RateLimit => "proxy.rotation_limit",
            AccountLineageReason::AuthFailure => "proxy.rotation_auth",
            other => panic!("{what}: a switch recorded as {other:?} {}", log.at()),
        };
        let event = rotated("req-p", "acct-b", *status, 70);
        assert_eq!(
            PreventedHaltsDerivation::leaf_of(&event).map(|l| l.key),
            Some(expected),
            "{what}: the leaf of a {status} switch matches the proxy's {reason:?} {}",
            log.at()
        );
    }
    // Control: the proxy does not switch on an overload, so it never records
    // a rotation for one.
    let overload = ah_credentials::classify_upstream_fault(
        529,
        &headers(&[]),
        r#"{"error":{"type":"overloaded_error"}}"#,
        NOW_MS,
        None,
    );
    assert!(
        !matches!(
            decide_rate_limit_action(&overload, NOW_MS, &policy, true),
            RateLimitDecision::SwitchAccount { .. }
        ),
        "an overload is no account switch {}",
        log.at()
    );
}
