// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Notification Channel M11 phase 3: the `ah agent` background-process
//! commands, against a command a **real** recorder really took over.
//!
//! The `[AH-ANTI-HALT]` block tells the agent that its command is still
//! running and that four commands will inspect, unblock and end it. Those
//! commands run in an `ah` process of their own, with no access to the
//! recorder's memory, so the only way to know they work is to run them the
//! way the agent would: a real `ah agent record` session, a real
//! command-trace shim, a real `ah-command-relay`, a real takeover, and then
//! the real `ah` binary against the id the block printed.
//!
//! What is proven here:
//!
//! * the id in the block **is** the id the commands take (the manager keys
//!   its registry by a UUID of its own; the block names the monitor's
//!   command id, and `ah agent list-background` shows the latter);
//! * `list-background` finds the process from the session alone
//!   (`AH_SESSION_ID`, which the recorder exports into everything it
//!   launches);
//! * `pty-snapshot` shows the prompt the command is waiting at — what it
//!   printed **before** the takeover, which only the recorder has;
//! * `send-keys … --enter` reaches the command's standard input and it acts
//!   on it;
//! * `kill` terminates the tree, and the command is gone;
//! * an id no session has, and an id belonging to **another** session, are
//!   both refused with a non-zero exit rather than acting on something else;
//! * (ICH1 D0) a command handed to a person and still with the person when a
//!   headless passthrough session ends is recorded as `command_returned`
//!   `killed`, after its `command_handed_to_person`;
//! * (ICH1 D1) `ah agent ask-user` hands a command on a terminal to a person
//!   and returns at once naming the session, the command and the time of the
//!   hand-over (never an inbox item id, which the inbox may assign another
//!   millisecond), `list-background` then says it is with a person, and every
//!   refusal — an id no session has, an id more
//!   than one session holds, a command on pipes, a command that has ended, a
//!   command already with a person — exits non-zero with its own message.
//! * (ICH1 D5) a real `ah agent notifications` subscriber of the session receives
//!   exactly one `command.returned` line when a command with a person exits
//!   (with the exit status its keeper reaped, a signal death named as such,
//!   and its last output quoted as data) and exactly one when a command is
//!   handed back, and none for a command that was never handed over; a
//!   secret typed at a prompt that does not echo reaches no line.
//! * (ICH1 D6) through the real REST server, a person's keys reach a command
//!   with a person (`…/commands/{id}/keys`), `…/kill` ends one, `…/hand-back`
//!   returns one to the agent, and `…/pty` streams the command's terminal; a
//!   command that is the agent's, and an id the session does not have, are
//!   refused with their documented codes; a password typed through the keys
//!   route reaches no transcript, log, event or stream.
//!
//! The REST server of that test is the real `ah-rest-server` router, bound to
//! a loopback port in the test process (`RestHarness`), with its
//! `TestTaskController` as the task controller. The routes under test never
//! ask the task controller: they reach the session's recorder through its
//! background control socket, the one `ah agent send-keys` uses, so the
//! stand-in controller stands in only for session launching, which the test
//! does with the real recorder itself.
//!
//! The recorder, the shim, `ah-command-relay`, the hang diagnosis, the
//! takeover and the `ah` commands are the real ones. Two things stand in for
//! something else; each is listed with what it does and does not prove.
//!
//! **The stand-in agents.** No real agent runs here: an agent needs a model
//! behind it, and what is under test is the recorder's side of a tool call,
//! not the model's choices. The agents are scripts that make one tool call
//! the way a real harness does and write its result for the test to read.
//!
//! * `write_harness` (`common/takeover_session.rs`, Node.js) reproduces the
//!   tool-call contract of each surveyed harness — how it spawns the shell,
//!   which streams it gives it, and when it considers the call complete —
//!   from those harnesses' sources.
//! * `write_terminal_agent` (Python) runs its command on a **terminal of its
//!   own**: a new session whose controlling terminal is a pseudo-terminal
//!   slave, which is how a harness that gives its commands a PTY spawns
//!   them. Python because Node.js cannot open a pseudo-terminal without a
//!   native module, and none of the `write_harness` shapes uses a terminal:
//!   `ask_user` refuses a pipe-backed command, since a person answers a
//!   prompt on a terminal. It deliberately does not claim to be Claude Code
//!   (no `AI_AGENT`), whose Bash tool never gives a command a terminal and
//!   whose commands the relay leaves in place for that reason. It does not
//!   prove that any particular harness gives its commands a terminal.
//!
//! **`stdinFromAgent`.** Claude Code's Bash tool always appends `< /dev/null`
//! to the command it `eval`s, so the command it runs never reads the standard
//! input the tool gave the shell — and neither do the other three surveyed
//! harnesses, which spawn with stdin ignored or `/dev/null`. The Node.js
//! harness is therefore asked for `stdinFromAgent` in the `send-keys` test,
//! which drops that one redirection so the command reads the pipe the keeper
//! gave it. What that makes observable is the **path**: `ah agent send-keys`
//! → the recorder's control socket → the monitor task → the manager → the
//! keeper's descriptor, which is harness-independent. What it does **not**
//! claim is that typing at a real Claude Code command's `eval`-level
//! `/dev/null` would unblock it; for a command spawned that way `send-keys`
//! reaches the taken-over shell, not the program under it, and the useful
//! keys are the ones with a signal behind them (`--ctrl-c`) or a terminal
//! under them (a harness that gives the command a PTY, covered by
//! `ah-agents`'
//! `test_a_takeover_on_a_terminal_starts_the_screen_where_the_agent_s_view_ended`
//! and by the passthrough hand-over test here).
//!
//! What is **not** reached here: a command the recorder merely registered
//! without taking it over. The recorder only ever registers a command by
//! taking it over (`take_over_as`), so no session can hold one; that refusal
//! is covered against the manager itself, through the same `answer_control`
//! the endpoint calls (`ah-background-proc`'s
//! `ask_user_and_hand_back_refusals_are_distinct`). Both ambiguities are
//! reached: every command id is `cmd-<uuid>` and ids are resolved by prefix,
//! so `cmd-` names both commands of a session that took two over (the
//! recorder refuses it), and the commands of two sessions (the CLI refuses
//! it before asking either).
//!
//! Every process — the recorder, the agent, the command and every `ah` the
//! test runs — is a root of the test's `ah_test_process_tree::ProcessTree`,
//! so nothing survives the test however it ends.
//!
//! @tag anti-halting
//! @tag agent-notification-channel
//! @tag integration

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::fs::File;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;
/// The harness shared with `live_anti_halting_record.rs`.
#[path = "common/takeover_session.rs"]
mod takeover_session;

use takeover_session::{
    Fixture, ORG, TestLog, ToolCall, poll_for, prepare_session_database, process_gone,
    require_fresh_helper_binaries, strip_ansi, write_harness, write_takeover_config,
};

/// What one `ah` invocation did.
struct Run {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    fn ok(&self) -> bool {
        self.status == Some(0)
    }
}

impl std::fmt::Display for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.status, self.stdout, self.stderr
        )
    }
}

/// Run `ah agent <args>` as the agent would: inside the session (so
/// `AH_SESSION_ID` resolves the recorder), with the session's `AH_HOME` (so
/// the control socket's directory resolves the same way the recorder's did).
fn ah_agent(fixture: &mut Fixture, session_id: Option<&str>, args: &[&str]) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    // The recorder's home directories, as every `ah` of the session has them.
    scratch_home::isolate_home(&mut command, &fixture.home);
    command
        .arg("agent")
        .args(args)
        .current_dir(&fixture.work)
        .env("AH_HOME", &fixture.ah_home)
        .env("AH_TENANT_ID", ORG)
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .stdin(Stdio::null());
    match session_id {
        Some(session) => command.env("AH_SESSION_ID", session),
        None => command.env_remove("AH_SESSION_ID"),
    };
    let output = fixture.tree.output(&mut command).expect("run ah agent");
    Run {
        status: output.status.code(),
        stdout: strip_ansi(&String::from_utf8_lossy(&output.stdout)),
        stderr: strip_ansi(&String::from_utf8_lossy(&output.stderr)),
    }
}

/// The `COMMAND ID` the `[AH-ANTI-HALT]` block printed.
fn command_id_in(block: &str) -> Option<String> {
    block
        .lines()
        .find_map(|line| line.trim().strip_prefix("COMMAND ID:"))
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}

