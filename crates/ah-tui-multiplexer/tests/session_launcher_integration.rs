// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! M13c Pass B regression tests for `SessionLauncher`.
//!
//! These tests migrated from `crates/ah-core/src/local_task_manager.rs::tests`
//! when the multiplexer-driving code moved out of `ah-core`. Each test
//! constructs a headless `GenericLocalTaskManager` and a
//! `SessionLauncher<MockMux>`, then drives the launch flow via
//! `launch_via_task_manager`. Assertions match the originals.

use ah_core::AgentExecutionConfig;
use ah_core::WorkingCopyMode;
use ah_core::local_task_manager::GenericLocalTaskManager;
use ah_core::task_manager::{StartingPoint, TaskLaunchParams, TaskLaunchResult};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, SplitMode};
use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, WindowId, WindowOptions,
};
use ah_tui_multiplexer::SessionLauncher;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

const TMUX_TASKS_WINDOW_TITLE: &str = "ah-tasks";

struct TestLog {
    file: std::fs::File,
    path: std::path::PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let mut dir = std::env::temp_dir();
        dir.push("ah_tui_multiplexer_logs");
        std::fs::create_dir_all(&dir).expect("create log directory");

        let timestamp =
            SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
        let file_name = format!(
            "{}_{}_{}.log",
            test_name,
            std::process::id(),
            timestamp.as_nanos()
        );
        dir.push(file_name);
        let file = std::fs::File::create(&dir).expect("create log file");
        Self { file, path: dir }
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

struct EnvVarGuard {
    key: &'static str,
    original: Option<String>,
}

impl EnvVarGuard {
    fn new(key: &'static str, value: Option<&str>) -> Self {
        let original = std::env::var(key).ok();
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
        Self { key, original }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(value) = &self.original {
            std::env::set_var(self.key, value);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

struct TestAgentHarborHome {
    _test_home: EnvVarGuard,
    _ah_home: EnvVarGuard,
    _root: tempfile::TempDir,
}

impl TestAgentHarborHome {
    fn new() -> Self {
        let root = tempfile::TempDir::new().expect("create isolated Agent Harbor test root");
        let fake_home = root.path().join(".test-home");
        let ah_state = root.path().join(".test-ah-state");
        std::fs::create_dir_all(&fake_home).expect("create isolated test home");
        std::fs::create_dir_all(&ah_state).expect("create isolated AH_HOME");

        let fake_home = fake_home.to_string_lossy().into_owned();
        let ah_state = ah_state.to_string_lossy().into_owned();

        Self {
            _test_home: EnvVarGuard::new("_AH_TEST_HOME", Some(&fake_home)),
            _ah_home: EnvVarGuard::new("AH_HOME", Some(&ah_state)),
            _root: root,
        }
    }
}

// NOTE: These regression tests drive `SessionLauncher` against in-test mock
// multiplexers (`RecordingMux`, `EnvCaptureMux`, `FailingSplitMux`); they never
// spawn a real tmux. They were briefly skipped on Windows during the M13c
// Pass B refactor as a precaution, but the launcher logic they exercise is
// platform-independent and the tests pass deterministically on Windows. The
// skip is therefore removed.

async fn make_manager() -> (TestAgentHarborHome, Arc<GenericLocalTaskManager>) {
    let agent_harbor_home = TestAgentHarborHome::new();
    let manager = GenericLocalTaskManager::new(
        AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        },
        None,
    )
    .await
    .expect("create local task manager");
    (agent_harbor_home, Arc::new(manager))
}

#[tokio::test]
async fn tmux_multi_session_launch_uses_dedicated_task_window() {
    let mut log = TestLog::new("tmux_multi_session_launch_uses_dedicated_task_window");
    #[cfg(unix)]
    let (fake_tmux_log, _path_guard, _fake_tmux_dir) = {
        use std::os::unix::fs::PermissionsExt;

        let mut fake_tmux_dir = std::env::temp_dir();
        let timestamp = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("valid time")
            .as_nanos();
        fake_tmux_dir.push(format!(
            "ah-tui-mux-fake-tmux-bg-{}-{}",
            std::process::id(),
            timestamp
        ));
        std::fs::create_dir_all(&fake_tmux_dir).expect("create fake tmux directory");
        let fake_tmux_log = fake_tmux_dir.join("tmux.log");
        let fake_tmux_bin = fake_tmux_dir.join("tmux");
        let fake_tmux_script = format!(
            "#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> \"{}\"\n",
            fake_tmux_log.display()
        );
        std::fs::write(&fake_tmux_bin, fake_tmux_script).expect("write fake tmux script");
        let mut perms =
            std::fs::metadata(&fake_tmux_bin).expect("fake tmux metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_tmux_bin, perms).expect("set fake tmux permissions");

        let existing_path = std::env::var("PATH").unwrap_or_default();
        let path_with_fake_tmux = format!("{}:{existing_path}", fake_tmux_dir.display());
        let path_guard = EnvVarGuard::new("PATH", Some(&path_with_fake_tmux));

        (fake_tmux_log, path_guard, fake_tmux_dir)
    };

    #[derive(Clone, Default, Debug)]
    struct Calls {
        open_window_titles: Vec<Option<String>>,
        split_dirs: Vec<SplitDirection>,
    }

    #[derive(Clone, Default)]
    struct RecordingMux {
        calls: std::sync::Arc<std::sync::Mutex<Calls>>,
    }

    impl RecordingMux {
        fn calls(&self) -> Calls {
            self.calls.lock().expect("calls lock").clone()
        }
    }

    impl Multiplexer for RecordingMux {
        fn id(&self) -> &'static str {
            "tmux"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            Some("tmux-test".to_string())
        }
        fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
            let title = opts.title.map(|t| t.to_string());
            self.calls.lock().expect("calls lock").open_window_titles.push(title);
            Ok("window-1".to_string())
        }
        fn split_pane(
            &self,
            _window: Option<&WindowId>,
            _target: Option<&PaneId>,
            dir: SplitDirection,
            _percent: Option<u8>,
            _opts: &CommandOptions,
            _initial_cmd: Option<&str>,
        ) -> Result<PaneId, MuxError> {
            self.calls.lock().expect("calls lock").split_dirs.push(dir);
            Ok("pane-2".to_string())
        }
        fn run_command(
            &self,
            _pane: &PaneId,
            _cmd: &str,
            _opts: &CommandOptions,
        ) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
            Ok(())
        }
        fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            Ok(Vec::new())
        }
        fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            Ok(Vec::new())
        }
    }

    let mux = RecordingMux::default();
    let (_agent_harbor_home, manager) = make_manager().await;
    let launcher = SessionLauncher::new(mux.clone(), None);

    let cwd = std::env::current_dir().expect("current_dir");
    let starting_point = StartingPoint::RepositoryBranch {
        repository: cwd.to_string_lossy().to_string(),
        branch: "main".to_string(),
    };

    let params = TaskLaunchParams::builder()
        .starting_point(starting_point)
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("arena test".to_string())
        .agents(vec![
            AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "opus".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.1".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
        ])
        .agent_type(AgentSoftware::Claude)
        .split_mode(SplitMode::Vertical)
        .focus(false)
        .record(false)
        .task_id("arena-test".to_string())
        .build()
        .expect("build params");

    let result = launcher.launch_via_task_manager(&*manager, params).await;
    let calls = mux.calls();
    let _ = writeln!(log.file, "calls: {calls:#?}");
    let _ = writeln!(log.file, "result: {result:?}");

    match result {
        TaskLaunchResult::Success { session_ids, .. } => {
            assert_eq!(session_ids.len(), 2);
        }
        TaskLaunchResult::Failure { error } => {
            panic!("expected success, got failure: {error}");
        }
    }

    assert_eq!(
        calls.open_window_titles.iter().filter_map(|t| t.as_deref()).collect::<Vec<_>>(),
        vec!["ah-task-arena-test"],
        "multi-session tmux launch should use a dedicated task window"
    );
    assert!(
        !calls.open_window_titles.iter().flatten().any(|t| t == TMUX_TASKS_WINDOW_TITLE),
        "multi-session tmux launch should not use the shared tasks window"
    );
    assert_eq!(
        calls.split_dirs,
        vec![SplitDirection::Vertical],
        "second session should split using the requested direction"
    );

    #[cfg(unix)]
    {
        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let _ = writeln!(log.file, "tmux log:\n{tmux_log}");
        assert!(
            tmux_log.contains("set-window-option -t window-1 window-style bg=colour238"),
            "expected dedicated task window style to be set (tmux log: {})",
            fake_tmux_log.display()
        );
        assert!(
            tmux_log.contains("set-window-option -t window-1 window-active-style bg=colour238"),
            "expected dedicated active window style to be set (tmux log: {})",
            fake_tmux_log.display()
        );
    }
}

