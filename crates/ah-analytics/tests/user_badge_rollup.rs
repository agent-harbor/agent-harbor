// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges **M2**: the per-user badge rollup and its privacy
//! gate (`specs/Public-Telemetry-Badges.md` § "Analytics Store & Rollup
//! Extensions", § "Privacy & Opt-In Controls").
//!
//! # Mocks
//!
//! None. The inputs are the real recorded event types (built with the
//! contract's own constructors and the executor-side event builders of
//! `ah-badge-attribution`) and ledger rows of the shape
//! `ah_local_db::BadgeLedgerStore` returns; the cross-session ledger itself is
//! exercised against a real database in `badge_attribution.rs`. Everything
//! here is the pure rollup and redaction, so the window edges can be placed
//! to the second.

use ah_analytics::{
    BadgeSessionInput, BadgeSessionRunState, BadgeTestTotal, UserBadgeRollup,
    badge_rollup_bucket_start, compute_user_badge_rollup, public_badge_rollup,
};
use ah_badge_attribution::{Inventory, inventory_event};
use ah_domain_types::telemetry_badge::{
    BADGE_MESSAGE_MATCH_WINDOW_SECS, BadgeLedgerCommit, BadgeLedgerPullRequest,
    BadgePullRequestStatus, BadgeWindow, SECONDS_PER_DAY, TelemetryBadgeConfig,
    TelemetryBadgeVisibility,
};
use ah_rest_api_contract::{
    DeepResearchProvider, SessionEvent, SessionLlmRequestEvent, TokenUsage, TokenUsageSource,
};

const NOW: u64 = 1_800_000_000;
const DAY: u64 = SECONDS_PER_DAY;

fn llm(input: u64, output: u64, cached: u64, at: u64) -> SessionEvent {
    let usage = TokenUsage {
        source: TokenUsageSource::ProviderReported,
        input_tokens: Some(input),
        output_tokens: Some(output),
        input_cached_tokens: Some(cached),
        ..TokenUsage::default()
    };
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-opus".to_vec(),
        message_count: 1,
        response_summary: Vec::new(),
        has_tool_calls: false,
        usage: Some(usage.into()),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: at,
        capture: None,
    })
}

fn fingerprint(seed: char) -> String {
    std::iter::repeat_n(seed, 64).collect()
}

/// The organization every ledger row of these tests is counted under; the
/// rollup counts whatever rows it is given (the service leaves out rows of
/// organizations that do not feed the badge before calling it).
fn ledger_org() -> String {
    "00000000-0000-0000-0000-000000000000".to_string()
}

fn ledger_commit(repo: char, id: char, lines: (u64, u64), at: u64) -> BadgeLedgerCommit {
    BadgeLedgerCommit {
        org_id: Some(ledger_org()),
        repo_fingerprint: fingerprint(repo),
        project_fingerprint: fingerprint('p'),
        commit_sha: std::iter::repeat_n(id, 40).collect(),
        patch_id_sha256: None,
        message_digest_sha256: None,
        first_session_id: "s".to_string(),
        first_observed_at: at,
        last_observed_at: at,
        lines_added: lines.0,
        lines_removed: lines.1,
        doc_lines_delta: 0,
    }
}

/// `commit` with the patch id and the message digest the seeds stand for.
fn identified(
    commit: BadgeLedgerCommit,
    patch: Option<char>,
    message: Option<char>,
) -> BadgeLedgerCommit {
    BadgeLedgerCommit {
        patch_id_sha256: patch.map(fingerprint),
        message_digest_sha256: message.map(fingerprint),
        ..commit
    }
}

fn sample(session: &str, repo: char, code: u64, tests: Option<u64>, at: u64) -> SessionEvent {
    inventory_event(
        session,
        &fingerprint(repo),
        &Inventory {
            code_loc: code,
            doc_loc: 1,
            test_count: tests,
        },
        at,
    )
}

fn rollup_of(
    sessions: &[(&str, Option<&str>, BadgeSessionRunState, Vec<SessionEvent>)],
) -> UserBadgeRollup {
    let inputs: Vec<BadgeSessionInput<'_>> = sessions
        .iter()
        .map(|(id, family, state, events)| BadgeSessionInput {
            session_id: id,
            agent_family: *family,
            run_state: *state,
            events,
        })
        .collect();
    compute_user_badge_rollup(&inputs, &[], &[], NOW)
}