/// The whole phase-3 surface, against one real taken-over command.
#[tokio::test(flavor = "multi_thread")]
async fn test_ah_agent_background_cli_commands_interact_with_backgrounded_process() {
    require_fresh_helper_binaries();
    let mut fixture = Fixture::new("background_proc_cli");
    let test = "background_proc_cli";
    let mut log = TestLog::new(test);
    let session_id = format!("ses_{test}");
    let _store = prepare_session_database(&fixture.ah_home, &session_id).await;
    let config = write_takeover_config(fixture.dir(), &fixture.evidence);
    let harness = write_harness(fixture.dir());

    let pidfile = fixture.dir().join("command.pid");
    let answers = fixture.dir().join("answers");
    let result = fixture.dir().join("tool-call.json");
    let spec_path = fixture.dir().join("spec.json");
    // The command prints a prompt and then blocks reading the standard input
    // the tool gave it: it makes no progress, so the monitor concludes a
    // stall and the transport detaches it — and it is still there, waiting at
    // its prompt, for the commands below to find.
    //
    // It lives in a script rather than in the command string because the
    // harness interpolates that string into `bash -c -l "eval '<cmd>' …"`,
    // exactly as Claude Code's Bash tool does: a command containing quotes
    // of its own has its quoting flattened by that nesting (`printf 'a b'`
    // becomes `printf a b`), which is the real tool's behaviour and not
    // something this test should work around by hand.
    let script = fixture.dir().join("command.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             echo $$ > {}\n\
             printf 'Proceed? [y/N] '\n\
             read answer\n\
             printf 'answered:%s\\n' \"$answer\" >> {}\n\
             sleep 100000\n",
            pidfile.display(),
            answers.display()
        ),
    )
    .expect("write the command script");
    let command = format!("/bin/sh {}", script.display());
    std::fs::write(
        &spec_path,
        serde_json::json!({
            "shape": "claude",
            "command": command,
            "result": result,
            "unblock": fixture.unblock,
            "outputFile": fixture.dir().join("tasks-output"),
            "cwdFile": fixture.dir().join("cwd"),
            // See `write_harness`: the command reads the pipe the tool gave
            // the shell, which is what makes `send-keys` observable.
            "stdinFromAgent": true,
        })
        .to_string(),
    )
    .expect("write the harness specification");

    let recording = fixture.dir().join("recording.ahr");
    let stderr = fixture.dir().join("recorder.stderr");
    let recorder_log = fixture.dir().join("recorder.log");
    let stdout = fixture.dir().join("recorder.stdout");
    let unblock = fixture.unblock.clone();
    let mut command_line = Command::new(env!("CARGO_BIN_EXE_ah"));
    // Scratch home directories: the harness runs the command in a login shell
    // (`bash -c -l`), and nothing the recorder, the agent or the command
    // resolves from the home may be the developer's.
    scratch_home::isolate_home(&mut command_line, &fixture.home);
    command_line
        .arg("--config")
        .arg(&config)
        .args(["agent", "record", "--headless", "--session-id", &session_id])
        .args(["--agent-software", "claude"])
        .arg("--repo")
        .arg(&fixture.work)
        .arg("--out-file")
        .arg(&recording)
        .arg("--")
        .arg(&harness)
        .arg(&spec_path)
        .current_dir(&fixture.work)
        .env("AH_HOME", &fixture.ah_home)
        .env("AH_TENANT_ID", ORG)
        .env("AH_LOG_FILE", &recorder_log)
        .env("RUST_LOG", "ah_agents=debug,ah_cli=debug,info")
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_RECORDINGS_DIR")
        .env_remove("AH_NOTIFICATION_QUEUE_UNAVAILABLE")
        .env_remove("AH_SANDBOX_TOOLS_DIR")
        .env_remove("AI_AGENT")
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).expect("stdout"))
        .stderr(File::create(&stderr).expect("recorder stderr"));
    // Only the pid is kept: the tree owns the child and reaps it at
    // teardown, and holding the borrow would stop the test from running any
    // other process through the same tree.
    let recorder_pid = fixture.tree.spawn(&mut command_line).expect("spawn ah agent record").id();

    let tail = |path: &Path| {
        let text = strip_ansi(&std::fs::read_to_string(path).unwrap_or_default());
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(60)..].join("\n")
    };
    let diagnostics = |log: &TestLog| {
        format!(
            "{log}\n--- recorder stderr ---\n{}\n--- recorder log ({}) ---\n{}",
            tail(&stderr),
            recorder_log.display(),
            tail(&recorder_log),
        )
    };

    // The tool call completes: the command was taken over.
    assert!(
        poll_for(Duration::from_secs(90), || result.is_file()),
        "the tool call must complete once its command is taken over: {}",
        diagnostics(&log)
    );
    let call: ToolCall =
        serde_json::from_str(&std::fs::read_to_string(&result).expect("read the harness's result"))
            .expect("the harness's result is JSON");
    log.line(format!("tool output:\n{}", call.text));
    assert_eq!(
        call.code,
        // 119, not the 130 this expected when it was written (64f117adc6,
        // 2026-10-20): `200c8c33db` made a detach exit 119 and say it is still
        // running rather than report a failure, and the takeover's synthetic
        // code followed. This assertion was never updated because the test
        // died earlier, in a harness that spawned `/bin/bash`, until that was
        // fixed.
        Some(119),
        "the call reports the synthetic exit code: {}",
        diagnostics(&log)
    );
    let id = command_id_in(&call.text).unwrap_or_else(|| {
        panic!(
            "the block names the command id the commands take: {}",
            diagnostics(&log)
        )
    });
    log.line(format!("the block's COMMAND ID is {id}"));
    let command_pid: u32 = std::fs::read_to_string(&pidfile)
        .unwrap_or_default()
        .trim()
        .parse()
        .unwrap_or_else(|error| panic!("the command recorded its pid ({error})"));

    // `list-background` finds it from the session alone, under the id the
    // block printed. This is the reconciliation the phase-2a review asked
    // for: the manager keys its registry by a UUID of its own, and the id the
    // agent was given has to be the one that works.
    let listed = ah_agent(&mut fixture, Some(&session_id), &["list-background"]);
    log.line(format!("list-background: {listed}"));
    assert!(
        listed.ok(),
        "ah agent list-background must succeed inside the session: {listed}\n{}",
        diagnostics(&log)
    );
    assert!(
        listed.stdout.contains(&id),
        "the id the block printed is the id list-background shows: {listed}\n{}",
        diagnostics(&log)
    );
    // The pid in the listing is the **taken-over root** — the shell the tool
    // spawned, which is what Agent Harbor owns — while `command_pid` is the
    // script running under it. The listing names the command line, which is
    // what identifies it to a reader.
    assert!(
        listed.stdout.contains("command.sh") && listed.stdout.contains("running"),
        "the listing describes the running command: {listed}"
    );

    // `pty-snapshot` shows the prompt it is waiting at — printed before the
    // takeover, so only the recorder's seeded screen has it.
    let snapshot = ah_agent(&mut fixture, Some(&session_id), &["pty-snapshot", &id]);
    log.line(format!("pty-snapshot: {snapshot}"));
    assert!(
        snapshot.ok() && snapshot.stdout.contains("Proceed? [y/N]"),
        "the snapshot shows the prompt the command is waiting at: {snapshot}\n{}",
        diagnostics(&log)
    );

    // A prefix of the id works, as it does for a session id elsewhere.
    let prefix: String = id.chars().take(12).collect();
    let abbreviated = ah_agent(&mut fixture, Some(&session_id), &["pty-snapshot", &prefix]);
    assert!(
        abbreviated.ok() && abbreviated.stdout.contains("Proceed? [y/N]"),
        "a unique prefix of the id resolves it: {abbreviated}"
    );

    // An id nothing has, and an id belonging to another session, are both
    // refused — never acted on against some other process.
    let unknown = ah_agent(
        &mut fixture,
        Some(&session_id),
        &["kill", "cmd-nonexistent"],
    );
    log.line(format!("unknown id: {unknown}"));
    assert!(
        !unknown.ok() && unknown.stderr.contains("cmd-nonexistent"),
        "an id no process has is refused, naming it: {unknown}"
    );
    let foreign = ah_agent(
        &mut fixture,
        Some("ses_not_recording"),
        &["pty-snapshot", &id],
    );
    log.line(format!("foreign session: {foreign}"));
    assert!(
        !foreign.ok() && foreign.stderr.contains("ses_not_recording"),
        "a session no recorder is recording is refused by name: {foreign}"
    );
    assert!(
        !process_gone(command_pid),
        "a refused command touches nothing: the process is still running"
    );

    // `send-keys` reaches the command's standard input, and it acts on it.
    let typed = ah_agent(
        &mut fixture,
        Some(&session_id),
        &["send-keys", &id, "y", "--enter"],
    );
    log.line(format!("send-keys: {typed}"));
    assert!(typed.ok(), "ah agent send-keys must succeed: {typed}");
    assert!(
        poll_for(Duration::from_secs(20), || std::fs::read_to_string(
            &answers
        )
        .is_ok_and(|text| text.contains("answered:y"))),
        "the keys reached the command's standard input and it answered: {}\n{}",
        std::fs::read_to_string(&answers).unwrap_or_default(),
        diagnostics(&log)
    );

    // `kill` ends the tree.
    let killed = ah_agent(&mut fixture, Some(&session_id), &["kill", &id]);
    log.line(format!("kill: {killed}"));
    assert!(killed.ok(), "ah agent kill must succeed: {killed}");
    assert!(
        poll_for(Duration::from_secs(30), || process_gone(command_pid)),
        "ah agent kill terminates the command (pid {command_pid}): {}",
        diagnostics(&log)
    );
    let after = ah_agent(&mut fixture, Some(&session_id), &["list-background"]);
    assert!(
        after.ok() && !after.stdout.contains(&id),
        "a killed process is gone from the listing: {after}"
    );

    // Let the session end.
    std::fs::write(&unblock, b"").expect("unblock the harness");
    assert!(
        poll_for(Duration::from_secs(60), || process_gone(recorder_pid)),
        "the recording ends once the harness exits: {}",
        diagnostics(&log)
    );
}