#[tokio::test]
async fn tmux_per_task_windows_avoid_stale_split_targets() {
    let mut log = TestLog::new("tmux_per_task_windows_avoid_stale_split_targets");

    #[derive(Clone, Default, Debug)]
    struct SharedState {
        open_window_calls: usize,
        open_window_titles: Vec<String>,
        split_calls: usize,
    }

    #[derive(Clone, Default)]
    struct PerTaskMux {
        state: std::sync::Arc<std::sync::Mutex<SharedState>>,
    }

    impl PerTaskMux {
        fn snapshot(&self) -> SharedState {
            self.state.lock().expect("state lock").clone()
        }
    }

    impl Multiplexer for PerTaskMux {
        fn id(&self) -> &'static str {
            "tmux"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            Some("tmux-test".to_string())
        }
        fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
            let mut state = self.state.lock().expect("state lock");
            state.open_window_calls += 1;
            let title = opts.title.unwrap_or("").to_string();
            state.open_window_titles.push(title);
            Ok(format!("sess:{}", state.open_window_calls))
        }
        fn split_pane(
            &self,
            _window: Option<&WindowId>,
            _target: Option<&PaneId>,
            _dir: SplitDirection,
            _percent: Option<u8>,
            _opts: &CommandOptions,
            _initial_cmd: Option<&str>,
        ) -> Result<PaneId, MuxError> {
            let mut state = self.state.lock().expect("state lock");
            state.split_calls += 1;
            Ok(format!("pane-{}", state.split_calls))
        }
        fn run_command(
            &self,
            _pane: &PaneId,
            _cmd: &str,
            _opts: &CommandOptions,
        ) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
            Ok(())
        }
        fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            Ok(Vec::new())
        }
        fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            Ok(vec!["pane-0".to_string()])
        }
    }

    let mux = PerTaskMux::default();
    let (_agent_harbor_home, manager) = make_manager().await;
    let launcher = SessionLauncher::new(mux.clone(), None);

    let cwd = std::env::current_dir().expect("current_dir");
    let starting_point = StartingPoint::RepositoryBranch {
        repository: cwd.to_string_lossy().to_string(),
        branch: "main".to_string(),
    };

    for task_id in ["task-1", "task-2", "task-3"] {
        let params = TaskLaunchParams::builder()
            .starting_point(starting_point.clone())
            .working_copy_mode(WorkingCopyMode::InPlace)
            .description("per-task window test".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.2-codex".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }])
            .agent_type(AgentSoftware::Codex)
            .split_mode(SplitMode::None)
            .focus(false)
            .record(false)
            .task_id(task_id.to_string())
            .build()
            .expect("build params");

        let result = launcher.launch_via_task_manager(&*manager, params).await;
        let _ = writeln!(log.file, "task {} result: {result:?}", task_id);
        match result {
            TaskLaunchResult::Success { session_ids, .. } => {
                assert_eq!(
                    session_ids.len(),
                    1,
                    "expected one launched session for {}",
                    task_id
                );
            }
            TaskLaunchResult::Failure { error } => {
                panic!(
                    "expected success for {} but got failure: {}",
                    task_id, error
                );
            }
        }
    }

    let snapshot = mux.snapshot();
    let _ = writeln!(log.file, "snapshot: {snapshot:#?}");
    assert_eq!(
        snapshot.open_window_calls, 3,
        "each single-agent launch should open its own dedicated window"
    );
    assert_eq!(
        snapshot.split_calls, 0,
        "per-task windows should not require split_pane calls"
    );
    assert!(
        snapshot.open_window_titles.iter().all(|title| title.starts_with("ah-task-")),
        "per-task windows should use the ah-task-<id> naming prefix"
    );
}

