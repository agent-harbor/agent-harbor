# ViewModel Refactoring Status

**Epic**: Split monolithic ViewModel into focused, maintainable modules
**Start Date**: TBD
**Target Completion**: TBD (Estimated 3-4 weeks)
**Owner**: TBD
**Related Documents**: `docs/ViewModel-Refactoring-Plan.md`

---

## Overview

Refactor `agents_selector_model.rs` (8,748 lines) into focused, composable modules to improve maintainability, testability, and developer experience.

**Key Metrics**:
- Current file size: 402KB (8,748 lines)
- Target: Multiple files, each 500-1,500 lines
- Code duplication: Remove duplicate `dashboard_model.rs` (7,029 lines)
- Test coverage: Maintain or improve (no regressions)

---

## Phase 1: Preparation

### Task 1.1: Establish Baseline
**Status**: Not Started
**Priority**: P0 (Blocking)
**Owner**: TBD
**Estimated Effort**: 2 hours

**Description**: Document current state and establish test baseline

**Steps**:
1. Run full test suite and record results:
   ```bash
   just test-rust 2>&1 | tee baseline-tests.log
   ```
2. Record current test counts (passed/failed/ignored)
3. Run linter and record issues:
   ```bash
   just lint-rust 2>&1 | tee baseline-lint.log
   ```
4. Measure build time:
   ```bash
   time cargo build --release
   ```
5. Create baseline metrics document

**Verification**:
- [ ] Test results documented
- [ ] Lint results documented
- [ ] Build time documented
- [ ] Baseline committed to repo

---

### Task 1.2: Delete Duplicate File
**Status**: Not Started
**Priority**: P0 (Blocking)
**Owner**: TBD
**Estimated Effort**: 30 minutes
**Depends On**: Task 1.1

**Description**: Remove the duplicate `dashboard_model.rs` file

**Steps**:
1. Verify no active imports of `dashboard_model.rs`:
   ```bash
   grep -r "use.*dashboard_model\|mod dashboard_model" crates/ah-tui/src --include="*.rs"
   ```
2. If imports exist, update them to use `agents_selector_model`
3. Delete the file:
   ```bash
   git rm crates/ah-tui/src/view_model/dashboard_model.rs
   ```
4. Update `mod.rs` if needed (should already only export `agents_selector_model`)
5. Run tests to confirm no breakage:
   ```bash
   just test-rust
   ```
6. Commit:
   ```bash
   git commit -m "refactor(ah-tui): remove duplicate dashboard_model.rs

   This file was a duplicate of agents_selector_model.rs created during an
   incomplete refactoring in November 2025. The agents_selector_model.rs is
   the canonical version and contains the full feature set including advanced
   launch options."
   ```

**Verification**:
- [ ] File deleted
- [ ] All tests pass
- [ ] No import errors
- [ ] Committed

**Rollback Plan**: If tests fail, `git revert` the commit

---

### Task 1.3: Rename to Dashboard Model
**Status**: Not Started
**Priority**: P0 (Blocking)
**Owner**: TBD
**Estimated Effort**: 1 hour
**Depends On**: Task 1.2

**Description**: Rename `agents_selector_model.rs` → `dashboard_model.rs` for clarity

**Rationale**: The file contains the entire dashboard ViewModel, not just agent selection. The name should reflect its actual responsibility.

**Steps**:
1. Rename the file:
   ```bash
   git mv crates/ah-tui/src/view_model/agents_selector_model.rs \
          crates/ah-tui/src/view_model/dashboard_model.rs
   ```
2. Update `mod.rs` to import from new name:
   ```rust
   // Change: pub mod agents_selector_model;
   // To:     pub mod dashboard_model;

   // Update re-exports
   pub use dashboard_model::{
       AgentSelectionViewModel, DashboardFocusState, FooterAction, ModalType,
       ModalViewModel, MouseAction, Msg, SettingsFieldType, SettingsFieldViewModel,
       StatusBarViewModel, TaskCardInfo, TaskCardTypeEnum, TaskItem, ViewModel,
       create_draft_card_from_task,
   };
   ```
3. Update any internal cross-references in the codebase:
   ```bash
   grep -r "agents_selector_model" crates/ah-tui/src --include="*.rs"
   ```
4. Update documentation and comments
5. Run tests:
   ```bash
   just test-rust
   ```
6. Commit:
   ```bash
   git commit -m "refactor(ah-tui): rename agents_selector_model to dashboard_model

   This file contains the main dashboard ViewModel, not just agent selection.
   Renaming to accurately reflect its responsibility before splitting into
   focused modules."
   ```

**Verification**:
- [ ] File renamed
- [ ] Module imports updated
- [ ] All tests pass
- [ ] Build succeeds
- [ ] Committed

**Rollback Plan**: `git revert` the commit

---

### Task 1.4: Create Directory Structure
**Status**: Not Started
**Priority**: P0 (Blocking)
**Owner**: TBD
**Estimated Effort**: 30 minutes
**Depends On**: Task 1.3

**Description**: Create new directory structure for split modules

**Steps**:
1. Create new directories:
   ```bash
   mkdir -p crates/ah-tui/src/view_model/dashboard
   mkdir -p crates/ah-tui/src/view_model/draft_task
   mkdir -p crates/ah-tui/src/view_model/selection_dialogs
   mkdir -p crates/ah-tui/src/view_model/launch_options
   mkdir -p crates/ah-tui/src/view_model/modal
   mkdir -p crates/ah-tui/src/view_model/ui_components
   ```
