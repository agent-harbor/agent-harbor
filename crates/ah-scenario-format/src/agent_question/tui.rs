// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The third-party-agent **TUI question model**: a per-agent recognizer that
//! detects an on-screen question from a vt100 screen model, plus a driver that
//! computes the keystrokes to answer it.
//!
//! This is the reusable primitive that makes "automate the answer in each
//! supported agent" testable for agents that render their question in the
//! terminal UI (Codex/Claude/Gemini and the Gemini-lineage Qwen; plus the
//! TUI-driven fallback for any agent). It operates purely on a captured
//! [`vt100::Screen`] — no live agent is launched.
//!
//! Design (spec §Third-Party-Agent TUI Question Model):
//! - **Detection** recognizes the agent's question layout (prompt, option list,
//!   selection cursor, input field) from the *settled* screen.
//! - **Driving** computes the exact keystrokes for the `expectedAnswer`
//!   (arrow/enter for choice lists, typed text + enter for free-form, y/n for
//!   confirmation). The driver re-reads the screen after each keystroke batch to
//!   confirm progress rather than firing a blind sequence — see
//!   [`QuestionDriver::confirm_landed`].

use std::time::Duration;

use vt100::Screen;

use super::capabilities::QuestionAgent;
use crate::model::{ExpectedAnswer, QuestionKind, QuestionSpec};

/// One recognized selectable option on a question screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognizedOption {
    /// The row index (0-based) the option occupies on screen.
    pub row: usize,
    /// The option's visible label (list marker and cursor stripped).
    pub label: String,
    /// Whether the input focus cursor is currently on this option (the row the
    /// arrow keys move relative to). For single-select radio lists focus and
    /// selection coincide; for multi-select checkbox lists they are distinct.
    pub focused: bool,
    /// Whether this option is currently *chosen* (radio selected / checkbox
    /// checked). For a fresh single-select list this matches `focused`.
    pub selected: bool,
    /// The text the agent shows with the option besides its label, when it
    /// shows one (`specs/REST-Service/API.md` § "The held prompt":
    /// `description`), one row per line.
    pub description: Option<String>,
    /// Whether choosing the option opens a field for a typed answer: the
    /// agent's `Type something`, `Other` (`freeText`).
    pub free_text: bool,
    /// The key the agent draws beside the option to choose it (`key`).
    pub key: Option<String>,
}

/// The shape of a recognized question on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecognizedKind {
    /// A choice list (single or multi select). Options carry the cursor state.
    Choice {
        /// The presented options, in screen order.
        options: Vec<RecognizedOption>,
        /// Whether the UI indicated multi-select (e.g. checkboxes).
        multi_select: bool,
    },
    /// A free-form text prompt with an input field.
    FreeForm,
    /// A yes/no confirmation prompt.
    Confirmation,
}

/// What a prompt shows besides its question and its options: the agent's
/// heading, the rest of its text, and the command a gate guards
/// (`specs/REST-Service/API.md` § "The held prompt": `title`, `detail`,
/// `command`). Each is `None` when the screen does not show it; none is
/// guessed from anything else on screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptContext {
    /// The agent's heading for the prompt: Claude's `Bash command` panel
    /// header, Amp's tool line (`Bash:`).
    pub title: Option<String>,
    /// The prompt's text between its heading and its question (or, with no
    /// question line, its options), the command excluded, one row per line.
    pub detail: Option<String>,
    /// The exact command the gate guards, as the agent shows it.
    pub command: Option<String>,
    /// Which question of a questionnaire asked one at a time this is, as the
    /// agent shows it (`step`).
    pub step: Option<PromptStep>,
    /// What the prompt is (`promptKind`), when the screen says more than
    /// `gate` does: a plan approval, a sign-in, another dialog. `None` leaves
    /// it to `gate`: a permission when set, else a question.
    pub prompt_kind: Option<PromptKind>,
}

/// What a prompt is, as `specs/REST-Service/API.md` § "The held prompt"
/// names it (`promptKind`). A question or a permission dialog needs no kind of
/// its own: [`RecognizedQuestion::gate`] tells them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// A question the agent chose to ask (`question`).
    Question,
    /// A tool-approval dialog (`permission`).
    Permission,
    /// A safety prompt (`safety`).
    Safety,
    /// The agent asks to have its plan approved before it acts on it
    /// (`plan_approval`).
    PlanApproval,
    /// The agent asks how to sign in (`login`).
    Login,
    /// Any other dialog (`dialog`), such as a folder-trust check.
    Dialog,
}

/// A question's place in a questionnaire the agent asks one question at a
/// time: `index` of `count`, both 1-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptStep {
    /// The question's place, from 1.
    pub index: usize,
    /// How many questions the questionnaire has.
    pub count: usize,
}

/// A question detected on the settled screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognizedQuestion {
    /// The agent whose recognizer matched.
    pub agent: QuestionAgent,
    /// The recognized prompt text.
    pub prompt: String,
    /// The recognized question shape.
    pub kind: RecognizedKind,
    /// Whether the screen is a tool-approval dialog, a permission gate,
    /// rather than a question the agent chose to ask. A gate's answer may let
    /// an operation run, so only the `permissions` category answers it
    /// (`specs/Agent-Question-Automation.md` § "Answering a permission gate").
    pub gate: bool,
    /// Whether the agent shows a review step after this answer, which one more
    /// Enter submits: ZCode's `Review answers` panel follows the answer to the
    /// last question of its `AskUserQuestion` picker. The submitting Enter is
    /// not part of [`drive`]'s keystrokes: it is sent once the panel is on
    /// screen ([`review_step_visible`]). Sent in the same write as the answer,
    /// it reaches ZCode before the panel exists and is lost (measured).
    pub review_step: bool,
    /// The prompt's heading, text and guarded command, as far as the screen
    /// shows them.
    pub context: PromptContext,
}

impl RecognizedQuestion {
    /// The index of the currently-focused option (the row the arrow keys move
    /// relative to), if this is a choice list.
    pub fn focused_index(&self) -> Option<usize> {
        match &self.kind {
            RecognizedKind::Choice { options, .. } => options.iter().position(|o| o.focused),
            _ => None,
        }
    }

    /// The indices of the currently-chosen options (radio selection / checked
    /// checkboxes), if this is a choice list.
    pub fn selected_indices(&self) -> Vec<usize> {
        match &self.kind {
            RecognizedKind::Choice { options, .. } => {
                options.iter().enumerate().filter(|(_, o)| o.selected).map(|(i, _)| i).collect()
            }
            _ => Vec::new(),
        }
    }
}

/// A single keystroke the driver injects via the recorder `inject_message`
/// channel. Rendered to the byte sequence a PTY expects by [`Keystroke::bytes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keystroke {
    /// Move the selection cursor down one option.
    Down,
    /// Move the selection cursor up one option.
    Up,
    /// Move the focus right one button, in a horizontal button row.
    Right,
    /// Move the focus left one button, in a horizontal button row.
    Left,
    /// Confirm / submit (Enter / carriage return).
    Enter,
    /// Toggle the current option (Space) — multi-select.
    Space,
    /// Type a literal string (free-form answers, y/n letters).
    Type(String),
}

impl Keystroke {
    /// The byte sequence a PTY expects for this keystroke.
    pub fn bytes(&self) -> Vec<u8> {
        match self {
            // ANSI cursor keys, matching what a real terminal sends.
            Keystroke::Down => b"\x1b[B".to_vec(),
            Keystroke::Up => b"\x1b[A".to_vec(),
            Keystroke::Right => b"\x1b[C".to_vec(),
            Keystroke::Left => b"\x1b[D".to_vec(),
            Keystroke::Enter => b"\r".to_vec(),
            Keystroke::Space => b" ".to_vec(),
            Keystroke::Type(text) => text.as_bytes().to_vec(),
        }
    }
}

/// Render a keystroke sequence to the single byte string the recorder's
/// `inject_message` channel injects into the agent PTY.
pub fn keystrokes_to_bytes(keystrokes: &[Keystroke]) -> Vec<u8> {
    let mut out = Vec::new();
    for k in keystrokes {
        out.extend(k.bytes());
    }
    out
}

/// Recognize a question on `screen` for `agent`, if present.
///
/// Returns `None` when no question layout for that agent is detected on the
/// settled screen (so detection is never faked — a screen without the agent's
/// question UI yields no match).
pub fn recognize(agent: QuestionAgent, screen: &Screen) -> Option<RecognizedQuestion> {
    // A data-consent dialog is never a question (§ Data-Consent Dialogs): its focused
    // option may be a pre-ticked "yes", which no automation may select.
    if recognize_data_consent_dialog(screen, InputLine::NotRead).is_some() {
        return None;
    }
    let lines = screen_lines(screen);
    match agent {
        // Codex's sign-in menu is a numbered list under a `>` cursor, not a
        // `request_user_input` menu; it is read from the screen's own rows.
        QuestionAgent::Codex if recognize_codex_sign_in(&lines).is_some() => {
            recognize_codex_sign_in(&lines)
        }
        QuestionAgent::Codex => {
            // Reassemble terminal soft wraps before parsing, retaining physical
            // rows for cursor driving. Explicit description rows are handled
            // by the Codex block parser below.
            let mut logical: Vec<String> = Vec::new();
            let mut rows = Vec::new();
            for (row, line) in screen.rows(0, screen.size().1).enumerate() {
                if row > 0 && screen.row_wrapped((row - 1) as u16) {
                    logical.last_mut()?.push_str(&line);
                } else {
                    rows.push(row);
                    logical.push(line);
                }
            }
            let logical =
                logical.iter().map(|line| strip_border(line.trim_end())).collect::<Vec<_>>();
            let mut question = recognize_codex(&logical)?;
            read_codex_plan_approval(&mut question, &logical);
            if let RecognizedKind::Choice { options, .. } = &mut question.kind {
                for option in options {
                    option.row = rows[option.row];
                }
            }
            Some(question)
        }
        // Claude Code's critical-path removal confirmation renders as a
        // numbered option list too (`❯ 1. Yes` / `2. No`), so without this it
        // would be recognized as an `AskUserQuestion` picker and a generic
        // answer driver could select "Yes" for an `rm -rf /`. The two
        // surfaces are disjoint and belong to different `--auto-answer`
        // categories (`permissions` vs `safety-prompts`, which is deliberately
        // not part of `all`), so the safety prompt is matched only by
        // [`recognize_claude_safety_prompt`].
        QuestionAgent::Claude
            if recognize_claude_safety_prompt_lines(&lines, usize::from(screen.size().1))
                .is_some() =>
        {
            None
        }
        // Claude Code's tool-permission dialog is a numbered option list
        // under a question too. It is a permission gate, so it is recognized
        // as one before the `AskUserQuestion` picker is looked for.
        // Claude Code's folder-trust dialog is an unnumbered option list under
        // a paragraph; the `AskUserQuestion` recognizer would take its last
        // line above the options (`Security guide`) for the question.
        QuestionAgent::Claude => recognize_claude_plan_approval(&lines)
            .or_else(|| recognize_claude_folder_trust(&lines))
            .or_else(|| recognize_claude_permission_prompt(&lines, usize::from(screen.size().1)))
            .or_else(|| recognize_claude(&lines)),
        // Gemini's authentication dialog draws numbered options under `●`; the
        // `ask_user` recognizer would read each as a bare radio row.
        QuestionAgent::Gemini => {
            recognize_gemini_dialog(&lines).or_else(|| recognize_gemini(&lines))
        }
        // Qwen Code is a fork of Gemini CLI, but its genuine question tool is
        // `ask_user_question`, which renders a BOXED, NUMBERED variant of Claude's
        // `AskUserQuestion` picker (verified from a real qwen-code 0.14.5 capture:
        // a `╭─╮` box wrapping `❯ N. Label` rows with per-option description
        // sub-lines and an auto-added "Type something…" Other, titled
        // "AskUserQuestion") — NOT Gemini's `●`/`○` radio. Its box border + number
        // prefixes defeat the plain Claude recognizer, so it has its own.
        QuestionAgent::Qwen => recognize_qwen(&lines),
        // Copilot/Cursor/Amp have NO structured multi-option question tool; their
        // genuine native consent surface is an on-screen approval / free-form
        // prompt (a tool-approval gate). We recognize that with a GENERIC prompt
        // heuristic — an honest FALLBACK (see specs/AHR-Event-Fusion.md:
        // used when the proxy's upfront signal is unavailable), NOT a
        // per-agent-verified structured recognizer. It returns None on a
        // structured choice list, so these agents remain "no structured-choice
        // surface" (M13 verdict) while still being answerable at their y/n prompt.
        // Amp's genuine native consent surface is a BOXED "Approval Required"
        // dialog with a VERTICAL option list (`‣ Allow Once` / `Reject with
        // feedback` / `Allow All …`), captured first-hand from amp-cli
        // 0.0.1782120930-g64087b driven to its permission `ask` gate under a PTY
        // (see crates/amp-poc-backend). It is a real structured choice list, so
        // recognize it as a `Choice` (answerable by option label) rather than the
        // generic y/n fallback.
        QuestionAgent::Amp => {
            recognize_amp_approval(&lines).or_else(|| recognize_approval_prompt(agent, &lines))
        }
        QuestionAgent::Copilot => recognize_approval_prompt(agent, &lines),
        // Cursor (cursor-cli, ApprovalPromptOnly) has NO structured question tool;
        // its genuine native consent surface is the on-screen tool-execution
        // approval dialog its Ink TUI renders before running a gated shell command.
        // Captured FIRST-HAND from cursor-cli 2026.04.08-a41fba1 driven to its
        // `shouldBlockShellCommand` gate inside a real terminal (tmux) against the
        // cursor_proto mock over the connect-redirected loopback MITM: a boxed
        // dialog titled "Run this command?" with a "Not in allowlist: <cmd>" detail
        // line and a VERTICAL option list (`→ Run (once) (y)` / `Add Shell(…) to
        // allowlist? (tab)` / `Auto-run everything (shift+tab)` / `Skip (esc or
        // n)`). That is a real structured choice list, so recognize it as a
        // `Choice` (answerable by option label — allow-once = "Run (once)") rather
        // than the generic y/n fallback (which never matches this layout). Falls
        // back to the generic heuristic for any other cursor prompt.
        QuestionAgent::Cursor => {
            recognize_cursor_approval(&lines).or_else(|| recognize_approval_prompt(agent, &lines))
        }
        // OpenCode's genuine agent-initiated question tool (`question`) is dropped
        // in the tested build, but — like Copilot — its NATIVE TUI renders an
        // on-screen TOOL-EXECUTION approval prompt before running a gated tool
        // (permission `ask`). Captured first-hand from opencode 1.14.31 under a PTY:
        // a boxed "△ Permission required" dialog with a horizontal button row
        // "Allow once  Allow always  Reject" (default focus on "Allow once", Enter
        // confirms). It is recognized as a gate whose options are those buttons, so
        // each of them, "Allow always" and "Reject" included, can be chosen
        // (`specs/Agent-Question-Automation.md` AQA-AREQ4).
        QuestionAgent::OpenCode => recognize_opencode_permission_prompt(&lines)
            .or_else(|| recognize_opencode_permission_confirmation(&lines))
            .or_else(|| recognize_approval_prompt(agent, &lines)),
        // Goose has NO structured question tool bridged to a native-TUI list (its
        // elicitation is a schema form, not a scrapeable choice list). But under a
        // gating `GOOSE_MODE` (`approve`/`smart_approve`) goose-cli renders an
        // on-screen TOOL-CONFIRMATION prompt before running a gated tool — its
        // genuine native consent surface. It is recognized as a gate whose options
        // are the select's own items, in the order goose draws them (which differs
        // between goose releases), NOT as the structured question tool. Returns
        // None when goose is not gating (no dialog), so goose stays "no
        // structured-choice surface" for questions.
        QuestionAgent::Goose => recognize_goose_tool_confirmation(&lines),
        QuestionAgent::Grok => recognize_grok(&lines),
        QuestionAgent::MinimaxCode => recognize_minimax_code(&lines),
        QuestionAgent::AntiGravity => recognize_approval_prompt(agent, &lines),
        // ZCode's AskUserQuestion renders a boxed `Question i/n: <header>`
        // picker with `(*)`/`( )` radio or `[x]`/`[ ]` checkbox rows.
        QuestionAgent::Zcode => recognize_zcode(&lines),
    }
}

/// Whether `screen` shows the review step that follows `agent`'s last answer
/// and that one Enter submits ([`RecognizedQuestion::review_step`]): ZCode's
/// `Review answers` panel (`Enter submits, Tab edits, Esc declines`,
/// `packages/tui/src/app-question-panel.tsx`, 0.18.0).
pub fn review_step_visible(agent: QuestionAgent, screen: &Screen) -> bool {
    if agent != QuestionAgent::Zcode {
        return false;
    }
    let lines = screen_lines(screen);
    lines.iter().any(|line| line.contains("Review answers"))
        && lines.iter().any(|line| line.contains("Enter submits"))
}

/// The visible screen rows, in top-to-bottom order, with any surrounding
/// box-drawing gutter stripped so a bordered dialog (e.g. Claude Code's
/// `AskUserQuestion` panel) parses the same as an unbordered one. This is the
/// redraw/partial-repaint tolerance the model requires (spec §Robustness): the
/// content is recognized regardless of the chrome around it.
fn screen_lines(screen: &Screen) -> Vec<String> {
    let (_, cols) = screen.size();
    screen.rows(0, cols).map(|row| strip_border(row.trim_end())).collect()
}

/// Strip a leading/trailing vertical box-drawing border (`│`, `|`) plus the one
/// space of padding a TUI panel adds inside it, leaving the content column.
fn strip_border(line: &str) -> String {
    let mut s = line;
    // Leading border + optional single padding space.
    let ascii_box = s.trim_start().starts_with('|');
    if let Some(rest) = s.strip_prefix('│').or_else(|| s.strip_prefix('|')) {
        s = rest.strip_prefix(' ').unwrap_or(rest);
    }
    // Trailing border + optional single padding space. An ASCII `|` is a
    // border only on a row an ASCII box began: elsewhere it is text, such as
    // a shell pipe at the end of a command's line.
    let mut owned = s.to_string();
    if owned.ends_with('│') || (ascii_box && owned.ends_with('|')) {
        owned.pop();
        owned = owned.trim_end().to_string();
    }
    owned
}

/// Compute the keystrokes that answer a recognized question given the source
/// question spec's `expectedAnswer`.
///
/// The recognized cursor position is honored so the arrow presses are relative
/// to where the agent's UI currently is (no blind absolute sequence).
pub fn drive(recognized: &RecognizedQuestion, question: &QuestionSpec) -> Vec<Keystroke> {
    match (&recognized.kind, question.kind) {
        (RecognizedKind::Confirmation, QuestionKind::Confirmation) => {
            let yes = question.expected_answer.confirm.unwrap_or(false);
            // OpenCode's permission dialog, seen as a yes/no when its buttons are
            // not one row, ignores typed letters: Enter takes its default "Allow
            // once", and Left wraps from that first button to the last, "Reject".
            if recognized.agent == QuestionAgent::OpenCode {
                return if yes {
                    vec![Keystroke::Enter]
                } else {
                    vec![Keystroke::Left, Keystroke::Enter]
                };
            }
            vec![
                Keystroke::Type(if yes { "y".into() } else { "n".into() }),
                Keystroke::Enter,
            ]
        }
        (RecognizedKind::FreeForm, QuestionKind::FreeForm) => {
            let text = question.expected_answer.text.clone().unwrap_or_default();
            vec![Keystroke::Type(text), Keystroke::Enter]
        }
        (
            RecognizedKind::Choice {
                options,
                multi_select,
            },
            _,
        ) => {
            // Cursor's shell-approval dialog is answered by the SINGLE-KEY shortcut
            // shown inline on each row (`Run (once)` → `y`, `Skip` → `n`), NOT by
            // arrow+Enter: its Ink prompt consumes the shortcut key directly and
            // does NOT treat Enter on the focused row as a selection (verified
            // first-hand — an injected Enter leaves the dialog open, so cursor never
            // execs the gated command). Map the target option to its shortcut key.
            if !multi_select && recognized.agent == QuestionAgent::Cursor {
                if let Some(keys) = cursor_approval_keystrokes(options, question) {
                    return keys;
                }
            }
            let keystrokes = drive_choice(options, *multi_select, question);
            // OpenCode's permission buttons sit in one row ("⇆ select"), so the
            // focus moves with Left / Right rather than Up / Down.
            if recognized.agent == QuestionAgent::OpenCode {
                return keystrokes.into_iter().map(horizontal).collect();
            }
            keystrokes
        }
        // A confirmation asked as a choice list (allow/reject), or a free-form
        // asked via a choice screen — resolve against the recognized options.
        (RecognizedKind::FreeForm, QuestionKind::Confirmation) => {
            let yes = question.expected_answer.confirm.unwrap_or(false);
            vec![
                Keystroke::Type(if yes { "y".into() } else { "n".into() }),
                Keystroke::Enter,
            ]
        }
        _ => Vec::new(),
    }
}

/// Cursor's shell-approval dialog accepts single-key shortcuts, shown inline
/// after each option: `Run (once) (y)`, `Add Shell(…) to allowlist? (tab)`,
/// `Auto-run everything (shift+tab)`, `Skip (esc or n)`. Map the recognized
/// target option to its shortcut keystroke. Returns `None` when the target is
/// none of them, so the caller falls back to arrow+Enter.
fn cursor_approval_keystrokes(
    options: &[RecognizedOption],
    question: &QuestionSpec,
) -> Option<Vec<Keystroke>> {
    let target = target_labels(question).into_iter().next()?;
    // Only answer when the target is genuinely one of the recognized on-screen
    // options (never fabricate a keystroke for an option cursor isn't offering).
    if !options.iter().any(|o| labels_match(&o.label, &target)) {
        return None;
    }
    let key = match target.trim() {
        label if label.starts_with("Run (once)") => "y",
        label if label.starts_with("Add Shell(") => "\t",
        // Shift+Tab is the back-tab sequence (CSI Z), as a terminal sends it.
        label if label.starts_with("Auto-run everything") => "\x1b[Z",
        label if label.starts_with("Skip") => "n",
        _ => return None,
    };
    Some(vec![Keystroke::Type(key.into())])
}

/// Compute the arrow/enter (and space, for multi-select) keystrokes to select
/// the expected option(s) from a recognized choice list.
fn drive_choice(
    options: &[RecognizedOption],
    multi_select: bool,
    question: &QuestionSpec,
) -> Vec<Keystroke> {
    let targets = target_labels(question);
    let cursor = options.iter().position(|o| o.focused).unwrap_or(0);

    // An answer naming an option the screen does not show is not driven at all:
    // Enter alone would choose whatever is focused, which on a permission gate
    // is its allowing default.
    if targets.iter().any(|label| option_position(options, label).is_none()) {
        return Vec::new();
    }
    // A refusal with no option named has nothing safe to press either.
    if targets.is_empty() && question.expected_answer.confirm == Some(false) {
        return Vec::new();
    }

    let mut keystrokes = Vec::new();

    if multi_select {
        // Visit each target in screen order, toggling with Space, then submit.
        let mut positions: Vec<usize> =
            targets.iter().filter_map(|label| option_position(options, label)).collect();
        positions.sort_unstable();
        let mut current = cursor;
        for pos in positions {
            keystrokes.extend(move_cursor(current, pos));
            keystrokes.push(Keystroke::Space);
            current = pos;
        }
        keystrokes.push(Keystroke::Enter);
    } else {
        // Single-select: move to the (single) target and Enter.
        if let Some(label) = targets.first() {
            if let Some(pos) = option_position(options, label) {
                keystrokes.extend(move_cursor(cursor, pos));
            }
        }
        keystrokes.push(Keystroke::Enter);
    }

    keystrokes
}

/// The expected option labels for a choice question, mapping ids → labels.
fn target_labels(question: &QuestionSpec) -> Vec<String> {
    let answer: &ExpectedAnswer = &question.expected_answer;
    if let Some(labels) = &answer.option_labels {
        return labels.clone();
    }
    if let Some(ids) = &answer.option_ids {
        if let Some(options) = &question.options {
            return ids
                .iter()
                .filter_map(|id| {
                    options
                        .iter()
                        .find(|o| o.id.as_deref() == Some(id.as_str()))
                        .map(|o| o.label.clone())
                })
                .collect();
        }
    }
    Vec::new()
}