#[tokio::test]
async fn tmux_per_task_windows_no_shared_rotation_needed() {
    let mut log = TestLog::new("tmux_per_task_windows_no_shared_rotation_needed");

    #[derive(Clone, Debug, Default)]
    struct State {
        open_window_calls: usize,
        open_window_titles: Vec<String>,
        split_calls: usize,
    }

    #[derive(Clone, Default)]
    struct PerTaskMux {
        state: std::sync::Arc<std::sync::Mutex<State>>,
    }

    impl PerTaskMux {
        fn snapshot(&self) -> State {
            self.state.lock().expect("state lock").clone()
        }
    }

    impl Multiplexer for PerTaskMux {
        fn id(&self) -> &'static str {
            "tmux"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            Some("tmux-test".to_string())
        }
        fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
            let mut state = self.state.lock().expect("state lock");
            state.open_window_calls += 1;
            let title = opts.title.unwrap_or("").to_string();
            state.open_window_titles.push(title);
            Ok(format!("sess:{}", state.open_window_calls))
        }
        fn split_pane(
            &self,
            _window: Option<&WindowId>,
            _target: Option<&PaneId>,
            _dir: SplitDirection,
            _percent: Option<u8>,
            _opts: &CommandOptions,
            _initial_cmd: Option<&str>,
        ) -> Result<PaneId, MuxError> {
            let mut state = self.state.lock().expect("state lock");
            state.split_calls += 1;
            Ok(format!("pane-{}", state.split_calls))
        }
        fn run_command(
            &self,
            _pane: &PaneId,
            _cmd: &str,
            _opts: &CommandOptions,
        ) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
            Ok(())
        }
        fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            Ok(Vec::new())
        }
        fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            Ok(vec!["pane-0".to_string()])
        }
    }

    let mux = PerTaskMux::default();
    let (_agent_harbor_home, manager) = make_manager().await;
    let launcher = SessionLauncher::new(mux.clone(), None);

    let cwd = std::env::current_dir().expect("current_dir");
    let starting_point = StartingPoint::RepositoryBranch {
        repository: cwd.to_string_lossy().to_string(),
        branch: "main".to_string(),
    };

    for task_id in ["rotate-1", "rotate-2"] {
        let params = TaskLaunchParams::builder()
            .starting_point(starting_point.clone())
            .working_copy_mode(WorkingCopyMode::InPlace)
            .description("per-task window test".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.2-codex".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }])
            .agent_type(AgentSoftware::Codex)
            .split_mode(SplitMode::None)
            .focus(false)
            .record(false)
            .task_id(task_id.to_string())
            .build()
            .expect("build params");

        let result = launcher.launch_via_task_manager(&*manager, params).await;
        let _ = writeln!(log.file, "task {} result: {result:?}", task_id);
        match result {
            TaskLaunchResult::Success { session_ids, .. } => {
                assert_eq!(
                    session_ids.len(),
                    1,
                    "expected one launched session for {}",
                    task_id
                );
            }
            TaskLaunchResult::Failure { error } => {
                panic!(
                    "expected success for {} but got failure: {}",
                    task_id, error
                );
            }
        }
    }

    let snapshot = mux.snapshot();
    let _ = writeln!(log.file, "snapshot: {snapshot:#?}");
    assert_eq!(
        snapshot.open_window_calls, 2,
        "each single-agent launch should open its own dedicated window"
    );
    assert_eq!(
        snapshot.split_calls, 0,
        "per-task windows should not require split_pane calls"
    );
    assert!(
        snapshot.open_window_titles.iter().all(|title| title.starts_with("ah-task-")),
        "per-task windows should use the ah-task-<id> naming prefix"
    );
}

