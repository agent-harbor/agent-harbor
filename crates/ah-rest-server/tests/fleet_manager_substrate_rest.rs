// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The evaluation scheduler of one server evaluates the waiting items of the
//! servers it is connected to (`specs/Manager-Agent.md` § The evaluation
//! scheduler, "Sessions on other servers"; `specs/Inbox-Prioritization.md`
//! § A fleet's inbox through the local daemon; milestone FM25 S2 and S3).
//!
//! Two real REST servers, each over its own real (in-memory SQLite)
//! database: a hub (B) holding a waiting session, and a daemon (A) whose
//! evaluation scheduler runs and whose fleet is the hub. The daemon reads the
//! hub over real HTTP with the real REST client: its merged inbox, the
//! session's history, and the claim routes; it sends its decisions to the
//! hub's `POST /api/v1/sessions/{id}/manager-decision`, and a prompt for a
//! hub session to the hub's prompt route (FM25 S3).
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
    ExecutorInventory, FleetServer, InboxClaimOutcome, InboxResponse, ManagerDecisionAnswer,
    ManagerDecisionDelivery, ManagerRequest, Session, SessionAgentQuestionKind, SessionDeliverer,
    SessionEvent, SessionPromptRequest, SessionPromptResponse, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::cache_warmth::{ManualWarmthClock, WarmthClock as _};
use ah_rest_server::config::AcpConfig;
use ah_rest_server::evaluation_scheduler::ManagerEvaluationSetup;
use ah_rest_server::fleet_upstream::{FleetSession, FleetUpstream, FleetUpstreamError};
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
    /// The hub's sessions the daemon's lifecycle index lists, which is how
    /// the daemon finds the server of a fleet session it is asked about.
    listed: Arc<std::sync::Mutex<Vec<FleetSession>>>,
    /// When set, the next decision the daemon sends finds its claim on the
    /// hub lapsed and taken by this claimant: the connection releases the
    /// daemon's claim and claims the item as this one first, once. It is
    /// the race of a claim lapsing between the scheduler's check before
    /// delivery and the delivery itself.
    taken_before_delivery: Arc<std::sync::Mutex<Option<String>>>,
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

    fn sessions(&self) -> Vec<FleetSession> {
        self.listed.lock().expect("listed").clone()
    }

    async fn deliver_manager_decision(
        &self,
        server: &str,
        session_id: &str,
        delivery: &ManagerDecisionDelivery,
    ) -> Result<ManagerDecisionAnswer, FleetUpstreamError> {
        let client = self.client(server)?;
        let taker = self.taken_before_delivery.lock().expect("taker").take();
        if let Some(taker) = taker {
            client
                .release_inbox_item_claim(&delivery.item_id, &delivery.claimant)
                .await
                .map_err(|error| unavailable(server, error))?;
            client
                .claim_inbox_item(&delivery.item_id, &taker)
                .await
                .map_err(|error| unavailable(server, error))?;
        }
        client
            .deliver_manager_decision(session_id, delivery)
            .await
            .map_err(|error| refused_or_unavailable(server, error))
    }

    async fn prompt_session(
        &self,
        server: &str,
        session_id: &str,
        request: &SessionPromptRequest,
    ) -> Result<SessionPromptResponse, FleetUpstreamError> {
        self.client(server)?
            .prompt_session(session_id, request)
            .await
            .map_err(|error| refused_or_unavailable(server, error))
    }
    async fn stop_manager(
        &self,
        server: &str,
        item_id: &str,
    ) -> Result<ah_rest_api_contract::InboxManagerStopped, FleetUpstreamError> {
        self.client(server)?
            .stop_inbox_item_manager(item_id)
            .await
            .map_err(|error| refused_or_unavailable(server, error))
    }
}

/// A server's refusal as the connection pool reports it (its status and
/// problem document), any other failure as an unreachable server.
fn refused_or_unavailable(
    server: &str,
    error: ah_rest_client::RestClientError,
) -> FleetUpstreamError {
    match error {
        ah_rest_client::RestClientError::ServerError { status, details } => {
            FleetUpstreamError::Refused {
                server: server.to_string(),
                status: status.as_u16(),
                problem: details,
            }
        }
        other => unavailable(server, other),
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
    /// See [`OneServer::listed`].
    hub_listed: Arc<std::sync::Mutex<Vec<FleetSession>>>,
    /// See [`OneServer::taken_before_delivery`].
    hub_taken_before_delivery: Arc<std::sync::Mutex<Option<String>>>,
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
    daemon_joining(
        hub,
        hub_controller,
        hub_claims,
        clock,
        now,
        scripted,
        Join::AtStart,
    )
    .await
}

/// When the daemon's connection to the hub joins its fleet.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Join {
    /// Before the daemon's server starts.
    AtStart,
    /// After the server started and its scheduler read its inbox with no
    /// server connected: the daemon's hub connection comes up after the
    /// scheduler starts.
    AfterStart,
}

async fn daemon_joining(
    hub: RestHarness,
    hub_controller: Arc<TestTaskController>,
    hub_claims: InboxClaims,
    clock: Arc<ManualWarmthClock>,
    now: DateTime<Utc>,
    scripted: ScriptedManagerLlm,
    join: Join,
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
    let hub_listed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hub_taken_before_delivery = Arc::new(std::sync::Mutex::new(None));
    let upstream: Arc<OneServer> = Arc::new(OneServer {
        name: HUB.to_string(),
        url: hub.rest_url.clone(),
        inbox_down: hub_inbox_down.clone(),
        releases: hub_releases.clone(),
        listed: hub_listed.clone(),
        taken_before_delivery: hub_taken_before_delivery.clone(),
    });
    let slot = daemon_config.fleet_upstream.clone();
    if join == Join::AtStart {
        slot.install(upstream.clone());
    }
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
    if join == Join::AfterStart {
        // Let the woken scheduler finish its read with no server connected,
        // then connect the hub without waking it.
        tokio::time::sleep(QUIET).await;
        slot.install(upstream);
    }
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
        hub_listed,
        hub_taken_before_delivery,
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
    question(
        harness,
        at,
        Some(ManagerRequest {
            auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
            ..ManagerRequest::default()
        }),
    )
    .await
}

