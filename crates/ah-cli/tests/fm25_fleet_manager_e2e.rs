// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FM25 S4: the Manager on one daemon answers a session on another daemon
//! through the hub (`specs/Manager-Agent.md` § The evaluation scheduler,
//! "Sessions on other servers"; operator, 2026-11-24: "the hub and the daemons
//! form a communication substrate that should abstract details like where
//! sessions are running, how notifications are delivered, etc.").
//!
//! Nothing below the agents is faked. The hub is a real single-user
//! `ah server start` process (`common/oss_hub_harness.rs`). Machine B runs a
//! real `ah claude --detach` with the real per-user daemon it auto-spawns,
//! connected to the hub through `ah servers add --api-key-file`
//! (`common/direct_machine.rs`). Machine A runs a real `ah daemon serve`,
//! connected to the same hub, with its Manager and evaluation scheduler
//! enabled the way an operator enables them: `[manager] agent = "claude"` and
//! `acting-lifetime` in its configuration, `AH_MANAGER_WORKSPACE_ROOT` naming
//! the repository its Manager is seeded from, and `AH_MANAGER_MECHANISM=
//! fresh-spawn`.
//!
//! The two agents are deterministic shell scripts behind the production
//! `AH_CLAUDE_BINARY` override:
//!
//! - B's agent shows Claude Code's `AskUserQuestion` picker (the golden
//!   screen of `crates/ah-agent-activity/tests/fixtures/dialogs/
//!   claude-question.screen`, option 1 focused and recommended), reads keys on
//!   its raw terminal until Enter, and records the option the keys chose.
//! - A's agent is the Manager: it writes its reply into a Claude Code
//!   transcript, as Claude Code does, and exits. The reply answers the
//!   question with option 2, the one that is NOT recommended, so the answer
//!   cannot come from B's own recorder (whose unattended mode picks the
//!   recommended option; B's environment does not enable it either).
//!
//! The answer travels the whole substrate: B's recorder parks the question;
//! B's daemon uploads it to the hub; A's scheduler reads it from the hub's
//! inbox, claims it on the hub (held at B), runs its Manager in a fresh
//! session on A, and delivers the decision to the hub, which relays it down
//! B's reverse stream to B's recorder, which types the keys.
//!
//! Every test writes one log under `target/test-logs/ah-cli/<suite>/` and
//! names it (with its size) on failure; each process logs beside it.

#![cfg(target_os = "linux")]

#[path = "common/direct_machine.rs"]
mod direct_machine;
#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use direct_machine::{DEADLINE, Machine, hub_get, open_hub_terminal, read_terminal_until};
use oss_hub_harness::{ChildGuard, Hub, TestLog};

const SUITE: &str = "fm25-fleet-manager";

/// The question B's agent asks, as the hub's inbox shows it.
const QUESTION: &str = "Which lab option?";

/// The option A's Manager answers: not the recommended one.
const MANAGER_ANSWER: &str = "Option two";

/// What B's agent paints once it read the answer.
const CHOSEN_MARKER: &str = "agent-chose:";

/// A's evaluation scheduler re-reads the hub's inbox this often
/// (`FLEET_INBOX_POLL` in `crates/ah-rest-server/src/evaluation_scheduler.rs`).
const FLEET_INBOX_POLL: Duration = Duration::from_secs(15);

/// The claimant the test claims an item as, to see whether anyone holds it.
const PROBE_CLAIMANT: &str = "fm25-probe";

/// B's agent: Claude Code's `AskUserQuestion` picker, answered by keys.
///
/// It records its session id (`__IDS__`) and process id (`__PIDS__`, so the
/// test ends it), clears the screen and paints the picker with option 1
/// focused. On a raw terminal it then reads one byte at a time, as hex, until
/// Enter (`0d`): a down arrow (`1b 5b 42`) or the digit `2` among them chooses
/// option 2, anything else the focused option 1. It clears the screen, so the
/// recorder's re-read finds the question gone, paints `agent-chose:<label>`
/// and appends `<session id> <label>` to `__RECEIVED__`. A watchdog bounds its
/// life.
const QUESTION_AGENT: &str = r#"#!/bin/sh
case "$1" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac
printf '%s\n' "$AH_SESSION_ID" >> __IDS__
printf '%s\n' "$$" >> __PIDS__
( sleep 900; kill $$ 2>/dev/null ) &
printf '\033[2J\033[H'
cat <<'SCREEN'
● There is a choice to make.
────────────────────────────────────────────────────────────
 ☐ Lab

