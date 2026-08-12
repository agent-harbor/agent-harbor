// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Validation and normalization for terminal and PTY dimensions.
//!
//! POSIX permits a terminal window size of zero, and terminal-size queries can
//! therefore succeed with unusable dimensions. PTY allocation and vt100 state
//! construction require both dimensions to be non-zero, so recorder entry
//! points must validate dimensions before performing any side effects.

use std::fmt;

/// Error returned when terminal dimensions cannot safely back a PTY or vt100
/// terminal state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidTerminalDimensions {
    /// Requested terminal width.
    pub cols: u16,
    /// Requested terminal height.
    pub rows: u16,
}

impl fmt::Display for InvalidTerminalDimensions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let invalid_axes = match (self.cols == 0, self.rows == 0) {
            (true, true) => "columns and rows must both be greater than zero",
            (true, false) => "columns must be greater than zero",
            (false, true) => "rows must be greater than zero",
            // The fields are public for straightforward diagnostics and
            // serialization by downstream callers. Keep formatting total even
            // if a caller constructs this error directly with valid values.
            (false, false) => "dimensions are valid",
        };
        write!(
            formatter,
            "invalid terminal dimensions {}x{}: {invalid_axes}",
            self.cols, self.rows
        )
    }
}

impl std::error::Error for InvalidTerminalDimensions {}

/// Validate dimensions before allocating or resizing a PTY or constructing
/// terminal-emulation state.
pub fn validate_terminal_dimensions(
    cols: u16,
    rows: u16,
) -> Result<(u16, u16), InvalidTerminalDimensions> {
    if cols == 0 || rows == 0 {
        Err(InvalidTerminalDimensions { cols, rows })
    } else {
        Ok((cols, rows))
    }
}

/// Convert a terminal-size query into usable dimensions.
///
/// Query errors and successful zero-sized results are both treated as
/// unavailable. Callers retain ownership of policy by supplying their own
/// fallback after this helper returns `None`.
pub fn usable_terminal_dimensions<E>(detected: Result<(u16, u16), E>) -> Option<(u16, u16)> {
    detected.ok().and_then(|(cols, rows)| {
        validate_terminal_dimensions(cols, rows).ok().map(|_| (cols, rows))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_test_log(test_name: &str, contents: &str) -> std::path::PathBuf {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after Unix epoch")
            .as_nanos();
        let directory = std::path::Path::new("target/test-logs/ah-recorder-terminal-size");
        std::fs::create_dir_all(directory).expect("create terminal-size test log directory");
        let path = directory.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        std::fs::write(&path, contents).expect("write terminal-size test log");
        path
    }

    fn failure_hint(path: &std::path::Path) -> String {
        let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", path.display())
    }

    #[test]
    fn usable_terminal_dimensions_accepts_nonzero_query() {
        let log_path = write_test_log(
            "usable-terminal-dimensions-accepts-nonzero-query",
            "query=Ok((120, 40))\nexpected=Some((120, 40))\n",
        );
        assert_eq!(
            usable_terminal_dimensions(Ok::<_, ()>((120, 40))),
            Some((120, 40)),
            "{}",
            failure_hint(&log_path)
        );
    }

    #[test]
    fn usable_terminal_dimensions_rejects_unavailable_query() {
        let log_path = write_test_log(
            "usable-terminal-dimensions-rejects-unavailable-query",
            "query=Err(\"unavailable\")\nexpected=None\n",
        );
        assert_eq!(
            usable_terminal_dimensions(Err::<(u16, u16), _>("unavailable")),
            None,
            "{}",
            failure_hint(&log_path)
        );
    }

    #[test]
    fn usable_terminal_dimensions_rejects_zero_width() {
        let log_path = write_test_log(
            "usable-terminal-dimensions-rejects-zero-width",
            "query=Ok((0, 40))\nexpected=None\n",
        );
        assert_eq!(
            usable_terminal_dimensions(Ok::<_, ()>((0, 40))),
            None,
            "{}",
            failure_hint(&log_path)
        );
    }

    #[test]
    fn usable_terminal_dimensions_rejects_zero_height() {
        let log_path = write_test_log(
            "usable-terminal-dimensions-rejects-zero-height",
            "query=Ok((120, 0))\nexpected=None\n",
        );
        assert_eq!(
            usable_terminal_dimensions(Ok::<_, ()>((120, 0))),
            None,
            "{}",
            failure_hint(&log_path)
        );
    }

    #[test]
    fn usable_terminal_dimensions_rejects_zero_width_and_height() {
        let log_path = write_test_log(
            "usable-terminal-dimensions-rejects-zero-width-and-height",
            "query=Ok((0, 0))\nexpected=None\n",
        );
        assert_eq!(
            usable_terminal_dimensions(Ok::<_, ()>((0, 0))),
            None,
            "{}",
            failure_hint(&log_path)
        );
    }

    #[test]
    fn validation_errors_name_each_invalid_axis() {
        let zero_width = validate_terminal_dimensions(0, 40).expect_err("zero width");
        let zero_height = validate_terminal_dimensions(120, 0).expect_err("zero height");
        let zero_both = validate_terminal_dimensions(0, 0).expect_err("zero dimensions");
        let log_path = write_test_log(
            "validation-errors-name-each-invalid-axis",
            &format!("zero_width={zero_width}\nzero_height={zero_height}\nzero_both={zero_both}\n"),
        );
        assert_eq!(
            zero_width.to_string(),
            "invalid terminal dimensions 0x40: columns must be greater than zero",
            "{}",
            failure_hint(&log_path)
        );

        assert_eq!(
            zero_height.to_string(),
            "invalid terminal dimensions 120x0: rows must be greater than zero",
            "{}",
            failure_hint(&log_path)
        );

        assert_eq!(
            zero_both.to_string(),
            "invalid terminal dimensions 0x0: columns and rows must both be greater than zero",
            "{}",
            failure_hint(&log_path)
        );
    }
}