/// [`consenting_question`] for a session whose `manager` block is
/// `manager`: none is a session launched without `--auto-answer`, which
/// consents to nothing.
async fn question(
    harness: &RestHarness,
    at: DateTime<Utc>,
    manager: Option<ManagerRequest>,
) -> (String, String) {
    let mut request = RestHarness::sample_task_request();
    request.manager = manager;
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
/// (`answer_blocking=true`, which a session without a block does not get),
/// which it reads from the hub's session (`GET /api/v1/sessions/{id}`) when
/// it evaluates the item: the hub's inbox item does not carry it.
/// When the evaluation ends it releases its claim on the hub. The decision
/// reaches the hub's session through the hub (FM25 S3), never the daemon's
/// own sessions: the daemon does not deliver a remote decision locally.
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
    // The hub's inbox serves the session's `manager` block from its roster
    // (a polled read never queries the sessions for it, HHP-M3), the same
    // block its session serves; the daemon's scheduler evaluates the item
    // under it.
    let client = reqwest::Client::new();
    let inbox: serde_json::Value = client
        .get(format!("{}/api/v1/inbox", hub.rest_url))
        .send()
        .await
        .expect("GET inbox")
        .json()
        .await
        .expect("inbox JSON");
    let served = inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|served| served["id"] == item.as_str())
        .expect("premise: the hub lists the item")
        .clone();
    log.record(format!("the hub's item: {served}"));
    assert!(
        served["manager"].is_object(),
        "the hub's inbox item carries its session's manager block: {served}"
    );
    let session: serde_json::Value = client
        .get(format!("{}/api/v1/sessions/{hub_session}", hub.rest_url))
        .send()
        .await
        .expect("GET session")
        .json()
        .await
        .expect("session JSON");
    assert_eq!(
        session["manager"], served["manager"],
        "the hub's session carries the same manager block: {session}"
    );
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

    // The decision goes to the hub, which delivers it (S3); the daemon
    // delivers nothing of it locally.
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        Fleet::frames(&fleet.hub_controller, &hub_session).await,
        [InjectedFrame::ManagerQuestionAnswer(
            b"JWT (Recommended)".to_vec()
        )],
        "the hub delivers the daemon's decision to its session; log: {}",
        log.path.display()
    );
    assert!(
        Fleet::frames(&fleet.daemon_controller, &hub_session).await.is_empty(),
        "the daemon never delivers a remote item locally"
    );

    // The decision was delivered, so the point is used up: an evaluation
    // that did not decide would be retried a minute later.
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
    // It consents (`--auto-answer questions`): a session with no block gets
    // no `continue` (B34).
    let mut own_request = RestHarness::sample_task_request();
    own_request.manager = Some(ManagerRequest {
        auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
        ..ManagerRequest::default()
    });
    let own = running(&fleet.daemon, &own_request).await;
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

/// The tool-use id [`question`] parks its session under.
const PARKED_ON: &str = "toolu_01HubQuestion";

/// A decision answering `item` (parked on [`PARKED_ON`]) for `claimant`.
fn answer_decision(item: &str, claimant: &str, operation_id: Option<&str>) -> serde_json::Value {
    let mut body = serde_json::json!({
        "itemId": item,
        "requestId": PARKED_ON,
        "kind": "blocked_question",
        "action": {"action": "answer_blocking_question", "answer": "JWT (Recommended)"},
        "claimant": claimant,
    });
    if let Some(operation_id) = operation_id {
        body["operationId"] = serde_json::Value::String(operation_id.to_string());
    }
    body
}

/// `POST /api/v1/sessions/{session}/manager-decision` on `harness` with
/// `body`, with `authorization` when given.
async fn send_decision(
    harness: &RestHarness,
    session: &str,
    body: &serde_json::Value,
    authorization: Option<&str>,
) -> (u16, serde_json::Value) {
    let mut request = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session}/manager-decision",
            harness.rest_url
        ))
        .json(body);
    if let Some(authorization) = authorization {
        request = request.header("authorization", authorization);
    }
    let response = request.send().await.expect("POST manager-decision");
    let status = response.status().as_u16();
    (
        status,
        response.json().await.unwrap_or(serde_json::Value::Null),
    )
}

/// `POST /api/v1/inbox/items/{item}/claim` on `harness` as `claimant`.
async fn claim_on(harness: &RestHarness, item: &str, claimant: &str) -> u16 {
    reqwest::Client::new()
        .post(format!(
            "{}/api/v1/inbox/items/{item}/claim",
            harness.rest_url
        ))
        .json(&serde_json::json!({ "claimant": claimant }))
        .send()
        .await
        .expect("POST claim")
        .status()
        .as_u16()
}

/// The ids `harness`'s inbox lists.
async fn inbox_ids(harness: &RestHarness) -> Vec<String> {
    let inbox: serde_json::Value = reqwest::Client::new()
        .get(format!("{}/api/v1/inbox", harness.rest_url))
        .send()
        .await
        .expect("GET inbox")
        .json()
        .await
        .expect("inbox JSON");
    inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_string))
        .collect()
}

