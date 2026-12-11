// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The long-lived ACP agent host's own decisions: when it starts, keeps or
//! retires the agent process, what it feeds the baseline, how it forks, and
//! what it records as the Manager session and its forked sub-agents.
//!
//! Mocks, and why: the agent process is scripted ([`ScriptedAgent`]),
//! because a real one runs claude-code-acp or agy against a provider; the
//! ACP client those use (`AcpForkHost`) is covered against both agents'
//! mocks by `tests/e2e-tests/acp-client-runs-scenario/tests/manager_fork.rs`.
//! The recorder is in memory ([`MemRecorder`]), because the server's
//! session store is exercised by its own tests; this file checks only what
//! the host asks it to record. The starter ([`ScriptedStarter`]) stands in
//! for `ah agent start`, which launches a real agent; it registers the
//! Manager session as that launch would. The feed ledger is stubbed as in
//! the proxy-fed baseline host's tests, and the feed stage's registry
//! ([`StubRegistry`]) because the proxy's `register_host_session` is built
//! and tested by the proxy; here only when the host registers is checked.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

use ah_manager_agent::seed::{JournalItem, JournalWindow, SeedFile, SeedSource, build_seed};
use ah_rest_api_contract::SessionLogLevel;

use super::*;
use crate::manager_session::{Turn, turn_of};

/// What a scripted agent was asked to do, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    NewSession(String),
    Prompt {
        session: String,
        text: String,
    },
    Fork {
        baseline: String,
        fork: String,
    },
    Close(String),
    Shutdown,
    /// A registration with the feed stage, made while this agent ran.
    Register(String),
}

/// An agent process whose turns reply `reply to <prompt>` at once, except
/// the prompts it is told to fail or to hold.
#[derive(Default)]
struct ScriptedAgent {
    number: usize,
    calls: Mutex<Vec<Call>>,
    sessions: AtomicUsize,
    dead: AtomicBool,
    /// Prompts whose turn fails.
    failing: Mutex<HashSet<String>>,
    /// Prompts whose turn waits until released.
    held: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
    /// Whether forking fails.
    fork_fails: AtomicBool,
    /// When set, `shutdown` signals the first and waits for the second.
    shutdown_hold: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}

impl ScriptedAgent {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn prompts(&self) -> Vec<(String, String)> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Prompt { session, text } => Some((session, text)),
                _ => None,
            })
            .collect()
    }

    fn closed(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Close(session) => Some(session),
                _ => None,
            })
            .collect()
    }

    fn shut_down(&self) -> bool {
        self.calls().contains(&Call::Shutdown)
    }

    fn hold(&self, prompt: &str) -> Arc<tokio::sync::Notify> {
        let gate = Arc::new(tokio::sync::Notify::new());
        self.held.lock().unwrap().insert(prompt.to_string(), gate.clone());
        gate
    }

    fn next_session(&self, kind: &str) -> String {
        let n = self.sessions.fetch_add(1, Ordering::SeqCst);
        format!("p{}-{kind}{n}", self.number)
    }
}

#[async_trait]
impl ManagerAcpAgent for ScriptedAgent {
    async fn new_session(&self) -> anyhow::Result<String> {
        let session = self.next_session("baseline");
        self.calls.lock().unwrap().push(Call::NewSession(session.clone()));
        Ok(session)
    }

    async fn prompt(&self, session: &str, text: &str) -> anyhow::Result<AcpTurn> {
        self.calls.lock().unwrap().push(Call::Prompt {
            session: session.to_string(),
            text: text.to_string(),
        });
        let gate = self.held.lock().unwrap().get(text).cloned();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if self.failing.lock().unwrap().contains(text) {
            anyhow::bail!("the turn of {text:?} failed");
        }
        Ok(AcpTurn {
            text: format!("reply to {text}"),
            stop_reason: Some("end_turn".to_string()),
            updates: Vec::new(),
        })
    }

    async fn fork(&self, baseline: &str) -> anyhow::Result<String> {
        if self.fork_fails.load(Ordering::SeqCst) {
            anyhow::bail!("fork refused");
        }
        let fork = self.next_session("fork");
        self.calls.lock().unwrap().push(Call::Fork {
            baseline: baseline.to_string(),
            fork: fork.clone(),
        });
        Ok(fork)
    }

    async fn close(&self, session: &str) {
        self.calls.lock().unwrap().push(Call::Close(session.to_string()));
    }

    fn is_alive(&self) -> bool {
        !self.dead.load(Ordering::SeqCst)
    }

    async fn shutdown(&self) {
        let hold = self.shutdown_hold.lock().unwrap().take();
        if let Some((entered, release)) = hold {
            entered.notify_one();
            release.notified().await;
        }
        self.dead.store(true, Ordering::SeqCst);
        self.calls.lock().unwrap().push(Call::Shutdown);
    }
}

/// One recorded session.
#[derive(Debug, Clone, Default)]
struct MemSession {
    parent: Option<String>,
    /// The ACP session a fork was opened for.
    fork_of: Option<String>,
    events: Vec<SessionEvent>,
    status: Option<SessionStatus>,
}

/// Records sessions in memory: a prompt as a user input, a turn as its
/// text and the turn end.
#[derive(Default)]
struct MemRecorder {
    sessions: Mutex<HashMap<String, MemSession>>,
    forks: AtomicUsize,
    closes: Mutex<Vec<(String, SessionStatus)>>,
    /// When set, the next `open_fork` signals the first and waits for the
    /// second before it opens the session.
    open_hold: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}

