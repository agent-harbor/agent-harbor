// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NI-M3: the session-state scenarios of `tests/scenarios/session-state`
//! played end to end, with the expected state checked after every step
//! (NI-AREQ2; specs/Session-Activity-States.md § Scenario Files).
//!
//! The real `ah agent record` (native TUI and passthrough backends) wraps
//! the real `ah claude` launcher, whose Claude Code binary is a stand-in: a
//! Python script that plays one scenario step at a time when the test asks
//! for it. It runs the hooks the launcher installed, appends the
//! scenario's transcript lines (rendered by `ClaudeTranscript`, the shapes
//! the detector-level test feeds the ledger) where Claude Code writes them,
//! draws a question or the idle prompt on its terminal, and exits. The
//! recorder's session watcher, task ledger and state feed, the daemon's
//! recording aggregator and the REST server are the shipped ones; the daemon
//! process itself is the stand-in of `common/daemon_stand_in.rs`, so no case
//! waits for a debug daemon's cold start. Only Claude Code and the LLM are
//! faked, because the task is to prove what the recorder makes of the lines
//! and hooks Claude Code produces; real Claude Code against the same steps is
//! NI-M5's lab test.
//!
//! After every step the case reads the state three ways and requires each
//! to agree with the step's `expect`: `ah session show --json` (`state`,
//! `state_counts`, `awaiting_input`), `GET /api/v1/inbox` (the
//! session is an item exactly when it needs input) and the last
//! `session.activity.state` recorded in the session's `events.ahr`. The
//! state is published asynchronously, so each reading is polled until it
//! agrees or a deadline passes. A turn end parks only after the 5 s quiet
//! period, so a step that needs input waits for the park, and a step that
//! waits on background work or is idle holds for longer than the quiet
//! period and reads again, so a park that should never come is caught.
//! `checkpoint` is the safe checkpoint, which the readers here do not carry
//! and is not checked here; NI-M4 checks it where it acts, in the runner's
//! upgrade preparation (`runner_prepare_upgrade_lu_m6.rs`,
//! `test_ni_m4_checkpoint_waits_for_background_subagent`).
//!
//! An `advance:` step moves the recorder's session-state clock
//! (`_AH_TEST_STATE_CLOCK_OFFSET_FILE`, crates/ah-tui/src/record.rs) instead
//! of waiting minutes or hours; the transcript lines are stamped on the same
//! clock.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
#[path = "common/daemon_stand_in.rs"]
mod daemon_stand_in;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::SessionEvent;
use ah_scenario_format::session_state::{
    ClaudeTranscript, Expectation, ExpectedState, HookEvent, ScreenState, SessionStateScenario,
    StepAction, parse_duration_ms,
};
use daemon_stand_in::services;

/// The Claude credential the launch is given; see `direct_session_activity.rs`.
/// The stand-in never sends it anywhere.
const FAKE_ANTHROPIC_API_KEY: &str = "sk-ant-not-a-real-key";

/// How long the launcher may take to start the stand-in (a debug `ah` on a
/// loaded host).
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);

/// How long one reading may take to agree with a step.
const AGREE_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a step that must never park holds before it reads again: longer
/// than the 5 s quiet period (`ah_agent_activity::QUIET_PERIOD_MS`) plus a
/// tick.
const NO_PARK_HOLD: Duration = Duration::from_millis(6_500);

/// Scenarios played at once; each has its own recorder, daemon stand-in and
/// REST server.
const CONCURRENT_SCENARIOS: usize = 6;

/// The stand-in `claude`. It reads `<control>/<n>.json`, plays it and writes
/// `<control>/<n>.done`, in order; `{control}` and `{screens}` are filled in
/// per case.
const STAND_IN: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, re, subprocess, sys, time, uuid
if '--version' in sys.argv:
    print('2.1.312 (Claude Code)'); sys.exit(0)
control = pathlib.Path(CONTROL)
screens = pathlib.Path(SCREENS)
# Claude Code runs the hooks of every settings source, so the process
# settings (`--settings`, which may hold only the status line) add to the
# user's file, where an isolated launch writes its hooks.
documents = []
user_settings = pathlib.Path.home() / '.claude/settings.json'
if user_settings.exists():
    documents.append(json.loads(user_settings.read_text()))
if '--settings' in sys.argv:
    documents.append(json.loads(sys.argv[sys.argv.index('--settings') + 1]))
settings = {'hooks': {}}
for document in documents:
    for name, groups in document.get('hooks', {}).items():
        settings['hooks'].setdefault(name, []).extend(groups)
