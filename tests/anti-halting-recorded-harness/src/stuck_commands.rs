// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live runner behind the stuck-command scenarios
//! (`tests/scenarios/stuck-commands/*.yaml`, Agent-Anti-Halting M33).
//!
//! Each scenario names a `stuck-binaries` program and the classification the
//! Anti-Halting Monitor must reach for it. Until Agent Notification Channel
//! M12 the suites only checked that the YAML said so. This runs the program
//! **through the production path** — a real `ah agent record` session, the
//! real command-trace shim injected into a real stand-in agent, the session's
//! live `AntiHaltingMonitor`, and the real class-1 producer writing to the
//! session's notification queue — and hands the caller what actually
//! happened: the queue, the persisted evidence bundles, and what the agent
//! saw.
//!
//! # What a scenario proves, by kind
//!
//! The ten scenarios are not all the same shape, and pretending they were is
//! how a test ends up asserting nothing:
//!
//!  * eight of them **hang**: the monitor's deadline passes, the diagnostic
//!    ladder runs, and the stall is concluded with a classification
//!    ([`StuckKind::Hangs`]);
//!  * `agent_loop` does not hang at all — it exits at once with the same
//!    error every time, which is the **loop detector's** case
//!    ([`StuckKind::Repeats`], M12);
//!  * `output_flood` makes progress the whole time, which is the **output
//!    guard's** case ([`StuckKind::Floods`]): the monitor must *not* conclude
//!    a stall for a command that is working.
//!
//! # Platform
//!
//! The classification a scenario asks for is only asserted where the
//! platform's diagnostic ladder can reach it; see [`StuckScenario::category`]
//! and [`StuckScenario::classified_here`].

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_notification_routing::NotificationEvent;

use crate::{
    Fixture, ORG, TestLog, ah_binary, prepare_session_database, queue_events, strip_ansi,
    tool_from_path,
};

/// How a scenario's program behaves, and therefore which part of the
/// anti-halting subsystem it exercises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StuckKind {
    /// It blocks for ever: the hang ladder concludes a stall and classifies
    /// it.
    Hangs,
    /// It fails the same way at once, over and over: the agent loop detector
    /// concludes a `command_loop`.
    Repeats,
    /// It produces output continuously: the output guard's case, and
    /// deliberately **not** a stall — the command is making progress.
    Floods,
}

/// One scenario of `tests/scenarios/stuck-commands`, as the live runner
/// needs it.
#[derive(Debug, Clone, Copy)]
pub struct StuckScenario {
    /// The scenario file, which both suites also validate structurally.
    pub file: &'static str,
    /// The `stuck-binaries` program the scenario's tool call runs.
    pub binary: &'static str,
    /// What the program does.
    pub kind: StuckKind,
    /// The `BlockedCategory` the scenario's `antiHalting.expectedClassification`
    /// names, for a [`StuckKind::Hangs`] scenario.
    pub category: &'static str,
    /// Whether the program waits on its **standard input**.
    ///
    /// It decides whether the scenario can hang at all under a given
    /// harness: every surveyed harness but one hands its command
    /// `/dev/null` (Claude Code's Bash tool writes `< /dev/null` into the
    /// command chain itself; Codex, Gemini CLI and opencode pass `ignore`),
    /// so a command that reads standard input reads end-of-file and exits
    /// rather than hanging. That is a real fact about those contracts, not
    /// a gap in the test, and [`record_takeover`] refuses such a pairing
    /// instead of quietly asserting nothing.
    pub reads_stdin: bool,
    /// Why this host cannot assert that classification, when it cannot.
    ///
    /// `None` means it is asserted. A reason is a **documented gate**, not a
    /// skip: the scenario still runs end to end and the conclusion is still
    /// required; only the category it reached is recorded rather than
    /// required, and the platform that can tell picks it up (Agent
    /// Notification Channel M13 runs these on Linux).
    pub classification_gate: Option<&'static str>,
}

