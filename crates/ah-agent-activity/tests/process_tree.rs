// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 process-tree signals (Live-Upgrades.md § Generic signals): the
//! command relays under the supervisor's main child are the agent's tool
//! executions, and the supervisor's other children are background work.
//!
//! The listings are written by hand in the shape `ah <agent>` runs today
//! (§ Process Model Today): supervisor → inner launcher → proxy → agent, the
//! agent's relays below it, a relay's keeper and command below the relay, and
//! keepers or `setsid` jobs the supervisor adopted. The runner's real reader is
//! exercised end to end in ah-tui.

use ah_agent_activity::{
    ActivityTracker, Observability, ProcessTreeObserver, Signal, TreeProcess, is_safe_checkpoint,
};

const SUPERVISOR: u32 = 100;

fn process(pid: u32, ppid: u32, start: u64, argv: &[&str]) -> TreeProcess {
    TreeProcess {
        pid,
        ppid,
        start,
        relay: argv.first().is_some_and(|program| program.ends_with("ah-command-relay")),
        in_place: false,
        argv: argv.iter().map(|arg| arg.to_string()).collect(),
        cwd: Some("/work".to_string()),
    }
}

/// The tree with the agent idle: launcher, proxy, agent.
fn idle_tree() -> Vec<TreeProcess> {
    vec![
        process(101, SUPERVISOR, 10, &["ah", "claude", "--no-record"]),
        process(102, 101, 11, &["llm-api-proxy", "raw-tls-mitm-launch"]),
        process(103, 102, 12, &["claude"]),
    ]
}

fn relay(pid: u32, ppid: u32, start: u64, command: &[&str]) -> TreeProcess {
    let mut argv = vec![
        "/nix/store/x/bin/ah-command-relay",
        "--exec",
        "/bin/sh",
        "--",
    ];
    argv.extend_from_slice(command);
    process(pid, ppid, start, &argv)
}

fn tool_ids(signals: &[Signal]) -> (Vec<String>, Vec<String>) {
    let mut started = Vec::new();
    let mut finished = Vec::new();
    for signal in signals {
        match signal {
            Signal::ToolStarted { id, .. } => started.push(id.clone()),
            Signal::ToolFinished { id } => finished.push(id.clone()),
            _ => {}
        }
    }
    (started, finished)
}

/// A relay the agent spawned is a tool execution from the listing that shows
/// it until the listing that no longer does; the relay's keeper and command
/// below it are the same execution, not more.
#[test]
fn a_relay_under_the_agent_is_one_tool_execution_until_it_ends() {
    let mut observer = ProcessTreeObserver::new(SUPERVISOR);
    assert!(
        observer.observe(&idle_tree()).is_empty(),
        "an idle agent runs nothing"
    );

    let mut running = idle_tree();
    running.push(relay(110, 103, 20, &["sh", "-c", "cargo test"]));
    running.push(relay(111, 110, 21, &["sh", "-c", "cargo test"]));
    running.push(process(112, 111, 22, &["sh", "-c", "cargo test"]));
    let started = observer.observe(&running);
    assert_eq!(
        started,
        vec![Signal::ToolStarted {
            id: "relay:110:20".to_string(),
            command: "sh -c cargo test".to_string(),
        }]
    );
    assert!(
        observer.observe(&running).is_empty(),
        "an unchanged listing changes nothing"
    );

    let finished = observer.observe(&idle_tree());
    assert_eq!(
        tool_ids(&finished),
        (vec![], vec!["relay:110:20".to_string()])
    );
}

