// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager's evaluation scheduler in a real server
//! (`specs/Manager-Agent.md` § The evaluation scheduler; milestone M6 of
//! `milestones/2026-10-14-Inbox-Prioritization.milestones.org`).
//!
//! The real server runs on a loopback port over the real (in-memory SQLite)
//! database through [`RestHarness`], with its inbox and cache-warmth trackers
//! wired to the session store and its evaluation scheduler started, as in
//! production. A session parks by the event a recorder reports, and the
//! scheduler decides through the real `DecisionFramework` and delivers
//! through the real `deliver_manager_decision` and `Session::deliver`.
//!
//! What stands in, and why:
//!
//! - The Manager LLM is a `ScriptedManagerLlm`, the in-process analogue of
//!   the LLM API Proxy scenario mock (as in `manager_decision_delivery.rs`):
//!   no test calls a provider, and the decision's text is not under test.
//! - The runtime backend is the harness's `TestTaskController`, which records
//!   what a live session receives instead of running an agent: the test is
//!   about when the scheduler delivers, not about an agent consuming it.
//! - Time is the server's injectable clock, a `ManualWarmthClock`, so the
//!   two-hour elapsed schedule passes without waiting. A negative check waits
//!   [`QUIET`] of real time for a delivery that must not come; its positive
//!   twin shows a due delivery arrives well inside that window.
//!
//! @tag inbox-prioritization
//! @spec specs/Manager-Agent.md#the-evaluation-scheduler

mod common;

use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

use ah_manager_agent::decision::{ManagerSituation, ScriptedManagerLlm};
use ah_rest_api_contract::{
    SessionAgentQuestionKind, SessionDeliverer, SessionEvent, SessionStatus,
};
use ah_rest_server::cache_warmth::ManualWarmthClock;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::evaluation_scheduler::{EvaluationHolds, ManagerEvaluationSetup};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::test_controller::{InjectedFrame, TestTaskController};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use common::rest_harness::RestHarness;

/// How long a negative check waits for a delivery that must not come.
const QUIET: Duration = Duration::from_millis(750);

/// How long a positive check waits for a due delivery.
const DUE: Duration = Duration::from_secs(10);

/// What the scripted Manager answers at an ended turn.
const CONTINUE: &str = "please continue with the next milestone";

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-evaluation-scheduler-rest-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "evaluation scheduler test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn millis(at: DateTime<Utc>) -> u64 {
    u64::try_from(at.timestamp_millis()).expect("positive time")
}

struct Fixture {
    harness: RestHarness,
    controller: Arc<TestTaskController>,
    clock: Arc<ManualWarmthClock>,
    holds: EvaluationHolds,
    /// The Manager LLM, kept to read which decisions it was asked for.
    llm: Arc<ScriptedManagerLlm>,
    now: DateTime<Utc>,
}

impl Fixture {
    /// A server whose Manager continues every item it is asked about, the
    /// ended turns and the questions alike.
    async fn start() -> Self {
        let decision = format!(r#"{{"action":"continue","message":"{CONTINUE}"}}"#);
        Self::start_with(
            ScriptedManagerLlm::new()
                .with(ManagerSituation::HeartbeatDecision, decision.clone())
                .with(ManagerSituation::AnswerImplementerQuestion, decision),
        )
        .await
    }

    async fn start_with(llm: ScriptedManagerLlm) -> Self {
        let llm = Arc::new(llm);
        let setup = ManagerEvaluationSetup::new(llm.clone());
        let holds = setup.holds.clone();
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
            api_key: None,
            ..ServerConfig::default()
        };
        config.manager_evaluation.install(setup);
        let controller = Arc::new(TestTaskController::new());
        let harness = RestHarness::start_with_config(controller.clone(), config).await;
        let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
        let clock = Arc::new(ManualWarmthClock::new(now));
        harness.cache_warmth.use_clock(clock.clone());
        Self {
            harness,
            controller,
            clock,
            holds,
            llm,
            now,
        }
    }

    /// A live session whose agent ended its turn and parked for the user
    /// at the fixture's now. Returns the session and its inbox item's id.
    async fn ended_turn(&self) -> (String, String) {
        let session_id = self.running_session().await;
        self.event(
            &session_id,
            SessionEvent::session_awaiting_input("claude-stop-hook", millis(self.now)),
        )
        .await;
        let item = self.item_of(&session_id).await;
        (session_id, item)
    }

    /// A live session held on a blocking confirmation (the agent waits on
    /// the question's RPC) since the fixture's now. Returns the session and
    /// its inbox item's id.
    async fn held_on_question(&self) -> (String, String) {
        let session_id = self.running_session().await;
        let at = millis(self.now);
        self.event(
            &session_id,
            SessionEvent::agent_question(
                "41",
                SessionAgentQuestionKind::Confirmation,
                "Delete the build cache?",
                &[],
                at,
            ),
        )
        .await;
        self.event(&session_id, SessionEvent::session_awaiting_input("41", at)).await;
        let item = self.item_of(&session_id).await;
        (session_id, item)
    }

    /// A new session, running.
    async fn running_session(&self) -> String {
        let session_id = self
            .harness
            .session_store
            .create_session(&RestHarness::sample_task_request())
            .await
            .expect("create session")
            .into_iter()
            .next()
            .expect("one session");
        self.harness.set_session_status(&session_id, SessionStatus::Running).await;
        session_id
    }