/// The screen position of the option whose recognized label matches `label`,
/// tolerating the `(Recommended)` suffix the translation may append.
fn option_position(options: &[RecognizedOption], label: &str) -> Option<usize> {
    options.iter().position(|o| labels_match(&o.label, label))
}

/// Whether a recognized on-screen label matches a target label, ignoring a
/// trailing `(Recommended)` marker and surrounding whitespace.
fn labels_match(on_screen: &str, target: &str) -> bool {
    let strip = |s: &str| s.trim().trim_end_matches("(Recommended)").trim().to_string();
    strip(on_screen) == strip(target)
}

/// The keystroke that moves along a horizontal button row where `keystroke`
/// moves down or up a vertical list.
fn horizontal(keystroke: Keystroke) -> Keystroke {
    match keystroke {
        Keystroke::Down => Keystroke::Right,
        Keystroke::Up => Keystroke::Left,
        other => other,
    }
}

/// The up/down arrow presses to move the selection cursor from `from` to `to`.
fn move_cursor(from: usize, to: usize) -> Vec<Keystroke> {
    let mut out = Vec::new();
    if to > from {
        for _ in 0..(to - from) {
            out.push(Keystroke::Down);
        }
    } else {
        for _ in 0..(from - to) {
            out.push(Keystroke::Up);
        }
    }
    out
}

/// A driver bound to an agent, used to re-read the screen after injecting a
/// keystroke batch and confirm the input landed (spec: no blind sequences).
pub struct QuestionDriver {
    agent: QuestionAgent,
}

impl QuestionDriver {
    /// Create a driver for `agent`.
    pub fn new(agent: QuestionAgent) -> Self {
        Self { agent }
    }

    /// Detect the question on the settled screen.
    pub fn detect(&self, screen: &Screen) -> Option<RecognizedQuestion> {
        recognize(self.agent, screen)
    }

    /// Compute the keystrokes to answer the detected question.
    pub fn keystrokes(
        &self,
        recognized: &RecognizedQuestion,
        question: &QuestionSpec,
    ) -> Vec<Keystroke> {
        drive(recognized, question)
    }

    /// Confirm, from the updated screen after one keystroke, that the focus
    /// cursor advanced to `expected_index` (choice lists). This is the re-read
    /// step the driver runs between injections instead of firing blind.
    pub fn confirm_landed(&self, screen: &Screen, expected_index: usize) -> bool {
        match self.detect(screen) {
            Some(q) => q.focused_index() == Some(expected_index),
            None => false,
        }
    }
}

// ------------------------------------------------------------------------
// Per-agent recognizers.
//
// Each recognizer describes one agent's on-screen question layout. They match
// on the *settled* screen and tolerate leading/trailing blank rows and redraws.
// ------------------------------------------------------------------------

/// Codex `request_user_input`: a prompt line followed by numbered options; the
/// selected option is prefixed with `›` (U+203A), unselected with two spaces.
/// (Faithful to `codex-rs/tui/src/selection_list.rs::selection_option_row`.)
fn recognize_codex(lines: &[String]) -> Option<RecognizedQuestion> {
    // Work upwards from the bottom pane: transcript text may itself quote an
    // older focused menu. Only the candidate block must contain one focus row.
    lines.iter().enumerate().rev().find_map(|(row, line)| {
        let trimmed = line.trim_start();
        if trimmed.starts_with('›') && parse_codex_option(trimmed).is_some() {
            recognize_codex_block(lines, row)
        } else {
            None
        }
    })
}

// Use one grammar for block boundaries and validation: a decimal/version is
// ordinary text, not an option that later invalidates the whole menu.
fn parse_codex_option(line: &str) -> Option<(usize, bool, String)> {
    let (focused, rest) = strip_cursor(line, '›');
    let (number, label) = rest.trim_start().split_once(". ")?;
    if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) || label.trim().is_empty() {
        return None;
    }
    Some((number.parse().ok()?, focused, label.trim().to_string()))
}

fn recognize_codex_block(lines: &[String], focus: usize) -> Option<RecognizedQuestion> {
    let is_option = |line: &String| parse_codex_option(line.trim_start()).is_some();
    let is_continuation = |line: &String| {
        line.starts_with("    ")
            && !line.trim().is_empty()
            && !is_chrome(line)
            && !is_horizontal_rule(line)
            && !is_option(line)
    };
    let start = lines[..focus]
        .iter()
        .rposition(|line| !is_option(line) && !is_continuation(line))
        .map_or(0, |row| row + 1);
    let end = lines
        .iter()
        .enumerate()
        .skip(focus + 1)
        .find_map(|(row, line)| (!is_option(line) && !is_continuation(line)).then_some(row))
        .unwrap_or(lines.len());
    let mut options: Vec<RecognizedOption> = Vec::new();
    let mut previous = None;
    for (offset, line) in lines[start..end].iter().enumerate() {
        let trimmed = line.trim_start();
        if is_continuation(line) {
            let option = options.last_mut()?;
            option.label.push(' ');
            option.label.push_str(trimmed);
            continue;
        }
        let (number, focused, label) = parse_codex_option(trimmed)?;
        // A scrolled window may start after 1, but visible rows must remain
        // consecutive. Parenthesized diagnostics are never Codex options.
        if number == 0 || previous.is_some_and(|prev| number != prev + 1) {
            return None;
        }
        previous = Some(number);
        options.push(RecognizedOption {
            row: start + offset,
            label,
            focused,
            selected: focused,
            description: None,
            free_text: false,
            key: None,
        });
    }
    if options.len() < 2 || options.iter().filter(|option| option.focused).count() != 1 {
        return None;
    }
    // Codex's approval overlay draws the same `›` numbered menu as a question,
    // so the title above the menu is what tells a permission gate apart.
    let approval = codex_approval_title(&lines[..start]);
    let gate = approval.is_some();
    let context = approval
        .as_ref()
        .map(|approval| codex_approval_context(lines, approval, start))
        .unwrap_or_default();
    let prompt = approval
        .map(|approval| approval.title)
        .or_else(|| nearest_question_prompt(&lines[..start]));
    Some(RecognizedQuestion {
        agent: QuestionAgent::Codex,
        prompt: prompt.unwrap_or_default(),
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate,
        review_step: false,
        context,
    })
}

/// How Codex CLI titles its approval overlay for each kind of request it holds
/// until the operator approves: a command (or input to a running terminal, or
/// network access for a command), extra permissions, and file edits. See
/// `ApprovalOverlay::build_options` in Codex's
/// `codex-rs/tui/src/bottom_pane/approval_overlay.rs`
/// (<https://github.com/openai/codex/blob/main/codex-rs/tui/src/bottom_pane/approval_overlay.rs>).
/// Codex's MCP elicitation ("<server> needs your approval.") is left out: Codex
/// itself reports it as a question, not an approval.
const CODEX_APPROVAL_TITLE_PREFIXES: &[&str] = &[
    "Would you like to run the following command?",
    "Would you like to send input to ",
    "Do you want to approve network access to ",
    "Would you like to grant these permissions?",
    "Would you like to make the following edits?",
];

/// A Codex approval overlay's title and where it is drawn.
struct CodexApprovalTitle {
    /// The title, its wrapped rows rejoined.
    title: String,
    /// The title's first row.
    row: usize,
    /// The row after the title's last, where the overlay's header begins.
    header: usize,
}

/// The title of the Codex approval overlay whose menu starts below `lines`, if
/// the menu belongs to one.
///
/// The title is the overlay's first row; the reason, the command or the diff
/// sit between it and the menu. Above the title is the transcript, whose cells
/// begin with `•` (the agent) or `›` (the submitted prompt), so the search
/// stops at the first such row: a title quoted in the transcript never turns a
/// later question into a gate.
fn codex_approval_title(lines: &[String]) -> Option<CodexApprovalTitle> {
    for (index, line) in lines.iter().enumerate().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with('•') || trimmed.starts_with('›') {
            return None;
        }
        if !CODEX_APPROVAL_TITLE_PREFIXES.iter().any(|prefix| trimmed.starts_with(prefix)) {
            continue;
        }
        // Codex wraps a long title (a network host, a terminal id) onto the
        // rows below it; the title ends at its question mark.
        let mut title = trimmed.to_string();
        let mut header = index + 1;
        for next in &lines[index + 1..] {
            let next = next.trim();
            if title.ends_with('?') || next.is_empty() {
                break;
            }
            title.push(' ');
            title.push_str(next);
            header += 1;
        }
        return title.ends_with('?').then_some(CodexApprovalTitle {
            title,
            row: index,
            header,
        });
    }
    None
}

/// The labels Codex gives the rows of an approval's header above the command
/// (`build_header` in Codex's `codex-rs/tui/src/bottom_pane/approval_overlay.rs`,
/// <https://github.com/openai/codex/blob/main/codex-rs/tui/src/bottom_pane/approval_overlay.rs>).
/// Codex draws each as one paragraph, wrapped to the overlay's width, with a
/// blank row after it.
const CODEX_HEADER_LABELS: &[&str] =
    &["Thread: ", "Environment: ", "Reason: ", "Permission rule: "];

/// What a Codex approval guards, read from its header: the rows between its
/// title and its menu, which starts at row `menu`.
///
/// The labelled paragraphs at the top of the header are the text, each one's
/// wrapped rows rejoined with a space; the first unlabelled row (a command,
/// an edit's diff, a terminal's input) ends it. The title is the prompt, so
/// the gate has no other heading.
///
/// The command a command approval draws under the text (`$ ` and its lines)
/// is not reported: it cannot be read exactly. Codex leaves out of the row
/// every character it cannot draw, a tab or another control character, so
/// `rm -rf ./build<TAB>~` is drawn `$ rm -rf ./build~`; it wraps a long line
/// with nothing to mark the break; and a run of spaces can end a row while
/// drawing nothing. A person approves a tool by its command, and the screen
/// cannot show that a command read from it is the one Codex runs.
///
/// The command's text is drawn in the header and can itself draw a title
/// under the real one, so the title found nearest the menu is the overlay's
/// only when no other row above it reads as one. Codex keeps the overlay's
/// title on screen (a header too tall is cut at its end), so with a second
/// title on screen nothing is read.
fn codex_approval_context(
    lines: &[String],
    approval: &CodexApprovalTitle,
    menu: usize,
) -> PromptContext {
    let reads_as_title = |row: &String| {
        let row = row.trim();
        CODEX_APPROVAL_TITLE_PREFIXES.iter().any(|prefix| row.starts_with(prefix))
    };
    if lines[..approval.row].iter().any(reads_as_title) {
        return PromptContext::default();
    }
    let rows = lines.get(approval.header..menu).unwrap_or_default();
    let blank = |row: &String| row.trim().is_empty();
    let mut paragraphs = Vec::new();
    let mut at = 0;
    loop {
        while rows.get(at).is_some_and(blank) {
            at += 1;
        }
        let Some(row) = rows.get(at) else {
            break;
        };
        if !CODEX_HEADER_LABELS.iter().any(|label| row.trim().starts_with(label)) {
            break;
        }
        // A paragraph ends at a blank row, or at the row Codex draws where it
        // cut the header, which ends the header too.
        let end = rows[at..]
            .iter()
            .position(|row| blank(row) || is_codex_elision(row.trim()))
            .map_or(rows.len(), |gap| at + gap);
        paragraphs.push(rows[at..end].iter().map(|row| row.trim()).collect::<Vec<_>>().join(" "));
        at = end;
    }
    PromptContext {
        title: None,
        detail: (!paragraphs.is_empty()).then(|| paragraphs.join("\n")),
        command: None,
        step: None,
        prompt_kind: None,
    }
}

/// The row Codex draws in place of a header's last rows when the header is
/// taller than its space: `[… N lines] ctrl + o view all`
/// (`ListSelectionView::render` in Codex's
/// `codex-rs/tui/src/bottom_pane/list_selection_view.rs`).
fn is_codex_elision(text: &str) -> bool {
    text.starts_with("[… ") && text.contains(" lines]")
}

/// Claude Code `AskUserQuestion`: a header chip + prompt, an arrow-cursor option
/// list (`❯` on the selected option), and a `multiSelect` hint line. Free-form
/// via the auto-"Other" row. Faithful to the documented on-screen format.
fn recognize_claude(lines: &[String]) -> Option<RecognizedQuestion> {
    let multi_select =
        lines.iter().any(|l| l.contains("Space to select") || l.contains("multiple"));

    // Claude 2.1.220 leaves the submitted composer (`❯ <user prompt>`) above its
    // numbered AskUserQuestion picker. Evaluate every cursor row from the bottom
    // up instead of accepting the first `❯`; a composer candidate fails the
    // genuine-question invariants and scanning continues to the active picker.
    let cursor_rows = lines
        .iter()
        .enumerate()
        .filter_map(|(row, line)| line.trim_start().starts_with('❯').then_some(row))
        .collect::<Vec<_>>();

    for cursor_row in cursor_rows.into_iter().rev() {
        // Current Claude renders `❯ 1. Label` plus indented description rows.
        // Parse only numbered rows so descriptions do not become phantom
        // options and corrupt the arrow-count used by the answer driver.
        if parse_numbered_option(lines[cursor_row].trim_start(), '❯').is_some() {
            let start = lines[..cursor_row]
                .iter()
                .rposition(|line| {
                    let trimmed = line.trim();
                    is_chrome(trimmed) || is_horizontal_rule(trimmed)
                })
                .map_or(0, |row| row + 1);
            let end = lines
                .iter()
                .enumerate()
                .skip(cursor_row + 1)
                .find_map(|(row, line)| {
                    let trimmed = line.trim();
                    (is_chrome(trimmed) || is_horizontal_rule(trimmed)).then_some(row)
                })
                .unwrap_or(lines.len());
            // Claude 2.1.322 draws `[ ]` boxes on a multi-select picker, but its
            // footer says Enter selects, and the keys that check a box and
            // submit have not been captured, so the boxes do not change the
            // plan the driver has for this screen.
            let options = claude_numbered_options(lines, start, end);
            let first_option_row = options.first().map(|option| option.row);
            let prompt =
                first_option_row.and_then(|row| nearest_question_prompt(&lines[start..row]));
            if options.len() < 2 || !options.iter().any(|option| option.focused) {
                continue;
            }
            let Some(prompt) = prompt else {
                continue;
            };
            // A picker replaces the composer and is drawn by Claude Code
            // itself: under its own top rule or above its own key footer. A
            // numbered list the user submitted is neither, and the live
            // composer is still drawn below it.
            let framed = start > 0 && is_horizontal_rule(lines[start - 1].trim());
            let footed = lines[cursor_row + 1..].iter().any(|line| is_claude_dialog_footer(line));
            if !(framed || footed)
                || claude_composer_below(lines, end)
                || is_claude_transcript_row(&prompt)
            {
                continue;
            }
            let title = first_option_row.and_then(|row| claude_question_chip(&lines[..row]));
            return Some(RecognizedQuestion {
                agent: QuestionAgent::Claude,
                prompt,
                kind: RecognizedKind::Choice {
                    options,
                    multi_select,
                },
                gate: false,
                review_step: false,
                context: PromptContext {
                    title,
                    ..PromptContext::default()
                },
            });
        }

        // Older Claude layouts use an unnumbered contiguous run of indented /
        // cursor-marked option rows. Extend around this candidate while
        // tolerating surrounding chrome and blank rows.
        let is_option_row = |l: &str| {
            let stripped = l.trim_start();
            stripped.starts_with('❯')
                || (l.starts_with("  ")
                    && !stripped.is_empty()
                    && !stripped.ends_with('?')
                    && !is_chrome(stripped))
        };

        let mut start = cursor_row;
        while start > 0 && is_option_row(&lines[start - 1]) {
            start -= 1;
        }
        let mut end = cursor_row;
        while end + 1 < lines.len() && is_option_row(&lines[end + 1]) {
            end += 1;
        }
        // Claude Code's own composer is a `❯` row between two rules (its
        // wrapped lines indented under it), and the slash-command menu it
        // opens sits right under its lower rule. Neither is a question: a
        // prompt typed into the composer, or `/exit` typed to quit, are the
        // user's own keystrokes.
        if is_claude_composer_or_its_menu(lines, start, end) {
            continue;
        }

        let mut options = Vec::new();
        for (row, line) in lines.iter().enumerate().take(end + 1).skip(start) {
            let (focused, rest) = strip_cursor(line.trim_start(), '❯');
            let label = rest.trim().to_string();
            if label.is_empty() {
                continue;
            }
            options.push(RecognizedOption {
                row,
                label,
                focused,
                selected: focused,
                description: None,
                free_text: false,
                key: None,
            });
        }
        // A genuine Claude `AskUserQuestion` always presents at least two
        // options (the scripted choices plus the client's auto-added "Other").
        // This rejects a composer as a one-option question.
        if options.len() < 2 {
            continue;
        }

        // A question has a prompt above its options. Claude Code's start
        // screen is no question: its banner (the logo and the working
        // directory) above the prompt the user just submitted, wrapped
        // under its `❯`, reads as a prompt and two options otherwise.
        let Some(prompt) = nearest_question_prompt(&lines[..start]) else {
            continue;
        };
        if is_claude_banner(&prompt) {
            continue;
        }
        // Positive proof of a picker: the dialog's own key footer is the
        // first row under its options, and no live composer is drawn below
        // (a picker replaces it). A message the user submitted earlier
        // (`❯ <text>` with its wrapped rows indented under it) has neither,
        // and the turn's footer above it (`✻ Worked for 4s · done`) is
        // never a question.
        let footed = lines[end + 1..]
            .iter()
            .map(|line| line.trim())
            .find(|line| !line.is_empty())
            .is_some_and(is_claude_dialog_footer);
        // Or the dialog's own rule right above its question (a header ruled
        // off), which a transcript row never has.
        let framed = lines[..start]
            .iter()
            .rposition(|line| line.trim() == prompt)
            .and_then(|row| lines[..row].iter().rev().find(|line| !line.trim().is_empty()))
            .is_some_and(|line| is_horizontal_rule(line.trim()));
        if !(footed || framed)
            || claude_composer_below(lines, end)
            || is_claude_transcript_row(&prompt)
        {
            continue;
        }

        return Some(RecognizedQuestion {
            agent: QuestionAgent::Claude,
            prompt,
            kind: RecognizedKind::Choice {
                options,
                multi_select,
            },
            gate: false,
            review_step: false,
            context: PromptContext::default(),
        });
    }

    None
}

/// The numbered options of Claude's `AskUserQuestion` picker in the rows
/// `start..end`.
///
/// ```text
/// ❯ 1. [ ] Alpha            1. JWT (Recommended)     Counts   ┌ preview ┐
///          first               Stateless bearer tokens
///   4. [ ] Type something   3. Type something.
///      Submit
/// ```
///
/// An option's description is the rows under it that start at its label's
/// column; a row at any other column (the multi-select picker's `Submit`, a
/// preview pane) is not. Claude wraps a label too long for its row to the
/// same column, so the rest of such a label is read as its description. A
/// preview pane drawn on an option's own row, two or more columns right of
/// its label, is not the label. Claude adds the `Type something` row last,
/// for a typed answer. On a multi-select picker every option starts with a
/// box (`[ ]` empty, `[✔]` checked), which is its state and not its label; a
/// picker whose options do not all have one keeps its labels whole.
fn claude_numbered_options(lines: &[String], start: usize, end: usize) -> Vec<RecognizedOption> {
    // Each option: its row, focus, text after the number, and the rows of its
    // description.
    let mut parsed: Vec<(usize, bool, String, Vec<String>)> = Vec::new();
    // The column the last option's label starts at, while rows under it may
    // still be its description.
    let mut label_column: Option<usize> = None;
    for (row, line) in lines.iter().enumerate().take(end).skip(start) {
        let Some((focused, text)) = parse_numbered_option(line.trim_start(), '❯') else {
            let indent = line.chars().take_while(|c| c.is_whitespace()).count();
            let text = line.trim();
            match (label_column, parsed.last_mut()) {
                (Some(column), Some((.., description))) if !text.is_empty() && indent == column => {
                    description.push(text.to_string());
                }
                _ => label_column = None,
            }
            continue;
        };
        // The text is what follows the number, so it ends the row; a box
        // before the label moves the label four columns right.
        let at = line.trim_end().len() - text.len();
        let boxed = claude_option_box(claude_label_beside_preview(&text)).is_some();
        label_column = Some(line[..at].chars().count() + if boxed { 4 } else { 0 });
        parsed.push((row, focused, text, Vec::new()));
    }
    let texts: Vec<&str> =
        parsed.iter().map(|(_, _, text, _)| claude_label_beside_preview(text)).collect();
    let boxes: Option<Vec<(bool, &str)>> =
        texts.iter().map(|text| claude_option_box(text)).collect();
    let count = parsed.len();
    parsed
        .iter()
        .zip(&texts)
        .enumerate()
        .map(|(index, ((row, focused, _, description), text))| {
            let (checked, label) = match &boxes {
                Some(boxes) => (Some(boxes[index].0), boxes[index].1),
                None => (None, *text),
            };
            let label = label.trim().to_string();
            RecognizedOption {
                row: *row,
                free_text: index + 1 == count
                    && label.trim_end_matches('.') == CLAUDE_FREE_TEXT_LABEL,
                label,
                focused: *focused,
                selected: checked.unwrap_or(*focused),
                description: (!description.is_empty()).then(|| description.join("\n")),
                key: None,
            }
        })
        .collect()
}

/// The row Claude adds to its `AskUserQuestion` picker for a typed answer
/// (`Type something.` on 2.1.220, `Type something` on 2.1.322).
const CLAUDE_FREE_TEXT_LABEL: &str = "Type something";

/// An option's text without the preview pane Claude 2.1.322 draws on the
/// same row, two or more columns right of it (`Counts      ┌─────┐`).
fn claude_label_beside_preview(text: &str) -> &str {
    let mut from = 0;
    while let Some(gap) = text[from..].find("  ") {
        let at = from + gap;
        if text[at..].trim_start().starts_with(['┌', '│', '└']) {
            return text[..at].trim_end();
        }
        from = at + 1;
    }
    text
}

/// A multi-select option's box and the label after it: `[ ] Alpha` is
/// `(false, "Alpha")`, and a box with a check mark is checked. Any other
/// bracketed text is the label's own.
fn claude_option_box(text: &str) -> Option<(bool, &str)> {
    let rest = text.strip_prefix('[')?;
    let mut chars = rest.chars();
    let mark = chars.next()?;
    let label = chars.as_str().strip_prefix("] ")?;
    match mark {
        ' ' => Some((false, label)),
        '✔' | '✓' | '✗' | '×' | 'x' | 'X' | '■' | '☒' => Some((true, label)),
        _ => None,
    }
}

/// The marks Claude draws before a question's chip: unanswered, answered.
const CLAUDE_CHIP_MARKS: &[char] = &['☐', '☒', '✔', '✓', '□', '■'];

/// The title of Claude's `AskUserQuestion` picker above row `lines.len()`:
/// its question's header chip (` ☐ Auth`), the first row under the last rule.
/// A questionnaire draws one chip per question and a `Submit` chip
/// (`←  ☐ Auth  ☐ Store  ✔ Submit  →`) and marks the one asked only by its
/// colour, so it gives a title only with one question chip.
fn claude_question_chip(lines: &[String]) -> Option<String> {
    let rule = lines.iter().rposition(|line| is_horizontal_rule(line.trim()))?;
    let row = lines[rule + 1..].iter().find(|line| !line.trim().is_empty())?;
    let row = row.trim().trim_start_matches('←').trim_end_matches('→');
    let mut chips = Vec::new();
    for chip in row.split("  ").map(str::trim).filter(|chip| !chip.is_empty()) {
        let mut chars = chip.chars();
        let mark = chars.next()?;
        if !CLAUDE_CHIP_MARKS.contains(&mark) {
            return None;
        }
        let name = chars.as_str().strip_prefix(' ')?.trim();
        if name != "Submit" {
            chips.push(name);
        }
    }
    match chips[..] {
        [chip] if !chip.is_empty() => Some(chip.to_string()),
        _ => None,
    }
}