impl MemRecorder {
    fn session(&self, id: &str) -> MemSession {
        self.sessions.lock().unwrap().get(id).cloned().unwrap_or_default()
    }

    fn register(&self, id: &str) {
        self.sessions.lock().unwrap().insert(
            id.to_string(),
            MemSession {
                status: Some(SessionStatus::Running),
                ..MemSession::default()
            },
        );
    }

    fn user_inputs(&self, id: &str) -> Vec<String> {
        self.session(id)
            .events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::UserInput(input) => {
                    Some(String::from_utf8_lossy(&input.content).into_owned())
                }
                _ => None,
            })
            .collect()
    }

    fn closes(&self) -> Vec<(String, SessionStatus)> {
        self.closes.lock().unwrap().clone()
    }
}

#[async_trait]
impl ManagerSessionRecorder for MemRecorder {
    async fn open_fork(&self, manager_session: &str, fork: &str) -> anyhow::Result<String> {
        let hold = self.open_hold.lock().unwrap().take();
        if let Some((reached, release)) = hold {
            reached.notify_one();
            release.notified().await;
        }
        let id = format!("fork-session-{}", self.forks.fetch_add(1, Ordering::SeqCst));
        self.sessions.lock().unwrap().insert(
            id.clone(),
            MemSession {
                parent: Some(manager_session.to_string()),
                fork_of: Some(fork.to_string()),
                status: Some(SessionStatus::Running),
                ..MemSession::default()
            },
        );
        Ok(id)
    }

    async fn record_prompt(&self, session: &str, prompt: &str) -> anyhow::Result<()> {
        let mut sessions = self.sessions.lock().unwrap();
        let recorded = sessions.get_mut(session).context_free(session)?;
        recorded.events.push(SessionEvent::user_input(
            prompt.to_string(),
            "text",
            None,
            None,
            1,
        ));
        Ok(())
    }

    async fn record_turn(&self, session: &str, turn: &AcpTurn) -> anyhow::Result<()> {
        let mut sessions = self.sessions.lock().unwrap();
        let recorded = sessions.get_mut(session).context_free(session)?;
        recorded.events.push(SessionEvent::log(
            SessionLogLevel::Info,
            turn.text.clone(),
            None,
            2,
        ));
        recorded.events.push(SessionEvent::session_awaiting_input("turn", 3));
        Ok(())
    }

    async fn close(&self, session: &str, status: SessionStatus) {
        self.closes.lock().unwrap().push((session.to_string(), status.clone()));
        if let Some(recorded) = self.sessions.lock().unwrap().get_mut(session) {
            recorded.status = Some(status);
        }
    }

    async fn events(&self, session: &str) -> anyhow::Result<Vec<SessionEvent>> {
        Ok(self.session(session).events)
    }

    async fn status(&self, session: &str) -> anyhow::Result<Option<SessionStatus>> {
        Ok(self.session(session).status)
    }

    async fn subscribe(&self, _session: &str) -> Option<broadcast::Receiver<SessionEvent>> {
        None
    }

    fn now_ms(&self) -> u64 {
        0
    }
}

/// An unknown session is an error, as the store's would be.
trait ContextFree<T> {
    fn context_free(self, session: &str) -> anyhow::Result<T>;
}

impl<T> ContextFree<T> for Option<T> {
    fn context_free(self, session: &str) -> anyhow::Result<T> {
        self.ok_or_else(|| anyhow::anyhow!("no session {session} is recorded"))
    }
}

/// What a starter does to each new agent before handing it out.
type Prepare = Box<dyn Fn(&ScriptedAgent) + Send>;

/// Starts scripted agents, each registering its Manager session
/// `manager-<n>` with the recorder, as `ah agent start` registers one.
struct ScriptedStarter {
    recorder: Arc<MemRecorder>,
    agents: Mutex<Vec<Arc<ScriptedAgent>>>,
    /// Applied to each new agent before it is handed out.
    prepare: Mutex<Option<Prepare>>,
    /// Whether starting never ends, as a hung launch.
    hangs: AtomicBool,
}

impl ScriptedStarter {
    fn agents(&self) -> Vec<Arc<ScriptedAgent>> {
        self.agents.lock().unwrap().clone()
    }

    fn agent(&self, n: usize) -> Arc<ScriptedAgent> {
        self.agents()[n].clone()
    }
}

#[async_trait]
impl ManagerAcpAgentStarter for ScriptedStarter {
    async fn start(&self) -> anyhow::Result<StartedAgent> {
        if self.hangs.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let mut agents = self.agents.lock().unwrap();
        let number = agents.len();
        let agent = Arc::new(ScriptedAgent {
            number,
            ..ScriptedAgent::default()
        });
        if let Some(prepare) = self.prepare.lock().unwrap().as_ref() {
            prepare(&agent);
        }
        agents.push(agent.clone());
        let manager_session = format!("manager-{number}");
        self.recorder.register(&manager_session);
        Ok(StartedAgent {
            agent,
            manager_session,
        })
    }
}

/// Answers every feed except those of the baselines it is told the proxy
/// forwarded.
#[derive(Default)]
struct StubLedger {
    forwarded: Mutex<HashSet<String>>,
    asked: Mutex<Vec<(String, String)>>,
    /// Each check's `since_ms`, in order.
    since: Mutex<Vec<u64>>,
}

impl FeedLedger for StubLedger {
    fn answered(&self, session: &str, conversation: &str, since_ms: u64) -> anyhow::Result<bool> {
        self.since.lock().unwrap().push(since_ms);
        self.asked.lock().unwrap().push((session.to_string(), conversation.to_string()));
        Ok(!self.forwarded.lock().unwrap().contains(conversation))
    }
}