2. Create placeholder `mod.rs` files in each:
   ```bash
   echo "// Module placeholder - to be implemented" | tee \
     crates/ah-tui/src/view_model/dashboard/mod.rs \
     crates/ah-tui/src/view_model/draft_task/mod.rs \
     crates/ah-tui/src/view_model/selection_dialogs/mod.rs \
     crates/ah-tui/src/view_model/launch_options/mod.rs \
     crates/ah-tui/src/view_model/modal/mod.rs \
     crates/ah-tui/src/view_model/ui_components/mod.rs
   ```
3. Update parent `mod.rs` to declare new modules:
   ```rust
   // Add to crates/ah-tui/src/view_model/mod.rs
   pub mod dashboard;
   pub mod draft_task;
   pub mod selection_dialogs;
   pub mod launch_options;
   pub mod modal;
   pub mod ui_components;
   ```
4. Verify build succeeds:
   ```bash
   cargo check
   ```
5. Commit:
   ```bash
   git add crates/ah-tui/src/view_model/
   git commit -m "refactor(ah-tui): create module structure for ViewModel split"
   ```

**Verification**:
- [ ] Directories created
- [ ] Placeholder files created
- [ ] Build succeeds
- [ ] Committed

---

## Phase 2: Extract Utilities & Helper Functions

### Task 2.1: Extract Draft Card Utilities
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 2 hours
**Depends On**: Task 1.4

**Description**: Move draft card helper functions to `draft_task/` module

**Functions to Move**:
- `create_draft_card_textarea()` (line ~7884)
- `create_draft_card_from_task()` (line ~7899)
- `create_draft_card_view_models()` (line ~8081)

**Steps**:
1. Create `crates/ah-tui/src/view_model/draft_task/card_builder.rs`
2. Copy the three functions above to new file
3. Add necessary imports
4. Make functions public: `pub fn create_draft_card_from_task(...)`
5. Update `draft_task/mod.rs`:
   ```rust
   mod card_builder;
   pub use card_builder::{
       create_draft_card_from_task,
       create_draft_card_view_models,
       create_draft_card_textarea,
   };
   ```
6. In `dashboard_model.rs`, replace implementations with imports:
   ```rust
   use crate::view_model::draft_task::{
       create_draft_card_from_task,
       create_draft_card_view_models,
       create_draft_card_textarea,
   };
   ```
7. Delete the original function implementations from `dashboard_model.rs`
8. Run tests:
   ```bash
   just test-rust
   ```
9. Commit

**Verification**:
- [ ] Functions moved
- [ ] Imports updated
- [ ] All tests pass
- [ ] No duplicate code
- [ ] Committed

**Rollback Plan**: Keep git history clean; revert if issues arise

---

### Task 2.2: Extract Task Card Utilities
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 2 hours
**Depends On**: Task 2.1

**Description**: Move task execution card utilities to `task_execution/` module

**Functions to Move**:
- `create_task_card_from_execution()` (line ~7979)
- `create_task_card_view_models()` (line ~8155)
- `format_title_from_execution()` (line ~8251)
- `calculate_card_height()` (line ~8258)

**Steps**:
1. Create `crates/ah-tui/src/view_model/task_execution/card_builder.rs`
2. Copy functions to new file
3. Make public and add imports
4. Update `task_execution/mod.rs` to re-export
5. Update imports in `dashboard_model.rs`
6. Delete original implementations
7. Run tests: `just test-rust`
8. Commit

**Verification**:
- [ ] Functions moved
- [ ] All tests pass
- [ ] Committed

---

### Task 2.3: Extract Modal Utilities
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 1.5 hours
**Depends On**: Task 2.2

**Description**: Move modal helper functions to `modal/` module

**Functions to Move**:
- `create_modal_view_model()` (line ~8265)
- `build_modal_options()` (line ~8446)

**Steps**:
1. Create `crates/ah-tui/src/view_model/modal/builder.rs`
2. Copy functions
3. Update re-exports
4. Update imports in `dashboard_model.rs`
5. Test and commit

**Verification**:
- [ ] Functions moved
- [ ] All tests pass
- [ ] Committed

---

### Task 2.4: Extract UI Component Utilities
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 2 hours
**Depends On**: Task 2.3

**Description**: Move footer and status bar helpers to `ui_components/`

**Functions to Move**:
- `create_footer_view_model()` (line ~8508)
- `create_status_bar_view_model()` (line ~8733)
- `copy_to_system_clipboard()` (line ~8484)

**Steps**:
1. Create `crates/ah-tui/src/view_model/ui_components/footer.rs`
2. Create `crates/ah-tui/src/view_model/ui_components/status_bar.rs`
3. Create `crates/ah-tui/src/view_model/ui_components/clipboard.rs`
4. Move functions to respective files
5. Update re-exports in `ui_components/mod.rs`
6. Update imports in `dashboard_model.rs`
7. Test and commit

**Verification**:
- [ ] Functions moved
- [ ] All tests pass
- [ ] Committed

---

## Phase 3: Extract Self-Contained Modules

### Task 3.1: Extract Launch Options Module
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 4 hours
**Depends On**: Task 2.4

**Description**: Move launch options types and logic to dedicated module

**Types to Move**:
- `LaunchOptionsColumn` enum (line ~2376)
- `AdvancedLaunchOptions` struct (line ~2383)
- `InlineEnumPopup` struct (line ~2462)
- `LaunchOptionsViewModel` struct (line ~2469)
- `impl Default for AdvancedLaunchOptions` (line ~2417)
- `impl AdvancedLaunchOptions` (line ~2448)

**Functions to Move from ViewModel**:
- `open_launch_options_modal()` (line ~7171)
- Related launch option handling logic

