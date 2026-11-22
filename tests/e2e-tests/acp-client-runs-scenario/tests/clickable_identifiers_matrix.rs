// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Clickable identifiers on every surface that shows a session
//! (`specs/Clickable-Identifiers.md`, CLK-AREQ1, CLK-AREQ4, CLK-AREQ9;
//! `milestones/2026-11-16-Clickable-Identifiers.milestones.org`, CLK2).
//!
//! `e2e_file_path_click_still_opens_on_every_surface`: a REAL third-party
//! agent (Codex, in its native terminal UI) runs the scenario
//! `tests/scenarios/clickable-identifiers/file-path.yaml` under the production
//! recorder (`ah agent record`). The agent answers with a sentence citing a
//! workspace file, `src/foo.rs`, and a path that names no file,
//! `src/missing.rs`. The recorder's annotation stage, the one place that
//! recognizes identifiers, marks the citation on the agent's terminal grid and
//! in the message event, and writes the marks into the recording. The test
//! then shows that one recording on each surface below and clicks the cited
//! path:
//!
//! 1. **native-TUI view** of the terminal SessionViewer: the real viewer
//!    (`click_to_open_harness --ahr`, which replays the recording and places
//!    the recorded marks, recognizing nothing itself) in a real PTY, clicked
//!    by text with the `tui-testing` primitives; the file's content appears;
//! 2. **Agent Activity view** of the same viewer (`--view activity`): the
//!    recording's events become cards, the stage's marks on the message
//!    text are placed on its card, and a click on the cited path opens the
//!    file the same way;
//! 3. **WebUI activity timeline** and 4. **WebUI terminal panel**: the
//!    Playwright spec `webui/e2e-tests/tests/clickable-identifiers-recorded-session.spec.ts`,
//!    run through `just webui-test`, hands the recorded events and PTY bytes
//!    to the broker of the WebUI stack and clicks the path in the browser.
//!
//! Every surface is attempted and its outcome logged; the test fails naming
//! each surface where the click did not open the file. A surface is never
//! skipped. The recording is first checked to carry the stage's marks (the
//! file mark on the grid and in the message, none on the path that names no
//! file), so a surface that opens the file does so from the recorded marks.
//!
//! Stand-ins: the LLM is the only mock, replayed from the scenario by the LLM
//! API Proxy (the sanctioned way to mock it in these tests). The viewer's
//! open command is a stand-in editor (`cat` of the file in the opened pane),
//! because what is under test is which file a click opens, not an editor. The
//! WebUI spec's stand-ins are listed and justified in its own header.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::native_tui_harness::NativeTuiHarnessBuilder;
use acp_client_runs_scenario::test_harness::TestHarness;
use acp_client_runs_scenario::workspace_binaries::{resolve_or_build_binary, workspace_root};
use ah_rest_api_contract::{SPAN_ACTIVITY, SPAN_TERMINAL, SessionEvent};
use anyhow::{Context, Result};
use base64::Engine as _;
use tempfile::TempDir;
use tui_testing::TestedTerminalProgram;

/// The recorder's (and viewer's) terminal size.
const COLS: u16 = 100;
const ROWS: u16 = 30;
/// The window of the Agent Activity view: tall enough for every card of the
/// recording, which is a dozen cards of up to five rows each.
const ACTIVITY_ROWS: u16 = 90;
/// The workspace file the agent cites.
const CITED: &str = "src/foo.rs";
/// A path the agent cites that names no file.
const MISSING: &str = "src/missing.rs";
/// Text of the last card the Agent Activity view shows for a recording.
const LAST_CARD: &str = "TurnEnded";
/// What `src/foo.rs` holds: shown once a click opened the file.
const FOO_CONTENT: &str = "PARSER-DEFINED-IN-FOO";

/// Longest wait for the WebUI half (it builds the WebUI and its servers when
/// they are stale).
const WEBUI_TIMEOUT: Duration = Duration::from_secs(45 * 60);

fn scenario_path() -> PathBuf {
    workspace_root().join("tests/scenarios/clickable-identifiers/file-path.yaml")
}

/// One log file per run; its path is printed when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Result<Self> {
        let dir = workspace_root().join("target/test-logs/acp-client-runs-scenario");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path)?;
        Ok(Self { path, file })
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.path.display())
    }
}

/// What the recording holds, decoded.
struct Recording {
    /// Every recorded session event, in recorded order.
    events: Vec<SessionEvent>,
    /// The PTY stream: data and resizes, in order.
    pty: Vec<serde_json::Value>,
}