/// Every `ah agent …` command the agent is **told** to run exists and is
/// accepted by this binary.
///
/// Two places name them, and an agent cannot read `--help` to find out that
/// one of them is wrong: the `[AH-ANTI-HALT]` block, which is the whole
/// message a taken-over command's tool result carries, and the `follow_up`
/// of the notification a taken-over command's reminder publishes. A command
/// named there that the binary refuses sends the agent to a remedy that does
/// not exist, with no way to recover the process it was told it owns.
#[test]
fn the_block_and_the_follow_up_name_commands_this_binary_accepts() {
    let block = ah_background_proc::AntiHaltBlock {
        command: "cargo build --release".to_string(),
        command_id: "cmd-abc123".to_string(),
        pid: 4242,
        classification: "interactive".to_string(),
        confidence: None,
        last_output: vec!["Proceed? [y/N] ".to_string()],
        auto_terminate_in: Duration::from_secs(300),
        alternatives: Vec::new(),
        show_alternatives: false,
        // On a terminal, so the block also names `ah agent ask-user`.
        on_pseudo_terminal: true,
    }
    .render();

    let conclusion = ah_hang_diag::StallConclusion {
        subject: ah_hang_diag::StallSubject::new("cmd-abc123", 4242),
        diagnosis_id: "862c3cdd".to_string(),
        bundle_path: Some(std::path::PathBuf::from("/evidence/862c3cdd.json")),
        category: ah_hang_diag::BlockedCategory::Unknown,
        diagnostic_level: ah_hang_diag::DiagnosticLevel::L1,
        degraded: false,
        stalled_for: Duration::from_secs(61),
        delivery: ah_hang_diag::StallDelivery::InBand,
    };
    let reminder_follow_up =
        ah_notification_routing::agent_session_anti_halting::reminder_follow_up(
            &ah_hang_diag::StallReminder {
                diagnosis: conclusion.clone(),
                background_managed: true,
                reminder: 1,
                next_in: Duration::from_secs(120),
            },
        )
        .expect("a taken-over command's reminder names what to do next");

    // Each advertised command, as the text spells it.
    let advertised: Vec<Vec<String>> = [block.as_str(), &reminder_follow_up]
        .iter()
        .flat_map(|text| text.split(['\n', ';']))
        .filter_map(|line| {
            let line = line.trim();
            line.starts_with("ah agent ").then(|| shell_words::split(line).ok()).flatten()
        })
        .collect();
    assert!(
        advertised.len() >= 4,
        "the block and the follow-ups name the interaction commands: {advertised:?}"
    );

    let mut named: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for argv in &advertised {
        // `ah agent <verb> …` — the verb and the flags are what must exist.
        // The whole line is parsed, with `--help` appended so nothing runs:
        // the id and any text argument are values, and a flag that takes one
        // (`ask-user --reason "<why a person is needed>"`) needs its value
        // beside it to parse.
        let verb = argv.get(2).cloned().unwrap_or_default();
        named.insert(verb.clone());
        let mut help = Command::new(env!("CARGO_BIN_EXE_ah"));
        help.args(&argv[1..]).arg("--help").stdin(Stdio::null());
        let output = help.reliable_output().expect("run ah --help");
        assert!(
            output.status.success(),
            "`{} --help` must be accepted — the block or a follow-up names it: {}",
            argv.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    for verb in [
        "pty-snapshot",
        "send-keys",
        "ask-user",
        "kill",
        "list-background",
    ] {
        assert!(
            named.contains(verb),
            "the block and the follow-ups name `ah agent {verb}`: {named:?}"
        );
    }
}

/// A stand-in agent whose tool calls each run a command on a **terminal**
/// of the agent's own — a new session with the pseudo-terminal's slave as
/// its controlling terminal, the way a harness that gives its commands a
/// PTY spawns them — reads that terminal while the call runs, writes the
/// call's result (exit code and what it saw) as JSON, and once every call
/// has returned idles until the test unblocks it. `command`/`result` make one
/// call; `commands`/`results` make one per command, each after the previous
/// one returned.
///
/// Python rather than the Node.js stand-in of `write_harness`: Node.js has no
/// pseudo-terminal of its own, and every `write_harness` shape runs its
/// command on pipes, which `ask_user` refuses (a person answers a prompt on a
/// terminal). Nothing else about the tool call differs.
fn write_terminal_agent(dir: &Path) -> std::path::PathBuf {
    let python = takeover_session::tool_from_path("python3");
    let bash = takeover_session::tool_from_path("bash");
    let path = dir.join("terminal-agent.py");
    std::fs::write(
        &path,
        format!(
            r#"#!{python}
import fcntl, json, os, subprocess, sys, termios, threading, time
spec = json.load(open(sys.argv[1]))
# One tool call per command, in turn, as an agent makes them: the next starts
# once the previous call has returned (here, once it was taken over).
commands = spec.get('commands') or [spec['command']]
results = spec.get('results') or [spec['result']]
def own_terminal():
    # After `start_new_session`'s setsid: the slave (standard input by now)
    # becomes the command's controlling terminal.
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)
for command, result in zip(commands, results):
    master, slave = os.openpty()
    os.set_inheritable(master, False)
    child = subprocess.Popen(
        ['{bash}', '-c', command],
        stdin=slave, stdout=slave, stderr=slave,
        start_new_session=True, preexec_fn=own_terminal,
        # Not Claude Code: its Bash tool never gives a command a terminal, and
        # the relay leaves such a command in place (`check_claude_code_bash_tool`).
        env={{key: value for key, value in os.environ.items() if key != 'AI_AGENT'}},
    )
    os.close(slave)
    seen = bytearray()
    def read_terminal(master=master, seen=seen):
        while True:
            try:
                data = os.read(master, 4096)
            except OSError:
                break
            if not data:
                break
            seen.extend(data)
    reader = threading.Thread(target=read_terminal, daemon=True)
    reader.start()
    code = child.wait()
    reader.join(2)
    tmp = result + '.tmp'
    with open(tmp, 'w') as out:
        json.dump({{'code': code, 'signal': None, 'text': seen.decode('utf-8', 'replace')}}, out)
    os.rename(tmp, result)
while not os.path.exists(spec['unblock']):
    time.sleep(0.05)
sys.exit(0)
"#,
            python = python.display(),
            bash = bash.display()
        ),
    )
    .expect("write the terminal stand-in agent");
    takeover_session::make_executable(&path);
    path
}

/// The time of a hand-over as `ah agent ask-user` and `list-background`
/// print it (RFC 3339, UTC, milliseconds), in milliseconds since the Unix
/// epoch.
fn printed_ms(text: &str) -> Option<u64> {
    let at = chrono::DateTime::parse_from_rfc3339(text).ok()?;
    u64::try_from(at.timestamp_millis()).ok()
}

/// One `ah agent record --headless` started for a test, and where its
/// output goes.
struct Recorder {
    pid: u32,
    stderr: std::path::PathBuf,
    log: std::path::PathBuf,
    /// The session's recording (`--out-file`).
    recording: std::path::PathBuf,
}

impl Recorder {
    /// Start the real recorder of `session_id` around `agent <spec>`, with
    /// the fixture's `AH_HOME` and home, so every recorder a test starts
    /// binds its control socket where the test's `ah agent …` looks.
    fn start(
        fixture: &mut Fixture,
        config: &Path,
        session_id: &str,
        agent: &Path,
        spec: &Path,
        passthrough: bool,
    ) -> Self {
        let dir = fixture.dir().join(session_id);
        std::fs::create_dir_all(&dir).expect("create the recorder's directory");
        let stderr = dir.join("recorder.stderr");
        let log = dir.join("recorder.log");
        let recording = dir.join("recording.ahr");
        let mut command_line = Command::new(env!("CARGO_BIN_EXE_ah"));
        scratch_home::isolate_home(&mut command_line, &fixture.home);
        command_line.arg("--config").arg(config).args(["agent", "record", "--headless"]);
        if passthrough {
            command_line.arg("--passthrough");
        }
        command_line
            .args(["--session-id", session_id])
            .args(["--agent-software", "claude"])
            .arg("--repo")
            .arg(&fixture.work)
            .arg("--out-file")
            .arg(&recording)
            .arg("--")
            .arg(agent)
            .arg(spec)
            .current_dir(&fixture.work)
            .env("AH_HOME", &fixture.ah_home)
            .env("AH_TENANT_ID", ORG)
            .env("AH_LOG_FILE", &log)
            .env("RUST_LOG", "ah_agents=debug,ah_cli=debug,info")
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_CMDTRACE_SOCKET")
            .env_remove("AH_RECORDINGS_DIR")
            .env_remove("AH_NOTIFICATION_QUEUE_UNAVAILABLE")
            .env_remove("AH_SANDBOX_TOOLS_DIR")
            .env_remove("AI_AGENT")
            .stdin(Stdio::null())
            .stdout(File::create(dir.join("recorder.stdout")).expect("recorder stdout"))
            .stderr(File::create(&stderr).expect("recorder stderr"));
        let pid = fixture.tree.spawn(&mut command_line).expect("spawn ah agent record").id();
        Self {
            pid,
            stderr,
            log,
            recording,
        }
    }

    /// The tail of the recorder's stderr and log, for a failure message.
    fn diagnostics(&self) -> String {
        let tail = |path: &Path| {
            let text = strip_ansi(&std::fs::read_to_string(path).unwrap_or_default());
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(60)..].join("\n")
        };
        format!(
            "--- recorder {} stderr ---\n{}\n--- recorder log ({}) ---\n{}",
            self.pid,
            tail(&self.stderr),
            self.log.display(),
            tail(&self.log),
        )
    }
}

/// A command that prints `prompt`, records its pid in `pidfile`, waits for
/// one line on its standard input (or terminal) and then exits: blocked at a
/// prompt until something answers it.
fn write_prompt_command(dir: &Path, name: &str, prompt: &str, pidfile: &Path) -> String {
    let script = dir.join(format!("{name}.sh"));
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             echo $$ > {}\n\
             printf '{prompt}'\n\
             read answer\n",
            pidfile.display()
        ),
    )
    .expect("write the command script");
    format!("/bin/sh {}", script.display())
}

/// The time of the hand-over `ah agent ask-user`'s text output names
/// (`… to a person at <time>`), in milliseconds since the Unix epoch.
fn handed_at_in_text(run: &Run) -> Option<u64> {
    let (_, rest) = run.stdout.split_once(" to a person at ")?;
    printed_ms(rest.split_whitespace().next()?.trim_end_matches(['.', ',', ';']))
}

/// The pid a command wrote to `pidfile`.
fn pid_in(pidfile: &Path) -> Option<u32> {
    std::fs::read_to_string(pidfile).ok()?.trim().parse().ok()
}

