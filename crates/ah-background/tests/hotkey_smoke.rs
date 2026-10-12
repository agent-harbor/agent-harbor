// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs,
    io::Write,
    path::PathBuf,
    sync::mpsc,
    sync::{Arc, Mutex},
    time::Duration,
};

use ah_background::{
    AudioEntryCommand, AudioEntryController, AudioEntryEvent, DEFAULT_WINDOW_WIDTH,
    DesktopScreenContextMode, HIDE_ANIMATION_DURATION, LauncherAnimationPhase, LauncherController,
    LauncherMode, MAX_WINDOW_HEIGHT, MIN_WINDOW_HEIGHT, SHOW_ANIMATION_DURATION, Tier1LaunchClient,
    TrayAudioState, default_launcher_font_family, launcher_visual_config,
};
use ah_core::task_manager::TaskLaunchParams;
use ah_domain_types::AgentSoftware;
use slint::platform::{Key, WindowEvent};

#[derive(Debug)]
struct MockLaunchClient {
    result: Result<(), String>,
    params: Arc<Mutex<Vec<TaskLaunchParams>>>,
}

impl MockLaunchClient {
    fn success() -> (Arc<Self>, Arc<Mutex<Vec<TaskLaunchParams>>>) {
        Self::new(Ok(()))
    }

    fn failure(error: &str) -> (Arc<Self>, Arc<Mutex<Vec<TaskLaunchParams>>>) {
        Self::new(Err(error.to_owned()))
    }

    fn new(result: Result<(), String>) -> (Arc<Self>, Arc<Mutex<Vec<TaskLaunchParams>>>) {
        let params = Arc::new(Mutex::new(Vec::new()));
        (
            Arc::new(Self {
                result,
                params: Arc::clone(&params),
            }),
            params,
        )
    }
}

impl Tier1LaunchClient for MockLaunchClient {
    fn launch_task(
        &self,
        params: TaskLaunchParams,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> {
        self.params.lock().expect("params mutex").push(params);
        let result = self.result.clone();
        Box::pin(async move { result })
    }
}

struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-background");
        fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{}-{}.log", name, std::process::id()));
        let file = fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
        self.file.flush().expect("flush test log");
    }

    fn hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
        format!("log={} size={}B", self.path.display(), size)
    }
}

#[test]
fn synthetic_hotkey_shows_window_and_dismisses_it() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    assert!(!controller.is_visible());

    controller.handle_hotkey_activated().expect("synthetic hotkey shows window");
    assert!(controller.is_visible());

    let size = controller_window_size(&controller);
    let scale = controller.window().scale_factor();
    assert_eq!(
        (size.width as f32 / scale).round() as u32,
        DEFAULT_WINDOW_WIDTH
    );
    let height = controller.window_logical_height_for_test();
    assert!((MIN_WINDOW_HEIGHT as f32..=MAX_WINDOW_HEIGHT as f32).contains(&height));

    controller
        .handle_hotkey_activated()
        .expect("second synthetic hotkey starts hiding window");
    assert_eq!(
        controller.animation_phase_for_test(),
        LauncherAnimationPhase::Hiding
    );
    assert!(controller.is_visible());
    controller.complete_hide_animation_for_test();
    assert!(!controller.is_visible());

    controller.show().expect("show before Esc dismissal");
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert_eq!(
        controller.animation_phase_for_test(),
        LauncherAnimationPhase::Hiding
    );
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert!(!controller.is_visible());

    controller.show().expect("show before focus-loss dismissal");
    controller.drive_focus_loss_for_test();
    assert_eq!(
        controller.animation_phase_for_test(),
        LauncherAnimationPhase::Hiding
    );
    controller.complete_hide_animation_for_test();
    assert!(!controller.is_visible());
}