fn read_recording(ahr: &Path) -> Result<Recording> {
    let replay = ah_recorder::replay::replay_ahr_file(ahr).context("replay the recording")?;
    let mut events = Vec::new();
    let mut pty = vec![serde_json::json!({
        "kind": "resize",
        "cols": replay.initial_cols,
        "rows": replay.initial_rows,
    })];
    for event in &replay.events {
        match event {
            ah_recorder::AhrEvent::Data { data, .. } => pty.push(serde_json::json!({
                "kind": "data",
                "data": base64::engine::general_purpose::STANDARD.encode(data),
            })),
            ah_recorder::AhrEvent::Resize { cols, rows, .. } => pty.push(serde_json::json!({
                "kind": "resize",
                "cols": cols,
                "rows": rows,
            })),
            ah_recorder::AhrEvent::AgentEvent { payload, .. } => {
                // Records that are not session events (request captures and
                // the like) carry other payloads.
                if let Ok(event) = serde_json::from_slice::<SessionEvent>(payload) {
                    events.push(event);
                }
            }
            ah_recorder::AhrEvent::Snapshot(_) => {}
        }
    }
    Ok(Recording { events, pty })
}

/// The marked texts of the recording's `IdentifierSpans` batches of `source`,
/// each with its first target's key.
fn marked_texts(recording: &Recording, source: u8) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for event in &recording.events {
        let SessionEvent::IdentifierSpans(batch) = event else {
            continue;
        };
        if batch.source != source {
            continue;
        }
        // A grid batch is on its line text; an event-text batch is on the
        // text of the event whose timestamp it names.
        let text: String = if source == SPAN_TERMINAL {
            batch.line_text_str().to_string()
        } else {
            recording
                .events
                .iter()
                .filter(|candidate| candidate.timestamp() == batch.event_timestamp)
                .find_map(ah_rest_api_contract::link_map::annotated_event_text)
                .unwrap_or_default()
        };
        let chars: Vec<char> = text.chars().collect();
        for span in &batch.spans {
            let marked: String = chars
                .get(span.start as usize..span.end as usize)
                .map(|c| c.iter().collect())
                .unwrap_or_default();
            let key = span.targets.first().map(|t| t.key_str()).unwrap_or_default();
            out.push((marked, key));
        }
    }
    out
}

/// Check the recording carries the stage's marks: the cited file marked on
/// the grid and in the message, written also as `LinkSpans` (which the
/// viewers of this pin place), and the path that names no file unmarked.
fn check_recorded_marks(recording: &Recording) -> Result<()> {
    let key = format!("file:{CITED}");
    for (source, name) in [
        (SPAN_TERMINAL, "terminal grid"),
        (SPAN_ACTIVITY, "message text"),
    ] {
        let marks = marked_texts(recording, source);
        anyhow::ensure!(
            marks.iter().any(|(text, k)| text == CITED && *k == key),
            "the {name} citation of {CITED} is marked in the recording: {marks:?}"
        );
        anyhow::ensure!(
            !marks.iter().any(|(text, _)| text.contains("missing.rs")),
            "a path that names no file is not marked on the {name}: {marks:?}"
        );
        anyhow::ensure!(
            recording.events.iter().any(|event| matches!(
                event,
                SessionEvent::LinkSpans(batch) if batch.source == source
                    && batch.spans.iter().any(|s| s.targets.iter().any(|t| t.path_str() == CITED))
            )),
            "the {name} file mark is also written as LinkSpans"
        );
    }
    Ok(())
}