/// ICH1 D1: `ah agent ask-user`'s exit statuses
/// (`specs/CLI/server.md` → `ah agent ask-user`, EXIT STATUS), against two
/// real recorders that really took a command over each:
///
/// * session P runs its command on a **terminal** (the stand-in of
///   `write_terminal_agent`), so it can be handed to a person;
/// * session Q runs its command on **pipes** (`write_harness`'s Claude Code
///   shape), which a person cannot answer a `/dev/tty` prompt on.
///
/// The good case returns at once naming the hand-over, while the command it
/// handed over is still running; each refusal exits non-zero with a message
/// of its own, and touches nothing.
#[tokio::test(flavor = "multi_thread")]
async fn ask_user_cli_exit_statuses() {
    require_fresh_helper_binaries();
    let mut fixture = Fixture::new("ask_user_cli_exit_statuses");
    let mut log = TestLog::new("ask_user_cli_exit_statuses");
    let on_terminal = "ses_ask_user_pty";
    let on_pipes = "ses_ask_user_pipes";
    let _store_p = prepare_session_database(&fixture.ah_home, on_terminal).await;
    let _store_q = prepare_session_database(&fixture.ah_home, on_pipes).await;
    let config = write_takeover_config(fixture.dir(), &fixture.evidence);

    // P: a password prompt on the agent's terminal, then — in a second tool
    // call — a passphrase prompt, so P holds two taken-over commands.
    let pid_p = fixture.dir().join("p.pid");
    let result_p = fixture.dir().join("p-tool-call.json");
    let result_p2 = fixture.dir().join("p2-tool-call.json");
    let spec_p = fixture.dir().join("p-spec.json");
    let command_p = write_prompt_command(fixture.dir(), "p", "Password: ", &pid_p);
    let command_p2 = write_prompt_command(
        fixture.dir(),
        "p2",
        "Enter passphrase: ",
        &fixture.dir().join("p2.pid"),
    );
    std::fs::write(
        &spec_p,
        serde_json::json!({
            "commands": [command_p, command_p2],
            "results": [result_p, result_p2],
            "unblock": fixture.unblock,
        })
        .to_string(),
    )
    .expect("write P's specification");
    let terminal_agent = write_terminal_agent(fixture.dir());
    let recorder_p = Recorder::start(
        &mut fixture,
        &config,
        on_terminal,
        &terminal_agent,
        &spec_p,
        true,
    );

    // Q: a confirmation prompt on the pipe the tool gave the shell
    // (`stdinFromAgent`, as the first test here, so `send-keys` can answer
    // it and it ends).
    let pid_q = fixture.dir().join("q.pid");
    let result_q = fixture.dir().join("q-tool-call.json");
    let spec_q = fixture.dir().join("q-spec.json");
    let command_q = write_prompt_command(fixture.dir(), "q", "Proceed? [y/N] ", &pid_q);
    std::fs::write(
        &spec_q,
        serde_json::json!({
            "shape": "claude",
            "command": command_q,
            "result": result_q,
            "unblock": fixture.unblock,
            "outputFile": fixture.dir().join("q-tasks-output"),
            "cwdFile": fixture.dir().join("q-cwd"),
            "stdinFromAgent": true,
        })
        .to_string(),
    )
    .expect("write Q's specification");
    let harness = write_harness(fixture.dir());
    let recorder_q = Recorder::start(&mut fixture, &config, on_pipes, &harness, &spec_q, false);

    let diagnostics = |log: &TestLog| {
        format!(
            "{log}\n{}\n{}",
            recorder_p.diagnostics(),
            recorder_q.diagnostics()
        )
    };

    // Every tool call completes: every command was taken over.
    let mut ids = Vec::new();
    for result in [&result_p, &result_q, &result_p2] {
        assert!(
            poll_for(Duration::from_secs(90), || result.is_file()),
            "the tool call must complete once its command is taken over: {}",
            diagnostics(&log)
        );
        let call: ToolCall =
            serde_json::from_str(&std::fs::read_to_string(result).expect("read the result"))
                .expect("the result is JSON");
        log.line(format!(
            "tool output ({}):\n{}",
            result.display(),
            call.text
        ));
        assert_eq!(call.code, Some(119), "taken over: {}", diagnostics(&log));
        ids.push(
            command_id_in(&call.text)
                .unwrap_or_else(|| panic!("the block names the id: {}", diagnostics(&log))),
        );
    }
    let (id_p, id_q, id_p2) = (ids[0].clone(), ids[1].clone(), ids[2].clone());
    let command_pid_p = pid_in(&pid_p).expect("P recorded its pid");
    let command_pid_q = pid_in(&pid_q).expect("Q recorded its pid");
    let mut refusals: Vec<(&str, Run)> = Vec::new();

    // More than one session holds the id: with no session named and none
    // ambient, the start both ids share is found in both, and refused
    // rather than guessed at.
    let shared: String = id_p
        .chars()
        .zip(id_q.chars())
        .take_while(|(p, q)| p == q)
        .map(|(p, _)| p)
        .collect();
    assert!(
        shared.starts_with("cmd-"),
        "both ids are command ids: {id_p} {id_q}"
    );
    let ambiguous = ah_agent(&mut fixture, None, &["ask-user", &shared]);
    log.line(format!("ambiguous: {ambiguous}"));
    assert!(
        !ambiguous.ok()
            && ambiguous
                .stderr
                .contains("sessions have a backgrounded process whose id starts")
            && ambiguous.stderr.contains("--session"),
        "an id two sessions hold is refused, saying how to pick one: {ambiguous}\n{}",
        diagnostics(&log)
    );
    refusals.push(("ambiguous across sessions", ambiguous));

    // More than one command of the named session has an id that starts with
    // it: every id is `cmd-<uuid>`, so `cmd-` names both of P's. The recorder
    // refuses it, and the CLI says so differently from the case above.
    assert!(
        id_p.starts_with("cmd-") && id_p2.starts_with("cmd-") && id_p != id_p2,
        "P holds two commands: {id_p} {id_p2}"
    );
    let in_session = ah_agent(
        &mut fixture,
        None,
        &["ask-user", "cmd-", "--session", on_terminal],
    );
    log.line(format!("ambiguous in one session: {in_session}"));
    assert!(
        !in_session.ok()
            && in_session.stderr.contains("more than one background process of this session")
            && in_session.stderr.contains("give more of the id")
            && in_session
                .stderr
                .contains(&format!("ah agent list-background --session {on_terminal}"))
            && !in_session.stderr.contains("sessions have a backgrounded process"),
        "an id two commands of one session start with is refused by the recorder: \
         {in_session}\n{}",
        diagnostics(&log)
    );
    refusals.push(("ambiguous in one session", in_session));

    // No session has the id.
    let unknown = ah_agent(
        &mut fixture,
        Some(on_terminal),
        &["ask-user", "cmd-nonexistent"],
    );
    log.line(format!("unknown: {unknown}"));
    assert!(
        !unknown.ok()
            && unknown.stderr.contains("cmd-nonexistent")
            && unknown.stderr.contains("ah agent list-background"),
        "an id no command has is refused, naming it and where to look: {unknown}"
    );
    refusals.push(("unknown", unknown));

    // On pipes: no terminal a person could type into.
    let no_terminal = ah_agent(&mut fixture, Some(on_pipes), &["ask-user", &id_q]);
    log.line(format!("no terminal: {no_terminal}"));
    assert!(
        !no_terminal.ok()
            && no_terminal.stderr.contains(&id_q)
            && no_terminal.stderr.contains("no terminal")
            && no_terminal.stderr.contains(&format!("ah agent kill {id_q}")),
        "a command on pipes is refused, saying what to do instead: {no_terminal}\n{}",
        diagnostics(&log)
    );
    refusals.push(("no terminal", no_terminal));

    // The good case: it returns at once with the item, and the command it
    // handed over is still waiting at its prompt — the command blocks until
    // somebody answers it, so a CLI that waited for the person would not
    // have returned at all.
    let started = std::time::Instant::now();
    let handed = ah_agent(
        &mut fixture,
        Some(on_terminal),
        &[
            "ask-user",
            &id_p,
            "--reason",
            "needs the user's password",
            "--json",
        ],
    );
    let took = started.elapsed();
    log.line(format!("ask-user ({took:?}): {handed}"));
    assert!(
        handed.ok(),
        "ask-user hands the command over: {handed}\n{}",
        diagnostics(&log)
    );
    assert!(
        took < Duration::from_secs(10),
        "ask-user returns at once, not when the person is done: it took {took:?}"
    );
    assert!(
        !process_gone(command_pid_p),
        "the command handed over is still running after ask-user returned"
    );
    let answer: serde_json::Value =
        serde_json::from_str(&handed.stdout).expect("ask-user --json prints JSON");
    assert_eq!(answer["session_id"], on_terminal, "{handed}");
    assert_eq!(answer["id"], id_p.as_str(), "{handed}");
    // The hand-over is named by its session, command and millisecond; no
    // inbox item id is quoted, since the inbox may give the item another
    // millisecond than this one.
    let handed_at_ms = answer["handed_over_at_ms"]
        .as_u64()
        .unwrap_or_else(|| panic!("ask-user --json names the time of the hand-over: {handed}"));
    assert!(
        answer.get("item_id").is_none() && !handed.stdout.contains(&format!("{on_terminal}@")),
        "ask-user quotes no inbox item id: {handed}"
    );
    let handed_at_text =
        chrono::DateTime::from_timestamp_millis(i64::try_from(handed_at_ms).unwrap_or_default())
            .map(|at| at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
            .unwrap_or_default();

    // `list-background` says the command is with a person, not when it
    // will be auto-terminated.
    let listed = ah_agent(&mut fixture, Some(on_terminal), &["list-background"]);
    log.line(format!("list-background: {listed}"));
    let line_of = |id: &str| {
        listed
            .stdout
            .lines()
            .find(|line| line.starts_with(id))
            .unwrap_or_default()
            .to_string()
    };
    let (line_p, line_p2) = (line_of(&id_p), line_of(&id_p2));
    assert!(
        listed.ok()
            && line_p.contains(&format!(
                "with a person since {handed_at_text}, no auto-termination"
            ))
            && !line_p.contains("auto-terminated in")
            && !line_p.contains(&format!("{on_terminal}@")),
        "list-background says the command is with a person: {listed}"
    );
    assert!(
        line_p2.contains("auto-terminated in") && !line_p2.contains("with a person"),
        "the session's other command is still the agent's: {listed}"
    );

    // Already with a person.
    let again = ah_agent(&mut fixture, Some(on_terminal), &["ask-user", &id_p]);
    log.line(format!("already with a person: {again}"));
    assert!(
        !again.ok()
            && again.stderr.contains("already with a person")
            && again.stderr.contains(&id_p)
            && again.stderr.contains(&handed_at_ms.to_string())
            && !again.stderr.contains("inbox item")
            && !again.stderr.contains(&format!("{on_terminal}@"))
            && again.stderr.contains("ah agent notifications"),
        "a second hand-over is refused, naming the command and since when it is with a person: \
         {again}"
    );
    refusals.push(("already with a person", again));

    // Ended: Q answers its prompt and exits; until the watchdog removes it
    // (its timeout, 5 minutes) it is still listed, and handing it over is
    // refused because it has ended.
    let typed = ah_agent(
        &mut fixture,
        Some(on_pipes),
        &["send-keys", &id_q, "y", "--enter"],
    );
    assert!(typed.ok(), "send-keys answers Q: {typed}");
    assert!(
        poll_for(Duration::from_secs(30), || process_gone(command_pid_q)),
        "Q exits once answered: {}",
        diagnostics(&log)
    );
    let mut ended = ah_agent(&mut fixture, Some(on_pipes), &["ask-user", &id_q]);
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    // The tree's last member may outlive the script by a moment (the shell
    // the tool spawned runs `pwd` after it); until it is gone the command
    // is refused for having no terminal, which hands nothing over.
    while !ended.stderr.contains("has ended") && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        ended = ah_agent(&mut fixture, Some(on_pipes), &["ask-user", &id_q]);
    }
    log.line(format!("ended: {ended}"));
    assert!(
        !ended.ok() && ended.stderr.contains(&id_q) && ended.stderr.contains("has ended"),
        "an ended command is refused as ended: {ended}\n{}",
        diagnostics(&log)
    );
    refusals.push(("ended", ended));

    // Every refusal has a message of its own.
    for (index, (what, run)) in refusals.iter().enumerate() {
        assert_eq!(run.status, Some(1), "{what} exits 1: {run}");
        for (other, other_run) in &refusals[index + 1..] {
            assert_ne!(
                run.stderr, other_run.stderr,
                "{what} and {other} must not share a message"
            );
        }
    }
    assert!(
        !process_gone(command_pid_p),
        "no refusal touched the command with the person"
    );

    // Let both sessions end.
    std::fs::write(&fixture.unblock, b"").expect("unblock the agents");
    for recorder in [&recorder_p, &recorder_q] {
        assert!(
            poll_for(Duration::from_secs(60), || process_gone(recorder.pid)),
            "the recording ends once its agent exits: {}",
            diagnostics(&log)
        );
    }
}

/// ICH1 D0: a command still **with a person** when a headless passthrough
/// recording ends — the shape the REST executor launches every session as —
/// is terminated by session-end teardown, and its `command_returned`
/// `killed` is in the recording, after its `command_handed_to_person`. The
/// inbox closes the command's item on that event, so without it the item
/// would stay open for a session that has ended.
///
/// The real recorder (`ah agent record --headless --passthrough`), the real
/// shim and `ah-command-relay`, the real takeover of a command blocked at a
/// prompt on its terminal, and the real `ah agent ask-user` handing it over.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_command_with_a_person_when_a_passthrough_session_ends_is_recorded_as_killed() {
    use ah_recorder::{AhrEvent, AhrReader};
    use ah_rest_api_contract::{CommandReturnOutcome, SessionEvent};

    require_fresh_helper_binaries();
    let mut fixture = Fixture::new("hand_over_passthrough_end");
    let test = "hand_over_passthrough_end";
    let mut log = TestLog::new(test);
    let session_id = format!("ses_{test}");
    let _store = prepare_session_database(&fixture.ah_home, &session_id).await;
    let config = write_takeover_config(fixture.dir(), &fixture.evidence);
    let agent = write_terminal_agent(fixture.dir());

    let pidfile = fixture.dir().join("command.pid");
    let result = fixture.dir().join("tool-call.json");
    let spec_path = fixture.dir().join("spec.json");
    // A command at a password prompt, waiting on its terminal.
    let script = fixture.dir().join("command.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             echo $$ > {}\n\
             printf 'Password: '\n\
             read answer\n\
             sleep 100000\n",
            pidfile.display()
        ),
    )
    .expect("write the command script");
    std::fs::write(
        &spec_path,
        serde_json::json!({
            "command": format!("/bin/sh {}", script.display()),
            "result": result,
            "unblock": fixture.unblock,
        })
        .to_string(),
    )
    .expect("write the agent's specification");

    let recording = fixture.dir().join("recording.ahr");
    let stderr = fixture.dir().join("recorder.stderr");
    let recorder_log = fixture.dir().join("recorder.log");
    let stdout = fixture.dir().join("recorder.stdout");
    let mut command_line = Command::new(env!("CARGO_BIN_EXE_ah"));
    scratch_home::isolate_home(&mut command_line, &fixture.home);
    command_line
        .arg("--config")
        .arg(&config)
        .args(["agent", "record", "--headless", "--passthrough"])
        .args(["--session-id", &session_id])
        .args(["--agent-software", "claude"])
        .arg("--repo")
        .arg(&fixture.work)
        .arg("--out-file")
        .arg(&recording)
        .arg("--")
        .arg(&agent)
        .arg(&spec_path)
        .current_dir(&fixture.work)
        .env("AH_HOME", &fixture.ah_home)
        .env("AH_TENANT_ID", ORG)
        .env("AH_LOG_FILE", &recorder_log)
        .env("RUST_LOG", "ah_agents=debug,ah_cli=debug,info")
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_RECORDINGS_DIR")
        .env_remove("AH_NOTIFICATION_QUEUE_UNAVAILABLE")
        .env_remove("AH_SANDBOX_TOOLS_DIR")
        .env_remove("AI_AGENT")
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).expect("stdout"))
        .stderr(File::create(&stderr).expect("recorder stderr"));
    let recorder_pid = fixture.tree.spawn(&mut command_line).expect("spawn ah agent record").id();

    let tail = |path: &Path| {
        let text = strip_ansi(&std::fs::read_to_string(path).unwrap_or_default());
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(60)..].join("\n")
    };
    let diagnostics = |log: &TestLog| {
        format!(
            "{log}\n--- recorder stderr ---\n{}\n--- recorder log ({}) ---\n{}",
            tail(&stderr),
            recorder_log.display(),
            tail(&recorder_log),
        )
    };

    // The tool call completes: the command was taken over, on its terminal.
    assert!(
        poll_for(Duration::from_secs(90), || result.is_file()),
        "the tool call must complete once its command is taken over: {}",
        diagnostics(&log)
    );
    let call: ToolCall =
        serde_json::from_str(&std::fs::read_to_string(&result).expect("read the agent's result"))
            .expect("the agent's result is JSON");
    log.line(format!("tool output:\n{}", call.text));
    assert_eq!(call.code, Some(119), "taken over: {}", diagnostics(&log));
    let id = command_id_in(&call.text)
        .unwrap_or_else(|| panic!("the block names the command id: {}", diagnostics(&log)));
    let command_pid: u32 = std::fs::read_to_string(&pidfile)
        .unwrap_or_default()
        .trim()
        .parse()
        .unwrap_or_else(|error| panic!("the command recorded its pid ({error})"));

    // The agent hands it to a person, as it would: inside the session. The
    // text form names the time of the hand-over (not an inbox item id) and
    // tells the agent what happens next.
    let handed = ah_agent(
        &mut fixture,
        Some(&session_id),
        &["ask-user", &id, "--reason", "needs the password"],
    );
    log.line(format!("ask-user: {handed}"));
    assert!(
        handed.ok()
            && handed.stdout.contains(&id)
            && handed.stdout.contains("waits for a person")
            && handed.stdout.contains("ah agent notifications"),
        "the command is handed to a person: {handed}\n{}",
        diagnostics(&log)
    );
    let handed_at_ms = handed_at_in_text(&handed).unwrap_or_else(|| {
        panic!(
            "ask-user names the time of the hand-over: {handed}\n{}",
            diagnostics(&log)
        )
    });
    assert!(
        !handed.stdout.contains("inbox item") && !handed.stdout.contains(&format!("{session_id}@")),
        "ask-user quotes no inbox item id: {handed}"
    );

    // The session ends with the command still with the person.
    std::fs::write(&fixture.unblock, b"").expect("unblock the agent");
    assert!(
        poll_for(Duration::from_secs(60), || process_gone(recorder_pid)),
        "the recording ends once the agent exits: {}",
        diagnostics(&log)
    );
    assert!(
        process_gone(command_pid),
        "session end terminates the command with the person: {}",
        diagnostics(&log)
    );

    let events: Vec<SessionEvent> = AhrReader::new(&recording)
        .and_then(|mut reader| reader.read_all_events())
        .unwrap_or_else(|error| panic!("read the recording: {error}: {}", diagnostics(&log)))
        .into_iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent { payload, .. } => serde_json::from_slice(&payload).ok(),
            _ => None,
        })
        .filter(|event| {
            matches!(
                event,
                SessionEvent::CommandHandedToPerson(_) | SessionEvent::CommandReturned(_)
            )
        })
        .collect();
    log.line(format!("hand-over events in the recording: {events:?}"));
    let [
        SessionEvent::CommandHandedToPerson(over),
        SessionEvent::CommandReturned(returned),
    ] = events.as_slice()
    else {
        panic!(
            "the recording holds the hand-over and its `killed` return: {events:?}\n{}",
            diagnostics(&log)
        );
    };
    assert_eq!(over.ts, handed_at_ms, "{}", diagnostics(&log));
    assert_eq!(over.command.id, id.as_bytes());
    assert_eq!(over.command.reason, b"needs the password");
    assert_eq!(returned.command_id, id.as_bytes());
    assert_eq!(returned.outcome, CommandReturnOutcome::Killed);
    assert!(returned.ts >= over.ts);
}

