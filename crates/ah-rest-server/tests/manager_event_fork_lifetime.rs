// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How long the Manager's sessions live (`specs/Manager-Agent.md`
//! FM-AREQ25, FM-AREQ27, § Event forks and their lifetime; milestone FM14 of
//! `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`).
//!
//! The Manager under test is the server's own `SessionSpawnManagerLlm`, and
//! its seeds are real: each spawn reads a git workspace root repository the
//! test writes journal entries into, with the `git` binary.
//!
//! What stands in, and why: the sessions are made by `ScriptedForks`, a
//! scripted host behind the server's `ManagerSessionHost` seam. It plays the
//! part the LLM API Proxy scenario mock plays for a real agent (a fixed reply
//! per turn, with the token usage the test sets) and keeps each session's
//! events in memory, in place of launching an agent through one of the
//! per-agent mechanisms, none of which these tests are about: they are about
//! which session takes which turn, when a session is let go, and what each
//! is given. The milestone names the proxy's scenario mock as the only mock;
//! a launched agent behind it would add a process and its runtime without
//! changing what is asserted, and the per-mechanism `continue_turn` paths are
//! covered beside their hosts. The clock is the host's, which the test moves.
//!
//! The conversation test runs the real server on a loopback port through
//! [`RestHarness`], with its conversation store in a temporary directory, and
//! posts the operator's messages to `/api/v1/manager/conversations` as the
//! WebUI does; only the sessions behind the Manager are scripted, as above.
//!
//! @tag fleet-and-campaign-manager
//! @spec specs/Manager-Agent.md#event-forks-and-their-lifetime

mod common;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::manager::ManagerContextConfig;
use ah_manager_agent::decision::{ManagerLlm, ManagerSituation};
use ah_manager_agent::seed::JournalWindow;
use ah_manager_agent::spawn::{JOURNAL_DUTY, ManagerContextSource, ManagerSpawn};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionStatus};
use ah_rest_server::inbox_claims::InboxClaims;
use ah_rest_server::manager_event_forks::{BusyForkPolicy, EventForkSettings};
use ah_rest_server::manager_session::{ManagerSessionHost, SessionSpawnManagerLlm};
use tokio::sync::broadcast;

const ROLE: &str = "You are the Manager.";
const J: &str = ".ah/manager-journal/2026/11";

/// What happened to the sessions, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Given {
    /// A session was spawned: its id, its whole prompt and the entries its
    /// seed held.
    Spawned {
        session: String,
        prompt: String,
        entries: BTreeSet<String>,
    },
    /// A kept session was given a further turn.
    Continued { session: String, prompt: String },
    /// A session was ended.
    Ended { session: String },
}

/// One session's state.
#[derive(Default)]
struct Session {
    events: Vec<SessionEvent>,
    ended: bool,
}

/// The scripted host (see the module documentation).
struct ScriptedForks {
    sessions: Mutex<HashMap<String, Session>>,
    given: Mutex<Vec<Given>>,
    next: AtomicU64,
    /// The host's clock, in Unix milliseconds.
    now_ms: AtomicU64,
    /// The context size each turn reports, in tokens.
    turn_tokens: AtomicU64,
    /// While set, a turn ends only once a permit is added.
    gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Written into the workspace while a turn runs, as the session's own
    /// journal entry: (workspace root, entry name prefix).
    writes_entry: Mutex<Option<(std::path::PathBuf, String)>>,
}

impl ScriptedForks {
    fn new() -> Arc<Self> {
        Arc::new(Self::with_gate(None))
    }