/// Open the recording in `view` (`native` or `activity`) of the real
/// terminal SessionViewer, click the cited path and wait for the file's
/// content.
async fn click_in_session_viewer(
    viewer: &Path,
    view: &str,
    workspace: &Path,
    ahr: &Path,
    log: &mut TestLog,
) -> Result<()> {
    // The Agent Activity view holds the whole recorded timeline only when its
    // window is tall enough for every card (a card is several rows tall and
    // the view keeps the newest in view), so it is shown in a tall window;
    // the native view is the agent's own screen size.
    let rows = if view == "activity" {
        ACTIVITY_ROWS
    } else {
        ROWS
    };
    let mut runner = TestedTerminalProgram::new(viewer.to_string_lossy().into_owned())
        .arg("--view")
        .arg(view)
        .arg("--workspace")
        .arg(workspace.to_string_lossy().into_owned())
        .arg("--ahr")
        .arg(ahr.to_string_lossy().into_owned())
        .arg("--cols")
        .arg(COLS.to_string())
        .arg("--rows")
        .arg(rows.to_string())
        .width(COLS)
        .height(rows)
        .spawn()
        .await
        .context("spawn the session viewer")?;
    let outcome = async {
        runner
            .wait_for_text(CITED, Duration::from_secs(30))
            .await
            .context("the citation is on screen")?;
        if view == "activity" {
            wait_for_settled_view(&mut runner, log).await?;
        }
        log.line(format!(
            "[{view}] screen before the click:\n{}",
            runner.screen_text()
        ));
        let at = runner.click_text(CITED, 0).await.context("click the citation")?;
        log.line(format!("[{view}] clicked {CITED} at {at:?}"));
        runner
            .wait_for_text(FOO_CONTENT, Duration::from_secs(15))
            .await
            .context("the clicked file opened (its content is on screen)")
    }
    .await;
    log.line(format!("[{view}] final screen:\n{}", runner.screen_text()));
    // Quit the viewer; the runner reaps its PTY child when dropped.
    let _ = runner.send("q").await;
    outcome
}

/// The Agent Activity view turns the recording's events into cards one frame
/// at a time and keeps the newest card in view, so the card that cites the
/// path scrolls up as the later cards arrive (the recorder's own bookkeeping
/// events follow the agent's answer). A click on the citation before the
/// replay has settled lands on a card that has moved. Wait until the last
/// recorded card is shown and the screen has stopped changing, then check the
/// citation is on the settled screen; the click then lands where it was
/// found.
async fn wait_for_settled_view(
    runner: &mut tui_testing::TuiTestRunner,
    log: &mut TestLog,
) -> Result<()> {
    // The last card of every recording is the turn-ended notice.
    runner
        .wait_for_text(LAST_CARD, Duration::from_secs(30))
        .await
        .context("the replay reached its last card")?;
    runner.wait_for_render(2_000, 300).await.context("the replay settled")?;
    if runner.find_text(CITED).is_none() {
        log.line(format!(
            "[activity] settled screen:\n{}",
            runner.screen_text()
        ));
        anyhow::bail!("the citation is not on the settled Agent Activity screen");
    }
    Ok(())
}

/// Run the WebUI half: the Playwright spec over the recorded session. Returns
/// the outcome of each WebUI surface, as the spec reported it.
fn run_webui_surfaces(
    workspace: &Path,
    recording: &Recording,
    scratch: &Path,
    log: &mut TestLog,
) -> Result<Vec<(String, Result<(), String>)>> {
    let results = scratch.join("webui-results.jsonl");
    let bundle = scratch.join("recorded-session.json");
    std::fs::write(
        &bundle,
        serde_json::to_vec(&serde_json::json!({
            "workspace": workspace,
            "events": recording.events,
            "pty": recording.pty,
            "cited": CITED,
            "content": FOO_CONTENT,
            "missing": MISSING,
            "results": results,
        }))?,
    )?;
    if let Some(dir) = log.path.parent() {
        let _ = std::fs::copy(&bundle, dir.join("last-recorded-session.json"));
    }
    let output_log = scratch.join("webui-test.log");
    let output = std::fs::File::create(&output_log)?;
    let mut child = std::process::Command::new("just")
        .arg("webui-test")
        .arg("tests/clickable-identifiers-recorded-session.spec.ts")
        .current_dir(workspace_root())
        .env("AH_CLK_RECORDED_SESSION", &bundle)
        .stdin(std::process::Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output)
        .spawn()
        .context("run `just webui-test` (is `just` on PATH? run inside the dev shell)")?;
    let status = match wait_timeout::ChildExt::wait_timeout(&mut child, WEBUI_TIMEOUT)? {
        Some(status) => status,
        None => {
            // Our own child, by its PID.
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(
                "the WebUI half did not finish within {WEBUI_TIMEOUT:?}; output: {}",
                output_log.display()
            );
        }
    };
    log.line(format!(
        "webui-test: {status}; output: {}",
        output_log.display()
    ));
    let reported = std::fs::read_to_string(&results).unwrap_or_default();
    log.line(format!("webui results:\n{reported}"));
    let mut out = Vec::new();
    for (surface, title) in [
        ("WebUI timeline", "webui_timeline_opens_the_cited_file"),
        ("WebUI terminal", "webui_terminal_opens_the_cited_file"),
    ] {
        let entry = reported
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|v| v["surface"] == title);
        let outcome = match entry {
            Some(v) if v["status"] == "passed" => Ok(()),
            Some(v) => Err(format!(
                "{}: {}",
                v["status"].as_str().unwrap_or("?"),
                v["error"].as_str().unwrap_or("")
            )),
            None => Err(format!(
                "the spec did not run (webui-test {status}); output: {}",
                output_log.display()
            )),
        };
        out.push((surface.to_string(), outcome));
    }
    Ok(out)
}

