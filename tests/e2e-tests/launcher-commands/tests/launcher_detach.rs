// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **One detach helper, shared by every launching command**, driven through the
//! real `ah` binary.
//!
//! `specs/Auto-Daemonization.md` § "Implementation gap" item 3 asks for "**one**
//! resolution helper plus its flags, *shared by every launching command so their
//! behaviour cannot drift apart*", and item 4 for "**Coordinate output**, one
//! line per follow-up command". The section names twelve commands —
//! `ah claude`, `ah codex`, `ah goose`, `ah grok`, `ah opencode`, `ah agy`, plus
//! `ah task`, `ah implement`, `ah spec`, `ah plan`, `ah research` and
//! `ah review`. Before M4 one of them had the behaviour and eleven did not.
//!
//! ## Why this is here and not only in a unit test
//!
//! `crates/ah-cli/src/common_agent_flags.rs` pins the resolver: given the
//! layers, it answers correctly, and `auto` is a parameter each command
//! supplies. What it cannot see is whether a *command* reaches that resolver —
//! whether its flags are wired, whether the decision is taken before the work
//! starts, and whether a layer it does not consult (a repository-scope
//! `agents.detach`) actually reaches it through the process's own configuration
//! merge. Those are properties of twelve dispatch paths, and the drift item 3
//! warns about is precisely a command that answers the chain its own way. So
//! every one of the twelve is driven here, over the whole chain, and the
//! expected answer comes from the chain rather than from one command's
//! behaviour.
//!
//! ## This arm also closes a recorded testing limitation
//!
//! The milestone file recorded that `tests/e2e-tests/launcher-commands/` covered
//! only the six per-agent launchers while `ah task`, `implement`, `spec`, `plan`
//! and `research` lived in `tests/e2e-tests/loop-modes/`, so the eleven-command
//! parity claim rested on the shared resolver's unit test. This file extends
//! `launcher-commands` to the workflow commands — the first of the two options
//! that limitation named — because what is under test is the *CLI surface and
//! the dispatch*, which is this suite's subject, and not a loop's behaviour,
//! which is `loop-modes`'.
//!
//! ## No agent, no LLM, no daemon
//!
//! Every invocation here is made to finish in milliseconds, before the command
//! does any of its work, and the discriminator is read from the filesystem
//! rather than from a run:
//!
//! * Eleven of the twelve are pointed at a **dead REST base URL**
//!   (`AH_API_BASE_URL=http://127.0.0.1:1`). `specs/Remote-Mode.md` §"Direct API
//!   Base URL" makes that a thin client against that address, which bypasses
//!   local auto-daemonization entirely — so no daemon is spawned, nothing is
//!   left running, and the foreground path fails on its first request. It is
//!   *not* part of the chain under test: this implementation resolves the three
//!   layers item 3 names and nothing else (see the limitation recorded in the
//!   milestone file about the spec's "`--api-base-url` is always detached"
//!   rule).
//! * `ah review` instead gets the fixture
//!   `crates/ah-cli/tests/review_detached_launch.rs` uses: a plain file where
//!   its private `recording-daemon` directory has to go, so the run fails during
//!   setup. Its decision is deliberately taken *after* its cheap refusals, so
//!   its arguments have to be valid up to that point and a dead base URL would
//!   not do.
//! * The discriminator is the **detached run's log**, which
//!   `launch_detached_run` creates for the child's output before it spawns
//!   anything. Present means the invocation detached; absent means it held the
//!   foreground. It is the same file whether the child then lived or died
//!   inside the liveness grace, so the observation does not depend on a race.
//!
//! @tag ah-cli
//! @tag cli
//! @tag e2e
//! @spec specs/Auto-Daemonization.md
//! @spec specs/Configuration.md

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use launcher_commands_e2e::{apply_env, private_daemon, private_daemon_env, resolve_ah_bin};

/// A REST base URL nothing listens on.
///
/// Port 1 is privileged and unbound, so a connection fails immediately rather
/// than hanging. See the module docs for why this is used and what it is not.
const DEAD_API_BASE_URL: &str = "http://127.0.0.1:1";

/// The file `launch_detached_run` creates for a detached child's output.
const DETACHED_LOG_NAME: &str = "detached-run.log";

/// How long a single invocation may take before the case gives up on it.
///
/// Generous: every invocation here is engineered to fail in milliseconds, so
/// reaching this means the command did work it was not supposed to start.
const INVOCATION_BUDGET: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// The twelve commands
// ---------------------------------------------------------------------------

/// One launching command, as `specs/Auto-Daemonization.md` names it.
struct Launching {
    /// The subcommand, exactly as the spec's list spells it.
    name: &'static str,
    /// The arguments after `ah`, with `{out}` standing for a per-invocation
    /// directory the case substitutes.
    argv: &'static [&'static str],
    /// What `auto` resolves to for this command inside an agent shell, as
    /// `crate::common_agent_flags::LAUNCHING_COMMANDS` declares it.
    ///
    /// `false` for the six per-agent launchers, and the reason is the one that
    /// makes `auto` a parameter rather than a constant: Agent Harbor launches
    /// agents **by invoking those commands** — the daemon's executor runs
    /// `ah <agent>` for every session it starts, every reviewer of a review
    /// among them — in the daemon's environment, which carries `IN_AGENT_SHELL`
    /// whenever the daemon was started from an agent's shell. So an
    /// `ah claude` that detached on that signal would detach those agents out
    /// from under the executor that owns their lifetime.
    auto_detaches_in_an_agent_shell: bool,
}

