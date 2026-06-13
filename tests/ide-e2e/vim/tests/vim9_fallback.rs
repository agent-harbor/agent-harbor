// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ah daemon serve` (the production daemon this harness drives) is currently
// Unix-only (`crates/ah-cli/src/daemon.rs` gates `run_serve` on `#[cfg(unix)]`),
// so this real-daemon-backed e2e suite cannot run on Windows yet. Remove this
// gate once the daemon serve path is ported to Windows.
#![cfg(unix)]

mod support {
    pub mod vim9_host;
}

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ide_e2e_harness::ScenarioHarness;
use ide_e2e_harness::host::EditorHost;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;

use support::vim9_host::Vim9Host;

const SINGLE_TASK_ASSERTION_ID: &str = "ide-task-single-001";
const SINGLE_TASK_TITLE: &str = "Implement greeting helper";
const EXPECTED_FILE: &str = "src/lib.rs";
const THEME_PATH: &str = "src/theme.ts";
const SHARED_PATH: &str = "src/shared.ts";
const DELETED_PATH: &str = "src/removed.ts";
const TREE_NESTED_PATH: &str = "src/tree/nested.ts";
const BASE_THEME: &str = "export const color = \"base\";\n";
const BRANCH_A_THEME: &str = "export const color = \"blue\";\n";
const BRANCH_B_THEME: &str = "export const color = \"green\";\nexport const size = \"compact\";\n";
const SHARED_CONTENT: &str = "export const shared = true;\n";
const BRANCH_A_DELETED: &str = "export const removed = \"branch-a\";\n";
const BRANCH_A_TREE: &str = "export const nested = \"branch-a\";\n";
static WORKSPACE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn scenario_vim9_single_task() -> Result<()> {
    ensure_vim9_requirements()?;
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("single-task-impl-then-review.yaml")).await?;
    harness.health_check().await?;

    let posted = post_single_task(&harness).await?;
    // The AgentHarbor executor keeps draining sub-agent fan-out (reviewer /
    // supervisor child sessions wrapping their events into the parent/selected
    // session) into the daemon history for a while after the manager session
    // flips to "completed". The terminal status and the "Review approved" /
    // "Supervisor marked" snippets land before that drain finishes, so a single
    // capture can pin the panel's `timelineEventCount` to a transient mid-drain
    // value (e.g. 51) while the daemon's selected-session `total_count` keeps
    // climbing to its settled value (e.g. 55). Re-drive the Vim panel until its
    // `timelineEventCount` matches the (separately settled) daemon history of
    // the selected session, mirroring the Emacs `scenario_single_task`
    // convergence loop. Either side can momentarily lead the other; once the
    // daemon truly quiesces and the panel has re-polled, both agree.
    let convergence_deadline = Instant::now() + Duration::from_secs(180);
    let (state, daemon) = loop {
        let daemon = all_task_history(&harness, &posted.task_id).await?;
        let state = run_vim9_json(
        &harness,
        &format!(
            r#"
call agent_harbor#setup({{
      \ 'daemon': {{'probe_timeout_ms': 1000}},
      \ 'panel': {{'history_limit': 200, 'mode': 'popup'}},
      \ }})
call agent_harbor#open()
let task_id = {task_id_json}
let expected_file = {file_json}
let g:agent_harbor_workspace_root = {workspace_json}
let reached = 0
let final_state = {{}}
" Wait for the focused task to reach its terminal frame with the expected
" snippets present, then keep polling until `timelineEventCount` stops growing
" for a few consecutive ticks so the captured snapshot reflects the settled
" selected-session history (the outer Rust loop re-runs us if the daemon
" advanced again after we exited).
let terminal_seen = 0
let last_count = -1
let stable = 0
let stable_target = 3
let start = reltime()
while reltimefloat(reltime(start)) * 1000 < 30000
  let final_state = agent_harbor#select_task(task_id)
  let timeline_text = join(map(copy(get(final_state, 'timelineCards', [])), 'get(v:val, "text", "")'), "\n")
  if get(get(final_state, 'daemon', {{}}), 'state', '') ==# 'connected'
        \ && get(final_state, 'selectedTaskId', '') ==# task_id
        \ && get(final_state, 'focusedStatus', '') ==# 'completed'
        \ && get(final_state, 'timelineEventCount', 0) > 0
        \ && index(get(final_state, 'daemonDiffModifiedFiles', []), expected_file) >= 0
        \ && timeline_text =~# 'Review approved'
        \ && timeline_text =~# 'Supervisor marked ide-task-single-001'
    let terminal_seen = 1
    let cur_count = get(final_state, 'timelineEventCount', 0)
    if cur_count == last_count
      let stable += 1
    else
      let stable = 0
    endif
    let last_count = cur_count
    if stable >= stable_target
      let reached = 1
      break
    endif
  endif
  sleep 200m
endwhile
" Only fail outright if the terminal frame never appeared; if we reached the
" completed/snippets frame but the count had not yet plateaued, write the best
" state and let the outer Rust convergence loop re-settle the daemon and re-run.
if !terminal_seen
  throw 'timed out waiting for Vim 9 panel state: ' .. json_encode(final_state)