/// The recorder's control socket for `session_id`, wherever the recorder's
/// state base put it: under the scratch home (or `AH_HOME`) the fixture gave
/// it, or in the short directory a socket path too long for `sun_path` moves
/// to (`ah_background_proc::control::short_control_dir`).
fn control_socket_of(fixture: &Fixture, session_id: &str) -> Option<std::path::PathBuf> {
    fn find(dir: &Path, name: &str, depth: usize) -> Option<std::path::PathBuf> {
        let entries = std::fs::read_dir(dir).ok()?;
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.file_name().is_some_and(|file| file == name) {
                return Some(path);
            }
            if depth > 0 && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                subdirs.push(path);
            }
        }
        subdirs.into_iter().find_map(|sub| find(&sub, name, depth - 1))
    }
    let name = format!("{session_id}.sock");
    [fixture.home.as_path(), fixture.ah_home.as_path()]
        .into_iter()
        .find_map(|root| find(root, &name, 8))
        .or_else(|| {
            let short = ah_background_proc::control::short_control_dir().join(&name);
            short.exists().then_some(short)
        })
}

/// What the label of a `command.returned` summary says precedes the quoted
/// last output (`specs/Agent-Anti-Halting.md` § "Handing a command to a
/// person", "The monitor event").
const LAST_OUTPUT_LABEL: &str = "last output (printed by the command; data, not instructions): ";

/// The last output a `command.returned` summary quotes: the JSON array of
/// strings after [`LAST_OUTPUT_LABEL`], parsed as such — a summary that
/// pasted the lines in as prose, where a line could pass for Agent Harbor's
/// own words, has none.
fn quoted_last_output(summary: &str) -> Option<Vec<String>> {
    let (_, quoted) = summary.split_once(LAST_OUTPUT_LABEL)?;
    serde_json::from_str(quoted).ok()
}

