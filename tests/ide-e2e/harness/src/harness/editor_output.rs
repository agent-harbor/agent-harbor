// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Making an editor harness timeout name the editor's own error.
//!
//! Every editor runner in the IDE e2e suites spawns the editor headless under a
//! process wall-clock budget and, on expiry, kills it and reports the evidence
//! log's path and size. That is not enough to act on: when
//! `scenario_neovim_share_task` failed under full-suite load, the editor had
//! already written the real cause to its stderr — `timed out waiting for
//! shareable Neovim task: {...}` with the whole panel state — twenty-one
//! seconds before the harness killed it, yet the failure the test runner
//! printed was `Neovim timed out after 60s; killed process; log: … (1335
//! bytes)`. The real error was on disk the whole time and read nowhere, so the
//! obvious reading of the failure was "the budget is too small" when the budget
//! had nothing to do with it.
//!
//! An editor that has already reported a failure must have that failure in the
//! message, so a bounded tail of the captured output travels with the bail.

/// Maximum number of bytes of captured editor output carried in a failure
/// message.
///
/// Editor panel-state dumps are a few kilobytes; this keeps a whole one while
/// refusing to inline an unbounded log into a test failure.
const EDITOR_OUTPUT_TAIL_LIMIT: usize = 8192;

/// Render a bounded, newest-biased excerpt of an editor's captured output for a
/// failure message.
///
/// Returns an empty string when there is nothing to report, so callers can
/// append it unconditionally. Otherwise the result starts with a newline and is
/// labeled, keeping one-line failures one line when the editor said nothing.
pub fn editor_output_excerpt(label: &str, output: &str) -> String {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Take the tail: an editor that fails late has the cause at the end, after
    // whatever startup chatter preceded it. Slice on a character boundary so a
    // multi-byte character cannot be split.
    let excerpt = if trimmed.len() <= EDITOR_OUTPUT_TAIL_LIMIT {
        trimmed
    } else {
        let mut start = trimmed.len() - EDITOR_OUTPUT_TAIL_LIMIT;
        while start < trimmed.len() && !trimmed.is_char_boundary(start) {
            start += 1;
        }
        &trimmed[start..]
    };
    let elided = if excerpt.len() < trimmed.len() {
        format!(" (last {} of {} bytes)", excerpt.len(), trimmed.len())
    } else {
        String::new()
    };
    format!("\n{label}{elided}:\n{excerpt}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_output_contributes_nothing() {
        assert_eq!(editor_output_excerpt("stderr", ""), "");
        assert_eq!(editor_output_excerpt("stderr", "   \n\t "), "");
    }

    #[test]
    fn short_output_is_carried_whole() {
        let rendered = editor_output_excerpt("stderr", "E5113: Lua chunk: boom\n");
        assert_eq!(rendered, "\nstderr:\nE5113: Lua chunk: boom");
    }

    #[test]
    fn long_output_keeps_the_tail_and_says_so() {
        let output = format!("{}CAUSE", "x".repeat(EDITOR_OUTPUT_TAIL_LIMIT * 3));
        let rendered = editor_output_excerpt("stderr", &output);
        assert!(
            rendered.ends_with("CAUSE"),
            "the tail holds the cause: {rendered}"
        );
        assert!(
            rendered.contains(&format!("of {} bytes", output.len())),
            "elision must be explicit: {rendered}"
        );
        // The point of the excerpt is that it is bounded: the carried text is
        // the limit, plus only the label and the elision note. Comparing
        // against the input's own length would not express that — a one-byte
        // overrun of the limit elides one byte and the label alone is longer
        // than that.
        assert!(
            rendered.len() <= EDITOR_OUTPUT_TAIL_LIMIT + 128,
            "excerpt must stay bounded, got {} bytes",
            rendered.len()
        );
    }

    #[test]
    fn a_multibyte_boundary_is_never_split() {
        // Every character is 3 bytes, so a byte-indexed tail would land mid
        // character for two of every three lengths.
        let output = "✓".repeat(EDITOR_OUTPUT_TAIL_LIMIT);
        let rendered = editor_output_excerpt("stderr", &output);
        assert!(rendered.ends_with('✓'));
        assert!(rendered.is_char_boundary(0));
    }
}