/// The twelve, in the order the spec lists them.
const LAUNCHING: &[Launching] = &[
    Launching {
        name: "claude",
        argv: &[
            "claude",
            "--no-record",
            "--no-sandbox",
            "--non-interactive",
            "--prompt-file",
            "/nonexistent/prompt.md",
        ],
        auto_detaches_in_an_agent_shell: false,
    },
    Launching {
        name: "codex",
        argv: &[
            "codex",
            "--no-record",
            "--no-sandbox",
            "--non-interactive",
            "--prompt-file",
            "/nonexistent/prompt.md",
        ],
        auto_detaches_in_an_agent_shell: false,
    },
    Launching {
        name: "goose",
        argv: &[
            "goose",
            "--no-record",
            "--no-sandbox",
            "--non-interactive",
            "--prompt-file",
            "/nonexistent/prompt.md",
        ],
        auto_detaches_in_an_agent_shell: false,
    },
    Launching {
        name: "grok",
        argv: &[
            "grok",
            "--no-record",
            "--no-sandbox",
            "--non-interactive",
            "--prompt-file",
            "/nonexistent/prompt.md",
        ],
        auto_detaches_in_an_agent_shell: false,
    },
    Launching {
        name: "opencode",
        argv: &[
            "opencode",
            "--no-record",
            "--no-sandbox",
            "--non-interactive",
            "--prompt-file",
            "/nonexistent/prompt.md",
        ],
        auto_detaches_in_an_agent_shell: false,
    },
    Launching {
        name: "agy",
        argv: &[
            "agy",
            "--no-record",
            "--no-sandbox",
            "--non-interactive",
            "--prompt-file",
            "/nonexistent/prompt.md",
        ],
        auto_detaches_in_an_agent_shell: false,
    },
    Launching {
        name: "task",
        argv: &[
            "task",
            "create",
            "--non-interactive",
            "--prompt-file",
            "/nonexistent/prompt.md",
            "detach-chain",
        ],
        auto_detaches_in_an_agent_shell: true,
    },
    Launching {
        name: "implement",
        argv: &["implement", "-f", "/nonexistent/plan.milestones.org"],
        auto_detaches_in_an_agent_shell: true,
    },
    Launching {
        name: "spec",
        argv: &["spec", "new", "--project-name", "detach-chain"],
        auto_detaches_in_an_agent_shell: true,
    },
    Launching {
        name: "plan",
        argv: &["plan", "new", "--from-spec", "/nonexistent/Spec.md"],
        auto_detaches_in_an_agent_shell: true,
    },
    Launching {
        name: "research",
        argv: &["research", "new", "a detach-chain question"],
        auto_detaches_in_an_agent_shell: true,
    },
    Launching {
        name: "review",
        argv: &[
            "review",
            "changes",
            "--reviewers",
            "security",
            "--output-dir",
            "{out}",
        ],
        auto_detaches_in_an_agent_shell: true,
    },
];

// ---------------------------------------------------------------------------
// One row of the precedence chain
// ---------------------------------------------------------------------------

/// What the layers say for one invocation, and what the chain therefore
/// resolves to.
struct Row {
    /// What this row is about, for a failure message.
    what: &'static str,
    /// Flags appended to the command.
    flags: &'static [&'static str],
    /// `AH_DETACH_AGENTS`, or none.
    environment: Option<&'static str>,
    /// `agents.detach` in the repository-scope configuration, or none.
    config: Option<&'static str>,
    /// Whether `IN_AGENT_SHELL` is set.
    in_agent_shell: bool,
    /// The expected decision — `None` means "whatever this command's `auto`
    /// says", which is the one cell that legitimately differs per command.
    expected: Option<bool>,
}

/// `specs/Auto-Daemonization.md` § "Choosing foreground or detached" and
/// `specs/Configuration.md`'s precedence chain, one row at a time.
const CHAIN: &[Row] = &[
    Row {
        what: "the built-in default, with nothing asking for detachment",
        flags: &[],
        environment: None,
        config: None,
        in_agent_shell: false,
        expected: Some(false),
    },
    Row {
        what: "`--detach` beats every layer below it",
        flags: &["--detach"],
        environment: Some("never"),
        config: Some("never"),
        in_agent_shell: false,
        expected: Some(true),
    },
    Row {
        what: "`--no-detach` beats every layer below it",
        flags: &["--no-detach"],
        environment: Some("always"),
        config: Some("always"),
        in_agent_shell: true,
        expected: Some(false),
    },
    Row {
        what: "a truthy `AH_DETACH_AGENTS` detaches outside an agent shell",
        flags: &[],
        environment: Some("1"),
        config: None,
        in_agent_shell: false,
        expected: Some(true),
    },
    Row {
        what: "a falsy `AH_DETACH_AGENTS` forces the foreground inside one",
        flags: &[],
        environment: Some("never"),
        config: None,
        in_agent_shell: true,
        expected: Some(false),
    },
    Row {
        what: "`agents.detach = \"always\"` in a repository-scope config is enough",
        flags: &[],
        environment: None,
        config: Some("always"),
        in_agent_shell: false,
        expected: Some(true),
    },
    Row {
        what: "the environment beats the configuration",
        flags: &[],
        environment: Some("never"),
        config: Some("always"),
        in_agent_shell: true,
        expected: Some(false),
    },
    Row {
        what: "an unusable value leaves the decision to the next layer",
        flags: &[],
        environment: Some("maybe"),
        config: Some("always"),
        in_agent_shell: false,
        expected: Some(true),
    },
    Row {
        what: "`auto` inside an agent shell, which is the one cell each command supplies",
        flags: &[],
        environment: None,
        config: None,
        in_agent_shell: true,
        expected: None,
    },
];