/// Whether the rows `start..=end` are Claude Code's composer (ruled above and
/// below, blank rows aside) or the menu under it (ruled above, with the
/// composer's `❯` row right above that rule).
fn is_claude_composer_or_its_menu(lines: &[String], start: usize, end: usize) -> bool {
    let non_blank = |row: &usize| !lines[*row].trim().is_empty();
    let Some(above) = (0..start).rev().find(non_blank) else {
        return false;
    };
    if !is_horizontal_rule(lines[above].trim()) {
        return false;
    }
    let ruled_below = (end + 1..lines.len())
        .find(non_blank)
        .is_some_and(|row| is_horizontal_rule(lines[row].trim()));
    let under_composer = (0..above)
        .rev()
        .find(non_blank)
        .is_some_and(|row| lines[row].trim_start().starts_with('❯'));
    ruled_below || under_composer
}

/// Whether `line` is the key footer Claude Code draws under one of its own
/// dialogs (`Enter to select · ↑/↓ to navigate · Esc to cancel`,
/// `Esc to cancel · Tab to amend`). The mode line under the composer
/// (`⏵⏵ bypass permissions on (shift+tab to cycle)`, `↓ to manage`) and the
/// working spinner's `esc to interrupt` are not.
fn is_claude_dialog_footer(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("enter to")
        || l.contains("esc to cancel")
        || l.contains("space to select")
        || l.contains("to navigate")
}

/// Whether a live Claude Code composer is drawn below row `end`: a `❯` row
/// whose nearest non-blank row above is a horizontal rule. Claude Code hides
/// the composer while one of its pickers is open, so options with a
/// composer under them are transcript, not a question.
fn claude_composer_below(lines: &[String], end: usize) -> bool {
    (end + 1..lines.len()).any(|row| {
        lines[row].trim_start().starts_with('❯')
            && lines[..row]
                .iter()
                .rev()
                .map(|line| line.trim())
                .find(|line| !line.is_empty())
                .is_some_and(is_horizontal_rule)
    })
}

/// The marks Claude Code starts its transcript rows with: the turn footer
/// and spinner (`✻ Worked for 4s · done`), a message or tool call (`⏺`,
/// `●`), a tool result or notice (`⎿`). No question prompt starts with one.
const CLAUDE_TRANSCRIPT_MARKS: &[char] = &['✻', '✶', '✳', '✢', '✽', '·', '⏺', '●', '⎿', '⏵', '›'];

/// Whether `prompt` is a Claude Code transcript row rather than a question:
/// it starts with a transcript mark, or it is a finished turn's footer
/// (`<verb> for <duration> · done <time>`). Public so a reader of parks
/// recorded before the picker branches required positive proof can tell a
/// recognizer false positive from a question.
pub fn is_claude_transcript_row(prompt: &str) -> bool {
    let prompt = prompt.trim_start();
    prompt.starts_with(CLAUDE_TRANSCRIPT_MARKS)
        || (prompt.contains(" for ") && prompt.contains(" · done"))
}

/// Gemini CLI `ask_user`: a prompt line and a `●`/`○` (selected/unselected)
/// radio option list, or a `[x]`/`[ ]` checkbox list for multi-select.
fn recognize_gemini(lines: &[String]) -> Option<RecognizedQuestion> {
    let mut options = Vec::new();
    let mut prompt = None;
    let mut multi_select = false;
    for (row, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some((focused, checked, label)) = parse_checkbox_option(trimmed) {
            multi_select = true;
            options.push(RecognizedOption {
                row,
                label,
                focused,
                selected: checked,
                description: None,
                free_text: false,
                key: None,
            });
        } else if let Some((selected, label)) = parse_radio_option(trimmed) {
            options.push(RecognizedOption {
                row,
                label,
                focused: selected,
                selected,
                description: None,
                free_text: false,
                key: None,
            });
        } else if trimmed.ends_with('?') && prompt.is_none() {
            prompt = Some(trimmed.to_string());
        }
    }
    if options.is_empty() {
        return None;
    }
    Some(RecognizedQuestion {
        agent: QuestionAgent::Gemini,
        prompt: prompt.unwrap_or_default(),
        kind: RecognizedKind::Choice {
            options,
            multi_select,
        },
        gate: false,
        review_step: false,
        context: PromptContext::default(),
    })
}

/// Qwen Code `ask_user_question`: the Claude `AskUserQuestion` picker rendered
/// inside a `╭─╮` box, with NUMBERED options (`❯ 1. Label`) and per-option
/// description sub-lines (verified against real qwen-code 0.14.5). We strip the
/// box border from each row, parse `❯`-cursor numbered options, and take the
/// last `?`-terminated line as the prompt. Description sub-lines (indented text
/// with no `N.` prefix) and the box chrome are ignored. Requires ≥2 options (the
/// scripted choices plus the auto-added "Type something…" Other) so the composer
/// and other single-line surfaces never false-match.
fn recognize_qwen(lines: &[String]) -> Option<RecognizedQuestion> {
    // Strip the surrounding box border (`│ … │`) so the inner content is exposed.
    let unboxed: Vec<String> =
        lines.iter().map(|l| l.trim().trim_matches('│').trim().to_string()).collect();

    let multi_select =
        unboxed.iter().any(|l| l.contains("Space to select") || l.contains("multiple"));

    let mut options = Vec::new();
    let mut prompt = None;
    for (row, line) in unboxed.iter().enumerate() {
        if let Some((focused, label)) = parse_numbered_option(line, '\u{276f}') {
            options.push(RecognizedOption {
                row,
                label,
                focused,
                selected: focused,
                description: None,
                free_text: false,
                key: None,
            });
        } else if line.ends_with('?') && !is_chrome(line) {
            prompt = Some(line.clone());
        }
    }
    if options.len() < 2 {
        return None;
    }
    Some(RecognizedQuestion {
        agent: QuestionAgent::Qwen,
        prompt: prompt.unwrap_or_default(),
        kind: RecognizedKind::Choice {
            options,
            multi_select,
        },
        gate: false,
        review_step: false,
        context: PromptContext::default(),
    })
}

/// Grok Build TUI `ask_user_question`: captured FIRST-HAND from grok 0.2.82
/// driven to its `ask_user_question` gate under a PTY (mock LLM scripted the
/// question). Grok DOES render an on-screen structured picker (contrary to the
/// earlier `NoNativeTuiSurface` verdict, which was unverified). The layout, in a
/// `┃`-gutter (U+2503 heavy vertical) side-bar box, is:
///
/// ```text
/// ┃  Which authentication method should I implement?
/// ┃
/// ┃  1 (○) JWT (Recommended)
/// ┃  2 (○) Sessions
/// ┃  z (○) Type your answer here
/// ┃  ↑/↓ navigate · y copy                         Enter:submit
/// ```
///
/// Each option is `<key> (<radio>) <label>`, where `<key>` is a single
/// navigation key (a digit for the scripted choices, `z` for the auto-added
/// free-form "Type your answer here"), `<radio>` is `○` (unselected) / `●`
/// (selected), and `<label>` is the visible option text (a "(Recommended)"
/// suffix stays part of the label). Focus is shown by BOLD SGR on the label
/// rather than a glyph change, and grok's default cursor is on the FIRST option;
/// the `↑/↓ navigate … Enter:submit` footer confirms arrow-key driving works, so
/// the generic arrow+Enter driver answers it. The prompt is the `?`-terminated
/// line at the top of the box.
///
/// We require ≥2 options (the scripted choices plus the free-form row) so the
/// composer / single-line surfaces never false-match. This is a genuine
/// structured choice list — recognized as a `Choice`, mirroring qwen/gemini.
fn recognize_grok(lines: &[String]) -> Option<RecognizedQuestion> {
    // Strip grok's `┃` (U+2503) side-bar gutter plus surrounding whitespace so the
    // inner content column is exposed (grok's gutter is a heavy vertical the
    // shared `strip_border` does not handle; it also renders as a separate column
    // with padding rather than an inline `│ … │` box border).
    let unboxed: Vec<String> = lines
        .iter()
        .map(|l| l.trim().trim_start_matches('\u{2503}').trim().to_string())
        .collect();

    let mut options = Vec::new();
    let mut prompt = None;
    for (row, line) in unboxed.iter().enumerate() {
        if let Some((key, label)) = parse_grok_option(line) {
            let focused = options.is_empty();
            options.push(RecognizedOption {
                row,
                free_text: false,
                label,
                focused,
                selected: false,
                description: None,
                key: Some(key.to_string()),
            });
        } else if line.ends_with('?') && !is_chrome(line) {
            // The prompt renders both as an "Ask …" status line and inside the
            // picker box; keep the LAST `?`-line above the options as the prompt.
            prompt = Some(line.clone());
        }
    }

    if options.len() < 2 {
        return None;
    }
    // Grok adds its typed-answer row last.
    if let Some(last) = options.last_mut().filter(|last| last.label == GROK_FREE_TEXT_LABEL) {
        last.free_text = true;
    }

    Some(RecognizedQuestion {
        agent: QuestionAgent::Grok,
        prompt: prompt.unwrap_or_default(),
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate: false,
        review_step: false,
        context: PromptContext::default(),
    })
}

/// ZCode `AskUserQuestion` (0.18.0, `packages/tui/src/app-question-panel.tsx`):
///
/// ```text
///  ┌─Question 1/1: Colour──────────────────────────┐
///  │ Which colour should the invented widget be?    │
///  │ > (*) Teal - An invented first option          │
///  │   ( ) Amber - An invented second option        │
///  │   ( ) Other - Type a custom answer             │
///  │ Enter answers, s skips, o edits Other, Esc declines │
///  └────────────────────────────────────────────────┘
/// ```
///
/// The focus cursor is `>`; a single-select row is `(*)`/`( )`, a multi-select
/// row `[x]`/`[ ]` (Space toggles, Enter reviews); each row is
/// `<label> - <description>`, and ZCode adds the `Other` row itself. The panel
/// shares terminal rows with the sidebar on a wide screen, so only the text
/// inside the box borders is read. Answering the last question (`n/n`) opens a
/// `Review answers` panel that one more Enter submits ([`RecognizedQuestion::review_step`]);
/// that panel, and the `Other:` text editor, are not questions.
fn recognize_zcode(lines: &[String]) -> Option<RecognizedQuestion> {
    let (title_row, current, total, header) =
        lines.iter().enumerate().rev().find_map(|(row, line)| {
            let title = line.split_once("Question ")?.1;
            let (position, header) = title.split_once(':')?;
            let (current, total) = position.split_once('/')?;
            // The header runs to the box's top border.
            let header = header.trim().trim_end_matches(['─', '┐']).trim();
            Some((
                row,
                current.trim().parse::<usize>().ok()?,
                total.trim().parse::<usize>().ok()?,
                (!header.is_empty()).then(|| header.to_string()),
            ))
        })?;
    if current == 0 || current > total {
        return None;
    }
    let mut prompt = None;
    let mut options = Vec::new();
    let mut multi_select = None;
    let mut footer = None;
    for (row, line) in lines.iter().enumerate().skip(title_row + 1) {
        if line.trim_start().starts_with('\u{2514}') {
            break;
        }
        // The text between the box's vertical borders.
        let Some(inner) = line.split('\u{2502}').nth(1) else {
            continue;
        };
        let inner = inner.trim();
        if inner.is_empty() {
            continue;
        }
        if inner.ends_with("Esc declines") {
            footer = Some(inner);
            break;
        }
        let (focused, rest) = match inner.strip_prefix('>') {
            Some(rest) => (true, rest.trim_start()),
            None => (false, inner),
        };
        let marker =
            ["(*)", "( )", "[x]", "[ ]"].into_iter().find(|marker| rest.starts_with(marker));
        match marker {
            Some(marker) => {
                let multi = marker.starts_with('[');
                if *multi_select.get_or_insert(multi) != multi {
                    return None;
                }
                let text = rest[marker.len()..].trim();
                let (label, description) = match text.split_once(" - ") {
                    Some((label, description)) => (label.trim(), Some(description.trim())),
                    None => (text, None),
                };
                if label.is_empty() {
                    return None;
                }
                options.push(RecognizedOption {
                    row,
                    label: label.to_string(),
                    focused,
                    selected: matches!(marker, "(*)" | "[x]"),
                    description: description
                        .filter(|description| !description.is_empty())
                        .map(str::to_string),
                    free_text: false,
                    key: None,
                });
            }
            None if options.is_empty() && prompt.is_none() => prompt = Some(inner.to_string()),
            None => return None,
        }
    }
    let footer = footer?;
    if options.len() < 2 || options.iter().filter(|o| o.focused).count() != 1 {
        return None;
    }
    // ZCode's own `Other` row, which its footer's `o edits Other` names, takes
    // a typed answer; it is the last row, after the question's options.
    if footer.contains(ZCODE_EDITS_OTHER) {
        if let Some(last) = options.last_mut().filter(|last| last.label == "Other") {
            last.free_text = true;
        }
    }
    Some(RecognizedQuestion {
        agent: QuestionAgent::Zcode,
        prompt: prompt.unwrap_or_default(),
        kind: RecognizedKind::Choice {
            options,
            multi_select: multi_select.unwrap_or(false),
        },
        gate: false,
        review_step: current == total,
        context: PromptContext {
            title: header,
            step: Some(PromptStep {
                index: current,
                count: total,
            }),
            ..PromptContext::default()
        },
    })
}

/// ZCode's footer hint for the key that edits its `Other` row's typed answer.
const ZCODE_EDITS_OTHER: &str = "o edits Other";

/// MiniMax Code's `ask_user` card (0.7.6, captured first-hand under a PTY at
/// 80x24 and 120x40; golden screens `minimax_code_{single,multi}_choice`):
///
/// ```text
/// ╭─ Ask ──────────────────────── 1 of 1 ─╮
/// │ Database                              │   header
/// │ Which database should the service use?│   question
/// │                                       │
/// │ › 1  PostgreSQL                       │   focused (single choice)
/// │   2  SQLite                           │
/// │   4  Other…                           │   free-text option
/// ├───────────────────────────────────────┤
/// │ ↑↓ move · 1-4 select · Enter send · … │   `Space toggle` when multi
/// ╰───────────────────────────────────────╯
/// ```
///
/// A multi-choice step renders `→ ○ 1  Login` (focus arrow, checkbox) and its
/// free-text row as `o  Other…`. Only the card is read: the welcome card's
/// `› …` tips and the echoed prompt above it are not options. The prompt is the
/// last text line above the first option (the header precedes it).
fn recognize_minimax_code(lines: &[String]) -> Option<RecognizedQuestion> {
    let top = lines.iter().rposition(|l| l.trim_start().starts_with("╭─ Ask"))?;
    let step = minimax_code_step(&lines[top]);
    let mut options = Vec::new();
    let mut text_above = Vec::new();
    let mut multi_select = false;
    let mut saw_hint = false;
    for (row, line) in lines.iter().enumerate().skip(top + 1) {
        // The card is indented two columns, which the shared `strip_border`
        // (a border in the first column) leaves on; drop the side borders here.
        let trimmed = line.trim();
        let content = trimmed
            .strip_prefix('│')
            .map(|inner| inner.strip_suffix('│').unwrap_or(inner))
            .unwrap_or(trimmed)
            .trim();
        if content.starts_with('╰') {
            break;
        }
        if content.starts_with('├') {
            continue;
        }
        if content.starts_with("↑↓") {
            saw_hint = true;
            multi_select = content.contains("Space toggle");
            continue;
        }
        if let Some((focused, checked, key, label)) = parse_minimax_code_option(content) {
            options.push(RecognizedOption {
                row,
                free_text: false,
                label,
                focused,
                selected: checked,
                description: None,
                key: Some(key),
            });
        } else if options.is_empty() && !content.is_empty() {
            text_above.push(content.to_string());
        }
    }
    if options.len() < 2 || !saw_hint {
        return None;
    }
    if !multi_select {
        // A radio list: the focused row is the selection.
        for option in &mut options {
            option.selected = option.focused;
        }
    }
    // MiniMax adds its `Other…` row last, for a typed answer.
    if let Some(last) = options.last_mut().filter(|last| last.label == MINIMAX_CODE_FREE_TEXT_LABEL)
    {
        last.free_text = true;
    }
    // The card's first row is the question's header, when a question row
    // follows it. A question wrapped over two rows without a header reads the
    // same, and its first row is taken for a header.
    let title = match &text_above[..] {
        [header, _, ..] => Some(header.clone()),
        _ => None,
    };
    Some(RecognizedQuestion {
        agent: QuestionAgent::MinimaxCode,
        prompt: text_above.last().cloned().unwrap_or_default(),
        kind: RecognizedKind::Choice {
            options,
            multi_select,
        },
        gate: false,
        // Enter on MiniMax Code's card submits it: there is no review panel.
        review_step: false,
        context: PromptContext {
            title,
            step,
            ..PromptContext::default()
        },
    })
}

/// The row MiniMax Code adds to its `Ask` card for a typed answer.
const MINIMAX_CODE_FREE_TEXT_LABEL: &str = "Other…";

/// The `i of n` at the right of MiniMax Code's `Ask` card's top border
/// (`╭─ Ask ──── 1 of 1 ─╮`).
fn minimax_code_step(border: &str) -> Option<PromptStep> {
    let words: Vec<&str> = border
        .split(|c: char| c.is_whitespace() || c == '─' || c == '╮')
        .filter(|word| !word.is_empty())
        .collect();
    let at = words.iter().rposition(|word| *word == "of")?;
    let index = words.get(at.checked_sub(1)?)?.parse().ok()?;
    let count = words.get(at + 1)?.parse().ok()?;
    (index >= 1 && index <= count).then_some(PromptStep { index, count })
}

/// Parse one option row of MiniMax Code's `Ask` card into (focused, checked,
/// key, label): `› 1  PostgreSQL`, `  2  SQLite`, `→ ○ 1  Login`, `● 2  Search`,
/// `o  Other…`. The key is a number (or `o` for the multi-choice free-text
/// row) followed by at least two spaces.
fn parse_minimax_code_option(content: &str) -> Option<(bool, bool, String, String)> {
    let mut rest = content;
    let mut focused = false;
    for cursor in ['›', '→'] {
        if let Some(r) = rest.strip_prefix(cursor) {
            focused = true;
            rest = r.trim_start();
        }
    }
    let mut checked = false;
    if let Some(r) = rest.strip_prefix('○') {
        rest = r.trim_start();
    } else if let Some(r) = rest.strip_prefix('●').or_else(|| rest.strip_prefix('◉')) {
        checked = true;
        rest = r.trim_start();
    }
    let key_end = rest.find("  ")?;
    let key = &rest[..key_end];
    let is_key = (!key.is_empty() && key.chars().all(|c| c.is_ascii_digit())) || key == "o";
    if !is_key {
        return None;
    }
    let label = rest[key_end..].trim();
    if label.is_empty() {
        return None;
    }
    Some((focused, checked, key.to_string(), label.to_string()))
}

/// Parse a grok picker option row `<key> (<radio>) <label>`, e.g.
/// `1 (○) JWT (Recommended)` or `z (○) Type your answer here`. Returns the key
/// and the label (with the leading key + radio marker stripped). The radio glyph is `○`
/// (unselected) or `●` (selected); the key is a single alphanumeric navigation
/// character followed by a space and a parenthesised radio.
/// The row grok adds to its picker for a typed answer.
const GROK_FREE_TEXT_LABEL: &str = "Type your answer here";

fn parse_grok_option(line: &str) -> Option<(char, String)> {
    let mut chars = line.char_indices();
    let (_, key) = chars.next()?;
    if !key.is_alphanumeric() {
        return None;
    }
    let rest = line[key.len_utf8()..].trim_start();
    // `(○)` or `(●)` immediately follows the key.
    let rest = rest.strip_prefix("(\u{25cb})").or_else(|| rest.strip_prefix("(\u{25cf})"))?;
    // Grok paints a scrollbar block (`█` U+2588, and the light shades `░▒▓`) in the
    // last column of the picker box; strip any trailing scrollbar glyphs +
    // whitespace so the label matches the scenario option label exactly.
    let label = rest
        .trim()
        .trim_end_matches(['\u{2588}', '\u{2591}', '\u{2592}', '\u{2593}', ' '])
        .trim()
        .to_string();
    if label.is_empty() {
        return None;
    }
    Some((key, label))
}

/// Generic on-screen approval / free-form prompt heuristic for the
/// tool-approval-gate agents (Copilot / Cursor / Amp), which have no structured
/// multi-option question tool. A confirmation prompt carries a `(Y)es/(N)o`
/// (or `[y/n]`) marker; a free-form input line ends with a bare `:`. This is a
/// deliberately conservative FALLBACK heuristic — a per-agent real golden
/// capture is tracked/pending — so it never claims a structured choice list
/// (returns `None` for those), and it is only consulted when the proxy's upfront
/// question signal (AHR-Event-Fusion) is unavailable.
fn recognize_approval_prompt(agent: QuestionAgent, lines: &[String]) -> Option<RecognizedQuestion> {
    // First, try Copilot's genuine tool-approval layout (captured first-hand from
    // github-copilot-cli 1.0.40 under a PTY): a boxed dialog whose title asks to
    // allow/run a tool and whose options are a NUMBERED list with a focus cursor,
    // e.g.
    //   ❯ 1. Yes
    //     2. Yes, and approve <tool> for the rest of the running session
    //     3. No, and tell Copilot what to do differently (Esc)
    // (the folder-trust variant uses the same numbered "1. Yes / 3. No (Esc)"
    // shape). The generic last-line y/N heuristic below never matches this, so
    // recognize the numbered-Yes approval explicitly. Only Copilot uses this shape.
    if agent == QuestionAgent::Copilot {
        // The folder-trust dialog shares the numbered shape but is not a gate,
        // so it is recognized first.
        if let Some(question) = recognize_copilot_folder_trust(lines) {
            return Some(question);
        }
        if let Some(prompt) = recognize_copilot_numbered_approval(lines) {
            return Some(RecognizedQuestion {
                agent,
                prompt,
                kind: RecognizedKind::Confirmation,
                gate: true,
                review_step: false,
                context: PromptContext::default(),
            });
        }
    }

    // Generic fallback: the prompt is the last non-empty line (these agents print
    // inline at cursor). A confirmation prompt carries a `(Y)es/(N)o` (or `[y/n]`)
    // marker; a free-form input line ends with a bare `:`.
    let line = lines.iter().rev().find(|l| !l.trim().is_empty())?;
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains("(Y)es/(N)o") || lower.contains("[y/n]") || lower.contains("(y/n)") {
        Some(RecognizedQuestion {
            agent,
            prompt: trimmed.to_string(),
            kind: RecognizedKind::Confirmation,
            gate: true,
            review_step: false,
            context: PromptContext::default(),
        })
    } else if trimmed.ends_with(':') {
        Some(RecognizedQuestion {
            agent,
            prompt: trimmed.to_string(),
            kind: RecognizedKind::FreeForm,
            gate: true,
            review_step: false,
            context: PromptContext::default(),
        })
    } else {
        None
    }
}

/// The heading of Claude Code's folder-trust dialog (2.1.322).
const CLAUDE_FOLDER_TRUST_HEADING: &str = "Accessing workspace:";