/// Every window is `[now - length, now]`, both ends inclusive, for events and
/// for ledger rows alike; nothing after `now` counts.
#[test]
fn windows_include_their_edges_and_nothing_after_now() {
    let week_edge = NOW - 7 * DAY;
    let commits = [
        ledger_commit('a', '1', (1, 0), NOW),
        ledger_commit('a', '2', (10, 0), week_edge),
        ledger_commit('a', '3', (100, 0), week_edge - 1),
        ledger_commit('a', '4', (1_000, 0), NOW - 90 * DAY),
        ledger_commit('a', '5', (10_000, 0), NOW - 90 * DAY - 1),
        ledger_commit('a', '6', (100_000, 0), NOW + 1),
    ];
    let requests = [BadgeLedgerPullRequest {
        org_id: Some(ledger_org()),
        repo_fingerprint: fingerprint('a'),
        forge_kind: "github".into(),
        pr_number: 1,
        first_session_id: "s".into(),
        latest_head_sha: None,
        status: BadgePullRequestStatus::Merged,
        forge_verified: false,
        opened_at: Some(week_edge - 1),
        merged_at: Some(week_edge),
    }];
    let events = vec![
        llm(1, 0, 0, NOW),
        llm(10, 0, 0, week_edge),
        llm(100, 0, 0, week_edge - 1),
        llm(1_000, 0, 0, NOW + 1),
    ];
    let inputs = [BadgeSessionInput {
        session_id: "s",
        agent_family: Some("Claude Code"),
        run_state: BadgeSessionRunState::Completed,
        events: &events,
    }];
    let rollup = compute_user_badge_rollup(&inputs, &commits, &requests, NOW);

    let week = &rollup.days_7;
    assert_eq!(week.git.commits, 2);
    assert_eq!(week.git.lines_added, 11, "now and the 7-day edge");
    assert_eq!(
        (week.git.pull_requests_opened, week.git.pull_requests_merged),
        (0, 1)
    );
    assert_eq!(week.tokens.input, 11);
    let month = &rollup.days_30;
    assert_eq!(month.git.lines_added, 111);
    assert_eq!(month.git.pull_requests_opened, 1);
    assert_eq!(month.tokens.input, 111);
    let quarter = &rollup.days_90;
    assert_eq!(
        quarter.git.commits, 4,
        "the 90-day edge counts, one second earlier does not"
    );
    assert_eq!(quarter.git.lines_added, 1_111);
    assert_eq!(rollup.window(BadgeWindow::Days90), quarter);
    assert_eq!(rollup.evaluated_at, NOW);
    assert_eq!((rollup.active_repos, rollup.active_projects), (1, 1));
}

