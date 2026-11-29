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
//!   both refused with a non-zero exit rather than acting on something else.
//!
//! **The one deviation from the real tool, and what it does and does not
//! prove.** Claude Code's Bash tool always appends `< /dev/null` to the
//! command it `eval`s, so the command it runs never reads the standard input
//! the tool gave the shell — and neither do the other three surveyed
//! harnesses, which spawn with stdin ignored or `/dev/null`. The stand-in
//! harness is therefore asked for `stdinFromAgent` here (see `write_harness`
//! in `common/takeover_session.rs`), which drops that one redirection so the
//! command reads the pipe the keeper gave it. What that makes observable is
//! the **path**: `ah agent send-keys` → the recorder's control socket → the
//! monitor task → the manager → the keeper's descriptor, which is
//! harness-independent. What it does **not** claim is that typing at a real
//! Claude Code command's `eval`-level `/dev/null` would unblock it; for a
//! command spawned that way `send-keys` reaches the taken-over shell, not the
//! program under it, and the useful keys are the ones with a signal behind
//! them (`--ctrl-c`) or a terminal under them (a harness that gives the
//! command a PTY, covered by `ah-agents`'
//! `test_a_takeover_on_a_terminal_starts_the_screen_where_the_agent_s_view_ended`).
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
        // `ah agent <verb> …` — the verb and the flags are what must exist;
        // the id and any text argument are values.
        let verb = argv.get(2).cloned().unwrap_or_default();
        named.insert(verb.clone());
        let flags: Vec<&str> =
            argv.iter().filter(|word| word.starts_with("--")).map(String::as_str).collect();
        let mut help = Command::new(env!("CARGO_BIN_EXE_ah"));
        help.args(["agent", &verb]).args(&flags).arg("--help").stdin(Stdio::null());
        let output = help.reliable_output().expect("run ah --help");
        assert!(
            output.status.success(),
            "`ah agent {verb} {flags:?} --help` must be accepted — the block or a follow-up \
             names it: {}\n{}",
            String::from_utf8_lossy(&output.stderr),
            argv.join(" ")
        );
    }
    for verb in ["pty-snapshot", "send-keys", "kill", "list-background"] {
        assert!(
            named.contains(verb),
            "the block and the follow-ups name `ah agent {verb}`: {named:?}"
        );
    }
}
