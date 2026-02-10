// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic dashboard fuzz harness tests.
//!
//! This suite exercises the VM + render contract with seeded action streams:
//! `input -> update -> render -> invariants`.

mod common;

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_core::SessionEvent;
use ah_domain_types::task::TaskState;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution};
use ah_tui::theme::Theme;
use ah_tui::view::{self, HitTestRegistry, ViewCache, modals};
use ah_tui::view_model::agents_selector_model::{FilteredOption, ModalType, MouseAction, Msg};
use ah_tui::view_model::{
    DashboardFocusState, ModalState, TaskCardType, TaskExecutionFocusState,
    TaskExecutionInfoViewModel, TaskExecutionViewModel, TaskMetadataViewModel, ViewModel,
};
use chrono::Utc;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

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
const BASELINE_CATALOG_VERSION: &str = "2026-02-06";
const BASELINE_CATALOG_SOURCE: &str = "docs/testing/TUI-Dashboard-Fuzzing-Plan.md";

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

#[derive(Clone, Debug)]
enum IntentAction {
    DraftInsertChar(char),
    DraftInsertNewlineShiftEnter,
    DraftInsertNewlineCtrlJ,
    TaskInjectStatus { task_id: String, status: TaskState },
    GlobalScrollDown,
    GlobalTick,
    GlobalResize { width: u16, height: u16 },
}

#[derive(Debug)]
struct RunOutcome {
    actions: Vec<HarnessAction>,
    fingerprint: u64,
}

#[derive(Clone, Copy, Debug)]
enum BaselineLayer {
    A,
    B,
    C,
    E,
    Manual,
    Backlog,
}