/// A relay whose command was taken over leaves its keeper with the
/// supervisor: the tool execution ends and the keeper is background work.
#[test]
fn a_keeper_the_supervisor_adopted_is_background_not_a_tool() {
    let mut observer = ProcessTreeObserver::new(SUPERVISOR);
    let mut running = idle_tree();
    running.push(relay(110, 103, 20, &["sleep", "600"]));
    running.push(relay(111, 110, 21, &["sleep", "600"]));
    observer.observe(&running);

    let mut taken_over = idle_tree();
    taken_over.push(relay(111, SUPERVISOR, 21, &["sleep", "600"]));
    let signals = observer.observe(&taken_over);
    assert_eq!(
        signals,
        vec![
            Signal::ToolFinished {
                id: "relay:110:20".to_string()
            },
            Signal::BackgroundStarted {
                pid: 111,
                command: "sleep 600".to_string(),
                cwd: Some("/work".to_string()),
            },
        ]
    );

    let ended = observer.observe(&idle_tree());
    assert_eq!(ended, vec![Signal::BackgroundEnded { pid: 111 }]);
}

/// A `setsid` job the agent detached is adopted by the supervisor and is
/// background; the main child (the oldest) is never background, whatever
/// order the listing comes in.
#[test]
fn a_detached_job_is_background_and_the_main_child_is_not() {
    let mut observer = ProcessTreeObserver::new(SUPERVISOR);
    let mut tree = vec![process(120, SUPERVISOR, 30, &["nohup", "./serve.sh"])];
    tree.extend(idle_tree());
    let signals = observer.observe(&tree);
    assert_eq!(
        signals,
        vec![Signal::BackgroundStarted {
            pid: 120,
            command: "nohup ./serve.sh".to_string(),
            cwd: Some("/work".to_string()),
        }]
    );
}

/// A relay outside the main child's tree (under an adopted job) is that job's
/// business, not a tool the agent waits on; a non-relay child of the agent is
/// no tool execution either.
#[test]
fn only_relays_under_the_main_child_are_tool_executions() {
    let mut observer = ProcessTreeObserver::new(SUPERVISOR);
    let mut tree = idle_tree();
    tree.push(process(120, SUPERVISOR, 30, &["nohup", "./serve.sh"]));
    tree.push(relay(121, 120, 31, &["make"]));
    tree.push(process(
        130,
        103,
        32,
        &["zsh", "-c", "until grep -q done log; do sleep 5; done"],
    ));
    let (started, _) = tool_ids(&observer.observe(&tree));
    assert!(started.is_empty(), "{started:?}");
}

/// A recycled pid is a new process: a listing whose relay has the same pid
/// and a later start ends one execution and starts another.
#[test]
fn a_recycled_pid_is_a_new_tool_execution() {
    let mut observer = ProcessTreeObserver::new(SUPERVISOR);
    let mut first = idle_tree();
    first.push(relay(110, 103, 20, &["ls"]));
    observer.observe(&first);

    let mut second = idle_tree();
    second.push(relay(110, 103, 40, &["pwd"]));
    let (started, finished) = tool_ids(&observer.observe(&second));
    assert_eq!(started, vec!["relay:110:40".to_string()]);
    assert_eq!(finished, vec!["relay:110:20".to_string()]);
}

/// Fed to the tracker, a running relay blocks the checkpoint and its end
/// releases it (LU-AREQ8: `tool_executions = ∅`).
#[test]
fn a_running_relay_blocks_the_checkpoint() {
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::Parked(ah_agent_activity::ParkKind::TurnEnded));
    tracker.apply(Signal::Screen(ah_agent_activity::Ui::IdlePrompt));
    assert!(
        is_safe_checkpoint(tracker.record()),
        "the turn ended with nothing running"
    );

    let mut observer = ProcessTreeObserver::new(SUPERVISOR);
    let mut running = idle_tree();
    running.push(relay(110, 103, 20, &["sleep", "30"]));
    for signal in observer.observe(&running) {
        tracker.apply(signal);
    }
    assert!(
        !is_safe_checkpoint(tracker.record()),
        "a running relay is a pending tool"
    );

    for signal in observer.observe(&idle_tree()) {
        tracker.apply(signal);
    }
    assert!(is_safe_checkpoint(tracker.record()));
}

