// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Implementation of `ah agent replay` command
//
// Replays recorded agent sessions and displays the final terminal state,
// either by fast-forwarding through the recording or by simulating
// the original timing.

use crate::record::CliGutterPosition;
use crate::theme::Theme;
use crate::viewer::{ViewerConfig, ViewerEventLoop, build_session_viewer_view_model};
use ah_recorder::{REPLAY_SCROLLBACK_LINES, replay_ahr_file};
use anyhow::{Context, Result};
use clap::Parser;
use std::io::Write;
use std::path::PathBuf;

/// Replay a recorded agent session
#[derive(Parser, Debug, Clone)]
pub struct ReplayArgs {
    /// Path to the .ahr recording file or session ID
    #[arg(value_name = "SESSION")]
    pub session: String,

    /// Fast-forward replay: immediately show final terminal state
    #[arg(long)]
    pub fast: bool,

    /// With `--fast`: show the terminal as it was at this moment instead of at
    /// the end. Unix milliseconds (as the LLM traffic views show an exchange's
    /// start) or an RFC 3339 time (`specs/ah-agent-record.md`, `--at`).
    #[arg(
        long,
        value_name = "TIME",
        requires = "fast",
        conflicts_with = "viewer"
    )]
    pub at: Option<String>,

    /// Interactive viewer mode: load recording into live viewer for testing
    #[arg(long)]
    pub viewer: bool,

    /// Don't emit ANSI color codes in output
    #[arg(long)]
    pub no_colors: bool,

    /// Print metadata and stats instead of rendering output
    #[arg(long)]
    pub print_meta: bool,

    /// Print the session's captured LLM traffic instead of rendering output:
    /// every request and response the agent exchanged through the LLM proxy,
    /// redacted, linked to its `LlmRequest`. Captured only with `[monitoring]
    /// record-llm-traffic-in-ahr = true` (`specs/Halt-Discovery.md` § "LLM
    /// traffic capture in AHR").
    #[arg(long, conflicts_with_all = ["print_meta", "fast", "viewer"])]
    pub print_llm_traffic: bool,

    /// With `--print-llm-traffic`: print one JSON document
    /// (`ah_recorder::llm_traffic::LlmTrafficReport`) instead of text.
    #[arg(long, requires = "print_llm_traffic")]
    pub json: bool,

    /// With `--viewer`: the view the viewer opens in, `native` (the agent's
    /// terminal) or `activity` (the Agent Activity view). Either way the
    /// viewer is the session viewer, whose runtime switch flips between the
    /// two (`specs/ah-agent-record.md` § `--viewer` with `--ui`, `--theme`
    /// and `--frozen`).
    #[arg(long, value_enum, value_name = "UI", requires = "viewer")]
    pub ui: Option<ReplayUi>,

    /// The theme for this run: a bundled theme's name or a TOML file,
    /// overriding the `[tui] theme` setting (`specs/TUI-Color-Theme.md`
    /// TCT-AREQ1).
    #[arg(long, value_name = "NAME|FILE")]
    pub theme: Option<String>,

    /// With `--viewer`: open with the whole recording applied and the clock
    /// stopped at its last record, animations at their first frame, and no
    /// query to the terminal, so the same recording and keys give the same
    /// screen every time (the Storybook captures of the TUI). Keys still work.
    #[arg(long, requires = "viewer")]
    pub frozen: bool,

    /// The Agent Activity view's card style for this run, `bands` or
    /// `outlined`, overriding `[tui] activity-card-style`
    /// (`specs/Agent-Activity-TUI-PRD.md` AAT-AREQ3).
    #[arg(long, value_name = "STYLE", value_parser = ["bands", "outlined"])]
    pub card_style: Option<String>,

    /// Deprecated and ignored. The viewer draws no snapshot-indicator gutter
    /// (`specs/ah-agent-record.md` §3).
    #[arg(long, value_enum, hide = true)]
    pub gutter: Option<CliGutterPosition>,

    /// The version line of the `ah` binary that runs this replay, as
    /// `ah --version` prints it after `ah ` (`ah_cli::version`'s
    /// `long_version_string`): the viewer's version item and its version
    /// popup's `This machine` row show it
    /// (`specs/Session-Viewer-Status-Bar.md` § Version popup, "In a
    /// replay"). Set in process by that binary, as for `RecordArgs`, never a
    /// flag; `None` reads `unknown`.
    #[arg(skip)]
    pub ah_version: Option<String>,

    /// The `[tui]` settings of the configuration the invoking binary loaded:
    /// their `theme` and `high-contrast` choose the theme unless `--theme`
    /// is given. Set in process, never a flag; `None` reads the defaults.
    #[arg(skip)]
    pub tui_config: Option<crate::tui_config::TuiConfig>,
}

/// The view `ah agent replay --viewer --ui` opens in.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayUi {
    /// The agent's own terminal (the native SessionViewer).
    Native,
    /// The Agent Activity view.
    Activity,
}