/// What `controller` received for `session_id` once something did, or
/// after [`DUE`].
async fn frames_once(controller: &TestTaskController, session_id: &str) -> Vec<InjectedFrame> {
    let until = tokio::time::Instant::now() + DUE;
    loop {
        let frames = controller.injected_frames(session_id).await;
        if !frames.is_empty() || tokio::time::Instant::now() >= until {
            return frames;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The Manager's answer as the recorder's question pipe receives it.
fn the_answer() -> Vec<InjectedFrame> {
    vec![InjectedFrame::ManagerQuestionAnswer(
        b"JWT (Recommended)".to_vec(),
    )]
}

/// B34 (operator decision, 2026-11-26, relayed by fm-mgr) for another
/// server's item. The daemon's scheduler reads the hub's session's consent
/// before it claims or evaluates the item; a session on the hub with no
/// `manager` block is never handed to the daemon's Manager: the Manager is
/// not asked about it, nothing claims it on the hub, and nothing is
/// delivered, over hours of simulated time past its acting point. Its twin,
/// a consenting session on the hub that parked at the same moment, is
/// answered at the acting point, so the daemon read the hub and the silent
/// item was due.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_remote_item_without_consent_is_never_handed_to_the_manager() {
    let mut log = TestLog::new("remote-no-consent");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::default();
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let (silent, silent_item) = question(&hub, now, None).await;
    let (consenting, _) = consenting_question(&hub, now).await;
    log.record(format!(
        "silent {silent} ({silent_item}), consenting {consenting}"
    ));
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;

    fleet.at(ChronoDuration::minutes(54));
    fleet.asked().await;
    assert_eq!(
        fleet.hub_claim(&silent_item),
        None,
        "the silent session's item is not claimed on the hub"
    );
    fleet.llm.gate.add_permits(1);
    assert_eq!(
        frames_once(&fleet.hub_controller, &consenting).await,
        the_answer(),
        "the consenting session is answered; log: {}",
        log.path.display()
    );
    // Past the retry of an evaluation that did not decide (a minute), and
    // past every later point of the elapsed schedule.
    for minutes in [55, 56, 58, 61, 121, 181, 300] {
        fleet.at(ChronoDuration::minutes(minutes));
        let asked = tokio::time::timeout(QUIET / 2, fleet.llm.asked.acquire()).await;
        assert!(
            asked.is_err(),
            "the Manager is never asked about the silent session (at {minutes} min); log: {}",
            log.path.display()
        );
        assert_eq!(
            fleet.hub_claim(&silent_item),
            None,
            "nothing claims the silent item on the hub (at {minutes} min)"
        );
    }
    assert_eq!(
        fleet.scripted.recorded_prompts().len(),
        1,
        "one evaluation, of the consenting session"
    );
    // Every claim the daemon takes on the hub it releases when its
    // evaluation ends: one release is the consenting session's, so the
    // silent item was never claimed, not even for an instant.
    assert_eq!(
        fleet.hub_releases.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the daemon claimed on the hub for the consenting session only; log: {}",
        log.path.display()
    );
    assert!(
        Fleet::frames(&fleet.hub_controller, &silent).await.is_empty(),
        "nothing reaches the silent session"
    );
    assert!(
        inbox_ids(&fleet.hub).await.contains(&silent_item),
        "its item stays for the operator"
    );
}

/// FM25 S3. A scheduler on the daemon (A) answers the native-TUI question of
/// a session on the hub (B): it claims the item on the hub, decides with the
/// hub's history and consent, and sends only its decision to the hub's
/// `POST /api/v1/sessions/{id}/manager-decision`. The hub, the session's
/// owner, delivers it through the session's recorder: B's task controller
/// receives the `ManagerQuestionAnswer` frame, the daemon's nothing. When
/// the recorder reports the session resumed by the Manager, the item leaves
/// the hub's inbox and the daemon's scheduler, and the Manager is not asked
/// about it again.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/REST-Service/API.md#deliver-a-manager-decision
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_daemons_manager_answers_a_native_question_of_a_fleet_session() {
    let mut log = TestLog::new("answers-fleet-question");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::default();
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let (hub_session, item) = consenting_question(&hub, now).await;
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;

    fleet.llm.gate.add_permits(1);
    fleet.at(ChronoDuration::minutes(54));
    fleet.asked().await;
    let frames = frames_once(&fleet.hub_controller, &hub_session).await;
    log.record(format!("frames on the hub: {frames:?}"));
    assert_eq!(
        frames,
        the_answer(),
        "the hub's session receives the daemon's Manager's answer through its recorder; log: {}",
        log.path.display()
    );
    assert!(
        Fleet::frames(&fleet.daemon_controller, &hub_session).await.is_empty(),
        "nothing is delivered on the daemon"
    );
    let released = fleet.hub_claim_once(&item, Option::is_none).await;
    assert_eq!(released, None, "the daemon's claim on the hub is released");

    // The recorder's question pipe drove the answer and reports the
    // session resumed by the Manager, which ends the wait.
    fleet
        .hub
        .session_store
        .add_session_event(
            &hub_session,
            SessionEvent::session_resumed(SessionDeliverer::Manager, fleet.now_ms()),
        )
        .await
        .expect("resumed");
    let ids = inbox_ids(&fleet.hub).await;
    log.record(format!("hub inbox after the answer: {ids:?}"));
    assert!(
        !ids.contains(&item),
        "the item leaves the hub's inbox: {ids:?}"
    );
    fleet.at(ChronoDuration::minutes(56));
    let again = tokio::time::timeout(QUIET * 2, fleet.llm.asked.acquire()).await;
    assert!(again.is_err(), "the Manager is not asked again");
    assert_eq!(
        Fleet::frames(&fleet.hub_controller, &hub_session).await,
        the_answer(),
        "one answer, delivered once"
    );
}

/// FM25 S4, found by the two-daemon e2e. A daemon's scheduler starts before
/// its hub connection is up, so its first read of the inbox finds no server
/// connected. A server joining later changes nothing on the daemon, which
/// must still poll the hub's inbox once it joined: the Manager is asked about
/// the hub's question within a poll of the join, with nothing of the
/// daemon's own waking the scheduler.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_daemons_scheduler_polls_a_hub_that_joined_after_it_started() {
    let mut log = TestLog::new("hub-joins-late");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::default();
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let (hub_session, item) = consenting_question(&hub, now).await;
    // Past the acting point before the hub joins: the first read that lists
    // the item finds it due.
    clock.set(now + ChronoDuration::minutes(54));
    let fleet = daemon_joining(
        hub,
        hub_controller,
        hub_claims,
        clock,
        now,
        answering(),
        Join::AfterStart,
    )
    .await;
    log.record(format!("the hub joined; item {item} of {hub_session}"));

    fleet.llm.gate.add_permits(1);
    // One period to see the join, one more at most for the read it wakes.
    let asked = tokio::time::timeout(FLEET_POLL * 2 + DUE, fleet.llm.asked.acquire()).await;
    assert!(
        asked.is_ok(),
        "the Manager is asked about the hub's item after the hub joined; log: {}",
        log.path.display()
    );
    let frames = frames_once(&fleet.hub_controller, &hub_session).await;
    log.record(format!("frames on the hub: {frames:?}"));
    assert_eq!(
        frames,
        the_answer(),
        "the hub's session receives the answer; log: {}",
        log.path.display()
    );
}

/// FM25 S3, the negative control. The owner is the authority over the claim:
/// a decision whose claimant does not hold the item's claim (no one holds
/// it, or another claimant does) is refused `409 claim_not_held`, the live
/// claim named, and nothing is delivered. A decision for a wait the session
/// is no longer in (another request) is refused `409 no_longer_waiting`.
/// The claimant that holds the claim is delivered to, once: a retry under
/// the same operation id answers the same and delivers nothing more.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#deliver-a-manager-decision
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_the_owner_refuses_a_decision_whose_claim_it_does_not_hold() {
    let mut log = TestLog::new("claim-not-held");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let (hub, hub_controller) = hub(&clock, InboxClaims::default()).await;
    let (session, item) = consenting_question(&hub, now).await;
    let mine = "evaluation-scheduler:mine";
    let theirs = "evaluation-scheduler:theirs";

    let (status, body) =
        send_decision(&hub, &session, &answer_decision(&item, mine, None), None).await;
    log.record(format!("unclaimed: {status} {body}"));
    assert_eq!(
        (status, body["code"].as_str()),
        (409, Some("claim_not_held")),
        "{body}"
    );

    assert_eq!(claim_on(&hub, &item, theirs).await, 200);
    let (status, body) =
        send_decision(&hub, &session, &answer_decision(&item, mine, None), None).await;
    log.record(format!("claimed by another: {status} {body}"));
    assert_eq!(
        (status, body["code"].as_str()),
        (409, Some("claim_not_held")),
        "{body}"
    );
    assert_eq!(
        body["claim"]["claimant"], theirs,
        "the live claim is named: {body}"
    );
    tokio::time::sleep(QUIET).await;
    assert!(
        hub_controller.injected_frames(&session).await.is_empty(),
        "nothing is delivered without the claim"
    );

    let mut other_wait = answer_decision(&item, theirs, None);
    other_wait["requestId"] = serde_json::json!("toolu_another_question");
    let (status, body) = send_decision(&hub, &session, &other_wait, None).await;
    log.record(format!("another wait: {status} {body}"));
    assert_eq!(
        (status, body["code"].as_str()),
        (409, Some("no_longer_waiting")),
        "{body}"
    );
    assert!(hub_controller.injected_frames(&session).await.is_empty());

    // The holder's decision is delivered.
    let decision = answer_decision(&item, theirs, Some("sdo-fm25-once"));
    let (status, body) = send_decision(&hub, &session, &decision, None).await;
    log.record(format!("held: {status} {body}"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["outcome"], "delivered", "{body}");
    assert_eq!(body["sessionId"], session.as_str());
    assert_eq!(body["itemId"], item.as_str());
    assert_eq!(body["operationId"], "sdo-fm25-once");
    assert_eq!(frames_once(&hub_controller, &session).await, the_answer());

    // A retry of the same delivery is answered the same, and delivers nothing.
    let (status, again) = send_decision(&hub, &session, &decision, None).await;
    log.record(format!("retried: {status} {again}"));
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["outcome"], "delivered");
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        hub_controller.injected_frames(&session).await,
        the_answer(),
        "delivered at most once; log: {}",
        log.path.display()
    );
}

