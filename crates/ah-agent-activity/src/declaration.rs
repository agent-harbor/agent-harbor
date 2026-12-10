// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-agent live-upgrade declarations (Live-Upgrades.md § Per-agent
//! declarations, LU-AREQ10). One declaration per agent, in one place, with the
//! fields the spec lists. Anything no test has measured is `Unmeasured`, never
//! `false`: a conservative reader must not take an absence for a fact.

use crate::screen::PromptFrame;
use crate::tracker::Observability;

/// A fact about an agent that a lab run measured, or that nothing has measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measured<T> {
    Measured(T),
    Unmeasured,
}

/// What an agent does by itself after a resume, measured per agent and version
/// (`resume_behavior` and `rearm` of the declaration, OD-17).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResumeBehavior {
    /// It starts a turn by itself after a stop at a checkpoint.
    pub turn_after_checkpoint: bool,
    /// It starts a turn by itself after a stop in the middle of a turn.
    pub turn_after_midturn: bool,
    /// It re-arms the background processes it started before the stop.
    pub rearms_background: bool,
}

/// Where a restart capture can read the agent's unsent input from (the
/// declaration's `draft` field, Live-Upgrades.md § Safe checkpoint, "Capture").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftSource {
    /// The input row of the screen shows a one-row draft whole.
    Screen,
    /// As `Screen`, and the agent may draw a suggestion after the prompt of its
    /// empty input row in dim (faint, SGR 2) text (Claude Code). Dim text in
    /// the input row is that suggestion, not typed text, so a reader given the
    /// cells' attributes leaves it out of the draft
    /// (`read_draft_undimmed`); one given only the text reads the row as
    /// `Screen` does. Not measured against a real Claude Code: the
    /// suggestion's appearance is modelled on dim-SGR rendering.
    ScreenDimSuggestion,
    /// As `Screen`, and the agent draws a placeholder in its empty composer,
    /// which the terminal model gives like typed text: an input line that is
    /// exactly the placeholder is an empty composer (Cursor CLI's
    /// `Add a follow-up`, measured on 2026.11.10-731fb78; it draws the
    /// placeholder and the prompt glyph before it dim, and typed text and the
    /// glyph before it not dim, so a person who types the placeholder's exact
    /// words reads as an empty composer, the one misreading this allows).
    ScreenPlaceholder { placeholder: &'static str },
    /// The agent keeps its draft only in memory and draws no edge that shows
    /// where its composer ends (codex), so the screen cannot show a draft
    /// whole: an empty composer is readable, anything else is not. The
    /// placeholder is the text the agent draws in an empty composer, which the
    /// terminal model gives like typed text.
    EmptyOnly { placeholder: &'static str },
}

/// How the runner asks an agent to exit at a checkpoint (the declaration's
/// `quit`, `specs/Live-Upgrades.md` § Per-agent declarations): a line typed at
/// the idle prompt and submitted with Enter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuitCommand {
    /// The line typed at the idle prompt, without its Enter.
    pub line: &'static str,
    /// The keystrokes that empty the input line before the quit is typed, so
    /// text the person left there (or a draft the runner has already kept)
    /// does not become part of the quit and get submitted as a prompt. The
    /// runner reads the line back with the declaration's `draft` method and
    /// does not type the quit until it reads empty
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 3).
    pub clear_input: &'static [u8],
}

impl QuitCommand {
    /// The bytes to write to the agent's terminal: the line, then Enter, in
    /// one write so no other input falls between them.
    pub fn keystrokes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.line.len() + 1);
        bytes.extend_from_slice(self.line.as_bytes());
        bytes.push(b'\r');
        bytes
    }
}

/// One agent's live-upgrade declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveUpgradeDeclaration {
    pub agent: &'static str,
    /// The resume argv, with `{id}` for the native session id.
    pub resume_argv: &'static str,
    /// How to ask the agent to exit at a checkpoint. `None` when no test has
    /// measured one for the agent: it cannot be stopped for an upgrade yet.
    pub quit: Option<QuitCommand>,
    /// The screen pattern of the idle input prompt; empty when nothing has measured it.
    pub idle_prompt: &'static str,
    /// How the agent frames that input line (measured with the prompt).
    pub prompt_frame: PromptFrame,
    /// Where its unsent input can be read from.
    pub draft: DraftSource,
    /// The agent's own turn-finished signal, if it has one.
    pub turn_end_report: Option<&'static str>,
    /// How the agent reports sub-agents, if it does at all.
    pub sub_agent_report: Option<&'static str>,
    /// Where the agent keeps background tasks, monitors and schedules.
    pub background_store: &'static str,
    /// How its watchers appear in the process tree.
    pub watcher_classes: &'static str,
    /// Which activity classes the runner can observe for this agent.
    pub observability: Observability,
    pub resume_behavior: Measured<ResumeBehavior>,
    /// The versions the declaration was verified on, by which test.
    pub tested_versions: &'static [&'static str],
    /// Anything else, with the versions it was seen on.
    pub quirks: &'static str,
}

