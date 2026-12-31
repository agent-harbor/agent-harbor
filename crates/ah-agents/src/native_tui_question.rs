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
    RecognizedKind, RecognizedQuestion, RecognizedSafetyPrompt, recognize as tui_recognize,
    recognize_claude_safety_prompt,
};
use ah_scenario_format::{ExpectedAnswer, QuestionKind, QuestionSpec};

/// Fallback emulated terminal geometry for the native-TUI screen model, used
/// ONLY when the real PTY size is unknown (e.g. size-agnostic unit tests).
///
/// The recognizer is **screen-size-adaptive** (Agent-Question-Automation M13):
/// production threads the recorder's ACTUAL PTY `cols`×`rows` into
/// [`screen_from_bytes`] / [`recognize_from_bytes`] and re-sizes on
/// `PtyEvent::Resize`, so the emulator matches whatever geometry the agent
/// actually paints into. These constants are the historical 80×24 default kept
/// only as a convenience for callers that have no real size to supply.
pub const SCREEN_ROWS: u16 = 24;
/// Fallback emulated terminal columns. See [`SCREEN_ROWS`].
pub const SCREEN_COLS: u16 = 80;

/// The emulated terminal geometry a recognizer runs against.
///
/// This is the recorder's ACTUAL PTY size, threaded through so the vt100
/// emulation matches exactly what the real agent painted — a question rendered
/// near the bottom of a tall PTY, or reflowed on a narrow one, is emulated at
/// the same geometry and therefore recognized. Construct from the recorder's
/// `PtySize` (and update on `PtyEvent::Resize`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenSize {
    /// Terminal columns (width).
    pub cols: u16,
    /// Terminal rows (height).
    pub rows: u16,
}

impl ScreenSize {
    /// A size with the given `cols`×`rows`, clamped to at least 1×1 so the
    /// vt100 parser never receives a degenerate geometry.
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols: cols.max(1),
            rows: rows.max(1),
        }
    }
}

impl Default for ScreenSize {
    /// The historical 80×24 fallback (see [`SCREEN_COLS`] / [`SCREEN_ROWS`]).
    fn default() -> Self {
        Self {
            cols: SCREEN_COLS,
            rows: SCREEN_ROWS,
        }
    }
}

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

/// Build a settled [`vt100::Parser`] from the rolling PTY output bytes at the
/// given terminal `size`.
///
/// Returns the parser (own it so the borrowed `screen()` outlives the caller's
/// use). The bytes are the raw PTY master output — real terminal control
/// sequences — replayed verbatim into an emulator sized to the recorder's
/// ACTUAL PTY geometry, so the resulting screen is the SETTLED state detection
/// runs against at exactly the size the agent painted into.
pub fn screen_from_bytes(bytes: &[u8], size: ScreenSize) -> vt100::Parser {
    let mut parser = vt100::Parser::new(size.rows, size.cols, 0);
    parser.process(bytes);
    parser
}

/// Recognize a question for `agent` on the settled screen emulated from `bytes`
/// at the given terminal `size`.
pub fn recognize_from_bytes(
    agent: QuestionAgent,
    bytes: &[u8],
    size: ScreenSize,
) -> Option<RecognizedQuestion> {
    let parser = screen_from_bytes(bytes, size);
    tui_recognize(agent, parser.screen())
}

/// Recognize a third-party agent's own **safety confirmation** for a
/// destructive command on the settled screen emulated from `bytes`.
///
/// A different surface from [`recognize_from_bytes`], and deliberately a
/// separate function: the two are disjoint (the question recognizer declines
/// a screen this one matches), they belong to different `--auto-answer`
/// categories, and only this one is gated on the session being veto-live and
/// sandboxed. Today only Claude Code has such a prompt measured
/// (`specs/3rd-Party-Agents/Claude-Code-Safety-Prompts.md`), so every other
/// agent answers `None` — which is the safe answer for an agent whose
/// confirmation screen nobody has measured.
pub fn recognize_safety_prompt_from_bytes(
    agent: QuestionAgent,
    bytes: &[u8],
    size: ScreenSize,
) -> Option<RecognizedSafetyPrompt> {
    if agent != QuestionAgent::Claude {
        return None;
    }
    let parser = screen_from_bytes(bytes, size);
    recognize_claude_safety_prompt(parser.screen())
}