/// The message rule (`specs/Public-Telemetry-Badges.md` § "Commit & PR
/// Deduplication Ledger", "Commits without a patch id"): a row without a
/// patch id counts once with a row of its repository carrying the same
/// message digest whose first observation is at most 14 days away (the edge
/// included), at the earliest observation of the two and with that one's
/// lines; one second further, or in another repository, it is another commit;
/// rows without a digest count each, rows with a patch id are never folded
/// into another, and a chain of duplicates counts once.
#[test]
fn commits_without_a_patch_id_count_once_per_message_within_the_window() {
    assert_eq!(BADGE_MESSAGE_MATCH_WINDOW_SECS, 14 * DAY);
    let at = |days: u64| NOW - days * DAY;
    let commits = [
        // A legacy row (no patch id) and its rebase (with one), 10 days
        // apart: one commit, counted at the legacy row's time (60 days ago)
        // with its lines.
        identified(ledger_commit('a', '1', (5, 1), at(60)), None, Some('m')),
        identified(
            ledger_commit('a', '2', (7, 2), at(50)),
            Some('1'),
            Some('m'),
        ),
        // The same message in another repository: another commit.
        identified(ledger_commit('b', '3', (11, 0), at(55)), None, Some('m')),
        // Exactly 14 days apart: one commit.
        identified(ledger_commit('a', '4', (1, 0), at(80)), None, Some('n')),
        identified(ledger_commit('a', '5', (1, 0), at(66)), None, Some('n')),
        // One second more than 14 days apart: two commits.
        identified(ledger_commit('a', '6', (2, 0), at(85)), None, Some('o')),
        identified(
            ledger_commit('a', '7', (2, 0), at(85) + 14 * DAY + 1),
            None,
            Some('o'),
        ),
        // No digest (a legacy row never re-observed): each counts.
        ledger_commit('a', '8', (3, 0), at(5)),
        ledger_commit('a', '9', (3, 0), at(5)),
        // Two changes with patch ids and one message ("fix tests"): both count.
        identified(ledger_commit('a', 'a', (4, 0), at(5)), Some('2'), Some('q')),
        identified(ledger_commit('a', 'b', (4, 0), at(5)), Some('3'), Some('q')),
        // A chain, each link 10 days apart (20 end to end): one commit.
        identified(ledger_commit('a', 'c', (1, 0), at(45)), None, Some('r')),
        identified(ledger_commit('a', 'd', (1, 0), at(35)), None, Some('r')),
        identified(ledger_commit('a', 'e', (1, 0), at(25)), None, Some('r')),
        // A legacy row 35 days ago folded into its rebase of 25 days ago: the
        // commit counts 35 days ago, outside the 30-day window, though the
        // rebase alone would be inside it.
        identified(ledger_commit('a', 'f', (9, 0), at(35)), None, Some('s')),
        identified(
            ledger_commit('a', '0', (9, 0), at(25)),
            Some('4'),
            Some('s'),
        ),
    ];
    let rollup = compute_user_badge_rollup(&[], &commits, &[], NOW);
    let quarter = &rollup.days_90.git;
    assert_eq!(quarter.commits, 11, "{quarter:?}");
    assert_eq!(
        quarter.lines_added,
        5 + 11 + 1 + (2 + 2) + (3 + 3) + (4 + 4) + 1 + 9,
        "each folded commit keeps the earliest form's lines"
    );
    assert_eq!(
        quarter.lines_removed, 1,
        "the legacy row's, not the rebase's 2"
    );
    let month = &rollup.days_30.git;
    assert_eq!(
        (month.commits, month.lines_added),
        (4, 3 + 3 + 4 + 4),
        "the chain and the folded rebase count at their earliest observation"
    );
    // Without digests, nothing folds: every row is its own commit.
    let bare: Vec<BadgeLedgerCommit> = commits
        .iter()
        .cloned()
        .map(|commit| BadgeLedgerCommit {
            message_digest_sha256: None,
            ..commit
        })
        .collect();
    let rollup = compute_user_badge_rollup(&[], &bare, &[], NOW);
    assert_eq!(rollup.days_90.git.commits, bare.len() as u64);
    // The digest never reaches the rollup.
    let json =
        serde_json::to_string(&compute_user_badge_rollup(&[], &commits, &[], NOW)).expect("json");
    for seed in ['m', 'n', 'o', 'q', 'r', 's'] {
        assert!(!json.contains(&fingerprint(seed)), "no message digest");
    }
}

/// Tokens, families, runs, recoveries and briefs per window; an unsuccessful
/// session is not a run but its tokens and family still count.
#[test]
fn session_categories_roll_up_per_window() {
    let old = NOW - 20 * DAY;
    let rollup = rollup_of(&[
        (
            "s1",
            Some("Claude Code"),
            BadgeSessionRunState::Completed,
            vec![
                llm(100, 20, 5, NOW - DAY),
                SessionEvent::anti_halting_resume_confirmed("i-1", "stall", NOW - DAY),
                SessionEvent::anti_halting_resume_confirmed("i-1", "stall", NOW - DAY),
                SessionEvent::session_deep_research_completed(
                    "s1",
                    DeepResearchProvider::ChatgptPro,
                    fingerprint('b'),
                    NOW - DAY,
                ),
            ],
        ),
        (
            "s2",
            Some("Codex"),
            BadgeSessionRunState::Active,
            vec![
                llm(1, 1, 1, old),
                SessionEvent::session_deep_research_completed(
                    "s2",
                    DeepResearchProvider::GeminiDeepResearch,
                    fingerprint('c'),
                    old,
                ),
            ],
        ),
        (
            "s3",
            Some("Gemini CLI"),
            BadgeSessionRunState::Unsuccessful,
            vec![llm(7, 0, 0, NOW)],
        ),
        // A session whose activity is all outside every window.
        (
            "s4",
            Some("Grok"),
            BadgeSessionRunState::Completed,
            vec![llm(9, 9, 9, NOW - 200 * DAY)],
        ),
    ]);
    let week = &rollup.days_7;
    assert_eq!(
        (week.tokens.input, week.tokens.output, week.tokens.cached),
        (107, 20, 5)
    );
    assert_eq!(
        week.agent_families,
        vec!["Claude Code".to_string(), "Gemini CLI".to_string()]
    );
    assert_eq!(
        week.autonomous_sessions, 1,
        "the failed session is not a run"
    );
    assert_eq!(week.prevented_halts, 1, "one recovery, recorded twice");
    assert_eq!(week.deep_research_briefs, 1);
    assert_eq!(
        week.deep_research_providers,
        vec!["chatgpt_pro".to_string()]
    );
    let month = &rollup.days_30;
    assert_eq!(month.tokens.total(), 107 + 20 + 5 + 3);
    assert_eq!(month.autonomous_sessions, 2);
    assert_eq!(month.agent_families.len(), 3);
    assert_eq!(month.deep_research_briefs, 2);
    assert_eq!(
        month.deep_research_providers,
        vec![
            "chatgpt_pro".to_string(),
            "gemini_deep_research".to_string()
        ]
    );
    assert!(!rollup.days_90.agent_families.contains(&"Grok".to_string()));
}