struct Fixture {
    starter: Arc<ScriptedStarter>,
    recorder: Arc<MemRecorder>,
    ledger: Arc<StubLedger>,
    host: LongLivedAcpHost,
}

fn fixture() -> Fixture {
    let recorder = Arc::new(MemRecorder::default());
    let starter = Arc::new(ScriptedStarter {
        recorder: recorder.clone(),
        agents: Mutex::new(Vec::new()),
        prepare: Mutex::new(None),
        hangs: AtomicBool::new(false),
    });
    let ledger = Arc::new(StubLedger::default());
    let host = LongLivedAcpHost::new(starter.clone(), recorder.clone(), Some(ledger.clone()))
        .with_timeouts(Duration::from_millis(300), Duration::from_millis(300));
    Fixture {
        starter,
        recorder,
        ledger,
        host,
    }
}

fn entry(n: usize) -> JournalItem {
    JournalItem::Entry(SeedFile {
        path: format!(".ah/manager-journal/2026/11/entry-{n:03}.org"),
        text: format!("entry {n}"),
    })
}

/// The spawn of `event` over a journal of `entries` entries, with `role`
/// as the role prompt.
fn spawn_of(role: &str, entries: usize, event: &str) -> ManagerSpawn {
    let source = SeedSource {
        role_prompt: role.to_string(),
        workspace_index_path: ".ah/workspace-index.md".into(),
        base_index: Some("index".into()),
        journal: (0..entries).map(entry).collect(),
        ..SeedSource::default()
    };
    ManagerSpawn {
        seed: build_seed(&source, JournalWindow::default()),
        event_part: event.to_string(),
        entries: Default::default(),
    }
}

/// The reply the evaluation reads from `session`, as it reads one.
async fn reply_of(host: &LongLivedAcpHost, session: &str) -> String {
    let turn = tokio::time::timeout(Duration::from_secs(5), turn_of(host, session))
        .await
        .expect("the fork's turn ends")
        .expect("the fork replies");
    match turn {
        Turn::Replied(events) => crate::conversation_dispatch::reply_text(&events),
        Turn::Asked(kind) => panic!("the fork asked the operator ({kind:?})"),
    }
}

/// The first spawn starts one process, opens one baseline, feeds it the
/// seed's start and each journal item in order, forks it, and prompts the
/// fork with the event part; the reply is read from the fork's session.
#[tokio::test]
async fn the_first_spawn_starts_feeds_and_forks_one_baseline() {
    let f = fixture();
    let spawn = spawn_of("role", 2, "event A");
    let session = f.host.spawn(&spawn).await.expect("spawned");
    assert_eq!(reply_of(&f.host, &session).await, "reply to event A");

    assert_eq!(f.starter.agents().len(), 1);
    let agent = f.starter.agent(0);
    let items: Vec<&str> = spawn.seed.journal_items().collect();
    let prompts = agent.prompts();
    let expected: Vec<(String, String)> = [
        ("p0-baseline0", spawn.seed.start()),
        ("p0-baseline0", items[0]),
        ("p0-baseline0", items[1]),
        ("p0-fork1", "event A"),
    ]
    .iter()
    .map(|(session, text)| (session.to_string(), text.to_string()))
    .collect();
    assert_eq!(prompts, expected);
    assert!(agent.calls().contains(&Call::Fork {
        baseline: "p0-baseline0".into(),
        fork: "p0-fork1".into()
    }));
    // Every feed was checked against the proxy's ledger, by the Manager
    // session and the baseline's conversation.
    assert_eq!(
        f.ledger.asked.lock().unwrap().clone(),
        vec![("manager-0".to_string(), "p0-baseline0".to_string()); 3]
    );
}

/// The Manager session records the baseline's feeds as its turns; the fork
/// is a sub-session of it holding only its own prompt and turn.
#[tokio::test]
async fn the_manager_session_holds_the_feeds_and_the_fork_is_its_sub_session() {
    let f = fixture();
    let spawn = spawn_of("role", 1, "event A");
    let session = f.host.spawn(&spawn).await.expect("spawned");
    reply_of(&f.host, &session).await;

    let items: Vec<&str> = spawn.seed.journal_items().collect();
    assert_eq!(
        f.recorder.user_inputs("manager-0"),
        [spawn.seed.start(), items[0]]
    );
    let fork = f.recorder.session(&session);
    assert_eq!(fork.parent.as_deref(), Some("manager-0"));
    assert_eq!(fork.fork_of.as_deref(), Some("p0-fork1"));
    assert_eq!(f.recorder.user_inputs(&session), ["event A"]);
}

/// A later spawn whose seed extends the baseline feeds only the new items
/// and forks the same baseline in the same process.
#[tokio::test]
async fn a_later_spawn_feeds_only_the_new_items() {
    let f = fixture();
    let first = f.host.spawn(&spawn_of("role", 2, "event A")).await.expect("first");
    reply_of(&f.host, &first).await;
    let second_spawn = spawn_of("role", 3, "event B");
    let second = f.host.spawn(&second_spawn).await.expect("second");
    assert_eq!(reply_of(&f.host, &second).await, "reply to event B");

    assert_eq!(f.starter.agents().len(), 1, "one process serves both");
    let items: Vec<&str> = second_spawn.seed.journal_items().collect();
    let baseline_prompts: Vec<String> = f
        .starter
        .agent(0)
        .prompts()
        .into_iter()
        .filter(|(session, _)| session == "p0-baseline0")
        .map(|(_, text)| text)
        .collect();
    assert_eq!(
        baseline_prompts.len(),
        4,
        "the start and three items, each once"
    );
    assert_eq!(baseline_prompts[3], items[2]);
    assert_eq!(
        f.recorder.session(&second).parent.as_deref(),
        Some("manager-0")
    );
}