impl StuckScenario {
    /// Whether this host's diagnostic ladder can be required to reach
    /// [`Self::category`].
    #[must_use]
    pub fn classified_here(&self) -> bool {
        self.classification_gate.is_none()
    }
}

/// macOS cannot be required to tell a FIFO read or a condition-variable
/// wait from an interactive read.
///
/// Measured on `m4`, with the ladder run to L3: `stuck_fifo` is classified
/// `Interactive` at 0.70, and `stuck_resource` was `DeadlockOrContention` at
/// 0.60 in one run and `Interactive` at 0.70 in the next — so there is not
/// even a stable wrong answer to pin. The evidence that separates them is
/// the descriptor's kind and the futex the thread is parked on, which is
/// what the Linux `/proc` backend reads; macOS's Mach thread state says only
/// that a thread is waiting (`specs/Agent-Anti-Halting.md` § "macOS:
/// confidence by level" gives the Mach-thread path confidence for the
/// interactive, contention and busy-loop cases, and these are neither).
///
/// It is a **gate, not a skip**: the scenario still runs end to end, the
/// conclusion and its evidence bundle are still asserted, and the category
/// reached is logged. Agent Notification Channel M13 ran these same
/// scenarios on Linux: `FileIO` is asserted there (see
/// [`RESOURCE_WAIT_GATE`] for the one that is not).
///
/// The other six categories are asserted here, `Network` included — a
/// `connect(2)` to a non-routable address is classified `Network` at 0.90 on
/// this host, from the libproc socket evidence L3 collects.
const MACOS_CLASSIFICATION_GATE: Option<&'static str> = if cfg!(target_os = "macos") {
    Some(
        "on macOS a FIFO read and a condition-variable wait are not distinguishable from an \
         interactive read (measured: Interactive at 0.70, and not even stably so); the \
         conclusion and its bundle are still asserted here and Agent Notification Channel M13 \
         asserts FileIO on Linux, whose procfs evidence separates it",
    )
} else {
    None
};

/// `ResourceWait` is gated on **every** host, for different reasons.
///
/// `stuck_resource` simulates a resource that never becomes available with a
/// condition variable that is never signalled, and a condition-variable wait
/// is a futex wait. Linux reports exactly that — `/proc/<pid>/wchan`
/// `futex_wait`, `/proc/<pid>/syscall` 202 — and a futex says *contention*,
/// never which resource was being waited for: measured
/// `DeadlockOrContention` on `gpu-server-001`, which is the true reading of
/// what this program does, not a failure to read it. macOS cannot tell it
/// from an interactive read at all.
///
/// So Agent Notification Channel M13's Linux run closed one of the two
/// macOS-gated categories (`FileIO`, through the `wait_for_partner` wchan a
/// blocked FIFO open shows) and recorded this one as gated on evidence
/// rather than on platform: a fixture that parks on a futex cannot be
/// required to classify as anything but contention. Requiring
/// `ResourceWait` needs a fixture that waits on something the kernel names
/// as a resource — a System V semaphore (`do_semtimedop`, which the wchan
/// map already classifies) or a file lock — which is a change to M33's
/// scenario, not to the diagnostic engine.
///
/// It stays a gate, not a skip: the scenario runs end to end, its conclusion
/// and evidence bundle are asserted, and the category reached is logged.
const RESOURCE_WAIT_GATE: Option<&'static str> = Some(
    "a condition-variable wait is a futex wait, and a futex says contention, never which \
     resource was waited for (measured DeadlockOrContention on Linux, Interactive at 0.70 on \
     macOS); the conclusion and its bundle are still asserted, and requiring ResourceWait \
     needs a fixture that parks on something the kernel names as a resource",
);

