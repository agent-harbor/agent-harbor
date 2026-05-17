// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use ah_core::task_manager::TaskLaunchParams;
use ah_domain_types::AgentSoftware;
use ah_tier1::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, HIDE_ANIMATION_DURATION, LauncherAnimationPhase,
    LauncherController, LauncherMode, SHOW_ANIMATION_DURATION, Tier1LaunchClient,
    default_launcher_font_family, launcher_visual_config,
};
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

#[test]
fn synthetic_hotkey_shows_window_and_dismisses_it() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    assert!(!controller.is_visible());

    controller.handle_hotkey_activated().expect("synthetic hotkey shows window");
    assert!(controller.is_visible());

    let size = controller_window_size(&controller);
    assert_eq!(size.width, DEFAULT_WINDOW_WIDTH);
    assert_eq!(size.height, DEFAULT_WINDOW_HEIGHT);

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
    assert_eq!(visual.logical_height, DEFAULT_WINDOW_HEIGHT);
    assert_eq!(visual.physical_size_for_scale_factor(1.0), (800, 600));
    assert_eq!(visual.physical_size_for_scale_factor(2.0), (1600, 1200));
    assert_eq!(visual.physical_size_for_scale_factor(0.0), (800, 600));
    assert_eq!(visual.font_family, default_launcher_font_family());

    let controller = LauncherController::new_for_test().expect("create launcher");
    assert_eq!(
        controller.launcher_font_family_for_test(),
        default_launcher_font_family()
    );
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
    assert_eq!(controller.prompt_text_for_test(), "run /test-rust");

    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });

    assert_eq!(controller.submit_count_for_test(), 1);
    assert_eq!(
        controller.last_submitted_prompt_for_test().as_deref(),
        Some("run /test-rust")
    );
}

#[test]
fn autocomplete_callback_wires_file_rows_and_ghost_text() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");

    controller.invoke_prompt_changed_for_test("open @view");

    assert!(controller.autocomplete_visible_for_test());
    assert_eq!(
        controller.autocomplete_row_replacements_for_test()[0],
        "@crates/ah-tier1/src/view_model.rs"
    );
    assert_eq!(
        controller.autocomplete_ghost_text_for_test(),
        "@crates/ah-tier1/src/view_model.rs"
    );

    let accepted = controller.invoke_autocomplete_accept_for_test("open @view");
    assert_eq!(accepted, "open @crates/ah-tier1/src/view_model.rs");
}

#[test]
fn selector_callbacks_refresh_slint_models() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");

    controller.invoke_agent_filter_changed_for_test("cld");
    assert_eq!(controller.agent_row_ids_for_test(), vec!["claude-code"]);

    controller.invoke_agent_add_highlighted_for_test();
    controller.invoke_agent_adjust_highlighted_count_for_test(1);
    assert_eq!(
        controller.selected_agent_badges_for_test(),
        vec![("claude-code".to_owned(), 2)]
    );
    controller.invoke_agent_adjust_highlighted_count_for_test(-1);
    assert_eq!(
        controller.selected_agent_badges_for_test(),
        vec![("claude-code".to_owned(), 1)]
    );

    controller.invoke_repo_selected_for_test("dotfiles");
    assert_eq!(
        controller.selected_repo_for_test().as_deref(),
        Some("dotfiles")
    );
    assert_eq!(
        controller.selected_repo_validation_for_test().as_deref(),
        Some("checking")
    );
    assert_eq!(
        controller.selected_branch_for_test().as_deref(),
        Some("current")
    );
    assert_eq!(
        controller.selected_branch_validation_for_test().as_deref(),
        Some("checking")
    );

    controller.invoke_branch_selected_for_test("nix");
    assert_eq!(
        controller.selected_branch_for_test().as_deref(),
        Some("nix")
    );

    controller.invoke_branch_selected_for_test("main");
    assert_eq!(
        controller.selected_branch_for_test().as_deref(),
        Some("nix")
    );

    controller.invoke_repo_navigate_for_test(-1);
    assert_eq!(
        controller.selected_repo_for_test().as_deref(),
        Some("agent-harbor")
    );
    controller.invoke_branch_navigate_for_test(1);
    assert_eq!(
        controller.selected_branch_for_test().as_deref(),
        Some("main")
    );
}

#[test]
fn web_chat_selector_keyboard_callbacks_refresh_models() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller
        .show_entry_mode(LauncherMode::WebChat)
        .expect("show web chat launcher");

    assert_eq!(controller.launcher_mode_for_test(), LauncherMode::WebChat);
    assert_eq!(
        controller.selected_chat_services_for_test(),
        vec!["chatgpt".to_owned(), "claude".to_owned()]
    );
    assert_eq!(
        controller.highlighted_chat_service_for_test().as_deref(),
        Some("chatgpt")
    );

    controller.focus_chat_service_selector_for_test();
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::DownArrow.into(),
    });
    assert_eq!(
        controller.highlighted_chat_service_for_test().as_deref(),
        Some("claude")
    );
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    assert_eq!(
        controller.selected_chat_services_for_test(),
        vec!["chatgpt".to_owned()]
    );

    assert_eq!(
        controller.selected_chat_profile_for_test().as_deref(),
        Some("default")
    );
    controller.invoke_chat_profile_navigate_for_test(1);
    assert_eq!(
        controller.selected_chat_profile_for_test().as_deref(),
        Some("research")
    );
}

