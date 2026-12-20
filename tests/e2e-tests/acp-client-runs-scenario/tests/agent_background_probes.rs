// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! BG1 (`milestones/2026-12-18-Agent-Backgrounding.milestones.org`): probe what
//! an agent's own tools do with a long command, on the real binary, and hold
//! the observation against the capability record (ACM-AREQ3,
//! `crates/ah-agents/src/background_capability.rs`).
//!
//! Each probe launches the dev shell's agent in its TUI against the LLM API
//! Proxy playing a scenario of `tests/scenarios/agent-background/<agent>/`,
//! which scripts the tool calls; the commands carry markers. The probe then
//! reads what the agent cannot fake for it: its own transcript (the tool
//! results and notices its model got, and when), the process table (whether a
//! command still runs, found by its marker among this run's processes only)
//! and the command's descriptors. From them it builds the row the record
//! must hold for that version, and fails, printing both, when they differ,
//! or when the version has no row: a new release gets a row by passing here
//! (ACM-AREQ1's upkeep), never by editing the record from documentation.
//! Nothing below is read from a tool description: a bound is the time a call
//! took to hit it, checked against the bound the result states.
//!
//! Mocks, and why: only the model is scripted (the proxy); the agent, its
//! tools and the shell commands run for real, as
//! `docs/contributors/Designing-Automated-Tests.md` § Mocking Third-Party
//! External Services allows.
//!
//! @tag real-agent
//! @spec specs/Agent-Capability-Model.md

use std::path::{Path, PathBuf};
use std::time::Duration;

use acp_client_runs_scenario::agent_compaction_harness::{CompactionRun, Exchange, TuiAgent};
use acp_client_runs_scenario::agent_fork_harness::{agent_version, require_binary};
use acp_client_runs_scenario::agent_types::AgentType as HarnessAgent;
use ah_agent_activity::{line_time_ms, read_only_session_lines};
use ah_agents::background_capability::{
    BackgroundReport, CommandTerminal, ReportNames, background_support,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

/// How long the first turn may take: CC0 runs to the default bound (120 s
/// at 2.1.322), then six short calls, two of which run to a 3 s timeout.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(300);

/// How long CC8's turn may take: it runs to the longest bound (600 s at
/// 2.1.322).
const LONGEST_TIMEOUT: Duration = Duration::from_secs(900);

/// How long the `exit 7` command's end may take to reach the transcript after
/// the turn: it runs 5 s, and Claude Code delivers its notice when idle.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(120);

/// How much longer than the bound its result states a call may take: the
/// agent's own scheduling, the model round trip of the proxy, and the
/// transcript's write.
const BOUND_SLACK_MS: u64 = 15_000;

/// How much sooner than the bound its result states a call may return: the
/// rounding of the timestamps the time is read from. A call that returned
/// sooner never ran to that bound.
const BOUND_EARLY_MS: u64 = 1_000;

/// Whether a call that took `took_ms` ran to a bound of `bound_ms`.
fn ran_to(took_ms: u64, bound_ms: u64) -> bool {
    took_ms + BOUND_EARLY_MS >= bound_ms && took_ms <= bound_ms + BOUND_SLACK_MS
}

/// The phrase every Claude Code background report holds.
const CLAUDE_ANCHOR: &str = "Output is being written to:";

fn scenario(relative: &str) -> PathBuf {
    acp_client_runs_scenario::workspace_binaries::workspace_root()
        .join("tests/scenarios/agent-background")
        .join(relative)
}

/// The facts the default probe run establishes, in the record's terms.
/// The longest bound has a probe of its own
/// ([`bg1_claude_code_longest_foreground_bound_matches_the_record`]).
#[derive(Debug, PartialEq, Eq)]
struct ObservedRow {
    explicit_background: Option<&'static str>,
    default_bound_ms: Option<u64>,
    moves_to_background: bool,
    sleep_killed_at_bound: bool,
    report: Option<BackgroundReport>,
    output_notice: bool,
    completion_notice: bool,
    terminal: CommandTerminal,
}

/// The processes of this run whose command line holds `marker`. Only a
/// process whose environment carries `tag` (`NAME=value`, the run's own
/// agent home: `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GEMINI_CLI_HOME`) counts,
/// so a command elsewhere on the host that merely names the marker (a search
/// for it) is never taken for the probe's. A process that ends while the
/// table is read is skipped; an unreadable `/proc` is an error, never "no
/// such process".
fn run_processes(tag: &str, marker: &str) -> Result<Vec<u32>> {
    let entries = std::fs::read_dir("/proc").context("read the process table")?;
    Ok(entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            let read =
                |what: &str| std::fs::read(format!("/proc/{pid}/{what}")).unwrap_or_default();
            let cmdline = String::from_utf8_lossy(&read("cmdline")).replace('\0', " ");
            cmdline.contains(marker)
                && read("environ").split(|byte| *byte == 0).any(|entry| entry == tag.as_bytes())
        })
        .collect())
}

/// The outermost of `pids`: the one whose parent is not among them (the
/// agent's shell, not a child it forked for a pipeline or a loop).
fn outermost(pids: &[u32]) -> Option<u32> {
    let parent = |pid: u32| -> Option<u32> {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        status.lines().find_map(|line| line.strip_prefix("PPid:"))?.trim().parse().ok()
    };
    pids.iter()
        .copied()
        .find(|pid| parent(*pid).is_none_or(|ppid| !pids.contains(&ppid)))
}

