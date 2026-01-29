# ViewModel Refactoring Plan

**Status**: Planning Phase
**Target**: Split monolithic `agents_selector_model.rs` (8,748 lines) into focused, maintainable modules
**Estimated Effort**: 3-4 weeks
**Risk Level**: High (touches core UI architecture)

---

## Executive Summary

The current `agents_selector_model.rs` file is a 402KB monolithic ViewModel containing all dashboard functionality. Despite its name suggesting it only handles agent selection, it actually manages the entire TUI application including draft creation, task execution display, modal dialogs, navigation, input handling, and more.

This refactoring will split the monolith into focused, composable modules following the Single Responsibility Principle while maintaining full backward compatibility and test coverage.

---

## Goals

### Primary Goals
1. **Improve Maintainability**: Reduce file size from 8,748 lines to ~500-1,500 lines per module
2. **Clarify Responsibilities**: Each module has a single, well-defined purpose
3. **Enable Parallel Development**: Multiple developers can work on different modules without conflicts
4. **Improve Testability**: Smaller, focused modules are easier to test in isolation
5. **Reduce Cognitive Load**: Developers only need to understand one domain at a time

### Non-Goals
- ❌ Changing the public API (maintain backward compatibility)
- ❌ Rewriting rendering logic (View layer stays unchanged)
- ❌ Modifying domain models (ah-domain-types stays unchanged)
- ❌ Changing test behavior (all tests should pass after refactoring)

---

## Architecture Overview

### Current Architecture (Problematic)

```
crates/ah-tui/src/view_model/
├── agents_selector_model.rs  (8,748 lines) ← EVERYTHING
├── dashboard_model.rs         (7,029 lines) ← DUPLICATE
├── agent_session_model.rs     (small, focused)
├── autocomplete.rs            (small, focused)
├── session_viewer_model.rs    (small, focused)
└── settings_dialog.rs         (small, focused)
```

### Target Architecture (Modular)

```
crates/ah-tui/src/view_model/
├── mod.rs                     (re-exports)
│
├── dashboard/
│   ├── mod.rs                 (main DashboardViewModel)
│   ├── state.rs               (core dashboard state)
│   ├── navigation.rs          (focus & navigation logic)
│   ├── input_handler.rs       (keyboard/mouse event routing)
│   └── lifecycle.rs           (init, update, background loading)
│
├── draft_task/
│   ├── mod.rs                 (draft task management)
│   ├── editor.rs              (text editing operations)
│   ├── autosave.rs            (auto-save logic)
│   └── validation.rs          (draft validation)
│
├── task_execution/            (already exists - expand)
│   ├── mod.rs
│   ├── display.rs             (task card rendering logic)
│   └── event_processor.rs     (task event handling)
│
├── selection_dialogs/
│   ├── mod.rs                 (base dialog behavior)
│   ├── agent_selector.rs      (agent/model selection)
│   ├── repository_selector.rs (repository selection)
│   ├── branch_selector.rs     (branch selection)
│   └── filtering.rs           (common filter logic)
│
├── launch_options/
│   ├── mod.rs                 (launch options modal)
│   ├── advanced_options.rs    (AdvancedLaunchOptions)
│   └── enum_popup.rs          (inline enum picker)
│
├── modal/
│   ├── mod.rs                 (modal management)
│   ├── state.rs               (modal state machine)
│   └── navigation.rs          (modal-specific navigation)
│
├── ui_components/
│   ├── mod.rs
│   ├── footer.rs              (footer view model)
│   ├── status_bar.rs          (status bar view model)
│   └── scroll.rs              (scroll state management)
│
├── agent_session_model.rs     (keep as-is)
├── autocomplete.rs            (keep as-is)
├── session_viewer_model.rs    (keep as-is)
├── settings_dialog.rs         (keep as-is)
└── input.rs                   (keep as-is)
```

---

## Module Responsibilities

### 1. `dashboard/` (Main Orchestrator)

**Purpose**: Coordinate all sub-viewmodels and maintain global state

**Responsibilities**:
- Own all sub-viewmodels (composition over inheritance)
- Route messages to appropriate handlers
- Maintain global UI state (focus, needs_redraw, etc.)
- Coordinate interactions between modules
- Provide main public API