/// FM25 S3, the negative control for consent. The owner checks the action
/// against the session's own stored `manager` block, not the caller's view
/// of it: an answer for a session launched without `--auto-answer` is
/// answered `200` `deferred` (`not_consented`), though its claim is held,
/// and nothing reaches the session.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#deliver-a-manager-decision
/// @spec specs/Manager-Agent.md#fm-areq8-drafted-and-automatic-answers-on-a-timeline
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_the_owner_defers_a_decision_its_session_did_not_consent_to() {
    let mut log = TestLog::new("not-consented");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let (hub, hub_controller) = hub(&clock, InboxClaims::default()).await;
    let (session, item) = question(&hub, now, None).await;
    let claimant = "evaluation-scheduler:mine";
    assert_eq!(claim_on(&hub, &item, claimant).await, 200);

    let (status, body) = send_decision(
        &hub,
        &session,
        &answer_decision(&item, claimant, None),
        None,
    )
    .await;
    log.record(format!("silent session: {status} {body}"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["outcome"], "deferred", "{body}");
    assert_eq!(body["reason"], "not_consented", "{body}");
    tokio::time::sleep(QUIET).await;
    assert!(
        hub_controller.injected_frames(&session).await.is_empty(),
        "nothing reaches a session that did not consent; log: {}",
        log.path.display()
    );
    assert!(
        inbox_ids(&hub).await.contains(&item),
        "the item stays for the operator"
    );
}

/// An ended turn of a session of `manager` on `harness`, parked at `at`:
/// the session, and its inbox item as the inbox lists it.
async fn ended_turn(
    harness: &RestHarness,
    at: DateTime<Utc>,
    manager: Option<ManagerRequest>,
) -> (String, serde_json::Value) {
    let mut request = RestHarness::sample_task_request();
    request.manager = manager;
    let session_id = running(harness, &request).await;
    harness
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::session_awaiting_input("claude-stop-hook", millis(at)),
        )
        .await
        .expect("event");
    let inbox: serde_json::Value = reqwest::Client::new()
        .get(format!("{}/api/v1/inbox", harness.rest_url))
        .send()
        .await
        .expect("GET inbox")
        .json()
        .await
        .expect("inbox JSON");
    let item = inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["session"]["id"] == session_id.as_str())
        .cloned()
        .unwrap_or_else(|| panic!("the ended turn is listed: {inbox}"));
    assert_eq!(item["kind"], "ended_turn", "{item}");
    (session_id, item)
}