#[test]
fn direct_entry_hotkeys_land_on_mode_local_screens() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller
        .handle_entry_hotkey_activated(LauncherMode::WebChat)
        .expect("web chat hotkey shows launcher");
    assert!(controller.is_visible());
    assert_eq!(controller.launcher_mode_for_test(), LauncherMode::WebChat);

    controller.set_prompt_text_for_test("compare native gui automation");
    controller
        .handle_entry_hotkey_activated(LauncherMode::CodingTask)
        .expect("coding hotkey switches visible launcher to coding");
    assert!(controller.is_visible());
    assert_eq!(
        controller.launcher_mode_for_test(),
        LauncherMode::CodingTask
    );
    assert_eq!(
        controller.prompt_text_for_test(),
        "compare native gui automation"
    );

    controller
        .handle_entry_hotkey_activated(LauncherMode::CodingTask)
        .expect("repeated coding hotkey hides launcher");
    assert_eq!(
        controller.animation_phase_for_test(),
        LauncherAnimationPhase::Hiding
    );
}

#[test]
fn show_animation_is_nonblocking_and_uses_short_polish_targets() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");

    assert!(controller.is_visible());
    assert_eq!(
        controller.animation_phase_for_test(),
        LauncherAnimationPhase::Showing
    );
    let (opacity, scale, duration_ms) = controller.animation_values_for_test();
    assert_eq!(duration_ms, SHOW_ANIMATION_DURATION.as_millis() as i64);
    assert_eq!(opacity, 1.0);
    assert_eq!(scale, 1.0);

    controller.set_prompt_text_for_test("input stays live during show");
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    assert_eq!(controller.submit_count_for_test(), 1);
}

#[test]
fn hiding_hotkey_cancels_fade_and_re_shows_window() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");
    controller.hide().expect("start hide animation");
    assert_eq!(
        controller.animation_phase_for_test(),
        LauncherAnimationPhase::Hiding
    );
    assert!(controller.is_visible());

    controller.handle_hotkey_activated().expect("hotkey re-shows while hiding");
    assert_eq!(
        controller.animation_phase_for_test(),
        LauncherAnimationPhase::Showing
    );
    assert!(controller.is_visible());

    i_slint_backend_testing::mock_elapsed_time(HIDE_ANIMATION_DURATION + Duration::from_millis(1));
    assert!(controller.is_visible());
}

#[test]
fn stale_show_timer_does_not_reset_active_hide_fade() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");
    controller.hide().expect("start hide animation");
    assert_eq!(
        controller.animation_phase_for_test(),
        LauncherAnimationPhase::Hiding
    );

    let hide_values = controller.animation_values_for_test();
    assert_eq!(hide_values.2, HIDE_ANIMATION_DURATION.as_millis() as i64);
    assert_eq!(hide_values.0, 0.0);
    assert!(hide_values.1 < 1.0);

    i_slint_backend_testing::mock_elapsed_time(SHOW_ANIMATION_DURATION + Duration::from_millis(1));

    assert_eq!(
        controller.animation_phase_for_test(),
        LauncherAnimationPhase::Hiding
    );
    assert_eq!(controller.animation_values_for_test(), hide_values);
    assert!(controller.is_visible());
}

#[test]
fn visual_config_uses_logical_size_and_system_font_family() {
    i_slint_backend_testing::init_no_event_loop();

    let visual = launcher_visual_config();
    assert_eq!(visual.logical_width, DEFAULT_WINDOW_WIDTH);
    assert_eq!(visual.physical_width_for_scale_factor(1.0), 640);
    assert_eq!(visual.physical_width_for_scale_factor(2.0), 1280);
    assert_eq!(visual.physical_width_for_scale_factor(0.0), 640);
    assert_eq!(visual.font_family, default_launcher_font_family());

    let controller = LauncherController::new_for_test().expect("create launcher");
    assert_eq!(
        controller.launcher_font_family_for_test(),
        default_launcher_font_family()
    );
}