**Steps**:
1. Create `crates/ah-tui/src/view_model/launch_options/types.rs`
2. Move all types above
3. Create `crates/ah-tui/src/view_model/launch_options/manager.rs`:
   ```rust
   pub struct LaunchOptionsManager {
       pub active_modal: Option<LaunchOptionsViewModel>,
       temp_state: Option<LaunchOptionsViewModel>,
   }

   impl LaunchOptionsManager {
       pub fn new() -> Self { ... }
       pub fn open_modal(&mut self, draft_id: String, config: AdvancedLaunchOptions) { ... }
       pub fn close_modal(&mut self) { ... }
   }
   ```
4. Update `launch_options/mod.rs` to re-export
5. Update ViewModel to use `LaunchOptionsManager`:
   ```rust
   pub struct ViewModel {
       pub launch_options: LaunchOptionsManager,
       // ... other fields
   }
   ```
6. Update all references to `temp_launch_options` → `launch_options.temp_state`
7. Update `open_launch_options_modal()` to delegate to manager
8. Run tests: `just test-rust-single launch_options_modal_interaction_tests`
9. Run full test suite: `just test-rust`
10. Commit

**Verification**:
- [ ] Types moved
- [ ] Manager struct created
- [ ] All tests pass
- [ ] No breaking changes to public API
- [ ] Committed

---

### Task 3.2: Extract Modal Management Module
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 6 hours
**Depends On**: Task 3.1

**Description**: Extract modal state and navigation logic

**Types to Move**:
- `ModalViewModel` struct (line ~2481)
- `ModalType` enum (line ~2491)
- `FilteredOption` enum (line ~252)

**Functions to Move**:
- `open_modal()` (line ~7021)
- `close_modal()` (line ~7211)
- `handle_modal_navigation()` (line ~664)
- `handle_modal_line_navigation()` (line ~882)
- `handle_dismiss_overlay()` (line ~336)
- `update_modal_filtered_options()` (line ~960)

**Steps**:
1. Create `crates/ah-tui/src/view_model/modal/state.rs` with types
2. Create `crates/ah-tui/src/view_model/modal/manager.rs`:
   ```rust
   pub struct ModalManager {
       pub active_modal: Option<ModalViewModel>,
       pub modal_state: ModalState,
   }

   impl ModalManager {
       pub fn new() -> Self { ... }
       pub fn open(&mut self, modal_type: ModalType) { ... }
       pub fn close(&mut self) { ... }
       pub fn handle_navigation(&mut self, direction: NavigationDirection) -> bool { ... }
       pub fn is_open(&self) -> bool { ... }
   }
   ```
3. Update ViewModel to use ModalManager
4. Update all modal-related calls to delegate to manager
5. Run tests
6. Commit

**Verification**:
- [ ] Types moved
- [ ] Manager created
- [ ] Navigation works
- [ ] All tests pass
- [ ] Committed

---

### Task 3.3: Extract UI Components Module
**Status**: Not Started
**Priority**: P2
**Owner**: TBD
**Estimated Effort**: 4 hours
**Depends On**: Task 3.2

**Description**: Extract footer and status bar management

**Types to Move**:
- `FooterViewModel` struct (line ~2544)
- `StatusBarViewModel` struct (line ~2550)

**Functions to Move**:
- `update_footer()` (line ~7008)
- `create_footer_from_minor_modes()` (line ~6987)
- `get_active_minor_modes()` (line ~6955)
- `set_status_message()` (line ~7320)
- `clear_status_message()` (line ~7326)
- `set_error_message()` (line ~7332)
- `clear_error_message()` (line ~7337)

**Steps**:
1. Move FooterViewModel to `ui_components/footer.rs`
2. Move StatusBarViewModel to `ui_components/status_bar.rs`
3. Create `ui_components/scroll.rs` for scroll state:
   ```rust
   pub struct ScrollState {
       pub scroll_offset: u16,
       pub needs_scrollbar: bool,
       pub total_content_height: u16,
       pub visible_area_height: u16,
   }
   ```
4. Update ViewModel to compose these:
   ```rust
   pub struct ViewModel {
       pub footer: FooterViewModel,
       pub status_bar: StatusBarViewModel,
       pub scroll: ScrollState,
       // ...
   }
   ```
5. Update all references
6. Test and commit

**Verification**:
- [ ] Components extracted
- [ ] Footer updates work
- [ ] Status messages work
- [ ] All tests pass
- [ ] Committed

---

## Phase 4: Extract Complex Modules

### Task 4.1: Extract Selection Dialogs Module
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 8 hours
**Depends On**: Task 3.3

**Description**: Extract agent/repository/branch selection logic

**Types to Move**:
- `AgentSelectionViewModel` struct (line ~2518)

**State to Move from ViewModel**:
- `available_repositories: Vec<String>`
- `available_branches: Vec<String>`
- `available_models: Vec<AgentChoice>`
- `loading_repositories: bool`
- `loading_branches: bool`
- `loading_models: bool`
- Background loading channels for repos/branches/agents

**Functions to Move**:
- `select_repository()` (line ~7247)
- `select_branch()` (line ~7266)
- `select_model_names()` (line ~7285)
- `handle_repositories_loaded()` (line ~7673)
- `handle_branches_loaded()` (line ~7678)
- `handle_models_loaded()` (line ~7683)
- `get_agent_model_name()` (line ~315)
- `get_agent_type_for_model()` (line ~325)
- `update_search_modal_filtered_options()` (line ~507)
- `update_model_selection_filtered_options()` (line ~566)
- `group_label_for_model_name()` (line ~560)
- `handle_increment_decrement_value()` (line ~454)