/// S6 (B34, decided 2026-11-26 by operator, relayed by fm-mgr), the owner's
/// race guard: a session with no `manager` block consents to nothing, not
/// even `continue`. A `continue` for its ended turn, though its claim is
/// held, is answered `200` `deferred` (`not_consented`) and nothing reaches
/// it; the same `continue` for a consenting twin's ended turn is delivered.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/REST-Service/API.md#deliver-a-manager-decision
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owner_defers_a_continue_to_a_session_with_no_manager_block() {
    let mut log = TestLog::new("no-block-continue-deferred");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let (hub, hub_controller) = hub(&clock, InboxClaims::default()).await;
    let claimant = "evaluation-scheduler:mine";
    let continue_for = |item: &serde_json::Value| {
        serde_json::json!({
            "itemId": item["id"],
            "requestId": item["requestId"],
            "kind": "ended_turn",
            "action": {"action": "continue", "message": "please continue"},
            "claimant": claimant,
        })
    };

    let (silent, silent_item) = ended_turn(&hub, now, None).await;
    let silent_id = silent_item["id"].as_str().expect("id").to_string();
    assert_eq!(claim_on(&hub, &silent_id, claimant).await, 200);
    let (status, body) = send_decision(&hub, &silent, &continue_for(&silent_item), None).await;
    log.record(format!("silent session: {status} {body}"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["outcome"], "deferred", "{body}");
    assert_eq!(body["reason"], "not_consented", "{body}");

    let (consenting, consenting_item) = ended_turn(
        &hub,
        now,
        Some(ManagerRequest {
            auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
            ..ManagerRequest::default()
        }),
    )
    .await;
    let consenting_id = consenting_item["id"].as_str().expect("id").to_string();
    assert_eq!(claim_on(&hub, &consenting_id, claimant).await, 200);
    let (status, body) =
        send_decision(&hub, &consenting, &continue_for(&consenting_item), None).await;
    log.record(format!("consenting session: {status} {body}"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["outcome"], "delivered", "{body}");
    assert!(
        !frames_once(&hub_controller, &consenting).await.is_empty(),
        "the consenting session is continued"
    );

    assert!(
        hub_controller.injected_frames(&silent).await.is_empty(),
        "nothing reaches a session with no manager block; log: {}",
        log.path.display()
    );
    assert!(
        inbox_ids(&hub).await.contains(&silent_id),
        "its item stays for the operator"
    );
}

/// FM25 S3 (`specs/REST-Service/API.md` § Deliver a Manager decision, "Who
/// may call"): an agent session's capability token is refused on the
/// decision route with `403`, even for a decision whose claim is held, and
/// nothing is delivered; the same decision from a REST caller is delivered.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#deliver-a-manager-decision
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_manager_decision_route_refuses_an_agent_session_token() {
    let mut log = TestLog::new("session-token");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let (hub, hub_controller) = hub(&clock, InboxClaims::default()).await;
    let (session, item) = consenting_question(&hub, now).await;
    let claimant = "evaluation-scheduler:mine";
    assert_eq!(claim_on(&hub, &item, claimant).await, 200);
    let token = hub.sdk_tokens.mint_session_capability_token(&session, &[]).expect("mint");

    let decision = answer_decision(&item, claimant, None);
    let (status, body) = send_decision(
        &hub,
        &session,
        &decision,
        Some(&format!("AhSessionToken {token}")),
    )
    .await;
    log.record(format!("session token: {status} {body}"));
    assert_eq!(
        status, 403,
        "an agent session cannot deliver a decision: {body}"
    );
    tokio::time::sleep(QUIET).await;
    assert!(hub_controller.injected_frames(&session).await.is_empty());

    let (status, body) = send_decision(&hub, &session, &decision, None).await;
    log.record(format!("REST caller: {status} {body}"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(frames_once(&hub_controller, &session).await, the_answer());
}

/// FM25 S3 (`specs/REST-Service/API.md` § Send Prompt to Existing Session,
/// "a fleet session on a daemon"): a prompt the daemon is sent for a session
/// that lives on the hub is delivered by the hub: the hub's session
/// receives it, the daemon delivers nothing, and the hub's answer is
/// relayed. A session no server holds is still not found.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#send-prompt-to-existing-session
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_to_a_fleet_session_reaches_its_server() {
    let mut log = TestLog::new("fleet-prompt");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::default();
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let hub_session = running(&hub, &RestHarness::sample_task_request()).await;
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;
    fleet.hub_listed.lock().expect("listed").push(FleetSession {
        server: HUB.to_string(),
        session_id: hub_session.clone(),
        executor: None,
        status: SessionStatus::Running,
        agent: Some("claude".to_string()),
        repo: None,
        created_at: None,
        updated_at: None,
        ended_at: None,
        // The route under test does not read where the session started.
        origin_front_end: Default::default(),
        host: None,
        title: None,
        description: None,
        handle: None,
        branch: None,
        withheld: Vec::new(),
    });

    let prompt = |session: String| {
        let url = format!("{}/api/v1/sessions/{session}/prompt", fleet.daemon.rest_url);
        async move {
            let response = reqwest::Client::new()
                .post(url)
                .json(&serde_json::json!({"prompt": "rerun the failing tests"}))
                .send()
                .await
                .expect("POST prompt");
            let status = response.status().as_u16();
            (
                status,
                response.json::<serde_json::Value>().await.unwrap_or_default(),
            )
        }
    };
    let (status, body) = prompt(hub_session.clone()).await;
    log.record(format!("prompt to the hub's session: {status} {body}"));
    assert_eq!(status, 200, "the hub's answer is relayed: {body}");
    assert_eq!(body["sessionId"], hub_session.as_str(), "{body}");
    assert_eq!(body["accepted"], true, "{body}");
    let frames = frames_once(&fleet.hub_controller, &hub_session).await;
    log.record(format!("frames on the hub: {frames:?}"));
    assert!(
        frames.iter().any(|frame| matches!(
            frame,
            InjectedFrame::Bytes(bytes) if String::from_utf8_lossy(bytes).contains("rerun the failing tests")
        )),
        "the hub's session receives the prompt: {frames:?}; log: {}",
        log.path.display()
    );
    assert!(
        Fleet::frames(&fleet.daemon_controller, &hub_session).await.is_empty(),
        "the daemon delivers nothing itself"
    );

    let (status, body) = prompt("no-server-holds-this".to_string()).await;
    log.record(format!("prompt to no one's session: {status} {body}"));
    assert_eq!(status, 404, "{body}");
}

/// A hub whose own evaluation scheduler decides with `scripted` behind a
/// shut gate, holding `claims`: the hub's scheduler and a daemon's can come
/// to one item. Returns the hub, its controller, its Manager and its
/// scheduler's claimant.
async fn hub_with_scheduler(
    clock: &Arc<ManualWarmthClock>,
    claims: InboxClaims,
    scripted: ScriptedManagerLlm,
) -> (
    RestHarness,
    Arc<TestTaskController>,
    Arc<GatedLlm>,
    Arc<ScriptedManagerLlm>,
    String,
) {
    let scripted = Arc::new(scripted);
    let llm = Arc::new(GatedLlm {
        inner: scripted.clone(),
        asked: tokio::sync::Semaphore::new(0),
        gate: tokio::sync::Semaphore::new(0),
    });
    let setup = ManagerEvaluationSetup::new(llm.clone());
    let claimant = setup.claimant.wire();
    let hub_config = config(claims);
    hub_config.manager_evaluation.install(setup);
    let controller = Arc::new(TestTaskController::new());
    let hub = RestHarness::start_with_config(controller.clone(), hub_config).await;
    hub.cache_warmth.use_clock(clock.clone());
    (hub, controller, llm, scripted, claimant)
}

/// FM25 S3 (`specs/Manager-Agent.md` § The evaluation scheduler, "Two
/// schedulers on one item"). The hub's own scheduler and a daemon's both
/// come to the hub's waiting item at its acting point. Only one claim on it
/// succeeds at the hub, so only one Manager is asked; the other scheduler
/// passes over the item. A decision the loser sends all the same is refused
/// `409 claim_not_held`, naming the winner's claim, and the session receives
/// exactly one `ManagerQuestionAnswer`, whichever scheduler won.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/REST-Service/API.md#deliver-a-manager-decision
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_two_schedulers_race_for_one_item_and_the_session_gets_one_answer() {
    let mut log = TestLog::new("two-schedulers");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::default();
    let (hub, hub_controller, hub_llm, hub_scripted, hub_claimant) =
        hub_with_scheduler(&clock, hub_claims.clone(), answering()).await;
    let (session, item) = consenting_question(&hub, now).await;
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;
    assert_ne!(hub_claimant, fleet.claimant, "two claimants");

    fleet.at(ChronoDuration::minutes(54));
    let held = fleet.hub_claim_once(&item, Option::is_some).await;
    let (winner, _) = held.expect("one scheduler claims the item on the hub");
    // Let the other scheduler fire and be refused.
    tokio::time::sleep(QUIET * 2).await;
    let asked = hub_llm.asked.available_permits() + fleet.llm.asked.available_permits();
    log.record(format!(
        "winner {winner}; hub asked {}, daemon asked {}",
        hub_llm.asked.available_permits(),
        fleet.llm.asked.available_permits()
    ));
    assert_eq!(
        asked,
        1,
        "only the claim holder's Manager is asked; log: {}",
        log.path.display()
    );
    let loser = if winner == hub_claimant {
        assert_eq!(hub_llm.asked.available_permits(), 1);
        fleet.claimant.clone()
    } else {
        assert_eq!(
            winner, fleet.claimant,
            "the claim is one of the two schedulers'"
        );
        assert_eq!(fleet.llm.asked.available_permits(), 1);
        hub_claimant.clone()
    };

    // The loser's decision is refused at the owner.
    let (status, body) = send_decision(
        &fleet.hub,
        &session,
        &answer_decision(&item, &loser, None),
        None,
    )
    .await;
    log.record(format!("loser's decision: {status} {body}"));
    assert_eq!(
        (status, body["code"].as_str()),
        (409, Some("claim_not_held")),
        "{body}"
    );
    assert_eq!(body["claim"]["claimant"], winner.as_str(), "{body}");
    assert!(
        fleet.hub_controller.injected_frames(&session).await.is_empty(),
        "nothing delivered for the loser"
    );

    // The winner's Manager answers; the session gets one answer.
    hub_llm.gate.add_permits(1);
    fleet.llm.gate.add_permits(1);
    let frames = frames_once(&fleet.hub_controller, &session).await;
    assert_eq!(frames, the_answer(), "the winner's answer is delivered");
    fleet
        .hub
        .session_store
        .add_session_event(
            &session,
            SessionEvent::session_resumed(SessionDeliverer::Manager, fleet.now_ms()),
        )
        .await
        .expect("resumed");
    // Past any retry of the loser's.
    fleet.at(ChronoDuration::minutes(56));
    tokio::time::sleep(QUIET * 2).await;
    let prompts = hub_scripted.recorded_prompts().len() + fleet.scripted.recorded_prompts().len();
    log.record(format!("prompts in all: {prompts}"));
    assert_eq!(
        prompts,
        1,
        "one decision in all; log: {}",
        log.path.display()
    );
    assert_eq!(
        fleet.hub_controller.injected_frames(&session).await,
        the_answer(),
        "exactly one answer reaches the session; log: {}",
        log.path.display()
    );
    assert!(Fleet::frames(&fleet.daemon_controller, &session).await.is_empty());
}

/// FM25 S3 (`specs/REST-Service/API.md` § Deliver a Manager decision,
/// "Two schedulers, one answer"). A native-TUI question's wait ends only
/// when the recorder reports the session resumed, so after the owner
/// delivered the daemon scheduler's answer the item is still listed and its
/// claim is released. A second scheduler that claims the item in that
/// window, before the resumed event, gets the claim, but its decision is
/// refused `409 no_longer_waiting`: the owner already answered the item, and
/// refuses any further decision for it whatever its operation id or
/// claimant. The session receives exactly one `ManagerQuestionAnswer`.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#deliver-a-manager-decision
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_second_scheduler_cannot_answer_an_item_already_delivered() {
    let mut log = TestLog::new("already-delivered");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::default();
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let (session, item) = consenting_question(&hub, now).await;
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;

    // The daemon's scheduler answers; the hub delivers it.
    fleet.llm.gate.add_permits(1);
    fleet.at(ChronoDuration::minutes(54));
    fleet.asked().await;
    assert_eq!(
        frames_once(&fleet.hub_controller, &session).await,
        the_answer(),
        "the first scheduler's answer is delivered"
    );
    let released = fleet.hub_claim_once(&item, Option::is_none).await;
    assert_eq!(released, None, "the first scheduler's claim is released");
    assert!(
        inbox_ids(&fleet.hub).await.contains(&item),
        "before the resumed event the item is still listed"
    );

    // A second scheduler claims the item in that window and sends its own
    // decision: under the operation id every scheduler derives from the
    // wait (as the first one's was), under one of its own, and under none.
    let second = "evaluation-scheduler:second";
    let (status, body) = fleet.claim_on_hub(&item, second).await;
    log.record(format!("second claim: {status} {body}"));
    assert_eq!(status, 200, "the released item can be claimed: {body}");
    let the_waits = format!(
        "mgr-{}",
        uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_OID,
            format!("manager-decision\0{item}\0blocked_question\0{PARKED_ON}").as_bytes()
        )
        .simple()
    );
    // A decision naming another request of the item is refused as not
    // waiting, and does not clear the record of the answered one.
    let mut other_request = answer_decision(&item, second, Some("sdo-fm25-other-request"));
    other_request["requestId"] = serde_json::json!("toolu_not_the_parked_one");
    let (status, body) = send_decision(&fleet.hub, &session, &other_request, None).await;
    log.record(format!(
        "second decision (another request): {status} {body}"
    ));
    assert_eq!(
        (status, body["code"].as_str()),
        (409, Some("no_longer_waiting")),
        "{body}"
    );
    for operation_id in [Some(the_waits.as_str()), Some("sdo-fm25-second"), None] {
        let (status, body) = send_decision(
            &fleet.hub,
            &session,
            &answer_decision(&item, second, operation_id),
            None,
        )
        .await;
        log.record(format!(
            "second decision ({operation_id:?}): {status} {body}"
        ));
        assert_eq!(
            (status, body["code"].as_str()),
            (409, Some("no_longer_waiting")),
            "the item is answered; log: {}: {body}",
            log.path.display()
        );
    }
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        fleet.hub_controller.injected_frames(&session).await,
        the_answer(),
        "exactly one answer reaches the session; log: {}",
        log.path.display()
    );

    // The resumed event ends the wait: the item leaves the inbox.
    fleet
        .hub
        .session_store
        .add_session_event(
            &session,
            SessionEvent::session_resumed(SessionDeliverer::Manager, fleet.now_ms()),
        )
        .await
        .expect("resumed");
    assert!(!inbox_ids(&fleet.hub).await.contains(&item));
    assert_eq!(
        fleet.hub_controller.injected_frames(&session).await,
        the_answer(),
        "one answer in all"
    );
}

/// FM25 S3 (`specs/REST-Service/API.md` § Deliver a Manager decision, "Who
/// may call"): a person's UI credential (`AhUiToken`, the WebUI's session
/// cookie) and an SDK token are refused on the decision route with `403`,
/// even for a decision whose claim is held, and nothing is delivered: a page
/// and an agent do not act as a Manager's scheduler. The same decision from
/// a REST caller is delivered.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#deliver-a-manager-decision
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_manager_decision_route_refuses_ui_and_sdk_credentials() {
    let mut log = TestLog::new("ui-credential");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let (hub, hub_controller) = hub(&clock, InboxClaims::default()).await;
    let (session, item) = consenting_question(&hub, now).await;
    let claimant = "evaluation-scheduler:mine";
    assert_eq!(claim_on(&hub, &item, claimant).await, 200);
    let decision = answer_decision(&item, claimant, None);

    let sdk_token = hub.sdk_tokens.mint_manager_token(&session).expect("mint SDK token");
    for authorization in [
        "AhUiToken ui-token".to_string(),
        format!("AhSdkToken {sdk_token}"),
    ] {
        let (status, body) = send_decision(&hub, &session, &decision, Some(&authorization)).await;
        log.record(format!("{authorization}: {status} {body}"));
        assert_eq!(
            status, 403,
            "{authorization} cannot deliver a decision: {body}"
        );
    }
    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session}/manager-decision",
            hub.rest_url
        ))
        .header(
            "cookie",
            format!(
                "{}=webui-session",
                ah_rest_server::data_auth::UI_SESSION_COOKIE
            ),
        )
        .json(&decision)
        .send()
        .await
        .expect("POST manager-decision");
    let status = response.status().as_u16();
    log.record(format!("WebUI cookie: {status}"));
    assert_eq!(status, 403, "the WebUI's cookie cannot deliver a decision");
    tokio::time::sleep(QUIET).await;
    assert!(
        hub_controller.injected_frames(&session).await.is_empty(),
        "nothing is delivered for a refused caller; log: {}",
        log.path.display()
    );

    let (status, body) = send_decision(&hub, &session, &decision, None).await;
    log.record(format!("REST caller: {status} {body}"));
    assert_eq!(status, 200, "{body}");
    assert_eq!(frames_once(&hub_controller, &session).await, the_answer());
}

