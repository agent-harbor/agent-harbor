// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ghostty multiplexer implementation
//!
//! Ghostty is a fast, native macOS terminal emulator with evolving CLI support.
//! This implementation is based on the draft specification and may need updates
//! as Ghostty's automation capabilities mature.

use ah_process_output::ReliableOutput;
use std::process::Command;

use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, WindowId, WindowOptions,
};
use tracing::{debug, info, instrument, warn};

/// Ghostty multiplexer implementation
#[derive(Debug)]
pub struct GhosttyMultiplexer;

impl GhosttyMultiplexer {
    /// Create a new Ghostty multiplexer instance
    #[instrument]
    pub fn new() -> Result<Self, MuxError> {
        info!("Initializing Ghostty multiplexer");
        Ok(Self)
    }

    /// Check if ghostty is available
    #[instrument]
    pub fn is_available() -> bool {
        debug!("Checking if Ghostty is available");
        let mut probe = Command::new("ghostty");
        probe.arg("--version");
        let available = crate::utils::probe_succeeds(probe);

        if available {
            debug!("Ghostty is available");
        } else {
            debug!("Ghostty is not available");
        }
        available
    }

    /// Get multiplexer identifier
    pub fn id() -> &'static str {
        "ghostty"
    }

    /// Run a ghostty command with the given arguments
    fn run_ghostty_command(&self, args: &[&str]) -> Result<String, MuxError> {
        let output = Command::new("ghostty")
            .args(args)
            .reliable_output()
            .map_err(|e| MuxError::Other(format!("Failed to execute ghostty: {}", e)))?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            let error_msg = format!(
                "ghostty command failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Err(MuxError::CommandFailed(error_msg))
        }
    }
}

impl Multiplexer for GhosttyMultiplexer {
    fn id(&self) -> &'static str {
        Self::id()
    }

    fn is_available(&self) -> bool {
        Self::is_available()
    }

    fn version(&self) -> Option<String> {
        // Run ghostty --version to get version
        // Output format may vary, e.g., "ghostty 1.0.0", "Ghostty 1.0.0", or just "1.0.0"
        // We extract only the numerical version part
        let mut probe = std::process::Command::new("ghostty");
        probe.arg("--version");
        crate::utils::probe_output(probe).and_then(|output| {
            if output.status.success() {
                let version_str = String::from_utf8_lossy(&output.stdout);
                let trimmed = version_str.trim();

                // If output contains whitespace, extract the numeric part
                // (similar to tilix parsing logic)
                if trimmed.contains(char::is_whitespace) {
                    trimmed
                        .split_whitespace()
                        .find(|s| s.chars().next().is_some_and(|c| c.is_numeric()))
                        .map(|s| s.to_string())
                } else {
                    // If no whitespace, the whole output is likely the version
                    Some(trimmed.to_string())
                }
            } else {
                None
            }
        })
    }

    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        let mut args = vec!["--new-window".to_string()];

        // Add title if specified
        if let Some(title) = opts.title {
            args.extend_from_slice(&["--title".to_string(), title.to_string()]);
        }

        // Add working directory if specified
        if let Some(cwd) = opts.cwd {
            args.extend_from_slice(&[
                "--working-directory".to_string(),
                cwd.to_string_lossy().to_string(),
            ]);
        }

        // Add command if specified in profile
        if let Some(profile) = opts.profile {
            args.extend_from_slice(&["--command".to_string(), profile.to_string()]);
        }

        // Convert to &str for the command
        let args_str: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        // Generate window ID
        let window_id = if let Some(title) = opts.title {
            format!("ghostty:{}", title)
        } else {
            format!("ghostty:{}", std::process::id())
        };

        self.run_ghostty_command(&args_str)?;

        Ok(window_id)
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
        // Ghostty's CLI is evolving - split functionality may be added in future versions
        // For now, this is not available
        Err(MuxError::NotAvailable(
            "Ghostty split-pane functionality is not yet available in CLI",
        ))
    }

    fn run_command(
        &self,
        _pane: &PaneId,
        _cmd: &str,
        _opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        // Ghostty's CLI is still evolving
        // Commands are typically passed during window creation
        Err(MuxError::NotAvailable(
            "Ghostty programmatic command execution is not yet available",
        ))
    }

    fn send_text(&self, _pane: &PaneId, _text: &str) -> Result<(), MuxError> {
        // Ghostty may support this via AppleScript/JXA in the future
        Err(MuxError::NotAvailable(
            "Ghostty does not support sending text to panes yet",
        ))
    }

    fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
        // Could potentially use AppleScript/JXA for window focusing
        Err(MuxError::NotAvailable(
            "Ghostty programmatic window focusing is not available",
        ))
    }

    fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
        // Split functionality not available yet
        Err(MuxError::NotAvailable(
            "Ghostty pane focusing is not available without splits",
        ))
    }

    fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        // CLI doesn't support listing yet
        Err(MuxError::NotAvailable(
            "Ghostty does not support listing windows",
        ))
    }

    fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        // No pane support yet
        Err(MuxError::NotAvailable(
            "Ghostty does not support listing panes",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;

    /// Verifies that version() returns a valid version string when Ghostty is available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_version_returns_value() {
        // Test that version() returns Some value when ghostty is available
        // This is a simple sanity check that the function works
        let mux = GhosttyMultiplexer::new().unwrap();
        let version = mux.version();

        // If ghostty is installed, we should get a version
        if std::process::Command::new("ghostty").arg("--version").reliable_output().is_ok() {
            assert!(
                version.is_some(),
                "version() should return Some when ghostty is available"
            );
            let v = version.unwrap();
            assert!(!v.is_empty(), "version string should not be empty");
        }
    }
}
