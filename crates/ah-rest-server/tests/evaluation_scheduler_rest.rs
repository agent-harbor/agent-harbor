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
//! - Where the Manager evaluates in a spawned Manager session, the session is
//!   made by a `ScriptedSpawnHost` behind the server's `ManagerSessionHost`
//!   seam: it makes the session in the real store and plays its reply, in
//!   place of launching an agent by one of the per-agent mechanisms, none
//!   of which this test is about. The seed it is handed is real: the
//!   server reads it from a git repository the test commits a journal to.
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

use ah_config_types::manager::ManagerContextConfig;
use ah_core::agent_selection::ManagerAgentChoice;
use ah_domain_types::AgentSoftware;
use ah_manager_agent::decision::{ManagerSituation, ScriptedManagerLlm};
use ah_manager_agent::mechanism::{ManagerAgent, Mechanism};
use ah_manager_agent::seed::{JournalWindow, build_seed};
use ah_manager_agent::seed_source::read_seed_source;
use ah_manager_agent::spawn::{ManagerContextSource, ManagerSpawn};
use ah_rest_api_contract::{
    SessionAgentQuestionKind, SessionDeliverer, SessionEvent, SessionStatus,
};
use ah_rest_server::cache_warmth::{ManualWarmthClock, WarmthClock as _};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::evaluation_scheduler::{
    EvaluationHolds, ManagerEvaluationSetup, ManagerScheduleSettings,
};
use ah_rest_server::inbox_claims::InboxClaims;
use ah_rest_server::manager_fresh_spawn::ManagerSpawnConfig;
use ah_rest_server::manager_session::{self, ManagerMechanisms, ManagerSessionHost};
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
    /// The workspace root repository spawned Manager sessions are seeded
    /// from, when the Manager evaluates in them.
    workspace: Option<tempfile::TempDir>,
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
        Self::start_with_llm(llm.clone(), llm).await
    }

    /// A server whose Manager is `manager`; `recorded` is the script it
    /// answers from, kept to read which decisions were asked for.
    async fn start_with_llm(
        manager: Arc<dyn ah_manager_agent::decision::ManagerLlm>,
        llm: Arc<ScriptedManagerLlm>,
    ) -> Self {
        Self::start_over(manager, llm, None, None).await
    }

    /// A server over `database` (a fresh in-memory one when `None`), whose
    /// clock starts at `now` (the wall clock's second when `None`): a second
    /// server over the first one's database and clock is the first one
    /// restarted.
    async fn start_over(
        manager: Arc<dyn ah_manager_agent::decision::ManagerLlm>,
        llm: Arc<ScriptedManagerLlm>,
        database: Option<Arc<ah_local_db::Database>>,
        now: Option<DateTime<Utc>>,
    ) -> Self {
        Self::start_configured(manager, llm, database, now, InboxClaims::default()).await
    }

    /// [`Self::start_over`], with the server's claims `claims`
    /// (`manager.claim-lifetime`).
    async fn start_configured(
        manager: Arc<dyn ah_manager_agent::decision::ManagerLlm>,
        llm: Arc<ScriptedManagerLlm>,
        database: Option<Arc<ah_local_db::Database>>,
        now: Option<DateTime<Utc>>,
        claims: InboxClaims,
    ) -> Self {
        let config = ServerConfig {
            inbox_claims: claims,
            ..ServerConfig::default()
        };
        Self::start_from(manager, llm, database, now, config).await
    }

    /// A server whose host configures the scheduler's `schedule`
    /// (`manager.acting-lifetime`, `manager.acting-bias`), over a Manager
    /// installed with the setup's defaults, as the fresh spawn installs it.
    async fn start_scheduled(schedule: ManagerScheduleSettings) -> Self {
        let decision = format!(r#"{{"action":"continue","message":"{CONTINUE}"}}"#);
        let llm =
            Arc::new(ScriptedManagerLlm::new().with(ManagerSituation::HeartbeatDecision, decision));
        let config = ServerConfig {
            manager_schedule: Some(Box::new(schedule)),
            ..ServerConfig::default()
        };
        Self::start_from(llm.clone(), llm, None, None, config).await
    }

    /// [`Self::start_over`] with the rest of the server's configuration
    /// from `config`.
    async fn start_from(
        manager: Arc<dyn ah_manager_agent::decision::ManagerLlm>,
        llm: Arc<ScriptedManagerLlm>,
        database: Option<Arc<ah_local_db::Database>>,
        now: Option<DateTime<Utc>>,
        config: ServerConfig,
    ) -> Self {
        let setup = ManagerEvaluationSetup::new(manager);
        let holds = setup.holds.clone();
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
            api_key: None,
            ..config
        };
        config.manager_evaluation.install(setup);
        let controller = Arc::new(TestTaskController::new());
        let harness = match database {
            Some(database) => {
                RestHarness::start_with_config_and_database(controller.clone(), config, database)
                    .await
            }
            None => RestHarness::start_with_config(controller.clone(), config).await,
        };
        let now = now
            .unwrap_or_else(|| DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now"));
        let clock = Arc::new(ManualWarmthClock::new(now));
        harness.cache_warmth.use_clock(clock.clone());
        Self {
            harness,
            controller,
            clock,
            holds,
            llm,
            now,
            workspace: None,
        }
    }

    /// A live session whose agent ended its turn and parked for the user
    /// at the fixture's now. Returns the session and its inbox item's id.
    async fn ended_turn(&self) -> (String, String) {
        let session_id = self.parked_turn().await;
        let item = self.item_of(&session_id).await;
        (session_id, item)
    }

    /// A live session whose agent ended its turn and parked for the user at
    /// the fixture's now, its inbox item left unread: [`Self::ended_turn`]
    /// for a turn that parks once the server's clock has passed the
    /// fixture's now by the acting point or more. The acting point is
    /// measured from the item's entry, which is the park's time, so such an
    /// item is due as it enters: the scheduler evaluates it as soon as the
    /// inbox change wakes it, and a delivered continuation releases the wait
    /// (`specs/Manager-Agent.md` § The evaluation scheduler, "When the
    /// Manager acts"). The item can then leave the inbox before any read of
    /// it, so there is no id to read, and reading one would race the
    /// delivery under test.
    ///
    /// The session consents ([`Self::consenting_session`]): a session with
    /// no `manager` block gets no automated Manager action (B34).
    async fn parked_turn(&self) -> String {
        let session_id = self.consenting_session().await;
        self.event(
            &session_id,
            SessionEvent::session_awaiting_input("claude-stop-hook", millis(self.now)),
        )
        .await;
        session_id
    }

    /// A live session held on a blocking confirmation (the agent waits on
    /// the question's RPC) since the fixture's now. Returns the session and
    /// its inbox item's id. The session consents to answered questions
    /// ([`Self::consenting_session`]), so the question is evaluated.
    async fn held_on_question(&self) -> (String, String) {
        let session_id = self.consenting_session().await;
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

    /// A new session, running, with no `manager` block: launched without
    /// `--auto-answer`, it consents to nothing.
    async fn running_session(&self) -> String {
        self.running_session_with(RestHarness::sample_task_request()).await
    }

    /// A new session, running, launched with `--auto-answer questions`:
    /// its ended turns are evaluated, and its questions answered (B34,
    /// `specs/Manager-Agent.md` § The evaluation scheduler, "Which
    /// boundary").
    async fn consenting_session(&self) -> String {
        self.running_session_with(consenting_request(&[
            ah_domain_types::AutoAnswerCategory::Questions,
        ]))
        .await
    }

    /// A new session of `request`, running.
    async fn running_session_with(
        &self,
        request: ah_rest_api_contract::CreateTaskRequest,
    ) -> String {
        let session_id = self
            .harness
            .session_store
            .create_session(&request)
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
                InjectedFrame::Resize(..)
                | InjectedFrame::ManagerQuestionAnswer(_)
                | InjectedFrame::GateDecision(_) => None,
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

/// A task request whose session's `--auto-answer` set is `categories`.
fn consenting_request(
    categories: &[ah_domain_types::AutoAnswerCategory],
) -> ah_rest_api_contract::CreateTaskRequest {
    let mut request = RestHarness::sample_task_request();
    request.manager = Some(ah_rest_api_contract::ManagerRequest {
        auto_answer: categories.to_vec(),
        ..ah_rest_api_contract::ManagerRequest::default()
    });
    request
}

/// B34 (operator decision, 2026-11-26, relayed by fm-mgr): consent is the
/// session's `--auto-answer` configuration, and a session not configured
/// with it gets no automated Manager action, not even `continue`. The
/// ended turn of a session with no `manager` block (a direct session
/// launched without `--auto-answer`) is never evaluated: the Manager is
/// never asked about it, nothing is claimed or delivered, and no retry
/// follows, over hours of simulated time past its acting point. Its twin,
/// a consenting session that parked at the same moment, is continued at
/// the acting point, so the scheduler ran and the item was due.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_direct_session_with_no_manager_block_gets_no_continue() {
    let mut log = TestLog::new("no-block-no-continue");
    let fixture = Fixture::start().await;
    let silent = fixture.running_session().await;
    fixture
        .event(
            &silent,
            SessionEvent::session_awaiting_input("claude-stop-hook", millis(fixture.now)),
        )
        .await;
    let silent_item = fixture.item_of(&silent).await;
    let (consenting, _) = fixture.ended_turn().await;
    log.record(format!(
        "silent {silent} ({silent_item}), consenting {consenting}"
    ));

    fixture.at(ChronoDuration::minutes(54));
    let delivered = fixture.delivered_within(&consenting, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "the consenting session is continued at the acting point: {delivered:?}"
    );
    // Past the retry of an evaluation that did not decide (a minute), and
    // past every later point of the elapsed schedule.
    for minutes in [55, 56, 58, 61, 90, 121, 181, 300] {
        fixture.at(ChronoDuration::minutes(minutes));
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let delivered = fixture.delivered_within(&silent, QUIET, &mut log).await;
    assert!(
        delivered.is_empty(),
        "nothing is delivered to a session with no manager block: {delivered:?}"
    );
    let asked = fixture.llm.recorded_prompts();
    log.record(format!("asked {} times", asked.len()));
    assert_eq!(
        asked.len(),
        1,
        "the Manager is asked about the consenting session only, never the silent one"
    );
    let (status, claim) = fixture.claim(&silent_item, "operator-probe").await;
    assert_eq!(
        status, 200,
        "no Manager holds the silent session's item: {claim}"
    );
    assert_eq!(
        fixture.item_of(&silent).await,
        silent_item,
        "the item stays for the operator"
    );
}

/// B34: the scheduler checks the session's `--auto-answer` categories
/// against the item's kind before it evaluates. A question is covered by
/// `questions` only (a permission gate by `permissions`), so a session that
/// consents to `permissions` and `feedback` is not evaluated on its
/// question: the Manager is never asked, nothing reaches the recorder, and
/// the question stays for the operator. Its twin under `questions` is
/// answered.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/Agent-Question-Automation.md#answering-a-permission-gate
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_whose_categories_do_not_cover_a_question_is_not_evaluated() {
    use ah_domain_types::AutoAnswerCategory;
    let mut log = TestLog::new("categories-do-not-cover");
    let fixture = Fixture::answering("JWT (Recommended)").await;
    let frames = fixture
        .native_question_frames(
            &[
                AutoAnswerCategory::Permissions,
                AutoAnswerCategory::Feedback,
            ],
            &[],
            &mut log,
        )
        .await;
    assert!(
        frames.is_empty(),
        "nothing reaches the question: {frames:?}"
    );
    assert!(
        fixture.llm.recorded_prompts().is_empty(),
        "the Manager is never asked about a question its session did not consent to"
    );

    let frames = fixture
        .native_question_frames(&[AutoAnswerCategory::Questions], &[], &mut log)
        .await;
    assert_eq!(
        frames,
        [InjectedFrame::ManagerQuestionAnswer(
            b"JWT (Recommended)".to_vec()
        )],
        "the twin under questions is answered"
    );
    for hours in [3, 5] {
        fixture.at(ChronoDuration::hours(hours));
        tokio::time::sleep(QUIET).await;
    }
    assert_eq!(
        fixture.llm.recorded_prompts().len(),
        1,
        "only the consenting session's question is evaluated"
    );
}

/// An ended turn of a session the server has no warmth estimate for is
/// continued at the acting point: `manager.acting-lifetime` (1 h) minus its
/// 6-minute fire margin, 54 minutes after it entered, and not a moment
/// before (operator decisions of 2026-11-10 and 2026-11-11).
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_continues_an_ended_turn_at_the_acting_point() {
    let mut log = TestLog::new("acting-point");
    let fixture = Fixture::start().await;
    let (session_id, _) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::minutes(54) - ChronoDuration::seconds(1));
    let early = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        early.is_empty(),
        "nothing before the acting point: {early:?}"
    );

    fixture.at(ChronoDuration::minutes(54));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "one continuation at the acting point: {delivered:?}"
    );
    assert!(
        delivered[0].contains(CONTINUE),
        "the Manager's message: {delivered:?}"
    );
    // A delivered evaluation is the item's last: nothing follows it, however
    // the scheduler is woken while the delivery releases the wait.
    tokio::time::sleep(QUIET).await;
    fixture.at(ChronoDuration::hours(4));
    let later = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert_eq!(later.len(), 1, "one delivery, not two: {later:?}");
}

/// The host's `manager.acting-lifetime` reaches the running scheduler
/// (`specs/Configuration.md` → `[manager]` Section): with a 10-minute
/// lifetime configured over a Manager installed with the 1-hour default, an
/// ended turn is continued at 9 minutes (the lifetime minus its one-minute
/// fire margin), not a moment before and not at the default's 54.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_the_configured_acting_lifetime_moves_the_acting_point() {
    let mut log = TestLog::new("configured-acting-lifetime");
    let fixture = Fixture::start_scheduled(ManagerScheduleSettings {
        acting_lifetime: Some(Duration::from_secs(10 * 60)),
        acting_bias: None,
    })
    .await;
    let (session_id, _) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::minutes(9) - ChronoDuration::seconds(1));
    let early = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        early.is_empty(),
        "nothing before the configured acting point: {early:?}"
    );

    fixture.at(ChronoDuration::minutes(9));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "one continuation at the configured acting point: {delivered:?}"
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

    fixture.at(ChronoDuration::minutes(30));
    fixture
        .event(
            &session_id,
            SessionEvent::session_resumed(SessionDeliverer::Human, millis(fixture.now) + 1_800_000),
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

    fixture.at(ChronoDuration::minutes(30));
    let hold = fixture.holds.hold(&item);
    // Let the scheduler see the hold at 30 min before the clock moves on,
    // and the release at 60 min before it moves again.
    tokio::time::sleep(QUIET).await;
    fixture.at(ChronoDuration::minutes(60));
    tokio::time::sleep(QUIET).await;
    drop(hold);
    tokio::time::sleep(QUIET).await;

    // The acting point (54 min) moves on by the held half hour.
    fixture.at(ChronoDuration::minutes(84) - ChronoDuration::seconds(1));
    let early = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        early.is_empty(),
        "the held half hour does not count: {early:?}"
    );

    fixture.at(ChronoDuration::minutes(84));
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

/// The Manager's continuing script: every item it is asked about, the ended
/// turns and the questions alike, it continues.
fn continuing() -> Arc<ScriptedManagerLlm> {
    let decision = format!(r#"{{"action":"continue","message":"{CONTINUE}"}}"#);
    Arc::new(
        ScriptedManagerLlm::new()
            .with(ManagerSituation::HeartbeatDecision, decision.clone())
            .with(ManagerSituation::AnswerImplementerQuestion, decision),
    )
}

/// Wait until `llm` was asked `count` times, or [`DUE`] passed.
async fn asked_within(llm: &ScriptedManagerLlm, count: usize) -> usize {
    let until = tokio::time::Instant::now() + DUE;
    while llm.recorded_prompts().len() < count && tokio::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    llm.recorded_prompts().len()
}

/// The scheduler's evaluations outlive the server (`specs/Manager-Agent.md`
/// § The evaluation scheduler, "Across a restart"): a question the Manager
/// was asked at its acting point, and deferred, is not asked again at that
/// point by the server restarted over the same database, which resumes the
/// item from its record. Its twins: the first server does ask, so the item
/// is live and due when the second one starts; and the second server does
/// evaluate an ended turn it has no record of, due at the same moment.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_resumes_its_evaluations_after_a_restart() {
    let mut log = TestLog::new("restart-resumes");
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", dir.path().join("state.sqlite").display());
    let database = Arc::new(
        ah_local_db::Database::open(&url, &ah_local_db::PoolConfig::default())
            .await
            .expect("open db"),
    );

    let llm = continuing();
    let first = Fixture::start_over(llm.clone(), llm, Some(database.clone()), None).await;
    let (session_id, item) = first.held_on_question().await;
    let now = first.now;
    first.at(ChronoDuration::minutes(54));
    let asked = asked_within(&first.llm, 1).await;
    log.record(format!("first server asked {asked} time(s) about {item}"));
    assert_eq!(
        asked, 1,
        "the first server evaluates the question at its acting point"
    );
    // The evaluation ends (and is recorded) after the Manager answers.
    tokio::time::sleep(QUIET).await;
    first.harness.shutdown();

    let llm = continuing();
    let second = Fixture::start_over(llm.clone(), llm, Some(database), Some(now)).await;
    assert_eq!(
        second.item_of(&session_id).await,
        item,
        "the same wait is in the restarted server's inbox"
    );
    // An ended turn parked at the same moment, which the second server has
    // no record of: its acting point is due too, so the second server is
    // asked about it, and only about it. (It also wakes the scheduler, which
    // first planned before the fixture's clock was installed.)
    let (fresh, _) = second.ended_turn().await;
    second.at(ChronoDuration::minutes(55));
    let asked = asked_within(&second.llm, 1).await;
    tokio::time::sleep(QUIET).await;
    let situations: Vec<ManagerSituation> = second
        .llm
        .recorded_prompts()
        .into_iter()
        .map(|(situation, _)| situation)
        .collect();
    log.record(format!("second server asked {asked}: {situations:?}"));
    assert_eq!(
        situations,
        [ManagerSituation::HeartbeatDecision],
        "the fresh ended turn ({fresh}) is evaluated, and the question evaluated \
         before the restart is not evaluated again after it"
    );
}