    fn with_gate(gate: Option<Arc<tokio::sync::Semaphore>>) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            given: Mutex::new(Vec::new()),
            next: AtomicU64::new(1),
            now_ms: AtomicU64::new(1_800_000_000_000),
            turn_tokens: AtomicU64::new(1_000),
            gate,
            writes_entry: Mutex::new(None),
        }
    }

    fn advance(&self, by: Duration) {
        self.now_ms.fetch_add(u64::try_from(by.as_millis()).unwrap(), Ordering::SeqCst);
    }

    fn given(&self) -> Vec<Given> {
        self.given.lock().unwrap().clone()
    }

    fn spawned(&self) -> Vec<(String, String, BTreeSet<String>)> {
        self.given()
            .into_iter()
            .filter_map(|given| match given {
                Given::Spawned {
                    session,
                    prompt,
                    entries,
                } => Some((session, prompt, entries)),
                _ => None,
            })
            .collect()
    }

    fn continued(&self) -> Vec<(String, String)> {
        self.given()
            .into_iter()
            .filter_map(|given| match given {
                Given::Continued { session, prompt } => Some((session, prompt)),
                _ => None,
            })
            .collect()
    }

    fn ended(&self) -> Vec<String> {
        self.given()
            .into_iter()
            .filter_map(|given| match given {
                Given::Ended { session } => Some(session),
                _ => None,
            })
            .collect()
    }

    /// The sessions ended, waiting a little for those ended on a task of
    /// their own.
    async fn ended_eventually(&self, count: usize) -> Vec<String> {
        for _ in 0..100 {
            if self.ended().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.ended()
    }

    /// Play one turn of `session`: its own journal entry when the test asks
    /// for one, then the reply, the token usage and the ended turn, once the
    /// gate lets it.
    fn play_turn(self: &Arc<Self>, session: String, reply: String) {
        let host = self.clone();
        tokio::spawn(async move {
            if let Some(gate) = &host.gate {
                gate.acquire().await.expect("the gate is open").forget();
            }
            let entry = host.writes_entry.lock().unwrap().clone();
            if let Some((root, prefix)) = entry {
                let n = host.next.fetch_add(1, Ordering::SeqCst);
                write_entry(&root, &format!("{prefix}-{n}"));
            }
            let at = host.now_ms.load(Ordering::SeqCst);
            let usage = ah_rest_api_contract::SessionLlmUsageEvent {
                role: b"main".to_vec(),
                usage: Some(Arc::new(ah_rest_api_contract::TokenUsage {
                    input_tokens: Some(host.turn_tokens.load(Ordering::SeqCst)),
                    ..Default::default()
                })),
                ..Default::default()
            };
            let mut sessions = host.sessions.lock().unwrap();
            let events = &mut sessions.get_mut(&session).expect("the session").events;
            events.push(SessionEvent::log(SessionLogLevel::Info, reply, None, at));
            events.push(SessionEvent::LlmUsage(usage));
            events.push(SessionEvent::session_awaiting_input("turn", at));
        });
    }
}

impl ScriptedForks {
    fn end_session(&self, session: &str) {
        if let Some(state) = self.sessions.lock().unwrap().get_mut(session) {
            state.ended = true;
        }
        self.given.lock().unwrap().push(Given::Ended {
            session: session.to_string(),
        });
    }

    fn events_of(&self, session: &str) -> Vec<SessionEvent> {
        self.sessions
            .lock()
            .unwrap()
            .get(session)
            .map(|state| state.events.clone())
            .unwrap_or_default()
    }

    fn status_of(&self, session: &str) -> Option<SessionStatus> {
        self.sessions.lock().unwrap().get(session).map(|state| {
            if state.ended {
                SessionStatus::Cancelled
            } else {
                SessionStatus::Running
            }
        })
    }
}

/// The host the Manager is given: [`ScriptedForks`] behind an `Arc`, so a
/// turn can be played on a task of its own.
struct Host(Arc<ScriptedForks>);

#[async_trait::async_trait]
impl ManagerSessionHost for Host {
    async fn spawn(&self, spawn: &ManagerSpawn) -> anyhow::Result<String> {
        let n = self.0.next.fetch_add(1, Ordering::SeqCst);
        let session = format!("s{n}");
        self.0.sessions.lock().unwrap().insert(session.clone(), Session::default());
        self.0.given.lock().unwrap().push(Given::Spawned {
            session: session.clone(),
            prompt: spawn.prompt(),
            entries: spawn.entries.clone(),
        });
        self.0.play_turn(session.clone(), format!("reply of {session}"));
        Ok(session)
    }

    async fn continue_turn(&self, session: &str, prompt: &str) -> anyhow::Result<()> {
        let n = self.0.next.fetch_add(1, Ordering::SeqCst);
        self.0.given.lock().unwrap().push(Given::Continued {
            session: session.to_string(),
            prompt: prompt.to_string(),
        });
        self.0.play_turn(session.to_string(), format!("reply {n} of {session}"));
        Ok(())
    }

    async fn end(&self, session: &str) {
        self.0.end_session(session);
    }

    async fn events(&self, session: &str) -> anyhow::Result<Vec<SessionEvent>> {
        Ok(self.0.events_of(session))
    }