cwd = os.getcwd()
session_id = str(uuid.uuid4())
config = pathlib.Path(os.environ.get('CLAUDE_CONFIG_DIR') or pathlib.Path.home() / '.claude')
project = config / 'projects' / re.sub(r'[^A-Za-z0-9]', '-', cwd)
main = project / (session_id + '.jsonl')
last_uuid = {}
def transcript(agent):
    if agent is None:
        return main
    return project / session_id / 'subagents' / ('agent-' + agent + '.jsonl')
def append(agent, line):
    path = transcript(agent)
    path.parent.mkdir(parents=True, exist_ok=True)
    line['sessionId'] = session_id
    line['cwd'] = cwd
    line['uuid'] = str(uuid.uuid4())
    line['parentUuid'] = last_uuid.get(agent)
    if agent is not None:
        line['agentId'] = agent
    last_uuid[agent] = line['uuid']
    with path.open('a') as f:
        f.write(json.dumps(line) + '\n')
def hook(name):
    payload = json.dumps({'hook_event_name': name, 'session_id': session_id,
                          'transcript_path': str(main), 'cwd': cwd})
    for group in settings.get('hooks', {}).get(name, []):
        for entry in group.get('hooks', []):
            subprocess.run(entry['command'], shell=True, input=payload, text=True, check=True)
def draw(screen):
    text = '' if screen == 'idle_prompt' else (screens / ('claude_' + screen + '.screen')).read_text()
    if screen == 'idle_prompt':
        text = '╭' + '─' * 40 + '╮\n│ > ' + ' ' * 37 + '│\n╰' + '─' * 40 + '╯\n'
    sys.stdout.write('\x1b[2J\x1b[H' + text.replace('\n', '\r\n'))
    sys.stdout.flush()
(control / 'ready').write_text('ready')
n = 0
while True:
    step = control / (str(n) + '.json')
    if not step.exists():
        time.sleep(0.02)
        continue
    command = json.loads(step.read_text())
    if 'hook' in command:
        hook(command['hook'])
    elif 'lines' in command:
        for line in command['lines']:
            append(command.get('in'), line)
    elif 'screen' in command:
        draw(command['screen'])
    (control / (str(n) + '.done')).write_text('done')
    if 'exit' in command:
        sys.exit(0)
    n += 1
"#;

/// Which recorder backend plays the scenario.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    /// `execute`, the native TUI recorder fleet sessions run under.
    NativeTui,
    /// `execute_with_passthrough_api`, the headless passthrough recorder.
    Passthrough,
    /// The native TUI recorder, not told its agent: it runs no session
    /// watcher and so no state feed, and parks on the turn-end hook at once
    /// with no `session.activity.state`, the wire of a recorder that predates
    /// NI-M3.
    Legacy,
}

fn scenarios() -> Vec<(String, SessionStateScenario)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/scenarios/session-state");
    SessionStateScenario::load_dir(&dir).expect("the session-state scenarios load")
}

fn golden_screens() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ah-scenario-format/tests/golden-screens")
}