/// A task's Manager settings outlive the server: the scheduler reads the
/// `--auto-answer` set and the timing mode from the stored session, so they
/// must survive a status update and a reopened store over the same database.
#[tokio::test]
async fn test_manager_request_survives_an_update_and_a_restart() {
    use ah_domain_types::{AutoAnswerCategory, AutoAnswerTiming};
    use ah_rest_api_contract::ManagerRequest;
    use ah_rest_server::models::DatabaseSessionStore;

    let mut log = TestLog::new("manager-request-round-trip");
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", dir.path().join("state.sqlite").display());
    let open = || async {
        Arc::new(
            ah_local_db::Database::open(&url, &ah_local_db::PoolConfig::default())
                .await
                .expect("open db"),
        )
    };
    let manager = ManagerRequest {
        auto_answer: vec![AutoAnswerCategory::Questions],
        question_automation: None,
        auto_answer_timing: Some(AutoAnswerTiming::CacheDeadline),
    };
    let mut request = RestHarness::sample_task_request();
    request.manager = Some(manager.clone());

    let session_id = {
        let store = DatabaseSessionStore::new(open().await);
        let session_id = store
            .create_session(&request)
            .await
            .expect("create session")
            .into_iter()
            .next()
            .expect("one session");
        let mut stored = store.get_session(&session_id).await.expect("read").expect("stored");
        stored.session.status = SessionStatus::Running;
        store.update_session(&session_id, &stored).await.expect("update");
        session_id
    };
    let reopened = DatabaseSessionStore::new(open().await);
    let stored = reopened.get_session(&session_id).await.expect("read").expect("stored");
    log.record(format!(
        "stored manager request: {:?}",
        stored.manager_request
    ));
    assert_eq!(stored.manager_request, Some(manager));
}

/// An interactive session carries the Manager's consent as a task does
/// (`specs/Manager-Agent.md` FM-AREQ8, the operator's decision of
/// 2026-11-24): `POST /api/v1/sessions` takes the task's `manager` block and
/// stores it where the scheduler reads it, across a restart too.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#fm-areq8-drafted-and-automatic-answers-on-a-timeline
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_created_session_keeps_its_manager_consent_across_a_restart() {
    use ah_domain_types::{AutoAnswerCategory, AutoAnswerTiming};
    use ah_rest_api_contract::ManagerRequest;
    use ah_rest_server::models::DatabaseSessionStore;

    let mut log = TestLog::new("created-session-consent");
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", dir.path().join("state.sqlite").display());
    let open = || async {
        Arc::new(
            ah_local_db::Database::open(&url, &ah_local_db::PoolConfig::default())
                .await
                .expect("open db"),
        )
    };
    let llm = continuing();
    let fixture = Fixture::start_over(llm.clone(), llm, Some(open().await), None).await;
    let response = reqwest::Client::new()
        .post(format!("{}/api/v1/sessions", fixture.harness.rest_url))
        .json(&serde_json::json!({
            "prompt": "fix the parser",
            "manager": {
                "autoAnswer": ["questions", "permissions"],
                "autoAnswerTiming": "cache-deadline",
            },
        }))
        .send()
        .await
        .expect("POST /api/v1/sessions");
    let status = response.status();
    let body: serde_json::Value = response.json().await.expect("a JSON answer");
    log.record(format!("POST /api/v1/sessions: {status} {body}"));
    assert!(
        status.is_success(),
        "the session is created: {status} {body}"
    );
    let session_id = body["session_id"].as_str().expect("a session id").to_owned();

    let expected = ManagerRequest {
        auto_answer: vec![
            AutoAnswerCategory::Questions,
            AutoAnswerCategory::Permissions,
        ],
        question_automation: None,
        auto_answer_timing: Some(AutoAnswerTiming::CacheDeadline),
    };
    let live = fixture
        .harness
        .session_store
        .get_session(&session_id)
        .await
        .expect("read")
        .expect("stored");
    assert_eq!(
        live.manager_request,
        Some(expected.clone()),
        "the live server holds it"
    );
    fixture.harness.shutdown();

    let reopened = DatabaseSessionStore::new(open().await);
    let stored = reopened.get_session(&session_id).await.expect("read").expect("stored");
    log.record(format!("after the restart: {:?}", stored.manager_request));
    assert_eq!(
        stored.manager_request,
        Some(expected),
        "a restarted server reads it back"
    );
}

/// A Claude API request the proxy captured for the session at `at`: it wrote
/// a 150,000-token prefix with the API's 5-minute cache, so the server's
/// estimate is exact, warm, and its stake is well above the boost threshold.
fn captured_request(at: DateTime<Utc>) -> SessionEvent {
    use ah_rest_api_contract::{
        SessionLlmRequestCapture, SessionLlmRequestEvent, TokenUsage, TokenUsageSource,
    };
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-sonnet-4-5".to_vec(),
        message_count: 3,
        response_summary: b"done".to_vec(),
        has_tool_calls: false,
        usage: Some(Arc::new(TokenUsage {
            source: TokenUsageSource::ProxyResponse,
            input_tokens: Some(20),
            output_tokens: Some(400),
            cache_read_input_tokens: Some(0),
            cache_creation_input_tokens: Some(150_000),
            ..TokenUsage::default()
        })),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: millis(at),
        capture: Some(Arc::new(SessionLlmRequestCapture {
            session_id: None,
            task_id: None,
            provider_host: Some(b"api.anthropic.com".to_vec()),
            cache_observation: None,
            exchange_id: None,
        })),
    })
}

/// Under `cache-deadline` the ended turn of a session with a warm 5-minute
/// cache is continued at the deadline minus the fire margin (60 s, the floor
/// of the margin, with no decision history), 4 minutes after the request,
/// and not a moment before: long before the elapsed schedule would.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_continues_before_a_warm_cache_expires() {
    use ah_domain_types::{AgentSoftware, AutoAnswerTiming};
    let mut log = TestLog::new("cache-deadline");
    let fixture = Fixture::start().await;
    let mut request = RestHarness::sample_task_request();
    request.agents[0].agent.software = AgentSoftware::Opencode;
    request.agents[0].model = "claude-sonnet-4-5".to_string();
    // A session with no `--auto-answer` set gets no `continue` (B34): this
    // one consents to answered questions, and its ended turn is continued.
    request.manager = Some(ah_rest_api_contract::ManagerRequest {
        auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
        question_automation: None,
        auto_answer_timing: Some(AutoAnswerTiming::CacheDeadline),
    });
    let session_id = fixture.running_session_with(request).await;
    fixture.event(&session_id, captured_request(fixture.now)).await;
    fixture
        .event(
            &session_id,
            SessionEvent::session_awaiting_input("claude-stop-hook", millis(fixture.now)),
        )
        .await;
    let _ = fixture.item_of(&session_id).await;

    fixture.at(ChronoDuration::minutes(4) - ChronoDuration::seconds(1));
    let early = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(early.is_empty(), "nothing before the fire time: {early:?}");

    fixture.at(ChronoDuration::minutes(4));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "continued before the cache expires: {delivered:?}"
    );
    assert!(
        delivered[0].contains(CONTINUE),
        "the Manager's message: {delivered:?}"
    );
}

/// The permitted twin of the held-question test: with `questions` in the
/// task's `--auto-answer` set, the Manager's answer to a question the session
/// is held on is delivered as the answer, and its feedback request is
/// answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_answers_a_permitted_question_at_the_acting_bias() {
    use ah_domain_types::AutoAnswerCategory;
    let mut log = TestLog::new("permitted-answer");
    let fixture = Fixture::answering("Yes, delete it.").await;
    let (_, feedback) = fixture.parked_on_feedback(&[AutoAnswerCategory::Questions], &[]).await;

    fixture.at(ChronoDuration::hours(2));
    assert_eq!(
        fixture.feedback_status_within(feedback, DUE, &mut log).await,
        Some(ah_local_db::FeedbackStatus::Answered),
        "the Manager answered it"
    );
}

/// q7 (approved 2026-12-10): an async feedback request, one the session
/// sent and kept working past, is answered by the Manager when the task's
/// `--auto-answer` set holds `feedback`, at the acting bias as a question is.
///
/// Fails if the scheduler still treats async feedback as a person's
/// decision (it never answers), or answers it some other way than through
/// the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_answers_async_feedback_under_feedback() {
    use ah_domain_types::AutoAnswerCategory;
    let mut log = TestLog::new("async-feedback-answered");
    let fixture = Fixture::answering("Use the v2 schema.").await;
    let (_, feedback) = fixture.asks_async_feedback(&[AutoAnswerCategory::Feedback]).await;

    fixture.at(ChronoDuration::hours(2));
    assert_eq!(
        fixture.feedback_status_within(feedback, DUE, &mut log).await,
        Some(ah_local_db::FeedbackStatus::Answered),
        "the Manager answered the async request"
    );
}

/// The negative twin: `questions` alone does not cover an async feedback
/// request (q7), so the scheduler leaves it to the operator.
///
/// Fails if `questions` lets the Manager answer a request the session is not
/// held on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_feedback_is_not_answered_under_questions_alone() {
    use ah_domain_types::AutoAnswerCategory;
    let mut log = TestLog::new("async-feedback-questions-only");
    let fixture = Fixture::answering("Use the v2 schema.").await;
    let (_, feedback) = fixture.asks_async_feedback(&[AutoAnswerCategory::Questions]).await;

    fixture.at(ChronoDuration::hours(2));
    assert_eq!(
        fixture.feedback_status_within(feedback, QUIET, &mut log).await,
        Some(ah_local_db::FeedbackStatus::Pending),
        "questions alone does not answer an async request"
    );
}

/// A local server's user configuration and preferences in a fresh
/// directory (`AH_HOME`, `AH_USER_PREFERENCES_PATH`), holding `config_toml`
/// when given: the default auto-answer set the server reads for a request
/// with no session (q7), without the developer's own files. Each test runs in
/// its own process (nextest), so the variables reach no other test.
fn isolated_user_config(config_toml: Option<&str>) -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("a temporary AH_HOME");
    if let Some(text) = config_toml {
        std::fs::write(home.path().join("config.toml"), text).expect("write config.toml");
    }
    std::env::set_var("AH_HOME", home.path());
    std::env::set_var(
        "AH_USER_PREFERENCES_PATH",
        home.path().join("preferences.json"),
    );
    home
}

/// q7 and q9 (approved 2026-12-10 and 2026-12-14): a feedback request that
/// names no session is answered by the Manager under its task creator's
/// default auto-answer set. Unset, that set holds `feedback`, so the
/// scheduler answers the request through it, its turn charged to the user's
/// own budget.
///
/// Fails if the scheduler still drops an item of no session (the request
/// stays pending), or refuses it for having no session to read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_answers_a_sessionless_request_under_the_default_set() {
    let _home = isolated_user_config(None);
    let mut log = TestLog::new("sessionless-answered");
    let fixture = Fixture::answering("Yes, ship it.").await;
    let feedback = fixture.asks_sessionless_feedback(None).await;

    fixture.at(ChronoDuration::hours(2));
    assert_eq!(
        fixture.feedback_status_within(feedback, DUE, &mut log).await,
        Some(ah_local_db::FeedbackStatus::Answered),
        "the Manager answered the request with no session"
    );
}

/// The negative twin: once the user narrows the default set to `questions`,
/// a request with no session is no Manager's (q7), and the scheduler leaves
/// it to the operator.
///
/// Fails if the scheduler ignores the default set.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sessionless_request_is_left_alone_under_a_narrowed_default_set() {
    let _home = isolated_user_config(Some("[manager]\ndefault-auto-answer = [\"questions\"]\n"));
    let mut log = TestLog::new("sessionless-narrowed");
    let fixture = Fixture::answering("Yes, ship it.").await;
    let feedback = fixture.asks_sessionless_feedback(None).await;

    fixture.at(ChronoDuration::hours(2));
    assert_eq!(
        fixture.feedback_status_within(feedback, QUIET, &mut log).await,
        Some(ah_local_db::FeedbackStatus::Pending),
        "a narrowed default set leaves the request to the operator"
    );
}

/// q9: a turn on a request with no session is admitted into its user's own
/// budget. With the day's spend already past the $5.00 default, the turn is
/// deferred `budget_exhausted`, and the request stays the operator's.
///
/// Fails if the scheduler admits such a turn without the Manager's own budget
/// (it answers the request).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sessionless_request_waits_when_its_users_own_budget_is_spent() {
    let _home = isolated_user_config(None);
    let mut log = TestLog::new("sessionless-over-budget");
    let fixture = Fixture::answering("Yes, ship it.").await;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let day = fixture
        .now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("midnight")
        .and_utc()
        .timestamp_millis();
    let today = chrono::Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("midnight")
        .and_utc()
        .timestamp_millis();
    // The admission reads the window of the wall clock's day; the fixture's
    // clock is the scheduler's. Seed both, in case they differ.
    for window_start in [day, today] {
        sqlx::query(&format!(
            "INSERT INTO spend_window_rollups \
             (org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms, \
              spent_microdollars, spent_tokens) \
             VALUES ('{org}', 'manager-own', 'deployment-owner', 'daily', '', {window_start}, \
                     5000001, 0) \
             ON CONFLICT DO NOTHING"
        ))
        .execute(fixture.harness.db.pool())
        .await
        .expect("seed the user's spend past the day's cap");
    }
    let feedback = fixture.asks_sessionless_feedback(None).await;

    fixture.at(ChronoDuration::hours(2));
    assert_eq!(
        fixture.feedback_status_within(feedback, QUIET, &mut log).await,
        Some(ah_local_db::FeedbackStatus::Pending),
        "a turn past the user's own budget is not taken"
    );
}

/// A permission gate's options, as the REST ACP client reports a
/// `session/request_permission`.
fn gate_options() -> Vec<ah_rest_api_contract::SessionAgentQuestionOption> {
    use ah_rest_api_contract::PermissionOptionKind;
    [
        ("allow", "Allow", PermissionOptionKind::AllowOnce),
        ("reject", "Reject", PermissionOptionKind::RejectOnce),
    ]
    .into_iter()
    .map(
        |(id, label, kind)| ah_rest_api_contract::SessionAgentQuestionOption {
            id: Some(id.into()),
            label: label.into(),
            recommended: Some(kind.allows()),
            permission: Some(kind),
            ..Default::default()
        },
    )
    .collect()
}

/// `questions` alone never answers a permission gate (operator decision,
/// 2026-11-11): the gate is not one the session consented to, so the
/// scheduler does not evaluate it at all (B34, operator decision
/// 2026-11-26: consent is checked before the Manager is asked). The
/// Manager is never asked, the gate's request stays pending and nothing
/// reaches the session.
///
/// @tag inbox-prioritization
/// @spec specs/Agent-Question-Automation.md#answering-a-permission-gate
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_never_answers_a_permission_gate_under_questions_alone() {
    use ah_domain_types::AutoAnswerCategory;
    let mut log = TestLog::new("gate-under-questions");
    let fixture = Fixture::answering("Yes, delete it.").await;
    let (session_id, feedback) = fixture
        .parked_on_feedback(&[AutoAnswerCategory::Questions], &gate_options())
        .await;

    fixture.at(ChronoDuration::hours(2));
    assert_eq!(
        fixture.feedback_status_within(feedback, QUIET, &mut log).await,
        Some(ah_local_db::FeedbackStatus::Pending),
        "questions alone must not answer a permission gate"
    );
    assert!(
        fixture.llm.recorded_prompts().is_empty(),
        "the gate is not evaluated: the Manager is never asked"
    );
    let delivered = fixture.delivered_within(&session_id, Duration::ZERO, &mut log).await;
    assert!(
        delivered.is_empty(),
        "nothing reaches the gate: {delivered:?}"
    );
}

/// The permitted twin: with `permissions` in the set, the Manager's answer
/// to the permission gate is delivered and its request answered.
///
/// @tag inbox-prioritization
/// @spec specs/Agent-Question-Automation.md#answering-a-permission-gate
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_answers_a_permission_gate_under_permissions() {
    use ah_domain_types::AutoAnswerCategory;
    let mut log = TestLog::new("gate-under-permissions");
    let fixture = Fixture::answering("Yes, delete it.").await;
    let (_, feedback) = fixture
        .parked_on_feedback(&[AutoAnswerCategory::Permissions], &gate_options())
        .await;

    fixture.at(ChronoDuration::hours(2));
    assert_eq!(
        fixture.feedback_status_within(feedback, DUE, &mut log).await,
        Some(ah_local_db::FeedbackStatus::Answered),
        "permissions answers the gate"
    );
}

/// A native TUI session's recorder parks its agent's question under the
/// agent's own id for it (a tool-use id), not a feedback request's. Under
/// `questions`, the Manager's answer goes to that recorder's question pipe
/// (`DeliverManagerQuestionAnswer`), and nothing is typed into the terminal,
/// where it would be taken as the question's reply.
///
/// @tag inbox-prioritization
/// @spec specs/Agent-Question-Automation.md#delivering-to-a-held-question
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_answers_a_native_tui_question_through_its_recorder() {
    use ah_domain_types::AutoAnswerCategory;
    let mut log = TestLog::new("native-tui-question");
    let fixture = Fixture::answering("JWT (Recommended)").await;
    let frames = fixture
        .native_question_frames(&[AutoAnswerCategory::Questions], &[], &mut log)
        .await;
    assert_eq!(
        frames,
        [InjectedFrame::ManagerQuestionAnswer(
            b"JWT (Recommended)".to_vec()
        )],
        "the answer reaches the recorder's question pipe, and only there"
    );
}

/// A tool-approval dialog a native TUI recorder parked is a permission gate
/// (its options carry permission kinds), so `questions` alone does not let
/// the Manager answer it: nothing reaches the recorder.
///
/// @tag inbox-prioritization
/// @spec specs/Agent-Question-Automation.md#answering-a-permission-gate
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_never_answers_a_native_tui_gate_under_questions_alone() {
    use ah_domain_types::AutoAnswerCategory;
    let mut log = TestLog::new("native-tui-gate-under-questions");
    let fixture = Fixture::answering("Yes, run it.").await;
    let frames = fixture
        .native_question_frames(
            &[AutoAnswerCategory::Questions],
            &native_gate_options(),
            &mut log,
        )
        .await;
    assert!(frames.is_empty(), "nothing reaches the gate: {frames:?}");
}

