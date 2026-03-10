// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Low-level, AH-agnostic multiplexer trait and shared types
//!
//! This crate defines the common interface that all terminal multiplexer
//! implementations must provide, without any agent-harbor specific logic.

/// Opaque identifiers; implementations may encode native IDs/titles internally.
pub type WindowId = String;
pub type PaneId = String;

/// Structured information about a pane, returned by [`Multiplexer::list_panes_detailed`].
#[derive(Debug, Clone, Default)]
pub struct PaneInfo {
    pub pane_id: PaneId,
    pub title: String,
    pub start_command: String,
    /// Arbitrary metadata key/value pairs (e.g. tmux user options like `@ah_task_id`).
    pub metadata: std::collections::HashMap<String, String>,
}

/// Structured information about a window (tmux window / Zellij tab).
#[derive(Debug, Clone, Default)]
pub struct WindowInfo {
    pub window_id: WindowId,
    pub name: String,
    pub session_name: String,
}

/// Structured information about a multiplexer session.
#[derive(Debug, Clone, Default)]
pub struct SessionInfo {
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitDirection {
    Horizontal,
    Vertical,
    Auto, // Might not be supproted by all muxes
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum SplitMode {
    /// No splitting - create new window
    None,
    /// Split horizontally (side by side)
    Horizontal,
    /// Split vertically (top/bottom)
    Vertical,
    /// Auto - let the multiplexer decide the best split direction
    Auto,
}

#[derive(Clone, Debug, Default)]
pub struct WindowOptions<'a> {
    pub title: Option<&'a str>,
    pub cwd: Option<&'a std::path::Path>,
    pub profile: Option<&'a str>, // implementation-defined (e.g., iTerm2 profile)
    pub init_command: Option<&'a str>, // optional command to run when window is created
    pub focus: bool,
    /// Environment variables to inject into the new window.
    /// This is particularly important for PATH to ensure agent binaries are found.
    pub env: Option<&'a [(&'a str, &'a str)]>,
}

#[derive(Clone, Debug, Default)]
pub struct CommandOptions<'a> {
    pub cwd: Option<&'a std::path::Path>,
    pub env: Option<&'a [(&'a str, &'a str)]>,
}

#[derive(thiserror::Error, Debug)]
pub enum MuxError {
    #[error("multiplexer not available: {0}")]
    NotAvailable(&'static str),
    #[error("not found")]
    NotFound,
    #[error("command failed: {0}")]
    CommandFailed(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("configuration error: {0}")]
    ConfigurationError(String),
    #[error("other: {0}")]
    Other(String),
}

/// Core multiplexer trait that all implementations must provide
pub trait Multiplexer {
    /// Implementation identifier (e.g., "tmux", "wezterm", "kitty", "iterm2", "vim", "emacs").
    fn id(&self) -> &'static str;

    /// Check whether the implementation is available and usable on this system.
    fn is_available(&self) -> bool;

    /// Get the version of the multiplexer implementation if available.
    /// Returns None if version detection is not supported or fails.
    fn version(&self) -> Option<String>;
    /// Open a new top-level window/tab. Returns its WindowId.
    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError>;

    /// Split the given target pane (or initial window) and return the new PaneId.
    /// If window is None, splits the active/current window.
    fn split_pane(
        &self,
        window: Option<&WindowId>,
        target: Option<&PaneId>,
        dir: SplitDirection,
        percent: Option<u8>,
        opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError>;

    /// Run a command in an existing pane.
    fn run_command(&self, pane: &PaneId, cmd: &str, opts: &CommandOptions) -> Result<(), MuxError>;

    /// Send literal text to a pane (including newlines). Optional to implement; may return NotAvailable.
    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        let _ = (pane, text);
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Focus a window or pane.
    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError>;
    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError>;

    /// Discover windows (best effort). Implementations may filter by title substring.
    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError>;

    /// Discover panes within a window (best effort).
    fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError>;

    /// Get the current pane ID that this process is running in (best effort).
    /// Returns None if not in a multiplexer or if detection fails.
    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        let _ = self;
        Ok(None)
    }

    /// Get the current window ID that this process is running in (best effort).
    /// Returns None if not in a multiplexer or if detection fails.
    fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
        let _ = self;
        Ok(None)
    }