Which lab option?

❯ 1. Option one (Recommended)
     The first
  2. Option two
     The second
  3. Type something.
────────────────────────────────────────────────────────────
  4. Chat about this

Enter to select · ↑/↓ to navigate · Esc to cancel
SCREEN
stty raw -echo 2>/dev/null
keys=
while :; do
  c=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
  [ -n "$c" ] || exit 0
  case "$c" in 0d|0a) break ;; esac
  keys="$keys $c"
done
stty sane 2>/dev/null
case "$keys " in
  *" 1b 5b 42 "*|*" 32 "*) label="Option two" ;;
  *) label="Option one" ;;
esac
printf '\033[2J\033[H'
printf 'agent-chose:%s\r\n' "$label"
printf '%s %s\n' "$AH_SESSION_ID" "$label" >> __RECEIVED__
sleep 900
"#;

/// A's agent: the Manager.
///
/// Every invocation's arguments go to `__ARGV__` (for a failure's log). A
/// `--version` probe is answered. Otherwise each invocation appends its
/// prompt to `__ASKED__` as one line, newlines flattened: the Manager runs
/// Claude Code with `--print`, whose prompt `ah` sends on stdin so that it
/// never shows in the process's arguments (`ah-agents` `claude.rs`); an
/// interactive launch passes it as the argument after `--`. The reply is
/// written where Claude Code keeps the session's transcript
/// (`$CLAUDE_CONFIG_DIR`, else `$HOME/.claude`,
/// `projects/<cwd slug>/<session id>.jsonl`), under the `--session-id` it was
/// given, from the user and assistant records in `__TEMPLATE__`; the
/// recorder's session watcher turns the assistant record into the
/// `[session-file:agent]` line the Manager's reply is read from. It prints the
/// reply too, and exits after the watcher has had time to read it.
const MANAGER_AGENT: &str = r#"#!/bin/sh
{ printf '%s ' "$@"; printf '\n'; } >> __ARGV__
case "$1" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac
sid=; prev=; after=; print=; prompt=
for a in "$@"; do
  if [ -n "$after" ]; then prompt=$a; continue; fi
  case "$prev" in --session-id|--resume) sid=$a ;; esac
  case "$a" in --print|-p) print=1 ;; --) after=1 ;; esac
  prev=$a
done
[ -n "$print" ] && prompt=$(cat)
{ printf '%s' "$prompt" | tr '\n\r' '  '; printf '\n'; } >> __ASKED__
[ -n "$sid" ] || sid=$(cat /proc/sys/kernel/random/uuid)
cwd=$(pwd -P)
now=$(date -u +%Y-%m-%dT%H:%M:%S.000Z)
dir="${CLAUDE_CONFIG_DIR:-$HOME/.claude}/projects/$(printf '%s' "$cwd" | sed 's/[^A-Za-z0-9]/-/g')"
mkdir -p "$dir"
sed -e "s|__CWD__|$cwd|g" -e "s|__SID__|$sid|g" -e "s|__NOW__|$now|g" __TEMPLATE__ >> "$dir/$sid.jsonl"
printf '%s\n' '__REPLY__'
sleep 8
exit 0
"#;

/// The Manager's decision: answer the question with option 2
/// (`ManagerAction`'s wire form).
fn manager_reply() -> String {
    serde_json::json!({
        "action": "answer_blocking_question",
        "answer": MANAGER_ANSWER,
    })
    .to_string()
}