/// Under `permissions`, the Manager's approval of a native TUI gate is mapped
/// onto the option it chooses, as an ACP gate's answer is: "Yes, run it."
/// approves it once, so the recorder drives the allow-once option's label,
/// never the allow-always one.
///
/// @tag inbox-prioritization
/// @spec specs/Agent-Question-Automation.md#answering-a-permission-gate
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_answers_a_native_tui_gate_under_permissions_with_its_allow_once_option() {
    use ah_domain_types::AutoAnswerCategory;
    let mut log = TestLog::new("native-tui-gate-under-permissions");
    let fixture = Fixture::answering("Yes, run it.").await;
    let frames = fixture
        .native_question_frames(
            &[AutoAnswerCategory::Permissions],
            &native_gate_options(),
            &mut log,
        )
        .await;
    assert_eq!(
        frames,
        [InjectedFrame::ManagerQuestionAnswer(b"Allow once".to_vec())],
        "the approval selects the allow-once option"
    );
}

/// BRM6 (operator decision 2026-11-24, `specs/Manager-Agent.md` FM-AREQ8): a
/// session launched with `ah <agent> --auto-answer questions` carries its
/// consent on its row, where the launcher writes it (`manager_request` in
/// the row's runtime configuration), not on a create request. The Manager
/// answers that session's native-TUI question through its recorder, and
/// answers nothing for a session launched without consent, though the
/// server cached both before the row was written.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#fm-areq8-drafted-and-automatic-answers-on-a-timeline
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_answers_only_the_session_whose_launch_consented() {
    use ah_local_db::models::SessionStore as DbSessionStore;
    let mut log = TestLog::new("launch-consent");
    let database = Arc::new(ah_local_db::Database::open_in_memory().await.expect("open db"));
    let llm = Arc::new(ScriptedManagerLlm::new().with(
        ManagerSituation::AnswerImplementerQuestion,
        r#"{"action":"answer_blocking_question","answer":"JWT (Recommended)"}"#.to_string(),
    ));
    let fixture = Fixture::start_over(llm.clone(), llm, Some(database.clone()), None).await;
    let consenting = fixture.running_session().await;
    let silent = fixture.running_session().await;

    // What `ah claude --auto-answer questions` writes on its session's row
    // (crates/ah-cli/src/run_sessions.rs, `run_runtime_config`).
    let tenant = ah_local_db::TenantContext::default();
    let rows = DbSessionStore::new(database.pool(), &tenant);
    let mut record = rows.get(&consenting).await.expect("read row").expect("a row");
    let mut config: serde_json::Value =
        serde_json::from_str(record.runtime_config.as_deref().unwrap_or("{}")).expect("JSON");
    config["manager_request"] = serde_json::json!({ "autoAnswer": ["questions"] });
    record.runtime_config = Some(config.to_string());
    rows.update(&record).await.expect("write row");
    log.record(format!("consenting {consenting}, silent {silent}"));

    let frames = fixture.native_question_frames_of(&consenting, &[], &mut log).await;
    assert_eq!(
        frames,
        [InjectedFrame::ManagerQuestionAnswer(
            b"JWT (Recommended)".to_vec()
        )],
        "the consenting session's question is answered through its recorder"
    );
    let frames = fixture.native_question_frames_of(&silent, &[], &mut log).await;
    assert!(
        frames.is_empty(),
        "nothing reaches a session that did not consent: {frames:?}"
    );
}

/// The options of a native tool-approval dialog as the recorder parks it:
/// labels and permission kinds, no ids.
fn native_gate_options() -> Vec<ah_rest_api_contract::SessionAgentQuestionOption> {
    use ah_rest_api_contract::PermissionOptionKind;
    [
        ("Allow once", PermissionOptionKind::AllowOnce),
        ("Allow always", PermissionOptionKind::AllowAlways),
        ("Reject", PermissionOptionKind::RejectOnce),
    ]
    .into_iter()
    .map(
        |(label, kind)| ah_rest_api_contract::SessionAgentQuestionOption {
            label: label.into(),
            permission: Some(kind),
            ..Default::default()
        },
    )
    .collect()
}

impl Fixture {
    /// A running session whose `--auto-answer` set is `categories`, held
    /// since the fixture's now on a question a native TUI recorder parked
    /// under a tool-use id, offering `options`. The clock is moved past its
    /// acting point; returns what reached the session's controller within
    /// [`DUE`], or as soon as something did.
    async fn native_question_frames(
        &self,
        categories: &[ah_domain_types::AutoAnswerCategory],
        options: &[ah_rest_api_contract::SessionAgentQuestionOption],
        log: &mut TestLog,
    ) -> Vec<InjectedFrame> {
        use ah_rest_api_contract::ManagerRequest;
        let mut request = RestHarness::sample_task_request();
        request.manager = Some(ManagerRequest {
            auto_answer: categories.to_vec(),
            ..ManagerRequest::default()
        });
        let session_id = self.running_session_with(request).await;
        self.native_question_frames_of(&session_id, options, log).await
    }