    async fn status(&self, session: &str) -> anyhow::Result<Option<SessionStatus>> {
        Ok(self.0.status_of(session))
    }

    /// No live feed: the Manager polls, as it does for a host without one.
    async fn subscribe(&self, _session: &str) -> Option<broadcast::Receiver<SessionEvent>> {
        None
    }

    fn now_ms(&self) -> u64 {
        self.0.now_ms.load(Ordering::SeqCst)
    }
}

fn git(root: &Path, args: &[&str]) {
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
    assert!(status.success(), "git {args:?}");
}

/// Write the journal entry `name` into the workspace at `root`, uncommitted,
/// as a session writes one.
fn write_entry(root: &Path, name: &str) -> String {
    let path = format!("{J}/2026-11-24T00-00-00Z-{name}.org");
    let file = root.join(&path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, format!("* {name}\n")).unwrap();
    path
}

/// A workspace root repository with one committed journal entry.
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a temporary workspace");
    git(dir.path(), &["init", "-q", "-b", "latest"]);
    write_entry(dir.path(), "first");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "journal"]);
    dir
}

/// The Manager over `host`, seeded from `workspace`, living as `settings`.
fn manager(
    host: &Arc<ScriptedForks>,
    workspace: &tempfile::TempDir,
    settings: EventForkSettings,
) -> SessionSpawnManagerLlm {
    SessionSpawnManagerLlm::with_settings(
        Arc::new(Host(host.clone())),
        InboxClaims::default(),
        Arc::new(ManagerContextSource {
            root: workspace.path().to_path_buf(),
            context: ManagerContextConfig::default(),
            role_prompt: ROLE.to_string(),
            window: JournalWindow::default(),
        }),
        settings,
    )
}

fn with_ttl(ttl: Duration) -> EventForkSettings {
    EventForkSettings {
        ttl,
        ..EventForkSettings::default()
    }
}

/// An event's prompt as the evaluation assembles it: the role prompt, then
/// the event.
fn event(text: &str) -> String {
    format!("{ROLE}\n\n{text}")
}

async fn decide(manager: &SessionSpawnManagerLlm, text: &str) -> String {
    manager
        .respond(ManagerSituation::HeartbeatDecision, &event(text))
        .await
        .expect("the Manager replied")
}

/// With TTL 0, three events produce three forks, each seeded from the
/// then-latest journal, while an operator back-and-forth within the
/// stickiness window stays in one conversation session; after the window the
/// next message gets a fresh fork from the latest journal. The negative
/// control: with TTL 10m the same three events go to one fork.
#[tokio::test]
async fn manager_event_fork_ttl_zero_is_one_fork_per_event() {
    let workspace = workspace();
    let host = ScriptedForks::new();
    let manager = manager(&host, &workspace, EventForkSettings::default());

    let mut written = Vec::new();
    for n in 1..=3 {
        written.push(write_entry(workspace.path(), &format!("before-event-{n}")));
        assert_eq!(
            decide(&manager, &format!("Event {n}.")).await,
            format!("reply of s{}", n)
        );
    }
    let spawned = host.spawned();
    assert_eq!(spawned.len(), 3, "one fork per event: {:?}", host.given());
    for (n, (_, prompt, entries)) in spawned.iter().enumerate() {
        assert!(
            written[..=n].iter().all(|entry| entries.contains(entry)),
            "fork {n} is seeded from the journal as it was when its event came"
        );
        assert!(
            prompt.ends_with(&format!("Event {}.{JOURNAL_DUTY}", n + 1)),
            "{prompt}"
        );
    }
    assert!(host.continued().is_empty());
    assert_eq!(
        host.ended_eventually(3).await.len(),
        3,
        "each fork ends with its event"
    );

    // A back-and-forth: the second message within the window goes to the
    // conversation's session, given only the new turn.
    let first = manager.converse("conv_1", "KICKOFF 1", "new turn 1").await.unwrap();
    host.advance(Duration::from_secs(60));
    let second = manager.converse("conv_1", "KICKOFF 2", "new turn 2").await.unwrap();
    assert_eq!(first.session, second.session, "one conversation session");
    let conversation = first.session.clone().expect("a session");
    assert_eq!(
        host.continued(),
        [(conversation.clone(), format!("new turn 2{JOURNAL_DUTY}"))]
    );
    assert!(host.spawned().last().unwrap().1.ends_with(&format!("KICKOFF 1{JOURNAL_DUTY}")));

    // After the window the next message gets a fresh fork from the latest
    // journal, given the kick-off.
    let latest = write_entry(workspace.path(), "after-the-talk");
    host.advance(Duration::from_secs(31 * 60));
    let third = manager.converse("conv_1", "KICKOFF 3", "new turn 3").await.unwrap();
    assert_ne!(
        third.session, first.session,
        "a fresh fork after the window"
    );
    let (session, prompt, entries) = host.spawned().last().unwrap().clone();
    assert_eq!(Some(session), third.session);
    assert!(
        prompt.ends_with(&format!("KICKOFF 3{JOURNAL_DUTY}")),
        "{prompt}"
    );
    assert!(entries.contains(&latest), "seeded from the latest journal");
    assert!(host.ended_eventually(4).await.contains(&conversation));

    // The negative control: with TTL 10m the same three events go to one
    // fork, the later two as further turns.
    let workspace = self::workspace();
    let host = ScriptedForks::new();
    let manager = self::manager(&host, &workspace, with_ttl(Duration::from_secs(600)));
    for n in 1..=3 {
        decide(&manager, &format!("Event {n}.")).await;
    }
    assert_eq!(host.spawned().len(), 1, "{:?}", host.given());
    let continued = host.continued();
    assert_eq!(continued.len(), 2);
    assert_eq!(continued[0].1, format!("Event 2.{JOURNAL_DUTY}"));
    assert!(host.ended().is_empty(), "the live fork is kept");
}

