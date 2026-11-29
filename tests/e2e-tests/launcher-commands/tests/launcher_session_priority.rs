// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `--priority` on the local launch commands — `ah session new` (the
//! agent-agnostic launcher; `ah <agent>` runs the same code), detached and in
//! the foreground, `ah agent start`, and `ah task create` on the local task
//! manager — reaches the session record wherever the launch has one, can be
//! changed there afterwards, and is reported as not stored where the launch
//! has none (`specs/Inbox-Prioritization.md`, Session
//! Priority → Lifecycle and Surfaces; milestone M0 of
//! `milestones/2026-10-14-Inbox-Prioritization.milestones.org`).
//!
//! ## What runs
//!
//! The real `ah` binary, in an isolated `AH_HOME` with its own local daemon
//! (started by the launch itself, as in production), against a fixture git
//! repository. The level is read back the way a user reads it: over the local
//! daemon's REST API, through `ah --json session show` / `ah --json session
//! list`, and changed through `ah session priority` (`PATCH
//! /api/v1/sessions/{id}`).
//!
//! The agent is the workspace's `mock-agent`, a scenario-driven ACP agent,
//! standing in for the LLM-driven one: for `ah session new` it is the
//! `claude-code-acp` bridge resolved through `PATH`, for `ah agent start` the
//! `--acp-agent-cmd`, for `ah task create` the project's `default-agents`
//! ACP command. One test runs real Claude Code in a task window instead,
//! pinned to the LLM API Proxy test server, which is then the only mock.
//!
//! The signal tests that **count** deliveries use a second stand-in for the
//! LLM-driven agent, `signal-counting-agent` (`src/bin/signal_counting_agent.rs`,
//! built with these tests), run as the `claude` CLI through
//! `AH_CLAUDE_BINARY`. It is justified where neither real agent can serve:
//! what those tests observe is how many times one stop signal reaches the
//! process `ah agent start` spawned, and the agent must be that process
//! itself and survive the first delivery long enough for a second to be
//! seen. mock-agent runs under `ah tui acp-client` (the launch's child is the
//! ACP client, not the agent), and both it and the client die by the first
//! `SIGTERM` / `SIGINT`, so a duplicate is invisible; a shell `trap` merges
//! the deliveries that arrive while it waits; and real Claude Code would need
//! a provider (none may be called here). The stand-in counts with a
//! `sigaction(2)` handler, does nothing else, and is given a placeholder key
//! and a dead-end base URL and proxy. It also stands in for a slow
//! `claude --version` probe, to signal a launch before its agent is spawned.
//! Nothing in Agent Harbor is mocked. Each fixture has its own tmux server
//! (`TMUX_TEST_SOCKET`) for the task windows, and stops its daemon and tmux
//! server when it is dropped.
//!
//! Processes are inspected with POSIX `ps` (parent, state, command line),
//! not `/proc`, so the tests run on macOS too. The `--sandbox` tests are
//! Linux-only: the local sandbox they exercise (a user-owned systemd scope,
//! namespaces, `slirp4netns`) is the Linux one.
//!
//! ## Rejection twins
//!
//! Each acceptance test has a twin with the same scaffolding and an invalid
//! level, `critical`, given twice: as `--priority critical` (refused by the
//! flag's parser) and as `AH_PRIORITY=critical` (refused by the precedence
//! resolver, which is the layer a launch command could skip). Either way
//! nothing may be launched or recorded.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use launcher_commands_e2e::{private_daemon, resolve_ah_bin, resolve_llm_api_proxy_bin};

/// How long mock-agent waits for a turn's pending terminal commands before it
/// ends the turn anyway, as [`Fixture::signal_noting_agent`] tells it
/// (`--terminal-wait-ms`; `crates/mock-agent/src/executor.rs`): as long as the
/// turn's tool command sleeps. Its clock starts when mock-agent asks for the
/// terminal, not when the command starts, so on a loaded host mock-agent's
/// default 10 s could run out soon after the command started. This bound is
/// far past anything a test waits for ([`INVOCATION_BUDGET`]).
const MOCK_AGENT_TERMINAL_WAIT: Duration = Duration::from_secs(600);

/// How soon after a turn's tool command starts a test that interrupts the
/// turn must signal: under half of [`MOCK_AGENT_TERMINAL_WAIT`], so the turn
/// cannot end on its own before the signal has taken effect.
const SIGNAL_WINDOW: Duration = Duration::from_secs(300);

/// How long any one invocation may take.
const INVOCATION_BUDGET: Duration = Duration::from_secs(240);

/// The prompt every launch sends, and the one mock-agent's scenario answers.
const PROMPT: &str = "priority probe";

/// What mock-agent answers [`PROMPT`] with, so a launch that ran the agent is
/// told apart from one that was refused before it.
const AGENT_ANSWER: &str = "PRIORITY-PROBE-ANSWERED-5e1d";

/// The start of the error a refused `AH_PRIORITY` produces: the resolver names
/// the layer by its exact phrase.
const ENV_REJECTION: &str = "invalid session priority in the AH_PRIORITY environment variable";

/// The start of the warning an unrecorded launch prints for a level it cannot
/// store (`crate::session_priority::unstored_priority_warning` in `ah-cli`).
const UNSTORED: &str = "warning: session priority high (from --priority) is not stored:";

/// The same warning for a level the user configuration layer
/// (`$AH_HOME/config.toml`'s `[inbox] default-priority`) chose.
const CONFIGURED_UNSTORED: &str =
    "warning: session priority high (from the user configuration layer) is not stored:";

/// The agent half of every `ah session new` here: mock-agent behind the
/// `claude` ACP bridge, unsandboxed, in place.
const SESSION_NEW_AGENT_ARGS: &[&str] = &[
    "--agent",
    "claude",
    "--acp",
    "--non-interactive",
    "--no-sandbox",
    "--working-copy",
    "in-place",
];

// ---------------------------------------------------------------------------
// `ah session new --detach`
// ---------------------------------------------------------------------------

/// `ah session new --detach --priority high` registers a session whose level
/// reads `high` over REST, and `ah session priority` changes it afterwards.
///
/// The detached launcher writes the session row before it spawns its child
/// (`DetachableWork.priority` → `LaunchRunDescriptor.priority` → the row), so
/// the level is there when the printed id first resolves.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_session_new_detach_priority_reaches_rest_session() {
    let fixture = Fixture::new("e2e_cli_session_new_detach_priority_reaches_rest_session");
    let launched = fixture.session_new(&["--detach", "--priority", "high"], &[]);
    assert!(
        launched.status.success(),
        "the detached launch returns its coordinates:\n{}",
        fixture.describe(&launched)
    );
    let printed = combined(&launched);
    let session_id = printed_session_id(&printed)
        .unwrap_or_else(|| panic!("the launch prints its session id:\n{}", indent(&printed)));
    if let Some(pid) = detached_pid(&printed) {
        fixture.remember_child(pid);
    }

    assert_eq!(fixture.priority_over_rest(&session_id), "high");
    fixture.change_priority(&session_id, "low");
    assert_eq!(
        fixture.priority_over_rest(&session_id),
        "low",
        "the detached session's level can be changed after creation"
    );
}

/// The twin of [`e2e_cli_session_new_detach_priority_reaches_rest_session`]
/// with the level `critical`: refused before anything is detached, registered
/// or launched.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#surfaces
#[test]
fn e2e_cli_session_new_detach_rejects_unknown_priority() {
    let fixture = Fixture::new("e2e_cli_session_new_detach_rejects_unknown_priority");
    for (extra, env, refusal) in [
        (
            &["--detach", "--priority", "critical"][..],
            None,
            "'critical'",
        ),
        (&["--detach"][..], Some("critical"), ENV_REJECTION),
    ] {
        let env: Vec<(&str, &str)> = env.map(|level| ("AH_PRIORITY", level)).into_iter().collect();
        let launched = fixture.session_new(extra, &env);
        fixture.assert_refused_before_launch(&launched, refusal);
    }
    assert!(
        !fixture.any_detached_run(),
        "a refused launch hands nothing to a detached child"
    );
    assert_eq!(fixture.listed_sessions(), Vec::<(String, String)>::new());
}

// ---------------------------------------------------------------------------
// `ah session new` in the foreground (recorded, the default)
// ---------------------------------------------------------------------------

/// A foreground `ah session new --priority high` — recorded, which is the
/// default — registers its session row before its recorder starts, so the
/// session it leaves behind reads `high` over REST, and `ah session priority`
/// changes it (before this, a foreground session had no row, was
/// reconstructed from its recording, and `PATCH` answered 409).
///
/// The launch also says nothing about an unstored priority: its `--no-record`
/// child, which runs the agent, knows its launcher registered the row.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_session_new_foreground_priority_is_stored_and_changeable() {
    let fixture = Fixture::new("e2e_cli_session_new_foreground_priority_is_stored_and_changeable");
    let launched = fixture.session_new(&["--priority", "high"], &[]);
    assert!(
        launched.status.success(),
        "the foreground launch runs the agent to completion:\n{}",
        fixture.describe(&launched)
    );
    assert!(
        !combined(&launched).contains("warning: session priority"),
        "a recorded launch stores its level and warns about nothing:\n{}",
        fixture.describe(&launched)
    );

    let listed = fixture.listed_sessions();
    assert_eq!(
        listed.len(),
        1,
        "one launch is one session in the list: {listed:?}"
    );
    let (session_id, level) = listed.into_iter().next().expect("one session");
    assert_eq!(level, "high");
    fixture.assert_only_settled_session(&session_id, "high");
    assert_eq!(fixture.priority_over_rest(&session_id), "high");

    fixture.change_priority(&session_id, "low");
    assert_eq!(
        fixture.priority_over_rest(&session_id),
        "low",
        "the foreground session's level can be changed after creation"
    );
}

/// The twin of
/// [`e2e_cli_session_new_foreground_priority_is_stored_and_changeable`] with
/// the level `critical`: refused before the agent runs, and no session is
/// left behind.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#surfaces
#[test]
fn e2e_cli_session_new_foreground_rejects_unknown_priority() {
    let fixture = Fixture::new("e2e_cli_session_new_foreground_rejects_unknown_priority");
    for (extra, env, refusal) in [
        (&["--priority", "critical"][..], None, "'critical'"),
        (&[][..], Some("critical"), ENV_REJECTION),
    ] {
        let env: Vec<(&str, &str)> = env.map(|level| ("AH_PRIORITY", level)).into_iter().collect();
        let launched = fixture.session_new(extra, &env);
        fixture.assert_refused_before_launch(&launched, refusal);
    }
    assert_eq!(fixture.listed_sessions(), Vec::<(String, String)>::new());
}

// ---------------------------------------------------------------------------
// Launches with no session record: `--no-record` and `ah agent start`
// ---------------------------------------------------------------------------

/// `ah session new --no-record --priority high` runs the agent with no
/// recorder and so creates no session record: nothing is listed afterwards,
/// and the launch says that the level it was given is not stored.
///
/// Control: the same launch with no level set anywhere prints no warning, so
/// the warning is about the level and not about `--no-record`.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_session_new_no_record_priority_warns_unstored() {
    let fixture = Fixture::new("e2e_cli_session_new_no_record_priority_warns_unstored");
    let launched = fixture.session_new(&["--no-record", "--priority", "high"], &[]);
    fixture.assert_ran_and_warned(
        &launched,
        "a `--no-record` launch creates no session record",
    );

    let unset = fixture.session_new(&["--no-record"], &[]);
    fixture.assert_ran_without_warning(&unset);
    assert_eq!(
        fixture.listed_sessions(),
        Vec::<(String, String)>::new(),
        "an unrecorded launch leaves nothing a session list can see"
    );
}

/// `ah agent start --priority high` run locally on its own — no task manager,
/// no Direct API — reports to nothing: it resolves and validates the level,
/// runs the agent, says the level is not stored, and leaves no session that
/// `ah session list` (the local daemon's REST view) can see.
///
/// Control: with no level set anywhere it prints no warning.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_agent_start_local_priority_warns_unstored() {
    let fixture = Fixture::new("e2e_cli_agent_start_local_priority_warns_unstored");
    let launched = fixture.agent_start(&["--priority", "high"], &[]);
    fixture.assert_ran_and_warned(
        &launched,
        "`ah agent start` without a task manager creates no session record",
    );

    let unset = fixture.agent_start(&[], &[]);
    fixture.assert_ran_without_warning(&unset);
    assert_eq!(
        fixture.listed_sessions(),
        Vec::<(String, String)>::new(),
        "a standalone `ah agent start` leaves nothing a session list can see"
    );
}

// ---------------------------------------------------------------------------
// Unrecorded launches inside a recorder: the record is the recorder's session
// ---------------------------------------------------------------------------

/// A `--no-record` launch run under a recorder that reports to the local
/// daemon — the shape every agent a task manager starts has, `ah agent record
/// --session-id <id> --task-manager-socket <socket> -- ah <agent> --no-record
/// …` — runs inside that recorder's session: with `[inbox] default-priority =
/// "high"` it prints **no** priority warning, and the session is listed at
/// `high` and can be changed. The recorder here is a bare `ah agent record`,
/// which writes no row of its own, so the launch registers it.
///
/// Before the fix the launch only looked for a REST URL, a detached child or
/// its launcher's marker, so it warned "is not stored" while the session was
/// listed (at `normal`, the level the row-less session read as).
///
/// Twin, first in the same fixture: the same `--no-record` launch with no
/// recorder around it does warn, naming the user configuration layer, and
/// leaves nothing listed — so the silence afterwards is the recorder's doing.
///
/// The row the launch registered is also settled when it exits: read after a
/// daemon restart (whose startup sweep stops rows still `running`), it is
/// `completed`. (It stayed `running` while the launch ended in
/// `process::exit` and settled a database its scrubbed environment no longer
/// named.)
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_no_record_launch_stores_configured_priority() {
    let fixture =
        Fixture::new("e2e_cli_recorder_wrapped_no_record_launch_stores_configured_priority");
    fixture.configure_default_priority("high");

    let bare = fixture.session_new(&["--no-record"], &[]);
    fixture.assert_ran_and_warned_with(
        &bare,
        CONFIGURED_UNSTORED,
        "a `--no-record` launch creates no session record",
    );
    assert_eq!(
        fixture.listed_sessions(),
        Vec::<(String, String)>::new(),
        "without a recorder the launch leaves nothing a session list can see"
    );

    let session_id = fixture.fresh_session_id();
    let mut argv = vec!["session", "new", "--no-record"];
    argv.extend_from_slice(SESSION_NEW_AGENT_ARGS);
    argv.push(PROMPT);
    let wrapped = fixture.recorded(&session_id, &argv);
    fixture.assert_ran_without_warning(&wrapped);
    fixture.assert_only_settled_session(&session_id, "high");
    assert_eq!(fixture.priority_over_rest(&session_id), "high");
    fixture.change_priority(&session_id, "low");
    assert_eq!(
        fixture.priority_over_rest(&session_id),
        "low",
        "the session has a row, so its level can be changed"
    );
}

/// `ah agent start` under the same recorder acts on the same answer: with
/// `[inbox] default-priority = "high"` and the recorder's socket it prints no
/// warning, and the recorder's session is listed at `high`, its row settled
/// `completed` (it used to `exec` the agent, so nothing settled it).
///
/// Twin, first in the same fixture: `ah agent start` on its own warns, naming
/// the user configuration layer. Last, the same wrapped launch with an unknown
/// `--branch` fails before its agent starts — it returns its error rather than
/// exiting — and its row is settled `failed`.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_agent_start_stores_configured_priority() {
    let fixture = Fixture::new("e2e_cli_recorder_wrapped_agent_start_stores_configured_priority");
    fixture.configure_default_priority("high");

    let bare = fixture.agent_start(&[], &[]);
    fixture.assert_ran_and_warned_with(
        &bare,
        CONFIGURED_UNSTORED,
        "`ah agent start` without a task manager creates no session record",
    );

    let session_id = fixture.fresh_session_id();
    let agent_start = fixture.agent_start_argv(&[]);
    let argv: Vec<&str> = agent_start.iter().map(String::as_str).collect();
    let wrapped = fixture.recorded(&session_id, &argv);
    fixture.assert_ran_without_warning(&wrapped);
    fixture.assert_only_settled_session(&session_id, "high");

    // A launch that fails before its agent starts returns its error instead
    // of exiting, and the dispatch settles the row it registered as failed.
    let failing_id = fixture.fresh_session_id();
    let failing = fixture.agent_start_argv(&["--branch", "no-such-branch"]);
    let failing: Vec<&str> = failing.iter().map(String::as_str).collect();
    let refused = fixture.recorded(&failing_id, &failing);
    assert!(
        !refused.status.success() && combined(&refused).contains("no-such-branch"),
        "the launch fails on the unknown branch:\n{}",
        fixture.describe(&refused)
    );
    fixture.stop_daemon();
    let listed = fixture.listed_session_states();
    let row = listed
        .iter()
        .find(|listed| listed.id == failing_id)
        .unwrap_or_else(|| panic!("the failed launch's session is listed: {listed:?}"));
    assert_eq!(
        (row.priority.as_str(), row.status.as_str()),
        ("high", "failed"),
        "the row of a launch that returned an error is settled failed"
    );
}