    /// [`Self::native_question_frames`] for the running session
    /// `session_id`, whatever its consent.
    async fn native_question_frames_of(
        &self,
        session_id: &str,
        options: &[ah_rest_api_contract::SessionAgentQuestionOption],
        log: &mut TestLog,
    ) -> Vec<InjectedFrame> {
        let session_id = session_id.to_string();
        let at = millis(self.now);
        let tool_use = "toolu_01NativeQuestion";
        let kind = if options.is_empty() {
            SessionAgentQuestionKind::SingleChoice
        } else {
            SessionAgentQuestionKind::Confirmation
        };
        self.event(
            &session_id,
            SessionEvent::agent_question(
                tool_use,
                kind,
                "Which authentication method should I implement?",
                options,
                at,
            ),
        )
        .await;
        self.event(
            &session_id,
            SessionEvent::session_awaiting_input(tool_use, at),
        )
        .await;

        self.at(ChronoDuration::hours(2));
        let until = tokio::time::Instant::now() + DUE;
        let frames = loop {
            let frames = self.controller.injected_frames(&session_id).await;
            if !frames.is_empty() || tokio::time::Instant::now() >= until {
                break frames;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        log.record(format!("frames to {session_id}: {frames:?}"));
        frames
    }
}

impl Fixture {
    /// A server whose Manager answers every question with `answer`.
    async fn answering(answer: &str) -> Self {
        Self::start_with(ScriptedManagerLlm::new().with(
            ManagerSituation::AnswerImplementerQuestion,
            format!(r#"{{"action":"answer_blocking_question","answer":"{answer}"}}"#),
        ))
        .await
    }

    /// A running session of a task whose `--auto-answer` set is
    /// `categories`, held since the fixture's now on a question opened by a
    /// feedback request and offering `options`. Returns the session and the
    /// feedback request's id.
    async fn parked_on_feedback(
        &self,
        categories: &[ah_domain_types::AutoAnswerCategory],
        options: &[ah_rest_api_contract::SessionAgentQuestionOption],
    ) -> (String, i64) {
        use ah_local_db::{
            CreateFeedbackRequestParams, CreateTaskParams, FeedbackRequestStore, FeedbackType,
            TaskId, TaskStore, TenantContext,
        };
        let mut request = RestHarness::sample_task_request();
        request.manager = Some(ah_rest_api_contract::ManagerRequest {
            auto_answer: categories.to_vec(),
            question_automation: None,
            auto_answer_timing: None,
        });
        let session_id = self.running_session_with(request).await;
        let tenant = TenantContext::default();
        TaskStore::new(self.harness.db.pool(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(session_id.clone())),
                prompt: "do the work".into(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("create task row");
        let feedback = FeedbackRequestStore::new(self.harness.db.pool(), &tenant)
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: session_id.clone(),
                feedback_type: FeedbackType::Question,
                question: "Delete the build cache?".into(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(session_id.clone()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .expect("create feedback request")
            .id
            .0;
        let at = millis(self.now);
        self.event(
            &session_id,
            SessionEvent::agent_question(
                feedback.to_string(),
                SessionAgentQuestionKind::Confirmation,
                "Delete the build cache?",
                options,
                at,
            ),
        )
        .await;
        self.event(
            &session_id,
            SessionEvent::session_awaiting_input(feedback.to_string(), at),
        )
        .await;
        let _ = self.item_of(&session_id).await;
        (session_id, feedback)
    }

    /// A running session of a task whose `--auto-answer` set is
    /// `categories`, which sent a feedback request and kept working: an async
    /// request, not one it is held on, so it is the inbox's `async_feedback`
    /// item. Returns the session and the feedback request's id.
    async fn asks_async_feedback(
        &self,
        categories: &[ah_domain_types::AutoAnswerCategory],
    ) -> (String, i64) {
        use ah_local_db::{
            CreateFeedbackRequestParams, CreateTaskParams, FeedbackRequestStore, FeedbackType,
            TaskId, TaskStore, TenantContext,
        };
        let mut request = RestHarness::sample_task_request();
        request.manager = Some(ah_rest_api_contract::ManagerRequest {
            auto_answer: categories.to_vec(),
            question_automation: None,
            auto_answer_timing: None,
        });
        let session_id = self.running_session_with(request).await;
        let tenant = TenantContext::default();
        TaskStore::new(self.harness.db.pool(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(session_id.clone())),
                prompt: "do the work".into(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("create task row");
        let feedback = FeedbackRequestStore::new(self.harness.db.pool(), &tenant)
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: session_id.clone(),
                feedback_type: FeedbackType::Question,
                question: "Which schema should the export use?".into(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some(session_id.clone()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .expect("create feedback request")
            .id
            .0;
        // Written straight to the store, as the server's own wait operation
        // writes one; the create route would also wake the inbox's readers,
        // the scheduler among them, so this does too.
        self.harness.inbox.change_signal().notify_waiters();
        (session_id, feedback)
    }

    /// A task with no session, created by `creator` (`None`: no creator
    /// recorded), with one pending feedback request that names no session: a
    /// human-response wait's, the inbox's `feedback:<requestId>` item.
    /// Returns the feedback request's id.
    async fn asks_sessionless_feedback(&self, creator: Option<&str>) -> i64 {
        use ah_local_db::{
            CreateFeedbackRequestParams, CreateTaskParams, FeedbackRequestStore, FeedbackType,
            TaskId, TaskStore, TenantContext,
        };
        let tenant = TenantContext::default();
        let task_id = format!("task-wait-{}", uuid::Uuid::new_v4().simple());
        TaskStore::new(self.harness.db.pool(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "wait for the operator".into(),
                workspace_path: None,
                created_by_user_id: creator.map(str::to_string),
            })
            .await
            .expect("create the task");
        let feedback = FeedbackRequestStore::new(self.harness.db.pool(), &tenant)
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id,
                feedback_type: FeedbackType::Question,
                question: "Ship the release to production?".into(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .expect("create the feedback request")
            .id
            .0;
        self.harness.inbox.change_signal().notify_waiters();
        feedback
    }

    /// The status of feedback request `feedback` once it is answered, or as
    /// it reads when `within` has passed.
    async fn feedback_status_within(
        &self,
        feedback: i64,
        within: Duration,
        log: &mut TestLog,
    ) -> Option<ah_local_db::FeedbackStatus> {
        use ah_local_db::{FeedbackRequestId, FeedbackRequestStore, FeedbackStatus, TenantContext};
        let tenant = TenantContext::default();
        let store = FeedbackRequestStore::new(self.harness.db.pool(), &tenant);
        let until = tokio::time::Instant::now() + within;
        loop {
            let status = store
                .get(FeedbackRequestId(feedback))
                .await
                .expect("read feedback")
                .map(|record| record.status);
            if status == Some(FeedbackStatus::Answered) || tokio::time::Instant::now() >= until {
                log.record(format!("feedback {feedback} status: {status:?}"));
                return status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl Fixture {
    /// `POST /api/v1/inbox/items/{item}/claim` as `claimant`: the status and
    /// the claim the server answers with.
    async fn claim(&self, item: &str, claimant: &str) -> (u16, serde_json::Value) {
        let response = reqwest::Client::new()
            .post(format!(
                "{}/api/v1/inbox/items/{item}/claim",
                self.harness.rest_url
            ))
            .json(&serde_json::json!({ "claimant": claimant }))
            .send()
            .await
            .expect("POST claim");
        let status = response.status().as_u16();
        let body = response.json().await.unwrap_or(serde_json::Value::Null);
        (status, body)
    }

    /// `DELETE /api/v1/inbox/items/{item}/claim` as `claimant`: the status.
    async fn release(&self, item: &str, claimant: &str) -> u16 {
        reqwest::Client::new()
            .delete(format!(
                "{}/api/v1/inbox/items/{item}/claim",
                self.harness.rest_url
            ))
            .query(&[("claimant", claimant)])
            .send()
            .await
            .expect("DELETE claim")
            .status()
            .as_u16()
    }
}

/// A claim refuses a second Manager until its claimant releases it
/// (`specs/REST-Service/API.md` § Claim an inbox item): `200` with the claim
/// and its 10-minute lapse, a renewal by the same claimant, `409` with the
/// holder for another, `404` for an item that is not waiting, and `204` on
/// release, after which the other Manager may claim it.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#claim-an-inbox-item
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_inbox_claim_refuses_a_second_manager_until_released() {
    let mut log = TestLog::new("claim");
    let fixture = Fixture::start().await;
    let (_, item) = fixture.ended_turn().await;

    let (status, claim) = fixture.claim(&item, "campaign-manager").await;
    log.record(format!("claim: {status} {claim}"));
    assert_eq!(status, 200, "the first claim: {claim}");
    assert_eq!(claim["claimant"], "campaign-manager");
    let expires: DateTime<Utc> =
        serde_json::from_value(claim["expiresAt"].clone()).expect("expiresAt");
    assert_eq!(
        expires,
        fixture.now + ChronoDuration::minutes(10),
        "lapses in 10 min"
    );

    let (status, renewed) = fixture.claim(&item, "campaign-manager").await;
    assert_eq!(status, 200, "the same claimant renews: {renewed}");

    let (status, held) = fixture.claim(&item, "another-manager").await;
    log.record(format!("second claimant: {status} {held}"));
    assert_eq!(status, 409, "another Manager is refused: {held}");
    assert_eq!(
        held["claimant"], "campaign-manager",
        "with the holder named"
    );

    let (status, _) = fixture.claim("no-such-item", "another-manager").await;
    assert_eq!(status, 404, "an item that is not waiting cannot be claimed");

    assert_eq!(fixture.release(&item, "another-manager").await, 204);
    let (status, _) = fixture.claim(&item, "another-manager").await;
    assert_eq!(status, 409, "a release by a non-holder changes nothing");

    assert_eq!(fixture.release(&item, "campaign-manager").await, 204);
    let (status, claim) = fixture.claim(&item, "another-manager").await;
    assert_eq!(status, 200, "released, it may be claimed again: {claim}");
}

/// The scheduler passes over an item another Manager has claimed: at the
/// acting point it neither asks its Manager nor delivers, and once the claim
/// is released it evaluates the item at its retry, a minute later
/// (`specs/Manager-Agent.md` § The evaluation scheduler, "No double
/// decisions").
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_passes_over_an_item_another_manager_claimed() {
    let mut log = TestLog::new("claimed");
    let fixture = Fixture::start().await;
    let (session_id, item) = fixture.ended_turn().await;
    // Claimed shortly before the acting point, so the claim is live there.
    fixture.at(ChronoDuration::minutes(50));
    let (status, claim) = fixture.claim(&item, "campaign-manager").await;
    assert_eq!(status, 200, "claimed: {claim}");

    fixture.at(ChronoDuration::minutes(54));
    let delivered = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        delivered.is_empty(),
        "a claimed item is not decided: {delivered:?}"
    );
    assert!(
        fixture.llm.recorded_prompts().is_empty(),
        "the scheduler's Manager is never asked while another holds the item"
    );

    assert_eq!(fixture.release(&item, "campaign-manager").await, 204);
    fixture.at(ChronoDuration::minutes(55));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(delivered.len(), 1, "evaluated at the retry: {delivered:?}");
    assert!(
        delivered[0].contains(CONTINUE),
        "the Manager's message: {delivered:?}"
    );
}

/// The lapse twin: a claim taken at the item's entry has lapsed by the
/// acting point 54 minutes later (claims last 10 minutes), so a Manager that
/// died while deciding does not hold the item for good and the scheduler
/// decides it on time.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_decides_an_item_whose_claim_lapsed() {
    let mut log = TestLog::new("claim-lapsed");
    let fixture = Fixture::start().await;
    let (session_id, item) = fixture.ended_turn().await;
    let (status, claim) = fixture.claim(&item, "campaign-manager").await;
    assert_eq!(status, 200, "claimed: {claim}");

    fixture.at(ChronoDuration::minutes(54));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "decided at the acting point: {delivered:?}"
    );
}

// ---------------------------------------------------------------------------
// Viewing heartbeats (decision 2)

impl Fixture {
    /// `PUT /api/v1/sessions/{session}/viewing`: the status.
    async fn viewing(&self, session_id: &str) -> u16 {
        reqwest::Client::new()
            .put(format!(
                "{}/api/v1/sessions/{session_id}/viewing",
                self.harness.rest_url
            ))
            .send()
            .await
            .expect("PUT viewing")
            .status()
            .as_u16()
    }
}

/// The heartbeat answers `204` for a session the caller can see and `404`
/// for one it cannot, and it is not an answer: the item still waits.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#viewing-heartbeat
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_viewing_heartbeat_answers_and_is_not_an_answer() {
    let fixture = Fixture::start().await;
    let (session_id, item) = fixture.ended_turn().await;

    assert_eq!(fixture.viewing(&session_id).await, 204);
    assert_eq!(fixture.viewing(&session_id).await, 204, "idempotent");
    assert_eq!(fixture.viewing("no-such-session").await, 404);
    assert_eq!(
        fixture.item_of(&session_id).await,
        item,
        "the same item still waits"
    );
}

/// A viewing heartbeat holds the session's item, and the hold lapses 60 s
/// after the last heartbeat: beats at 30:00 and 30:50 hold it until 31:50.
/// The elapsed schedule does not advance while it is held, so the acting
/// point (54 min) moves on by the 1 min 50 s held, and no further, however
/// late the scheduler notices the lapse (`specs/Manager-Agent.md` § The
/// evaluation scheduler, "What holds an item: viewer heartbeats").
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_viewing_heartbeat_holds_the_item_until_it_lapses() {
    let mut log = TestLog::new("viewing");
    let fixture = Fixture::start().await;
    let (session_id, _) = fixture.ended_turn().await;
    let held_for = ChronoDuration::seconds(110);

    fixture.at(ChronoDuration::minutes(30));
    assert_eq!(fixture.viewing(&session_id).await, 204);
    tokio::time::sleep(QUIET).await;
    fixture.at(ChronoDuration::minutes(30) + ChronoDuration::seconds(50));
    assert_eq!(fixture.viewing(&session_id).await, 204);
    tokio::time::sleep(QUIET).await;

    // Beyond the unheld acting point, still inside the held one.
    fixture.at(ChronoDuration::minutes(54) + held_for - ChronoDuration::seconds(1));
    let early = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        early.is_empty(),
        "the held 1 min 50 s does not count: {early:?}"
    );

    fixture.at(ChronoDuration::minutes(54) + held_for);
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "delivered 1 min 50 s after the acting point: {delivered:?}"
    );
}

/// The live-lease twin: a heartbeat kept up across the acting point keeps
/// the Manager from deciding at all.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_scheduler_does_not_decide_an_item_being_viewed() {
    let mut log = TestLog::new("viewed");
    let fixture = Fixture::start().await;
    let (session_id, _) = fixture.ended_turn().await;

    for seconds in (53 * 60..=56 * 60).step_by(20) {
        fixture.at(ChronoDuration::seconds(seconds));
        assert_eq!(fixture.viewing(&session_id).await, 204);
    }
    let delivered = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        delivered.is_empty(),
        "a viewed item is not decided: {delivered:?}"
    );
    assert!(
        fixture.llm.recorded_prompts().is_empty(),
        "the Manager is not asked while the operator looks"
    );
}

/// A Manager LLM that answers as its script says, but only once the test
/// lets it: the test can act while the Manager decides. Stands in for a slow
/// model; the decision's text is still `ScriptedManagerLlm`'s.
struct GatedLlm {
    inner: Arc<ScriptedManagerLlm>,
    /// A permit per prompt received.
    asked: tokio::sync::Semaphore,
    /// A permit per prompt allowed to answer.
    gate: tokio::sync::Semaphore,
}

#[async_trait::async_trait]
impl ah_manager_agent::decision::ManagerLlm for GatedLlm {
    async fn respond(
        &self,
        situation: ManagerSituation,
        prompt: &str,
    ) -> Result<String, ah_manager_agent::decision::ManagerLlmError> {
        self.asked.add_permits(1);
        self.gate.acquire().await.expect("gate open").forget();
        self.inner.respond(situation, prompt).await
    }
}

/// The operator opens the item while the Manager decides: a viewing heartbeat
/// that lands after the evaluation fired, before it delivers, stops the
/// delivery ("Just before it delivers, the scheduler checks again that the
/// operator has not opened the item"; review finding, 2026-11-11). Once the
/// operator looks away the item is decided again, later.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_heartbeat_while_the_manager_decides_stops_the_delivery() {
    let mut log = TestLog::new("viewing-mid-decision");
    let decision = format!(r#"{{"action":"continue","message":"{CONTINUE}"}}"#);
    let scripted =
        Arc::new(ScriptedManagerLlm::new().with(ManagerSituation::HeartbeatDecision, decision));
    let llm = Arc::new(GatedLlm {
        inner: scripted.clone(),
        asked: tokio::sync::Semaphore::new(0),
        gate: tokio::sync::Semaphore::new(0),
    });
    let fixture = Fixture::start_with_llm(llm.clone(), scripted).await;
    let (session_id, _) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::minutes(54));
    tokio::time::timeout(DUE, llm.asked.acquire())
        .await
        .expect("the Manager is asked at the acting point")
        .expect("open")
        .forget();
    assert_eq!(fixture.viewing(&session_id).await, 204);
    llm.gate.add_permits(1);
    let delivered = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        delivered.is_empty(),
        "nothing is delivered to an item the operator opened mid-decision: {delivered:?}"
    );

    // The lease ends at 55:00 and the evaluation that did not decide is
    // retried after it: the Manager is asked again and delivers.
    llm.gate.add_permits(1);
    fixture.at(ChronoDuration::minutes(57));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "decided once the operator looked away: {delivered:?}"
    );
}

/// The scheduler waits for the Manager's reply for exactly the claim
/// lifetime, `manager.claim-lifetime`, measured on the server's clock like
/// the claim itself. At expiry it cancels the evaluation and retries the
/// item a minute later, as an evaluation that did not decide (operator
/// decision, 2026-11-12). The Manager is a `GatedLlm` whose gate stays shut
/// until the retry: a Manager that stalls.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_manager_that_does_not_reply_within_the_claim_lifetime_is_cancelled() {
    let mut log = TestLog::new("claim-lifetime");
    let decision = format!(r#"{{"action":"continue","message":"{CONTINUE}"}}"#);
    let scripted =
        Arc::new(ScriptedManagerLlm::new().with(ManagerSituation::HeartbeatDecision, decision));
    let llm = Arc::new(GatedLlm {
        inner: scripted.clone(),
        asked: tokio::sync::Semaphore::new(0),
        gate: tokio::sync::Semaphore::new(0),
    });
    let fixture = Fixture::start_configured(
        llm.clone(),
        scripted,
        None,
        None,
        InboxClaims::with_lifetime(Duration::from_secs(5 * 60)),
    )
    .await;
    let (session_id, item) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::minutes(54));
    tokio::time::timeout(DUE, llm.asked.acquire())
        .await
        .expect("the Manager is asked at the acting point")
        .expect("open")
        .forget();
    // Within the lifetime the scheduler still waits, holding its claim.
    fixture.at(ChronoDuration::minutes(59) - ChronoDuration::seconds(1));
    let (status, body) = fixture.claim(&item, "another-manager").await;
    assert_eq!(status, 409, "the evaluation still holds its claim: {body}");

    // At the lifetime the stalled evaluation is cancelled and delivers
    // nothing. It did not decide, so it is retried a minute later, and not
    // before.
    fixture.at(ChronoDuration::minutes(59));
    tokio::time::sleep(QUIET).await;
    fixture.at(ChronoDuration::minutes(59) + ChronoDuration::seconds(30));
    let early = tokio::time::timeout(QUIET, llm.asked.acquire()).await;
    assert!(early.is_err(), "no retry before a minute has passed");
    let delivered = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        delivered.is_empty(),
        "a cancelled evaluation delivers nothing: {delivered:?}"
    );

    // The retry asks again, and this time the Manager replies.
    llm.gate.add_permits(1);
    fixture.at(ChronoDuration::minutes(60) + ChronoDuration::seconds(1));
    tokio::time::timeout(DUE, llm.asked.acquire())
        .await
        .expect("the Manager is asked again a minute later")
        .expect("open")
        .forget();
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(delivered.len(), 1, "the retry delivers: {delivered:?}");
}

/// `GET /api/v1/manager/status` of a real server started with `config`.
async fn manager_status(config: ServerConfig) -> serde_json::Value {
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    reqwest::Client::new()
        .get(format!("{}/api/v1/manager/status", harness.rest_url))
        .send()
        .await
        .expect("GET /api/v1/manager/status")
        .json()
        .await
        .expect("JSON")
}

fn config_resolving(
    manager_agent: Result<
        ah_core::agent_selection::ManagerAgentChoice,
        ah_rest_server::evaluation_scheduler::ManagerAgentUnresolved,
    >,
) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: None,
        manager_agent: Some(manager_agent),
        ..ServerConfig::default()
    }
}

/// With no Manager, the status says the scheduler does not run and why, as
/// the server's configuration resolved `manager.agent`: no agent, one
/// `--agent` does not accept or a configuration that cannot be read, an
/// agent whose CLI is not installed, or an agent the server starts no
/// session for.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#manager-status
#[tokio::test]
async fn e2e_manager_status_says_why_evaluation_does_not_run() {
    use ah_core::agent_selection::{ManagerAgentChoice, NoManagerAgent, NoSessionAgent};
    use ah_domain_types::AgentSoftware;
    use ah_rest_server::evaluation_scheduler::ManagerAgentUnresolved;

    let cases = [
        (
            Err(ManagerAgentUnresolved::NoAgent(
                NoManagerAgent::NoDefaultAgent(NoSessionAgent::NotConfigured {
                    available: Vec::new(),
                }),
            )),
            "no_manager_agent",
            None,
            "`manager.agent` is not set",
        ),
        (
            Err(ManagerAgentUnresolved::NoAgent(NoManagerAgent::Invalid(
                NoSessionAgent::Unknown {
                    value: "cladue".to_string(),
                },
            ))),
            "manager_agent_invalid",
            None,
            "cladue",
        ),
        (
            Err(ManagerAgentUnresolved::Unreadable(
                "invalid [manager] agent in the user configuration layer".to_string(),
            )),
            "manager_agent_invalid",
            None,
            "invalid [manager] agent",
        ),
        (
            Err(ManagerAgentUnresolved::NoAgent(
                NoManagerAgent::NotInstalled {
                    agent: AgentSoftware::Codex,
                },
            )),
            "manager_agent_not_installed",
            Some("codex"),
            "not installed on this host",
        ),
        (
            Ok(ManagerAgentChoice {
                agent: AgentSoftware::Claude,
                model: None,
            }),
            "manager_session_unavailable",
            Some("claude"),
            "not told where to make its Manager sessions from",
        ),
    ];
    for (resolved, code, agent, says) in cases {
        let status = manager_status(config_resolving(resolved)).await;
        let evaluation = &status["evaluation"];
        assert_eq!(evaluation["running"], false, "{code}: {status}");
        let reason = &evaluation["reason"];
        assert_eq!(reason["code"], code, "{status}");
        assert_eq!(reason["agent"].as_str(), agent, "{code}: {status}");
        let message = reason["message"].as_str().expect("message");
        assert!(message.contains(says), "{code}: {message}");
        assert!(
            message.ends_with("no item is evaluated"),
            "{code}: {message}"
        );
    }
}

/// With a Manager installed the scheduler runs and the status gives no
/// reason, whatever the configuration resolved: the twin of
/// [`e2e_manager_status_says_why_evaluation_does_not_run`] with the Manager
/// installed.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#manager-status
#[tokio::test]
async fn e2e_manager_status_reports_a_running_scheduler() {
    use ah_core::agent_selection::NoManagerAgent;
    use ah_domain_types::AgentSoftware;
    use ah_rest_server::evaluation_scheduler::ManagerAgentUnresolved;

    let config = config_resolving(Err(ManagerAgentUnresolved::NoAgent(
        NoManagerAgent::NotInstalled {
            agent: AgentSoftware::Codex,
        },
    )));
    let llm = Arc::new(ScriptedManagerLlm::new());
    config.manager_evaluation.install(ManagerEvaluationSetup::new(llm));
    let status = manager_status(config).await;
    assert_eq!(status["evaluation"]["running"], true, "{status}");
    assert!(status["evaluation"].get("reason").is_none(), "{status}");
}

/// What the agent in a scripted session does with its prompt.
enum SpawnTurn {
    /// Replies with this text and ends its turn.
    Reply(String),
    /// Says this text, then asks a question and parks on it: what it said
    /// is not a reply, however much it looks like a decision.
    Question(String),
    /// Says nothing.
    Silent,
}

/// A stand-in for a mechanism that spawns Manager sessions, behind the server's
/// [`ManagerSessionHost`] seam: `spawn` makes a session in the server's store,
/// labelled as an evaluation session, and the "agent" in it plays its scripted
/// [`SpawnTurn`]; `end` cancels the session, as ending a real Manager
/// session ends it for good, and its wait with it. Spawns and ends are recorded.
///
/// It stands in for launching an agent process: what is under test is that
/// the scheduler evaluates in a session, reads the reply from the session's own
/// timeline, and ends the session, not a spawn mechanism.
struct ScriptedSpawnHost {
    store: std::sync::OnceLock<Arc<dyn ah_rest_server::models::SessionStore>>,
    /// The server's clock, which the session's events are stamped by.
    clock: std::sync::OnceLock<Arc<ManualWarmthClock>>,
    turn: SpawnTurn,
    /// Each spawned session, with the whole prompt it was given.
    spawns: std::sync::Mutex<Vec<(String, String)>>,
    /// What each spawn was handed, the seed apart from the event part.
    handed: std::sync::Mutex<Vec<ManagerSpawn>>,
    ended: std::sync::Mutex<Vec<String>>,
    spawned: tokio::sync::Semaphore,
    /// When set, each end waits for a permit before it stops its session,
    /// so a test can look at a session whose reply has been read.
    end_gate: Option<tokio::sync::Semaphore>,
}

impl ScriptedSpawnHost {
    /// A host whose sessions play `turn`.
    fn new(turn: SpawnTurn) -> Self {
        Self {
            store: std::sync::OnceLock::new(),
            clock: std::sync::OnceLock::new(),
            turn,
            spawns: std::sync::Mutex::default(),
            handed: std::sync::Mutex::default(),
            ended: std::sync::Mutex::default(),
            spawned: tokio::sync::Semaphore::new(0),
            end_gate: None,
        }
    }

    /// A host whose sessions reply with `reply`, and whose ends wait for
    /// [`Self::let_end`].
    fn replying_with_held_ends(reply: impl Into<String>) -> Self {
        Self {
            end_gate: Some(tokio::sync::Semaphore::new(0)),
            ..Self::replying(reply)
        }
    }

    /// Let one held end go ahead.
    fn let_end(&self) {
        if let Some(gate) = &self.end_gate {
            gate.add_permits(1);
        }
    }

    fn replying(reply: impl Into<String>) -> Self {
        Self::new(SpawnTurn::Reply(reply.into()))
    }

    fn store(&self) -> anyhow::Result<&Arc<dyn ah_rest_server::models::SessionStore>> {
        self.store.get().ok_or_else(|| anyhow::anyhow!("the server has not started"))
    }

    fn spawns(&self) -> Vec<(String, String)> {
        self.spawns.lock().unwrap().clone()
    }

    fn ended(&self) -> Vec<String> {
        self.ended.lock().unwrap().clone()
    }

    /// The sessions ended, waiting up to `within` for `count` of them.
    async fn ended_within(&self, count: usize, within: Duration) -> Vec<String> {
        let until = tokio::time::Instant::now() + within;
        while self.ended().len() < count && tokio::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.ended()
    }
}

#[async_trait::async_trait]
impl ManagerSessionHost for ScriptedSpawnHost {
    async fn spawn(&self, spawn: &ManagerSpawn) -> anyhow::Result<String> {
        let store = self.store()?;
        // Consenting, so that the scheduler would evaluate the session's
        // reply but for the hold the tests check (B34: a session with no
        // `--auto-answer` set is never evaluated).
        let mut request = consenting_request(&[ah_domain_types::AutoAnswerCategory::Questions]);
        request.labels.insert(
            manager_session::MANAGER_ROLE_LABEL.to_string(),
            manager_session::EVALUATION_ROLE.to_string(),
        );
        let spawned = store
            .create_session(&request)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("no session"))?;
        let mut session = store.get_session(&spawned).await?.expect("the session exists");
        session.session.status = SessionStatus::Running;
        store.update_session(&spawned, &session).await?;
        self.spawns.lock().unwrap().push((spawned.clone(), spawn.prompt()));
        self.handed.lock().unwrap().push(spawn.clone());
        let at = millis(self.clock.get().map_or_else(Utc::now, |clock| clock.now()));
        match &self.turn {
            SpawnTurn::Reply(reply) => {
                let said = SessionEvent::log(
                    ah_rest_api_contract::SessionLogLevel::Info,
                    reply.clone(),
                    None,
                    at,
                );
                store.add_session_event(&spawned, said).await?;
                let parked = SessionEvent::session_awaiting_input("spawn-turn", at);
                store.add_session_event(&spawned, parked).await?;
            }
            SpawnTurn::Question(said) => {
                let said = SessionEvent::log(
                    ah_rest_api_contract::SessionLogLevel::Info,
                    said.clone(),
                    None,
                    at,
                );
                store.add_session_event(&spawned, said).await?;
                let asked = SessionEvent::agent_question(
                    "7",
                    SessionAgentQuestionKind::Confirmation,
                    "Should I ask the operator?",
                    &[],
                    at,
                );
                store.add_session_event(&spawned, asked).await?;
                let parked = SessionEvent::session_awaiting_input("7", at);
                store.add_session_event(&spawned, parked).await?;
            }
            SpawnTurn::Silent => {}
        }
        self.spawned.add_permits(1);
        Ok(spawned)
    }

    async fn end(&self, spawned: &str) {
        if let Some(gate) = &self.end_gate {
            if let Ok(permit) = gate.acquire().await {
                permit.forget();
            }
        }
        if let Ok(store) = self.store() {
            if let Ok(Some(mut session)) = store.get_session(spawned).await {
                // Ended for good: a stop would keep the turn end waiting
                // (NI-OD5), as a stopped session can be resumed.
                session.session.status = SessionStatus::Cancelled;
                let _ended = store.update_session(spawned, &session).await;
            }
        }
        self.ended.lock().unwrap().push(spawned.to_string());
    }

    fn now_ms(&self) -> u64 {
        let now = self.clock.get().map_or_else(Utc::now, |clock| clock.now());
        u64::try_from(now.timestamp_millis()).unwrap_or_default()
    }

    async fn events(&self, session: &str) -> anyhow::Result<Vec<SessionEvent>> {
        self.store()?.get_session_events(session).await
    }

    async fn status(&self, session: &str) -> anyhow::Result<Option<SessionStatus>> {
        Ok(self.store()?.get_session(session).await?.map(|session| session.session.status))
    }

    async fn subscribe(
        &self,
        session: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<SessionEvent>> {
        self.store().ok()?.subscribe_session_events(session).await
    }
}

/// A server whose Manager evaluates in sessions spawned by `host`, with claims
/// lasting `claims`.
async fn start_with_spawn_host(host: Arc<ScriptedSpawnHost>, claims: InboxClaims) -> Fixture {
    let workspace = journal_workspace();
    let manager = manager_session::SessionSpawnManagerLlm::new(
        host.clone(),
        claims.clone(),
        context_of(&workspace),
    );
    start_with_manager(manager, workspace, &[&host], claims).await
}

/// Where a Manager seeded from `workspace` reads its seed.
fn context_of(workspace: &tempfile::TempDir) -> Arc<ManagerContextSource> {
    Arc::new(ManagerContextSource {
        root: workspace.path().to_path_buf(),
        context: ManagerContextConfig::default(),
        role_prompt: role_prompt(),
        window: JournalWindow::default(),
    })
}

/// A server whose Manager is `manager`, seeded from `workspace`, with each
/// of `hosts` wired to the server's store and clock.
async fn start_with_manager(
    manager: manager_session::SessionSpawnManagerLlm,
    workspace: tempfile::TempDir,
    hosts: &[&Arc<ScriptedSpawnHost>],
    claims: InboxClaims,
) -> Fixture {
    let manager = Arc::new(manager);
    let mut fixture = Fixture::start_configured(
        manager,
        Arc::new(ScriptedManagerLlm::new()),
        None,
        None,
        claims,
    )
    .await;
    fixture.workspace = Some(workspace);
    for host in hosts {
        host.store
            .set(fixture.harness.session_store.clone())
            .unwrap_or_else(|_| panic!("one server"));
        host.clock.set(fixture.clock.clone()).unwrap_or_else(|_| panic!("one server"));
    }
    fixture
}

/// The shared Manager role prompt the evaluation prompt starts with.
fn role_prompt() -> String {
    ah_lib_loader::AhLib::embedded()
        .agent_prompt("Manager-Agent")
        .expect("the embedded Manager role prompt")
}

/// The journal entry [`journal_workspace`] commits.
const JOURNAL_ENTRY: &str = "* The release train left on time\n";

/// A workspace root repository with one committed journal entry, made with
/// the `git` binary as an operator's would be.
fn journal_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a temporary workspace");
    let root = dir.path();
    let entry = root.join(".ah/manager-journal/2026/11/2026-11-14T08-00-00Z-train.org");
    std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
    std::fs::write(&entry, JOURNAL_ENTRY).unwrap();
    for args in [
        &["init", "-q", "-b", "latest"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "journal"],
    ] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=Manager Test",
                "-c",
                "user.email=manager@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} failed");
    }
    dir
}