**Steps**:
1. Create `selection_dialogs/types.rs` with AgentSelectionViewModel
2. Create `selection_dialogs/manager.rs`:
   ```rust
   pub struct SelectionDialogManager {
       pub available_repositories: Vec<String>,
       pub available_branches: Vec<String>,
       pub available_models: Vec<AgentChoice>,

       loading_repositories: bool,
       loading_branches: bool,
       loading_models: bool,

       // Background loading
       repositories_receiver: Option<oneshot::Receiver<Vec<String>>>,
       branches_receiver: Option<oneshot::Receiver<Vec<String>>>,
       agents_receiver: Option<oneshot::Receiver<Vec<AgentChoice>>>,

       // Services
       repositories_enumerator: Arc<dyn RepositoriesEnumerator>,
       branches_enumerator: Arc<dyn BranchesEnumerator>,
       agents_enumerator: Arc<dyn AgentsEnumerator>,
   }
   ```
3. Create specialized selector modules:
   - `selection_dialogs/agent_selector.rs`
   - `selection_dialogs/repository_selector.rs`
   - `selection_dialogs/branch_selector.rs`
4. Create `selection_dialogs/filtering.rs` for common filter logic
5. Update ViewModel to use SelectionDialogManager:
   ```rust
   pub struct ViewModel {
       pub selection_dialogs: SelectionDialogManager,
       // ...
   }
   ```
6. Update all references to delegate to manager
7. Run tests: `just test-rust-single agent_loading_tests`
8. Run full suite: `just test-rust`
9. Commit

**Verification**:
- [ ] Manager created
- [ ] Selection functions work
- [ ] Background loading works
- [ ] Filtering works
- [ ] All tests pass
- [ ] Committed

---

### Task 4.2: Extract Draft Task Module
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 10 hours
**Depends On**: Task 4.1

**Description**: Extract draft task creation and management

**State to Move**:
- `draft_cards: Vec<TaskEntryViewModel>`
- `save_request_counter: u64`
- Auto-save related state

**Functions to Move**:
- `create_draft_task()` (line ~2172)
- `create_draft_task_internal()` (line ~2196)
- `update_draft_text()` (line ~7586)
- `set_draft_repository()` (line ~7599)
- `set_draft_branch()` (line ~7609)
- `set_draft_model_names()` (line ~7619)
- `mark_focused_draft_unsaved()` (line ~7546)
- `mark_draft_dirty()` (line ~7552)
- `delete_task_by_index()` (line ~7568)
- `refresh_draft_cards()` (line ~7870)
- `get_focused_draft_card()` (line ~7488)
- `get_focused_draft_card_mut()` (line ~7479)
- `try_start_auto_save()` (line ~6327)
- `apply_save_result()` (line ~6277)

**Steps**:
1. Create `draft_task/manager.rs`:
   ```rust
   pub struct DraftTaskManager {
       pub drafts: Vec<TaskEntryViewModel>,

       // Auto-save state
       save_request_counter: u64,
       pending_saves: HashMap<String, AutoSaveRequest>,
       last_save_time: HashMap<String, Instant>,

       // Services
       task_manager: Arc<dyn TaskManager>,
       ui_tx: UiSender<Msg>,
   }

   impl DraftTaskManager {
       pub fn create_draft(&mut self, ...) -> String { ... }
       pub fn update_text(&mut self, draft_id: &str, text: &str) { ... }
       pub fn set_repository(&mut self, draft_id: &str, repo: &str) { ... }
       pub fn set_branch(&mut self, draft_id: &str, branch: &str) { ... }
       pub fn set_models(&mut self, draft_id: &str, models: Vec<AgentChoice>) { ... }
       pub fn delete_draft(&mut self, draft_id: &str) { ... }
       pub fn try_auto_save(&mut self, draft_id: &str) { ... }
   }
   ```
2. Create `draft_task/autosave.rs` for auto-save logic
3. Create `draft_task/validation.rs` for validation
4. Move AutoSaveRequestPayload struct (line ~239)
5. Update ViewModel to use DraftTaskManager
6. Update all references
7. Run tests: `just test-rust-single prd_input_tests`
8. Run full suite
9. Commit

**Verification**:
- [ ] Manager created
- [ ] Draft creation works
- [ ] Editing works
- [ ] Auto-save works
- [ ] Deletion works
- [ ] All tests pass
- [ ] Committed

---

### Task 4.3: Expand Task Execution Module
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 8 hours
**Depends On**: Task 4.2

**Description**: Move task display and event processing to task_execution module

**State to Move**:
- `task_cards: Vec<Arc<Mutex<TaskExecutionViewModel>>>`
- Pending event queues

**Functions to Move**:
- `process_task_event()` (line ~7371)
- `process_pending_task_events()` (line ~7393)
- `update_active_task_activities()` (line ~7645)
- `find_task_card_info()` (line ~7342)
- `open_task_info_for_index()` (line ~7078)
- `refresh_task_cards()` (line ~7875)
- `handle_task_created()` (line ~7723)
- `handle_initial_tasks_loaded()` (line ~7727)

**Steps**:
1. Create `task_execution/display.rs`:
   ```rust
   pub struct TaskExecutionDisplay {
       pub task_cards: Vec<Arc<Mutex<TaskExecutionViewModel>>>,
       pending_events: HashMap<String, Vec<SessionEvent>>,
       task_manager: Arc<dyn TaskManager>,
   }
   ```
2. Create `task_execution/event_processor.rs` for event handling
3. Move functions
4. Update ViewModel to use TaskExecutionDisplay
5. Test and commit

**Verification**:
- [ ] Display manager created
- [ ] Event processing works
- [ ] Task cards update correctly
- [ ] All tests pass
- [ ] Committed

---

## Phase 5: Refactor Main Dashboard

### Task 5.1: Extract Navigation Logic
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 6 hours
**Depends On**: Task 4.3