    /// The id the server's inbox gives `session_id`'s item, as a client
    /// holding the item reads it.
    async fn item_of(&self, session_id: &str) -> String {
        self.harness.cache_warmth.settled().await;
        let inbox: serde_json::Value = reqwest::Client::new()
            .get(format!("{}/api/v1/inbox", self.harness.rest_url))
            .send()
            .await
            .expect("GET /api/v1/inbox")
            .json()
            .await
            .expect("JSON");
        inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["session"]["id"] == session_id)
            .and_then(|item| item["id"].as_str())
            .unwrap_or_else(|| panic!("the session waits in the inbox: {inbox}"))
            .to_string()
    }

    async fn event(&self, session_id: &str, event: SessionEvent) {
        self.harness
            .session_store
            .add_session_event(session_id, event)
            .await
            .expect("store the event");
    }

    /// Move the server's clock to `after` past the fixture's now.
    fn at(&self, after: ChronoDuration) {
        self.clock.set(self.now + after);
    }

    async fn delivered(&self, session_id: &str) -> Vec<String> {
        self.controller
            .injected_frames(session_id)
            .await
            .into_iter()
            .filter_map(|frame| match frame {
                InjectedFrame::Bytes(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
                InjectedFrame::Resize(..) => None,
            })
            .collect()
    }

    /// The messages delivered to `session_id` within `within`, waiting until
    /// one arrives or the time is up.
    async fn delivered_within(
        &self,
        session_id: &str,
        within: Duration,
        log: &mut TestLog,
    ) -> Vec<String> {
        let until = tokio::time::Instant::now() + within;
        loop {
            let delivered = self.delivered(session_id).await;
            if !delivered.is_empty() || tokio::time::Instant::now() >= until {
                log.record(format!("delivered to {session_id}: {delivered:?}"));
                return delivered;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// An ended turn is continued when the autonomy curve reaches the acting
/// bias (two hours on the default curve), and not a moment before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_continues_an_ended_turn_at_the_acting_bias() {
    let mut log = TestLog::new("acting-bias");
    let fixture = Fixture::start().await;
    let (session_id, _) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::hours(2) - ChronoDuration::seconds(1));
    let early = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        early.is_empty(),
        "nothing before the acting bias: {early:?}"
    );

    fixture.at(ChronoDuration::hours(2));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "one continuation at the acting bias: {delivered:?}"
    );
    assert!(
        delivered[0].contains(CONTINUE),
        "the Manager's message: {delivered:?}"
    );
}

/// The rejection twin: the operator answers first, which cancels the timer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_cancels_the_evaluation_when_the_operator_answers() {
    let mut log = TestLog::new("cancel");
    let fixture = Fixture::start().await;
    let (session_id, _) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::hours(1));
    fixture
        .event(
            &session_id,
            SessionEvent::session_resumed(SessionDeliverer::Human, millis(fixture.now) + 3_600_000),
        )
        .await;
    fixture.at(ChronoDuration::hours(3));
    let delivered = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        delivered.is_empty(),
        "nothing is delivered to it: {delivered:?}"
    );
    // Cancelled, not merely refused at delivery: the Manager is never asked.
    let asked = fixture.llm.recorded_prompts();
    assert!(
        asked.is_empty(),
        "the answered item is not evaluated: {} prompts",
        asked.len()
    );
}

/// The hold twin: while the operator has the item open nothing fires, and
/// the elapsed schedule resumes with the time already elapsed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_holds_the_item_while_the_operator_has_it_open() {
    let mut log = TestLog::new("hold");
    let fixture = Fixture::start().await;
    let (session_id, item) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::hours(1));
    let hold = fixture.holds.hold(&item);
    // Let the scheduler see the hold at 1 h before the clock moves on, and
    // the release at 90 min before it moves again.
    tokio::time::sleep(QUIET).await;
    fixture.at(ChronoDuration::minutes(90));
    tokio::time::sleep(QUIET).await;
    drop(hold);
    tokio::time::sleep(QUIET).await;

    fixture.at(ChronoDuration::hours(2));
    let early = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        early.is_empty(),
        "the held half hour does not count: {early:?}"
    );

    fixture.at(ChronoDuration::minutes(150));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "delivered half an hour later: {delivered:?}"
    );
}

/// The held twin of the acting-bias test: a session held on its question is
/// waiting on a blocking RPC, so whatever reaches it is its reply, and on an
/// approval gate a reply approves. The Manager is asked at the same point and
/// chooses `continue`, which is not an answer: nothing is delivered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_never_steers_a_session_held_on_its_question() {
    let mut log = TestLog::new("held-question");
    let fixture = Fixture::start().await;
    let (session_id, _) = fixture.held_on_question().await;

    fixture.at(ChronoDuration::hours(2));
    // Wait until the Manager was asked, so the quiet window below follows a
    // decision that was made, not one that never ran.
    let until = tokio::time::Instant::now() + DUE;
    while fixture.llm.recorded_prompts().is_empty() && tokio::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let asked = fixture.llm.recorded_prompts();
    log.record(format!(
        "asked: {:?}",
        asked.iter().map(|(situation, _)| situation).collect::<Vec<_>>()
    ));
    assert_eq!(
        asked.first().map(|(situation, _)| *situation),
        Some(ManagerSituation::AnswerImplementerQuestion),
        "the question is evaluated at the acting bias"
    );
    let delivered = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        delivered.is_empty(),
        "a continue must not reach a session held on its question: {delivered:?}"
    );
}