/// Recognize a first-run data-consent dialog on the settled screen emulated
/// from `bytes` (`specs/Agent-Question-Automation.md` § Data-Consent Dialogs). Any agent:
/// the screen decides, not the agent's name, because no automation may answer
/// such a dialog whoever draws it. `input_line` reads the screen's text and
/// says how it shows the agent's input line, which rules the dialog out; the
/// caller knows how the agent draws it.
pub fn recognize_data_consent_dialog_from_bytes(
    bytes: &[u8],
    size: ScreenSize,
    input_line: impl FnOnce(&str) -> ah_scenario_format::agent_question::tui::InputLine,
) -> Option<ah_scenario_format::agent_question::tui::DataConsentDialog> {
    let parser = screen_from_bytes(bytes, size);
    let text = parser.screen().contents();
    ah_scenario_format::agent_question::tui::recognize_data_consent_text(&text, input_line(&text))
}

/// Map a [`RecognizedQuestion`] onto the contract question `kind` + option list
/// carried by [`SessionEvent::AgentQuestion`](ah_rest_api_contract::SessionEvent).
///
/// Choice lists become `single_choice` / `multi_choice` (per the recognized
/// `multi_select` flag) with one [`SessionAgentQuestionOption`] per recognized
/// label; free-form and confirmation carry no options.
///
/// A tool-approval dialog is a permission gate, and its options carry their
/// ACP permission kinds as an ACP gate's do, so the inbox lists it as
/// `permission_gate` and only `permissions` lets the Manager answer it
/// (`specs/Agent-Question-Automation.md` § "Answering a permission gate").
/// A gate the recognizer saw as a bare yes/no confirmation gets the two
/// options it stands for, `Yes` (allow once) and `No` (reject once).
///
/// A terminal agent names none of its options, so each gets `opt-<n>`, its
/// 1-based place in the agent's order, and an answer names an option by it
/// (`specs/REST-Service/API.md` § "The held prompt").
pub fn recognized_to_contract(
    recognized: &RecognizedQuestion,
) -> (SessionAgentQuestionKind, Vec<SessionAgentQuestionOption>) {
    let gate = recognized.gate;
    let option =
        |index: usize, label: &str, recommended: Option<bool>| SessionAgentQuestionOption {
            id: Some(format!("opt-{}", index + 1)),
            label: label.to_string(),
            description: None,
            preview: None,
            recommended,
            permission: gate.then(|| approval_option_kind(label)).flatten(),
        };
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
                .enumerate()
                .map(|(index, o)| option(index, &o.label, Some(o.selected)))
                .collect();
            (kind, opts)
        }
        RecognizedKind::FreeForm => (SessionAgentQuestionKind::FreeForm, Vec::new()),
        RecognizedKind::Confirmation if gate => (
            SessionAgentQuestionKind::Confirmation,
            vec![option(0, "Yes", None), option(1, "No", None)],
        ),
        RecognizedKind::Confirmation => (SessionAgentQuestionKind::Confirmation, Vec::new()),
    }
}

/// The ACP permission kind an approval dialog's option stands for, read from
/// its label: `Reject` / `Skip` / `No` refuse, `Always` / `All` / "don't ask
/// again" / an allowlist or auto-run grant allows from now on, and `Allow` /
/// `Run` / `Yes` allows once. A refusal is read first, so "Reject with feedback" refuses, and
/// `None` is an option the label does not say, which no answer maps onto as
/// an approval.
fn approval_option_kind(label: &str) -> Option<ah_rest_api_contract::PermissionOptionKind> {
    use ah_rest_api_contract::PermissionOptionKind as Kind;
    // What a label quotes in parentheses is not what the option does: Cursor's
    // "Add Shell(git commit -m \"no tests\") to allowlist?" allows from now on
    // whatever its command says, and a key hint such as "(esc)" is no word of it.
    let label = without_parentheses(&label.to_lowercase());
    let words: Vec<&str> = label
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .filter(|word| !word.is_empty())
        .collect();
    let has = |word: &str| words.contains(&word);
    let always = has("always") || has("all") || has("everything") || has("again");
    if ["reject", "deny", "skip", "cancel", "no", "never"].iter().any(|word| has(word)) {
        return Some(if always {
            Kind::RejectAlways
        } else {
            Kind::RejectOnce
        });
    }
    if always || has("allowlist") || has("auto-run") {
        return Some(Kind::AllowAlways);
    }
    if [
        "allow", "run", "yes", "approve", "accept", "proceed", "once",
    ]
    .iter()
    .any(|word| has(word))
    {
        return Some(Kind::AllowOnce);
    }
    None
}