/// The spawn-and-wait path of a recorder-wrapped `ah agent start` (the launch
/// registered its own row, so it waits for its agent instead of `exec`ing it
/// and settles the row before `process::exit`) with an agent that **fails**:
/// mock-agent, given a scenario file that does not exist, exits non-zero.
///
/// Twin, first in the same fixture: the same failing launch on its own exits
/// non-zero, which gives the code the agent's failure produces. Under the
/// recorder that code is the recorder's own exit status, and the row the launch
/// registered reads `interrupted` (with its level: a non-zero exit nobody
/// stopped is a crash, `specs/Session-Activity-States.md` § How an execution
/// ends, decision 2) straight from the daemon database — not after a daemon
/// restart, whose startup sweep would answer `interrupted` for a row nobody
/// settled.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_agent_start_failing_agent_settles_interrupted() {
    let fixture =
        Fixture::new("e2e_cli_recorder_wrapped_agent_start_failing_agent_settles_interrupted");
    fixture.configure_default_priority("high");
    let missing = fixture.root.path().join("no-such-scenario.yaml");
    let failing_agent = format!(
        "{} --scenario {}",
        fixture.mock_agent.display(),
        missing.display()
    );

    let bare = fixture.ah_owned(&fixture.agent_start_argv_with(&failing_agent, &[]), &[]);
    let bare_code = bare.status.code();
    assert!(
        matches!(bare_code, Some(code) if code != 0) && !combined(&bare).contains(AGENT_ANSWER),
        "control: the failing agent fails the launch with an exit code of its own:\n{}",
        fixture.describe(&bare)
    );

    let session_id = fixture.fresh_session_id();
    let argv = fixture.agent_start_argv_with(&failing_agent, &[]);
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let wrapped = fixture.recorded(&session_id, &argv);
    assert_eq!(
        wrapped.status.code(),
        bare_code,
        "the recorder exits with the status of the launch it recorded:\n{}",
        fixture.describe(&wrapped)
    );
    assert_eq!(
        fixture.terminal_row(&session_id),
        ("high".to_string(), "interrupted".to_string()),
        "the row of a launch whose agent exited non-zero is settled interrupted, at its level"
    );
}

/// The spawn-and-wait path stopped from outside: `SIGTERM` to the recorder
/// while its `ah agent start` waits for a mock-agent that is mid-turn — the
/// turn is waiting on a real tool command (`sleep 600`, run in an ACP terminal
/// by `ah tui acp-client`), which is checked to be running, with the agent and
/// mock-agent, when the signal is sent, and to have started less than
/// [`SIGNAL_WINDOW`] before it (mock-agent ends such a turn on its own
/// at most [`MOCK_AGENT_TERMINAL_WAIT`] after it asked for the tool).
///
/// The recorder terminates the recorded process tree; the agent process (a
/// shell around mock-agent that notes the signals it receives) receives
/// `SIGTERM`; once the recorder has exited nothing of the tree it recorded —
/// the tool command, the agent, mock-agent, `ah tui acp-client`, `ah agent
/// start` — is left running; and the row the launch registered reads
/// `interrupted`, at its level, in the daemon database, while the daemon that
/// was running before the signal is still the one running (no restart, so its
/// startup sweep cannot be what settled the row). `interrupted`, not
/// `stopped`: a `SIGTERM` is read as a lost execution (a reboot's or a
/// logout's, as far as the recorder and the launch can tell) unless a stop was
/// recorded first, and none was here (`specs/Session-Activity-States.md` § "How an execution ends (operator
/// decisions, 2026-11-12)", decision 1).
/// The launch settles the row itself: it does not die by the signal (it used
/// to, leaving the row `running` until a daemon restart), waits for its agent
/// and writes the row before it exits. It does not forward this `SIGTERM`: the
/// recorder's supervisor marks it as sent to every process of the tree, the
/// agent included (counted by
/// [`e2e_cli_recorder_wrapped_agent_start_recorder_sigterm_reaches_the_agent_once`];
/// the launch's forwarding is what
/// [`e2e_cli_recorder_wrapped_agent_start_sigterm_to_the_launch_alone_settles_interrupted`]
/// covers).
///
/// The daemon is started beforehand by a completed launch in the same
/// fixture, so the stopped launch finds it up.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_agent_start_sigterm_stops_agent_and_settles_row() {
    let fixture =
        Fixture::new("e2e_cli_recorder_wrapped_agent_start_sigterm_stops_agent_and_settles_row");
    fixture.configure_default_priority("high");

    // A daemon that is up before the launch that will be stopped.
    let warm_id = fixture.fresh_session_id();
    let warm = fixture.agent_start_argv(&[]);
    let warm: Vec<&str> = warm.iter().map(String::as_str).collect();
    let warmed = fixture.recorded(&warm_id, &warm);
    fixture.assert_ran_without_warning(&warmed);
    let daemon_before = fixture
        .daemon_pid()
        .unwrap_or_else(|| panic!("the first launch left its daemon running"));

    let probe = fixture.signal_noting_agent();
    let session_id = fixture.fresh_session_id();
    let argv = fixture.agent_start_argv_with(&probe.command, &[]);
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let mut recorder = fixture.spawn_recorded(&session_id, &argv);
    let recorder_pid = recorder.child.id();

    // Mid-turn: the agent and mock-agent are up, and the turn is waiting on
    // its tool command, which sleeps for ten minutes.
    let (agent_pid, mock_pid) = probe.wait_until_running(&mut recorder, &fixture);
    let (tool_pid, tool_started) = probe.wait_until_mid_turn(&mut recorder, &fixture);
    let tree = process_chain(agent_pid, recorder_pid);
    fixture.record(&format!(
        "recorder {recorder_pid}; recorded tree {tree:?} ({}); mock-agent {mock_pid}; tool \
         {tool_pid} ({}); daemon {daemon_before}",
        tree.iter().map(|pid| command_line(*pid)).collect::<Vec<_>>().join(" <- "),
        command_line(tool_pid)
    ));
    assert!(
        tree.len() >= 3,
        "vacuity: the agent runs under `ah tui acp-client` under `ah agent start` under the \
         recorder: {tree:?}"
    );
    assert_eq!(
        still_running(&[agent_pid, mock_pid, tool_pid], Duration::ZERO),
        vec![agent_pid, mock_pid, tool_pid],
        "vacuity: the agent, mock-agent and the turn's tool command are all running when the \
         signal is sent"
    );
    assert_eq!(
        fixture.row_status(&session_id),
        Some(("high".to_string(), "running".to_string())),
        "vacuity: the launch registered its row and the run has not ended"
    );

    probe.assert_mid_turn(tool_pid, tool_started);
    // SAFETY: a plain signal to the recorder this test spawned.
    unsafe { libc::kill(recorder_pid as libc::pid_t, libc::SIGTERM) };
    let stopped = fixture.wait_recorded(recorder);
    fixture.record(&format!("after SIGTERM:\n{}", fixture.describe(&stopped)));

    assert!(
        probe.signals().iter().any(|signal| signal == "TERM"),
        "the agent receives SIGTERM; it noted {:?}\n{}",
        probe.signals(),
        fixture.describe(&stopped)
    );
    let mut everything: Vec<u32> = tree.clone();
    everything.extend([mock_pid, tool_pid]);
    let left = still_running(&everything, Duration::from_secs(10));
    assert!(
        left.is_empty(),
        "nothing the recorder recorded is left running after it exits: {:?}",
        left.iter()
            .map(|pid| format!("{pid} {}", command_line(*pid)))
            .collect::<Vec<_>>()
    );
    // Operator decision 1 of 2026-11-12 (see the doc comment).
    assert_eq!(
        fixture.terminal_row(&session_id),
        ("high".to_string(), "interrupted".to_string()),
        "the row of a launch ended by a SIGTERM nobody recorded a stop for is settled \
         interrupted, at its level"
    );
    assert_eq!(
        fixture.daemon_pid(),
        Some(daemon_before),
        "the daemon that ran before the signal still runs: no restart, so no startup sweep \
         settled the row"
    );
}

/// `SIGTERM` sent to the recorded `ah agent start` **alone** — not to the
/// recorder, whose supervisor would signal the whole tree — while its agent is
/// mid-turn (the scaffolding of
/// [`e2e_cli_recorder_wrapped_agent_start_sigterm_stops_agent_and_settles_row`]).
///
/// Nothing else delivers it to the agent, so this is what shows the launch
/// forwards it: `ah tui acp-client` (the launch's child, which takes the
/// default action) dies by it, and the launch exits `128 + SIGTERM` (as the
/// recorder reports it, [`recorded_exit_code`]), the status the agent's own
/// death gives, as under `exec`. Without
/// the forward the launch would kill its agent only after its stop grace
/// (`SIGKILL`, 137). The row reads `interrupted` in the daemon database with
/// the same daemon running, and nothing of the recorded tree is left.
/// (`interrupted`, not `stopped`: every `SIGTERM` a launch receives is read as
/// a lost execution unless a stop was recorded first, `specs/Session-Activity-States.md` § "How an execution ends (operator
/// decisions, 2026-11-12)", decision 1.
/// The test was named `…_stops_its_agent` while it expected `stopped`.)
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_agent_start_sigterm_to_the_launch_alone_settles_interrupted() {
    launch_alone_stop_signal_stops_the_agent(
        "e2e_cli_recorder_wrapped_agent_start_sigterm_to_the_launch_alone_settles_interrupted",
        libc::SIGTERM,
        "interrupted",
    );
}

/// [`e2e_cli_recorder_wrapped_agent_start_sigterm_to_the_launch_alone_settles_interrupted`]
/// with `SIGHUP`: forwarded, the agent dies by it, the launch exits `128 +
/// SIGHUP`, and the row reads `interrupted` (a lost terminal: nobody chose to
/// stop the session, `specs/Session-Activity-States.md` § "How an execution ends (operator
/// decisions, 2026-11-12)", decision 1, "`SIGHUP` stays
/// `interrupted`"). The test was named `…_stops_its_agent` while it expected
/// `stopped`.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_agent_start_sighup_to_the_launch_alone_settles_interrupted() {
    launch_alone_stop_signal_stops_the_agent(
        "e2e_cli_recorder_wrapped_agent_start_sighup_to_the_launch_alone_settles_interrupted",
        libc::SIGHUP,
        "interrupted",
    );
}

/// `kill -INT` to the recorded `ah agent start` alone, mid-turn: the agent
/// shares the launch's process group, but did not receive this one, so the
/// launch forwards it (under `exec` the agent was the process signalled).
/// `ah tui acp-client` dies by it, the launch exits `128 + SIGINT`, and the
/// row reads `stopped`. (The launch used to swallow it: the turn carried on to
/// its end and the row read `completed`.)
///
/// Linux only. On macOS a `kill(2)` and the terminal's Ctrl-C both arrive with
/// `si_code` 0, so the launch cannot tell a `SIGINT` sent to it alone from
/// the Ctrl-C its agent received too, and reads every `SIGINT` by the terminal
/// rule: not forwarded to an agent in its process group
/// (`specs/CLI/server.md` § Signals and exit status: "On macOS, where the
/// origin of a terminal's signal is not reported, `SIGINT` follows the
/// terminal rule", which also records the measurement).
/// What this asserts, that the launch forwards it, is therefore Linux
/// behaviour.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[cfg(target_os = "linux")]
#[test]
fn e2e_cli_recorder_wrapped_agent_start_sigint_to_the_launch_alone_interrupts_its_agent() {
    launch_alone_stop_signal_stops_the_agent(
        "e2e_cli_recorder_wrapped_agent_start_sigint_to_the_launch_alone_interrupts_its_agent",
        libc::SIGINT,
        "stopped",
    );
}

/// A Ctrl-C mid-turn: `SIGINT` to the recorder, which types `^C` into the
/// recorded terminal, whose driver sends `SIGINT` to its foreground process
/// group — `ah agent start` and `ah tui acp-client` alike. The launch does not
/// forward it (the agent already has it); `ah tui acp-client` dies by it, the
/// launch exits `128 + SIGINT`, the row reads `stopped` and nothing of the
/// recorded tree is left. That the launch adds no second delivery is counted
/// by [`e2e_cli_recorder_wrapped_agent_start_ctrl_c_reaches_the_agent_once`],
/// whose agent survives the first one.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_agent_start_ctrl_c_interrupts_its_agent() {
    let fixture = Fixture::new("e2e_cli_recorder_wrapped_agent_start_ctrl_c_interrupts_its_agent");
    fixture.configure_default_priority("high");
    let probe = fixture.signal_noting_agent();
    let session_id = fixture.fresh_session_id();
    let mut mid = MidTurn::start(&fixture, &probe, &session_id);

    probe.assert_mid_turn(mid.tool_pid, mid.tool_started);
    // SAFETY: a plain signal to the recorder this test spawned.
    unsafe { libc::kill(mid.recorder_pid as libc::pid_t, libc::SIGINT) };
    let (stopped, _) = mid.finish(&fixture);

    assert_eq!(
        recorded_exit_code(&stopped),
        Some(128 + libc::SIGINT),
        "`ah tui acp-client` dies by the terminal's SIGINT and the launch exits as it did:\n{}",
        fixture.describe(&stopped)
    );
    mid.assert_settled_and_gone(&fixture, &session_id, "stopped");
}

/// `SIGTERM` to the recorder, counted at the agent: the recorder's command
/// supervisor delivers it to every member of the recorded tree, the agent and
/// `ah agent start` included, and the launch must not forward its copy — the
/// agent receives `SIGTERM` exactly once. The agent here is a stand-in `claude`
/// (`signal-counting-agent`, the launch's own child) that counts each delivery
/// and keeps running for a moment after the first, so a second is seen; it
/// then exits 143, which is the launch's exit status too. The row reads
/// `interrupted` (no stop was recorded before the `SIGTERM`, `specs/Session-Activity-States.md` § "How an execution ends (operator
/// decisions, 2026-11-12)", decision 1)
/// with the same daemon running.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_agent_start_recorder_sigterm_reaches_the_agent_once() {
    let fixture = Fixture::new(
        "e2e_cli_recorder_wrapped_agent_start_recorder_sigterm_reaches_the_agent_once",
    );
    let agent = fixture.signal_counting_claude("exit:143");
    let mut run = CountedRun::start(&fixture, &agent);

    // SAFETY: a plain signal to the recorder this test spawned.
    unsafe { libc::kill(run.recorder_pid as libc::pid_t, libc::SIGTERM) };
    let stopped = run.finish(&fixture, &agent);

    assert_eq!(
        agent.counts(),
        SignalCounts {
            term: 1,
            hup: 0,
            int: 0
        },
        "the agent receives the tree-wide SIGTERM once: the launch does not forward its \
         own copy\n{}",
        fixture.describe(&stopped)
    );
    assert_eq!(
        recorded_exit_code(&stopped),
        Some(143),
        "the launch exits with the agent's own code:\n{}",
        fixture.describe(&stopped)
    );
    // Operator decision 1 of 2026-11-12 (see the doc comment).
    run.assert_settled(&fixture, "interrupted");
}

/// A Ctrl-C (`SIGINT` to the recorder, typed into the recorded terminal as
/// `^C`) reaches the agent exactly once — from the terminal; the launch, which
/// received it too, adds none. The counting agent exits 3 on it, and that is
/// the launch's exit status (the agent's own code, not `128 + SIGINT`); the
/// run counts as stopped, since the agent ended unsuccessfully on it.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_agent_start_ctrl_c_reaches_the_agent_once() {
    let fixture =
        Fixture::new("e2e_cli_recorder_wrapped_agent_start_ctrl_c_reaches_the_agent_once");
    let agent = fixture.signal_counting_claude("exit:3");
    let mut run = CountedRun::start(&fixture, &agent);

    // SAFETY: a plain signal to the recorder this test spawned.
    unsafe { libc::kill(run.recorder_pid as libc::pid_t, libc::SIGINT) };
    let stopped = run.finish(&fixture, &agent);

    assert_eq!(
        agent.counts(),
        SignalCounts {
            term: 0,
            hup: 0,
            int: 1
        },
        "a Ctrl-C reaches the agent once\n{}",
        fixture.describe(&stopped)
    );
    assert_eq!(
        recorded_exit_code(&stopped),
        Some(3),
        "the launch exits with the code the agent exited with after the Ctrl-C:\n{}",
        fixture.describe(&stopped)
    );
    run.assert_settled(&fixture, "stopped");
}

/// `kill -INT` to `ah agent start` alone reaches its agent exactly once — the
/// launch forwards it, since the agent did not get it — and the launch exits
/// with the agent's own code (3), as under `exec`; the run counts as stopped.
///
/// Linux only. On macOS a `kill(2)` and the terminal's Ctrl-C both arrive with
/// `si_code` 0, so the launch cannot tell a `SIGINT` sent to it alone from
/// the Ctrl-C its agent received too, and reads every `SIGINT` by the terminal
/// rule: not forwarded to an agent in its process group
/// (`specs/CLI/server.md` § Signals and exit status: "On macOS, where the
/// origin of a terminal's signal is not reported, `SIGINT` follows the
/// terminal rule", which also records the measurement).
/// What this asserts, that the launch forwards it, is therefore Linux
/// behaviour.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[cfg(target_os = "linux")]
#[test]
fn e2e_cli_recorder_wrapped_agent_start_sigint_to_the_launch_alone_reaches_the_agent_once() {
    let fixture = Fixture::new(
        "e2e_cli_recorder_wrapped_agent_start_sigint_to_the_launch_alone_reaches_the_agent_once",
    );
    let agent = fixture.signal_counting_claude("exit:3");
    let mut run = CountedRun::start(&fixture, &agent);

    // SAFETY: a plain signal to the launch, a process of the tree this test
    // started.
    unsafe { libc::kill(run.launch_pid as libc::pid_t, libc::SIGINT) };
    let stopped = run.finish(&fixture, &agent);

    assert_eq!(
        agent.counts(),
        SignalCounts {
            term: 0,
            hup: 0,
            int: 1
        },
        "the launch forwards a SIGINT sent to it alone, once\n{}",
        fixture.describe(&stopped)
    );
    assert_eq!(
        recorded_exit_code(&stopped),
        Some(3),
        "the launch exits with the agent's own code, not 128 + SIGINT:\n{}",
        fixture.describe(&stopped)
    );
    run.assert_settled(&fixture, "stopped");
}