/// A fork past `max-tokens-in-fork`, and a fork older than the TTL counted
/// from its creation, take no further event; the next event gets a fresh
/// fork. An event arriving while the live fork is busy gets a fresh fork
/// under `new-fork` and waits for it under `queue`. The vacuity guard: the
/// second fork's first request starts from the seed, not from the first
/// fork's history.
#[tokio::test]
async fn manager_event_fork_retires_at_token_limit_and_ttl() {
    // The token limit.
    let workspace = workspace();
    let host = ScriptedForks::new();
    host.turn_tokens.store(2_000, Ordering::SeqCst);
    let manager = manager(
        &host,
        &workspace,
        EventForkSettings {
            max_tokens_in_fork: 1_500,
            ..with_ttl(Duration::from_secs(600))
        },
    );
    decide(&manager, "Event 1.").await;
    decide(&manager, "Event 2.").await;
    let spawned = host.spawned();
    assert_eq!(spawned.len(), 2, "{:?}", host.given());
    assert!(host.continued().is_empty());
    let seed = ManagerContextSource {
        root: workspace.path().to_path_buf(),
        context: ManagerContextConfig::default(),
        role_prompt: ROLE.to_string(),
        window: JournalWindow::default(),
    }
    .spawn(&event("Event 2."))
    .unwrap();
    assert_eq!(
        spawned[1].1,
        seed.prompt(),
        "the second fork starts from the seed"
    );
    assert!(
        !spawned[1].1.contains("Event 1."),
        "and not from the first fork's history"
    );
    assert!(host.ended_eventually(1).await.contains(&spawned[0].0));

    // The TTL, counted from the fork's creation, not its last event.
    let workspace = self::workspace();
    let host = ScriptedForks::new();
    let manager = self::manager(&host, &workspace, with_ttl(Duration::from_secs(600)));
    decide(&manager, "Event 1.").await;
    host.advance(Duration::from_secs(400));
    decide(&manager, "Event 2.").await;
    assert_eq!(
        host.spawned().len(),
        1,
        "younger than the TTL: a further turn"
    );
    host.advance(Duration::from_secs(400));
    decide(&manager, "Event 3.").await;
    let spawned = host.spawned();
    assert_eq!(
        spawned.len(),
        2,
        "older than the TTL from its creation: a fresh fork"
    );
    assert!(host.ended_eventually(1).await.contains(&spawned[0].0));

    // A busy live fork, `new-fork`: the event gets a fresh fork at once.
    for policy in [BusyForkPolicy::NewFork, BusyForkPolicy::Queue] {
        let workspace = self::workspace();
        let gate = Arc::new(tokio::sync::Semaphore::new(1));
        let host = Arc::new(ScriptedForks::with_gate(Some(gate.clone())));
        let manager = Arc::new(self::manager(
            &host,
            &workspace,
            EventForkSettings {
                busy_fork_policy: policy,
                ..with_ttl(Duration::from_secs(600))
            },
        ));
        // The first event's turn ends (one permit), making fork 1 live.
        decide(&manager, "Event 1.").await;
        // The second holds the live fork busy: no permit yet.
        let busy = tokio::spawn({
            let manager = manager.clone();
            async move { decide(&manager, "Event 2.").await }
        });
        wait_until(|| host.continued().len() == 1).await;
        let third = tokio::spawn({
            let manager = manager.clone();
            async move { decide(&manager, "Event 3.").await }
        });
        match policy {
            BusyForkPolicy::NewFork => {
                // The fresh fork reads its seed with git first, which takes
                // a while on a loaded host: waited for, not slept for.
                wait_until(|| host.spawned().len() == 2).await;
            }
            BusyForkPolicy::Queue => {
                // A negative check: the third event must not have been
                // given a fork after a wait longer than a spawn takes here.
                tokio::time::sleep(Duration::from_secs(2)).await;
                assert_eq!(host.spawned().len(), 1, "the third event waits");
                assert_eq!(host.continued().len(), 1);
            }
        }
        gate.add_permits(2);
        busy.await.unwrap();
        third.await.unwrap();
        match policy {
            BusyForkPolicy::NewFork => {
                assert_eq!(host.spawned().len(), 2);
                // The busy fork was superseded, so it ends with its turn.
                let first = host.spawned()[0].0.clone();
                assert!(host.ended_eventually(1).await.contains(&first));
            }
            BusyForkPolicy::Queue => {
                assert_eq!(host.spawned().len(), 1, "{:?}", host.given());
                let continued = host.continued();
                assert_eq!(
                    continued.len(),
                    2,
                    "delivered to the live fork after its event"
                );
                assert_eq!(continued[1].1, format!("Event 3.{JOURNAL_DUTY}"));
            }
        }
    }
}