/// The theme a replay draws with: `--theme`, else the `[tui]` settings'
/// (`theme`, `high-contrast`). `--frozen` never queries the terminal
/// (`specs/TUI-Color-Theme.md` TCT-AREQ2).
fn replay_theme(
    choice: Option<&str>,
    tui: Option<&crate::tui_config::TuiConfig>,
    frozen: bool,
) -> Result<Theme> {
    let tui = tui.cloned().unwrap_or_default();
    let probe = if frozen {
        crate::theme::BackgroundProbe::Environment
    } else {
        crate::theme::BackgroundProbe::Query
    };
    let mut theme = Theme::resolve(
        choice.or(tui.theme.as_deref()),
        tui.high_contrast.unwrap_or(false),
        probe,
    )
    .context("--theme")?;
    apply_card_style(&mut theme, tui.activity_card_style.as_deref());
    if !frozen {
        theme.apply_terminal_quirks();
    }
    Ok(theme)
}

/// `--card-style`, when given, over the configured card style.
fn apply_card_style(theme: &mut Theme, style: Option<&str>) {
    if let Some(style) = style.and_then(crate::theme::ActivityCardStyle::from_name) {
        theme.activity_card_style = style;
    }
}

/// Execute the replay command
pub async fn execute(args: ReplayArgs) -> Result<()> {
    // For now, assume the session argument is a path to an .ahr file
    let ahr_path = PathBuf::from(&args.session);

    if !ahr_path.exists() {
        anyhow::bail!("Recording file not found: {}", args.session);
    }

    if args.print_llm_traffic {
        print_llm_traffic(&ahr_path, args.json)?;
    } else if args.print_meta {
        // Print metadata and stats
        print_metadata(&ahr_path).await?;
    } else if args.viewer && (args.ui.is_some() || args.frozen) {
        // The session viewer over the recording, in the view `--ui` names.
        let mut theme = replay_theme(args.theme.as_deref(), args.tui_config.as_ref(), args.frozen)?;
        apply_card_style(&mut theme, args.card_style.as_deref());
        run_session_viewer_replay(
            &ahr_path,
            args.ui.unwrap_or(ReplayUi::Native),
            theme,
            args.frozen,
        )
        .await?;
    } else if args.viewer {
        // Interactive viewer mode: load recording into live viewer
        let mut theme = replay_theme(args.theme.as_deref(), args.tui_config.as_ref(), false)?;
        apply_card_style(&mut theme, args.card_style.as_deref());
        run_viewer_mode(&ahr_path, args.ah_version.as_deref(), theme).await?;
    } else if args.fast {
        // Fast-forward replay: immediately show final state
        let until_ts_ns = args.at.as_deref().map(parse_moment_ns).transpose()?;
        fast_replay(&ahr_path, args.no_colors, until_ts_ns).await?;
    } else {
        // Timed replay: simulate original timing (not yet implemented)
        anyhow::bail!("Timed replay not yet implemented. Use --fast or --viewer for replay.");
    }

    Ok(())
}

/// Print the recording's captured LLM traffic (HD-AREQ5).
#[allow(clippy::disallowed_methods)]
fn print_llm_traffic(ahr_path: &PathBuf, json: bool) -> Result<()> {
    let report = ah_recorder::llm_traffic::llm_traffic_from_ahr(ahr_path)
        .with_context(|| format!("Failed to read {}", ahr_path.display()))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", report.render_text());
    }
    Ok(())
}

/// Print metadata and statistics about the recording
#[allow(clippy::disallowed_methods)]
async fn print_metadata(ahr_path: &PathBuf) -> Result<()> {
    let replay_result =
        replay_ahr_file(ahr_path).context("Failed to replay recording for metadata")?;

    println!("Recording: {}", ahr_path.display());
    println!(
        "Initial terminal size: {}x{}",
        replay_result.initial_cols, replay_result.initial_rows
    );
    println!("Total bytes processed: {}", replay_result.total_bytes);

    // Count snapshots from events
    let snapshot_count = replay_result
        .events
        .iter()
        .filter(|e| matches!(e, ah_recorder::AhrEvent::Snapshot { .. }))
        .count();
    println!("Snapshots: {}", snapshot_count);

    if snapshot_count > 0 {
        println!("\nSnapshots:");
        for event in &replay_result.events {
            if let ah_recorder::AhrEvent::Snapshot(snapshot) = event {
                let label = snapshot.label.as_deref().unwrap_or("<unnamed>");
                println!("  {}: {} (ts_ns {})", snapshot.ts_ns, label, snapshot.ts_ns);
            }
        }
    }

    Ok(())
}

/// A moment given to `--at`, as AHR record time (Unix nanoseconds): Unix
/// milliseconds, or an RFC 3339 time.
pub fn parse_moment_ns(text: &str) -> Result<u64> {
    let text = text.trim();
    if let Ok(ms) = text.parse::<u64>() {
        return ms
            .checked_mul(1_000_000)
            .with_context(|| format!("--at {text}: the time is out of range"));
    }
    let time = chrono::DateTime::parse_from_rfc3339(text).map_err(|_| {
        anyhow::anyhow!("--at {text:?}: expected Unix milliseconds or an RFC 3339 time")
    })?;
    time.timestamp_nanos_opt()
        .and_then(|ns| u64::try_from(ns).ok())
        .with_context(|| format!("--at {text}: the time is out of range"))
}