/// An operator's `stopped` is kept: `ah session stop <id>` (the daemon's REST
/// `stop`) settles the row `stopped` and asks the session's recorder to stop
/// (`TaskManagerMessage::Signal` over its task-manager connection), whose
/// supervisor sends `SIGTERM` to every process of the recorded tree. The agent
/// receives that `SIGTERM` once (the launch recognises the tree-wide stop and
/// does not forward its own copy), and the row still reads `stopped` with the
/// operator's `ended_at`: the launch's own settlement, which reads a `SIGTERM`
/// as `interrupted`, wrote nothing over it (`specs/Session-Activity-States.md`
/// § "How an execution ends (operator decisions, 2026-11-12)", decision 1: a
/// row that reads `stopped` keeps the operator's stop).
///
/// The recorder exits 143: a stop it was asked for over its task-manager
/// connection reports the run interrupted, with the conventional code of the
/// stop signal (`128 + SIGTERM`), whatever the launch exited with
/// (`specs/CLI/server.md` § "Signals and exit status", REC-AREQ1, operator
/// decision of 2026-11-17; `validate_recorded_process_exit` in
/// `crates/ah-tui/src/record.rs`). The row is not decided by that code: it
/// keeps the operator's `stopped`.
///
/// Before decision 1 the stop did not reach the recorder, so this test sent
/// the `SIGTERM` to the launch itself after the stop and checked first that
/// the launch was still running unsignalled; with the stop delivered, that
/// check only raced the recorder's teardown.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_agent_start_sigterm_keeps_an_operators_stop() {
    let fixture =
        Fixture::new("e2e_cli_recorder_wrapped_agent_start_sigterm_keeps_an_operators_stop");
    let agent = fixture.signal_counting_claude("exit:143");
    let mut run = CountedRun::start(&fixture, &agent);

    let stop = fixture.ah(&["session", "stop", &run.session_id], &[]);
    assert!(
        stop.status.success(),
        "`ah session stop` stops the session:\n{}",
        fixture.describe(&stop)
    );
    let operators = fixture.row_ended(&run.session_id);
    assert_eq!(
        (operators.0.as_str(), operators.1.is_some()),
        ("stopped", true),
        "the operator's stop settled the row: {operators:?}"
    );

    // The recorder stops the tree on the operator's stop; nothing else here
    // signals it.
    let stopped = run.finish(&fixture, &agent);

    assert_eq!(
        agent.counts(),
        SignalCounts {
            term: 1,
            hup: 0,
            int: 0
        },
        "the recorder's tree-wide SIGTERM reaches the agent once: the launch does not \
         forward its own copy\n{}",
        fixture.describe(&stopped)
    );
    assert_eq!(
        stopped.status.code(),
        Some(143),
        "the recorder reports the requested stop as interrupted by SIGTERM (REC-AREQ1):\n{}",
        fixture.describe(&stopped)
    );
    assert_eq!(
        fixture.row_ended(&run.session_id),
        operators,
        "the operator's stop is kept: same status, same ended_at"
    );
    run.assert_daemon_unchanged(&fixture);
}

/// The **sandboxed** twin of
/// [`e2e_cli_recorder_wrapped_agent_start_stores_configured_priority`]: a
/// recorder-wrapped `ah agent start --sandbox` (the Linux local sandbox) that
/// finishes normally settles the row it registered `completed`, at its level,
/// read straight from the daemon database.
///
/// A sandboxed launch relaunches itself into a user-owned systemd scope
/// (`systemd-run --user --scope`) and exits as the relaunch did; the
/// relaunched process finds the row already written and does not adopt it.
/// The row used to be left `running` (only the next daemon's startup sweep
/// stopped it): nothing settled it. The relaunching process settles it now.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[cfg(target_os = "linux")]
#[test]
fn e2e_cli_recorder_wrapped_sandboxed_agent_start_settles_completed() {
    let fixture = Fixture::new("e2e_cli_recorder_wrapped_sandboxed_agent_start_settles_completed");
    fixture.configure_default_priority("high");
    let session_id = fixture.fresh_session_id();
    let argv = fixture.agent_start_argv(&["--sandbox"]);
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let wrapped = fixture.recorded(&session_id, &argv);
    fixture.assert_ran_without_warning(&wrapped);
    assert_eq!(
        fixture.terminal_row(&session_id),
        ("high".to_string(), "completed".to_string()),
        "the sandboxed launch settles its row completed, at its level"
    );
}

/// [`e2e_cli_recorder_wrapped_sandboxed_agent_start_settles_completed`] with
/// an agent that fails (mock-agent given a scenario file that does not
/// exist): the recorder reports the launch's failure, and the row reads
/// `interrupted` (a non-zero exit nobody stopped, NI-M7 (2)), at its level,
/// straight from the daemon database.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[cfg(target_os = "linux")]
#[test]
fn e2e_cli_recorder_wrapped_sandboxed_agent_start_failing_agent_settles_interrupted() {
    let fixture = Fixture::new(
        "e2e_cli_recorder_wrapped_sandboxed_agent_start_failing_agent_settles_interrupted",
    );
    fixture.configure_default_priority("high");
    let missing = fixture.root.path().join("no-such-scenario.yaml");
    let failing_agent = format!(
        "{} --scenario {}",
        fixture.mock_agent.display(),
        missing.display()
    );
    let session_id = fixture.fresh_session_id();
    let argv = fixture.agent_start_argv_with(&failing_agent, &["--sandbox"]);
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let wrapped = fixture.recorded(&session_id, &argv);
    assert!(
        !wrapped.status.success() && !combined(&wrapped).contains(AGENT_ANSWER),
        "the failing agent fails the sandboxed launch:\n{}",
        fixture.describe(&wrapped)
    );
    assert!(
        matches!(recorded_exit_code(&wrapped), Some(code) if code != 0),
        "the recorder reports the launch's non-zero status:\n{}",
        fixture.describe(&wrapped)
    );
    assert_eq!(
        fixture.terminal_row(&session_id),
        ("high".to_string(), "interrupted".to_string()),
        "the row of a sandboxed launch whose agent exited non-zero is settled interrupted, at \
         its level"
    );
}

/// [`e2e_cli_recorder_wrapped_agent_start_sigterm_keeps_an_operators_stop`]'s
/// scaffolding for a **sandboxed** launch, stopped: `SIGTERM` to the recorded
/// `ah agent start --sandbox` — the process the recorder started, which
/// relaunched itself into its delegated scope and waits for it — while its
/// agent (the stand-in `claude`, [`Fixture::signal_counting_claude`]) runs
/// inside the sandbox. (mock-agent cannot hold a turn open there: an ACP
/// terminal command in the sandbox fails at once, its command tracer having
/// no session socket.)
///
/// The launch stops its whole scope with the signal (then `SIGKILL` after a
/// short grace), settles the row and ends by `SIGTERM`, which the recorder
/// reports as `128 + SIGTERM`. The row reads `interrupted`, at its level,
/// straight from the daemon database while the daemon that ran before the
/// signal still runs (no restart, so no startup sweep settled it), and
/// nothing the recorder recorded is left running. `interrupted`, not
/// `stopped`: nobody recorded a stop, and a launch cannot tell this `SIGTERM`
/// from a reboot's or a logout's (`specs/Session-Activity-States.md` § "How
/// an execution ends (operator decisions, 2026-11-12)", decision 1). It
/// expected `stopped` until 2026-11-15 (renamed from
/// `…_sigterm_settles_stopped`).
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[cfg(target_os = "linux")]
#[test]
fn e2e_cli_recorder_wrapped_sandboxed_agent_start_sigterm_settles_interrupted() {
    let fixture =
        Fixture::new("e2e_cli_recorder_wrapped_sandboxed_agent_start_sigterm_settles_interrupted");
    fixture.configure_default_priority("high");
    let agent = fixture.signal_counting_claude("exit:143");
    let session_id = fixture.fresh_session_id();
    let argv = [
        "agent",
        "start",
        "--agent",
        "claude",
        "--working-copy",
        "in-place",
        "--sandbox",
        "--prompt",
        PROMPT,
    ];
    let env = agent.env();
    let env: Vec<(&str, &str)> = env.iter().map(|(key, value)| (*key, value.as_str())).collect();
    let mut recorder = fixture.spawn_recorded_with_env(&session_id, &argv, &env);
    let recorder_pid = recorder.child.id();

    // The agent runs in the sandbox (whose view of the fixture is read-only,
    // so it is found in the process table rather than by its pid file).
    let deadline = Instant::now() + INVOCATION_BUDGET;
    let agent_pid = loop {
        let running = descendants_of(recorder_pid).into_iter().find(|pid| {
            let line = command_line(*pid);
            line.contains("signal-counting-agent --dir") && !line.contains("--version")
        });
        if let Some(running) = running {
            break running;
        }
        if let Some(status) = recorder.child.try_wait().expect("poll the recorder") {
            panic!(
                "the recorder exited ({status}) before its agent ran:\n{}",
                String::from_utf8_lossy(&std::fs::read(&recorder.stderr_path).unwrap_or_default())
            );
        }
        assert!(
            Instant::now() < deadline,
            "the sandboxed agent did not start; see {}",
            fixture.log_path.display()
        );
        // Waiting on the launch to start its agent in the sandbox.
        std::thread::sleep(Duration::from_millis(50));
    };
    let daemon = fixture
        .daemon_pid()
        .unwrap_or_else(|| panic!("the recorded launch's daemon runs"));
    // The recorded tree: what the recorder started, but not the daemon it
    // started (which outlives it).
    let daemons = descendants_of(daemon);
    let tree: Vec<u32> = descendants_of(recorder_pid)
        .into_iter()
        .filter(|pid| *pid != daemon && !daemons.contains(pid))
        .collect();
    // The launch the recorder started: the outermost `ah agent start`.
    let launch_pid = *tree
        .iter()
        .find(|pid| {
            is_agent_start(**pid) && parent_of(**pid).is_some_and(|parent| !is_agent_start(parent))
        })
        .unwrap_or_else(|| panic!("vacuity: the recorded `ah agent start` in {tree:?}"));
    fixture.record(&format!(
        "recorder {recorder_pid}; launch {launch_pid} ({}); agent {agent_pid}; daemon {daemon}; \
         tree {:?}",
        command_line(launch_pid),
        tree.iter()
            .map(|pid| format!("{pid} {}", command_line(*pid)))
            .collect::<Vec<_>>()
    ));
    assert!(
        tree.iter().any(|pid| *pid != launch_pid && is_agent_start(*pid)),
        "vacuity: the launch relaunched itself into its delegated scope: {tree:?}"
    );
    assert_eq!(
        fixture.row_status(&session_id),
        Some(("high".to_string(), "running".to_string())),
        "vacuity: the launch registered its row and the run has not ended"
    );
    // SAFETY: a plain signal to the launch, a process of the tree this test
    // started.
    unsafe { libc::kill(launch_pid as libc::pid_t, libc::SIGTERM) };
    let stopped = fixture.wait_recorded(recorder);
    fixture.record(&format!("after SIGTERM:\n{}", fixture.describe(&stopped)));

    assert_eq!(
        recorded_exit_code(&stopped),
        Some(128 + libc::SIGTERM),
        "the launch ends by the SIGTERM it stopped its scope with:\n{}",
        fixture.describe(&stopped)
    );
    let left = still_running(&tree, Duration::from_secs(10));
    assert!(
        left.is_empty(),
        "nothing the recorder recorded is left running after it exits: {:?}",
        left.iter()
            .map(|pid| format!("{pid} {}", command_line(*pid)))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        fixture.terminal_row(&session_id),
        ("high".to_string(), "interrupted".to_string()),
        "the row of a sandboxed launch ended by a SIGTERM nobody recorded a stop for is \
         settled interrupted, at its level"
    );
    assert_eq!(
        fixture.daemon_pid(),
        Some(daemon),
        "the daemon that ran before the signal still runs: no restart, so no startup sweep \
         settled the row"
    );
}

/// [`e2e_cli_recorder_wrapped_sandboxed_agent_start_sigterm_settles_interrupted`]
/// with the **relaunched copy** dying by a signal of its own: `SIGKILL` to
/// the `ah agent start` the launch relaunched into its delegated scope (the
/// launch itself is not signalled). Nobody told the run to stop, so the
/// launch reads that death by a signal it did not send as a lost execution
/// (`crate::agent::launch_wait::unstopped_run_end` in `ah-cli`): it terminates
/// the scope with the same signal, settles the row `interrupted`, and dies by
/// `SIGKILL` itself, as it would have had it been the relaunched process —
/// the recorder reports `128 + SIGKILL`. Nothing the recorder recorded is
/// left running, and the daemon that ran before is the one that still runs.
/// It expected `failed` until 2026-11-18 (renamed from
/// `…_relaunch_killed_settles_failed`): a death by a signal nobody recorded a
/// stop for is `interrupted` since the operator decisions of 2026-11-12
/// (`specs/Session-Activity-States.md` § "How an execution ends (operator
/// decisions, 2026-11-12)", decision 2, and the `interrupted` row of
/// § States: "an agent process killed by a signal the recorder did not
/// send ..., and likewise an agent a launch runs without a recorder").
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
#[cfg(target_os = "linux")]
#[test]
fn e2e_cli_recorder_wrapped_sandboxed_agent_start_relaunch_killed_settles_interrupted() {
    let fixture = Fixture::new(
        "e2e_cli_recorder_wrapped_sandboxed_agent_start_relaunch_killed_settles_interrupted",
    );
    fixture.configure_default_priority("high");
    let agent = fixture.signal_counting_claude("exit:143");
    let session_id = fixture.fresh_session_id();
    let argv = [
        "agent",
        "start",
        "--agent",
        "claude",
        "--working-copy",
        "in-place",
        "--sandbox",
        "--prompt",
        PROMPT,
    ];
    let env = agent.env();
    let env: Vec<(&str, &str)> = env.iter().map(|(key, value)| (*key, value.as_str())).collect();
    let recorder = fixture.spawn_recorded_with_env(&session_id, &argv, &env);
    let recorder_pid = recorder.child.id();
    let mut recorder = recorder;

    let deadline = Instant::now() + INVOCATION_BUDGET;
    loop {
        let running = descendants_of(recorder_pid).into_iter().any(|pid| {
            let line = command_line(pid);
            line.contains("signal-counting-agent --dir") && !line.contains("--version")
        });
        if running {
            break;
        }
        if let Some(status) = recorder.child.try_wait().expect("poll the recorder") {
            panic!(
                "the recorder exited ({status}) before its agent ran:\n{}",
                String::from_utf8_lossy(&std::fs::read(&recorder.stderr_path).unwrap_or_default())
            );
        }
        assert!(
            Instant::now() < deadline,
            "the sandboxed agent did not start; see {}",
            fixture.log_path.display()
        );
        // Waiting on the launch to start its agent in the sandbox.
        std::thread::sleep(Duration::from_millis(50));
    }
    let daemon = fixture
        .daemon_pid()
        .unwrap_or_else(|| panic!("the recorded launch's daemon runs"));
    let daemons = descendants_of(daemon);
    let tree: Vec<u32> = descendants_of(recorder_pid)
        .into_iter()
        .filter(|pid| *pid != daemon && !daemons.contains(pid))
        .collect();
    // The relaunched copy: an `ah agent start` whose parent is one too.
    let relaunched = *tree
        .iter()
        .find(|pid| is_agent_start(**pid) && parent_of(**pid).is_some_and(is_agent_start))
        .unwrap_or_else(|| panic!("vacuity: the launch relaunched itself in {tree:?}"));
    fixture.record(&format!(
        "recorder {recorder_pid}; relaunched {relaunched} ({}); daemon {daemon}; tree {:?}",
        command_line(relaunched),
        tree.iter()
            .map(|pid| format!("{pid} {}", command_line(*pid)))
            .collect::<Vec<_>>()
    ));
    assert_eq!(
        fixture.row_status(&session_id),
        Some(("high".to_string(), "running".to_string())),
        "vacuity: the launch registered its row and the run has not ended"
    );
    // SAFETY: a plain signal to the relaunched copy, a process of the tree
    // this test started.
    unsafe { libc::kill(relaunched as libc::pid_t, libc::SIGKILL) };
    let ended = fixture.wait_recorded(recorder);
    fixture.record(&format!("after SIGKILL:\n{}", fixture.describe(&ended)));

    assert_eq!(
        recorded_exit_code(&ended),
        Some(128 + libc::SIGKILL),
        "the launch dies by the signal its relaunched copy died by:\n{}",
        fixture.describe(&ended)
    );
    let left = still_running(&tree, Duration::from_secs(10));
    assert!(
        left.is_empty(),
        "nothing the recorder recorded is left running after it exits: {:?}",
        left.iter()
            .map(|pid| format!("{pid} {}", command_line(*pid)))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        fixture.terminal_row(&session_id),
        ("high".to_string(), "interrupted".to_string()),
        "a relaunch that died by a signal nobody recorded a stop for is a lost execution, \
         settled interrupted at its level"
    );
    assert_eq!(
        fixture.daemon_pid(),
        Some(daemon),
        "the daemon that ran before still runs: no restart, so no startup sweep settled the row"
    );
}