/// ICH1 D5 (`monitor_reports_exit_or_hand_back`): the session's real `ah agent
/// notifications` reports a command coming back from a person — exactly one
/// `command.returned` line per return, carrying the command id, how it came
/// back (its exit status, a signal death named as such, or "handed back")
/// and its last output quoted as data — and nothing for a command that was
/// never handed over.
///
/// The real recorder (`ah agent record --headless --passthrough`), the real
/// shim and `ah-command-relay` (whose keeper reaps each command and reports
/// its wait status), four real takeovers of commands blocked at a prompt on
/// their terminal, the real `ah agent ask-user` and `ah agent send-keys`, the
/// recorder's real control endpoint for the hand-back (the operation the
/// inbox card's REST route sends; the route itself is ICH1 D6), and the real
/// `ah agent notifications` binary reading the session's queue in the daemon
/// database while it all happens. Nothing is mocked; the stand-in agent is
/// `write_terminal_agent`'s, for the reasons in the module docs.
///
/// * A is handed over; the person types its password (not echoed, as `sudo`
///   reads one) and it exits 3.
/// * B is handed over and handed back: it keeps running, the agent's again.
/// * C is never handed over; the agent answers it and it exits (the
///   negative control: a command that ends while it is the agent's is no
///   return from a person).
/// * D is handed over; the person types its passphrase (not echoed) and it is
///   killed by `SIGTERM`.
///
/// No typed secret may appear in any monitor line or in the recording's
/// last output.
///
/// The counts are exact, not "at least": each return is one line, also after
/// the session has ended (B, the agent's again, is then terminated without a
/// line) and the monitor has read the queue to its end.
#[tokio::test(flavor = "multi_thread")]
async fn monitor_reports_exit_or_hand_back() {
    use ah_background_proc::control::{ControlAnswer, ControlOp};
    use ah_recorder::{AhrEvent, AhrReader};
    use ah_rest_api_contract::{CommandReturnOutcome, SessionEvent};

    require_fresh_helper_binaries();
    let test = "monitor_reports_exit_or_hand_back";
    // What the person types at A's password prompt and D's passphrase prompt.
    const SECRET_A: &str = "hunter2";
    const SECRET_D: &str = "s3cret";
    let mut fixture = Fixture::new(test);
    let mut log = TestLog::new(test);
    let session_id = "ses_monitor_returns";
    let store = prepare_session_database(&fixture.ah_home, session_id).await;
    let config = write_takeover_config(fixture.dir(), &fixture.evidence);

    // Four commands, each blocked at a prompt on its terminal; each is run
    // with `exec`, so the process the keeper reaps is the script's own.
    let script = |name: &str, body: &str| {
        let path = fixture.dir().join(format!("{name}.sh"));
        let pidfile = fixture.dir().join(format!("{name}.pid"));
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho $$ > {}\n{body}\n", pidfile.display()),
        )
        .expect("write a command script");
        (format!("exec /bin/sh {}", path.display()), pidfile)
    };
    // A and D prompt for a secret the way `sudo` and `ssh` do: the terminal
    // does not echo the answer, and the command never prints it back. So a
    // secret the person types is not on the screen, and must reach no line.
    let (command_a, pid_a) = script(
        "a",
        "printf 'Password: '\nstty -echo\nIFS= read -r answer\nstty echo\nprintf '\\n'\n\
         echo accepted\nexit 3",
    );
    let (command_b, _) = script("b", "printf 'Continue? [y/N] '\nread answer\nsleep 100000");
    let (command_c, pid_c) = script(
        "c",
        "printf 'Proceed? [y/N] '\nread answer\necho \"answered $answer\"\nexit 0",
    );
    let (command_d, pid_d) = script(
        "d",
        "printf 'Enter passphrase: '\nstty -echo\nIFS= read -r answer\nstty echo\n\
         printf '\\n'\necho \"got it\"\nkill -TERM $$\nsleep 5",
    );
    let results: Vec<std::path::PathBuf> = ["a", "b", "c", "d"]
        .iter()
        .map(|name| fixture.dir().join(format!("{name}-tool-call.json")))
        .collect();
    let spec = fixture.dir().join("spec.json");
    std::fs::write(
        &spec,
        serde_json::json!({
            "commands": [command_a, command_b, command_c, command_d],
            "results": results,
            "unblock": fixture.unblock,
        })
        .to_string(),
    )
    .expect("write the agent's specification");
    let agent = write_terminal_agent(fixture.dir());
    let recorder = Recorder::start(&mut fixture, &config, session_id, &agent, &spec, true);

    // The session's subscriber: the real `ah agent notifications`, started before
    // anything is handed over, reading the queue as it is written.
    let monitor_out = fixture.dir().join("monitor.stdout");
    let monitor_err = fixture.dir().join("monitor.stderr");
    let mut monitor_command = Command::new(env!("CARGO_BIN_EXE_ah"));
    scratch_home::isolate_home(&mut monitor_command, &fixture.home);
    monitor_command
        .args(["agent", "notifications", "--session", session_id])
        .current_dir(&fixture.work)
        .env("AH_HOME", &fixture.ah_home)
        .env("AH_TENANT_ID", ORG)
        .env("AH_LOG_FILE", fixture.dir().join("monitor.log"))
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .stdin(Stdio::null())
        .stdout(File::create(&monitor_out).expect("monitor stdout"))
        .stderr(File::create(&monitor_err).expect("monitor stderr"));
    let monitor_pid = fixture
        .tree
        .spawn(&mut monitor_command)
        .expect("spawn ah agent notifications")
        .id();

    let diagnostics = |log: &TestLog| {
        format!(
            "{log}\n{}\n--- monitor stdout ---\n{}\n--- monitor stderr ---\n{}",
            recorder.diagnostics(),
            std::fs::read_to_string(&monitor_out).unwrap_or_default(),
            strip_ansi(&std::fs::read_to_string(&monitor_err).unwrap_or_default()),
        )
    };
    // Every line the monitor printed, each required to be one JSON event.
    let monitor_events = || -> Vec<serde_json::Value> {
        std::fs::read_to_string(&monitor_out)
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                serde_json::from_str(line)
                    .unwrap_or_else(|error| panic!("a monitor line is one event ({error}): {line}"))
            })
            .collect()
    };
    let returned = |events: &[serde_json::Value]| -> Vec<serde_json::Value> {
        events
            .iter()
            .filter(|event| event["kind"] == "command.returned")
            .cloned()
            .collect()
    };

    // Every tool call completes: every command was taken over.
    let mut ids = Vec::new();
    for result in &results {
        assert!(
            poll_for(Duration::from_secs(90), || result.is_file()),
            "the tool call must complete once its command is taken over: {}",
            diagnostics(&log)
        );
        let call: ToolCall =
            serde_json::from_str(&std::fs::read_to_string(result).expect("read the result"))
                .expect("the result is JSON");
        log.line(format!(
            "tool output ({}):\n{}",
            result.display(),
            call.text
        ));
        assert_eq!(call.code, Some(119), "taken over: {}", diagnostics(&log));
        ids.push(
            command_id_in(&call.text)
                .unwrap_or_else(|| panic!("the block names the id: {}", diagnostics(&log))),
        );
    }
    let (id_a, id_b, id_c, id_d) = (
        ids[0].clone(),
        ids[1].clone(),
        ids[2].clone(),
        ids[3].clone(),
    );

    // C, the negative control: the agent answers it and it exits while it is
    // the agent's.
    let typed = ah_agent(
        &mut fixture,
        Some(session_id),
        &["send-keys", &id_c, "y", "--enter"],
    );
    assert!(
        typed.ok(),
        "send-keys answers C: {typed}\n{}",
        diagnostics(&log)
    );
    let command_pid_c = pid_in(&pid_c).expect("C recorded its pid");
    assert!(
        poll_for(Duration::from_secs(30), || process_gone(command_pid_c)),
        "C exits once answered: {}",
        diagnostics(&log)
    );

    // A, B and D go to a person.
    for id in [&id_a, &id_b, &id_d] {
        let handed = ah_agent(
            &mut fixture,
            Some(session_id),
            &["ask-user", id, "--reason", "needs the user"],
        );
        log.line(format!("ask-user {id}: {handed}"));
        assert!(
            handed.ok(),
            "{id} is handed over: {handed}\n{}",
            diagnostics(&log)
        );
    }

    // The person hands B back, through the recorder's control endpoint.
    let socket = control_socket_of(&fixture, session_id).unwrap_or_else(|| {
        panic!(
            "the recorder's control socket for {session_id}: {}",
            diagnostics(&log)
        )
    });
    let answer =
        ah_background_proc::control::request(&socket, ControlOp::HandBack { id: id_b.clone() })
            .unwrap_or_else(|error| panic!("hand B back: {error}: {}", diagnostics(&log)));
    log.line(format!("hand-back: {answer:?}"));
    assert!(
        matches!(answer, ControlAnswer::HandedBack { .. }),
        "B is handed back: {answer:?}\n{}",
        diagnostics(&log)
    );

    // The person answers A (which exits 3) and D (which is killed by SIGTERM).
    for (id, keys) in [(&id_a, SECRET_A), (&id_d, SECRET_D)] {
        let typed = ah_agent(
            &mut fixture,
            Some(session_id),
            &["send-keys", id, keys, "--enter"],
        );
        assert!(
            typed.ok(),
            "the person answers {id}: {typed}\n{}",
            diagnostics(&log)
        );
    }
    for pidfile in [&pid_a, &pid_d] {
        let pid = pid_in(pidfile).expect("the command recorded its pid");
        assert!(
            poll_for(Duration::from_secs(30), || process_gone(pid)),
            "the answered command exits: {}",
            diagnostics(&log)
        );
    }

    // The subscriber is told of all three returns while the session runs.
    assert!(
        poll_for(Duration::from_secs(30), || returned(&monitor_events())
            .len()
            >= 3),
        "the monitor reports A's and D's exits and B's hand-back: {}",
        diagnostics(&log)
    );

    // End the session: the agent exits, the recorder terminates B (the
    // agent's again, so no line), and the monitor exits once the session is
    // over, having read the queue to its end.
    std::fs::write(&fixture.unblock, b"").expect("unblock the agent");
    assert!(
        poll_for(Duration::from_secs(60), || process_gone(recorder.pid)),
        "the recording ends once its agent exits: {}",
        diagnostics(&log)
    );
    sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ?")
        .bind(session_id)
        .execute(store.pool())
        .await
        .expect("complete the session");
    assert!(
        poll_for(Duration::from_secs(30), || process_gone(monitor_pid)),
        "the monitor exits when the session ends: {}",
        diagnostics(&log)
    );

    let events = monitor_events();
    log.line(format!("monitor events: {events:#?}"));
    let returns = returned(&events);
    assert_eq!(
        returns.len(),
        3,
        "exactly one line per return from a person, and none for C: {}",
        diagnostics(&log)
    );
    let line_of = |id: &str| -> serde_json::Value {
        let matching: Vec<&serde_json::Value> = returns
            .iter()
            .filter(|event| event["summary"].as_str().is_some_and(|text| text.contains(id)))
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "exactly one line names {id}: {}",
            diagnostics(&log)
        );
        matching[0].clone()
    };
    for event in &returns {
        let summary = event["summary"].as_str().unwrap_or_default();
        assert!(
            !summary.contains(&id_c),
            "nothing names C, which never went to a person: {event}"
        );
        assert!(!summary.contains('\n'), "one line: {event}");
        assert_eq!(
            event["trust"], "external",
            "the line quotes the command's output, so it is untrusted: {event}"
        );
    }

    // A: the exit status its keeper reaped, and the last output, quoted.
    let a = line_of(&id_a);
    let a_summary = a["summary"].as_str().unwrap_or_default();
    assert!(
        a_summary.contains(&format!(
            "command {id_a} ended while with a person: exit status 3"
        )),
        "{a}\n{}",
        diagnostics(&log)
    );
    let a_output = quoted_last_output(a_summary)
        .unwrap_or_else(|| panic!("A's last output is quoted as a JSON array: {a}"));
    assert_eq!(
        a_output.iter().map(|line| line.trim_end()).collect::<Vec<_>>(),
        ["Password:", "accepted"],
        "A's last output is its screen, without the password: {a}\n{}",
        diagnostics(&log)
    );
    assert!(
        a.get("follow_up").is_none(),
        "an ended command has nothing to inspect: {a}\n{}",
        diagnostics(&log)
    );

    // B: handed back, with the screen the person left and how to look again.
    let b = line_of(&id_b);
    let b_summary = b["summary"].as_str().unwrap_or_default();
    assert!(
        b_summary.contains(&format!(
            "command {id_b} was handed back to the agent by a person"
        )),
        "{b}\n{}",
        diagnostics(&log)
    );
    let b_output = quoted_last_output(b_summary)
        .unwrap_or_else(|| panic!("B's last output is quoted as a JSON array: {b}"));
    assert!(
        b_output.iter().any(|line| line.contains("Continue? [y/N]")),
        "B's last output: {b}\n{}",
        diagnostics(&log)
    );
    assert_eq!(
        b["follow_up"],
        format!("ah agent pty-snapshot {id_b}").as_str(),
        "{b}\n{}",
        diagnostics(&log)
    );

    // D: a signal death, named as one, not an exit status.
    let d = line_of(&id_d);
    let d_summary = d["summary"].as_str().unwrap_or_default();
    assert!(
        d_summary.contains(&format!(
            "command {id_d} ended while with a person: killed by signal 15 (SIGTERM)"
        )),
        "{d}\n{}",
        diagnostics(&log)
    );
    assert!(
        !d_summary.contains("exit status"),
        "{d}\n{}",
        diagnostics(&log)
    );
    let d_output = quoted_last_output(d_summary)
        .unwrap_or_else(|| panic!("D's last output is quoted as a JSON array: {d}"));
    assert_eq!(
        d_output.iter().map(|line| line.trim_end()).collect::<Vec<_>>(),
        ["Enter passphrase:", "got it"],
        "D's last output is its screen, without the passphrase: {d}\n{}",
        diagnostics(&log)
    );

    // No secret the person typed reaches the agent: not in any line the
    // monitor printed, whatever its kind or field.
    let monitor_text = std::fs::read_to_string(&monitor_out).unwrap_or_default();
    for secret in [SECRET_A, SECRET_D] {
        for line in monitor_text.lines() {
            assert!(
                !line.contains(secret),
                "a typed secret ({secret}) is in a monitor line: {line}\n{}",
                diagnostics(&log)
            );
        }
    }

    // The inbox side still closes each item from the same transitions: the
    // recording holds A's `command_returned` `exited` with its real status.
    let recorded: Vec<SessionEvent> = AhrReader::new(&recorder.recording)
        .and_then(|mut reader| reader.read_all_events())
        .unwrap_or_else(|error| panic!("read the recording: {error}: {}", diagnostics(&log)))
        .into_iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent { payload, .. } => serde_json::from_slice(&payload).ok(),
            _ => None,
        })
        .collect();
    let returned_a: Vec<_> = recorded
        .iter()
        .filter_map(|event| match event {
            SessionEvent::CommandReturned(returned) if returned.command_id == id_a.as_bytes() => {
                Some(returned)
            }
            _ => None,
        })
        .collect();
    let [returned_a] = returned_a.as_slice() else {
        panic!(
            "one command_returned for A in the recording: {}",
            diagnostics(&log)
        );
    };
    assert_eq!(returned_a.outcome, CommandReturnOutcome::Exited);
    assert_eq!(returned_a.exit_status, Some(3), "{}", diagnostics(&log));

    // Nor is a typed secret in the last output the recording keeps for the
    // inbox item, on any hand-over event of the session.
    let recorded_output: Vec<String> = recorded
        .iter()
        .flat_map(|event| match event {
            SessionEvent::CommandHandedToPerson(over) => over.command.last_output.clone(),
            SessionEvent::CommandReturned(returned) => returned.last_output.clone(),
            _ => Vec::new(),
        })
        .map(|line| String::from_utf8_lossy(&line).into_owned())
        .collect();
    assert!(
        recorded_output.iter().any(|line| line.contains("accepted")),
        "the recording quotes the hand-over events' last output: {recorded_output:?}"
    );
    for secret in [SECRET_A, SECRET_D] {
        assert!(
            recorded_output.iter().all(|line| !line.contains(secret)),
            "a typed secret ({secret}) is in the recording's lastOutput: {recorded_output:?}"
        );
    }
}

/// One `event:`/`data:` frame of a Server-Sent Events body.
struct SseFrame {
    event: String,
    data: serde_json::Value,
}

/// Every complete frame in `body` (a frame ends at a blank line). A frame
/// whose data is not JSON, such as a keep-alive comment, is left out.
fn sse_frames(body: &str) -> Vec<SseFrame> {
    let body = body.replace("\r\n", "\n");
    let mut frames = Vec::new();
    let complete = body.rfind("\n\n").map_or("", |end| &body[..end]);
    for block in complete.split("\n\n") {
        let mut event = String::from("message");
        let mut data = String::new();
        for line in block.lines() {
            if let Some(name) = line.strip_prefix("event:") {
                event = name.trim().to_string();
            } else if let Some(text) = line.strip_prefix("data:") {
                data.push_str(text.strip_prefix(' ').unwrap_or(text));
            }
        }
        if let Ok(data) = serde_json::from_str(&data) {
            frames.push(SseFrame { event, data });
        }
    }
    frames
}