/// The Manager's sessions are made by its agent's mechanism: with a
/// mechanism registered for Claude Code and another for Codex, a Manager on
/// Codex spawns through Codex's, and Claude Code's makes nothing
/// (`specs/Manager-Agent.md` § The seed, "which mechanism an agent uses").
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-seed-fixed-order-append-only
#[tokio::test]
async fn e2e_the_manager_spawns_through_its_agents_mechanism() {
    let mut log = TestLog::new("per-agent-mechanism");
    let decision = format!(r#"{{"action":"continue","message":"{CONTINUE}"}}"#);
    let claude = Arc::new(ScriptedSpawnHost::replying(decision.clone()));
    let codex = Arc::new(ScriptedSpawnHost::replying(decision));
    let mechanisms = ManagerMechanisms::default()
        .with(
            ManagerAgent::ClaudeCode,
            Mechanism::FreshSpawn,
            claude.clone(),
        )
        .with(ManagerAgent::Codex, Mechanism::FreshSpawn, codex.clone());
    let claims = InboxClaims::default();
    let workspace = journal_workspace();
    let Ok(manager) = manager_session::SessionSpawnManagerLlm::for_agent(
        &mechanisms,
        ManagerAgent::Codex,
        claims.clone(),
        context_of(&workspace),
    ) else {
        panic!("Codex has a mechanism");
    };
    let fixture = start_with_manager(manager, workspace, &[&claude, &codex], claims).await;
    let (session_id, _item) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::minutes(54));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(delivered.len(), 1, "the reply is delivered: {delivered:?}");
    assert_eq!(
        codex.spawns().len(),
        1,
        "Codex's mechanism spawned the session"
    );
    assert!(
        claude.spawns().is_empty(),
        "Claude Code's made nothing: {:?}",
        claude.spawns()
    );
}

/// The first mechanism an agent declares that is built is the one used:
/// Codex declares a native fork, then a fresh spawn.
#[test]
fn an_agent_uses_the_first_declared_mechanism_that_is_built() {
    let fork = Arc::new(ScriptedSpawnHost::replying("{}"));
    let spawn = Arc::new(ScriptedSpawnHost::replying("{}"));
    let fork_host: Arc<dyn ManagerSessionHost> = fork.clone();
    let spawn_host: Arc<dyn ManagerSessionHost> = spawn.clone();

    let only_spawn = ManagerMechanisms::default().with(
        ManagerAgent::Codex,
        Mechanism::FreshSpawn,
        spawn.clone(),
    );
    let (mechanism, host) = only_spawn.for_agent(ManagerAgent::Codex).expect("A is built");
    assert_eq!(mechanism, Mechanism::FreshSpawn);
    assert!(Arc::ptr_eq(&host, &spawn_host));

    let both = only_spawn.with(ManagerAgent::Codex, Mechanism::NativeFork, fork.clone());
    let (mechanism, host) = both.for_agent(ManagerAgent::Codex).expect("B is built");
    assert_eq!(
        mechanism,
        Mechanism::NativeFork,
        "B comes before A for Codex"
    );
    assert!(Arc::ptr_eq(&host, &fork_host));
}

/// An agent with no mechanism cannot run the Manager, and no other agent's
/// mechanism stands in for it: that one could not produce this agent's
/// prefix. Nor does a mechanism the agent does not declare. The refusal
/// names the agent.
#[test]
fn an_agent_without_a_mechanism_cannot_run_the_manager() {
    let claude = Arc::new(ScriptedSpawnHost::replying("{}"));
    let mechanisms = ManagerMechanisms::default()
        .with(
            ManagerAgent::ClaudeCode,
            Mechanism::FreshSpawn,
            claude.clone(),
        )
        // agy declares no native fork.
        .with(ManagerAgent::Agy, Mechanism::NativeFork, claude);

    for agent in [ManagerAgent::Codex, ManagerAgent::Agy] {
        let refused = mechanisms.for_agent(agent).err().expect("no mechanism");
        assert_eq!(refused.agent, agent);
        assert!(
            refused.to_string().contains(&agent.to_string()),
            "{refused}"
        );
    }
    assert!(mechanisms.for_agent(ManagerAgent::ClaudeCode).is_ok());

    let workspace = journal_workspace();
    let refused = match manager_session::SessionSpawnManagerLlm::for_agent(
        &mechanisms,
        ManagerAgent::Codex,
        InboxClaims::default(),
        context_of(&workspace),
    ) {
        Ok(_) => panic!("a Manager on Codex was made without a Codex mechanism"),
        Err(refused) => refused,
    };
    assert_eq!(refused.agent, ManagerAgent::Codex);
}

/// An evaluation runs in a spawned Manager session: the session is given the
/// evaluation's prompt, its reply is the decision delivered to the waiting
/// session, and it is ended. Ending the session ends its wait, so its
/// ended turn leaves the inbox and is not evaluated.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test]
async fn e2e_an_evaluation_runs_in_a_spawned_session_that_is_then_ended() {
    let mut log = TestLog::new("evaluation-session");
    let host = Arc::new(ScriptedSpawnHost::replying(format!(
        r#"{{"action":"continue","message":"{CONTINUE}"}}"#
    )));
    let fixture = start_with_spawn_host(host.clone(), InboxClaims::default()).await;
    let (session_id, _item) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::minutes(54));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "the session's reply is delivered: {delivered:?}"
    );
    assert!(delivered[0].contains(CONTINUE), "{delivered:?}");

    let spawned_sessions = host.spawns();
    assert_eq!(
        spawned_sessions.len(),
        1,
        "one session per evaluation: {spawned_sessions:?}"
    );
    let (spawned, _prompt) = &spawned_sessions[0];
    let handed = host.handed.lock().unwrap()[0].clone();
    let workspace = fixture.workspace.as_ref().expect("a seeded Manager");
    let read = read_seed_source(
        workspace.path(),
        &ManagerContextConfig::default(),
        role_prompt(),
    )
    .expect("the workspace's Manager context");
    assert_eq!(
        handed.seed,
        build_seed(&read, JournalWindow::default()),
        "the session is seeded from the journal"
    );
    assert!(
        handed.seed.text.contains(JOURNAL_ENTRY),
        "{}",
        handed.seed.text
    );
    assert!(
        !handed.event_part.is_empty() && !handed.event_part.contains(&role_prompt()),
        "the event part is the evaluation's prompt less the role prompt the seed holds: {}",
        handed.event_part
    );
    assert_eq!(
        host.ended_within(1, DUE).await,
        vec![spawned.clone()],
        "the session is ended"
    );

    // The session parked when it replied; ended, it waits no more.
    tokio::time::sleep(QUIET).await;
    fixture.at(ChronoDuration::hours(3));
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        host.spawns().len(),
        1,
        "the ended session's reply is not evaluated: {:?}",
        host.spawns()
    );
    let inbox: serde_json::Value = reqwest::Client::new()
        .get(format!("{}/api/v1/inbox", fixture.harness.rest_url))
        .send()
        .await
        .expect("GET /api/v1/inbox")
        .json()
        .await
        .expect("JSON");
    let listed = inbox["items"].as_array().expect("items");
    assert!(
        listed.iter().all(|item| item["session"]["id"] != spawned.as_str()),
        "the ended session's ended turn is not listed: {inbox}"
    );
}

/// A session that does not reply within the claim lifetime is ended when
/// the scheduler cancels its evaluation, and nothing is delivered. The twin
/// of [`e2e_an_evaluation_runs_in_a_spawned_session_that_is_then_ended`] with a
/// silent session.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test]
async fn e2e_a_session_cancelled_at_the_claim_lifetime_is_ended() {
    let mut log = TestLog::new("evaluation-session-cancelled");
    let host = Arc::new(ScriptedSpawnHost::new(SpawnTurn::Silent));
    let fixture = start_with_spawn_host(
        host.clone(),
        InboxClaims::with_lifetime(Duration::from_secs(5 * 60)),
    )
    .await;
    let (session_id, _item) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::minutes(54));
    tokio::time::timeout(DUE, host.spawned.acquire())
        .await
        .expect("the Manager session is spawned at the acting point")
        .expect("open")
        .forget();
    let spawned = host.spawns()[0].0.clone();
    tokio::time::sleep(QUIET).await;
    assert!(
        host.ended().is_empty(),
        "a session still within its claim is kept"
    );

    fixture.at(ChronoDuration::minutes(59));
    assert_eq!(
        host.ended_within(1, DUE).await,
        vec![spawned],
        "the cancelled evaluation's session is ended"
    );
    let delivered = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        delivered.is_empty(),
        "a cancelled evaluation delivers nothing: {delivered:?}"
    );
}

/// A Manager session that asks the operator instead of deciding ends the
/// evaluation as a deferral (operator decision, 2026-11-12, "An evaluation
/// that asks the operator"): its question stays in the inbox for the
/// operator, so the session is kept, not ended; nothing is delivered; and
/// the item is not retried a minute later, as an evaluation that failed
/// would be. The twin of
/// [`e2e_an_evaluation_runs_in_a_spawned_session_that_is_then_ended`] with a
/// session that asks.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test]
async fn e2e_a_session_that_asks_the_operator_defers_and_keeps_its_question() {
    let mut log = TestLog::new("evaluation-session-question");
    let host = Arc::new(ScriptedSpawnHost::new(SpawnTurn::Question(format!(
        r#"{{"action":"continue","message":"{CONTINUE}"}}"#
    ))));
    let fixture = start_with_spawn_host(host.clone(), InboxClaims::default()).await;
    let (session_id, _item) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::minutes(54));
    tokio::time::timeout(DUE, host.spawned.acquire())
        .await
        .expect("the Manager session is spawned at the acting point")
        .expect("open")
        .forget();
    let spawned = host.spawns()[0].0.clone();
    let delivered = fixture.delivered_within(&session_id, QUIET, &mut log).await;
    assert!(
        delivered.is_empty(),
        "a session that asked delivers nothing: {delivered:?}"
    );
    assert!(
        host.ended_within(1, QUIET).await.is_empty(),
        "the session that asked is kept with its question"
    );
    let inbox = inbox_listing(&fixture).await;
    let question = inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|listed| listed["session"]["id"] == spawned.as_str())
        .unwrap_or_else(|| panic!("the Manager's question is in the inbox: {inbox}"));
    assert_eq!(question["kind"], "blocked_question", "{question}");

    // A deferral keeps the item's schedule: no new spawn a minute later.
    fixture.at(ChronoDuration::minutes(54 + 3));
    let respawned = tokio::time::timeout(QUIET, host.spawned.acquire()).await;
    assert!(
        respawned.is_err(),
        "a deferred item is not retried a minute later: {:?}",
        host.spawns()
    );
}

/// A question the Manager's own session raises goes to the operator: it is
/// listed in the inbox, and the scheduler does not evaluate it. The twin of
/// [`e2e_an_evaluation_runs_in_a_spawned_session_that_is_then_ended`] with the
/// waiting session a spawned Manager session.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test]
async fn e2e_the_managers_own_question_is_not_evaluated() {
    let host = Arc::new(ScriptedSpawnHost::replying(format!(
        r#"{{"action":"continue","message":"{CONTINUE}"}}"#
    )));
    let fixture = start_with_spawn_host(host.clone(), InboxClaims::default()).await;
    // Consenting to answered questions, so that only the Manager's own-wait
    // rule keeps its question from being evaluated (B34 would otherwise).
    let mut request = consenting_request(&[ah_domain_types::AutoAnswerCategory::Questions]);
    request.labels.insert(
        manager_session::MANAGER_ROLE_LABEL.to_string(),
        manager_session::EVALUATION_ROLE.to_string(),
    );
    let session_id = fixture.running_session_with(request).await;
    let at = millis(fixture.now);
    fixture
        .event(
            &session_id,
            SessionEvent::agent_question(
                "9",
                SessionAgentQuestionKind::Confirmation,
                "Start the rolling restart?",
                &[],
                at,
            ),
        )
        .await;
    fixture.event(&session_id, SessionEvent::session_awaiting_input("9", at)).await;
    let _listed = fixture.item_of(&session_id).await;

    fixture.at(ChronoDuration::hours(3));
    let spawned = tokio::time::timeout(QUIET, host.spawned.acquire()).await;
    assert!(
        spawned.is_err(),
        "the Manager's own question is not evaluated: {:?}",
        host.spawns()
    );
}

/// The inbox's listing as a client reads it.
async fn inbox_listing(fixture: &Fixture) -> serde_json::Value {
    fixture.harness.cache_warmth.settled().await;
    reqwest::Client::new()
        .get(format!("{}/api/v1/inbox", fixture.harness.rest_url))
        .send()
        .await
        .expect("GET /api/v1/inbox")
        .json()
        .await
        .expect("JSON")
}

/// An evaluation session's ended turn is an inbox item like any other's, from
/// its reply until the session is ended (operator ruling, 2026-11-12,
/// restated 2026-11-13). For that while the evaluation reading the reply
/// holds the item claimed as the session, so the scheduler passes it over
/// instead of evaluating it in a new session; ending the session ends the
/// item. The twin of [`e2e_an_evaluation_runs_in_a_spawned_session_that_is_then_ended`]
/// with the end held back.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test]
async fn e2e_a_sessions_reply_is_an_item_held_until_it_ends() {
    let mut log = TestLog::new("evaluation-session-reply-item");
    let host = Arc::new(ScriptedSpawnHost::replying_with_held_ends(format!(
        r#"{{"action":"continue","message":"{CONTINUE}"}}"#
    )));
    // Claims outlast the session's own acting point, as the few seconds a real
    // end takes are outlasted by the 10-minute default.
    let fixture = start_with_spawn_host(
        host.clone(),
        InboxClaims::with_lifetime(Duration::from_secs(4 * 60 * 60)),
    )
    .await;
    let (session_id, _item) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::minutes(54));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "the session's reply is delivered: {delivered:?}"
    );
    let spawned = host.spawns()[0].0.clone();

    let item = fixture.item_of(&spawned).await;
    let held = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/inbox/items/{item}/claim",
            fixture.harness.rest_url
        ))
        .json(&serde_json::json!({ "claimant": "another-manager" }))
        .send()
        .await
        .expect("POST claim");
    assert_eq!(held.status(), reqwest::StatusCode::CONFLICT);
    let held: serde_json::Value = held.json().await.expect("JSON");
    assert_eq!(
        held["claimant"],
        spawned.as_str(),
        "the session holds its reply: {held}"
    );

    // Past the session's own acting point, its held reply is not evaluated.
    fixture.at(ChronoDuration::minutes(54 + 60));
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        host.spawns().len(),
        1,
        "the reply being read is not evaluated: {:?}",
        host.spawns()
    );

    host.let_end();
    assert_eq!(host.ended_within(1, DUE).await, vec![spawned.clone()]);
    let inbox = inbox_listing(&fixture).await;
    assert!(
        inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .all(|listed| listed["session"]["id"] != spawned.as_str()),
        "the ended session's ended turn leaves the inbox: {inbox}"
    );
}

/// A Manager session's ended turn that no evaluation is reading is evaluated
/// like any session's (operator ruling, 2026-11-12): here a session the
/// server did not end, ending its turn with nothing holding it.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test]
async fn e2e_a_manager_sessions_ended_turn_is_evaluated_like_any_other() {
    let mut log = TestLog::new("manager-session-ended-turn");
    let host = Arc::new(ScriptedSpawnHost::replying(format!(
        r#"{{"action":"continue","message":"{CONTINUE}"}}"#
    )));
    let fixture = start_with_spawn_host(host.clone(), InboxClaims::default()).await;
    // Like any session's, it is evaluated only with consent (B34).
    let mut request = consenting_request(&[ah_domain_types::AutoAnswerCategory::Questions]);
    request.labels.insert(
        manager_session::MANAGER_ROLE_LABEL.to_string(),
        manager_session::EVALUATION_ROLE.to_string(),
    );
    let leftover = fixture.running_session_with(request).await;
    fixture
        .event(
            &leftover,
            SessionEvent::session_awaiting_input("claude-stop-hook", millis(fixture.now)),
        )
        .await;
    let _listed = fixture.item_of(&leftover).await;

    fixture.at(ChronoDuration::minutes(54));
    let delivered = fixture.delivered_within(&leftover, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "the Manager session's ended turn is evaluated: {delivered:?}"
    );
}

// ---------------------------------------------------------------------------
// Spend-Circuit-Breakers M4 (`specs/Spend-Circuit-Breakers.md` §"Boundary 2"):
// every Manager turn is admitted against the spend caps of the evaluated
// session's hierarchy before the Manager is asked, and an admitted turn's
// context carries the soft spend warning.
//
// Beyond the stand-ins in the module documentation, the organization's spend
// cap and its committed spend are written straight to the server's database:
// the cap as the org configuration layer `PUT /api/v1/config` stores, and the
// spend as the ledger rows the proxies' turn settlement stores (no proxy runs
// here). Both are the rows production reads.
// ---------------------------------------------------------------------------