**Key Types**:
```rust
pub struct DashboardViewModel {
    // Sub-viewmodels
    pub draft_manager: DraftTaskManager,
    pub task_display: TaskExecutionDisplay,
    pub selection_dialogs: SelectionDialogManager,
    pub launch_options: LaunchOptionsManager,
    pub modal_manager: ModalManager,
    pub footer: FooterViewModel,
    pub status_bar: StatusBarViewModel,

    // Global state
    pub focus_state: FocusState,
    pub settings: Settings,
    pub tui_config: TuiConfig,

    // Service dependencies (shared via Arc)
    services: Arc<ViewModelServices>,

    // Flags
    pub needs_redraw: bool,
    pub needs_full_clear: bool,
    pub exit_requested: bool,
}
```

**Functions** (50-100 lines each):
- `new()` - Constructor
- `update(&mut self, msg: Msg)` - Main update loop (delegates to sub-modules)
- `handle_key_event()` - Routes to focused module
- `handle_mouse_event()` - Routes to appropriate handler
- `change_focus()` - Focus management
- Public API methods that delegate to sub-modules

**Lines**: ~500-800

---

### 2. `draft_task/` (Draft Management)

**Purpose**: Handle all draft task creation, editing, and auto-saving

**Responsibilities**:
- Manage draft card collection
- Handle text editing operations
- Auto-save drafts with debouncing
- Validate draft fields
- Repository/branch/model selection for drafts

**Key Types**:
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

struct AutoSaveRequest {
    draft_id: String,
    request_id: u64,
    generation: u64,
    description: String,
    repository: String,
    branch: String,
    models: Vec<AgentChoice>,
}
```

**Functions from current ViewModel**:
- `create_draft_task()` - Create new draft
- `update_draft_text()` - Update draft description
- `set_draft_repository()` - Change draft repo
- `set_draft_branch()` - Change draft branch
- `set_draft_model_names()` - Change draft models
- `mark_draft_dirty()` - Mark as unsaved
- `try_start_auto_save()` - Trigger auto-save
- `apply_save_result()` - Handle save response
- `delete_task_by_index()` - Delete draft
- `refresh_draft_cards()` - Rebuild view models

**Helper functions**:
- `create_draft_card_from_task()` - Transform domain → view model
- `create_draft_card_view_models()` - Batch transformation
- `create_draft_card_textarea()` - Create text area widget

**Lines**: ~800-1,200

---

### 3. `task_execution/` (Task Display)

**Purpose**: Display and manage active/completed task cards

**Responsibilities**:
- Manage task card collection
- Process task events (state changes, log updates)
- Update activity displays
- Handle task card interactions
- Task info modal

**Key Types**:
```rust
pub struct TaskExecutionDisplay {
    pub task_cards: Vec<Arc<Mutex<TaskExecutionViewModel>>>,

    // Event processing
    pending_events: HashMap<String, Vec<SessionEvent>>,

    // Services
    task_manager: Arc<dyn TaskManager>,
}
```

**Functions from current ViewModel**:
- `process_task_event()` - Handle single event
- `process_pending_task_events()` - Process queued events
- `update_active_task_activities()` - Refresh activity rows
- `find_task_card_info()` - Look up task by ID
- `open_task_info_for_index()` - Open task info modal
- `refresh_task_cards()` - Rebuild view models
- `handle_task_created()` - Handle new task event
- `handle_initial_tasks_loaded()` - Initial load

**Helper functions**:
- `create_task_card_from_execution()` - Transform domain → view model
- `create_task_card_view_models()` - Batch transformation
- `format_title_from_execution()` - Format task title
- `calculate_card_height()` - Calculate display height

**Lines**: ~600-900

---

### 4. `selection_dialogs/` (All Selection Modals)

**Purpose**: Handle all selection dialogs (agents, repositories, branches)

**Responsibilities**:
- Unified selection dialog behavior
- Filtering and searching
- Group expansion/collapse (for agent groups)
- Option count management (for multi-agent selection)
- Background loading of options

**Key Types**:
```rust
pub struct SelectionDialogManager {
    // Available options
    pub available_repositories: Vec<String>,
    pub available_branches: Vec<String>,
    pub available_models: Vec<AgentChoice>,

    // Loading state
    pub loading_repositories: bool,
    pub loading_branches: bool,
    pub loading_models: bool,

    // Background loading channels
    repositories_receiver: Option<oneshot::Receiver<Vec<String>>>,
    branches_receiver: Option<oneshot::Receiver<Vec<String>>>,
    agents_receiver: Option<oneshot::Receiver<Vec<AgentChoice>>>,

