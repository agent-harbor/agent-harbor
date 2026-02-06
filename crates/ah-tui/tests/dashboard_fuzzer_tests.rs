// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic dashboard fuzz harness tests.
//!
//! This suite exercises the VM + render contract with seeded action streams:
//! `input -> update -> render -> invariants`.

mod common;

use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Write as _;
use std::path::Path;

use ah_tui::theme::Theme;
use ah_tui::view::{self, HitTestRegistry, ViewCache, modals};
use ah_tui::view_model::agents_selector_model::{FilteredOption, ModalType, MouseAction, Msg};
use ah_tui::view_model::{DashboardFocusState, ModalState, ViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const DEFAULT_WIDTH: u16 = 100;
const DEFAULT_HEIGHT: u16 = 28;
const DEFAULT_CASES: usize = 4;
const DEFAULT_STEPS: usize = 80;
const DEFAULT_SEED: u64 = 0xC0FF_EE12_3456_7890;
const MIN_WIDTH: u16 = 80;
const MIN_HEIGHT: u16 = 24;
const MAX_WIDTH: u16 = 140;
const MAX_HEIGHT: u16 = 40;
const CASE_SEED_STRIDE: u64 = 0x9E37_79B9_7F4A_7C15;

#[derive(Clone, Debug)]
struct Lcg64 {
    state: u64,
}

impl Lcg64 {
    fn new(seed: u64) -> Self {
        Self {
            state: seed ^ 0x9E37_79B9_7F4A_7C15,
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.state
    }

    fn next_bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next_u64() % upper as u64) as usize
        }
    }

    fn viewport(&mut self) -> (u16, u16) {
        let width_span = (MAX_WIDTH - MIN_WIDTH + 1) as usize;
        let height_span = (MAX_HEIGHT - MIN_HEIGHT + 1) as usize;
        (
            MIN_WIDTH + self.range(width_span) as u16,
            MIN_HEIGHT + self.range(height_span) as u16,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HarnessAction {
    Key {
        code: KeyCode,
        modifiers: KeyModifiers,
    },
    MouseScrollUp,
    MouseScrollDown,
    Tick,
    ClickZone {
        zone_ordinal: usize,
    },
    Resize {
        width: u16,
        height: u16,
    },
}

#[derive(Debug)]
struct RunOutcome {
    actions: Vec<HarnessAction>,
    fingerprint: u64,
}

struct DashboardFuzzHarness {
    vm: ViewModel,
    cache: ViewCache,
    hit_registry: HitTestRegistry<MouseAction>,
    terminal: Terminal<TestBackend>,
    theme: Theme,
    width: u16,
    height: u16,
}

impl DashboardFuzzHarness {
    fn new(width: u16, height: u16) -> Result<Self, String> {
        let mut harness = Self {
            vm: common::build_view_model(),
            cache: ViewCache::new(),
            hit_registry: HitTestRegistry::new(),
            terminal: Terminal::new(TestBackend::new(width, height))
                .map_err(|error| format!("create terminal failed: {error}"))?,
            theme: Theme::default(),
            width,
            height,
        };
        harness.render_and_check()?;
        Ok(harness)
    }

    fn next_action(&self, rng: &mut Lcg64, step: usize) -> HarnessAction {
        // Force periodic ticks and resizes to cover timing/render branches.
        if step.is_multiple_of(19) {
            return HarnessAction::Tick;
        }
        if step.is_multiple_of(31) {
            let (width, height) = rng.viewport();
            return HarnessAction::Resize { width, height };
        }

        let roll = rng.range(100);
        let can_click = !self.hit_registry.is_empty();
        if can_click && roll < 28 {
            return HarnessAction::ClickZone {
                zone_ordinal: rng.range(self.hit_registry.len()),
            };
        }
        if roll < 45 {
            return if rng.next_bool() {
                HarnessAction::MouseScrollUp
            } else {
                HarnessAction::MouseScrollDown
            };
        }
        if roll < 58 {
            return HarnessAction::Tick;
        }
        if roll < 66 {
            let (width, height) = rng.viewport();
            return HarnessAction::Resize { width, height };
        }
        self.next_key_action(rng)
    }

    fn next_key_action(&self, rng: &mut Lcg64) -> HarnessAction {
        let modal_keys = [
            (KeyCode::Up, KeyModifiers::empty()),
            (KeyCode::Down, KeyModifiers::empty()),
            (KeyCode::Tab, KeyModifiers::empty()),
            (KeyCode::BackTab, KeyModifiers::empty()),
            (KeyCode::Enter, KeyModifiers::empty()),
            (KeyCode::Esc, KeyModifiers::empty()),
            (KeyCode::Char('/'), KeyModifiers::empty()),
            (KeyCode::Char('a'), KeyModifiers::empty()),
            (KeyCode::Char('b'), KeyModifiers::empty()),
            (KeyCode::Char('c'), KeyModifiers::empty()),
            (KeyCode::Char('m'), KeyModifiers::empty()),
            (KeyCode::Delete, KeyModifiers::empty()),
            (KeyCode::Backspace, KeyModifiers::empty()),
        ];
        let dashboard_keys = [
            (KeyCode::Up, KeyModifiers::empty()),
            (KeyCode::Down, KeyModifiers::empty()),
            (KeyCode::Left, KeyModifiers::empty()),
            (KeyCode::Right, KeyModifiers::empty()),
            (KeyCode::Tab, KeyModifiers::empty()),
            (KeyCode::BackTab, KeyModifiers::empty()),
            (KeyCode::Enter, KeyModifiers::empty()),
            (KeyCode::Enter, KeyModifiers::SHIFT),
            (KeyCode::Esc, KeyModifiers::empty()),
            (KeyCode::Delete, KeyModifiers::empty()),
            (KeyCode::Backspace, KeyModifiers::empty()),
            (KeyCode::Char('/'), KeyModifiers::empty()),
            (KeyCode::Char(' '), KeyModifiers::empty()),
            (KeyCode::Char('a'), KeyModifiers::empty()),
            (KeyCode::Char('c'), KeyModifiers::empty()),
            (KeyCode::Char('i'), KeyModifiers::empty()),
            (KeyCode::Char('j'), KeyModifiers::CONTROL),
            (KeyCode::Char('n'), KeyModifiers::CONTROL),
            (KeyCode::Char('x'), KeyModifiers::CONTROL),
        ];
        let pool: &[(KeyCode, KeyModifiers)] = if self.vm.modal_state == ModalState::None {
            &dashboard_keys[..]
        } else {
            &modal_keys[..]
        };
        let (code, modifiers) = pool[rng.range(pool.len())];
        HarnessAction::Key { code, modifiers }
    }

    fn apply_action(&mut self, action: &HarnessAction) -> Result<(), String> {
        match action {
            HarnessAction::Key { code, modifiers } => self
                .vm
                .update(Msg::Key(KeyEvent::new(*code, *modifiers)))
                .map_err(|error| format!("key update failed: {error}"))?,
            HarnessAction::MouseScrollUp => self
                .vm
                .update(Msg::MouseScrollUp)
                .map_err(|error| format!("mouse scroll up update failed: {error}"))?,
            HarnessAction::MouseScrollDown => self
                .vm
                .update(Msg::MouseScrollDown)
                .map_err(|error| format!("mouse scroll down update failed: {error}"))?,
            HarnessAction::Tick => self
                .vm
                .update(Msg::Tick)
                .map_err(|error| format!("tick update failed: {error}"))?,
            HarnessAction::ClickZone { zone_ordinal } => {
                if let Some(hit_zone) = self
                    .hit_registry
                    .zones()
                    .get(*zone_ordinal % self.hit_registry.zones().len().max(1))
                    .cloned()
                {
                    if hit_zone.rect.width > 0 && hit_zone.rect.height > 0 {
                        let column = hit_zone.rect.x + (hit_zone.rect.width - 1) / 2;
                        let row = hit_zone.rect.y + (hit_zone.rect.height - 1) / 2;
                        self.vm
                            .update(Msg::MouseClick {
                                action: hit_zone.action,
                                column,
                                row,
                                bounds: hit_zone.rect,
                            })
                            .map_err(|error| format!("mouse click update failed: {error}"))?;
                    }
                }
            }
            HarnessAction::Resize { width, height } => {
                self.width = *width;
                self.height = *height;
                self.terminal = Terminal::new(TestBackend::new(*width, *height))
                    .map_err(|error| format!("resize terminal failed: {error}"))?;
                self.vm.needs_redraw = true;
            }
        }

        // In production this exits the loop; in fuzzing we consume the flag and keep exploring.
        let _ = self.vm.take_exit_request();

        self.render_and_check()
    }

    fn render_and_check(&mut self) -> Result<(), String> {
        self.vm.process_pending_task_events();
        self.vm.update_footer();
        self.terminal
            .draw(|frame| {
                let area = frame.area();
                view::render(
                    frame,
                    &mut self.vm,
                    &mut self.cache,
                    &mut self.hit_registry,
                    &self.theme,
                );
                modals::render_modals(frame, &self.vm, area, &self.theme, &mut self.hit_registry);
            })
            .map_err(|error| format!("terminal draw failed: {error}"))?;
        self.vm.needs_redraw = false;
        self.check_invariants()
    }

    fn check_invariants(&self) -> Result<(), String> {
        self.check_focus_indices()?;
        self.check_selected_card_index()?;
        self.check_modal_consistency()?;
        self.check_hit_zones()?;
        self.check_task_id_uniqueness()?;
        Ok(())
    }

    fn check_focus_indices(&self) -> Result<(), String> {
        match self.vm.focus_element {
            DashboardFocusState::DraftTask(index) => {
                if index >= self.vm.draft_cards.len() {
                    return Err(format!(
                        "focus DraftTask({index}) out of bounds for {} draft cards",
                        self.vm.draft_cards.len()
                    ));
                }
            }
            DashboardFocusState::ExistingTask(index) => {
                if index >= self.vm.task_cards.len() {
                    return Err(format!(
                        "focus ExistingTask({index}) out of bounds for {} task cards",
                        self.vm.task_cards.len()
                    ));
                }
            }
            DashboardFocusState::TaskCard(index) => {
                let total = self.vm.draft_cards.len() + self.vm.task_cards.len();
                if index >= total {
                    return Err(format!(
                        "focus TaskCard({index}) out of bounds for {total} total cards"
                    ));
                }
            }
            DashboardFocusState::ModalElement
            | DashboardFocusState::RepositoryButton
            | DashboardFocusState::BranchButton
            | DashboardFocusState::ModelButton
            | DashboardFocusState::FilterBarLine
            | DashboardFocusState::FilterBarSeparator
            | DashboardFocusState::Filter(_) => {}
        }
        Ok(())
    }

    fn check_selected_card_index(&self) -> Result<(), String> {
        let total_cards = self.vm.draft_cards.len() + self.vm.task_cards.len();
        if total_cards == 0 {
            if self.vm.selected_card != 0 {
                return Err(format!(
                    "selected_card={} but there are no cards",
                    self.vm.selected_card
                ));
            }
            return Ok(());
        }
        if self.vm.selected_card >= total_cards {
            return Err(format!(
                "selected_card={} out of bounds for {} total cards",
                self.vm.selected_card, total_cards
            ));
        }
        Ok(())
    }

    fn check_modal_consistency(&self) -> Result<(), String> {
        match self.vm.modal_state {
            ModalState::None => {
                if self.vm.active_modal.is_some() {
                    return Err("modal_state=None but active_modal is Some".to_string());
                }
            }
            _ => {
                let Some(modal) = self.vm.active_modal.as_ref() else {
                    return Err(format!(
                        "modal_state={:?} but active_modal is None",
                        self.vm.modal_state
                    ));
                };
                let options_len = modal.filtered_options.len();
                if options_len > 0 && modal.selected_index >= options_len {
                    return Err(format!(
                        "modal selected_index={} out of bounds for {} options",
                        modal.selected_index, options_len
                    ));
                }
                if let ModalType::AgentSelection { options, .. } = &modal.modal_type {
                    for entry in &modal.filtered_options {
                        if let FilteredOption::Option {
                            original_index: Some(index),
                            ..
                        } = entry
                        {
                            if *index >= options.len() {
                                return Err(format!(
                                    "agent modal option index {index} out of bounds for {} options",
                                    options.len()
                                ));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn check_hit_zones(&self) -> Result<(), String> {
        for (index, zone) in self.hit_registry.zones().iter().enumerate() {
            if zone.rect.width == 0 || zone.rect.height == 0 {
                return Err(format!(
                    "hit zone #{index} has zero-sized rect {:?}",
                    zone.rect
                ));
            }
            let right = zone.rect.x.saturating_add(zone.rect.width);
            let bottom = zone.rect.y.saturating_add(zone.rect.height);
            if right > self.width || bottom > self.height {
                return Err(format!(
                    "hit zone #{index} out of viewport {:?} for {}x{}",
                    zone.rect, self.width, self.height
                ));
            }
        }
        Ok(())
    }

    fn check_task_id_uniqueness(&self) -> Result<(), String> {
        let mut ids = HashSet::new();

        for draft in &self.vm.draft_cards {
            if !ids.insert(draft.id.clone()) {
                return Err(format!("duplicate draft/task id detected: {}", draft.id));
            }
        }

        for card in &self.vm.task_cards {
            let card_guard = card.lock().map_err(|_| "task card mutex poisoned".to_string())?;
            if !ids.insert(card_guard.id.clone()) {
                return Err(format!(
                    "duplicate draft/task id detected: {}",
                    card_guard.id
                ));
            }
        }

        Ok(())
    }

    fn state_fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();

        self.width.hash(&mut hasher);
        self.height.hash(&mut hasher);
        format!("{:?}", self.vm.focus_element).hash(&mut hasher);
        format!("{:?}", self.vm.modal_state).hash(&mut hasher);
        self.vm.selected_card.hash(&mut hasher);
        self.vm.scroll_offset.hash(&mut hasher);
        self.vm.total_content_height.hash(&mut hasher);
        self.vm.visible_area_height.hash(&mut hasher);
        self.vm.draft_cards.len().hash(&mut hasher);
        self.vm.task_cards.len().hash(&mut hasher);

        for draft in &self.vm.draft_cards {
            draft.repository.hash(&mut hasher);
            draft.branch.hash(&mut hasher);
            draft.description.lines().join("\n").hash(&mut hasher);
            format!("{:?}", draft.focus_element).hash(&mut hasher);
            format!("{:?}", draft.selected_agents).hash(&mut hasher);
        }

        for card in &self.vm.task_cards {
            if let Ok(card_guard) = card.lock() {
                format!("{:?}", card_guard.task.state).hash(&mut hasher);
                format!("{:?}", card_guard.card_type).hash(&mut hasher);
                card_guard.metadata.repository.hash(&mut hasher);
                card_guard.metadata.branch.hash(&mut hasher);
            } else {
                "poisoned-task-card".hash(&mut hasher);
            }
        }

        for zone in self.hit_registry.zones() {
            zone.rect.x.hash(&mut hasher);
            zone.rect.y.hash(&mut hasher);
            zone.rect.width.hash(&mut hasher);
            zone.rect.height.hash(&mut hasher);
            format!("{:?}", zone.action).hash(&mut hasher);
        }

        hasher.finish()
    }
}

fn run_seeded_case(seed: u64, steps: usize, log: &mut std::fs::File) -> Result<RunOutcome, String> {
    let mut harness = DashboardFuzzHarness::new(DEFAULT_WIDTH, DEFAULT_HEIGHT)?;
    let mut rng = Lcg64::new(seed);
    let mut actions = Vec::with_capacity(steps);

    writeln!(log, "seed={seed:#x} steps={steps}").map_err(|error| error.to_string())?;

    for step in 0..steps {
        let action = harness.next_action(&mut rng, step);
        writeln!(log, "step={step:03} action={action:?}").map_err(|error| error.to_string())?;
        harness
            .apply_action(&action)
            .map_err(|error| format!("step {step} failed for action {action:?}: {error}"))?;
        actions.push(action);
    }

    let fingerprint = harness.state_fingerprint();
    writeln!(log, "final_fingerprint={fingerprint:#x}").map_err(|error| error.to_string())?;

    Ok(RunOutcome {
        actions,
        fingerprint,
    })
}

fn replay_actions(actions: &[HarnessAction], log: &mut std::fs::File) -> Result<u64, String> {
    let mut harness = DashboardFuzzHarness::new(DEFAULT_WIDTH, DEFAULT_HEIGHT)?;
    for (step, action) in actions.iter().enumerate() {
        writeln!(log, "replay_step={step:03} action={action:?}")
            .map_err(|error| error.to_string())?;
        harness
            .apply_action(action)
            .map_err(|error| format!("replay step {step} failed for action {action:?}: {error}"))?;
    }
    Ok(harness.state_fingerprint())
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(default)
}

fn derive_case_seed(base_seed: u64, index: usize) -> u64 {
    base_seed.wrapping_add((index as u64).wrapping_mul(CASE_SEED_STRIDE))
}

fn format_log_hint(path: &Path) -> String {
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("{} ({} bytes)", path.display(), size)
}

#[test]
fn dashboard_fuzzer_seed_and_replay_are_deterministic() {
    let (mut log, log_path) = common::create_test_log("dashboard_fuzzer_seed_and_replay");
    let seed = 0x1234_5678_9ABC_DEF0;
    let steps = 100;

    let first_run = run_seeded_case(seed, steps, &mut log);
    let first_run = match first_run {
        Ok(outcome) => outcome,
        Err(error) => {
            panic!(
                "first seeded run failed: {error} (log: {})",
                format_log_hint(&log_path)
            );
        }
    };

    let second_run = run_seeded_case(seed, steps, &mut log);
    let second_run = match second_run {
        Ok(outcome) => outcome,
        Err(error) => {
            panic!(
                "second seeded run failed: {error} (log: {})",
                format_log_hint(&log_path)
            );
        }
    };

    assert_eq!(
        first_run.actions,
        second_run.actions,
        "same seed must produce identical action traces (log: {})",
        format_log_hint(&log_path)
    );
    assert_eq!(
        first_run.fingerprint,
        second_run.fingerprint,
        "same seed must converge to identical state fingerprint (log: {})",
        format_log_hint(&log_path)
    );

    let replay_fingerprint = replay_actions(&first_run.actions, &mut log);
    let replay_fingerprint = match replay_fingerprint {
        Ok(fingerprint) => fingerprint,
        Err(error) => {
            panic!(
                "replay failed: {error} (log: {})",
                format_log_hint(&log_path)
            );
        }
    };

    assert_eq!(
        first_run.fingerprint,
        replay_fingerprint,
        "replay must match original final fingerprint (log: {})",
        format_log_hint(&log_path)
    );
}

#[test]
fn dashboard_fuzzer_smoke_multiple_seeds() {
    let (mut log, log_path) = common::create_test_log("dashboard_fuzzer_smoke_multiple_seeds");
    let cases = env_usize("TUI_FUZZ_CASES", DEFAULT_CASES);
    let steps = env_usize("TUI_FUZZ_STEPS", DEFAULT_STEPS);
    let base_seed = env_u64("TUI_FUZZ_SEED", DEFAULT_SEED);

    for index in 0..cases {
        let seed = derive_case_seed(base_seed, index);
        let outcome = run_seeded_case(seed, steps, &mut log);
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                panic!(
                    "seeded smoke run #{index} failed (seed={seed:#x}): {error} (log: {})",
                    format_log_hint(&log_path)
                );
            }
        };

        // Fuzzer sanity: every run should exercise at least one non-keyboard action.
        assert!(
            outcome.actions.iter().any(|action| {
                matches!(
                    action,
                    HarnessAction::MouseScrollUp
                        | HarnessAction::MouseScrollDown
                        | HarnessAction::ClickZone { .. }
                        | HarnessAction::Resize { .. }
                        | HarnessAction::Tick
                )
            }),
            "seeded smoke run #{index} had no non-keyboard actions (log: {})",
            format_log_hint(&log_path)
        );
    }
}

#[test]
fn dashboard_fuzzer_case_seed_derivation_uses_wrapping_math() {
    let base_seed = u64::MAX - 7;
    let index = usize::MAX;
    let derived = derive_case_seed(base_seed, index);
    let expected = base_seed.wrapping_add((index as u64).wrapping_mul(CASE_SEED_STRIDE));
    assert_eq!(derived, expected);
}

#[test]
fn dashboard_fuzzer_invariant_allows_empty_modal_options_with_stale_selection() {
    let mut harness = DashboardFuzzHarness::new(DEFAULT_WIDTH, DEFAULT_HEIGHT)
        .expect("harness should initialize");
    harness.vm.open_modal(ModalState::ModelSearch);

    if let Some(modal) = harness.vm.active_modal.as_mut() {
        modal.selected_index = 5;
        modal.filtered_options.clear();
    }

    assert!(
        harness.check_invariants().is_ok(),
        "empty modal options with stale selection should be accepted"
    );
}

#[test]
fn dashboard_fuzzer_click_zone_handles_stale_ordinals() {
    let (mut log, log_path) = common::create_test_log("dashboard_fuzzer_click_zone_stale_ordinals");
    let mut harness =
        DashboardFuzzHarness::new(DEFAULT_WIDTH, DEFAULT_HEIGHT).unwrap_or_else(|error| {
            panic!(
                "failed to initialize harness: {error} (log: {})",
                format_log_hint(&log_path)
            )
        });

    // Some sequences can replay with stale zone ordinals if the UI changed.
    // The harness must keep these actions safe and deterministic.
    let actions = [
        HarnessAction::ClickZone {
            zone_ordinal: usize::MAX,
        },
        HarnessAction::Resize {
            width: 120,
            height: 32,
        },
        HarnessAction::ClickZone {
            zone_ordinal: usize::MAX - 1,
        },
    ];

    for (step, action) in actions.iter().enumerate() {
        writeln!(log, "step={step:03} action={action:?}").expect("write log");
        if let Err(error) = harness.apply_action(action) {
            panic!(
                "stale ordinal action failed at step {step}: {error} (log: {})",
                format_log_hint(&log_path)
            );
        }
    }
}