/// The organization's daily token cap in the spend tests.
const ORG_DAILY_TOKENS: u64 = 1_000_000;

impl Fixture {
    /// Set the organization's `[spend] daily_tokens` cap.
    async fn install_org_daily_token_cap(&self, cap: u64) {
        use ah_local_db::{ConfigFragmentsStore, FragmentScope, NewConfigFragment};
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        ConfigFragmentsStore::for_database(&self.harness.db)
            .upsert_fragment(
                &org,
                &NewConfigFragment {
                    scope: FragmentScope::Org,
                    scope_key: String::new(),
                    fragment_name: "spend-m4".to_string(),
                    document: serde_json::json!({ "spend": { "daily_tokens": cap } }),
                    enforced: Vec::new(),
                    updated_by: None,
                },
            )
            .await
            .expect("install the org spend cap");
    }

    /// Commit `tokens` of the organization's spend today, as a settled turn.
    async fn commit_org_spend(&self, tokens: u64) {
        use ah_domain_types::spend::SpendTurnUsage;
        use ah_local_db::{SpendLedgerStore, SpendTurn, SpendTurnScopes};
        SpendLedgerStore::new(self.harness.db.pool())
            .record_turn(&SpendTurn {
                scopes: SpendTurnScopes {
                    org_id: ah_local_db::TenantContext::default().org_id().as_str().to_string(),
                    team_id: None,
                    campaign_id: None,
                    session_id: "spend-m4-worker".to_string(),
                    role: "implementer".to_string(),
                },
                request_id: uuid::Uuid::new_v4().to_string(),
                provider: "anthropic".to_string(),
                model: "claude-sonnet-5-5".to_string(),
                credential_account: None,
                usage: SpendTurnUsage {
                    uncached_input: tokens,
                    ..SpendTurnUsage::default()
                },
                cost_microdollars: None,
                recorded_at_ms: Utc::now().timestamp_millis(),
            })
            .await
            .expect("record the turn");
    }
}

/// Below the soft threshold the Manager's decision prompt carries no spend
/// notice; at 80% of the organization's daily cap it ends with the notice
/// (scope, window, percentage, what is left, and the instruction to avoid
/// speculative forks and ask for a top-up). Once committed spend leaves no
/// room for the Manager turn's own reservation, the turn is refused before
/// the Manager is asked, and nothing is delivered.
///
/// @spec specs/Spend-Circuit-Breakers.md#boundary-2-ah-manager-agent-and-task-orchestration-sdk-dispatch-gate
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_manager_turn_is_spend_gated_and_its_context_carries_the_soft_warning() {
    let mut log = TestLog::new("spend-warning");
    let fixture = Fixture::start().await;
    fixture.install_org_daily_token_cap(ORG_DAILY_TOKENS).await;
    let heartbeat_prompts = |fixture: &Fixture| -> Vec<String> {
        fixture
            .llm
            .recorded_prompts()
            .into_iter()
            .filter(|(situation, _)| *situation == ManagerSituation::HeartbeatDecision)
            .map(|(_, prompt)| prompt)
            .collect()
    };

    // 79%: the turn is admitted and its prompt carries no notice.
    fixture.commit_org_spend(790_000).await;
    let (quiet_session, _) = fixture.ended_turn().await;
    fixture.at(ChronoDuration::minutes(54));
    let delivered = fixture.delivered_within(&quiet_session, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "the Manager decided at 79%: {delivered:?}"
    );
    let prompts = heartbeat_prompts(&fixture);
    assert_eq!(prompts.len(), 1, "one evaluation so far");
    assert!(
        !prompts[0].contains("SPEND NOTICE"),
        "no notice below 80%: {}",
        prompts[0]
    );

    // 80%: the notice is in the Manager's context, after the prompt. The
    // clock stays 54 minutes on, so this turn and the next are due as they
    // park: the scheduler may deliver to this one before the inbox could be
    // read, so their items are not read (`Fixture::parked_turn`).
    fixture.commit_org_spend(10_000).await;
    let warned_session = fixture.parked_turn().await;
    let delivered = fixture.delivered_within(&warned_session, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "the Manager decided at 80%: {delivered:?}"
    );
    let prompts = heartbeat_prompts(&fixture);
    assert_eq!(prompts.len(), 2, "two evaluations so far");
    let warned = &prompts[1];
    log.record(format!("warned prompt: {warned}"));
    assert!(
        warned.contains(
            "# Spend notice\n\nSPEND NOTICE: the org budget for the daily window is at 80.0% and has \
             200000 tokens left."
        ),
        "the notice names the scope, window, percentage and remainder: {warned}"
    );
    assert!(
        warned.contains("speculative parallel forks") && warned.contains("feedback.ask"),
        "{warned}"
    );
    assert!(
        warned.trim_end().ends_with("rather than after the cap trips."),
        "the notice comes last, after the cache-stable prompt: {warned}"
    );

    // 97.5%: the Manager turn's own 30,000-token reservation does not fit, so
    // the turn is refused before the Manager is asked.
    fixture.commit_org_spend(175_000).await;
    let refused_session = fixture.parked_turn().await;
    // The evaluation ran and ended deferred: its point is used up (an
    // evaluated position) and nothing was delivered. A turn the spend read
    // failed on would instead be retried with no evaluated position, and an
    // evaluation that never ran would leave no record, so neither passes here.
    let until = tokio::time::Instant::now() + DUE;
    let record = loop {
        let records = ah_local_db::ManagerItemEvaluations::all(fixture.harness.db.pool())
            .await
            .expect("read the scheduler's records");
        if let Some(record) = records.into_iter().find(|record| {
            record.session_id == refused_session && record.evaluated_position_ms.is_some()
        }) {
            break record;
        }
        assert!(
            tokio::time::Instant::now() < until,
            "the refused session's evaluation was not recorded as evaluated"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    log.record(format!("refused evaluation record: {record:?}"));
    assert!(
        !record.delivered,
        "the refused evaluation is deferred, not delivered: {record:?}"
    );
    let delivered = fixture.delivered(&refused_session).await;
    assert!(
        delivered.is_empty(),
        "a refused Manager turn delivers nothing: {delivered:?}"
    );
    assert_eq!(
        heartbeat_prompts(&fixture).len(),
        2,
        "the Manager is not asked when its turn is refused"
    );
}

/// A server configured with a Manager agent and where its sessions are made
/// from, which installs its Manager itself over the fresh-spawn mechanism
/// (`ah_rest_server::manager_fresh_spawn::install`), as a production server
/// does. Its sessions run in a directory under `workdir`.
async fn start_fresh_spawn(
    choice: ManagerAgentChoice,
    workspace: tempfile::TempDir,
    workdir: &std::path::Path,
    database: Option<Arc<ah_local_db::Database>>,
) -> Fixture {
    start_installed(choice, workspace, workdir, database, None).await
}

/// [`start_fresh_spawn`] with `manager.account` set to `account`: the server
/// installs whatever mechanism its Manager agent declares first.
async fn start_installed(
    choice: ManagerAgentChoice,
    workspace: tempfile::TempDir,
    workdir: &std::path::Path,
    database: Option<Arc<ah_local_db::Database>>,
    account: Option<&str>,
) -> Fixture {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: None,
        manager_agent: Some(Ok(choice)),
        manager_account: account.map(str::to_string),
        manager_spawn: Some(ManagerSpawnConfig {
            seed: context_of(&workspace),
            workdir: workdir.join("manager"),
            feed_state: workdir.join("manager-feed"),
        }),
        ..ServerConfig::default()
    };
    let installed = config.manager_evaluation.clone();
    let controller = Arc::new(TestTaskController::new());
    let harness = match database {
        Some(database) => {
            RestHarness::start_with_config_and_database(controller.clone(), config, database).await
        }
        None => RestHarness::start_with_config(controller.clone(), config).await,
    };
    let setup = installed.get().expect("the server installed its Manager");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    harness.cache_warmth.use_clock(clock.clone());
    Fixture {
        harness,
        controller,
        clock,
        holds: setup.holds,
        llm: Arc::new(ScriptedManagerLlm::new()),
        now,
        workspace: Some(workspace),
    }
}

impl Fixture {
    /// The Manager sessions the server launched, waiting up to `within` for
    /// `count` of them.
    async fn manager_sessions_within(
        &self,
        count: usize,
        within: Duration,
    ) -> Vec<ah_rest_api_contract::Session> {
        self.role_sessions_within(manager_session::EVALUATION_ROLE, count, within).await
    }

    /// The Manager sessions labelled `role` the server launched, waiting up
    /// to `within` for `count` of them.
    async fn role_sessions_within(
        &self,
        role: &str,
        count: usize,
        within: Duration,
    ) -> Vec<ah_rest_api_contract::Session> {
        let until = tokio::time::Instant::now() + within;
        loop {
            let sessions: Vec<_> = self
                .harness
                .session_store
                .list_sessions(&ah_rest_api_contract::FilterQuery::default())
                .await
                .expect("list sessions")
                .into_iter()
                .filter(|session| {
                    session.task.labels.get(manager_session::MANAGER_ROLE_LABEL).map(String::as_str)
                        == Some(role)
                })
                .collect();
            if sessions.len() >= count || tokio::time::Instant::now() >= until {
                return sessions;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// `session`'s stored status.
    async fn status_of(&self, session: &str) -> Option<SessionStatus> {
        self.harness
            .session_store
            .get_session(session)
            .await
            .expect("read the session")
            .map(|session| session.session.status)
    }
}

/// The fresh-spawn host in a real server
/// (`specs/Manager-Agent.md` § The seed, "the fresh spawn host"): given a
/// Manager agent and where its sessions are made from, the server installs
/// its Manager itself, and an evaluation launches the Manager's session as
/// an ordinary task through admission: caller `manager`, the Manager's
/// agent and model, no repository, the evaluation label, and the seed and
/// then the event as its prompt. What the session's agent says is the
/// decision delivered, and the session is then ended by cancelling its task.
///
/// The agent's process is the harness's `TestTaskController`, which runs no
/// agent, so the test speaks the agent's turn into the session's timeline as
/// a recorder would; what is under test is the launch and the end.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-seed-fixed-order-append-only-fm-areq22
#[tokio::test]
async fn e2e_a_fresh_spawn_launches_the_managers_session_as_a_task() {
    let mut log = TestLog::new("fresh-spawn");
    let workdir = tempfile::tempdir().expect("a directory outside any repository");
    let fixture = start_fresh_spawn(
        ManagerAgentChoice {
            agent: AgentSoftware::Codex,
            model: Some("gpt-5-codex".into()),
        },
        journal_workspace(),
        workdir.path(),
        None,
    )
    .await;
    let (session_id, _item) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::minutes(54));
    let launched = fixture.manager_sessions_within(1, DUE).await;
    log.record(format!("launched: {launched:#?}"));
    assert_eq!(
        launched.len(),
        1,
        "one session per evaluation: {launched:?}"
    );
    let manager = &launched[0];
    let workspace = fixture.workspace.as_ref().expect("a seeded Manager");
    let read = read_seed_source(
        workspace.path(),
        &ManagerContextConfig::default(),
        role_prompt(),
    )
    .expect("the workspace's Manager context");
    let seed = build_seed(&read, JournalWindow::default());
    let event = manager
        .task
        .prompt
        .strip_prefix(&seed.text)
        .unwrap_or_else(|| panic!("the prompt starts with the seed: {}", manager.task.prompt));
    assert!(
        !event.is_empty() && !event.contains(&role_prompt()),
        "the event part follows, without the role prompt the seed holds: {event}"
    );
    assert_eq!(
        manager.agent.agent.software,
        AgentSoftware::Codex,
        "{manager:?}"
    );
    assert_eq!(manager.agent.model, "gpt-5-codex", "{manager:?}");

    let contract: serde_json::Value = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/sessions/{}/execution-contract",
            fixture.harness.rest_url, manager.id
        ))
        .send()
        .await
        .expect("read the contract")
        .json()
        .await
        .expect("a contract");
    log.record(format!("contract: {contract:#}"));
    assert_eq!(contract["caller"]["kind"], "manager", "{contract}");
    assert_eq!(contract["caller"]["reference"], "evaluation", "{contract}");
    let record = ah_local_db::SessionStore::for_database(
        fixture.harness.db.as_ref(),
        &ah_local_db::TenantContext::default(),
    )
    .get(&manager.id)
    .await
    .expect("read the session's record")
    .expect("the session's record");
    let expected_dir = dunce::canonicalize(workdir.path().join("manager")).expect("the directory");
    assert_eq!(
        record.workspace_path.as_deref(),
        expected_dir.to_str(),
        "the session runs in the Manager's directory: {record:?}"
    );
    assert!(
        ah_rest_server::manager_fresh_spawn::repository_containing(&expected_dir)
            .expect("resolve the directory")
            .is_none(),
        "outside any repository"
    );

    // The agent's turn: it says the decision and ends its turn.
    let at = millis(fixture.clock.now());
    fixture
        .event(
            &manager.id,
            SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                format!(r#"{{"action":"continue","message":"{CONTINUE}"}}"#),
                None,
                at,
            ),
        )
        .await;
    fixture
        .event(
            &manager.id,
            SessionEvent::session_awaiting_input("turn", at),
        )
        .await;

    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(delivered.len(), 1, "the reply is delivered: {delivered:?}");
    assert!(delivered[0].contains(CONTINUE), "{delivered:?}");
    let until = tokio::time::Instant::now() + DUE;
    while fixture.status_of(&manager.id).await != Some(SessionStatus::Cancelled)
        && tokio::time::Instant::now() < until
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        fixture.status_of(&manager.id).await,
        Some(SessionStatus::Cancelled),
        "the Manager's session is ended by cancelling its task"
    );
}

/// A Manager directory inside a git repository is refused: the agent would
/// add the repository's changing status ahead of the seed. The server then
/// installs no Manager and says why.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-seed-fixed-order-append-only-fm-areq22
#[tokio::test]
async fn a_manager_directory_inside_a_repository_is_refused() {
    let workspace = journal_workspace();
    let inside = workspace.path().join("manager");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: None,
        manager_agent: Some(Ok(ManagerAgentChoice {
            agent: AgentSoftware::Codex,
            model: None,
        })),
        manager_spawn: Some(ManagerSpawnConfig {
            seed: context_of(&workspace),
            workdir: inside,
            feed_state: workspace.path().join("manager-feed"),
        }),
        ..ServerConfig::default()
    };
    let status = manager_status(config).await;
    assert_eq!(status["evaluation"]["running"], false, "{status}");
    assert_eq!(
        status["evaluation"]["reason"]["code"], "manager_session_unavailable",
        "{status}"
    );
    assert!(
        status["evaluation"]["reason"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("is inside the git repository")),
        "{status}"
    );
    assert!(
        !workspace.path().join("manager").exists(),
        "a refused directory is not created"
    );
}

/// `manager.agent` naming an ACP agent starts no Manager: it names no ACP
/// command to launch one with, so every spawn would fail.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-seed-fixed-order-append-only-fm-areq22
#[tokio::test]
async fn an_acp_manager_agent_is_refused() {
    let workspace = journal_workspace();
    let workdir = tempfile::tempdir().expect("a directory outside any repository");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: None,
        manager_agent: Some(Ok(ManagerAgentChoice {
            agent: AgentSoftware::Acp,
            model: None,
        })),
        manager_spawn: Some(ManagerSpawnConfig {
            seed: context_of(&workspace),
            workdir: workdir.path().join("manager"),
            feed_state: workdir.path().join("manager-feed"),
        }),
        ..ServerConfig::default()
    };
    let status = manager_status(config).await;
    assert_eq!(status["evaluation"]["running"], false, "{status}");
    assert!(
        status["evaluation"]["reason"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("ACP")),
        "{status}"
    );
}

/// An evaluation does not survive a restart: a Manager session the first
/// server spawned and never ended is ended when the next server starts its
/// Manager, so its turn end is not continued like any other session's.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test]
async fn a_restart_ends_the_manager_sessions_the_last_run_left() {
    let mut log = TestLog::new("fresh-spawn-restart");
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite:{}", dir.path().join("state.sqlite").display());
    let database = Arc::new(
        ah_local_db::Database::open(&url, &ah_local_db::PoolConfig::default())
            .await
            .expect("open db"),
    );
    let workdir = tempfile::tempdir().expect("a directory outside any repository");
    let codex = || ManagerAgentChoice {
        agent: AgentSoftware::Codex,
        model: None,
    };
    let first = start_fresh_spawn(
        codex(),
        journal_workspace(),
        workdir.path(),
        Some(database.clone()),
    )
    .await;
    let _waiting = first.ended_turn().await;
    first.at(ChronoDuration::minutes(54));
    let launched = first.manager_sessions_within(1, DUE).await;
    assert_eq!(launched.len(), 1, "{launched:?}");
    let left = launched[0].id.clone();
    log.record(format!("the first server's Manager session: {left}"));
    first.harness.shutdown();
    tokio::time::sleep(QUIET).await;
    let after_shutdown = ah_local_db::SessionStore::for_database(
        database.as_ref(),
        &ah_local_db::TenantContext::default(),
    )
    .get(&left)
    .await
    .expect("read the session")
    .expect("the session");
    log.record(format!(
        "after the first server stopped: {after_shutdown:?}"
    ));
    assert!(
        !matches!(
            after_shutdown.status.as_str(),
            "cancelled" | "completed" | "failed"
        ),
        "the session the first server left is still running: {after_shutdown:?}"
    );

    let second = start_fresh_spawn(
        codex(),
        journal_workspace(),
        workdir.path(),
        Some(database.clone()),
    )
    .await;
    let until = tokio::time::Instant::now() + DUE;
    while second.status_of(&left).await != Some(SessionStatus::Cancelled)
        && tokio::time::Instant::now() < until
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        second.status_of(&left).await,
        Some(SessionStatus::Cancelled),
        "the next server ends the session the last run left"
    );
}

