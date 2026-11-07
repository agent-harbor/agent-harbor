// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Low-level, AH-agnostic multiplexer trait and shared types
//!
//! This crate defines the common interface that all terminal multiplexer
//! implementations must provide, without any agent-harbor specific logic.

/// Opaque identifiers; implementations may encode native IDs/titles internally.
pub type WindowId = String;
pub type PaneId = String;

/// A pane found through [`Multiplexer::find_tagged_panes`], together with the
/// window that contains it (so a caller can focus both).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaggedPane {
    pub window: WindowId,
    pub pane: PaneId,
}

/// Validate a pane-marker key ([`Multiplexer::tag_pane`]): `[A-Za-z0-9_]+`.
///
/// Backends interpolate the key into format strings (tmux `#{@key}`) or into
/// visible names (zellij pane names, GNU screen window titles), so it is
/// validated rather than escaped.
pub fn validate_pane_marker_key(key: &str) -> Result<(), MuxError> {
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(MuxError::ConfigurationError(format!(
            "invalid pane marker key {key:?}: expected [A-Za-z0-9_]+"
        )));
    }
    Ok(())
}

/// The visible name a backend without hidden per-pane storage gives a pane
/// to mark it (`<key>=<value>`): zellij keeps it as the pane's name, GNU
/// screen as the window's title. Both survive the program in the pane setting
/// its terminal title. The value must not contain whitespace or control
/// characters, so the name stays one token in every listing.
pub fn pane_marker_name(key: &str, value: &str) -> Result<String, MuxError> {
    validate_pane_marker_key(key)?;
    if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(MuxError::ConfigurationError(format!(
            "pane marker value {value:?} cannot be kept in a pane name: it must be non-empty \
             and contain no whitespace or control characters"
        )));
    }
    Ok(format!("{key}={value}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitDirection {
    Horizontal,
    Vertical,
    Auto, // Might not be supproted by all muxes
}

pub use ah_domain_types::SplitMode;

#[derive(Clone, Default)]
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

/// `Debug` is written by hand, not derived, because these options are recorded
/// in tracing spans and error messages.
///
/// `init_command` is a full launcher script — for `ah review` it is ~6 KB of
/// shell per reviewer, and the derived `Debug` reproduced it on every
/// `open_window` call and again on each retry. A single nine-reviewer run
/// emitted 166 KB of logs that were almost entirely copies of it, which buries
/// the one line an operator (or a supervising agent) actually needs.
///
/// `env` values are elided for a stronger reason: this struct carries
/// environment injected into an agent window, so printing values risks writing
/// credentials into logs. Names are kept because they are useful and are not
/// secrets; values never are.
impl std::fmt::Debug for WindowOptions<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        struct Elided(usize);
        impl std::fmt::Debug for Elided {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "<{} bytes elided>", self.0)
            }
        }
        struct Names<'n>(&'n [(&'n str, &'n str)]);
        impl std::fmt::Debug for Names<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "<{} vars: ", self.0.len())?;
                for (index, (key, _)) in self.0.iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{key}")?;
                }
                write!(f, " (values elided)>")
            }
        }

        f.debug_struct("WindowOptions")
            .field("title", &self.title)
            .field("cwd", &self.cwd)
            .field("profile", &self.profile)
            .field(
                "init_command",
                &self.init_command.map(|command| Elided(command.len())),
            )
            .field("focus", &self.focus)
            .field("env", &self.env.map(Names))
            .finish()
    }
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

    /// Replace the process running in `pane` with `cmd`, in place: the pane
    /// keeps its id, position and size, and the process it ran is ended
    /// first. This is how a crashed viewer reopens in its own pane
    /// (`specs/Live-Upgrades.md` § Restart in place, OD-3); an upgrade does
    /// not use it, because `execve` keeps the process and is smoother.
    ///
    /// Optional: a backend whose control interface cannot replace a pane's
    /// process in place returns `NotAvailable`, and its caller reopens the
    /// viewer in a new window instead. `run_command` is not a substitute: it
    /// types into the pane's shell.
    fn respawn_pane(
        &self,
        pane: &PaneId,
        cmd: &str,
        opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        let _ = (pane, cmd, opts);
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Focus a window or pane.
    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError>;
    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError>;

    /// Discover windows (best effort). Implementations may filter by title substring.
    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError>;

    /// Discover panes within a window (best effort).
    fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError>;

    /// Re-balance all panes in a window so each gets a usable share of the
    /// available screen space. The default no-op is fine for terminal
    /// emulators that already lay panes out automatically; backends like
    /// tmux that allow callers to drive 50/50 recursive splits should
    /// override this to apply an even/tiled layout once the caller has
    /// finished creating panes.
    fn balance_panes(&self, window: &WindowId) -> Result<(), MuxError> {
        let _ = window;
        Ok(())
    }

    /// Attach a stable `key = value` marker to `pane`, so the pane can be found
    /// again later by [`Multiplexer::find_tagged_panes`] however its title or
    /// its position in the layout changed in the meantime.
    ///
    /// This is how a caller makes an operation idempotent ("open a window for
    /// X unless one already shows X"): titles are user-editable and window or
    /// pane indexes get renumbered; a marker is neither. `key` is a short
    /// identifier (`[A-Za-z0-9_]+`, [`validate_pane_marker_key`]); `value` is
    /// arbitrary text on backends with hidden per-pane storage (tmux pane
    /// user options) and one token ([`pane_marker_name`]) on those that keep
    /// the marker as a visible name (zellij pane names, GNU screen window
    /// titles; see [`Multiplexer::pane_markers_replace_window_titles`]).
    ///
    /// Backends without any per-pane storage keep this default, which returns
    /// [`MuxError::NotAvailable`]; callers then fall back to matching window
    /// titles through [`Multiplexer::list_windows`].
    fn tag_pane(&self, pane: &PaneId, key: &str, value: &str) -> Result<(), MuxError> {
        let _ = (pane, key, value);
        Err(MuxError::NotAvailable(self.id()))
    }

    /// Whether [`Multiplexer::tag_pane`] stores the marker in the title the
    /// user sees for the *window* (GNU screen, whose windows are its panes and
    /// keep no other per-window text). A caller that already identifies a
    /// window by a title it chose then leaves that window untagged, so the
    /// title is kept, and finds it again by title.
    fn pane_markers_replace_window_titles(&self) -> bool {
        false
    }

    /// The live panes whose `key` marker (set by [`Multiplexer::tag_pane`])
    /// equals `value`, across every window this backend can see. Panes whose
    /// process has exited are not reported.
    ///
    /// The default returns [`MuxError::NotAvailable`] (see
    /// [`Multiplexer::tag_pane`]).
    fn find_tagged_panes(&self, key: &str, value: &str) -> Result<Vec<TaggedPane>, MuxError> {
        let _ = (key, value);
        Err(MuxError::NotAvailable(self.id()))
    }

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
}