/// The Manager's transcript: a user record and the assistant record carrying
/// its reply, in the shape Claude Code writes, with `__CWD__`, `__SID__` and
/// `__NOW__` for the agent to fill in.
fn manager_transcript_template() -> String {
    let user = serde_json::json!({
        "parentUuid": null,
        "isSidechain": false,
        "userType": "external",
        "cwd": "__CWD__",
        "sessionId": "__SID__",
        "version": "1.2.3",
        "type": "user",
        "message": {"role": "user", "content": "decide"},
        "uuid": "00000000-0000-4000-8000-0000000000b1",
        "timestamp": "__NOW__",
    });
    let assistant = serde_json::json!({
        "parentUuid": "00000000-0000-4000-8000-0000000000b1",
        "isSidechain": false,
        "userType": "external",
        "cwd": "__CWD__",
        "sessionId": "__SID__",
        "version": "1.2.3",
        "type": "assistant",
        "message": {
            "role": "assistant",
            "model": "claude-fm25-fixture",
            "content": [{"type": "text", "text": manager_reply()}],
            "id": "msg_fm25",
            "type": "message",
            "stop_reason": "end_turn",
        },
        "uuid": "00000000-0000-4000-8000-0000000000b2",
        "timestamp": "__NOW__",
    });
    format!("{user}\n{assistant}\n")
}

/// The hub, machine A (its daemon running the Manager's scheduler) and
/// machine B (where the sessions run).
struct Fleet {
    hub: Hub,
    hub_process: ChildGuard,
    a_daemon: ChildGuard,
    /// B's daemon, started here rather than auto-started by B's first
    /// launch, so that the guard ends it with the test.
    b_daemon: ChildGuard,
    a: Machine,
    b: Machine,
    /// One line per prompt A's Manager was given.
    manager_asked: PathBuf,
    /// The process ids of B's agents, ended when the fleet is dropped.
    agent_pids: PathBuf,
    /// Dropped last: every directory above lives in it.
    _tmp: tempfile::TempDir,
}

impl Fleet {
    async fn start(log: &mut TestLog) -> Result<Self> {
        let tmp = tempfile::Builder::new().prefix("ah-fm25-").tempdir_in("/tmp")?;
        let hub = Hub::new(tmp.path().join("hub"), "fm25")?;
        let hub_process = hub.start(&[], log, "hub").await?;

        // B: its agent asks the question; its recorder only surfaces it.
        let mut b = Machine::new(tmp.path(), "b", log)?;
        b.unset.push("AH_RECORD_NATIVE_TUI_AUTO_ANSWER");
        let agent_pids = b.root.join("agent-pids");
        b.install_agent(
            &QUESTION_AGENT
                .replace("__IDS__", &b.session_ids.to_string_lossy())
                .replace("__PIDS__", &agent_pids.to_string_lossy())
                .replace("__RECEIVED__", &b.received.to_string_lossy()),
        )?;
        b.add_server("hub", &hub, log)?;
        let b_daemon = b.serve_daemon(log)?;

        // A: the Manager, seeded from its working copy, acting as an item
        // enters (an acting lifetime below the one-minute fire margin).
        let mut a = Machine::new(tmp.path(), "a", log)?;
        let manager_asked = a.root.join("manager-asked");
        let template = a.root.join("manager-transcript.tmpl");
        std::fs::write(&template, manager_transcript_template())?;
        a.install_agent(
            &MANAGER_AGENT
                .replace("__ARGV__", &a.root.join("manager-argv").to_string_lossy())
                .replace("__ASKED__", &manager_asked.to_string_lossy())
                .replace("__TEMPLATE__", &template.to_string_lossy())
                .replace("__REPLY__", &manager_reply()),
        )?;
        a.add_server("hub", &hub, log)?;
        append_config(
            &a.ah_home.join("config.toml"),
            "\n[manager]\nagent = \"claude\"\nacting-lifetime = \"30s\"\n",
        )?;
        a.env.extend([
            (
                "AH_MANAGER_WORKSPACE_ROOT".to_string(),
                a.work.to_string_lossy().into_owned(),
            ),
            (
                "AH_MANAGER_MECHANISM".to_string(),
                "fresh-spawn".to_string(),
            ),
            (
                "RUST_LOG".to_string(),
                "info,ah_server=debug,ah_rest_server::evaluation_scheduler=debug".to_string(),
            ),
        ]);
        let a_daemon = a.serve_daemon(log)?;
        Ok(Self {
            hub,
            hub_process,
            a_daemon,
            b_daemon,
            a,
            b,
            manager_asked,
            agent_pids,
            _tmp: tmp,
        })
    }