**Description**: Move focus and navigation logic to dedicated module

**Functions to Move**:
- `change_focus()` (line ~7014)
- `focus_next_control()` (line ~1066)
- `focus_previous_control()` (line ~407)
- `navigate_up_hierarchy()` (line ~7736)
- `navigate_down_hierarchy()` (line ~7796)
- `handle_overlay_navigation()` (line ~281)
- `handle_autocomplete_navigation()` (line ~929)

**Steps**:
1. Create `dashboard/navigation.rs`:
   ```rust
   pub struct NavigationState {
       pub focus_element: DashboardFocusState,
       pub selected_card: usize,
   }

   impl NavigationState {
       pub fn change_focus(&mut self, new_focus: DashboardFocusState) { ... }
       pub fn move_next(&mut self) -> bool { ... }
       pub fn move_previous(&mut self) -> bool { ... }
   }
   ```
2. Move navigation functions
3. Update ViewModel to use NavigationState
4. Test and commit

**Verification**:
- [ ] Navigation extracted
- [ ] Focus changes work
- [ ] Tab navigation works
- [ ] Arrow navigation works
- [ ] All tests pass
- [ ] Committed

---

### Task 5.2: Extract Input Handling
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 8 hours
**Depends On**: Task 5.1

**Description**: Move input routing and handling logic

**Functions to Move**:
- `handle_key_event()` (line ~3910)
- `handle_keyboard_operation()` (line ~4467)
- `handle_char_input()` (line ~1114)
- `handle_backspace()` (line ~1295)
- `handle_delete()` (line ~1403)
- `handle_enter()` (line ~1494)
- `handle_escape()` (line ~2145)
- `handle_ctrl_n()` (line ~2150)
- `handle_mouse_click()` (line ~5828)
- `handle_mouse_drag()` (line ~5850)
- `handle_mouse_up()` (line ~5933)
- `handle_mouse_scroll()` (line ~5952)
- `perform_mouse_action()` (line ~6628)
- `handle_task_entry_operation()` (line ~3093)
- `handle_bubbled_operation()` (line ~3281)
- `handle_modal_operation()` (line ~3289)
- `handle_dashboard_operation()` (line ~3876)
- `handle_autocomplete_accept()` (line ~3884)
- `process_dashboard_operation()` (line ~4526)

**Steps**:
1. Create `dashboard/input_handler.rs`:
   ```rust
   pub struct InputHandler {
       // Reference to sub-modules for delegation
   }

   impl InputHandler {
       pub fn handle_key(&self, vm: &mut ViewModel, key: KeyEvent) -> bool { ... }
       pub fn handle_mouse(&self, vm: &mut ViewModel, action: MouseAction) -> bool { ... }

       fn route_to_focused_module(&self, vm: &mut ViewModel, op: KeyboardOperation) { ... }
   }
   ```
2. Move input handling functions
3. Create routing logic to delegate to appropriate sub-modules
4. Update ViewModel to use InputHandler
5. Run extensive input tests
6. Commit

**Verification**:
- [ ] Input routing works
- [ ] Keyboard input works
- [ ] Mouse input works
- [ ] All operations routed correctly
- [ ] All tests pass
- [ ] Committed

---

### Task 5.3: Extract Background Loading
**Status**: Not Started
**Priority**: P2
**Owner**: TBD
**Estimated Effort**: 4 hours
**Depends On**: Task 5.2

**Description**: Move background loading coordination

**State to Move**:
- `loading_files: bool`
- `loading_workflows: bool`
- `files_loaded: bool`
- `workflows_loaded: bool`
- `preloaded_files: Vec<String>`
- `preloaded_workflows: Vec<String>`
- Loading channels

**Functions to Move**:
- `start_background_loading()` (line ~6090)
- `check_background_loading()` (line ~6213)

**Steps**:
1. Create `dashboard/background_loader.rs`:
   ```rust
   pub struct BackgroundLoader {
       loading_files: bool,
       loading_workflows: bool,
       files_loaded: bool,
       workflows_loaded: bool,

       preloaded_files: Vec<String>,
       preloaded_workflows: Vec<String>,

       files_receiver: Option<oneshot::Receiver<Vec<String>>>,
       workflows_receiver: Option<oneshot::Receiver<Vec<String>>>,

       workspace_files: Arc<dyn WorkspaceFilesEnumerator>,
       workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator>,
   }
   ```
2. Move loading functions
3. Update ViewModel
4. Test and commit

**Verification**:
- [ ] Background loading works
- [ ] Files load correctly
- [ ] Workflows load correctly
- [ ] All tests pass
- [ ] Committed

---

### Task 5.4: Create Shared Services Module
**Status**: Not Started
**Priority**: P2
**Owner**: TBD
**Estimated Effort**: 2 hours
**Depends On**: Task 5.3

**Description**: Centralize service dependencies

**Steps**:
1. Create `dashboard/services.rs`:
   ```rust
   pub struct ViewModelServices {
       pub workspace_files: Arc<dyn WorkspaceFilesEnumerator>,
       pub workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator>,
       pub workspace_terms: Arc<dyn WorkspaceTermsEnumerator>,
       pub task_manager: Arc<dyn TaskManager>,
       pub repositories_enumerator: Arc<dyn RepositoriesEnumerator>,
       pub branches_enumerator: Arc<dyn BranchesEnumerator>,
       pub agents_enumerator: Arc<dyn AgentsEnumerator>,
       pub ui_tx: UiSender<Msg>,
   }

   impl ViewModelServices {
       pub fn new(...) -> Self { ... }
   }
   ```