endif
let reveal = agent_harbor#reveal_file(expected_file)
call agent_harbor#toggle_accordion()
let collapsed_state = agent_harbor#side_panel_state()
call agent_harbor#toggle_accordion()
let unsupported = {{
      \ 'newTask': agent_harbor#new_task(),
      \ 'reply': agent_harbor#reply('hello from Vim 9'),
      \ 'voice': agent_harbor#voice('start'),
      \ 'messages': execute('messages'),
      \ }}
let payload = {{'state': final_state, 'collapsedState': collapsed_state, 'reveal': reveal, 'unsupported': unsupported}}
call writefile([json_encode(payload)], g:agent_harbor_json_output_file)
qa!
"#,
            task_id_json = serde_json::to_string(&posted.task_id)?,
            file_json = serde_json::to_string(EXPECTED_FILE)?,
            workspace_json = serde_json::to_string(&posted.workspace)?,
        ),
        "vim9-single-task.vim",
        )
        .await?;
        let ui_count = state["state"]["timelineEventCount"].as_u64();
        let selected_session_id = state["state"]["selectedSessionId"].as_str();
        let selected_events = daemon.selected_session_events(selected_session_id) as u64;
        if ui_count == Some(selected_events) || Instant::now() >= convergence_deadline {
            break (state, daemon);
        }
    };

    let ui = &state["state"];
    let daemon_diff_files = task_diff_files(&harness, &posted.task_id).await?;
    let daemon_session_ids: HashSet<_> = daemon.session_ids.iter().cloned().collect();
    let cards = ui["timelineCards"].as_array().context("timelineCards should be an array")?;
    let timeline_text = cards
        .iter()
        .filter_map(|card| card["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");

    assert_eq!(ui["daemon"]["state"], "connected", "daemon state: {ui}");
    assert_eq!(
        ui["daemon"]["endpoint"].as_str(),
        Some(harness.daemon_base_url()),
        "Vim 9 shim should discover harness daemon through PID file: {ui}"
    );
    assert_eq!(
        ui["selectedTaskId"].as_str(),
        Some(posted.task_id.as_str()),
        "selected task should be the daemon task id: {ui}"
    );
    assert!(
        ui["focusedTitle"].as_str().unwrap_or_default().contains(SINGLE_TASK_TITLE),
        "focused title should come from daemon labels: {ui}"
    );
    assert_eq!(ui["focusedStatus"], "completed", "focused status: {ui}");
    let selected_session_id = ui["selectedSessionId"].as_str();
    let selected_session_events = daemon.selected_session_events(selected_session_id);
    assert_eq!(
        ui["timelineEventCount"].as_u64(),
        Some(selected_session_events as u64),
        "timeline count should match the daemon history of the selected session \
         {selected_session_id:?} (the focused stream the sidebar renders), not the \
         sum across sibling sub-agent sessions: {ui}, daemon={daemon:?}"
    );
    assert!(
        cards.iter().all(|card| card["sessionId"]
            .as_str()
            .is_some_and(|id| daemon_session_ids.contains(id))),
        "timeline cards should belong to daemon sessions: {ui}, daemon={daemon:?}"
    );
    for expected_status in &daemon.statuses {
        assert!(
            timeline_text.contains(&format!("Status: {expected_status}")),
            "Vim 9 timeline should mirror daemon status {expected_status}: {ui}"
        );
    }
    for snippet in [
        "src/lib.rs",
        "Review approved",
        "Supervisor marked ide-task-single-001",
    ] {
        assert!(
            timeline_text.contains(snippet) && daemon.decoded_text.contains(snippet),
            "timeline should include daemon snippet {snippet:?}: {ui}, daemon={daemon:?}"
        );
    }
    for file in &daemon_diff_files {
        assert!(
            ui["modifiedFiles"]
                .as_array()
                .context("modifiedFiles should be an array")?
                .iter()
                .any(|rendered| rendered.as_str() == Some(file.as_str())),
            "Vim 9 modified files should include daemon diff file {file}: {ui}"
        );
        assert!(
            ui["daemonDiffModifiedFiles"]
                .as_array()
                .context("daemonDiffModifiedFiles should be an array")?
                .iter()
                .any(|rendered| rendered.as_str() == Some(file.as_str())),
            "Vim 9 daemon diff files should include {file}: {ui}"
        );
    }
    assert_eq!(
        state["reveal"]["sha256"].as_str(),
        Some(
            sha256_hex(state["reveal"]["content"].as_str().unwrap_or_default().as_bytes()).as_str()
        ),
        "Vim reveal should return stable content hash evidence: {state}"
    );
    let daemon_workspace_bytes = std::fs::read(Path::new(&posted.workspace).join(EXPECTED_FILE))
        .with_context(|| format!("reading daemon workspace file {EXPECTED_FILE}"))?;
    assert_eq!(
        state["reveal"]["sha256"].as_str(),
        Some(sha256_hex(&daemon_workspace_bytes).as_str()),
        "Vim reveal hash should match daemon workspace bytes: {state}"
    );
    assert!(
        state["reveal"]["file"].as_str().unwrap_or_default().ends_with(EXPECTED_FILE),
        "file reveal should open the daemon-selected modified path: {state}"
    );
    assert!(
        vim_truthy(&state["collapsedState"]["accordionCollapsed"]),
        "accordion toggle should render the collapsed Vim 9 state: {state}"
    );
    assert_eq!(
        state["collapsedState"]["selectedTaskId"].as_str(),
        Some(posted.task_id.as_str()),
        "collapsed accordion should preserve the selected daemon task: {state}"
    );
    assert_eq!(
        state["unsupported"]["newTask"], false,
        "new task should be a non-crashing unsupported Vim 9 write path: {state}"
    );
    assert_eq!(
        state["unsupported"]["reply"], false,
        "reply should be a non-crashing unsupported Vim 9 write path: {state}"
    );
    assert_eq!(
        state["unsupported"]["voice"], false,
        "voice should be a non-crashing unsupported Vim 9 write path: {state}"
    );
    let unsupported_messages = state["unsupported"]["messages"].as_str().unwrap_or_default();
    for feature in ["task entry", "reply input", "voice input"] {
        assert!(
            unsupported_messages.contains("read-only")
                && unsupported_messages.contains(feature)
                && unsupported_messages.contains("Neovim only"),
            "unsupported write path should report a clear Vim 9 fallback message for {feature}: {state}"
        );
    }

    assert_remote_expr_host_reads_vim9_panel(&harness, &posted.task_id).await?;

    harness.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn scenario_vim9_branch_switch() -> Result<()> {
    ensure_vim9_requirements()?;
    configure_short_socket_dir()?;
    let mut harness =
        ScenarioHarness::start(scenario_path("branch-switch-with-change-manifest.yaml")).await?;
    harness.health_check().await?;

    let setup = setup_branch_pair(&harness, "vim9").await?;
    let daemon_manifest = sandbox_diff(&harness, &setup).await?;
    assert_manifest_mentions_theme(&daemon_manifest)?;
    assert_manifest_contains_kind(&daemon_manifest, DELETED_PATH, &["Deleted", "deleted"])?;

    let state = run_vim9_json(
        &harness,
        &format!(
            r#"
call agent_harbor#setup({{'daemon': {{'probe_timeout_ms': 1000}}, 'workspace': {{'on_switch_modified': 'prompt'}}}})
let g:agent_harbor_prompt_action = 'kill'
call agent_harbor#focus({task_a_json}, {{'branch_id': {branch_a_json}}})
execute 'edit ' .. fnameescape({theme_a_json})
let theme_before = join(getline(1, '$'), "\n") .. "\n"
let dirty = {dirty_json}
call setline(1, split(dirty, "\n"))
if getline('$') ==# ''
  $delete _
endif
setlocal modified
call agent_harbor#focus({task_b_json}, {{'branch_id': {branch_b_json}}})
execute 'edit ' .. fnameescape({theme_b_json})
let theme_after = join(getline(1, '$'), "\n") .. "\n"
let payload = {{
      \ 'themeBefore': theme_before,
      \ 'themeAfter': theme_after,
      \ 'themeFile': expand('%:p'),
      \ 'themeHash': sha256(theme_after),
      \ 'tabCwd': getcwd(),
      \ 'workspace': agent_harbor#workspace_state(),
      \ 'branchBHash': sha256(join(readfile({theme_b_json}), "\n") .. "\n"),
      \ }}
call writefile([json_encode(payload)], g:agent_harbor_json_output_file)
qa!
"#,
            task_a_json = serde_json::to_string(&setup.task_a.task_id)?,
            task_b_json = serde_json::to_string(&setup.task_b.task_id)?,
            branch_a_json = serde_json::to_string(&setup.branch_a.id)?,
            branch_b_json = serde_json::to_string(&setup.branch_b.id)?,
            theme_a_json = serde_json::to_string(&setup.branch_a.root.join(THEME_PATH))?,
            theme_b_json = serde_json::to_string(&setup.branch_b.root.join(THEME_PATH))?,
            dirty_json = serde_json::to_string(
                "export const color = \"dirty-blue\";\nexport const unsaved = true;\n"
            )?,
        ),
        "vim9-branch-switch.vim",
    )
    .await?;

    assert_eq!(
        state["themeBefore"], BRANCH_A_THEME,
        "pre-switch buffer: {state}"
    );
    assert_eq!(
        state["themeAfter"], BRANCH_B_THEME,
        "Vim 9 reroot should show branch B bytes: {state}"
    );
    assert_eq!(
        state["themeFile"].as_str(),
        Some(setup.branch_b.root.join(THEME_PATH).to_string_lossy().as_ref()),
        "theme buffer should visit branch B path: {state}"
    );
    assert_eq!(
        state["themeHash"].as_str(),
        Some(sha256_hex(BRANCH_B_THEME.as_bytes()).as_str()),
        "theme hash should match branch B content: {state}"
    );
    assert_eq!(
        state["branchBHash"], state["themeHash"],
        "Vim-visible branch bytes should match daemon-selected branch file hash: {state}"
    );
    assert_eq!(
        state["tabCwd"].as_str(),
        Some(setup.branch_b.root.to_string_lossy().as_ref()),
        "Vim 9 fallback should cd to branch B root: {state}"
    );
    assert_eq!(
        state["workspace"]["workspace"]["branchId"].as_str(),
        Some(setup.branch_b.id.as_str()),
        "workspace state should use daemon branch id: {state}"
    );
    assert_eq!(
        state["workspace"]["workspace"]["lastRetarget"]["modifiedAction"].as_str(),
        Some("kill"),
        "modified-buffer prompt fallback should apply configured plain-split action: {state}"
    );
    let last_retarget = &state["workspace"]["workspace"]["lastRetarget"];
    assert_eq!(
        last_retarget["fromBranchId"].as_str(),
        daemon_manifest["from_branch_id"].as_str(),
        "reroot state should record daemon manifest source branch: {state}, daemon={daemon_manifest}"
    );
    assert_eq!(
        last_retarget["toBranchId"].as_str(),
        Some(setup.branch_b.id.as_str()),
        "reroot state should record daemon-selected target branch: {state}"
    );
    assert_manifest_mentions_theme(&last_retarget["manifest"])?;
    assert_manifest_contains_kind(
        &last_retarget["manifest"],
        DELETED_PATH,
        &["Deleted", "deleted"],
    )?;
    assert!(
        vim_truthy(&state["workspace"]["prompt"]["visible"]),
        "modified-buffer dialog should be rendered as a plain split fallback: {state}"
    );
    assert!(
        state["workspace"]["prompt"]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("[d] kill buffers"),
        "modified-buffer plain split prompt should render Vim fallback choices: {state}"
    );
    assert!(
        state["workspace"]["prompt"]["bufnr"].as_i64().unwrap_or_default() > 0,
        "modified-buffer plain split prompt should be backed by a Vim buffer: {state}"
    );
    assert!(
        !state["themeAfter"].as_str().unwrap_or_default().contains("blue"),
        "old branch bytes must not remain visible: {state}"
    );

    harness.shutdown().await?;
    Ok(())
}

#[derive(Debug)]
struct PostedTask {
    task_id: String,
    workspace: String,
}

#[derive(Debug)]
struct TaskHistory {
    session_ids: Vec<String>,
    total_events: usize,
    /// Per-session `total_count` from `GET /sessions/<id>/events/history`.
    ///
    /// The sidebar timeline is scoped to the *selected* session (the focused
    /// task's source-of-truth stream), so its `timelineEventCount` must be
    /// compared against that one session's daemon history — never the sum
    /// across sibling sub-agent sessions, which over-counts. See
    /// `specs/Public/Editor-Support/Editor-Support.milestones.org` (M5
    /// `vscode_wdio_single_task_runtime`): "compares the sidebar's selected
    /// stream to GET /api/v1/sessions/<selectedSessionId>/history instead of
    /// over-counting sibling sub-agent histories".
    session_event_counts: std::collections::HashMap<String, usize>,
    statuses: Vec<String>,
    decoded_text: String,
}

impl TaskHistory {
    /// The daemon `total_count` for the session the sidebar has selected.
    /// This is the canonical count the editor's `timelineEventCount` mirrors.
    fn selected_session_events(&self, selected_session_id: Option<&str>) -> usize {
        selected_session_id
            .and_then(|id| self.session_event_counts.get(id).copied())
            .unwrap_or(0)
    }
}

#[derive(Debug)]
struct BranchTask {
    task_id: String,
    session_id: String,
}

#[derive(Debug)]
struct BranchInfo {
    id: String,
    root: PathBuf,
}

#[derive(Debug)]
struct BranchPair {
    task_a: BranchTask,
    task_b: BranchTask,
    branch_a: BranchInfo,
    branch_b: BranchInfo,
}

async fn post_single_task(harness: &ScenarioHarness) -> Result<PostedTask> {
    let repo = repo_root()?;
    let workspace = prepare_single_task_workspace("vim9-single")?;
    let mock_agent =
        resolve_workspace_binary(&repo, "mock-agent", "mock-agent", "AH_MOCK_AGENT_BINARY")?;
    let evidence_dir = harness.evidence_dir().join("vim9-single");
    std::fs::create_dir_all(&evidence_dir)?;
    let body = json!({
        "prompt": "Editor M2 manager kickoff: single task implementation then review",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace,
        "working_copy_mode": "in_place",
        "agents": [{
            "type": "acp",
            "acpStdioLaunchCommand": {
                "binary": mock_agent,
                "args": [
                    "--scenario",
                    harness.scenario_path(),
                    "--disable-follower",
                    "--grace-period-ms",
                    "0",
                    "--log-file",
                    evidence_dir.join("mock-agent.log"),
                    "--log-level",
                    "debug"
                ]
            }
        }],
        "llmProvider": {
            "apiStyle": "anthropic",
            "baseUrl": harness.llm_mock_base_url(),
            "apiKey": "test-key-manager_agent",
            "model": "test-model"
        },
        "taskExecutor": { "engine": "agent-harbor" },
        "labels": {
            "agentHarborTaskId": SINGLE_TASK_ASSERTION_ID,
            "agentHarborTaskTitle": SINGLE_TASK_TITLE,
            "agentHarbor.taskId": SINGLE_TASK_ASSERTION_ID,
            "agentHarbor.taskTitle": SINGLE_TASK_TITLE
        }
    });
    let value = post_json(harness, "/api/v1/tasks", &body).await?;
    Ok(PostedTask {
        task_id: value["task_id"]
            .as_str()
            .context("task response did not include task_id")?
            .to_owned(),
        workspace,
    })
}

async fn all_task_history(harness: &ScenarioHarness, task_id: &str) -> Result<TaskHistory> {
    let client = http_client()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    // The AgentHarbor executor keeps draining sub-agent fan-out (reviewer /
    // supervisor child sessions wrapping their events into the parent session)
    // into the daemon history for a while after the first terminal status, so
    // the per-session `total_count` keeps growing in short bursts. Returning on
    // the first terminal frame would pin the comparison to a transient
    // mid-drain count and race the panel snapshot (which converges on the
    // settled final count). Require the per-session counts to hold steady across
    // a few consecutive polls before treating the history as settled — mirrors
    // the emacs `scenario_single_task` harness rationale.
    const STABLE_POLLS: usize = 3;
    let mut last_counts: Option<std::collections::HashMap<String, usize>> = None;
    let mut stable_polls = 0usize;
    loop {
        let sessions: Value = client
            .get(format!(
                "{}/api/v1/tasks/{task_id}/sessions",
                harness.daemon_base_url()
            ))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let session_ids = sessions["sessions"]
            .as_array()
            .context("task sessions did not contain sessions[]")?
            .iter()
            .filter_map(|session| session["id"].as_str().map(ToOwned::to_owned))
            .collect::<Vec<_>>();
        let mut decoded_text_parts = Vec::new();
        let mut statuses = Vec::new();
        let mut total_events = 0usize;
        let mut session_event_counts = std::collections::HashMap::new();
        let mut terminal = false;
        for session_id in &session_ids {
            let history: Value = client
                .get(format!(
                    "{}/api/v1/sessions/{session_id}/events/history?limit=200",
                    harness.daemon_base_url()
                ))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let session_count = history["total_count"].as_u64().unwrap_or_default() as usize;
            session_event_counts.insert(session_id.clone(), session_count);
            total_events += session_count;
            for event in history["events"].as_array().into_iter().flatten() {
                collect_decoded_text(event, &mut decoded_text_parts);
                if event["type"].as_str() == Some("status") {
                    if let Some(status) = event["status"].as_str() {
                        if !statuses.iter().any(|existing| existing == status) {
                            statuses.push(status.to_owned());
                        }
                        terminal |=
                            matches!(status, "completed" | "failed" | "cancelled" | "stopped");
                    }
                }
            }
        }
        if terminal && last_counts.as_ref() == Some(&session_event_counts) {
            stable_polls += 1;
        } else {
            stable_polls = 0;
        }
        last_counts = Some(session_event_counts.clone());

        let output = TaskHistory {
            session_ids,
            total_events,
            session_event_counts,
            statuses,
            decoded_text: decoded_text_parts.join("\n"),
        };
        if output.total_events > 0 && terminal && stable_polls >= STABLE_POLLS {
            return Ok(output);
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for daemon task history; last={output:?}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn task_diff_files(harness: &ScenarioHarness, task_id: &str) -> Result<Vec<String>> {
    let client = http_client()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let diff: Value = client
            .get(format!(
                "{}/api/v1/tasks/{task_id}/diff",
                harness.daemon_base_url()
            ))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let files = diff_files_from_value(&diff);
        if files.iter().any(|file| file == EXPECTED_FILE) {
            return Ok(files);
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for daemon task diff to include {EXPECTED_FILE}; last={diff}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn diff_files_from_value(diff: &Value) -> Vec<String> {
    let mut files = HashSet::new();
    if let Some(untracked) = diff["untracked_files"].as_array() {
        for file in untracked.iter().filter_map(Value::as_str) {
            files.insert(file.to_owned());
        }
    }
    if let Some(stat) = diff["stat"].as_str() {
        for line in stat.lines() {
            if let Some((path, _rest)) = line.split_once('|') {
                let path = path.trim();
                if !path.is_empty() {
                    files.insert(path.to_owned());
                }
            }
        }
    }
    let mut out = files.into_iter().collect::<Vec<_>>();
    out.sort();
    out
}

fn collect_decoded_text(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.to_owned()),
        Value::Array(items) => {
            if let Some(text) = bytes_to_string(items) {
                out.push(text);
            } else {
                for item in items {
                    collect_decoded_text(item, out);
                }
            }
        }
        Value::Object(map) => {
            for value in map.values() {
                collect_decoded_text(value, out);
            }
        }
        _ => {}
    }
}

fn bytes_to_string(items: &[Value]) -> Option<String> {
    let bytes = items
        .iter()
        .map(|item| item.as_u64().filter(|byte| *byte <= u8::MAX.into()).map(|byte| byte as u8))
        .collect::<Option<Vec<_>>>()?;
    (!bytes.is_empty()).then(|| String::from_utf8(bytes).ok()).flatten()
}

async fn setup_branch_pair(harness: &ScenarioHarness, name: &str) -> Result<BranchPair> {
    let root = prepare_workspace_root(name)?;
    let root_a = root.join("branch-switch-a");
    let root_b = root.join("branch-switch-b");
    seed_workspace(&root_a, BASE_THEME)?;
    seed_workspace(&root_b, BASE_THEME)?;

    let task_a = post_branch_task(harness, "Branch A theme", &root_a).await?;
    let task_b = post_branch_task(harness, "Branch B theme", &root_b).await?;

    let base_a = create_snapshot(harness, &root_a, &task_a.session_id, None, "base-a").await?;
    let branch_a = create_branch(harness, &base_a, &task_a.session_id, "branch-switch-a").await?;
    std::fs::write(root_a.join(THEME_PATH), BRANCH_A_THEME)?;
    std::fs::write(root_a.join(DELETED_PATH), BRANCH_A_DELETED)?;
    std::fs::write(root_a.join(TREE_NESTED_PATH), BRANCH_A_TREE)?;
    create_snapshot(
        harness,
        &root_a,
        &task_a.session_id,
        Some(&branch_a.id),
        "branch-a-head",
    )
    .await?;

    let base_b = create_snapshot(harness, &root_b, &task_b.session_id, None, "base-b").await?;
    let branch_b = create_branch(harness, &base_b, &task_b.session_id, "branch-switch-b").await?;
    std::fs::write(root_b.join(THEME_PATH), BRANCH_B_THEME)?;
    std::fs::remove_dir_all(root_b.join("src/tree"))?;
    std::fs::create_dir_all(root_b.join("src/tree"))?;
    create_snapshot(
        harness,
        &root_b,
        &task_b.session_id,
        Some(&branch_b.id),
        "branch-b-head",
    )
    .await?;

    Ok(BranchPair {
        task_a,
        task_b,
        branch_a: BranchInfo {
            id: branch_a.id,
            root: root_a,
        },
        branch_b: BranchInfo {
            id: branch_b.id,
            root: root_b,
        },
    })
}

async fn post_branch_task(
    harness: &ScenarioHarness,
    title: &str,
    workspace: &Path,
) -> Result<BranchTask> {
    let body = json!({
        "prompt": format!("Editor M41 Vim 9 branch switch setup: {title}"),
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace,
        "working_copy_mode": "in_place",
        "agents": [{
            "type": "acp",
            "model": "test-model",
            "count": 1,
            "acpStdioLaunchCommand": {
                "binary": "true",
                "args": []
            }
        }],
        "llmProvider": {
            "apiStyle": "anthropic",
            "baseUrl": harness.llm_mock_base_url(),
            "apiKey": "test-key-manager_agent",
            "model": "test-model"
        },
        "labels": {
            "agentHarborTaskTitle": title,
            "agentHarbor.taskTitle": title
        }
    });
    let value = post_json(harness, "/api/v1/tasks", &body).await?;
    Ok(BranchTask {
        task_id: value["task_id"].as_str().context("task_id")?.to_owned(),
        session_id: value["session_ids"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .context("startup session id")?
            .to_owned(),
    })
}

#[derive(Debug)]
struct CreatedBranch {
    id: String,
}

async fn create_snapshot(
    harness: &ScenarioHarness,
    workspace: &Path,
    session_id: &str,
    branch_id: Option<&str>,
    name: &str,
) -> Result<String> {
    let value = post_json(
        harness,
        "/api/v1/snapshots",
        &json!({
            "workspacePath": workspace,
            "sessionId": session_id,
            "branchId": branch_id,
            "name": name,
        }),
    )
    .await?;
    value["id"].as_str().map(ToOwned::to_owned).context("snapshot id")
}

async fn create_branch(
    harness: &ScenarioHarness,
    snapshot_id: &str,
    session_id: &str,
    name: &str,
) -> Result<CreatedBranch> {
    let value = post_json(
        harness,
        "/api/v1/branches",
        &json!({
            "fromSnapshot": snapshot_id,
            "sessionId": session_id,
            "name": name,
        }),
    )
    .await?;
    Ok(CreatedBranch {
        id: value["id"].as_str().context("branch id")?.to_owned(),
    })
}

async fn sandbox_diff(harness: &ScenarioHarness, setup: &BranchPair) -> Result<Value> {
    let client = http_client()?;
    let response = client
        .post(format!(
            "{}/api/v1/sessions/{}/sandbox-diff?from={}&to={}",
            harness.daemon_base_url(),
            setup.task_b.task_id,
            setup.branch_a.id,
            setup.branch_b.id
        ))
        .send()
        .await?;
    parse_response(response).await
}

async fn post_json(harness: &ScenarioHarness, path: &str, body: &Value) -> Result<Value> {
    let response = http_client()?
        .post(format!("{}{}", harness.daemon_base_url(), path))
        .json(body)
        .send()
        .await
        .with_context(|| format!("POST {path}"))?;
    parse_response(response).await
}

async fn parse_response(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        bail!("request failed with {status}: {text}");
    }
    serde_json::from_str(&text).with_context(|| format!("parsing response JSON: {text}"))
}

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .context("building HTTP client")
}

async fn run_vim9_json(
    harness: &ScenarioHarness,
    vim_source: &str,
    script_name: &str,
) -> Result<Value> {
    let repo = repo_root()?;
    let plugin_dir = repo.join("ide-plugins").join("nvim");
    let tmp_dir = repo.join(".tmp").join("t");
    std::fs::create_dir_all(&tmp_dir)?;

    let script = harness.evidence_dir().join(script_name);
    let json_path = harness.evidence_dir().join(format!("{script_name}.json"));
    let log = harness.evidence_dir().join(script_name.replace(".vim", ".log"));
    let stdout_path = harness.evidence_dir().join(format!("{script_name}.stdout"));
    let stderr_path = harness.evidence_dir().join(format!("{script_name}.stderr"));
    std::fs::write(
        &script,
        format!(
            "set nomore\nset columns=500\nlet g:agent_harbor_json_output_file = {}\nset runtimepath^={}\nruntime plugin/agent_harbor.vim\n{}",
            serde_json::to_string(&json_path)?,
            plugin_dir.to_string_lossy().replace(' ', "\\ "),
            vim_source
        ),
    )?;
    let stdout_file = std::fs::File::create(&stdout_path)?;
    let stderr_file = std::fs::File::create(&stderr_path)?;
    let mut command = Command::new("vim");
    command
        .arg("--clean")
        .arg("-Nu")
        .arg("NONE")
        .arg("-n")
        .arg("-N")
        .arg("--not-a-term")
        .arg("-S")
        .arg(&script)
        .env("AH_WEBUI_PID_FILE", harness.webui_pid_file())
        .env("TMPDIR", &tmp_dir)
        .env_remove("AH_DAEMON_URL")
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true);
    let mut child = command.spawn().context("spawning Vim 9 fallback harness")?;
    let status = match tokio::time::timeout(Duration::from_secs(60), child.wait()).await {
        Ok(result) => result?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            bail!("Vim 9 timed out; log: {}", log.display());
        }
    };
    let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    std::fs::write(
        &log,
        format!(
            "status: {status}\nscript: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            script.display()
        ),
    )?;
    if !status.success() {
        bail!(
            "Vim 9 exited with status {status}; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
    }
    let json_text = std::fs::read_to_string(&json_path).with_context(|| {
        format!(
            "reading Vim 9 JSON payload {}; log: {} ({} bytes)",
            json_path.display(),
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        )
    })?;
    serde_json::from_str(&json_text)
        .with_context(|| format!("parsing Vim 9 JSON payload: {json_text}"))
}

async fn assert_remote_expr_host_reads_vim9_panel(
    harness: &ScenarioHarness,
    task_id: &str,
) -> Result<()> {
    let repo = repo_root()?;
    let plugin_dir = repo.join("ide-plugins").join("nvim");
    let tmp_dir = repo.join(".tmp").join("t");
    std::fs::create_dir_all(&tmp_dir)?;
    let init_script = harness.evidence_dir().join("vim9-remote-expr-host.vim");
    std::fs::write(
        &init_script,
        format!(
            "set nomore\nset columns=160\nset runtimepath^={}\nruntime plugin/agent_harbor.vim\ncall agent_harbor#setup({{'daemon': {{'probe_timeout_ms': 1000}}, 'panel': {{'history_limit': 200, 'mode': 'popup'}}}})\n",
            plugin_dir.to_string_lossy().replace(' ', "\\ "),
        ),
    )?;

    let mut host = Vim9Host::spawn(
        format!(
            "AH_M41_{}_{}",
            std::process::id(),
            WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ),
        &init_script,
        harness.webui_pid_file(),
        &tmp_dir,
    )
    .await?;
    host.execute("AgentHarbor").await?;
    host.execute(&format!(
        "call agent_harbor#select_task({})",
        vim_string(task_id)
    ))
    .await?;

    let mut state = Value::Null;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        state = host.eval_json(ide_e2e_harness::page_objects::SIDE_PANEL_STATE_EXPR).await?;
        if state["daemon"]["state"] == "connected"
            && state["selectedTaskId"].as_str() == Some(task_id)
            && state["timelineEventCount"].as_u64().unwrap_or_default() > 0
        {
            host.shutdown().await?;
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let _ = host.shutdown().await;
    bail!("Vim9Host --remote-expr did not read the real fallback panel state: {state}");
}

fn ensure_vim9_requirements() -> Result<()> {
    let output = StdCommand::new("vim")
        .arg("--version")
        .output()
        .context("running vim --version")?;
    if !output.status.success() {
        bail!(
            "vim --version failed with {}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let version = String::from_utf8_lossy(&output.stdout);
    for feature in ["+clientserver", "+popupwin", "+vim9script"] {
        if !version.contains(feature) {
            bail!("Vim 9 fallback E2E requires {feature}; installed vim --version:\n{version}");
        }
    }
    Ok(())
}

fn vim_string(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn vim_truthy(value: &Value) -> bool {
    value.as_bool() == Some(true) || value.as_i64() == Some(1)
}

fn seed_workspace(root: &Path, theme: &str) -> Result<()> {
    std::fs::create_dir_all(root.join("src/tree"))?;
    std::fs::write(root.join(THEME_PATH), theme)?;
    std::fs::write(root.join(SHARED_PATH), SHARED_CONTENT)?;
    std::fs::write(
        root.join(TREE_NESTED_PATH),
        "export const nested = \"base\";\n",
    )?;
    Ok(())
}

fn prepare_single_task_workspace(name: &str) -> Result<String> {
    let suffix = format!(
        "{}{}-{}-{}",
        sanitize_filename(name).chars().take(3).collect::<String>(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed),
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
    );
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| {
            if cfg!(target_os = "linux") {
                std::env::var("UID")
                    .map(|uid| format!("/run/user/{uid}"))
                    .ok()
                    .filter(|path| std::path::Path::new(path).is_dir())
                    .ok_or(std::env::VarError::NotPresent)
            } else {
                Err(std::env::VarError::NotPresent)
            }
        })
        .unwrap_or_else(|_| {
            std::fs::canonicalize(std::env::temp_dir())
                .unwrap_or_else(|_| std::env::temp_dir())
                .to_string_lossy()
                .into_owned()
        });
    let workspace = PathBuf::from(runtime_dir).join("ah3").join(suffix);
    std::fs::create_dir_all(workspace.join("src"))?;
    std::fs::write(
        workspace.join("Cargo.toml"),
        "[package]\nname = \"editor-single-task-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )?;
    std::fs::write(
        workspace.join("src").join("lib.rs"),
        "pub fn greet(name: &str) -> String {\n    todo!(\"implement greeting\")\n}\n",
    )?;
    git(&workspace, &["init"])?;
    git(
        &workspace,
        &["config", "user.email", "ide-e2e@example.invalid"],
    )?;
    git(&workspace, &["config", "user.name", "IDE E2E"])?;
    git(&workspace, &["add", "."])?;
    git(&workspace, &["commit", "-m", "initial fixture"])?;
    Ok(workspace.to_string_lossy().into_owned())
}

fn prepare_workspace_root(name: &str) -> Result<PathBuf> {
    let suffix = format!(
        "{}{}",
        sanitize_filename(name).chars().take(16).collect::<String>(),
        WORKSPACE_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| {
            if cfg!(target_os = "linux") {
                std::env::var("UID")
                    .map(|uid| format!("/run/user/{uid}"))
                    .ok()
                    .filter(|path| std::path::Path::new(path).is_dir())
                    .ok_or(std::env::VarError::NotPresent)
            } else {
                Err(std::env::VarError::NotPresent)
            }
        })
        .unwrap_or_else(|_| {
            std::fs::canonicalize(std::env::temp_dir())
                .unwrap_or_else(|_| std::env::temp_dir())
                .to_string_lossy()
                .into_owned()
        });
    let root = PathBuf::from(runtime_dir).join("ah3").join("m41").join(suffix);
    if root.exists() {
        std::fs::remove_dir_all(&root)?;
    }
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

fn git(workspace: &Path, args: &[&str]) -> Result<()> {
    let output = StdCommand::new("git")
        .args(args)
        .current_dir(workspace)
        .output()
        .with_context(|| format!("running git {args:?} in {}", workspace.display()))?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed with {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

fn resolve_workspace_binary(
    repo: &Path,
    binary_name: &str,
    package_name: &str,
    env_name: &str,
) -> Result<String> {
    if let Ok(configured) = std::env::var(env_name) {
        return Ok(configured);
    }
    let candidate = repo
        .join("target")
        .join("debug")
        .join(format!("{binary_name}{}", std::env::consts::EXE_SUFFIX));
    if !candidate.exists() {
        let status = StdCommand::new("cargo")
            .args(["build", "-p", package_name, "--bin", binary_name])
            .current_dir(repo)
            .status()
            .with_context(|| format!("building {binary_name}"))?;
        if !status.success() {
            bail!("cargo build -p {package_name} --bin {binary_name} failed with {status}");
        }
    }
    Ok(candidate.to_string_lossy().into_owned())
}

fn configure_short_socket_dir() -> Result<()> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .or_else(|_| {
            if cfg!(target_os = "linux") {
                std::env::var("UID")
                    .map(|uid| format!("/run/user/{uid}"))
                    .ok()
                    .filter(|path| std::path::Path::new(path).is_dir())
                    .ok_or(std::env::VarError::NotPresent)
            } else {
                Err(std::env::VarError::NotPresent)
            }
        })
        .unwrap_or_else(|_| {
            std::fs::canonicalize(std::env::temp_dir())
                .unwrap_or_else(|_| std::env::temp_dir())
                .to_string_lossy()
                .into_owned()
        });
    let socket_dir = PathBuf::from(runtime_dir).join("ahs");
    std::fs::create_dir_all(&socket_dir)?;
    std::env::set_var("AH_SOCKET_DIR", socket_dir);
    Ok(())
}

fn assert_manifest_mentions_theme(manifest: &Value) -> Result<()> {
    assert_manifest_contains_kind(
        manifest,
        THEME_PATH,
        &["Modified", "modified", "tree-replaced", "TreeReplaced"],
    )
}

fn assert_manifest_contains_kind(manifest: &Value, path: &str, kinds: &[&str]) -> Result<()> {
    let changes = manifest["changes"].as_array().context("manifest changes[] missing")?;
    if !changes.iter().any(|change| {
        change["path"].as_str() == Some(path)
            && change["kind"].as_str().is_some_and(|kind| kinds.contains(&kind))
    }) {
        bail!("manifest did not include {path} with kind in {kinds:?}: {manifest}");
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn scenario_path(name: &str) -> PathBuf {
    repo_root()
        .expect("repo root")
        .join("tests")
        .join("ide-e2e")
        .join("scenarios")
        .join(name)
}

fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("resolving repository root")
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect()
}