/// A stop signal that reaches a recorder-wrapped `ah agent start` **before
/// its agent is spawned** — here while the launch probes `claude --version`
/// (the stand-in, [`Fixture::signal_counting_claude_with`], sleeps in its
/// probe), after the launch registered its row — settles the row
/// `interrupted` (a `SIGTERM` nobody recorded a stop for is a lost execution,
/// `specs/Session-Activity-States.md` § "How an execution ends (operator
/// decisions, 2026-11-12)", decision 1;
/// `specs/CLI/server.md` § Signals and exit status: "settles the row as that
/// signal reads … `interrupted` for a `SIGTERM`") and ends the launch by that
/// signal (`128 + SIGTERM` as the recorder
/// reports it), as `SIGTERM` ended the launch before it handled stop signals
/// at all. The agent is never spawned, the probe is not left running, and
/// the daemon is the one that ran before (no startup sweep settled the row).
///
/// The launch used to install its handling only just before the spawn, so
/// the signal killed it by the default action and the row stayed `running`.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/CLI/server.md#signals-and-exit-status
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_agent_start_sigterm_before_the_agent_spawns_settles_interrupted() {
    let fixture = Fixture::new(
        "e2e_cli_recorder_wrapped_agent_start_sigterm_before_the_agent_spawns_settles_interrupted",
    );
    // The daemon is started first, by a completed launch whose environment
    // names no `claude` stand-in: a daemon inherits the environment of the
    // process that starts it, and one started by this test's recorder (whose
    // environment names the stand-in, `AH_CLAUDE_BINARY`) probes
    // `claude --version` itself while it discovers the installed agents. That
    // probe, a child of the daemon, would be the one to write `version.pid`
    // and sleep, instead of the launch's.
    let warm_id = fixture.fresh_session_id();
    let warm = fixture.agent_start_argv(&[]);
    let warm: Vec<&str> = warm.iter().map(String::as_str).collect();
    let warmed = fixture.recorded(&warm_id, &warm);
    fixture.assert_ran_without_warning(&warmed);

    let agent = fixture.signal_counting_claude_with("exit:143", &["--version-sleep-ms", "120000"]);
    let session_id = fixture.fresh_session_id();
    let argv = [
        "agent",
        "start",
        "--agent",
        "claude",
        "--working-copy",
        "in-place",
        "--prompt",
        PROMPT,
    ];
    let env = agent.env();
    let env: Vec<(&str, &str)> = env.iter().map(|(key, value)| (*key, value.as_str())).collect();
    let mut recorder = fixture.spawn_recorded_with_env(&session_id, &argv, &env);
    let recorder_pid = recorder.child.id();
    let probe_file = agent.dir.join("version.pid");
    let deadline = Instant::now() + INVOCATION_BUDGET;
    let probe: u32 = loop {
        if let Some(pid) = std::fs::read_to_string(&probe_file)
            .ok()
            .and_then(|raw| raw.trim().parse().ok())
        {
            break pid;
        }
        if let Some(status) = recorder.child.try_wait().expect("poll the recorder") {
            panic!(
                "the recorder exited ({status}) before the launch probed its agent:\n{}",
                String::from_utf8_lossy(&std::fs::read(&recorder.stderr_path).unwrap_or_default())
            );
        }
        assert!(
            Instant::now() < deadline,
            "the launch did not probe its agent's version; see {}",
            fixture.log_path.display()
        );
        // Waiting on the launch to probe `claude --version`.
        std::thread::sleep(Duration::from_millis(50));
    };
    let chain = process_chain(probe, recorder_pid);
    let launch_pid = chain
        .iter()
        .copied()
        .find(|pid| command_line(*pid).contains(" agent start "))
        .unwrap_or_else(|| {
            panic!(
                "vacuity: the probe {probe} runs under `ah agent start`; its ancestors: {}",
                chain
                    .iter()
                    .map(|pid| format!("{pid} {}", command_line(*pid)))
                    .collect::<Vec<_>>()
                    .join(" <- ")
            )
        });
    let daemon = fixture
        .daemon_pid()
        .unwrap_or_else(|| panic!("the recorded launch's daemon runs"));
    fixture.record(&format!(
        "recorder {recorder_pid}; launch {launch_pid} ({}); probe {probe} ({}); daemon {daemon}",
        command_line(launch_pid),
        command_line(probe)
    ));
    assert_eq!(
        (
            fixture.row_status(&session_id),
            agent.read_pid(),
            is_running(probe)
        ),
        (
            Some(("normal".to_string(), "running".to_string())),
            None,
            true
        ),
        "vacuity: the launch registered its row and is probing its agent, which has not been \
         spawned"
    );

    // SAFETY: a plain signal to the launch, a process of the tree this test
    // started.
    unsafe { libc::kill(launch_pid as libc::pid_t, libc::SIGTERM) };
    let stopped = fixture.wait_recorded(recorder);
    fixture.record(&format!("after SIGTERM:\n{}", fixture.describe(&stopped)));

    assert_eq!(
        recorded_exit_code(&stopped),
        Some(128 + libc::SIGTERM),
        "the launch ends by the SIGTERM:\n{}",
        fixture.describe(&stopped)
    );
    // Operator decision 1 of 2026-11-12 (see the doc comment).
    assert_eq!(
        fixture.terminal_row(&session_id),
        ("normal".to_string(), "interrupted".to_string()),
        "the row of a launch ended by a SIGTERM before its agent ran is settled interrupted"
    );
    assert_eq!(agent.read_pid(), None, "the agent was never spawned");
    assert_eq!(
        still_running(&[probe, launch_pid], Duration::from_secs(10)),
        Vec::<u32>::new(),
        "neither the launch nor its version probe is left running"
    );
    assert_eq!(
        fixture.daemon_pid(),
        Some(daemon),
        "the daemon that ran before the signal still runs: no restart, so no startup sweep \
         settled the row"
    );
}

/// The ACP scaffolding stopped by `signal` sent to `ah agent start` alone
/// (see [`e2e_cli_recorder_wrapped_agent_start_sigterm_to_the_launch_alone_settles_interrupted`]),
/// whose row then reads `status`.
fn launch_alone_stop_signal_stops_the_agent(name: &str, signal: libc::c_int, status: &str) {
    let fixture = Fixture::new(name);
    fixture.configure_default_priority("high");
    let probe = fixture.signal_noting_agent();
    let session_id = fixture.fresh_session_id();
    let mut mid = MidTurn::start(&fixture, &probe, &session_id);

    probe.assert_mid_turn(mid.tool_pid, mid.tool_started);
    // SAFETY: a plain signal to the launch, a process of the tree this test
    // started.
    unsafe { libc::kill(mid.launch_pid as libc::pid_t, signal) };
    let (stopped, took) = mid.finish(&fixture);

    assert_eq!(
        recorded_exit_code(&stopped),
        Some(128 + signal),
        "the launch forwards signal {signal} to `ah tui acp-client`, which dies by it, and \
         exits as its agent did (in {took:?}):\n{}",
        fixture.describe(&stopped)
    );
    mid.assert_settled_and_gone(&fixture, &session_id, status);
}

/// A recorder-wrapped `ah agent start` on a **cold** start — no daemon is
/// running, so the recorder starts one while the launch registers its session
/// row — keeps the daemon its recorder started: exactly one daemon starts in
/// the fixture, none is told to shut down, the PID file still names that one
/// daemon after the launch, and the row reads `completed` at the configured
/// level straight from the daemon database.
///
/// The launch joins the recorder's daemon start (the same discovery, under
/// the same spawn lock) before it writes the row. It used to run its own
/// strict-version discovery, which read the recorder's freshly started daemon
/// as a stale build and terminated it about 30 ms after it signalled
/// readiness, then started a second one.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_recorder_wrapped_agent_start_cold_start_keeps_the_recorders_daemon() {
    let fixture =
        Fixture::new("e2e_cli_recorder_wrapped_agent_start_cold_start_keeps_the_recorders_daemon");
    fixture.configure_default_priority("high");
    assert_eq!(
        (fixture.daemon_pid(), fixture.daemon_starts()),
        (None, Vec::new()),
        "vacuity: no daemon runs or ever ran in the fixture before the launch"
    );

    let session_id = fixture.fresh_session_id();
    let argv = fixture.agent_start_argv(&[]);
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let wrapped = fixture.recorded(&session_id, &argv);
    fixture.assert_ran_without_warning(&wrapped);

    let starts = fixture.daemon_starts();
    let shutdowns = fixture.daemon_log_lines("received shutdown signal");
    fixture.record(&format!(
        "daemon starts {starts:?}; shutdowns {shutdowns:?}; PID file names {:?}",
        fixture.daemon_pid()
    ));
    assert_eq!(
        starts.len(),
        1,
        "exactly one daemon starts on a cold recorded launch: {starts:?}"
    );
    assert_eq!(
        shutdowns,
        Vec::<String>::new(),
        "no daemon is told to shut down"
    );
    assert_eq!(
        fixture.daemon_pid(),
        Some(starts[0]),
        "the daemon the recorder started is still the one running"
    );
    assert_eq!(
        fixture.terminal_row(&session_id),
        ("high".to_string(), "completed".to_string()),
        "the row is stored at the configured level and settled"
    );
}

/// The twin of [`e2e_cli_agent_start_local_priority_warns_unstored`] with the
/// level `critical`: the local `ah agent start` validates every layer and
/// refuses before the agent runs. (Before, a local launch never resolved the
/// level at all, so `AH_PRIORITY=critical` launched the agent.)
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#surfaces
#[test]
fn e2e_cli_agent_start_local_rejects_unknown_priority() {
    let fixture = Fixture::new("e2e_cli_agent_start_local_rejects_unknown_priority");
    for (extra, env, refusal) in [
        (&["--priority", "critical"][..], None, "'critical'"),
        (&[][..], Some("critical"), ENV_REJECTION),
    ] {
        let env: Vec<(&str, &str)> = env.map(|level| ("AH_PRIORITY", level)).into_iter().collect();
        let launched = fixture.agent_start(extra, &env);
        fixture.assert_refused_before_launch(&launched, refusal);
    }
}

// ---------------------------------------------------------------------------
// `ah task create` on the local task manager
// ---------------------------------------------------------------------------

/// A local `ah task create` — no remote server: the local task manager opens
/// a task window (in this fixture's tmux server) that runs
/// `ah agent record … --task-manager-socket <the task manager's socket> --
/// ah acp client …` with mock-agent — writes the level on the session row it
/// creates. `--priority high` lists the session at `high` once mock-agent has
/// finished, `AH_PRIORITY=low` with no flag at `low`, and with neither
/// (control) at `normal`, so the first two readings are the flag and the
/// variable at work. `ah session priority` then changes the first one.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#surfaces
#[test]
fn e2e_cli_local_task_priority_is_stored_and_changeable() {
    let fixture = Fixture::new("e2e_cli_local_task_priority_is_stored_and_changeable");
    fixture.prepare_task_repo();

    let flagged = fixture.local_task(&["--priority", "high"], &[]);
    assert_eq!(
        (flagged.priority.as_str(), flagged.status.as_str()),
        ("high", "completed"),
        "the task's session holds the flag's level and mock-agent ran it to completion; task \
         windows:\n{}",
        fixture.task_window_output()
    );

    let from_env = fixture.local_task(&[], &[("AH_PRIORITY", "low")]);
    assert_eq!(
        (from_env.priority.as_str(), from_env.status.as_str()),
        ("low", "completed")
    );

    let unset = fixture.local_task(&[], &[]);
    assert_eq!(
        (unset.priority.as_str(), unset.status.as_str()),
        ("normal", "completed"),
        "control: no level set anywhere is the default"
    );

    fixture.change_priority(&flagged.id, "urgent");
    assert_eq!(
        fixture.priority_over_rest(&flagged.id),
        "urgent",
        "the task's session level can be changed after creation"
    );
    assert_eq!(
        fixture.priority_over_rest(&from_env.id),
        "low",
        "changing one session leaves the others alone"
    );
    fixture.assert_only_its_own_daemon_state();
}

/// The twin of [`e2e_cli_local_task_priority_is_stored_and_changeable`] with
/// the level `critical`, as `--priority critical` and as
/// `AH_PRIORITY=critical`: refused before the task manager opens a window, so
/// no session is listed and no task window exists.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#surfaces
#[test]
fn e2e_cli_local_task_rejects_unknown_priority() {
    let fixture = Fixture::new("e2e_cli_local_task_rejects_unknown_priority");
    fixture.prepare_task_repo();
    for (extra, env, refusal) in [
        (&["--priority", "critical"][..], None, "'critical'"),
        (&[][..], Some("critical"), ENV_REJECTION),
    ] {
        let env: Vec<(&str, &str)> = env.map(|level| ("AH_PRIORITY", level)).into_iter().collect();
        let launched = fixture.task_create(extra, &env);
        fixture.assert_refused_before_launch(&launched, refusal);
    }
    assert!(
        !fixture.any_task_window(),
        "a refused task opens no task window"
    );
    assert_eq!(fixture.listed_sessions(), Vec::<(String, String)>::new());
}

/// The case a task window really runs for a direct-launcher agent: a local
/// `ah task create --agent claude` opens a window running
/// `ah agent record … --task-manager-socket <the task manager's socket> --
/// ah claude --no-record …`, and that `--no-record` launch runs inside the
/// session the task created. Real Claude Code runs, pinned to the LLM API
/// Proxy test server (the only mock).
///
/// With `[inbox] default-priority = "high"` in the user layer and
/// `--priority low` on the task, the task's session is listed at `low` and
/// completed — the launch inside it, which resolves `high` from the same
/// configuration, neither overwrites the level nor says it is not stored — and
/// the window shows the scenario's answer, so Claude Code really ran there.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[test]
fn e2e_cli_local_task_claude_no_record_launch_keeps_task_priority() {
    let fixture = Fixture::new("e2e_cli_local_task_claude_no_record_launch_keeps_task_priority");
    fixture.configure_default_priority("high");
    fixture.prepare_task_branch();
    let proxy = LlmProxy::start(&fixture, "claude");
    let pinned = proxy.claude_pinning_env();
    let env: Vec<(&str, &str)> = pinned.iter().map(|(k, v)| (*k, v.as_str())).collect();

    let task = fixture.local_task(&["--agent", "claude", "--priority", "low"], &env);
    assert_eq!(
        (task.priority.as_str(), task.status.as_str()),
        ("low", "completed"),
        "the task's level stands: the `--no-record` launch inside it writes nothing over it"
    );
    let printed = fixture.task_window_output();
    assert!(
        printed.contains(AGENT_ANSWER),
        "Claude Code ran in the task window and the proxy answered it:\n{printed}"
    );
    assert!(
        !printed.contains("warning: session priority"),
        "the launch runs inside the task's session record and warns about nothing:\n{printed}"
    );
    assert!(
        proxy.served_requests() > 0,
        "Claude Code's requests reached the proxy: {}",
        proxy.log_hint()
    );
    fixture.assert_only_its_own_daemon_state();
}

// ---------------------------------------------------------------------------
// LLM API Proxy
// ---------------------------------------------------------------------------

/// The LLM API Proxy test server playing the fixture's scenario: the only mock
/// in a test that runs a real agent. Killed on drop.
struct LlmProxy {
    child: std::process::Child,
    base_url: String,
    request_log: PathBuf,
    server_log: PathBuf,
}

impl LlmProxy {
    fn start(fixture: &Fixture, agent_type: &str) -> Self {
        Self::start_with(fixture, &fixture.scenario, agent_type)
    }