#[test]
fn desktop_disclosure_ui_syncs_audio_events_and_stop_command_callback() {
    i_slint_backend_testing::init_no_event_loop();
    let mut log =
        TestLog::new("desktop_disclosure_ui_syncs_audio_events_and_stop_command_callback");
    let controller = LauncherController::new_for_test().expect("create launcher");
    let (command_tx, command_rx) = mpsc::channel();
    controller
        .set_audio_controller_for_test(AudioEntryController::from_sender_for_test(command_tx));

    controller.apply_audio_entry_event_for_test(AudioEntryEvent::State(TrayAudioState::Capturing));
    controller.apply_audio_entry_event_for_test(AudioEntryEvent::Error(
        "microphone permission denied".to_owned(),
    ));
    controller
        .apply_audio_entry_event_for_test(AudioEntryEvent::State(TrayAudioState::Transmitting));
    controller.apply_audio_entry_event_for_test(AudioEntryEvent::State(TrayAudioState::Sent));
    let wav_path = PathBuf::from("/tmp/ah-background-ui-disclosure.wav");
    controller.apply_audio_entry_event_for_test(AudioEntryEvent::Sent {
        wav_path: wav_path.clone(),
    });
    let disclosure = controller.desktop_disclosure_for_test();
    log.record(format!("after_audio_events={disclosure:?}"));
    assert_eq!(disclosure.0, "Hold-to-talk", "{}", log.hint());
    assert_eq!(disclosure.1, "Sent", "{}", log.hint());
    assert!(
        disclosure.4.iter().any(|(label, _)| label == "Artifact retained"),
        "{}",
        log.hint()
    );
    assert!(
        disclosure.4.iter().any(|(label, detail)| label == "Audio error"
            && detail.contains("microphone permission denied")),
        "{}",
        log.hint()
    );
    assert!(
        disclosure.5.iter().any(|(id, delete_eligible)| id
            == &format!("audio:{}", wav_path.display())
            && *delete_eligible),
        "{}",
        log.hint()
    );

    controller.invoke_desktop_stop_audio_for_test();
    assert_eq!(
        command_rx.recv_timeout(Duration::from_secs(1)).expect("stop command"),
        AudioEntryCommand::StopAudioCapture,
        "{}",
        log.hint()
    );
    let stopped = controller.desktop_disclosure_for_test();
    log.record(format!("after_stop={stopped:?}"));
    assert_eq!(stopped.0, "Audio off", "{}", log.hint());
    assert_eq!(stopped.1, "Idle", "{}", log.hint());
}

#[test]
fn desktop_disclosure_ui_syncs_screen_stop_and_artifact_delete_callbacks() {
    i_slint_backend_testing::init_no_event_loop();
    let mut log =
        TestLog::new("desktop_disclosure_ui_syncs_screen_stop_and_artifact_delete_callbacks");
    let controller = LauncherController::new_for_test().expect("create launcher");

    controller.set_desktop_screen_context_for_test(
        DesktopScreenContextMode::VisionSummary,
        "Firefox - Agent Harbor dashboard",
    );
    controller.add_desktop_capture_artifact_for_test(
        "screen:vision",
        "vision summary",
        "Dashboard summary",
        true,
    );
    let disclosed = controller.desktop_disclosure_for_test();
    log.record(format!("disclosed={disclosed:?}"));
    assert_eq!(disclosed.2, "Vision summary", "{}", log.hint());
    assert_eq!(
        disclosed.3,
        "Firefox - Agent Harbor dashboard",
        "{}",
        log.hint()
    );
    assert_eq!(
        disclosed.5,
        vec![("screen:vision".to_owned(), true)],
        "{}",
        log.hint()
    );

    controller.invoke_desktop_delete_artifact_for_test("screen:vision");
    controller.invoke_desktop_stop_screen_context_for_test();
    let cleared = controller.desktop_disclosure_for_test();
    log.record(format!("cleared={cleared:?}"));
    assert_eq!(cleared.2, "Screen off", "{}", log.hint());
    assert_eq!(cleared.3, "", "{}", log.hint());
    assert!(cleared.5.is_empty(), "{}", log.hint());
}

