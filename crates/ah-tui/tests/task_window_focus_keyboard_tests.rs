// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for keyboard task-window focus handoff.

mod common;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::view_model::{
    DashboardFocusState, Msg, TaskCardType, TaskExecutionFocusState, TaskExecutionInfoViewModel,
    TaskExecutionViewModel, TaskMetadataViewModel, ViewModel,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::io::Write;
use std::sync::{Mutex, OnceLock};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn new_view_model() -> ViewModel {
    common::build_view_model()
}

static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn env_lock() -> &'static Mutex<()> {
    ENV_LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous {
            std::env::set_var(self.key, previous);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

fn send_key(vm: &mut ViewModel, code: KeyCode, modifiers: KeyModifiers) {
    let key_event = KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: crossterm::event::KeyEventState::NONE,
    };
    vm.update(Msg::Key(key_event)).expect("key update ok");
}

/// Verifies pressing Enter on an existing task card focuses the task window/pane
/// through the same tmux handoff path used by the Open button.
#[test]
fn enter_on_existing_task_focuses_task_window_like_open_button() {
    let _env_guard = env_lock().lock().expect("env lock");
    let (mut log, log_path) =
        common::create_test_log("enter_on_existing_task_focuses_task_window_like_open_button");

    let mut vm = new_view_model();
    let task = TaskExecution {
        id: "task-1".to_string(),
        repository: "repo".to_string(),
        branch: "main".to_string(),
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5.2-codex".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("GPT-5.2 Codex".to_string()),
            acp_stdio_launch_command: None,
        }],
        state: TaskState::Running,
        timestamp: "2026-02-09".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
    };
    vm.task_cards.push(std::sync::Arc::new(std::sync::Mutex::new(
        TaskExecutionViewModel {
            id: task.id.clone(),
            task: task.clone(),
            title: "Task".to_string(),
            metadata: TaskMetadataViewModel {
                repository: task.repository.clone(),
                branch: task.branch.clone(),
                models: task.agents.clone(),
                state: task.state,
                timestamp: task.timestamp.clone(),
                delivery_indicators: String::new(),
            },
            info: TaskExecutionInfoViewModel::default(),
            height: 2,
            card_type: TaskCardType::Active {
                activity_entries: vec![],
                pause_delete_buttons: "Pause".to_string(),
            },
            recent_output: std::collections::VecDeque::new(),
            arena: None,
            launch_command: None,
            focus_element: TaskExecutionFocusState::None,
            needs_redraw: false,
            show_logs: false,
            arena_originated: false,
            battle_complete: false,
            started_at: None,
            stopped_at: None,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            token_usage: Default::default(),
            collapsed_winner_session_id: None,
            last_tool_use_event: None,
        },
    )));
    vm.focus_element = DashboardFocusState::ExistingTask(0);

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("valid system time")
        .as_nanos();
    let fake_tmux_dir = std::env::temp_dir().join(format!(
        "ah-tui-fake-tmux-enter-focus-{}-{}",
        std::process::id(),
        unique
    ));
    std::fs::create_dir_all(&fake_tmux_dir).expect("create fake tmux directory");
    let fake_tmux_log = fake_tmux_dir.join("tmux.log");
    let fake_tmux_bin = fake_tmux_dir.join("tmux");

    let fake_tmux_script = r#"#!/usr/bin/env bash
set -euo pipefail
: "${FAKE_TMUX_LOG_FILE:?}"
printf '%s\n' "$*" >> "$FAKE_TMUX_LOG_FILE"

if [[ "${1:-}" == "-L" ]]; then
  shift 2
fi

case "${1:-}" in
  list-windows)
    echo "sess:0:ah-task-task-1"
    ;;
  display-message)
    echo "0"
    ;;
  switch-client)
    # Accept and succeed — the implementation uses switch-client instead of select-window.
    exit 0
    ;;
  list-panes)
    if [[ "${2:-}" == "-t" ]]; then
      printf '%%7\tpane-title\tstart-cmd\ttask-1\ttask-1\n'
    else
      printf '%%7\n'
    fi
    ;;
