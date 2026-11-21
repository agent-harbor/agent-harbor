// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session contraction panel: the session's contraction record from its
//! admitted execution contract (`specs/TUI-PRD.md` § "Session contraction
//! record"; `specs/Named-Starting-Points.md` § "A contracted session (NSP4)").
//!
//! MVVM: the state and the text come from
//! [`SessionContractionViewModel`](crate::view_model::session_contraction::SessionContractionViewModel)
//! and its pure [`contraction_lines`](crate::view_model::session_contraction::contraction_lines);
//! this module only draws them, so what the panel says is exactly what the
//! pure function returns.

use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

use crate::view::Theme;
use crate::view_model::session_contraction::{FULL_SELECTION_LINE, SessionContractionViewModel};

/// The panel's title, in its top border.
pub const CONTRACTION_PANEL_TITLE: &str = " Contraction ";

/// Draw the contraction panel for `vm` into `area`: a bordered block titled
/// [`CONTRACTION_PANEL_TITLE`] holding [`SessionContractionViewModel::lines`],
/// wrapped to the panel's width.
pub fn render_session_contraction(
    frame: &mut Frame<'_>,
    area: Rect,
    vm: &SessionContractionViewModel,
    theme: &Theme,
) {
    let block = Block::default()
        .title(CONTRACTION_PANEL_TITLE)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border));
    let paragraph = Paragraph::new(styled_lines(&vm.lines(), theme))
        .block(block)
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, area);
}

/// Style the view model's lines: a removed repository (`removed <repo>: …`)
/// in the warning color, [`FULL_SELECTION_LINE`] in the success color, the
/// starting point line in the text color and the rest muted.
fn styled_lines(lines: &[String], theme: &Theme) -> Vec<Line<'static>> {
    lines
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let color = if text == FULL_SELECTION_LINE {
                theme.success
            } else if text.starts_with("removed ") && !text.starts_with("removed artifacts ") {
                theme.warning
            } else if index == 0 {
                theme.text
            } else {
                theme.muted
            };
            Line::from(Span::styled(text.clone(), Style::default().fg(color)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ah_rest_api_contract::ContractContraction;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::view_model::session_contraction::SessionContractionState;

    /// Every row of the TestBackend buffer as a string, trailing blanks kept.
    fn buffer_rows(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    fn draw(vm: &SessionContractionViewModel, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        let theme = Theme::default();
        terminal
            .draw(|frame| render_session_contraction(frame, frame.area(), vm, &theme))
            .expect("draw");
        buffer_rows(&terminal)
    }

    #[test]
    fn the_panel_draws_each_removed_repository_with_its_reason() {
        let contraction = ContractContraction {
            starting_point: "sp-agent-harbor".to_string(),
            artifact: "sha256:publication".to_string(),
            cache_mode: "whole-workspace".to_string(),
            remaining_repositories: vec!["agent-harbor".to_string()],
            removed_repositories: vec!["infra".to_string(), "platform".to_string()],
            removed_artifacts: vec![],
            rebuilt_artifacts: vec!["sha256:publication".to_string()],
            reason: Some("admission offered the largest admissible selection".to_string()),
            removal_reasons: BTreeMap::from([
                ("infra".to_string(), "provider not allowed".to_string()),
                ("platform".to_string(), "private repository".to_string()),
            ]),
            focus: None,
        };
        let mut vm = SessionContractionViewModel::new("s-1");
        vm.state = SessionContractionState::Loaded(Box::new(contraction));
        let rows = draw(&vm, 100, 16);
        let screen = rows.join("\n");
        assert!(rows[0].contains("Contraction"), "{screen}");
        // Vacuity: the record removes something, and the panel lists it.
        // A removed repository's line starts right after the left border.
        let removed: Vec<&String> = rows
            .iter()
            .filter(|row| row.starts_with("\u{2502}removed ") && !row.contains("removed artifacts"))
            .collect();
        assert_eq!(removed.len(), 2, "{screen}");
        assert!(
            screen.contains("removed infra: provider not allowed"),
            "{screen}"
        );
        assert!(
            screen.contains("removed platform: private repository"),
            "{screen}"
        );
        assert!(screen.contains("whole-workspace cache"), "{screen}");
        assert!(
            screen.contains("rebuilt artifacts sha256:publication"),
            "{screen}"
        );
        assert!(!screen.contains(FULL_SELECTION_LINE), "{screen}");
    }

    #[test]
    fn the_panel_says_full_selection_when_nothing_is_removed() {
        let contraction = ContractContraction {
            starting_point: "sp".to_string(),
            artifact: "sha256:a".to_string(),
            cache_mode: "composable".to_string(),
            remaining_repositories: vec!["agent-harbor".to_string()],
            removed_repositories: vec![],
            removed_artifacts: vec![],
            rebuilt_artifacts: vec![],
            reason: None,
            removal_reasons: BTreeMap::new(),
            focus: None,
        };
        let mut vm = SessionContractionViewModel::new("s-1");
        vm.state = SessionContractionState::Loaded(Box::new(contraction));
        let screen = draw(&vm, 100, 10).join("\n");
        assert!(screen.contains(FULL_SELECTION_LINE), "{screen}");
        assert!(!screen.contains("\u{2502}removed "), "{screen}");
    }
}