// ---------------------------------------------------------------------------
// Cases
// ---------------------------------------------------------------------------

/// Each command in the Auto-Daemonization list resolves the precedence chain
/// identically, asserted against the chain rather than against one command's
/// behaviour.
///
/// Nine rows, twelve commands. Eight of the rows have one right answer for
/// every command; the ninth is `auto` inside an agent shell, which is the one
/// cell a command legitimately supplies — and the expected value for it comes
/// from the declared policy table, so a command that changed its mind without
/// editing that table fails here.
///
/// Fails if a command keeps its own copy of the chain: a private spelling of
/// the flags, a layer it does not consult, a precedence of its own, or a
/// decision taken too late to matter.
/// @tag ah-cli
/// @tag cli
/// @tag e2e
/// @spec specs/Auto-Daemonization.md
/// @spec specs/Configuration.md
#[test]
fn test_every_launching_command_resolves_detach_through_one_helper() {
    let fixture = Fixture::new();
    let mut failures = Vec::new();
    for command in LAUNCHING {
        for row in CHAIN {
            let expected = row.expected.unwrap_or(command.auto_detaches_in_an_agent_shell);
            let observed = fixture.observe(command, row);
            if observed.detached != expected {
                failures.push(format!(
                    "`ah {}`: {} — expected {}, observed {}\n  exit: {:?}\n  output:\n{}",
                    command.name,
                    row.what,
                    if expected { "detach" } else { "foreground" },
                    if observed.detached {
                        "detach"
                    } else {
                        "foreground"
                    },
                    observed.output.status.code(),
                    indent(&observed.combined()),
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} (command, chain row) pairs disagreed with the one shared resolver:\n\n{}",
        failures.len(),
        LAUNCHING.len() * CHAIN.len(),
        failures.join("\n\n")
    );
}

/// Each printed follow-up command runs successfully against the launched
/// session, with the printed id taken verbatim.
///
/// ## What "verbatim" means here, precisely
///
/// The coordinate block is parsed out of the launch's own stdout and each line
/// after the label is executed as an argument vector, unedited. Two things are
/// added and nothing is changed: `--api-base-url`, which
/// `specs/Remote-Mode.md` §"Direct API Base URL" makes the supported way to
/// point the same client at a different server (without it the commands would
/// auto-spawn a local daemon, which is not what is under test), and nothing
/// else. In particular the **session id is not rewritten**, which is the claim:
/// a launch that printed a run id needing translation before `ah session`
/// accepted it would fail here.
///
/// The server is a stub that records the request line and answers the contract's
/// shape. What that pins is the half a local daemon cannot: that the id reaches
/// the server as a session id, in the path, exactly as printed.
///
/// `ah session report <id>` is asserted too, and it needs no server at all —
/// the stored report is a flat file keyed by the id, written by the launcher
/// before it printed anything, which is what makes the coordinate answer from
/// the run's first moment rather than for the first time an hour later.
/// @tag ah-cli
/// @tag cli
/// @tag e2e
/// @spec specs/Auto-Daemonization.md
#[test]
fn test_a_detached_launch_prints_coordinates_that_work_verbatim() {
    let fixture = Fixture::new();
    let stub = StubServer::start();

    // A real detached launch of `ah claude`, which has to survive the
    // launcher's liveness grace for there to be coordinates at all: a child
    // that dies inside it is reported as a failed launch instead, and
    // correctly so. Made deterministic the way
    // `crates/ah-cli/tests/review_detached_launch.rs` makes it — a `git` on the
    // child's `PATH` that sleeps before exec'ing the real one — rather than by
    // hoping the machine is slow.
    let observed = fixture.detached_launcher_run();
    let stdout = String::from_utf8_lossy(&observed.output.stdout).to_string();
    assert!(
        observed.detached,
        "the launch had to detach for there to be coordinates:\n{}",
        indent(&observed.combined())
    );

    // The shape: the session id, then one runnable command per follow-up.
    let coordinates: Vec<(&str, &str)> = stdout
        .lines()
        .filter_map(|line| line.split_once(char::is_whitespace))
        .map(|(label, rest)| (label, rest.trim()))
        .filter(|(label, _)| matches!(*label, "session" | "logs" | "prompt" | "stop"))
        .collect();
    let labels: Vec<&str> = coordinates.iter().map(|(label, _)| *label).collect();
    assert_eq!(
        labels,
        vec!["session", "logs", "prompt", "stop"],
        "`specs/Auto-Daemonization.md` § \"What changes for the caller\" prints the session id \
         and then one line per follow-up command:\n{}",
        indent(&observed.combined())
    );
    let session_id = coordinates[0].1.to_string();
    assert!(
        !session_id.is_empty(),
        "the first line is the id every other line takes:\n{}",
        indent(&observed.combined())
    );

    // The report, which needs no server: the launcher wrote it before it
    // printed, so the id answers from the run's first moment.
    let report = fixture.ah(&["session", "report", &session_id], &[]);
    assert!(
        report.status.success(),
        "`ah session report {session_id}` must answer immediately: {}{}",
        String::from_utf8_lossy(&report.stdout),
        String::from_utf8_lossy(&report.stderr)
    );

    // And each printed follow-up, verbatim.
    for (label, printed) in &coordinates[1..] {
        let mut argv: Vec<&str> = printed.split_whitespace().collect();
        assert_eq!(
            argv.first().copied(),
            Some("ah"),
            "{label} has to be a runnable command: {printed}"
        );
        argv.remove(0);
        // `--message "<your next instruction>"` arrives as three words from the
        // split above; rejoin the quoted argument so the command receives the
        // one argument the line spells.
        let argv = rejoin_quoted(&argv);
        assert!(
            argv.contains(&session_id),
            "{label} must take the printed id verbatim, with no translation: {printed}"
        );
        let output = fixture.ah_against(&argv, stub.base_url());
        assert!(
            output.status.success(),
            "the printed `{label}` command has to run: `ah {}` exited {:?}\n{}{}",
            argv.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // The ids the stub saw, in the request paths, unedited.
    let requests = stub.requests();
    for label in ["logs", "prompt", "stop"] {
        assert!(
            requests
                .iter()
                .any(|request| request.contains(&format!("/api/v1/sessions/{session_id}/{label}"))),
            "the printed `{label}` command has to reach the server as a session id in the path, \
             exactly as printed; the stub saw {requests:?}"
        );
    }
}

/// A detached launch that was asked for `--json` answers with a payload, not
/// with prose — and the payload's coordinates work verbatim, exactly as the
/// printed block's do.
///
/// ## The regression this closes
///
/// Before this, the detach decision was taken above each command's body and
/// the detached branch printed the human block unconditionally, while every
/// `if json` emission site lived inside the body a detached launcher never
/// runs. So `ah task create --json` inside an agent shell detached and printed
/// four human-labelled lines. A caller piping that into a parser got a parse
/// error — not a payload, and not an explanation — so it could not tell a
/// detached launch from a crash. That is precisely the caller the whole detach
/// mechanism exists to serve: one with no terminal to read.
///
/// ## Why this is here and not only in a unit test
///
/// `crates/ah-cli/src/common_agent_flags.rs` pins the payload's *shape* and
/// that it cannot drift from the block. What it cannot see is whether the flag
/// reaches the decision point at all: `--json` is a global flag parsed at the
/// root, the detached branch is taken above the command's body, and the gap
/// between those two is where the regression lived. That gap is a property of
/// the dispatch, which is this suite's subject.
///
/// `ah claude --detach` is the vehicle for the same reason the case above uses
/// it: it is the one launch here whose child survives the liveness grace, so
/// there are coordinates to assert at all. The branch under test is shared —
/// `run_detachable` is the only place any of the twelve prints coordinates — so
/// driving one command drives the mechanism all twelve reach.
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[test]
fn test_a_detached_launch_asked_for_json_answers_with_a_payload() {
    let fixture = Fixture::new();
    let stub = StubServer::start();

    let observed = fixture.detached_launcher_run_with(&["--json"]);
    let stdout = String::from_utf8_lossy(&observed.output.stdout).to_string();

    // The premise before the conclusion: a launch that held the foreground
    // would print no coordinates in either form, and asserting the absence of
    // prose in that output would pass vacuously.
    assert!(
        observed.detached,
        "the launch had to detach for there to be coordinates:\n{}",
        indent(&observed.combined())
    );

    // No prose. This is the half that fails on the regression: the human block
    // labels its first line `session` in a ten-character column and follows the
    // four lines with a diagnostic one, and a caller that asked for JSON must
    // be handed neither.
    assert!(
        !stdout
            .lines()
            .any(|line| line.starts_with("session   ") || line.starts_with("detached: pid ")),
        "`--json` was passed, so the human coordinate block must not be printed:\n{}",
        indent(&observed.combined())
    );

    // One JSON document, which is what a caller pipes into a parser.
    let payload: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|error| {
        panic!(
            "a `--json` launch's stdout has to parse ({error}):\n{}",
            indent(&observed.combined())
        )
    });
    assert_eq!(
        payload["detached"],
        serde_json::Value::Bool(true),
        "the payload has to say that this launch detached — the one fact a machine caller \
         cannot otherwise recover: {payload}"
    );
    let session_id = payload["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("`session_id` is the id every follow-up takes: {payload}"))
        .to_string();
    assert!(
        !session_id.is_empty(),
        "`session_id` is the id every follow-up takes: {payload}"
    );

    // The stored report, which needs no server: written before the launcher
    // printed anything, so the payload's id answers from the run's first
    // moment.
    let report = fixture.ah(&["session", "report", &session_id], &[]);
    assert!(
        report.status.success(),
        "`ah session report {session_id}` must answer immediately: {}{}",
        String::from_utf8_lossy(&report.stdout),
        String::from_utf8_lossy(&report.stderr)
    );

    // And each follow-up the payload carries, run verbatim.
    let follow_up = payload["follow_up"]
        .as_object()
        .unwrap_or_else(|| panic!("`follow_up` is an object keyed by label: {payload}"));
    let mut labels: Vec<&str> = follow_up.keys().map(String::as_str).collect();
    labels.sort_unstable();
    assert_eq!(
        labels,
        vec!["logs", "prompt", "stop"],
        "the payload carries the same three follow-ups the block prints: {payload}"
    );
    for (label, command) in follow_up {
        let printed = command
            .as_str()
            .unwrap_or_else(|| panic!("`follow_up.{label}` is a command line: {payload}"));
        let mut argv: Vec<&str> = printed.split_whitespace().collect();
        assert_eq!(
            argv.first().copied(),
            Some("ah"),
            "{label} has to be a runnable command: {printed}"
        );
        argv.remove(0);
        // `--message "<your next instruction>"` arrives as three words from the
        // split above; rejoin the quoted argument so the command receives the
        // one argument the payload spells.
        let argv = rejoin_quoted(&argv);
        assert!(
            argv.contains(&session_id),
            "{label} must take the payload's id verbatim, with no translation: {printed}"
        );
        let output = fixture.ah_against(&argv, stub.base_url());
        assert!(
            output.status.success(),
            "the payload's `{label}` command has to run: `ah {}` exited {:?}\n{}{}",
            argv.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // The ids the stub saw, in the request paths, unedited.
    let requests = stub.requests();
    for label in ["logs", "prompt", "stop"] {
        assert!(
            requests
                .iter()
                .any(|request| request.contains(&format!("/api/v1/sessions/{session_id}/{label}"))),
            "the payload's `{label}` command has to reach the server as a session id in the \
             path, exactly as carried; the stub saw {requests:?}"
        );
    }
}

/// The detached child settles the session its launcher registered and printed.
///
/// ## Why this needs its own case
///
/// Two different processes write a detached run's terminal state, and only one
/// of them is covered by the cases above. When the handoff fails, or the child
/// dies inside the liveness grace, the **launcher** settles — that is
/// `crates/ah-cli/tests/review_detached_launch.rs`'s
/// `a_handoff_that_fails_settles_the_children_it_had_already_registered`. When
/// the child lives, nothing the launcher does can settle anything: the launcher
/// has already exited, and the row it registered reads `running` until the
/// **child** finishes and writes the outcome. A run whose child lived and whose
/// row stayed `running` for ever is the defect this campaign keeps finding — a
/// coordinate a caller polls and polls, with nothing to wait for.
///
/// The child here survives the grace (so the launcher prints coordinates and
/// returns) and then fails on its own at `git worktree add`, which makes the
/// settled outcome a *known* `failed` rather than whatever an agent would have
/// produced. What is asserted is the transition, not the verdict.
///
/// The stored report is read rather than the session row, because this suite has
/// no database dependency — and it is the same `publish_terminal_state` that
/// writes both, whose effect on the row is asserted directly by the `ah-cli`
/// case named above.
/// @tag ah-cli
/// @tag cli
/// @tag e2e
/// @tag fanout
/// @spec specs/Auto-Daemonization.md
/// @spec specs/Task-Resource-Management.md
#[test]
fn a_detached_child_settles_the_session_its_launcher_printed() {
    let fixture = Fixture::new();
    let observed = fixture.detached_launcher_run_without_reaping();
    let stdout = String::from_utf8_lossy(&observed.output.stdout).to_string();
    assert!(
        observed.detached,
        "the launch had to detach for a child to settle anything:\n{}",
        indent(&observed.combined())
    );
    let session_id = stdout
        .lines()
        .find_map(|line| line.strip_prefix("session   "))
        .map(str::trim)
        .unwrap_or_else(|| {
            panic!(
                "the launch has to print the session id it registered:\n{}",
                indent(&observed.combined())
            )
        })
        .to_string();
    let pid = detached_pid(&stdout).unwrap_or_else(|| {
        panic!(
            "the launch has to name its child so this case can wait for it:\n{}",
            indent(&observed.combined())
        )
    });

    // The row the launcher registered says `running` until the child writes an
    // outcome, so the transition is what this waits for — polled rather than
    // slept on, because the point is that the child *does* get there.
    let report_path = fixture.ah_home.join("session-reports").join(format!("{session_id}.json"));
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut last = String::new();
    let settled = loop {
        if let Ok(raw) = std::fs::read_to_string(&report_path) {
            last = raw.clone();
            if let Ok(report) = serde_json::from_str::<serde_json::Value>(&raw) {
                if report["state"].as_str() == Some("finished") {
                    break report;
                }
            }
        }
        if Instant::now() >= deadline {
            reap(pid);
            panic!(
                "the detached child never settled the session its launcher printed; last \
                 report was {last:?} and the child's log said:\n{}\n{}",
                indent(&fixture.detached_child_log()),
                indent(&observed.combined())
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    reap(pid);

    assert_eq!(
        settled["subjectId"].as_str(),
        Some(session_id.as_str()),
        "the settled report is the one whose id was printed, with no translation: {settled}"
    );
    assert_eq!(
        settled["unit"].as_str(),
        Some("claude"),
        "and it names the command that launched it: {settled}"
    );
    assert_eq!(
        settled["outcome"].as_str(),
        Some("failed"),
        "the child failed at `git worktree add`, so that is the outcome it has to carry — \
         a settlement that always wrote `succeeded` would be worse than none: {settled}"
    );
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// One invocation's result, and whether it detached.
struct Observed {
    output: Output,
    detached: bool,
}

impl Observed {
    fn combined(&self) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&self.output.stdout),
            String::from_utf8_lossy(&self.output.stderr)
        )
    }
}

/// A repository, an isolated `AH_HOME`, and a fresh probe directory per
/// invocation.
struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
    ah_home: PathBuf,
    database: PathBuf,
    invocations: std::cell::Cell<usize>,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::TempDir::new().expect("tempdir");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&repo).expect("create the repo");
        // Two commits, because `ah review changes` with no target reviews
        // `HEAD~1..HEAD` and a single-commit repository makes that a
        // `fatal: ambiguous argument` before the decision is reached.
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@test.invalid"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("subject.txt"), "before\n").expect("seed");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        std::fs::write(repo.join("subject.txt"), "after\n").expect("change");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "the change under review"]);

        let ah_home = root.path().join("ah-home");
        std::fs::create_dir_all(&ah_home).expect("create AH_HOME");
        let database = ah_home.join("daemon.sqlite");
        Self {
            root,
            repo,
            ah_home,
            database,
            invocations: std::cell::Cell::new(0),
        }
    }

    /// Run one (command, chain row) pair and report whether it detached.
    fn observe(&self, command: &Launching, row: &Row) -> Observed {
        let index = self.invocations.get();
        self.invocations.set(index + 1);
        // Fresh per invocation, so one row cannot see another's log.
        let detached_runs = self.root.path().join(format!("detached-runs-{index}"));
        let out_dir = self.root.path().join(format!("out-{index}"));
        std::fs::create_dir_all(&out_dir).expect("create the per-invocation output dir");
        if command.name == "review" {
            // A plain FILE where the run's private recording-daemon directory
            // has to go: the setup failure `review_detached_launch.rs` is built
            // on, which happens after the decision and before any agent.
            std::fs::write(out_dir.join("recording-daemon"), b"not a directory\n")
                .expect("poison the recording-daemon path");
        }

        // The repository-scope `agents.detach` layer, written and removed per
        // row so a row with no config really has none.
        let repo_config = self.repo.join(".agents").join("config.toml");
        match row.config {
            Some(value) => {
                std::fs::create_dir_all(repo_config.parent().expect("a parent"))
                    .expect("create the repo config dir");
                std::fs::write(&repo_config, format!("[agents]\ndetach = \"{value}\"\n"))
                    .expect("write the repo config");
            }
            None => {
                let _ = std::fs::remove_file(&repo_config);
            }
        }

        let argv: Vec<String> = command
            .argv
            .iter()
            .map(|arg| {
                if *arg == "{out}" {
                    out_dir.to_string_lossy().into_owned()
                } else {
                    (*arg).to_string()
                }
            })
            .chain(row.flags.iter().map(|flag| (*flag).to_string()))
            .collect();

        let mut invocation = Command::new(resolve_ah_bin());
        self.isolate_daemon(&mut invocation);
        invocation
            .current_dir(&self.repo)
            .env("HOME", self.root.path())
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", &self.database)
            .env("AH_DETACHED_RUNS_DIR", &detached_runs)
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("IN_AGENT_SHELL")
            .env_remove("AH_API_BASE_URL")
            .args(&argv);
        if command.name == "review" {
            // See the module docs: review's decision comes after its own cheap
            // refusals, so its arguments have to be valid up to that point and
            // the dead base URL would refuse it earlier.
            invocation.env("AH_CLAUDE_BINARY", "/nonexistent/claude");
        } else {
            invocation.env("AH_API_BASE_URL", DEAD_API_BASE_URL);
        }
        if let Some(value) = row.environment {
            invocation.env("AH_DETACH_AGENTS", value);
        }
        if row.in_agent_shell {
            invocation.env("IN_AGENT_SHELL", "launcher-detach-chain");
        }

        let output = run_within_budget(invocation);

        // The discriminator: the log `launch_detached_run` creates for the
        // child's output, before it spawns anything.
        let detached = if command.name == "review" {
            out_dir.join(DETACHED_LOG_NAME).is_file()
        } else {
            detached_log_under(&detached_runs)
        };

        // A detached child that is still going has to be reaped, or this case
        // leaks a process. Every invocation here is engineered to fail at once,
        // so this is a backstop rather than the normal path.
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        if let Some(pid) = detached_pid(&stdout) {
            reap(pid);
        }

        Observed { output, detached }
    }

    /// One real detached `ah claude` launch whose child survives the liveness
    /// grace and then fails on its own.
    ///
    /// Its own repository, deliberately **empty** (initialised, no commits), so
    /// the child gets past the grace — through configuration, the snapshot
    /// provider probe and workspace preparation — and then fails at
    /// `git worktree add` with "invalid reference: HEAD". Nothing is left
    /// running, no agent runs, and no workspace is created outside this
    /// fixture. The slow `git` shim makes "survived the grace" a property of
    /// the fixture rather than of the machine.
    fn detached_launcher_run(&self) -> Observed {
        self.detached_launcher_run_with(&[])
    }

    /// The same launch with extra flags, reaped the same way.
    ///
    /// `--json` is the one caller of this: under it the launch prints a payload
    /// instead of the diagnostic line, so the child's pid is read from the run
    /// directory's owner marker rather than from stdout — which is why the
    /// reaping here is not simply `detached_pid`.
    fn detached_launcher_run_with(&self, extra: &[&str]) -> Observed {
        let observed = self.detached_launcher_run_without_reaping_with(extra);
        // Reaped BEFORE the follow-up commands run, so the child cannot still
        // be working while they are asserted against — and so nothing is left
        // behind if an assertion fails.
        let stdout = String::from_utf8_lossy(&observed.output.stdout).to_string();
        if let Some(pid) = detached_pid(&stdout)
            .or_else(|| owner_pid_under(&self.root.path().join("detached-runs-coordinates")))
        {
            reap(pid);
        }
        observed
    }

    /// The same launch, left running, for the case that waits for the child to
    /// settle the session itself.
    fn detached_launcher_run_without_reaping(&self) -> Observed {
        self.detached_launcher_run_without_reaping_with(&[])
    }

    fn detached_launcher_run_without_reaping_with(&self, extra: &[&str]) -> Observed {
        let repo = self.root.path().join("coordinate-repo");
        std::fs::create_dir_all(&repo).expect("create the coordinate repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        let detached_runs = self.root.path().join("detached-runs-coordinates");

        let mut invocation = Command::new(resolve_ah_bin());
        self.isolate_daemon(&mut invocation);
        invocation
            .current_dir(&repo)
            .env("HOME", self.root.path())
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", &self.database)
            .env("AH_DETACHED_RUNS_DIR", &detached_runs)
            .env("PATH", self.slow_path())
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("IN_AGENT_SHELL")
            .env_remove("AH_API_BASE_URL")
            .args([
                "claude",
                "--detach",
                "--no-record",
                "--no-sandbox",
                "--non-interactive",
            ])
            .args(extra)
            .arg("a detached coordinate check");
        let output = run_within_budget(invocation);
        let detached = detached_log_under(&detached_runs);
        Observed { output, detached }
    }

    /// Whatever a detached child wrote to its own log, for a failure message.
    fn detached_child_log(&self) -> String {
        let root = self.root.path().join("detached-runs-coordinates");
        let Ok(entries) = std::fs::read_dir(&root) else {
            return String::new();
        };
        entries
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.path().join(DETACHED_LOG_NAME)).ok())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A `PATH` whose `git` sleeps before exec'ing the real one.
    fn slow_path(&self) -> std::ffi::OsString {
        let bin = self.root.path().join("slow-bin");
        let shim = bin.join("git");
        if !shim.is_file() {
            std::fs::create_dir_all(&bin).expect("create the shim dir");
            let real = which_git();
            std::fs::write(
                &shim,
                format!("#!/bin/sh\nsleep 0.4\nexec {} \"$@\"\n", real.display()),
            )
            .expect("write the git shim");
            let mut permissions = std::fs::metadata(&shim).expect("stat the shim").permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
            std::fs::set_permissions(&shim, permissions).expect("make the shim executable");
        }
        let ambient = std::env::var_os("PATH").unwrap_or_default();
        let mut joined = bin.into_os_string();
        joined.push(":");
        joined.push(ambient);
        joined
    }

    /// `ah <argv>` with this fixture's isolation and no REST target.
    fn ah(&self, argv: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let mut invocation = Command::new(resolve_ah_bin());
        self.isolate_daemon(&mut invocation);
        invocation
            .current_dir(&self.repo)
            .env("HOME", self.root.path())
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", &self.database)
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("IN_AGENT_SHELL")
            .env_remove("AH_API_BASE_URL")
            .args(argv);
        for (key, value) in extra_env {
            invocation.env(key, value);
        }
        run_within_budget(invocation)
    }

    /// `ah <argv>` against an explicit REST base URL.
    fn ah_against(&self, argv: &[String], base_url: &str) -> Output {
        let borrowed: Vec<&str> = argv.iter().map(String::as_str).collect();
        self.ah(&borrowed, &[("AH_API_BASE_URL", base_url)])
    }

    /// Give `invocation` this fixture's own local daemon: its pid file, control
    /// socket, socket directory and log inside the fixture, so a launch that
    /// starts the daemon starts one [`Drop`] can find and stop. The settings each
    /// call site makes after this one (`HOME`, the database, the detached-runs
    /// directory) override the defaults it sets.
    fn isolate_daemon(&self, invocation: &mut Command) {
        apply_env(
            invocation,
            &private_daemon_env(self.root.path(), &self.ah_home),
        );
    }
}

impl Drop for Fixture {
    /// Stop the daemon a detached launch started, pass or fail. (`ah` has no
    /// `daemon stop`; the PID file names the process.)
    fn drop(&mut self) {
        private_daemon::stop_private_daemon(&self.ah_home);
    }
}

/// Run `invocation`, killing it if it outstays [`INVOCATION_BUDGET`].
fn run_within_budget(mut invocation: Command) -> Output {
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;

    // Its own process group, so a command that outstays its budget can be
    // stopped together with anything it started.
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
    // Drained on their own threads: a piped child whose buffer nobody empties
    // blocks on its next write, and these commands print well past a pipe's
    // capacity.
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

/// Whether any detached run under `root` wrote its child's log.
fn detached_log_under(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| entry.path().join(DETACHED_LOG_NAME).is_file())
}

/// The pid a detached launch reported, if it reported one.
fn detached_pid(stdout: &str) -> Option<u32> {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("detached: pid "))
        .and_then(|rest| rest.split(',').next())
        .and_then(|pid| pid.trim().parse().ok())
}

/// The file the launcher writes into a detached run directory naming the
/// process that owns the run's resources.
///
/// Known here as a private detail, the same way [`DETACHED_LOG_NAME`] is: under
/// `--json` the launch prints no diagnostic line, so this is the only place the
/// child's pid is recorded and the case has to read it to avoid leaking a
/// process.
const OWNER_MARKER_NAME: &str = "ah-review-run.owner";

/// The pid a detached run under `root` records as its owner, if the marker is
/// still there.
///
/// `None` once the child has finished with its resources and removed the
/// marker, which is the same "nothing to reap" answer a dead pid gives.
fn owner_pid_under(root: &Path) -> Option<u32> {
    std::fs::read_dir(root).ok()?.flatten().find_map(|entry| {
        std::fs::read_to_string(entry.path().join(OWNER_MARKER_NAME))
            .ok()?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    })
}

/// Stop a detached child, if it is still running.
fn reap(pid: u32) {
    // SAFETY: a signal to one pid, and a dead pid is a no-op the caller
    // ignores.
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

/// Rejoin a `"…"`-quoted argument that whitespace splitting broke apart.
fn rejoin_quoted(argv: &[&str]) -> Vec<String> {
    let mut joined: Vec<String> = Vec::new();
    let mut pending: Option<String> = None;
    for word in argv {
        match pending.as_mut() {
            Some(open) => {
                open.push(' ');
                open.push_str(word.trim_end_matches('"'));
                if word.ends_with('"') {
                    joined.push(pending.take().expect("an open argument"));
                }
            }
            None if word.starts_with('"') && !word[1..].ends_with('"') => {
                pending = Some(word.trim_start_matches('"').to_string());
            }
            None => joined.push(word.trim_matches('"').to_string()),
        }
    }
    if let Some(open) = pending {
        joined.push(open);
    }
    joined
}

fn indent(text: &str) -> String {
    text.lines().map(|line| format!("    {line}")).collect::<Vec<_>>().join("\n")
}

/// The real `git`, resolved once so the shim can exec it.
fn which_git() -> PathBuf {
    let output = Command::new("sh")
        .args(["-c", "command -v git"])
        .reliable_output()
        .expect("resolve git");
    assert!(output.status.success(), "git is not on PATH");
    PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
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
// The stub REST server
// ---------------------------------------------------------------------------

/// A one-thread HTTP server that records request lines and answers the
/// contract's shapes.
///
/// A stub rather than the local daemon, because what the coordinates have to
/// prove is that the printed id reaches the server **in the path, verbatim** —
/// which a daemon would also do, at the cost of a real daemon per case, a port,
/// and a ledger. The shapes are the contract's: anything else and the client
/// would refuse to decode the answer, which is what makes "it ran successfully"
/// mean the client was satisfied rather than merely not crashing.
struct StubServer {
    base_url: String,
    requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl StubServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the stub server");
        let port = listener.local_addr().expect("the stub's address").port();
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut raw = Vec::new();
                let mut byte = [0u8; 1];
                // Headers, one byte at a time: the requests here are tiny and
                // this needs no buffering layer to get the framing right.
                while !raw.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => raw.push(byte[0]),
                    }
                }
                let headers = String::from_utf8_lossy(&raw).to_string();
                let Some(request_line) = headers.lines().next().map(str::to_string) else {
                    continue;
                };
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse().ok())?
                    })
                    .unwrap_or(0);
                let mut body = vec![0u8; length];
                if length > 0 {
                    let _ = stream.read_exact(&mut body);
                }
                recorded.lock().expect("the request log").push(request_line.clone());

                let session_id = request_line
                    .split('/')
                    .nth(4)
                    .map(|segment| segment.split('?').next().unwrap_or(segment).to_string())
                    .unwrap_or_default();
                let payload = if request_line.contains("/logs") {
                    // `SessionLogsPage`: the client refuses an answer without
                    // `items`.
                    "{\"items\":[],\"nextCursor\":null}".to_string()
                } else if request_line.contains("/prompt") {
                    // `SessionPromptResponse`.
                    format!("{{\"sessionId\":\"{session_id}\",\"accepted\":true}}")
                } else {
                    "{}".to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                     connection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            requests,
        }
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("the request log").clone()
    }
}