#[test]
fn prompt_enter_requests_submit_while_shift_enter_inserts_newline() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");

    controller.set_prompt_text_for_test("fix tests");
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    assert_eq!(controller.submit_count_for_test(), 1);
    assert_eq!(
        controller.last_submitted_prompt_for_test().as_deref(),
        Some("fix tests")
    );
    // The test client rejects launches, so the draft stays.
    assert_eq!(controller.prompt_text_for_test(), "fix tests");

    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Shift.into(),
    });
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    controller.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Shift.into(),
    });

    assert_eq!(controller.submit_count_for_test(), 1);
    assert_eq!(
        controller.prompt_text_for_test().replace('\n', ""),
        "fix tests"
    );
    assert!(controller.prompt_text_for_test().contains('\n'));
}

#[test]
fn prompt_enter_accepts_autocomplete_before_submit() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");

    controller.set_prompt_text_for_test("run /test");
    controller.invoke_prompt_changed_for_test("run /test");
    assert!(controller.autocomplete_visible_for_test());
    assert_eq!(
        controller.autocomplete_row_replacements_for_test()[0],
        "/test-rust"
    );

    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });

    assert_eq!(controller.submit_count_for_test(), 0);
    assert_eq!(controller.prompt_text_for_test(), "run /test-rust ");
    assert!(!controller.autocomplete_visible_for_test());

    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });

    assert_eq!(controller.submit_count_for_test(), 1);
    assert_eq!(
        controller.last_submitted_prompt_for_test().as_deref(),
        Some("run /test-rust ")
    );
}

#[test]
fn tab_accepts_autocomplete_and_arrows_set_agent_count() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");

    controller.set_prompt_text_for_test("ask @clau");
    assert_eq!(
        controller.autocomplete_rows_for_test()[0],
        ("Claude Code".to_owned(), "agent".to_owned(), true)
    );
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::RightArrow.into(),
    });
    assert_eq!(
        controller.autocomplete_rows_for_test()[0].0,
        "Claude Code ×2"
    );
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Tab.into(),
    });

    assert_eq!(controller.prompt_text_for_test(), "ask @claude*2 ");
    assert_eq!(
        controller.mention_chips_for_test(),
        vec![("agent".to_owned(), "Claude Code ×2".to_owned())]
    );
    assert_eq!(
        controller.toolbar_summary_for_test().0,
        "Claude Code ×2".to_owned()
    );
    assert!(controller.toolbar_summary_for_test().1);

    assert_eq!(controller.invoke_mention_remove_for_test(0), "ask ");
    assert!(controller.mention_chips_for_test().is_empty());
    assert_eq!(controller.toolbar_summary_for_test().0, "Codex CLI");
}

#[test]
fn autocomplete_callback_wires_file_rows_and_ghost_text() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");

    controller.invoke_prompt_changed_for_test("open @view");

    assert!(controller.autocomplete_visible_for_test());
    assert_eq!(
        controller.autocomplete_row_replacements_for_test()[0],
        "@crates/ah-background/src/view_model.rs"
    );
    assert_eq!(
        controller.autocomplete_ghost_text_for_test(),
        "@crates/ah-background/src/view_model.rs"
    );

    let accepted = controller.invoke_autocomplete_accept_for_test("open @view");
    assert_eq!(accepted, "open @crates/ah-background/src/view_model.rs ");
}