    /// Launch a session on B with the launcher flags `extra`.
    fn launch_on_b(&self, extra: &[&str], log: &mut TestLog) -> Result<String> {
        Ok(self.b.launch_detached_with(extra, log)?.0)
    }

    /// The hub's inbox items.
    async fn hub_inbox(&self) -> Option<Vec<serde_json::Value>> {
        let inbox = hub_get(&self.hub, "/api/v1/inbox").await?;
        inbox["items"].as_array().cloned()
    }

    /// Wait until the hub's inbox lists `session`'s blocked question, and
    /// return the item.
    async fn wait_for_question(
        &self,
        session: &str,
        log: &mut TestLog,
    ) -> Result<serde_json::Value> {
        let deadline = Instant::now() + DEADLINE;
        let mut last = None;
        while Instant::now() < deadline {
            if let Some(items) = self.hub_inbox().await {
                if let Some(item) = item_of(&items, session) {
                    if item["kind"] == "blocked_question" {
                        log.record(format!("the hub lists {session}'s question: {item}"));
                        return Ok(item.clone());
                    }
                }
                last = Some(items);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        anyhow::bail!(
            "the hub's inbox never listed {session}'s question; last {last:?}; {}",
            log.context()
        )
    }

    /// Wait until the hub's inbox no longer lists `session`.
    async fn wait_until_answered(&self, session: &str, log: &mut TestLog) -> Result<()> {
        let deadline = Instant::now() + DEADLINE;
        let mut last = None;
        while Instant::now() < deadline {
            if let Some(items) = self.hub_inbox().await {
                if item_of(&items, session).is_none() {
                    log.record(format!("{session}'s item left the hub's inbox"));
                    return Ok(());
                }
                last = Some(items);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        anyhow::bail!(
            "{session}'s item never left the hub's inbox; last {last:?}; {}",
            log.context()
        )
    }

    /// Claim `item` on the hub as [`PROBE_CLAIMANT`], and release it when
    /// taken. The claim's status: `200` when nobody held it, `409` when a
    /// Manager does, `404` when the item is not waiting.
    async fn probe_claim(&self, item: &str, log: &mut TestLog) -> Result<reqwest::StatusCode> {
        let client = reqwest::Client::new();
        let url = format!("{}/api/v1/inbox/items/{item}/claim", self.hub.rest_base());
        let response = client
            .post(&url)
            .header("Authorization", format!("ApiKey {}", self.hub.api_key))
            .json(&serde_json::json!({ "claimant": PROBE_CLAIMANT }))
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .context("claim an item on the hub")?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        log.record(format!("probe claim of {item}: {status} {body}"));
        if status.is_success() {
            let released = client
                .delete(&url)
                .query(&[("claimant", PROBE_CLAIMANT)])
                .header("Authorization", format!("ApiKey {}", self.hub.api_key))
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .context("release the probe's claim")?;
            log.record(format!("probe release of {item}: {}", released.status()));
        }
        Ok(status)
    }

    /// The labels B's agent of `session` chose.
    fn chosen(&self, session: &str) -> Vec<String> {
        std::fs::read_to_string(&self.b.received)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(id, _)| *id == session)
            .map(|(_, label)| label.to_string())
            .collect()
    }

    /// Wait until B's agent of `session` chose an option.
    async fn wait_for_choice(&self, session: &str, log: &mut TestLog) -> Result<Vec<String>> {
        let deadline = Instant::now() + DEADLINE;
        loop {
            let chosen = self.chosen(session);
            if !chosen.is_empty() {
                log.record(format!("{session}'s agent chose {chosen:?}"));
                return Ok(chosen);
            }
            ensure!(
                Instant::now() < deadline,
                "B's agent of {session} never received an answer; manager prompts {:?}; A's \
                 daemon log {}; {}",
                self.manager_prompts(),
                self.a.log.display(),
                log.context()
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// The prompts A's Manager was given, one per line.
    fn manager_prompts(&self) -> Vec<String> {
        std::fs::read_to_string(&self.manager_asked)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The consenting session's whole answer, asserted in the order that
    /// points a failure at its layer: the hub lists the question with its
    /// consent; B's agent gets option 2 once; the hub's terminal shows it;
    /// the item leaves the hub's inbox; A's Manager was asked once, about
    /// the question. Returns the item's id.
    async fn assert_answered(&self, session: &str, log: &mut TestLog) -> Result<String> {
        let item = self.wait_for_question(session, log).await?;
        // Attached once the hub knows the session; it replays the screen, so
        // an answer typed before this still shows.
        let mut terminal = open_hub_terminal(&self.hub, session, "observer").await?;
        ensure!(
            item["question"].as_str().is_some_and(|q| q.contains(QUESTION)),
            "the hub's item must carry the question, got {item}; {}",
            log.context()
        );
        ensure!(
            item["manager"]["autoAnswer"]
                .as_array()
                .is_some_and(|categories| categories.iter().any(|c| c == "questions")),
            "the hub's item must carry the session's consent to answered questions, got {item}; {}",
            log.context()
        );
        let id = item["id"].as_str().context("the item has an id")?.to_string();

        let chosen = self.wait_for_choice(session, log).await?;
        // A second delivery would come within moments of the first.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let chosen_now = self.chosen(session);
        ensure!(
            chosen == [MANAGER_ANSWER] && chosen_now == [MANAGER_ANSWER],
            "B's agent must receive the Manager's {MANAGER_ANSWER:?} exactly once, got \
             {chosen_now:?}; {}",
            log.context()
        );

        let marker = format!("{CHOSEN_MARKER}{MANAGER_ANSWER}");
        // The attachment ends when B's reverse stream to the hub is
        // reopened; a new one replays the screen as it is now, which shows
        // the answer once B painted it.
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut painted;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            painted = read_terminal_until(&mut terminal, &marker, left).await;
            if painted.contains(&marker) || Instant::now() >= deadline {
                break;
            }
            log.record(format!(
                "the hub's terminal of {session} ended after {} bytes; attaching again",
                painted.len()
            ));
            tokio::time::sleep(Duration::from_millis(500)).await;
            match open_hub_terminal(&self.hub, session, "observer").await {
                Ok(again) => terminal = again,
                Err(err) => log.record(format!("attach failed: {err:#}")),
            }
        }
        ensure!(
            painted.contains(&marker),
            "the hub's terminal of {session} must show {marker:?}; painted {} bytes; {}",
            painted.len(),
            log.context()
        );

        self.wait_until_answered(session, log).await?;

        let prompts = self.manager_prompts();
        log.record(format!("manager prompts: {prompts:?}"));
        log.record(format!(
            "manager argv: {:?}",
            std::fs::read_to_string(self.manager_asked.with_file_name("manager-argv"))
                .unwrap_or_default()
        ));
        ensure!(
            prompts.len() == 1 && prompts[0].contains(QUESTION),
            "A's Manager must be asked once, about {QUESTION:?}; got {} prompts; {}",
            prompts.len(),
            log.context()
        );
        Ok(id)
    }
}

impl Drop for Fleet {
    fn drop(&mut self) {
        // B's agents wait for keys until their watchdog; end them now.
        for pid in std::fs::read_to_string(&self.agent_pids)
            .unwrap_or_default()
            .lines()
            .filter_map(|pid| pid.trim().parse::<i32>().ok())
        {
            // SAFETY: `kill` takes no pointers.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        // Their recorders end next and report to B's daemon, which must still
        // run then: one that finds none starts a new one.
        self.b.end_detached();
        self.b_daemon.stop();
        self.a_daemon.stop();
        self.hub_process.stop();
    }
}

/// The item of `session` in `items`.
fn item_of<'a>(items: &'a [serde_json::Value], session: &str) -> Option<&'a serde_json::Value> {
    items.iter().find(|item| item["session"]["id"] == session)
}

/// Append `text` to the configuration file at `path`, creating it.
fn append_config(path: &Path, text: &str) -> Result<()> {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .with_context(|| format!("write {}", path.display()))
}

/// The Manager on daemon A answers the question of a direct session on
/// daemon B that consents to answered questions: the decision crosses the
/// hub and B's agent receives the Manager's (non-recommended) option, typed
/// by B's recorder. No claim is left behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemons_manager_answers_a_consenting_direct_session_on_another_daemon() -> Result<()> {
    let mut log = TestLog::create(SUITE, "manager_answers_consenting_session")?;
    let fleet = Fleet::start(&mut log).await?;
    let session = fleet.launch_on_b(
        &[
            "--auto-answer",
            "questions",
            "--auto-answer-timing",
            "earliest",
        ],
        &mut log,
    )?;
    let item = fleet.assert_answered(&session, &mut log).await?;

    // The item is gone, and its claims with it: a claim finds nothing
    // waiting.
    let status = fleet.probe_claim(&item, &mut log).await?;
    ensure!(
        status == reqwest::StatusCode::NOT_FOUND,
        "the answered item must be gone from the hub with no claim on it, got {status}; {}",
        log.context()
    );
    Ok(())
}

/// The negative control: beside the consenting session, a session launched
/// without `--auto-answer` and one consenting only to permissions ask the
/// same question. After the consenting one is answered and A's scheduler has
/// read the hub's inbox at least three more times, both are still listed,
/// unclaimed, their agents received nothing, and A's Manager was asked only
/// once (B34: consent gates evaluation).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_without_consent_is_left_to_the_operator() -> Result<()> {
    let mut log = TestLog::create(SUITE, "session_without_consent")?;
    let fleet = Fleet::start(&mut log).await?;
    let silent = fleet.launch_on_b(&[], &mut log)?;
    let permissions = fleet.launch_on_b(&["--auto-answer", "permissions"], &mut log)?;
    let mut items = Vec::new();
    for session in [&silent, &permissions] {
        let item = fleet.wait_for_question(session, &mut log).await?;
        items.push((
            session.clone(),
            item["id"].as_str().context("the item has an id")?.to_string(),
        ));
    }
    let consenting = fleet.launch_on_b(
        &[
            "--auto-answer",
            "questions",
            "--auto-answer-timing",
            "earliest",
        ],
        &mut log,
    )?;
    fleet.assert_answered(&consenting, &mut log).await?;

    // At least three more reads of the hub's inbox by A's scheduler.
    tokio::time::sleep(FLEET_INBOX_POLL * 3 + Duration::from_secs(5)).await;

    let listed = fleet.hub_inbox().await.context("read the hub's inbox")?;
    for (session, item) in &items {
        ensure!(
            item_of(&listed, session).is_some(),
            "a session without consent to answered questions must stay in the hub's inbox: \
             {session}; {}",
            log.context()
        );
        let status = fleet.probe_claim(item, &mut log).await?;
        ensure!(
            status == reqwest::StatusCode::OK,
            "nobody may hold the item of a session without consent, got {status} for {session}; {}",
            log.context()
        );
        let chosen = fleet.chosen(session);
        ensure!(
            chosen.is_empty(),
            "the agent of a session without consent must receive nothing, got {chosen:?} for \
             {session}; {}",
            log.context()
        );
    }
    let prompts = fleet.manager_prompts();
    ensure!(
        prompts.len() == 1,
        "A's Manager must be asked only about the consenting session, got {} prompts; {}",
        prompts.len(),
        log.context()
    );
    Ok(())
}