/// FM25 S3 (`specs/Manager-Agent.md` § The evaluation scheduler, "Two
/// schedulers on one item"): a decision the owner refuses is not a decision
/// delivered. The daemon's claim on the hub lapses and another scheduler
/// takes the item between the daemon's check before delivery and the
/// delivery: the hub refuses the decision `409 claim_not_held` and delivers
/// nothing. The daemon's scheduler counts it as an evaluation that did not
/// decide: once the other claim is gone it evaluates the item again, no
/// sooner than a minute later (`EVALUATION_RETRY`), and that decision is
/// delivered.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/REST-Service/API.md#deliver-a-manager-decision
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_decision_refused_claim_not_held_is_retried_not_counted_delivered() {
    let mut log = TestLog::new("refused-retried");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::default();
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let (session, item) = consenting_question(&hub, now).await;
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;
    let taker = "evaluation-scheduler:taker";
    *fleet.hub_taken_before_delivery.lock().expect("taker") = Some(taker.to_string());

    fleet.llm.gate.add_permits(1);
    fleet.at(ChronoDuration::minutes(54));
    fleet.asked().await;
    let held = fleet
        .hub_claim_once(&item, |claim| {
            claim.as_ref().is_some_and(|(claimant, _)| claimant == taker)
        })
        .await;
    log.record(format!("hub claim after the delivery: {held:?}"));
    assert_eq!(
        held.map(|(claimant, _)| claimant).as_deref(),
        Some(taker),
        "premise: the other scheduler took the item before the delivery"
    );
    tokio::time::sleep(QUIET).await;
    assert!(
        fleet.hub_controller.injected_frames(&session).await.is_empty(),
        "the refused decision is not delivered; log: {}",
        log.path.display()
    );

    // The other scheduler's claim goes; the item is still waiting.
    assert!(fleet.hub_claims.release(&item, taker), "premise: released");
    fleet.llm.gate.add_permits(1);
    fleet.at(ChronoDuration::minutes(54) + ChronoDuration::seconds(30));
    let early = tokio::time::timeout(QUIET * 2, fleet.llm.asked.acquire()).await;
    assert!(
        early.is_err(),
        "no retry sooner than a minute after the refusal; log: {}",
        log.path.display()
    );
    fleet.at(ChronoDuration::minutes(55) + ChronoDuration::seconds(30));
    let again = tokio::time::timeout(DUE, fleet.llm.asked.acquire()).await;
    log.record(format!("asked again: {}", again.is_ok()));
    assert!(
        again.is_ok(),
        "a refused decision is retried, not counted delivered; log: {}",
        log.path.display()
    );
    again.expect("asked").expect("open").forget();
    assert_eq!(
        frames_once(&fleet.hub_controller, &session).await,
        the_answer(),
        "the retried decision is delivered once; log: {}",
        log.path.display()
    );
}