/// Tracked size and the partial test total ("Sum, marked partial"): the
/// latest sample per repository; the test total sums the repositories with a
/// reported count, is partial when some have none, unknown (never 0) when
/// none has one; a later sample without a count keeps the earlier count, and
/// a reported 0 is a count.
#[test]
fn tracked_totals_and_the_partial_test_total() {
    // No repository ever reported a count: unknown, not 0.
    let unknown = rollup_of(&[(
        "s1",
        None,
        BadgeSessionRunState::Completed,
        vec![
            sample("s1", 'a', 100, None, NOW - DAY),
            sample("s1", 'b', 50, None, NOW - DAY),
        ],
    )]);
    assert_eq!(unknown.codebase.tests, None);
    assert_eq!(
        (unknown.codebase.code_loc, unknown.codebase.doc_loc),
        (150, 2)
    );
    assert_eq!(unknown.codebase.repositories, 2);

    // One of two repositories reported: the sum, marked partial. Repository
    // a's later sample reports no count, which leaves its earlier one; its
    // latest code size wins.
    let partial = rollup_of(&[
        (
            "s1",
            None,
            BadgeSessionRunState::Completed,
            vec![
                sample("s1", 'a', 100, Some(40), NOW - 3 * DAY),
                sample("s1", 'b', 50, None, NOW - DAY),
            ],
        ),
        (
            "s2",
            None,
            BadgeSessionRunState::Completed,
            vec![sample("s2", 'a', 120, None, NOW - DAY)],
        ),
    ]);
    assert_eq!(
        partial.codebase.tests,
        Some(BadgeTestTotal {
            count: 40,
            partial: true
        })
    );
    assert_eq!(partial.codebase.code_loc, 170, "repository a's latest size");

    // Every repository reported (one of them 0): exact.
    let exact = rollup_of(&[(
        "s1",
        None,
        BadgeSessionRunState::Completed,
        vec![
            sample("s1", 'a', 1, Some(0), NOW - DAY),
            sample("s1", 'b', 1, Some(5), NOW - DAY),
        ],
    )]);
    assert_eq!(
        exact.codebase.tests,
        Some(BadgeTestTotal {
            count: 5,
            partial: false
        })
    );

    // A sample attributed to another session, or older than the retention
    // window, is not counted.
    let stale = rollup_of(&[(
        "s1",
        None,
        BadgeSessionRunState::Completed,
        vec![
            sample("other", 'a', 9, Some(9), NOW - DAY),
            sample("s1", 'b', 9, Some(9), NOW - 91 * DAY),
        ],
    )]);
    assert_eq!(stale.codebase.repositories, 0);
    assert_eq!(stale.codebase.tests, None);
}

fn populated() -> UserBadgeRollup {
    let events = vec![
        llm(100, 20, 5, NOW - DAY),
        SessionEvent::anti_halting_resume_confirmed("i-1", "stall", NOW - DAY),
        SessionEvent::session_deep_research_completed(
            "s1",
            DeepResearchProvider::Perplexity,
            fingerprint('b'),
            NOW - DAY,
        ),
        sample("s1", 'a', 100, Some(3), NOW - DAY),
    ];
    let inputs = [BadgeSessionInput {
        session_id: "s1",
        agent_family: Some("Claude Code"),
        run_state: BadgeSessionRunState::Completed,
        events: &events,
    }];
    compute_user_badge_rollup(
        &inputs,
        &[ledger_commit('a', '1', (4, 2), NOW - DAY)],
        &[],
        NOW,
    )
}