/// A seed that does not extend the baseline (a rolling restart) ends the
/// process and its Manager session, and a new process and Manager session
/// hold the new seed from its start.
#[tokio::test]
async fn a_seed_that_no_longer_extends_the_baseline_starts_a_new_process() {
    let f = fixture();
    let first = f.host.spawn(&spawn_of("role", 2, "event A")).await.expect("first");
    // Ended, as its evaluation ends it once it read the reply: a process
    // with a fork still running outlives its retirement until the fork
    // ends (`a_retired_process_runs_until_its_last_fork_ends`).
    reply_of(&f.host, &first).await;
    f.host.end(&first).await;
    let restarted = spawn_of("new role", 1, "event B");
    let session = f.host.spawn(&restarted).await.expect("second");
    assert_eq!(reply_of(&f.host, &session).await, "reply to event B");

    assert_eq!(f.starter.agents().len(), 2);
    assert!(f.starter.agent(0).shut_down());
    assert!(!f.starter.agent(1).shut_down());
    assert!(
        f.recorder
            .closes()
            .contains(&("manager-0".to_string(), SessionStatus::Completed))
    );
    let items: Vec<&str> = restarted.seed.journal_items().collect();
    assert_eq!(
        f.recorder.user_inputs("manager-1"),
        [restarted.seed.start(), items[0]]
    );
    assert_eq!(
        f.recorder.session(&session).parent.as_deref(),
        Some("manager-1")
    );
}

/// A process that has exited is replaced, and the baseline is rebuilt from
/// the seed the spawn is handed.
#[tokio::test]
async fn a_dead_process_is_restarted_and_the_baseline_rebuilt_from_the_seed() {
    let f = fixture();
    let first = f.host.spawn(&spawn_of("role", 2, "event A")).await.expect("first");
    reply_of(&f.host, &first).await;
    f.host.end(&first).await;
    f.starter.agent(0).dead.store(true, Ordering::SeqCst);
    let spawn = spawn_of("role", 2, "event B");
    let session = f.host.spawn(&spawn).await.expect("second");
    assert_eq!(reply_of(&f.host, &session).await, "reply to event B");

    assert_eq!(f.starter.agents().len(), 2);
    assert!(f.recorder.closes().contains(&("manager-0".to_string(), SessionStatus::Failed)));
    assert_eq!(
        f.recorder.user_inputs("manager-1").len(),
        3,
        "the whole seed, fed again"
    );
}

/// A feed turn that does not end within its limit fails the spawn and
/// ends the process; the next spawn starts another.
#[tokio::test]
async fn a_stuck_feed_ends_the_process() {
    let f = fixture();
    let spawn = spawn_of("role", 1, "event A");
    let item = spawn.seed.journal_items().next().expect("an item").to_string();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(move |agent: &ScriptedAgent| {
        if agent.number == 0 {
            // Never released.
            std::mem::forget(agent.hold(&item));
        }
    }));
    let error = f.host.spawn(&spawn).await.expect_err("the feed is stuck");
    assert!(
        format!("{error:#}").contains("did not end within"),
        "{error:#}"
    );
    assert!(f.starter.agent(0).shut_down());
    assert!(f.recorder.closes().contains(&("manager-0".to_string(), SessionStatus::Failed)));

    let session = f.host.spawn(&spawn).await.expect("a new process");
    assert_eq!(reply_of(&f.host, &session).await, "reply to event A");
    assert_eq!(f.starter.agents().len(), 2);
}

/// A feed the proxy forwarded instead of answering fails the spawn and ends
/// the process: the baseline would hold a model's reply, not the journal.
#[tokio::test]
async fn a_feed_the_proxy_did_not_answer_ends_the_process() {
    let f = fixture();
    f.ledger.forwarded.lock().unwrap().insert("p0-baseline0".to_string());
    let error = f.host.spawn(&spawn_of("role", 1, "event A")).await.expect_err("forwarded");
    assert!(format!("{error:#}").contains("did not answer"), "{error:#}");
    assert!(f.starter.agent(0).shut_down());
    assert!(f.recorder.closes().contains(&("manager-0".to_string(), SessionStatus::Failed)));
    assert!(
        f.recorder.session("fork-session-0").parent.is_none(),
        "no fork was recorded"
    );
}

/// agy's feeds are real model turns: with no ledger nothing is checked.
#[tokio::test]
async fn without_a_ledger_the_feeds_are_not_checked() {
    let recorder = Arc::new(MemRecorder::default());
    let starter = Arc::new(ScriptedStarter {
        recorder: recorder.clone(),
        agents: Mutex::new(Vec::new()),
        prepare: Mutex::new(None),
        hangs: AtomicBool::new(false),
    });
    let host = LongLivedAcpHost::new(starter.clone(), recorder.clone(), None)
        .with_timeouts(Duration::from_millis(300), Duration::from_millis(300));
    let session = host.spawn(&spawn_of("role", 1, "event A")).await.expect("spawned");
    assert_eq!(reply_of(&host, &session).await, "reply to event A");
}

