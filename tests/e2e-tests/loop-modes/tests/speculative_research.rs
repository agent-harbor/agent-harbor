// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real speculative fan-out, pruned by a real answer, read off the daemon.
//!
//! ## Why this suite and not only the unit tests
//!
//! `ah-lib/tests/speculative-research.test.ts` pins what the loop ASKS the
//! daemon to do when the answer arrives: cancel the excluded sessions, re-aim
//! the kept one, never launch a queued excluded direction. That is the lowest
//! meaningful layer, and it is not coverage for "pruning releases the
//! resources", because the resources are not the loop's. A session's workspace
//! is provisioned by the daemon's executor (`ah branch create`), held by it
//! after the agent's turn ends, and released only when a lifecycle action runs
//! its cleanup. A loop that called `cancelSession` on a daemon whose cancel
//! path forgot the workspace would pass every unit test and leave three git
//! worktrees behind.
//!
//! So this case drives the REAL `ah exec speculate` against the real private
//! daemon, with Claude really researching each direction in its own git
//! worktree, answers the question over the REST API while the loop waits, and
//! then reads what is left from the daemon — session rows over
//! `GET /api/v1/sessions/{id}`, each session's workspace from the mount path
//! the daemon recorded for it, the repository's own worktree list, and the
//! kernel's process table for what is still running in each worktree — never
//! from the loop's output. Only the LLM provider is mocked, by `llm-api-proxy
//! test-server` loaded with `speculative-research.yaml`.

use ah_process_output::ReliableOutput;
use loop_modes_e2e::{LoopModeTest, Seam};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Skip — loudly — when `ah`, the agent CLI or the mock provider is absent.
///
/// Recorded rather than printed, for the reason `loop_modes.rs` gives: a skip
/// that only reaches stderr is invisible to `just test-results`.
macro_rules! require_agent {
    ($agent:expr, $seam:expr) => {
        if let Some(unavailable) = loop_modes_e2e::unavailable_for($agent, $seam) {
            ci_skip_tracker::record_skipped_test(
                concat!(module_path!(), "::", line!()),
                &unavailable.reason(),
            );
            return Default::default();
        }
    };
}

/// The question, and the three directions it might open.
const QUESTION: &str = "Who is the habit tracker for?";
const DIRECTIONS: [(&str, &str); 3] = [
    ("solo", "Individuals tracking their own habits"),
    ("team", "Small teams sharing goals"),
    ("family", "Families with children"),
];
/// What the user answers.
const CHOSEN: &str = "team";

/// How long a single real-agent phase may take on a loaded machine.
const PHASE_TIMEOUT: Duration = Duration::from_secs(240);

/// Poll `probe` until it yields a value or `timeout` passes.
fn wait_for<T>(
    what: &str,
    timeout: Duration,
    mut probe: impl FnMut() -> Option<T>,
    diagnostics: impl Fn() -> String,
) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {timeout:?} waiting for {what}\n{}",
            diagnostics()
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The repository's own list of worktrees, which is where a held git-worktree
/// workspace lives regardless of what any Agent Harbor record says.
fn git_worktrees(workspace: &Path) -> Vec<PathBuf> {
    let output = std::process::Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(workspace)
        .reliable_output()
        .expect("run git worktree list");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path)))
        .collect()
}

/// Every file under `root`, two levels deep, for a failure message.
fn list_tree(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            for inner in std::fs::read_dir(&path).into_iter().flatten().flatten() {
                found.push(inner.path().display().to_string());
            }
        } else {
            found.push(path.display().to_string());
        }
    }
    found.sort();
    found
}

/// Every process whose working directory is `dir` or below it, as
/// `pid: command line`.
///
/// Read off `/proc` rather than off any Agent Harbor record, for the reason the
/// worktree list is: the question is whether research is still RUNNING in an
/// excluded direction's workspace, and only the kernel answers that. A
/// directory that has been deleted under a process still shows as its cwd,
/// with ` (deleted)` appended, so a process that outlived its worktree is
/// found too. Linux only, like the hermetic fence this suite runs in.
fn processes_working_in(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().filter(|pid| pid.bytes().all(|b| b.is_ascii_digit())) else {
            continue;
        };
        let Ok(cwd) = std::fs::read_link(entry.path().join("cwd")) else {
            continue;
        };
        let cwd = cwd.to_string_lossy();
        let cwd = Path::new(cwd.strip_suffix(" (deleted)").unwrap_or(&cwd));
        if cwd.starts_with(dir) {
            let cmdline = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
            let cmdline = String::from_utf8_lossy(&cmdline).replace('\0', " ");
            found.push(format!("{pid}: {}", cmdline.trim()));
        }
    }
    found
}