#[tokio::test]
async fn tmux_single_launch_succeeds_after_arena_launch() {
    let mut log = TestLog::new("tmux_single_launch_succeeds_after_arena_launch");

    #[derive(Clone, Debug, Default)]
    struct State {
        next_window: usize,
        open_window_titles: Vec<String>,
        split_targets: Vec<String>,
        panes_by_window: std::collections::HashMap<String, Vec<String>>,
        window_titles: std::collections::HashMap<String, String>,
    }

    #[derive(Clone, Default)]
    struct SequenceMux {
        state: std::sync::Arc<std::sync::Mutex<State>>,
    }

    impl SequenceMux {
        fn snapshot(&self) -> State {
            self.state.lock().expect("state lock").clone()
        }
    }

    impl Multiplexer for SequenceMux {
        fn id(&self) -> &'static str {
            "tmux"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            Some("tmux-test".to_string())
        }
        fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
            let mut state = self.state.lock().expect("state lock");
            state.next_window += 1;
            let window_id = format!("sess:{}", state.next_window);
            let title = opts.title.unwrap_or("").to_string();
            state.open_window_titles.push(title.clone());
            state.window_titles.insert(window_id.clone(), title);
            state
                .panes_by_window
                .insert(window_id.clone(), vec![format!("{}.0", window_id)]);
            Ok(window_id)
        }
        fn split_pane(
            &self,
            window: Option<&WindowId>,
            target: Option<&PaneId>,
            _dir: SplitDirection,
            _percent: Option<u8>,
            _opts: &CommandOptions,
            _initial_cmd: Option<&str>,
        ) -> Result<PaneId, MuxError> {
            let mut state = self.state.lock().expect("state lock");

            let target_spec = target
                .cloned()
                .or_else(|| window.cloned())
                .ok_or_else(|| MuxError::CommandFailed("missing split target".to_string()))?;
            state.split_targets.push(target_spec.clone());

            let window_id = target_spec
                .split_once('.')
                .map(|(left, _)| left.to_string())
                .unwrap_or(target_spec.clone());

            let panes = state
                .panes_by_window
                .get_mut(&window_id)
                .ok_or_else(|| MuxError::CommandFailed(format!("unknown window: {}", window_id)))?;

            if target_spec.contains('.') && !panes.iter().any(|pane| pane == &target_spec) {
                return Err(MuxError::CommandFailed(format!(
                    "unknown target pane: {}",
                    target_spec
                )));
            }

            let new_pane = format!("{}.{}", window_id, panes.len());
            panes.push(new_pane.clone());
            Ok(new_pane)
        }
        fn run_command(
            &self,
            _pane: &PaneId,
            _cmd: &str,
            _opts: &CommandOptions,
        ) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
            Ok(())
        }
        fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            let state = self.state.lock().expect("state lock");
            let mut windows = state
                .window_titles
                .iter()
                .filter_map(|(window_id, title)| match title_substr {
                    Some(substr) if !title.contains(substr) => None,
                    _ => Some(window_id.clone()),
                })
                .collect::<Vec<_>>();
            windows.sort();
            Ok(windows)
        }
        fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            let window_id = window
                .split_once('.')
                .map(|(left, _)| left.to_string())
                .unwrap_or_else(|| window.clone());
            let state = self.state.lock().expect("state lock");
            Ok(state.panes_by_window.get(&window_id).cloned().unwrap_or_default())
        }
    }

    let mux = SequenceMux::default();
    let (_agent_harbor_home, manager) = make_manager().await;
    let launcher = SessionLauncher::new(mux.clone(), None);

    let cwd = std::env::current_dir().expect("current_dir");
    let starting_point = StartingPoint::RepositoryBranch {
        repository: cwd.to_string_lossy().to_string(),
        branch: "main".to_string(),
    };

    let arena_params = TaskLaunchParams::builder()
        .starting_point(starting_point.clone())
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("arena sequence".to_string())
        .agents(vec![
            AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.2-codex".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "opus".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
        ])
        .agent_type(AgentSoftware::Codex)
        .split_mode(SplitMode::Vertical)
        .focus(false)
        .record(false)
        .task_id("arena-sequence".to_string())
        .build()
        .expect("build arena params");

    let arena_result = launcher.launch_via_task_manager(&*manager, arena_params).await;
    let _ = writeln!(log.file, "arena_result: {arena_result:?}");
    match arena_result {
        TaskLaunchResult::Success { session_ids, .. } => {
            assert_eq!(
                session_ids.len(),
                2,
                "arena launch should start two sessions"
            );
        }
        TaskLaunchResult::Failure { error } => {
            panic!("expected arena launch success, got failure: {}", error);
        }
    }

    let single_params = TaskLaunchParams::builder()
        .starting_point(starting_point)
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("single after arena".to_string())
        .agents(vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5.2-codex".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }])
        .agent_type(AgentSoftware::Codex)
        .split_mode(SplitMode::None)
        .focus(false)
        .record(false)
        .task_id("single-after-arena".to_string())
        .build()
        .expect("build single params");

    let single_result = launcher.launch_via_task_manager(&*manager, single_params).await;
    let _ = writeln!(log.file, "single_result: {single_result:?}");
    match single_result {
        TaskLaunchResult::Success { session_ids, .. } => {
            assert_eq!(
                session_ids.len(),
                1,
                "single launch after arena should start one session"
            );
        }
        TaskLaunchResult::Failure { error } => {
            panic!(
                "expected single launch success after arena, got failure: {}",
                error
            );
        }
    }

    let snapshot = mux.snapshot();
    let _ = writeln!(log.file, "snapshot: {snapshot:#?}");
    assert!(
        snapshot.open_window_titles.iter().any(|title| title.starts_with("ah-task-")),
        "single launch after arena should create a dedicated per-task window"
    );
    assert!(
        snapshot.open_window_titles.len() >= 2,
        "expected at least 2 windows (arena + single), got {}",
        snapshot.open_window_titles.len()
    );
}

