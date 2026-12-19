// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The proxy-fed baseline host's own decisions: which launches it makes, in
//! what order, with which `managerFeed` setting, and when it gives a
//! baseline up.
//!
//! Mocks, and why: the launcher is scripted ([`ScriptedLauncher`]) because
//! a real launch runs Claude Code through the capture proxy against a
//! provider; what the server does with the launch's request is covered by
//! the `managerFeed` tests of task creation and of the executor. The ledger
//! is stubbed ([`StubLedger`]) for the same reason, except in
//! [`the_ledger_is_read_as_the_feed_stage_writes_it`], which reads a record
//! the proxy's own feed stage wrote.

use std::collections::HashSet;
use std::sync::Mutex;

use ah_domain_types::manager_feed::{ManagerFeedRole, ManagerFeedSpec};
use ah_manager_agent::seed::{JournalItem, JournalWindow, SeedFile, SeedSource, build_seed};
use ah_rest_api_contract::SessionLogLevel;

use super::*;

/// One launch the host made.
#[derive(Debug, Clone)]
struct Launch {
    session: String,
    prompt: String,
    role: String,
    settings: serde_json::Map<String, serde_json::Value>,
    parent: Option<String>,
}

impl Launch {
    fn feed(&self) -> &serde_json::Value {
        &self.settings[SETTING_MANAGER_FEED]
    }
}

/// Launches sessions that end their turn at once, except the launches it is
/// told to fail or keep silent.
#[derive(Default)]
struct ScriptedLauncher {
    launches: Mutex<Vec<Launch>>,
    ended: Mutex<Vec<String>>,
    /// Launch numbers (from 0) whose launch fails.
    failing: Mutex<HashSet<usize>>,
    /// Launch numbers whose session never ends its turn.
    silent: Mutex<HashSet<usize>>,
    /// Launch numbers whose session completes without parking and without
    /// text, as a native `--resume S` feed does: it exits before the
    /// recorder's quiet-period turn end is emitted, and its recorder skips
    /// S's transcript, which existed before the launch.
    completing: Mutex<HashSet<usize>>,
}

impl ScriptedLauncher {
    fn launches(&self) -> Vec<Launch> {
        self.launches.lock().unwrap().clone()
    }

    fn ended(&self) -> Vec<String> {
        self.ended.lock().unwrap().clone()
    }

    fn number(session: &str) -> usize {
        session.trim_start_matches('s').parse().expect("a scripted session id")
    }
}

#[async_trait]
impl ManagerSessionHost for ScriptedLauncher {
    async fn spawn(&self, _spawn: &ManagerSpawn) -> anyhow::Result<String> {
        anyhow::bail!("the proxy-fed host launches, it does not spawn through its launcher")
    }

    async fn end(&self, session: &str) {
        self.ended.lock().unwrap().push(session.to_string());
    }

    async fn events(&self, session: &str) -> anyhow::Result<Vec<SessionEvent>> {
        if self.silent.lock().unwrap().contains(&Self::number(session)) {
            return Ok(Vec::new());
        }
        if self.completing.lock().unwrap().contains(&Self::number(session)) {
            // No text either: a `--resume S` feed's recorder skips S's
            // transcript, which existed before the launch.
            return Ok(vec![SessionEvent::status(SessionStatus::Completed, 1)]);
        }
        Ok(vec![
            SessionEvent::log(SessionLogLevel::Info, "Noted.".to_string(), None, 1),
            SessionEvent::session_awaiting_input("turn", 2),
        ])
    }

    async fn status(&self, session: &str) -> anyhow::Result<Option<SessionStatus>> {
        if self.completing.lock().unwrap().contains(&Self::number(session)) {
            return Ok(Some(SessionStatus::Completed));
        }
        Ok(Some(SessionStatus::Running))
    }

    async fn subscribe(&self, _session: &str) -> Option<broadcast::Receiver<SessionEvent>> {
        None
    }

    fn now_ms(&self) -> u64 {
        0
    }
}