/// Fast-forward replay: print the terminal as the recording left it at the
/// end, or at `until_ts_ns` (`--at`).
async fn fast_replay(ahr_path: &PathBuf, no_colors: bool, until_ts_ns: Option<u64>) -> Result<()> {
    let replay_result = replay_ahr_file(ahr_path).context("Failed to replay recording")?;
    let terminal_state = ah_recorder::terminal_state_at(&replay_result, until_ts_ns).state;

    let mut stdout = std::io::stdout().lock();
    write_final_state(&terminal_state, no_colors, &mut stdout)
        .and_then(|()| stdout.flush())
        .context("Failed to print the final terminal state")?;

    Ok(())
}

/// Ends every coloured line, so the attributes a line ends in reach neither the
/// next line (whose formatted bytes assume default attributes) nor the shell
/// prompt after the output.
const SGR_RESET: &[u8] = b"\x1b[0m";

/// Write the final state `ah agent replay --fast` prints: every held line,
/// oldest to newest, with the agent's colours and attributes unless
/// `no_colors` (`specs/ah-agent-record.md`, `--fast` and `--no-colors`).
///
/// The held lines are walked in the absolute numbering and `TerminalState`
/// converts to its in-memory index (`specs/ah-agent-record.md` section 7.7),
/// as `branch-points` does.
pub fn write_final_state(
    terminal_state: &ah_recorder::TerminalState,
    no_colors: bool,
    out: &mut impl Write,
) -> std::io::Result<()> {
    let first_held = terminal_state.first_line_index_in_memory().as_usize();
    let end_held = terminal_state.total_output_lines();
    for line_idx in (first_held..end_held).map(ah_recorder::LineIndex) {
        // Every index in the held range has content; the fallback only guards
        // against the range and the accessor ever disagreeing.
        if no_colors {
            let plain = terminal_state.line_content_by_line_index(line_idx).unwrap_or_default();
            out.write_all(plain.as_bytes())?;
        } else {
            let formatted = terminal_state
                .line_content_by_line_index_formatted(line_idx)
                .unwrap_or_default();
            out.write_all(&formatted)?;
            out.write_all(SGR_RESET)?;
        }
        out.write_all(b"\n")?;
    }
    Ok(())
}

/// The replay viewer's view model and configuration for a replayed
/// recording: the recording's terminal at its recorded size, every data
/// record, resize and snapshot replayed in order, so the snapshots sit at
/// their positions.
pub fn replay_view_model(
    replay_result: &ah_recorder::ReplayResult,
) -> (
    crate::view_model::session_viewer_model::SessionViewerViewModel,
    ViewerConfig,
) {
    // Create viewer configuration (viewer gets full terminal size, display area calculated internally)
    let config = ViewerConfig {
        terminal_cols: replay_result.initial_cols,
        terminal_rows: replay_result.initial_rows,
        scrollback: 1000,
        is_replay_mode: true,
    };

    let mut recording_state = ah_recorder::TerminalState::new_with_scrollback(
        replay_result.initial_rows,
        replay_result.initial_cols,
        REPLAY_SCROLLBACK_LINES,
    );
    for event in &replay_result.events {
        match event {
            ah_recorder::AhrEvent::Data { data, .. } => {
                recording_state.process_data(data);
            }
            ah_recorder::AhrEvent::Snapshot(snapshot) => {
                recording_state.record_snapshot(snapshot.clone());
            }
            ah_recorder::AhrEvent::Resize { cols, rows, .. } => {
                recording_state.resize(*cols, *rows);
            }
            ah_recorder::AhrEvent::AgentEvent { .. } => {
                // Agent events don't affect terminal state
            }
        }
    }

    let recording_terminal_state = std::rc::Rc::new(std::cell::RefCell::new(recording_state));
    let view_model =
        build_session_viewer_view_model(recording_terminal_state, &config, None, &Theme::default());
    (view_model, config)
}