impl BaselineLayer {
    fn as_str(self) -> &'static str {
        match self {
            BaselineLayer::A => "A",
            BaselineLayer::B => "B",
            BaselineLayer::C => "C",
            BaselineLayer::E => "E",
            BaselineLayer::Manual => "manual",
            BaselineLayer::Backlog => "backlog",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum CoverageStatus {
    Covered,
    Partial,
    Missing,
}

impl CoverageStatus {
    fn as_str(self) -> &'static str {
        match self {
            CoverageStatus::Covered => "covered",
            CoverageStatus::Partial => "partial",
            CoverageStatus::Missing => "missing",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct BaselineCase {
    id: &'static str,
    owner_layer: BaselineLayer,
    status: CoverageStatus,
}

const BASELINE_CASE_IDS: &[&str] = &[
    "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16", "17",
    "18", "19", "20", "21", "22", "23", "24", "25", "27", "29", "30", "31", "33", "35", "36", "37",
    "38", "39", "40", "41", "42", "43", "44", "45", "46", "47", "48", "49", "50", "51", "52", "53",
    "54", "55", "56", "57", "58", "59", "60", "M1", "M2", "M3", "P1", "P2", "P3", "P4", "P5",
];

fn baseline_owner_layer(case_id: &str) -> BaselineLayer {
    match case_id {
        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "10" | "11" | "12" | "13" | "14"
        | "15" | "53" | "54" | "55" | "56" | "57" | "58" => BaselineLayer::C,
        "16" | "17" | "18" | "19" | "20" | "21" | "22" | "23" | "24" | "25" | "27" | "29"
        | "30" | "31" | "33" | "35" | "36" | "47" | "48" | "49" | "50" => BaselineLayer::A,
        "37" | "38" | "39" | "40" | "41" | "42" | "43" | "44" | "45" | "46" | "51" | "52" => {
            BaselineLayer::B
        }
        "59" | "60" => BaselineLayer::E,
        "M1" | "M2" | "M3" => BaselineLayer::Manual,
        "P1" | "P2" | "P3" | "P4" | "P5" => BaselineLayer::Backlog,
        _ => BaselineLayer::Backlog,
    }
}

fn baseline_coverage_status(case_id: &str) -> CoverageStatus {
    // Coverage reflects explicit assertions in this module.
    match case_id {
        "16" | "20" | "30" | "35" => CoverageStatus::Covered,
        "31" | "33" | "36" => CoverageStatus::Partial,
        _ => CoverageStatus::Missing,
    }
}

fn build_baseline_catalog() -> Vec<BaselineCase> {
    BASELINE_CASE_IDS
        .iter()
        .map(|id| BaselineCase {
            id,
            owner_layer: baseline_owner_layer(id),
            status: baseline_coverage_status(id),
        })
        .collect()
}

fn workspace_target_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("CARGO_TARGET_DIR") {
        return PathBuf::from(dir);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")
}

fn baseline_coverage_report_path() -> PathBuf {
    workspace_target_dir()
        .join("test-artifacts")
        .join("tui-dashboard-fuzzing")
        .join("baseline-coverage.json")
}

fn write_baseline_coverage_report(log: &mut std::fs::File) -> Result<PathBuf, String> {
    let catalog = build_baseline_catalog();
    let mut status_counts = BTreeMap::<&str, usize>::new();
    let mut layer_counts = BTreeMap::<&str, usize>::new();

    for case in &catalog {
        *status_counts.entry(case.status.as_str()).or_default() += 1;
        *layer_counts.entry(case.owner_layer.as_str()).or_default() += 1;
    }

    // Include explicit zero for covered to keep schema stable early in rollout.
    status_counts.entry(CoverageStatus::Covered.as_str()).or_insert(0);
    status_counts.entry(CoverageStatus::Partial.as_str()).or_insert(0);
    status_counts.entry(CoverageStatus::Missing.as_str()).or_insert(0);

    let report = json!({
        "suite": "tui_dashboard_fuzzing",
        "catalog_source": BASELINE_CATALOG_SOURCE,
        "catalog_version": BASELINE_CATALOG_VERSION,
        "total_cases": catalog.len(),
        "status_counts": status_counts,
        "layer_counts": layer_counts,
        "cases": catalog.iter().map(|case| {
            json!({
                "id": case.id,
                "owner_layer": case.owner_layer.as_str(),
                "status": case.status.as_str(),
            })
        }).collect::<Vec<_>>()
    });

    let report_path = baseline_coverage_report_path();
    if let Some(parent) = report_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create coverage report directory failed: {error}"))?;
    }

    let payload = serde_json::to_vec_pretty(&report)
        .map_err(|error| format!("serialize coverage report failed: {error}"))?;
    std::fs::write(&report_path, payload)
        .map_err(|error| format!("write coverage report failed: {error}"))?;

    let file_size = std::fs::metadata(&report_path).map(|metadata| metadata.len()).unwrap_or(0);
    writeln!(
        log,
        "baseline_coverage_report={} size_bytes={}",
        report_path.display(),
        file_size
    )
    .map_err(|error| error.to_string())?;

    Ok(report_path)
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

    fn apply_intent_action(&mut self, intent: &IntentAction) -> Result<(), String> {
        match intent {
            IntentAction::DraftInsertChar(ch) => self.apply_action(&HarnessAction::Key {
                code: KeyCode::Char(*ch),
                modifiers: KeyModifiers::empty(),
            }),
            IntentAction::DraftInsertNewlineShiftEnter => self.apply_action(&HarnessAction::Key {
                code: KeyCode::Enter,
                modifiers: KeyModifiers::SHIFT,
            }),
            IntentAction::DraftInsertNewlineCtrlJ => self.apply_action(&HarnessAction::Key {
                code: KeyCode::Char('j'),
                modifiers: KeyModifiers::CONTROL,
            }),
            IntentAction::TaskInjectStatus { task_id, status } => {
                self.vm.process_task_event(
                    task_id,
                    SessionEvent::Status {
                        status: *status,
                        ts: Utc::now(),
                    },
                );
                self.render_and_check()
            }
            IntentAction::GlobalScrollDown => self.apply_action(&HarnessAction::MouseScrollDown),
            IntentAction::GlobalTick => self.apply_action(&HarnessAction::Tick),
            IntentAction::GlobalResize { width, height } => {
                self.apply_action(&HarnessAction::Resize {
                    width: *width,
                    height: *height,
                })
            }
        }
    }

    fn draft_text(&self) -> String {
        self.vm
            .draft_cards
            .first()
            .map(|card| card.description.lines().join("\n"))
            .unwrap_or_default()
    }

    fn ensure_task_card(&mut self, task_id: &str, state: TaskState) -> Result<(), String> {
        if self.vm.find_task_card_info(task_id).is_none() {
            let agent = self.vm.available_models.first().cloned().unwrap_or_else(|| AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5-codex".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: Some("GPT-5-Codex".to_string()),
                acp_stdio_launch_command: None,
            });
            let task_card = build_task_card(task_id, state, agent);
            self.vm.task_cards.push(std::sync::Arc::new(std::sync::Mutex::new(task_card)));
            self.render_and_check()?;
        }
        Ok(())
    }

    fn task_card_snapshot(&self, task_id: &str) -> Result<(TaskState, TaskCardType), String> {
        let Some(card_info) = self.vm.find_task_card_info(task_id) else {
            return Err(format!("task card not found for task_id={task_id}"));
        };
        let Some(task_card) = self.vm.task_cards.get(card_info.index) else {
            return Err(format!(
                "task card index out of bounds: {}",
                card_info.index
            ));
        };
        let guard = task_card.lock().map_err(|_| "task card mutex poisoned".to_string())?;
        Ok((guard.task.state, guard.card_type.clone()))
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

fn build_task_card(task_id: &str, state: TaskState, agent: AgentChoice) -> TaskExecutionViewModel {
    let card_type = match state {
        TaskState::Completed | TaskState::Failed | TaskState::Cancelled => {
            TaskCardType::Completed {
                delivery_indicators: String::new(),
            }
        }
        TaskState::Merged => TaskCardType::Merged {
            delivery_indicators: String::new(),
        },
        _ => TaskCardType::Active {
            activity_entries: Vec::new(),
            pause_delete_buttons: "Pause | Delete".to_string(),
        },
    };

    let metadata_state = match state {
        TaskState::Queued
        | TaskState::Provisioning
        | TaskState::Running
        | TaskState::Pausing
        | TaskState::Paused
        | TaskState::Resuming
        | TaskState::Stopping
        | TaskState::Stopped => TaskState::Running,
        _ => state,
    };

    TaskExecutionViewModel {
        id: task_id.to_string(),
        task: TaskExecution {
            id: task_id.to_string(),
            repository: "blocksense/agent-harbor".to_string(),
            branch: "main".to_string(),
            agents: vec![agent.clone()],
            state: metadata_state,
            timestamp: Utc::now().to_rfc3339(),
            activity: vec![],
            delivery_status: vec![],
            working_dir: None,
        },
        title: format!("Task {task_id}"),
        metadata: TaskMetadataViewModel {
            repository: "blocksense/agent-harbor".to_string(),
            branch: "main".to_string(),
            models: vec![agent],
            state: metadata_state,
            timestamp: Utc::now().to_rfc3339(),
            delivery_indicators: String::new(),
        },
        info: TaskExecutionInfoViewModel::default(),
        height: 5,
        card_type,
        focus_element: TaskExecutionFocusState::None,
        needs_redraw: false,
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

fn run_intent_script(
    harness: &mut DashboardFuzzHarness,
    intents: &[IntentAction],
    log: &mut std::fs::File,
) -> Result<(), String> {
    for (step, intent) in intents.iter().enumerate() {
        writeln!(log, "intent_step={step:03} intent={intent:?}")
            .map_err(|error| error.to_string())?;
        harness
            .apply_intent_action(intent)
            .map_err(|error| format!("intent step {step} failed for {intent:?}: {error}"))?;
    }
    Ok(())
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

    if let Err(error) = write_baseline_coverage_report(&mut log) {
        panic!(
            "failed to write baseline coverage report: {error} (log: {})",
            format_log_hint(&log_path)
        );
    }
}

#[test]
fn dashboard_fuzzer_case_seed_derivation_uses_wrapping_math() {
    let (mut log, log_path) =
        common::create_test_log("dashboard_fuzzer_case_seed_derivation_uses_wrapping_math");
    let base_seed = u64::MAX - 7;
    let index = usize::MAX;
    let derived = derive_case_seed(base_seed, index);
    let expected = base_seed.wrapping_add((index as u64).wrapping_mul(CASE_SEED_STRIDE));
    writeln!(
        log,
        "base_seed={:#x} index={} derived={:#x} expected={:#x}",
        base_seed, index, derived, expected
    )
    .expect("write log");
    assert_eq!(
        derived,
        expected,
        "seed derivation must remain wrapping-safe (log: {})",
        format_log_hint(&log_path)
    );
}

#[test]
fn dashboard_fuzzer_invariant_allows_empty_modal_options_with_stale_selection() {
    let (mut log, log_path) =
        common::create_test_log("dashboard_fuzzer_invariant_allows_empty_modal_options");
    let mut harness = DashboardFuzzHarness::new(DEFAULT_WIDTH, DEFAULT_HEIGHT)
        .expect("harness should initialize");
    harness.vm.open_modal(ModalState::ModelSearch);

    if let Some(modal) = harness.vm.active_modal.as_mut() {
        modal.selected_index = 5;
        modal.filtered_options.clear();
        writeln!(
            log,
            "injected empty filtered_options with selected_index={}",
            modal.selected_index
        )
        .expect("write log");
    }

    assert!(
        harness.check_invariants().is_ok(),
        "empty modal options with stale selection should be accepted (log: {})",
        format_log_hint(&log_path)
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

#[test]
fn dashboard_fuzzer_intent_actions_execute() {
    let (mut log, log_path) = common::create_test_log("dashboard_fuzzer_intent_actions_execute");
    let mut harness =
        DashboardFuzzHarness::new(DEFAULT_WIDTH, DEFAULT_HEIGHT).unwrap_or_else(|error| {
            panic!(
                "failed to initialize harness: {error} (log: {})",
                format_log_hint(&log_path)
            )
        });

    let intents = [
        IntentAction::DraftInsertChar('A'),
        IntentAction::DraftInsertNewlineShiftEnter,
        IntentAction::DraftInsertChar('B'),
        IntentAction::DraftInsertNewlineCtrlJ,
        IntentAction::DraftInsertChar('C'),
        IntentAction::GlobalTick,
        IntentAction::GlobalResize {
            width: 128,
            height: 32,
        },
    ];

    if let Err(error) = run_intent_script(&mut harness, &intents, &mut log) {
        panic!(
            "intent script failed: {error} (log: {})",
            format_log_hint(&log_path)
        );
    }

    let draft_text = harness.draft_text();
    writeln!(log, "draft_text={draft_text:?}").expect("write log");
    assert!(
        draft_text.starts_with("A\nB"),
        "shift+enter intent must create a new draft line (log: {})",
        format_log_hint(&log_path)
    );
    assert!(
        draft_text.ends_with('C'),
        "intent sequence should append final character deterministically (log: {})",
        format_log_hint(&log_path)
    );
}

#[test]
fn dashboard_fuzzer_intent_completion_status_is_sticky() {
    let (mut log, log_path) =
        common::create_test_log("dashboard_fuzzer_intent_completion_status_is_sticky");
    let mut harness = DashboardFuzzHarness::new(120, 40).unwrap_or_else(|error| {
        panic!(
            "failed to initialize harness: {error} (log: {})",
            format_log_hint(&log_path)
        )
    });
    let task_id = "intent-status-task";

    harness.ensure_task_card(task_id, TaskState::Running).unwrap_or_else(|error| {
        panic!(
            "failed to seed task card: {error} (log: {})",
            format_log_hint(&log_path)
        )
    });

    let intents = [
        IntentAction::TaskInjectStatus {
            task_id: task_id.to_string(),
            status: TaskState::Completed,
        },
        IntentAction::TaskInjectStatus {
            task_id: task_id.to_string(),
            status: TaskState::Running,
        },
    ];

    if let Err(error) = run_intent_script(&mut harness, &intents, &mut log) {
        panic!(
            "intent status script failed: {error} (log: {})",
            format_log_hint(&log_path)
        );
    }

    let (_, card_type_after_running) =
        harness.task_card_snapshot(task_id).unwrap_or_else(|error| {
            panic!(
                "failed to read task card snapshot: {error} (log: {})",
                format_log_hint(&log_path)
            )
        });
    assert!(
        matches!(card_type_after_running, TaskCardType::Completed { .. }),
        "completed cards must stay completed after non-final updates (log: {})",
        format_log_hint(&log_path)
    );
}

#[test]
fn dashboard_fuzzer_row_scroll_is_stable() {
    let (mut log, log_path) = common::create_test_log("dashboard_fuzzer_row_scroll_is_stable");
    let mut harness =
        DashboardFuzzHarness::new(DEFAULT_WIDTH, DEFAULT_HEIGHT).unwrap_or_else(|error| {
            panic!(
                "failed to initialize harness: {error} (log: {})",
                format_log_hint(&log_path)
            )
        });

    for index in 0..18 {
        let task_id = format!("scroll-task-{index}");
        harness.ensure_task_card(&task_id, TaskState::Running).unwrap_or_else(|error| {
            panic!(
                "failed to seed task card {task_id}: {error} (log: {})",
                format_log_hint(&log_path)
            )
        });
    }

    let last_task_index = harness.vm.task_cards.len().saturating_sub(1);
    harness.vm.focus_element = DashboardFocusState::ExistingTask(last_task_index);
    harness.render_and_check().unwrap_or_else(|error| {
        panic!(
            "render failed: {error} (log: {})",
            format_log_hint(&log_path)
        )
    });
    let first_offset = harness.vm.scroll_offset;
    assert!(
        first_offset > 0,
        "seeded tasks should require vertical scrolling (log: {})",
        format_log_hint(&log_path)
    );

    harness.render_and_check().unwrap_or_else(|error| {
        panic!(
            "second render failed: {error} (log: {})",
            format_log_hint(&log_path)
        )
    });
    let second_offset = harness.vm.scroll_offset;
    assert_eq!(
        first_offset,
        second_offset,
        "re-render without new input must keep row offset stable (log: {})",
        format_log_hint(&log_path)
    );

    let intents = [
        IntentAction::GlobalScrollDown,
        IntentAction::GlobalTick,
        IntentAction::GlobalResize {
            width: 132,
            height: 34,
        },
        IntentAction::GlobalTick,
    ];
    if let Err(error) = run_intent_script(&mut harness, &intents, &mut log) {
        panic!(
            "scroll stability intent script failed: {error} (log: {})",
            format_log_hint(&log_path)
        );
    }

    let stable_offset = harness.vm.scroll_offset;
    harness.render_and_check().unwrap_or_else(|error| {
        panic!(
            "stability render failed: {error} (log: {})",
            format_log_hint(&log_path)
        )
    });
    assert_eq!(
        stable_offset,
        harness.vm.scroll_offset,
        "row scroll offset should remain stable across equivalent redraws (log: {})",
        format_log_hint(&log_path)
    );
}

#[test]
fn dashboard_fuzzer_writes_baseline_coverage_report() {
    let (mut log, log_path) = common::create_test_log("dashboard_fuzzer_writes_baseline_coverage");
    let report_path = match write_baseline_coverage_report(&mut log) {
        Ok(path) => path,
        Err(error) => {
            panic!(
                "write_baseline_coverage_report failed: {error} (log: {})",
                format_log_hint(&log_path)
            );
        }
    };

    let report_bytes = match std::fs::read(&report_path) {
        Ok(content) => content,
        Err(error) => {
            panic!(
                "failed to read report at {}: {error} (log: {})",
                report_path.display(),
                format_log_hint(&log_path)
            );
        }
    };

    let report_json: serde_json::Value = match serde_json::from_slice(&report_bytes) {
        Ok(value) => value,
        Err(error) => {
            panic!(
                "failed to parse report JSON at {}: {error} (log: {})",
                report_path.display(),
                format_log_hint(&log_path)
            );
        }
    };

    let expected_total = BASELINE_CASE_IDS.len() as u64;
    assert_eq!(
        report_json["total_cases"].as_u64(),
        Some(expected_total),
        "coverage report total_cases mismatch (log: {})",
        format_log_hint(&log_path)
    );

    let covered = report_json["status_counts"]["covered"].as_u64().unwrap_or(0);
    let partial = report_json["status_counts"]["partial"].as_u64().unwrap_or(0);
    let missing = report_json["status_counts"]["missing"].as_u64().unwrap_or(0);
    assert!(
        covered > 0,
        "coverage report should record at least one covered baseline case (log: {})",
        format_log_hint(&log_path)
    );
    assert_eq!(
        covered + partial + missing,
        expected_total,
        "status_counts must sum to total_cases (log: {})",
        format_log_hint(&log_path)
    );

    let has_m1 = report_json["cases"]
        .as_array()
        .map(|cases| {
            cases.iter().any(|entry| {
                entry["id"].as_str() == Some("M1")
                    && entry["owner_layer"].as_str() == Some("manual")
            })
        })
        .unwrap_or(false);
    assert!(
        has_m1,
        "coverage report must include manual case M1 (log: {})",
        format_log_hint(&log_path)
    );
}
