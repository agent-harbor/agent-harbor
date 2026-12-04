// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics **M7 D1** verification: every counted prevented-halt
//! episode lands in exactly one leaf, and the leaves' keys and names come from
//! one table in code that equals the spec's table.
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
use ah_rest_api_contract::{SessionDeliverer, SessionEndOutcome, SessionEvent};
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
        Case {
            what: "Credential rotation succeeded".into(),
            event: SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 429, 10),
            leaf: "proxy.rotation",
        },
        // The absorbed-hold event does not yet record whether the hold was a
        // rate limit or an overload (M7 D2 closes that gap); until it does,
        // the spec's rule puts the episode under the leaf the event proves.
        Case {
            what: "Rate-limit absorbed".into(),
            event: SessionEvent::proxy_rate_limit_absorbed("req-2", 3, 4200, 11),
            leaf: "proxy.rate_limit",
        },
        Case {
            what: "Dispatcher restarted".into(),
            event: SessionEvent::dispatcher_restarted("camp-1", 1, 12),
            leaf: "loop.dispatcher_restart",
        },
        // `SessionResumed{deliverer=Manager}` does not yet record whether the
        // Manager answered a question or followed a turn end (M7 D2); the
        // event proves a Manager continuation, which is `manager.continue`.
        Case {
            what: "Session continued by the Manager".into(),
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
        SessionEvent::prevented_halts(7, 95),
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
