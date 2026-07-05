// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **native-TUI question pipe** primitives (Agent-Question-Automation M12).
//!
//! When a real agent runs in its native terminal UI (a PTY), it renders a
//! question directly on the terminal rather than surfacing it over a control
//! protocol. This module contains the pure functions that turn that on-screen
//! question into the production park/answer pipe, reusing the M1 recognizer /
//! driver ([`ah_scenario_format::agent_question::tui`]):
//!
//! 1. **Emulate** — feed the rolling PTY output bytes through [`vt100`] into a
//!    settled [`vt100::Screen`] ([`screen_from_bytes`]).
//! 2. **Recognize** — [`recognize`](ah_scenario_format::agent_question::tui::recognize)
//!    detects the agent's question layout on the settled screen.
//! 3. **Park** — the recognized question is mapped to the contract
//!    [`SessionAgentQuestionKind`] + option list ([`recognized_to_contract`]) so
//!    it can be emitted as a first-class blocking `agentQuestion` and parked
//!    through the M4 [`Session::await_question`](ah_running_agent::Session::await_question)
//!    seam.
//! - **Answer** — the delivered answer is shaped into a [`QuestionSpec`]
//!   ([`answer_to_question_spec`]) whose `expectedAnswer` drives
//!   [`drive`](ah_scenario_format::agent_question::tui::drive) →
//!   [`keystrokes_to_bytes`](ah_scenario_format::agent_question::tui::keystrokes_to_bytes)
//!   into the PTY. [`target_focus_index`] computes the option index the driver
//!   moves the cursor to, so [`QuestionDriver::confirm_landed`] can verify the
//!   selection took effect on the re-read screen (no blind sequence).
//!
//! The [`PtyRunningAgent`](crate::pty_running_agent::PtyRunningAgent) wires these
//! into the live PTY input/output seams.

use ah_rest_api_contract::types::{SessionAgentQuestionKind, SessionAgentQuestionOption};
use ah_scenario_format::agent_question::QuestionAgent;
use ah_scenario_format::agent_question::tui::{
    RecognizedKind, RecognizedQuestion, recognize as tui_recognize,
};
use ah_scenario_format::{ExpectedAnswer, QuestionKind, QuestionSpec};

/// Default emulated terminal geometry for the native-TUI screen model. The real
/// PTY is opened 80x24 (see `ah_recorder::create_pty_pair`), so the emulator is
/// sized to match; agents that resize renegotiate through the byte stream the
/// emulator replays.
pub const SCREEN_ROWS: u16 = 24;
/// Default emulated terminal columns. See [`SCREEN_ROWS`].
pub const SCREEN_COLS: u16 = 80;

/// A question detected on the native-TUI screen that the session has parked on.
///
/// Holds the correlation `request` id (mirrored into the emitted
/// `SessionAwaitingInput` + `AgentQuestion` events) and the
/// [`RecognizedQuestion`] the driver answers against.
#[derive(Debug, Clone)]
pub struct ParkedQuestion {
    /// The originating request id that opened the wait.
    pub request: String,
    /// The recognized on-screen question (prompt, options, cursor state).
    pub recognized: RecognizedQuestion,
}

/// Build a settled [`vt100::Parser`] from the rolling PTY output bytes.
///
/// Returns the parser (own it so the borrowed `screen()` outlives the caller's
/// use). The bytes are the raw PTY master output — real terminal control
/// sequences — replayed verbatim into the emulator, so the resulting screen is
/// the SETTLED state detection runs against.
pub fn screen_from_bytes(bytes: &[u8]) -> vt100::Parser {
    let mut parser = vt100::Parser::new(SCREEN_ROWS, SCREEN_COLS, 0);
    parser.process(bytes);
    parser
}

/// Recognize a question for `agent` on the settled screen emulated from `bytes`.
pub fn recognize_from_bytes(agent: QuestionAgent, bytes: &[u8]) -> Option<RecognizedQuestion> {
    let parser = screen_from_bytes(bytes);
    tui_recognize(agent, parser.screen())
}

/// Map a [`RecognizedQuestion`] onto the contract question `kind` + option list
/// carried by [`SessionEvent::AgentQuestion`](ah_rest_api_contract::SessionEvent).
///
/// Choice lists become `single_choice` / `multi_choice` (per the recognized
/// `multi_select` flag) with one [`SessionAgentQuestionOption`] per recognized
/// label; free-form and confirmation carry no options.
pub fn recognized_to_contract(
    recognized: &RecognizedQuestion,
) -> (SessionAgentQuestionKind, Vec<SessionAgentQuestionOption>) {
    match &recognized.kind {
        RecognizedKind::Choice {
            options,
            multi_select,
        } => {
            let kind = if *multi_select {
                SessionAgentQuestionKind::MultiChoice
            } else {
                SessionAgentQuestionKind::SingleChoice
            };
            let opts = options
                .iter()
                .map(|o| SessionAgentQuestionOption {
                    id: None,
                    label: o.label.clone(),
                    description: None,
                    preview: None,
                    recommended: Some(o.selected),
                })
                .collect();
            (kind, opts)
        }
        RecognizedKind::FreeForm => (SessionAgentQuestionKind::FreeForm, Vec::new()),
        RecognizedKind::Confirmation => (SessionAgentQuestionKind::Confirmation, Vec::new()),
    }
}

