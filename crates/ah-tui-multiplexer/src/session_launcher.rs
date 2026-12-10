// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session launcher: spawns a prepared agent session inside a multiplexer pane.
//!
//! The headless `LocalTaskManager` in `ah-core` produces a [`PreparedSession`]
//! (workspace, agent argv, env, recorder socket path). The TUI then hands that
//! `PreparedSession` to a [`SessionLauncher`], which creates the appropriate
//! tmux/zellij/etc window/pane and spawns the agent inside it. After the
//! agent is running, the caller invokes `register_external_session` on the
//! task manager so the daemon can track the session.

use ah_core::agent_executor::AgentExecutor;
use ah_core::task_manager::{PreparedSession, TaskLaunchParams, TaskLaunchResult, TaskManager};
use ah_domain_types::{AgentChoice, SplitMode};
use ah_mux_core::{CommandOptions, Multiplexer, WindowId, WindowOptions};
use std::sync::{Arc, Mutex};

use crate::{AwMultiplexer, LayoutConfig, PaneRole};

const TMUX_TASKS_WINDOW_TITLE: &str = "ah-tasks";
const TMUX_TASKS_WINDOW_BG_STYLE: &str = "bg=colour238";
const TMUX_TASKS_HISTORY_LIMIT: &str = "200000";
const TMUX_TERM_BCE_FRIENDLY: &str = "screen-256color-bce";
const TMUX_SHARED_TASKS_MAX_PANES: usize = 12;

fn tmux_command() -> std::process::Command {
    ah_mux::tmux::tmux_command()
}

#[derive(Debug, Clone)]
struct SharedTasksWindowState {
    window_id: WindowId,
}

/// The `select-pane` arguments that title a task's pane. tmux expands
/// formats in a pane title, where `#(cmd)` runs a shell command (#354), and
/// the title comes from the task's prompt, so it is escaped
/// ([`ah_mux::tmux::escape_tmux_format`]) and tmux shows it as written.
fn tmux_pane_title_args(pane_id: &str, title: &str) -> [String; 5] {
    [
        "select-pane".to_string(),
        "-t".to_string(),
        pane_id.to_string(),
        "-T".to_string(),
        ah_mux::tmux::escape_tmux_format(title),
    ]
}

fn best_effort_set_tmux_pane_title(pane_id: &str, title: &str) {
    let _ = tmux_command().args(tmux_pane_title_args(pane_id, title)).status();
}

fn best_effort_set_tmux_pane_user_option(pane_id: &str, option: &str, value: &str) {
    let _ = tmux_command().args(["set-option", "-p", "-t", pane_id, option, value]).status();
}

/// Stamp a task's session pane with the identity markers other surfaces find
/// it by: `@ah_task_id`, `@ah_session_id` and the attach marker
/// `@ah_attach_session=<session id>` ([`crate::ATTACH_SESSION_MARKER`]). The
/// attach marker is what `ah session attach`, the inbox's Next and the
/// external focus commands look for before opening a duplicate viewer of the
/// session (`specs/TUI-PRD.md` TWT-AREQ1; `specs/Terminal-Multiplexers/tmux.md`
/// § Creating a Task Window).
fn best_effort_tag_tmux_task_pane(pane_id: &str, task_id: &str, session_id: &str) {
    best_effort_set_tmux_pane_user_option(pane_id, "@ah_task_id", task_id);
    best_effort_set_tmux_pane_user_option(pane_id, "@ah_session_id", session_id);
    best_effort_set_tmux_pane_user_option(
        pane_id,
        &format!("@{}", crate::ATTACH_SESSION_MARKER),
        session_id,
    );
}

fn best_effort_set_tmux_pane_remain_on_exit(pane_id: &str) {
    let _ = tmux_command()
        .args(["set-option", "-p", "-t", pane_id, "remain-on-exit", "on"])
        .status();
}

fn best_effort_disable_tmux_window_auto_rename(window_id: &str) {
    let _ = tmux_command()
        .args([
            "set-window-option",
            "-t",
            window_id,
            "automatic-rename",
            "off",
        ])
        .status();
    let _ = tmux_command()
        .args(["set-window-option", "-t", window_id, "allow-rename", "off"])
        .status();
}