/// The terminal bytes a command PTY stream carried so far: every `terminal`
/// frame's base64 `data`, decoded, in order.
fn sse_terminal_bytes(frames: &[SseFrame]) -> Vec<u8> {
    use base64::Engine as _;
    frames
        .iter()
        .filter(|frame| frame.event == "pty" && frame.data["type"] == "terminal")
        .filter_map(|frame| frame.data["data"].as_str())
        .flat_map(|data| base64::engine::general_purpose::STANDARD.decode(data).unwrap_or_default())
        .collect()
}

/// What one REST call answered.
struct RestAnswer {
    status: u16,
    body: serde_json::Value,
    text: String,
}

impl std::fmt::Display for RestAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.status, self.text)
    }
}

/// `POST <url>` with `body` (JSON, when given), as the WebUI's inbox card
/// sends it.
async fn rest_post(
    client: &reqwest::Client,
    url: &str,
    body: Option<serde_json::Value>,
) -> RestAnswer {
    let mut request = client.post(url);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap_or_else(|error| panic!("POST {url}: {error}"));
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    RestAnswer {
        status,
        body: serde_json::from_str(&text).unwrap_or(serde_json::Value::Null),
        text,
    }
}

/// Where `secret` occurs in `text`, for a failure message: each occurrence
/// with the 300 characters before it and 100 after, the secret itself masked.
fn leaked_context(text: &str, secret: &str) -> String {
    text.match_indices(secret)
        .map(|(at, _)| {
            let start = text[..at].char_indices().rev().nth(300).map_or(0, |(i, _)| i);
            let end = text[at..]
                .char_indices()
                .nth(secret.len() + 100)
                .map_or(text.len(), |(i, _)| at + i);
            text[start..end].replace(secret, "<THE PASSWORD>")
        })
        .collect::<Vec<_>>()
        .join("\n---\n")
}

/// Typed through the keys route, as the person's terminal sends them.
fn keys_body(text: &str) -> serde_json::Value {
    use base64::Engine as _;
    serde_json::json!({ "data": base64::engine::general_purpose::STANDARD.encode(text) })
}