#[test]
fn advanced_option_callbacks_refresh_slint_models() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");

    controller.invoke_advanced_open_for_test();
    controller.invoke_advanced_cycle_split_for_test();
    controller.invoke_advanced_cycle_workspace_for_test();
    controller.invoke_advanced_timeout_adjust_for_test(30);
    controller.invoke_advanced_record_mode_changed_for_test(false);
    controller.invoke_advanced_cycle_delivery_for_test();
    controller.invoke_advanced_web_search_changed_for_test(true);
    controller.invoke_advanced_network_changed_for_test(false);
    controller.invoke_advanced_containers_changed_for_test(true);

    let summary = controller.advanced_summary_for_test();
    assert!(summary.0);
    assert_eq!(summary.1, "Horizontal split");
    assert_eq!(summary.2, "CoW overlay");
    assert_eq!(summary.3, 90);
    assert!(!summary.4);
    assert_eq!(summary.5, "Metadata commits");
    assert!(summary.6);
    assert!(!summary.7);
    assert!(summary.8);
}

#[test]
fn submit_success_hides_launcher_and_sends_expected_params() {
    i_slint_backend_testing::init_no_event_loop();

    let (client, captured) = MockLaunchClient::success();
    let controller = LauncherController::new_for_test_with_client(client).expect("create launcher");
    controller.show().expect("show launcher");
    controller.invoke_agent_add_highlighted_for_test();
    controller.invoke_branch_selected_for_test("main");
    controller.invoke_advanced_cycle_split_for_test();
    controller.invoke_advanced_cycle_workspace_for_test();
    controller.invoke_advanced_timeout_adjust_for_test(15);
    controller.invoke_advanced_web_search_changed_for_test(true);
    controller.set_advanced_context_summary_for_test("tier1 context");
    controller.set_advanced_attachments_for_test("@crates/ah-tier1/src/lib.rs");

    controller.invoke_request_submit_for_test("wire the launcher submit path");

    assert_eq!(
        controller.animation_phase_for_test(),
        LauncherAnimationPhase::Hiding
    );
    controller.complete_hide_animation_for_test();
    assert!(!controller.is_visible());
    assert_eq!(controller.submission_error_for_test(), "");
    assert_eq!(controller.submit_count_for_test(), 1);

    let params = captured.lock().expect("params mutex");
    assert_eq!(params.len(), 1);
    let params = &params[0];
    assert_eq!(params.description(), "wire the launcher submit path");
    assert_eq!(params.branch(), "main");
    assert_eq!(params.models()[0].agent.software, AgentSoftware::Codex);
    assert_eq!(params.split_mode(), &ah_core::SplitMode::Horizontal);
    assert_eq!(
        params.working_copy_mode(),
        &ah_core::WorkingCopyMode::CowOverlay
    );
    assert_eq!(params.timeout(), Some("75m"));
    assert_eq!(params.allow_web_search(), Some(true));
    assert!(
        params
            .labels()
            .expect("labels")
            .contains(&("context_summary".to_owned(), "tier1 context".to_owned()))
    );
    assert!(params.labels().expect("labels").contains(&(
        "attachments".to_owned(),
        "@crates/ah-tier1/src/lib.rs".to_owned()
    )));
}

#[test]
fn submit_failure_shows_error_and_preserves_prompt_and_selections() {
    i_slint_backend_testing::init_no_event_loop();

    let (client, captured) = MockLaunchClient::failure("launch_task moved to multiplexer");
    let controller = LauncherController::new_for_test_with_client(client).expect("create launcher");
    controller.show().expect("show launcher");
    controller.set_prompt_text_for_test("keep this prompt");
    controller.invoke_agent_add_highlighted_for_test();
    controller.invoke_agent_adjust_highlighted_count_for_test(1);
    controller.invoke_branch_selected_for_test("main");

    controller.invoke_request_submit_for_test("keep this prompt");

    assert!(controller.is_visible());
    assert_eq!(controller.prompt_text_for_test(), "keep this prompt");
    assert_eq!(
        controller.selected_agent_badges_for_test(),
        vec![("codex".to_owned(), 2)]
    );
    assert_eq!(
        controller.submission_error_for_test(),
        "launch_task moved to multiplexer"
    );
    assert_eq!(captured.lock().expect("params mutex").len(), 1);
}

fn controller_window_size(controller: &LauncherController) -> slint::PhysicalSize {
    controller.window().size()
}