pub(crate) fn sanitize_tmux_window_name(name: &str) -> String {
    name.chars()
        .map(|c| if c == '.' || c == ':' { '_' } else { c })
        .take(40)
        .collect()
}

/// The `rename-window` arguments that name a task's window: the name
/// shortened and cleaned ([`sanitize_tmux_window_name`]), then escaped for
/// tmux's format expansion, where `#(cmd)` runs a shell command (#354). The
/// escape comes last, so the cut to 40 characters never splits a `##`.
fn tmux_rename_window_args(window_id: &str, name: &str) -> [String; 4] {
    [
        "rename-window".to_string(),
        "-t".to_string(),
        window_id.to_string(),
        ah_mux::tmux::escape_tmux_format(&sanitize_tmux_window_name(name)),
    ]
}

fn best_effort_rename_tmux_window(window_id: &str, name: &str) {
    let _ = tmux_command().args(tmux_rename_window_args(window_id, name)).status();
}

fn best_effort_set_tmux_window_background(window_id: &str) {
    let _ = tmux_command()
        .args([
            "set-window-option",
            "-t",
            window_id,
            "window-style",
            TMUX_TASKS_WINDOW_BG_STYLE,
        ])
        .status();
    let _ = tmux_command()
        .args([
            "set-window-option",
            "-t",
            window_id,
            "window-active-style",
            TMUX_TASKS_WINDOW_BG_STYLE,
        ])
        .status();
}

pub(crate) fn best_effort_enable_tmux_window_mouse(window_id: &str) {
    let session_target = window_id
        .split_once(':')
        .map(|(session, _)| session)
        .filter(|session| !session.is_empty())
        .unwrap_or(window_id);

    let _ = tmux_command()
        .args(["set-option", "-t", session_target, "mouse", "on"])
        .status();

    let _ = tmux_command()
        .args([
            "set-window-option",
            "-t",
            window_id,
            "history-limit",
            TMUX_TASKS_HISTORY_LIMIT,
        ])
        .status();
}

fn terminfo_entry_exists(term: &str) -> bool {
    let Some(first_byte) = term.as_bytes().first().copied() else {
        return false;
    };

    let subdir = if first_byte.is_ascii_alphabetic() {
        String::from_utf8_lossy(&[first_byte]).to_string()
    } else {
        format!("{first_byte:02x}")
    };

    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("TERMINFO") {
        if !dir.is_empty() {
            dirs.push(std::path::PathBuf::from(dir));
        }
    }
    if let Some(dirs_var) = std::env::var_os("TERMINFO_DIRS") {
        for dir in dirs_var.to_string_lossy().split(':') {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                dirs.push(std::path::PathBuf::from(trimmed));
            }
        }
    }

    dirs.push(std::path::PathBuf::from("/etc/terminfo"));
    dirs.push(std::path::PathBuf::from("/usr/share/terminfo"));
    dirs.push(std::path::PathBuf::from("/lib/terminfo"));
    dirs.push(std::path::PathBuf::from("/usr/lib/terminfo"));

    dirs.into_iter().any(|dir| dir.join(&subdir).join(term).exists())
}

fn wrap_command_with_tmux_term_bce(command: &str) -> String {
    if terminfo_entry_exists(TMUX_TERM_BCE_FRIENDLY) {
        format!("env TERM={} {}", TMUX_TERM_BCE_FRIENDLY, command)
    } else {
        command.to_string()
    }
}

/// Result of [`SessionLauncher::launch_via_task_manager`] for a single
/// session. Currently aggregated into [`TaskLaunchResult`].
#[derive(Clone, Debug)]
pub struct LaunchedSession {
    pub session_id: String,
    pub agent_pid: u32,
    pub mux_kind: String,
    pub window_ref: String,
    pub pane_ref: String,
}

/// Spawns prepared agent sessions inside multiplexer panes.
pub struct SessionLauncher<M: Multiplexer + Send + Sync + 'static> {
    multiplexer: AwMultiplexer<M>,
    tui_user_shell: Option<String>,
    shared_tasks_window: Arc<Mutex<Option<SharedTasksWindowState>>>,
}