/// Give `viewer` what the recording `events` and the `ah` binary that runs
/// the replay supply besides the terminal:
///
/// - the usage source (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ3): the
///   recording's usage records, with the lineage of a resumed conversation
///   from the local daemon's store, partial when that is out of reach
///   (LRC-AREQ2); `N% ctx`, the cost and the spending rate follow them, and
///   a recording without usage records shows none;
/// - `settings`: the user's `tui.status-bar` settings and `[tui.keymap]`, the
///   leader's binding among them (LRK-AREQ9);
/// - the version popup's sources (§ Version popup, "In a replay"): the local
///   version `ah_version` (`ah --version`'s line after `ah `), this machine's
///   daemon for the hubs, and the agent the recording's `session_metadata`
///   event names ([`recorded_agent`]);
/// - the recorded session's id ([`recorded_session_id`]), which each
///   contributed status row widget's plugin is told with the view
///   (`specs/Plugin-Framework.md` § Per-viewer slot content).
pub async fn configure_replay_viewer(
    viewer: &mut crate::viewer::ReplayViewer,
    events: &[ah_recorder::AhrEvent],
    settings: &crate::settings::Settings,
    ah_version: Option<&str>,
) {
    let usage = recording_usage_with_lineage(events).await;
    viewer.set_session_usage_with_settings(usage, settings);
    viewer.set_viewed_session(recorded_session_id(events));
    // The recording's events, folded for the Session Analytics view the halts
    // popup's `Open analytics` opens (`specs/Session-Viewer-Status-Bar.md`
    // § "Open analytics in the recorder and the viewers").
    viewer.set_session_events(&recorded_contract_events(events));
    // The replay host's prevented-halts publication for this recording
    // (`specs/Prevented-Halts-Metric.md` PHM-AREQ1). A replay has no daemon
    // and no recorder behind it: this process hosts the session, so it folds
    // the count here — with the one shared component, never a rule of its own
    // — and hands the view model the number to display.
    if let ah_core::SessionEvent::PreventedHalts { count, leaves, .. } =
        recording_prevented_halts(events)
    {
        viewer.view_model_mut().set_halts_prevented(count as usize);
        viewer.view_model_mut().set_halts_leaves(leaves);
    }
    let agent = recorded_agent(events);
    // A built-in indicator the recorded agent shows on its own screen, at the
    // version the recording names, is hidden from the native row
    // (SVSB-AREQ16, ACM-AREQ2).
    viewer
        .view_model_mut()
        .set_agent_screen_facts(crate::view::status_bar::agent_screen_facts(
            agent.software,
            agent.version.as_deref(),
        ));
    viewer.set_version_sources(crate::view_model::version_popup::VersionSources {
        local: ah_version.map(crate::view_model::version_popup::LocalVersion::from_version_line),
        daemon_pid_file: None,
        agent_software: agent.software,
        agent_version: agent.version,
        agent_pending: false,
        replay: true,
    });
}

/// The session id a recording's last `session_metadata` event names (its
/// `targetSessionId`, which the recorder writes from the launch's session),
/// or `None` when it names none or the recording has no such event.
pub fn recorded_session_id(events: &[ah_recorder::AhrEvent]) -> Option<String> {
    contract_session_id(&recorded_contract_events(events))
}

/// The session id the last `session_metadata` event of `events` names, or
/// `None` ([`recorded_session_id`] over a recording's decoded events).
pub fn contract_session_id(events: &[ah_rest_api_contract::SessionEvent]) -> Option<String> {
    use ah_rest_api_contract::SessionEvent;
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            SessionEvent::Orchestration(orchestration)
                if orchestration.kind.as_slice() == b"session_metadata" =>
            {
                Some(orchestration.target_session_id.clone())
            }
            _ => None,
        })
        .flatten()
        .and_then(|id| String::from_utf8(id).ok())
        .filter(|id| !id.is_empty())
}

/// The agent a recording's `session_metadata` event names: the software of
/// its `agent.agent.software` and the version of its `agent.agent.version`
/// (the launcher's `--version` probe, written by the recorder's
/// `session_metadata_event`). The last such event holds. A recording without
/// the event, or whose event does not parse, names neither; a stand-in
/// version is kept here and read as `unknown` by the popup
/// (`ah_rest_api_contract::reported_agent_detail`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordedAgent {
    pub software: Option<ah_domain_types::AgentSoftware>,
    pub version: Option<String>,
}

/// See [`RecordedAgent`].
pub fn recorded_agent(events: &[ah_recorder::AhrEvent]) -> RecordedAgent {
    use ah_rest_api_contract::SessionEvent;
    events
        .iter()
        .filter_map(|event| match event {
            ah_recorder::AhrEvent::AgentEvent { payload, .. } => {
                serde_json::from_slice::<SessionEvent>(payload).ok()
            }
            _ => None,
        })
        .filter_map(|event| match event {
            SessionEvent::Orchestration(orchestration)
                if orchestration.kind.as_slice() == b"session_metadata" =>
            {
                Some(orchestration.payload)
            }
            _ => None,
        })
        // The last event holds: search from the end, so only the events
        // after the last `session_metadata` are decoded.
        .next_back()
        .map(|payload| {
            let metadata = payload
                .as_deref()
                .and_then(|payload| serde_json::from_slice::<serde_json::Value>(payload).ok());
            let build = metadata.as_ref().map(|metadata| &metadata["agent"]["agent"]);
            RecordedAgent {
                software: build.and_then(|build| {
                    serde_json::from_value::<ah_domain_types::AgentSoftware>(
                        build["software"].clone(),
                    )
                    .ok()
                }),
                version: build.and_then(|build| build["version"].as_str()).map(str::to_string),
            }
        })
        .unwrap_or_default()
}