/// A Manager on Claude Code runs on the proxy-fed baseline the operator chose
/// for it (`specs/Manager-Agent.md` § the proxy-fed baseline host,
/// `FM-AREQ37`), installed by the server itself: an evaluation first starts
/// the baseline conversation S and feeds it the seed, one feed session at a
/// time, each naming the configured `manager.account`, and then forks S for
/// the event. The fork's decision is the one delivered.
///
/// The harness's `TestTaskController` runs no agent and no proxy, so the test
/// speaks each session's turn into its timeline as a recorder would, and
/// writes the record the proxy's feed stage writes when it answers a feed
/// (`llm_api_proxy::manager_feed::FeedStage::record_answer`) into the capture
/// directory `AH_REQUEST_CAPTURE_OUT_DIR` names. `#[serial(env)]`: it sets
/// that variable.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#fm-areq37-claude-code-acp-and-agy-have-decided-mechanisms
#[tokio::test]
#[serial_test::serial(env)]
async fn e2e_a_claude_code_manager_feeds_its_baseline_and_forks_it() {
    let mut log = TestLog::new("proxy-fed-install");
    let capture = tempfile::tempdir().expect("a capture directory");
    // SAFETY: serialised with every other test that touches the environment.
    unsafe { std::env::set_var("AH_REQUEST_CAPTURE_OUT_DIR", capture.path()) };
    let ledger = capture
        .path()
        .join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE);
    let workdir = tempfile::tempdir().expect("a directory outside any repository");
    let fixture = start_installed(
        ManagerAgentChoice {
            agent: AgentSoftware::Claude,
            model: None,
        },
        journal_workspace(),
        workdir.path(),
        None,
        Some("work"),
    )
    .await;
    let (session_id, _item) = fixture.ended_turn().await;
    fixture.at(ChronoDuration::minutes(54));

    let feed_of = |session: &ah_rest_api_contract::Session| {
        session.agent.settings.get("managerFeed").cloned().unwrap_or_default()
    };
    let mut answered: Vec<String> = Vec::new();
    let mut conversation: Option<String> = None;
    let until = tokio::time::Instant::now() + DUE;
    loop {
        let forks = fixture
            .role_sessions_within(manager_session::EVALUATION_ROLE, 0, Duration::ZERO)
            .await;
        if !forks.is_empty() {
            break;
        }
        let feeds = fixture
            .role_sessions_within(manager_session::FEED_ROLE, 0, Duration::ZERO)
            .await;
        let new: Vec<_> = feeds.into_iter().filter(|feed| !answered.contains(&feed.id)).collect();
        for feed in &new {
            let spec = feed_of(feed);
            log.record(format!("feed {}: {spec}", feed.id));
            let launch = if answered.is_empty() {
                "start"
            } else {
                "resume"
            };
            assert_eq!(
                spec["launch"], launch,
                "the first feed starts S, the rest resume it"
            );
            let named = spec["conversation"].as_str().expect("a conversation").to_string();
            assert_eq!(
                conversation.get_or_insert_with(|| named.clone()),
                &named,
                "every feed joins one conversation"
            );
            assert_eq!(
                feed.agent.settings.get("account").and_then(|a| a.as_str()),
                Some("work"),
                "every launch names the Manager's account: {feed:?}"
            );
            assert_eq!(feed.agent.agent.software, AgentSoftware::Claude, "{feed:?}");
            let at_ms = Utc::now().timestamp_millis();
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&ledger)
                .expect("open the ledger");
            writeln!(
                file,
                r#"{{"kind":"manager_feed_turn","origin":"agent_harbor_synthesized","conversation":"{named}","at_ms":{at_ms}}}"#
            )
            .expect("record the answer");
            let at = millis(fixture.clock.now());
            fixture
                .event(
                    &feed.id,
                    SessionEvent::log(
                        ah_rest_api_contract::SessionLogLevel::Info,
                        "Noted.".to_string(),
                        None,
                        at,
                    ),
                )
                .await;
            fixture.event(&feed.id, SessionEvent::session_awaiting_input("turn", at)).await;
            answered.push(feed.id.clone());
        }
        assert!(
            tokio::time::Instant::now() < until,
            "no fork after the feeds {answered:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!answered.is_empty(), "the baseline was fed before the fork");
    let conversation = conversation.expect("a baseline conversation");

    let forks = fixture.manager_sessions_within(1, DUE).await;
    assert_eq!(forks.len(), 1, "one fork per evaluation: {forks:?}");
    let fork = &forks[0];
    let spec = feed_of(fork);
    log.record(format!("fork {}: {spec}", fork.id));
    assert_eq!(spec["launch"], "fork", "{spec}");
    assert_eq!(spec["conversation"], conversation.as_str(), "{spec}");
    assert_eq!(
        fork.agent.settings.get("account").and_then(|a| a.as_str()),
        Some("work"),
        "{fork:?}"
    );
    let state_dir = std::path::PathBuf::from(spec["stateDir"].as_str().expect("a stateDir"));
    assert_eq!(
        state_dir,
        workdir.path().join("manager-feed").join(&conversation),
        "the conversation's feed state is under the Manager's feed state directory"
    );

    let at = millis(fixture.clock.now());
    fixture
        .event(
            &fork.id,
            SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                format!(r#"{{"action":"continue","message":"{CONTINUE}"}}"#),
                None,
                at,
            ),
        )
        .await;
    fixture.event(&fork.id, SessionEvent::session_awaiting_input("turn", at)).await;
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(
        delivered.len(),
        1,
        "the fork's reply is delivered: {delivered:?}"
    );
    assert!(delivered[0].contains(CONTINUE), "{delivered:?}");
    // SAFETY: as above.
    unsafe { std::env::remove_var("AH_REQUEST_CAPTURE_OUT_DIR") };
}

// ---------------------------------------------------------------------------
// The user's send wins over a composing Manager; "Manager composing" is
// visible; the stop action (FM25 S7; B35, decided 2026-11-26 by operator,
// relayed by fm-mgr).

/// What the user types in the tests below.
const USER_ANSWER: &str = "no, stop there and show me the diff first";

/// A server whose Manager continues every ended turn behind a shut gate, and
/// the claims it keeps: the test acts while the Manager composes.
struct Composing {
    fixture: Fixture,
    llm: Arc<GatedLlm>,
    scripted: Arc<ScriptedManagerLlm>,
    claims: InboxClaims,
    session_id: String,
    item: String,
}

impl Composing {
    /// A consenting session's ended turn, past its acting point, which the
    /// Manager is composing a decision for: it was asked, and the gate holds
    /// its reply.
    async fn start() -> Self {
        let decision = format!(r#"{{"action":"continue","message":"{CONTINUE}"}}"#);
        let scripted =
            Arc::new(ScriptedManagerLlm::new().with(ManagerSituation::HeartbeatDecision, decision));
        let llm = Arc::new(GatedLlm {
            inner: scripted.clone(),
            asked: tokio::sync::Semaphore::new(0),
            gate: tokio::sync::Semaphore::new(0),
        });
        let claims = InboxClaims::default();
        let fixture =
            Fixture::start_configured(llm.clone(), scripted.clone(), None, None, claims.clone())
                .await;
        let (session_id, item) = fixture.ended_turn().await;
        fixture.at(ChronoDuration::minutes(54));
        tokio::time::timeout(DUE, llm.asked.acquire())
            .await
            .expect("the Manager is asked at the acting point")
            .expect("open")
            .forget();
        Self {
            fixture,
            llm,
            scripted,
            claims,
            session_id,
            item,
        }
    }

    fn now_ms(&self) -> u64 {
        millis(self.fixture.clock.now())
    }

    /// The live claim on the item: its claimant.
    fn holder(&self) -> Option<String> {
        self.claims.holder(&self.item, self.now_ms()).map(|claim| claim.claimant)
    }

    /// The item as `GET /api/v1/inbox` serves it now, if listed.
    async fn served(&self) -> Option<serde_json::Value> {
        let inbox = inbox_listing(&self.fixture).await;
        inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["id"] == self.item.as_str())
            .cloned()
    }

    /// `POST /api/v1/sessions/{id}/prompt` with [`USER_ANSWER`], as
    /// `authorization` when given: the status and body.
    async fn user_sends(&self, authorization: Option<&str>) -> (u16, serde_json::Value) {
        let mut request = reqwest::Client::new()
            .post(format!(
                "{}/api/v1/sessions/{}/prompt",
                self.fixture.harness.rest_url, self.session_id
            ))
            .json(&serde_json::json!({ "prompt": USER_ANSWER }));
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        let response = request.send().await.expect("POST prompt");
        let status = response.status().as_u16();
        (
            status,
            response.json().await.unwrap_or(serde_json::Value::Null),
        )
    }

    /// `POST /api/v1/inbox/items/{itemId}/stop-manager` for `item`, as
    /// `authorization` when given (a cookie header when it starts with
    /// `cookie:`): the status and body.
    async fn stop(&self, item: &str, authorization: Option<&str>) -> (u16, serde_json::Value) {
        let mut request = reqwest::Client::new().post(format!(
            "{}/api/v1/inbox/items/{item}/stop-manager",
            self.fixture.harness.rest_url
        ));
        match authorization {
            Some(cookie) if cookie.starts_with("cookie:") => {
                request = request.header("cookie", cookie.trim_start_matches("cookie:"));
            }
            Some(authorization) => request = request.header("authorization", authorization),
            None => {}
        }
        let response = request.send().await.expect("POST stop-manager");
        let status = response.status().as_u16();
        (
            status,
            response.json().await.unwrap_or(serde_json::Value::Null),
        )
    }

    /// Open the gate, then wait [`QUIET`]: a Manager whose evaluation still
    /// runs replies now.
    async fn release_the_manager(&self) {
        self.llm.gate.add_permits(1);
        tokio::time::sleep(QUIET).await;
    }
}

/// B35 (decided 2026-11-26 by operator, relayed by fm-mgr): the user's send
/// wins over a composing Manager. The scheduler's Manager is composing a
/// continuation for an ended turn, holding the item's claim; the user types
/// their own answer. It is accepted and delivered at once (a claim never
/// refuses the user), it ends the Manager's claim, and it cancels the
/// evaluation: the Manager's turn is dropped before it replies (the scripted
/// Manager records no reply once the gate opens), and nothing the Manager
/// would have decided reaches the session, at the moment or at a retry.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/Inbox-Prioritization.md#manager-composing
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_users_answer_wins_over_a_composing_manager_and_cancels_its_evaluation() {
    let mut log = TestLog::new("user-wins");
    let composing = Composing::start().await;
    let manager = composing.holder();
    log.record(format!("claim while the Manager composes: {manager:?}"));
    assert!(
        manager
            .as_deref()
            .is_some_and(|claimant| claimant.starts_with("evaluation-scheduler")),
        "premise: the scheduler holds the item while its Manager composes: {manager:?}"
    );

    let (status, body) = composing.user_sends(None).await;
    log.record(format!("the user's send: {status} {body}"));
    assert_eq!(
        status, 200,
        "the user's send is never refused for a claim: {body}"
    );
    let after = composing.holder();
    log.record(format!("claim after the user's send: {after:?}"));
    assert_ne!(after, manager, "the user's send ends the Manager's claim");
    let delivered = composing.fixture.delivered_within(&composing.session_id, DUE, &mut log).await;
    assert!(
        delivered.iter().any(|message| message.contains(USER_ANSWER)),
        "the user's answer is delivered: {delivered:?}"
    );

    composing.release_the_manager().await;
    let replies = composing.scripted.recorded_prompts();
    log.record(format!(
        "Manager replies after the gate opened: {}",
        replies.len()
    ));
    assert!(
        replies.is_empty(),
        "the Manager's evaluation was cancelled, so it never replied; log: {}",
        log.path.display()
    );
    // A retry, a minute later and past it, delivers nothing of the Manager's.
    composing.fixture.at(ChronoDuration::minutes(56));
    tokio::time::sleep(QUIET).await;
    composing.fixture.at(ChronoDuration::hours(3));
    let delivered =
        composing.fixture.delivered_within(&composing.session_id, QUIET, &mut log).await;
    assert!(
        delivered.iter().all(|message| !message.contains(CONTINUE)),
        "nothing the Manager decided is delivered: {delivered:?}; log: {}",
        log.path.display()
    );
    assert_eq!(delivered.len(), 1, "only the user's answer: {delivered:?}");
}

/// The frames of `GET /api/v1/inbox/events`, one at a time.
struct InboxFrames {
    response: reqwest::Response,
    buffer: String,
}

impl InboxFrames {
    async fn connect(fixture: &Fixture) -> Self {
        let response = reqwest::Client::new()
            .get(format!("{}/api/v1/inbox/events", fixture.harness.rest_url))
            .send()
            .await
            .expect("GET /api/v1/inbox/events");
        Self {
            response,
            buffer: String::new(),
        }
    }

    /// The next frame naming an event (keep-alive comments skipped); panics
    /// when none comes within [`DUE`].
    async fn next(&mut self) -> String {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let frame = self.buffer[..end].to_string();
                self.buffer.drain(..end + 2);
                if frame.lines().any(|line| line.starts_with("event:")) {
                    return frame;
                }
                continue;
            }
            let chunk = tokio::time::timeout(DUE, self.response.chunk())
                .await
                .expect("a frame within DUE")
                .expect("a chunk")
                .expect("the stream stays open");
            self.buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
        }
    }
}

/// B35: the user sees that a Manager is composing an answer for an item.
/// While the scheduler's Manager composes, `GET /api/v1/inbox` serves the
/// item's `managerComposing` (the claimant, since when, and when the claim
/// lapses); an item no Manager composes for carries none. The inbox stream
/// tells its reader to read again when the Manager starts: a `changed` frame
/// lists the item under `claims`.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#manager-composing
/// @spec specs/REST-Service/API.md#inbox-stream
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_inbox_shows_the_manager_composing_an_item() {
    let mut log = TestLog::new("composing-visible");
    let decision = format!(r#"{{"action":"continue","message":"{CONTINUE}"}}"#);
    let scripted =
        Arc::new(ScriptedManagerLlm::new().with(ManagerSituation::HeartbeatDecision, decision));
    let llm = Arc::new(GatedLlm {
        inner: scripted.clone(),
        asked: tokio::sync::Semaphore::new(0),
        gate: tokio::sync::Semaphore::new(0),
    });
    let claims = InboxClaims::default();
    let fixture =
        Fixture::start_configured(llm.clone(), scripted, None, None, claims.clone()).await;
    let (_, item) = fixture.ended_turn().await;
    // A session with no `manager` block waits too, and no Manager composes
    // for it (B34).
    let silent = fixture.running_session().await;
    fixture
        .event(
            &silent,
            SessionEvent::session_awaiting_input("claude-stop-hook", millis(fixture.now)),
        )
        .await;
    let silent_item = fixture.item_of(&silent).await;

    let mut frames = InboxFrames::connect(&fixture).await;
    let first = frames.next().await;
    assert!(
        first.contains("event: resync"),
        "the stream starts with a resync: {first}"
    );

    fixture.at(ChronoDuration::minutes(54));
    tokio::time::timeout(DUE, llm.asked.acquire())
        .await
        .expect("the Manager is asked at the acting point")
        .expect("open")
        .forget();
    let claim = claims
        .holder(&item, millis(fixture.clock.now()))
        .expect("the scheduler holds the item while its Manager composes");
    let changed = loop {
        let frame = frames.next().await;
        log.record(format!("frame: {frame}"));
        if frame.contains("event: changed") && frame.contains(&item) {
            break frame;
        }
    };
    assert!(
        changed.contains("\"claims\"") && changed.contains("\"claim\""),
        "the Manager's start is a claim change of the item: {changed}"
    );

    let inbox = inbox_listing(&fixture).await;
    log.record(format!("inbox: {inbox}"));
    let served = |id: &str| {
        inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|served| served["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} is listed: {inbox}"))
    };
    let composed = served(&item);
    let composing = &composed["managerComposing"];
    assert_eq!(
        composing["claimant"],
        claim.claimant.as_str(),
        "the item names the Manager composing it: {composed}; log: {}",
        log.path.display()
    );
    let since: DateTime<Utc> = serde_json::from_value(composing["since"].clone()).expect("since");
    let expires: DateTime<Utc> =
        serde_json::from_value(composing["expiresAt"].clone()).expect("expiresAt");
    assert_eq!(
        since,
        fixture.now + ChronoDuration::minutes(54),
        "since the claim"
    );
    assert_eq!(
        expires,
        fixture.now + ChronoDuration::minutes(64),
        "lapsing with the claim"
    );
    let other = served(&silent_item);
    assert!(
        other.get("managerComposing").is_none(),
        "no Manager composes for the other item: {other}"
    );
    llm.gate.add_permits(1);
}

/// B35: the stop action. While the Manager composes, the user stops it
/// (`POST /api/v1/inbox/items/{itemId}/stop-manager`): the answer names the
/// claim it ended, the item stays listed with no `managerComposing`, the
/// evaluation is cancelled (the Manager never replies once the gate opens,
/// and nothing is delivered), and the item stays with the operator: hours
/// later the scheduler has not asked its Manager again, and a Manager that
/// tries to claim it is refused, naming the operator. The user may still
/// answer it. An item that is not waiting cannot be stopped.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#stop-the-managers-activity-on-an-item
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stop_action_ends_the_managers_activity_and_keeps_the_item_with_the_operator() {
    let mut log = TestLog::new("stop-manager");
    let composing = Composing::start().await;
    let manager = composing.holder().expect("premise: the Manager holds the item");

    let (status, body) = composing.stop(&composing.item, None).await;
    log.record(format!("stop: {status} {body}"));
    assert_eq!(status, 200, "the stop is taken: {body}");
    assert_eq!(body["itemId"], composing.item.as_str(), "{body}");
    assert_eq!(
        body["ended"]["claimant"],
        manager.as_str(),
        "it names the claim it ended: {body}"
    );
    let served = composing.served().await.expect("the stopped item stays listed");
    log.record(format!("served after the stop: {served}"));
    assert!(
        served.get("managerComposing").is_none(),
        "no Manager composes it any more: {served}"
    );

    composing.release_the_manager().await;
    assert!(
        composing.scripted.recorded_prompts().is_empty(),
        "the evaluation was cancelled, so the Manager never replied; log: {}",
        log.path.display()
    );
    composing.llm.gate.add_permits(4);
    for later in [
        ChronoDuration::minutes(56),
        ChronoDuration::minutes(70),
        ChronoDuration::hours(3),
    ] {
        composing.fixture.at(later);
        tokio::time::sleep(QUIET).await;
    }
    let again = tokio::time::timeout(QUIET, composing.llm.asked.acquire()).await;
    assert!(
        again.is_err(),
        "the scheduler leaves the stopped item with the operator; log: {}",
        log.path.display()
    );
    assert!(
        composing.fixture.delivered(&composing.session_id).await.is_empty(),
        "nothing of the Manager's is delivered"
    );
    let (status, held) = composing.fixture.claim(&composing.item, "campaign-manager").await;
    log.record(format!("another Manager's claim: {status} {held}"));
    assert_eq!(
        status, 409,
        "a Manager cannot take the stopped item: {held}"
    );
    assert_eq!(held["claimant"], "operator", "{held}");

    let (status, body) = composing.user_sends(None).await;
    assert_eq!(status, 200, "the user answers the stopped item: {body}");
    let delivered = composing.fixture.delivered_within(&composing.session_id, DUE, &mut log).await;
    assert_eq!(delivered.len(), 1, "{delivered:?}");
    assert!(delivered[0].contains(USER_ANSWER), "{delivered:?}");

    let (status, body) = composing.stop("no-such-session@1", None).await;
    assert_eq!(status, 404, "an item that is not waiting: {body}");
}