2. Update sub-modules to receive `Arc<ViewModelServices>` instead of individual services
3. Refactor ViewModel constructor to use services struct
4. Test and commit

**Verification**:
- [ ] Services struct created
- [ ] All modules updated
- [ ] Constructor simplified
- [ ] All tests pass
- [ ] Committed

---

### Task 5.5: Finalize Dashboard Module
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 6 hours
**Depends On**: Task 5.4

**Description**: Move remaining dashboard code into focused files

**Steps**:
1. Create `dashboard/state.rs` for core state:
   ```rust
   pub struct DashboardState {
       pub needs_redraw: bool,
       pub needs_full_clear: bool,
       pub exit_confirmation_armed: bool,
       pub exit_requested: bool,
       pub word_wrap_enabled: bool,
       pub show_autocomplete_border: bool,
       pub cursor_style: SetCursorStyle,
       // ... other UI state
   }
   ```
2. Create `dashboard/lifecycle.rs` for init/update:
   ```rust
   impl ViewModel {
       pub fn new(...) -> Self { ... }
       pub fn update(&mut self, msg: Msg) -> Result<(), String> { ... }
       pub fn handle_tick(&mut self) -> bool { ... }
   }
   ```
3. Move remaining functions to appropriate files
4. Create clean `dashboard/mod.rs` that re-exports everything:
   ```rust
   mod state;
   mod navigation;
   mod input_handler;
   mod background_loader;
   mod services;
   mod lifecycle;

   pub use state::*;
   pub use navigation::*;
   // ... other re-exports

   pub struct ViewModel {
       // Composed sub-viewmodels
       pub draft_manager: DraftTaskManager,
       pub task_display: TaskExecutionDisplay,
       pub selection_dialogs: SelectionDialogManager,
       pub launch_options: LaunchOptionsManager,
       pub modal_manager: ModalManager,
       pub footer: FooterViewModel,
       pub status_bar: StatusBarViewModel,
       pub navigation: NavigationState,

       // Services
       pub services: Arc<ViewModelServices>,
       pub autocomplete: InlineAutocomplete,

       // State
       pub state: DashboardState,
       pub settings: Settings,
       pub tui_config: TuiConfig,
   }
   ```
5. Test extensively
6. Commit

**Verification**:
- [ ] All code moved
- [ ] Clean module structure
- [ ] Composition working
- [ ] All tests pass
- [ ] Committed

---

## Phase 6: Update Public API

### Task 6.1: Update Module Re-exports
**Status**: Not Started
**Priority**: P0 (Blocking)
**Owner**: TBD
**Estimated Effort**: 2 hours
**Depends On**: Task 5.5

**Description**: Update `view_model/mod.rs` to export from new locations

**Steps**:
1. Update `crates/ah-tui/src/view_model/mod.rs`:
   ```rust
   // Main ViewModel (now in dashboard/)
   pub use dashboard::{
       DashboardFocusState,
       FooterAction,
       MouseAction,
       Msg,
       TaskCardInfo,
       TaskCardTypeEnum,
       TaskItem,
       ViewModel,
   };

   // Selection dialogs
   pub use selection_dialogs::{
       AgentSelectionViewModel,
   };

   // Modal
   pub use modal::{
       ModalType,
       ModalViewModel,
   };

   // UI Components
   pub use ui_components::{
       FooterViewModel,
       StatusBarViewModel,
   };

   // Draft task
   pub use draft_task::{
       create_draft_card_from_task,
   };

   // ... other re-exports
   ```
2. Verify no breaking changes to external users
3. Run full test suite
4. Commit

**Verification**:
- [ ] Re-exports updated
- [ ] Public API unchanged
- [ ] All tests pass
- [ ] External code unaffected
- [ ] Committed

---

### Task 6.2: Add Deprecation Warnings (If Needed)
**Status**: Not Started
**Priority**: P3 (Optional)
**Owner**: TBD
**Estimated Effort**: 1 hour
**Depends On**: Task 6.1

**Description**: Add deprecation warnings for any changed APIs

**Steps**:
1. Identify any API changes
2. Add `#[deprecated]` attributes:
   ```rust
   #[deprecated(since = "0.x.0", note = "Use ViewModel::new() instead")]
   pub fn create_view_model(...) -> ViewModel { ... }
   ```
3. Update documentation
4. Commit

**Verification**:
- [ ] Deprecations added where needed
- [ ] Documentation updated
- [ ] Committed

**Note**: Only if APIs changed (unlikely with this refactoring)

---

### Task 6.3: Update Documentation
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 4 hours
**Depends On**: Task 6.1

**Description**: Update all documentation to reflect new structure

**Files to Update**:
- `docs/ViewModel-Refactoring-Plan.md` - Mark as complete
- Module-level documentation in each new module
- Public API documentation
- Architecture diagrams (if any)

**Steps**:
1. Add module-level docs to each new module:
   ```rust
   //! Draft Task Management
   //!
   //! This module handles all draft task creation, editing, and auto-saving.
   //! It provides the `DraftTaskManager` which manages a collection of draft
   //! task cards and coordinates auto-save operations.
   ```
2. Update top-level `view_model/mod.rs` documentation
3. Update `MVVM-in-Ratatui.md` if exists
4. Update any architecture documentation
5. Commit

**Verification**:
- [ ] All modules documented
- [ ] Public API documented
- [ ] Architecture docs updated
- [ ] Committed

---

## Phase 7: Testing & Verification

### Task 7.1: Run Full Test Suite
**Status**: Not Started
**Priority**: P0 (Blocking)
**Owner**: TBD
**Estimated Effort**: 2 hours
**Depends On**: Task 6.3

**Description**: Comprehensive test verification