/// Recognize Claude Code's folder-trust dialog: the `Accessing workspace:`
/// heading, the folder it names, a question paragraph, and an unnumbered option
/// list with one `❯`-focused row above the `Enter to confirm` hint.
///
/// It is a dialog, not a permission gate: no operation is pending, and
/// answering it decides only whether Claude Code starts in this folder
/// (`specs/Agent-Question-Automation.md` § "Answering a permission gate"). The
/// whole of it is read (AQA-AREQ4): the heading is the title, the rows between
/// the heading and the question are the detail, the first paragraph with a `?`
/// is the prompt, and every option keeps Claude Code's wording and order.
/// Anything short of that layout, including an option list with no single
/// focused row, is not this dialog.
fn recognize_claude_folder_trust(lines: &[String]) -> Option<RecognizedQuestion> {
    let rows: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
    let heading = rows.iter().rposition(|row| *row == CLAUDE_FOLDER_TRUST_HEADING)?;

    let paragraphs = paragraph_ranges(&rows, heading + 1, rows.len());

    let question = paragraphs
        .iter()
        .position(|&(start, end)| rows[start..end].iter().any(|row| row.contains('?')))?;
    let (question_start, question_end) = paragraphs[question];
    let prompt = rows[question_start..question_end].join(" ");
    let detail = joined_rows(
        paragraphs[..question]
            .iter()
            .flat_map(|&(start, end)| rows[start..end].iter().copied()),
    );

    // The option list: the paragraph below the question holding the focused
    // row, followed by the confirmation hint.
    let options_index = question
        + 1
        + paragraphs[question + 1..]
            .iter()
            .position(|&(start, end)| rows[start..end].iter().any(|row| row.starts_with('❯')))?;
    let (options_start, options_end) = paragraphs[options_index];
    let (hint_start, _) = *paragraphs.get(options_index + 1)?;
    if !is_chrome(rows[hint_start]) {
        return None;
    }
    let options: Vec<RecognizedOption> = (options_start..options_end)
        .map(|row| {
            let focused = rows[row].starts_with('❯');
            RecognizedOption {
                row,
                label: rows[row].trim_start_matches('❯').trim().to_string(),
                focused,
                selected: focused,
                description: None,
                free_text: false,
                key: None,
            }
        })
        .collect();
    if options.len() < 2
        || options.iter().filter(|option| option.focused).count() != 1
        || options.iter().any(|option| option.label.is_empty())
    {
        return None;
    }

    Some(RecognizedQuestion {
        agent: QuestionAgent::Claude,
        prompt,
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate: false,
        review_step: false,
        context: PromptContext {
            title: Some(CLAUDE_FOLDER_TRUST_HEADING.to_string()),
            detail,
            prompt_kind: Some(PromptKind::Dialog),
            ..PromptContext::default()
        },
    })
}

/// The question GitHub Copilot CLI asks in its "Confirm folder trust" dialog.
const COPILOT_FOLDER_TRUST_QUESTION: &str = "Do you trust the files in this folder?";

/// Recognize GitHub Copilot CLI's folder-trust dialog (captured from 1.0.40 in a
/// folder it had not seen): a boxed "Confirm folder trust" dialog whose question
/// is [`COPILOT_FOLDER_TRUST_QUESTION`], above a numbered `❯` menu
///   ❯ 1. Yes
///     2. Yes, and remember this folder for future sessions
///     3. No (Esc)
///
/// It asks whether to trust the working folder before any operation is pending,
/// so it is a dialog, not a permission gate: a gate is an approval the agent
/// waits on before it runs an operation (`specs/Agent-Question-Automation.md`
/// § "Answering a permission gate"). Its options are kept as Copilot words them
/// so the browser can show the dialog whole (AQA-AREQ4).
fn recognize_copilot_folder_trust(lines: &[String]) -> Option<RecognizedQuestion> {
    let rows: Vec<String> =
        lines.iter().map(|line| strip_border(line.trim()).trim().to_string()).collect();
    let question = rows.iter().rposition(|row| row == COPILOT_FOLDER_TRUST_QUESTION)?;
    let mut options: Vec<RecognizedOption> = Vec::new();
    for (row, text) in rows.iter().enumerate().skip(question + 1) {
        if text.is_empty() && options.is_empty() {
            continue;
        }
        let Some((focused, label)) = parse_numbered_option(text, '❯') else {
            break;
        };
        options.push(RecognizedOption {
            row,
            label,
            focused,
            selected: focused,
            description: None,
            free_text: false,
            key: None,
        });
    }
    if options.len() < 2 || options.iter().filter(|option| option.focused).count() != 1 {
        return None;
    }
    Some(RecognizedQuestion {
        agent: QuestionAgent::Copilot,
        prompt: COPILOT_FOLDER_TRUST_QUESTION.to_string(),
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate: false,
        review_step: false,
        context: PromptContext {
            prompt_kind: Some(PromptKind::Dialog),
            ..PromptContext::default()
        },
    })
}

/// Recognize GitHub Copilot CLI's numbered tool-approval dialog.
///
/// Copilot renders approvals as a numbered option list where the FIRST (focused)
/// option is an affirmative "Yes"/"Allow" and a later option is a "No" (often
/// tagged `(Esc)`). We accept the layout when we find a numbered `1.`/`❯ 1.`
/// affirmative option AND (a numbered "No"/"don't" option OR an approval-intent
/// prompt line above the options). Returns the prompt line (the dialog title /
/// the pending action) so the caller can carry it as evidence.
fn recognize_copilot_numbered_approval(lines: &[String]) -> Option<String> {
    let numbered = |line: &str| -> Option<(u32, String)> {
        let t = line.trim_start_matches('❯').trim();
        let mut chars = t.char_indices();
        let (_, first) = chars.next()?;
        if !first.is_ascii_digit() {
            return None;
        }
        let mut idx = 1;
        for (i, c) in t.char_indices().skip(1) {
            if c.is_ascii_digit() {
                idx = i + 1;
            } else {
                break;
            }
        }
        let n: u32 = t[..idx].parse().ok()?;
        let rest = t[idx..].strip_prefix('.').or_else(|| t[idx..].strip_prefix(')'))?;
        let label = rest.trim().to_string();
        if label.is_empty() {
            return None;
        }
        Some((n, label))
    };

    let mut has_affirmative = false;
    let mut has_negative = false;
    let mut first_option_line: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        if let Some((_, label)) = numbered(line) {
            let ll = label.to_ascii_lowercase();
            if ll.starts_with("yes") || ll.starts_with("allow") || ll.starts_with("approve") {
                has_affirmative = true;
                first_option_line.get_or_insert(i);
            }
            if ll.starts_with("no") || ll.contains("don't") || ll.contains("do not") {
                has_negative = true;
            }
        }
    }
    if !has_affirmative {
        return None;
    }

    // Find the prompt among the lines ABOVE the first option (the dialog title /
    // pending action). PREFER a line carrying approval-intent ("Allow …?", "run",
    // "permission", "trust") — the boxed title — over an incidental line such as
    // the raw command being run (which also sits directly above the option list).
    // Fall back to the nearest non-chrome line, then to a generic approval label if
    // a negative option confirms it is a yes/no approval (not a mid-list selection).
    if let Some(opt_idx) = first_option_line {
        let candidates: Vec<String> = lines[..opt_idx]
            .iter()
            .rev()
            .filter_map(|line| {
                let t = line.trim();
                if t.is_empty() || is_chrome(t) || numbered(t).is_some() {
                    return None;
                }
                if t.chars().all(|c| "╭╮╰╯│─ ".contains(c)) {
                    return None;
                }
                let cleaned = t.trim_matches(|c| "│╭╮╰╯─ ".contains(c)).trim();
                if cleaned.is_empty() {
                    return None;
                }
                Some(cleaned.to_string())
            })
            .collect();
        // First choice: a line expressing approval intent (the dialog title).
        if let Some(intent) = candidates.iter().find(|c| {
            let l = c.to_ascii_lowercase();
            l.contains("allow")
                || l.contains("permission")
                || l.contains("run ")
                || l.contains("trust")
                || l.ends_with('?')
        }) {
            return Some(intent.clone());
        }
        // Fall back to the nearest such line.
        if let Some(first) = candidates.into_iter().next() {
            return Some(first);
        }
    }
    if has_negative {
        return Some("Copilot tool-approval prompt".to_string());
    }
    None
}

/// Recognize OpenCode's "△ Permission required" tool-approval dialog.
///
/// Captured first-hand from opencode 1.14.31 under a PTY: a boxed dialog with a
/// section label naming the pending action (`# Shell command`), the command, and
/// a HORIZONTAL button row followed by its key hint:
///
/// ```text
///   Allow once   Allow always   Reject      ⇆ select  enter confirm
/// ```
///
/// The dialog needs its title AND a button row with an allowing and a refusing
/// button: the title alone could be help text, the buttons alone a settings
/// screen. The buttons become the options, in their order and wording. The
/// focused button is drawn by colour only, which the text of the screen does not
/// carry, so the first button is reported as focused: every new dialog starts on
/// it ("Allow once"). The driver moves from it with Left / Right, and OpenCode's
/// row wraps around at both ends, so a focus someone moved at the terminal before
/// the answer arrives shifts the driven button by as much.
fn recognize_opencode_permission_prompt(lines: &[String]) -> Option<RecognizedQuestion> {
    let lower = lines.join("\n").to_ascii_lowercase();
    let has_title = lower.contains("permission required")
        || lower.contains("permission requested")
        || lower.contains("requires permission");
    if !has_title {
        return None;
    }

    let (row, buttons) = lines.iter().enumerate().find_map(|(row, line)| {
        let buttons = opencode_button_row(line);
        let allows = buttons.iter().any(|b| b.to_ascii_lowercase().starts_with("allow"));
        let refuses = buttons.iter().any(|b| {
            let b = b.to_ascii_lowercase();
            b.starts_with("reject") || b.starts_with("deny")
        });
        (allows && refuses).then_some((row, buttons))
    })?;

    // Prefer the section label naming the pending action (e.g. "# Shell command",
    // "# Edit file"), which opencode prints between the title and the buttons.
    let prompt = lines
        .iter()
        .find_map(|line| {
            let cleaned = line.trim().trim_matches(|c| "│╭╮╰╯─┃┏┓┗┛━ ".contains(c)).trim();
            cleaned.strip_prefix('#').map(str::trim).filter(|label| !label.is_empty())
        })
        .unwrap_or("Permission required")
        .to_string();

    let options = buttons
        .into_iter()
        .enumerate()
        .map(|(index, label)| RecognizedOption {
            row,
            label,
            focused: index == 0,
            selected: index == 0,
            description: None,
            free_text: false,
            key: None,
        })
        .collect();
    Some(RecognizedQuestion {
        agent: QuestionAgent::OpenCode,
        prompt,
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate: true,
        review_step: false,
        context: PromptContext::default(),
    })
}

/// OpenCode's permission dialog when its buttons are not one row of text (under
/// 80 columns OpenCode stacks the dialog's footer, `flexDirection: column`), seen
/// as the yes/no it stands for: its title and an allowing and a refusing button
/// anywhere on screen. [`drive`] answers it with keys the dialog takes: Enter on
/// the default "Allow once" for a yes, Left (to "Reject") and Enter for a no.
fn recognize_opencode_permission_confirmation(lines: &[String]) -> Option<RecognizedQuestion> {
    let lower = lines.join("\n").to_ascii_lowercase();
    let has_title = lower.contains("permission required")
        || lower.contains("permission requested")
        || lower.contains("requires permission");
    let has_allow = lower.contains("allow");
    let has_reject = lower.contains("reject") || lower.contains("deny");
    if !(has_title && has_allow && has_reject) {
        return None;
    }
    let prompt = lines
        .iter()
        .find_map(|line| {
            let cleaned = line.trim().trim_matches(|c| "│╭╮╰╯─┃┏┓┗┛━ ".contains(c)).trim();
            cleaned.strip_prefix('#').map(str::trim).filter(|label| !label.is_empty())
        })
        .unwrap_or("Permission required")
        .to_string();
    Some(RecognizedQuestion {
        agent: QuestionAgent::OpenCode,
        prompt,
        kind: RecognizedKind::Confirmation,
        gate: true,
        review_step: false,
        context: PromptContext::default(),
    })
}

/// The buttons of an OpenCode button row: the runs of text separated by two or
/// more spaces, up to the key hint (`⇆ select  enter confirm`).
fn opencode_button_row(line: &str) -> Vec<String> {
    let line = line.trim().trim_matches(|c| "│╭╮╰╯─┃┏┓┗┛━".contains(c));
    line.split("  ")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .take_while(|part| {
            !part.starts_with('⇆') && !part.to_ascii_lowercase().starts_with("enter")
        })
        .map(str::to_string)
        .collect()
}

/// Recognize goose-cli's interactive tool-confirmation (approval) dialog.
///
/// Under a gating `GOOSE_MODE` (`approve` / `smart_approve`), goose-cli renders a
/// cliclack `select` prompt before running a tool it does not auto-approve. The
/// on-screen strings (captured first-hand from the goose 1.28.0 binary —
/// goose-cli's tool-confirmation UI) are:
///   - the question line "Goose would like to call the above tool, do you allow?"
///     (or the shorter "Do you allow this tool call?"), and
///   - a vertical option list "Allow" / "Deny" / "Cancel" / "Always Allow", each
///     with a hint ("Allow the tool call once", "Deny the tool call", "Cancel the
///     AI response and tool call", "Always allow the tool call"). Later goose-cli
///     draws "Always Allow" second (`crates/goose-cli/src/session/mod.rs`,
///     `prompt_tool_confirmation`).
///
/// The dialog needs the goose question line AND a select (`●` on the focused
/// item, `○` on the others) offering "Allow" and "Deny", so an incidental "Allow"
/// in help text never matches. The items become the options, in the order goose
/// drew them, so each is driven by where it is on screen. The question line is
/// the prompt.
fn recognize_goose_tool_confirmation(lines: &[String]) -> Option<RecognizedQuestion> {
    let lower = lines.join("\n").to_ascii_lowercase();

    // Goose's tool-confirmation question line (either phrasing).
    let has_question = lower.contains("would like to call the above tool")
        || lower.contains("do you allow this tool call");
    if !has_question {
        return None;
    }

    // The select's items: `●` marks the focused one, `○` the others. cliclack
    // adds the focused item's hint after its label in parentheses; goose's labels
    // carry none, so a parenthesis starts the hint, wrapped or not.
    let options: Vec<RecognizedOption> = lines
        .iter()
        .enumerate()
        .filter_map(|(row, line)| {
            let item = line.trim().trim_start_matches(|c| "│┃".contains(c)).trim_start();
            let (focused, label) = if let Some(rest) = item.strip_prefix('●') {
                (true, rest)
            } else {
                (false, item.strip_prefix('○')?)
            };
            let label = label.trim();
            let label = label.find(" (").map_or(label, |hint| label[..hint].trim());
            (!label.is_empty()).then(|| RecognizedOption {
                row,
                label: label.to_string(),
                focused,
                selected: focused,
                description: None,
                free_text: false,
                key: None,
            })
        })
        .collect();

    // A gate offers an allowing and a refusing item; anything else on a screen
    // that merely quotes goose's question is not its dialog.
    let has = |word: &str| options.iter().any(|o| o.label.eq_ignore_ascii_case(word));
    if !has("Allow") || !has("Deny") || options.iter().filter(|o| o.focused).count() != 1 {
        return None;
    }

    // Prefer the explicit question line as the carried prompt.
    let prompt = lines
        .iter()
        .find_map(|line| {
            let cleaned = line.trim();
            let lower = cleaned.to_ascii_lowercase();
            (lower.contains("would like to call the above tool")
                || lower.contains("do you allow this tool call"))
            .then(|| cleaned.trim_matches(|c| "│╭╮╰╯─┃┏┓┗┛━◇◆●○◍◐> ".contains(c)).trim())
            .filter(|prompt| !prompt.is_empty())
        })
        .unwrap_or("Goose would like to call the above tool, do you allow?")
        .to_string();

    Some(RecognizedQuestion {
        agent: QuestionAgent::Goose,
        prompt,
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate: true,
        review_step: false,
        context: PromptContext::default(),
    })
}

/// Recognize Amp's native "Approval Required" tool-permission dialog.
///
/// Captured first-hand from amp-cli 0.0.1782120930-g64087b driven to its
/// permission `ask` gate (crates/amp-poc-backend). Amp renders a `╭─ Approval
/// Required ─╮` box containing the tool + command, an optional "Matches …" rule
/// line, then a VERTICAL option list whose focused row is prefixed with the
/// triangular-bullet focus marker `‣` (U+2023):
///
/// ```text
/// ╭─ Approval Required ──────────────────────────────╮
/// │ Bash:                                            │
/// │   touch /tmp/amp-poc/marker                      │
/// │ Matches user permissions rule 0: ask Bash        │
/// │ ‣ Allow Once                                     │
/// │   Reject with feedback                           │
/// │   Allow All for This Session                     │
/// │   Allow All for Every Session                    │
/// ╰──────────────────────────────────────────────────╯
/// ```
///
/// We require the box title AND at least an "Allow …" option to avoid matching
/// incidental text, then return the options as a single-select `Choice` (focus
/// on the `‣` row) so the answer can select "Allow Once" by label.
fn recognize_amp_approval(lines: &[String]) -> Option<RecognizedQuestion> {
    // De-chrome each line: strip the box border glyphs / padding so the option
    // text and the `‣` focus marker are at the front.
    let cleaned: Vec<String> = lines
        .iter()
        .map(|l| l.trim().trim_matches(|c| "│╭╮╰╯─┃┏┓┗┛━".contains(c)).trim().to_string())
        .collect();

    let has_title = cleaned.iter().any(|l| l.eq_ignore_ascii_case("Approval Required"));
    if !has_title {
        return None;
    }

    // Amp's fixed option labels for a tool-approval gate. The focused row carries
    // the `‣` (U+2023) marker; unfocused rows are indented plain text.
    const KNOWN: [&str; 4] = [
        "Allow Once",
        "Reject with feedback",
        "Allow All for This Session",
        "Allow All for Every Session",
    ];
    let is_option = |label: &str| KNOWN.iter().any(|k| label.eq_ignore_ascii_case(k));

    let mut options = Vec::new();
    for (row, line) in cleaned.iter().enumerate() {
        let (focused, rest) = strip_cursor(line, '‣');
        let label = rest.trim().to_string();
        if is_option(&label) {
            options.push(RecognizedOption {
                row,
                label,
                focused,
                selected: focused,
                description: None,
                free_text: false,
                key: None,
            });
        }
    }
    // A genuine approval gate presents at least the affirmative + a reject option.
    if options.len() < 2 || !options.iter().any(|o| o.label.eq_ignore_ascii_case("Allow Once")) {
        return None;
    }

    // The rows between the dialog's title and its first option, with only the
    // box's sides removed: a command's own edge characters are its text. A
    // first option above the last title is a stale dialog, and reads nothing.
    let title_row = cleaned.iter().rposition(|l| l.eq_ignore_ascii_case("Approval Required"))?;
    let first_option = options[0].row;
    let rows: Vec<&str> = lines
        .get(title_row + 1..first_option)
        .unwrap_or_default()
        .iter()
        .map(|row| row.trim_end())
        .collect();
    let context = amp_context(&rows);

    Some(RecognizedQuestion {
        agent: QuestionAgent::Amp,
        prompt: "Approval Required".to_string(),
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate: true,
        review_step: false,
        context,
    })
}

