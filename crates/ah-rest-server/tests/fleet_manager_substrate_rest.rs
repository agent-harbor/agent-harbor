// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The evaluation scheduler of one server evaluates the waiting items of the
//! servers it is connected to (`specs/Manager-Agent.md` § The evaluation
//! scheduler, "Sessions on other servers"; `specs/Inbox-Prioritization.md`
//! § A fleet's inbox through the local daemon; milestone FM25 S2).
//!
//! Two real REST servers, each over its own real (in-memory SQLite)
//! database: a hub (B) holding a waiting session, and a daemon (A) whose
//! evaluation scheduler runs and whose fleet is the hub. The daemon reads the
//! hub over real HTTP with the real REST client: its merged inbox, the
//! session's history, and the claim routes.
//!
//! What stands in, and why:
//!
//! - The daemon's connection to the hub is a small `FleetUpstream` holding a
//!   `RestClient` for the hub's URL, in place of the workstation runtime's
//!   connection pool (`ah_server`'s `UpstreamBroker`), as in
//!   `inbox_fleet_merge_rest.rs`: the pool is built from an enrolled
//!   `[servers.<name>]` catalog none of which this test reads, and each
//!   method makes the same request through the same `RestClient` method the
//!   pool's does.
//! - The Manager LLM is a `ScriptedManagerLlm` behind a gate, so the test
//!   can look at the hub's claim while the Manager decides; no provider is
//!   called, and the decision's text is not under test.
//! - The runtime backend of both servers is `TestTaskController`, which
//!   records what a live session receives instead of running an agent.
//! - Time is one `ManualWarmthClock` both servers run by, so the acting point
//!   54 minutes after the park passes without waiting, and a claim's
//!   lifetime is measured on the same time line on both.
//!
//! @tag inbox-prioritization
//! @spec specs/Manager-Agent.md#the-evaluation-scheduler

mod common;

use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

use ah_manager_agent::decision::{ManagerSituation, ScriptedManagerLlm};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, DIRECT_SESSION_ORIGIN_HEADER, DirectSessionRegistration,
    ExecutorInventory, FleetServer, InboxClaimOutcome, InboxResponse, ManagerRequest, Session,
    SessionAgentQuestionKind, SessionEvent, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::cache_warmth::{ManualWarmthClock, WarmthClock as _};
use ah_rest_server::config::AcpConfig;
use ah_rest_server::evaluation_scheduler::ManagerEvaluationSetup;
use ah_rest_server::fleet_upstream::{FleetUpstream, FleetUpstreamError};
use ah_rest_server::inbox_claims::InboxClaims;
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::test_controller::{InjectedFrame, TestTaskController};
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use common::rest_harness::RestHarness;

/// How long a positive check waits for what is due.
const DUE: Duration = Duration::from_secs(10);

/// The daemon's fleet poll: how often it reads its connected servers'
/// inboxes again when nothing of its own changed.
const FLEET_POLL: Duration = Duration::from_secs(15);

/// How long a negative check waits for what must not come.
const QUIET: Duration = Duration::from_millis(750);

/// The hub's name in the daemon's catalog.
const HUB: &str = "hub";

/// What the agent on the hub said before it asked: the history the Manager
/// must be shown, read from the hub.
const HUB_THOUGHT: &str = "I read auth.rs: sessions use cookies today";

/// The question the hub's session waits on.
const HUB_QUESTION: &str = "Which authentication method should I implement?";

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-fleet-manager-substrate-rest-{name}-{}.log",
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
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn millis(at: DateTime<Utc>) -> u64 {
    u64::try_from(at.timestamp_millis()).expect("positive time")
}

/// The daemon's connection to the hub (see the module docs for why this
/// stands in for the connection pool).
struct OneServer {
    name: String,
    url: String,
    /// While set, the hub's inbox cannot be read (the hub is degraded for
    /// the daemon); its other routes still answer.
    inbox_down: Arc<std::sync::atomic::AtomicBool>,
    /// How many claim releases the daemon sent the hub.
    releases: Arc<std::sync::atomic::AtomicUsize>,
}