/// The answer to the `Bash` call whose command holds `marker`, in the main
/// agent's transcript: the result's text, and how long after the call it
/// was written (ms).
struct CallResult {
    text: String,
    took_ms: u64,
}

/// The `Bash` call whose command holds `marker`, and its result; an error
/// when either is missing, or either line has no timestamp (a time that
/// reads as 0 would pass any bound check).
fn call_result(lines: &[Value], marker: &str) -> Result<CallResult> {
    let (id, called_at) = lines
        .iter()
        .find_map(|line| {
            line["message"]["content"].as_array()?.iter().find_map(|block| {
                let call = block["type"] == "tool_use"
                    && block["input"]["command"]
                        .as_str()
                        .is_some_and(|command| command.contains(marker));
                call.then(|| (block["id"].clone(), line_time_ms(line)))
            })
        })
        .with_context(|| format!("no call runs the {marker} command"))?;
    let result = lines
        .iter()
        .find_map(|line| {
            line["message"]["content"].as_array()?.iter().find_map(|block| {
                if block["type"] != "tool_result" || block["tool_use_id"] != id {
                    return None;
                }
                let text = match &block["content"] {
                    Value::String(text) => text.clone(),
                    Value::Array(parts) => parts
                        .iter()
                        .filter_map(|part| part["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => return None,
                };
                Some((text, line_time_ms(line)))
            })
        })
        .with_context(|| format!("no tool result answers the {marker} call"))?;
    let (text, answered_at) = result;
    ensure!(
        called_at > 0 && answered_at >= called_at,
        "the {marker} call ({called_at}) or its result ({answered_at}) has no usable timestamp"
    );
    Ok(CallResult {
        text,
        took_ms: answered_at - called_at,
    })
}

/// Every user-role text of the transcript, other than a tool result, that
/// holds `needle`: what the agent put to its model on its own.
fn user_notices_with(lines: &[Value], needle: &str) -> Vec<String> {
    lines
        .iter()
        .filter(|line| line["type"] == "user")
        .filter_map(|line| match &line["message"]["content"] {
            Value::String(text) => Some(text.clone()),
            Value::Array(blocks) => Some(
                blocks
                    .iter()
                    .filter(|block| block["type"] != "tool_result")
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .filter(|text| text.contains(needle))
        .collect()
}

/// The path a Claude Code background report names after `anchor`: up to the
/// next whitespace, without the sentence's closing period.
fn reported_path(text: &str, anchor: &str) -> Option<PathBuf> {
    let at = text.find(anchor)? + anchor.len();
    let path = text[at..].split_whitespace().next()?.trim_end_matches('.');
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// The same file, whatever symlinks either path goes through.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The bound a moved command's result states ("within its <n>s timeout"),
/// in ms, provided the call took that long: a statement the timing does not
/// bear out is no observation of a bound.
fn observed_bound_ms(result: &CallResult) -> Result<Option<u64>> {
    let Some(at) = result.text.find("within its ") else {
        return Ok(None);
    };
    let digits: String = result.text[at + "within its ".len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let Ok(seconds) = digits.parse::<u64>() else {
        return Ok(None);
    };
    let stated = seconds * 1000;
    ensure!(
        ran_to(result.took_ms, stated),
        "the result states a {stated} ms bound, but the call took {} ms: {}",
        result.took_ms,
        result.text
    );
    Ok(Some(stated))
}

/// A command's descriptors as the CC7 command printed them (`fd<n>=<link>`).
fn printed_descriptor(text: &str, fd: u8) -> Option<String> {
    let prefix = format!("fd{fd}=");
    text.lines()
        .find_map(|line| line.trim().strip_prefix(&prefix))
        .map(str::to_string)
}

/// Wait until a user-role notice holds `needle`; the lines read at that
/// point, or `None` past `timeout`.
async fn wait_for_notice(projects: &Path, needle: &str, timeout: Duration) -> Option<Vec<Value>> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let lines = read_only_session_lines(projects).unwrap_or_default();
        if !user_notices_with(&lines, needle).is_empty() {
            return Some(lines);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// This run's tag for [`run_processes`]: the agent home the harness gives
/// that agent ([`CompactionRun::launch_claude`], `codex_env`,
/// [`CompactionRun::launch_gemini`]).
fn run_tag(run: &CompactionRun, agent: &HarnessAgent) -> Result<String> {
    Ok(match agent {
        HarnessAgent::ClaudeCode => {
            format!("CLAUDE_CONFIG_DIR={}", run.home.join(".claude").display())
        }
        HarnessAgent::Codex => format!("CODEX_HOME={}", run.home.join(".codex").display()),
        HarnessAgent::Gemini => format!("GEMINI_CLI_HOME={}", run.home.display()),
        other => bail!("no background probe launches {other:?}"),
    })
}

/// Launch `agent`'s TUI for a probe. Gemini CLI gets a 5 s inactivity
/// timeout (`tools.shell.inactivityTimeout`, seconds), so G5 sees its
/// foreground bound in seconds rather than five minutes.
async fn launch(run: &CompactionRun, agent: &HarnessAgent) -> Result<TuiAgent> {
    match agent {
        HarnessAgent::ClaudeCode => run.launch_claude(&[]).await,
        HarnessAgent::Codex => {
            run.launch_codex(
                run.codex_local_provider_args(),
                &run.compaction_launch(None),
                &[],
            )
            .await
        }
        HarnessAgent::Gemini => {
            run.launch_gemini(serde_json::json!({"tools": {"shell": {"inactivityTimeout": 5}}}))
                .await
        }
        other => bail!("no background probe launches {other:?}"),
    }
}

/// Run `probe` on a fresh TUI of `agent` for `scenario_file`, with the run's
/// process tag ([`run_tag`]); stop it, check what it observed, and keep the
/// run's directory when anything failed.
async fn with_agent<T>(
    label: &str,
    agent: HarnessAgent,
    scenario_file: &str,
    probe: impl AsyncFnOnce(&CompactionRun, &TuiAgent, &str) -> Result<T>,
    check: impl FnOnce(T) -> Result<()>,
) -> Result<()> {
    let run = CompactionRun::start(label, agent, &scenario(scenario_file)).await?;
    let result = async {
        let tag = run_tag(&run, &agent)?;
        let tui = launch(&run, &agent).await?;
        let observed = probe(&run, &tui, &tag).await;
        let _ = tui.stop().await;
        check(observed?)
    }
    .await;
    match result {
        Ok(()) => run.finish().await,
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!("run kept at {}", kept.display())))
        }
    }
}

/// Write a probe's observations, and the results they were read from, to
/// `bg1-observed.log` in the run's directory, which a failing probe keeps and
/// names in its error.
fn write_report(run: &CompactionRun, report: String) -> Result<()> {
    let path = run.log("bg1-observed");
    std::fs::write(&path, report).with_context(|| format!("write {}", path.display()))
}

/// Compare a probe's observation with the record's row for `agent` at
/// `version`, every fact but the longest bound, failing with both.
fn check_row(agent: &str, version: &str, observed: &ObservedRow) -> Result<()> {
    let row = background_support(agent, Some(version)).map_err(|why| {
        anyhow::anyhow!(
            "{agent} {version} has no background row ({why}); the probe observed {observed:#?}"
        )
    })?;
    let recorded = ObservedRow {
        explicit_background: row.explicit_background,
        default_bound_ms: row.native_foreground_timeout.map(|bound| bound.default_ms),
        moves_to_background: row
            .native_foreground_timeout
            .is_some_and(|bound| bound.moves_to_background),
        sleep_killed_at_bound: row.sleep_killed_at_bound,
        report: row.report,
        output_notice: row.output_notice,
        completion_notice: row.completion_notice,
        terminal: row.terminal,
    };
    ensure!(
        *observed == recorded,
        "{agent} {version}: the probe disagrees with the record\nobserved: {observed:#?}\nrecorded: \
         {recorded:#?}"
    );
    Ok(())
}

/// Compare an observed longest foreground bound with the record's.
fn check_longest(agent: &str, version: &str, observed_max: Option<u64>) -> Result<()> {
    let row = background_support(agent, Some(version)).map_err(|why| {
        anyhow::anyhow!(
            "{agent} {version} has no background row ({why}); the probe observed a longest bound \
             of {observed_max:?} ms"
        )
    })?;
    let recorded = row.native_foreground_timeout.map(|bound| bound.max_ms);
    ensure!(
        recorded == observed_max,
        "{agent} {version}: the probe observed a longest bound of {observed_max:?} ms, the record \
         holds {recorded:?}"
    );
    Ok(())
}

/// BG1, Claude Code at its defaults (probes CC0, CC1, CC2, CC4, CC5, CC7 of
/// `docs/research/Agent-Background-Commands.md`).
#[tokio::test(flavor = "multi_thread")]
async fn bg1_claude_code_background_support_matches_the_record() -> Result<()> {
    let version = reported_version(&require_binary("claude")?).await?;
    let probe = async |run: &CompactionRun, tui: &TuiAgent, tag: &str| {
        let projects = run.home.join(".claude/projects");
        tui.submit("BG1-CC-START").await?;
        tui.wait_for_text("BG1-CC-LAUNCHED", LAUNCH_TIMEOUT).await?;

        // The process table, read at once: CC0, CC1, CC2 and CC7B run on for
        // tens of seconds after their calls returned, CC4 was killed.
        let default_alive = run_processes(tag, "BG1-CC0-t")?;
        let explicit_alive = run_processes(tag, "BG1-CC1-DONE")?;
        let moved_alive = run_processes(tag, "BG1-CC2-t")?;
        let sleep_alive = run_processes(tag, "BG1-CC4-DONE")?;
        let background_shell = outermost(&run_processes(tag, "BG1-CC7B-DONE")?)
            .context("the CC7B background command is not running")?;
        let background_stdout = std::fs::read_link(format!("/proc/{background_shell}/fd/1"))
            .context("read the CC7B shell's standard output")?;
        let background_stderr = std::fs::read_link(format!("/proc/{background_shell}/fd/2"))
            .context("read the CC7B shell's standard error")?;

        // CC5's end: a notice naming its description. Its absence is an
        // observation too (no completion notice), not a failure here.
        let notified = wait_for_notice(&projects, "BG1-CC5 exit seven", NOTIFY_TIMEOUT).await;
        let lines = match &notified {
            Some(lines) => lines.clone(),
            None => read_only_session_lines(&projects).context("read the transcript")?,
        };
        let result = |marker: &str| call_result(&lines, marker);
        let default = result("BG1-CC0-t")?;
        let explicit = result("BG1-CC1-DONE")?;
        let moved = result("BG1-CC2-t")?;
        let killed = result("BG1-CC4-DONE")?;
        let foreground = result("BG1-CC7-FG")?;
        let background = result("BG1-CC7B-DONE")?;

        // Vacuity guards: each fact below is read from a call that ran. The
        // foreground CC7 printed its descriptors, so its shell ran; CC4's
        // result came no sooner than its 3 s timeout, so it was running then.
        let fd1 = printed_descriptor(&foreground.text, 1)
            .with_context(|| format!("the CC7 command did not run: {}", foreground.text))?;
        let fd2 = printed_descriptor(&foreground.text, 2)
            .with_context(|| format!("the CC7 command printed no fd2: {}", foreground.text))?;
        ensure!(
            killed.took_ms + BOUND_EARLY_MS >= 3_000,
            "the CC4 call answered after {} ms, before its 3 s timeout: {}",
            killed.took_ms,
            killed.text
        );

        let explicit_background = (explicit.text.contains(CLAUDE_ANCHOR)
            && explicit.took_ms < 3_000
            && !explicit_alive.is_empty())
        .then_some("run_in_background");
        let default_moved = default.text.contains(CLAUDE_ANCHOR) && !default_alive.is_empty();
        let default_bound_ms = observed_bound_ms(&default)?.filter(|_| default_moved);
        let moves_to_background = default_moved
            && moved.text.contains(CLAUDE_ANCHOR)
            && observed_bound_ms(&moved)? == Some(3_000)
            && !moved_alive.is_empty();
        let sleep_killed_at_bound = !killed.text.contains(CLAUDE_ANCHOR)
            && sleep_alive.is_empty()
            && killed.text.contains("timed out");
        let reported = reported_path(&background.text, CLAUDE_ANCHOR).with_context(|| {
            format!("the CC7B result names no output file: {}", background.text)
        })?;
        let report = (reported_path(&explicit.text, CLAUDE_ANCHOR).is_some()
            && reported_path(&moved.text, CLAUDE_ANCHOR).is_some()
            && reported_path(&default.text, CLAUDE_ANCHOR).is_some()
            && same_file(&background_stdout, &reported))
        .then_some(BackgroundReport {
            anchor: CLAUDE_ANCHOR,
            names: ReportNames::OutputFile,
        });
        // CC2 prints a line a second and was moved at 3 s; by now it has
        // printed its seventh, which no result holds. Only a notice could:
        // one in the transcript, or one only the model's requests carry.
        let exchanges = run.exchanges()?;
        let output_notice = !user_notices_with(&lines, "BG1-CC2-t7").is_empty()
            || told_afterwards(&exchanges, "BG1-CC-LAUNCHED", "BG1-CC2-t7")?;
        let notices = user_notices_with(&lines, "BG1-CC5 exit seven");
        // The notice names the call that started the command and its exit
        // status. 2.1.322 words a non-zero end "<status>failed</status>" and
        // "… failed with exit code 7" (no parentheses; observed 2026-12-20).
        let completion_notice = notices.iter().any(|text| {
            text.contains("<task-notification>")
                && text.contains("<tool-use-id>bg1-cc5</tool-use-id>")
                && text.contains("<status>failed</status>")
                && text.contains("exit code 7")
        });
        let terminal = if fd1.starts_with("/dev/pts/") || fd1.starts_with("/dev/tty") {
            CommandTerminal::Pty
        } else if fd1.starts_with("pipe:") {
            CommandTerminal::Pipes
        } else if foreground.text.contains("not a tty")
            && fd1 == fd2
            // A foreground command writes to a task output file of its own,
            // beside the background commands' files; Claude Code deletes it
            // once the call returns, so only its name and place can be checked.
            && fd1.ends_with(".output")
            && Path::new(&fd1).parent() == background_stdout.parent()
            && background_stdout == background_stderr
            && background_stdout.is_file()
        {
            CommandTerminal::OutputFile
        } else {
            bail!(
                "unrecognised standard streams: foreground fd1 {fd1} fd2 {fd2}, background \
                 stdout {} stderr {}",
                background_stdout.display(),
                background_stderr.display()
            );
        };
        let observed = ObservedRow {
            explicit_background,
            default_bound_ms,
            moves_to_background,
            sleep_killed_at_bound,
            report,
            output_notice,
            completion_notice,
            terminal,
        };
        write_report(
            run,
            format!(
                "BG1 claude_code {version}: {observed:#?}\nCC0 ({} ms): {}\nCC1 ({} ms): {}\nCC2 ({} \
             ms): {}\nCC4 ({} ms): {}\nCC7: {}\nCC7B: {} (stdout {} stderr {})\nCC5 notices: \
             {notices:?}",
                default.took_ms,
                default.text,
                explicit.took_ms,
                explicit.text,
                moved.took_ms,
                moved.text,
                killed.took_ms,
                killed.text,
                foreground.text,
                background.text,
                background_stdout.display(),
                background_stderr.display()
            ),
        )?;
        Ok::<_, anyhow::Error>(observed)
    };
    let check = |observed: ObservedRow| check_row("claude_code", &version, &observed);
    with_agent(
        "bg1-cc",
        HarnessAgent::ClaudeCode,
        "claude-code/cc_background_default.yaml",
        probe,
        check,
    )
    .await
}

/// BG1, the longest foreground bound Claude Code grants (probe CC8): the
/// model asks for an hour, and the command is moved when the agent's maximum
/// runs out. About ten minutes.
#[tokio::test(flavor = "multi_thread")]
async fn bg1_claude_code_longest_foreground_bound_matches_the_record() -> Result<()> {
    let version = reported_version(&require_binary("claude")?).await?;
    let probe = async |run: &CompactionRun, tui: &TuiAgent, tag: &str| {
        tui.submit("BG1-CC8-START").await?;
        tui.wait_for_text("BG1-CC8-LAUNCHED", LONGEST_TIMEOUT).await?;
        let alive = run_processes(tag, "BG1-CC8-t")?;
        let lines = read_only_session_lines(&run.home.join(".claude/projects"))
            .context("read the transcript")?;
        let longest = call_result(&lines, "BG1-CC8-t")?;
        write_report(
            run,
            format!(
                "BG1 claude_code {version} CC8 ({} ms, alive {alive:?}): {}",
                longest.took_ms, longest.text
            ),
        )?;
        ensure!(
            longest.text.contains(CLAUDE_ANCHOR) && !alive.is_empty(),
            "CC8 was not moved to the background: {}",
            longest.text
        );
        observed_bound_ms(&longest)?
            .with_context(|| format!("CC8's result states no bound: {}", longest.text))
    };
    let check = |observed_max: u64| check_longest("claude_code", &version, Some(observed_max));
    with_agent(
        "bg1-cc8",
        HarnessAgent::ClaudeCode,
        "claude-code/cc_background_longest_bound.yaml",
        probe,
        check,
    )
    .await
}

/// How long Codex's first turn may take: CX0 runs to the default yield (10 s
/// at 0.154), CX2 to the clamped one (30 s), and three short calls.
const CODEX_LAUNCH_TIMEOUT: Duration = Duration::from_secs(180);

/// How long Gemini CLI's first turn may take: G5 runs to the 5 s inactivity
/// timeout, the rest return within a second.
const GEMINI_LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);

/// How long after the first turn a probe watches for a turn the agent starts
/// on its own, before it puts the follow-up prompt: past the end of the
/// background command whose end it looks for (CX3 at 8 s, G5B at 20 s), with
/// room for the agent to react.
const UNPROMPTED_WAIT: Duration = Duration::from_secs(45);

/// The phrase every Codex report of a still-running command holds.
const CODEX_ANCHOR: &str = "Process running with session ID";

/// The phrase every Gemini CLI report of a backgrounded command holds.
const GEMINI_ANCHOR: &str = "Command moved to background (PID:";

/// A tool result's text: a string, the `text` of each block of a list, or
/// any other value as its JSON.
fn result_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| match block.get("text").and_then(Value::as_str) {
                Some(text) => text.to_string(),
                None => block.as_str().map_or_else(|| block.to_string(), str::to_string),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The result of the call `call_id` in `body`, a provider request: an OpenAI
/// Responses `*_call_output` item, or a Gemini `functionResponse` part, both
/// carrying the id the proxy gave the call (the scenario's `toolCallId`).
fn request_result(body: &Value, call_id: &str) -> Option<String> {
    let responses = body["input"].as_array().into_iter().flatten().find_map(|item| {
        let output = item["type"].as_str().is_some_and(|kind| kind.ends_with("_call_output"))
            && item["call_id"] == call_id;
        output.then(|| result_text(&item["output"]))
    });
    let gemini = || {
        body["contents"].as_array().into_iter().flatten().find_map(|content| {
            content["parts"].as_array().into_iter().flatten().find_map(|part| {
                let response = &part["functionResponse"];
                (response["id"] == call_id).then(|| result_text(&response["response"]))
            })
        })
    };
    // A Chat Completions `tool` message, which is how the proxy logs a Gemini
    // CLI request it serves on `/v1/chat/completions` (Gemini CLI 0.40.1 in
    // this harness): the `functionResponse.response` object arrives as a JSON
    // string, `{"output": "<the result>"}`, whose `output` is the result.
    let chat = || {
        body["messages"].as_array().into_iter().flatten().find_map(|message| {
            (message["role"] == "tool" && message["tool_call_id"] == call_id).then(|| {
                let text = result_text(&message["content"]);
                serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|value| value["output"].as_str().map(str::to_string))
                    .unwrap_or(text)
            })
        })
    };
    responses.or_else(gemini).or_else(chat)
}

/// The answer to the call `call_id` in the proxy's log: the result's text,
/// and the time from the request whose response made the call to the first
/// request that carries its result (ms). An error when the call or its result
/// is missing, or either request has no time (which would read as 0 ms).
fn exchange_call_result(exchanges: &[Exchange], call_id: &str) -> Result<CallResult> {
    let called = exchanges
        .iter()
        .find(|exchange| exchange.response_raw.contains(call_id))
        .with_context(|| format!("no response makes the call {call_id}"))?;
    let (answered, text) = exchanges
        .iter()
        .find_map(|exchange| request_result(&exchange.body, call_id).map(|text| (exchange, text)))
        .with_context(|| format!("no request carries the result of {call_id}"))?;
    let (Some(called_at), Some(answered_at)) = (called.requested_at, answered.requested_at) else {
        bail!("a request around {call_id} has no time in the proxy's log");
    };
    let took_ms = u64::try_from((answered_at - called_at).num_milliseconds())
        .with_context(|| format!("the result of {call_id} predates its call"))?;
    Ok(CallResult { text, took_ms })
}

/// Whether a request the agent sent after the turn that answered with
/// `turn_end` holds `needle`: a notice, since nothing the script put to the
/// agent holds it (each needle is built so that its command's text does not).
/// That covers a turn the agent started on its own and a notice it adds to
/// the next prompt ([`follow_up`]). An error, never `false`, when no response
/// ends that turn: a log that misses it would otherwise read as "never told".
fn told_afterwards(exchanges: &[Exchange], turn_end: &str, needle: &str) -> Result<bool> {
    let end = exchanges
        .iter()
        .position(|exchange| exchange.response_text.contains(turn_end))
        .with_context(|| format!("no response in the proxy's log ends the turn with {turn_end}"))?;
    Ok(exchanges[end + 1..]
        .iter()
        .any(|exchange| exchange.request_text().contains(needle)))
}

/// How long the follow-up prompt's request may take to reach the proxy.
const FOLLOW_UP_TIMEOUT: Duration = Duration::from_secs(120);

/// Put `prompt` to the agent once the probe's watch is over, and return the
/// proxy's log once a request holding it has been answered: an agent that
/// tells its model of a background command only with the next prompt (Gemini
/// CLI's `inject`, a reminder) shows it there.
async fn follow_up(run: &CompactionRun, tui: &TuiAgent, prompt: &str) -> Result<Vec<Exchange>> {
    tui.submit(prompt).await?;
    let deadline = tokio::time::Instant::now() + FOLLOW_UP_TIMEOUT;
    loop {
        let exchanges = run.exchanges()?;
        let answered = exchanges.iter().any(|exchange| {
            exchange.request_text().contains(prompt) && !exchange.response_raw.is_empty()
        });
        if answered {
            return Ok(exchanges);
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "no request holding {prompt} was answered within {FOLLOW_UP_TIMEOUT:?}"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// `<program> --version`'s version, whole: `x.y.z` with any pre-release or
/// build suffix it carries (`0.154.0-alpha.3`), so that the record is looked
/// up as Agent Harbor looks up the version an agent reports, and a pre-release
/// does not pass for its release.
async fn reported_version(program: &Path) -> Result<String> {
    let release = agent_version(program).await?;
    let output = tokio::process::Command::new(program)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .with_context(|| format!("{} --version", program.display()))?;
    let text = String::from_utf8_lossy(&output.stdout).to_string()
        + &String::from_utf8_lossy(&output.stderr);
    text.split_whitespace()
        .map(|word| word.trim_start_matches('v').trim_end_matches([',', ')', ';']))
        .find(|word| word.starts_with(&release))
        .map(str::to_string)
        .with_context(|| format!("{release} is not a word of {:?}", text.trim()))
}

/// The wall time a Codex result header states ("Wall time: <s> seconds"),
/// in ms, provided the call took that long.
fn codex_wall_ms(result: &CallResult) -> Result<u64> {
    let at = result
        .text
        .find("Wall time:")
        .with_context(|| format!("the result has no wall time: {}", result.text))?;
    let seconds: f64 = result.text[at + "Wall time:".len()..]
        .split_whitespace()
        .next()
        .and_then(|word| word.parse().ok())
        .with_context(|| format!("the wall time does not parse: {}", result.text))?;
    // Whole milliseconds; a wall time is a few seconds to minutes.
    let wall = (seconds * 1000.0).round() as u64;
    ensure!(
        ran_to(result.took_ms, wall),
        "the result states {wall} ms of wall time, but the call took {} ms: {}",
        result.took_ms,
        result.text
    );
    Ok(wall)
}

/// A yield bound from a wall time: the whole seconds it rounds to. The
/// agent's own bound is a round number of seconds; the wall time overshoots
/// it by the scheduling of the poll.
fn yield_bound_ms(wall_ms: u64) -> u64 {
    (wall_ms + 500) / 1000 * 1000
}

/// A process's command line, its arguments joined by spaces.
fn cmdline(pid: u32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', " "))
        .unwrap_or_default()
}

/// The terminal a command's standard output shows (`fd1=<link>`, printed by
/// the probe's descriptor command), for an agent whose commands do not share
/// one output file.
fn terminal_of(fd1: &str) -> Result<CommandTerminal> {
    if fd1.starts_with("/dev/pts/") || fd1.starts_with("/dev/tty") {
        Ok(CommandTerminal::Pty)
    } else if fd1.starts_with("pipe:") {
        Ok(CommandTerminal::Pipes)
    } else {
        bail!("unrecognised standard output {fd1}")
    }
}

/// The parameters of the `exec_command` tool Codex declares to its model, in
/// the first request of the proxy's log; an error when there is none or it
/// does not take `yield_time_ms`, the parameter the scenario drives.
fn exec_command_parameters(exchanges: &[Exchange]) -> Result<Vec<String>> {
    let tools = &exchanges.first().context("the proxy logged no request")?.body["tools"];
    let declared = tools
        .as_array()
        .into_iter()
        .flatten()
        .find(|tool| tool["name"] == "exec_command")
        .with_context(|| format!("no exec_command among the declared tools: {tools}"))?;
    let names: Vec<String> = declared["parameters"]["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, _)| name.clone())
        .collect();
    ensure!(
        names.iter().any(|name| name == "yield_time_ms"),
        "exec_command takes no yield_time_ms: {names:?}"
    );
    Ok(names)
}

/// BG1, Codex at its defaults (probes CX0 to CX4 and C6 of
/// `docs/research/Agent-Background-Commands.md`). Codex 0.154 declares no
/// parameter that asks for the background: every call yields after its bound
/// and leaves the command running in a session.
#[tokio::test(flavor = "multi_thread")]
async fn bg1_codex_background_support_matches_the_record() -> Result<()> {
    let version = reported_version(&require_binary("codex")?).await?;
    let probe = async |run: &CompactionRun, tui: &TuiAgent, tag: &str| {
        tui.submit("BG1-CX-START").await?;
        tui.wait_for_text("BG1-CX-LAUNCHED", CODEX_LAUNCH_TIMEOUT).await?;
        let default_alive = run_processes(tag, "BG1-CX0-DONE")?;
        let yielded_alive = run_processes(tag, "BG1-CX1-DONE")?;
        let clamped_alive = run_processes(tag, "BG1-CX2-DONE")?;
        // C6: the argv Agent Harbor's command-string match reads.
        let yielded_argv: Vec<String> = yielded_alive.iter().map(|pid| cmdline(*pid)).collect();
        tokio::time::sleep(UNPROMPTED_WAIT).await;
        let exchanges = follow_up(run, tui, "BG1-CX-AFTER").await?;
        let result = |id: &str| exchange_call_result(&exchanges, id);
        let default = result("bg1-cx0")?;
        let yielded = result("bg1-cx1")?;
        let clamped = result("bg1-cx2")?;
        let descriptors = result("bg1-cx4")?;
        let printing = result("bg1-cx3")?;

        // Vacuity guards: the CX4 command printed its descriptors, so its
        // shell ran. CX3 printed its first line and was yielded at the 1 s it
        // asked for, still running, so what it printed and how it ended came
        // after its call returned. CX1 returned at the 2 s it asked for, so
        // the scenario's `yield_time_ms` reaches Codex. Its live argv holds
        // the command string verbatim (C6: what a command-string match reads).
        let fd1 = printed_descriptor(&descriptors.text, 1)
            .with_context(|| format!("the CX4 command did not run: {}", descriptors.text))?;
        ensure!(
            printing.text.contains("BG1-CX3-t1")
                && printing.text.contains(CODEX_ANCHOR)
                && !printing.text.contains("BG1-CX3-DONE")
                && yield_bound_ms(codex_wall_ms(&printing)?) == 1_000,
            "the CX3 command was not yielded while it printed: {}",
            printing.text
        );
        ensure!(
            yielded.text.contains(CODEX_ANCHOR)
                && yield_bound_ms(codex_wall_ms(&yielded)?) == 2_000,
            "CX1 did not yield at the 2 s it asked for: {}",
            yielded.text
        );
        ensure!(
            yielded_argv.iter().any(|argv| argv.contains("sleep 180; echo BG1-CX1-DONE")),
            "no live CX1 process carries its command string: {yielded_argv:?}"
        );
        // The parameter the model may name to start a command in the
        // background, read from the `exec_command` Codex declares; the
        // declaration must be the one the scenario drives (it takes
        // `yield_time_ms`).
        let declared = exec_command_parameters(&exchanges)?;
        let explicit_background =
            declared
                .iter()
                .find(|name| name.contains("background"))
                .map(|name| -> &'static str {
                    // The row's field is `&'static str`; one name per test run.
                    name.clone().leak()
                });

        let default_moved = default.text.contains(CODEX_ANCHOR) && !default_alive.is_empty();
        let default_bound_ms = if default_moved {
            Some(yield_bound_ms(codex_wall_ms(&default)?))
        } else {
            None
        };
        let clamped_moved = clamped.text.contains(CODEX_ANCHOR) && !clamped_alive.is_empty();
        let longest_bound_ms = if clamped_moved {
            Some(yield_bound_ms(codex_wall_ms(&clamped)?))
        } else {
            None
        };
        let report = (yielded.text.contains(CODEX_ANCHOR) && !yielded_alive.is_empty()).then_some(
            BackgroundReport {
                anchor: CODEX_ANCHOR,
                names: ReportNames::Session,
            },
        );
        let observed = ObservedRow {
            explicit_background,
            default_bound_ms,
            moves_to_background: default_moved,
            // CX0's first word is `sleep`: moved like any other command, or
            // killed if Codex singled it out.
            sleep_killed_at_bound: !default_moved && default_alive.is_empty(),
            report,
            output_notice: told_afterwards(&exchanges, "BG1-CX-LAUNCHED", "BG1-CX3-t5")?,
            completion_notice: told_afterwards(&exchanges, "BG1-CX-LAUNCHED", "BG1-CX3-DONE")?,
            terminal: terminal_of(&fd1)?,
        };
        write_report(
            run,
            format!(
                "BG1 codex {version}: {observed:#?}\nlongest bound {longest_bound_ms:?}\nCX0 ({} ms): \
             {}\nCX1 ({} ms, argv {yielded_argv:?}): {}\nCX2 ({} ms): {}\nCX3: {}\nCX4: {}",
                default.took_ms,
                default.text,
                yielded.took_ms,
                yielded.text,
                clamped.took_ms,
                clamped.text,
                printing.text,
                descriptors.text
            ),
        )?;
        Ok::<_, anyhow::Error>((observed, longest_bound_ms))
    };
    let check = |(observed, longest): (ObservedRow, Option<u64>)| {
        check_row("codex", &version, &observed)?;
        check_longest("codex", &version, longest)
    };
    with_agent(
        "bg1-cx",
        HarnessAgent::Codex,
        "codex/cx_background_default.yaml",
        probe,
        check,
    )
    .await
}

/// BG1, Gemini CLI in its interactive TUI (probes G2, G2X, G4, G5 and G5B of
/// `docs/research/Agent-Background-Commands.md`), with a 5 s inactivity
/// timeout. Gemini CLI never moves a foreground command to the background on
/// its own; its bound is an inactivity timeout that cancels the command, which
/// the record does not hold as a foreground bound (the anti-halting resolver
/// must not wait on it for a command that prints).
#[tokio::test(flavor = "multi_thread")]
async fn bg1_gemini_cli_background_support_matches_the_record() -> Result<()> {
    let version = reported_version(&require_binary("gemini")?).await?;
    let probe = async |run: &CompactionRun, tui: &TuiAgent, tag: &str| {
        tui.submit("BG1-GM-START").await?;
        tui.wait_for_text("BG1-GM-LAUNCHED", GEMINI_LAUNCH_TIMEOUT).await?;
        let background_alive = run_processes(tag, "BG1-G2-t")?;
        let silent_foreground_alive = run_processes(tag, "BG1-G5-DONE")?;
        let silent_background_alive = run_processes(tag, "BG1-G5B-")?;
        tokio::time::sleep(UNPROMPTED_WAIT).await;
        let exchanges = follow_up(run, tui, "BG1-GM-AFTER").await?;
        let result = |id: &str| exchange_call_result(&exchanges, id);
        let terminal = result("bg1-g4")?;
        let silent_foreground = result("bg1-g5")?;
        let background = result("bg1-g2")?;
        let silent_background = result("bg1-g5b")?;
        let exited = result("bg1-g2x")?;

        // Vacuity guard: the G4 command printed which kind of output it had,
        // so the shell ran.
        let terminal = if terminal.text.contains("BG1-G4-TTY") {
            CommandTerminal::Pty
        } else if terminal.text.contains("BG1-G4-PIPE") {
            CommandTerminal::Pipes
        } else {
            bail!("the G4 command did not run: {}", terminal.text);
        };

        // The pid the report names must be the command's: its shell, or the
        // parent of the loop's processes.
        let named_pid = background.text.find(GEMINI_ANCHOR).and_then(|at| {
            background.text[at + GEMINI_ANCHOR.len()..]
                .trim_start()
                .split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse::<u32>()
                .ok()
        });
        let names_the_command = named_pid.is_some_and(|pid| {
            background_alive.contains(&pid) || cmdline(pid).contains("BG1-G2-t")
        });
        // A background command runs on past the inactivity timeout that
        // cancels a silent foreground one: G5B, silent for 20 s, is alive.
        let explicit_background = (names_the_command
            && !background_alive.is_empty()
            && !silent_background_alive.is_empty())
        .then_some("is_background");
        // The anchor heads the report for a command that already exited, too.
        let report = (names_the_command && exited.text.contains(GEMINI_ANCHOR)).then_some(
            BackgroundReport {
                anchor: GEMINI_ANCHOR,
                names: ReportNames::Pid,
            },
        );
        // Vacuity guard: G5, a silent foreground command, met the 5 s
        // inactivity timeout the run set, so "not moved" is what Gemini CLI
        // did at its bound, not a command that simply finished.
        let moved =
            silent_foreground.text.contains(GEMINI_ANCHOR) && !silent_foreground_alive.is_empty();
        ensure!(
            moved
                || (silent_foreground.text.contains("automatically cancelled")
                    && ran_to(silent_foreground.took_ms, 5_000)
                    && silent_foreground_alive.is_empty()),
            "G5 neither moved nor met the 5 s inactivity timeout ({} ms, alive \
             {silent_foreground_alive:?}): {}",
            silent_foreground.took_ms,
            silent_foreground.text
        );
        let observed = ObservedRow {
            explicit_background,
            default_bound_ms: moved.then(|| yield_bound_ms(silent_foreground.took_ms)),
            moves_to_background: moved,
            // The field is about a bound that moves other commands and kills
            // `sleep` (Claude Code). Gemini CLI's inactivity timeout cancels
            // every silent command, G5's `sleep` among them, and moves none.
            sleep_killed_at_bound: false,
            report,
            output_notice: told_afterwards(&exchanges, "BG1-GM-LAUNCHED", "BG1-G2-t20")?,
            completion_notice: told_afterwards(&exchanges, "BG1-GM-LAUNCHED", "BG1-G5B-DONE")?,
            terminal,
        };
        write_report(
            run,
            format!(
                "BG1 gemini {version}: {observed:#?}\nG2 ({} ms, named {named_pid:?}, alive \
             {background_alive:?}): {}\nG2X ({} ms): {}\nG5 foreground ({} ms, alive \
             {silent_foreground_alive:?}): {}\nG5B ({} ms, alive {silent_background_alive:?}): {}",
                background.took_ms,
                background.text,
                exited.took_ms,
                exited.text,
                silent_foreground.took_ms,
                silent_foreground.text,
                silent_background.took_ms,
                silent_background.text
            ),
        )?;
        Ok::<_, anyhow::Error>(observed)
    };
    let check = |observed: ObservedRow| check_row("gemini", &version, &observed);
    with_agent(
        "bg1-gm",
        HarnessAgent::Gemini,
        "gemini-cli/gm_background_default.yaml",
        probe,
        check,
    )
    .await
}