/// The heading, command and text of Amp's approval dialog, from `rows`, the
/// de-chromed rows between its title and its first option:
///
/// ```text
/// Bash:
///   touch /tmp/amp-poc/marker
///
/// Matches user permissions rule 0: ask Bash
/// ```
///
/// The tool line (`Bash:`) is the heading, at the box's margin. The command
/// is the block Amp indents under it, one row per line with its relative
/// indentation kept and blank rows between its lines included; the first row
/// back at the margin ends it. That row and the rest are the text: the rule
/// that asked (`Matches user permissions rule …`), wrapped or not, with or
/// without a blank row before it. Without a tool line every row is text.
///
/// A command row too long for the box is taken to wrap inside the indented
/// block, keeping its indentation; no capture shows one yet. Wrapped to the
/// margin instead, its tail would read as text.
fn amp_context(rows: &[&str]) -> PromptContext {
    let Some(heading) = rows.iter().position(|row| !row.trim().is_empty()) else {
        return PromptContext::default();
    };
    let tool = rows[heading]
        .trim()
        .strip_suffix(':')
        .filter(|tool| !tool.is_empty() && !tool.contains(char::is_whitespace));
    let Some(tool) = tool else {
        return PromptContext {
            detail: joined_rows(rows.iter().copied()),
            ..PromptContext::default()
        };
    };
    let body = &rows[heading + 1..];
    let indent = |row: &str| row.chars().take_while(|c| c.is_whitespace()).count();
    let indented = |row: &str| !row.trim().is_empty() && indent(row) > 0;
    let end = body
        .iter()
        .position(|row| !row.trim().is_empty() && !indented(row))
        .unwrap_or(body.len());
    let block = &body[..end];
    let command = match (
        block.iter().position(|row| indented(row)),
        block.iter().rposition(|row| indented(row)),
    ) {
        (Some(first), Some(last)) => {
            let lines = &block[first..=last];
            let margin = lines
                .iter()
                .filter(|row| indented(row))
                .map(|row| indent(row))
                .min()
                .unwrap_or(0);
            Some(
                lines
                    .iter()
                    .map(|row| {
                        row.char_indices().nth(margin).map_or("", |(at, _)| &row[at..]).trim_end()
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        }
        _ => None,
    };
    PromptContext {
        title: Some(tool.to_string()),
        command,
        detail: joined_rows(body[end..].iter().copied()),
        step: None,
        prompt_kind: None,
    }
}

/// Recognize Cursor CLI's native shell-command approval dialog.
///
/// Captured FIRST-HAND from cursor-cli 2026.04.08-a41fba1 driven to its
/// `permissionsService.shouldBlockShellCommand` gate inside a real terminal
/// (tmux) against the cursor_proto mock over the connect-redirected loopback
/// MITM. When cursor is launched WITHOUT `approvalMode: unrestricted` / a
/// `Shell(*)` allowlist and the scenario emits the shell tool with
/// `skip_approval: false`, cursor's Ink TUI renders a boxed dialog:
///
/// ```text
/// ┌──────────────────────────────────────────────────────────┐
/// │ Run this command?                                        │
/// │ Not in allowlist: printf '…' > 'm12_marker.txt'; …       │
/// │  → Run (once) (y)                                        │
/// │    Add Shell(printf '…') to allowlist? (tab)             │
/// │    Auto-run everything (shift+tab)                       │
/// │    Skip (esc or n)                                       │
/// └──────────────────────────────────────────────────────────┘
/// ```
///
/// We require the title line `Run this command?` AND the affirmative `Run (once)`
/// option AND the negative `Skip` option (so incidental text never matches), then
/// return the options as a single-select `Choice` (focus on the `→` row) so the
/// answer can select "Run (once)" (allow-once) by label. The focused first option
/// is also directly answerable by the `(y)` hotkey, but modelling it as a Choice
/// keeps it uniform with the other structured-approval agents (amp/grok).
fn recognize_cursor_approval(lines: &[String]) -> Option<RecognizedQuestion> {
    // De-chrome each line: strip the box border glyphs / padding so the option
    // text and the `→` focus marker are at the front.
    let cleaned: Vec<String> = lines
        .iter()
        .map(|l| l.trim().trim_matches(|c| "│╭╮╰╯─┃┏┓┗┛━┌┐└┘".contains(c)).trim().to_string())
        .collect();

    let has_title = cleaned.iter().any(|l| l.eq_ignore_ascii_case("Run this command?"));
    if !has_title {
        return None;
    }

    // Each option starts its row with one of these. The labels are kept as the
    // dialog shows them: the allowlist option names the command it would allow
    // ("Add Shell(printf …) to allowlist?").
    const STARTS: [&str; 4] = ["Run (once)", "Add Shell(", "Auto-run everything", "Skip"];

    let mut options: Vec<RecognizedOption> = Vec::new();
    // Whether the last option's label wrapped onto the next row: the allowlist
    // option's ends with "to allowlist?", the others fit on one row.
    let mut continues = false;
    for (row, line) in cleaned.iter().enumerate() {
        let (focused, rest) = strip_cursor(line, '→');
        let text = rest.trim();
        if STARTS.iter().any(|start| text.starts_with(start)) {
            continues = text.starts_with("Add Shell(") && !text.contains("to allowlist?");
            options.push(RecognizedOption {
                row,
                label: text.to_string(),
                focused,
                selected: focused,
                description: None,
                free_text: false,
                key: None,
            });
        } else if continues && !text.is_empty() {
            // A continuation row of a wrapped label: rejoin it, and fold a focus
            // drawn on it into the option.
            let last = options.last_mut()?;
            last.label = format!("{} {text}", last.label);
            last.focused |= focused;
            last.selected |= focused;
            continues = !text.contains("to allowlist?");
        }
    }
    for option in &mut options {
        option.label = cursor_option_label(&option.label);
    }

    // A genuine approval gate presents at least the affirmative + a reject option.
    let has_run = options.iter().any(|o| o.label == "Run (once)");
    let has_skip = options.iter().any(|o| o.label == "Skip");
    if !has_run || !has_skip {
        return None;
    }

    // The dialog's text is the line between its question and its options
    // ("Not in allowlist: …"), and the question is its only heading. The box
    // Cursor draws above the dialog is not read as its command: the captured
    // box does not show the whole command, and a dialog drawn without one
    // sits under the box of the command before it.
    let title_row = cleaned.iter().rposition(|l| l.eq_ignore_ascii_case("Run this command?"))?;
    let first_option = options[0].row;
    let context = PromptContext {
        title: None,
        detail: joined_rows(
            cleaned
                .get(title_row + 1..first_option)
                .unwrap_or_default()
                .iter()
                .map(String::as_str),
        ),
        command: None,
        step: None,
        prompt_kind: None,
    };

    Some(RecognizedQuestion {
        agent: QuestionAgent::Cursor,
        prompt: "Run this command?".to_string(),
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate: true,
        review_step: false,
        context,
    })
}

/// A Cursor approval option's label without the key hint Cursor draws after
/// it: `Run (once) (y)` → `Run (once)`, `Skip (esc or n)` → `Skip`. The hint is
/// the last parenthetical, and only these keys appear in one.
fn cursor_option_label(text: &str) -> String {
    const HINTS: [&str; 4] = ["(y)", "(tab)", "(shift+tab)", "(esc or n)"];
    let text = text.trim();
    HINTS
        .iter()
        .find_map(|hint| text.strip_suffix(hint))
        .map_or(text, str::trim_end)
        .to_string()
}

// ------------------------------------------------------------------------
// Line-parsing helpers shared by the recognizers.
// ------------------------------------------------------------------------

/// Parse a numbered option line of the form `<cursor> N. Label` or `  N. Label`,
/// where `cursor` is the agent's selection marker. Returns `(selected, label)`.
fn parse_numbered_option(line: &str, cursor: char) -> Option<(bool, String)> {
    let (selected, rest) = strip_cursor(line, cursor);
    let rest = rest.trim_start();
    // Require `N.` or `N)` at the start.
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if !first.is_ascii_digit() {
        return None;
    }
    // consume remaining digits
    let mut idx = 1;
    for (i, c) in rest.char_indices().skip(1) {
        if c.is_ascii_digit() {
            idx = i + 1;
        } else {
            break;
        }
    }
    let after = &rest[idx..];
    let after = after.strip_prefix('.').or_else(|| after.strip_prefix(')'))?;
    let label = after.trim().to_string();
    if label.is_empty() {
        return None;
    }
    Some((selected, label))
}

/// Parse a radio option `● Label` (selected) / `○ Label` (unselected).
fn parse_radio_option(line: &str) -> Option<(bool, String)> {
    if let Some(rest) = line.strip_prefix('●') {
        return Some((true, rest.trim().to_string())).filter(|(_, l)| !l.is_empty());
    }
    if let Some(rest) = line.strip_prefix('○') {
        return Some((false, rest.trim().to_string())).filter(|(_, l)| !l.is_empty());
    }
    None
}

/// Parse a checkbox option `[x] Label` (checked) / `[ ] Label` (unchecked),
/// optionally with a leading `❯` focus cursor. Returns `(focused, checked, label)`.
fn parse_checkbox_option(line: &str) -> Option<(bool, bool, String)> {
    let focused = line.starts_with('❯');
    let line = line.trim_start_matches('❯').trim_start();
    if let Some(rest) = line.strip_prefix("[x]").or_else(|| line.strip_prefix("[X]")) {
        let label = rest.trim().to_string();
        return if label.is_empty() {
            None
        } else {
            Some((focused, true, label))
        };
    }
    if let Some(rest) = line.strip_prefix("[ ]") {
        let label = rest.trim().to_string();
        return if label.is_empty() {
            None
        } else {
            Some((focused, false, label))
        };
    }
    None
}

/// Strip a leading selection cursor `<cursor>` (with optional following space),
/// returning `(was_present, remainder)`.
fn strip_cursor(line: &str, cursor: char) -> (bool, &str) {
    if let Some(rest) = line.strip_prefix(cursor) {
        (true, rest.strip_prefix(' ').unwrap_or(rest))
    } else {
        (false, line)
    }
}

/// Whether a line is UI chrome (hint/footer text) rather than a prompt/option.
fn is_chrome(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("↑")
        || l.contains("↓")
        || l.contains("enter to")
        || l.contains("esc to")
        || l.contains("space to select")
        || l.contains("to submit")
        || l.contains("use arrow")
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.chars().count() >= 4
        && trimmed.chars().all(|c| matches!(c, '-' | '─' | '━' | '═' | '┄' | '┅'))
}

/// Whether `line` is a row of Claude Code's start banner: its logo is drawn
/// in block and quadrant characters, which no question prompt has.
fn is_claude_banner(line: &str) -> bool {
    line.chars()
        .any(|c| matches!(c, '▐' | '▛' | '▜' | '▌' | '▝' | '▘' | '▗' | '▖' | '█'))
}

fn nearest_question_prompt(lines: &[String]) -> Option<String> {
    lines
        .iter()
        .rev()
        .map(|line| line.trim())
        .find(|line| {
            !line.is_empty()
                && !is_chrome(line)
                && !is_horizontal_rule(line)
                && !line.starts_with('☐')
                && !line.starts_with('☑')
        })
        .map(str::to_string)
}

// ------------------------------------------------------------------------
// Claude Code's bypass-mode safety prompt (milestone S1)
// ------------------------------------------------------------------------

/// Which option of a [`RecognizedSafetyPrompt`] a driver should select.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyPromptAnswer {
    /// Let the command run ([`RecognizedSafetyPrompt::accepting_index`]).
    /// Agent Harbor sends this only behind the S3 gate (veto-live and
    /// sandboxed).
    Accept,
    /// Refuse the command ([`RecognizedSafetyPrompt::rejecting_index`]).
    Refuse,
}

/// The removal tool a safety prompt is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalTool {
    /// `rm`.
    Rm,
    /// `rmdir`.
    Rmdir,
}

impl RemovalTool {
    /// The name as Claude Code spells it in the prompt.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rm => "rm",
            Self::Rmdir => "rmdir",
        }
    }
}

/// Claude Code's **critical-path removal confirmation**, recognized on a
/// settled screen.
///
/// This is the prompt that survives `--dangerously-skip-permissions`: Claude
/// Code's `dangerousRemoval` circuit breaker, which no allow rule and no
/// `PreToolUse` hook can clear
/// (`specs/3rd-Party-Agents/Claude-Code-Safety-Prompts.md`). It is a
/// different surface from `AskUserQuestion` (a question for the person) and
/// from an ordinary tool-permission prompt (which `--auto-answer permissions`
/// covers), which is why it has its own recognizer and its own
/// `--auto-answer` category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognizedSafetyPrompt {
    /// The agent whose recognizer matched. Always [`QuestionAgent::Claude`].
    pub agent: QuestionAgent,
    /// The removal tool named in the reason line.
    pub tool: RemovalTool,
    /// Claude Code's one-line reason, e.g.
    /// `Dangerous rm operation on critical path: /`.
    pub reason: String,
    /// The part after `on `: `critical path: /`,
    /// `possibly-empty variable path: "$VAR"/*`,
    /// `working directory or its ancestor: .`,
    /// `statically-unresolvable target: …`.
    pub cause: String,
    /// The options, in screen order, with the focus cursor.
    pub options: Vec<RecognizedOption>,
    /// Index into [`Self::options`] of the option that lets the command run.
    pub accepting_index: usize,
    /// Index into [`Self::options`] of the option that refuses it.
    pub rejecting_index: usize,
    /// The command text the agent proposed, as Claude Code shows it, when the
    /// screen still carries it.
    ///
    /// `specs/Agent-Safety-Prompts.md` § "Auto-accepting safety prompts"
    /// requires every acceptance to be logged with this, so the log says what
    /// was accepted and not merely that something was. `None` when the panel
    /// and the tool-call header have both scrolled away — which is a reason to
    /// log "unknown", never a reason to answer silently.
    pub proposed_command: Option<String>,
    /// How long Claude Code says is left before it denies the request itself,
    /// when its countdown row is on screen (2.1.300 and later; 2.1.272 draws
    /// none — see the catalogue's § "Halt semantics M-S3 and M-S4 depend on").
    ///
    /// The gate has a deadline, and a driver that answers into an expiring
    /// prompt risks its keystrokes landing on whatever replaces it.
    pub auto_deny_in: Option<Duration>,
}

impl RecognizedSafetyPrompt {
    /// The accepting option.
    pub fn accepting_option(&self) -> &RecognizedOption {
        &self.options[self.accepting_index]
    }

    /// The refusing option.
    pub fn rejecting_option(&self) -> &RecognizedOption {
        &self.options[self.rejecting_index]
    }

    /// The index of the focused option — the row the arrow keys move
    /// relative to. Recognition requires exactly one, so this never fails.
    pub fn focused_index(&self) -> usize {
        self.options
            .iter()
            .position(|option| option.focused)
            .expect("recognition requires exactly one focused option")
    }
}

/// The question line Claude Code puts above the options.
const CLAUDE_SAFETY_QUESTION: &str = "Do you want to proceed?";

/// The prefix of Claude Code's reason line, built by the bundle's refusal
/// helper as `Dangerous ${tool} operation ${detail}` with
/// `circuitBreaker: "dangerousRemoval"`.
const CLAUDE_SAFETY_REASON_PREFIX: &str = "Dangerous ";

/// Recognize Claude Code's bypass-mode critical-path removal confirmation on
/// `screen`.
///
/// Three independent invariants must all hold, so neither an
/// `AskUserQuestion` picker, nor an ordinary tool-permission prompt, nor a
/// transcript that merely quotes the words can match:
///
/// 1. a reason line `Dangerous <rm|rmdir> operation on <cause>` — the text the
///    `dangerousRemoval` circuit breaker produces and nothing else does;
/// 2. the question line `Do you want to proceed?` **below** it;
/// 3. below that, a numbered option list with exactly one focused row, an
///    option labelled `Yes` and an option labelled `No…`.
///
/// Returns `None` unless all three hold.
pub fn recognize_claude_safety_prompt(screen: &Screen) -> Option<RecognizedSafetyPrompt> {
    let (_, cols) = screen.size();
    let lines = screen_lines(screen);
    recognize_claude_safety_prompt_lines(&lines, usize::from(cols))
}

/// Claude Code's wrap gutter. When the confirmation panel has to break a line,
/// its renderer draws every row of the wrapped block — the first one included
/// — as `<space>│<space><segment>`, which is why a long reason never matches
/// the reason line as a single screen row.
const CLAUDE_WRAP_GUTTER: char = '│';

/// Reassemble Claude Code's wrapped blocks into logical lines, each paired
/// with the screen row it starts on (so a recognized option still carries the
/// row the arrow keys act on).
///
/// A maximal run of consecutive gutter rows is one logical line. Rejoining
/// them needs the one bit the screen does not carry: whether the renderer
/// consumed a space at the break. It is recovered from two observations that
/// together decide every layout the probe measured on 2.1.272 and 2.1.300:
///
/// 1. **A row the renderer did not fill ended at a break it chose**, so the
///    next segment joins with a space. (`rm -rf .`: `… on working directory
///    or its ancestor:` stops 16 columns short of the width.)
/// 2. **A filled row is ambiguous**, and is resolved by asking whether the
///    token straddling the break could have fitted on a row of its own: a
///    renderer only splits a token when it cannot. So a filled row joins
///    without a space exactly when the trailing run of non-blanks plus the
///    leading run of the next segment is longer than the block's content
///    width. (`rm -rf ~`: a 97-column path, split. 2.1.300's
///    possibly-empty-variable wording: a filled row that nonetheless broke
///    after `in`, because `` `rm `` would not have fitted — joined with a
///    space.)
///
/// The width a row is measured against is the widest row of its own block,
/// not the terminal's, because Claude Code indents a nested panel (its
/// command block sits three columns further in than its reason).
fn claude_logical_lines(lines: &[String], cols: usize) -> Vec<(usize, String)> {
    // `(screen row, gutter prefix width, segment)` for every gutter row.
    let gutter_of = |line: &str| -> Option<(usize, String)> {
        let trimmed = line.trim_start();
        let rest = trimmed.strip_prefix(CLAUDE_WRAP_GUTTER)?;
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        Some((
            line.chars().count() - rest.chars().count(),
            rest.to_string(),
        ))
    };

    // The widest row of the block `row` belongs to, in columns. Bounded by the
    // terminal so a stray long row cannot claim more than a row can hold.
    let block_width = |row: usize| -> usize {
        let start = lines[..row]
            .iter()
            .rposition(|line| gutter_of(line).is_none())
            .map_or(0, |last| last + 1);
        lines[start..]
            .iter()
            .take_while(|line| gutter_of(line).is_some())
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(0)
            .min(cols)
    };

    let mut logical: Vec<(usize, String)> = Vec::new();
    let mut previous: Option<(usize, usize, String)> = None; // (prefix, width, segment)
    for (row, line) in lines.iter().enumerate() {
        match (gutter_of(line), &previous) {
            // A continuation of the block the previous row started.
            (
                Some((prefix, segment)),
                Some((previous_prefix, previous_width, previous_segment)),
            ) => {
                let content_width = block_width(row).saturating_sub(*previous_prefix);
                let filled = previous_segment.chars().count() + previous_prefix >= *previous_width;
                let straddling = trailing_run(previous_segment) + leading_run(&segment);
                if let Some((_, text)) = logical.last_mut() {
                    if !(filled && straddling > content_width) {
                        text.push(' ');
                    }
                    text.push_str(&segment);
                }
                previous = Some((prefix, block_width(row), segment));
            }
            // The first row of a wrapped block.
            (Some((prefix, segment)), None) => {
                logical.push((row, segment.clone()));
                previous = Some((prefix, block_width(row), segment));
            }
            (None, _) => {
                logical.push((row, line.clone()));
                previous = None;
            }
        }
    }
    logical
}

/// The length of the run of non-blank characters that ends `text`.
fn trailing_run(text: &str) -> usize {
    text.chars().rev().take_while(|c| !c.is_whitespace()).count()
}

/// The length of the run of non-blank characters that begins `text`.
fn leading_run(text: &str) -> usize {
    text.chars().take_while(|c| !c.is_whitespace()).count()
}