impl<M> SessionLauncher<M>
where
    M: Multiplexer + Send + Sync + 'static,
{
    pub fn new(multiplexer: M, tui_user_shell: Option<String>) -> Self {
        Self {
            multiplexer: AwMultiplexer::new(multiplexer),
            tui_user_shell,
            shared_tasks_window: Arc::new(Mutex::new(None)),
        }
    }

    pub fn inner(&self) -> &M {
        self.multiplexer.inner()
    }

    /// Drive the full prepare → spawn → register flow against a `TaskManager`.
    ///
    /// This is the M13c launch path: the task manager prepares each session
    /// (workspace + argv + env), the launcher spawns each agent in a
    /// multiplexer pane, and reports each one back via
    /// `register_external_session` on the same task manager.
    pub async fn launch_via_task_manager(
        &self,
        task_manager: &dyn TaskManager,
        params: TaskLaunchParams,
    ) -> TaskLaunchResult {
        tracing::info!(
            "Starting task launch for description: {} with {} model(s)",
            params.description(),
            params.models().len()
        );

        let is_tmux = self.multiplexer.inner().id() == "tmux";

        let base_task_id = params.task_id().to_string();
        let process_cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let starting_dir = if params.repository().is_empty() {
            process_cwd
        } else {
            std::path::PathBuf::from(params.repository())
        };
        let current_dir = starting_dir.clone();

        let total_sessions: usize = params.models().iter().map(|m| m.count).sum();
        let is_arena_like = total_sessions == 2
            && params.models().len() == 2
            && params.models().iter().all(|m| m.count == 1)
            && params.models()[0].agent.software != params.models()[1].agent.software;

        let mut launched_task_ids: Vec<String> = Vec::new();
        let mut launched_working_dirs: Vec<std::path::PathBuf> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let mut session_plans: Vec<(String, PreparedSession, std::path::PathBuf, AgentChoice)> =
            Vec::new();
        let mut global_instance_index = 0usize;

        for (model_index, model) in params.models().iter().enumerate() {
            for instance_index in 0..model.count {
                let session_id = if params.models().len() == 1 && model.count == 1 {
                    base_task_id.clone()
                } else if model.count == 1 {
                    format!("{}-{}", base_task_id, model_index)
                } else {
                    format!("{}-{}", base_task_id, global_instance_index)
                };

                tracing::info!(
                    "Launching task for agent '{:?}' with version '{}' and model '{}' (instance {}/{}) with session ID: {}",
                    model.agent.software,
                    model.agent.version,
                    model.model,
                    instance_index + 1,
                    model.count,
                    session_id
                );
                global_instance_index += 1;

                let mut per_session_params = params.clone();
                per_session_params.set_task_id(session_id.clone());
                per_session_params.set_models(vec![AgentChoice {
                    agent: model.agent.clone(),
                    model: model.model.clone(),
                    count: 1,
                    settings: model.settings.clone(),
                    display_name: model.display_name.clone(),
                    acp_stdio_launch_command: model.acp_stdio_launch_command.clone(),
                    tier: None,
                }]);

                match task_manager.prepare_session(per_session_params).await {
                    Ok(prepared) => {
                        let session_cwd = prepared.working_dir.clone();
                        session_plans.push((session_id, prepared, session_cwd, model.clone()));
                    }
                    Err(e) => {
                        tracing::error!("Failed to prepare session for {}: {}", session_id, e);
                        errors.push(format!(
                            "Failed to prepare session for {}: {}",
                            session_id, e
                        ));
                    }
                }
            }
        }

        if let Some(shell_template) = self.tui_user_shell.as_deref() {
            tracing::info!(
                shell_template = %shell_template,
                cwd = %current_dir.display(),
                "TUI shell pane command configured but disabled (agent-only layout)"
            );
        }

        // Reuse the single shared SplitMode → placement algorithm (also used by
        // the in-viewer view-composition layer, M3) so there is no parallel
        // scheme. `None` opens a fresh window and has no split direction of its
        // own, so it falls back to `Auto` here.
        let split_direction =
            crate::view_placement::split_direction_for_split_mode(*params.split_mode());

        let mut window_id: Option<String> = None;
        let mut split_source: Option<String> = None;

        let tmux_shared_window_has_capacity = |window_id: &WindowId| -> bool {
            match self.multiplexer.inner().list_panes(window_id) {
                Ok(panes) => panes.len() < TMUX_SHARED_TASKS_MAX_PANES,
                Err(_) => true,
            }
        };

        // Disabled in current behaviour; matches prior code's dormant shared-window path.
        let use_shared_tasks_window = false;

        for (session_id, prepared, session_cwd, agent_choice) in session_plans {
            let agent_cmd_inner = prepared
                .agent_argv
                .iter()
                .map(|os| AgentExecutor::shell_escape(os.to_string_lossy().as_ref()))
                .collect::<Vec<_>>()
                .join(" ");
            let agent_cmd_inner = if is_tmux {
                wrap_command_with_tmux_term_bce(&agent_cmd_inner)
            } else {
                agent_cmd_inner
            };

            tracing::info!(
                "Generated agent command for {}: {}",
                session_id,
                agent_cmd_inner
            );

            let env_vars: Vec<(String, String)> = prepared.env.clone();
            let env_owned: Vec<(String, String)> = env_vars.clone();
            let env_refs: Vec<(&str, &str)> =
                env_owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let env_slice: Option<&[(&str, &str)]> = if env_refs.is_empty() {
                None
            } else {
                Some(env_refs.as_slice())
            };

            let effective_cwd = &session_cwd;

            if window_id.is_none() {
                let mut layout_split_mode = *params.split_mode();
                if is_tmux && !use_shared_tasks_window {
                    layout_split_mode = SplitMode::None;
                }

                if use_shared_tasks_window {
                    let shared_snapshot = self.shared_tasks_window.lock().unwrap().clone();

                    let (tasks_window_id, first_agent_pane) = match shared_snapshot {
                        None => {
                            let existing_window = self
                                .multiplexer
                                .inner()
                                .list_windows(Some(TMUX_TASKS_WINDOW_TITLE))
                                .ok()
                                .and_then(|windows| {
                                    windows
                                        .into_iter()
                                        .rev()
                                        .find(|window| tmux_shared_window_has_capacity(window))
                                });

                            if let Some(window_id) = existing_window {
                                best_effort_disable_tmux_window_auto_rename(&window_id);
                                best_effort_set_tmux_window_background(&window_id);
                                best_effort_enable_tmux_window_mouse(&window_id);

                                match self.multiplexer.inner().split_pane(
                                    Some(&window_id),
                                    None,
                                    split_direction,
                                    Some(50),
                                    &CommandOptions {
                                        cwd: Some(effective_cwd),
                                        env: env_slice,
                                    },
                                    Some(&agent_cmd_inner),
                                ) {
                                    Ok(pane_id) => {
                                        let mut shared = self.shared_tasks_window.lock().unwrap();
                                        *shared = Some(SharedTasksWindowState {
                                            window_id: window_id.clone(),
                                        });
                                        (window_id, pane_id)
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            session_id = %session_id,
                                            error = %err,
                                            "Failed to split existing shared tmux tasks window; falling back to per-task window"
                                        );
                                        (String::new(), String::new())
                                    }
                                }
                            } else {
                                let window_opts = WindowOptions {
                                    title: Some(TMUX_TASKS_WINDOW_TITLE),
                                    cwd: Some(effective_cwd),
                                    profile: None,
                                    init_command: Some(&agent_cmd_inner),
                                    focus: params.focus(),
                                    env: env_slice,
                                };
                                match self.multiplexer.inner().open_window(&window_opts) {
                                    Ok(window_id) => {
                                        best_effort_disable_tmux_window_auto_rename(&window_id);
                                        best_effort_set_tmux_window_background(&window_id);
                                        best_effort_enable_tmux_window_mouse(&window_id);
                                        let first_pane = self
                                            .multiplexer
                                            .inner()
                                            .list_panes(&window_id)
                                            .ok()
                                            .and_then(|panes| panes.into_iter().next())
                                            .unwrap_or_else(|| window_id.clone());

                                        let mut shared = self.shared_tasks_window.lock().unwrap();
                                        *shared = Some(SharedTasksWindowState {
                                            window_id: window_id.clone(),
                                        });
                                        (window_id, first_pane)
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            session_id = %session_id,
                                            error = %err,
                                            "Failed to create shared tmux tasks window; falling back to per-task window"
                                        );
                                        (String::new(), String::new())
                                    }
                                }
                            }
                        }
                        Some(shared) => {
                            if !tmux_shared_window_has_capacity(&shared.window_id) {
                                let mut shared_state = self.shared_tasks_window.lock().unwrap();
                                *shared_state = None;
                                (String::new(), String::new())
                            } else {
                                match self.multiplexer.inner().split_pane(
                                    Some(&shared.window_id),
                                    None,
                                    split_direction,
                                    Some(50),
                                    &CommandOptions {
                                        cwd: Some(effective_cwd),
                                        env: env_slice,
                                    },
                                    Some(&agent_cmd_inner),
                                ) {
                                    Ok(pane_id) => {
                                        best_effort_disable_tmux_window_auto_rename(
                                            &shared.window_id,
                                        );
                                        best_effort_set_tmux_window_background(&shared.window_id);
                                        best_effort_enable_tmux_window_mouse(&shared.window_id);
                                        (shared.window_id, pane_id)
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            session_id = %session_id,
                                            error = %err,
                                            "Failed to split shared tmux tasks window; falling back to per-task window"
                                        );
                                        let mut shared_state =
                                            self.shared_tasks_window.lock().unwrap();
                                        *shared_state = None;
                                        (String::new(), String::new())
                                    }
                                }
                            }
                        }
                    };

                    if !tasks_window_id.is_empty() && !first_agent_pane.is_empty() {
                        let pane_title = format!("ah-task-{}", session_id);
                        best_effort_set_tmux_pane_title(&first_agent_pane, &pane_title);
                        best_effort_tag_tmux_task_pane(
                            &first_agent_pane,
                            &base_task_id,
                            &session_id,
                        );
                        best_effort_set_tmux_pane_remain_on_exit(&first_agent_pane);

                        let _ = task_manager
                            .register_external_session(
                                session_id.clone(),
                                0,
                                self.multiplexer.inner().id().to_string(),
                                tasks_window_id.clone(),
                                first_agent_pane.clone(),
                                agent_choice.clone(),
                            )
                            .await;

                        window_id = Some(tasks_window_id);
                        split_source = Some(first_agent_pane);
                        tracing::info!("Task launched successfully with ID: {}", session_id);
                        launched_task_ids.push(session_id);
                        launched_working_dirs.push(prepared.working_dir.clone());
                        continue;
                    }

                    layout_split_mode = SplitMode::None;
                }

                let layout_config = LayoutConfig {
                    task_id: &base_task_id,
                    working_dir: effective_cwd,
                    editor_cmd: None,
                    agent_cmd: &agent_cmd_inner,
                    log_cmd: None,
                    split_mode: layout_split_mode,
                    focus: params.focus(),
                    env: if env_vars.is_empty() {
                        None
                    } else {
                        Some(env_vars.clone())
                    },
                    title: None,
                };

                // The shared SplitMode → placement algorithm (also used by
                // `ah session attach --split`): split as asked, else a window.
                let layout_result =
                    self.multiplexer.place_task_layout(&layout_config).map(|placed| placed.layout);

                match layout_result {
                    Ok(layout_handle) => {
                        if is_tmux {
                            best_effort_disable_tmux_window_auto_rename(&layout_handle.window_id);
                            let window_title = params
                                .title()
                                .map(|t| {
                                    let suffix = &session_id[session_id.len().saturating_sub(4)..];
                                    format!("{} [{}]", t, suffix)
                                })
                                .unwrap_or_else(|| format!("ah-task-{}", session_id));
                            best_effort_rename_tmux_window(&layout_handle.window_id, &window_title);
                            best_effort_set_tmux_window_background(&layout_handle.window_id);
                            best_effort_enable_tmux_window_mouse(&layout_handle.window_id);
                        }
                        let agent_pane = layout_handle
                            .panes
                            .get(&PaneRole::Agent)
                            .cloned()
                            .unwrap_or_else(|| layout_handle.window_id.clone());
                        if is_tmux {
                            let pane_title = format!("ah-task-{}", session_id);
                            best_effort_set_tmux_pane_title(&agent_pane, &pane_title);
                            best_effort_tag_tmux_task_pane(&agent_pane, &base_task_id, &session_id);
                            best_effort_set_tmux_pane_remain_on_exit(&agent_pane);
                        }

                        let _ = task_manager
                            .register_external_session(
                                session_id.clone(),
                                0,
                                self.multiplexer.inner().id().to_string(),
                                layout_handle.window_id.clone(),
                                agent_pane.clone(),
                                agent_choice.clone(),
                            )
                            .await;

                        window_id = Some(layout_handle.window_id);
                        split_source = Some(agent_pane);
                        tracing::info!("Task launched successfully with ID: {}", session_id);
                        launched_task_ids.push(session_id);
                        launched_working_dirs.push(prepared.working_dir.clone());
                    }
                    Err(e) => {
                        tracing::error!("Task launch failed for {}: {}", session_id, e);
                        errors.push(format!(
                            "Failed to create task layout for {}: {}",
                            session_id, e
                        ));
                    }
                }
                continue;
            }

            let Some(active_window) = window_id.as_ref() else {
                errors.push(format!(
                    "Missing multiplexer window for session {}",
                    session_id
                ));
                continue;
            };

            let split_result = self.multiplexer.inner().split_pane(
                Some(active_window),
                split_source.as_ref(),
                split_direction,
                Some(50),
                &CommandOptions {
                    cwd: Some(effective_cwd),
                    env: env_slice,
                },
                Some(&agent_cmd_inner),
            );

            match split_result {
                Ok(pane_id) => {
                    if is_tmux {
                        let pane_title = format!("ah-task-{}", session_id);
                        best_effort_set_tmux_pane_title(&pane_id, &pane_title);
                        best_effort_tag_tmux_task_pane(&pane_id, &base_task_id, &session_id);
                        best_effort_set_tmux_pane_remain_on_exit(&pane_id);
                        best_effort_set_tmux_window_background(active_window);
                        best_effort_enable_tmux_window_mouse(active_window);
                    }

                    let _ = task_manager
                        .register_external_session(
                            session_id.clone(),
                            0,
                            self.multiplexer.inner().id().to_string(),
                            active_window.clone(),
                            pane_id.clone(),
                            agent_choice.clone(),
                        )
                        .await;

                    split_source = Some(pane_id);
                    tracing::info!("Task launched successfully with ID: {}", session_id);
                    launched_task_ids.push(session_id);
                    launched_working_dirs.push(prepared.working_dir.clone());
                }
                Err(e) => {
                    tracing::error!("Task launch failed for {}: {}", session_id, e);
                    errors.push(format!(
                        "Failed to create task layout for {}: {}",
                        session_id, e
                    ));
                }
            }
        }

        let expected_total_sessions = total_sessions;
        let is_arena_like_launch = is_arena_like;

        if launched_task_ids.is_empty() {
            TaskLaunchResult::Failure {
                error: format!("All task launches failed: {}", errors.join("; ")),
            }
        } else if is_arena_like_launch && launched_task_ids.len() != expected_total_sessions {
            let launched = launched_task_ids.join(", ");
            let error_details = if errors.is_empty() {
                String::new()
            } else {
                format!("; errors: {}", errors.join("; "))
            };
            TaskLaunchResult::Failure {
                error: format!(
                    "Arena launch incomplete: started {}/{} session(s) ({}){}",
                    launched_task_ids.len(),
                    expected_total_sessions,
                    launched,
                    error_details
                ),
            }
        } else {
            if !errors.is_empty() {
                tracing::warn!("Some tasks failed to launch: {}", errors.join("; "));
            }
            TaskLaunchResult::Success {
                session_ids: launched_task_ids,
                working_dirs: launched_working_dirs,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_tmux_window_name_replaces_dot_and_colon() {
        assert_eq!(sanitize_tmux_window_name("fix.auth:bug"), "fix_auth_bug");
    }

    #[test]
    fn sanitize_tmux_window_name_truncates_to_40_chars() {
        let long_name = "a".repeat(60);
        let sanitized = sanitize_tmux_window_name(&long_name);
        assert_eq!(sanitized.len(), 40);
    }

    #[test]
    fn sanitize_tmux_window_name_preserves_normal_chars() {
        assert_eq!(
            sanitize_tmux_window_name("Fix auth bug [a3f2]"),
            "Fix auth bug [a3f2]"
        );
    }

    #[test]
    fn sanitize_tmux_window_name_empty_input() {
        assert_eq!(sanitize_tmux_window_name(""), "");
    }
}

/// The task-title sinks on a real tmux server (#354): a task's window name
/// and pane title come from its prompt, and tmux expands formats in both,
/// where `#(cmd)` runs a shell command ([`crate::test_tmux`]). Each test runs
/// the sink's own arguments against the server.
#[cfg(all(test, unix))]
mod real_tmux_title_tests {
    use super::*;
    use crate::test_tmux::{MARKER_NAME, PrivateTmux, SESSION};

    fn as_strs(args: &[String]) -> Vec<&str> {
        args.iter().map(String::as_str).collect()
    }

    /// `select-pane` with a `run-shell` chained after it: no hook fires
    /// after `select-pane` on tmux 3.4, so this holds the client instead
    /// ([`crate::test_tmux`]).
    fn pane_title_args_holding_the_client(pane: &str, title: &str) -> Vec<String> {
        let mut args = tmux_pane_title_args(pane, title).to_vec();
        args.extend([";", "run-shell", "sleep 0.5"].map(String::from));
        args
    }

    /// `format` expanded for `target`, as tmux stores it.
    fn shown(tmux: &PrivateTmux, target: &str, format: &str) -> String {
        tmux.expect_ok(&["display-message", "-p", "-t", target, format])
            .trim_end_matches('\n')
            .to_string()
    }

    #[test]
    fn task_window_name_holding_a_tmux_format_runs_nothing() {
        let Some(tmux) = PrivateTmux::start() else {
            return;
        };
        let window = format!("{SESSION}:0");
        // The marker is named relative to the client's directory: tmux 3.4's
        // `rename-window` stores a `$` before a name as `\$`, so the name
        // could not be compared as written; the cleaned-up name keeps no `.`
        // and at most 40 characters, so the payload is short and has none.
        let name = format!("t #(touch {MARKER_NAME}) ##");
        let name = name.as_str();
        tmux.expect_ok(&as_strs(&tmux_rename_window_args(&window, name)));
        let ran = tmux.job_ran();
        let shown_name = shown(&tmux, &window, "#{window_name}");
        assert!(
            !ran,
            "the window name's `#(...)` ran a shell command (socket {})",
            tmux.socket()
        );
        assert_eq!(
            shown_name,
            name,
            "the window must show the name as written (socket {})",
            tmux.socket()
        );
    }

    #[test]
    fn task_pane_title_holding_a_tmux_format_runs_nothing() {
        let Some(tmux) = PrivateTmux::start() else {
            return;
        };
        let pane = format!("{SESSION}:0.0");
        let title = r#"fix #(touch "$AH_TEST_MARKER") #{session_name} ##"#;
        tmux.expect_ok(&as_strs(&pane_title_args_holding_the_client(&pane, title)));
        let ran = tmux.job_ran();
        let shown_title = shown(&tmux, &pane, "#{pane_title}");
        assert!(
            !ran,
            "the pane title's `#(...)` ran a shell command (socket {})",
            tmux.socket()
        );
        assert_eq!(
            shown_title,
            title,
            "the pane must show the title as written (socket {})",
            tmux.socket()
        );
    }

    /// The control: ordinary titles reach tmux unchanged, apart from the
    /// window name's own clean-up ([`sanitize_tmux_window_name`]).
    #[test]
    fn task_titles_without_formats_are_shown_as_written() {
        let Some(tmux) = PrivateTmux::start() else {
            return;
        };
        let window = format!("{SESSION}:0");
        let pane = format!("{SESSION}:0.0");
        let title = "Fix auth bug [a3f2] - 50% done (v2)";
        tmux.expect_ok(&as_strs(&tmux_rename_window_args(
            &window,
            "fix.auth:bug [a3f2] (v2)",
        )));
        tmux.expect_ok(&as_strs(&pane_title_args_holding_the_client(&pane, title)));
        assert_eq!(
            shown(&tmux, &window, "#{window_name}"),
            "fix_auth_bug [a3f2] (v2)"
        );
        assert_eq!(shown(&tmux, &pane, "#{pane_title}"), title);
        assert!(!tmux.job_ran(), "socket {}", tmux.socket());
    }
}
