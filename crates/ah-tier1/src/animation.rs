// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reducer for the Tier-1 launcher's show/hide visual transitions.
//!
//! The reducer is intentionally independent from Slint so tests can verify the
//! timing contract without depending on compositor behavior. Slint receives only
//! the returned visual target and schedules the returned deadline.

use std::time::Duration;

/// Show polish must never delay the first visible, interactive window.
pub const SHOW_ANIMATION_DURATION: Duration = Duration::from_millis(80);

/// Hide fade duration: inside M12h's 80-120 ms acceptance band.
pub const HIDE_ANIMATION_DURATION: Duration = Duration::from_millis(100);

/// Lower bound documented by M12h for the hide transition.
pub const MIN_HIDE_ANIMATION_DURATION: Duration = Duration::from_millis(80);

/// Upper bound documented by M12h for the hide transition.
pub const MAX_HIDE_ANIMATION_DURATION: Duration = Duration::from_millis(120);

const SHOWN_OPACITY: f32 = 1.0;
const SHOWN_SCALE: f32 = 1.0;
const SHOW_START_OPACITY: f32 = 0.96;
const SHOW_START_SCALE: f32 = 0.985;
const HIDDEN_OPACITY: f32 = 0.0;
const HIDE_TARGET_SCALE: f32 = 0.985;

/// User-visible phase of the launcher animation state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherAnimationPhase {
    Hidden,
    Showing,
    Visible,
    Hiding,
}

/// Operation the UI layer must apply after a reducer transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherAnimationEffectKind {
    None,
    ShowWindow,
    CompleteShow,
    StartHide,
    CompleteHide,
}

/// Render and scheduling target returned by the reducer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LauncherAnimationEffect {
    pub kind: LauncherAnimationEffectKind,
    pub phase: LauncherAnimationPhase,
    pub transition_id: u64,
    pub window_visible: bool,
    pub logical_visible: bool,
    pub input_accepts_events: bool,
    pub start_opacity: f32,
    pub start_scale: f32,
    pub target_opacity: f32,
    pub target_scale: f32,
    pub duration: Duration,
    pub deadline_after: Option<Duration>,
}

impl LauncherAnimationEffect {
    fn none(phase: LauncherAnimationPhase, transition_id: u64) -> Self {
        Self {
            kind: LauncherAnimationEffectKind::None,
            phase,
            transition_id,
            window_visible: matches!(
                phase,
                LauncherAnimationPhase::Showing
                    | LauncherAnimationPhase::Visible
                    | LauncherAnimationPhase::Hiding
            ),
            logical_visible: matches!(
                phase,
                LauncherAnimationPhase::Showing | LauncherAnimationPhase::Visible
            ),
            input_accepts_events: matches!(
                phase,
                LauncherAnimationPhase::Showing
                    | LauncherAnimationPhase::Visible
                    | LauncherAnimationPhase::Hiding
            ),
            start_opacity: SHOWN_OPACITY,
            start_scale: SHOWN_SCALE,
            target_opacity: SHOWN_OPACITY,
            target_scale: SHOWN_SCALE,
            duration: Duration::ZERO,
            deadline_after: None,
        }
    }
}

/// Pure state controller for launcher show/hide animation phases.
#[derive(Debug, Clone)]
pub struct LauncherAnimationController {
    phase: LauncherAnimationPhase,
    transition_id: u64,
}

impl Default for LauncherAnimationController {
    fn default() -> Self {
        Self::new()
    }
}

impl LauncherAnimationController {
    pub fn new() -> Self {
        Self {
            phase: LauncherAnimationPhase::Hidden,
            transition_id: 0,
        }
    }

    pub fn phase(&self) -> LauncherAnimationPhase {
        self.phase
    }

    pub fn transition_id(&self) -> u64 {
        self.transition_id
    }

    /// Show immediately and start a non-blocking visual polish animation.
    pub fn show(&mut self) -> LauncherAnimationEffect {
        self.transition_id = self.transition_id.saturating_add(1);
        self.phase = LauncherAnimationPhase::Showing;
        LauncherAnimationEffect {
            kind: LauncherAnimationEffectKind::ShowWindow,
            phase: self.phase,
            transition_id: self.transition_id,
            window_visible: true,
            logical_visible: true,
            input_accepts_events: true,
            start_opacity: SHOW_START_OPACITY,
            start_scale: SHOW_START_SCALE,
            target_opacity: SHOWN_OPACITY,
            target_scale: SHOWN_SCALE,
            duration: SHOW_ANIMATION_DURATION,
            deadline_after: Some(SHOW_ANIMATION_DURATION),
        }
    }