#[async_trait]
impl ManagerLauncher for ScriptedLauncher {
    async fn launch(
        &self,
        prompt: String,
        role: &str,
        settings: serde_json::Map<String, serde_json::Value>,
        parent: Option<&str>,
    ) -> anyhow::Result<String> {
        let mut launches = self.launches.lock().unwrap();
        let number = launches.len();
        let session = format!("s{number}");
        launches.push(Launch {
            session: session.clone(),
            prompt,
            role: role.to_string(),
            settings,
            parent: parent.map(str::to_string),
        });
        if self.failing.lock().unwrap().contains(&number) {
            anyhow::bail!("launch {number} refused");
        }
        Ok(session)
    }
}

/// Answers every feed session except those it is told the proxy forwarded.
#[derive(Default)]
struct StubLedger {
    forwarded: Mutex<HashSet<String>>,
}

impl FeedLedger for StubLedger {
    fn answered(&self, session: &str, _conversation: &str, _since_ms: u64) -> anyhow::Result<bool> {
        Ok(!self.forwarded.lock().unwrap().contains(session))
    }
}

struct Fixture {
    launcher: Arc<ScriptedLauncher>,
    ledger: Arc<StubLedger>,
    host: ProxyFedBaselineHost,
    _state: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let state = tempfile::tempdir().expect("tempdir");
    let launcher = Arc::new(ScriptedLauncher::default());
    let ledger = Arc::new(StubLedger::default());
    let host = ProxyFedBaselineHost::new(
        launcher.clone(),
        ledger.clone(),
        state.path().to_path_buf(),
        Some("manager-account".to_string()),
    )
    .expect("host")
    .with_feed_timeout(Duration::from_millis(300));
    Fixture {
        launcher,
        ledger,
        host,
        _state: state,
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

/// The first spawn starts S with the seed's start, feeds each journal item
/// as a resume of S, ends every feed session, and returns a fork of S whose
/// prompt is the event part; every launch names S, one state directory and
/// the account.
#[tokio::test]
async fn the_first_spawn_starts_feeds_and_forks_one_conversation() {
    let f = fixture();
    let spawn = spawn_of("role", 2, "event A");
    let session = f.host.spawn(&spawn).await.expect("spawned");

    let launches = f.launcher.launches();
    let items: Vec<&str> = spawn.seed.journal_items().collect();
    let prompts: Vec<&str> = launches.iter().map(|launch| launch.prompt.as_str()).collect();
    assert_eq!(prompts, [spawn.seed.start(), items[0], items[1], "event A"]);
    let kinds: Vec<&serde_json::Value> = launches.iter().map(|l| &l.feed()["launch"]).collect();
    assert_eq!(kinds, ["start", "resume", "resume", "fork"]);
    let roles: Vec<&str> = launches.iter().map(|launch| launch.role.as_str()).collect();
    assert_eq!(roles, [FEED_ROLE, FEED_ROLE, FEED_ROLE, EVALUATION_ROLE]);

    let conversation = launches[0].feed()["conversation"].clone();
    let state_dir = launches[0].feed()["stateDir"].clone();
    assert!(uuid::Uuid::parse_str(conversation.as_str().expect("an id")).is_ok());
    assert!(std::path::Path::new(state_dir.as_str().expect("a path")).is_dir());
    for launch in &launches {
        assert_eq!(launch.feed()["conversation"], conversation);
        assert_eq!(launch.feed()["stateDir"], state_dir);
        assert_eq!(launch.settings["account"], "manager-account");
    }
    assert_eq!(session, launches[3].session);
    assert_eq!(
        f.launcher.ended(),
        ["s0", "s1", "s2"],
        "the fork is the caller's to end"
    );
}

/// A native feed exits before the recorder parks its turn end, and a
/// `--resume S` feed records no text, so its session completes with neither
/// an ended-turn wait nor a reply. A completed feed the proxy's ledger
/// records as answered feeds the baseline, and the spawn goes on to fork
/// it. Seen in the full-loop end-to-end run, where the baseline's start
/// failed with "ended (Completed) without replying" although the proxy had
/// answered it.
#[tokio::test]
async fn a_feed_session_that_completes_without_parking_is_answered() {
    let f = fixture();
    f.launcher.completing.lock().unwrap().extend([0, 1, 2]);
    let session = f.host.spawn(&spawn_of("role", 2, "event A")).await.expect("spawned");
    let launches = f.launcher.launches();
    assert_eq!(
        launches.len(),
        4,
        "the start, two feeds and the fork: {launches:?}"
    );
    assert_eq!(launches[3].session, session);
}

/// The Manager session is S's start session: the start names no parent,
/// and every later feed and every fork of S is a sub-agent session of it
/// (`specs/Manager-Agent.md` § Mechanism selection follows the session UI
/// style). A new S gets a new Manager session, whose launches name it.
#[tokio::test]
async fn feeds_and_forks_are_sub_agent_sessions_of_the_start() {
    let f = fixture();
    f.host.spawn(&spawn_of("role", 2, "event A")).await.expect("first");
    f.host.spawn(&spawn_of("role", 3, "event B")).await.expect("second");
    let launches = f.launcher.launches();
    assert_eq!(launches[0].parent, None, "the start is the Manager session");
    let start = launches[0].session.clone();
    for launch in &launches[1..] {
        assert_eq!(launch.parent.as_deref(), Some(start.as_str()), "{launch:?}");
    }
    assert!(launches.iter().any(|launch| launch.role == EVALUATION_ROLE));

    // A rolling restart: the new S's start is the new Manager session.
    let before = launches.len();
    f.host.spawn(&spawn_of("new role", 1, "event C")).await.expect("restart");
    let launches = f.launcher.launches();
    assert_eq!(launches[before].parent, None, "the new start");
    let restart = launches[before].session.clone();
    for launch in &launches[before + 1..] {
        assert_eq!(
            launch.parent.as_deref(),
            Some(restart.as_str()),
            "{launch:?}"
        );
    }
}

/// A later spawn whose seed extends what S holds feeds only the new items,
/// then forks the same S.
#[tokio::test]
async fn a_later_spawn_feeds_only_the_new_items() {
    let f = fixture();
    f.host.spawn(&spawn_of("role", 2, "event A")).await.expect("first");
    let second = spawn_of("role", 3, "event B");
    f.host.spawn(&second).await.expect("second");

    let launches = f.launcher.launches();
    assert_eq!(launches.len(), 6);
    let new_item = second.seed.journal_items().nth(2).expect("the third entry");
    assert_eq!(launches[4].prompt, new_item);
    assert_eq!(launches[4].feed()["launch"], "resume");
    assert_eq!(launches[5].prompt, "event B");
    assert_eq!(launches[5].feed()["launch"], "fork");
    assert_eq!(
        launches[5].feed()["conversation"],
        launches[0].feed()["conversation"]
    );
}

/// Each fork names a conversation of its own, F (`forkConversation`), a
/// fresh UUID for every fork and never the baseline's, so its recorder knows
/// the fork's transcript `F.jsonl` before the fork starts
/// (`specs/AHR-Event-Fusion.md` rule 4, the fork exception). The start and
/// the feeds name none: they run as S itself.
#[tokio::test]
async fn each_fork_names_a_fresh_conversation_of_its_own() {
    let f = fixture();
    f.host.spawn(&spawn_of("role", 1, "event A")).await.expect("first");
    f.host.spawn(&spawn_of("role", 1, "event B")).await.expect("second");
    f.host.spawn(&spawn_of("role", 2, "event C")).await.expect("third");
    let launches = f.launcher.launches();
    let conversation = launches[0].feed()["conversation"].as_str().expect("S").to_string();

    let mut forks = HashSet::new();
    for launch in &launches {
        let feed = launch.feed();
        if feed["launch"] == "fork" {
            let fork = feed["forkConversation"].as_str().expect("a fork names F");
            let parsed = uuid::Uuid::parse_str(fork).expect("F is a UUID");
            assert_eq!(
                fork,
                parsed.hyphenated().to_string(),
                "the canonical spelling"
            );
            assert_ne!(fork, conversation, "F is not the baseline's id");
            assert!(
                forks.insert(fork.to_string()),
                "F is fresh per fork: {fork}"
            );
        } else {
            assert!(
                feed.get("forkConversation").is_none(),
                "a start or feed names no F: {feed}"
            );
        }
    }
    assert_eq!(forks.len(), 3, "one fork per spawn: {launches:?}");

    // The setting the executor reads is the one the host wrote: F reaches
    // Claude Code's arguments after `--fork-session`.
    let fork = launches.iter().rev().find(|launch| launch.feed()["launch"] == "fork").unwrap();
    let parsed = ManagerFeedLaunch::from_settings(&fork.settings.clone().into_iter().collect())
        .expect("a valid setting")
        .expect("a setting");
    let named = parsed.fork_conversation.clone().expect("F");
    let args = parsed
        .cli_args(|id| Ok::<_, std::convert::Infallible>(vec!["--resume".to_string(), id.into()]))
        .unwrap();
    assert_eq!(
        args,
        [
            "--",
            "--resume",
            conversation.as_str(),
            "--fork-session",
            "--session-id",
            named.as_str()
        ]
    );
}

/// A spawn with no new item forks at once.
#[tokio::test]
async fn a_spawn_with_nothing_new_only_forks() {
    let f = fixture();
    f.host.spawn(&spawn_of("role", 1, "event A")).await.expect("first");
    f.host.spawn(&spawn_of("role", 1, "event B")).await.expect("second");
    let launches = f.launcher.launches();
    assert_eq!(launches.len(), 4);
    assert_eq!(launches[3].feed()["launch"], "fork");
}

/// A seed that no longer extends S (here its start changed, as a rolling
/// restart changes it) starts a new conversation, fed from the start.
#[tokio::test]
async fn a_seed_that_does_not_extend_the_baseline_starts_a_new_one() {
    let f = fixture();
    f.host.spawn(&spawn_of("role", 2, "event A")).await.expect("first");
    let restarted = spawn_of("role, revised", 2, "event B");
    f.host.spawn(&restarted).await.expect("second");

    let launches = f.launcher.launches();
    assert_eq!(launches.len(), 8);
    assert_eq!(launches[4].prompt, restarted.seed.start());
    assert_eq!(launches[4].feed()["launch"], "start");
    assert_ne!(
        launches[4].feed()["conversation"],
        launches[0].feed()["conversation"]
    );
    assert_ne!(
        launches[4].feed()["stateDir"],
        launches[0].feed()["stateDir"]
    );
    assert_eq!(
        launches[7].feed()["conversation"],
        launches[4].feed()["conversation"]
    );
}

/// A feed the proxy did not answer (forwarded or refused) fails the spawn
/// before any fork, and ends the baseline: the next spawn starts a new
/// conversation rather than retrying `--session-id S`.
#[tokio::test]
async fn an_unanswered_feed_ends_the_baseline() {
    let f = fixture();
    f.ledger.forwarded.lock().unwrap().insert("s1".to_string());
    let error = f.host.spawn(&spawn_of("role", 2, "event A")).await.expect_err("refused");
    assert!(error.to_string().contains("did not answer"), "{error}");
    let launches = f.launcher.launches();
    assert_eq!(launches.len(), 2, "no further feed and no fork");
    assert_eq!(f.launcher.ended(), ["s0", "s1"]);

    f.host.spawn(&spawn_of("role", 2, "event B")).await.expect("a new baseline");
    let launches = f.launcher.launches();
    assert_eq!(launches[2].feed()["launch"], "start");
    assert_ne!(
        launches[2].feed()["conversation"],
        launches[0].feed()["conversation"]
    );
}

/// A feed whose turn does not end in time is ended and fails the spawn.
#[tokio::test]
async fn a_feed_that_does_not_end_its_turn_ends_the_baseline() {
    let f = fixture();
    f.launcher.silent.lock().unwrap().insert(1);
    let error = f.host.spawn(&spawn_of("role", 1, "event A")).await.expect_err("timed out");
    assert!(
        error.to_string().contains("did not end its turn"),
        "{error}"
    );
    assert_eq!(f.launcher.ended(), ["s0", "s1"]);
}

/// A fork that fails to launch ends the baseline too.
#[tokio::test]
async fn a_failed_fork_ends_the_baseline() {
    let f = fixture();
    f.launcher.failing.lock().unwrap().insert(2);
    f.host
        .spawn(&spawn_of("role", 1, "event A"))
        .await
        .expect_err("the fork failed");
    f.host.spawn(&spawn_of("role", 1, "event B")).await.expect("a new baseline");
    let launches = f.launcher.launches();
    assert_eq!(launches[3].feed()["launch"], "start");
    assert_ne!(
        launches[3].feed()["conversation"],
        launches[0].feed()["conversation"]
    );
}

/// The ledger reader finds what the proxy's feed stage records for an
/// answered turn, and only for its own conversation.
#[test]
fn the_ledger_is_read_as_the_feed_stage_writes_it() {
    use llm_api_proxy::manager_feed::{FeedStage, FeedTurn, WarmOutcome};
    use llm_api_proxy::monitor_bootstrap::SynthesizedTurnLedger;

    let dir = tempfile::tempdir().expect("tempdir");
    let ledger_path = dir.path().join("synthesized-turns.jsonl");
    let conversation = "0b6f3a52-4c1e-4d38-9a5e-2f7d1c9e8b40";
    let spec = ManagerFeedSpec {
        role: ManagerFeedRole::Baseline,
        baseline_conversation: conversation.to_string(),
        fork_conversation: None,
        state_dir: dir.path().join("feed"),
        fork_margin_blocks: ah_domain_types::manager_feed::DEFAULT_FORK_MARGIN_BLOCKS,
        never_warm: true,
        seed: None,
    };
    let stage = FeedStage::new(
        spec,
        Some(Arc::new(
            SynthesizedTurnLedger::open(&ledger_path).expect("ledger"),
        )),
    )
    .expect("stage");
    let text_before = std::fs::read_to_string(&ledger_path).unwrap_or_default();
    assert!(!ledger_answers(&text_before, conversation, 0));

    let turn = FeedTurn {
        conversation: conversation.to_string(),
        blocks: 1,
        cached_blocks: 0,
        warm: false,
        warm_skipped: None,
    };
    let before = wall_clock_ms();
    stage.record_answer(&turn, &WarmOutcome::NotWarmed).expect("recorded");
    let text = std::fs::read_to_string(&ledger_path).expect("the ledger");
    assert!(ledger_answers(&text, conversation, before));
    assert!(!ledger_answers(
        &text,
        "6a1d1f0e-7d0b-4c47-8f0e-3a3c1b2d4e5f",
        before
    ));
    assert!(ledger_answers(
        &format!("{text}{{\"kind\": \"manager_fe"),
        conversation,
        before
    ));
    // A record from before the feed was launched does not answer it.
    assert!(!ledger_answers(
        &text,
        conversation,
        wall_clock_ms() + 60_000
    ));
}

/// An adopted baseline is forked at an event directly: no start and no
/// feed, a fork of its own conversation under a new id, in its launch
/// configuration with the role `event`, naming the account.
#[tokio::test]
async fn an_adopted_baseline_is_forked_without_feeds() {
    let f = fixture();
    let slot = AdoptedBaselineSlot::default();
    let host = f.host.with_adopted(slot.clone());
    let adopted_state = tempfile::tempdir().expect("tempdir");
    let adopted = AdoptedBaseline {
        conversation: "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f".to_string(),
        state_dir: adopted_state.path().to_path_buf(),
        launch_config: ManagerLaunchConfig {
            workdir: Some(PathBuf::from("/home/op/dotfiles")),
            env: std::collections::BTreeMap::from([("PATH".to_string(), "/tools/bin".to_string())]),
            append_system_prompt_file: Some(PathBuf::from(
                "/state/manager-seed/s/system-prompt.md",
            )),
            pinned_executor: None,
            sandbox: Default::default(),
            account: None,
            model: None,
        },
    };
    assert_eq!(slot.adopt(adopted.clone()), None);

    let session = host.spawn(&spawn_of("role", 2, "event A")).await.expect("spawned");
    let launches = f.launcher.launches();
    assert_eq!(launches.len(), 1, "no start and no feed: {launches:?}");
    let fork = &launches[0];
    assert_eq!(session, fork.session);
    assert_eq!(fork.prompt, "event A");
    assert_eq!(fork.role, EVALUATION_ROLE);
    assert_eq!(fork.parent, None);
    assert_eq!(fork.feed()["launch"], "fork");
    assert_eq!(fork.feed()["conversation"], adopted.conversation.as_str());
    assert_eq!(
        fork.feed()["stateDir"],
        adopted_state.path().to_str().expect("a UTF-8 path")
    );
    assert_ne!(
        fork.feed()["forkConversation"],
        adopted.conversation.as_str()
    );
    let config = &fork.feed()["launchConfig"];
    assert_eq!(config["workdir"], "/home/op/dotfiles");
    assert_eq!(config["env"]["PATH"], "/tools/bin");
    assert_eq!(config["env"][MANAGER_FORK_ROLE_ENV], "event");
    assert_eq!(config["sandbox"], "local");
    assert_eq!(
        config["appendSystemPromptFile"],
        "/state/manager-seed/s/system-prompt.md"
    );
    assert_eq!(fork.settings["account"], "manager-account");
    assert_eq!(
        slot.adopt(adopted.clone()),
        Some(adopted),
        "a re-registration replaces it"
    );
}

/// An adopted S whose state directory is gone is let go: the event runs on
/// the host's own baseline (a start, its feeds, then a fork of it), and the
/// slot is empty after.
#[tokio::test]
async fn an_adopted_baseline_without_its_state_is_let_go() {
    let f = fixture();
    let slot = AdoptedBaselineSlot::default();
    let host = f.host.with_adopted(slot.clone());
    slot.adopt(AdoptedBaseline {
        conversation: "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f".to_string(),
        state_dir: PathBuf::from("/nonexistent/manager-seed/s/feed"),
        launch_config: ManagerLaunchConfig::default(),
    });
    host.spawn(&spawn_of("role", 1, "event A")).await.expect("spawned");
    let kinds: Vec<serde_json::Value> = f
        .launcher
        .launches()
        .iter()
        .map(|launch| launch.feed()["launch"].clone())
        .collect();
    assert_eq!(kinds, ["start", "resume", "fork"]);
    assert_eq!(slot.get(), None);
}

/// A fork of an adopted S that fails to launch lets it go, and a later
/// registration is not let go by an earlier one's failure.
#[tokio::test]
async fn a_failed_fork_of_an_adopted_baseline_lets_it_go() {
    let f = fixture();
    f.launcher.failing.lock().unwrap().insert(0);
    let slot = AdoptedBaselineSlot::default();
    let host = f.host.with_adopted(slot.clone());
    let state = tempfile::tempdir().expect("tempdir");
    let adopted = AdoptedBaseline {
        conversation: "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f".to_string(),
        state_dir: state.path().to_path_buf(),
        launch_config: ManagerLaunchConfig::default(),
    };
    slot.adopt(adopted.clone());
    assert!(host.spawn(&spawn_of("role", 1, "event A")).await.is_err());
    assert_eq!(slot.get(), None);

    let later = AdoptedBaseline {
        conversation: "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa".to_string(),
        ..adopted
    };
    slot.adopt(later.clone());
    slot.let_go("4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f");
    assert_eq!(slot.get(), Some(later));
}