/// The supervisor reaps its main child as soon as it exits, while processes
/// it adopted still run (its teardown grace). The main child stays the one
/// first seen: no adopted job is promoted to it, so a job does not leave the
/// background and relays under it never become tool executions.
#[test]
fn an_adopted_job_is_not_promoted_when_the_main_child_exits() {
    let mut observer = ProcessTreeObserver::new(SUPERVISOR);
    let mut tree = idle_tree();
    tree.push(process(120, SUPERVISOR, 30, &["nohup", "./serve.sh"]));
    observer.observe(&tree);

    let after_exit = vec![
        process(120, SUPERVISOR, 30, &["nohup", "./serve.sh"]),
        relay(121, 120, 31, &["make"]),
    ];
    let signals = observer.observe(&after_exit);
    assert!(
        signals.is_empty(),
        "the job stays background and its relay is no tool: {signals:?}"
    );
}

/// A relay is recognised by its argv, `<relay> --exec <program> -- <argv…>`,
/// with the session's own relay path first: not by the executable link,
/// which reads `… (deleted)` once the binary was replaced by an upgrade.
#[test]
fn a_relay_is_recognised_by_its_argv() {
    let relay = "/nix/store/x/bin/ah-command-relay";
    let argv = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    assert!(ah_agent_activity::is_relay_argv(
        &argv(&[relay, "--exec", "/bin/sh", "--", "sh", "-c", "make"]),
        relay
    ));
    assert!(
        !ah_agent_activity::is_relay_argv(
            &argv(&["/other/ah-command-relay", "--exec", "/bin/sh", "--", "sh"]),
            relay
        ),
        "another relay binary is not this session's"
    );
    assert!(!ah_agent_activity::is_relay_argv(
        &argv(&[relay, "--help"]),
        relay
    ));
    assert!(
        !ah_agent_activity::is_relay_argv(&argv(&[relay, "--exec", "/bin/sh"]), relay),
        "no separator, no command"
    );
}