/// Shape a delivered answer into a [`QuestionSpec`] the M1
/// [`drive`](ah_scenario_format::agent_question::tui::drive) function answers
/// against.
///
/// The answer arrives as a plain string through the unified delivery path
/// (`Session::deliver`, the same sink the M6 WebUI respond endpoint and M7 TUI
/// use). This turns it into the `expectedAnswer` shape matching the recognized
/// question kind:
///
/// - **Choice** — the answer is the target option label
///   (`expectedAnswer.optionLabels = [answer]`).
/// - **Free-form** — the answer is the literal text (`expectedAnswer.text`).
/// - **Confirmation** — the answer is parsed as a yes/no
///   (`expectedAnswer.confirm`).
pub fn answer_to_question_spec(recognized: &RecognizedQuestion, answer: &str) -> QuestionSpec {
    let (kind, expected_answer) = match &recognized.kind {
        RecognizedKind::Choice { multi_select, .. } => {
            // A multi-select answer may carry several labels separated by the
            // conventional list separators; a single-select carries one.
            let labels: Vec<String> = if *multi_select {
                answer
                    .split(['\n', ','])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            } else {
                vec![answer.trim().to_string()]
            };
            let kind = if *multi_select {
                QuestionKind::MultiChoice
            } else {
                QuestionKind::SingleChoice
            };
            (
                kind,
                ExpectedAnswer {
                    option_labels: Some(labels),
                    ..ExpectedAnswer::default()
                },
            )
        }
        RecognizedKind::FreeForm => (
            QuestionKind::FreeForm,
            ExpectedAnswer {
                text: Some(answer.to_string()),
                ..ExpectedAnswer::default()
            },
        ),
        RecognizedKind::Confirmation => (
            QuestionKind::Confirmation,
            ExpectedAnswer {
                confirm: Some(parse_confirm(answer)),
                ..ExpectedAnswer::default()
            },
        ),
    };
    QuestionSpec {
        id: None,
        prompt: recognized.prompt.clone(),
        header: None,
        kind,
        placeholder: None,
        options: None,
        expected_answer,
    }
}

/// Parse a delivered confirmation answer into a boolean. Accepts the common
/// affirmatives (`y`, `yes`, `true`, `1`, `allow`, `approve`); everything else
/// is a rejection.
pub fn parse_confirm(answer: &str) -> bool {
    matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes" | "true" | "1" | "allow" | "approve" | "ok" | "confirm"
    )
}

/// The option index the driver moves the selection cursor to for a
/// single-select answer, so [`QuestionDriver::confirm_landed`] can verify the
/// cursor landed on the intended option from the re-read screen.
///
/// Returns `None` when the recognized question is not a choice list or the
/// answer does not match any recognized option label (a free-form / confirmation
/// answer, or a mismatch — nothing to confirm a cursor position against).
pub fn target_focus_index(recognized: &RecognizedQuestion, answer: &str) -> Option<usize> {
    match &recognized.kind {
        RecognizedKind::Choice { options, .. } => {
            let target = answer.trim();
            options.iter().position(|o| labels_match(&o.label, target))
        }
        _ => None,
    }
}

/// Whether a recognized on-screen label matches a target label, ignoring a
/// trailing `(Recommended)` marker and surrounding whitespace (mirrors the
/// private matcher in `agent_question::tui`).
fn labels_match(on_screen: &str, target: &str) -> bool {
    let strip = |s: &str| s.trim().trim_end_matches("(Recommended)").trim().to_string();
    strip(on_screen) == strip(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODEX_FRAME: &[u8] = b"Which auth method?\r\n\r\n  1. JWT (Recommended)\r\n\xe2\x80\xba 2. Session cookies\r\n\r\nPress arrows to move\r\n";

    #[test]
    fn recognizes_codex_single_choice_from_bytes() {
        let recognized = recognize_from_bytes(QuestionAgent::Codex, CODEX_FRAME)
            .expect("codex question recognized");
        assert_eq!(recognized.prompt, "Which auth method?");
        let (kind, options) = recognized_to_contract(&recognized);
        assert_eq!(kind, SessionAgentQuestionKind::SingleChoice);
        assert_eq!(options.len(), 2);
        assert_eq!(options[0].label, "JWT (Recommended)");
        assert_eq!(options[1].label, "Session cookies");
    }

    #[test]
    fn target_index_locates_answer_option() {
        let recognized =
            recognize_from_bytes(QuestionAgent::Codex, CODEX_FRAME).expect("recognized");
        // Cursor starts on option 2; the answer selects option 1 (JWT).
        assert_eq!(recognized.focused_index(), Some(1));
        assert_eq!(
            target_focus_index(&recognized, "JWT (Recommended)"),
            Some(0)
        );
    }

    #[test]
    fn answer_spec_shapes_choice() {
        let recognized =
            recognize_from_bytes(QuestionAgent::Codex, CODEX_FRAME).expect("recognized");
        let spec = answer_to_question_spec(&recognized, "JWT (Recommended)");
        assert_eq!(spec.kind, QuestionKind::SingleChoice);
        assert_eq!(
            spec.expected_answer.option_labels.as_deref(),
            Some(&["JWT (Recommended)".to_string()][..])
        );
    }

    #[test]
    fn confirm_parses_affirmatives() {
        assert!(parse_confirm("y"));
        assert!(parse_confirm("YES"));
        assert!(parse_confirm("allow"));
        assert!(!parse_confirm("n"));
        assert!(!parse_confirm("reject"));
    }
}