/// A fork the agent refuses fails the spawn and ends the process.
#[tokio::test]
async fn a_refused_fork_ends_the_process() {
    let f = fixture();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(|agent: &ScriptedAgent| {
        agent.fork_fails.store(true, Ordering::SeqCst);
    }));
    let error = f.host.spawn(&spawn_of("role", 1, "event A")).await.expect_err("refused");
    assert!(format!("{error:#}").contains("could not fork"), "{error:#}");
    assert!(f.starter.agent(0).shut_down());
    assert!(f.recorder.closes().contains(&("manager-0".to_string(), SessionStatus::Failed)));
}

/// A fork whose turn fails is ended at once as failed, so the evaluation
/// reads the failure instead of waiting; the process keeps running.
#[tokio::test]
async fn a_failed_fork_turn_fails_its_session_only() {
    let f = fixture();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(|agent: &ScriptedAgent| {
        agent.failing.lock().unwrap().insert("event A".to_string());
    }));
    let session = f.host.spawn(&spawn_of("role", 1, "event A")).await.expect("spawned");
    let error = tokio::time::timeout(Duration::from_secs(5), turn_of(&f.host, &session))
        .await
        .expect("the turn ends")
        .err()
        .expect("no reply");
    assert!(format!("{error}").contains("without replying"), "{error}");
    assert!(f.recorder.closes().contains(&(session.clone(), SessionStatus::Failed)));
    assert!(f.starter.agent(0).closed().contains(&"p0-fork1".to_string()));
    // The evaluation's end finds it ended and changes nothing.
    f.host.end(&session).await;
    assert_eq!(
        f.recorder.closes().iter().filter(|(closed, _)| *closed == session).count(),
        1
    );
    f.host.spawn(&spawn_of("role", 1, "event B")).await.expect("same process");
    assert_eq!(f.starter.agents().len(), 1);
}

/// A fork turn that times out fails its session and retires the process at
/// the next spawn, not before: another fork may still be running on it.
#[tokio::test]
async fn a_timed_out_fork_turn_retires_the_process_at_the_next_spawn() {
    let f = fixture();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(|agent: &ScriptedAgent| {
        if agent.number == 0 {
            std::mem::forget(agent.hold("event A"));
        }
    }));
    let session = f.host.spawn(&spawn_of("role", 1, "event A")).await.expect("spawned");
    let outcome = tokio::time::timeout(Duration::from_secs(5), turn_of(&f.host, &session))
        .await
        .expect("the turn ends");
    assert!(outcome.is_err(), "a timed-out fork does not reply");
    assert!(f.recorder.closes().contains(&(session.clone(), SessionStatus::Failed)));
    assert!(f.starter.agent(0).closed().contains(&"p0-fork1".to_string()));
    assert!(
        !f.starter.agent(0).shut_down(),
        "not retired while forks may run"
    );

    let next = f.host.spawn(&spawn_of("role", 1, "event B")).await.expect("next");
    assert_eq!(reply_of(&f.host, &next).await, "reply to event B");
    assert!(f.starter.agent(0).shut_down());
    assert!(f.recorder.closes().contains(&("manager-0".to_string(), SessionStatus::Failed)));
    assert_eq!(f.starter.agents().len(), 2);
}

/// Forks' turns run outside the baseline's lock: a second spawn is made
/// and answered while the first fork's turn is still running (agy's
/// concurrent forks).
#[tokio::test]
async fn a_fork_turn_in_flight_does_not_hold_up_the_next_spawn() {
    let f = fixture();
    let gate = Arc::new(Mutex::new(None::<Arc<tokio::sync::Notify>>));
    let slot = gate.clone();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(move |agent: &ScriptedAgent| {
        *slot.lock().unwrap() = Some(agent.hold("event A"));
    }));
    let host = f.host.with_timeouts(Duration::from_millis(300), Duration::from_secs(10));
    let first = host.spawn(&spawn_of("role", 1, "event A")).await.expect("first");
    let second = tokio::time::timeout(
        Duration::from_secs(5),
        host.spawn(&spawn_of("role", 1, "event B")),
    )
    .await
    .expect("not held up by the first fork's turn")
    .expect("second");
    assert_eq!(reply_of(&host, &second).await, "reply to event B");
    assert!(
        f.recorder.events(&first).await.expect("events").len() <= 1,
        "still in its turn"
    );
    gate.lock().unwrap().clone().expect("held").notify_one();
    assert_eq!(reply_of(&host, &first).await, "reply to event A");
}

/// Ending a fork that replied releases its ACP session and ends its
/// session as completed; ending one still in its turn stops the turn and
/// ends it as cancelled.
#[tokio::test]
async fn ending_a_fork_releases_it() {
    let f = fixture();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(|agent: &ScriptedAgent| {
        std::mem::forget(agent.hold("event B"));
    }));
    let host = f.host.with_timeouts(Duration::from_millis(300), Duration::from_secs(10));
    let replied = host.spawn(&spawn_of("role", 1, "event A")).await.expect("first");
    reply_of(&host, &replied).await;
    host.end(&replied).await;
    let running = host.spawn(&spawn_of("role", 1, "event B")).await.expect("second");
    host.end(&running).await;

    let agent = f.starter.agent(0);
    assert_eq!(agent.closed(), ["p0-fork1", "p0-fork2"]);
    assert_eq!(
        f.recorder.closes(),
        [
            (replied, SessionStatus::Completed),
            (running, SessionStatus::Cancelled)
        ]
    );
    assert!(
        !agent.shut_down(),
        "ending a fork leaves the process running"
    );
}

