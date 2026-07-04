// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Golden snapshot (ratatui `TestBackend`) for the inline **AGENT QUESTION**
//! activity card (Agent-Question-Automation M7). Verifies that a blocking
//! `agentQuestion` renders as an inline, answerable card in the agent activity
//! timeline — drawn with the blocked accent, showing the prompt and a per-kind
//! affordance (numbered choice list for single/multi-choice) — and that once
//! answered in place the card renders the resolved answer.
//!
//! See `docs/contributors/Designing-Automated-Tests.md` (golden snapshot
//! pattern) and `specs/Public/Agent-Activity-TUI-PRD.md` §"Inline
//! Blocking-Question Card".

use ah_rest_api_contract::types::{SessionAgentQuestionKind, SessionAgentQuestionOption};
use ah_tui::theme::Theme;
use ah_tui::view::agent_session_view::render_agent_session;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 20;

fn opt(label: &str) -> SessionAgentQuestionOption {
    SessionAgentQuestionOption {
        label: label.to_string(),
        ..Default::default()
    }
}

fn base_vm() -> AgentSessionViewModel {
    let mut vm = AgentSessionViewModel::new(
        "question-session".to_string(),
        Vec::new(),
        8,
        ah_tui::settings::Settings::default(),
        None,
        Theme::default(),
    );
    // Hide the task-entry card so the snapshot focuses on the timeline card,
    // and freeze the render clock so elapsed-time strings are deterministic.
    vm.set_show_task_entry(false);
    vm.set_render_now(Some(std::time::Instant::now()));
    vm.handle_session_event(&ah_core::SessionEvent::AgentQuestion {
        request: "req-1".to_string(),
        kind: SessionAgentQuestionKind::SingleChoice,
        prompt: "Which auth method should I use?".to_string(),
        options: vec![opt("OAuth"), opt("API key"), opt("Device code")],
        ts: chrono::Utc::now(),
    });
    vm
}

fn render(vm: &AgentSessionViewModel) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    terminal
        .draw(|f| render_agent_session(f, vm, &Theme::default(), None))
        .expect("render");
    terminal.backend().buffer().clone()
}

fn buffer_text(buffer: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..HEIGHT {
        let mut line = String::new();
        for x in 0..WIDTH {
            line.push_str(buffer[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// The unanswered blocking-question card: inline in the timeline, blocked
/// accent, prompt + numbered choice list.
#[test]
fn snapshot_agent_question_card_unanswered() {
    let vm = base_vm();
    let buffer = render(&vm);
    let text = buffer_text(&buffer);
    // Structural assertions independent of the golden, so a golden refresh can
    // never silently drop the load-bearing content.
    assert!(
        text.contains("AGENT QUESTION"),
        "card header present:\n{text}"
    );
    assert!(
        text.contains("Which auth method should I use?"),
        "prompt present:\n{text}"
    );
    assert!(text.contains("OAuth"), "choice list present:\n{text}");
    insta::assert_snapshot!("agent_question_card_unanswered", text);
}

/// The answered card: after answering in place, the card renders the resolved
/// answer instead of the input affordance.
#[test]
fn snapshot_agent_question_card_answered() {
    let mut vm = base_vm();
    let idx = vm.first_unanswered_question().expect("question card");
    assert!(vm.begin_answering(idx));
    // Move to "API key" and submit.
    vm.handle_question_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Down,
        ratatui::crossterm::event::KeyModifiers::NONE,
    ));
    vm.handle_question_key(ratatui::crossterm::event::KeyEvent::new(
        ratatui::crossterm::event::KeyCode::Enter,
        ratatui::crossterm::event::KeyModifiers::NONE,
    ));
    let buffer = render(&vm);
    let text = buffer_text(&buffer);
    assert!(
        text.contains("AGENT QUESTION"),
        "card header present:\n{text}"
    );
    assert!(text.contains("API key"), "answer rendered:\n{text}");
    insta::assert_snapshot!("agent_question_card_answered", text);
}