/// After another fork appends a journal entry, the live fork takes no
/// further event and the next event gets a fresh fork whose seed holds the
/// entry; no prompt carries a journal delta. A fork's own entry does not
/// retire it.
#[tokio::test]
async fn manager_event_fork_retires_when_journal_moves_on() {
    let workspace = workspace();
    let host = ScriptedForks::new();
    let manager = manager(&host, &workspace, with_ttl(Duration::from_secs(600)));

    // The fork writes its own entry during its first turn and still takes
    // the next event.
    *host.writes_entry.lock().unwrap() = Some((workspace.path().to_path_buf(), "own".into()));
    decide(&manager, "Event 1.").await;
    *host.writes_entry.lock().unwrap() = None;
    decide(&manager, "Event 2.").await;
    assert_eq!(
        host.spawned().len(),
        1,
        "its own entry does not retire it: {:?}",
        host.given()
    );
    assert_eq!(host.continued().len(), 1);

    // Another session writes an entry.
    let other = write_entry(workspace.path(), "from-another-fork");
    decide(&manager, "Event 3.").await;
    let spawned = host.spawned();
    assert_eq!(spawned.len(), 2, "a fresh fork once the journal moved on");
    assert!(
        spawned[1].2.contains(&other),
        "its seed holds the other fork's entry"
    );
    assert!(host.ended_eventually(1).await.contains(&spawned[0].0));
    assert_eq!(
        host.continued().len(),
        1,
        "the retired fork got no further event"
    );
    for (_, prompt) in host.continued() {
        assert!(
            !prompt.contains("from-another-fork"),
            "no journal delta: {prompt}"
        );
    }
}

/// Wait up to five seconds for `done`.
async fn wait_until(done: impl Fn() -> bool) {
    for _ in 0..250 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out");
}

/// The real server over [`ScriptedForks`], with its conversation store in
/// a temporary directory, seeded from `workspace`; and the conversation
/// requests the WebUI makes.
struct ConversationServer {
    harness: common::rest_harness::RestHarness,
    client: reqwest::Client,
    base: String,
    _dirs: [tempfile::TempDir; 2],
}