fn canonical(path: &str) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))
}

/// A real campaign speculating across three directions, answered mid-run,
/// leaves one direction's session alive and no workspace held for the other
/// two, read off the daemon rather than off the loop's own bookkeeping.
///
/// While the question is pending, the request carries the three directions and
/// the session exploring each; every session runs in a git worktree of its own
/// that the daemon provisioned, and each records findings only there. The test
/// answers `team` over REST while the loop waits — after `team`'s turn has
/// ended, but while the other two are still mid-turn, each running a command
/// in its worktree. After the loop returns, the two excluded sessions are
/// cancelled and gone from the task's session ledger, the daemon reports them
/// cancelled if it reports them at all, no process is left running in their
/// worktrees, and the worktrees are gone from the disk and from the
/// repository's worktree list, while the `team` direction is still alive on
/// the daemon — its explorer not cancelled, and the session continuing it under
/// the narrowed brief working in the same worktree, which is still held — and
/// Claude really received the narrowed brief and acted on it there. The request still records every direction's
/// session and what the answer did to it, although two of those sessions no
/// longer exist. Fails if pruning holds in the loop body and not in the
/// substrate that owns the resources.
///
/// @tag fanout
/// @tag e2e
/// @spec specs/Design-First-Product-Development.md
#[test]
fn test_a_real_fan_out_prunes_to_the_answered_direction_and_releases_the_rest() {
    require_agent!("claude", Seam::SessionEdit);
    let t =
        LoopModeTest::new("claude", "speculative-research.yaml").expect("prepare loop-mode test");
    t.commit_workspace_baseline().expect("commit the workspace baseline");

    let mut args: Vec<String> = [
        "exec",
        "speculate",
        "--agent",
        "claude",
        "--working-copy",
        "worktree",
        "--max-concurrent",
        "3",
        "--poll-ms",
        "250",
        "--question",
        QUESTION,
    ]
    .iter()
    .map(|arg| (*arg).to_string())
    .collect();
    for (id, label) in DIRECTIONS {
        args.push("--answer".into());
        args.push(format!("{id}={label}"));
    }
    args.push("A habit tracker people actually keep using".into());
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    let (mut run, stdout_path, stderr_path) =
        t.spawn_ah_with_env(&borrowed, &[]).expect("start the speculating loop");

    let output = || {
        format!(
            "--- ah stdout ---\n{}\n--- ah stderr ---\n{}\n--- provider log ---\n{}",
            std::fs::read_to_string(&stdout_path).unwrap_or_default(),
            std::fs::read_to_string(&stderr_path).unwrap_or_default(),
            t.provider_log()
        )
    };

    // --- While the user thinks ------------------------------------------------
    // The workflow task, and the question it raised.
    let task_id = wait_for(
        "the workflow task",
        PHASE_TIMEOUT,
        || t.try_workflow_tasks().ok()?.first().map(|task| task.id.clone()),
        output,
    );
    let pending = wait_for(
        "the question's exploration to name a session per direction",
        PHASE_TIMEOUT,
        || {
            let (_, list) = t.rest_get(&format!("/tasks/{task_id}/feedback")).ok()?;
            let request = list["items"].as_array()?.first()?.clone();
            let answers = request["exploration"]["answers"].as_array()?;
            (answers.len() == DIRECTIONS.len()
                && answers.iter().all(|a| a["state"] == "exploring" && a["sessionId"].is_string()))
            .then_some(request)
        },
        output,
    );
    let feedback_id = pending["id"].as_str().expect("feedback id").to_string();
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["exploration"]["maxConcurrent"], 3);
    let session_of = |answer: &str| -> String {
        pending["exploration"]["answers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["answer"] == answer)
            .and_then(|a| a["sessionId"].as_str())
            .unwrap_or_else(|| panic!("no session recorded for {answer}: {pending:#}"))
            .to_string()
    };
    let sessions: Vec<(&str, String)> =
        DIRECTIONS.iter().map(|(id, _)| (*id, session_of(id))).collect();

    // Every direction is researched in a workspace of its own that the DAEMON
    // provisioned and holds; the mount path is read off the daemon's own
    // session row. The direction the user will choose has finished its turn —
    // idle, but still holding its worktree. Every other direction is still
    // mid-turn when the answer arrives: its session is running on the daemon,
    // its findings are on disk, and it is running a command in its worktree,
    // which is what pruning has to stop.
    let mut workspaces: Vec<(&str, String, PathBuf)> = Vec::new();
    for (answer, session) in &sessions {
        let kept = *answer == CHOSEN;
        let row = wait_for(
            &format!(
                "the {answer} exploration to {}",
                if kept {
                    "finish its turn"
                } else {
                    "be running its research command"
                }
            ),
            PHASE_TIMEOUT,
            || {
                let (code, row) = t.rest_get(&format!("/sessions/{session}")).ok()?;
                if code != 200 {
                    return None;
                }
                let status = row["status"].as_str().unwrap_or_default();
                if kept {
                    return matches!(status, "completed" | "finished").then_some(row);
                }
                let mount = canonical(row["workspace"]["mountPath"].as_str()?);
                (status == "running"
                    && mount.join(format!("speculation/{answer}.md")).is_file()
                    && processes_working_in(&mount).iter().any(|p| p.contains("tail -f /dev/null")))
                .then_some(row)
            },
            output,
        );
        let mount = row["workspace"]["mountPath"].as_str().expect("mount path").to_string();
        let mount = canonical(&mount);
        assert_ne!(
            mount,
            canonical(&t.workspace().display().to_string()),
            "the {answer} exploration ran in the shared workspace; speculative branches must each \
             hold their own: {row:#}"
        );
        assert_eq!(
            row["workspace"]["snapshotProvider"], "git_worktree",
            "{row:#}"
        );
        workspaces.push((answer, session.clone(), mount));
    }
    let held_before = git_worktrees(t.workspace());
    for (answer, _, mount) in &workspaces {
        assert!(
            mount.is_dir() && held_before.contains(mount),
            "the {answer} exploration's worktree {} is not held before the answer: {held_before:?}",
            mount.display()
        );
        // Isolation is real: each branch holds only its own findings.
        for (other, _) in DIRECTIONS {
            assert_eq!(
                mount.join(format!("speculation/{other}.md")).exists(),
                other == *answer,
                "the {answer} worktree {} and the {other} notes: isolation broken; the worktree \
                 holds {:?}\n{}",
                mount.display(),
                list_tree(mount),
                output()
            );
        }
    }

    // --- The answer ------------------------------------------------------------
    let (code, answered) = t
        .rest_post(
            &format!("/tasks/{task_id}/feedback/{feedback_id}/respond"),
            serde_json::json!({ "response": { "selectedOptions": [CHOSEN] } }),
        )
        .expect("answer the question");
    assert_eq!(code, 200, "answering the question: {answered:#}");

    let deadline = Instant::now() + PHASE_TIMEOUT;
    let status = loop {
        if let Some(status) = run.try_wait().expect("poll the loop") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = run.kill();
            panic!("the loop did not settle after the answer\n{}", output());
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    assert!(
        status.success(),
        "the speculating loop failed\n{}",
        output()
    );

    // --- What the daemon is left holding --------------------------------------
    // The request still records every direction's session and what the answer
    // did to it, though two of those sessions no longer exist — and it names
    // the session continuing the kept direction under the narrowed brief.
    let (_, settled) = t
        .rest_get(&format!("/tasks/{task_id}/feedback/{feedback_id}"))
        .expect("read the answered request");
    assert_eq!(settled["status"], "answered", "{settled:#}");
    let kept_record = settled["exploration"]["answers"]
        .as_array()
        .and_then(|answers| answers.iter().find(|a| a["answer"] == CHOSEN))
        .cloned()
        .unwrap_or_default();
    let continuation = kept_record["continuationId"]
        .as_str()
        .unwrap_or_else(|| panic!("the kept direction names no continuation: {settled:#}"))
        .to_string();
    let expected: Vec<serde_json::Value> = sessions
        .iter()
        .map(|(answer, session)| {
            let mut branch = serde_json::json!({
                "answer": answer,
                "sessionId": session,
                "state": if *answer == CHOSEN { "kept" } else { "pruned" },
            });
            if *answer == CHOSEN {
                branch["continuationId"] = serde_json::json!(continuation);
            }
            branch
        })
        .collect();
    assert_eq!(
        settled["exploration"]["answers"],
        serde_json::Value::Array(expected),
        "{settled:#}"
    );

    let held_after = git_worktrees(t.workspace());
    // The daemon's ledger of the task's sessions — what a supervising agent
    // reads to learn what is still part of the run.
    let (_, ledger) = t.rest_get(&format!("/tasks/{task_id}/sessions")).expect("list sessions");
    let in_ledger: Vec<String> = ledger["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|session| session["id"].as_str().map(str::to_string))
        .collect();
    for (answer, session, mount) in &workspaces {
        let (code, row) = t.rest_get(&format!("/sessions/{session}")).expect("read the session");
        if *answer == CHOSEN {
            assert_eq!(
                code, 200,
                "the kept session is gone from the daemon: {row:#}"
            );
            assert!(
                in_ledger.contains(session) && in_ledger.contains(&continuation),
                "the kept direction's sessions must stay in the task's ledger: {ledger:#}"
            );
            let status = row["status"].as_str().unwrap_or_default();
            assert!(
                !matches!(status, "cancelled" | "failed" | "stopped" | "reclaimed"),
                "the kept session must not be pruned, and the daemon says {status}: {row:#}"
            );
            // Its research goes on: the continuation is a live record of the
            // daemon's, working in the very worktree the explorer held, which is
            // still held.
            let (code, cont) =
                t.rest_get(&format!("/sessions/{continuation}")).expect("read the continuation");
            assert_eq!(code, 200, "the continuation is not on the daemon: {cont:#}");
            let cont_status = cont["status"].as_str().unwrap_or_default();
            assert!(
                !matches!(
                    cont_status,
                    "cancelled" | "failed" | "stopped" | "reclaimed"
                ),
                "the kept direction's research must stay alive, and its continuation is \
                 {cont_status}: {cont:#}"
            );
            assert_eq!(
                canonical(cont["workspace"]["mountPath"].as_str().unwrap_or_default()),
                *mount,
                "the continuation must run where the kept explorer's files are: {cont:#}"
            );
            assert!(
                mount.is_dir() && held_after.contains(mount),
                "the kept direction's worktree was released: {} not in {held_after:?}",
                mount.display()
            );
        } else {
            // Cancelled mid-turn and gone from the task's ledger. The daemon
            // may still answer `GET /sessions/{id}` from the session's
            // recording (a dormant inspection of a session whose row is
            // deleted), and if it does, that view must say what happened to
            // it: cancelled, not live.
            assert!(
                !in_ledger.contains(session),
                "the excluded {answer} session is still in the task's ledger: {ledger:#}"
            );
            assert!(
                code == 404 || (row["status"] == "cancelled" && row["liveness"] != "live"),
                "the excluded {answer} session was cancelled mid-turn, and the daemon reports \
                 it as {} / {}: {row:#}",
                row["status"],
                row["liveness"]
            );
            // Its research stopped: nothing runs in its workspace any more —
            // neither the agent nor the command it had started.
            let survivors = processes_working_in(mount);
            assert!(
                survivors.is_empty(),
                "research in the excluded {answer} direction is still running after it was \
                 pruned: {survivors:#?}\n{}",
                output()
            );
            assert!(
                !mount.exists() && !held_after.contains(mount),
                "the excluded {answer} session's worktree {} is still held: {held_after:?}\n{}",
                mount.display(),
                output()
            );
        }
    }

    // The survivor took the narrowed brief: Claude was driven with it, and
    // acted on it in the kept worktree, on top of what the explorer wrote.
    let kept_mount = workspaces
        .iter()
        .find(|(answer, _, _)| *answer == CHOSEN)
        .map(|(_, _, mount)| mount.clone())
        .expect("the kept direction");
    let narrowed = kept_mount.join(format!("speculation/{CHOSEN}.md"));
    wait_for(
        "the kept direction to act on the narrowed brief",
        PHASE_TIMEOUT,
        || {
            std::fs::read_to_string(&narrowed)
                .ok()
                .filter(|notes| notes.contains("Narrowed by the user's answer"))
        },
        output,
    );
    assert!(
        t.upstream_requests().iter().any(|request| request
            .user_texts()
            .iter()
            .any(|text| text.contains("They ruled out:")
                && text.contains("Individuals tracking their own habits")
                && text.contains("Families with children"))),
        "the narrowed brief naming the ruled-out directions never reached the provider\n{}",
        output()
    );

    t.assert_only_the_named_agent_spoke();
}