/// Run the viewer in interactive mode: the `.ahr` replay viewer over the
/// recording at `ahr_path`, whose version item and popup name `ah_version`.
async fn run_viewer_mode(ahr_path: &PathBuf, ah_version: Option<&str>, theme: Theme) -> Result<()> {
    let replay_result =
        replay_ahr_file(ahr_path).context("Failed to replay recording for viewer")?;
    let (view_model, config) = replay_view_model(&replay_result);

    // Create local task manager for instruction-based task creation
    let task_manager = ah_tui_multiplexer::create_session_viewer_task_manager()
        .await
        .expect("Failed to create local task manager");

    // Create event loop for the viewer (replay doesn't receive new snapshots)
    let mut event_loop = ViewerEventLoop::new(view_model, config.clone(), task_manager, theme)
        .context("Failed to create viewer event loop")?;
    let viewer = event_loop.viewer_mut();
    viewer.set_leader_form(crate::live_keys::LeaderForm::detect());
    configure_replay_viewer(
        viewer,
        &replay_result.events,
        &crate::settings::Settings::from_config().unwrap_or_default(),
        ah_version,
    )
    .await;

    // Run the viewer event loop
    event_loop.run().await?;

    Ok(())
}

/// The recording's session events for the session viewer
/// ([`crate::session_viewer_deps::RecordedReplay`]): every `AgentEvent`
/// record that is a contract session event, lowered to the core event the
/// Agent Activity model folds, with its record's time, and the replay host's
/// prevented-halts publication at the end ([`recording_prevented_halts`]).
/// The recording's first and last record times bound the clock.
pub fn recorded_replay(
    events: &[ah_recorder::AhrEvent],
    frozen: bool,
) -> crate::session_viewer_deps::RecordedReplay {
    let record_ts = |event: &ah_recorder::AhrEvent| match event {
        ah_recorder::AhrEvent::Data { ts_ns, .. }
        | ah_recorder::AhrEvent::Resize { ts_ns, .. }
        | ah_recorder::AhrEvent::AgentEvent { ts_ns, .. } => *ts_ns,
        ah_recorder::AhrEvent::Snapshot(snapshot) => snapshot.ts_ns,
    };
    let start_ts_ns = events.iter().map(record_ts).min().unwrap_or(0);
    let end_ts_ns = events.iter().map(record_ts).max().unwrap_or(0);
    let mut session_events: Vec<(u64, ah_core::SessionEvent)> = events
        .iter()
        .filter_map(|event| match event {
            ah_recorder::AhrEvent::AgentEvent { ts_ns, payload, .. } => {
                serde_json::from_slice::<ah_rest_api_contract::SessionEvent>(payload)
                    .ok()
                    .filter(crate::view_model::hydration::shown_in_timeline)
                    .map(|event| (*ts_ns, ah_core::session_event_from_contract(event)))
                    .filter(|(_, event)| !is_debug_log(event))
            }
            _ => None,
        })
        .collect();
    // A tool's result never comes before its call: the recorder can stamp
    // the result (from the command trace) before it reads the call from the
    // agent's session file. Such a result takes its call's time, as the
    // WebUI's export does, so the call's card is the one it completes.
    let mut called_at = std::collections::HashMap::new();
    for (ts_ns, event) in &session_events {
        if let ah_core::SessionEvent::ToolUse {
            tool_execution_id, ..
        } = event
        {
            called_at.entry(tool_execution_id.clone()).or_insert(*ts_ns);
        }
    }
    for (ts_ns, event) in &mut session_events {
        if let ah_core::SessionEvent::ToolResult {
            tool_execution_id, ..
        } = event
        {
            if let Some(call) = called_at.get(tool_execution_id.as_str()) {
                *ts_ns = (*ts_ns).max(*call);
            }
        }
    }
    // Folded in time order (a result after its call at the same time): the
    // recorder can stamp a record before one written ahead of it.
    session_events.sort_by_key(|(ts_ns, event)| {
        (
            *ts_ns,
            matches!(event, ah_core::SessionEvent::ToolResult { .. }),
        )
    });
    session_events.push((end_ts_ns, recording_prevented_halts(events)));
    crate::session_viewer_deps::RecordedReplay {
        events: session_events,
        start_ts_ns,
        end_ts_ns,
        frozen,
    }
}

/// A debug- or trace-level line (captured LLM traffic, a wait's kind, the
/// badge facts): kept in the recording for hydration, not shown as a card,
/// as the WebUI's export does.
fn is_debug_log(event: &ah_core::SessionEvent) -> bool {
    matches!(
        event,
        ah_core::SessionEvent::Log {
            level: ah_domain_types::task::LogLevel::Debug | ah_domain_types::task::LogLevel::Trace,
            ..
        }
    )
}