/// Shutting the host down ends the forks still running, the process and
/// its Manager session.
#[tokio::test]
async fn shutdown_ends_the_forks_and_the_process() {
    let f = fixture();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(|agent: &ScriptedAgent| {
        std::mem::forget(agent.hold("event A"));
    }));
    let host = f.host.with_timeouts(Duration::from_millis(300), Duration::from_secs(10));
    let fork = host.spawn(&spawn_of("role", 1, "event A")).await.expect("spawned");
    host.shutdown().await;

    let agent = f.starter.agent(0);
    assert!(agent.shut_down());
    assert!(agent.closed().contains(&"p0-fork1".to_string()));
    let closes = f.recorder.closes();
    assert!(closes.contains(&(fork, SessionStatus::Cancelled)));
    assert!(closes.contains(&("manager-0".to_string(), SessionStatus::Completed)));
}

/// Registers into the latest agent's call log, so the order against its
/// prompts can be checked; fails the registrations it is told to.
struct StubRegistry {
    starter: Arc<ScriptedStarter>,
    fail_baseline: AtomicBool,
    fail_fork: AtomicBool,
}

impl StubRegistry {
    fn log(&self, entry: String) {
        let agent = self.starter.agents().last().cloned().expect("an agent runs");
        agent.calls.lock().unwrap().push(Call::Register(entry));
    }
}

#[async_trait]
impl HostSessionRegistry for StubRegistry {
    async fn register_baseline(
        &self,
        manager_session: &str,
        conversation: &str,
    ) -> anyhow::Result<()> {
        if self.fail_baseline.load(Ordering::SeqCst) {
            anyhow::bail!("the state directory is not writable");
        }
        self.log(format!("baseline {conversation} of {manager_session}"));
        Ok(())
    }

    async fn register_fork(
        &self,
        manager_session: &str,
        fork: &str,
        baseline: &str,
    ) -> anyhow::Result<()> {
        if self.fail_fork.load(Ordering::SeqCst) {
            anyhow::bail!("the state directory is not writable");
        }
        self.log(format!("fork {fork} of {baseline} of {manager_session}"));
        Ok(())
    }
}

fn registry_of(f: &Fixture) -> Arc<StubRegistry> {
    Arc::new(StubRegistry {
        starter: f.starter.clone(),
        fail_baseline: AtomicBool::new(false),
        fail_fork: AtomicBool::new(false),
    })
}

/// The baseline is registered with the feed stage after `session/new` and
/// before its first prompt, and each fork after `session/fork` and before
/// its prompt: a request sent before its registration is forwarded.
#[tokio::test]
async fn baselines_and_forks_are_registered_before_their_first_prompt() {
    let f = fixture();
    let registry = registry_of(&f);
    let host = f.host.with_registry(registry.clone());
    let session = host.spawn(&spawn_of("role", 1, "event A")).await.expect("spawned");
    reply_of(&host, &session).await;

    let calls = f.starter.agent(0).calls();
    let position = |wanted: &Call| calls.iter().position(|call| call == wanted).expect("made");
    let baseline_registered =
        position(&Call::Register("baseline p0-baseline0 of manager-0".into()));
    let fork_registered = position(&Call::Register(
        "fork p0-fork1 of p0-baseline0 of manager-0".into(),
    ));
    let first_feed = calls
        .iter()
        .position(|call| matches!(call, Call::Prompt { session, .. } if session == "p0-baseline0"))
        .expect("fed");
    let fork_prompt = calls
        .iter()
        .position(|call| matches!(call, Call::Prompt { session, .. } if session == "p0-fork1"))
        .expect("prompted");
    assert!(position(&Call::NewSession("p0-baseline0".into())) < baseline_registered);
    assert!(baseline_registered < first_feed, "{calls:?}");
    assert!(fork_registered < fork_prompt, "{calls:?}");
}

/// A baseline that cannot be registered would have its feeds forwarded to
/// the model: the spawn fails and the process ends before any feed.
#[tokio::test]
async fn a_baseline_that_cannot_be_registered_ends_the_process() {
    let f = fixture();
    let registry = registry_of(&f);
    registry.fail_baseline.store(true, Ordering::SeqCst);
    let host = f.host.with_registry(registry);
    let error = host.spawn(&spawn_of("role", 1, "event A")).await.expect_err("refused");
    assert!(
        format!("{error:#}").contains("could not register"),
        "{error:#}"
    );
    let agent = f.starter.agent(0);
    assert!(agent.shut_down());
    assert!(agent.prompts().is_empty(), "nothing is fed unregistered");
    assert!(f.recorder.closes().contains(&("manager-0".to_string(), SessionStatus::Failed)));
}

/// A fork that cannot be registered still runs: the stage forwards it all
/// the same, and only its cache record is lost.
#[tokio::test]
async fn a_fork_that_cannot_be_registered_still_runs() {
    let f = fixture();
    let registry = registry_of(&f);
    registry.fail_fork.store(true, Ordering::SeqCst);
    let host = f.host.with_registry(registry);
    let session = host.spawn(&spawn_of("role", 1, "event A")).await.expect("spawned");
    assert_eq!(reply_of(&host, &session).await, "reply to event A");
}