/// The Linux reader lists a real tree under a stand-in supervisor: its main
/// child (started first) runs a command of its own, and the supervisor's
/// second child stands for a job it adopted. The reader gives each process's
/// parent and argv, and the observer reads the second child as background and
/// pins the first as the main child.
#[cfg(target_os = "linux")]
#[test]
fn list_descendants_reads_a_real_tree() {
    use std::os::unix::process::CommandExt;

    let mut supervisor = std::process::Command::new("sh")
        .arg("-c")
        .arg("sh -c 'sleep 31 & wait' & sleep 0.3; sleep 30 & wait")
        .process_group(0)
        .spawn()
        .expect("start the stand-in supervisor");
    let supervisor_pid = supervisor.id();
    // Every process of this test is in the supervisor's group; the guard ends
    // the group (only it) whatever the test's outcome.
    struct Group(u32);
    impl Drop for Group {
        fn drop(&mut self) {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", "--", &format!("-{}", self.0)])
                .status();
        }
    }
    let _group = Group(supervisor_pid);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let has = |listing: &[TreeProcess], argv: &str| {
        listing.iter().find(|process| process.argv.join(" ") == argv).cloned()
    };
    let listing = loop {
        let listing =
            ah_agent_activity::list_descendants(supervisor_pid, None).expect("supervisor lives");
        if has(&listing, "sleep 31").is_some() && has(&listing, "sleep 30").is_some() {
            break listing;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the tree never formed: {listing:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    let main = has(&listing, "sh -c sleep 31 & wait").expect("the main child");
    assert_eq!(main.ppid, supervisor_pid);
    assert_eq!(
        has(&listing, "sleep 31").expect("its command").ppid,
        main.pid
    );
    assert_eq!(
        has(&listing, "sleep 30").expect("the job").ppid,
        supervisor_pid
    );
    assert!(
        listing.iter().all(|process| !process.relay),
        "no relay program was named"
    );

    let mut observer = ProcessTreeObserver::new(supervisor_pid);
    let background: Vec<_> = observer
        .observe(&listing)
        .into_iter()
        .filter_map(|signal| match signal {
            Signal::BackgroundStarted { command, .. } => Some(command),
            _ => None,
        })
        .collect();
    assert_eq!(background, vec!["sleep 30".to_string()]);

    let _ = supervisor.kill();
    let _ = supervisor.wait();
    assert!(
        ah_agent_activity::list_descendants(supervisor_pid, None).is_none(),
        "a supervisor that is gone has no listing, not an empty one"
    );
}

/// A command the relay ran in its own place (issue
/// `2026-11-08-a-command-the-relay-runs-in-place-is-invisible-to-the-activity-record`):
/// its argv is the command's, so only the marker in its exec-time environment
/// says it is a tool execution.
fn in_place(pid: u32, ppid: u32, start: u64, command: &[&str]) -> TreeProcess {
    TreeProcess {
        in_place: true,
        ..process(pid, ppid, start, command)
    }
}

#[test]
fn a_command_run_in_place_is_a_tool_execution() {
    let mut observer = ProcessTreeObserver::new(SUPERVISOR);
    observer.observe(&idle_tree());
    let mut tree = idle_tree();
    tree.push(in_place(120, 103, 30, &["make", "test"]));
    // The command's own children carry the marker too and are inside it.
    tree.push(in_place(121, 120, 31, &["cc", "-c", "x.c"]));
    let signals = observer.observe(&tree);
    let (started, finished) = tool_ids(&signals);
    assert_eq!(
        started,
        vec!["relay:120:30".to_string()],
        "one tool, not two"
    );
    assert!(finished.is_empty());
    assert!(signals.iter().any(|signal| matches!(
        signal,
        Signal::ToolStarted { command, .. } if command == "make test"
    )));

    let (_, finished) = tool_ids(&observer.observe(&idle_tree()));
    assert_eq!(finished, vec!["relay:120:30".to_string()]);
}

/// The checkpoint is held while the command runs, and a job it left behind
/// (adopted by the supervisor) is background, not a tool.
#[test]
fn a_command_run_in_place_holds_the_checkpoint_and_its_orphan_is_background() {
    let mut observer = ProcessTreeObserver::new(SUPERVISOR);
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::Screen(ah_agent_activity::Ui::IdlePrompt));
    tracker.apply(Signal::Parked(ah_agent_activity::ParkKind::TurnEnded));
    observer.observe(&idle_tree());
    let mut tree = idle_tree();
    tree.push(in_place(120, 103, 30, &["tail", "-f", "log"]));
    for signal in observer.observe(&tree) {
        tracker.apply(signal);
    }
    assert!(
        !is_safe_checkpoint(tracker.record()),
        "a tool execution blocks"
    );

    // The command ends and a job it started stays, adopted by the supervisor.
    let mut after = idle_tree();
    after.push(in_place(130, SUPERVISOR, 40, &["sleep", "600"]));
    let signals = observer.observe(&after);
    let (started, _) = tool_ids(&signals);
    assert!(
        started.is_empty(),
        "an adopted process is not a tool execution"
    );
    assert!(
        signals
            .iter()
            .any(|signal| matches!(signal, Signal::BackgroundStarted { pid: 130, .. }))
    );
    for signal in signals {
        tracker.apply(signal);
    }
    assert!(
        is_safe_checkpoint(tracker.record()),
        "background work does not block"
    );
}

/// The Linux reader sees the marker in a real process's exec-time environment.
#[cfg(target_os = "linux")]
#[test]
fn the_reader_sees_the_in_place_marker_of_a_real_process() {
    use std::process::{Command, Stdio};
    let me = std::process::id();
    let spawn = |marked: bool| {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if marked {
            command.env(ah_agent_activity::IN_PLACE_ENV, "1");
        }
        command.spawn().expect("a shell starts")
    };
    let (mut marked, mut plain) = (spawn(true), spawn(false));
    let listing =
        ah_agent_activity::list_descendants(me, None).expect("the test process is listed");
    let find = |pid: u32| {
        listing
            .iter()
            .find(|process| process.pid == pid)
            .map(|process| process.in_place)
    };
    let result = (find(marked.id()), find(plain.id()));
    let _ = marked.kill();
    let _ = plain.kill();
    let _ = marked.wait();
    let _ = plain.wait();
    assert_eq!(result, (Some(true), Some(false)));
}