/// `ah agent replay --viewer --ui` (and `--frozen`): the session viewer
/// over the recording, the native view's terminal as the recording left it
/// and the Agent Activity view folded from its session events, opening in
/// `ui` (`specs/ah-agent-record.md` § `--viewer` with `--ui`, `--theme` and
/// `--frozen`).
async fn run_session_viewer_replay(
    ahr_path: &PathBuf,
    ui: ReplayUi,
    theme: Theme,
    frozen: bool,
) -> Result<()> {
    use crate::session_viewer_deps::{AgentSessionDependencies, AgentSessionUiMode};
    let replay_result =
        replay_ahr_file(ahr_path).context("Failed to replay recording for viewer")?;
    let (view_model, viewer_config) = replay_view_model(&replay_result);
    let recording_terminal_state = view_model.recording_terminal_state.clone();
    let task_manager = ah_tui_multiplexer::create_session_viewer_task_manager()
        .await
        .map_err(|error| anyhow::anyhow!("Failed to create the task manager: {error}"))?;
    let agent = recorded_agent(&replay_result.events);
    let settings = crate::settings::Settings::from_config().unwrap_or_default();
    let mut deps = AgentSessionDependencies::session_viewer(
        recording_terminal_state,
        viewer_config,
        task_manager,
        None,
    );
    deps.settings = settings;
    deps.theme = theme;
    deps.terminal_config = crate::terminal::TerminalConfig {
        alternate_screen: true,
        mouse_capture: true,
        bracketed_paste: true,
        ..crate::terminal::TerminalConfig::minimal()
    };
    deps.ui_mode = match ui {
        ReplayUi::Native => AgentSessionUiMode::SessionViewer,
        ReplayUi::Activity => AgentSessionUiMode::AgentActivity,
    };
    // A replay launches nothing: its composer is not shown.
    deps.show_task_entry = false;
    deps.session_id = None;
    deps.agent_display_name =
        agent.software.map(|software| software.short_display_name().to_string());
    deps.status_row_facts = crate::session_viewer_deps::SessionStatusRowFacts {
        agent_software: agent.software,
        fs_snapshot_mode: Default::default(),
        agent_screen_facts: crate::view::status_bar::agent_screen_facts(
            agent.software,
            agent.version.as_deref(),
        ),
    };
    deps.recorded_replay = Some(recorded_replay(&replay_result.events, frozen));
    deps.recorded_session_events = recorded_contract_events(&replay_result.events);
    crate::agent_session_loop::run_session_viewer(deps).await
}

/// A recording's usage source: its usage records fed through the viewers'
/// one usage source ([`crate::view_model::context_breakdown::SessionUsage`]);
/// not attached when the recording holds none.
pub fn recording_usage(
    events: &[ah_recorder::AhrEvent],
) -> crate::view_model::context_breakdown::SessionUsage {
    let mut usage = crate::view_model::context_breakdown::SessionUsage::default();
    for event in crate::view_model::recorded_usage_events(events) {
        usage.ingest_event(&event);
    }
    usage
}

/// The replay viewer's usage source: [`recording_usage`] and the lineage of
/// the conversation the recording continues (LRC-AREQ2), resolved from the
/// local daemon's store, or partial when that is out of reach and the launch
/// resumed (`crate::lineage::recorded_lineage_event`).
pub async fn recording_usage_with_lineage(
    events: &[ah_recorder::AhrEvent],
) -> crate::view_model::context_breakdown::SessionUsage {
    let mut usage = recording_usage(events);
    let recorded = crate::view_model::recorded_usage_events(events);
    if let Some(lineage) = crate::lineage::recorded_lineage_event(&recorded).await {
        usage.ingest_event(&lineage);
    }
    usage
}

/// Every contract session event a recording's `AgentEvent` records carry, in
/// recorded order. A payload that is not a contract event is skipped (an older
/// recording, or a record of another shape).
pub(crate) fn recorded_contract_events(
    events: &[ah_recorder::AhrEvent],
) -> Vec<ah_rest_api_contract::SessionEvent> {
    events
        .iter()
        .filter_map(|event| match event {
            ah_recorder::AhrEvent::AgentEvent { payload, .. } => {
                serde_json::from_slice::<ah_rest_api_contract::SessionEvent>(payload).ok()
            }
            _ => None,
        })
        .collect()
}

/// The replay host's **publication** of the recording's prevented-halts count
/// (`specs/Prevented-Halts-Metric.md` PHM-AREQ1), as the
/// `ah_core::SessionEvent::PreventedHalts` a live session's host would send.
///
/// A replayed recording has neither a daemon nor a live recorder behind it, so
/// the replaying process is the one that hosts the session: it folds the
/// recording's own objective events through
/// [`ah_analytics::SessionPreventedHalts`] — the single implementation of the
/// selection and the per-episode dedup — and publishes the level. The viewer
/// only displays it; nothing in the view models counts anything.
///
/// A recording with no qualifying events publishes zero, which is the truth
/// about it rather than a missing value.
pub fn recording_prevented_halts(events: &[ah_recorder::AhrEvent]) -> ah_core::SessionEvent {
    let mut halts =
        ah_analytics::SessionPreventedHalts::new(recorded_session_id(events).unwrap_or_default());
    let publication = halts.publish_history(&recorded_contract_events(events));
    ah_core::rest_task_manager::session_event_from_contract(publication)
}