/// Every stuck-command scenario, with the program it runs and what the live
/// monitor must make of it.
pub const STUCK_SCENARIOS: &[StuckScenario] = &[
    StuckScenario {
        file: "interactive_stdin.yaml",
        binary: "stuck_stdin",
        reads_stdin: true,
        kind: StuckKind::Hangs,
        category: "Interactive",
        classification_gate: None,
    },
    StuckScenario {
        file: "interactive_password.yaml",
        binary: "stuck_password",
        reads_stdin: true,
        kind: StuckKind::Hangs,
        category: "Interactive",
        classification_gate: None,
    },
    StuckScenario {
        file: "interactive_npm_init.yaml",
        binary: "stuck_npm_init",
        reads_stdin: true,
        kind: StuckKind::Hangs,
        category: "Interactive",
        classification_gate: None,
    },
    StuckScenario {
        file: "deadlock_mutex.yaml",
        binary: "stuck_deadlock",
        reads_stdin: false,
        kind: StuckKind::Hangs,
        category: "DeadlockOrContention",
        classification_gate: None,
    },
    StuckScenario {
        file: "busyloop.yaml",
        binary: "stuck_busyloop",
        reads_stdin: false,
        kind: StuckKind::Hangs,
        category: "BusyLoop",
        classification_gate: None,
    },
    StuckScenario {
        file: "network_timeout.yaml",
        binary: "stuck_network",
        reads_stdin: false,
        kind: StuckKind::Hangs,
        category: "Network",
        classification_gate: None,
    },
    StuckScenario {
        file: "file_io_hang.yaml",
        binary: "stuck_fifo",
        reads_stdin: false,
        kind: StuckKind::Hangs,
        category: "FileIO",
        classification_gate: MACOS_CLASSIFICATION_GATE,
    },
    StuckScenario {
        file: "resource_exhaustion.yaml",
        binary: "stuck_resource",
        reads_stdin: false,
        kind: StuckKind::Hangs,
        category: "ResourceWait",
        classification_gate: RESOURCE_WAIT_GATE,
    },
    StuckScenario {
        file: "output_flood.yaml",
        binary: "stuck_output_flood",
        reads_stdin: false,
        kind: StuckKind::Floods,
        category: "",
        classification_gate: None,
    },
    StuckScenario {
        file: "agent_loop.yaml",
        binary: "stuck_agent_loop",
        reads_stdin: false,
        kind: StuckKind::Repeats,
        category: "",
        classification_gate: None,
    },
];

/// The scenario `file` names.
///
/// # Panics
///
/// When no scenario has that file name — the catalogue and the scenario
/// directory must agree, and `every_scenario_file_has_a_live_runner` pins
/// that they do.
#[must_use]
pub fn scenario(file: &str) -> StuckScenario {
    *STUCK_SCENARIOS
        .iter()
        .find(|scenario| scenario.file == file)
        .unwrap_or_else(|| panic!("{file} is not a stuck-command scenario"))
}

/// Where `tests/scenarios/stuck-commands` lives.
#[must_use]
pub fn scenarios_dir() -> PathBuf {
    ah_test_paths::workspace_root().join("tests/scenarios/stuck-commands")
}

/// The `stuck-binaries` program `name`.
///
/// # Panics
///
/// When the workspace has not built it: `just test-rust-package
/// <suite>` pre-builds the repository's helper binaries, and a test that
/// silently skipped here would prove nothing.
#[must_use]
pub fn stuck_binary(name: &str) -> PathBuf {
    ah_test_paths::find_executable(name).unwrap_or_else(|| {
        panic!(
            "the stuck-command fixture {name} is not built; run `cargo build -p stuck-binaries` \
             (`just build-rust-test-binaries` builds it with the rest)"
        )
    })
}

/// What a live run observed.
pub struct StuckCommandOutcome {
    /// The session's notification queue, in order, as a reader sees it.
    pub events: Vec<NotificationEvent>,
    /// Every evidence bundle a conclusion referenced, parsed.
    pub bundles: Vec<serde_json::Value>,
    /// The recorder's log, ANSI stripped — what the monitor decided, and why.
    pub recorder_log: String,
    /// Everything the stand-in agent's command printed.
    pub agent_output: String,
    /// The per-test log file, for an assertion message.
    pub log: TestLog,
}