    /// Hide with the configured fade, or skip the fade if already hiding.
    pub fn hide(&mut self) -> LauncherAnimationEffect {
        match self.phase {
            LauncherAnimationPhase::Hidden => {
                LauncherAnimationEffect::none(self.phase, self.transition_id)
            }
            LauncherAnimationPhase::Hiding => self.complete_hide_now(),
            LauncherAnimationPhase::Showing | LauncherAnimationPhase::Visible => {
                self.transition_id = self.transition_id.saturating_add(1);
                self.phase = LauncherAnimationPhase::Hiding;
                LauncherAnimationEffect {
                    kind: LauncherAnimationEffectKind::StartHide,
                    phase: self.phase,
                    transition_id: self.transition_id,
                    window_visible: true,
                    logical_visible: false,
                    input_accepts_events: true,
                    start_opacity: SHOWN_OPACITY,
                    start_scale: SHOWN_SCALE,
                    target_opacity: HIDDEN_OPACITY,
                    target_scale: HIDE_TARGET_SCALE,
                    duration: HIDE_ANIMATION_DURATION,
                    deadline_after: Some(HIDE_ANIMATION_DURATION),
                }
            }
        }
    }

    /// Toggle as the global hotkey expects: hiding windows are treated as
    /// logically hidden so another hotkey press immediately re-shows the UI.
    pub fn toggle(&mut self) -> LauncherAnimationEffect {
        match self.phase {
            LauncherAnimationPhase::Hidden | LauncherAnimationPhase::Hiding => self.show(),
            LauncherAnimationPhase::Showing | LauncherAnimationPhase::Visible => self.hide(),
        }
    }

    /// Complete the show polish if the timer still belongs to the current show.
    pub fn finish_show(&mut self, transition_id: u64) -> LauncherAnimationEffect {
        if self.phase == LauncherAnimationPhase::Showing && self.transition_id == transition_id {
            self.phase = LauncherAnimationPhase::Visible;
            let mut effect = LauncherAnimationEffect::none(self.phase, self.transition_id);
            effect.kind = LauncherAnimationEffectKind::CompleteShow;
            return effect;
        }
        LauncherAnimationEffect::none(self.phase, self.transition_id)
    }

    /// Complete the hide fade if the timer still belongs to the current hide.
    pub fn finish_hide(&mut self, transition_id: u64) -> LauncherAnimationEffect {
        if self.phase == LauncherAnimationPhase::Hiding && self.transition_id == transition_id {
            self.phase = LauncherAnimationPhase::Hidden;
            return LauncherAnimationEffect {
                kind: LauncherAnimationEffectKind::CompleteHide,
                phase: self.phase,
                transition_id: self.transition_id,
                window_visible: false,
                logical_visible: false,
                input_accepts_events: false,
                start_opacity: HIDDEN_OPACITY,
                start_scale: HIDE_TARGET_SCALE,
                target_opacity: SHOWN_OPACITY,
                target_scale: SHOWN_SCALE,
                duration: Duration::ZERO,
                deadline_after: None,
            };
        }
        LauncherAnimationEffect::none(self.phase, self.transition_id)
    }