esac
"#;
    std::fs::write(&fake_tmux_bin, fake_tmux_script).expect("write fake tmux script");
    #[cfg(unix)]
    {
        let mut perms =
            std::fs::metadata(&fake_tmux_bin).expect("fake tmux metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_tmux_bin, perms).expect("set fake tmux permissions");
    }

    let path_with_fake_tmux = match std::env::var("PATH") {
        Ok(existing_path) => format!("{}:{}", fake_tmux_dir.display(), existing_path),
        Err(_) => fake_tmux_dir.display().to_string(),
    };
    let _path_guard = EnvVarGuard::set("PATH", &path_with_fake_tmux);
    let _tmux_guard = EnvVarGuard::set("TMUX", "pane:window:session");
    let fake_log_path = fake_tmux_log.display().to_string();
    let _fake_log_guard = EnvVarGuard::set("FAKE_TMUX_LOG_FILE", &fake_log_path);

    send_key(&mut vm, KeyCode::Enter, KeyModifiers::empty());

    let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
    writeln!(log, "tmux log:\n{}", tmux_log).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        tmux_log.contains("list-windows -a -F #S:#I:#W"),
        "expected tmux window lookup on Enter handoff (log: {})",
        log_hint
    );
    assert!(
        tmux_log.contains("switch-client -t sess:0"),
        "expected Enter handoff to switch to task window (log: {})",
        log_hint
    );
    assert!(
        tmux_log.contains("select-pane -t %7"),
        "expected Enter handoff to focus task pane (log: {})",
        log_hint
    );
    assert!(
        vm.status_bar.error_message.is_none(),
        "unexpected Enter handoff focus error: {:?} (log: {})",
        vm.status_bar.error_message,
        log_hint
    );
    assert!(
        vm.status_bar
            .status_message
            .as_deref()
            .unwrap_or_default()
            .contains("Focused task pane"),
        "expected Enter handoff success status message (log: {})",
        log_hint
    );
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::ExistingTask(0),
        "focus should remain on selected task after Enter handoff (log: {})",
        log_hint
    );
    assert!(
        !vm.settings.mouse_enabled(),
        "crossterm mouse capture should be disabled after Enter handoff (log: {})",
        log_hint
    );
    assert!(
        vm.is_dashboard_mouse_handoff_suspended(),
        "dashboard mouse actions should be suspended after Enter handoff (log: {})",
        log_hint
    );

    let _ = std::fs::remove_dir_all(&fake_tmux_dir);
}

/// Verifies pressing Enter on an arena card focuses one arena pane without
/// re-zooming the task window, so both panes remain visible.
#[test]
fn enter_on_arena_task_keeps_task_window_unzoomed() {
    let _env_guard = env_lock().lock().expect("env lock");
    let (mut log, log_path) =
        common::create_test_log("enter_on_arena_task_keeps_task_window_unzoomed");

    let mut vm = new_view_model();
    let arena_agents = vec![
        AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "claude-sonnet-4".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Claude Sonnet 4".to_string()),
            acp_stdio_launch_command: None,
        },
        AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5.2-codex".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("GPT-5.2 Codex".to_string()),
            acp_stdio_launch_command: None,
        },
    ];
    let task = TaskExecution {
        id: "task-arena".to_string(),
        repository: "repo".to_string(),
        branch: "main".to_string(),
        agents: arena_agents.clone(),
        state: TaskState::Running,
        timestamp: "2026-02-09".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
    };
    vm.task_cards.push(std::sync::Arc::new(std::sync::Mutex::new(
        TaskExecutionViewModel {
            id: task.id.clone(),
            task: task.clone(),
            title: "Arena Task".to_string(),
            metadata: TaskMetadataViewModel {
                repository: task.repository.clone(),
                branch: task.branch.clone(),
                models: arena_agents,
                state: task.state,
                timestamp: task.timestamp.clone(),
                delivery_indicators: String::new(),
            },
            info: TaskExecutionInfoViewModel::default(),
            height: 2,
            card_type: TaskCardType::Active {
                activity_entries: vec![],
                pause_delete_buttons: "Pause".to_string(),
            },
            recent_output: std::collections::VecDeque::new(),
            arena: ah_tui::view_model::task_execution::ArenaTaskViewModel::maybe_from_agents(
                &task.agents,
                TaskState::Running,
            ),
            launch_command: None,
            focus_element: TaskExecutionFocusState::None,
            needs_redraw: false,
            show_logs: false,
            arena_originated: true,
            battle_complete: false,
            started_at: None,
            stopped_at: None,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            token_usage: Default::default(),
            collapsed_winner_session_id: None,
            last_tool_use_event: None,
        },
    )));
    vm.update(Msg::TaskSessionsUpdated {
        task_id: "task-arena".to_string(),
        session_ids: vec!["session-left".to_string(), "session-right".to_string()],
    })
    .expect("task sessions updated");
    vm.focus_element = DashboardFocusState::ExistingTask(0);

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("valid system time")
        .as_nanos();
    let fake_tmux_dir = std::env::temp_dir().join(format!(
        "ah-tui-fake-tmux-enter-arena-focus-{}-{}",
        std::process::id(),
        unique
    ));
    std::fs::create_dir_all(&fake_tmux_dir).expect("create fake tmux directory");
    let fake_tmux_log = fake_tmux_dir.join("tmux.log");
    let fake_tmux_bin = fake_tmux_dir.join("tmux");

    let fake_tmux_script = r#"#!/usr/bin/env bash