/// `text` with every parenthesised span removed, nested ones included; an
/// unclosed parenthesis removes the rest.
fn without_parentheses(text: &str) -> String {
    let mut depth = 0usize;
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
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
///   (`expectedAnswer.optionLabels = [answer]`), or an option's id `opt-<n>`
///   ([`recognized_to_contract`]). A permission gate's answer may also be a
///   yes, which chooses its allow-once option, or a no, which chooses its
///   reject-once option (else any refusing one), as the Manager's answer to a
///   gate does (`ah_rest_server::blocking_question_bridge::gate_option_for`).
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
                    .map(|s| option_label_for(recognized, &s))
                    .collect()
            } else {
                vec![option_label_for(recognized, answer.trim())]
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

/// The label of the option `answer` chooses on a recognized choice list: the
/// option labelled so, in any case, else the option whose id it is (`opt-<n>`),
/// else, on a
/// permission gate, the option a yes or a no stands for. Anything else is
/// returned as given, so the caller refuses it as naming no option.
fn option_label_for(recognized: &RecognizedQuestion, answer: &str) -> String {
    use ah_rest_api_contract::PermissionOptionKind as Kind;
    let RecognizedKind::Choice { options, .. } = &recognized.kind else {
        return answer.to_string();
    };
    if options.iter().any(|option| labels_match(&option.label, answer)) {
        return answer.to_string();
    }
    if let Some(option) = options
        .iter()
        .find(|option| labels_match(&option.label.to_lowercase(), &answer.to_lowercase()))
    {
        return option.label.clone();
    }
    let by_id = answer
        .strip_prefix("opt-")
        .and_then(|n| n.parse::<usize>().ok())
        .and_then(|n| n.checked_sub(1))
        .and_then(|index| options.get(index));
    if let Some(option) = by_id {
        return option.label.clone();
    }
    let refuses = matches!(
        answer.to_ascii_lowercase().as_str(),
        "n" | "no" | "false" | "0" | "deny" | "reject" | "refuse"
    );
    if recognized.gate && (parse_confirm(answer) || refuses) {
        let kinds: Vec<_> =
            options.iter().map(|option| approval_option_kind(&option.label)).collect();
        let pick =
            |wanted: &dyn Fn(Kind) -> bool| kinds.iter().position(|kind| kind.is_some_and(wanted));
        let chosen = if refuses {
            pick(&|kind| kind == Kind::RejectOnce).or_else(|| pick(&|kind| !kind.allows()))
        } else {
            // Only allow-once: allowing from now on grants more than this gate
            // asks, and only naming that option chooses it.
            pick(&|kind| kind == Kind::AllowOnce)
        };
        if let Some(index) = chosen {
            return options[index].label.clone();
        }
    }
    answer.to_string()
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

    /// The historical 80x24 default size, for the size-agnostic assertions.
    const DEFAULT_SIZE: ScreenSize = ScreenSize {
        cols: SCREEN_COLS,
        rows: SCREEN_ROWS,
    };

    /// A recognized tool-approval dialog (`gate`) is a permission gate: its options
    /// carry the permission kinds their labels stand for, and a bare yes/no
    /// one gets `Yes` and `No` (`specs/Agent-Question-Automation.md`
    /// § "Answering a permission gate"). A genuine question carries none.
    #[test]
    #[serial_test::parallel(env)]
    fn approval_dialogs_are_marked_as_permission_gates() {
        use ah_rest_api_contract::PermissionOptionKind as Kind;
        use ah_scenario_format::agent_question::tui::RecognizedOption;
        let choice = |agent, gate, labels: &[&str]| RecognizedQuestion {
            agent,
            gate,
            review_step: false,
            context: Default::default(),
            prompt: "Run this command?".into(),
            kind: RecognizedKind::Choice {
                options: labels
                    .iter()
                    .enumerate()
                    .map(|(row, label)| RecognizedOption {
                        row,
                        label: (*label).to_string(),
                        focused: row == 0,
                        selected: false,
                        description: None,
                        free_text: false,
                        key: None,
                    })
                    .collect(),
                multi_select: false,
            },
        };
        let kinds = |recognized: &RecognizedQuestion| {
            recognized_to_contract(recognized)
                .1
                .into_iter()
                .map(|option| (option.label, option.permission))
                .collect::<Vec<_>>()
        };

        let cursor = choice(
            QuestionAgent::Cursor,
            true,
            &[
                "Run (once) (y)",
                "Add Shell(ls) to allowlist? (tab)",
                "Auto-run everything (shift+tab)",
                "Skip (esc or n)",
            ],
        );
        assert_eq!(
            kinds(&cursor),
            [
                ("Run (once) (y)".to_string(), Some(Kind::AllowOnce)),
                (
                    "Add Shell(ls) to allowlist? (tab)".to_string(),
                    Some(Kind::AllowAlways)
                ),
                (
                    "Auto-run everything (shift+tab)".to_string(),
                    Some(Kind::AllowAlways)
                ),
                ("Skip (esc or n)".to_string(), Some(Kind::RejectOnce)),
            ]
        );
        let amp = choice(
            QuestionAgent::Amp,
            true,
            &[
                "Allow Once",
                "Reject with feedback",
                "Allow All for this session",
            ],
        );
        assert_eq!(
            kinds(&amp),
            [
                ("Allow Once".to_string(), Some(Kind::AllowOnce)),
                ("Reject with feedback".to_string(), Some(Kind::RejectOnce)),
                (
                    "Allow All for this session".to_string(),
                    Some(Kind::AllowAlways)
                ),
            ]
        );

        let opencode = RecognizedQuestion {
            agent: QuestionAgent::OpenCode,
            gate: true,
            review_step: false,
            context: Default::default(),
            prompt: "Permission required".into(),
            kind: RecognizedKind::Confirmation,
        };
        let (kind, options) = recognized_to_contract(&opencode);
        assert_eq!(kind, SessionAgentQuestionKind::Confirmation);
        assert!(SessionAgentQuestionOption::is_permission_gate(&options));
        assert_eq!(
            kinds(&opencode),
            [
                ("Yes".to_string(), Some(Kind::AllowOnce)),
                ("No".to_string(), Some(Kind::RejectOnce)),
            ]
        );

        // Claude Code's permission dialog is a gate; "don't ask again" grants
        // from now on.
        let claude_gate = choice(
            QuestionAgent::Claude,
            true,
            &[
                "Yes",
                "Yes, and don't ask again for cat commands in this project",
                "No, and tell Claude what to do differently (esc)",
            ],
        );
        assert_eq!(
            kinds(&claude_gate),
            [
                ("Yes".to_string(), Some(Kind::AllowOnce)),
                (
                    "Yes, and don't ask again for cat commands in this project".to_string(),
                    Some(Kind::AllowAlways)
                ),
                (
                    "No, and tell Claude what to do differently (esc)".to_string(),
                    Some(Kind::RejectOnce)
                ),
            ]
        );
        // Its AskUserQuestion is a question, whatever its labels say.
        let claude = choice(QuestionAgent::Claude, false, &["Allow", "Reject"]);
        assert!(!SessionAgentQuestionOption::is_permission_gate(
            &recognized_to_contract(&claude).1
        ));
    }

    /// Each recognized option carries a stable id, `opt-<n>`, its 1-based
    /// place in the agent's order, so a browser answer can name any option
    /// (`specs/REST-Service/API.md` § "The held prompt"; AQA-AREQ4). A gate
    /// the recognizer saw as a bare yes/no gets ids for the `Yes` and `No`
    /// it stands for too.
    #[test]
    #[serial_test::parallel(env)]
    fn recognized_options_carry_their_place_as_id() {
        let recognized = recognize_from_bytes(QuestionAgent::Codex, CODEX_FRAME, DEFAULT_SIZE)
            .expect("codex question recognized");
        let ids = |options: Vec<SessionAgentQuestionOption>| {
            options.into_iter().map(|option| (option.id, option.label)).collect::<Vec<_>>()
        };
        assert_eq!(
            ids(recognized_to_contract(&recognized).1),
            [
                (Some("opt-1".to_string()), "JWT (Recommended)".to_string()),
                (Some("opt-2".to_string()), "Session cookies".to_string()),
            ]
        );

        let gate = RecognizedQuestion {
            agent: QuestionAgent::OpenCode,
            gate: true,
            review_step: false,
            context: Default::default(),
            prompt: "Permission required".into(),
            kind: RecognizedKind::Confirmation,
        };
        assert_eq!(
            ids(recognized_to_contract(&gate).1),
            [
                (Some("opt-1".to_string()), "Yes".to_string()),
                (Some("opt-2".to_string()), "No".to_string()),
            ]
        );
    }

    /// A gate that lists its options takes a yes or a no as its allow-once or
    /// reject-once option, never a bare Enter on its allowing default, and an
    /// option id as the option it names (`PtyRunningAgent::respond_to_permission`
    /// answers `"yes"` / `"no"`; a browser or the Manager may answer `opt-<n>`).
    #[test]
    #[serial_test::parallel(env)]
    fn a_gate_takes_yes_no_and_ids_as_its_own_options() {
        use ah_scenario_format::agent_question::tui::{
            RecognizedOption, drive, keystrokes_to_bytes,
        };
        let gate = |labels: &[&str]| RecognizedQuestion {
            agent: QuestionAgent::Goose,
            gate: true,
            review_step: false,
            context: Default::default(),
            prompt: "Goose would like to call the above tool, do you allow?".into(),
            kind: RecognizedKind::Choice {
                options: labels
                    .iter()
                    .enumerate()
                    .map(|(row, label)| RecognizedOption {
                        row,
                        label: (*label).to_string(),
                        focused: row == 0,
                        selected: row == 0,
                        description: None,
                        free_text: false,
                        key: None,
                    })
                    .collect(),
                multi_select: false,
            },
        };
        let driven = |recognized: &RecognizedQuestion, answer: &str| {
            answer_to_question_spec(recognized, answer).expected_answer.option_labels
        };
        let goose = gate(&["Allow", "Always Allow", "Deny", "Cancel"]);
        assert_eq!(driven(&goose, "no"), Some(vec!["Deny".to_string()]));
        assert_eq!(driven(&goose, "yes"), Some(vec!["Allow".to_string()]));
        assert_eq!(
            driven(&goose, "opt-2"),
            Some(vec!["Always Allow".to_string()])
        );
        assert_eq!(driven(&goose, "Cancel"), Some(vec!["Cancel".to_string()]));
        // A label in another case names the option as shown.
        assert_eq!(
            driven(&goose, "always allow"),
            Some(vec!["Always Allow".to_string()])
        );
        // An id past the end names nothing, so it stays as given and is refused.
        assert_eq!(driven(&goose, "opt-9"), Some(vec!["opt-9".to_string()]));
        // A yes never grants more than this gate: a gate with no allow-once
        // option is not approved by it.
        let always_only = gate(&["Always Allow", "Deny"]);
        assert_eq!(driven(&always_only, "yes"), Some(vec!["yes".to_string()]));
        assert_eq!(
            keystrokes_to_bytes(&drive(
                &always_only,
                &answer_to_question_spec(&always_only, "yes")
            )),
            b""
        );

        // A question, not a gate, reads "no" only as one of its labels, never as
        // a refusal of whatever it offers.
        let question = RecognizedQuestion {
            gate: false,
            ..gate(&["Yes", "No"])
        };
        assert_eq!(driven(&question, "no"), Some(vec!["No".to_string()]));
        let question = RecognizedQuestion {
            gate: false,
            ..gate(&["Allow", "Deny"])
        };
        assert_eq!(driven(&question, "no"), Some(vec!["no".to_string()]));
    }

    /// The command Cursor quotes in its allowlist option never decides what the
    /// option does: it allows from now on even when the command says "no".
    #[test]
    #[serial_test::parallel(env)]
    fn a_quoted_command_does_not_decide_a_gate_options_kind() {
        use ah_rest_api_contract::PermissionOptionKind as Kind;
        assert_eq!(
            approval_option_kind("Add Shell(git commit -m \"no tests\") to allowlist?"),
            Some(Kind::AllowAlways)
        );
        assert_eq!(
            approval_option_kind("No, and tell Claude what to do differently (esc)"),
            Some(Kind::RejectOnce)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn recognizes_codex_single_choice_from_bytes() {
        let recognized = recognize_from_bytes(QuestionAgent::Codex, CODEX_FRAME, DEFAULT_SIZE)
            .expect("codex question recognized");
        assert_eq!(recognized.prompt, "Which auth method?");
        let (kind, options) = recognized_to_contract(&recognized);
        assert_eq!(kind, SessionAgentQuestionKind::SingleChoice);
        assert_eq!(options.len(), 2);
        assert_eq!(options[0].label, "JWT (Recommended)");
        assert_eq!(options[1].label, "Session cookies");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn target_index_locates_answer_option() {
        let recognized = recognize_from_bytes(QuestionAgent::Codex, CODEX_FRAME, DEFAULT_SIZE)
            .expect("recognized");
        // Cursor starts on option 2; the answer selects option 1 (JWT).
        assert_eq!(recognized.focused_index(), Some(1));
        assert_eq!(
            target_focus_index(&recognized, "JWT (Recommended)"),
            Some(0)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn answer_spec_shapes_choice() {
        let recognized = recognize_from_bytes(QuestionAgent::Codex, CODEX_FRAME, DEFAULT_SIZE)
            .expect("recognized");
        let spec = answer_to_question_spec(&recognized, "JWT (Recommended)");
        assert_eq!(spec.kind, QuestionKind::SingleChoice);
        assert_eq!(
            spec.expected_answer.option_labels.as_deref(),
            Some(&["JWT (Recommended)".to_string()][..])
        );
    }

    /// The recognizer must adapt to ANY terminal geometry (Agent-Question-
    /// Automation M13): the SAME Codex question, emulated at a wide, tall,
    /// narrow, and square screen, must recognize the same prompt + options and
    /// drive the same answer keystrokes. The recorder threads its ACTUAL PTY
    /// size in; this proves detection no longer depends on the fixed 80x24 the
    /// M12 harness had to force.
    #[test]
    #[serial_test::parallel(env)]
    fn recognizer_adapts_across_screen_sizes() {
        // A tall PTY paints the question near the bottom: pad with blank lines
        // so the option list lands well past row 24. A fixed-24-row emulator
        // would scroll it off; the sized emulator must still see it.
        let mut tall_frame = Vec::new();
        for _ in 0..40 {
            tall_frame.extend_from_slice(b"\r\n");
        }
        tall_frame.extend_from_slice(CODEX_FRAME);

        let cases: &[(u16, u16, &[u8])] = &[
            (80, 24, CODEX_FRAME),
            (120, 40, CODEX_FRAME),
            (100, 30, CODEX_FRAME),
            (60, 20, CODEX_FRAME),
            (80, 50, &tall_frame),
        ];
        for (cols, rows, frame) in cases {
            let size = ScreenSize::new(*cols, *rows);
            let recognized = recognize_from_bytes(QuestionAgent::Codex, frame, size)
                .unwrap_or_else(|| panic!("codex question must be recognized at {cols}x{rows}"));
            assert_eq!(
                recognized.prompt, "Which auth method?",
                "prompt at {cols}x{rows}"
            );
            let (kind, options) = recognized_to_contract(&recognized);
            assert_eq!(
                kind,
                SessionAgentQuestionKind::SingleChoice,
                "{cols}x{rows}"
            );
            assert_eq!(options.len(), 2, "option count at {cols}x{rows}");
            assert_eq!(options[0].label, "JWT (Recommended)", "{cols}x{rows}");
            assert_eq!(options[1].label, "Session cookies", "{cols}x{rows}");
            // Cursor starts on option 2 regardless of geometry; answering JWT
            // targets option 0.
            assert_eq!(
                recognized.focused_index(),
                Some(1),
                "focus at {cols}x{rows}"
            );
            assert_eq!(
                target_focus_index(&recognized, "JWT (Recommended)"),
                Some(0),
                "answer index at {cols}x{rows}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn confirm_parses_affirmatives() {
        assert!(parse_confirm("y"));
        assert!(parse_confirm("YES"));
        assert!(parse_confirm("allow"));
        assert!(!parse_confirm("n"));
        assert!(!parse_confirm("reject"));
    }
}