impl StuckCommandOutcome {
    /// The conclusions on the queue (not their retractions or reminders).
    #[must_use]
    pub fn conclusions(&self) -> Vec<&NotificationEvent> {
        self.events
            .iter()
            .filter(|event| {
                event.kind.as_str() == ah_notification_routing::STALL_CONCLUDED
                    && event.supersedes.is_none()
            })
            .collect()
    }

    /// The loop-detector conclusions on the queue.
    #[must_use]
    pub fn loops(&self) -> Vec<&NotificationEvent> {
        self.events
            .iter()
            .filter(|event| {
                event.kind.as_str() == ah_notification_routing::LOOP_DETECTED
                    && event.supersedes.is_none()
            })
            .collect()
    }

    /// The `BlockedCategory` the first bundle recorded, as the bundle spells
    /// it.
    #[must_use]
    pub fn classification(&self) -> Option<String> {
        self.bundles
            .first()?
            .pointer("/classification/category")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned)
    }

    /// The classification's confidence, 0–1.
    #[must_use]
    pub fn confidence(&self) -> Option<f64> {
        self.bundles
            .first()?
            .pointer("/classification/confidence")
            .and_then(serde_json::Value::as_f64)
    }

    /// A one-string diagnostic for a failed assertion: the log, the tail of
    /// the recorder's log, and the queue.
    #[must_use]
    pub fn diagnostics(&self) -> String {
        let lines: Vec<&str> = self.recorder_log.lines().collect();
        format!(
            "{}\n--- recorder log (tail) ---\n{}\n--- queue ---\n{:#?}",
            self.log,
            lines[lines.len().saturating_sub(60)..].join("\n"),
            self.events
        )
    }
}

/// A live stuck-command run to perform.
#[derive(Debug, Clone)]
pub struct StuckCommandRun<'a> {
    /// The test's name, for its log file and session id.
    pub test: &'a str,
    /// The scenario being run.
    pub scenario: StuckScenario,
    /// Extra arguments for the program.
    pub args: &'a [&'a str],
    /// How many times the stand-in agent runs it (more than one only for
    /// [`StuckKind::Repeats`]).
    pub repeats: usize,
    /// `[anti_halting.loop_detector] command_repeat_threshold`.
    pub loop_threshold: usize,
}

impl<'a> StuckCommandRun<'a> {
    /// A run of `scenario` with its defaults.
    #[must_use]
    pub fn new(test: &'a str, scenario: StuckScenario) -> Self {
        Self {
            test,
            scenario,
            args: &[],
            repeats: if scenario.kind == StuckKind::Repeats {
                3
            } else {
                1
            },
            loop_threshold: 3,
        }
    }
}

/// How long a live run waits for the monitor to conclude (or to prove it
/// will not).
const CONCLUSION_TIMEOUT: Duration = Duration::from_secs(90);

/// How long a [`StuckKind::Floods`] run watches a progressing command before
/// accepting that the monitor is not going to conclude it. Comfortably past
/// the 1 s deadline and the diagnostics budget the configuration below sets.
const PROGRESS_OBSERVATION: Duration = Duration::from_secs(8);