impl ConversationServer {
    async fn start(host: &Arc<ScriptedForks>, workspace: &tempfile::TempDir) -> Self {
        use ah_rest_server::ServerConfig;
        use ah_rest_server::evaluation_scheduler::ManagerEvaluationSetup;
        use ah_rest_server::manager_conversations::{ConversationSettings, ConversationStore};
        use ah_rest_server::manager_fresh_spawn::ManagerSpawnConfig;
        use common::rest_harness::RestHarness;
        use common::test_controller::TestTaskController;

        let conversations = tempfile::tempdir().unwrap();
        let workdir = tempfile::tempdir().unwrap();
        let context = Arc::new(ManagerContextSource {
            root: workspace.path().to_path_buf(),
            context: ManagerContextConfig::default(),
            role_prompt: ROLE.to_string(),
            window: JournalWindow::default(),
        });
        let manager = SessionSpawnManagerLlm::with_settings(
            Arc::new(Host(host.clone())),
            InboxClaims::default(),
            context.clone(),
            EventForkSettings::default(),
        );
        let config = ServerConfig {
            manager_conversations: Arc::new(ConversationStore::open(ConversationSettings {
                dir: Some(conversations.path().to_path_buf()),
                ..Default::default()
            })),
            manager_spawn: Some(ManagerSpawnConfig {
                seed: context,
                workdir: workdir.path().to_path_buf(),
                feed_state: workdir.path().join("feed"),
            }),
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            api_key: None,
            acp: ah_rest_server::config::AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                ..Default::default()
            },
            ..ServerConfig::default()
        };
        config
            .manager_evaluation
            .install(ManagerEvaluationSetup::new(Arc::new(manager)));
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        let base = format!("{}/api/v1/manager/conversations", harness.rest_url);
        Self {
            harness,
            client: reqwest::Client::new(),
            base,
            _dirs: [conversations, workdir],
        }
    }

    /// Start a conversation with `message`; its id.
    async fn create(&self, message: &str) -> String {
        let created: serde_json::Value = self
            .client
            .post(&self.base)
            .json(&serde_json::json!({ "message": message }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        created["id"].as_str().unwrap().to_string()
    }

    /// Post the developer's `text` to conversation `id`.
    async fn post(&self, id: &str, text: &str) {
        let posted = self
            .client
            .post(format!("{}/{id}/turns", self.base))
            .json(&serde_json::json!({ "text": text }))
            .send()
            .await
            .unwrap();
        assert_eq!(posted.status(), reqwest::StatusCode::CREATED);
    }

    /// The turn `seq` of conversation `id` (the Manager's answer to the
    /// turn before it), waited for up to five seconds.
    async fn answer(&self, id: &str, seq: u64) -> serde_json::Value {
        for _ in 0..250 {
            let turns: serde_json::Value = self
                .client
                .get(format!("{}/{id}/turns?afterSeq={}", self.base, seq - 1))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if let Some(turn) = turns["items"].as_array().and_then(|t| t.first()) {
                return turn.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no answer at turn {seq}");
    }

    async fn summary(&self, id: &str) -> serde_json::Value {
        self.client
            .get(format!("{}/{id}", self.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    fn shutdown(self) {
        self.harness.shutdown();
    }
}

/// Two messages posted to a Manager conversation within
/// `conversation-stickiness-secs` are answered by the same session, the
/// second given only the new message; the conversation names that session
/// as its current one. A message after the window is answered by a fresh
/// session from the kick-off (FM-AREQ27, FM-AREQ47).
#[tokio::test]
async fn manager_conversation_stays_in_its_session_over_rest() {
    let workspace = workspace();
    let host = ScriptedForks::new();
    let server = ConversationServer::start(&host, &workspace).await;

    let id = server.create("Where is the ledger?").await;
    let first = server.answer(&id, 2).await;
    assert_eq!(first["author"], "manager", "{first}");

    server.post(&id, "And the sidebar?").await;
    let second = server.answer(&id, 4).await;
    assert_eq!(second["author"], "manager", "{second}");
    let session = first["forkSessionId"].as_str().expect("the answering session").to_string();
    assert_eq!(
        second["forkSessionId"],
        session.as_str(),
        "the same session answers both"
    );
    assert_eq!(host.spawned().len(), 1, "{:?}", host.given());
    assert_eq!(
        host.continued(),
        [(
            session.clone(),
            format!("The developer wrote:\n\nAnd the sidebar?\n{JOURNAL_DUTY}")
        )]
    );
    assert_eq!(
        server.summary(&id).await["currentSessionId"],
        session.as_str()
    );

    // After the window a fresh session answers, given the kick-off.
    host.advance(Duration::from_secs(31 * 60));
    server.post(&id, "Still there?").await;
    let third = server.answer(&id, 6).await;
    assert_ne!(third["forkSessionId"], session.as_str());
    assert_eq!(host.spawned().len(), 2);
    assert!(
        host.spawned()[1].1.contains("Still there?"),
        "the kick-off carries the turns"
    );
    server.shutdown();
}

/// A message in a conversation whose session has been let go (its
/// stickiness window passed) starts a fresh fork from the latest journal,
/// and that fork's kick-off names the conversation, carries its last
/// `manager.conversation-kickoff-turns` turns (not the older ones) and says
/// how to read the rest (`FM-AREQ47`; FM17 of
/// `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`).
#[tokio::test]
async fn manager_conversation_kickoff_names_conversation_and_history() {
    use ah_rest_server::manager_conversation_reply::DEFAULT_KICKOFF_TURNS;

    let workspace = workspace();
    let host = ScriptedForks::new();
    let server = ConversationServer::start(&host, &workspace).await;

    // Four exchanges in one live back-and-forth: eight turns, one session.
    let id = server.create("Message one").await;
    server.answer(&id, 2).await;
    for (seq, text) in [
        (3, "Message two"),
        (5, "Message three"),
        (7, "Message four"),
    ] {
        server.post(&id, text).await;
        server.answer(&id, seq + 1).await;
    }
    assert_eq!(host.spawned().len(), 1, "{:?}", host.given());
    let retired = host.spawned()[0].0.clone();

    // The journal moves on while the conversation rests, and the session's
    // window passes.
    let latest = write_entry(workspace.path(), "while-the-conversation-rested");
    host.advance(Duration::from_secs(31 * 60));
    server.post(&id, "Message five").await;
    let answer = server.answer(&id, 10).await;

    assert_eq!(host.spawned().len(), 2, "{:?}", host.given());
    let (fresh, kickoff, entries) = host.spawned()[1].clone();
    assert_ne!(fresh, retired, "a fresh fork, not the retired session");
    assert_eq!(answer["forkSessionId"], fresh.as_str(), "{answer}");
    assert!(
        entries.contains(&latest),
        "seeded from the latest journal: {entries:?}"
    );
    // It names the conversation and says how to read its history.
    assert!(
        kickoff.contains(&format!("Conversation: {id}")),
        "{kickoff}"
    );
    assert!(
        kickoff.contains(&format!("ah agent conversation history {id}")),
        "{kickoff}"
    );
    // Its last turns, the new message among them; the older ones are left
    // to the history command.
    assert_eq!(
        DEFAULT_KICKOFF_TURNS, 6,
        "the turns below assume the default"
    );
    assert!(kickoff.contains("(6 of 9)"), "{kickoff}");
    // By the turn headers: the first message may also be the title.
    for shown in 4..=9 {
        assert!(
            kickoff.contains(&format!("### Turn {shown} —")),
            "turn {shown}: {kickoff}"
        );
    }
    for left in 1..=3 {
        assert!(
            !kickoff.contains(&format!("### Turn {left} —")),
            "turn {left}: {kickoff}"
        );
    }
    assert!(
        kickoff.contains("Message five"),
        "the new message: {kickoff}"
    );
    assert!(!kickoff.contains("Message two"), "{kickoff}");
    server.shutdown();
}

/// The conversation's fused stream as `(kind, data)` frames, read until
/// `done` holds for what was read, or until ten seconds pass, which fails.
async fn stream_until(
    server: &ConversationServer,
    id: &str,
    done: impl Fn(&[(String, serde_json::Value)]) -> bool,
) -> Vec<(String, serde_json::Value)> {
    use futures::StreamExt as _;
    let response = server.client.get(format!("{}/{id}/events", server.base)).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let mut bytes = response.bytes_stream();
    let mut buffer = String::new();
    let mut frames = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !done(&frames) {
        let chunk = tokio::time::timeout_at(deadline, bytes.next())
            .await
            .unwrap_or_else(|_| panic!("the stream did not get there: {frames:?}"))
            .expect("the stream is open")
            .expect("a chunk");
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(end) = buffer.find("\n\n") {
            let raw: String = buffer.drain(..end + 2).collect();
            let kind = raw.lines().find_map(|l| l.strip_prefix("event:")).map(str::trim);
            let data = raw.lines().find_map(|l| l.strip_prefix("data:")).map(str::trim);
            if let (Some(kind), Some(data)) = (kind, data) {
                frames.push((kind.to_string(), serde_json::from_str(data).unwrap()));
            }
        }
    }
    frames
}

fn lineage(frames: &[(String, serde_json::Value)]) -> Vec<(String, bool, u64)> {
    frames
        .iter()
        .filter(|(kind, _)| kind == "lineage")
        .map(|(_, data)| {
            (
                data["sessionId"].as_str().unwrap().to_string(),
                data["reused"].as_bool().unwrap(),
                data["forTurn"].as_u64().unwrap(),
            )
        })
        .collect()
}

/// The turn router (`specs/Manager-Agent.md` § Manager Conversations, "The
/// turn router"; FM27 slice 2 of
/// `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`) decides
/// where each operator turn goes and records the decision as soon as it is
/// made, before the session's reply: within the window the conversation's own
/// session is kept; after it a fresh fork takes the turn; and inside the
/// window a journal that moved on also gets a fresh fork. The client reads
/// one continuous conversation, whose lineage frames alone tell the sessions
/// apart.
#[tokio::test]
async fn a_turn_after_the_stickiness_window_lands_in_a_new_fork() {
    let workspace = workspace();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let host = Arc::new(ScriptedForks::with_gate(Some(gate.clone())));
    let server = ConversationServer::start(&host, &workspace).await;

    // The first turn's decision is on the stream while its session is still
    // answering (the gate holds the reply).
    let id = server.create("Where is the ledger?").await;
    let early = stream_until(&server, &id, |frames| !lineage(frames).is_empty()).await;
    let first = lineage(&early)[0].clone();
    assert_eq!(
        (first.1, first.2),
        (false, 1),
        "a fresh session for turn 1: {early:?}"
    );
    assert!(
        !early.iter().any(|(kind, data)| kind == "turn" && data["author"] == "manager"),
        "recorded before the reply: {early:?}"
    );
    gate.add_permits(1);
    server.answer(&id, 2).await;

    // Within the window: the same session, kept.
    server.post(&id, "And the sidebar?").await;
    gate.add_permits(1);
    server.answer(&id, 4).await;

    // After the window: a new fork.
    host.advance(Duration::from_secs(31 * 60));
    server.post(&id, "Still there?").await;
    gate.add_permits(1);
    server.answer(&id, 6).await;

    // Negative control: inside the new fork's window, but the journal moved
    // on, so the router does not keep it.
    let moved = write_entry(workspace.path(), "moved-while-talking");
    server.post(&id, "One more?").await;
    gate.add_permits(1);
    server.answer(&id, 8).await;

    let frames = stream_until(&server, &id, |frames| {
        frames.iter().filter(|(kind, _)| kind == "turn").count() >= 8
    })
    .await;
    let decisions = lineage(&frames);
    assert_eq!(decisions.len(), 4, "{decisions:?}");
    let (s1, s2, s3) = (&decisions[0].0, &decisions[2].0, &decisions[3].0);
    assert_eq!(
        decisions,
        [
            (s1.clone(), false, 1),
            (s1.clone(), true, 3),
            (s2.clone(), false, 5),
            (s3.clone(), false, 7),
        ],
        "kept within the window, new after it, new when the journal moved"
    );
    assert!(s1 != s2 && s2 != s3 && s1 != s3, "{decisions:?}");
    let spawned = host.spawned();
    assert_eq!(spawned.len(), 3, "{:?}", host.given());
    // Each fresh fork's kick-off names the conversation (FM-AREQ47), and the
    // fork the moved journal forced is seeded from the latest journal.
    for (session, kickoff, _) in &spawned[1..] {
        assert!(
            kickoff.contains(&format!("Conversation: {id}")),
            "{session}: {kickoff}"
        );
    }
    assert!(spawned[2].2.contains(&moved), "{:?}", spawned[2].2);
    // One continuous conversation: its turns in order, each Manager turn
    // naming the session its decision named.
    let turns: Vec<&serde_json::Value> =
        frames.iter().filter(|(kind, _)| kind == "turn").map(|(_, data)| data).collect();
    let seqs: Vec<u64> = turns.iter().map(|t| t["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, (1..=8).collect::<Vec<_>>());
    for (turn, decision) in [(1, s1), (3, s1), (5, s2), (7, s3)] {
        assert_eq!(
            turns[turn]["forkSessionId"],
            decision.as_str(),
            "turn {}",
            turn + 1
        );
    }
    server.shutdown();
}