set -euo pipefail
: "${FAKE_TMUX_LOG_FILE:?}"
printf '%s\n' "$*" >> "$FAKE_TMUX_LOG_FILE"

if [[ "${1:-}" == "-L" ]]; then
  shift 2
fi

case "${1:-}" in
  list-windows)
    echo "sess:0:ah-task-task-arena"
    ;;
  display-message)
    echo "0"
    ;;
  switch-client)
    exit 0
    ;;
  list-panes)
    if [[ "${2:-}" == "-t" ]]; then
      printf '%%1\tleft\tcmd-left\ttask-arena\tsession-left\n'
      printf '%%2\tright\tcmd-right\ttask-arena\tsession-right\n'
    else
      printf '%%1\n%%2\n'
    fi
    ;;
esac
"#;
    std::fs::write(&fake_tmux_bin, fake_tmux_script).expect("write fake tmux script");
    #[cfg(unix)]
    {
        let mut perms =
            std::fs::metadata(&fake_tmux_bin).expect("fake tmux metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_tmux_bin, perms).expect("set fake tmux permissions");
    }

    let path_with_fake_tmux = match std::env::var("PATH") {
        Ok(existing_path) => format!("{}:{}", fake_tmux_dir.display(), existing_path),
        Err(_) => fake_tmux_dir.display().to_string(),
    };
    let _path_guard = EnvVarGuard::set("PATH", &path_with_fake_tmux);
    let _tmux_guard = EnvVarGuard::set("TMUX", "pane:window:session");
    let fake_log_path = fake_tmux_log.display().to_string();
    let _fake_log_guard = EnvVarGuard::set("FAKE_TMUX_LOG_FILE", &fake_log_path);

    send_key(&mut vm, KeyCode::Enter, KeyModifiers::empty());

    let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
    writeln!(log, "tmux log:\n{}", tmux_log).expect("write log");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        tmux_log.contains("list-windows -a -F #S:#I:#W"),
        "expected tmux window lookup on Enter handoff (log: {})",
        log_hint
    );
    assert!(
        tmux_log.contains("switch-client -t sess:0"),
        "expected Enter handoff to switch to task window (log: {})",
        log_hint
    );
    assert!(
        tmux_log.contains("select-pane -t %1"),
        "expected Enter handoff to focus one arena pane (log: {})",
        log_hint
    );
    assert!(
        !tmux_log.contains("resize-pane -Z"),
        "arena Enter handoff should stay unzoomed so both panes remain visible (log: {})",
        log_hint
    );
    assert!(
        vm.status_bar.error_message.is_none(),
        "unexpected Enter handoff focus error: {:?} (log: {})",
        vm.status_bar.error_message,
        log_hint
    );

    let _ = std::fs::remove_dir_all(&fake_tmux_dir);
}