impl LiveUpgradeDeclaration {
    /// Whether `version` is one the declaration was verified on.
    pub fn is_tested(&self, version: &str) -> bool {
        self.tested_versions.contains(&version)
    }
}

/// The declarations of the agents the spec names, with the resume behaviour the
/// lab measured (`specs/evidence/live-upgrades-lu-m5/resume-behavior.md`).
pub const DECLARATIONS: &[LiveUpgradeDeclaration] = &[
    LiveUpgradeDeclaration {
        agent: "claude-code",
        resume_argv: "claude --resume {id}",
        // Ctrl-E moves to the end of the line and Ctrl-U deletes back to its
        // start, the readline bindings Claude Code's input line follows
        // (https://code.claude.com/docs/en/interactive-mode, "Keyboard
        // shortcuts"). Not measured against the lab's Claude yet; the runner
        // reads the line back and aborts the transition when it is not empty,
        // so a wrong binding costs an upgrade and never a prompt.
        quit: Some(QuitCommand {
            line: "/exit",
            clear_input: b"\x05\x15",
        }),
        idle_prompt: "❯ ",
        prompt_frame: PromptFrame::Ruled,
        draft: DraftSource::ScreenDimSuggestion,
        turn_end_report: Some("Stop hook"),
        // NI-M5: the task ledger, measured against real Claude Code 2.1.312
        // (tests/e2e-tests/acp-client-runs-scenario/tests/ni_m5_real_claude_lab.rs)
        // and exercised by the version probe's sub-agent check
        // (`LabScreenDriver::sub_agent_check`). The PreToolUse / SubagentStop
        // hooks are no longer the report: they are not applied while the
        // ledger runs (Session-Activity-States.md § Where the state is
        // computed and how it travels).
        sub_agent_report: Some(
            "the task ledger (transcripts): a tool_result whose toolUseResult has status async_launched starts sub-agent agentId, and a <task-notification> with its <task-id> and a <status> ends it (Session-Activity-States.md T1, T4)",
        ),
        background_store: "background shells are relay keepers reparented to the supervisor; tasks, Monitors and wakeups are in the transcripts (the task ledger, Session-Activity-States.md T1-T9)",
        watcher_classes: "a non-relayed child shell of claude is a Monitor",
        observability: Observability {
            tool_executions: true,
            sub_agents: true,
            watchers: true,
            background: true,
            // Wakeups are read from the transcripts by the task ledger; until
            // the recorder runs it (NI-M3) they stay unobservable.
            schedules: false,
            queued_input: true,
        },
        resume_behavior: Measured::Measured(ResumeBehavior {
            turn_after_checkpoint: false,
            turn_after_midturn: false,
            rearms_background: false,
        }),
        tested_versions: &["2.1.312"],
        quirks: "the harness blocks a standalone `sleep` in tool calls. The Agent tool runs in the background: its PreToolUse hook fires at the call and SubagentStop after the sub-agent finishes (measured on 2.1.312, probe-subagent.sh, where the sub-agent finished before the main Stop). A sub-agent that outlives the turn finishes after the main Stop, which then fires with it running (most background sub-agents of the recorded sessions in Session-Activity-States.md § Evidence). The turn-end signal is AH's awaiting-input state, fed by its Stop hook.",
    },
    LiveUpgradeDeclaration {
        agent: "codex",
        resume_argv: "codex resume {id}",
        // `/exit` quits codex at its idle prompt (lab, 0.165.0, typed by hand),
        // but the runner types the line and its Enter as one write, and codex's
        // composer reads such a stream as a paste burst whose Enter inserts a
        // newline instead of submitting (codex rust-v0.165.0,
        // `codex-rs/tui/src/bottom_pane/paste_burst.rs`,
        // `PasteBurst::on_plain_char` and `PASTE_ENTER_SUPPRESS_WINDOW`;
        // `chat_composer.rs`, `handle_key_event_without_popup`). Not declared
        // until a delivery that submits, and the keys that empty the composer,
        // are measured (specs/3rd-Party-Agents/Codex.md § Live-upgrade
        // declaration, amendment "LU-M6 other agents").
        quit: None,
        idle_prompt: "› ",
        prompt_frame: PromptFrame::Bare,
        draft: DraftSource::EmptyOnly {
            placeholder: "Ask Codex to do anything",
        },
        turn_end_report: Some("notify agent-turn-complete"),
        sub_agent_report: None,
        background_store: "unknown beyond the process tree (app-server daemon outlives the TUI)",
        watcher_classes: "unobserved: the app-server daemon's children are not classified",
        observability: Observability {
            tool_executions: true,
            sub_agents: false,
            watchers: false,
            background: false,
            schedules: false,
            queued_input: false,
        },
        resume_behavior: Measured::Measured(ResumeBehavior {
            turn_after_checkpoint: false,
            turn_after_midturn: false,
            rearms_background: false,
        }),
        tested_versions: &["0.165.0"],
        quirks: "the app-server daemon survives every TUI exit, including /exit",
    },
    LiveUpgradeDeclaration {
        agent: "grok",
        resume_argv: "grok --resume {id}",
        // The lab quit 1.0.70 with Ctrl+q, a key, not a line the runner can
        // type (specs/evidence/live-upgrades-lu-m5/resume-behavior.md).
        quit: None,
        idle_prompt: "❯ ",
        prompt_frame: PromptFrame::Boxed,
        draft: DraftSource::Screen,
        turn_end_report: Some("Stop hook"),
        sub_agent_report: None,
        background_store: "none beyond the process tree",
        watcher_classes: "unobserved",
        observability: Observability {
            tool_executions: true,
            sub_agents: false,
            watchers: false,
            background: false,
            schedules: false,
            queued_input: false,
        },
        resume_behavior: Measured::Measured(ResumeBehavior {
            turn_after_checkpoint: false,
            turn_after_midturn: false,
            rearms_background: false,
        }),
        tested_versions: &["1.0.70"],
        quirks: "a resumed interrupted turn is shown as failed, with committed tool results kept",
    },
    LiveUpgradeDeclaration {
        agent: "opencode",
        resume_argv: "opencode --session {id}",
        // `/exit` quits 1.19.4 (lab, typed by hand); as one write with its
        // Enter, and the keys that empty the input box, it is unmeasured.
        quit: None,
        idle_prompt: "┃",
        prompt_frame: PromptFrame::BarBlock,
        draft: DraftSource::Screen,
        turn_end_report: Some("root session.status idle (AH plugin)"),
        sub_agent_report: None,
        background_store: "none beyond the process tree",
        watcher_classes: "unobserved",
        observability: Observability {
            tool_executions: true,
            sub_agents: false,
            watchers: false,
            background: false,
            schedules: false,
            queued_input: false,
        },
        resume_behavior: Measured::Measured(ResumeBehavior {
            turn_after_checkpoint: false,
            turn_after_midturn: false,
            rearms_background: false,
        }),
        tested_versions: &["1.19.4"],
        quirks: "the resumed TUI shows the stale tool part with a spinner",
    },
    LiveUpgradeDeclaration {
        agent: "agy",
        resume_argv: "agy --conversation={id}",
        quit: None,
        idle_prompt: "> ",
        prompt_frame: PromptFrame::Ruled,
        draft: DraftSource::Screen,
        turn_end_report: Some("Stop hook"),
        sub_agent_report: None,
        background_store: "none beyond the process tree",
        watcher_classes: "unobserved",
        observability: Observability {
            tool_executions: false,
            sub_agents: false,
            watchers: false,
            background: false,
            schedules: false,
            queued_input: false,
        },
        // Measured on 1.3.5 on 2026-11-08 (specs/evidence/live-upgrades-lu-m5):
        // the resume shows the conversation and waits; a mid-turn stop leaves
        // "Interrupted" and the killed command does not survive, and is not
        // started again. Tool calls are direct, non-relayed children of agy (no
        // takeover harness, and a Go binary the shim does not see), so tool
        // executions stay unobservable.
        resume_behavior: Measured::Measured(ResumeBehavior {
            turn_after_checkpoint: false,
            turn_after_midturn: false,
            rearms_background: false,
        }),
        tested_versions: &["1.3.5"],
        quirks: "the conversation store is <id>.db (1.3.5; earlier builds wrote a .pb trajectory). The title request precedes every first turn. run_command requires WaitMsBeforeAsync, toolSummary and toolAction (1.3.5). The SQLite 'disk I/O error: bad address' seen on 2026-11-03 under one lab host's shim did not reproduce on 2026-11-08 (nixos-ci-bare-002, tmpfs, shim 0.6.16).",
    },
    LiveUpgradeDeclaration {
        agent: "cursor-cli",
        // `cursor-agent --resume <chatId>` (specs/3rd-Party-Agents/Cursor-CLI.md
        // § Session continuation); no lab has measured a resume, a quit or
        // the keys that empty the composer, so it cannot be stopped for an
        // upgrade.
        resume_argv: "cursor-agent --resume {id}",
        quit: None,
        // Measured on 2026.11.10-731fb78 in the SAC-M8 harness (2026-12-10,
        // `tests/fixtures/idle-prompts/cursor-after-turn.screen`,
        // `cursor-slash-menu.screen`, `tests/fixtures/drafts/cursor-draft1.screen`,
        // `tests/fixtures/dialogs/cursor-trust.screen`): the composer is a
        // block of background colour, `  → Add a follow-up` between blank
        // padding rows, and a typed line replaces the placeholder.
        idle_prompt: "→ ",
        prompt_frame: PromptFrame::Padded,
        draft: DraftSource::ScreenPlaceholder {
            placeholder: "Add a follow-up",
        },
        turn_end_report: Some("stop hook (~/.cursor/hooks.json)"),
        sub_agent_report: None,
        background_store: "unknown",
        watcher_classes: "unknown",
        observability: Observability {
            tool_executions: false,
            sub_agents: false,
            watchers: false,
            background: false,
            schedules: false,
            queued_input: false,
        },
        resume_behavior: Measured::Unmeasured,
        // Only the composer's screen was measured (2026.11.10-731fb78, above);
        // the resume behaviour, the quit and the activity classes were not, so
        // no version is verified for a live upgrade.
        tested_versions: &[],
        quirks: "only the composer's screen is measured (2026.11.10-731fb78): the placeholder seen after a turn is `Add a follow-up`; the one before the first turn was not captured, so it reads as text until measured",
    },
    LiveUpgradeDeclaration {
        agent: "amp",
        resume_argv: "amp threads continue {id}",
        quit: None,
        idle_prompt: "",
        prompt_frame: PromptFrame::Bare,
        draft: DraftSource::Screen,
        turn_end_report: None,
        sub_agent_report: None,
        background_store: "unknown",
        watcher_classes: "unknown",
        observability: Observability {
            tool_executions: false,
            sub_agents: false,
            watchers: false,
            background: false,
            schedules: false,
            queued_input: false,
        },
        resume_behavior: Measured::Unmeasured,
        tested_versions: &[],
        quirks: "no turn-finished signal; measurement blocked: the lab mock does not serve amp's thread wire",
    },
];