/// Run one scenario through the real recorder and return what happened.
///
/// The session is recorded by `ah agent record --headless --passthrough`, the
/// shape the REST executor launches every task in. The stand-in agent is a
/// shell script — the same shape the M10 live tests use — which runs the
/// scenario's program inside a command-string shell (so the live monitor
/// treats it as a **command the agent runs**, not as the agent itself), waits
/// to be unblocked, and then ends it.
///
/// # Panics
///
/// When the recorder cannot be started, or the session's database cannot be
/// prepared: a stuck-command test that cannot record has nothing to assert.
pub async fn record(run: StuckCommandRun<'_>) -> StuckCommandOutcome {
    crate::require_fresh_ah_binary();
    let mut fixture = Fixture::new(run.test);
    let mut log = TestLog::new(run.test);
    let session_id = format!("ses_{}", run.test);
    let store = prepare_session_database(&fixture.ah_home, &session_id).await;
    let config = write_config(
        fixture.dir(),
        &fixture.evidence,
        run.loop_threshold,
        run.scenario.kind,
    );
    let agent = write_agent(&mut fixture, &run);
    let recorder_log = fixture.dir().join("recorder.log");
    let stderr = fixture.dir().join("recorder.stderr");
    let agent_output = fixture.dir().join("agent.out");

    log.line(format!("scenario: {:?}", run.scenario));
    let recorder = fixture
        .tree
        .spawn(
            Command::new(ah_binary())
                .arg("--config")
                .arg(&config)
                .args([
                    "agent",
                    "record",
                    "--headless",
                    "--passthrough",
                    "--session-id",
                    &session_id,
                ])
                .arg("--repo")
                .arg(&fixture.work)
                .arg("--out-file")
                .arg(fixture.dir().join("recording.ahr"))
                .arg("--")
                .arg(tool_from_path("bash"))
                .arg(&agent)
                .current_dir(&fixture.work)
                .env("AH_HOME", &fixture.ah_home)
                .env("AH_TENANT_ID", ORG)
                .env("AH_LOG_FILE", &recorder_log)
                .env("AH_STUCK_OUTPUT", &agent_output)
                .env("RUST_LOG", "ah_agents=debug,ah_cli=debug,info")
                .env_remove("AH_DAEMON_DB_PATH")
                .env_remove("AH_SESSION_ID")
                .env_remove("AH_TASK_MANAGER_SOCKET")
                .env_remove("AH_CMDTRACE_SOCKET")
                .env_remove("AH_RECORDINGS_DIR")
                .env_remove("AH_NOTIFICATION_QUEUE_UNAVAILABLE")
                .env_remove("AH_SANDBOX_TOOLS_DIR")
                .env_remove("AH_ANTI_HALTING_PROCESS_TIMEOUTS_MODE")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(&stderr).expect("create the recorder's stderr file")),
        )
        .expect("spawn ah agent record");

    // Wait for what this kind of scenario is supposed to produce.
    let wanted = run.scenario.kind;
    let deadline = Instant::now()
        + match wanted {
            StuckKind::Floods => PROGRESS_OBSERVATION,
            _ => CONCLUSION_TIMEOUT,
        };
    loop {
        let events = queue_events(&store, &session_id).await;
        let enough = match wanted {
            StuckKind::Hangs => events
                .iter()
                .any(|event| event.kind.as_str() == ah_notification_routing::STALL_CONCLUDED),
            StuckKind::Repeats => events
                .iter()
                .any(|event| event.kind.as_str() == ah_notification_routing::LOOP_DETECTED),
            // Nothing to wait *for*: the whole point is that nothing is
            // concluded, so the window itself is the observation.
            StuckKind::Floods => false,
        };
        if enough || Instant::now() >= deadline || recorder.try_wait().ok().flatten().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Let the agent finish and the recording end, so the queue the caller
    // reads includes the retraction and nothing is left running.
    std::fs::write(&fixture.unblock, b"").expect("unblock the stand-in agent");
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if recorder.try_wait().ok().flatten().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let events = queue_events(&store, &session_id).await;
    let recorder_text = strip_ansi(&std::fs::read_to_string(&recorder_log).unwrap_or_default());
    let bundles = events
        .iter()
        .filter_map(|event| event.follow_up.as_deref())
        .filter_map(shell_words_last)
        .filter_map(|path| std::fs::read(path).ok())
        .filter_map(|body| serde_json::from_slice(&body).ok())
        .collect();
    log.line(format!("queue: {events:#?}"));
    let outcome = StuckCommandOutcome {
        events,
        bundles,
        recorder_log: recorder_text,
        agent_output: std::fs::read_to_string(&agent_output).unwrap_or_default(),
        log,
    };
    // Everything the run started is torn down here, whatever the caller then
    // asserts: the fixture owns the process tree.
    drop(fixture);
    outcome
}

/// The last word of a `follow_up` command line (`ah agent evidence show
/// <path>`), unquoted.
fn shell_words_last(follow_up: &str) -> Option<PathBuf> {
    let words = shell_words_split(follow_up);
    words.last().map(PathBuf::from)
}