#[test]
fn panel_callbacks_select_agents_repository_and_branch() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");

    controller.invoke_panel_toggle_for_test("agents");
    assert_eq!(controller.panel_kind_for_test(), "agents");
    controller.invoke_panel_activate_for_test("agent:claude-code");
    controller.invoke_panel_adjust_for_test("agent:claude-code", 1);
    controller.invoke_panel_activate_for_test("agent:codex");
    assert_eq!(controller.toolbar_summary_for_test().0, "Claude Code ×2");

    controller.invoke_panel_toggle_for_test("task-options");
    controller.invoke_panel_activate_for_test("repository");
    assert_eq!(controller.panel_kind_for_test(), "repository");
    controller.invoke_panel_activate_for_test("repo:dotfiles");
    assert_eq!(controller.selected_repo_for_test(), "dotfiles");
    assert_eq!(controller.selected_branch_for_test(), "current");
    assert_eq!(controller.panel_kind_for_test(), "task-options");

    controller.invoke_panel_activate_for_test("branch");
    controller.invoke_panel_activate_for_test("branch:nix");
    assert_eq!(controller.selected_branch_for_test(), "nix");

    controller.invoke_panel_activate_for_test("branch");
    controller.invoke_panel_back_for_test();
    assert_eq!(controller.panel_kind_for_test(), "task-options");
    controller.invoke_panel_close_for_test();
    assert_eq!(controller.panel_kind_for_test(), "");
}

#[test]
fn web_chat_services_panel_is_keyboard_driven() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller
        .show_entry_mode(LauncherMode::WebChat)
        .expect("show web chat launcher");

    assert_eq!(controller.launcher_mode_for_test(), LauncherMode::WebChat);
    assert_eq!(
        controller.toolbar_summary_for_test().2,
        "ChatGPT, Claude".to_owned()
    );

    controller.invoke_panel_toggle_for_test("services");
    controller.focus_panel_for_test();
    let highlighted = |controller: &LauncherController| {
        controller.panel_rows_for_test().into_iter().find(|row| row.4).map(|row| row.0)
    };
    assert_eq!(highlighted(&controller).as_deref(), Some("service:chatgpt"));

    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::DownArrow.into(),
    });
    assert_eq!(highlighted(&controller).as_deref(), Some("service:claude"));
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    assert_eq!(
        controller.toolbar_summary_for_test().2,
        "ChatGPT".to_owned()
    );

    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert_eq!(controller.panel_kind_for_test(), "");
    assert!(controller.is_visible());

    controller.invoke_panel_toggle_for_test("profile");
    controller.invoke_panel_activate_for_test("profile:research");
    assert_eq!(controller.toolbar_summary_for_test().4, "Research profile");
    assert_eq!(controller.panel_kind_for_test(), "");
}

#[test]
fn options_panel_callbacks_refresh_advanced_options() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");

    controller.invoke_panel_toggle_for_test("task-options");
    controller.invoke_panel_activate_for_test("split");
    controller.invoke_panel_activate_for_test("working-copy");
    controller.invoke_panel_adjust_for_test("timeout", 1);
    controller.invoke_panel_adjust_for_test("timeout", 1);
    controller.invoke_panel_activate_for_test("record");
    controller.invoke_panel_activate_for_test("delivery");
    controller.invoke_panel_activate_for_test("web-search");
    controller.invoke_panel_activate_for_test("network");
    controller.invoke_panel_activate_for_test("containers");

    let options = controller.advanced_options_for_test();
    assert_eq!(
        options.split_mode,
        ah_background::AdvancedSplitMode::Horizontal
    );
    assert_eq!(
        options.workspace_mode,
        ah_background::AdvancedWorkspaceMode::CowOverlay
    );
    assert_eq!(options.timeout_minutes, 90);
    assert!(!options.record_mode);
    assert_eq!(
        options.delivery,
        ah_background::AdvancedDelivery::NotifyOnly
    );
    assert!(options.allow_web_search);
    assert!(!options.allow_network);
    assert!(options.allow_containers);
    assert!(
        controller
            .panel_rows_for_test()
            .iter()
            .any(|row| row.0 == "timeout" && row.1 == "90 min")
    );
}