/// What the user types in the S7 tests below.
const USER_ANSWER: &str = "no, stop there and show me the diff first";

/// The item `item` as `harness`'s `GET /api/v1/inbox` serves it, if listed.
async fn served_item(harness: &RestHarness, item: &str) -> Option<serde_json::Value> {
    let inbox: serde_json::Value = reqwest::Client::new()
        .get(format!("{}/api/v1/inbox", harness.rest_url))
        .send()
        .await
        .expect("GET inbox")
        .json()
        .await
        .expect("inbox JSON");
    inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|served| served["id"] == item)
        .cloned()
}

/// FM25 S7 (B35, decided 2026-11-26 by operator, relayed by fm-mgr), across
/// the substrate: the daemon's (A's) Manager is composing a continuation for
/// the hub's (B's) ended turn, holding the item's claim on the hub. Both the
/// hub's inbox and the daemon's merged inbox show it composing. The user
/// types their own answer on the daemon, for the hub's session: it reaches
/// the hub's session at once, it ends the daemon's claim on the hub, and it
/// cancels the daemon's evaluation (the Manager never replies once the gate
/// opens). Nothing the Manager would have decided reaches the session, then
/// or at a retry.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/Inbox-Prioritization.md#manager-composing
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_users_answer_to_a_fleet_item_wins_over_a_remote_manager() {
    let mut log = TestLog::new("fleet-user-wins");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::default();
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let consenting = ManagerRequest {
        auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
        ..ManagerRequest::default()
    };
    let (hub_session, served) = ended_turn(&hub, now, Some(consenting)).await;
    let item = served["id"].as_str().expect("item id").to_string();
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;
    fleet.hub_listed.lock().expect("listed").push(FleetSession {
        server: HUB.to_string(),
        session_id: hub_session.clone(),
        executor: None,
        status: SessionStatus::Running,
        agent: Some("claude".to_string()),
        repo: None,
        created_at: None,
        updated_at: None,
        ended_at: None,
        origin_front_end: Default::default(),
        host: None,
        title: None,
        description: None,
        handle: None,
        branch: None,
        withheld: Vec::new(),
    });

    fleet.at(ChronoDuration::minutes(54));
    fleet.asked().await;
    assert_eq!(
        fleet.hub_claim(&item).map(|(claimant, _)| claimant),
        Some(fleet.claimant.clone()),
        "premise: the daemon's Manager holds the item on the hub while it composes"
    );
    for (server, harness) in [("hub", &fleet.hub), ("daemon", &fleet.daemon)] {
        let served = served_item(harness, &item).await;
        log.record(format!("{server} serves: {served:?}"));
        assert_eq!(
            served.as_ref().map(|served| served["managerComposing"]["claimant"].clone()),
            Some(serde_json::Value::String(fleet.claimant.clone())),
            "the {server}'s inbox shows the daemon's Manager composing the item; log: {}",
            log.path.display()
        );
    }

    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{hub_session}/prompt",
            fleet.daemon.rest_url
        ))
        .json(&serde_json::json!({ "prompt": USER_ANSWER }))
        .send()
        .await
        .expect("POST prompt");
    let status = response.status().as_u16();
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    log.record(format!("the user's send on the daemon: {status} {body}"));
    assert_eq!(
        status, 200,
        "the user's send is never refused for a claim: {body}"
    );
    let frames = frames_once(&fleet.hub_controller, &hub_session).await;
    log.record(format!("frames on the hub: {frames:?}"));
    assert!(
        frames.iter().any(|frame| matches!(
            frame,
            InjectedFrame::Bytes(bytes) if String::from_utf8_lossy(bytes).contains(USER_ANSWER)
        )),
        "the user's answer reaches the hub's session: {frames:?}"
    );
    let claim = fleet.hub_claim(&item);
    log.record(format!("the hub's claim after the send: {claim:?}"));
    assert_ne!(
        claim.map(|(claimant, _)| claimant),
        Some(fleet.claimant.clone()),
        "the user's send ends the daemon's claim on the hub; log: {}",
        log.path.display()
    );

    fleet.llm.gate.add_permits(1);
    tokio::time::sleep(QUIET).await;
    let replies = fleet.scripted.recorded_prompts();
    log.record(format!(
        "Manager replies after the gate opened: {}",
        replies.len()
    ));
    assert!(
        replies.is_empty(),
        "the daemon's evaluation was cancelled, so its Manager never replied; log: {}",
        log.path.display()
    );
    fleet.llm.gate.add_permits(4);
    fleet.at(ChronoDuration::minutes(56));
    tokio::time::sleep(QUIET * 2).await;
    let frames = Fleet::frames(&fleet.hub_controller, &hub_session).await;
    log.record(format!("frames on the hub at the end: {frames:?}"));
    assert!(
        frames.iter().all(|frame| !matches!(
            frame,
            InjectedFrame::Bytes(bytes) if String::from_utf8_lossy(bytes).contains("please continue")
        )),
        "nothing the daemon's Manager decided reaches the session: {frames:?}; log: {}",
        log.path.display()
    );
    assert!(
        Fleet::frames(&fleet.daemon_controller, &hub_session).await.is_empty(),
        "the daemon delivers nothing itself"
    );
}