**Steps**:
1. Run full test suite:
   ```bash
   just test-rust 2>&1 | tee refactored-tests.log
   ```
2. Compare to baseline (Task 1.1):
   ```bash
   diff baseline-tests.log refactored-tests.log
   ```
3. Investigate any differences
4. Fix any failing tests
5. Document results

**Verification**:
- [ ] All tests pass
- [ ] No new failures
- [ ] Test count unchanged or increased
- [ ] Results documented

**Exit Criteria**: 100% test pass rate, same or better than baseline

---

### Task 7.2: Add Module-Specific Tests
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 8 hours
**Depends On**: Task 7.1

**Description**: Add unit tests for each new module

**Modules to Test**:
- `draft_task/` - Draft creation, editing, auto-save
- `selection_dialogs/` - Agent/repo/branch selection
- `launch_options/` - Launch configuration
- `modal/` - Modal state machine
- `task_execution/` - Event processing
- `ui_components/` - Footer/status updates

**Steps**:
1. For each module, create `tests.rs`:
   ```rust
   // draft_task/tests.rs
   #[cfg(test)]
   mod tests {
       use super::*;

       #[test]
       fn test_create_draft() { ... }

       #[test]
       fn test_auto_save_debouncing() { ... }

       #[test]
       fn test_draft_validation() { ... }
   }
   ```
2. Aim for 80%+ coverage per module
3. Run tests: `cargo test --package ah-tui`
4. Commit

**Verification**:
- [ ] Each module has tests
- [ ] Test coverage ≥80% per module
- [ ] All tests pass
- [ ] Committed

---

### Task 7.3: Performance Testing
**Status**: Not Started
**Priority**: P2
**Owner**: TBD
**Estimated Effort**: 4 hours
**Depends On**: Task 7.2

**Description**: Verify no performance regression

**Metrics to Measure**:
- Build time
- Test execution time
- UI responsiveness (manual)
- Memory usage

**Steps**:
1. Measure build time:
   ```bash
   cargo clean
   time cargo build --release
   ```
2. Compare to baseline (Task 1.1)
3. Run benchmark tests if available
4. Manual UI testing for responsiveness:
   - Type in draft textarea (should be instant)
   - Navigate with keyboard (should be instant)
   - Open/close modals (should be instant)
   - Launch tasks (should queue immediately)
5. Document results

**Verification**:
- [ ] Build time within 10% of baseline
- [ ] Test time within 10% of baseline
- [ ] UI feels responsive
- [ ] No memory leaks
- [ ] Results documented

**Acceptance Criteria**: No user-perceivable performance degradation

---

### Task 7.4: Manual UI Testing
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 4 hours
**Depends On**: Task 7.3

**Description**: Comprehensive manual testing of all UI functionality

**Test Checklist**:
```
Draft Tasks:
[ ] Create new draft (Ctrl+N)
[ ] Type in draft textarea
[ ] Select repository
[ ] Select branch
[ ] Select model(s)
[ ] Advanced launch options
[ ] Launch task
[ ] Auto-save triggers
[ ] Delete draft

Agent Selection:
[ ] Open agent selector
[ ] Filter agents
[ ] Select single agent
[ ] Select multiple agents (count)
[ ] Expand/collapse groups
[ ] Apply selection

Repository/Branch Selection:
[ ] Open repository selector
[ ] Filter repositories
[ ] Select repository
[ ] Open branch selector
[ ] Filter branches
[ ] Select branch

Task Execution:
[ ] View active tasks
[ ] Task cards display correctly
[ ] Task info modal opens
[ ] Activity updates appear
[ ] Task completion detected

Navigation:
[ ] Tab navigation works
[ ] Shift+Tab works
[ ] Arrow keys work
[ ] Mouse clicks work
[ ] Scrolling works

Modals:
[ ] Modals open correctly
[ ] Modals close with Esc
[ ] Modal navigation works
[ ] Apply changes works
[ ] Cancel works

Footer/Status:
[ ] Footer shows correct shortcuts
[ ] Status messages appear
[ ] Error messages appear
[ ] Messages clear correctly
```

**Verification**:
- [ ] All checklist items pass
- [ ] No UI glitches observed
- [ ] No crashes
- [ ] Behavior identical to pre-refactoring

---

### Task 7.5: Lint & Code Quality Check
**Status**: Not Started
**Priority**: P1
**Owner**: TBD
**Estimated Effort**: 2 hours
**Depends On**: Task 7.4

**Description**: Verify code quality and lint compliance

**Steps**:
1. Run linter:
   ```bash
   just lint-rust 2>&1 | tee refactored-lint.log
   ```
2. Compare to baseline:
   ```bash
   diff baseline-lint.log refactored-lint.log
   ```