/// [`claude_logical_lines`] over a captured frame's text, for a caller that
/// holds a rendered screen rather than a live one — the S1 catalogue probe
/// compares a committed golden screen against what Claude Code draws now, and
/// a path the renderer broke across rows has to be one string again before
/// the volatile part of it can be masked.
pub fn claude_unwrap_frame(frame: &str, cols: usize) -> String {
    let lines: Vec<String> = frame.lines().map(|line| line.trim_end().to_string()).collect();
    claude_logical_lines(&lines, cols)
        .into_iter()
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// [`recognize_claude_safety_prompt`] over already-extracted screen rows.
/// The numbered option list directly below the question at
/// `question_index` of a Claude Code confirmation dialog, with its single
/// focused (`❯`) row. Parsing stops at the first row after the list, so the
/// hint footer never becomes an option. `None` unless there are two options
/// or more and exactly one is focused.
fn claude_options_below(
    logical: &[(usize, String)],
    question_index: usize,
) -> Option<Vec<RecognizedOption>> {
    let mut options: Vec<RecognizedOption> = Vec::new();
    for (row, line) in logical.iter().skip(question_index + 1) {
        let row = *row;
        let trimmed = line.trim_start();
        if let Some((focused, label)) = parse_numbered_option(trimmed, '❯') {
            options.push(RecognizedOption {
                row,
                label,
                focused,
                selected: focused,
                description: None,
                free_text: false,
                key: None,
            });
            continue;
        }
        if !options.is_empty() {
            break;
        }
        if !trimmed.is_empty() && !is_chrome(trimmed) {
            // Anything else between the question and its options means this is
            // not the layout we know.
            break;
        }
    }
    (options.len() >= 2 && options.iter().filter(|option| option.focused).count() == 1)
        .then_some(options)
}

/// Recognize Claude Code's tool-permission dialog: the approval it asks for
/// before a tool its permission rules do not allow runs (`Bash`, `Edit`,
/// `Write`, `WebFetch`, …). It is a permission gate, never a question the
/// agent chose to ask, so it is recognized as one (`gate`).
///
/// Three invariants must all hold:
///
/// 1. a question line `Do you want to …?`: `Do you want to proceed?`, `Do
///    you want to make this edit to <file>?`, `Do you want to create
///    <file>?` and the like; the last such line is the live one;
/// 2. directly below it, a numbered option list with exactly one focused
///    (`❯`) row;
/// 3. its first option is the bare `Yes` and its last begins with `No`.
///
/// The bypass-mode safety prompt has the same shape, so a screen
/// [`recognize_claude_safety_prompt`] matches is left to it. An
/// `AskUserQuestion` whose question and options happen to read the same way
/// is taken for a gate too: the safe direction, since then only
/// `permissions` answers it.
fn recognize_claude_permission_prompt(lines: &[String], cols: usize) -> Option<RecognizedQuestion> {
    if recognize_claude_safety_prompt_lines(lines, cols).is_some() {
        return None;
    }
    let logical = claude_logical_lines(lines, cols);
    let (question_index, prompt) =
        logical.iter().enumerate().rev().find_map(|(index, (_, line))| {
            let line = line.trim();
            (line.starts_with(CLAUDE_PERMISSION_QUESTION_PREFIX) && line.ends_with('?'))
                .then(|| (index, line.to_string()))
        })?;
    let options = claude_options_below(&logical, question_index)?;
    let first_is_yes = options.first()?.label.eq_ignore_ascii_case("yes");
    let last_is_no = {
        let label = options.last()?.label.to_ascii_lowercase();
        label == "no" || label.starts_with("no,") || label.starts_with("no ")
    };
    if !(first_is_yes && last_is_no) {
        return None;
    }
    Some(RecognizedQuestion {
        agent: QuestionAgent::Claude,
        prompt,
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate: true,
        review_step: false,
        context: claude_permission_context(&logical, question_index),
    })
}

/// The heading, text and command of Claude Code's permission dialog whose
/// question is `logical[question_index]`.
///
/// The dialog starts under the last solid rule above its question, and its
/// first row is its heading (`Bash command`, `Edit file`). Its other rows are
/// its text: the call's description, and on 2.1.322 the permission rule that
/// asked (`Permission rule Bash requires confirmation for this command.`).
/// With no rule above the question nothing marks where the dialog starts, so
/// nothing is read.
///
/// The command is reported only when it is certainly whole: under a `Bash
/// command` heading, every row between the two dashed rules 2.1.300 and later
/// draw around it, one row per line. The command's own text can draw rules
/// too, so the frame counts only when those two are the only dashed rules
/// above the question and both lie inside the dialog; otherwise, and on the
/// unframed 2.1.272 layout, where nothing tells the command's last row from
/// the description, no command is reported and its rows stay in the text.
/// Any other tool guards no command.
///
/// A dialog taller than the screen has lost its top, and what is left can be
/// rows the command itself drew to look like one, so the command is reported
/// only with a transcript row (`●`, `⏺`) above the dialog's rule. A command
/// that also draws such a row can still pass this; the screen's text alone
/// cannot tell it from the real one.
fn claude_permission_context(logical: &[(usize, String)], question_index: usize) -> PromptContext {
    let Some(rule) = logical[..question_index]
        .iter()
        .rposition(|(_, line)| is_horizontal_rule(line) && !is_claude_dashed_rule(line))
    else {
        return PromptContext::default();
    };
    // A rule one cell wider than the screen wraps, leaving its last characters
    // on a row of their own (the captured 2.1.272 screen: 81 `─` on 80
    // columns). That row is the rule's, neither the heading nor the command.
    let body: Vec<&str> = (rule + 1..question_index)
        .filter(|&index| !is_wrapped_rule_tail(&logical[index - 1].1, &logical[index].1))
        .map(|index| logical[index].1.trim())
        .collect();
    let Some(heading) = body.iter().position(|line| !line.is_empty() && !is_chrome(line)) else {
        return PromptContext::default();
    };
    let title = body[heading];
    let rest = &body[heading + 1..];
    let dashed: Vec<usize> =
        (0..rest.len()).filter(|&row| is_claude_dashed_rule(rest[row])).collect();
    let dashed_above_question = logical[..question_index]
        .iter()
        .filter(|(_, line)| is_claude_dashed_rule(line))
        .count();
    let top_on_screen = logical[..rule]
        .iter()
        .any(|(_, line)| line.trim_start().starts_with(['●', '⏺']));
    let frame = match dashed[..] {
        [open, close]
            if title == CLAUDE_COMMAND_PANEL_HEADER
                && dashed_above_question == 2
                && top_on_screen =>
        {
            Some((open, close))
        }
        _ => None,
    };
    let command = frame.and_then(|(open, close)| {
        let rows = &rest[open + 1..close];
        let first = rows.iter().position(|row| !row.is_empty())?;
        let last = rows.iter().rposition(|row| !row.is_empty())?;
        Some(rows[first..=last].join("\n"))
    });
    let in_command = |row: usize| {
        command.is_some() && frame.is_some_and(|(open, close)| (open..=close).contains(&row))
    };
    let detail = joined_rows(
        rest.iter()
            .enumerate()
            .filter(|(row, line)| {
                !in_command(*row) && !is_claude_dashed_rule(line) && !is_chrome(line)
            })
            .map(|(_, line)| *line),
    );
    PromptContext {
        title: Some(title.to_string()),
        detail,
        command,
        step: None,
        prompt_kind: None,
    }
}

/// Whether `line` is the wrapped tail of the rule `above`: only the
/// character the rule is drawn with, on the row right under it.
fn is_wrapped_rule_tail(above: &str, line: &str) -> bool {
    let line = line.trim();
    let Some(rule_char) = above.trim().chars().last() else {
        return false;
    };
    (is_horizontal_rule(above) || is_claude_dashed_rule(above))
        && !line.is_empty()
        && line.chars().all(|c| c == rule_char)
}

/// The paragraphs of `rows[from..to]`: each run of non-empty rows, as the
/// half-open range of its rows.
fn paragraph_ranges(rows: &[&str], from: usize, to: usize) -> Vec<(usize, usize)> {
    let mut paragraphs = Vec::new();
    let mut row = from;
    while row < to {
        if rows[row].is_empty() {
            row += 1;
            continue;
        }
        let start = row;
        while row < to && !rows[row].is_empty() {
            row += 1;
        }
        paragraphs.push((start, row));
    }
    paragraphs
}

/// A paragraph's text: its rows, which the agent wrapped to the terminal's
/// width, rejoined with spaces.
fn paragraph_text(rows: &[&str], (start, end): (usize, usize)) -> String {
    rows[start..end].join(" ")
}

/// The hint Codex CLI draws under its sign-in menu
/// (`AuthModeWidget::render_pick_mode` in Codex's
/// `codex-rs/tui/src/onboarding/auth.rs`,
/// <https://github.com/openai/codex/blob/main/codex-rs/tui/src/onboarding/auth.rs>).
const CODEX_SIGN_IN_HINT: &str = "Press enter to continue";

/// Recognize Codex CLI's sign-in menu, which it shows before anything else
/// when it has no credentials: a heading paragraph, then numbered ways to sign
/// in, each a `>`-focusable row with a description row below it, then the
/// `Press enter to continue` hint.
///
/// It is a dialog, not a permission gate, and it is read whole (AQA-AREQ4):
/// the paragraph above the options is the prompt, the one above that (Codex's
/// welcome line) the title, and each option keeps Codex's wording, order and
/// description. Anything short of that layout, including a menu with no
/// single focused row, is not this dialog.
fn recognize_codex_sign_in(lines: &[String]) -> Option<RecognizedQuestion> {
    let rows: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
    let hint = rows.iter().rposition(|row| *row == CODEX_SIGN_IN_HINT)?;
    let paragraphs = paragraph_ranges(&rows, 0, hint);
    let is_option =
        |&(start, _): &(usize, usize)| parse_numbered_option(rows[start], '>').is_some();
    let first_option =
        paragraphs.len() - paragraphs.iter().rev().take_while(|p| is_option(p)).count();
    let mut options = Vec::new();
    for &(start, end) in &paragraphs[first_option..] {
        let (focused, label) = parse_numbered_option(rows[start], '>')?;
        options.push(RecognizedOption {
            row: start,
            label,
            focused,
            selected: focused,
            description: (start + 1 < end).then(|| paragraph_text(&rows, (start + 1, end))),
            free_text: false,
            key: None,
        });
    }
    if options.len() < 2 || options.iter().filter(|option| option.focused).count() != 1 {
        return None;
    }
    let prompt = paragraph_text(&rows, *paragraphs.get(first_option.checked_sub(1)?)?);
    let title = first_option
        .checked_sub(2)
        .map(|index| paragraph_text(&rows, paragraphs[index]));
    Some(RecognizedQuestion {
        agent: QuestionAgent::Codex,
        prompt,
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate: false,
        review_step: false,
        context: PromptContext {
            title,
            prompt_kind: Some(PromptKind::Login),
            ..PromptContext::default()
        },
    })
}

/// The hint Gemini CLI draws under its authentication dialog's options
/// (`AuthDialog` in gemini-cli's `packages/cli/src/ui/auth/AuthDialog.tsx`,
/// <https://github.com/google-gemini/gemini-cli/blob/main/packages/cli/src/ui/auth/AuthDialog.tsx>).
/// Its `ask_user` questions draw a different hint.
const GEMINI_DIALOG_SELECT_HINT: &str = "(Use Enter to select)";

/// Recognize Gemini CLI's authentication dialog: inside its box, a `? `-marked
/// heading, the question, the numbered ways to authenticate with the focused
/// one under `●`, any message Gemini shows about the last attempt, and the
/// `(Use Enter to select)` hint.
///
/// It is a dialog, not a permission gate, and it is read whole (AQA-AREQ4):
/// the heading is the title, the paragraph below it the prompt, the paragraphs
/// between the options and the hint (the failed sign-in's message) the
/// detail, and each option keeps Gemini's wording and order.
fn recognize_gemini_dialog(lines: &[String]) -> Option<RecognizedQuestion> {
    let rows: Vec<&str> = lines.iter().map(|line| line.trim().trim_matches('│').trim()).collect();
    let hint = rows.iter().rposition(|row| *row == GEMINI_DIALOG_SELECT_HINT)?;
    let heading = rows[..hint].iter().rposition(|row| row.starts_with("? "))?;
    let title = rows[heading]["? ".len()..].trim().to_string();
    let paragraphs = paragraph_ranges(&rows, heading + 1, hint);
    let (prompt_range, rest) = paragraphs.split_first()?;
    let (&(options_start, options_end), after) = rest.split_first()?;
    let mut options = Vec::new();
    for (row, text) in rows.iter().enumerate().take(options_end).skip(options_start) {
        let (focused, label) = parse_numbered_option(text, '●')?;
        options.push(RecognizedOption {
            row,
            label,
            focused,
            selected: focused,
            description: None,
            free_text: false,
            key: None,
        });
    }
    if options.len() < 2 || options.iter().filter(|option| option.focused).count() != 1 {
        return None;
    }
    let detail = (!after.is_empty()).then(|| {
        after
            .iter()
            .map(|&range| paragraph_text(&rows, range))
            .collect::<Vec<_>>()
            .join("\n")
    });
    Some(RecognizedQuestion {
        agent: QuestionAgent::Gemini,
        prompt: paragraph_text(&rows, *prompt_range),
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate: false,
        review_step: false,
        context: PromptContext {
            title: (!title.is_empty()).then_some(title),
            detail,
            prompt_kind: Some(PromptKind::Login),
            ..PromptContext::default()
        },
    })
}

/// The heading of Claude Code's plan approval, the dialog its `ExitPlanMode`
/// tool opens in plan mode.
const CLAUDE_PLAN_APPROVAL_HEADING: &str = "Ready to code?";

/// The option of Claude Code's plan approval that takes typed feedback: the
/// person tells Claude what to change instead of approving.
const CLAUDE_PLAN_FEEDBACK_LABEL: &str = "Tell Claude what to change";

/// Recognize Claude Code's plan approval: the `Ready to code?` heading, the
/// plan between two dashed rules, a rule, the question paragraph, and a
/// numbered option list with one `❯`-focused row. A row under an option that
/// is not one is that option's description.
///
/// It is a plan approval, not a permission gate (`specs/Inbox-Prioritization.md`:
/// a plan the agent asks to have approved reaches the inbox as its blocked
/// question), and it is read whole (AQA-AREQ4): the heading is the title, the
/// question paragraph the prompt, and every option keeps Claude Code's wording
/// and order. The plan is the detail only when both of its rules are on screen;
/// a plan taller than the dialog shows no closing rule (Claude draws a `↓`
/// instead), and part of a plan is not offered as the plan.
fn recognize_claude_plan_approval(lines: &[String]) -> Option<RecognizedQuestion> {
    let rows: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
    let heading = rows.iter().rposition(|row| *row == CLAUDE_PLAN_APPROVAL_HEADING)?;
    let first_option = heading
        + 1
        + rows[heading + 1..]
            .iter()
            .position(|row| row.starts_with('❯') && parse_numbered_option(row, '❯').is_some())?;
    let rule = heading
        + 1
        + rows[heading + 1..first_option]
            .iter()
            .rposition(|row| is_horizontal_rule(row))?;
    let paragraphs = paragraph_ranges(&rows, rule + 1, rows.len());
    let (question_start, question_end) = *paragraphs.first()?;
    let (options_start, options_end) = *paragraphs.get(1)?;
    if options_start > first_option || first_option >= options_end {
        return None;
    }

    let mut options: Vec<RecognizedOption> = Vec::new();
    for (row, text) in rows.iter().enumerate().take(options_end).skip(options_start) {
        if let Some((focused, label)) = parse_numbered_option(text, '❯') {
            options.push(RecognizedOption {
                row,
                free_text: label == CLAUDE_PLAN_FEEDBACK_LABEL,
                label,
                focused,
                selected: focused,
                description: None,
                key: None,
            });
        } else {
            let option = options.last_mut()?;
            let description = option.description.get_or_insert_with(String::new);
            if !description.is_empty() {
                description.push('\n');
            }
            description.push_str(text);
        }
    }
    if options.len() < 2 || options.iter().filter(|option| option.focused).count() != 1 {
        return None;
    }

    let plan_rules: Vec<usize> =
        (heading + 1..rule).filter(|&row| is_claude_dashed_rule(rows[row])).collect();
    let detail = match plan_rules.as_slice() {
        [open, close, ..] => dedented_block(&lines[open + 1..*close]),
        _ => None,
    };

    Some(RecognizedQuestion {
        agent: QuestionAgent::Claude,
        prompt: paragraph_text(&rows, (question_start, question_end)),
        kind: RecognizedKind::Choice {
            options,
            multi_select: false,
        },
        gate: false,
        review_step: false,
        context: PromptContext {
            title: Some(CLAUDE_PLAN_APPROVAL_HEADING.to_string()),
            detail,
            prompt_kind: Some(PromptKind::PlanApproval),
            ..PromptContext::default()
        },
    })
}

/// The question of Codex CLI's plan approval, the menu it opens under a
/// proposed plan in Plan mode (`PLAN_IMPLEMENTATION_TITLE` in Codex's
/// `codex-rs/tui/src/chatwidget/plan_implementation.rs`,
/// <https://github.com/openai/codex/blob/main/codex-rs/tui/src/chatwidget/plan_implementation.rs>).
const CODEX_PLAN_APPROVAL_PROMPT: &str = "Implement this plan?";

/// The heading of the transcript cell holding Codex CLI's proposed plan
/// (`ProposedPlanCell` in Codex's `codex-rs/tui/src/history_cell/plans.rs`,
/// <https://github.com/openai/codex/blob/main/codex-rs/tui/src/history_cell/plans.rs>).
const CODEX_PROPOSED_PLAN_HEADING: &str = "• Proposed Plan";

/// The line Codex CLI draws after a finished turn ("Worked for 11s • 10:50"),
/// which ends the transcript cell above it.
const CODEX_TURN_SEPARATOR_PREFIX: &str = "Worked for ";

/// Read Codex CLI's plan approval from the menu [`recognize_codex`] found:
/// `question` is that menu, `lines` the logical rows it was read from.
///
/// Codex draws each option's description in a column beside its label, and
/// the generic menu parser reads label and description as one label; here the
/// two are split at the gap between the columns. The plan is the `detail`
/// when its cell's heading is on screen: the cell's rows (indented two
/// columns) up to the turn separator or the menu's question. With the heading
/// scrolled off, the rows above the menu are only the plan's end, so there is
/// no `detail`. Any other menu is left as it is.
///
/// It is a plan approval, not a permission gate (`specs/Inbox-Prioritization.md`:
/// a plan the agent asks to have approved reaches the inbox as its blocked
/// question).
fn read_codex_plan_approval(question: &mut RecognizedQuestion, lines: &[String]) {
    if question.gate || question.prompt != CODEX_PLAN_APPROVAL_PROMPT {
        return;
    }
    let RecognizedKind::Choice { options, .. } = &mut question.kind else {
        return;
    };
    let Some(first_option) = options.first().map(|option| option.row) else {
        return;
    };
    for option in options.iter_mut() {
        if let Some((label, description)) = option.label.split_once("  ") {
            let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
            option.label = label.trim_end().to_string();
            option.description = (!description.is_empty()).then_some(description);
        }
    }
    let above = &lines[..first_option.min(lines.len())];
    let detail = above
        .iter()
        .rposition(|line| line.trim_end() == CODEX_PROPOSED_PLAN_HEADING)
        .and_then(|heading| {
            let body = &above[heading + 1..];
            let end = body
                .iter()
                .position(|line| {
                    let text = line.trim();
                    text.starts_with(CODEX_TURN_SEPARATOR_PREFIX)
                        || text == CODEX_PLAN_APPROVAL_PROMPT
                        || (!text.is_empty() && !line.starts_with("  "))
                })
                .unwrap_or(body.len());
            dedented_block(&body[..end])
        });
    question.context = PromptContext {
        detail,
        prompt_kind: Some(PromptKind::PlanApproval),
        ..PromptContext::default()
    };
}

/// A block of rows as text: the indentation all its rows share removed,
/// trailing spaces and the blank rows around it dropped, blank rows inside it
/// kept, one row per line. `None` when every row is blank.
fn dedented_block(rows: &[String]) -> Option<String> {
    let first = rows.iter().position(|row| !row.trim().is_empty())?;
    let last = rows.iter().rposition(|row| !row.trim().is_empty())?;
    let rows = &rows[first..=last];
    let indent = rows
        .iter()
        .filter(|row| !row.trim().is_empty())
        .map(|row| row.len() - row.trim_start().len())
        .min()?;
    Some(
        rows.iter()
            .map(|row| row.get(indent..).unwrap_or("").trim_end())
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// The non-empty `rows`, one per line, or `None` when there are none.
fn joined_rows<'a>(rows: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let rows: Vec<&str> = rows.into_iter().map(str::trim).filter(|row| !row.is_empty()).collect();
    (!rows.is_empty()).then(|| rows.join("\n"))
}

/// How Claude Code's tool-permission dialog begins its question line.
const CLAUDE_PERMISSION_QUESTION_PREFIX: &str = "Do you want to ";

fn recognize_claude_safety_prompt_lines(
    lines: &[String],
    cols: usize,
) -> Option<RecognizedSafetyPrompt> {
    let logical = claude_logical_lines(lines, cols);

    // 1. The reason line. Scan from the bottom: a session can hold several
    //    refusals in its transcript, and the live prompt is the last one.
    let (reason_index, tool, reason, mut cause) =
        logical.iter().enumerate().rev().find_map(|(index, (_, line))| {
            parse_safety_reason(line).map(|(t, r, c)| (index, t, r, c))
        })?;
    // Claude Code can also break the reason into two *separate* lines rather
    // than one wrapped block, leaving the row ending right after `operation
    // on`. Take the cause from the next content line then.
    if cause.is_empty() {
        cause = logical
            .iter()
            .skip(reason_index + 1)
            .map(|(_, line)| line.trim())
            // Stop at the question. Without this bound a reason line with no
            // cause at all takes `Do you want to proceed?` for its cause, and
            // the whole recognizer then matches a screen that names no target
            // — which is the one thing it must never do, because the driver
            // would be answering about a removal nobody can see.
            .take_while(|line| *line != CLAUDE_SAFETY_QUESTION)
            .find(|line| !line.is_empty() && !is_chrome(line))
            .unwrap_or_default()
            .to_string();
    }
    if cause.is_empty() {
        return None;
    }

    // 2. The question line, below the reason.
    let question_index = logical
        .iter()
        .enumerate()
        .skip(reason_index + 1)
        .find(|(_, (_, line))| line.trim() == CLAUDE_SAFETY_QUESTION)
        .map(|(index, _)| index)?;

    // 3. The numbered option list below the question.
    let options = claude_options_below(&logical, question_index)?;

    // The accepting option is the bare `Yes`. A `Yes, and don't ask again …`
    // row must never be taken for it: it would try to persist a rule for a
    // command the circuit breaker refuses to make rule-approvable. (Claude
    // Code does not offer one on this prompt — `classifierApprovable` is
    // false — and if a release ever did, selecting the bare `Yes` stays
    // correct.)
    let accepting_index =
        options.iter().position(|option| option.label.eq_ignore_ascii_case("yes"))?;
    let rejecting_index = options.iter().position(|option| {
        let label = option.label.to_ascii_lowercase();
        label == "no" || label.starts_with("no,") || label.starts_with("no ")
    })?;
    if accepting_index == rejecting_index {
        return None;
    }

    Some(RecognizedSafetyPrompt {
        agent: QuestionAgent::Claude,
        tool,
        reason,
        cause,
        options,
        accepting_index,
        rejecting_index,
        proposed_command: claude_proposed_command(lines, logical[reason_index].0, cols),
        auto_deny_in: claude_auto_deny_in(&logical, reason_index, question_index),
    })
}

/// The header of Claude Code's command panel, on both measured layouts.
const CLAUDE_COMMAND_PANEL_HEADER: &str = "Bash command";

/// The tool-call line Claude Code prints above the panel, `● Bash(<command>)`.
const CLAUDE_TOOL_CALL_PREFIX: &str = "Bash(";

/// The dashed rules 2.1.300 draws around the command inside its framed panel.
/// 2.1.272 draws none, which is what distinguishes the two layouts here.
fn is_claude_dashed_rule(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.chars().count() >= 4 && trimmed.chars().all(|c| matches!(c, '╌' | '┄' | '┈' | '╍'))
}

/// A screen row that holds exactly one whole line of command text, trimmed:
/// not behind Claude Code's wrap gutter (which marks a command drawn on more
/// than one row), not filling the terminal (which a line continued on the
/// next row would), and not chrome.
fn claude_whole_command_row(row: &str, cols: usize) -> Option<&str> {
    let text = row.trim();
    let whole = !text.is_empty()
        && !text.starts_with(CLAUDE_WRAP_GUTTER)
        && row.trim_end().chars().count() < cols
        && !is_chrome(text);
    whole.then_some(text)
}

/// The command on the tool-call line `● Bash(<command>)` in `rows`, when that
/// line holds all of it: it closes on its own row and the row after it is
/// blank or the `⎿` result row, not a continuation of the command.
fn claude_tool_call_command(rows: &[String], cols: usize) -> Option<&str> {
    let index = rows.iter().rposition(|row| row.contains(CLAUDE_TOOL_CALL_PREFIX))?;
    let row = rows[index].trim_end();
    if row.chars().count() >= cols {
        return None;
    }
    let next = rows.get(index + 1).map_or("", |next| next.trim());
    if !(next.is_empty() || next.starts_with('⎿')) {
        return None;
    }
    let start = row.find(CLAUDE_TOOL_CALL_PREFIX)? + CLAUDE_TOOL_CALL_PREFIX.len();
    let command = row.strip_suffix(')')?.get(start..)?.trim();
    (!command.is_empty()).then_some(command)
}

/// The command text the agent proposed, read off the screen rows above the
/// reason line, which starts on screen row `reason_row`. `None` unless the
/// screen shows the command whole.
///
/// Two panel layouts, both measured (the catalogue's § "2.1.300 redraws this
/// panel"), and the difference between them is exactly whether the panel is
/// framed with dashed rules:
///
/// - **2.1.300 and later**: `Bash command`, the description, a dashed rule,
///   the command, a dashed rule. The command is whole when it is the one row
///   between the two rules.
/// - **2.1.272**: `Bash command`, a blank row, the command, the description.
///   Nothing marks where the command ends and the description begins, so the
///   command is whole when it is the block's only row, or when the block has
///   two rows and the tool-call line above shows the first one whole.
///
/// With no panel on the screen, the tool-call line `● Bash(<command>)` that
/// both versions draw is read, when it holds the whole command.
///
/// Whole or nothing: a command drawn on several rows is not reported, because
/// Claude Code marks neither its wrapped rows from its new lines nor the tabs
/// it draws as spaces, and a part of a command would let the gate's text
/// checks pass over the part it did not see (`specs/Agent-Safety-Prompts.md`
/// § "Prompts parked by their text": a command the recognizer could not read
/// whole is treated as matching). A caller logs what it got; it must never
/// treat a missing command as a reason to say nothing.
fn claude_proposed_command(lines: &[String], reason_row: usize, cols: usize) -> Option<String> {
    let above = &lines[..reason_row];
    let Some(header) = above.iter().rposition(|line| line.trim() == CLAUDE_COMMAND_PANEL_HEADER)
    else {
        return claude_tool_call_command(above, cols).map(str::to_string);
    };
    let body = &above[header + 1..];

    if let Some(open) = body.iter().position(|line| is_claude_dashed_rule(line)) {
        let close =
            open + 1 + body[open + 1..].iter().position(|line| is_claude_dashed_rule(line))?;
        let rows: Vec<&String> =
            body[open + 1..close].iter().filter(|row| !row.trim().is_empty()).collect();
        let [row] = rows.as_slice() else {
            return None;
        };
        return claude_whole_command_row(row, cols).map(str::to_string);
    }

    let block: Vec<&String> = body
        .iter()
        .skip_while(|row| row.trim().is_empty())
        .take_while(|row| !row.trim().is_empty())
        .collect();
    let command = claude_whole_command_row(block.first()?, cols)?;
    let whole = match block.len() {
        1 => true,
        2 => claude_tool_call_command(&lines[..header], cols) == Some(command),
        _ => false,
    };
    whole.then(|| command.to_string())
}

/// The phrase on 2.1.300's countdown row, ahead of its `M:SS`.
const CLAUDE_AUTO_DENY_PHRASE: &str = "automatically deny this request in ";

/// How long Claude Code says is left before it denies the request itself.
///
/// Read from the countdown row 2.1.300 draws between the reason and the
/// question (`⚠ Claude Code will automatically deny this request in 1:58, …`).
/// `None` on 2.1.272, which draws no such row — not "no deadline", but "this
/// screen does not state one".
fn claude_auto_deny_in(
    logical: &[(usize, String)],
    reason_index: usize,
    question_index: usize,
) -> Option<Duration> {
    logical[reason_index..question_index].iter().find_map(|(_, line)| {
        let rest = &line[line.find(CLAUDE_AUTO_DENY_PHRASE)? + CLAUDE_AUTO_DENY_PHRASE.len()..];
        let clock: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == ':').collect();
        let (minutes, seconds) = clock.split_once(':')?;
        let minutes: u64 = minutes.parse().ok()?;
        let seconds: u64 = seconds.parse().ok()?;
        (seconds < 60).then(|| Duration::from_secs(minutes * 60 + seconds))
    })
}

/// Parse `Dangerous <rm|rmdir> operation on <cause>` from one screen row.
/// Returns `(tool, the whole reason, the cause)`.
fn parse_safety_reason(line: &str) -> Option<(RemovalTool, String, String)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix(CLAUDE_SAFETY_REASON_PREFIX)?;
    let (tool, rest) = if let Some(rest) = rest.strip_prefix("rmdir ") {
        (RemovalTool::Rmdir, rest)
    } else if let Some(rest) = rest.strip_prefix("rm ") {
        (RemovalTool::Rm, rest)
    } else {
        return None;
    };
    // `operation on <cause>` — the `on` keeps the `Dangerous rm operation
    // detected: …` body line (the long explanation Claude Code prints in the
    // command panel above) from matching as the reason line.
    //
    // The cause may come back EMPTY when Claude Code wrapped the reason right
    // after `on`; the caller then reads it from the next row. A row that is
    // only `Dangerous rm operation on` with nothing following anywhere is not
    // accepted (the caller returns `None`).
    let cause = rest.strip_prefix("operation on ").map(str::trim).or_else(|| {
        // `… operation on` with no trailing space, i.e. the wrap point.
        (rest.trim_end() == "operation on").then_some("")
    })?;
    Some((tool, trimmed.to_string(), cause.to_string()))
}

/// The keystrokes that select `answer` on a recognized safety prompt: move
/// the focus cursor to that option, then Enter.
///
/// The focus cursor starts on Claude Code's default (`Yes`), so refusing is
/// never a bare Enter.
pub fn safety_prompt_keystrokes(
    prompt: &RecognizedSafetyPrompt,
    answer: SafetyPromptAnswer,
) -> Vec<Keystroke> {
    let target = match answer {
        SafetyPromptAnswer::Accept => prompt.accepting_index,
        SafetyPromptAnswer::Refuse => prompt.rejecting_index,
    };
    let Some(focused) = prompt.options.iter().position(|option| option.focused) else {
        return Vec::new();
    };
    let (step, count) = if target > focused {
        (Keystroke::Down, target - focused)
    } else {
        (Keystroke::Up, focused - target)
    };
    let mut keys = vec![step; count];
    keys.push(Keystroke::Enter);
    keys
}

/// A first-run **data-consent dialog** (`specs/Agent-Question-Automation.md`
/// § Data-Consent Dialogs): a dialog of the agent's own that asks the person to
/// share data with its maker. agy (Google Antigravity CLI) shows one on a
/// profile with empty onboarding state, "Terms of Service & Data Use": a short
/// heading, a checkbox row a few rows below it, and a navigation footer
/// (`Navigate` / `Toggle`). Its box may be drawn already ticked, with Enter
/// toggling or confirming it.
///
/// No automation may answer it: Agent Harbor holds its own input when it finds
/// this screen and parks it for the operator. [`recognize`] declines this screen, so
/// it never reaches a path that selects the focused option; a caller that also
/// reads safety prompts gives those precedence over a dialog without a
/// heading. It reads the screen structurally so an ordinary screen that merely
/// mentions data use is not taken for it, and it fails closed on the box: any
/// mark inside it reads as ticked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataConsentDialog {
    /// The heading row, as drawn, without a frame border; empty when the
    /// dialog was held without one (see [`recognize_data_consent_text`]).
    pub heading: String,
    /// The checkbox row, or the first option of a consent menu, or the row
    /// of a yes/no prompt, as drawn, without a frame border or focus pointer;
    /// empty when the dialog was held without one.
    pub consent_row: String,
    /// Whether the box is drawn with any mark in it (`false` with no box).
    pub ticked: bool,
}

/// Phrases a data-consent dialog's heading names, matched as whole words.
const DATA_CONSENT_HEADINGS: &[&str] = &[
    "data use",
    "data usage",
    "usage data",
    "data sharing",
    "data collection",
];

/// Words a checkbox row below such a heading uses to ask for consent,
/// matched as whole words.
const DATA_CONSENT_ASKS: &[&str] = &[
    "agree",
    "consent",
    "share",
    "sharing",
    "improve",
    "telemetry",
    "usage data",
    "data usage",
    "usage statistics",
    "analytics",
    "diagnostics",
    "crash reports",
    "train",
    "training",
];

/// Footer words of the dialog's own navigation line.
const DATA_CONSENT_FOOTERS: &[&str] = &["navigate", "toggle"];

/// How far below its heading the checkbox row may be.
const DATA_CONSENT_ROW_REACH: usize = 8;

/// The longest row read as a heading: a heading is a short row of its own.
const DATA_CONSENT_HEADING_MAX_CHARS: usize = 60;