#[tokio::test(flavor = "multi_thread")]
async fn e2e_file_path_click_still_opens_on_every_surface() -> Result<()> {
    let mut log = TestLog::new("e2e_file_path_click_still_opens_on_every_surface")?;
    which::which("codex").context(
        "the real agent of this test, `codex`, is not on PATH (the dev shell provides it)",
    )?;

    // The session's workspace, holding the file the agent cites. The
    // recording and the WebUI bundle live beside it, not in it.
    let workspace = TempDir::new()?;
    let scratch = TempDir::new()?;
    std::fs::create_dir_all(workspace.path().join("src"))?;
    std::fs::write(
        workspace.path().join(CITED),
        format!("// {FOO_CONTENT}\npub fn parse() {{}}\n"),
    )?;
    let ahr = scratch.path().join("session.ahr");
    log.line(format!(
        "workspace={} scratch={}",
        workspace.path().display(),
        scratch.path().display()
    ));

    // The real agent, recorded by the production recorder.
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path())
        .agent_type(AgentType::Codex)
        .working_dir(workspace.path().to_path_buf())
        .timeout(Duration::from_secs(180))
        .idle_timeout(Duration::from_secs(20))
        .capture_terminal_output(true)
        // Answers the agent's start-up prompts (directory trust) so it reaches
        // its native interactive TUI under `ah agent record`.
        .native_tui_auto_answer(true)
        .recorder_size(COLS, ROWS)
        .ahr_output_file(&ahr)
        .build()
        .await
        .with_context(|| format!("start the agent; {}", log.hint()))?;
    let drive = harness.send_prompt("Where is the parser defined?").await;
    // The recorder writes its last batches when the recording ends.
    let cleanup = harness.cleanup().await;
    log.line(format!("drive={drive:?}\ncleanup={cleanup:?}"));
    drive.with_context(|| format!("drive the agent; {}", log.hint()))?;
    anyhow::ensure!(
        ahr.is_file(),
        "the recorder wrote no recording; {}",
        log.hint()
    );

    // The recording carries the stage's marks.
    // Keep what the surfaces are shown beside the log, to replay the
    // surfaces without running the agent again.
    if let Some(dir) = log.path.parent() {
        let kept = dir.join(format!(
            "{}.session.ahr",
            log.path.file_stem().and_then(|s| s.to_str()).unwrap_or("run")
        ));
        let _ = std::fs::copy(&ahr, kept);
    }
    let recording = read_recording(&ahr)?;
    log.line(format!("recorded events:\n{:#?}", recording.events));
    check_recorded_marks(&recording).with_context(|| log.hint())?;

    // Each surface, clicked.
    let mut outcomes: Vec<(String, Result<(), String>)> = Vec::new();
    let viewer = resolve_or_build_binary("click_to_open_harness")?;
    for (view, surface) in [
        ("native", "native-TUI view"),
        ("activity", "Agent Activity view"),
    ] {
        let outcome = click_in_session_viewer(&viewer, view, workspace.path(), &ahr, &mut log)
            .await
            .map_err(|error| format!("{error:#}"));
        outcomes.push((surface.to_string(), outcome));
    }
    match run_webui_surfaces(workspace.path(), &recording, scratch.path(), &mut log) {
        Ok(webui) => outcomes.extend(webui),
        Err(error) => {
            for surface in ["WebUI timeline", "WebUI terminal"] {
                outcomes.push((surface.to_string(), Err(format!("{error:#}"))));
            }
        }
    }

    for (surface, outcome) in &outcomes {
        log.line(format!("surface {surface}: {outcome:?}"));
    }
    let failed: Vec<String> = outcomes
        .iter()
        .filter_map(|(surface, outcome)| outcome.as_ref().err().map(|e| format!("{surface}: {e}")))
        .collect();
    anyhow::ensure!(
        failed.is_empty(),
        "a click on the cited path did not open the file on {} of {} surfaces:\n  {}\n{}",
        failed.len(),
        outcomes.len(),
        failed.join("\n  "),
        log.hint()
    );
    log.line("result=passed");
    Ok(())
}