#[tokio::test]
async fn tmux_repeated_single_launches_succeed_without_arena() {
    let mut log = TestLog::new("tmux_repeated_single_launches_succeed_without_arena");
    #[cfg(unix)]
    let (fake_tmux_log, _path_guard, _fake_tmux_dir) = {
        use std::os::unix::fs::PermissionsExt;

        let mut fake_tmux_dir = std::env::temp_dir();
        let timestamp = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("valid time")
            .as_nanos();
        fake_tmux_dir.push(format!(
            "ah-tui-mux-fake-tmux-repeat-{}-{}",
            std::process::id(),
            timestamp
        ));
        std::fs::create_dir_all(&fake_tmux_dir).expect("create fake tmux directory");
        let fake_tmux_log = fake_tmux_dir.join("tmux.log");
        let fake_tmux_bin = fake_tmux_dir.join("tmux");
        let fake_tmux_script = format!(
            "#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> \"{}\"\n",
            fake_tmux_log.display()
        );
        std::fs::write(&fake_tmux_bin, fake_tmux_script).expect("write fake tmux script");
        let mut perms =
            std::fs::metadata(&fake_tmux_bin).expect("fake tmux metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_tmux_bin, perms).expect("set fake tmux permissions");

        let existing_path = std::env::var("PATH").unwrap_or_default();
        let path_with_fake_tmux = format!("{}:{existing_path}", fake_tmux_dir.display());
        let path_guard = EnvVarGuard::new("PATH", Some(&path_with_fake_tmux));

        (fake_tmux_log, path_guard, fake_tmux_dir)
    };

    #[derive(Clone, Debug, Default)]
    struct State {
        next_window: usize,
        open_window_titles: Vec<String>,
        split_targets: Vec<String>,
        panes_by_window: std::collections::HashMap<String, Vec<String>>,
        window_titles: std::collections::HashMap<String, String>,
    }

    #[derive(Clone, Default)]
    struct RepeatMux {
        state: std::sync::Arc<std::sync::Mutex<State>>,
    }

    impl RepeatMux {
        fn snapshot(&self) -> State {
            self.state.lock().expect("state lock").clone()
        }
    }

    impl Multiplexer for RepeatMux {
        fn id(&self) -> &'static str {
            "tmux"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            Some("tmux-test".to_string())
        }
        fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
            let mut state = self.state.lock().expect("state lock");
            state.next_window += 1;
            let window_id = format!("sess:{}", state.next_window);
            let title = opts.title.unwrap_or("").to_string();
            state.open_window_titles.push(title.clone());
            state.window_titles.insert(window_id.clone(), title);
            state
                .panes_by_window
                .insert(window_id.clone(), vec![format!("{}.0", window_id)]);
            Ok(window_id)
        }
        fn split_pane(
            &self,
            window: Option<&WindowId>,
            target: Option<&PaneId>,
            _dir: SplitDirection,
            _percent: Option<u8>,
            _opts: &CommandOptions,
            _initial_cmd: Option<&str>,
        ) -> Result<PaneId, MuxError> {
            let mut state = self.state.lock().expect("state lock");
            let target_spec = target
                .cloned()
                .or_else(|| window.cloned())
                .ok_or_else(|| MuxError::CommandFailed("missing split target".to_string()))?;
            state.split_targets.push(target_spec.clone());

            let window_id = target_spec
                .split_once('.')
                .map(|(left, _)| left.to_string())
                .unwrap_or(target_spec.clone());
            let panes = state
                .panes_by_window
                .get_mut(&window_id)
                .ok_or_else(|| MuxError::CommandFailed(format!("unknown window: {}", window_id)))?;

            let new_pane = format!("{}.{}", window_id, panes.len());
            panes.push(new_pane.clone());
            Ok(new_pane)
        }
        fn run_command(
            &self,
            _pane: &PaneId,
            _cmd: &str,
            _opts: &CommandOptions,
        ) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
            Ok(())
        }
        fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            let state = self.state.lock().expect("state lock");
            let mut windows = state
                .window_titles
                .iter()
                .filter_map(|(window_id, title)| match title_substr {
                    Some(substr) if !title.contains(substr) => None,
                    _ => Some(window_id.clone()),
                })
                .collect::<Vec<_>>();
            windows.sort();
            Ok(windows)
        }
        fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            let window_id = window
                .split_once('.')
                .map(|(left, _)| left.to_string())
                .unwrap_or_else(|| window.clone());
            let state = self.state.lock().expect("state lock");
            Ok(state.panes_by_window.get(&window_id).cloned().unwrap_or_default())
        }
    }

    let mux = RepeatMux::default();
    let (_agent_harbor_home, manager) = make_manager().await;
    let launcher = SessionLauncher::new(mux.clone(), None);

    let cwd = std::env::current_dir().expect("current_dir");
    let starting_point = StartingPoint::RepositoryBranch {
        repository: cwd.to_string_lossy().to_string(),
        branch: "main".to_string(),
    };

    for index in 0..6 {
        let params = TaskLaunchParams::builder()
            .starting_point(starting_point.clone())
            .working_copy_mode(WorkingCopyMode::InPlace)
            .description(format!("single launch {}", index))
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.2-codex".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }])
            .agent_type(AgentSoftware::Codex)
            .split_mode(SplitMode::None)
            .focus(false)
            .record(false)
            .task_id(format!("single-seq-{}", index))
            .build()
            .expect("build single params");

        let result = launcher.launch_via_task_manager(&*manager, params).await;
        let _ = writeln!(log.file, "launch[{index}] -> {result:?}");
        match result {
            TaskLaunchResult::Success { session_ids, .. } => {
                assert_eq!(
                    session_ids.len(),
                    1,
                    "single launch should produce one session"
                );
            }
            TaskLaunchResult::Failure { error } => {
                panic!("repeated single launch {index} failed unexpectedly: {error}");
            }
        }
    }

    let snapshot = mux.snapshot();
    let _ = writeln!(log.file, "snapshot: {snapshot:#?}");
    assert_eq!(
        snapshot.open_window_titles.len(),
        6,
        "repeated single launches should each open a dedicated per-task window"
    );
    assert!(
        snapshot.open_window_titles.iter().all(|title| title.starts_with("ah-task-")),
        "all per-task windows should use the ah-task-<id> naming prefix"
    );
    assert!(
        snapshot.split_targets.is_empty(),
        "per-task windows should not require split_pane calls"
    );

    #[cfg(unix)]
    {
        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let _ = writeln!(log.file, "tmux log:\n{tmux_log}");
        assert!(
            tmux_log.contains("window-style bg=colour238"),
            "expected per-task window style to be set (tmux log: {})",
            fake_tmux_log.display()
        );
        assert!(
            tmux_log.contains("window-active-style bg=colour238"),
            "expected per-task active style to be set (tmux log: {})",
            fake_tmux_log.display()
        );
    }
}