/// B35: the stop action is the user's. An agent's credentials (a session
/// capability token, an SDK token) are refused `403` and change nothing: the
/// Manager keeps composing. A person's UI credential (`AhUiToken`, the
/// WebUI's cookie), may stop it.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#stop-the-managers-activity-on-an-item
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stop_route_refuses_agent_credentials_and_admits_the_users() {
    let mut log = TestLog::new("stop-auth");
    let composing = Composing::start().await;
    let manager = composing.holder().expect("premise: the Manager holds the item");
    let harness = &composing.fixture.harness;
    let session_token = harness
        .sdk_tokens
        .mint_session_capability_token(&composing.session_id, &[])
        .expect("mint a session token");
    let sdk_token = harness.sdk_tokens.mint_manager_token(&composing.session_id).expect("mint");
    for authorization in [
        format!("AhSessionToken {session_token}"),
        format!("AhSdkToken {sdk_token}"),
    ] {
        let (status, body) = composing.stop(&composing.item, Some(&authorization)).await;
        log.record(format!("{authorization}: {status} {body}"));
        assert_eq!(status, 403, "an agent cannot stop the Manager: {body}");
        assert_eq!(
            composing.holder().as_deref(),
            Some(manager.as_str()),
            "the Manager keeps composing after a refused stop"
        );
    }

    let (status, body) = composing.stop(&composing.item, Some("AhUiToken ui-token")).await;
    log.record(format!("UI token: {status} {body}"));
    assert_eq!(status, 200, "the user's UI may stop the Manager: {body}");
    assert_eq!(body["ended"]["claimant"], manager.as_str(), "{body}");
    let cookie = format!(
        "cookie:{}=webui-session",
        ah_rest_server::data_auth::UI_SESSION_COOKIE
    );
    let (status, body) = composing.stop(&composing.item, Some(&cookie)).await;
    log.record(format!("WebUI cookie: {status} {body}"));
    assert_eq!(status, 200, "the WebUI may stop it, again: {body}");
    assert!(
        body.get("ended").is_none_or(serde_json::Value::is_null),
        "nothing left to end: {body}"
    );
    composing.llm.gate.add_permits(1);
}

/// B35: only the user's send wins. A send that presents an agent's
/// credential (a session capability token, or an SDK token such as a
/// Manager's) is not the user's, whatever it carries: it never takes the
/// item from the Manager composing an answer for it, so the Manager keeps
/// its claim whether the send is admitted or refused (review of FM25 S7).
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#the-users-send-wins
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_send_does_not_take_the_item_from_a_composing_manager() {
    let mut log = TestLog::new("agent-send");
    let composing = Composing::start().await;
    let manager = composing.holder().expect("premise: the Manager holds the item");
    let harness = &composing.fixture.harness;
    let session_token = harness
        .sdk_tokens
        .mint_session_capability_token(&composing.session_id, &[])
        .expect("mint a session token");
    let sdk_token = harness.sdk_tokens.mint_manager_token(&composing.session_id).expect("mint");
    for authorization in [
        format!("AhSessionToken {session_token}"),
        format!("AhSdkToken {sdk_token}"),
    ] {
        let (status, body) = composing.user_sends(Some(&authorization)).await;
        log.record(format!("{authorization}: {status} {body}"));
        assert_eq!(
            composing.holder().as_deref(),
            Some(manager.as_str()),
            "an agent's send leaves the Manager its claim ({status} {body}); log: {}",
            log.path.display()
        );
    }
    composing.llm.gate.add_permits(1);
}

/// B35: an evaluation of an item that leaves the inbox is cancelled, as for
/// the user's send (`specs/Manager-Agent.md` § The evaluation scheduler, "The
/// user's send wins": "An evaluation of an item that leaves the inbox (the
/// user typed into the terminal, or answered on another surface) is
/// cancelled the same way"). The user answers in the terminal while the
/// Manager composes: the item leaves the inbox, and the Manager's turn is
/// dropped before it replies (review of FM25 S7).
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evaluation_of_an_item_that_leaves_the_inbox_is_cancelled() {
    let mut log = TestLog::new("left-cancels");
    let composing = Composing::start().await;
    assert!(
        composing.holder().is_some(),
        "premise: the Manager holds the item"
    );
    composing
        .fixture
        .event(
            &composing.session_id,
            SessionEvent::session_resumed(
                SessionDeliverer::Human,
                composing.now_ms().saturating_add(1_000),
            ),
        )
        .await;
    let left = tokio::time::timeout(DUE, async {
        while composing.served().await.is_some() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(
        left.is_ok(),
        "premise: the resumed session's item leaves the inbox"
    );
    // The scheduler reads the inbox the change woke it for, and sees the item
    // gone, before the Manager may reply.
    tokio::time::sleep(QUIET).await;
    composing.release_the_manager().await;
    let replies = composing.scripted.recorded_prompts();
    log.record(format!(
        "Manager replies after the gate opened: {}",
        replies.len()
    ));
    assert!(
        replies.is_empty(),
        "the evaluation of the item that left was cancelled, so the Manager never replied; log: {}",
        log.path.display()
    );
}

/// B35: a user's send that fails gives the session's items back. The user's
/// empty prompt is refused `400`; it still ended the composing Manager's
/// claim and cancelled its evaluation (the send is taken before it is
/// delivered), but the operator does not keep the item: another Manager may
/// claim it at once, instead of being refused for a claim lifetime naming
/// the operator (review of FM25 S7).
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#the-users-send-wins
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_users_send_that_fails_gives_the_items_back() {
    let mut log = TestLog::new("failed-send");
    let composing = Composing::start().await;
    let manager = composing.holder().expect("premise: the Manager holds the item");
    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{}/prompt",
            composing.fixture.harness.rest_url, composing.session_id
        ))
        .json(&serde_json::json!({ "prompt": "   " }))
        .send()
        .await
        .expect("POST prompt");
    let status = response.status().as_u16();
    log.record(format!("the empty send: {status}"));
    assert_eq!(status, 400, "premise: an empty prompt is refused");
    let holder = composing.holder();
    log.record(format!("holder after the failed send: {holder:?}"));
    assert_ne!(
        holder.as_deref(),
        Some("operator"),
        "the operator does not keep the items of a failed send; log: {}",
        log.path.display()
    );
    assert_ne!(
        holder.as_deref(),
        Some(manager.as_str()),
        "the send ended the Manager's claim before it failed"
    );
    // The item is still waiting, so only the send's own cancellation stops
    // the Manager here (not the item leaving the inbox): it stays cancelled.
    composing.release_the_manager().await;
    assert!(
        composing.scripted.recorded_prompts().is_empty(),
        "the send cancelled the Manager's evaluation before it failed; log: {}",
        log.path.display()
    );
    let (status, body) = composing.fixture.claim(&composing.item, "campaign-manager").await;
    log.record(format!("another Manager's claim: {status} {body}"));
    assert_eq!(status, 200, "the item is given back: {body}");
    composing.llm.gate.add_permits(1);
}

// ---------------------------------------------------------------------------
// What the Manager did with an item (FM-AREQ55): `managerDisposition`

impl Fixture {
    /// `session_id`'s item (the item `item` when given) as `GET
    /// /api/v1/inbox` lists it once it carries a `managerDisposition`, or as
    /// it reads when `within` has passed (`Null` when there is no such item).
    async fn item_with_disposition_within(
        &self,
        session_id: &str,
        item: Option<&str>,
        within: Duration,
        log: &mut TestLog,
    ) -> serde_json::Value {
        let until = tokio::time::Instant::now() + within;
        loop {
            let inbox = inbox_listing(self).await;
            let found = inbox["items"]
                .as_array()
                .expect("items")
                .iter()
                .find(|listed| {
                    listed["session"]["id"] == session_id
                        && item.is_none_or(|item| listed["id"] == item)
                })
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            if !found["managerDisposition"].is_null() || tokio::time::Instant::now() >= until {
                log.record(format!("{session_id}'s item: {found}"));
                return found;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// The audit a scripted reframe or pass-on carries.
const AUDIT: &str =
    r#""spec_refs":["specs/Build.md#cache"],"sources":["https://example.com/caching"]"#;

/// FM-AREQ55: a pass-on ends the scheduler's work on the wait. The item is
/// left for the developer as the agent's own: nothing reaches the session
/// held on its question, the item stays listed, and `GET /api/v1/inbox`
/// serves the record on it as `managerDisposition` (`passed_on`, the time,
/// the deciding Manager, the reason, the spec references and the sources,
/// no reframed request). The wait is not re-planned, as a delivered decision
/// is not: hours past the acting bias the Manager has been asked once.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#a-sub-agents-question-answer-reframe-or-pass-on-fm-areq55
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_pass_on_is_recorded_on_the_item_and_not_planned_again() {
    let mut log = TestLog::new("pass-on");
    let fixture = Fixture::start_with(ScriptedManagerLlm::new().with(
        ManagerSituation::AnswerImplementerQuestion,
        format!(
            r#"{{"action":"pass_on","reason":"The developer decides the cache policy.",{AUDIT}}}"#
        ),
    ))
    .await;
    let (session_id, item) = fixture.held_on_question().await;

    fixture.at(ChronoDuration::minutes(54));
    let listed = fixture
        .item_with_disposition_within(&session_id, Some(&item), DUE, &mut log)
        .await;
    assert_eq!(listed["id"], item, "the item stays listed: {listed}");
    let disposition = &listed["managerDisposition"];
    assert_eq!(disposition["kind"], "passed_on", "{listed}");
    assert_eq!(
        disposition["reason"], "The developer decides the cache policy.",
        "{listed}"
    );
    assert_eq!(
        disposition["specRefs"],
        serde_json::json!(["specs/Build.md#cache"]),
        "{listed}"
    );
    assert_eq!(
        disposition["sources"],
        serde_json::json!(["https://example.com/caching"]),
        "{listed}"
    );
    assert!(
        disposition.get("reframedRequestId").is_none(),
        "only a reframe names a request: {listed}"
    );
    assert!(
        disposition["forkSessionId"].as_str().is_some_and(|id| !id.is_empty()),
        "the deciding Manager is named: {listed}"
    );
    let at: DateTime<Utc> =
        serde_json::from_value(disposition["at"].clone()).expect("the time it was passed on");
    assert_eq!(at, fixture.now + ChronoDuration::minutes(54), "{listed}");
    assert!(
        fixture.controller.injected_frames(&session_id).await.is_empty(),
        "nothing reaches the session held on its question"
    );

    // Past the acting bias (2 h) and well beyond: a deferral would be asked
    // again there; a pass-on is not.
    for hours in [3, 10] {
        fixture.at(ChronoDuration::hours(hours));
        tokio::time::sleep(QUIET).await;
    }
    let asked = fixture.llm.recorded_prompts().len();
    log.record(format!("asked {asked} time(s)"));
    assert_eq!(asked, 1, "a passed-on wait is not planned again");
    let listed = fixture
        .item_with_disposition_within(&session_id, Some(&item), DUE, &mut log)
        .await;
    assert_eq!(
        listed["managerDisposition"]["kind"], "passed_on",
        "the record stays on the item: {listed}"
    );
}

/// FM-AREQ55: a reframe is recorded on the original item with the request
/// the server finds reframing it (the one whose `reframes` names the item),
/// not the id the Manager's reply names, and with the Manager session that
/// raised it (the request's `sessionId`, which the server sets to the
/// Manager's own session). Nothing reaches the session, and its own
/// question stays open for the developer.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#a-sub-agents-question-answer-reframe-or-pass-on-fm-areq55
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_reframe_is_recorded_with_the_request_that_reframes_the_item() {
    use ah_domain_types::AutoAnswerCategory;
    use ah_local_db::{
        CreateFeedbackRequestParams, FeedbackRequestId, FeedbackRequestStore, FeedbackStatus,
        FeedbackType, TenantContext,
    };
    let mut log = TestLog::new("reframe");
    let fixture = Fixture::start_with(ScriptedManagerLlm::new().with(
        ManagerSituation::AnswerImplementerQuestion,
        format!(
            r#"{{"action":"reframe","reason":"The specs leave the cache policy open.","reframed_request_id":"999999",{AUDIT}}}"#
        ),
    ))
    .await;
    let (session_id, feedback) =
        fixture.parked_on_feedback(&[AutoAnswerCategory::Questions], &[]).await;
    let item = fixture.item_of(&session_id).await;

    // The fork's reframed question, as `POST /api/v1/tasks/{id}/feedback`
    // stores it for a Manager token: on the item's task, raised as the
    // Manager's session, `reframes` naming the item.
    let tenant = TenantContext::default();
    let store = FeedbackRequestStore::new(fixture.harness.db.pool(), &tenant);
    let reframed = store
        .create_reframing(
            &CreateFeedbackRequestParams {
                questions: None,
                task_id: session_id.clone(),
                feedback_type: FeedbackType::Question,
                question: "Keep the build cache across branches?".into(),
                options: None,
                attachments: None,
                context: None,
                session_id: Some("mgr-fork-reframer".into()),
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            },
            &serde_json::json!({
                "inboxItemId": item,
                "sessionId": session_id,
                "requestId": feedback.to_string(),
            }),
        )
        .await
        .expect("create the reframed question")
        .id
        .0;

    fixture.at(ChronoDuration::hours(2));
    let listed = fixture
        .item_with_disposition_within(&session_id, Some(&item), DUE, &mut log)
        .await;
    let disposition = &listed["managerDisposition"];
    assert_eq!(disposition["kind"], "reframed", "{listed}");
    assert_eq!(
        disposition["reframedRequestId"],
        reframed.to_string(),
        "the request that reframes the item, not the reply's id: {listed}"
    );
    assert_eq!(
        disposition["forkSessionId"], "mgr-fork-reframer",
        "the Manager session that raised it: {listed}"
    );
    assert_eq!(
        disposition["reason"], "The specs leave the cache policy open.",
        "{listed}"
    );
    assert_eq!(
        disposition["specRefs"],
        serde_json::json!(["specs/Build.md#cache"]),
        "{listed}"
    );
    assert_eq!(
        store
            .get(FeedbackRequestId(feedback))
            .await
            .expect("read the agent's request")
            .map(|record| record.status),
        Some(FeedbackStatus::Pending),
        "the agent's own question stays open"
    );
    assert!(
        fixture.delivered(&session_id).await.is_empty(),
        "nothing reaches the session"
    );
}

/// FM-AREQ55: a delivered answer is recorded on the item as `answered`. A
/// native TUI question is answered through its recorder, and stays listed
/// until the recorder reports the session resumed, so the record is read
/// on the item it answered.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#a-sub-agents-question-answer-reframe-or-pass-on-fm-areq55
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_an_answer_is_recorded_on_the_item() {
    use ah_domain_types::AutoAnswerCategory;
    use ah_rest_api_contract::ManagerRequest;
    let mut log = TestLog::new("answered");
    let fixture = Fixture::start_with(ScriptedManagerLlm::new().with(
        ManagerSituation::AnswerImplementerQuestion,
        format!(
            r#"{{"action":"answer_blocking_question","answer":"JWT (Recommended)","rationale":"specs/Auth.md settles it.",{AUDIT}}}"#
        ),
    ))
    .await;
    let mut request = RestHarness::sample_task_request();
    request.manager = Some(ManagerRequest {
        auto_answer: vec![AutoAnswerCategory::Questions],
        ..ManagerRequest::default()
    });
    let session_id = fixture.running_session_with(request).await;
    let frames = fixture.native_question_frames_of(&session_id, &[], &mut log).await;
    assert_eq!(
        frames,
        [InjectedFrame::ManagerQuestionAnswer(
            b"JWT (Recommended)".to_vec()
        )],
        "premise: the answer was delivered"
    );

    let listed = fixture.item_with_disposition_within(&session_id, None, DUE, &mut log).await;
    let disposition = &listed["managerDisposition"];
    assert_eq!(disposition["kind"], "answered", "{listed}");
    assert_eq!(
        disposition["reason"], "specs/Auth.md settles it.",
        "{listed}"
    );
    assert_eq!(
        disposition["sources"],
        serde_json::json!(["https://example.com/caching"]),
        "{listed}"
    );
    assert!(disposition.get("reframedRequestId").is_none(), "{listed}");
}

/// A `continue` records nothing on the item: its delivered evaluation's
/// record carries no disposition, and no read of the item serves one. The
/// twins above show the record is written and served when there is one.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#a-sub-agents-question-answer-reframe-or-pass-on-fm-areq55
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_continue_records_no_disposition() {
    let mut log = TestLog::new("continue-no-disposition");
    let fixture = Fixture::start().await;
    let (session_id, _) = fixture.ended_turn().await;

    fixture.at(ChronoDuration::minutes(54));
    let delivered = fixture.delivered_within(&session_id, DUE, &mut log).await;
    assert_eq!(delivered.len(), 1, "premise: continued: {delivered:?}");
    let until = tokio::time::Instant::now() + QUIET;
    while tokio::time::Instant::now() < until {
        let records = ah_local_db::ManagerItemEvaluations::all(fixture.harness.db.pool())
            .await
            .expect("read the scheduler's records");
        for record in records.iter().filter(|record| record.session_id == session_id) {
            assert_eq!(record.disposition, None, "{record:?}");
        }
        let inbox = inbox_listing(&fixture).await;
        for item in inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .filter(|item| item["session"]["id"] == session_id)
        {
            assert!(item["managerDisposition"].is_null(), "{item}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