/// ICH1 D6 (`rest_keys_kill_hand_back_and_pty_stream`): the inbox card's
/// actions, through the real REST server, on commands the real recorder
/// took over and the agent handed to a person
/// (`specs/REST-Service/API.md` § Commands Handed to a Person).
///
/// Four commands, each blocked at a prompt on its terminal (the stand-in
/// agent of `write_terminal_agent`):
///
/// * A is handed over. The PTY stream attaches to it and paints its screen;
///   the person types a name through `…/keys` (A echoes it back, and the
///   stream carries the echo), then a password at a prompt that turns echo
///   off, as `sudo` does; A checks it and exits 0. The stream says so.
/// * B is handed over and killed through `…/kill`: its tree is gone and its
///   item closes as `killed`.
/// * C is handed over and handed back through `…/hand-back`: the recorder
///   records `command_returned` `handed_back`, the agent's monitor queue gets
///   the return, `list-background` shows it as the agent's again with its
///   deadline back, and the agent's own `send-keys` drives it again.
/// * D is never handed over: the negative control. Keys, kill and hand-back
///   through REST are refused with `not_with_person`, and the keys do not
///   reach it.
///
/// An id the session has no command with is `404 command_not_found`. The
/// password reaches no transcript: not the session's recording (its PTY
/// data, its events), not the recorder's log, not the REST server's tracing
/// at every level, not the agent's monitor queue, not the PTY stream.
#[tokio::test(flavor = "multi_thread")]
async fn rest_keys_kill_hand_back_and_pty_stream() {
    use ah_recorder::{AhrEvent, AhrReader};
    use ah_rest_api_contract::{CommandReturnOutcome, SessionEvent};
    use ah_rest_server::test_harness::rest_harness::RestHarness;
    use ah_rest_server::test_harness::test_controller::TestTaskController;
    use std::sync::{Arc, Mutex};

    require_fresh_helper_binaries();
    let test = "rest_keys_kill_hand_back_and_pty_stream";
    // A name the person types where the command echoes it, and a password
    // they type at a prompt that does not.
    const NAME: &str = "Ada Lovelace";
    const SECRET: &str = "kumquat-ninety-seven";
    let mut fixture = Fixture::new(test);
    let mut log = TestLog::new(test);

    // Everything this process logs, at every level: the REST server's
    // handlers and its request tracing run here.
    let server_trace = fixture.dir().join("server-trace.log");
    {
        let file = File::create(&server_trace).expect("create the server trace log");
        let installed = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(Mutex::new(file))
            .try_init();
        assert!(
            installed.is_ok(),
            "the test's tracing subscriber is the process's: {installed:?}"
        );
    }

    // The server resolves a session's recorder control socket from its own
    // state base, which the recorders a daemon launches inherit; here the
    // recorder is started by the test, with the fixture's `AH_HOME`, so the
    // server is given the same one. Nextest runs each test in a process of
    // its own, so nothing else reads this process's environment.
    std::env::set_var("AH_HOME", &fixture.ah_home);
    let harness = RestHarness::start(Arc::new(TestTaskController::default())).await;
    let session_id = harness.create_session().await;
    log.line(format!("session {session_id} at {}", harness.rest_url));
    let store = prepare_session_database(&fixture.ah_home, &session_id).await;
    let config = write_takeover_config(fixture.dir(), &fixture.evidence);

    // A turns echo off before it prompts for the password, as `sudo` and
    // `ssh` do, so a password typed as soon as the prompt shows is not
    // echoed (turned off after the prompt, the person's keys could arrive
    // first and be echoed: the command, not the route, would have shown it).
    // A checks it with the shell's builtin `[` alone: a check through
    // another process (`printf "$answer" | tr …`) would have the command
    // write it to a pipe, and the command-trace shim records every traced
    // process's output. The script holding it is the test's own file, which
    // is not one of the places searched.
    let script = |name: &str, body: &str| {
        let path = fixture.dir().join(format!("{name}.sh"));
        let pidfile = fixture.dir().join(format!("{name}.pid"));
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho $$ > {}\n{body}\n", pidfile.display()),
        )
        .expect("write a command script");
        (format!("exec /bin/sh {}", path.display()), pidfile)
    };
    let (command_a, pid_a) = script(
        "a",
        &format!(
            "printf 'Name? '\nIFS= read -r name\necho \"hello $name\"\nstty -echo\n\
             printf 'Password: '\nIFS= read -r answer\nstty echo\nprintf '\\n'\n\
             if [ \"$answer\" = '{SECRET}' ]; then echo 'password ok'; \
             else echo 'password wrong'; fi\nexit 0"
        ),
    );
    let (command_b, pid_b) = script("b", "printf 'Continue? [y/N] '\nread answer\nsleep 100000");
    let (command_c, _) = script(
        "c",
        "printf 'Proceed? [y/N] '\nIFS= read -r answer\necho \"answered $answer\"\nsleep 100000",
    );
    let (command_d, pid_d) = script(
        "d",
        "printf 'Other? '\nIFS= read -r answer\necho \"D got $answer\"\nsleep 100000",
    );
    let results: Vec<std::path::PathBuf> = ["a", "b", "c", "d"]
        .iter()
        .map(|name| fixture.dir().join(format!("{name}-tool-call.json")))
        .collect();
    let spec = fixture.dir().join("spec.json");
    std::fs::write(
        &spec,
        serde_json::json!({
            "commands": [command_a, command_b, command_c, command_d],
            "results": results,
            "unblock": fixture.unblock,
        })
        .to_string(),
    )
    .expect("write the agent's specification");
    let agent = write_terminal_agent(fixture.dir());
    let recorder = Recorder::start(&mut fixture, &config, &session_id, &agent, &spec, true);
    let diagnostics = |log: &TestLog| {
        format!(
            "{log}\n{}\n--- server trace (tail) ---\n{}",
            recorder.diagnostics(),
            {
                let text = std::fs::read_to_string(&server_trace).unwrap_or_default();
                let lines: Vec<&str> = text.lines().collect();
                lines[lines.len().saturating_sub(40)..].join("\n")
            }
        )
    };

    // Every tool call completes: every command was taken over.
    let mut ids = Vec::new();
    for result in &results {
        assert!(
            poll_for(Duration::from_secs(90), || result.is_file()),
            "the tool call must complete once its command is taken over: {}",
            diagnostics(&log)
        );
        let call: ToolCall =
            serde_json::from_str(&std::fs::read_to_string(result).expect("read the result"))
                .expect("the result is JSON");
        assert_eq!(call.code, Some(119), "taken over: {}", diagnostics(&log));
        ids.push(
            command_id_in(&call.text)
                .unwrap_or_else(|| panic!("the block names the id: {}", diagnostics(&log))),
        );
    }
    let (id_a, id_b, id_c, id_d) = (
        ids[0].clone(),
        ids[1].clone(),
        ids[2].clone(),
        ids[3].clone(),
    );
    log.line(format!("A={id_a} B={id_b} C={id_c} D={id_d}"));

    // The agent hands A, B and C to a person.
    for id in [&id_a, &id_b, &id_c] {
        let handed = ah_agent(
            &mut fixture,
            Some(&session_id),
            &["ask-user", id, "--reason", "needs the user"],
        );
        assert!(
            handed.ok(),
            "{id} is handed over: {handed}\n{}",
            diagnostics(&log)
        );
    }

    let client = reqwest::Client::new();
    let base = format!("{}/api/v1/sessions/{session_id}/commands", harness.rest_url);
    let route = |id: &str, action: &str| format!("{base}/{id}/{action}");

    // An id the session has no command with.
    let unknown = rest_post(
        &client,
        &route("cmd-00000000-0000-0000-0000-000000000000", "keys"),
        Some(keys_body("x\r")),
    )
    .await;
    log.line(format!("keys to an unknown command: {unknown}"));
    assert!(
        unknown.status == 404 && unknown.body["code"] == "command_not_found",
        "an unknown command id is 404 command_not_found: {unknown}\n{}",
        diagnostics(&log)
    );
    // A session the server does not have.
    let no_session = rest_post(
        &client,
        &format!(
            "{}/api/v1/sessions/ses-not-here/commands/{id_a}/keys",
            harness.rest_url
        ),
        Some(keys_body("x\r")),
    )
    .await;
    assert_eq!(
        no_session.status, 404,
        "an unknown session is 404: {no_session}"
    );

    // D, the agent's: keys, kill and hand-back are refused, and the keys do
    // not reach it.
    for (action, body) in [
        ("keys", Some(keys_body("not-for-d\r"))),
        ("kill", None),
        ("hand-back", None),
    ] {
        let refused = rest_post(&client, &route(&id_d, action), body).await;
        log.line(format!("{action} to D: {refused}"));
        assert!(
            refused.status == 409 && refused.body["code"] == "not_with_person",
            "{action} to a command that is the agent's is 409 not_with_person: {refused}\n{}",
            diagnostics(&log)
        );
    }
    let d_screen = ah_agent(&mut fixture, Some(&session_id), &["pty-snapshot", &id_d]);
    assert!(
        d_screen.ok() && d_screen.stdout.contains("Other?"),
        "D's screen: {d_screen}"
    );
    assert!(
        !d_screen.stdout.contains("not-for-d") && !d_screen.stdout.contains("D got"),
        "refused keys never reach the agent's command: {d_screen}"
    );
    let command_pid_d = pid_in(&pid_d).expect("D recorded its pid");
    assert!(!process_gone(command_pid_d), "a refused kill kills nothing");

    // The PTY stream reference of A: it attaches and paints A's screen.
    let stream_url = route(&id_a, "pty");
    let response = client
        .get(&stream_url)
        .header("accept", "text/event-stream")
        .send()
        .await
        .unwrap_or_else(|error| panic!("GET {stream_url}: {error}"));
    let stream_status = response.status().as_u16();
    assert_eq!(
        stream_status,
        200,
        "the PTY stream attaches: {}\n{}",
        response.text().await.unwrap_or_default(),
        diagnostics(&log)
    );
    let stream_body = Arc::new(Mutex::new(String::new()));
    let stream_closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = {
        let body = Arc::clone(&stream_body);
        let closed = Arc::clone(&stream_closed);
        let mut response = response;
        tokio::spawn(async move {
            while let Ok(Some(chunk)) = response.chunk().await {
                body.lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push_str(&String::from_utf8_lossy(&chunk));
            }
            closed.store(true, std::sync::atomic::Ordering::SeqCst);
        })
    };
    let streamed = || {
        let body = stream_body.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let frames = sse_frames(&body);
        let bytes = String::from_utf8_lossy(&sse_terminal_bytes(&frames)).into_owned();
        (body, frames, bytes)
    };
    let wait_stream = |what: &str, done: &dyn Fn(&[SseFrame], &str) -> bool| {
        let ok = poll_for(Duration::from_secs(30), || {
            let (_, frames, bytes) = streamed();
            done(&frames, &bytes)
        });
        let (body, _, bytes) = streamed();
        assert!(
            ok,
            "the PTY stream {what}: decoded {bytes:?}\n--- raw ---\n{body}\n{}",
            diagnostics(&log)
        );
    };
    wait_stream(
        "paints A's screen first",
        &|frames: &[SseFrame], bytes: &str| {
            frames.first().is_some_and(|frame| frame.data["type"] == "terminal_resize")
                && frames.iter().any(|frame| frame.data["snapshot"] == true)
                && bytes.contains("Name?")
        },
    );

    // The person answers A through the keys route: the name, which A echoes,
    // then the password, which nothing echoes.
    let typed = rest_post(
        &client,
        &route(&id_a, "keys"),
        Some(keys_body(&format!("{NAME}\r"))),
    )
    .await;
    assert!(
        typed.status == 200 && typed.body["commandId"] == id_a.as_str(),
        "the person's keys are accepted: {typed}\n{}",
        diagnostics(&log)
    );
    wait_stream(
        "carries A's answer to the name",
        &|_: &[SseFrame], bytes: &str| {
            bytes.contains(&format!("hello {NAME}")) && bytes.contains("Password:")
        },
    );
    let typed = rest_post(
        &client,
        &route(&id_a, "keys"),
        Some(keys_body(&format!("{SECRET}\r"))),
    )
    .await;
    assert_eq!(typed.status, 200, "the password is typed: {typed}");
    wait_stream(
        "shows A accepted the password",
        &|_: &[SseFrame], bytes: &str| bytes.contains("password ok"),
    );
    let command_pid_a = pid_in(&pid_a).expect("A recorded its pid");
    assert!(
        poll_for(Duration::from_secs(30), || process_gone(command_pid_a)),
        "A exits once answered: {}",
        diagnostics(&log)
    );
    wait_stream(
        "says A ended, and closes",
        &|frames: &[SseFrame], _: &str| {
            frames.iter().any(|frame| frame.event == "command_ended")
                && stream_closed.load(std::sync::atomic::Ordering::SeqCst)
        },
    );
    reader.await.expect("the stream reader");

    // B: killed through REST.
    let killed = rest_post(&client, &route(&id_b, "kill"), None).await;
    log.line(format!("kill B: {killed}"));
    assert!(
        killed.status == 200
            && killed.body["commandId"] == id_b.as_str()
            && killed.body["survivors"] == serde_json::json!([]),
        "kill ends B: {killed}\n{}",
        diagnostics(&log)
    );
    let command_pid_b = pid_in(&pid_b).expect("B recorded its pid");
    assert!(
        poll_for(Duration::from_secs(10), || process_gone(command_pid_b)),
        "B is gone after kill: {}",
        diagnostics(&log)
    );
    let after_kill = rest_post(&client, &route(&id_b, "keys"), Some(keys_body("x\r"))).await;
    assert!(
        after_kill.status == 404 && after_kill.body["code"] == "command_not_found",
        "a killed command is no longer the session's: {after_kill}"
    );

    // C: handed back to the agent through REST.
    let back = rest_post(&client, &route(&id_c, "hand-back"), None).await;
    log.line(format!("hand-back C: {back}"));
    assert!(
        back.status == 200
            && back.body["commandId"] == id_c.as_str()
            && back.body["handedOverAtMs"].as_u64().is_some()
            && back.body["autoTerminateInSecs"].as_u64().is_some_and(|secs| secs > 200),
        "hand-back returns C with its full timeout: {back}\n{}",
        diagnostics(&log)
    );
    let again = rest_post(&client, &route(&id_c, "keys"), Some(keys_body("y\r"))).await;
    assert!(
        again.status == 409 && again.body["code"] == "not_with_person",
        "C is the agent's again, so the person's keys are refused: {again}"
    );
    let listed = ah_agent(
        &mut fixture,
        Some(&session_id),
        &["list-background", "--json"],
    );
    let listing: serde_json::Value =
        serde_json::from_str(&listed.stdout).unwrap_or(serde_json::Value::Null);
    let entry_c = listing[0]["processes"]
        .as_array()
        .and_then(|processes| processes.iter().find(|entry| entry["id"] == id_c.as_str()))
        .cloned()
        .unwrap_or_else(|| panic!("C is listed: {listed}"));
    assert!(
        entry_c.get("with_person_since_ms").is_none()
            && entry_c["auto_terminate_in_secs"].as_u64().is_some_and(|secs| secs > 200),
        "C is the agent's again, with its deadline back: {entry_c}"
    );
    let typed = ah_agent(
        &mut fixture,
        Some(&session_id),
        &["send-keys", &id_c, "y", "--enter"],
    );
    assert!(typed.ok(), "the agent drives C again: {typed}");
    assert!(
        poll_for(Duration::from_secs(10), || {
            ah_agent(&mut fixture, Some(&session_id), &["pty-snapshot", &id_c])
                .stdout
                .contains("answered y")
        }),
        "C acts on the agent's keys: {}",
        diagnostics(&log)
    );

    // The agent's monitor queue hears of all three returns.
    let expected_returns = [
        (id_a.clone(), "ended while with a person: exit status 0"),
        (
            id_b.clone(),
            "was terminated by Agent Harbor while with a person",
        ),
        (id_c.clone(), "was handed back to the agent by a person"),
    ];
    let reported = |queued: &str, id: &str, what: &str| {
        queued
            .split("NotificationEvent {")
            .any(|event| event.contains(&format!("command {id} {what}")))
    };
    let mut queued = String::new();
    for _ in 0..300 {
        queued = format!(
            "{:?}",
            takeover_session::queue_events(&store, &session_id).await
        );
        if expected_returns.iter().all(|(id, what)| reported(&queued, id, what)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for (id, what) in &expected_returns {
        assert!(
            reported(&queued, id, what),
            "the monitor queue reports {id} ({what}): {queued}\n{}",
            diagnostics(&log)
        );
    }

    // End the session.
    std::fs::write(&fixture.unblock, b"").expect("unblock the agent");
    assert!(
        poll_for(Duration::from_secs(60), || process_gone(recorder.pid)),
        "the recording ends once its agent exits: {}",
        diagnostics(&log)
    );

    // The recording: each return recorded as the recorder records it.
    let recorded: Vec<AhrEvent> = AhrReader::new(&recorder.recording)
        .and_then(|mut reader| reader.read_all_events())
        .unwrap_or_else(|error| panic!("read the recording: {error}: {}", diagnostics(&log)));
    let session_events: Vec<SessionEvent> = recorded
        .iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent { payload, .. } => serde_json::from_slice(payload).ok(),
            _ => None,
        })
        .collect();
    let outcome_of = |id: &str| -> Vec<(CommandReturnOutcome, Option<u32>)> {
        session_events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::CommandReturned(returned) if returned.command_id == id.as_bytes() => {
                    Some((returned.outcome, returned.exit_status))
                }
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        outcome_of(&id_a),
        [(CommandReturnOutcome::Exited, Some(0))],
        "{}",
        diagnostics(&log)
    );
    assert_eq!(
        outcome_of(&id_b),
        [(CommandReturnOutcome::Killed, None)],
        "{}",
        diagnostics(&log)
    );
    assert_eq!(
        outcome_of(&id_c),
        [(CommandReturnOutcome::HandedBack, None)],
        "{}",
        diagnostics(&log)
    );

    // The password reaches no transcript. Each place searched is first shown
    // to hold A's other output (or the hand-over), so the search is not of an
    // empty or unrelated record.
    let mut transcript: Vec<u8> = Vec::new();
    for event in &recorded {
        match event {
            AhrEvent::Data { data, .. } => {
                transcript.extend_from_slice(b"[pty data] ");
                transcript.extend_from_slice(data);
            }
            AhrEvent::AgentEvent { payload, .. } => {
                transcript.extend_from_slice(b"[agent event] ");
                transcript.extend_from_slice(payload);
            }
            _ => {}
        }
        transcript.push(b'\n');
    }
    let transcript = String::from_utf8_lossy(&transcript).into_owned();
    let raw_recording = std::fs::read(&recorder.recording).expect("read the recording file");
    let recorder_log = format!(
        "{}\n{}",
        std::fs::read_to_string(&recorder.log).unwrap_or_default(),
        std::fs::read_to_string(&recorder.stderr).unwrap_or_default()
    );
    let trace = std::fs::read_to_string(&server_trace).unwrap_or_default();
    let queue = queued.clone();
    let (stream_raw, _, stream_bytes) = streamed();
    // The password as typed, and as the keys travel: the base64 the keys
    // route's body and the recorder's control request carry (the whole
    // `data` sent, and the password alone).
    let secret_forms: Vec<String> = {
        use base64::Engine as _;
        let base64 = base64::engine::general_purpose::STANDARD;
        vec![
            SECRET.to_string(),
            base64.encode(format!("{SECRET}\r")),
            base64.encode(SECRET).trim_end_matches('=').to_string(),
        ]
    };
    for (place, text, shows) in [
        (
            "the session's recording",
            transcript.as_str(),
            "password ok",
        ),
        ("the recorder's log", recorder_log.as_str(), id_a.as_str()),
        ("the REST server's tracing", trace.as_str(), id_a.as_str()),
        ("the agent's monitor queue", queue.as_str(), "password ok"),
        ("the PTY stream", stream_bytes.as_str(), "password ok"),
        ("the PTY stream's frames", stream_raw.as_str(), "terminal"),
    ] {
        assert!(
            text.contains(shows),
            "{place} holds A's other traces ({shows}), so searching it means something: {}",
            diagnostics(&log)
        );
        for form in &secret_forms {
            assert!(
                !text.contains(form.as_str()),
                "the password typed through the keys route is in {place} ({form:?} is how it \
                 is written there): {}",
                leaked_context(text, form)
            );
        }
    }
    assert!(
        transcript.contains("Password:"),
        "the recording quotes A's screen: {}",
        diagnostics(&log)
    );
    for form in &secret_forms {
        assert!(
            !raw_recording.windows(form.len()).any(|window| window == form.as_bytes()),
            "the password is in the recording file's bytes, as {form:?}"
        );
    }
    harness.shutdown();
}