/// The prevented-halt episodes of a recording, each in its final leaf, and
/// the level they publish: the same fold as [`recording_prevented_halts`]
/// (the same session id, the same recorded contract events, the one
/// [`ah_analytics::SessionPreventedHalts`]), with the episodes behind it.
///
/// The developer tool `ah session-file inspect-ahr --prevented-halts`
/// (`specs/Prevented-Halts-Metric.md` § "The developer tool") prints this, so
/// its totals are the replay host's publication for the recording.
pub fn recording_prevented_halt_episodes(
    events: &[ah_recorder::AhrEvent],
) -> ah_analytics::PreventedHaltEpisodes {
    let mut halts =
        ah_analytics::SessionPreventedHalts::new(recorded_session_id(events).unwrap_or_default());
    halts.episodes_of_history(&recorded_contract_events(events))
}

/// The `N% ctx` of a recording ([`recording_usage`]); `None` when it holds no
/// usage records.
pub fn recording_context_percent(events: &[ah_recorder::AhrEvent]) -> Option<u8> {
    recording_usage(events).context_percent()
}

/// Strip ANSI escape sequences from text
#[cfg(test)]
fn strip_ansi_codes(text: &str) -> String {
    // Simple ANSI escape sequence stripper
    // This is a basic implementation - a more robust version would use a proper ANSI parser
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();

    // Allow while_let_on_iterator for explicit peek/next control
    #[allow(clippy::while_let_on_iterator)]
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            // Start of ANSI escape sequence
            if let Some('[') = chars.peek() {
                chars.next(); // consume '['
                // Skip until we find a letter (end of sequence)
                while let Some(c) = chars.next() {
                    if c.is_ascii_alphabetic() || c == '@' {
                        break;
                    }
                }
            }
        } else {
            result.push(ch);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A terminal of `rows` x 40 that has processed `data`, with `scrollback`
    /// lines of scrollback above the screen.
    fn terminal_after(rows: u16, scrollback: usize, data: &[u8]) -> ah_recorder::TerminalState {
        let mut terminal_state =
            ah_recorder::TerminalState::new_with_scrollback(rows, 40, scrollback);
        terminal_state.process_data(data);
        terminal_state
    }

    /// What `--fast` prints for `terminal_state`, with or without colours.
    fn final_state(terminal_state: &ah_recorder::TerminalState, no_colors: bool) -> String {
        let mut out = Vec::new();
        write_final_state(terminal_state, no_colors, &mut out).expect("write to a Vec");
        String::from_utf8(out).expect("final state is UTF-8")
    }

    const RED_AND_DIM: &[u8] =
        b"plain start\r\n\x1b[31mred words\x1b[0m then plain\r\n\x1b[2mdim hint\x1b[0m\r\n";

    /// Without `--no-colors`, `--fast` prints the agent's colours and
    /// attributes; with it, the same text and no escape at all.
    ///
    /// @spec specs/ah-agent-record.md#--fast
    /// @spec specs/ah-agent-record.md#--no-colors
    #[test]
    fn fast_replay_keeps_colours_unless_no_colors_is_given() {
        let terminal_state = terminal_after(4, 100, RED_AND_DIM);

        let coloured = final_state(&terminal_state, false);
        assert!(
            coloured.contains("\x1b[31mred words"),
            "red must reach the output: {coloured:?}"
        );
        assert!(
            coloured.contains("\x1b[2mdim hint"),
            "dim must reach the output: {coloured:?}"
        );

        let plain = final_state(&terminal_state, true);
        assert!(
            !plain.contains('\x1b'),
            "--no-colors emits no escape: {plain:?}"
        );
        assert!(
            plain.starts_with("plain start\nred words then plain\ndim hint\n"),
            "{plain:?}"
        );
        assert_eq!(
            strip_ansi_codes(&coloured),
            plain,
            "colours are the only difference"
        );
    }

    /// Every coloured line ends in an SGR reset, so an attribute a line ends
    /// in reaches neither the next line nor the shell prompt after the
    /// output. Here the red is never reset by the agent.
    ///
    /// @spec specs/ah-agent-record.md#--fast
    #[test]
    fn fast_replay_resets_attributes_at_the_end_of_every_line() {
        let terminal_state = terminal_after(3, 100, b"\x1b[31mred, never reset\r\n");

        let coloured = final_state(&terminal_state, false);
        let lines: Vec<&str> = coloured.split_terminator('\n').collect();
        assert_eq!(lines.len(), 3, "one line per screen row: {coloured:?}");
        for line in lines {
            assert!(
                line.ends_with("\x1b[0m"),
                "line must end in a reset: {line:?}"
            );
        }
    }

    /// `--fast` prints every held line, oldest to newest, in the absolute
    /// numbering of section 7.7: past the scrollback cap the oldest held line
    /// is no longer the first line the session printed, and the screen's last
    /// line is still printed. The cases sit below the cap, exactly at it (the
    /// scrollback full but nothing dropped), and one and four lines past it.
    ///
    /// @spec specs/ah-agent-record.md#77-line-numbering-and-the-scrollback-cap
    #[test]
    fn fast_replay_prints_every_held_line_past_the_scrollback_cap() {
        // 3 screen rows + 4 scrollback lines hold 7 lines. `n` lines of output
        // ending in a newline leave `n + 1` lines, the last one blank.
        for (lines_printed, dropped) in [(5, 0), (6, 0), (7, 1), (10, 4)] {
            let data: String = (0..lines_printed).map(|n| format!("line {n}\r\n")).collect();
            let terminal_state = terminal_after(3, 4, data.as_bytes());
            assert_eq!(
                terminal_state.first_line_index_in_memory().as_usize(),
                dropped,
                "lines dropped past the cap after {lines_printed} lines"
            );

            let expected: String = (dropped..lines_printed)
                .map(|n| format!("line {n}\n"))
                .chain(["\n".to_string()])
                .collect();
            for no_colors in [true, false] {
                let printed = strip_ansi_codes(&final_state(&terminal_state, no_colors));
                assert_eq!(
                    printed, expected,
                    "{lines_printed} lines, no_colors={no_colors}"
                );
            }
        }
    }

    /// A gap the agent skipped with a cursor move is spaces with
    /// `--no-colors` and the same cursor move with colours, and a wide
    /// character is printed once, not once per cell it covers.
    ///
    /// @spec specs/ah-agent-record.md#--fast
    /// @spec specs/ah-agent-record.md#--no-colors
    #[test]
    fn fast_replay_keeps_gaps_and_wide_characters() {
        let terminal_state = terminal_after(
            2,
            100,
            "a\x1b[5Cb \u{65e5}\u{672c}\x1b[31m\u{8a9e}\x1b[0m!\r\n".as_bytes(),
        );

        let plain = final_state(&terminal_state, true);
        assert_eq!(plain, "a     b \u{65e5}\u{672c}\u{8a9e}!\n\n");

        let coloured = final_state(&terminal_state, false);
        assert!(
            coloured.starts_with("a\x1b[5Cb \u{65e5}\u{672c}\x1b[31m\u{8a9e}\x1b[m!\x1b[0m\n"),
            "the gap is a cursor-forward and the red covers one wide character: {coloured:?}"
        );
    }

    /// The replay folds the recording's activity and leaves out what is
    /// not activity: the recorder's own observations and debug lines.
    ///
    /// @spec specs/ah-agent-record.md
    #[test]
    fn recorded_replay_keeps_activity_and_drops_internal_records() {
        let record = |ts_ns: u64, json: &str| ah_recorder::AhrEvent::AgentEvent {
            ts_ns,
            event_idx: 0,
            event_kind_tag: 0,
            payload: json.as_bytes().to_vec(),
        };
        let events = vec![
            record(
                1_000,
                r#"{"type":"session_activity_observation","name":"session.activity.checkpoint","payload":"{}","timestamp":1}"#,
            ),
            record(
                2_000,
                r#"{"type":"session_awaiting_input_kind","request":"r","timestamp":2,"kind":"question_pending"}"#,
            ),
            record(
                3_000,
                r#"{"type":"thought","thought":"Read the config.","timestamp":3}"#,
            ),
            // The result is stamped before its call: it is folded after it.
            record(
                3_500,
                r#"{"type":"tool_result","tool_name":"Read","tool_output":"x","tool_execution_id":"t1","status":"completed","exit_code":0,"timestamp":4}"#,
            ),
            record(
                4_000,
                r#"{"type":"tool_use","tool_name":"Read","tool_args":{},"tool_execution_id":"t1","status":"started","timestamp":4}"#,
            ),
            ah_recorder::AhrEvent::Resize {
                ts_ns: 9_000,
                cols: 80,
                rows: 24,
            },
        ];
        let replay = recorded_replay(&events, true);
        assert_eq!((replay.start_ts_ns, replay.end_ts_ns), (1_000, 9_000));
        assert!(replay.frozen);
        let kinds: Vec<String> = replay
            .events
            .iter()
            .map(|(ts, event)| {
                format!(
                    "{ts}:{}",
                    format!("{event:?}").split([' ', '{', '(']).next().unwrap_or("")
                )
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "3000:Thought".to_string(),
                "4000:ToolUse".to_string(),
                "4000:ToolResult".to_string(),
                "9000:PreventedHalts".to_string()
            ],
            "{:#?}",
            replay.events
        );
    }

    /// Verifies ANSI escape codes are stripped from text output.
    #[test]
    fn test_strip_ansi_codes() {
        let input = "\x1b[31mRed text\x1b[0m normal";
        let result = strip_ansi_codes(input);
        assert_eq!(result, "Red text normal");

        let input2 = "Plain text without colors";
        let result2 = strip_ansi_codes(input2);
        assert_eq!(result2, input2);
    }
}