    /// Start a new multiplexer session or attach to an existing one.
    ///
    /// For session-based multiplexers (tmux, screen, zellij), this creates a
    /// named session if one doesn't already exist, optionally runs `command`
    /// inside it, and then **attaches** the current terminal to the session.
    /// The call blocks until the user detaches from the session.
    ///
    /// For terminal emulators (iTerm2, kitty, etc.), this opens a new
    /// window/tab with the given command and returns immediately.
    ///
    /// # Arguments
    /// * `session_name` – Name for the multiplexer session
    /// * `command` – Optional command to run when creating a **new** session.
    ///   Ignored when re-attaching to an existing session.
    /// * `opts` – Window/session options (working directory, title, etc.)
    ///
    /// # Returns
    /// `Ok(())` when the user detaches from the session or the session ends.
    ///
    /// The default implementation returns [`MuxError::NotAvailable`] for
    /// multiplexers that do not support session management.
    fn start_session(
        &self,
        session_name: &str,
        command: Option<&str>,
        opts: &WindowOptions,
    ) -> Result<(), MuxError> {
        let _ = (session_name, command, opts);
        Err(MuxError::NotAvailable(self.id()))
    }

    // ── Window lifecycle ────────────────────────────────────────────

    /// Rename a window/tab.
    fn rename_window(&self, window: &WindowId, name: &str) -> Result<(), MuxError> {
        let _ = (window, name);
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Kill (close) a window/tab.
    fn kill_window(&self, window: &WindowId) -> Result<(), MuxError> {
        let _ = window;
        Err(MuxError::NotAvailable(self.id()))
    }

    // ── Session lifecycle ───────────────────────────────────────────

    /// Kill (destroy) a named session.
    fn kill_session(&self, session_name: &str) -> Result<(), MuxError> {
        let _ = session_name;
        Err(MuxError::NotAvailable(self.id()))
    }

    /// List all sessions managed by this multiplexer.
    fn list_sessions(&self) -> Result<Vec<SessionInfo>, MuxError> {
        Err(MuxError::NotAvailable(self.id()))
    }

    // ── Pane metadata ───────────────────────────────────────────────

    /// Set the title of a pane (e.g. tmux `select-pane -T`).
    fn set_pane_title(&self, pane: &PaneId, title: &str) -> Result<(), MuxError> {
        let _ = (pane, title);
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Set a user-defined metadata key/value on a pane (e.g. tmux `set-option -p @key value`).
    fn set_pane_metadata(&self, pane: &PaneId, key: &str, value: &str) -> Result<(), MuxError> {
        let _ = (pane, key, value);
        Err(MuxError::NotAvailable(self.id()))
    }

    /// List all panes across all sessions with detailed metadata.
    ///
    /// The `metadata_keys` parameter specifies which user-option keys to include
    /// in the returned `PaneInfo::metadata` map (e.g. `["ah_task_id", "ah_session_id"]`).
    ///
    /// Returns a list of `(WindowInfo, Vec<PaneInfo>)` pairs grouped by window.
    fn list_panes_detailed(
        &self,
        metadata_keys: &[&str],
    ) -> Result<Vec<(WindowInfo, Vec<PaneInfo>)>, MuxError> {
        let _ = metadata_keys;
        Err(MuxError::NotAvailable(self.id()))
    }

    // ── Options ─────────────────────────────────────────────────────

    /// Set an option on a specific pane (e.g. tmux `set-option -p -t <pane>`).
    fn set_pane_option(&self, pane: &PaneId, option: &str, value: &str) -> Result<(), MuxError> {
        let _ = (pane, option, value);
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Set a window-level option (e.g. tmux `set-window-option -t <window>`).
    fn set_window_option(
        &self,
        window: &WindowId,
        option: &str,
        value: &str,
    ) -> Result<(), MuxError> {
        let _ = (window, option, value);
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Set a session-level option (e.g. tmux `set-option -t <session>`).
    fn set_session_option(&self, session: &str, option: &str, value: &str) -> Result<(), MuxError> {
        let _ = (session, option, value);
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Set a global option (e.g. tmux `set-option -g`).
    fn set_global_option(&self, option: &str, value: &str) -> Result<(), MuxError> {
        let _ = (option, value);
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Get the value of a server/session option (e.g. tmux `show-options -v`).
    fn get_option(&self, option: &str) -> Result<String, MuxError> {
        let _ = option;
        Err(MuxError::NotAvailable(self.id()))
    }

    // ── Navigation / zoom ───────────────────────────────────────────

    /// Switch the attached client's view to a different target (session, window, or pane).
    fn switch_client(&self, target: &str) -> Result<(), MuxError> {
        let _ = target;
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Query a format string from the multiplexer (e.g. tmux `display-message -p`).
    fn display_message(&self, format: &str) -> Result<String, MuxError> {
        let _ = format;
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Check whether a pane is currently zoomed (maximized within its window).
    fn is_pane_zoomed(&self, pane: &PaneId) -> Result<bool, MuxError> {
        let _ = pane;
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Toggle zoom on a pane (maximize/restore within its window).
    fn toggle_pane_zoom(&self, pane: &PaneId) -> Result<(), MuxError> {
        let _ = pane;
        Err(MuxError::NotAvailable(self.id()))
    }

    // ── Command wrapping ────────────────────────────────────────────

    /// Wrap a command string with multiplexer-specific environment adjustments.
    ///
    /// The default implementation returns the command unchanged. tmux overrides
    /// this to prepend `env TERM=screen-256color-bce` for BCE support when the
    /// terminfo entry is available.
    fn wrap_command(&self, command: &str) -> String {
        command.to_string()
    }

    // ── Session lifecycle (dashboard integration) ──────────────────

    /// Pre-session setup performed before [`start_session`].
    ///
    /// Implementations can use this to:
    /// - Generate configuration files (Zellij KDL config)
    /// - Set server-global options (tmux truecolor `terminal-features`)
    /// - Prepare any resources needed before the session starts
    ///
    /// Returns a [`SessionSetupResult`] containing temporary file guards
    /// (kept alive until the session ends) and extra environment variables
    /// to inject into the session.
    fn prepare_session(
        &self,
        _session_name: &str,
        _opts: &SessionSetupOptions,
    ) -> Result<SessionSetupResult, MuxError> {
        Ok(SessionSetupResult::default())
    }

    /// Post-`start_session` attach/switch logic.
    ///
    /// Called after [`start_session`] returns. Implementations that need to
    /// attach a TTY to the session (e.g. tmux `attach-session` / `switch-client`)
    /// perform that here. Multiplexers whose `start_session` already blocks
    /// until detach (e.g. Zellij) return [`AttachOutcome::NotApplicable`].
    ///
    /// # Arguments
    /// * `session_name` – the session to attach to
    /// * `dashboard_target` – multiplexer-specific target string (e.g. `session:window`)
    fn attach_or_switch_session(
        &self,
        _session_name: &str,
        _dashboard_target: &str,
    ) -> Result<AttachOutcome, MuxError> {
        Ok(AttachOutcome::NotApplicable)
    }

    /// Install runtime key/mouse bindings inside a running session.
    ///
    /// Called by the dashboard process after it starts rendering. This is
    /// where multiplexer-specific runtime configuration happens:
    /// - tmux: F1 dashboard shortcut, ESC dead-pane fallback, mouse mode, truecolor
    /// - Zellij: rename tab to `ah-dashboard`
    ///
    /// # Arguments
    /// * `session_name` – current session name
    /// * `dashboard_target` – multiplexer-specific target for the dashboard window/tab
    fn install_runtime_bindings(
        &self,
        _session_name: &str,
        _dashboard_target: &str,
    ) -> Result<(), MuxError> {
        Ok(())
    }
}

/// Options for [`Multiplexer::prepare_session`].
#[derive(Clone, Debug, Default)]
pub struct SessionSetupOptions<'a> {
    /// Command that switches the client back to the dashboard.
    /// Used by tmux to bind F1, by Zellij to configure `GoToTab`.
    pub dashboard_command: Option<&'a str>,
    /// Working directory for the session.
    pub cwd: Option<&'a std::path::Path>,
    /// Extra environment variables to inject into the session.
    pub env: Option<&'a [(&'a str, &'a str)]>,
}

/// Result of [`Multiplexer::prepare_session`].
///
/// Carries resources that must remain alive for the session duration and
/// extra environment variables to merge into the session's env.
#[derive(Default)]
pub struct SessionSetupResult {
    /// Temporary files (e.g. Zellij KDL config) whose lifetime must span the
    /// session. Drop them after [`start_session`] / [`attach_or_switch_session`]
    /// complete.
    pub temp_guards: Vec<Box<dyn std::any::Any + Send>>,
    /// Extra environment variables to inject into the session (e.g.
    /// `AH_ZELLIJ_CONFIG`). Merged with the caller's env before
    /// `start_session`.
    pub extra_env: Vec<(String, String)>,
}

impl std::fmt::Debug for SessionSetupResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionSetupResult")
            .field("temp_guards_count", &self.temp_guards.len())
            .field("extra_env", &self.extra_env)
            .finish()
    }
}

/// Outcome of [`Multiplexer::attach_or_switch_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachOutcome {
    /// Successfully attached; the user detached and control returned.
    Attached,
    /// Attach was skipped (e.g. no usable TTY). Contains a user-facing message.
    Skipped(String),
    /// Not applicable for this multiplexer (e.g. Zellij handles attach inside
    /// `start_session`).
    NotApplicable,
}

/// Test lifecycle trait for multiplexer implementations
///
/// This trait provides methods for starting and stopping test sessions.
/// Each multiplexer implementation should provide these methods to enable
/// reliable automated testing in integration tests.
///
/// The session management methods handle the multiplexer-specific details
/// of creating isolated test sessions and cleaning them up after tests complete.
pub trait TestMultiplexer {
    /// Start a test session for this multiplexer
    ///
    /// Creates a new isolated session suitable for testing. The session should be
    /// detached and ready for operations. Returns a session identifier and
    /// environment variables that should be set to connect to this session.
    ///
    /// # Arguments
    /// * `name` - Unique name for the test session
    ///
    /// # Returns
    /// A tuple of (session_id, env_vars) on success, where:
    /// - `session_id`: Unique identifier for the session (used for cleanup)
    /// - `env_vars`: Vector of (key, value) pairs to set in the environment
    ///
    /// Returns None if the multiplexer is not available or the session could not be started.
    ///
    /// # Environment Variables
    ///
    /// The returned environment variables allow the `Multiplexer` implementation to
    /// automatically detect and connect to the test session. Common examples:
    /// - `TMUX`: For tmux sessions (though tmux uses explicit session targeting)
    /// - `STY`: For GNU Screen sessions
    /// - `KITTY_LISTEN_ON`: For Kitty socket path
    /// - `WEZTERM_PANE`: For WezTerm workspace
    fn start_session(name: &str) -> Option<(String, Vec<(String, String)>)>;

    /// Stop a test session for this multiplexer
    ///
    /// Terminates the test session and cleans up all associated resources.
    /// This method should be called at the end of each test to ensure proper cleanup.
    ///
    /// # Arguments
    /// * `session_id` - Session identifier returned by `start_session()`
    fn stop_session(session_id: &str);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that `SplitDirection` enum variants produce the expected Debug output.
    #[test]
    fn test_split_direction_debug() {
        assert_eq!(format!("{:?}", SplitDirection::Horizontal), "Horizontal");
        assert_eq!(format!("{:?}", SplitDirection::Vertical), "Vertical");
    }

    /// Verifies that `MuxError` variants produce the expected Display output for error messages.
    #[test]
    fn test_mux_error_display() {
        let err = MuxError::NotAvailable("tmux");
        assert_eq!(err.to_string(), "multiplexer not available: tmux");

        let err = MuxError::NotFound;
        assert_eq!(err.to_string(), "not found");

        let err = MuxError::CommandFailed("command failed".to_string());
        assert_eq!(err.to_string(), "command failed: command failed");
    }

    // -- start_session default implementation tests --------------------------

    /// Minimal mock multiplexer that does NOT override `start_session`.
    /// Used to verify that the default trait implementation returns
    /// `MuxError::NotAvailable` with the correct multiplexer id.
    struct StubMultiplexer;

    impl Multiplexer for StubMultiplexer {
        fn id(&self) -> &'static str {
            "stub"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            None
        }
        fn open_window(&self, _opts: &WindowOptions) -> Result<WindowId, MuxError> {
            Ok("stub-window-0".into())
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
            Ok("stub-pane-0".into())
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
        fn list_windows(&self, _title: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            Ok(vec![])
        }
        fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            Ok(vec![])
        }
    }

    /// Verifies that a multiplexer that does not override `start_session`
    /// returns `MuxError::NotAvailable` containing its id.
    #[test]
    fn test_default_start_session_returns_not_available() {
        let mux = StubMultiplexer;
        let result = mux.start_session("test-session", None, &WindowOptions::default());

        assert!(result.is_err(), "default start_session must return Err");
        match result.unwrap_err() {
            MuxError::NotAvailable(id) => {
                assert_eq!(id, "stub", "error must carry the multiplexer id");
            }
            other => panic!("expected NotAvailable, got: {other}"),
        }
    }

    /// Verifies that the default `start_session` does not panic when all
    /// optional parameters (command, cwd, title) are provided.
    #[test]
    fn test_default_start_session_with_all_options() {
        let mux = StubMultiplexer;
        let opts = WindowOptions {
            title: Some("my-title"),
            cwd: Some(std::path::Path::new("/tmp")),
            profile: None,
            init_command: None,
            focus: true,
            env: None,
        };
        let result = mux.start_session("session-name", Some("echo hello"), &opts);

        assert!(
            matches!(result, Err(MuxError::NotAvailable("stub"))),
            "default start_session must return NotAvailable regardless of arguments"
        );
    }
}