/// A process retired while a fork of it still runs (here by a rolling
/// restart: the role prompt changed) is stopped, and its Manager session
/// ended, only when that fork ends; the new process serves the next spawn.
#[tokio::test]
async fn a_retired_process_runs_until_its_last_fork_ends() {
    let f = fixture();
    let gate = Arc::new(Mutex::new(None::<Arc<tokio::sync::Notify>>));
    let slot = gate.clone();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(move |agent: &ScriptedAgent| {
        if agent.number == 0 {
            *slot.lock().unwrap() = Some(agent.hold("event A"));
        }
    }));
    let host = f.host.with_timeouts(Duration::from_millis(300), Duration::from_secs(10));
    let first = host.spawn(&spawn_of("role", 1, "event A")).await.expect("first");
    let second = host.spawn(&spawn_of("new role", 1, "event B")).await.expect("second");
    assert_eq!(reply_of(&host, &second).await, "reply to event B");
    assert_eq!(f.starter.agents().len(), 2);
    let old = f.starter.agent(0);
    assert!(!old.shut_down(), "its fork still runs");
    assert!(!f.recorder.closes().iter().any(|(closed, _)| closed == "manager-0"));

    gate.lock().unwrap().clone().expect("held").notify_one();
    assert_eq!(reply_of(&host, &first).await, "reply to event A");
    host.end(&first).await;
    assert!(old.shut_down(), "stopped when its last fork ended");
    assert!(
        f.recorder
            .closes()
            .contains(&("manager-0".to_string(), SessionStatus::Completed))
    );
    assert!(!f.starter.agent(1).shut_down());
}

/// A fork whose evaluation never ends it (the evaluation was lost) is ended
/// by the host once its turn has been over for the feed limit, so the
/// retired process it was the last fork of is stopped, not kept until
/// shutdown (second review of the host, 2026-11-17).
#[tokio::test]
async fn a_fork_its_evaluation_never_ends_is_ended_after_the_feed_limit() {
    let f = fixture();
    let limit = Duration::from_secs(2);
    let host = f.host.with_timeouts(limit, Duration::from_secs(10));
    let lost = host.spawn(&spawn_of("role", 1, "event A")).await.expect("first");
    assert_eq!(reply_of(&host, &lost).await, "reply to event A");
    // Never ended. A new role retires the process while the fork is live.
    let second = host.spawn(&spawn_of("new role", 1, "event B")).await.expect("second");
    let old = f.starter.agent(0);
    assert!(!old.shut_down(), "the lost fork still holds its process");
    let deadline = tokio::time::Instant::now() + limit * 4;
    while !old.shut_down() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the lost fork kept its retired process running"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let closes = f.recorder.closes();
    assert!(
        closes.contains(&(lost.clone(), SessionStatus::Completed)),
        "{closes:?}"
    );
    assert!(
        closes.contains(&("manager-0".to_string(), SessionStatus::Completed)),
        "{closes:?}"
    );
    // The process serving spawns runs on.
    assert!(!f.starter.agent(1).shut_down());
    assert_eq!(reply_of(&host, &second).await, "reply to event B");
    host.end(&second).await;
}

/// A shutdown does not queue behind a spawn that holds the baseline's lock
/// while its feed hangs: the spawn fails at once and its process is
/// stopped, well within the feed limit the feed would otherwise run to
/// (second review of the host, 2026-11-17).
#[tokio::test]
async fn shutdown_does_not_wait_for_a_spawns_feeds() {
    let f = fixture();
    let spawn = spawn_of("role", 1, "event A");
    let item = spawn.seed.journal_items().next().expect("an item").to_string();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(move |agent: &ScriptedAgent| {
        if agent.number == 0 {
            // Never released: the feed runs to its limit unless cut off.
            std::mem::forget(agent.hold(&item));
        }
    }));
    let limit = Duration::from_secs(20);
    let host = Arc::new(f.host.with_timeouts(limit, limit));
    let spawning = {
        let host = host.clone();
        tokio::spawn(async move { host.spawn(&spawn).await })
    };
    // The process is up and its feed is hanging.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while f.starter.agents().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "no process was started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    tokio::time::timeout(Duration::from_secs(5), host.shutdown())
        .await
        .expect("the shutdown does not wait for the hanging feed");
    let error = spawning.await.expect("the spawn task").expect_err("the spawn is given up");
    assert!(format!("{error:#}").contains("shut down"), "{error:#}");
    assert!(f.starter.agent(0).shut_down(), "its process is stopped");
}

/// After shutdown no spawn starts a process: the Manager is being
/// reinstalled or the server is stopping.
#[tokio::test]
async fn a_spawn_after_shutdown_fails() {
    let f = fixture();
    f.host.spawn(&spawn_of("role", 1, "event A")).await.expect("spawned");
    f.host.shutdown().await;
    let error = f.host.spawn(&spawn_of("role", 1, "event B")).await.expect_err("shut down");
    assert!(format!("{error:#}").contains("shut down"), "{error:#}");
    assert_eq!(f.starter.agents().len(), 1, "no process was started");
}

/// A spawn whose process start hangs fails within the limit, and does not
/// keep the shutdown waiting.
#[tokio::test]
async fn a_hung_start_fails_the_spawn() {
    let f = fixture();
    f.starter.hangs.store(true, Ordering::SeqCst);
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        f.host.spawn(&spawn_of("role", 1, "event A")),
    )
    .await
    .expect("bounded")
    .expect_err("did not start");
    assert!(format!("{error:#}").contains("did not start"), "{error:#}");
    tokio::time::timeout(Duration::from_secs(5), f.host.shutdown())
        .await
        .expect("bounded");
}

/// Each feed's ledger check starts after the previous feed ended, so the
/// previous feed's record is never taken for the next one's answer.
#[tokio::test]
async fn each_feed_is_checked_from_after_the_previous_one() {
    let f = fixture();
    f.host.spawn(&spawn_of("role", 4, "event A")).await.expect("spawned");
    let since = f.ledger.since.lock().unwrap().clone();
    assert_eq!(since.len(), 5);
    assert!(since.windows(2).all(|pair| pair[0] < pair[1]), "{since:?}");
}