#[test]
fn submit_success_hides_launcher_and_sends_expected_params() {
    i_slint_backend_testing::init_no_event_loop();

    let (client, captured) = MockLaunchClient::success();
    let controller = LauncherController::new_for_test_with_client(client).expect("create launcher");
    controller.show().expect("show launcher");
    controller.invoke_panel_toggle_for_test("task-options");
    controller.invoke_panel_activate_for_test("branch");
    controller.invoke_panel_activate_for_test("branch:main");
    controller.invoke_panel_activate_for_test("split");
    controller.invoke_panel_activate_for_test("working-copy");
    controller.invoke_panel_adjust_for_test("timeout", 1);
    controller.invoke_panel_activate_for_test("web-search");

    let prompt = "@claude*2 wire the launcher submit path";
    controller.set_prompt_text_for_test(prompt);
    controller.invoke_request_submit_for_test(prompt);

    assert_eq!(
        controller.animation_phase_for_test(),
        LauncherAnimationPhase::Hiding
    );
    controller.complete_hide_animation_for_test();
    assert!(!controller.is_visible());
    assert_eq!(controller.submission_error_for_test(), "");
    assert_eq!(controller.submit_count_for_test(), 1);
    assert_eq!(controller.prompt_text_for_test(), "");

    let params = captured.lock().expect("params mutex");
    assert_eq!(params.len(), 1);
    let params = &params[0];
    assert_eq!(params.description(), "wire the launcher submit path");
    assert_eq!(params.branch(), "main");
    assert_eq!(params.models().len(), 1);
    assert_eq!(params.models()[0].agent.software, AgentSoftware::Claude);
    assert_eq!(params.models()[0].count, 2);
    assert_eq!(params.split_mode(), &ah_core::SplitMode::Horizontal);
    assert_eq!(
        params.working_copy_mode(),
        &ah_core::WorkingCopyMode::CowOverlay
    );
    assert_eq!(params.timeout(), Some("75m"));
    assert_eq!(params.allow_web_search(), Some(true));
}

#[test]
fn submit_failure_shows_error_and_preserves_prompt_and_selections() {
    i_slint_backend_testing::init_no_event_loop();

    let (client, captured) = MockLaunchClient::failure("launch_task moved to multiplexer");
    let controller = LauncherController::new_for_test_with_client(client).expect("create launcher");
    controller.show().expect("show launcher");
    controller.set_prompt_text_for_test("keep this prompt");
    controller.invoke_panel_toggle_for_test("agents");
    controller.invoke_panel_adjust_for_test("agent:codex", 1);
    controller.invoke_panel_close_for_test();

    controller.invoke_request_submit_for_test("keep this prompt");

    assert!(controller.is_visible());
    assert_eq!(controller.prompt_text_for_test(), "keep this prompt");
    assert_eq!(controller.toolbar_summary_for_test().0, "Codex CLI ×2");
    assert_eq!(
        controller.submission_error_for_test(),
        "launch_task moved to multiplexer"
    );
    assert!(controller.submission_retryable_for_test());
    assert_eq!(captured.lock().expect("params mutex").len(), 1);
}

#[test]
fn validation_failure_is_not_offered_as_retry() {
    i_slint_backend_testing::init_no_event_loop();

    let (client, captured) = MockLaunchClient::success();
    let controller = LauncherController::new_for_test_with_client(client).expect("create launcher");
    controller.show().expect("show launcher");

    controller.invoke_request_submit_for_test("@codex");

    assert_eq!(
        controller.submission_error_for_test(),
        "Prompt cannot be empty"
    );
    assert!(!controller.submission_retryable_for_test());
    assert!(captured.lock().expect("params mutex").is_empty());
}

#[test]
fn window_height_follows_composer_content() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");

    let empty = controller.window_logical_height_for_test();
    assert!(
        (MIN_WINDOW_HEIGHT as f32..=MAX_WINDOW_HEIGHT as f32).contains(&empty),
        "empty composer height {empty}"
    );

    controller.invoke_panel_toggle_for_test("task-options");
    let with_panel = controller.window_logical_height_for_test();
    assert!(
        with_panel > empty + 200.0,
        "panel height {with_panel} vs {empty}"
    );
    assert!(
        with_panel <= MAX_WINDOW_HEIGHT as f32,
        "panel height {with_panel}"
    );

    controller.invoke_panel_close_for_test();
    assert_eq!(controller.window_logical_height_for_test(), empty);
}