impl OneServer {
    fn client(&self, server: &str) -> Result<ah_rest_client::RestClient, FleetUpstreamError> {
        if server != self.name {
            return Err(FleetUpstreamError::UnknownServer(server.to_string()));
        }
        ah_rest_client::RestClient::from_url(&self.url, Default::default())
            .map_err(|error| unavailable(server, error))
    }
}

fn unavailable(server: &str, error: impl std::fmt::Display) -> FleetUpstreamError {
    FleetUpstreamError::Unavailable {
        server: server.to_string(),
        detail: error.to_string(),
    }
}

#[async_trait]
impl FleetUpstream for OneServer {
    fn servers(&self) -> Vec<FleetServer> {
        vec![FleetServer {
            name: self.name.clone(),
            url: self.url.clone(),
            state: "online".to_string(),
        }]
    }

    async fn executors(&self, server: &str) -> Result<ExecutorInventory, FleetUpstreamError> {
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    async fn create_task(
        &self,
        server: &str,
        _request: &CreateTaskRequest,
    ) -> Result<CreateTaskResponse, FleetUpstreamError> {
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    async fn session(&self, server: &str, session_id: &str) -> Result<Session, FleetUpstreamError> {
        self.client(server)?
            .get_session(session_id)
            .await
            .map_err(|error| unavailable(server, error))
    }

    async fn inbox(&self, server: &str) -> Result<InboxResponse, FleetUpstreamError> {
        if self.inbox_down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(unavailable(server, "the hub's inbox is down"));
        }
        self.client(server)?
            .get_inbox()
            .await
            .map_err(|error| unavailable(server, error))
    }

    async fn session_history(
        &self,
        server: &str,
        session_id: &str,
    ) -> Result<Vec<SessionEvent>, FleetUpstreamError> {
        self.client(server)?
            .get_session_history_events(session_id, None)
            .await
            .map_err(|error| unavailable(server, error))
    }

    async fn claim_item(
        &self,
        server: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<InboxClaimOutcome, FleetUpstreamError> {
        self.client(server)?
            .claim_inbox_item(item_id, claimant)
            .await
            .map_err(|error| unavailable(server, error))
    }

    async fn release_item_claim(
        &self,
        server: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<(), FleetUpstreamError> {
        let released = self
            .client(server)?
            .release_inbox_item_claim(item_id, claimant)
            .await
            .map_err(|error| unavailable(server, error));
        self.releases.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        released
    }
}

/// A Manager LLM that answers as its script says, but only once the test
/// lets it, so the test can act while the Manager decides.
struct GatedLlm {
    inner: Arc<ScriptedManagerLlm>,
    /// A permit per prompt received.
    asked: tokio::sync::Semaphore,
    /// A permit per prompt allowed to answer.
    gate: tokio::sync::Semaphore,
}

#[async_trait]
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

fn config(claims: InboxClaims) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        api_key: None,
        inbox_claims: claims,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind address"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    }
}

/// The hub (B), the daemon (A) and what the test reads of them.
struct Fleet {
    hub: RestHarness,
    hub_controller: Arc<TestTaskController>,
    hub_claims: InboxClaims,
    daemon: RestHarness,
    daemon_controller: Arc<TestTaskController>,
    clock: Arc<ManualWarmthClock>,
    llm: Arc<GatedLlm>,
    scripted: Arc<ScriptedManagerLlm>,
    /// The daemon scheduler's claimant, on the wire.
    claimant: String,
    now: DateTime<Utc>,
    /// See [`OneServer::inbox_down`].
    hub_inbox_down: Arc<std::sync::atomic::AtomicBool>,
    /// See [`OneServer::releases`].
    hub_releases: Arc<std::sync::atomic::AtomicUsize>,
}

/// The hub, holding what `prepare` puts on it before the daemon starts, so
/// the daemon scheduler's first read of its fleet sees it.
async fn hub(
    clock: &Arc<ManualWarmthClock>,
    claims: InboxClaims,
) -> (RestHarness, Arc<TestTaskController>) {
    let controller = Arc::new(TestTaskController::new());
    let hub = RestHarness::start_with_config(controller.clone(), config(claims)).await;
    hub.cache_warmth.use_clock(clock.clone());
    (hub, controller)
}

/// The daemon over its own database, its fleet the hub, its scheduler
/// deciding with `scripted` behind a shut gate. Its claims last
/// `claims`'s lifetime.
async fn daemon(
    hub: RestHarness,
    hub_controller: Arc<TestTaskController>,
    hub_claims: InboxClaims,
    clock: Arc<ManualWarmthClock>,
    now: DateTime<Utc>,
    scripted: ScriptedManagerLlm,
) -> Fleet {
    let scripted = Arc::new(scripted);
    let llm = Arc::new(GatedLlm {
        inner: scripted.clone(),
        asked: tokio::sync::Semaphore::new(0),
        gate: tokio::sync::Semaphore::new(0),
    });
    let setup = ManagerEvaluationSetup::new(llm.clone());
    let claimant = setup.claimant.wire();
    let daemon_config = config(InboxClaims::default());
    daemon_config.manager_evaluation.install(setup);
    let hub_inbox_down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hub_releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    daemon_config.fleet_upstream.install(Arc::new(OneServer {
        name: HUB.to_string(),
        url: hub.rest_url.clone(),
        inbox_down: hub_inbox_down.clone(),
        releases: hub_releases.clone(),
    }));
    let daemon_controller = Arc::new(TestTaskController::new());
    let daemon = RestHarness::start_with_config(daemon_controller.clone(), daemon_config).await;
    daemon.cache_warmth.use_clock(clock.clone());
    // The harness installs the test clock after the server started, so the
    // scheduler's first read may have planned on the wall clock. An item of a
    // connected server changes nothing on the daemon, which reads its fleet
    // again on its own every 15 s of real time. A viewing heartbeat for a
    // session of the daemon's own wakes the scheduler now, to read and plan
    // on the test clock. The session never waits, so it is never an item and
    // the heartbeat holds nothing.
    let idle = running(&daemon, &RestHarness::sample_task_request()).await;
    let viewed = reqwest::Client::new()
        .put(format!(
            "{}/api/v1/sessions/{idle}/viewing",
            daemon.rest_url
        ))
        .send()
        .await
        .expect("PUT viewing");
    assert_eq!(viewed.status().as_u16(), 204, "the heartbeat is taken");
    Fleet {
        hub,
        hub_controller,
        hub_claims,
        daemon,
        daemon_controller,
        clock,
        llm,
        scripted,
        claimant,
        now,
        hub_inbox_down,
        hub_releases,
    }
}

/// A Manager that answers questions and continues ended turns.
fn answering() -> ScriptedManagerLlm {
    ScriptedManagerLlm::new()
        .with(
            ManagerSituation::AnswerImplementerQuestion,
            r#"{"action":"answer_blocking_question","answer":"JWT (Recommended)"}"#,
        )
        .with(
            ManagerSituation::HeartbeatDecision,
            r#"{"action":"continue","message":"please continue"}"#,
        )
}

/// A running session on `harness` that consents to answered questions
/// (`--auto-answer questions`), whose agent said [`HUB_THOUGHT`] and then
/// parked at `at` on [`HUB_QUESTION`] under a tool-use id. Returns the
/// session and its item's id.
async fn consenting_question(harness: &RestHarness, at: DateTime<Utc>) -> (String, String) {
    let mut request = RestHarness::sample_task_request();
    request.manager = Some(ManagerRequest {
        auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
        ..ManagerRequest::default()
    });
    let session_id = running(harness, &request).await;
    let at_ms = millis(at);
    let tool_use = "toolu_01HubQuestion";
    for event in [
        SessionEvent::thought(HUB_THOUGHT.to_string(), None, at_ms - 1_000),
        SessionEvent::agent_question(
            tool_use,
            SessionAgentQuestionKind::SingleChoice,
            HUB_QUESTION,
            &[],
            at_ms,
        ),
        SessionEvent::session_awaiting_input(tool_use, at_ms),
    ] {
        harness
            .session_store
            .add_session_event(&session_id, event)
            .await
            .expect("event");
    }
    let item = format!("{session_id}@{at_ms}");
    (session_id, item)
}

/// A new session of `request` on `harness`, running.
async fn running(harness: &RestHarness, request: &CreateTaskRequest) -> String {
    let session_id = harness
        .session_store
        .create_session(request)
        .await
        .expect("create session")
        .into_iter()
        .next()
        .expect("one session");
    harness.set_session_status(&session_id, SessionStatus::Running).await;
    session_id
}

impl Fleet {
    /// Move both servers' clock to `after` past the fixture's now.
    fn at(&self, after: ChronoDuration) {
        self.clock.set(self.now + after);
    }

    fn now_ms(&self) -> u64 {
        millis(self.clock.now())
    }

    /// The hub's live claim on `item`, as its claimant and expiry.
    fn hub_claim(&self, item: &str) -> Option<(String, u64)> {
        self.hub_claims
            .holder(item, self.now_ms())
            .map(|claim| (claim.claimant, claim.expires_at_ms))
    }

    /// Wait until the Manager is asked once more; panics after [`DUE`].
    async fn asked(&self) {
        tokio::time::timeout(DUE, self.llm.asked.acquire())
            .await
            .expect("the Manager is asked")
            .expect("open")
            .forget();
    }

    /// The hub's claim on `item` once `done` holds of it, or as it reads
    /// after [`DUE`].
    async fn hub_claim_once(
        &self,
        item: &str,
        done: impl Fn(&Option<(String, u64)>) -> bool,
    ) -> Option<(String, u64)> {
        let until = tokio::time::Instant::now() + DUE;
        loop {
            let claim = self.hub_claim(item);
            if done(&claim) || tokio::time::Instant::now() >= until {
                return claim;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// `POST /api/v1/inbox/items/{item}/claim` on the hub as `claimant`.
    async fn claim_on_hub(&self, item: &str, claimant: &str) -> (u16, serde_json::Value) {
        let response = reqwest::Client::new()
            .post(format!(
                "{}/api/v1/inbox/items/{item}/claim",
                self.hub.rest_url
            ))
            .json(&serde_json::json!({ "claimant": claimant }))
            .send()
            .await
            .expect("POST claim");
        let status = response.status().as_u16();
        (
            status,
            response.json().await.unwrap_or(serde_json::Value::Null),
        )
    }

    /// The frames `controller` received for `session_id`.
    async fn frames(controller: &TestTaskController, session_id: &str) -> Vec<InjectedFrame> {
        controller.injected_frames(session_id).await
    }
}

/// A scheduler on the daemon (A), whose fleet is the hub (B), evaluates the
/// hub's waiting item from its merged inbox. It claims the item **on the
/// hub**, under its own per-server claimant, and holds that claim while its
/// Manager decides; it shows the Manager the hub's history of the session
/// and decides under the consent the hub's `manager` block grants
/// (`answer_blocking=true`, which a session without a block does not get).
/// When the evaluation ends it releases its claim on the hub. Delivery to
/// another server is not built yet (FM25 S3), so nothing reaches either
/// server's sessions: the daemon does not deliver a remote decision
/// locally, and does not pretend it delivered.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_daemons_scheduler_claims_a_hub_item_on_the_hub() {
    let mut log = TestLog::new("claims-on-hub");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::default();
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let (hub_session, item) = consenting_question(&hub, now).await;
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;
    assert!(
        fleet.claimant.starts_with("evaluation-scheduler:")
            && fleet.claimant.len() > "evaluation-scheduler:".len(),
        "the claimant names its server: {}",
        fleet.claimant
    );

    // Nothing before the acting point, 54 minutes after the park.
    fleet.at(ChronoDuration::minutes(54) - ChronoDuration::seconds(1));
    let early = tokio::time::timeout(QUIET, fleet.llm.asked.acquire()).await;
    assert!(early.is_err(), "the hub's item is not evaluated early");
    assert_eq!(fleet.hub_claim(&item), None, "and not claimed early");

    fleet.at(ChronoDuration::minutes(54));
    fleet.asked().await;
    let claim = fleet.hub_claim(&item);
    log.record(format!("hub claim while the Manager decides: {claim:?}"));
    assert_eq!(
        claim.as_ref().map(|(claimant, _)| claimant.as_str()),
        Some(fleet.claimant.as_str()),
        "the item is claimed on the hub, under the daemon's claimant; log: {}",
        log.path.display()
    );
    let (status, held) = fleet.claim_on_hub(&item, "another-manager").await;
    log.record(format!("another manager on the hub: {status} {held}"));
    assert_eq!(status, 409, "the hub refuses a second Manager: {held}");
    assert_eq!(held["claimant"], fleet.claimant.as_str());

    fleet.llm.gate.add_permits(1);
    let released = fleet.hub_claim_once(&item, Option::is_none).await;
    assert_eq!(
        released, None,
        "the evaluation's end releases its claim on the hub"
    );

    let prompts = fleet.scripted.recorded_prompts();
    log.record(format!("prompts: {prompts:#?}"));
    assert_eq!(prompts.len(), 1, "one evaluation: {prompts:?}");
    let (situation, prompt) = &prompts[0];
    assert_eq!(*situation, ManagerSituation::AnswerImplementerQuestion);
    assert!(
        prompt.contains(HUB_QUESTION),
        "the Manager is shown the hub's question; log: {}",
        log.path.display()
    );
    assert!(
        prompt.contains(HUB_THOUGHT),
        "the Manager is shown the hub's history of the session; log: {}",
        log.path.display()
    );
    assert!(
        prompt.contains("answer_blocking=true"),
        "the Manager decides under the hub's manager block; log: {}",
        log.path.display()
    );

    // S2 does not deliver to another server: nothing reaches the hub's
    // session, and the daemon delivers nothing of it locally.
    tokio::time::sleep(QUIET).await;
    assert!(
        Fleet::frames(&fleet.hub_controller, &hub_session).await.is_empty(),
        "no delivery to the hub's session before S3"
    );
    assert!(
        Fleet::frames(&fleet.daemon_controller, &hub_session).await.is_empty(),
        "the daemon never delivers a remote item locally"
    );

    // The decision was made, so the point is used up, as for a deferral: an
    // evaluation that did not decide would be retried a minute later.
    fleet.at(ChronoDuration::minutes(56));
    let again = tokio::time::timeout(QUIET * 2, fleet.llm.asked.acquire()).await;
    assert!(
        again.is_err(),
        "a decided item of another server is not evaluated again a minute later; log: {}",
        log.path.display()
    );
}

/// The negative control. An item the hub holds claimed by another Manager is
/// passed over: the daemon's Manager is never asked about it and the hub's
/// claim stands. The daemon's own direct session, which the hub also lists
/// under the same item id, is evaluated once, as the daemon's own item: it
/// is continued on the daemon, and nothing of it is claimed on the hub.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_daemons_scheduler_passes_over_an_item_the_hub_holds_claimed() {
    let mut log = TestLog::new("passes-over-claimed");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    // The other Manager's claim outlives the acting point.
    let hub_claims = InboxClaims::with_lifetime(Duration::from_secs(4 * 60 * 60));
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let (_, claimed_item) = consenting_question(&hub, now).await;
    hub_claims
        .claim(&claimed_item, "campaign-manager", millis(now))
        .expect("claimed");

    // The daemon's own session, parked at the end of its turn, which the
    // daemon registered with the hub as a direct session: the hub lists it
    // under the same item id, from the same park.
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;
    let own = running(&fleet.daemon, &RestHarness::sample_task_request()).await;
    let parked = SessionEvent::session_awaiting_input("claude-stop-hook", millis(now));
    let registered = reqwest::Client::new()
        .put(format!(
            "{}/api/v1/sessions/{own}/direct",
            fleet.hub.rest_url
        ))
        .header(DIRECT_SESSION_ORIGIN_HEADER, "daemon-a-device")
        .json(&DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        })
        .send()
        .await
        .expect("PUT direct");
    assert!(registered.status().is_success(), "{}", registered.status());
    fleet
        .hub
        .session_store
        .add_session_event(&own, parked.clone())
        .await
        .expect("hub park");
    fleet
        .daemon
        .session_store
        .add_session_event(&own, parked)
        .await
        .expect("own park");
    let own_item = format!("{own}@{}", millis(now));
    let hub_inbox: serde_json::Value = reqwest::Client::new()
        .get(format!("{}/api/v1/inbox", fleet.hub.rest_url))
        .send()
        .await
        .expect("hub inbox")
        .json()
        .await
        .expect("JSON");
    log.record(format!("hub inbox: {hub_inbox}"));
    assert!(
        hub_inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|item| item["id"] == own_item),
        "precondition: the hub lists the daemon's session under the same id: {hub_inbox}"
    );

    fleet.llm.gate.add_permits(4);
    fleet.at(ChronoDuration::minutes(54));
    fleet.asked().await;
    let until = tokio::time::Instant::now() + DUE;
    let delivered = loop {
        let frames = Fleet::frames(&fleet.daemon_controller, &own).await;
        if !frames.is_empty() || tokio::time::Instant::now() >= until {
            break frames;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    log.record(format!("delivered to the daemon's session: {delivered:?}"));
    assert_eq!(
        delivered.len(),
        1,
        "the daemon's own session is continued on the daemon; log: {}",
        log.path.display()
    );
    // Past the retry of anything that did not decide.
    fleet.at(ChronoDuration::minutes(56));
    tokio::time::sleep(QUIET).await;

    let prompts = fleet.scripted.recorded_prompts();
    log.record(format!("prompts: {prompts:#?}"));
    assert_eq!(
        prompts.len(),
        1,
        "only the daemon's own item is evaluated, once; log: {}",
        log.path.display()
    );
    assert_eq!(prompts[0].0, ManagerSituation::HeartbeatDecision);
    assert_eq!(
        fleet.hub_claim(&claimed_item).map(|(claimant, _)| claimant),
        Some("campaign-manager".to_string()),
        "the hub's claim stands"
    );
    assert_eq!(
        fleet.hub_claim(&own_item),
        None,
        "nothing of the daemon's own session is claimed on the hub"
    );
    assert_eq!(
        Fleet::frames(&fleet.daemon_controller, &own).await.len(),
        1,
        "one delivery, not two"
    );
}

/// A claim taken on the owning server is a lease: while the Manager decides,
/// the scheduler renews it before it lapses on the owner, so a long
/// evaluation keeps the item, and no other Manager can take it in the
/// meantime. The hub's claims last 2 minutes, the daemon's own evaluation may
/// wait 10.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_remote_claim_is_renewed_while_the_manager_decides() {
    let mut log = TestLog::new("renewed");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::with_lifetime(Duration::from_secs(2 * 60));
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let (_, item) = consenting_question(&hub, now).await;
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;

    fleet.at(ChronoDuration::minutes(54));
    fleet.asked().await;
    let first = fleet.hub_claim(&item).expect("claimed on the hub");
    log.record(format!("first claim: {first:?}"));
    assert_eq!(first.0, fleet.claimant);

    // Halfway through the hub's lifetime the claim is renewed.
    fleet.at(ChronoDuration::minutes(55));
    let renewed = fleet
        .hub_claim_once(&item, |claim| {
            claim.as_ref().is_some_and(|(_, expires)| *expires > first.1)
        })
        .await;
    log.record(format!("renewed claim: {renewed:?}"));
    let renewed = renewed.expect("still claimed");
    assert!(
        renewed.1 > first.1,
        "the claim is renewed before it lapses; log: {}",
        log.path.display()
    );
    assert_eq!(renewed.0, fleet.claimant);

    // Past the first claim's lapse, the item is still the daemon's.
    fleet.at(ChronoDuration::minutes(56) + ChronoDuration::seconds(30));
    let (status, held) = fleet.claim_on_hub(&item, "another-manager").await;
    log.record(format!(
        "another manager past the first lapse: {status} {held}"
    ));
    assert_eq!(
        status, 409,
        "the renewed claim still refuses another Manager: {held}"
    );
    assert_eq!(held["claimant"], fleet.claimant.as_str());

    fleet.llm.gate.add_permits(1);
    let released = fleet.hub_claim_once(&item, Option::is_none).await;
    assert_eq!(released, None, "released when the evaluation ends");
}

/// A claim on the owning server that another Manager takes over while the
/// daemon's Manager decides (the owner ended the daemon's claim and gave the
/// item to someone else) is lost at its next renewal: the evaluation stops
/// without a decision, and the daemon releases only its own claim on the
/// hub, never the other Manager's. Nothing is delivered anywhere.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_remote_claim_taken_over_stops_the_evaluation_and_only_its_own_is_released() {
    let mut log = TestLog::new("taken-over");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::with_lifetime(Duration::from_secs(2 * 60));
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let (hub_session, item) = consenting_question(&hub, now).await;
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;

    fleet.at(ChronoDuration::minutes(54));
    fleet.asked().await;
    let first = fleet.hub_claim(&item).expect("claimed on the hub");
    assert_eq!(first.0, fleet.claimant);
    assert_eq!(
        fleet.hub_releases.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing released while the Manager decides"
    );

    // The hub ends the daemon's claim and another Manager takes the item.
    fleet.hub_claims.end(&item);
    fleet
        .hub_claims
        .claim(&item, "another-manager", fleet.now_ms())
        .expect("the other Manager claims the free item");

    // The renewal, halfway to the lapse, finds the item taken.
    fleet.at(ChronoDuration::minutes(55));
    let until = tokio::time::Instant::now() + DUE;
    while fleet.hub_releases.load(std::sync::atomic::Ordering::SeqCst) == 0
        && tokio::time::Instant::now() < until
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let releases = fleet.hub_releases.load(std::sync::atomic::Ordering::SeqCst);
    log.record(format!("releases sent to the hub: {releases}"));
    assert_eq!(
        releases,
        1,
        "the evaluation ends and releases its claim once; log: {}",
        log.path.display()
    );
    assert_eq!(
        fleet.hub_claim(&item).map(|(claimant, _)| claimant),
        Some("another-manager".to_string()),
        "the other Manager's claim stands; log: {}",
        log.path.display()
    );
    assert!(
        fleet.scripted.recorded_prompts().is_empty(),
        "the Manager's decision was abandoned before it was made"
    );

    // Opening the gate afterwards decides nothing: the evaluation is over.
    fleet.llm.gate.add_permits(1);
    tokio::time::sleep(QUIET).await;
    assert!(fleet.scripted.recorded_prompts().is_empty());
    assert!(Fleet::frames(&fleet.hub_controller, &hub_session).await.is_empty());
    assert!(Fleet::frames(&fleet.daemon_controller, &hub_session).await.is_empty());
}

/// While the hub's inbox cannot be read, its item is not evaluated, even
/// past its acting point: the item has not left (its timer stands), but
/// what the hub holds is unknown until the hub is read again. Once the hub
/// is read again the item is evaluated, from the timer it kept.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_degraded_servers_item_waits_until_it_is_read_again() {
    let mut log = TestLog::new("degraded");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::default();
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let (_, item) = consenting_question(&hub, now).await;
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;