/// A fork turn that fails at once, on a multi-threaded runtime where its
/// task may run before `spawn` returns, still ends its session as failed:
/// the turn starts only once the fork is registered to be ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_turn_that_fails_at_once_is_always_ended() {
    let f = fixture();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(|agent: &ScriptedAgent| {
        for n in 0..20 {
            agent.failing.lock().unwrap().insert(format!("event {n}"));
        }
    }));
    for n in 0..20 {
        let session = f
            .host
            .spawn(&spawn_of("role", 1, &format!("event {n}")))
            .await
            .expect("spawned");
        let failed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if f.recorder.status(&session).await.expect("status") == Some(SessionStatus::Failed)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(failed.is_ok(), "fork {n} was never ended");
    }
}

/// A fork being opened, after its spawn released the baseline's lock but
/// before it is registered, still keeps its process: a spawn that retires
/// the process meanwhile (here a rolling restart) does not stop it under
/// the fork.
#[tokio::test]
async fn a_fork_being_opened_keeps_its_retired_process() {
    let f = fixture();
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *f.recorder.open_hold.lock().unwrap() = Some((reached.clone(), release.clone()));
    let host = &f.host;
    let first = spawn_of("role", 1, "event A");
    let restarted = spawn_of("new role", 1, "event B");
    let (first, second) = tokio::join!(host.spawn(&first), async {
        reached.notified().await;
        let second = host.spawn(&restarted).await;
        assert!(
            !f.starter.agent(0).shut_down(),
            "a fork of it is being opened"
        );
        release.notify_one();
        second
    });
    let (first, second) = (first.expect("first"), second.expect("second"));
    assert_eq!(reply_of(host, &first).await, "reply to event A");
    assert_eq!(reply_of(host, &second).await, "reply to event B");
    assert!(!f.starter.agent(0).shut_down());
    host.end(&first).await;
    assert!(
        f.starter.agent(0).shut_down(),
        "stopped when its last fork ended"
    );
    assert!(
        f.recorder
            .closes()
            .contains(&("manager-0".to_string(), SessionStatus::Completed))
    );
}

/// Shutdown does not return while a retired process is still being
/// stopped by its last fork's end (here the fork's turn failed): the server
/// may exit right after it, and the process would be left running.
#[tokio::test]
async fn shutdown_waits_for_a_retired_process_being_stopped() {
    let f = fixture();
    let gate = Arc::new(Mutex::new(None::<Arc<tokio::sync::Notify>>));
    let slot = gate.clone();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(move |agent: &ScriptedAgent| {
        if agent.number == 0 {
            *slot.lock().unwrap() = Some(agent.hold("event A"));
            agent.failing.lock().unwrap().insert("event A".to_string());
        }
    }));
    let host = f.host.with_timeouts(Duration::from_millis(300), Duration::from_secs(10));
    host.spawn(&spawn_of("role", 1, "event A")).await.expect("first");
    // A rolling restart retires process 0; its fork keeps it running.
    host.spawn(&spawn_of("new role", 1, "event B")).await.expect("second");
    let old = f.starter.agent(0);
    let (entered, release) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    *old.shutdown_hold.lock().unwrap() = Some((entered.clone(), release.clone()));
    // The fork's turn fails: its task ends the fork and starts stopping
    // process 0, which hangs until released.
    gate.lock().unwrap().clone().expect("held").notify_one();
    entered.notified().await;

    let returned = AtomicBool::new(false);
    tokio::join!(
        async {
            host.shutdown().await;
            returned.store(true, Ordering::SeqCst);
        },
        async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(
                !returned.load(Ordering::SeqCst),
                "returned while process 0 was being stopped"
            );
            release.notify_one();
        }
    );
    assert!(old.shut_down());
    assert!(
        f.recorder
            .closes()
            .contains(&("manager-0".to_string(), SessionStatus::Completed))
    );
}

/// An evaluation's end dropped before it stopped the retired process its
/// fork kept (a cancelled caller) does not hold the shutdown up: the stop
/// was counted when the fork was taken, and uncounted when it was dropped.
#[tokio::test]
async fn a_dropped_end_does_not_hold_up_the_shutdown() {
    let f = fixture();
    let gate = Arc::new(Mutex::new(None::<Arc<tokio::sync::Notify>>));
    let slot = gate.clone();
    *f.starter.prepare.lock().unwrap() = Some(Box::new(move |agent: &ScriptedAgent| {
        if agent.number == 0 {
            *slot.lock().unwrap() = Some(agent.hold("event A"));
        }
    }));
    let host = f.host.with_timeouts(Duration::from_millis(300), Duration::from_secs(10));
    let first = host.spawn(&spawn_of("role", 1, "event A")).await.expect("first");
    // A rolling restart retires process 0; fork A keeps it running.
    host.spawn(&spawn_of("new role", 1, "event B")).await.expect("second");
    // The end is polled once (it takes the fork and the retired process,
    // then waits for the aborted turn) and dropped.
    // Boxed, not `tokio::pin!`ed: that shadows the future with a pinned
    // reference, whose drop would leave the future itself alive.
    let mut end = Box::pin(host.end(&first));
    assert!(
        futures::poll!(end.as_mut()).is_pending(),
        "the aborted turn is awaited"
    );
    drop(end);
    tokio::time::timeout(Duration::from_secs(5), host.shutdown())
        .await
        .expect("the shutdown is not held up by the dropped end");
    assert!(
        f.starter.agent(0).shut_down(),
        "the shutdown stopped what the end did not"
    );
    drop(gate);
}