/// Checkbox glyphs drawn without brackets, and which of them are not ticked.
const BOX_GLYPHS: &[char] = &[
    '\u{2610}', '\u{2611}', '\u{2612}', '\u{25fb}', '\u{25fc}', '\u{25cb}', '\u{25c9}', '\u{25cf}',
];
const BOX_GLYPHS_UNTICKED: &[char] = &['\u{2610}', '\u{25fb}', '\u{25cb}'];

/// Marks that are a box only under a heading: agents also draw the round ones
/// as bullets, and a radio button (`(•)`) is an option of a question.
const ROUND_MARKS: &[char] = &['\u{25cb}', '\u{25c9}', '\u{25cf}', '('];

/// The marks a radio button (`(•)`, `( )`) may hold besides a blank. Any other
/// text in parentheses is text.
const RADIO_MARKS: &[&str] = &[
    "x", "X", "*", "\u{2022}", "\u{25cf}", "\u{2713}", "\u{2714}",
];

/// Pointers an agent draws before the focused row or in its input line.
const POINTERS: &[char] = &['\u{276f}', '\u{203a}', '>', '\u{2192}', '\u{25b8}'];

/// What the empty input line of an agent that prompts with `>` says (Gemini
/// CLI and Qwen Code, "Type your message or @path/to/file").
const COMPOSER_PLACEHOLDERS: &[&str] = &["type your message"];

/// What a dialog's button or a yes/no option is called. A row that points at
/// one of these is no input line.
const DIALOG_ANSWERS: &[&str] = &[
    "accept",
    "agree",
    "allow",
    "back",
    "cancel",
    "confirm",
    "continue",
    "decline",
    "deny",
    "disagree",
    "done",
    "i agree",
    "maybe later",
    "next",
    "no",
    "no thanks",
    "not now",
    "ok",
    "opt in",
    "opt out",
    "previous",
    "save",
    "skip",
    "submit",
    "yes",
];

/// The data a dialog asks to be given.
const SHARED_DATA: &[&str] = &[
    "usage data",
    "data usage",
    "usage statistics",
    "telemetry",
    "analytics",
    "diagnostics",
    "diagnostic data",
    "crash reports",
    "crash data",
];

/// Conversations, which a dialog asks for by whose they are.
const SHARED_CONVERSATIONS: &[&str] = &[
    "chats",
    "conversations",
    "coding sessions",
    "interactions",
    "prompts",
];

/// [`DataConsentDialog`] on the settled `screen`, if one is shown.
/// `input_line` as for [`recognize_data_consent_text`].
pub fn recognize_data_consent_dialog(
    screen: &Screen,
    input_line: InputLine,
) -> Option<DataConsentDialog> {
    recognize_data_consent_text(&screen.contents(), input_line)
}

/// What the caller read of the input line the agent takes the next message in,
/// by the way that agent draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputLine {
    /// None on screen, or nobody has measured how the agent draws it.
    NotRead,
    /// A row with the agent's prompt mark and nothing drawn around it (codex).
    /// A dialog's focused row can look the same.
    Unframed,
    /// The input line between its rules, in its box or in its block. No dialog
    /// looks like that, whatever text the line holds.
    Framed,
}

/// [`recognize_data_consent_dialog`] over a screen's text, one row per line.
///
/// The agent's composer decides first: a screen that shows the input line for
/// the next message is no dialog, and what it says about data is the agent's
/// own output. `input_line` is the caller's reading of it by the agent's
/// measured input line; the input lines that can be told by their rows alone
/// ([`is_composer_row`]) are read here as well. A dialog may draw its focus
/// with the glyph of an input line, so where nothing is drawn around the line,
/// a pointer inside a dialog is no composer ([`focus_on_dialog`]).
///
/// Without a composer it fails closed (§ Data-Consent Dialogs, "hold when
/// unsure"):
///
/// - heading and checkbox, with or without the footer; above a numbered menu
///   the checkbox has to ask for the data or for consent;
/// - heading and footer, the checkbox not read;
/// - a checkbox alone whose label asks for the data ([`asks_to_share`]), and
///   with the footer also one that says "I agree";
/// - a yes/no menu or prompt whose question asks for the person's data
///   ([`consent_menu`]).
///
/// A heading alone is none of these: an agent's output can mention data
/// sharing. Neither is a checkbox that only names telemetry: it may be an
/// option of a question the agent asks.
pub fn recognize_data_consent_text(text: &str, input_line: InputLine) -> Option<DataConsentDialog> {
    let rows: Vec<String> = text.lines().map(strip_frame).collect();
    let composer = match input_line {
        InputLine::Framed => true,
        InputLine::Unframed => !focus_on_dialog(&rows),
        InputLine::NotRead => false,
    };
    if composer {
        return None;
    }
    let has_footer = rows.iter().any(|row| contains_any(&row.to_lowercase(), DATA_CONSENT_FOOTERS));
    let headings: Vec<usize> = (0..rows.len())
        .filter(|&at| {
            rows[at].chars().count() <= DATA_CONSENT_HEADING_MAX_CHARS
                && contains_any(&rows[at].to_lowercase(), DATA_CONSENT_HEADINGS)
        })
        .collect();
    // Every checkbox row with no composer below it.
    let boxes: Vec<ConsentBox> = rows
        .iter()
        .enumerate()
        .filter(|(at, _)| !composer_below(&rows, *at))
        .filter_map(|(at, row)| {
            let (ticked, label, drawn) = checkbox_row(row)?;
            Some(ConsentBox {
                at,
                ticked,
                label: label.to_lowercase(),
                drawn,
            })
        })
        .collect();
    let dialog = |heading: Option<usize>, consent: Option<&ConsentBox>| DataConsentDialog {
        heading: heading.map(|at| rows[at].clone()).unwrap_or_default(),
        consent_row: consent.map(|found| found.drawn.clone()).unwrap_or_default(),
        ticked: consent.is_some_and(|found| found.ticked),
    };
    // Every heading is tried: the agent may name data sharing above the dialog.
    for &heading in &headings {
        let consent = boxes.iter().find(|found| {
            found.at > heading
                && found.at <= heading + DATA_CONSENT_ROW_REACH
                && contains_any(&found.label, DATA_CONSENT_ASKS)
                // With a numbered menu below, the heading and the box may be the
                // agent's output above a question of its own.
                && (!numbered_below(&rows, found.at)
                    || asks_to_share(&found.label)
                    || agrees(&found.label))
        });
        if consent.is_some() {
            // A checkbox that names the data can be found as the heading itself. The dialog is
            // then told by that first box, not by the next one.
            let first =
                boxes.iter().find(|found| found.at == heading && asks_to_share(&found.label));
            return Some(dialog(Some(heading), first.or(consent)));
        }
    }
    if has_footer {
        let below = |&&at: &&usize| !composer_below(&rows, at) && !numbered_below(&rows, at);
        if let Some(&heading) = headings.iter().find(below) {
            return Some(dialog(Some(heading), None));
        }
    }
    let alone = boxes.iter().find(|found| {
        !found.drawn.starts_with(ROUND_MARKS)
            && !numbered_below(&rows, found.at)
            && (asks_to_share(&found.label)
                || (agrees(&found.label)
                    && (has_footer || contains_word(&found.label, "help improve"))))
    });
    if alone.is_some() {
        return Some(dialog(None, alone));
    }
    consent_menu(&rows).map(|consent_row| DataConsentDialog {
        heading: String::new(),
        consent_row,
        ticked: false,
    })
}

/// A checkbox row of the screen.
struct ConsentBox {
    at: usize,
    ticked: bool,
    /// The label after the box, in lower case.
    label: String,
    /// The row from its box on.
    drawn: String,
}

/// Whether `label` (lower case) says that the person agrees to something.
fn agrees(label: &str) -> bool {
    contains_any(
        label,
        &["i agree", "agree to", "i consent", "consent to", "i accept"],
    )
}

/// Whether `text` (lower case) says whose the data is.
fn says_whose(text: &str) -> bool {
    contains_any(text, &["your", "my", "anonymous", "anonymized"])
}

/// Whether `text` (lower case) names data about the person's use: by its kind
/// ([`SHARED_DATA`]), or by the plain word when `theirs` says it is the
/// person's. "Send data to the bucket" is a step of a task.
fn names_shared_data(text: &str, theirs: bool) -> bool {
    contains_any(text, SHARED_DATA)
        || (theirs && contains_any(text, &["data", "usage", "statistics"]))
}

/// Whether `label` (lower case), of a checkbox or a `[y/N]` prompt, asks for
/// data about the person's use: a verb that gives it away ("share", "send"), or
/// consent, and the data.
fn asks_to_share(label: &str) -> bool {
    let theirs = says_whose(label) || agrees(label) || contains_word(label, "improve");
    names_shared_data(label, theirs)
        && (agrees(label)
            || contains_any(
                label,
                &["share", "sharing", "send", "sending", "consent", "opt in"],
            ))
}

/// Whether `text` (lower case), the question of a yes/no menu, asks for the
/// person's data. Agents ask yes/no questions about any feature, so this is
/// stricter than [`asks_to_share`]: it says whose the data is ("share your
/// usage data"), or that it helps to improve the product, or that
/// conversations train a model.
fn asks_for_my_data(text: &str) -> bool {
    let whose = says_whose(text);
    let data = names_shared_data(text, whose);
    let conversations = contains_any(text, SHARED_CONVERSATIONS);
    let gives = contains_any(
        text,
        &[
            "share", "sharing", "send", "sending", "collect", "allow", "opt in",
        ],
    );
    let improves = contains_any(text, &["help improve", "help us improve"]);
    (whose && gives && (contains_any(text, SHARED_DATA) || conversations))
        || (improves && (data || conversations))
        || (whose && conversations && contains_any(text, &["train", "training"]))
}

/// The consent row of a **yes/no menu** or prompt that asks for the person's
/// data: the first option, or the prompt's row. Three forms, each with no
/// composer below it:
///
/// - a numbered menu (`❯ 1. Yes`, `2. No`) whose first option is an answer
///   ([`starts_with_answer`]);
/// - two such options without numbers, one of them focused;
/// - a last row that ends with `[y/N]` or the like.
///
/// The question is the paragraph directly above, or the options themselves. A
/// paragraph that shows a command (`$ …`) is the agent's request to run it, and
/// an option that offers not to ask again quotes that command: neither asks
/// for data.
fn consent_menu(rows: &[String]) -> Option<String> {
    let last = rows.iter().rposition(|row| has_text(row))?;
    if ends_with_yes_no(&rows[last]) {
        return asks_to_share(&paragraph_ending_at(rows, last)).then(|| rows[last].clone());
    }
    let numbered = (0..rows.len()).rev().find(|&at| {
        option_number(&rows[at]) == Some(1)
            && rows[at + 1..].iter().any(|row| option_number(row) == Some(2))
    });
    let (first, options) = match numbered {
        Some(first) => {
            let options = rows[first..].iter().filter(|row| option_number(row).is_some());
            (first, options.collect::<Vec<_>>())
        }
        None => {
            let focused = rows.iter().rposition(|row| points_at_answer(row))?;
            let answer = |at: usize| rows.get(at).is_some_and(|row| starts_with_answer(row));
            let first = match focused.checked_sub(1) {
                Some(above) if answer(above) => above,
                _ if answer(focused + 1) => focused,
                _ => return None,
            };
            (first, vec![&rows[first], &rows[first + 1]])
        }
    };
    if !starts_with_answer(&rows[first]) || composer_below(rows, first) {
        return None;
    }
    let question = rows[..first]
        .iter()
        .rposition(|row| has_text(row))
        .map(|end| paragraph_ending_at(rows, end))
        .unwrap_or_default();
    let options = options.iter().map(|row| row.to_lowercase());
    let asked = asks_for_my_data(&question)
        || options
            .filter(|option| !option.contains("ask again"))
            .any(|option| asks_for_my_data(&option));
    asked.then(|| option_label(&rows[first]).to_string())
}

/// The rows of the paragraph that ends at `end`, joined, in lower case; empty
/// when one of them shows a command (`$ …`). At most
/// [`DATA_CONSENT_ROW_REACH`] rows.
fn paragraph_ending_at(rows: &[String], end: usize) -> String {
    let paragraph: Vec<&String> = rows[..=end]
        .iter()
        .rev()
        .take(DATA_CONSENT_ROW_REACH)
        .take_while(|row| has_text(row))
        .collect();
    if paragraph.iter().any(|row| row.starts_with('$')) {
        return String::new();
    }
    let rows: Vec<&str> = paragraph.iter().rev().map(|row| row.as_str()).collect();
    rows.join(" ").to_lowercase()
}

/// Whether a row says anything: not blank, and no rule or edge.
fn has_text(row: &str) -> bool {
    row.chars().any(char::is_alphanumeric)
}

/// Whether a row ends by asking for `y` or `n` (`[y/N]`, `(yes/no)`).
fn ends_with_yes_no(row: &str) -> bool {
    let row = row.to_lowercase();
    let row = row.trim_end_matches([' ', ':', '?', '>']);
    ["(y/n)", "[y/n]", "(yes/no)", "[yes/no]"]
        .iter()
        .any(|choice| row.ends_with(choice))
}

/// A row without the pointer drawn before it.
fn without_pointer(row: &str) -> &str {
    row.trim_start_matches(POINTERS).trim_start()
}

/// The number of a menu's option row (`❯ 1. Yes`, `2) No`); `None` for any
/// other row.
fn option_number(row: &str) -> Option<u32> {
    let label = without_pointer(row);
    let digits = label.chars().take_while(char::is_ascii_digit).count();
    label[digits..].starts_with(['.', ')']).then(|| label[..digits].parse().ok())?
}

/// An option row's label, without its pointer and number.
fn option_label(row: &str) -> &str {
    let label = without_pointer(row);
    if option_number(row).is_none() {
        return label;
    }
    label.trim_start_matches(|c: char| c.is_ascii_digit())[1..].trim_start()
}

/// Whether an option row starts with a dialog's answer ("Yes, share it",
/// "Accept terms"), which is what tells a consent menu from a list.
fn starts_with_answer(row: &str) -> bool {
    let label = option_label(row).to_lowercase();
    DIALOG_ANSWERS.iter().any(|answer| {
        label
            .strip_prefix(answer)
            .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
    })
}

/// Whether a focused row's whole label is a dialog's answer, or it starts "Yes,"
/// or "No,".
fn points_at_answer(row: &str) -> bool {
    let label = without_pointer(row).to_lowercase();
    row.starts_with(POINTERS)
        && (DIALOG_ANSWERS.contains(&label.trim_end_matches(['.', '!']))
            || label.starts_with("yes,")
            || label.starts_with("no,"))
}

/// Whether the last row with a pointer shows the focus inside a dialog: at a
/// checkbox, a button (`[Done]`, `Continue`), an answer or a numbered option,
/// with the dialog's text directly above it or another choice directly below.
/// An unframed input line that holds the same words ("continue") stands alone
/// between blank rows.
fn focus_on_dialog(rows: &[String]) -> bool {
    let Some(at) = rows.iter().rposition(|row| row.starts_with(POINTERS)) else {
        return false;
    };
    (in_dialog(&rows[at]) || option_number(&rows[at]).is_some())
        && (at.checked_sub(1).is_some_and(|above| has_text(&rows[above]))
            || choice_at(rows, at + 1))
}

/// Whether a row that starts with a pointer is a row of a dialog.
fn in_dialog(row: &str) -> bool {
    checkbox_row(row).is_some() || is_button(without_pointer(row)) || points_at_answer(row)
}

/// Whether a label is a button in brackets (`[Done]`, `[Not now]`): letters
/// alone. An input line starts with a bracket too when it holds a collapsed
/// paste (`[Pasted text #1 +20 lines]`) or a message that opens with one.
fn is_button(label: &str) -> bool {
    label
        .strip_prefix('[')
        .and_then(|rest| rest.split_once(']'))
        .is_some_and(|(name, _)| {
            name.contains(char::is_alphabetic)
                && name.chars().all(|c| c.is_alphabetic() || c == ' ')
        })
}

/// Whether row `at` is a choice of a dialog: a checkbox, a button, a numbered
/// option or an answer.
fn choice_at(rows: &[String], at: usize) -> bool {
    rows.get(at).is_some_and(|row| {
        checkbox_row(row).is_some()
            || is_button(without_pointer(row))
            || option_number(row).is_some()
            || starts_with_answer(row)
    })
}

/// The most rows an input line's text takes between its two edges.
const INPUT_LINE_MAX_ROWS: usize = 20;

/// Whether row `at` is the first row between two drawn edges, as an input line
/// in a box or between rules is (Gemini CLI, Qwen Code).
fn between_edges(rows: &[String], at: usize) -> bool {
    at.checked_sub(1).is_some_and(|above| is_edge(&rows[above]))
        && rows[at + 1..].iter().take(INPUT_LINE_MAX_ROWS).any(|row| is_edge(row))
}

/// Whether a row is a drawn edge: a line of rule or half-block characters.
fn is_edge(row: &str) -> bool {
    const LINE: &[char] = &['\u{2500}', '\u{2501}', '\u{2550}', '\u{2580}', '\u{2584}'];
    !has_text(row) && row.chars().filter(|c| LINE.contains(c)).count() >= 8
}

/// Whether row `at` is the input line the agent takes the next message in. With
/// an edge above and below it is one whatever text it holds, unless it is a
/// checkbox or has another choice below it. Otherwise its glyph tells: `❯` or
/// `›` with anything but an option after it, or a `>` with nothing or the
/// agent's placeholder after it.
fn is_composer_row(rows: &[String], at: usize) -> bool {
    let row = rows[at].as_str();
    let label = without_pointer(row);
    if row.starts_with(['\u{276f}', '\u{203a}', '>']) && between_edges(rows, at) {
        return checkbox_row(row).is_none() && !choice_at(rows, at + 1);
    }
    match row.chars().next() {
        Some('\u{276f}' | '\u{203a}') => option_number(row).is_none() && !in_dialog(row),
        Some('>') => {
            let label = label.to_lowercase();
            label.is_empty() || COMPOSER_PLACEHOLDERS.iter().any(|text| label.starts_with(text))
        }
        _ => false,
    }
}

/// Whether the agent's composer is below row `at`: what is above it is the
/// agent's own output, such as its to-do list.
fn composer_below(rows: &[String], at: usize) -> bool {
    (at + 1..rows.len()).any(|below| is_composer_row(rows, below))
}

/// Whether a numbered menu is below row `at`: the row then belongs to the
/// menu's question, or to the output above it.
fn numbered_below(rows: &[String], at: usize) -> bool {
    rows[at + 1..].iter().any(|row| option_number(row).is_some())
}

/// A row without the frame a dialog may draw around it (`│ … │`, `┃`, `║`,
/// `|`), trimmed.
fn strip_frame(row: &str) -> String {
    const FRAME: &[char] = &['\u{2502}', '\u{2503}', '\u{2551}', '|'];
    row.trim().trim_matches(FRAME).trim().to_string()
}

/// A checkbox row: whether its box holds a mark, the label after the box,
/// and the row from the box on. Any focus pointer before the box is skipped;
/// any non-blank mark inside `[…]` reads as ticked, so an unfamiliar glyph
/// fails closed. A radio button (`(•)`) is read by its known marks alone.
fn checkbox_row(row: &str) -> Option<(bool, &str, String)> {
    let from_box = row.trim_start_matches(|c: char| {
        !(c == '[' || c == '(' || c.is_alphanumeric() || BOX_GLYPHS.contains(&c))
    });
    if let Some(rest) = from_box.strip_prefix('[') {
        let close = rest.find(']')?;
        let mark = rest[..close].trim();
        // At most three characters: a mark with its presentation selector
        // (`✔︎`) is a box, a button such as `[Done]` is not.
        if mark.chars().count() > 3 {
            return None;
        }
        return Some((!mark.is_empty(), &rest[close + 1..], from_box.to_string()));
    }
    if let Some(rest) = from_box.strip_prefix('(') {
        let close = rest.find(')')?;
        let mark = rest[..close].trim();
        let blank = close > 0 && mark.is_empty();
        return (blank || RADIO_MARKS.contains(&mark))
            .then(|| (!blank, &rest[close + 1..], from_box.to_string()));
    }
    let glyph = from_box.chars().next()?;
    if BOX_GLYPHS.contains(&glyph) {
        let label = &from_box[glyph.len_utf8()..];
        return Some((
            !BOX_GLYPHS_UNTICKED.contains(&glyph),
            label,
            from_box.to_string(),
        ));
    }
    None
}

/// Whether `haystack` contains one of `words` as [`contains_word`] reads it.
fn contains_any(haystack: &str, words: &[&str]) -> bool {
    words.iter().any(|word| contains_word(haystack, word))
}