    /// [`Self::start`] playing `scenario` instead of the fixture's.
    fn start_with(fixture: &Fixture, scenario: &Path, agent_type: &str) -> Self {
        let dir = fixture.root.path().join("llm-api-proxy");
        std::fs::create_dir_all(&dir).expect("create the proxy directory");
        let request_log = dir.join("requests.jsonl");
        let server_log = dir.join("server.log");
        let child = Command::new(resolve_llm_api_proxy_bin())
            .current_dir(&dir)
            .args(["test-server", "--port", "0", "--scenario-file"])
            .arg(scenario)
            .args(["--agent-type", agent_type, "--request-log"])
            .arg(&request_log)
            .args(["--log-body", "--minimize-logs"])
            .env(
                "LLM_API_PROXY_AGENT_REQUESTS_DIR",
                dir.join("agent-requests"),
            )
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&server_log).expect("create the proxy log"))
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start llm-api-proxy (`cargo build -p llm-api-proxy`)");
        let mut proxy = Self {
            child,
            base_url: String::new(),
            request_log,
            server_log,
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let announced = std::fs::read_to_string(&proxy.server_log)
                .unwrap_or_default()
                .lines()
                .find_map(|line| {
                    line.split("[llm-api-proxy] Server listening on port ")
                        .nth(1)
                        .and_then(|port| port.trim().parse::<u16>().ok())
                });
            if let Some(port) = announced {
                proxy.base_url = format!("http://127.0.0.1:{port}");
                return proxy;
            }
            assert!(
                proxy.child.try_wait().expect("poll the proxy").is_none(),
                "llm-api-proxy exited before announcing its port: {}",
                proxy.log_hint()
            );
            assert!(
                Instant::now() < deadline,
                "llm-api-proxy did not announce its port: {}",
                proxy.log_hint()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Pin Claude Code to this server through its own base-URL variable, with
    /// a placeholder for every credential it accepts, as
    /// `tests/e2e-tests/loop-modes` does. A task window forwards these to the
    /// agent (`LocalTaskManager`'s pane environment). As a fence, any request
    /// that is not to this loopback server goes through an HTTP(S) proxy that
    /// does not exist, so it fails instead of reaching a real provider.
    fn claude_pinning_env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("ANTHROPIC_BASE_URL", self.base_url.clone()),
            ("ANTHROPIC_API_KEY", "ah-proxy-managed".to_string()),
            ("CLAUDE_CODE_OAUTH_TOKEN", "ah-proxy-managed".to_string()),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_string()),
            ("DISABLE_AUTOUPDATER", "1".to_string()),
            ("HTTPS_PROXY", "http://127.0.0.1:9".to_string()),
            ("HTTP_PROXY", "http://127.0.0.1:9".to_string()),
            // Both spellings: Node's HTTP stack honours the lowercase ones.
            ("https_proxy", "http://127.0.0.1:9".to_string()),
            ("http_proxy", "http://127.0.0.1:9".to_string()),
            ("NO_PROXY", "127.0.0.1,localhost".to_string()),
            ("no_proxy", "127.0.0.1,localhost".to_string()),
        ]
    }

    /// How many requests the server answered.
    fn served_requests(&self) -> usize {
        std::fs::read_to_string(&self.request_log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("\"type\":\"request\""))
            .count()
    }

    fn log_hint(&self) -> String {
        format!(
            "proxy log {}, request log {}",
            self.server_log.display(),
            self.request_log.display()
        )
    }
}

impl Drop for LlmProxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// The statuses a session ends in (`ah session list`'s `status`).
const TERMINAL_STATUSES: &[&str] = &["completed", "failed", "cancelled", "stopped", "interrupted"];

/// One session as `ah --json session list` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListedSession {
    id: String,
    priority: String,
    status: String,
}

/// A recorder [`Fixture::spawn_recorded`] started.
struct RunningRecorder {
    child: std::process::Child,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
}

impl Drop for RunningRecorder {
    /// A recorder a failing test leaves running is killed with its process
    /// group (the launch, its agent and the turn's tool command), so it can
    /// neither outlive the test nor respawn the daemon [`Fixture`]'s `Drop`
    /// stops (the recorder is declared after the fixture, so it is dropped
    /// first). Only a recorder not yet reaped is signalled: until it is, its
    /// pid, and the group it leads, cannot belong to anyone else.
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            // SAFETY: a plain signal to the group this unreaped child leads.
            unsafe { libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }
}

/// The agent [`Fixture::signal_noting_agent`] wrote.
struct SignalNotingAgent {
    /// The `--acp-agent-cmd`.
    command: String,
    /// Where it writes its pids and the signals it received.
    dir: PathBuf,
}