    // Services
    repositories_enumerator: Arc<dyn RepositoriesEnumerator>,
    branches_enumerator: Arc<dyn BranchesEnumerator>,
    agents_enumerator: Arc<dyn AgentsEnumerator>,
}

pub struct AgentSelectorDialog {
    // Agent-specific selection state
    pub selected_agents: Vec<AgentSelectionViewModel>,
    pub group_states: HashMap<String, bool>, // expanded/collapsed
}

pub struct RepositorySelectorDialog {
    // Repository-specific state
}

pub struct BranchSelectorDialog {
    // Branch-specific state
}
```

**Functions from current ViewModel**:
- `select_repository()` - Apply repository selection
- `select_branch()` - Apply branch selection
- `select_model_names()` - Apply agent selection
- `handle_repositories_loaded()` - Handle loaded repos
- `handle_branches_loaded()` - Handle loaded branches
- `handle_models_loaded()` - Handle loaded models
- `get_agent_model_name()` - Map display name to agent name
- `get_agent_type_for_model()` - Determine agent type
- `update_search_modal_filtered_options()` - Filter search results
- `update_model_selection_filtered_options()` - Filter agent list
- `group_label_for_model_name()` - Group label generation
- `handle_increment_decrement_value()` - Adjust agent count

**Helper functions**:
- `build_modal_options()` - Build option list

**Lines**: ~900-1,200

---

### 5. `launch_options/` (Advanced Launch Configuration)

**Purpose**: Handle advanced launch options modal

**Responsibilities**:
- Display and edit launch configuration
- Inline enum picker popup
- Column navigation (Options/Actions/Settings)
- Configuration validation

**Key Types** (already defined):
```rust
pub struct LaunchOptionsManager {
    // Current active modal state
    pub active_modal: Option<LaunchOptionsViewModel>,
    temp_state: Option<LaunchOptionsViewModel>,
}

pub struct LaunchOptionsViewModel {
    pub draft_id: String,
    pub config: AdvancedLaunchOptions,
    pub original_config: AdvancedLaunchOptions,
    pub active_column: LaunchOptionsColumn,
    pub selected_option_index: usize,
    pub inline_enum_popup: Option<InlineEnumPopup>,
}

pub struct AdvancedLaunchOptions {
    pub sandbox_profile: String,
    pub working_copy_mode: String,
    pub fs_snapshots: String,
    // ... ~20 more fields
}
```

**Functions from current ViewModel**:
- `open_launch_options_modal()` - Open modal
- `launch_task()` - Launch with configuration
- `launch_task_with_option()` - Launch with specific option

**Lines**: ~400-600 (much is already defined in structs)

---

### 6. `modal/` (Modal State Management)

**Purpose**: Generic modal infrastructure

**Responsibilities**:
- Modal state machine
- Modal navigation
- Modal lifecycle (open/close)
- Filtered options management

**Key Types**:
```rust
pub struct ModalManager {
    pub active_modal: Option<ModalViewModel>,
    pub modal_state: ModalState,
}

pub struct ModalViewModel {
    pub modal_type: ModalType,
    pub input_value: String,
    pub filtered_options: Vec<FilteredOption>,
    pub selected_index: usize,
}

pub enum ModalType {
    Search { placeholder: String },
    AgentSelection {
        options: Vec<AgentSelectionViewModel>,
        group_states: HashMap<String, bool>,
    },
    LaunchOptions { view_model: LaunchOptionsViewModel },
    Settings { fields: Vec<SettingsFieldViewModel> },
    TaskInfo,
}
```

**Functions from current ViewModel**:
- `open_modal()` - Open modal
- `close_modal()` - Close modal
- `handle_modal_navigation()` - Navigate within modal
- `handle_modal_line_navigation()` - Line-by-line navigation
- `apply_modal_selection()` - Apply selected option
- `handle_dismiss_overlay()` - Handle escape/dismiss
- `update_modal_filtered_options()` - Update filtered list

**Helper functions**:
- `create_modal_view_model()` - Create modal view model

**Lines**: ~400-600

---

### 7. `ui_components/` (UI Component ViewModels)

**Purpose**: Reusable UI component view models

**Responsibilities**:
- Footer view model and updates
- Status bar view model
- Scroll state management
- Minor mode display

**Key Types**:
```rust
pub struct FooterViewModel {
    pub shortcuts: Vec<(String, String)>,
}