/// FM25 S7 (B35): the stop action on a daemon, for an item of its fleet,
/// reaches the server that owns the item. The daemon's Manager composes for
/// the hub's ended turn, holding the claim on the hub; the user stops it on
/// the daemon. The hub ends the daemon's claim and keeps the item for the
/// operator, the daemon's evaluation is cancelled (its Manager never replies
/// once the gate opens), and nothing is delivered, then or at the retry.
///
/// @tag inbox-prioritization
/// @spec specs/REST-Service/API.md#stop-the-managers-activity-on-an-item
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_on_a_daemon_reaches_the_owner_of_a_fleet_item() {
    let mut log = TestLog::new("fleet-stop");
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(now));
    let hub_claims = InboxClaims::default();
    let (hub, hub_controller) = hub(&clock, hub_claims.clone()).await;
    let consenting = ManagerRequest {
        auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
        ..ManagerRequest::default()
    };
    let (hub_session, served) = ended_turn(&hub, now, Some(consenting)).await;
    let item = served["id"].as_str().expect("item id").to_string();
    let fleet = daemon(hub, hub_controller, hub_claims, clock, now, answering()).await;
    fleet.hub_listed.lock().expect("listed").push(FleetSession {
        server: HUB.to_string(),
        session_id: hub_session.clone(),
        executor: None,
        status: SessionStatus::Running,
        agent: Some("claude".to_string()),
        repo: None,
        created_at: None,
        updated_at: None,
        ended_at: None,
        origin_front_end: Default::default(),
        host: None,
        title: None,
        description: None,
        handle: None,
        branch: None,
        withheld: Vec::new(),
    });
    fleet.at(ChronoDuration::minutes(54));
    fleet.asked().await;

    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/inbox/items/{item}/stop-manager",
            fleet.daemon.rest_url
        ))
        .send()
        .await
        .expect("POST stop-manager");
    let status = response.status().as_u16();
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    log.record(format!("stop on the daemon: {status} {body}"));
    assert_eq!(status, 200, "the hub's answer is relayed: {body}");
    assert_eq!(body["ended"]["claimant"], fleet.claimant.as_str(), "{body}");
    assert_eq!(
        fleet.hub_claim(&item).map(|(claimant, _)| claimant),
        Some("operator".to_string()),
        "the hub keeps the item for the operator; log: {}",
        log.path.display()
    );

    fleet.llm.gate.add_permits(4);
    tokio::time::sleep(QUIET).await;
    assert!(
        fleet.scripted.recorded_prompts().is_empty(),
        "the daemon's evaluation was cancelled; log: {}",
        log.path.display()
    );
    fleet.at(ChronoDuration::minutes(56));
    tokio::time::sleep(QUIET * 2).await;
    assert!(
        fleet.scripted.recorded_prompts().is_empty(),
        "and not run again for the stopped item"
    );
    assert!(
        Fleet::frames(&fleet.hub_controller, &hub_session).await.is_empty(),
        "nothing is delivered to the hub's session"
    );
}