/// The default-off gate, and every visibility flag exposing exactly its own
/// category.
#[test]
fn default_off_gate_and_each_redaction_flag_alone() {
    let rollup = populated();
    assert_eq!(
        public_badge_rollup(&TelemetryBadgeConfig::default(), &rollup),
        None,
        "a user who never opted in exposes nothing"
    );
    let hidden = public_badge_rollup(
        &TelemetryBadgeConfig {
            enabled: true,
            ..TelemetryBadgeConfig::default()
        },
        &rollup,
    )
    .expect("enabled");
    for window in BadgeWindow::ALL {
        assert_eq!(
            hidden.window(window),
            &Default::default(),
            "every category hidden"
        );
    }
    assert_eq!(
        (hidden.active_projects, hidden.active_repos, hidden.codebase),
        (None, None, None)
    );

    type Flag = fn(&mut TelemetryBadgeVisibility);
    let flags: [(&str, Flag); 9] = [
        ("counts", |v| v.expose_project_and_repo_counts = true),
        ("tokens", |v| v.expose_token_counts = true),
        ("breakdown", |v| v.expose_token_breakdown = true),
        ("families", |v| v.expose_agent_families = true),
        ("sessions", |v| v.expose_autonomous_sessions = true),
        ("halts", |v| v.expose_prevented_halts = true),
        ("research", |v| v.expose_deep_research = true),
        ("git", |v| v.expose_git_throughput = true),
        ("codebase", |v| v.expose_codebase_totals = true),
    ];
    for (name, set) in flags {
        let mut config = TelemetryBadgeConfig {
            enabled: true,
            ..TelemetryBadgeConfig::default()
        };
        set(&mut config.visibility);
        let shown = public_badge_rollup(&config, &rollup).expect("enabled");
        let week = &shown.days_7;
        let present = [
            (
                "counts",
                shown.active_projects.is_some() && shown.active_repos.is_some(),
            ),
            ("tokens", week.tokens_total == Some(125)),
            ("breakdown", week.token_breakdown.is_some()),
            (
                "families",
                week.agent_families == Some(vec!["Claude Code".to_string()]),
            ),
            ("sessions", week.autonomous_sessions == Some(1)),
            ("halts", week.prevented_halts == Some(1)),
            (
                "research",
                week.deep_research_briefs == Some(1)
                    && week.deep_research_providers == Some(vec!["perplexity".to_string()]),
            ),
            (
                "git",
                week.git.is_some_and(|git| git.commits == 1 && git.lines_added == 4),
            ),
            (
                "codebase",
                shown.codebase.is_some_and(|c| c.code_loc == 100),
            ),
        ];
        // The tracked size carries no repository count: that number is the
        // project-and-repository category, not the codebase one.
        let public_json = serde_json::to_string(&shown).expect("json");
        assert!(
            !public_json.contains("repositories"),
            "flag {name}: a repository count outside expose_project_and_repo_counts"
        );
        for (category, visible) in present {
            // The breakdown alone would reveal the total it sums to, so it
            // shows only together with the token counts.
            let expected = category == name && name != "breakdown";
            assert_eq!(visible, expected, "flag {name}: category {category}");
        }
        // Nothing hidden leaks into another window either.
        if name != "tokens" {
            assert_eq!(shown.days_30.tokens_total, None, "flag {name}");
        }
    }
    let mut both = TelemetryBadgeConfig {
        enabled: true,
        ..TelemetryBadgeConfig::default()
    };
    both.visibility.expose_token_counts = true;
    both.visibility.expose_token_breakdown = true;
    let shown = public_badge_rollup(&both, &rollup).expect("enabled");
    assert_eq!(
        shown.days_7.token_breakdown.map(|t| (t.cached, t.input, t.output)),
        Some((5, 100, 20))
    );
}

/// The rollup is materialized per 5-minute bucket and evaluated at its start;
/// its JSON holds aggregates only.
#[test]
fn buckets_and_the_materialized_form() {
    assert_eq!(
        badge_rollup_bucket_start(NOW + 299),
        NOW,
        "NOW is a bucket boundary"
    );
    assert_eq!(badge_rollup_bucket_start(NOW + 300), NOW + 300);
    let rollup = populated();
    let json = serde_json::to_string(&rollup).expect("json");
    assert!(
        !json.contains(&fingerprint('a')),
        "no repository fingerprint"
    );
    assert!(!json.contains(&fingerprint('p')), "no project fingerprint");
    assert!(!json.contains(&"1".repeat(40)), "no commit id");
    assert!(!json.contains("\"s1\""), "no session id");
    let back: UserBadgeRollup = serde_json::from_str(&json).expect("parse");
    assert_eq!(back, rollup);
}