    // The daemon read the hub's item, then the hub's inbox goes down.
    fleet.at(ChronoDuration::minutes(53));
    tokio::time::sleep(QUIET).await;
    fleet.hub_inbox_down.store(true, std::sync::atomic::Ordering::SeqCst);
    fleet.at(ChronoDuration::minutes(53) + ChronoDuration::seconds(30));
    tokio::time::sleep(QUIET).await;

    // Past the acting point: the clock wakes the scheduler, which reads the
    // hub degraded again.
    fleet.at(ChronoDuration::minutes(54) + ChronoDuration::seconds(1));
    let early = tokio::time::timeout(QUIET * 2, fleet.llm.asked.acquire()).await;
    log.record(format!("asked while degraded: {}", early.is_ok()));
    assert!(
        early.is_err(),
        "a degraded server's item is not evaluated; log: {}",
        log.path.display()
    );
    assert_eq!(fleet.hub_claim(&item), None, "nor claimed on the hub");

    // The hub answers again. Nothing on the daemon changes, so it is read
    // again at the daemon's fleet poll, every 15 s of real time.
    fleet.hub_inbox_down.store(false, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(FLEET_POLL + DUE, fleet.llm.asked.acquire())
        .await
        .expect("the Manager is asked once the hub is read again")
        .expect("open")
        .forget();
    assert_eq!(
        fleet.hub_claim(&item).map(|(claimant, _)| claimant),
        Some(fleet.claimant.clone()),
        "read again, the item is evaluated and claimed on the hub"
    );
    fleet.llm.gate.add_permits(1);
    let released = fleet.hub_claim_once(&item, Option::is_none).await;
    assert_eq!(released, None);
}