3. Fix any new warnings (don't just disable!)
4. Run clippy:
   ```bash
   cargo clippy -- -D warnings
   ```
5. Run rustfmt:
   ```bash
   cargo fmt --check
   ```
6. Fix any issues
7. Commit

**Verification**:
- [ ] No new lint warnings
- [ ] Clippy passes with -D warnings
- [ ] Code is formatted
- [ ] Code quality maintained or improved
- [ ] Committed

---

## Phase 8: Finalization

### Task 8.1: Update CHANGELOG
**Status**: Not Started
**Priority**: P2
**Owner**: TBD
**Estimated Effort**: 1 hour
**Depends On**: Task 7.5

**Description**: Document the refactoring in CHANGELOG

**Steps**:
1. Add entry to CHANGELOG.md:
   ```markdown
   ## [Unreleased]

   ### Changed
   - **[INTERNAL]** Refactored monolithic ViewModel (8,748 lines) into focused,
     composable modules to improve maintainability and testability. This is an
     internal change with no impact on public API or behavior. (#ISSUE_NUMBER)
   ```
2. Commit

**Verification**:
- [ ] CHANGELOG updated
- [ ] Committed

---

### Task 8.2: Create PR
**Status**: Not Started
**Priority**: P0 (Blocking)
**Owner**: TBD
**Estimated Effort**: 2 hours
**Depends On**: Task 8.1

**Description**: Create pull request for review

**Steps**:
1. Push branch:
   ```bash
   git push origin feature/viewmodel-refactoring
   ```
2. Create PR with description:
   ```markdown
   # ViewModel Refactoring

   ## Summary

   Refactored the monolithic `agents_selector_model.rs` (8,748 lines) into focused,
   maintainable modules following the Single Responsibility Principle.

   ## Motivation

   The original file had grown too large and handled too many responsibilities,
   making it difficult to maintain and understand. This refactoring splits it into
   logical modules while maintaining full backward compatibility.

   ## Changes

   - Deleted duplicate `dashboard_model.rs`
   - Renamed `agents_selector_model.rs` → `dashboard_model.rs`
   - Extracted modules:
     - `draft_task/` - Draft management and auto-save
     - `selection_dialogs/` - Agent/repository/branch selection
     - `launch_options/` - Advanced launch configuration
     - `modal/` - Modal state management
     - `task_execution/` - Task display and events
     - `ui_components/` - Footer, status bar, scroll state
     - `dashboard/` - Main orchestrator

   ## Testing

   - All existing tests pass
   - Added XX new module-specific tests
   - Manual UI testing completed
   - Performance verified (no regression)

   ## Migration Guide

   No migration needed - public API unchanged.

   ## Related Issues

   Fixes #ISSUE_NUMBER
   ```
3. Request reviews from team
4. Address review feedback

**Verification**:
- [ ] PR created
- [ ] Reviews requested
- [ ] CI passes

---

### Task 8.3: Address Review Feedback
**Status**: Not Started
**Priority**: P0 (Blocking)
**Owner**: TBD
**Estimated Effort**: Variable
**Depends On**: Task 8.2

**Description**: Incorporate reviewer feedback

**Steps**:
1. Read all review comments
2. Address each comment:
   - Make requested changes
   - Respond with clarifications
   - Push follow-up commits
3. Re-request review after changes
4. Repeat until approved

**Verification**:
- [ ] All comments addressed
- [ ] All reviewers approved
- [ ] CI green

---

### Task 8.4: Merge & Deploy
**Status**: Not Started
**Priority**: P0 (Blocking)
**Owner**: TBD
**Estimated Effort**: 30 minutes
**Depends On**: Task 8.3

**Description**: Merge to main and monitor

**Steps**:
1. Squash or rebase commits if requested
2. Merge PR
3. Monitor CI on main branch
4. Monitor for any issues in next few days
5. Update this status document to "Complete"

**Verification**:
- [ ] PR merged
- [ ] Main branch CI green
- [ ] No production issues
- [ ] Status document updated

---

## Success Metrics

**Quantitative**:
- ✅ Largest file ≤ 1,500 lines (Target: ~500-1,200 per module)
- ✅ All tests pass (100% pass rate)
- ✅ Code coverage maintained or improved
- ✅ Build time increase < 10%
- ✅ No performance regression

**Qualitative**:
- ✅ Each module has single, clear responsibility
- ✅ Dependencies between modules minimized
- ✅ Code is more maintainable
- ✅ Documentation is clear and comprehensive
- ✅ Team can understand modules independently

---

## Rollback Plan

If critical issues arise after merge:

1. **Immediate**: Revert merge commit
   ```bash
   git revert -m 1 <merge-commit-sha>
   git push origin main
   ```

2. **Short-term**: Investigate and fix issues in feature branch

3. **Long-term**: Re-merge with fixes after thorough testing

---

## Notes & Lessons Learned

_To be filled during/after refactoring_

### Challenges Encountered

### Solutions Found

### Recommendations for Future Refactorings

---

## Appendix: File Size Comparison

### Before Refactoring
```
agents_selector_model.rs:  8,748 lines (402 KB)
dashboard_model.rs:        7,029 lines (309 KB) [DUPLICATE]
Total:                    15,777 lines (711 KB)
```

### After Refactoring (Target)
```
dashboard/
  mod.rs:              ~500 lines
  state.rs:            ~300 lines
  navigation.rs:       ~400 lines
  input_handler.rs:    ~600 lines
  lifecycle.rs:        ~400 lines
  services.rs:         ~100 lines
  background_loader.rs:~300 lines

draft_task/
  mod.rs:              ~200 lines
  manager.rs:          ~600 lines
  autosave.rs:         ~300 lines
  card_builder.rs:     ~300 lines

selection_dialogs/
  mod.rs:              ~200 lines
  manager.rs:          ~500 lines
  agent_selector.rs:   ~400 lines
  repository_selector.rs: ~200 lines
  branch_selector.rs:  ~200 lines
  filtering.rs:        ~300 lines

launch_options/
  mod.rs:              ~100 lines
  types.rs:            ~400 lines
  manager.rs:          ~300 lines

modal/
  mod.rs:              ~100 lines
  manager.rs:          ~400 lines
  state.rs:            ~200 lines

task_execution/
  display.rs:          ~500 lines
  event_processor.rs:  ~400 lines
  card_builder.rs:     ~300 lines

ui_components/
  footer.rs:           ~300 lines
  status_bar.rs:       ~200 lines
  scroll.rs:           ~100 lines

Total:                ~9,000 lines (similar code, better organized)
Largest file:         ~600 lines
```

**Result**: Code is split into manageable modules, each under 1,500 lines.