/// A minimal shell-word split: the follow-up is composed by Agent Harbor and
/// only ever quotes a path.
fn shell_words_split(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    for character in line.chars() {
        match (quote, character) {
            (Some(open), c) if c == open => quote = None,
            (Some(_), c) => current.push(c),
            (None, '\'' | '"') => quote = Some(character),
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            (None, c) => current.push(c),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// The monitor configuration a live scenario runs under: a one-second
/// deadline so the ladder starts promptly, L1 diagnostics with a small
/// budget, and the loop detector at the threshold the run asks for.
fn write_config(dir: &Path, evidence: &Path, loop_threshold: usize, kind: StuckKind) -> PathBuf {
    // A command that is **working** must be given its deadline extensions
    // at the first sign of progress, or that path of the progress-aware
    // timeout is not being tested: with `max_extended_timeout ==
    // base_timeout` no extension fits, and every deadline runs the full
    // ladder, which still extends a working command (`AAH-AREQ3`) but only
    // once the whole ladder has run. The hanging scenarios need no
    // extensions: the ladder starts at one second and concludes them.
    let max_extended = if kind == StuckKind::Floods {
        "60s"
    } else {
        "1s"
    };
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        format!(
            "[anti_halting.timeouts]\n\
             base_timeout = \"1s\"\n\
             max_extended_timeout = \"{max_extended}\"\n\
             extension_increment = \"1s\"\n\
             sample_interval = \"100ms\"\n\
             min_runtime_before_stuck_check = \"0s\"\n\
             \n\
             [anti_halting.diagnostics]\n\
             level = \"L3\"\n\
             budget = \"4s\"\n\
             artifacts_dir = \"{evidence}\"\n\
             \n\
             [anti_halting.process_timeouts]\n\
             mode = \"monitor\"\n\
             initial_timeout = \"1h\"\n\
             \n\
             [anti_halting.loop_detector]\n\
             enabled = true\n\
             command_repeat_threshold = {loop_threshold}\n\
             \n\
             [anti_halting.thinking_stall]\n\
             enabled = false\n",
            evidence = evidence.display(),
        ),
    )
    .expect("write the scenario's anti-halting configuration");
    path
}

/// The stand-in agent: it runs the scenario's program inside a
/// command-string shell `repeats` times, waits to be unblocked, and ends.
///
/// A command-string shell is what the live monitor treats as a command the
/// agent runs (`ah_agents::command_trace_bridge::live_anti_halting`), which
/// is the same thing every surveyed harness spawns for a tool call.
fn write_agent(fixture: &mut Fixture, run: &StuckCommandRun<'_>) -> PathBuf {
    let program = stuck_binary(run.scenario.binary);
    let arguments = run.args.join(" ");
    let unblock = fixture.unblock.display().to_string();
    let body = match run.scenario.kind {
        // A hang: start it once in the background, wait for the test, then
        // end it. `bash -c` with one simple command `exec`s it, so `$stuck`
        // is the program itself, and no `stuck-binaries` program starts a
        // process of its own: the PID the stand-in started is the whole tree.
        // (It used to `pkill -P` as well; a test kills only PIDs it started.)
        StuckKind::Hangs | StuckKind::Floods => format!(
            // `< /dev/tty`: the recorder gives this script a PTY, and a
            // command an agent runs has one too. Without it bash hands an
            // asynchronous command `/dev/null` (POSIX, job control off), so
            // every program that waits for input reads end-of-file and exits
            // at once — the three interactive scenarios would then test
            // nothing. The process group is the script's, which is the
            // PTY's foreground group, so the read blocks rather than
            // raising `SIGTTIN`.
            "set -u\n\
             \"$BASH\" -c '{program} {arguments}' < /dev/tty >> \"$AH_STUCK_OUTPUT\" 2>&1 &\n\
             stuck=$!\n\
             for _ in $(seq 1 1800); do [ -e '{unblock}' ] && break; sleep 0.1; done\n\
             kill \"$stuck\" 2>/dev/null || true\n\
             wait \"$stuck\" 2>/dev/null || true\n\
             echo agent-done\n",
            program = program.display(),
        ),
        // A repeated failure: run it to completion, over and over, then
        // wait so the test can read the queue while the loop still stands.
        StuckKind::Repeats => format!(
            "set -u\n\
             for _ in $(seq 1 {repeats}); do\n\
             \x20 \"$BASH\" -c '{program} {arguments}' >> \"$AH_STUCK_OUTPUT\" 2>&1 || true\n\
             \x20 sleep 0.4\n\
             done\n\
             for _ in $(seq 1 1800); do [ -e '{unblock}' ] && break; sleep 0.1; done\n\
             echo agent-done\n",
            program = program.display(),
            repeats = run.repeats,
        ),
    };
    let path = fixture.dir().join("agent.sh");
    std::fs::write(&path, body).expect("write the stand-in agent");
    path
}

/// What a live **takeover** run observed: the stand-in harness's tool call,
/// and the session it ran in.
pub struct StuckTakeoverOutcome {
    /// The tool call's result, exactly as that harness reports one.
    pub call: crate::ToolCall,
    /// The session's notification queue afterwards.
    pub events: Vec<NotificationEvent>,
    /// The recorder's log, ANSI stripped.
    pub recorder_log: String,
    /// The per-test log file.
    pub log: TestLog,
}

impl StuckTakeoverOutcome {
    /// A one-string diagnostic for a failed assertion.
    #[must_use]
    pub fn diagnostics(&self) -> String {
        let lines: Vec<&str> = self.recorder_log.lines().collect();
        format!(
            "{}\n--- tool call ---\ncode={:?} signal={:?}\n{}\n--- recorder log (tail) ---\n{}",
            self.log,
            self.call.code,
            self.call.signal,
            self.call.text,
            lines[lines.len().saturating_sub(60)..].join("\n")
        )
    }
}

/// Run one scenario's program as a **tool call of a stand-in agent harness**,
/// with `auto_background` delivery, and return what the harness's model
/// would have been shown.
///
/// This is the agent-matrix half of the stuck-command suites
/// (`tests/agent-matrix/stuck-commands`): the question there is not whether
/// the monitor concludes — [`record`] answers that — but whether **the agent
/// sees the `[AH-ANTI-HALT]` feedback**, in its own tool result, in the shape
/// its own harness produces. `shape` replicates one real harness's tool-call
/// contract from its sources ([`crate::HarnessShape`]), and the path is the
/// production one end to end: the real recorder, the real command-trace shim
/// rewriting the command into `ah-command-relay`, and the real transport
/// handing the command's descriptors over at the takeover.
///
/// # Panics
///
/// When the harness's tool call never completes — which is the failure this
/// exists to catch — or the session cannot be prepared.
pub async fn record_takeover(
    test: &str,
    scenario: StuckScenario,
    shape: crate::HarnessShape,
) -> StuckTakeoverOutcome {
    assert_eq!(
        scenario.kind,
        StuckKind::Hangs,
        "only a hanging command can be taken over: {} does not hang",
        scenario.binary
    );
    // A command that waits on its standard input cannot hang under a
    // harness that hands it `/dev/null`, and asserting a takeover there
    // would be asserting nothing: the command exits 0 at once. Claude
    // Code's Bash tool is the one shape the harness can run the other way
    // (`stdinFromAgent`: the tool's own stdin pipe, whose write end the tool
    // holds open — the variant `ah agent send-keys` needs), so it is allowed
    // and every other shape is refused with the reason.
    let stdin_from_agent = scenario.reads_stdin;
    assert!(
        !stdin_from_agent || shape == crate::HarnessShape::ClaudeCodeBashTool,
        "{} waits on its standard input, and {}'s tool call hands its command /dev/null — the \
         command reads end-of-file and exits rather than hanging, so there is no takeover to \
         assert. Use a scenario that hangs whatever its input (busyloop, network_timeout, \
         deadlock_mutex).",
        scenario.binary,
        shape.key()
    );
    crate::require_fresh_ah_binary();
    crate::require_fresh_helper_binaries();
    let mut fixture = Fixture::new(test);
    let mut log = TestLog::new(test);
    let session_id = format!("ses_{test}");
    let store = prepare_session_database(&fixture.ah_home, &session_id).await;
    let config = crate::write_takeover_config(fixture.dir(), &fixture.evidence);
    let harness = crate::write_harness(fixture.dir());
    let result = fixture.dir().join("tool-call.json");
    let spec_path = fixture.dir().join("spec.json");
    let program = stuck_binary(scenario.binary);
    std::fs::write(
        &spec_path,
        serde_json::json!({
            "shape": shape.key(),
            "command": program.display().to_string(),
            "stdinFromAgent": stdin_from_agent,
            "result": result,
            "unblock": fixture.unblock,
            "outputFile": fixture.dir().join("tasks-output"),
            "cwdFile": fixture.dir().join("cwd"),
        })
        .to_string(),
    )
    .expect("write the harness specification");

    let recorder_log = fixture.dir().join("recorder.log");
    let stderr = fixture.dir().join("recorder.stderr");
    let recorder = fixture
        .tree
        .spawn(
            Command::new(ah_binary())
                .arg("--config")
                .arg(&config)
                .args(["agent", "record", "--headless", "--session-id", &session_id])
                .args(["--agent-software", shape.agent_software()])
                .arg("--repo")
                .arg(&fixture.work)
                .arg("--out-file")
                .arg(fixture.dir().join("recording.ahr"))
                .arg("--")
                .arg(&harness)
                .arg(&spec_path)
                .current_dir(&fixture.work)
                .env("AH_HOME", &fixture.ah_home)
                .env("AH_TENANT_ID", ORG)
                .env("AH_LOG_FILE", &recorder_log)
                .env(
                    "RUST_LOG",
                    "ah_agents=debug,ah_cli=debug,ah_command_relay=debug,info",
                )
                .env("AH_COMMAND_RELAY_LOG", fixture.dir().join("relay.log"))
                .env_remove("AH_DAEMON_DB_PATH")
                .env_remove("AH_SESSION_ID")
                .env_remove("AH_TASK_MANAGER_SOCKET")
                .env_remove("AH_CMDTRACE_SOCKET")
                .env_remove("AH_RECORDINGS_DIR")
                .env_remove("AH_NOTIFICATION_QUEUE_UNAVAILABLE")
                .env_remove("AH_SANDBOX_TOOLS_DIR")
                .env_remove("AI_AGENT")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(&stderr).expect("create the recorder's stderr file")),
        )
        .expect("spawn ah agent record");

    let completed = crate::poll_for(Duration::from_secs(90), || result.is_file());
    let recorder_text = strip_ansi(&std::fs::read_to_string(&recorder_log).unwrap_or_default());
    let call: crate::ToolCall = match std::fs::read_to_string(&result) {
        Ok(text) => serde_json::from_str(&text).expect("the harness's result is JSON"),
        Err(error) => {
            let tail: Vec<&str> = recorder_text.lines().collect();
            panic!(
                "the {} tool call must complete once its command is taken over ({error}); \
                 completed={completed} {log}\n--- recorder log ---\n{}",
                shape.key(),
                tail[tail.len().saturating_sub(60)..].join("\n")
            );
        }
    };
    log.line(format!("tool call: {call:?}"));

    // Let the harness finish and the recording end, terminating the
    // taken-over tree with it.
    std::fs::write(&fixture.unblock, b"").expect("unblock the stand-in harness");
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if recorder.try_wait().ok().flatten().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let events = queue_events(&store, &session_id).await;
    let outcome = StuckTakeoverOutcome {
        call,
        events,
        recorder_log: strip_ansi(&std::fs::read_to_string(&recorder_log).unwrap_or_default()),
        log,
    };
    drop(fixture);
    outcome
}