#[tokio::test]
async fn arena_like_launch_fails_when_second_session_does_not_start() {
    let mut log = TestLog::new("arena_like_launch_fails_when_second_session_does_not_start");

    #[derive(Clone, Default)]
    struct FailingSplitMux;

    impl Multiplexer for FailingSplitMux {
        fn id(&self) -> &'static str {
            "tmux"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            Some("tmux-test".to_string())
        }
        fn open_window(&self, _opts: &WindowOptions) -> Result<WindowId, MuxError> {
            Ok("window-1".to_string())
        }
        fn split_pane(
            &self,
            _window: Option<&WindowId>,
            _target: Option<&PaneId>,
            _dir: SplitDirection,
            _percent: Option<u8>,
            _opts: &CommandOptions,
            _initial_cmd: Option<&str>,
        ) -> Result<PaneId, MuxError> {
            Err(MuxError::CommandFailed("split failed".to_string()))
        }
        fn run_command(
            &self,
            _pane: &PaneId,
            _cmd: &str,
            _opts: &CommandOptions,
        ) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
            Ok(())
        }
        fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            Ok(Vec::new())
        }
        fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            Ok(Vec::new())
        }
    }

    let (_agent_harbor_home, manager) = make_manager().await;
    let launcher = SessionLauncher::new(FailingSplitMux, None);

    let cwd = std::env::current_dir().expect("current_dir");
    let starting_point = StartingPoint::RepositoryBranch {
        repository: cwd.to_string_lossy().to_string(),
        branch: "main".to_string(),
    };

    let params = TaskLaunchParams::builder()
        .starting_point(starting_point)
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("arena test".to_string())
        .agents(vec![
            AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "opus".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.1".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
        ])
        .agent_type(AgentSoftware::Claude)
        .split_mode(SplitMode::Vertical)
        .focus(false)
        .record(false)
        .task_id("arena-test".to_string())
        .build()
        .expect("build params");

    let result = launcher.launch_via_task_manager(&*manager, params).await;
    let _ = writeln!(log.file, "result: {result:?}");

    match result {
        TaskLaunchResult::Success { session_ids, .. } => {
            panic!("expected failure, got success: {session_ids:?}");
        }
        TaskLaunchResult::Failure { error } => {
            let _ = writeln!(log.file, "error: {error}");
            assert!(
                error.contains("Arena launch incomplete"),
                "unexpected failure message: {error}"
            );
        }
    }
}