    /// Immediate hide used for fade skips, quit, and diagnostics that require a
    /// physically hidden window between measurements.
    pub fn complete_hide_now(&mut self) -> LauncherAnimationEffect {
        self.transition_id = self.transition_id.saturating_add(1);
        self.phase = LauncherAnimationPhase::Hidden;
        LauncherAnimationEffect {
            kind: LauncherAnimationEffectKind::CompleteHide,
            phase: self.phase,
            transition_id: self.transition_id,
            window_visible: false,
            logical_visible: false,
            input_accepts_events: false,
            start_opacity: HIDDEN_OPACITY,
            start_scale: HIDE_TARGET_SCALE,
            target_opacity: SHOWN_OPACITY,
            target_scale: SHOWN_SCALE,
            duration: Duration::ZERO,
            deadline_after: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_is_immediately_visible_and_input_ready() {
        let mut controller = LauncherAnimationController::new();

        let effect = controller.show();

        assert_eq!(effect.kind, LauncherAnimationEffectKind::ShowWindow);
        assert_eq!(effect.phase, LauncherAnimationPhase::Showing);
        assert!(effect.window_visible);
        assert!(effect.logical_visible);
        assert!(effect.input_accepts_events);
        assert_eq!(effect.duration, SHOW_ANIMATION_DURATION);
        assert!(effect.duration <= Duration::from_millis(80));
        assert_eq!(effect.deadline_after, Some(SHOW_ANIMATION_DURATION));
        assert!(effect.start_opacity < effect.target_opacity);
        assert!(effect.start_scale < effect.target_scale);
    }

    #[test]
    fn hide_fade_uses_m12h_duration_band_and_keeps_escape_available() {
        let mut controller = LauncherAnimationController::new();
        controller.show();
        let effect = controller.hide();

        assert_eq!(effect.kind, LauncherAnimationEffectKind::StartHide);
        assert_eq!(effect.phase, LauncherAnimationPhase::Hiding);
        assert!(effect.window_visible);
        assert!(!effect.logical_visible);
        assert!(effect.input_accepts_events);
        assert_eq!(effect.duration, HIDE_ANIMATION_DURATION);
        assert!(effect.duration >= MIN_HIDE_ANIMATION_DURATION);
        assert!(effect.duration <= MAX_HIDE_ANIMATION_DURATION);
        assert_eq!(effect.deadline_after, Some(HIDE_ANIMATION_DURATION));
        assert!(effect.target_opacity < effect.start_opacity);
    }

    #[test]
    fn matching_show_timer_finishes_show_without_hiding_window() {
        let mut controller = LauncherAnimationController::new();
        let show = controller.show();

        let completed = controller.finish_show(show.transition_id);

        assert_eq!(completed.kind, LauncherAnimationEffectKind::CompleteShow);
        assert_eq!(completed.phase, LauncherAnimationPhase::Visible);
        assert!(completed.window_visible);
        assert!(completed.logical_visible);
        assert!(completed.input_accepts_events);
        assert_eq!(controller.phase(), LauncherAnimationPhase::Visible);
    }

    #[test]
    fn hotkey_toggle_while_hiding_cancels_hide_and_re_shows() {
        let mut controller = LauncherAnimationController::new();
        controller.show();
        let hide = controller.hide();

        let show = controller.toggle();
        let stale_hide = controller.finish_hide(hide.transition_id);

        assert_eq!(show.kind, LauncherAnimationEffectKind::ShowWindow);
        assert_eq!(show.phase, LauncherAnimationPhase::Showing);
        assert!(show.window_visible);
        assert!(show.logical_visible);
        assert!(show.input_accepts_events);
        assert_eq!(stale_hide.kind, LauncherAnimationEffectKind::None);
        assert_eq!(controller.phase(), LauncherAnimationPhase::Showing);
    }

    #[test]
    fn escape_while_hiding_skips_fade_immediately() {
        let mut controller = LauncherAnimationController::new();
        controller.show();
        controller.hide();

        let skipped = controller.hide();

        assert_eq!(skipped.kind, LauncherAnimationEffectKind::CompleteHide);
        assert_eq!(skipped.phase, LauncherAnimationPhase::Hidden);
        assert!(!skipped.window_visible);
        assert!(!skipped.input_accepts_events);
        assert_eq!(skipped.duration, Duration::ZERO);
    }

    #[test]
    fn stale_show_timer_does_not_overwrite_later_hide() {
        let mut controller = LauncherAnimationController::new();
        let show = controller.show();
        let hide = controller.hide();

        let stale_show = controller.finish_show(show.transition_id);
        let completed_hide = controller.finish_hide(hide.transition_id);

        assert_eq!(stale_show.kind, LauncherAnimationEffectKind::None);
        assert_eq!(stale_show.phase, LauncherAnimationPhase::Hiding);
        assert_eq!(
            completed_hide.kind,
            LauncherAnimationEffectKind::CompleteHide
        );
        assert_eq!(controller.phase(), LauncherAnimationPhase::Hidden);
    }
}
