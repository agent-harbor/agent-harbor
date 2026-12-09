// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The header Codex puts in front of a shell command's output in the tool
//! result it gives the model.
//!
//! Codex's exec and unified-exec tools return a result whose first lines
//! describe the run and whose remaining text, after a line that reads
//! `Output:`, is what the command printed:
//!
//! ```text
//! Chunk ID: 6ad9ea
//! Wall time: 0.0100 seconds
//! Process exited with code 0
//! Original token count: 12
//! Output:
//! helpers live in src/bar.rs
//! ```
//!
//! The header lines are built by `response_header` in
//! `codex-rs/core/src/tools/context.rs` (`Chunk ID`, `Wall time`,
//! `Process exited with code`, `Process running with session ID`,
//! `Original token count`) and by `format_exec_output_for_model_structured`
//! in `codex-rs/core/src/tools/mod.rs` (`Exit code`, `Wall time`,
//! `Total output lines`); see <https://github.com/openai/codex>.
//!
//! Readers that want the command's own output (the Agent Activity card's
//! line) or only the header (whether the process is still running) split the
//! result here, so both agree on where the header ends.

/// Line prefixes Codex writes in a tool result's header, before `Output:`.
const HEADER_LINE_PREFIXES: &[&str] = &[
    "Chunk ID:",
    "Wall time:",
    "Process exited with code ",
    "Process running with session ID ",
    "Original token count:",
    "Exit code:",
    "Total output lines:",
];

/// The line that ends the header; the command's output follows it.
const OUTPUT_LINE: &str = "Output:";

/// A Codex shell tool result split into its header and the command's output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecResultParts<'a> {
    /// The header lines, without the `Output:` line.
    pub header: &'a str,
    /// What the command printed: everything after the `Output:` line (empty
    /// when the command printed nothing).
    pub output: &'a str,
}

/// Splits `result` into Codex's header and the command's output, when it
/// starts with that header: one or more known header lines, then a line that
/// reads `Output:`. Any other text — another agent's tool result, or a Codex
/// result of a tool that writes no header — is `None`, so text a command
/// printed is never taken for a header.
#[must_use]
pub fn split_exec_result(result: &str) -> Option<ExecResultParts<'_>> {
    // `offset` is where the current line starts; the lines before it are
    // header lines.
    let mut offset = 0;
    for line in result.split_inclusive('\n') {
        let text = line.trim_end_matches(['\n', '\r']);
        if text == OUTPUT_LINE {
            // At least one header line must come before `Output:`.
            if offset == 0 {
                return None;
            }
            let header = result[..offset].trim_end_matches(['\n', '\r']);
            let output = &result[offset + line.len()..];
            return Some(ExecResultParts { header, output });
        }
        if !HEADER_LINE_PREFIXES.iter().any(|prefix| text.starts_with(prefix)) {
            return None;
        }
        offset += line.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unified_exec_result_splits_after_its_output_line() {
        let parts = split_exec_result(
            "Chunk ID: 6ad9ea\nWall time: 0.0100 seconds\nProcess exited with code 0\n\
             Original token count: 7\nOutput:\nhelpers live in src/bar.rs\nsecond\n",
        )
        .expect("a Codex header");
        assert_eq!(
            parts.header,
            "Chunk ID: 6ad9ea\nWall time: 0.0100 seconds\nProcess exited with code 0\n\
             Original token count: 7"
        );
        assert_eq!(parts.output, "helpers live in src/bar.rs\nsecond\n");
    }

    #[test]
    fn a_structured_exec_result_splits_after_its_output_line() {
        let parts = split_exec_result("Exit code: 1\nWall time: 0.2 seconds\nOutput:\nboom")
            .expect("a Codex header");
        assert_eq!(parts.header, "Exit code: 1\nWall time: 0.2 seconds");
        assert_eq!(parts.output, "boom");
    }

    #[test]
    fn a_header_with_no_output_has_empty_output() {
        for result in [
            "Wall time: 0.0100 seconds\nProcess exited with code 0\nOutput:\n",
            "Wall time: 0.0100 seconds\nProcess exited with code 0\nOutput:",
        ] {
            let parts = split_exec_result(result).expect("a Codex header");
            assert_eq!(parts.output, "", "{result:?}");
        }
    }

    #[test]
    fn output_that_quotes_a_header_stays_output() {
        let parts = split_exec_result(
            "Wall time: 0.0100 seconds\nOutput:\nProcess running with session ID 7\nOutput:\n",
        )
        .expect("a Codex header");
        assert_eq!(parts.header, "Wall time: 0.0100 seconds");
        assert_eq!(parts.output, "Process running with session ID 7\nOutput:\n");
    }

    #[test]
    fn text_without_the_header_is_not_split() {
        for result in [
            "total 42\ndrwxr-xr-x  5 user  staff   160 Jan  1 12:00 .",
            "Output:\nno header before it",
            "notes\nWall time: 1 seconds\nOutput:\nx",
            "Wall time: 0.1 seconds\naborted by user",
            "",
        ] {
            assert_eq!(split_exec_result(result), None, "{result:?}");
        }
    }
}