#[tokio::test]
async fn tmux_launch_injects_selected_env_vars_into_panes() {
    let mut log = TestLog::new("tmux_launch_injects_selected_env_vars_into_panes");

    let _openai_key = EnvVarGuard::new("OPENAI_API_KEY", Some("sk-test"));
    let _ssh_sock = EnvVarGuard::new("SSH_AUTH_SOCK", Some("/tmp/ssh-agent.sock"));
    let _ah_var = EnvVarGuard::new("AH_TEST_ENV", Some("ah-test-value"));
    let _home = EnvVarGuard::new("HOME", Some("/tmp/ah-test-home"));
    let _xdg_config = EnvVarGuard::new("XDG_CONFIG_HOME", Some("/tmp/ah-test-config"));
    let _claude_var = EnvVarGuard::new("CLAUDE_TEST_ENV", Some("claude-test-value"));
    let _dbus = EnvVarGuard::new(
        "DBUS_SESSION_BUS_ADDRESS",
        Some("unix:path=/tmp/ah-test-dbus"),
    );
    let _display = EnvVarGuard::new("DISPLAY", Some(":77"));

    type CapturedEnvCell = std::sync::Arc<std::sync::Mutex<Option<Vec<(String, String)>>>>;

    #[derive(Clone, Default)]
    struct CapturedEnv {
        window_env: CapturedEnvCell,
        split_env: CapturedEnvCell,
    }

    #[derive(Clone, Default)]
    struct EnvCaptureMux {
        captured: CapturedEnv,
    }

    impl EnvCaptureMux {
        fn captured(&self) -> CapturedEnv {
            self.captured.clone()
        }
    }

    impl Multiplexer for EnvCaptureMux {
        fn id(&self) -> &'static str {
            "tmux"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            Some("tmux-test".to_string())
        }
        fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
            let snapshot = opts
                .env
                .map(|env| env.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect());
            *self.captured.window_env.lock().expect("window_env lock") = snapshot;
            Ok("window-1".to_string())
        }
        fn split_pane(
            &self,
            _window: Option<&WindowId>,
            _target: Option<&PaneId>,
            _dir: SplitDirection,
            _percent: Option<u8>,
            opts: &CommandOptions,
            _initial_cmd: Option<&str>,
        ) -> Result<PaneId, MuxError> {
            let snapshot = opts
                .env
                .map(|env| env.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect());
            *self.captured.split_env.lock().expect("split_env lock") = snapshot;
            Ok("pane-2".to_string())
        }
        fn run_command(
            &self,
            _pane: &PaneId,
            _cmd: &str,
            _opts: &CommandOptions,
        ) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
            Ok(())
        }
        fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            Ok(Vec::new())
        }
        fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            Ok(Vec::new())
        }
    }

    let mux = EnvCaptureMux::default();
    let captured = mux.captured();
    let (_agent_harbor_home, manager) = make_manager().await;
    let launcher = SessionLauncher::new(mux, None);

    let cwd = std::env::current_dir().expect("current_dir");
    let starting_point = StartingPoint::RepositoryBranch {
        repository: cwd.to_string_lossy().to_string(),
        branch: "main".to_string(),
    };

    let params = TaskLaunchParams::builder()
        .starting_point(starting_point)
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("env inject test".to_string())
        .agents(vec![
            AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "opus".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.1".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
        ])
        .agent_type(AgentSoftware::Claude)
        .split_mode(SplitMode::Vertical)
        .focus(false)
        .record(false)
        .task_id("env-inject-test".to_string())
        .build()
        .expect("build params");

    let result = launcher.launch_via_task_manager(&*manager, params).await;
    let window_env = captured.window_env.lock().expect("window_env lock").clone();
    let split_env = captured.split_env.lock().expect("split_env lock").clone();
    let _ = writeln!(log.file, "result: {result:?}");
    let _ = writeln!(log.file, "window_env: {window_env:?}");
    let _ = writeln!(log.file, "split_env: {split_env:?}");

    let contains = |env: &[(String, String)], key: &str| env.iter().any(|(k, _)| k == key);

    let window_env = window_env.expect("window env should be set");
    let split_env = split_env.expect("split env should be set");
    assert!(
        contains(&window_env, "OPENAI_API_KEY"),
        "window env missing OPENAI_API_KEY"
    );
    assert!(
        contains(&split_env, "OPENAI_API_KEY"),
        "split env missing OPENAI_API_KEY"
    );
    assert!(
        contains(&window_env, "SSH_AUTH_SOCK"),
        "window env missing SSH_AUTH_SOCK"
    );
    assert!(
        contains(&split_env, "SSH_AUTH_SOCK"),
        "split env missing SSH_AUTH_SOCK"
    );
    assert!(
        contains(&window_env, "AH_TEST_ENV"),
        "window env missing AH_TEST_ENV"
    );
    assert!(
        contains(&split_env, "AH_TEST_ENV"),
        "split env missing AH_TEST_ENV"
    );
    assert!(contains(&window_env, "HOME"), "window env missing HOME");
    assert!(contains(&split_env, "HOME"), "split env missing HOME");
    assert!(
        contains(&window_env, "XDG_CONFIG_HOME"),
        "window env missing XDG_CONFIG_HOME"
    );
    assert!(
        contains(&split_env, "XDG_CONFIG_HOME"),
        "split env missing XDG_CONFIG_HOME"
    );
    assert!(
        contains(&window_env, "CLAUDE_TEST_ENV"),
        "window env missing CLAUDE_TEST_ENV"
    );
    assert!(
        contains(&split_env, "CLAUDE_TEST_ENV"),
        "split env missing CLAUDE_TEST_ENV"
    );
    assert!(
        contains(&window_env, "DBUS_SESSION_BUS_ADDRESS"),
        "window env missing DBUS_SESSION_BUS_ADDRESS"
    );
    assert!(
        contains(&split_env, "DBUS_SESSION_BUS_ADDRESS"),
        "split env missing DBUS_SESSION_BUS_ADDRESS"
    );
    assert!(
        contains(&window_env, "DISPLAY"),
        "window env missing DISPLAY"
    );
    assert!(contains(&split_env, "DISPLAY"), "split env missing DISPLAY");
}

// Used to silence unused-warnings for PathBuf import in case of cfg paths.
#[allow(dead_code)]
fn _force_pathbuf_used() -> PathBuf {
    PathBuf::new()
}