/// The declaration of `agent`, if the spec names it.
pub fn declaration_for(agent: &str) -> Option<&'static LiveUpgradeDeclaration> {
    DECLARATIONS.iter().find(|declaration| declaration.agent == agent)
}

/// The declaration of the agent a launch names with `--agent-software` (the
/// software name the launcher passes, which is not always the declaration's
/// name). `None` when the spec names no such agent.
pub fn declaration_for_software(software: &str) -> Option<&'static LiveUpgradeDeclaration> {
    let name = match software.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claude code" => "claude-code",
        "codex" => "codex",
        "grok" => "grok",
        // `cursor-cli` is the launcher's name (`AgentSoftware::CursorCli`),
        // `cursor-agent` the binary's; `cursor` parses to the CLI too. The
        // Cursor editor (`cursor-gui`) is another agent.
        "cursor-cli" | "cursor-agent" | "cursor" => "cursor-cli",
        "opencode" | "open-code" => "opencode",
        "agy" | "antigravity" | "anti-gravity" => "agy",
        "amp" => "amp",
        _ => return None,
    };
    declaration_for(name)
}

impl LiveUpgradeDeclaration {
    /// The classes a capture may read for this agent: a class the declaration
    /// does not observe is captured as unobservable.
    pub fn capture_sources(&self) -> crate::CaptureSources {
        crate::CaptureSources {
            background: self.observability.background,
            watchers: self.observability.watchers,
            schedules: self.observability.schedules,
            ui: true,
            queued_input: self.observability.queued_input,
        }
    }
}
