// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Emacs multiplexer implementation
//!
//! Emacs integration using vterm for terminal emulation and Elisp for automation.

use ah_process_output::ReliableOutput;
use std::process::Command;

use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, WindowId, WindowOptions,
};
use tracing::{debug, info, instrument, warn};

/// `value` as an Emacs Lisp string, by the rules of `prin1-to-string`.
fn elisp_string(value: &str) -> String {
    let escaped = value.replace('\\', r"\\").replace('"', r#"\""#);
    format!("\"{escaped}\"")
}

/// Emacs multiplexer implementation
#[derive(Debug)]
pub struct EmacsMultiplexer;

impl EmacsMultiplexer {
    /// Create a new Emacs multiplexer instance
    #[instrument]
    pub fn new() -> Result<Self, MuxError> {
        info!("Initializing Emacs multiplexer");
        Ok(Self)
    }

    /// Check if emacs is available and has vterm
    #[instrument]
    pub fn is_available() -> bool {
        debug!("Checking if Emacs is available");

        // Check if emacs is available
        let mut probe = Command::new("emacs");
        probe.arg("--version");
        let emacs_available = crate::utils::probe_succeeds(probe);

        if !emacs_available {
            debug!("Emacs is not available");
            return false;
        }

        debug!("Emacs is available");

        // For a more thorough check, we could verify vterm is installed
        // but for now, we'll assume it's available if emacs is
        true
    }

    /// Get multiplexer identifier
    pub fn id() -> &'static str {
        "emacs"
    }

    /// Run an emacsclient command with the given arguments
    fn run_emacsclient_command(&self, args: &[&str]) -> Result<String, MuxError> {
        let output = Command::new("emacsclient")
            .args(args)
            .reliable_output()
            .map_err(|e| MuxError::Other(format!("Failed to execute emacsclient: {}", e)))?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            let error_msg = format!(
                "emacsclient command failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Err(MuxError::CommandFailed(error_msg))
        }
    }

    /// Execute Elisp code via emacsclient
    fn execute_elisp(&self, elisp: &str) -> Result<String, MuxError> {
        self.run_emacsclient_command(&["-e", elisp])
    }
}

impl Multiplexer for EmacsMultiplexer {
    fn id(&self) -> &'static str {
        Self::id()
    }

    fn is_available(&self) -> bool {
        Self::is_available()
    }

    fn version(&self) -> Option<String> {
        // Run emacs --version to get version
        // First line is like "GNU Emacs 29.1"
        let mut probe = std::process::Command::new("emacs");
        probe.arg("--version");
        crate::utils::probe_output(probe).and_then(|output| {
            if output.status.success() {
                let version_str = String::from_utf8_lossy(&output.stdout);
                // Extract version from first line like "GNU Emacs 29.1"
                version_str.lines().next().and_then(|line| {
                    line.split_whitespace()
                        .find(|s| s.chars().next().is_some_and(|c| c.is_numeric()))
                        .map(|s| s.to_string())
                })
            } else {
                None
            }
        })
    }

    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        let default_title = format!("ah-task-{}", std::process::id());
        let title = opts.title.unwrap_or(&default_title);
        let window_id = format!("emacs:{}", title);

        // Create a new frame (window) and set it up
        let elisp = format!(
            r#"
(progn
  (select-frame (make-frame '((name . {title}))))
  (rename-buffer {title})
  (delete-other-windows))
"#,
            title = elisp_string(title)
        );

        self.execute_elisp(&elisp)?;

        Ok(window_id)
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
        let func = match dir {
            SplitDirection::Vertical => "split-window-right",
            SplitDirection::Horizontal => "split-window-below",
            SplitDirection::Auto => "session-add-below", // Fall back to horizontal split for now
        };

        let elisp = format!("({})", func);
        self.execute_elisp(&elisp)?;
        Ok("emacs:pane:1".to_string())
    }

    fn run_command(
        &self,
        _pane: &PaneId,
        cmd: &str,
        _opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        // Switch to the target window and run vterm with command
        let elisp = format!(
            r#"
(progn
  (other-window 1)
  (vterm)
  (vterm-send-string {})
  (vterm-send-return))
"#,
            elisp_string(cmd)
        );

        self.execute_elisp(&elisp)?;
        Ok(())
    }

    fn send_text(&self, _pane: &PaneId, text: &str) -> Result<(), MuxError> {
        // Send text to the current vterm buffer
        let elisp = format!(
            r#"
(progn
  (vterm-send-string {})
  (vterm-send-return))
"#,
            elisp_string(text)
        );

        self.execute_elisp(&elisp)?;
        Ok(())
    }

    fn focus_window(&self, window_id: &WindowId) -> Result<(), MuxError> {
        // Focus the frame by name
        let frame_name = window_id.strip_prefix("emacs:").unwrap_or(window_id);
        // The value is nil: the server cannot print a frame whose name has a
        // quote.
        let elisp = format!(
            r#"
(let ((frame (car (seq-filter (lambda (f) (string= {} (frame-parameter f 'name))) (frame-list)))))
  (when frame
    (select-frame frame))
  nil)
"#,
            elisp_string(frame_name)
        );

        self.execute_elisp(&elisp)?;
        Ok(())
    }

    fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
        // Emacs pane focusing requires knowing which window to focus
        Err(MuxError::NotAvailable(
            "Emacs pane focusing requires window-specific implementation",
        ))
    }

    fn list_windows(&self, title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        let filter_elisp = if let Some(substr) = title_substr {
            format!(
                r#"(lambda (f) (string-match-p (regexp-quote {}) (frame-parameter f 'name)))"#,
                elisp_string(substr)
            )
        } else {
            "(lambda (f) t)".to_string()
        };

        let elisp = format!(
            r#"
(mapcar (lambda (f) (format "emacs:%s" (frame-parameter f 'name)))
        (seq-filter {} (frame-list)))
"#,
            filter_elisp
        );

        self.execute_elisp(&elisp)?;
        // Parse the result - this would be a Lisp list that we need to parse
        // For simplicity, we'll return an empty list for now
        Ok(vec![])
    }

    fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        // Listing panes would require enumerating Emacs windows in the current frame
        // This is complex and not implemented in the basic version
        Err(MuxError::NotAvailable(
            "Emacs pane listing requires advanced Elisp integration",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;

    /// Verifies that version() returns a valid version string when Emacs is available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_version_returns_value() {
        // Test that version() returns Some value when emacs is available
        // This is a simple sanity check that the function works
        let mux = EmacsMultiplexer::new().unwrap();
        let version = mux.version();

        // If emacs is installed and working, we should get a version
        let emacs_works = std::process::Command::new("emacs")
            .arg("--version")
            .reliable_output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if emacs_works {
            assert!(
                version.is_some(),
                "version() should return Some when emacs is available"
            );
            let v = version.unwrap();
            assert!(!v.is_empty(), "version string should not be empty");
            // Version should contain at least one digit
            assert!(
                v.chars().any(|c| c.is_numeric()),
                "version should contain numbers"
            );
        }
    }
}