fn controller_window_size(controller: &LauncherController) -> slint::PhysicalSize {
    controller.window().size()
}

#[test]
fn task_toolbar_shows_workspace_and_manager_model() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    assert_eq!(
        controller.task_toolbar_for_test(),
        ("~/ah/dev".to_owned(), "Claude".to_owned())
    );

    controller.invoke_panel_toggle_for_test("manager");
    assert_eq!(controller.panel_kind_for_test(), "manager");
    controller.invoke_panel_activate_for_test(&format!(
        "manager:{}",
        ah_domain_types::model_defaults::provider_model("openai")
    ));
    assert_eq!(controller.task_toolbar_for_test().1, "GPT");
    assert_eq!(controller.panel_kind_for_test(), "");

    controller.invoke_panel_toggle_for_test("workspace");
    assert_eq!(
        controller
            .panel_rows_for_test()
            .into_iter()
            .map(|row| (row.0, row.2))
            .collect::<Vec<_>>(),
        vec![("workspace:~/ah/dev".to_owned(), true)]
    );
}

#[test]
fn mic_button_drives_hold_to_talk_commands() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    let (command_tx, command_rx) = mpsc::channel();
    controller
        .set_audio_controller_for_test(AudioEntryController::from_sender_for_test(command_tx));

    controller.invoke_hold_to_talk_for_test(true);
    controller.invoke_hold_to_talk_for_test(false);

    let commands = (0..2)
        .map(|_| command_rx.recv_timeout(Duration::from_secs(1)).expect("audio command"))
        .collect::<Vec<_>>();
    assert_eq!(
        commands,
        vec![
            AudioEntryCommand::HoldToTalkPressed,
            AudioEntryCommand::HoldToTalkReleased
        ]
    );
}

#[test]
fn pressing_empty_composer_space_starts_a_window_drag() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");
    controller.set_prompt_text_for_test("move me");
    let height = controller.window_logical_height_for_test();
    let press = |x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        controller.window().dispatch_event(WindowEvent::PointerPressed {
            position,
            button: slint::platform::PointerEventButton::Left,
        });
        controller.window().dispatch_event(WindowEvent::PointerReleased {
            position,
            button: slint::platform::PointerEventButton::Left,
        });
    };

    // Empty margins: above the prompt text and below the toolbar controls.
    press(320.0, 6.0);
    press(320.0, height - 4.0);
    assert_eq!(controller.window_drag_requests_for_test(), 2);

    // The Chat segment is a control; it switches mode instead of dragging.
    press(100.0, height - 28.0);
    assert_eq!(controller.window_drag_requests_for_test(), 2);
    assert_eq!(controller.launcher_mode_for_test(), LauncherMode::WebChat);
}

#[test]
fn dictation_shows_the_launcher_and_appends_the_transcript_to_the_prompt() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    assert!(!controller.is_visible());

    controller.apply_audio_entry_event_for_test(AudioEntryEvent::DictationStarted);
    assert!(controller.is_visible());
    controller.apply_audio_entry_event_for_test(AudioEntryEvent::State(TrayAudioState::Capturing));

    controller.set_prompt_text_for_test("@codex");
    controller.apply_audio_entry_event_for_test(AudioEntryEvent::Transcript {
        text: " refactor the launcher ".to_owned(),
    });
    assert_eq!(
        controller.prompt_text_for_test(),
        "@codex refactor the launcher"
    );
    assert_eq!(
        controller.mention_chips_for_test(),
        vec![("agent".to_owned(), "Codex CLI".to_owned())]
    );
    assert_eq!(controller.submit_count_for_test(), 0);
}