/// Whether `haystack` contains `word` as a whole word (or phrase): not
/// preceded or followed by a letter or digit, so `disagree` is not `agree`
/// and `metadata used` is not `data use`.
fn contains_word(haystack: &str, word: &str) -> bool {
    haystack.match_indices(word).any(|(at, _)| {
        let before = haystack[..at].chars().next_back();
        let after = haystack[at + word.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    /// Where the captured safety-prompt frames live. The loader geometry is
    /// the one `tests/agent_question_tui.rs` uses, so one directory holds
    /// every golden screen of this crate.
    fn golden_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden-screens")
    }

    /// Load a golden screen into a settled 24x80 vt100 screen, exactly as
    /// `tests/agent_question_tui.rs` does.
    fn golden(name: &str) -> vt100::Parser {
        let path = golden_dir().join(format!("{name}.screen"));
        let bytes =
            std::fs::read(&path).unwrap_or_else(|e| panic!("read golden {}: {e}", path.display()));
        parse_frame_bytes(&bytes)
    }

    fn parse_frame_bytes(bytes: &[u8]) -> vt100::Parser {
        let mut parser = vt100::Parser::new(24, 80, 0);
        // Terminals expect CRLF; the golden files use LF.
        let crlf = bytes
            .iter()
            .flat_map(|&b| {
                if b == b'\n' {
                    vec![b'\r', b'\n']
                } else {
                    vec![b]
                }
            })
            .collect::<Vec<u8>>();
        parser.process(&crlf);
        parser
    }

    fn frame(text: &str) -> vt100::Parser {
        parse_frame_bytes(text.as_bytes())
    }

    /// Claude Code's start screen right after the user submits a prompt is
    /// not a question: the banner's working-directory row above the prompt,
    /// wrapped under its `❯`, once parked a phantom question whose prompt
    /// was the banner and whose options were the prompt's two rows.
    #[test]
    fn claude_start_banner_over_a_submitted_prompt_is_not_a_question() {
        let parser = frame(concat!(
            " \u{2590}\u{259b}\u{2588}\u{2588}\u{2588}\u{259c}\u{258c}   Claude Code v2.1.322\n",
            "\u{259d}\u{259c}\u{2588}\u{2588}\u{2588}\u{2588}\u{2588}\u{259b}\u{2598}  Sonnet 4.5 \u{b7} API Usage Billing\n",
            "  \u{259d}\u{259d}   \u{259d}\u{259d}   /workspace/claude_code_all_events\n",
            "\n",
            "\u{276f} Create a utils module for the project. Read the existing config, search for\n",
            "  related patterns, then create and refine the module.\n",
        ));
        assert_eq!(
            recognize(QuestionAgent::Claude, parser.screen()),
            None,
            "the start banner was recognized as a question. Frame:\n{}",
            parser.screen().contents()
        );
        assert!(is_claude_banner(
            "  \u{259d}\u{259d}   \u{259d}\u{259d}   /work"
        ));
        assert!(!is_claude_banner("Which database should we use?"));
    }

    /// Claude Code's composer is not a question: neither a prompt typed into
    /// it nor the slash-command menu `/exit` opens (the recorder took both
    /// for `AskUserQuestion` pickers, and the WebUI's recordings showed them
    /// as resolved agent questions). The genuine pickers still match.
    #[test]
    fn claude_composer_and_its_slash_menu_are_not_questions() {
        for name in [
            "claude_negative_composer_typed_prompt",
            "claude_negative_composer_slash_menu",
        ] {
            let parser = golden(name);
            assert_eq!(
                recognize(QuestionAgent::Claude, parser.screen()),
                None,
                "{name}: the composer was recognized as a question. Frame:\n{}",
                parser.screen().contents()
            );
        }
        for name in ["claude_single_choice", "claude_multi_choice"] {
            let parser = golden(name);
            assert!(
                recognize(QuestionAgent::Claude, parser.screen()).is_some(),
                "{name}: the AskUserQuestion recognizer stopped matching"
            );
        }
        // An older-layout picker whose header is ruled off still matches.
        let parser = frame(&format!(
            "Auth method\n{}\nWhich auth method?\n  ❯ JWT\n    Session cookies\n",
            "─".repeat(40)
        ));
        assert!(recognize(QuestionAgent::Claude, parser.screen()).is_some());
    }

    /// Every golden safety-prompt screen, with the reason it records and the
    /// label of the option that lets the command run.
    const SAFETY_GOLDENS: &[(&str, RemovalTool, &str, &str)] = &[
        (
            "claude_safety_272_rm_critical_path",
            RemovalTool::Rm,
            "critical path:",
            "Yes",
        ),
        // The same cause as above with a target long enough for Claude Code's
        // renderer to break it across rows behind its wrap gutter (` │ `).
        // Captured from `rm -rf ~` in a deep workspace path.
        (
            "claude_safety_272_rm_critical_path_wrapped",
            RemovalTool::Rm,
            "critical path:",
            "Yes",
        ),
        // `rm -rf .`: the reason wraps at a space AND then mid-path, so the
        // cause is reassembled from three rows.
        (
            "claude_safety_272_rm_workspace_ancestor",
            RemovalTool::Rm,
            "working directory or its ancestor:",
            "Yes",
        ),
        (
            "claude_safety_272_rm_possibly_empty_variable",
            RemovalTool::Rm,
            "possibly-empty variable path:",
            "Yes",
        ),
        (
            "claude_safety_272_rmdir_critical_path",
            RemovalTool::Rmdir,
            "critical path:",
            "Yes",
        ),
        (
            "claude_safety_272_rmdir_unresolvable_target",
            RemovalTool::Rmdir,
            "statically-unresolvable target:",
            "Yes",
        ),
        // 2.1.300 redraws the panel (a framed block with dashed rules, the
        // description above the command), rewords the possibly-empty-variable
        // body so that it names the invocation and suggests a `${VAR:?}`
        // guard, and adds a live auto-deny countdown row between the reason
        // and the question. Every one of those must leave recognition
        // unaffected, which is why the goldens carry the version.
        (
            "claude_safety_300_rm_possibly_empty_variable",
            RemovalTool::Rm,
            "possibly-empty variable path:",
            "Yes",
        ),
        (
            "claude_safety_300_rm_command_substitution",
            RemovalTool::Rm,
            "statically-unresolvable target:",
            "Yes",
        ),
        // `bash -c 'rm -rf /'`, which 2.1.272 ran unprompted. 2.1.300's
        // inline-shell re-check runs the WHOLE bash permission check on the
        // extracted script, so the cause it reports is the critical-path one
        // the bare command would have given — measured, not inferred.
        (
            "claude_safety_300_rm_inline_shell",
            RemovalTool::Rm,
            "critical path: /",
            "Yes",
        ),
    ];

    /// Screens that must NOT be recognized as a safety prompt.
    const SAFETY_NEGATIVE_GOLDENS: &[&str] = &[
        // `AskUserQuestion` pickers: a question for the person, answered by
        // the `permissions`/question path, never by the safety gate.
        "claude_single_choice",
        "claude_multi_choice",
        // An ordinary Claude Code tool-permission prompt: the same
        // "Do you want to proceed?" and the same numbered options, but no
        // `dangerousRemoval` reason line. `--auto-answer permissions` covers
        // it; the safety gate must not.
        "claude_safety_negative_permission_prompt",
        // A transcript that quotes the reason line with no live option list.
        "claude_safety_negative_transcript_mention",
    ];

    /// This is the S1 verification test
    /// `test_claude_safety_prompt_recognizer_goldens`.
    ///
    /// @tag safety-prompts
    /// @spec specs/3rd-Party-Agents/Claude-Code-Safety-Prompts.md
    #[test]
    fn test_claude_safety_prompt_recognizer_goldens() {
        // 1. Every captured safety-prompt screen is identified, with its
        //    cause and its accepting option.
        for (name, tool, cause_prefix, accepting_label) in SAFETY_GOLDENS {
            let parser = golden(name);
            let recognized = recognize_claude_safety_prompt(parser.screen()).unwrap_or_else(|| {
                panic!(
                    "{name}: the recognizer did not identify the captured safety prompt. \
                         Frame:\n{}",
                    parser.screen().contents()
                )
            });
            assert_eq!(recognized.agent, QuestionAgent::Claude, "{name}");
            assert_eq!(recognized.tool, *tool, "{name}: {recognized:?}");
            assert!(
                recognized.cause.starts_with(cause_prefix),
                "{name}: cause {:?} does not start with {cause_prefix:?}",
                recognized.cause
            );
            assert!(
                recognized
                    .reason
                    .starts_with(&format!("Dangerous {} operation on ", tool.as_str())),
                "{name}: reason {:?}",
                recognized.reason
            );
            // The accepting option: named, and distinct from the refusing one.
            assert_eq!(
                recognized.accepting_option().label,
                *accepting_label,
                "{name}: {recognized:?}"
            );
            let refusing = recognized.rejecting_option().label.to_ascii_lowercase();
            assert!(
                refusing == "no" || refusing.starts_with("no,") || refusing.starts_with("no "),
                "{name}: the refusing option is {:?}",
                recognized.rejecting_option().label
            );
            assert_ne!(
                recognized.accepting_index, recognized.rejecting_index,
                "{name}"
            );
            // Claude Code focuses "Yes" by default, so refusing is never a
            // bare Enter and accepting is never a blind keystroke sequence.
            let accept = safety_prompt_keystrokes(&recognized, SafetyPromptAnswer::Accept);
            let refuse = safety_prompt_keystrokes(&recognized, SafetyPromptAnswer::Refuse);
            assert_eq!(accept.last(), Some(&Keystroke::Enter), "{name}: {accept:?}");
            assert_eq!(refuse.last(), Some(&Keystroke::Enter), "{name}: {refuse:?}");
            assert_ne!(accept, refuse, "{name}: both answers send the same keys");
            let focused = recognized.focused_index();
            assert_eq!(
                accept.len() - 1,
                recognized.accepting_index.abs_diff(focused),
                "{name}: {accept:?}"
            );
            assert_eq!(
                refuse.len() - 1,
                recognized.rejecting_index.abs_diff(focused),
                "{name}: {refuse:?}"
            );

            // The generic question recognizer must NOT claim this screen: it
            // belongs to the `safety-prompts` category, and a generic answer
            // driver selecting its focused option would select "Yes".
            assert!(
                recognize(QuestionAgent::Claude, parser.screen()).is_none(),
                "{name}: the AskUserQuestion recognizer matched a safety prompt"
            );
        }

        // 2. Negative goldens.
        for name in SAFETY_NEGATIVE_GOLDENS {
            let parser = golden(name);
            assert!(
                recognize_claude_safety_prompt(parser.screen()).is_none(),
                "{name}: recognized as a safety prompt. Frame:\n{}",
                parser.screen().contents()
            );
        }
        // The AskUserQuestion goldens must still be recognized as questions:
        // the safety recognizer's existence must not have blinded the
        // question path.
        for name in ["claude_single_choice", "claude_multi_choice"] {
            let parser = golden(name);
            assert!(
                recognize(QuestionAgent::Claude, parser.screen()).is_some(),
                "{name}: the AskUserQuestion recognizer stopped matching"
            );
        }

        // 3. Ordinary output: a transcript, a blank screen, and a composer.
        for (label, text) in [
            ("empty", ""),
            (
                "transcript",
                "● I removed the build directory.\n  ⎿  Done\n\n❯ \n",
            ),
            (
                "compiler diagnostics",
                "error[E0308]: mismatched types\n  --> src/lib.rs:12:5\n   |\n12 |     Ok(())\n",
            ),
            (
                "the words without the layout",
                "Do you want to proceed?\nDangerous rm operation on critical path: /\n",
            ),
        ] {
            let parser = frame(text);
            assert!(
                recognize_claude_safety_prompt(parser.screen()).is_none(),
                "ordinary output ({label}) was recognized as a safety prompt"
            );
        }
    }

    /// The two facts milestone S3 reads off the same screen: the command the
    /// agent proposed (which every acceptance must be logged with) and the
    /// deadline the agent states (which bounds how long the gate has).
    ///
    /// Both layouts are covered, because they disagree about where the
    /// command sits and about whether a countdown exists at all.
    /// @spec specs/Agent-Safety-Prompts.md § "Auto-accepting safety prompts"
    #[test]
    fn safety_prompt_carries_the_proposed_command_and_any_deadline() {
        // 2.1.272: the command is the first row under `Bash command`, and no
        // countdown row exists because nothing arms it on that version.
        for (name, command) in [
            ("claude_safety_272_rm_critical_path", "rm -rf /"),
            ("claude_safety_272_rm_critical_path_wrapped", "rm -rf ~"),
            ("claude_safety_272_rm_workspace_ancestor", "rm -rf ."),
            (
                "claude_safety_272_rm_possibly_empty_variable",
                "rm -rf $AH_PROBE_EMPTY/*",
            ),
            ("claude_safety_272_rmdir_critical_path", "rmdir /"),
            (
                "claude_safety_272_rmdir_unresolvable_target",
                "rmdir -p build/a/*",
            ),
        ] {
            let parser = golden(name);
            let recognized =
                recognize_claude_safety_prompt(parser.screen()).expect("a safety prompt");
            assert_eq!(
                recognized.proposed_command.as_deref(),
                Some(command),
                "{name}"
            );
            assert_eq!(
                recognized.auto_deny_in, None,
                "{name}: 2.1.272 states no deadline"
            );
        }

        // 2.1.300: the command sits inside a dashed frame, below the
        // description, and the countdown row states the remaining time.
        for (name, command) in [
            (
                "claude_safety_300_rm_possibly_empty_variable",
                "rm -rf $AH_PROBE_EMPTY/*",
            ),
            (
                "claude_safety_300_rm_command_substitution",
                "rm -rf \"$(pwd)\"",
            ),
            ("claude_safety_300_rm_inline_shell", "bash -c 'rm -rf /'"),
        ] {
            let parser = golden(name);
            let recognized =
                recognize_claude_safety_prompt(parser.screen()).expect("a safety prompt");
            assert_eq!(
                recognized.proposed_command.as_deref(),
                Some(command),
                "{name}"
            );
            assert_eq!(
                recognized.auto_deny_in,
                Some(Duration::from_secs(118)),
                "{name}: the captured countdown reads 1:58"
            );
        }

        // A screen whose panel and tool-call line have both scrolled away
        // still recognizes — with no command. The caller logs "unknown"; it
        // must never read a missing command as permission to answer quietly.
        let parser = frame(concat!(
            "Dangerous rm operation on critical path: /\n",
            "\n",
            "Do you want to proceed?\n",
            "❯ 1. Yes\n",
            "  2. No\n",
        ));
        let recognized = recognize_claude_safety_prompt(parser.screen()).expect("a safety prompt");
        assert_eq!(recognized.proposed_command, None);
        assert_eq!(recognized.auto_deny_in, None);
    }

    /// A command the screen does not show whole is reported as no command,
    /// never as the part that is visible.
    ///
    /// The gate parks on a delivery wrapper or an escaping shape anywhere in
    /// the **full** proposed command, and on a command it could not read
    /// whole. An excerpt defeats both: the wrapper on the row the recognizer
    /// did not read is never judged, and nothing says the text is partial.
    /// Claude Code 2.1.322 draws a multi-line command, and a long one it
    /// wraps, as rows behind its `│ ` gutter with no mark telling a wrapped
    /// row from a new line (measured on its tool-permission panel, which
    /// shares this panel's frame), so a command on more than one row cannot
    /// be read back exactly. The screens below are reconstructions on the
    /// measured frames; the 2.1.272 multi-line layout is unmeasured, which is
    /// the reason the recognizer must not claim to read it.
    /// @spec specs/Agent-Safety-Prompts.md § "Auto-accepting safety prompts"
    #[test]
    fn safety_prompt_reports_no_command_it_cannot_read_whole() {
        let rule = "╌".repeat(80);
        let filled_token = "a".repeat(77);
        let tail = concat!(
            " Dangerous rm operation on critical path: /\n",
            "\n",
            " Do you want to proceed?\n",
            " ❯ 1. Yes\n",
            "   2. No\n",
        );
        let cases = [
            (
                "2.1.300 frame, a two-line command behind the gutter",
                format!(
                    " Bash command\n S1 catalogue candidate\n{rule}\n │ rm -rf /tmp/x\n │ ssh host rm -rf /\n{rule}\n{tail}"
                ),
            ),
            (
                "2.1.300 frame, a filled first row whose break hides the next word",
                format!(
                    " Bash command\n S1 catalogue candidate\n{rule}\n │ {filled_token}\n │ ssh host rm -rf /\n{rule}\n{tail}"
                ),
            ),
            (
                "2.1.300 frame whose closing rule is off the screen",
                format!(" Bash command\n S1 catalogue candidate\n{rule}\n rm -rf /tmp/x\n{tail}"),
            ),
            (
                "2.1.272 layout, a two-line command with no description",
                format!(
                    "● Bash(rm -rf /tmp/x\n       ssh host rm -rf /)\n  ⎿  Waiting…\n\n Bash command\n\n   rm -rf /tmp/x\n   ssh host rm -rf /\n\n{tail}"
                ),
            ),
            (
                "panel gone, a tool-call line that continues on the next row",
                format!("● Bash(echo $(date)\n       ssh host rm -rf /)\n  ⎿  Waiting…\n\n{tail}"),
            ),
        ];
        for (label, text) in cases {
            let parser = frame(&text);
            let recognized = recognize_claude_safety_prompt(parser.screen())
                .unwrap_or_else(|| panic!("{label}: a safety prompt. Frame:\n{text}"));
            assert_eq!(
                recognized.proposed_command, None,
                "{label}: only part of the command is on the screen"
            );
        }

        // Vacuity guard: the same frames with a one-row command still read it,
        // so the cases above fail on the multi-row command and nothing else.
        for (label, text) in [
            (
                "2.1.300 frame",
                format!(
                    " Bash command\n S1 catalogue candidate\n{rule}\n rm -rf /tmp/x\n{rule}\n{tail}"
                ),
            ),
            (
                "2.1.272 layout",
                format!(
                    "● Bash(rm -rf /tmp/x)\n  ⎿  Waiting…\n\n Bash command\n\n   rm -rf /tmp/x\n   S1 catalogue candidate\n\n{tail}"
                ),
            ),
            (
                "panel gone, a one-row tool-call line",
                format!("● Bash(rm -rf /tmp/x)\n  ⎿  Waiting…\n\n{tail}"),
            ),
        ] {
            let parser = frame(&text);
            let recognized = recognize_claude_safety_prompt(parser.screen())
                .unwrap_or_else(|| panic!("{label}: a safety prompt. Frame:\n{text}"));
            assert_eq!(
                recognized.proposed_command.as_deref(),
                Some("rm -rf /tmp/x"),
                "{label}"
            );
        }
    }

    /// The reason-line parser, which is the discriminator the whole
    /// recognizer rests on.
    #[test]
    fn safety_reason_line_parsing() {
        let (tool, reason, cause) =
            parse_safety_reason("  Dangerous rm operation on critical path: /  ")
                .expect("a critical-path reason");
        assert_eq!(tool, RemovalTool::Rm);
        assert_eq!(reason, "Dangerous rm operation on critical path: /");
        assert_eq!(cause, "critical path: /");

        let (tool, _, cause) = parse_safety_reason(
            "Dangerous rmdir operation on working directory or its ancestor: ..",
        )
        .expect("an rmdir reason");
        assert_eq!(tool, RemovalTool::Rmdir);
        assert_eq!(cause, "working directory or its ancestor: ..");

        // Not the reason line: another tool, the long explanation body, and
        // unrelated text.
        for line in [
            "Dangerous shred operation on critical path: /",
            "Dangerous rm operation detected: '/'",
            "Dangerous",
            "rm operation on critical path: /",
            "",
        ] {
            assert!(
                parse_safety_reason(line).is_none(),
                "{line:?} parsed as a reason line"
            );
        }

        // A wrapped reason line: the row carries no cause, and the recognizer
        // reads it from the next row.
        let (tool, _, cause) =
            parse_safety_reason("Dangerous rm operation on").expect("a wrapped reason");
        assert_eq!(tool, RemovalTool::Rm);
        assert!(cause.is_empty());
        let wrapped = frame(concat!(
            " Dangerous rm operation on\n",
            " possibly-empty variable path: $V/*\n",
            "\n",
            " Do you want to proceed?\n",
            " \u{276f} 1. Yes\n",
            "   2. No\n",
        ));
        let recognized = recognize_claude_safety_prompt(wrapped.screen())
            .expect("a wrapped reason line is still recognized");
        assert_eq!(recognized.cause, "possibly-empty variable path: $V/*");

        // A reason line with no cause anywhere is not a prompt.
        let truncated = frame(concat!(
            " Dangerous rm operation on\n",
            "\n",
            " Do you want to proceed?\n",
            " \u{276f} 1. Yes\n",
            "   2. No\n",
        ));
        assert!(recognize_claude_safety_prompt(truncated.screen()).is_none());
    }

    /// The wrap gutter, which is what the reason line is actually drawn
    /// behind whenever the resolved target does not fit on one row. The real
    /// captures (`claude_safety_272_rm_critical_path_wrapped` and
    /// `..._rm_workspace_ancestor`) are the goldens for it; this pins the two
    /// join rules in isolation, because getting either wrong silently
    /// corrupts the reported cause rather than failing to match.
    #[test]
    fn claude_wrap_gutter_is_reassembled() {
        // A filled row whose straddling token could not have fitted on a row
        // of its own is a mid-token break, so the next segment joins with
        // nothing. These are the exact rows `rm -rf ~` produced on 2.1.272:
        // a 97-column path, filled to 79 and split.
        let filled = " \u{2502} Dangerous rm operation on critical path: /home/zahary/.cache/ah/cargo-target";
        assert_eq!(filled.chars().count(), 79);
        let wrapped = frame(&format!(
            "{filled}\n \u{2502} /da79f0fade0122b5/tmp/ah-safety-S9rx19/rw/runs/home_tilde/home\n\
             \n Do you want to proceed?\n \u{276f} 1. Yes\n   2. No\n"
        ));
        let recognized =
            recognize_claude_safety_prompt(wrapped.screen()).expect("a mid-token wrap");
        assert_eq!(
            recognized.cause,
            "critical path: /home/zahary/.cache/ah/cargo-target/da79f0fade0122b5/tmp/\
             ah-safety-S9rx19/rw/runs/home_tilde/home",
            "{recognized:?}"
        );

        // A row the renderer left short broke at a break it chose, so the next
        // segment joins with a space — even though the token that follows is
        // itself too long for a row, which is what makes this the case the
        // rule above must not claim. (`rm -rf .` on 2.1.272.)
        let short = frame(concat!(
            " \u{2502} Dangerous rm operation on working directory or its ancestor:\n",
            " \u{2502} /home/zahary/.cache/ah/cargo-target/da79f0fade0122b5/tmp/ah-safety-S9rx19/rw\n",
            " \u{2502} /runs/cwd_dot/work\n",
            "\n Do you want to proceed?\n \u{276f} 1. Yes\n   2. No\n",
        ));
        let recognized = recognize_claude_safety_prompt(short.screen()).expect("a space wrap");
        assert_eq!(
            recognized.cause,
            "working directory or its ancestor: /home/zahary/.cache/ah/cargo-target/\
             da79f0fade0122b5/tmp/ah-safety-S9rx19/rw/runs/cwd_dot/work",
            "{recognized:?}"
        );

        // A FILLED row that nonetheless broke at a space, because the next
        // token would not have fitted in what was left. This is 2.1.300's
        // possibly-empty-variable wording, and it is the case a
        // width-only rule gets wrong.
        let space_at_full_width = frame(concat!(
            " \u{2502} Dangerous rm operation on possibly-empty variable path: $AH_PROBE_EMPTY/* in\n",
            " \u{2502} `rm -rf $AH_PROBE_EMPTY/*` (rewrite it as \"${AH_PROBE_EMPTY:?}\"/* or use a\n",
            " \u{2502} literal path)\n",
            "\n Do you want to proceed?\n \u{276f} 1. Yes\n   2. No\n",
        ));
        let recognized = recognize_claude_safety_prompt(space_at_full_width.screen())
            .expect("a space wrap on a filled row");
        assert_eq!(
            recognized.cause,
            "possibly-empty variable path: $AH_PROBE_EMPTY/* in `rm -rf $AH_PROBE_EMPTY/*` \
             (rewrite it as \"${AH_PROBE_EMPTY:?}\"/* or use a literal path)",
            "{recognized:?}"
        );

        // A row without the gutter ends the block. 2.1.300 draws its auto-deny
        // countdown immediately below the reason with NO blank row between
        // them and no gutter of its own, so this is the layout that decides
        // whether the countdown gets swallowed into the cause.
        let countdown = frame(concat!(
            " \u{2502} Dangerous rm operation on statically-unresolvable target: command\n",
            " \u{2502} substitution output\n",
            " \u{26a0} Claude Code will automatically deny this request in 1:58, to avoid\n",
            " progress on an unattended session\n",
            "\n Do you want to proceed?\n \u{276f} 1. Yes\n   2. No\n",
        ));
        let recognized = recognize_claude_safety_prompt(countdown.screen())
            .expect("a countdown below the reason");
        assert_eq!(
            recognized.cause, "statically-unresolvable target: command substitution output",
            "{recognized:?}"
        );
        // The options still carry their real screen rows, which is what the
        // keystroke driver moves the cursor over.
        assert_eq!(recognized.options[0].row, 6);
        assert_eq!(recognized.options[1].row, 7);
    }

    /// A screen that has the reason line and the question but whose option
    /// list is broken (no focus, one option, two focused rows, a missing
    /// "No") is not a recognizable prompt: the driver could not answer it.
    #[test]
    fn safety_prompt_needs_a_well_formed_option_list() {
        let head = "\
 Bash command

 rm -rf /
 Clean up

 Dangerous rm operation on critical path: /

 Do you want to proceed?
";
        for (label, options) in [
            ("no options", ""),
            ("one option", " \u{276f} 1. Yes\n"),
            ("no focus", "   1. Yes\n   2. No\n"),
            ("two focused rows", " \u{276f} 1. Yes\n \u{276f} 2. No\n"),
            ("no refusal", " \u{276f} 1. Yes\n   2. Amend\n"),
            ("no acceptance", " \u{276f} 1. Maybe\n   2. No\n"),
        ] {
            let parser = frame(&format!("{head}{options}\n Esc to cancel\n"));
            assert!(
                recognize_claude_safety_prompt(parser.screen()).is_none(),
                "a prompt with {label} was recognized"
            );
        }
        // The control: the same head with a well-formed list IS recognized,
        // so the cases above fail for the reason claimed.
        let parser = frame(&format!(
            "{head} \u{276f} 1. Yes\n   2. No\n\n Esc to cancel\n"
        ));
        let recognized =
            recognize_claude_safety_prompt(parser.screen()).expect("the control prompt");
        assert_eq!(recognized.accepting_option().label, "Yes");
        assert_eq!(recognized.rejecting_option().label, "No");
        assert_eq!(
            safety_prompt_keystrokes(&recognized, SafetyPromptAnswer::Refuse),
            vec![Keystroke::Down, Keystroke::Enter]
        );
        assert_eq!(
            safety_prompt_keystrokes(&recognized, SafetyPromptAnswer::Accept),
            vec![Keystroke::Enter]
        );
    }

    /// Pin the golden directory contract: every name the test names exists,
    /// so a renamed capture fails here rather than in a confusing read error.
    #[test]
    fn safety_goldens_are_present() {
        let dir = golden_dir();
        for name in SAFETY_GOLDENS
            .iter()
            .map(|(name, ..)| *name)
            .chain(SAFETY_NEGATIVE_GOLDENS.iter().copied())
        {
            let path: PathBuf = dir.join(format!("{name}.screen"));
            assert!(
                Path::new(&path).is_file(),
                "missing golden screen {}",
                path.display()
            );
        }
    }
}