pub struct StatusBarViewModel {
    pub status_message: Option<String>,
    pub error_message: Option<String>,
    pub cursor_style: crossterm::cursor::SetCursorStyle,
}

pub struct ScrollState {
    pub scroll_offset: u16,
    pub needs_scrollbar: bool,
    pub total_content_height: u16,
    pub visible_area_height: u16,
}
```

**Functions from current ViewModel**:
- `update_footer()` - Refresh footer
- `create_footer_from_minor_modes()` - Build footer from modes
- `get_active_minor_modes()` - Get current input modes
- `set_status_message()` - Set status message
- `clear_status_message()` - Clear status message
- `set_error_message()` - Set error message
- `clear_error_message()` - Clear error message

**Helper functions**:
- `create_footer_view_model()` - Create footer
- `create_status_bar_view_model()` - Create status bar

**Lines**: ~300-500

---

### 8. Shared Services (`services.rs`)

**Purpose**: Centralize shared dependencies

**Key Type**:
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
```

**Lines**: ~50-100

---

## Data Flow & Interactions

### Message Flow
```
User Input (Key/Mouse)
    ↓
DashboardViewModel::handle_key_event()
    ↓
Route to focused module:
    - DraftTaskManager::handle_edit_operation()
    - ModalManager::handle_modal_navigation()
    - TaskExecutionDisplay::handle_task_interaction()
    ↓
Sub-module updates its state
    ↓
Sub-module returns Result/changes
    ↓
DashboardViewModel coordinates updates
    ↓
UI re-renders
```

### Cross-Module Communication

**Principle**: Minimize direct dependencies between modules

1. **Sub-module → Dashboard**: Return results/events
2. **Dashboard → Sub-module**: Call public methods
3. **Sub-module → Sub-module**: **NEVER** - must go through Dashboard

**Example**: Agent selection → Draft update
```
1. User selects agents in AgentSelectorDialog
2. Dialog returns: Vec<AgentChoice>
3. DashboardViewModel receives result
4. Dashboard calls: draft_manager.set_draft_models(draft_id, agents)
5. DraftTaskManager updates the draft
6. DraftTaskManager triggers auto-save
```

---

## Migration Strategy

### Phase 1: Preparation (Week 1)
1. Delete `dashboard_model.rs` duplicate
2. Rename `agents_selector_model.rs` → `dashboard_model.rs`
3. Create new directory structure
4. Run full test suite to establish baseline

### Phase 2: Extract Utilities (Week 1-2)
1. Extract helper functions to new modules (non-breaking)
   - `create_draft_card_from_task()` → `draft_task/mod.rs`
   - `create_task_card_from_execution()` → `task_execution/display.rs`
   - `create_modal_view_model()` → `modal/mod.rs`
2. Update imports in main file
3. Test after each extraction

### Phase 3: Extract Self-Contained Modules (Week 2)
1. Extract `ui_components/` (Footer, StatusBar, Scroll)
   - Low risk: minimal dependencies
   - Create new files
   - Move types and functions
   - Update main file to use re-exports
2. Extract `launch_options/`
   - Already well-defined types
   - Move AdvancedLaunchOptions and related code
3. Test after each module

### Phase 4: Extract Complex Modules (Week 2-3)
1. Extract `modal/` (Modal management)
   - Create ModalManager struct
   - Move modal-related functions
   - Inject ModalManager into DashboardViewModel
2. Extract `selection_dialogs/`
   - Create SelectionDialogManager struct
   - Move selection-related state and functions
3. Extract `draft_task/`
   - Create DraftTaskManager struct
   - Move draft-related state and functions
4. Extract `task_execution/` improvements
   - Expand existing module
   - Move task display functions

### Phase 5: Refactor Main Dashboard (Week 3)
1. Create `dashboard/` directory
2. Move remaining code into focused files:
   - `state.rs` - Core state
   - `navigation.rs` - Focus/navigation
   - `input_handler.rs` - Input routing
   - `lifecycle.rs` - Init/update/background loading
3. Compose sub-viewmodels in main DashboardViewModel

### Phase 6: Update Public API (Week 3-4)
1. Update `mod.rs` to re-export from new locations
2. Ensure backward compatibility (deprecated re-exports if needed)
3. Update documentation

### Phase 7: Testing & Verification (Week 4)
1. Run full test suite
2. Fix any broken tests
3. Add new module-specific tests
4. Performance testing
5. Manual UI testing