/// Forwarding implementation so `Box<dyn Multiplexer + Send + Sync>` itself
/// satisfies `Multiplexer`. This lets callers (e.g. the TUI's `SessionLauncher`)
/// hold a single concrete type whose generic parameter is the boxed trait
/// object selected at runtime by `ah_tui_multiplexer::build_multiplexer`.
impl<M: Multiplexer + ?Sized> Multiplexer for Box<M> {
    fn id(&self) -> &'static str {
        (**self).id()
    }
    fn is_available(&self) -> bool {
        (**self).is_available()
    }
    fn version(&self) -> Option<String> {
        (**self).version()
    }
    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        (**self).open_window(opts)
    }
    fn split_pane(
        &self,
        window: Option<&WindowId>,
        target: Option<&PaneId>,
        dir: SplitDirection,
        percent: Option<u8>,
        opts: &CommandOptions,
        initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        (**self).split_pane(window, target, dir, percent, opts, initial_cmd)
    }
    fn run_command(&self, pane: &PaneId, cmd: &str, opts: &CommandOptions) -> Result<(), MuxError> {
        (**self).run_command(pane, cmd, opts)
    }
    fn send_text(&self, pane: &PaneId, text: &str) -> Result<(), MuxError> {
        (**self).send_text(pane, text)
    }
    fn respawn_pane(
        &self,
        pane: &PaneId,
        cmd: &str,
        opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        (**self).respawn_pane(pane, cmd, opts)
    }
    fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
        (**self).focus_window(window)
    }
    fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
        (**self).focus_pane(pane)
    }
    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        (**self).list_windows(title_substr)
    }
    fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        (**self).list_panes(window)
    }
    fn balance_panes(&self, window: &WindowId) -> Result<(), MuxError> {
        (**self).balance_panes(window)
    }
    fn tag_pane(&self, pane: &PaneId, key: &str, value: &str) -> Result<(), MuxError> {
        (**self).tag_pane(pane, key, value)
    }
    fn find_tagged_panes(&self, key: &str, value: &str) -> Result<Vec<TaggedPane>, MuxError> {
        (**self).find_tagged_panes(key, value)
    }
    fn pane_markers_replace_window_titles(&self) -> bool {
        (**self).pane_markers_replace_window_titles()
    }
    fn current_pane(&self) -> Result<Option<PaneId>, MuxError> {
        (**self).current_pane()
    }
    fn current_window(&self) -> Result<Option<WindowId>, MuxError> {
        (**self).current_window()
    }
    fn start_session(
        &self,
        session_name: &str,
        command: Option<&str>,
        opts: &WindowOptions,
    ) -> Result<(), MuxError> {
        (**self).start_session(session_name, command, opts)
    }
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

    /// A backend without per-pane storage reports the marker operations as
    /// unavailable, naming itself, so a caller knows to fall back to window
    /// titles instead of concluding that nothing is tagged.
    #[test]
    fn test_default_pane_markers_are_not_available() {
        let mux = StubMultiplexer;
        assert!(matches!(
            mux.tag_pane(&"pane".to_string(), "key", "value"),
            Err(MuxError::NotAvailable("stub"))
        ));
        assert!(matches!(
            mux.find_tagged_panes("key", "value"),
            Err(MuxError::NotAvailable("stub"))
        ));
        // The boxed impl must forward to the backend, not answer with the
        // trait default under the box's own identity.
        let boxed: Box<dyn Multiplexer> = Box::new(StubMultiplexer);
        assert!(matches!(
            boxed.find_tagged_panes("key", "value"),
            Err(MuxError::NotAvailable("stub"))
        ));
    }

    /// Marker keys are one identifier; visible marker names are one token.
    #[test]
    fn test_pane_marker_keys_and_names_are_validated() {
        assert!(validate_pane_marker_key("ah_attach_session").is_ok());
        for bad in ["", "a}b", "a#{pane_id}", "with space", "@already", "a=b"] {
            assert!(validate_pane_marker_key(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            pane_marker_name("ah_attach_session", "0f1e-42").expect("valid"),
            "ah_attach_session=0f1e-42"
        );
        for bad in ["", "a b", "a\tb", "a\u{7}b"] {
            assert!(pane_marker_name("k", bad).is_err(), "{bad:?}");
        }
        assert!(pane_marker_name("bad key", "v").is_err());
        assert!(!StubMultiplexer.pane_markers_replace_window_titles());
        let boxed: Box<dyn Multiplexer> = Box::new(StubMultiplexer);
        assert!(!boxed.pane_markers_replace_window_titles());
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

#[cfg(test)]
mod window_options_debug_tests {
    use super::WindowOptions;

    /// The launcher script must never be reproduced in a debug rendering.
    ///
    /// These options are recorded in tracing spans, so the derived `Debug` put a
    /// full ~6 KB init script into the log on every `open_window` and again on
    /// each retry: one nine-reviewer `ah review` run produced 166 KB of output
    /// that was almost entirely copies of that script.
    #[test]
    fn debug_elides_the_init_command_body() {
        let script = "unset ANTHROPIC_API_KEY\nexec claude --dangerous-secret-flag\n";
        let opts = WindowOptions {
            title: Some("ah-review-run"),
            init_command: Some(script),
            focus: true,
            ..Default::default()
        };

        let rendered = format!("{opts:?}");
        assert!(
            !rendered.contains("dangerous-secret-flag"),
            "the init command body leaked into Debug: {rendered}"
        );
        assert!(
            rendered.contains(&format!("{} bytes elided", script.len())),
            "Debug should report the elided size: {rendered}"
        );
        // The genuinely useful fields survive.
        assert!(
            rendered.contains("ah-review-run"),
            "title must be kept: {rendered}"
        );
        assert!(
            rendered.contains("focus: true"),
            "focus must be kept: {rendered}"
        );
    }

    /// Environment *values* must never be rendered: this struct carries the
    /// environment injected into an agent window, so a value can be a credential.
    /// Names are kept because they are diagnostic and are not secrets.
    #[test]
    fn debug_keeps_env_names_and_elides_values() {
        let env = [
            ("AH_SOCKET_DIR", "/tmp/ahr-1234"),
            ("ANTHROPIC_AUTH_TOKEN", "sk-ant-oat01-super-secret"),
        ];
        let opts = WindowOptions {
            env: Some(&env),
            ..Default::default()
        };

        let rendered = format!("{opts:?}");
        assert!(
            !rendered.contains("sk-ant-oat01-super-secret"),
            "an env value leaked into Debug: {rendered}"
        );
        assert!(
            !rendered.contains("/tmp/ahr-1234"),
            "every env value must be elided, not just secret-looking ones: {rendered}"
        );
        assert!(
            rendered.contains("ANTHROPIC_AUTH_TOKEN") && rendered.contains("AH_SOCKET_DIR"),
            "env names are diagnostic and should be kept: {rendered}"
        );
        assert!(
            rendered.contains("2 vars"),
            "the count should be reported: {rendered}"
        );
    }

    /// `None` fields stay readable rather than turning into noise.
    #[test]
    fn debug_renders_absent_fields_as_none() {
        let rendered = format!("{:?}", WindowOptions::default());
        assert!(rendered.contains("init_command: None"), "{rendered}");
        assert!(rendered.contains("env: None"), "{rendered}");
    }
}