fn log_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-logs/session-state-scenarios-e2e");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn initialize_workspace(workspace: &Path) {
    for args in [
        vec!["init", "--initial-branch=session-state"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    ] {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(workspace)
            .args(args)
            .reliable_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn wall_ms() -> u64 {
    chrono::Utc::now().timestamp_millis() as u64
}

/// What the three readers report after a step.
#[derive(Debug, Default)]
struct Reading {
    /// `ah session show --json`.
    show: serde_json::Value,
    /// Whether `GET /api/v1/inbox` lists the session.
    in_inbox: bool,
    /// The inbox response's status and body, for the log when it disagrees.
    inbox_response: String,
    /// The payload of the last `session.activity.state` in `events.ahr`.
    recorded: Option<serde_json::Value>,
}

fn expected_state_name(state: ExpectedState) -> &'static str {
    match state {
        ExpectedState::Idle => "idle",
        ExpectedState::Working => "working",
        ExpectedState::WaitingOnBackground => "waiting_on_background",
        ExpectedState::WaitingOnOperator => "waiting_on_operator",
        ExpectedState::Ended => "ended",
    }
}

/// Every way `reading` contradicts `expect`; `published` is whether the
/// recorder publishes the state (every backend but [`Backend::Legacy`]).
fn mismatches(expect: &Expectation, reading: &Reading, published: bool) -> Vec<String> {
    let mut out = Vec::new();
    let state = expected_state_name(expect.state);
    let needs_input = expect.needs_input.unwrap_or(expect.state.needs_input());
    // `SessionActivity` is flattened into the session object.
    let activity = &reading.show;
    if activity["state"] != state {
        out.push(format!("show state: {}", activity["state"]));
    }
    if reading.show["awaiting_input"] != needs_input {
        out.push(format!(
            "show awaiting_input: {}",
            reading.show["awaiting_input"]
        ));
    }
    if reading.in_inbox != needs_input {
        out.push(format!("inbox lists the session: {}", reading.in_inbox));
    }
    // An exit is reported from the session's status as well as from the
    // recorder, which may not publish once its agent is gone.
    let recorded_state = reading.recorded.as_ref().map(|payload| payload["state"].clone());
    if !published {
        if recorded_state.is_some() {
            out.push(format!(
                "recorded state from a legacy recorder: {recorded_state:?}"
            ));
        }
        if activity["state_source"] != "legacy-park" {
            out.push(format!("show state_source: {}", activity["state_source"]));
        }
    } else if expect.state != ExpectedState::Ended && recorded_state.as_ref() != Some(&state.into())
    {
        out.push(format!("recorded state: {recorded_state:?}"));
    }
    let counts = [
        ("sub_agents", expect.sub_agents),
        ("tool_executions", expect.tool_executions),
        ("background", expect.background),
        ("watchers", expect.watchers),
        ("schedules", expect.schedules),
        ("queued_input", expect.queued_input),
    ];
    for (name, expected) in counts {
        let Some(expected) = expected else { continue };
        let shown = activity["state_counts"][name].as_u64().unwrap_or(0);
        if shown != expected as u64 {
            out.push(format!(
                "show state_counts.{name}: {shown}, expected {expected}"
            ));
        }
        if published && expect.state != ExpectedState::Ended {
            let recorded = reading
                .recorded
                .as_ref()
                .and_then(|payload| payload["counts"][name].as_u64())
                .unwrap_or(0);
            if recorded != expected as u64 {
                out.push(format!(
                    "recorded counts.{name}: {recorded}, expected {expected}"
                ));
            }
        }
    }
    out
}

/// One scenario's recorder and readers.
struct Case {
    name: String,
    backend: Backend,
    home: PathBuf,
    url: String,
    id: String,
    control: PathBuf,
    clock_offset: PathBuf,
    offset_ms: u64,
    /// When the previous step was played, on the session-state clock.
    previous_step_ms: Option<u64>,
    log: PathBuf,
    child: tokio::process::Child,
    transcript: ClaudeTranscript,
    next_command: usize,
    http: reqwest::Client,
    _services: daemon_stand_in::Services,
    _tmp: tempfile::TempDir,
}

impl Case {
    async fn launch(name: &str, scenario: &SessionStateScenario, backend: Backend) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("ah-home");
        let (services, url, task, pid, control_sock) = services(&home).await;
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        initialize_workspace(&work);
        let control = tmp.path().join("control");
        std::fs::create_dir_all(&control).unwrap();
        let clock_offset = tmp.path().join("clock-offset");
        std::fs::write(&clock_offset, "0").unwrap();
        let fake = tmp.path().join("claude");
        let script = STAND_IN
            .replacen("CONTROL", &format!("{:?}", control.to_string_lossy()), 1)
            .replacen(
                "SCREENS",
                &format!("{:?}", golden_screens().to_string_lossy()),
                1,
            );
        ah_test_process_tree::write_executable(&fake, script).unwrap();
        let id = format!("ni-m3-{}", name.replace('_', "-"));
        let out = home.join("recordings").join(&id).join("recording.ahr");
        std::fs::create_dir_all(out.parent().unwrap()).unwrap();
        let log = log_dir().join(format!("{name}-{backend:?}-{}.log", uuid::Uuid::new_v4()));
        // A question is drawn on the agent's terminal, and the native TUI
        // recorder reads it only from an interactive launch.
        let asks = scenario
            .steps
            .iter()
            .any(|step| matches!(step.action, StepAction::Screen(ScreenState::Question)));
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        command.args(["agent", "record"]);
        if backend == Backend::Passthrough {
            command.arg("--passthrough").arg("--session-socket").arg(home.join("view.sock"));
        }
        if backend != Backend::Legacy {
            command.args(["--agent-software", "claude"]);
        }
        command
            .args(["--headless", "--session-id", &id])
            .arg("--task-manager-socket")
            .arg(&task)
            .arg("--out-file")
            .arg(out)
            .arg("--")
            .arg(env!("CARGO_BIN_EXE_ah"))
            .args([
                "claude",
                "--no-record",
                "--no-monitoring",
                "--no-sandbox",
                "--no-viewer",
                "--working-copy",
                "in-place",
            ]);
        if !asks {
            command.arg("--non-interactive");
        }
        let child = command
            .arg("scenario prompt")
            .env("AH_HOME", &home)
            .env("AH_CLAUDE_BINARY", &fake)
            .env("ANTHROPIC_API_KEY", FAKE_ANTHROPIC_API_KEY)
            .env("AH_DAEMON_PID_FILE", pid)
            .env("AH_DAEMON_CONTROL_SOCK", control_sock)
            // The stand-in's task-manager socket is the local daemon's, so the
            // launch registers its session row as it would under the daemon.
            .env("AH_SOCKET_DIR", daemon_stand_in::socket_dir(&home))
            // The launch's own diagnostics, beside the case log rather than in
            // the log of whatever session runs the test.
            .env("AH_LOG_FILE", log.with_extension("ah.log"))
            .env("_AH_TEST_STATE_CLOCK_OFFSET_FILE", &clock_offset)
            .env_remove("ANTHROPIC_AUTH_TOKEN")
            .env_remove("ANTHROPIC_API_KEY_FILE")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("AH_CLAUDE_CREDENTIALS_JSON_FILE")
            // The sockets of the session that runs the test: a launch that
            // inherits them reports its notifications and forks there.
            .env_remove("AH_NOTIFICATION_SOCKET")
            .env_remove("AH_SESSION_FORK_SOCKET")
            .current_dir(&work)
            .stdout(std::fs::OpenOptions::new().create(true).append(true).open(&log).unwrap())
            .stderr(std::fs::OpenOptions::new().append(true).open(&log).unwrap())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut child = child;
        let ready = control.join("ready");
        tokio::time::timeout(LAUNCH_TIMEOUT, async {
            while !ready.exists() {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "{name} ({backend:?}): the recorder exited before its agent started; log={}",
                    log.display()
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{name} ({backend:?}): the stand-in never started; log={}",
                log.display()
            )
        });
        Self {
            name: name.to_owned(),
            backend,
            home,
            url,
            id,
            control,
            clock_offset,
            offset_ms: 0,
            previous_step_ms: None,
            log,
            child,
            transcript: ClaudeTranscript::default(),
            next_command: 0,
            http: reqwest::Client::new(),
            _services: services,
            _tmp: tmp,
        }
    }

    fn note(&self, text: &str) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.log).unwrap();
        writeln!(file, "== {text}").unwrap();
    }

    /// Write the session's recorded events, in the order they were written,
    /// with their timestamps, to the log: what a failing step is diagnosed
    /// from.
    fn note_recorded_events(&self) {
        let events = self.home.join("recordings").join(&self.id).join("events.ahr");
        let events = match ah_rest_server::ahr_events::reconstruct_session_events(&events) {
            Ok(events) => events,
            Err(error) => {
                self.note(&format!("recorded events unreadable: {error:#}"));
                return;
            }
        };
        for event in events {
            let text = format!("{event:?}");
            let end = text.char_indices().nth(240).map_or(text.len(), |(at, _)| at);
            self.note(&format!("event {} {}", event.timestamp(), &text[..end]));
        }
    }

    /// The session-state clock: the wall clock plus the scenario's advances.
    fn now_ms(&self) -> u64 {
        wall_ms() + self.offset_ms
    }

    /// Has the stand-in play `command` and waits until it has.
    async fn play(&mut self, command: serde_json::Value) {
        let n = self.next_command;
        self.next_command += 1;
        let staged = self.control.join(format!("{n}.tmp"));
        std::fs::write(&staged, command.to_string()).unwrap();
        std::fs::rename(&staged, self.control.join(format!("{n}.json"))).unwrap();
        let done = self.control.join(format!("{n}.done"));
        let exits = command.get("exit").is_some();
        tokio::time::timeout(AGREE_TIMEOUT, async {
            while !done.exists() {
                if !exits {
                    assert!(
                        self.child.try_wait().unwrap().is_none(),
                        "{} ({:?}): the recorder exited before step {n}; log={}",
                        self.name,
                        self.backend,
                        self.log.display()
                    );
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{} ({:?}): the stand-in did not play {command}; log={}",
                self.name,
                self.backend,
                self.log.display()
            )
        });
    }

    async fn apply(&mut self, action: &StepAction) {
        let step_ms = self.now_ms();
        let previous_step_ms = self.previous_step_ms.replace(step_ms);
        match action {
            StepAction::Hook(event) => {
                let name = match event {
                    HookEvent::UserPromptSubmit => "UserPromptSubmit",
                    HookEvent::Stop => "Stop",
                    HookEvent::SubagentStop => "SubagentStop",
                    HookEvent::Notification => "Notification",
                };
                self.play(serde_json::json!({ "hook": name })).await;
            }
            StepAction::Transcript(step) => {
                // `writtenBefore` is on the scenario's clock, where steps are
                // one second apart, so a line stamped 2 s before its step was
                // written 1 s before the previous one (a line written before a
                // Stop and read after it). Here steps are as far apart as the
                // readers take to agree (a park takes the 5 s quiet period),
                // so the line is placed relative to the previous step as the
                // detector places it, not relative to now.
                let before = step.written_before.as_deref().and_then(parse_duration_ms);
                let written_at = match (before, previous_step_ms) {
                    (Some(before), Some(previous)) => {
                        (previous + 1000).saturating_sub(before).min(step_ms.saturating_sub(before))
                    }
                    (Some(before), None) => step_ms.saturating_sub(before),
                    (None, _) => step_ms,
                };
                let lines =
                    self.transcript.lines(&step.entry, step.in_agent.as_deref(), written_at);
                self.play(serde_json::json!({ "in": step.in_agent, "lines": lines })).await;
            }
            StepAction::Screen(screen) => {
                let screen = match screen {
                    ScreenState::IdlePrompt => "idle_prompt",
                    ScreenState::Question => "single_choice",
                    ScreenState::Permission => panic!("no scenario draws a permission prompt yet"),
                };
                self.play(serde_json::json!({ "screen": screen })).await;
            }
            StepAction::Advance(duration) => {
                self.offset_ms += parse_duration_ms(duration).expect("validated duration");
                let staged = self.clock_offset.with_extension("tmp");
                std::fs::write(&staged, self.offset_ms.to_string()).unwrap();
                std::fs::rename(&staged, &self.clock_offset).unwrap();
            }
            StepAction::AgentExit(_) => {
                self.play(serde_json::json!({ "exit": 0 })).await;
                let status = tokio::time::timeout(AGREE_TIMEOUT, self.child.wait())
                    .await
                    .expect("the recorder exits after its agent")
                    .unwrap();
                self.note(&format!("recorder exited: {status}"));
            }
        }
    }

    async fn read(&self) -> Reading {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"))
            .args([
                "session",
                "show",
                &self.id,
                "--remote-server",
                &self.url,
                "--json",
            ])
            .env("AH_HOME", &self.home)
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        let show = serde_json::from_slice(&output.stdout).unwrap_or_default();
        let (inbox, inbox_response) = match self
            .http
            .get(format!("{}/api/v1/inbox", self.url.trim_end_matches('/')))
            .send()
            .await
        {
            Ok(response) => {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                let value: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                (value, format!("{status} {body}"))
            }
            Err(error) => (serde_json::Value::Null, format!("request failed: {error}")),
        };
        let items = inbox.get("items").unwrap_or(&inbox);
        let in_inbox = items
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["session"]["id"] == self.id));
        let events = self.home.join("recordings").join(&self.id).join("events.ahr");
        let recorded = ah_rest_server::ahr_events::reconstruct_session_events(&events)
            .ok()
            .and_then(|events| {
                events.into_iter().rev().find_map(|event| match event {
                    SessionEvent::SessionActivityObservation(observation)
                        if observation.name == ah_agent_activity::STATE_EVENT.as_bytes() =>
                    {
                        serde_json::from_slice(&observation.payload).ok()
                    }
                    _ => None,
                })
            });
        Reading {
            show,
            in_inbox,
            inbox_response,
            recorded,
        }
    }

    /// Reads until the readers agree with `expect`, or the deadline passes;
    /// returns what still disagrees.
    async fn agree(&self, expect: &Expectation) -> (Vec<String>, Reading) {
        let deadline = tokio::time::Instant::now() + AGREE_TIMEOUT;
        loop {
            let reading = self.read().await;
            let wrong = mismatches(expect, &reading, self.backend != Backend::Legacy);
            if wrong.is_empty() || tokio::time::Instant::now() >= deadline {
                return (wrong, reading);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Plays every step and returns the first disagreement.
    async fn run(mut self, scenario: &SessionStateScenario) -> Result<(), String> {
        for (index, step) in scenario.steps.iter().enumerate() {
            self.note(&format!("step {index}: {:?}", step.action));
            self.apply(&step.action).await;
            let (mut wrong, mut reading) = self.agree(&step.expect).await;
            // A turn end that must not park is read again after the quiet
            // period, when a wrong park would have come.
            let must_not_park = matches!(
                step.expect.state,
                ExpectedState::WaitingOnBackground | ExpectedState::Idle
            );
            if wrong.is_empty() && must_not_park {
                tokio::time::sleep(NO_PARK_HOLD).await;
                reading = self.read().await;
                wrong = mismatches(&step.expect, &reading, self.backend != Backend::Legacy);
            }
            self.note(&format!(
                "read: state={} counts={} awaiting_input={} inbox={} recorded={:?}",
                reading.show["state"],
                reading.show["state_counts"],
                reading.show["awaiting_input"],
                reading.in_inbox,
                reading.recorded
            ));
            if wrong.iter().any(|mismatch| mismatch.starts_with("inbox")) {
                self.note(&format!("inbox response: {}", reading.inbox_response));
            }
            if !wrong.is_empty() {
                self.note_recorded_events();
                return Err(format!(
                    "{} ({:?}) step {index} {:?}: expected {:?}; {}; log={}",
                    self.name,
                    self.backend,
                    step.action,
                    step.expect,
                    wrong.join("; "),
                    self.log.display()
                ));
            }
        }
        if self.child.try_wait().unwrap().is_none() {
            self.play(serde_json::json!({ "exit": 0 })).await;
            let _ = tokio::time::timeout(AGREE_TIMEOUT, self.child.wait()).await;
        }
        Ok(())
    }
}

async fn play_all(backend: Backend, skip: &[&str]) {
    let limit = Arc::new(tokio::sync::Semaphore::new(CONCURRENT_SCENARIOS));
    let mut runs = tokio::task::JoinSet::new();
    for (name, scenario) in scenarios() {
        if skip.contains(&name.as_str()) {
            continue;
        }
        let limit = limit.clone();
        runs.spawn(async move {
            let _permit = limit.acquire_owned().await.unwrap();
            let case = Case::launch(&name, &scenario, backend).await;
            case.run(&scenario).await
        });
    }
    let mut failures = Vec::new();
    while let Some(result) = runs.join_next().await {
        if let Err(failure) = result.expect("a scenario task panicked") {
            failures.push(failure);
        }
    }
    failures.sort();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every scenario under the native TUI recorder, the backend fleet sessions
/// run under.
///
/// @tag needs-input
/// @spec specs/Session-Activity-States.md#scenario-files
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m3_session_state_scenarios_end_to_end() {
    play_all(Backend::NativeTui, &[]).await;
}

/// Every scenario under the passthrough recorder but the ones that draw a
/// question: the passthrough backend reads no screen, so a question reaches
/// it only through the agent's own report, which Claude Code does not send.
///
/// @tag needs-input
/// @spec specs/Session-Activity-States.md#scenario-files
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m3_session_state_scenarios_end_to_end_passthrough() {
    play_all(
        Backend::Passthrough,
        &[
            "question_while_subagents_run",
            "subagent_tool_use_during_a_question",
        ],
    )
    .await;
}

/// A park with no `session.activity.state`, from a recorder that predates
/// NI-M3 (or any launch without the state feed), is still an inbox item,
/// listed at once, and the session reads `waiting_on_operator` from it
/// (`legacy-park`).
///
/// @tag needs-input
/// @spec specs/Session-Activity-States.md#where-the-state-is-computed-and-how-it-travels
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m3_old_recorder_park_still_lists() {
    let scenario = SessionStateScenario::from_yaml(
        r"
name: old_recorder_park
agent: claude-code
steps:
  - hook: UserPromptSubmit
    expect: { state: working }
  - hook: Stop
    expect: { state: waiting_on_operator, needsInput: true }
  - hook: UserPromptSubmit
    expect: { state: working }
  - hook: Stop
    expect: { state: waiting_on_operator, needsInput: true }
",
    )
    .expect("the scenario loads");
    let case = Case::launch(&scenario.name, &scenario, Backend::Legacy).await;
    if let Err(failure) = case.run(&scenario).await {
        panic!("{failure}");
    }
}