impl SignalNotingAgent {
    /// The agent shell's pid and mock-agent's, once both run; panics if the
    /// recorder exits first or they do not start within the budget.
    fn wait_until_running(&self, recorder: &mut RunningRecorder, fixture: &Fixture) -> (u32, u32) {
        let deadline = Instant::now() + INVOCATION_BUDGET;
        loop {
            let read = |name: &str| -> Option<u32> {
                std::fs::read_to_string(self.dir.join(name)).ok()?.trim().parse().ok()
            };
            if let (Some(agent), Some(mock)) = (read("agent.pid"), read("mock.pid")) {
                return (agent, mock);
            }
            if let Some(status) = recorder.child.try_wait().expect("poll the recorder") {
                panic!(
                    "the recorder exited ({status}) before its agent ran:\n{}",
                    String::from_utf8_lossy(
                        &std::fs::read(&recorder.stderr_path).unwrap_or_default()
                    )
                );
            }
            assert!(
                Instant::now() < deadline,
                "the agent did not start; see {}",
                fixture.log_path.display()
            );
            // Waiting on the launch to start its agent.
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The pid of the turn's tool command once it runs, and when this saw it
    /// start — the turn is then in progress, waiting on it, for less than
    /// [`MOCK_AGENT_TERMINAL_WAIT`]; panics if the recorder exits first or the
    /// turn does not reach it within the budget.
    fn wait_until_mid_turn(
        &self,
        recorder: &mut RunningRecorder,
        fixture: &Fixture,
    ) -> (u32, Instant) {
        let deadline = Instant::now() + INVOCATION_BUDGET;
        loop {
            if let Some(tool) = std::fs::read_to_string(self.dir.join("tool.pid"))
                .ok()
                .and_then(|raw| raw.trim().parse().ok())
            {
                return (tool, Instant::now());
            }
            if let Some(status) = recorder.child.try_wait().expect("poll the recorder") {
                panic!(
                    "the recorder exited ({status}) before its agent's turn reached its tool:\n{}",
                    String::from_utf8_lossy(
                        &std::fs::read(&recorder.stderr_path).unwrap_or_default()
                    )
                );
            }
            assert!(
                Instant::now() < deadline,
                "the agent's turn did not reach its tool; see {}",
                fixture.log_path.display()
            );
            // Waiting on the turn to start its tool.
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Fail loudly unless the turn is still in progress: the tool command
    /// started less than [`SIGNAL_WINDOW`] ago — well inside the
    /// [`MOCK_AGENT_TERMINAL_WAIT`] after which mock-agent would end the turn
    /// on its own — and still runs. Called immediately before a test signals,
    /// so a signal that would land after the turn ended (and a test that
    /// would then pass vacuously, or for the wrong reason) is a failure.
    fn assert_mid_turn(&self, tool_pid: u32, tool_started: Instant) {
        let since = tool_started.elapsed();
        assert!(
            since < SIGNAL_WINDOW,
            "vacuity: the signal must be sent within {SIGNAL_WINDOW:?} of the turn's tool \
             starting, well before mock-agent ends the turn {MOCK_AGENT_TERMINAL_WAIT:?} after \
             it; {since:?} have passed (a loaded host?)"
        );
        assert_eq!(
            still_running(&[tool_pid], Duration::ZERO),
            vec![tool_pid],
            "vacuity: the turn's tool command still runs when the signal is sent"
        );
    }

    /// The signals the agent shell noted, in order.
    fn signals(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("signals"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

/// A recorder-wrapped `ah agent start` whose ACP agent
/// ([`Fixture::signal_noting_agent`]) is mid-turn, waiting on its tool.
struct MidTurn {
    recorder: RunningRecorder,
    recorder_pid: u32,
    /// `ah agent start`: the parent of `ah tui acp-client`.
    launch_pid: u32,
    /// The agent shell, `ah tui acp-client`, `ah agent start` and the
    /// recorder's supervisor, as [`process_chain`] reads them.
    tree: Vec<u32>,
    mock_pid: u32,
    tool_pid: u32,
    tool_started: Instant,
    daemon: u32,
}

impl MidTurn {
    /// Start the recorder and wait until the turn waits on its tool, checking
    /// the shape of the tree and that the row reads `running`.
    fn start(fixture: &Fixture, probe: &SignalNotingAgent, session_id: &str) -> Self {
        let argv = fixture.agent_start_argv_with(&probe.command, &[]);
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let mut recorder = fixture.spawn_recorded(session_id, &argv);
        let recorder_pid = recorder.child.id();
        let (agent_pid, mock_pid) = probe.wait_until_running(&mut recorder, fixture);
        let (tool_pid, tool_started) = probe.wait_until_mid_turn(&mut recorder, fixture);
        let tree = process_chain(agent_pid, recorder_pid);
        let launch_pid = tree
            .iter()
            .position(|pid| command_line(*pid).contains(" tui acp-client"))
            .and_then(|index| tree.get(index + 1).copied())
            .unwrap_or_else(|| panic!("vacuity: `ah tui acp-client` and its parent in {tree:?}"));
        let daemon = fixture
            .daemon_pid()
            .unwrap_or_else(|| panic!("the recorded launch's daemon runs"));
        fixture.record(&format!(
            "recorder {recorder_pid}; recorded tree {tree:?} ({}); launch {launch_pid}; \
             mock-agent {mock_pid}; tool {tool_pid}; daemon {daemon}",
            tree.iter().map(|pid| command_line(*pid)).collect::<Vec<_>>().join(" <- "),
        ));
        assert!(
            command_line(launch_pid).contains(" agent start "),
            "vacuity: `ah tui acp-client` runs under `ah agent start`: {}",
            command_line(launch_pid)
        );
        assert_eq!(
            fixture.row_status(session_id).map(|(_, status)| status),
            Some("running".to_string()),
            "vacuity: the launch registered its row and the run has not ended"
        );
        Self {
            recorder,
            recorder_pid,
            launch_pid,
            tree,
            mock_pid,
            tool_pid,
            tool_started,
            daemon,
        }
    }

    /// Wait for the recorder to exit; what it printed, and how long that took.
    fn finish(&mut self, fixture: &Fixture) -> (Output, Duration) {
        let started = Instant::now();
        let output = fixture.wait_recorded_mut(&mut self.recorder);
        let took = started.elapsed();
        fixture.record(&format!(
            "after the signal ({took:?}):\n{}",
            fixture.describe(&output)
        ));
        (output, took)
    }

    /// Nothing of the recorded tree is left, the row reads `status` at the
    /// configured level, and the daemon that ran mid-turn still runs.
    fn assert_settled_and_gone(&self, fixture: &Fixture, session_id: &str, status: &str) {
        let mut everything = self.tree.clone();
        everything.extend([self.mock_pid, self.tool_pid]);
        let left = still_running(&everything, Duration::from_secs(10));
        assert!(
            left.is_empty(),
            "nothing the recorder recorded is left running after it exits: {:?}",
            left.iter()
                .map(|pid| format!("{pid} {}", command_line(*pid)))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            fixture.terminal_row(session_id),
            ("high".to_string(), status.to_string()),
            "the row of a launch ended by a signal is settled {status}, at its level"
        );
        assert_eq!(
            fixture.daemon_pid(),
            Some(self.daemon),
            "the daemon that ran mid-turn still runs: no restart, so no startup sweep settled \
             the row"
        );
    }
}

/// How many of each stop signal [`Fixture::signal_counting_claude`]'s agent
/// received.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SignalCounts {
    term: u32,
    hup: u32,
    int: u32,
}

/// The stand-in `claude` [`Fixture::signal_counting_claude`] wrote.
struct CountingAgent {
    /// The `AH_CLAUDE_BINARY` script.
    script: PathBuf,
    /// Where `signal-counting-agent` writes its pid and counts.
    dir: PathBuf,
}

impl CountingAgent {
    /// The agent's pid once it runs (not the `--version` probe, which writes
    /// nothing).
    fn read_pid(&self) -> Option<u32> {
        std::fs::read_to_string(self.dir.join("agent.pid")).ok()?.trim().parse().ok()
    }

    /// The counts it last wrote.
    fn counts(&self) -> SignalCounts {
        let raw = std::fs::read_to_string(self.dir.join("signals")).unwrap_or_default();
        let count = |name: &str| -> u32 {
            raw.lines()
                .find_map(|line| line.strip_prefix(name)?.trim().parse().ok())
                .unwrap_or(0)
        };
        SignalCounts {
            term: count("TERM "),
            hup: count("HUP "),
            int: count("INT "),
        }
    }

    /// What the launch needs to run it as `claude` without reaching any
    /// provider: the binary, a placeholder key (the launch requires one for
    /// Claude), and, as a fence, a base URL and HTTP(S) proxy that do not
    /// exist.
    fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            (
                "AH_CLAUDE_BINARY",
                self.script.to_string_lossy().into_owned(),
            ),
            ("ANTHROPIC_API_KEY", "placeholder-not-a-key".to_string()),
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9".to_string()),
            ("HTTPS_PROXY", "http://127.0.0.1:9".to_string()),
            ("HTTP_PROXY", "http://127.0.0.1:9".to_string()),
            // Both spellings: Node's HTTP stack honours the lowercase ones.
            ("https_proxy", "http://127.0.0.1:9".to_string()),
            ("http_proxy", "http://127.0.0.1:9".to_string()),
            ("NO_PROXY", "127.0.0.1,localhost".to_string()),
            ("no_proxy", "127.0.0.1,localhost".to_string()),
        ]
    }
}

/// A recorder-wrapped `ah agent start --agent claude` whose `claude` is
/// [`Fixture::signal_counting_claude`]'s, running and not yet signalled.
struct CountedRun {
    recorder: RunningRecorder,
    recorder_pid: u32,
    /// `ah agent start`: the agent's parent. Only the Linux-only test that
    /// signals the launch alone reads it.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    launch_pid: u32,
    session_id: String,
    daemon: u32,
}

impl CountedRun {
    /// Start it — interactively, so the agent is the launch's own child (a
    /// non-interactive Claude launch puts a prompt-feeding shell between them)
    /// — and wait until the agent runs under `ah agent start` with the row
    /// `running`.
    fn start(fixture: &Fixture, agent: &CountingAgent) -> Self {
        let session_id = fixture.fresh_session_id();
        let argv = [
            "agent",
            "start",
            "--agent",
            "claude",
            "--working-copy",
            "in-place",
            "--prompt",
            PROMPT,
        ];
        let env = agent.env();
        let env: Vec<(&str, &str)> =
            env.iter().map(|(key, value)| (*key, value.as_str())).collect();
        let mut recorder = fixture.spawn_recorded_with_env(&session_id, &argv, &env);
        let recorder_pid = recorder.child.id();
        let deadline = Instant::now() + INVOCATION_BUDGET;
        let agent_pid = loop {
            if let Some(pid) = agent.read_pid() {
                break pid;
            }
            if let Some(status) = recorder.child.try_wait().expect("poll the recorder") {
                panic!(
                    "the recorder exited ({status}) before its agent ran:\n{}",
                    String::from_utf8_lossy(
                        &std::fs::read(&recorder.stderr_path).unwrap_or_default()
                    )
                );
            }
            assert!(
                Instant::now() < deadline,
                "the agent did not start; see {}",
                fixture.log_path.display()
            );
            // Waiting on the launch to start its agent.
            std::thread::sleep(Duration::from_millis(50));
        };
        let launch_pid = parent_of(agent_pid).expect("the agent's parent");
        let daemon = fixture
            .daemon_pid()
            .unwrap_or_else(|| panic!("the recorded launch's daemon runs"));
        fixture.record(&format!(
            "recorder {recorder_pid}; agent {agent_pid} under {launch_pid} ({}); daemon {daemon}",
            command_line(launch_pid)
        ));
        assert!(
            command_line(launch_pid).contains(" agent start "),
            "vacuity: the agent is the launch's own child: {}",
            command_line(launch_pid)
        );
        assert_eq!(
            (
                fixture.row_status(&session_id).map(|(_, status)| status),
                agent.counts()
            ),
            (Some("running".to_string()), SignalCounts::default()),
            "vacuity: the launch registered its row, the run has not ended and nothing has \
             signalled the agent"
        );
        Self {
            recorder,
            recorder_pid,
            launch_pid,
            session_id,
            daemon,
        }
    }

    /// Wait for the recorder to exit (the agent counts for a moment after the
    /// first signal, then exits as told), and return what it printed.
    fn finish(&mut self, fixture: &Fixture, agent: &CountingAgent) -> Output {
        let output = fixture.wait_recorded_mut(&mut self.recorder);
        fixture.record(&format!(
            "after the signal: agent counted {:?}\n{}",
            agent.counts(),
            fixture.describe(&output)
        ));
        output
    }

    /// The row reads `status` (at the default level) straight from the daemon
    /// database, and the daemon is the one that ran before.
    fn assert_settled(&self, fixture: &Fixture, status: &str) {
        assert_eq!(
            fixture.terminal_row(&self.session_id),
            ("normal".to_string(), status.to_string()),
            "the row of the launch is settled {status}"
        );
        self.assert_daemon_unchanged(fixture);
    }

    fn assert_daemon_unchanged(&self, fixture: &Fixture) {
        assert_eq!(
            fixture.daemon_pid(),
            Some(self.daemon),
            "the daemon that ran before the signal still runs: no restart, so no startup \
             sweep settled the row"
        );
    }
}

/// The exit code of the command a recorder recorded — `ah agent start`
/// here — as the recorder reports it: `0` when the recorder succeeded, else
/// the code in its "Process exited with non-zero status: N" error (the
/// recorder itself then exits 1). `None` when it reports neither.
fn recorded_exit_code(output: &Output) -> Option<i32> {
    if output.status.success() {
        return Some(0);
    }
    const REPORTED: &str = "Process exited with non-zero status: ";
    let stderr = String::from_utf8_lossy(&output.stderr);
    let at = stderr.rfind(REPORTED)? + REPORTED.len();
    stderr[at..].split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// `pid` and its ancestors up to, not including, `stop` (or the first one
/// whose parent cannot be read).
fn process_chain(pid: u32, stop: u32) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut current = pid;
    while current != stop && current > 1 && chain.len() < 16 {
        chain.push(current);
        match parent_of(current) {
            Some(parent) => current = parent,
            None => break,
        }
    }
    chain
}

/// One field of `pid` as POSIX `ps -o <field>= -p <pid>` reports it, on
/// Linux and macOS alike (`-ww`: never truncated); `None` once the process is
/// gone.
fn ps_field(pid: u32, field: &str) -> Option<String> {
    let reported = Command::new("ps")
        .args(["-ww", "-o", &format!("{field}="), "-p", &pid.to_string()])
        .reliable_output()
        .ok()?;
    let value = String::from_utf8_lossy(&reported.stdout).trim().to_string();
    (reported.status.success() && !value.is_empty()).then_some(value)
}

fn parent_of(pid: u32) -> Option<u32> {
    ps_field(pid, "ppid")?.parse().ok()
}

/// `pid`'s command line, for messages and for telling processes apart.
fn command_line(pid: u32) -> String {
    ps_field(pid, "command").unwrap_or_else(|| "(gone)".to_string())
}

/// Whether `pid` is an `ah agent start` process itself (not one, like the
/// recorder's command supervisor, whose arguments name it).
/// Only the Linux recorder tests above use it.
#[cfg(target_os = "linux")]
fn is_agent_start(pid: u32) -> bool {
    let line = command_line(pid);
    let words: Vec<&str> = line.split_whitespace().take(3).collect();
    matches!(words.as_slice(), [program, "agent", "start"] if program.ends_with("/ah") || *program == "ah")
}

/// Whether `pid` runs: it exists and has not exited (a zombie has; `ps`
/// reports its state as `Z`, and Linux briefly as `X` while it is reaped).
///
/// Whether the process exists is the kernel's answer (`kill(pid, 0)`: `ESRCH`
/// once it is gone), not `ps`'s: under the load these tests run in, a `ps`
/// that failed to report a live process read as "gone" — a launch's
/// `--version` probe that the same test's `ps -A` listed for seconds after
/// was "not running" (m3, 2026-11-19). `ps` only tells a zombie (exited, not
/// yet reaped) from a running process. A `ps` that reports nothing leaves an
/// existing process counted as running: a "nothing left running" check then
/// waits out its grace and fails rather than passes, and a vacuity check
/// still requires the process to exist.
fn is_running(pid: u32) -> bool {
    // Pid 0 (and a value past `pid_t`) names no single process: `kill(0, 0)`
    // would probe this test's own process group.
    let Some(pid_t) = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists.
    if unsafe { libc::kill(pid_t, 0) } != 0
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    {
        return false;
    }
    ps_field(pid, "stat").is_none_or(|state| !state.starts_with(['Z', 'X']))
}

/// Every process below `ancestor`, as `ps -A` lists them now.
/// Only the Linux recorder tests above use it.
#[cfg(target_os = "linux")]
fn descendants_of(ancestor: u32) -> Vec<u32> {
    let listed = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid="])
        .reliable_output()
        .map(|listed| String::from_utf8_lossy(&listed.stdout).into_owned())
        .unwrap_or_default();
    let links: Vec<(u32, u32)> = listed
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
        })
        .collect();
    let mut found = Vec::new();
    let mut frontier = vec![ancestor];
    while let Some(parent) = frontier.pop() {
        for (pid, _) in links.iter().filter(|(_, ppid)| *ppid == parent) {
            if !found.contains(pid) {
                found.push(*pid);
                frontier.push(*pid);
            }
        }
    }
    found
}

/// The pids of `pids` still running ([`is_running`]) once `grace` has passed
/// or all of them have exited, whichever is first.
fn still_running(pids: &[u32], grace: Duration) -> Vec<u32> {
    let deadline = Instant::now() + grace;
    loop {
        let running: Vec<u32> = pids.iter().copied().filter(|pid| is_running(*pid)).collect();
        if running.is_empty() || Instant::now() >= deadline {
            return running;
        }
        // Waiting on processes that were signalled to exit.
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A git repository, an isolated `AH_HOME` with its own daemon coordinates, a
/// `PATH` whose `claude-code-acp` is mock-agent, and a per-test log.
struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
    /// The launches' `HOME` (the fixture root), and, for `ah task create`,
    /// the "real" home of the user they run as (`_AH_TEST_HOME`).
    home: PathBuf,
    ah_home: PathBuf,
    scenario: PathBuf,
    mock_agent: PathBuf,
    path: std::ffi::OsString,
    log: std::cell::RefCell<std::fs::File>,
    log_path: PathBuf,
    children: std::cell::RefCell<Vec<u32>>,
    /// This fixture's tmux server (`TMUX_TEST_SOCKET`), where a local
    /// `ah task create` opens its task window; killed on drop.
    tmux_socket: String,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = tempfile::TempDir::new().expect("tempdir");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&repo).expect("create the repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@test.invalid"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("subject.txt"), "the subject\n").expect("seed");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);

        let ah_home = root.path().join("ah-home");
        let home = root.path().to_path_buf();
        for dir in [&ah_home, &root.path().join("sockets")] {
            std::fs::create_dir_all(dir).expect("create a fixture directory");
        }

        // A missing mock-agent fails the test rather than skipping it: passing
        // without having launched anything is what these tests rule out.
        let mock_agent = ah_test_paths::find_executable("mock-agent").unwrap_or_else(|| {
            panic!(
                "these tests launch the workspace's `mock-agent`; build it first \
                 (`cargo build -p mock-agent`)"
            )
        });
        let scenario = root.path().join("answer-the-probe.yaml");
        std::fs::write(
            &scenario,
            format!(
                "name: answer_the_priority_probe\n\
                 timeline:\n\
                 \x20 - userInputs:\n\
                 \x20     - relativeTime: 0\n\
                 \x20       input: '{PROMPT}'\n\
                 \x20 - llmResponse:\n\
                 \x20     - assistant:\n\
                 \x20         - content: {AGENT_ANSWER}\n\
                 \x20           relativeTime: 10\n"
            ),
        )
        .expect("write the scenario");
        let bin = root.path().join("mock-acp-bridge");
        std::fs::create_dir_all(&bin).expect("create the shim dir");
        let shim = bin.join("claude-code-acp");
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nexec {} --scenario {} \"$@\"\n",
                shell_quote(&mock_agent.to_string_lossy()),
                shell_quote(&scenario.to_string_lossy())
            ),
        )
        .expect("write the ACP shim");
        let mut permissions = std::fs::metadata(&shim).expect("stat").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&shim, permissions).expect("chmod");
        let mut path = bin.into_os_string();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());

        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/test-logs/launcher-commands");
        std::fs::create_dir_all(&log_dir).expect("create the test log directory");
        let log_path = log_dir.join(format!("{name}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("create the test log");

        Self {
            root,
            repo,
            home,
            ah_home,
            scenario,
            mock_agent,
            path,
            log: std::cell::RefCell::new(log),
            log_path,
            children: std::cell::RefCell::new(Vec::new()),
            tmux_socket: format!("ah-priority-{}-{}", std::process::id(), unique_suffix()),
        }
    }

    /// `ah <argv>` in the fixture repository, with this fixture's isolation.
    /// `AH_PRIORITY` is unset unless `extra_env` sets it, so the developer's
    /// environment cannot decide what a test observes.
    fn ah(&self, argv: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let output = run_within_budget(self.ah_command(argv, extra_env));
        self.record(&format!(
            "$ {} ah {}\n{}",
            extra_env
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join(" "),
            argv.join(" "),
            self.describe(&output)
        ));
        output
    }

    /// [`Self::ah`] with owned arguments.
    fn ah_owned(&self, argv: &[String], extra_env: &[(&str, &str)]) -> Output {
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        self.ah(&argv, extra_env)
    }

    /// The `ah <argv>` invocation [`Self::ah`] runs, not yet started.
    fn ah_command(&self, argv: &[&str], extra_env: &[(&str, &str)]) -> Command {
        let mut invocation = Command::new(resolve_ah_bin());
        invocation
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            // Not inherited: only a task window needs it ([`Self::task_create`]).
            .env_remove(ah_core::user_home::AH_TEST_HOME_ENV)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            // No managed layer from the host (`/etc/agent-harbor/users/…`),
            // so a host whose file declares a fleet server does not have this
            // fixture's daemon sign in to it with the host's declared API key
            // (`private_daemon::no_managed_config` says why the file must not
            // exist).
            .env(
                private_daemon::MANAGED_CONFIG_ENV,
                private_daemon::absent_managed_config(&self.ah_home),
            )
            // This fixture's daemon, not whichever one already listens at the
            // default location (see `launcher_empty_start.rs`).
            .env("AH_DAEMON_PID_FILE", self.ah_home.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", self.ah_home.join("control.sock"))
            .env("AH_SOCKET_DIR", self.root.path().join("sockets"))
            .env(
                "AH_DETACHED_RUNS_DIR",
                self.root.path().join("detached-runs"),
            )
            .env("PATH", &self.path)
            .env_remove("AH_LOG_FILE")
            // The daemon a launch starts inherits the launch's environment, and
            // its log filter is `RUST_LOG` when that is set. An agent session
            // that runs this suite exports `RUST_LOG=error`, which left the
            // daemon's log holding nothing but the `ah daemon serve` banner it
            // writes to stderr, so the cases that count daemon starts and
            // shutdowns by their `info` lines (`Self::daemon_log_lines`) read
            // none. Without it the daemon logs at its own default level.
            .env_remove("RUST_LOG")
            .env_remove("AH_PRIORITY")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("IN_AGENT_SHELL")
            .env_remove("AH_API_BASE_URL")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_SESSION_ID")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env_remove("AH_TMUX_SOCKET")
            // The request capture of whoever runs the test (an agent session
            // runs under one): its proxy, the CA that proxy presents and its
            // recorder are not this launch's, and a launch that inherited them
            // would send its agent's traffic through that capture instead of
            // to the scenario server.
            .env_remove("AH_RECORDER_IPC_SOCKET")
            .env_remove("AH_REQUEST_CAPTURE_ACTIVE")
            .env_remove("NODE_EXTRA_CA_CERTS")
            .env_remove("HTTPS_PROXY")
            .env_remove("HTTP_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("https_proxy")
            .env_remove("http_proxy")
            .env_remove("all_proxy")
            .env("TMUX_TEST_SOCKET", &self.tmux_socket)
            .args(argv);
        // Nothing of the developer's agent session or provider credentials
        // reaches the launch: a task window forwards every `CLAUDE_*` and
        // `ANTHROPIC_*` variable to the agent it starts.
        for (key, _) in std::env::vars_os() {
            let key = key.to_string_lossy();
            if key.starts_with("CLAUDE") || key.starts_with("ANTHROPIC") {
                invocation.env_remove(key.as_ref());
            }
        }
        for (key, value) in extra_env {
            invocation.env(key, value);
        }
        invocation
    }

    /// `ah session new` with mock-agent behind the `claude` ACP bridge.
    fn session_new(&self, extra: &[&str], env: &[(&str, &str)]) -> Output {
        let mut argv = vec!["session", "new"];
        argv.extend_from_slice(SESSION_NEW_AGENT_ARGS);
        argv.extend_from_slice(extra);
        argv.push(PROMPT);
        self.ah(&argv, env)
    }

    /// `ah agent start` with mock-agent as its ACP agent, locally and on its
    /// own: no task-manager socket, no Direct API.
    fn agent_start(&self, extra: &[&str], env: &[(&str, &str)]) -> Output {
        let argv = self.agent_start_argv(extra);
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        self.ah(&argv, env)
    }

    /// The arguments of [`Self::agent_start`].
    fn agent_start_argv(&self, extra: &[&str]) -> Vec<String> {
        let agent_cmd = format!(
            "{} --scenario {}",
            self.mock_agent.display(),
            self.scenario.display()
        );
        self.agent_start_argv_with(&agent_cmd, extra)
    }

    /// The arguments of [`Self::agent_start`] with `agent_cmd` as the ACP
    /// agent command.
    fn agent_start_argv_with(&self, agent_cmd: &str, extra: &[&str]) -> Vec<String> {
        let mut argv: Vec<String> = [
            "agent",
            "start",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            agent_cmd,
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--prompt",
            PROMPT,
        ]
        .iter()
        .map(|arg| arg.to_string())
        .collect();
        argv.extend(extra.iter().map(|arg| arg.to_string()));
        argv
    }

    /// `ah agent record --session-id <session_id> --headless
    /// --task-manager-socket <this fixture's daemon socket> -- ah <argv>`: the
    /// shape a task manager starts every agent with, reporting to the local
    /// daemon (which the recorder starts when it is not up).
    fn recorded(&self, session_id: &str, argv: &[&str]) -> Output {
        self.ah_owned(&self.recorded_argv(session_id, argv), &[])
    }

    /// The arguments of [`Self::recorded`].
    fn recorded_argv(&self, session_id: &str, argv: &[&str]) -> Vec<String> {
        let socket = self.root.path().join("sockets").join("task-manager.sock");
        let mut wrapped: Vec<String> = vec![
            "agent".to_string(),
            "record".to_string(),
            "--session-id".to_string(),
            session_id.to_string(),
            "--headless".to_string(),
            "--task-manager-socket".to_string(),
            socket.to_str().expect("UTF-8 socket path").to_string(),
            "--".to_string(),
            resolve_ah_bin().to_str().expect("UTF-8 ah path").to_string(),
        ];
        wrapped.extend(argv.iter().map(|arg| arg.to_string()));
        wrapped
    }

    /// [`Self::recorded`], started and not waited for: the recorder leads its
    /// own process group, and its output goes to files under the fixture (so
    /// a full pipe cannot stall it). Finish it with [`Self::wait_recorded`].
    fn spawn_recorded(&self, session_id: &str, argv: &[&str]) -> RunningRecorder {
        self.spawn_recorded_with_env(session_id, argv, &[])
    }

    /// [`Self::spawn_recorded`] with `extra_env` for the recorder and the
    /// launch it records.
    fn spawn_recorded_with_env(
        &self,
        session_id: &str,
        argv: &[&str],
        extra_env: &[(&str, &str)],
    ) -> RunningRecorder {
        use std::os::unix::process::CommandExt as _;
        use std::process::Stdio;

        let wrapped = self.recorded_argv(session_id, argv);
        let wrapped: Vec<&str> = wrapped.iter().map(String::as_str).collect();
        let stdout_path = self.root.path().join(format!("recorder-{session_id}.stdout"));
        let stderr_path = self.root.path().join(format!("recorder-{session_id}.stderr"));
        let mut invocation = self.ah_command(&wrapped, extra_env);
        invocation
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout_path).expect("create the recorder's stdout"))
            .stderr(std::fs::File::create(&stderr_path).expect("create the recorder's stderr"));
        let child = invocation.spawn().expect("spawn the recorder");
        self.record(&format!(
            "$ ah {} (pid {}, not waited for)",
            wrapped.join(" "),
            child.id()
        ));
        RunningRecorder {
            child,
            stdout_path,
            stderr_path,
        }
    }

    /// Wait for a recorder [`Self::spawn_recorded`] started, killing its
    /// process group if it outstays the budget, and return what it printed.
    fn wait_recorded(&self, mut recorder: RunningRecorder) -> Output {
        self.wait_recorded_mut(&mut recorder)
    }

    /// [`Self::wait_recorded`] on a recorder the caller keeps.
    fn wait_recorded_mut(&self, recorder: &mut RunningRecorder) -> Output {
        let deadline = Instant::now() + INVOCATION_BUDGET;
        let status = loop {
            match recorder.child.try_wait().expect("wait on the recorder") {
                Some(status) => break status,
                None if Instant::now() >= deadline => {
                    // SAFETY: a plain signal to the group this child leads.
                    unsafe { libc::killpg(recorder.child.id() as libc::pid_t, libc::SIGKILL) };
                    break recorder.child.wait().expect("reap the killed recorder");
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        Output {
            status,
            stdout: std::fs::read(&recorder.stdout_path).unwrap_or_default(),
            stderr: std::fs::read(&recorder.stderr_path).unwrap_or_default(),
        }
    }

    /// An ACP agent command that runs mock-agent on a turn that waits on a
    /// tool command (one that sleeps for ten minutes), as the child of a shell
    /// that notes each `SIGTERM` / `SIGHUP` it receives, forwards it to
    /// mock-agent and exits. The shell is the agent process `ah tui
    /// acp-client` starts; it writes its own pid and mock-agent's once both
    /// run, and the tool command writes `tool.pid` once the turn has reached
    /// it.
    ///
    /// The turn is in progress for at most [`MOCK_AGENT_TERMINAL_WAIT`] after
    /// mock-agent asks for the tool's terminal: mock-agent waits that long for
    /// its pending terminal commands and then ends the turn anyway
    /// (`crates/mock-agent/src/executor.rs`, "Timed out waiting for pending
    /// terminal tasks"; `--terminal-wait-ms` sets it to the tool's own ten
    /// minutes). A test that interrupts the turn signals inside that window
    /// and checks that it did ([`SignalNotingAgent::assert_mid_turn`]).
    fn signal_noting_agent(&self) -> SignalNotingAgent {
        let dir = self.root.path().join("signal-noting-agent");
        std::fs::create_dir_all(&dir).expect("create the probe directory");
        // The turn runs one real tool: a `runCmd` whose command notes its pid
        // and then sleeps for ten minutes. mock-agent asks its ACP client
        // (`ah tui acp-client`) to run it in a terminal and waits for it before
        // ending the turn — for at most `MOCK_AGENT_TERMINAL_WAIT` from its
        // request, after which it ends the turn with the command still
        // running. (A delayed `assistant` step does not hold a turn open at
        // all: mock-agent's ACP path sends its scenario's messages without
        // their `relativeTime`.)
        let scenario = dir.join("blocks-on-a-tool.yaml");
        let tool_command = format!(
            "echo $$ > {dir}/tool.pid.tmp && mv {dir}/tool.pid.tmp {dir}/tool.pid && exec sleep 600",
            dir = shell_quote(&dir.to_string_lossy())
        );
        std::fs::write(
            &scenario,
            format!(
                "name: blocks_on_a_tool\n\
                 timeline:\n\
                 \x20 - userInputs:\n\
                 \x20     - relativeTime: 0\n\
                 \x20       input: '{PROMPT}'\n\
                 \x20 - agentToolUse:\n\
                 \x20     toolName: runCmd\n\
                 \x20     toolCallId: blocking-tool\n\
                 \x20     args:\n\
                 \x20       cmd: {}\n",
                serde_json::to_string(&tool_command).expect("a YAML-compatible JSON string")
            ),
        )
        .expect("write the scenario");
        let script = dir.join("agent.sh");
        let quoted_dir = shell_quote(&dir.to_string_lossy());
        // mock-agent's stdin is the ACP pipe: an asynchronous command's stdin
        // is /dev/null unless redirected, so the pipe is kept on fd 3 for it.
        std::fs::write(
            &script,
            [
                "#!/bin/sh".to_string(),
                format!("dir={quoted_dir}"),
                "note() { echo \"$1\" >> \"$dir/signals\"; kill -TERM \"$child\" 2>/dev/null; \
                 wait \"$child\"; exit \"$2\"; }"
                    .to_string(),
                "trap 'note TERM 143' TERM".to_string(),
                "trap 'note HUP 129' HUP".to_string(),
                "exec 3<&0".to_string(),
                format!(
                    "{} --scenario {} --disable-follower --terminal-wait-ms {} \"$@\" <&3 3<&- &",
                    shell_quote(&self.mock_agent.to_string_lossy()),
                    shell_quote(&scenario.to_string_lossy()),
                    MOCK_AGENT_TERMINAL_WAIT.as_millis()
                ),
                "child=$!".to_string(),
                "echo \"$child\" > \"$dir/mock.pid.tmp\" && mv \"$dir/mock.pid.tmp\" \"$dir/mock.pid\""
                    .to_string(),
                "echo \"$$\" > \"$dir/agent.pid.tmp\" && mv \"$dir/agent.pid.tmp\" \"$dir/agent.pid\""
                    .to_string(),
                "wait \"$child\"".to_string(),
                String::new(),
            ]
            .join("\n"),
        )
        .expect("write the agent script");
        let mut permissions = std::fs::metadata(&script).expect("stat").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&script, permissions).expect("chmod");
        SignalNotingAgent {
            command: script.to_string_lossy().into_owned(),
            dir,
        }
    }

    /// A stand-in `claude` that counts the stop signals it receives
    /// (`signal-counting-agent`, built with these tests), as the
    /// `AH_CLAUDE_BINARY` script [`CountingAgent::env`] names: after the
    /// first signal it keeps counting for a moment, then acts on `on_signal`
    /// (`exit:<code>` or `die`).
    fn signal_counting_claude(&self, on_signal: &str) -> CountingAgent {
        self.signal_counting_claude_with(on_signal, &[])
    }

    /// [`Self::signal_counting_claude`] with more `signal-counting-agent`
    /// options (`--version-sleep-ms N`: a slow `--version` probe).
    fn signal_counting_claude_with(&self, on_signal: &str, options: &[&str]) -> CountingAgent {
        let dir = self.root.path().join("signal-counting-agent");
        std::fs::create_dir_all(&dir).expect("create the counting agent's directory");
        let script = dir.join("claude");
        let options: String =
            options.iter().map(|option| format!(" {}", shell_quote(option))).collect();
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nexec {} --dir {} --on-signal {}{options} \"$@\"\n",
                shell_quote(env!("CARGO_BIN_EXE_signal-counting-agent")),
                shell_quote(&dir.to_string_lossy()),
                shell_quote(on_signal)
            ),
        )
        .expect("write the counting agent's script");
        let mut permissions = std::fs::metadata(&script).expect("stat").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&script, permissions).expect("chmod");
        CountingAgent { script, dir }
    }

    /// The `(status, ended_at)` of `session_id`'s row as it is now; panics if
    /// it has none.
    fn row_ended(&self, session_id: &str) -> (String, Option<String>) {
        let read = self
            .session_row(session_id)
            .map(|row| (row.status, row.ended_at))
            .unwrap_or_else(|| panic!("session {session_id} has a row"));
        self.record(&format!("row {session_id} (status, ended_at): {read:?}"));
        read
    }

    /// The `(priority, status)` of `session_id`'s **row**, read from the
    /// daemon database once its status is terminal: no daemon restart, so a
    /// row is terminal only because something settled it. Panics if the row is
    /// missing or still not terminal after the budget.
    fn terminal_row(&self, session_id: &str) -> (String, String) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let read = self
                .row_status(session_id)
                .unwrap_or_else(|| panic!("session {session_id} has a row"));
            if TERMINAL_STATUSES.contains(&read.1.as_str()) {
                return read;
            }
            assert!(
                Instant::now() < deadline,
                "the row of session {session_id} is still {} with nothing left to settle it",
                read.1
            );
            // Waiting on the settlement the exited launch's daemon makes.
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// The `(priority, status)` of `session_id`'s **row** in the daemon
    /// database as it is now, or `None` when it has none.
    fn row_status(&self, session_id: &str) -> Option<(String, String)> {
        let read = self
            .session_row(session_id)
            .map(|row| (row.priority.as_str().to_string(), row.status));
        self.record(&format!("row {session_id}: {read:?}"));
        read
    }

    /// `session_id`'s row in the daemon database as it is now.
    fn session_row(&self, session_id: &str) -> Option<ah_local_db::SessionRecord> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime for the database read");
        let path = self.ah_home.join("daemon.sqlite");
        runtime.block_on(async {
            let database =
                ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
                    .await
                    .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
            let tenant =
                match ah_local_db::SessionStore::tenant_id_for_session(database.pool(), session_id)
                    .await
                    .expect("read the session's tenant")
                {
                    Some(id) => ah_local_db::TenantContext::new(
                        ah_local_db::TenantId::new(&id).expect("a tenant id"),
                    ),
                    None => ah_local_db::TenantContext::default(),
                };
            ah_local_db::SessionStore::new(database.pool(), &tenant)
                .get(session_id)
                .await
                .expect("read the session row")
        })
    }

    /// The pids of the daemons that started in this fixture, in order, from
    /// the "daemon PID file written" line each writes to its log once it
    /// serves.
    fn daemon_starts(&self) -> Vec<u32> {
        self.daemon_log_lines("daemon PID file written")
            .iter()
            .filter_map(|line| {
                let pid = line.split("pid=").nth(1)?;
                pid.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
            })
            .collect()
    }

    /// Every line containing `needle` in the daemon logs under the fixture
    /// (each daemon's `--log-file`, `daemon.log` under the fixture's `HOME`).
    fn daemon_log_lines(&self, needle: &str) -> Vec<String> {
        let mut logs = Vec::new();
        let mut pending = vec![self.root.path().to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => pending.push(path),
                    Ok(kind)
                        if kind.is_file()
                            && name.starts_with("daemon")
                            && name.contains(".log") =>
                    {
                        logs.push(path);
                    }
                    _ => {}
                }
            }
        }
        logs.sort();
        logs.iter()
            .flat_map(|log| {
                std::fs::read_to_string(log)
                    .unwrap_or_default()
                    .lines()
                    .map(without_ansi_escapes)
                    .filter(|line| line.contains(needle))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// The pid this fixture's daemon PID file names, when that process runs.
    fn daemon_pid(&self) -> Option<u32> {
        let pid = std::fs::read_to_string(self.ah_home.join("server.pid"))
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|pid_file| pid_file["pid"].as_u64())
            .and_then(|pid| u32::try_from(pid).ok())?;
        still_running(&[pid], Duration::ZERO).first().copied()
    }

    /// Set `[inbox] default-priority` in the user configuration layer
    /// (`$AH_HOME/config.toml`).
    fn configure_default_priority(&self, level: &str) {
        std::fs::write(
            self.ah_home.join("config.toml"),
            format!("[inbox]\ndefault-priority = \"{level}\"\n"),
        )
        .expect("write the user configuration");
    }

    /// A session id no other launch in this fixture uses.
    fn fresh_session_id(&self) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_nanos();
        format!(
            "{:08x}-0000-4000-8000-{:012x}",
            std::process::id(),
            nanos & 0xffff_ffff_ffff
        )
    }

    /// The session's level as the local daemon's REST API reports it.
    fn priority_over_rest(&self, session_id: &str) -> String {
        let shown = self.ah(&["--json", "session", "show", session_id], &[]);
        assert!(
            shown.status.success(),
            "`ah session show` resolves {session_id}:\n{}",
            self.describe(&shown)
        );
        let session: serde_json::Value = serde_json::from_slice(&shown.stdout)
            .unwrap_or_else(|error| panic!("`ah --json session show` is JSON ({error})"));
        session["priority"]
            .as_str()
            .unwrap_or_else(|| panic!("a session carries a priority: {session}"))
            .to_string()
    }

    /// `ah session priority <id> <level>`, which must succeed.
    fn change_priority(&self, session_id: &str, level: &str) {
        let changed = self.ah(&["session", "priority", session_id, level], &[]);
        assert!(
            changed.status.success(),
            "`ah session priority {session_id} {level}` is accepted:\n{}",
            self.describe(&changed)
        );
    }

    /// Every session the local daemon lists, as `(id, priority)`.
    fn listed_sessions(&self) -> Vec<(String, String)> {
        self.listed_session_states()
            .into_iter()
            .map(|listed| (listed.id, listed.priority))
            .collect()
    }

    /// Every session the local daemon lists, with its level and status.
    fn listed_session_states(&self) -> Vec<ListedSession> {
        let listed = self.ah(&["--json", "session", "list"], &[]);
        assert!(
            listed.status.success(),
            "`ah session list` answers:\n{}",
            self.describe(&listed)
        );
        let listed: serde_json::Value = serde_json::from_slice(&listed.stdout)
            .unwrap_or_else(|error| panic!("`ah --json session list` is JSON ({error})"));
        listed
            .get("items")
            .or_else(|| listed.get("sessions"))
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|session| {
                let field = |name: &str| session[name].as_str().unwrap_or_default().to_string();
                ListedSession {
                    id: field("id"),
                    priority: field("priority"),
                    status: field("status"),
                }
            })
            .collect()
    }

    /// The session `session_id` as listed, once its status is terminal;
    /// panics if it is not listed or does not end within the budget.
    fn settled_session(&self, session_id: &str) -> ListedSession {
        let deadline = Instant::now() + INVOCATION_BUDGET;
        loop {
            let listed = self.listed_session_states();
            let found = listed.iter().find(|listed| listed.id == session_id).cloned();
            match found {
                Some(found) if TERMINAL_STATUSES.contains(&found.status.as_str()) => return found,
                _ if Instant::now() >= deadline => panic!(
                    "session {session_id} did not reach a terminal status; listed: {listed:?}"
                ),
                // Waiting on the agent the launch left running, not on time.
                _ => std::thread::sleep(Duration::from_millis(250)),
            }
        }
    }

    /// The list holds exactly `session_id`, at `level`, and its **row** is
    /// `completed`: the launch that registered the row settled it before it
    /// exited (`AdoptedSessionRow::settle` / `settle_launch_session` in
    /// `ah-cli`).
    ///
    /// The row, not the list's projection of the recording: while a row still
    /// reads `running` the list reports the recording's own final status, so
    /// the daemon is restarted first — its startup sweep stops every row it
    /// finds `running`, which then lists as `stopped`. Read as soon as the
    /// launch has returned, not polled for.
    fn assert_only_settled_session(&self, session_id: &str, level: &str) {
        self.stop_daemon();
        assert_eq!(
            self.listed_session_states(),
            vec![ListedSession {
                id: session_id.to_string(),
                priority: level.to_string(),
                status: "completed".to_string(),
            }],
            "the launch's session is listed, at its level, and its row is settled"
        );
    }

    /// Every daemon coordinate under the fixture's home is its own daemon's,
    /// in `$AH_HOME`: no PID file, spawn lock, control socket or daemon
    /// database anywhere else.
    ///
    /// Regression: each task window's ACP client (`ah tui acp-client`, under
    /// `ah agent record … -- ah acp client …`) runs after `ah agent start`
    /// removed `AH_HOME` and `AH_DAEMON_*` from its environment, and resolved
    /// its daemon from `HOME` instead: the platform default (on macOS a
    /// dev-mode namespace under `Library/Application Support/agent-harbor`),
    /// where it took the spawn lock and started a second daemon for its
    /// session events. With the window's `HOME` the developer's real one, that
    /// daemon ran in the developer's state with the developer's configuration
    /// and, when the session's supervised tree missed it, outlived the run
    /// (`scripts/check-test-daemons.sh` reported it with an empty `AH_HOME`).
    /// The launch now hands the client the direct route to its own daemon's
    /// socket (`specs/ACP.md` § "Which daemon a recorded launch reports to").
    fn assert_only_its_own_daemon_state(&self) {
        let foreign: Vec<PathBuf> = walk_files(self.root.path())
            .into_iter()
            .filter(|path| !path.starts_with(&self.ah_home))
            .filter(|path| {
                path.file_name().is_some_and(|name| {
                    let name = name.to_string_lossy();
                    name.starts_with("server.pid")
                        || name.starts_with("daemon.sqlite")
                        || name == "daemon.sock"
                        || name == "control.sock"
                })
            })
            .collect();
        self.record(&format!("daemon state outside AH_HOME: {foreign:?}"));
        assert!(
            foreign.is_empty(),
            "every daemon this fixture's launches reach is its own, in {}; found another's \
             state: {foreign:#?}",
            self.ah_home.display()
        );
        assert!(
            self.ah_home.join("server.pid").is_file(),
            "vacuity: the fixture's own daemon published its PID file in {}",
            self.ah_home.display()
        );
    }

    /// Stop this fixture's local daemon, if one is running, and wait for it to
    /// exit. (`ah` has no `daemon stop`; the PID file names the process.)
    fn stop_daemon(&self) {
        if let Some(pid) = private_daemon::stop_private_daemon(&self.ah_home) {
            self.record(&format!("stopped daemon pid {pid}"));
        }
    }

    /// Make the fixture repository a place `ah task create` launches
    /// mock-agent from: mock-agent named as the project's ACP agent in
    /// `.agents/config.toml` `default-agents` (`ah task create` accepts only
    /// the real agents in `--agent`), on a branch other than `main` (it
    /// refuses to run on the main branch).
    fn prepare_task_repo(&self) {
        std::fs::create_dir_all(self.repo.join(".agents")).expect("create .agents");
        std::fs::write(
            self.repo.join(".agents/config.toml"),
            format!(
                "[[default-agents]]\nmodel = \"default\"\ncount = 1\n\n\
                 [default-agents.agent]\nsoftware = \"Acp\"\nversion = \"latest\"\n\n\
                 [default-agents.acp_stdio_launch_command]\nbinary = {:?}\n\
                 args = [\"--scenario\", {:?}]\n",
                self.mock_agent.display().to_string(),
                self.scenario.display().to_string()
            ),
        )
        .expect("write the repository configuration");
        git(&self.repo, &["add", "."]);
        git(&self.repo, &["commit", "-qm", "task agents"]);
        self.prepare_task_branch();
    }

    /// Leave `main`, which `ah task create` refuses to run on.
    fn prepare_task_branch(&self) {
        git(&self.repo, &["checkout", "-q", "-b", "priority-work"]);
    }

    /// Everything the task windows in this fixture's tmux server printed,
    /// window by window (they stay open, dead, after their agent exits).
    fn task_window_output(&self) -> String {
        let listed = Command::new("tmux")
            .args([
                "-L",
                &self.tmux_socket,
                "list-windows",
                "-a",
                "-F",
                "#{window_id} #{window_name}",
            ])
            .reliable_output()
            .expect("list the task windows");
        let mut printed = String::new();
        for line in String::from_utf8_lossy(&listed.stdout).lines() {
            let Some((window, name)) = line.split_once(' ') else {
                continue;
            };
            if !name.starts_with("ah-task-") {
                continue;
            }
            let captured = Command::new("tmux")
                .args([
                    "-L",
                    &self.tmux_socket,
                    "capture-pane",
                    "-p",
                    "-S",
                    "-",
                    "-t",
                    window,
                ])
                .reliable_output()
                .expect("capture a task window");
            printed.push_str(&String::from_utf8_lossy(&captured.stdout));
        }
        self.record(&format!("task windows:\n{printed}"));
        printed
    }

    /// `ah task create` on the local task manager — no remote server — with
    /// the project's default agent (see [`Self::prepare_task_repo`]): the task
    /// window it opens in this fixture's tmux server runs
    /// `ah agent record … --task-manager-socket <its socket> -- ah acp client …`.
    fn task_create(&self, extra: &[&str], env: &[(&str, &str)]) -> Output {
        let mut argv = vec![
            "task",
            "create",
            "--working-copy",
            "in-place",
            "--non-interactive",
            // The fixture has no remote to push the task branch to.
            "--push-to-remote",
            "false",
            "--prompt",
            PROMPT,
        ];
        argv.extend_from_slice(extra);
        // Under the test harness a local task window gets the task manager's
        // own `HOME` (`GenericLocalTaskManager::build_pane_env_vars`); outside
        // it, the user's *real* home, resolved past `HOME`
        // (`resolve_real_user_home`). Before that rule the window's recorder,
        // its ACP client and everything they start ran with the developer's
        // home: logs, dev-namespace state and, through a daemon the ACP client
        // started, the developer's own configuration and sync servers. The
        // test hook still names the fixture's home as the real one, so the
        // window's other real-home lookups (and a launch that loses the
        // harness markers) stay in the fixture, for `ah task create` only: the
        // other launches here take `HOME` as given and do not need it.
        let home = self.home.to_string_lossy().into_owned();
        let mut env = env.to_vec();
        env.push((ah_core::user_home::AH_TEST_HOME_ENV, home.as_str()));
        self.ah(&argv, &env)
    }

    /// [`Self::task_create`], which must succeed, and the one session it
    /// added to the list once that session has ended.
    fn local_task(&self, extra: &[&str], env: &[(&str, &str)]) -> ListedSession {
        let before: Vec<String> =
            self.listed_session_states().into_iter().map(|listed| listed.id).collect();
        let launched = self.task_create(extra, env);
        assert!(
            launched.status.success(),
            "the local task launches:\n{}",
            self.describe(&launched)
        );
        assert!(
            !combined(&launched).contains("warning: session priority"),
            "a task stores its level on the session it creates and warns about nothing:\n{}",
            self.describe(&launched)
        );
        // Polled, not read once: the new session has been seen missing from
        // the list right after `ah task create` returned, until the task
        // window's launch registered it (`issues/2026-11-21-a-test-daemons-database-reads-fail-with-sqlite-short-read-and-its-session-list-can-panic.org`,
        // mode 4). What is asserted is that one task adds one session.
        let deadline = Instant::now() + INVOCATION_BUDGET;
        let added: Vec<String> = loop {
            let added: Vec<String> = self
                .listed_session_states()
                .into_iter()
                .map(|listed| listed.id)
                .filter(|id| !before.contains(id))
                .collect();
            if !added.is_empty() || Instant::now() >= deadline {
                break added;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        assert_eq!(
            added.len(),
            1,
            "one task with one agent is one new session: {added:?}"
        );
        self.settled_session(&added[0])
    }

    /// Whether this fixture's tmux server has any window a task opened.
    fn any_task_window(&self) -> bool {
        Command::new("tmux")
            .args([
                "-L",
                &self.tmux_socket,
                "list-windows",
                "-a",
                "-F",
                "#{window_name}",
            ])
            .reliable_output()
            .map(|listed| {
                String::from_utf8_lossy(&listed.stdout)
                    .lines()
                    .any(|name| name.starts_with("ah-task-"))
            })
            .unwrap_or(false)
    }

    /// The launch ran the agent, and warned that `high` from `--priority` is
    /// not stored for the reason `why` begins with.
    fn assert_ran_and_warned(&self, launched: &Output, why: &str) {
        self.assert_ran_and_warned_with(launched, UNSTORED, why);
    }

    /// The launch ran the agent, and printed the warning that begins with
    /// `unstored` for the reason `why` begins with.
    fn assert_ran_and_warned_with(&self, launched: &Output, unstored: &str, why: &str) {
        assert!(
            launched.status.success(),
            "the launch runs the agent:\n{}",
            self.describe(launched)
        );
        let printed = combined(launched);
        assert!(
            printed.contains(AGENT_ANSWER),
            "mock-agent answered, so the launch really ran:\n{}",
            self.describe(launched)
        );
        let warning = String::from_utf8_lossy(&launched.stderr)
            .lines()
            .find(|line| line.starts_with(unstored))
            .map(str::to_string)
            .unwrap_or_else(|| {
                panic!(
                    "the launch says on stderr that the level is not stored:\n{}",
                    self.describe(launched)
                )
            });
        assert!(
            warning.starts_with(&format!("{unstored} {why}")),
            "the warning names why the level is not stored ({why}): {warning}"
        );
    }

    /// The launch ran the agent and printed no priority warning.
    fn assert_ran_without_warning(&self, launched: &Output) {
        assert!(
            launched.status.success() && combined(launched).contains(AGENT_ANSWER),
            "the control launch runs the agent:\n{}",
            self.describe(launched)
        );
        assert!(
            !combined(launched).contains("warning: session priority"),
            "the launch prints no priority warning (no level set anywhere, or a record \
             that stores it):\n{}",
            self.describe(launched)
        );
    }

    /// The launch failed with `refusal` in its output, and mock-agent never
    /// answered.
    fn assert_refused_before_launch(&self, launched: &Output, refusal: &str) {
        let printed = combined(launched);
        assert!(
            !launched.status.success(),
            "an unknown level refuses the launch:\n{}",
            self.describe(launched)
        );
        assert!(
            printed.contains(refusal) && printed.contains("critical"),
            "the refusal names the bad value ({refusal}):\n{}",
            self.describe(launched)
        );
        assert!(
            !printed.contains(AGENT_ANSWER) && printed_session_id(&printed).is_none(),
            "nothing was launched and no session id was handed out:\n{}",
            self.describe(launched)
        );
    }

    /// Whether any detached run wrote a run directory under this fixture.
    fn any_detached_run(&self) -> bool {
        std::fs::read_dir(self.root.path().join("detached-runs"))
            .map(|entries| entries.flatten().next().is_some())
            .unwrap_or(false)
    }

    fn remember_child(&self, pid: u32) {
        self.children.borrow_mut().push(pid);
    }

    fn describe(&self, output: &Output) -> String {
        format!(
            "status {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }

    fn record(&self, text: &str) {
        use std::io::Write as _;
        let _ = writeln!(self.log.borrow_mut(), "{text}");
    }
}

impl Fixture {
    /// Copy the logs the processes of a failed test wrote under the fixture
    /// (the recorder's, the launch's and the daemon's, in `$HOME/Library/Logs`
    /// on macOS and `$HOME/.local/share/agent-harbor` on Linux, both under
    /// the fixture's temporary `HOME`) next to the test log, before the
    /// temporary directory is removed: a timing failure is read from their
    /// timestamps. Only `*.log` files, so what is kept stays small; `None`
    /// when there were none or nothing could be copied.
    fn keep_process_logs(&self) -> Option<PathBuf> {
        let kept = self.log_path.with_extension("processes");
        let mut copied = 0;
        for file in walk_files(self.root.path()) {
            if file.extension().is_none_or(|extension| extension != "log") {
                continue;
            }
            let Ok(relative) = file.strip_prefix(self.root.path()) else {
                continue;
            };
            let target = kept.join(relative);
            let copied_one =
                target.parent().is_some_and(|parent| std::fs::create_dir_all(parent).is_ok())
                    && std::fs::copy(&file, &target).is_ok();
            copied += usize::from(copied_one);
        }
        (copied > 0).then_some(kept)
    }
}

impl Drop for Fixture {
    /// Reap any detached child and stop the daemon the launches started, so a
    /// failing test leaves no process behind; on failure, point at the log.
    fn drop(&mut self) {
        for pid in self.children.borrow().iter() {
            reap(*pid);
        }
        self.stop_daemon();
        let _ = Command::new("tmux")
            .args(["-L", &self.tmux_socket, "kill-server"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if std::thread::panicking() {
            use std::io::Write as _;
            let size = std::fs::metadata(&self.log_path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.log_path.display()
            );
            if let Some(kept) = self.keep_process_logs() {
                let _ = writeln!(std::io::stderr(), "process logs: {}", kept.display());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The id a detached launch printed as `session <id>`.
fn printed_session_id(printed: &str) -> Option<String> {
    printed
        .lines()
        .find_map(|line| line.strip_prefix("session "))
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}

/// The pid a detached launch reported, if it reported one.
fn detached_pid(printed: &str) -> Option<u32> {
    printed
        .lines()
        .find_map(|line| line.strip_prefix("detached: pid "))
        .and_then(|rest| rest.split(',').next())
        .and_then(|pid| pid.trim().parse().ok())
}

/// Stop a detached child, if it is still running.
fn reap(pid: u32) {
    // SAFETY: a signal to one pid; a dead pid is a no-op the caller ignores.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        // SAFETY: signal 0 only probes.
        if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A suffix no other fixture in this run uses.
fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    format!("{:x}", nanos & 0xffff_ffff_ffff)
}

/// `line` without its ANSI escape sequences (the daemon colours its log's
/// field names).
fn without_ansi_escapes(line: &str) -> String {
    let mut plain = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // `ESC [ … <final byte>`: skip up to the final byte.
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn indent(text: &str) -> String {
    text.lines().map(|line| format!("    {line}")).collect::<Vec<_>>().join("\n")
}

/// Run `invocation`, killing its whole process group if it outstays the budget.
fn run_within_budget(mut invocation: Command) -> Output {
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;

    invocation.process_group(0);
    let mut child = invocation
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah");
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        let _ = out_tx.send(buffer);
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        let _ = err_tx.send(buffer);
    });

    let deadline = Instant::now() + INVOCATION_BUDGET;
    let status = loop {
        match child.try_wait().expect("wait on ah") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                // SAFETY: a plain signal to the group this child leads.
                unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
                break child.wait().expect("reap the killed ah");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    Output {
        status,
        stdout: out_rx.recv().unwrap_or_default(),
        stderr: err_rx.recv().unwrap_or_default(),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@test.invalid")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@test.invalid")
        .reliable_output()
        .unwrap_or_else(|error| panic!("git {args:?} in {}: {error}", dir.display()));
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

// ---------------------------------------------------------------------------
// The agent-reported cache source (Inbox-Prioritization M3)
// ---------------------------------------------------------------------------

/// The cache warmth scenario: one turn answered with a 5-minute prompt-cache
/// write, so Claude Code reports a warm cache with an `expires_at`.
// Gated with its only consumer, the `#[cfg(target_os = "linux")]` test
// `e2e_claude_code_status_line_feeds_cache_warmth` below. Ungated it is dead
// on every other platform, and `-D warnings` turns that into
// `error: could not compile launcher-commands-e2e`, which fails the workspace
// clippy hook and so blocks every commit and push from a macOS worktree,
// whatever it touched.
#[cfg(target_os = "linux")]
const CACHE_WRITE_SCENARIO: &str =
    "tests/e2e-tests/acp-client-runs-scenario/scenarios/cache_warmth/claude_cache_turn.yaml";

/// The prompt that scenario expects.
#[cfg(target_os = "linux")]
const CACHE_WRITE_PROMPT: &str = "CACHE-WARMTH-TURN-1";

/// How long the interactive session may take to report its cache.
#[cfg(target_os = "linux")]
const CACHE_REPORT_BUDGET: Duration = Duration::from_secs(180);

/// Inbox-Prioritization M3: an interactive `ah claude` (the status line runs
/// only in Claude Code's interactive TUI, never under `--print`) runs real
/// Claude Code, recorded, against the LLM API Proxy test server, in a
/// terminal that `script(1)` provides. After the turn, Claude Code's status
/// line reports its prompt cache to Agent Harbor's status-line command, the
/// recorder records it as the session's `agent_cache_report`, and the local
/// daemon's estimate is the report's: source `agent`, the `expires_at`
/// Claude Code emitted as the deadline, exact, its 5-minute lifetime. It
/// outranks the source this session would otherwise have, the activity
/// fallback (the agent reaches the proxy by its base URL, so no traffic is
/// captured; the report outranking captured traffic is
/// `test_warmth_store_takes_the_agent_report_over_captured_traffic`).
///
/// The only stand-in is the LLM (the scenario server); `script(1)` is a real
/// terminal, which an interactive launch needs.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
#[test]
#[cfg(target_os = "linux")]
fn e2e_claude_code_status_line_feeds_cache_warmth() {
    use std::os::unix::process::CommandExt as _;

    let fixture = Fixture::new("e2e_claude_code_status_line_feeds_cache_warmth");
    let scenario = launcher_commands_e2e::resolve_scenario_file(CACHE_WRITE_SCENARIO);
    let proxy = LlmProxy::start_with(&fixture, &scenario, "claude");
    let mut pinned = proxy.claude_pinning_env();
    // The agent reaches the scenario server by its base URL; no capture.
    pinned.push(("AH_REQUEST_CAPTURE", "off".to_string()));
    let env: Vec<(&str, &str)> = pinned.iter().map(|(k, v)| (*k, v.as_str())).collect();

    // `ah claude` with its prompt, interactive and recorded (the default), in
    // a terminal: `script -qefc <command> /dev/null`.
    let launch = format!(
        "{} claude --no-sandbox --working-copy in-place {}",
        shell_quote(&resolve_ah_bin().to_string_lossy()),
        shell_quote(CACHE_WRITE_PROMPT)
    );
    let template = fixture.ah_command(&[], &env);
    let mut terminal = Command::new("script");
    terminal.args(["-qefc", &launch, "/dev/null"]);
    if let Some(dir) = template.get_current_dir() {
        terminal.current_dir(dir);
    }
    for (key, value) in template.get_envs() {
        match value {
            Some(value) => terminal.env(key, value),
            None => terminal.env_remove(key),
        };
    }
    let transcript = fixture.root.path().join("terminal.log");
    terminal
        .process_group(0)
        .stdin(std::process::Stdio::piped())
        .stdout(std::fs::File::create(&transcript).expect("create the terminal log"))
        .stderr(std::process::Stdio::null());
    let mut child = terminal.spawn().expect("spawn script(1) (util-linux)");
    fixture.remember_child(child.id());
    // Kept open: the terminal stays interactive while the session runs.
    let _stdin = child.stdin.take();

    // Read through the daemon from the moment the session is listed, as the
    // dashboard and the inbox do, until its estimate is the agent's report:
    // the report reaches an estimate the daemon already holds
    // (`issues/2026-11-07-a-local-daemon-session-read-before-its-recorder-reports-keeps-no-cache-warmth.org`).
    let deadline = Instant::now() + CACHE_REPORT_BUDGET;
    let (session_id, warmth) = loop {
        let reported = fixture.listed_session_states().into_iter().find_map(|listed| {
            let shown = fixture.ah(&["--json", "session", "show", &listed.id], &[]);
            let session: serde_json::Value = serde_json::from_slice(&shown.stdout).ok()?;
            let warmth = session["cacheWarmth"].clone();
            (warmth["source"] == "agent").then_some((listed.id, warmth))
        });
        if let Some(found) = reported {
            break found;
        }
        assert!(
            child.try_wait().expect("poll the terminal").is_none(),
            "the interactive launch ended before the cache was reported; terminal {}, {}",
            transcript.display(),
            proxy.log_hint()
        );
        assert!(
            Instant::now() < deadline,
            "no session's cacheWarmth came from the agent within {CACHE_REPORT_BUDGET:?}; \
             terminal {}, {}",
            transcript.display(),
            proxy.log_hint()
        );
        std::thread::sleep(Duration::from_secs(2));
    };
    fixture.record(&format!("session {session_id}: cacheWarmth {warmth}"));
    assert_eq!(warmth["state"], "warm", "{warmth}");

    // End the interactive session (the whole terminal's process group), so
    // the recording is complete, then read what the recorder recorded.
    // SAFETY: a signal to this test's own process group.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGTERM);
    }
    let stopped_by = Instant::now() + Duration::from_secs(30);
    while child.try_wait().expect("poll the terminal").is_none() && Instant::now() < stopped_by {
        std::thread::sleep(Duration::from_millis(100));
    }
    let (reports, recordings) = warm_cache_reports(&fixture.ah_home);
    fixture.record(&format!("recordings {recordings:?}: reports {reports:?}"));
    let report = reports
        .iter()
        .filter(|report| report.warm)
        .max_by_key(|report| report.timestamp)
        .unwrap_or_else(|| {
            panic!(
                "the recording holds Claude Code's warm cache report: {reports:?} in {recordings:?}"
            )
        });
    let expires_at = report.expires_at.expect("the report carries expires_at");
    assert_eq!(
        report.ttl_secs,
        Some(300),
        "Claude Code's API-key lifetime: {report:?}"
    );

    let published: ah_rest_api_contract::SessionCacheWarmth =
        serde_json::from_value(warmth.clone()).expect("cacheWarmth is the contract's shape");
    assert_eq!(
        published.deadline.map(|deadline| deadline.timestamp()),
        i64::try_from(expires_at).ok(),
        "the deadline is the expires_at Claude Code emitted: {warmth}"
    );
    assert_eq!(warmth["confidence"], "exact", "{warmth}");
    assert_eq!(warmth["ttlSecs"], 300, "{warmth}");
}

/// The cache reports the recordings under `ah_home` hold (a recording still
/// being written is read up to its last whole frame, or not at all), and the
/// recordings.
#[cfg(target_os = "linux")]
fn warm_cache_reports(
    ah_home: &Path,
) -> (
    Vec<ah_rest_api_contract::SessionAgentCacheReportEvent>,
    Vec<PathBuf>,
) {
    let recordings: Vec<PathBuf> = walk_files(&ah_home.join("recordings"))
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "ahr"))
        .collect();
    let reports = recordings
        .iter()
        .flat_map(|path| {
            ah_recorder::llm_traffic::session_events_from_ahr(path).unwrap_or_default()
        })
        .filter_map(|event| match event {
            ah_rest_api_contract::SessionEvent::AgentCacheReport(report) => Some(report),
            _ => None,
        })
        .collect();
    (reports, recordings)
}

/// Every file under `root`, recursively. Symbolic links are listed, never
/// followed, so a link back up the tree cannot make this loop.
fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}