---

## Testing Strategy

### Unit Tests

Each module should have comprehensive unit tests:

```rust
// crates/ah-tui/src/view_model/draft_task/tests.rs
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_draft_task() {
        let manager = DraftTaskManager::new(/* ... */);
        let draft_id = manager.create_draft_task(/* ... */);
        assert!(manager.drafts.iter().any(|d| d.draft_id == draft_id));
    }

    #[test]
    fn test_auto_save_debouncing() {
        // Test that rapid changes don't trigger multiple saves
    }

    #[test]
    fn test_draft_validation() {
        // Test validation rules
    }
}
```

### Integration Tests

Keep existing integration tests, ensure they pass:

```bash
just test-rust-single model_viewmodel_tests
just test-rust-single launch_options_modal_interaction_tests
just test-rust-single agent_loading_tests
```

### Regression Testing

1. Run full test suite before starting: `just test-rust`
2. Run after each extraction: `just test-rust`
3. Compare test results to ensure no regressions

### Manual Testing Checklist

After refactoring:
- [ ] Draft task creation works
- [ ] Text editing works with undo/redo
- [ ] Auto-save triggers correctly
- [ ] Agent selection modal works
- [ ] Repository selection works
- [ ] Branch selection works
- [ ] Advanced launch options work
- [ ] Task launching works
- [ ] Task cards display correctly
- [ ] Task info modal works
- [ ] Navigation works (tab, arrows, etc.)
- [ ] Mouse interaction works
- [ ] Settings dialog works
- [ ] Footer updates correctly
- [ ] Status bar updates correctly

---

## Risk Mitigation

### High Risks

1. **Breaking existing tests**
   - Mitigation: Run tests after each small change
   - Mitigation: Keep test coverage high throughout

2. **Breaking UI behavior**
   - Mitigation: Manual testing after each phase
   - Mitigation: Keep changes incremental

3. **Performance degradation**
   - Mitigation: Benchmark before/after
   - Mitigation: Avoid unnecessary cloning/allocations

4. **Introducing bugs**
   - Mitigation: Code review at each phase
   - Mitigation: Pair programming for complex extractions

### Medium Risks

1. **Merge conflicts** (if other work is ongoing)
   - Mitigation: Coordinate with team
   - Mitigation: Work in feature branch, merge frequently

2. **Documentation drift**
   - Mitigation: Update docs as code changes
   - Mitigation: Final doc pass at end

### Low Risks

1. **Build time increase** (more modules)
   - Acceptable tradeoff for maintainability
   - Rust compilation is already parallelized

---

## Success Criteria

### Quantitative Metrics

- ✅ No file larger than 1,500 lines
- ✅ All existing tests pass
- ✅ Code coverage maintained or improved
- ✅ No performance regression (benchmark TUI responsiveness)
- ✅ Build time increase < 10%

### Qualitative Metrics

- ✅ Each module has a clear, single responsibility
- ✅ Cross-module dependencies are minimal and explicit
- ✅ New developers can understand one module without reading others
- ✅ Tests can be written for individual modules
- ✅ Documentation clearly explains architecture

---

## Future Improvements

After this refactoring:

1. **Extract remaining large files**
   - `settings_dialog.rs` (75 KB) - could be split further
   - `task_entry.rs` (62 KB) - could be split into editor/controls/validation

2. **Implement event bus** for loose coupling
   - Replace direct method calls with event publication
   - Enable better testability and plugin architecture

3. **Add trait-based abstractions**
   - Define traits for common ViewModel behaviors
   - Enable mocking for tests

4. **Performance optimizations**
   - Incremental updates instead of full rebuilds
   - Lazy evaluation of expensive computations
   - Memoization of derived state

---

## Approval & Sign-off

Before starting:
- [ ] Review with team
- [ ] Get stakeholder approval
- [ ] Allocate dedicated time (minimize interruptions)
- [ ] Create feature branch
- [ ] Set up daily check-ins for progress tracking

---

## References

- [Original PRD: `specs/Public/TUI-PRD.md`](../../specs/Public/TUI-PRD.md)
- [MVVM Architecture Guide: `docs/MVVM-in-Ratatui.md`](../MVVM-in-Ratatui.md)
- [Testing Guide: `CLAUDE.md`](../../CLAUDE.md)
- Current codebase: `crates/ah-tui/src/view_model/agents_selector_model.rs`
