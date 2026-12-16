### Overview

This document tracks the implementation status of the [TUI-PRD.md](../../../specs/TUI-PRD.md) functionality.

Goal: deliver a production-ready terminal-based dashboard for creating, monitoring, and managing agent coding sessions with seamless multiplexer integration, keyboard-driven workflows, and REST service connectivity.

**Current Status**: Settings Dialog implementation ~85% complete. Navigation/rendering are complete, and the core persistence path now applies dialog changes into `Settings` and writes `[general]` and `[agent]` options to scoped config files when saving from the Settings modal. MCP Tools config path has been integrated and wired through the entire stack. The agent selection modal now exposes a grouped, collapsible tree view with keyboard and mouse support, and the Active Agents tab supports collapsing/expanding per-agent groups while preserving enable/disable semantics. Linux tmux workflow: `ah tui` auto-attaches/switches into tmux; the dashboard runs in its own `agent-harbor` window (F1 returns there); tasks launch into a shared `ah-tasks` window with panes per session (multi-agent tasks add panes); dashboard task focus locates the correct tmux pane via pane titles; stop requests surface errors in the status bar. Dashboard shows live "last 3 lines" activity for local tasks (PTY output → `SessionEvent::Log`). PATH injection is implemented for tmux panes to inherit the parent shell `PATH` (addresses "os error 2" when agent binaries aren't found), and tmux-launched agents are wrapped with `TERM=screen-256color-bce` (when available) to improve blank-line background rendering in some TUIs; see `notes/tui-linux-handoff.md`.
**Test Results**: All existing TUI tests are passing, including new unit and integration tests that cover Settings→dialog hydration, `apply_changes()` for general and agent options, and `save_to_scope()` TOML generation for the `[general]` and `[agent]` sections; persistence is now verified for MCP config path and core agent settings in addition to general settings. Additional tests exercise the agent selector tree navigation and Active Agents group toggling behavior.
**Last Updated**: January 16, 2026

Total estimated timeline: 12-16 weeks (broken into major phases with parallel development tracks)

### PRD Compliance — Snapshot (as of 2025-10-18)

| PRD Requirement                                                       | Status             | Notes                                                                                                                                                                                      |
| --------------------------------------------------------------------- | ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Dashboard with Project/Branch/Agent selectors + multiline task editor | ✅ Met (T2)        | Implemented with MVVM and golden snapshots for 80x24 & 120x40; keyboard navigation verified.                                                                                               |
| Contextual single-line footer shortcuts                               | ✅ Met (T2)        | Footer shows dynamic hints (e.g., "↑↓ Navigate • Ctrl+C x2 Quit") and varies by focus.                                                                                                     |
| Keyboard-only operation & predictable focus                           | ✅ Met (T2)        | Navigation (Tab/Shift+Tab, arrows, Enter/Esc) covered by tests; add a11y checks later.                                                                                                     |
| Settings Dialog with configuration management                         | 🟡 Partial (T2.6)  | UI and navigation complete; Enter/Ctrl+S now apply settings and persist general + agent options including MCP config path, but keyboard shortcut editing remains unimplemented. ~85% done. |
| Multiplexer abstraction layer                                         | ✅ Met (T3.1-T3.3) | `ah-mux-core` trait + `ah-mux` impls; tmux + kitty done, zellij/screen in T3.8.                                                                                                            |
| Auto-attach/launch in multiplexer with standard split layout          | 🟡 Partial (T3.6)  | tmux auto-attach + dedicated dashboard window; tasks in shared `ah-tasks` window; PATH injection + TERM wrapping implemented.                                                              |
| Real-time session monitoring via SSE                                  | ⏳ Pending (T3.7)  | Remote SSE pending; local mode now surfaces last-3-line activity from PTY output in the dashboard.                                                                                         |
| Remote mode (REST service, cross-host attach)                         | ⏳ Pending (T3.7)  | Milestone drafted; needs automated verification.                                                                                                                                           |
| Inline validation & non-intrusive errors                              | ⏳ Pending (T3.9)  | Baseline error handling exists; expand coverage & snapshots.                                                                                                                               |
| Status bar (backend, last op)                                         | ⏳ Pending (T3.9)  | Add assertions/goldens for backend indicator & last action.                                                                                                                                |
| Persistence (last selections, theme)                                  | ⏳ Pending (T3.10) | Implement local-db-backed persistence & tests.                                                                                                                                             |
| Autocomplete in editor (/@ menus)                                     | ✅ Met (T4.2)      | Full inline autocomplete with tui-textarea fork, nucleo matching, and comprehensive tests implemented.                                                                                     |
| Theming & accessibility (high-contrast)                               | ⏳ Pending (T4.3)  | Themes described in PRD; add implementation & a11y tests.                                                                                                                                  |
| Arena Mode (side-by-side agent comparison)                            | ✅ Met (T4.8)      | Toggle, opponent auto-selection, non-interactive/interactive modes, collapse, 60+ tests. See T4.8 milestone.                                                                               |
| Task-centric dashboard UI                                             | ⏳ Pending (T3.5)  | Complete dashboard implementation with task cards and branding.                                                                                                                            |
| Task creation → multiplexer launch workflow                           | 🟡 Partial (T3.6)  | Task creation launches into mux panes; shared `ah-tasks` window avoids splitting dashboard; PATH injection + TERM wrapping implemented.                                                    |

**Interpretation:** Core infrastructure complete (MVVM, comprehensive multiplexer abstraction with all 11 backends, extensive testing framework). Settings Dialog ~85% implemented: UI/navigation complete, persistence layer fully wired with MCP config path support integrated through entire stack (Settings → ViewModel → TaskManager → AgentExecutor). apply_changes() now handles general and agent settings including MCP tools configuration. Inline autocomplete (T4.2) fully implemented with tui-textarea fork, nucleo matching, and comprehensive tests. Next priorities: Complete remaining apply_changes() fields, implement keyboard shortcut editing, then T3.4 Static dashboard rendering, T3.5 Dashboard UI implementation. Full PRD compliance requires completing T2.6, T3.5-T3.10 core functionality.

### Recent Changes (Last 5 Commits - January 13, 2026)

**1. MCP Tools Integration (commits: 91eea592, bf2eaca4)**

- ✅ Added MCP config path field to Agent Settings tab in TUI with full editing support
- ✅ Integrated MCP config path through entire stack:
  - Settings struct: Added `mcp_config_path` field
  - TaskManager trait: Added `set_mcp_config_path()` method
  - AgentExecutor: Added MCP config path support with `--mcp-config` flag passed to agent commands
  - ViewModel: Wired MCP config path updates to TaskManager when settings are applied
- ✅ TOML persistence: MCP config path persists to `[agent]` section and loads from TOML
- ✅ Comprehensive tests: 5 new unit tests covering persistence, whitespace handling, and loading from TOML
- **Files Modified**:
  - `crates/ah-tui/src/settings.rs` - Added mcp_config_path field
  - `crates/ah-tui/src/view_model/settings_dialog.rs` - Added MCP config path editing logic
  - `crates/ah-tui/src/view/dialogs.rs` - Added MCP Tools section UI rendering
  - `crates/ah-core/src/task_manager.rs` - Added set_mcp_config_path() to TaskManager trait
  - `crates/ah-core/src/agent_executor.rs` - Added MCP config path to AgentExecutionConfig
  - `crates/ah-tui/tests/settings_dialog_tests.rs` - Added 5 new tests

**2. GitHub Copilot CLI Support (commits: e2742b20)**

- ✅ Added GitHub Copilot CLI as a stable (non-experimental) agent
- ✅ Added support for 8 models: claude-sonnet-4.5, claude-sonnet-4, claude-haiku-4.5, gpt-5, gpt-5.1, gpt-5.1-codex-mini, gpt-5.1-codex, gemini-3-pro-preview
- ✅ Default model: claude-sonnet-4.5
- ✅ Capabilities: CodeGeneration, FileEditing
- ✅ Removed duplicate Codex entry that was misnamed as Copilot
- ✅ Comprehensive test coverage: 9 new tests for Copilot agent catalog integration
- **Files Modified**:
  - `crates/ah-core/src/agent_catalog.rs` - Updated agent metadata with Copilot support
  - `crates/ah-core/tests/agent_catalog_tests.rs` - Added 9 new Copilot tests
  - `crates/ah-domain-types/src/agent.rs` - Removed Copilot from experimental features

**3. Google Gemini CLI Support (commits: 84d91e63)**

- ✅ Updated Gemini from experimental to stable status
- ✅ Updated model versions from old to new 2.5 series:
  - Old: gemini-pro, gemini-flash
  - New: gemini-2.5-pro, gemini-2.5-flash, gemini-2.5-flash-lite
- ✅ Default model: gemini-2.5-pro (updated from gemini-pro)
- ✅ Removed experimental feature flag requirement for Gemini
- **Files Modified**:
  - `crates/ah-core/src/agent_catalog.rs` - Updated Gemini agent metadata
  - `crates/ah-core/tests/agent_catalog_tests.rs` - Updated test expectations
  - `specs/3rd-Party-Agents/Gemini-CLI.md` - Updated documentation

**4. TUI PRD Documentation Update (commit: 9676b56c)**

- ✅ Added MCP Tools config path option to PRD Agent Settings tab section
- **Files Modified**:
  - `specs/TUI-PRD.md` - Added Config Path to MCP Tools List section

### Milestone Completion & Outstanding Tasks

Each milestone maintains an **outstanding tasks list** that tracks specific deliverables, bugs, and improvements. When milestones are completed, their sections are expanded with:

- Implementation details and architectural decisions
- References to key source files for diving into the implementation
- Test coverage reports and known limitations
- Integration points with other milestones/tracks

### TUI Feature Set

The TUI implementation provides these core capabilities:

- **Simplified Dashboard**: Project, Branch, and Agent selectors with task description editor
- **Multiplexer Integration**: Auto-attach to tmux/zellij/screen sessions with split-pane layouts
- **Keyboard-Driven UI**: Full keyboard navigation with contextual hotkeys and shortcuts
- **REST Service Backend**: Remote server connectivity for task creation and monitoring
- **Session Management**: Launch tasks directly into multiplexer windows with proper pane layout
- **Responsive Layout**: Fixed-height selectors with resizable description editor
- **Contextual Help**: Dynamic footer showing relevant shortcuts based on current UI state
- **Error Handling**: Inline validation messages and graceful error recovery

### Parallel Development Tracks

✅ **Infrastructure established (T1-T2 completed)** - All development tracks can now proceed in parallel:

- **UI Components Track** ✅ **COMPLETED**: Full MVVM architecture with Ratatui widgets, state management, and keyboard navigation
- **REST Client Track** ✅ **COMPLETED**: Rust REST API client crate fully implemented and tested
- **Multiplexer Integration Track** ✅ **COMPLETED**: Full multiplexer abstraction layer with all 11 backends (tmux, kitty, zellij, screen, wezterm, tilix, windows-terminal, ghostty, vim, neovim, emacs)
- **CLI Integration Track** ✅ **COMPLETED**: `ah tui` command with proper flag handling integrated
- **Testing Infrastructure Track** ✅ **COMPLETED**: Comprehensive TUI testing framework with scenario automation and interactive debugging

### Approach

- **Ratatui + Crossterm**: Modern Rust terminal UI framework with cross-platform terminal handling
- **REST Client Crate**: Dedicated `ah-rest-client` crate for API communication with mock server development
- **Multiplexer Abstraction**: Unified interface for tmux/zellij/screen with auto-detection and fallback
- **State-Driven UI**: Reactive UI updates based on REST API responses and user interactions
- **Mock-First Development**: Start with comprehensive REST client testing against mock server ([Mock Server README](../../../webui/mock-server/README.md))
- **Integration Testing**: Playwright-style terminal automation for comprehensive E2E coverage
- **Progressive Enhancement**: Core functionality works without advanced terminal features

**Mock Server Setup**: See [Mock Server README](../../../webui/mock-server/README.md) for instructions on starting the mock REST API server (`just webui-mock-server`) required for TUI development and testing.

### Development Phases (with Parallel Tracks)

**Phase 1: Foundation** (3-4 weeks total)

**T1. Infrastructure Setup and REST Client** ✅ **COMPLETED** (September 26, 2025)

- **Deliverables**:
  - ✅ Rust REST API contracts crate (`ah-rest-api-contract`) with schema types and validation
  - ✅ Rust REST client crate (`ah-rest-client`) with full API coverage
  - ✅ Ratatui + Crossterm project scaffolding with basic event loop
  - ✅ Mock server integration for development and testing
  - ✅ Basic CLI command structure with `--remote-server` flag support
  - ✅ Project structure following [Repository-Layout.md](../../../specs/Repository-Layout.md) guidelines
  - ✅ Development tooling configuration (Cargo, Clippy, testing framework)

- **Test Coverage** (Comprehensive API Contract + Unit):
  - [x] REST client API contract tests against mock server: All endpoints match [REST-Service/](../../../specs/REST-Service) specs
  - [x] Authentication handling tests against mock server: API key, JWT, and OIDC flows
  - [x] Error response parsing tests against mock server: Problem+JSON error format handling
  - [x] Pagination handling tests against mock server: page/perPage query params and response metadata
  - [x] CLI flag parsing tests: `--remote-server` flag validation and config integration
  - [x] Basic UI rendering tests: Ratatui widget initialization and layout

- **Verification** (Automated Unit + Integration):
  - [x] Unit tests for REST API contracts crate covering schema validation
  - [x] Unit tests for REST client crate covering all API endpoints against mock server
  - [x] Integration tests against mock server for end-to-end API flows and error scenarios
  - [x] CLI tests verifying `ah tui --remote-server` command parsing
  - [x] Build tests: All crates compile successfully with Cargo
  - [x] Tooling tests: Clippy and rustfmt configurations work across all crates

- **Implementation Details**:
  - **Architecture**: Clean separation between API contracts, client, and UI layers following [Repository-Layout.md](../../../specs/Repository-Layout.md) guidelines
  - **REST API Contracts**: Complete type definitions for all [REST-Service/](../../../specs/REST-Service) endpoints with serde serialization and validator-based input validation
  - **REST Client**: Full async HTTP client with reqwest, supporting authentication (API key, JWT), error handling, and SSE streaming (placeholder)
  - **TUI Framework**: Ratatui + Crossterm with event-driven architecture, basic dashboard layout, and keyboard navigation
  - **CLI Integration**: `ah tui --remote-server` command with authentication options integrated into existing ah-cli structure
  - **Mock Server Ready**: Client configured to work with mock server at `http://localhost:3001` as specified

- **Key Source Files**:
  - `crates/ah-rest-api-contract/src/types.rs` - Complete API schema definitions
  - `crates/ah-rest-api-contract/src/validation.rs` - Input validation logic
  - `crates/ah-rest-client/src/client.rs` - HTTP client implementation
  - `crates/ah-rest-client/src/auth.rs` - Authentication handling
  - `crates/ah-tui/src/app.rs` - Main TUI application logic
  - `crates/ah-tui/src/ui.rs` - UI components and rendering
  - `crates/ah-cli/src/tui.rs` - CLI command integration

- **Integration Points**:
  - REST client can be used by WebUI components for consistent API access
  - TUI ready for mock server integration (`just webui-mock-server`)
  - CLI follows existing patterns for seamless user experience

**T2. Core Dashboard Layout** ✅ **COMPLETED** (September 26, 2025)

- **Deliverables**:
  - ✅ Three-section dashboard layout (selectors + description editor) with MVVM architecture
  - ✅ Fixed-height list widgets for Project, Branch, and Agent selectors with filtering
  - ✅ Resizable multiline task description editor with keyboard navigation
  - ✅ Full keyboard navigation between sections (Tab/Shift+Tab, arrow keys)
  - ✅ REST data loading and display with loading states and error handling
  - ✅ Dynamic footer with contextual shortcuts based on current focus
  - ✅ Complete message-driven state machine (keyboard, time, network events)

- **Test Coverage** (Comprehensive Integration + UI + Testing Framework):
  - [x] Layout rendering tests: Dashboard renders correctly on different terminal sizes (80x24, 120x40)
  - [x] Keyboard navigation tests: Tab cycling and arrow key navigation work
  - [x] Selector interaction tests: List filtering and selection functionality
  - [x] Editor resizing tests: Ctrl+Up/Down resize operations
  - [x] REST data integration tests: API responses populate selectors correctly
  - [x] Footer shortcut tests: Context-sensitive shortcuts display appropriately
  - [x] MVVM architecture tests: ViewModel correctly derives state from Model
  - [x] State machine tests: Message handling and state transitions work correctly

- **Verification** (Automated E2E + Manual):
  - ✅ Playwright-style terminal automation tests for UI interactions via test scenarios
  - ✅ Manual verification: Layout adapts to terminal width/height changes
  - ✅ Manual verification: Keyboard shortcuts work as specified in [TUI-PRD.md](../../../specs/TUI-PRD.md)
  - ✅ Interactive scenario player for manual testing and debugging

- **Implementation Details**:
  - **MVVM Architecture**: Clean separation between Model (domain logic), ViewModel (presentation logic), and View (Ratatui rendering)
  - **Message System**: Typed messages (Key, Tick, Net) drive deterministic state transitions
  - **State Machine**: Complete state management with keyboard input, time events, and REST responses
  - **Testing Framework**: Comprehensive scenario-based testing with interactive and automated runners
  - **Mock Integration**: Full mock REST client for isolated development and testing

- **Key Source Files**:
  - `crates/ah-tui/src/model.rs` - State machine and business logic
  - `crates/ah-tui/src/viewmodel.rs` - Presentation state derivation
  - `crates/ah-tui/src/msg.rs` - Message types for state transitions
  - `crates/ah-tui/src/test_runtime.rs` - Deterministic test execution engine
  - `crates/ah-tui-test/src/main.rs` - Interactive and automated test runners

**T2.5. Advanced Launch Options & Session Persistence** ✅ **COMPLETED** (November 28, 2025)

- **Deliverables**:
  - ✅ Advanced options modal with two-column layout (options + launch shortcuts)
  - ✅ TUI lifetime-only persistence for advanced options in draft cards
  - ✅ Split mode preference memory (TUI lifetime-only, not persisted to disk)
  - ✅ Advanced options preserved across task launches within TUI lifetime
  - ✅ Comprehensive keyboard shortcuts (t/s/h/v/T/S/H/V) from modal
  - ✅ Consistent behavior across all launch methods (keyboard, modal, Go button)
  - ✅ Modal keyboard shortcuts: 'Space' key to toggle/edit values, 'Enter' key to apply changes, 'Esc' key to discard changes
  - ✅ Mouse interaction support: Clickable hint text for Apply and Cancel actions
  - ✅ Visual feedback: Single-line hint display with semantic color coding: "ENTER Apply • Esc Cancel • SPACE Edit Value" (success/error/primary colors for keys, bold styling)
  - ✅ Focus restoration: Focus returns to task description textarea after modal closes via any method (ESC, Enter key, or split launch shortcuts t/s/h/v/T/S/H/V)

- **Test Coverage**:
  - ✅ Advanced options stored in draft card when modal closed
  - ✅ Advanced options applied to TaskLaunchParams correctly
  - ✅ Advanced options preserved when new draft card created after launch
  - ✅ Split mode preference remembered and applied as default
  - ✅ Keyboard shortcuts work from both modal and textarea
  - ✅ All launch methods use consistent advanced options flow
  - ✅ 'Space' key toggles boolean values (test: `test_space_key_toggles_boolean_options`)
  - ✅ 'Enter' key saves changes and closes modal (test: `test_enter_key_saves_and_closes_like_a_key`)
  - ✅ 'Enter' key in enum popup selects value without closing modal (test: `test_enter_in_enum_popup_selects_value`)
  - ✅ 'Esc' key discards changes and restores original config (test: `test_esc_key_discards_changes_and_restores_original`)
  - ✅ Mouse clicks on hint text work for both Apply and Cancel (tests: `test_mouse_click_apply_saves_changes`, `test_mouse_click_cancel_discards_changes`)
  - ✅ Keyboard and mouse interactions are interchangeable (test: `test_mouse_click_and_keyboard_interchangeable`)
  - ✅ Edge cases: Multiple ESC presses don't corrupt state, no prior config restoration works correctly
  - ✅ Focus restoration verified after applying changes (test: `test_focus_restoration_after_enter_key`)
  - ✅ Focus restoration verified when using split launch shortcuts (test: `test_split_launch_shortcut_restores_focus_to_task_description`)
  - ✅ Character shortcuts (t/s/h/v/T/S/H/V) save advanced options WITH task input (test: `advanced_options_saved_via_character_shortcuts_with_task_input`)
  - ✅ Character shortcuts (t/s/h/v/T/S/H/V) save advanced options WITHOUT task input (test: `advanced_options_saved_via_character_shortcuts_without_task_input`)
  - ✅ Advanced options persist across multiple modal openings (test: `advanced_options_persist_across_multiple_modal_openings`)

- **Implementation Details**:
  - **Advanced Options Storage**: Stored in `TaskEntryViewModel.advanced_options` field, persisting for the TUI lifetime
  - **Split Mode Memory**: Stored in `Settings.default_split_mode` (TUI-lifetime-only, not written to disk)
  - **Disk Persistence Removed**: Removed `Settings::save_default_split_mode()` to prevent configuration file pollution
  - **Consistent Launch Flow**: All launch paths retrieve options from draft card or use defaults
  - **Options Flow**: Configure → Store in Card → Launch with Options
  - **Modal State Management**: `LaunchOptionsViewModel` now includes `original_config` field to support change discarding
  - **Change Control**: `close_modal(save_changes: bool)` function provides explicit control over applying or discarding changes
  - **Mouse Interactions**: Registered clickable areas for hint text with `MouseAction::ModalApplyChanges` and `MouseAction::ModalCancelChanges`
  - **Keyboard Shortcuts**:
    - Space key bound to `ActivateCurrentItem` operation for toggling/editing values in modal
    - Enter key applies changes and closes modal (special handling in LaunchOptions context)
    - Removed `ApplyModalChanges` operation (previously bound to 'A' key)

- **Architecture**:
  - **Before**: Advanced options extracted from modal at launch time → inconsistent behavior based on launch method
  - **After**: Advanced options stored in draft card state → consistent across all launch methods
  - **Benefits**: TUI lifetime-only storage prevents config pollution while maintaining convenience; configure once, launch multiple times

- **Key Source Files**:
  - `crates/ah-tui/src/view_model/agents_selector_model.rs` - Launch flow, advanced options handling, modal interaction logic with special Space/Enter key handling, and mouse action handlers
  - `crates/ah-tui/src/view_model/dashboard_model.rs` - Dashboard launch implementation
  - `crates/ah-tui/src/view_model/task_entry.rs` - TaskEntryViewModel with advanced_options field
  - `crates/ah-tui/src/settings.rs` - Settings with TUI-lifetime-only default_split_mode and keyboard operation definitions
  - `crates/ah-tui/src/view/launch_options_modal.rs` - Modal rendering with two-line hint display ("ENTER Apply • Esc Cancel" and "SPACE Edit Value") and clickable areas
  - `crates/ah-tui/tests/launch_options_modal_interaction_tests.rs` - Comprehensive test suite for Space/Enter keyboard interactions and mouse interactions
  - `crates/ah-tui/tests/lifetime_persistence_tests.rs` - TUI lifetime persistence tests for advanced options across character shortcuts and modal openings

- **Integration Points**:
  - Testing framework can be extended for all future TUI features
  - MVVM architecture ready for real-time updates and session monitoring
  - REST client integration tested and ready for production use

**T2.6. Unified Modal Focus Restoration** ✅ **COMPLETED** (January 2026)

- **Deliverables**:
  - ✅ Consistent focus restoration to task description textarea for all modal types
  - ✅ Unified behavior across repository, branch, model, and settings selector modals
  - ✅ Focus restoration on both ESC (cancel) and Enter (apply) key presses
  - ✅ Alignment with Launch Options modal focus restoration behavior

- **Test Coverage**:
  - ✅ Repository modal returns focus to task description (test: `repository_modal_returns_focus_to_repository_selector`)
  - ✅ Branch modal returns focus to task description (test: `branch_modal_returns_focus_to_branch_selector`)
  - ✅ Model modal returns focus to task description (test: `model_modal_returns_focus_to_model_selector`)
  - ✅ Multiple modal dismissals maintain correct focus (test: `multiple_modal_dismissals_maintain_correct_focus`)
  - ✅ Enter key selection returns focus to task description (test: `viewmodel_enter_selects_from_modal_and_returns_focus`)
  - ✅ Draft button navigation maintains focus consistency (test: `test_draft_button_navigation_focus`)

- **Implementation Details**:
  - **Unified Behavior**: All modal types now use consistent focus restoration logic
  - **ESC Key Handling**: Updated `handle_dismiss_overlay` to restore focus to `CardFocusElement::TaskDescription` for all modal types (Search, AgentSelection, LaunchOptions, Settings)
  - **Enter Key Handling**: Removed explicit focus override in `handle_modal_operation` for AgentSelection that was setting focus to ModelSelector after Enter
  - **Workflow Optimization**: After making any selection via a modal, users are immediately returned to the primary text editing context where they can continue editing or quickly launch tasks

- **Architecture**:
  - **Before**: Different modal types had inconsistent focus restoration behavior
    - Launch Options modal: returned focus to task description
    - Repository/Branch/Model selectors: returned focus to their respective selector buttons
  - **After**: All modals consistently restore focus to task description textarea
  - **Benefits**: Streamlined workflow with predictable focus behavior; users can make selections and immediately continue editing without additional navigation

- **Key Source Files**:
  - `crates/ah-tui/src/view_model/agents_selector_model.rs` - Modal dismiss and selection handling with unified focus restoration
  - `crates/ah-tui/tests/modal_focus_restoration_tests.rs` - Comprehensive test suite for all modal types
  - `crates/ah-tui/tests/model_viewmodel_tests.rs` - Integration tests for modal focus behavior

- **Integration Points**:
  - Consistent with Launch Options modal behavior documented in T2.5
  - Aligns with TUI-PRD.md "Modal Focus Restoration" specification
  - Provides predictable keyboard navigation workflow across all modal interactions

**T2.6. Settings Dialog Implementation** 🟡 **IN PROGRESS** (January 2026)

- **Deliverables**:
  - ✅ Full Settings Dialog UI with tabbed interface (General, Keyboard Shortcuts, Agent Settings, Active Agents)
  - ✅ Settings button in header with keyboard/mouse access
  - ✅ Configuration scope selection (User, Project, Repo-User, System)
  - ✅ Tab navigation and field navigation with visual selection
  - ✅ Modal activation from dashboard and focus restoration
  - ✅ Field value cycling implementation - cycle_current_field() handles 7+ field types (FontStyle, booleans, DialogStyle, agent toggles)
  - ✅ TOML persistence code - save_to_scope() and build_toml_content() fully implemented
  - ✅ **Save integration** - Enter in the Settings modal applies dialog state back into `Settings`, persists it via save_to_scope(), closes the modal, restores focus to the draft task description, and logs errors without exiting on failure. Ctrl+S applies changes without closing, keeping dialog/runtime flags in sync.
  - ✅ **apply_changes() for implemented fields** - Now maps general tab options (activity lines, font style, dialog style), agent execution defaults (sandbox profile, working copy mode, fs snapshots provider, TUI style, output format/flavor, allow-network, record-sessions), active agents (including hierarchical agent→models selection), and keyboard shortcut overrides for operations exposed in the Keyboard Shortcuts tab into `Settings`.
  - ✅ **Keyboard shortcut editing** - start_shortcut_capture() targets the currently selected operation, capture_key_event() enforces unique bindings across operations, supports add/replace semantics, and writes overrides into both the `[keyboard]` TOML section and the in-memory keymap used at runtime.
  - ⏳ **Testing** - New tests verify that dialog state hydrates from `Settings`, `apply_changes()` updates general options, agent settings, active agents, and keyboard shortcuts, and `save_to_scope()` emits `[general]`, `[agent]`, `[default-agents]`, and `[keyboard]` sections with expected keys; additional coverage is still needed for corrupted configs, full round-trip reload tests, and some mouse-interaction edge cases.

- **Test Coverage** (expanded but still incomplete for full PRD surface):
  - **Unit Tests** ✅ **COMPLETED for core dialog state, general options, and MCP config path**:
    - ✅ Dialog initialization with default state
    - ✅ Tab navigation (forward/backward with wraparound)
    - ✅ Field navigation within tabs
    - ✅ Scope writability checks (User/Project writable, System read-only)
    - ✅ Scope display names
    - ✅ Config path resolution for User/Project/Repo-User scopes
    - ✅ Tab enum helper methods
    - ✅ Loading settings from `Settings` into the General tab (activity lines, font style, dialog style)
    - ✅ Applying dialog changes back into `Settings` for general options
    - ✅ Project root detection and propagation into SettingsDialogState
    - ✅ save_to_scope() writing TOML under a temporary project root and persisting `[general]` options (theme, high-contrast, activity-lines, card-height, word-wrap)
    - ✅ MCP config path field persistence to TOML (test_mcp_config_path_persistence)
    - ✅ MCP config path omitted when None (test_mcp_config_path_omitted_when_none)
    - ✅ MCP config path whitespace handling (test_mcp_config_path_whitespace_handling)
    - ✅ Loading MCP config path from TOML (test_load_mcp_config_path_from_toml)
    - ✅ Agent settings field count updated to 10 (test_agent_settings_field_count)
  - **Integration Tests** ✅ **COMPLETED for modal lifecycle and dashboard wiring**:
    - ✅ Keyboard tab navigation (Ctrl+Tab and plain Tab/BackTab)
    - ✅ Keyboard field navigation (arrows, vim keys)
    - ✅ Escape key delegation
    - ✅ Mouse click to open settings
    - ✅ Mouse tab selection
    - ✅ Mouse field selection
    - ✅ Mouse cancel button
    - ✅ Opening settings from launch options modal
    - ✅ End-to-end keyboard flow where Tab/BackTab navigate between tabs and Enter in the Settings modal both saves changes (via apply_changes + save_to_scope) and closes the dialog while updating the ViewModel `Settings`
  - **Implementation Status vs Tests** - Updated:
    - ✅ **COVERED BY TESTS**: load_from_settings() hydration for general tab and agent settings; apply_changes() updating general fields, agent settings, active agents (including global and per-agent-group toggles), and keyboard shortcuts in `Settings`; save_to_scope() + build_toml_content() persisting `[general]`, `[agent]`, `[default-agents]`, and `[keyboard]` options for the Project scope using a temporary project root
    - ⚠️ **PARTIALLY COVERED**: cycle_current_field() behavior is exercised indirectly via navigation and toggle tests but still lacks dedicated persistence-focused assertions for every field type
    - ✅ **FULLY COVERED**: MCP config path field with 5 dedicated tests covering persistence, omission when None, whitespace handling, and loading from TOML
    - ⚠️ **PARTIAL**: apply_changes() now handles general + agent settings, active agents (with hierarchical all-agents, per-agent-group, and per-model selection), and the subset of keyboard shortcut mappings surfaced in the dialog, but still omits some PRD-described options (e.g., logging-specific fields)
    - ✅ **INTEGRATED**: Dashboard Settings modal Enter key path now calls apply_changes(), propagates changes into `Settings`, attempts to save via save_to_scope(), and restores focus to the draft description; Ctrl+S applies without closing
    - ✅ **IMPLEMENTED & TESTED**: start_shortcut_capture()/capture_key_event()/delete_selected_shortcut() now implement real keyboard shortcut editing with conflict detection and TOML persistence; unit tests cover capture workflows, conflict moves, and persistence into `[keyboard]`.
  - **Missing / Remaining Tests** ❌ **STILL REQUIRED** (significant surface area outstanding):
    - ⚠️ Save integration hardening (partially addressed):
      - ✅ Additional coverage for non-Project scopes (Repo-User) and System-scope permission errors
      - ✅ Tests that exercise atomic write + backup behavior (`.tmp` write, `.toml.backup` rotation)
      - ⚠️ Negative-path tests for malformed/partial writes and corrupted on-disk TOML still missing
    - ⚠️ apply_changes() expansion tests:
      - ✅ Confirmed general/agent/keyboard settings currently exposed in the dialog are plumbed through and update `Settings`
      - ❌ Still need coverage once logging and additional sandbox/agent settings are wired into `Settings`
    - ⚠️ Field value persistence verification:
      - ⚠️ cycle_current_field() changes are covered for several fields, but full reopen/save cycle verification across all tabs and session restarts is still missing
      - ⚠️ Agent enable/disable state is persisted via `[default-agents]`, but round-trip tests that reload `Settings::from_config()` are still TODO
    - ✅ Keyboard shortcut editing:
      - Implemented actual key capture, conflict detection, and persistence into `[keyboard]` TOML
      - Added tests for capture workflow, conflict resolution, apply_changes() keymap updates, and persistence
    - ✅ Configuration scope changes:
      - cycle_scope() behavior covered by unit tests across all scopes
      - System scope read-only enforced and tested end-to-end via save_to_scope()
    - ⚠️ Unsaved changes tracking:
      - ✅ has_unsaved_changes flag covered for keyboard and several field-edit flows
      - ⚠️ Mixed keyboard/mouse interaction and explicit Save/Discard flows still need targeted tests
    - ⚠️ Edge cases:
      - ✅ Invalid paths and permission errors covered via directory-creation failure and System-scope tests
      - ❌ Corrupted TOML and missing-directories-on-load behavior still untested

- **Verification** (Partial - UI/Navigation Working, Save Integration Mostly Complete):
  - ✅ Settings button accessible from header and dashboard navigation
  - ✅ Tab navigation works with keyboard (Ctrl+Tab) and mouse clicks
  - ✅ Field navigation within tabs using arrow keys and vim keys
  - ✅ Modal dismiss returns focus to task description consistently
  - ✅ All modal activation paths tested (header button, launch options transition)
  - ✅ Configuration scope selection UI renders correctly
  - ✅ cycle_current_field() implementation exercised via navigation/toggle tests for multiple field types (FontStyle, booleans, DialogStyle, agent toggles)
  - ✅ save_to_scope() implementation verified by tests that inspect generated TOML content for the `[general]` and `[agent]` sections
  - ✅ build_toml_content() confirmed to emit complete `[general]` and `[agent]` blocks with expected keys including MCP config path
  - ✅ Enter in the Settings modal now triggers apply_changes(), calls save_to_scope() (best-effort, with error logging), closes the dialog on success, and restores focus to the draft task description
  - ✅ Dashboard integration path from ViewModel.handle_key_event() covers Ctrl+S (apply without close) and Enter (apply + save + close) while keeping runtime flags (word-wrap, high-contrast) synchronized with dialog state
  - ✅ **MCP config path integration** - Full stack integration from Settings UI → ViewModel → TaskManager.set_mcp_config_path() → AgentExecutor → agent command execution with --mcp-config flag
  - ⚠️ **apply_changes() still incomplete vs full PRD** - All fields currently modeled on the `Settings` struct (general, agent settings, active agents with hierarchical selection, and surfaced keyboard shortcuts) are wired through; logging and any additional PRD-only settings will require extending `Settings` and are still TODO

- **Implementation Details**:
  - **Architecture**: MVVM pattern with `SettingsDialogState` managing all dialog state
  - **UI Components**: Full tabbed interface with 4 tabs, configuration scope selector, Save/Discard buttons
  - **Rendering**: Complete view layer in `dialogs.rs` with tab bar, field rendering, scope indicator, "(unsaved)" indicator
  - **State Management**:
    - `ConfigurationScope` enum (User/Project/RepoUser/System) with path resolution
    - `SettingsTab` enum (General/KeyboardShortcuts/AgentSettings/ActiveAgents)
    - Tab-specific state structures for each settings category
    - 25+ public methods for navigation, editing, persistence
  - **Navigation**: Full keyboard navigation (Ctrl+Tab, arrows, vim keys) and mouse support - ALL WORKING
  - **Field Value Changes**: cycle_current_field() handles:
    - FontStyle cycling (Unicode/NerdFont/Ascii)
    - Boolean toggles (high_contrast, word_wrap, allow_network, record_sessions)
    - DialogStyle cycling (Modal/Inline/Default)
    - Agent enable/disable in Active Agents tab, including:
      - Global "All agents and models" row that toggles every available agent/model on or off
      - Per-agent group headers that toggle all models for a given agent software + version
      - Individual model rows that toggle a single agent/model combination
    - Left/Right (and h/l) key handling to collapse/expand per-agent groups while keeping enable/disable behavior unchanged
  - **Persistence Layer** (IMPLEMENTED and PARTIALLY INTEGRATED):
    - save_to_scope(): Atomic writes, backups (.toml.backup), directory creation, error handling; now invoked from the dashboard ViewModel on Enter in the Settings modal
    - build_toml_content(): Generates `[general]`, `[agent]`, `[default-agents]`, `[keyboard]` sections; tests currently assert the `[general]` block contents
    - atomic_write(): Write-to-temp + rename pattern used by save_to_scope()
  - **Remaining Gaps**:
    - apply_changes(): Expanded to cover general tab and default agents but still has TODOs for additional settings categories (agent env, logging, keyboard shortcuts)
    - start_shortcut_capture(): Placeholder operation with no real key capture or conflict detection; keyboard shortcut editing remains future work

- **Key Source Files**:
  - `crates/ah-tui/src/view_model/settings_dialog.rs` - Core state machine and business logic with MCP config path editing and Active Agents group collapsing
  - `crates/ah-tui/src/view/dialogs.rs` - Settings dialog rendering with MCP Tools section and Active Agents group rendering
  - `crates/ah-tui/src/view/dashboard_view.rs` - Header integration
  - `crates/ah-tui/src/view_model/dashboard_model.rs` - Modal lifecycle
  - `crates/ah-tui/src/view_model/agents_selector_model.rs` - Agent selection modal logic including grouped, collapsible tree view and TaskManager MCP config path integration
  - `crates/ah-tui/src/settings.rs` - Settings struct with mcp_config_path field
  - `crates/ah-core/src/task_manager.rs` - TaskManager trait with set_mcp_config_path() method
  - `crates/ah-core/src/agent_executor.rs` - AgentExecutor with MCP config path support
  - `crates/ah-tui/tests/settings_dialog_tests.rs` - Unit tests including MCP config path tests
  - `crates/ah-tui/tests/settings_dialog_integration_tests.rs` - Integration tests
- **Integration Points**:
  - Settings button in header accessible via keyboard navigation from dashboard
  - Modal activation/dismissal integrated with existing modal infrastructure
  - Focus restoration follows T2.5 patterns (returns to task description)
  - Configuration management ready for Settings struct integration
  - TOML persistence layer ready for file I/O (needs testing)

- **Remaining Work** (Priority Order - Based on Code Examination):
  - **Priority 1 - CRITICAL BLOCKERS (Must-Have Before Merge)**:
    <<<<<<< HEAD 1. ✅ **Wire Save Integration** - COMPLETED - Enter key in settings_dialog now triggers apply_changes() and save_to_scope() - Ctrl+S applies changes without closing dialog - Dashboard integration path handles both save modes 2. ⚠️ **Expand apply_changes()** - MOSTLY COMPLETE (85% done): - ✅ Process general settings (theme, font_style, high_contrast, activity_lines, etc.) - ✅ Process agent settings (MCP config path) - ✅ Process active agents - ⏳ Process some sandbox settings (sandbox_profile, working_copy_mode - pending) - ❌ Process keyboard shortcuts (TODO) - Estimated remaining: 2-3 hours coding + 3-5 tests 3. ⚠️ **Add Persistence Verification Tests** - PARTIALLY COMPLETE (60% done): - ✅ Test save_to_scope() writes TOML files to disk (5 MCP-specific tests added) - ⏳ Test atomic writes and backups work correctly (needs expansion) - ✅ Test apply_changes() updates Settings struct for general + MCP config path - ⏳ Test end-to-end: change value → save → reload → verify persisted (partial coverage) - Estimated remaining: 3-4 hours + 15-20 tests
    ======= 1. **Wire Save Integration** - Connect Enter key / save button to save_to_scope(): - Modify dashboard_model.rs close_modal() to call save methods when dialog has unsaved changes - Ensure Enter key in settings_dialog triggers save when not editing a field - Add key binding for explicit save action (currently only shows UI text) - Estimated: 2-4 hours coding + 5-8 integration tests 2. **Expand apply_changes() to PRD-only settings** - Handle remaining PRD-described settings that are not yet modeled on `Settings` (primarily logging and any additional sandbox/agent options once added): - Extend `Settings` to represent remaining PRD fields - Wire those fields into load_from_settings()/apply_changes()/build_toml_content() - Add tests once fields exist - Estimated: 3-5 hours coding + 5-8 tests 1. **Add Persistence Verification Tests** - Verify save actually works: - Test save_to_scope() writes TOML files to disk (10-15 tests) - Test atomic writes and backups work correctly (5-8 tests) - Test apply_changes() updates Settings struct (5-8 tests after expansion) - Test end-to-end: change value → save → reload → verify persisted (8-10 tests) - Estimated: 6-8 hours + 30-40 tests
    > > > > > > > 9c98467e (docs(tui): Sync settings dialog status with implementation)
  - **Priority 2 - HIGH PRIORITY (Should-Have)**: 4. **Implement Keyboard Shortcut Capture** - Replace placeholder:
    - Implement actual key event capture in start_shortcut_capture()
    - Add conflict detection
    - Test capture/save/cancel workflow (5-8 tests)
    - Estimated: 4-6 hours + 5-8 tests
    1. **Test Field Value Changes** - Verify cycle_current_field() actually persists for all tabs:
       - Test boolean toggles persist (3-5 tests)
       - Test enum cycling persists (3-5 tests)
    - Test agent enable/disable persists and reloads via `[default-agents]` (round-trip with `Settings::from_config()`) (2-4 tests)
    - Estimated: 2-3 hours + 8-10 tests
  - **Priority 3 - MEDIUM PRIORITY (Should-Have)**: 6. Test cycle_scope() - Verify scope switching (3-5 tests, 1-2 hours) 7. Test unsaved changes tracking - Flag management (3-5 tests, 1-2 hours) 8. Test error handling - Permission errors, invalid paths (5-10 tests, 2-3 hours) 9. Test TOML generation - Snapshot tests for output format (3-5 tests, 1-2 hours)
  - **Priority 4 - NICE-TO-HAVE**: 10. Property-based tests for navigation edge cases 11. Rendering/view integration tests 12. Performance tests with large agent lists

**Testing Framework Implementation** ✅ **COMPLETED** (September 26, 2025)

- **Deliverables**:
  - ✅ Complete MVVM testing architecture as specified in [TUI-Testing-Architecture.md](../../../specs/TUI-Testing-Architecture.md)
  - ✅ Scenario-driven mock REST client with configurable responses
  - ✅ Interactive scenario player (`tui-test play`) with step navigation and state inspection
  - ✅ Automated scenario runner (`tui-test run`) with deterministic execution
  - ✅ ViewModel assertion system for testing presentation state
  - ✅ Golden file infrastructure with file-based comparison, diff reporting, and multi-line TUI visualization
  - ✅ Fake time integration for deterministic scenario execution
  - ✅ Sample scenarios with golden files demonstrating navigation and interaction testing

- **Test Coverage** (Comprehensive Testing Infrastructure):
  - [x] Scenario execution tests: Basic navigation scenario runs successfully
  - [x] Interactive player tests: Step navigation, state inspection, and replay work
  - [x] Mock client tests: Configurable REST responses for different scenarios
  - [x] ViewModel assertion tests: State inspection and validation work correctly
  - [x] Time control tests: Fake time enables deterministic execution
  - [x] MVVM integration tests: All layers work together correctly
  - [x] Golden file tests: Framework saves, loads, and compares golden files correctly

- **Verification** (Automated Testing + Manual):
  - ✅ Scenario files execute without errors and produce expected state changes
  - ✅ Interactive player allows full navigation and inspection of TUI state
  - ✅ Mock client provides realistic test data for development
  - ✅ Testing framework integrates with existing TUI codebase
  - ✅ Golden files validate UI rendering with human-readable multi-line format and provide regression protection
  - ✅ Snapshot comparison with detailed diff output for debugging

- **Implementation Details**:
  - **State Machine Testing**: Deterministic execution with controlled message injection
  - **Scenario Format**: JSON-based scenarios compatible with future WebUI testing (same format as mock-api-server)
  - **Interactive Debugging**: Rich interface for stepping through and inspecting scenarios
  - **Mock-First Development**: Enables testing without external dependencies
  - **Golden Files**: File-based golden file comparison with stable normalization, diff reporting, and multi-line TUI visualization showing actual terminal rendering
  - **Golden File Storage**: Organized under `crates/ah-tui/tests/__goldens__/<scenario>/<step>.golden`

- **Key Source Files**:
  - `crates/ah-test-scenarios/src/lib.rs` - Scenario model and JSON parsing
  - `crates/ah-rest-client-mock/src/lib.rs` - Mock REST client implementation
  - `crates/ah-client-api/src/lib.rs` - Client API trait for testing
  - `crates/ah-tui-test/src/main.rs` - Interactive and automated test runners
  - `crates/ah-tui/src/test_runtime.rs` - Test runtime with full golden file integration
  - `crates/ah-tui/src/golden.rs` - Golden file management with diff support
  - `[TUI-Testing-Architecture.md](../../../specs/TUI-Testing-Architecture.md)` - Complete testing framework specification

- **Integration Points**:
  - Testing framework works with existing TUI MVVM architecture
  - Mock client uses same API as production REST client
  - Scenarios can be extended for future TUI features (SSE, multiplexer integration)
  - Golden files provide UI regression protection across terminal environments

**Multiplexer Implementation** (4 weeks total)

**T3.1 Multiplexer Abstraction Layer** ✅ **COMPLETED** (September 28, 2025)

- **Deliverables**:
  - `ah-mux-core` crate with low-level multiplexer trait and shared types
  - `ah-mux` crate with pure multiplexer implementations (tmux, kitty, etc.)
  - `ah-tui-multiplexer` crate with AH-specific abstractions and layouts
  - Core trait definitions following [TUI-Multiplexers-Overview.md](../../../specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md) specifications

- **Test Coverage**:
  - Unit tests for core traits and types
  - Trait implementation validation
  - Error handling tests

- **Verification**:
  - All crates compile successfully
  - API contracts match specifications

- **Implementation Details**:
  - **ah-mux-core**: Complete trait definitions with WindowId/PaneId types, SplitDirection enum, WindowOptions/CommandOptions structs, and comprehensive error handling
  - **ah-mux**: Pure multiplexer implementations with tmux backend (placeholder implementations for now)
  - **ah-tui-multiplexer**: AH-specific adapter with LayoutHandle, PaneRole enum, LayoutConfig struct, and standard layout creation functions
  - **Architecture**: Clean three-layer separation: core traits → multiplexer implementations → AH-specific workflows following [TUI-Multiplexers-Overview.md](../../../specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md)

- **Key Source Files**:
  - `crates/ah-mux-core/src/lib.rs` - Core trait definitions and types
  - `crates/ah-mux/src/lib.rs` - Pure multiplexer implementations
  - `crates/ah-mux/src/tmux.rs` - tmux multiplexer implementation
  - `crates/ah-tui-multiplexer/src/lib.rs` - AH-specific adapter and layouts
  - `[TUI-Multiplexers-Overview.md](../../../specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md)` - Specification reference

- **Integration Points**:
  - Ready for concrete multiplexer implementations (tmux, kitty, etc.)
  - Provides foundation for TUI multiplexer integration
  - Enables testing with mock multiplexer implementations

**T3.2 tmux Support** ✅ **COMPLETED** (September 28, 2025)

- **Deliverables**:
  - Full tmux multiplexer implementation following [tmux.md](../../../specs/Terminal-Multiplexers/tmux.md)
  - All capabilities from [Multiplexers-Description-Template.md](../../../specs/Terminal-Multiplexers/Multiplexer-Description-Template.md) implemented:
    - Window/tab creation and management
    - Horizontal/vertical pane splitting
    - Command launching in specific panes
    - Text sending/scripted answers via send-keys
    - Window/pane focusing and discovery
    - Session management and persistence
  - AH-specific layout creation (editor + agent panes)
  - Task window discovery and focusing

- **Testing Strategy**:
  - Pre-scripted child processes test a rich set of potential scenarios:
    - Commands that fail
    - Commands that exit quickly
    - Commands that hang without output
    - Commands that produce periodic output
    - Commands that manipulate the state of the multiplexer (e.g. switch pane).
    - Other scenarios you'll come up with
  - Verify the expected Tmux state through tmux commands that provide introspection into the tmux state
  - Verify the expected screen content / visual state with the `insta` crate by launching tmux under `expectrl`/`vt100`.
  - Verify that the expected number of child processes are launched
  - Session management edge cases with controlled scenarios
  - Child process verification and cleanup

- **Test Coverage** (18 comprehensive multiplexer tests + 7 strategic snapshot tests):
  - **Session Management**: Session creation, idempotency, isolation between multiple sessions
  - **Window Operations**: Creation with titles/CWD, focusing, listing with filtering
  - **Pane Operations**: Horizontal/vertical splitting, command execution, text sending, focusing
  - **Complex Layouts**: Multi-pane layouts with proper pane indexing and command execution
  - **Error Handling**: Invalid sessions, panes, and edge cases
  - **State Verification**: Direct tmux command verification of window/pane states
  - **Integration Testing**: End-to-end workflows with proper cleanup
  - **Strategic Golden Snapshot Testing**: Real tmux screen snapshots integrated into existing tests using expectrl + vt100:
    - **Continuous Session Approach**: Single attached tmux session per test with vt100 parser continuously capturing output
    - **Thread-Local Sessions**: Each test thread gets its own tmux session to avoid interference
    - **API Drives Existing Sessions**: Tests start tmux attached, API drives existing session without creating detached sessions
    - **Strategic Points**: Snapshots taken at key state transitions (before/after splits, after commands, layout stages)
    - **Real Terminal Capture**: Captures actual ANSI escape sequences, pane separators (`│`, `├`), status bars, and visual layouts
    - **Optional Execution**: Only runs when `SNAPSHOT_TESTS` environment variable is set
    - **Integration**: Snapshots are part of existing comprehensive tests, not separate test functions
    - **Clean API**: `snapshot_from_parser()` provides pure function for formatting parser output

- **Verification** (Automated Testing):
  - ✅ **Core tmux operations**: All tmux CLI commands (`new-window`, `split-window`, `select-window`, `select-pane`, `send-keys`, `list-windows`, `list-panes`, `kill-session`) work correctly as specified in [tmux.md](../../../specs/Terminal-Multiplexers/tmux.md)
  - ✅ **Pane management**: Horizontal/vertical pane splitting creates proper split-pane layouts with correct pane indexing and parent-child relationships
  - ✅ **Command execution**: `run_command()` reliably executes commands in specific panes with proper environment and working directory setup
  - ✅ **Text injection**: `send_text()` reliably injects text input into running processes using tmux `send-keys` with proper escaping
  - ✅ **Window operations**: Window creation with custom titles/CWD, focusing operations, and listing/filtering work correctly
  - ✅ **Session lifecycle**: Session creation, idempotency, isolation between multiple sessions, and proper cleanup are handled correctly
  - ✅ **State verification**: Direct tmux command introspection (`tmux display-message`, `tmux list-panes`) confirms expected tmux internal state
  - ✅ **Error handling**: Invalid sessions, panes, and command failures provide clear error messages and proper error propagation
  - ✅ **Visual regression testing**: 7 strategic golden snapshots capture actual tmux screen output (pane separators, status bars, command output) using expectrl + vt100 terminal emulation
  - ✅ **Thread safety**: Session isolation prevents interference between concurrent test executions using timestamp-based session names

- **Implementation Details**:
  - **Complete Multiplexer Trait Implementation**: All methods from ah-mux-core trait fully implemented using tmux CLI commands
  - **Session Management**: Automatic session creation and management with proper cleanup
  - **Window Operations**: `new-window -P` for creation, `select-window` for focusing, `list-windows` for discovery
  - **Pane Operations**: `split-window -h/-v` for splitting, `send-keys` for command execution and text input, `select-pane` for focusing, `list-panes` for discovery
  - **AH Integration**: Works seamlessly with ah-tui-multiplexer for creating editor + agent pane layouts
  - **Error Handling**: Comprehensive error handling with clear error messages for tmux command failures
  - **Testing**: Full test suite covering all functionality with proper tmux session cleanup

- **Key Source Files**:
  - `crates/ah-mux/src/tmux.rs` - Complete tmux multiplexer implementation
  - `crates/ah-tui-multiplexer/src/lib.rs` - AH-specific layout creation and task management
  - `[tmux.md](../../../specs/Terminal-Multiplexers/tmux.md)` - tmux integration specification

- **Integration Points**:
  - Provides concrete tmux implementation for the multiplexer abstraction layer
  - Enables TUI to create and manage tmux sessions with proper pane layouts
  - Supports task creation workflows with editor and agent panes
  - Ready for integration with TUI task creation and launch functionality

**T3.3 kitty Support** ✅ **COMPLETED** (September 29, 2025)

- **Deliverables**:
  - ✅ Full kitty multiplexer implementation following [Kitty.md](../../../specs/Terminal-Multiplexers/Kitty.md)
  - ✅ All capabilities from [Multiplexers-Description-Template.md](../../../specs/Terminal-Multiplexers/Multiplexer-Description-Template.md) implemented:
    - Tab/window creation via `kitty @ launch --type=tab`
    - Pane splitting with `--location=hsplit|vsplit` parameter
    - Command launching in panes via command arguments
    - Text sending via `kitty @ send-text --no-newline`
    - Window focusing and tab management via `kitty @ focus-window`
    - Remote control socket management with `KITTY_LISTEN_ON` support
  - ✅ AH-specific layout creation with kitty's split model
  - ✅ Task window discovery using title matching with `kitty @ ls`

- **Test Coverage** (20 comprehensive unit tests with state verification):
  - ✅ Basic multiplexer creation and configuration
  - ✅ Socket path management and custom socket support (`KITTY_LISTEN_ON` detection)
  - ✅ Remote control availability detection and error handling
  - ✅ Window/pane ID parsing from kitty command output
  - ✅ Kitty command execution and error handling
  - ✅ Window creation with title, CWD, and focus options + state verification (`kitty @ ls`)
  - ✅ Pane splitting (horizontal/vertical) with size percentages + window existence verification
  - ✅ Command execution and text sending to windows + window listing verification
  - ✅ Window and pane focusing operations + focus state verification (`kitty @ get-focused-window-id`)
  - ✅ Window listing and title-based filtering + title verification (`kitty @ get-window-title`)
  - ✅ Error handling for invalid windows/panes + graceful failure testing
  - ✅ Complex multi-window layout creation + multi-window state verification
  - ✅ Graceful degradation when remote control unavailable + offline behavior testing

- **Verification** (Automated Unit Tests with State Inspection):
  - ✅ All kitty remote control operations work as specified in Kitty.md with state verification
  - ✅ Layout creation matches expected pane arrangements using kitty's split model (panes = windows)
  - ✅ Text sending and command execution are reliable with proper argument formatting
  - ✅ Socket management and cleanup work correctly with environment variable detection (`KITTY_LISTEN_ON`)
  - ✅ Error conditions are handled gracefully with clear error messages
  - ✅ Multiple windows/panes can be interacted with concurrently with verified state changes
  - ✅ Window ID parsing correctly handles kitty's numeric window identifiers
  - ✅ Window creation verified with `kitty @ ls` and title checking with `kitty @ get-window-title`
  - ✅ Focus operations verified with `kitty @ get-focused-window-id` after focus commands
  - ✅ Pane splitting verified by checking window existence and count after split operations
  - ✅ Graceful fallback when kitty remote control is not available (no panic on connection errors)
  - ✅ Title-based window filtering works correctly with `kitty @ ls --format` output parsing
  - ✅ Complex multi-window layouts can be created and managed programmatically with full state verification

- **Implementation Details**:
  - **KittyMultiplexer**: Complete implementation of the Multiplexer trait using kitty's remote control interface
  - **Socket Management**: Automatic detection of `KITTY_LISTEN_ON` environment variable with custom socket path support
  - **Command Execution**: Proper argument formatting and error handling for all kitty @ commands with owned strings to avoid lifetime issues
  - **Pane Model**: Kitty's unique pane-as-window model properly abstracted to match Multiplexer trait expectations (each "pane" is a separate window)
  - **Window Operations**: Tab creation with titles/CWD, focusing, listing, and filtering using kitty's native remote control commands
  - **Text Input**: Reliable text sending with proper newline handling and pane targeting via `send-text` commands
  - **Error Handling**: Comprehensive error handling with graceful degradation when kitty remote control is unavailable
  - **Testing Strategy**: Comprehensive test suite that gracefully handles cases where kitty is not running, testing both success and failure paths

- **Key Source Files**:
  - `crates/ah-mux/src/kitty.rs` - Complete kitty multiplexer implementation
  - `crates/ah-mux/src/lib.rs` - Kitty integration with feature flags and multiplexer selection
  - `specs/Terminal-Multiplexers/Kitty.md` - Kitty integration specification

- **Integration Points**:
  - Provides concrete kitty implementation for the multiplexer abstraction layer
  - Enables TUI to create and manage kitty tabs/windows with proper pane layouts
  - Supports task creation workflows with editor and agent panes in kitty
  - Ready for integration with TUI task creation and launch functionality
  - Works alongside tmux implementation for multiplexer choice

## New/Refined Milestones to Reach Full PRD

### T3.4 Task-Centric Dashboard Implementation

**Deliverables**

- Complete implementation of the task-centric dashboard UI with Agent Harbor branding and header in the ah-tui crate, based on the finalized styling from the PoC exploration phase.
- Task feed showing chronological list of draft, active, and completed tasks with proper card layouts
- Draft task creation card always visible at the top with repository/branch/agent/model selectors
- Keyboard navigation between all task cards with visual selection states
- Context-sensitive footer showing current shortcuts and focus state
- Integration with existing MVVM architecture and REST client for data loading

**Automated Unit Tests for Model/ViewModel**

- [ ] \*\*\*\*: Start with pure logic tests of state machine transitions and ViewModel derivations without any rendering ([TUI-Testing-Architecture.md](../../../specs/TUI-Testing-Architecture.md))

**Automated integration tests**

- `tui_dashboard_layout_golden`: Complete dashboard rendering with header, task feed, draft card, and footer
- `tui_keyboard_navigation_arrows`: Arrow key navigation between all cards with selection state updates
- `tui_draft_card_focus_enter`: Enter key transitions from task feed to draft card editing
- `tui_footer_context_shortcuts`: Footer updates dynamically based on current focus and application state
- `multiple_draft_cards_creation`: Multiple draft cards can be created and edited simultaneously with independent state management
- `file_autocomplete_popup`: @filename auto-complete shows fuzzy-matched file list with arrow navigation and Enter selection
- `model_picker_interactions`: Model multi-selector supports +/- controls for instance counts and fuzzy search across available models
- `repo_and_branch_pickers_interactions`: Repository and branch selectors show fuzzy search with Tab navigation and proper validation
- `tui_task_card_states_layout`: Completed/active/draft cards render with correct heights, padding, and visual separators
- `tui_active_task_activity_display`: Active cards show 3 fixed-height rows with proper event scrolling and formatting
- `tui_delivery_indicators_symbols`: Branch/PR/merged indicators display correct symbols based on font style config

**Verification Criteria**

- Dashboard renders correctly on 80x24 and 120x40 terminals with proper layout proportions
- All keyboard navigation works as specified in TUI-PRD.md with visual selection feedback
- Task cards display correct information and status indicators for each state type
- Footer shows context-appropriate shortcuts that change with focus state
- Graphic/ASCII Agent Harbor branding appears correctly with terminal image support detection
- **Testing Strategy 1**: Dashboard correctly displays data loaded from Mock API Server
- **Testing Strategy 2**: UI components render correctly with mock session data

### T3.5 Task Creation and Multiplexer Launch

**Deliverables**

- Dual-mode task creation workflow supporting both local and remote backends:
  - **Local Mode**: Dashboard translates input to `ah task create` command execution
  - **Remote Mode**: Dashboard makes REST API calls to create tasks on remote server
- Multiplexer window creation with split-pane layout (editor left, agent right) when launching tasks
- Integration with `ah-tui-multiplexer` for standard AH layouts using existing tmux/kitty backends
- Auto-attach behavior: TUI dashboard launches in multiplexer session, task windows created alongside
- Error handling for multiplexer unavailability and command/API execution failures
- Success feedback and session attachment after task launch

**Automated Tests**

- `tui_task_creation_local_workflow`: Complete local task creation flow from draft card → `ah task create` → multiplexer window creation
- `tui_task_creation_remote_workflow`: Complete remote task creation flow from draft card → REST API → multiplexer window creation
- `tui_multiplexer_split_layout`: Task launch creates proper split-pane layout with editor and agent panes
- `tui_agent_start_command_execution`: Dashboard translates task parameters to correct `ah agent start` command invocation
- `tui_multiplexer_auto_attach`: TUI dashboard launches and attaches to existing multiplexer session correctly
- `tui_task_launch_error_handling`: Graceful handling of multiplexer unavailable or command/API execution failures
- `tui_task_window_naming`: Task windows created with descriptive names and proper session identification
- `tui_backend_mode_detection`: TUI correctly detects and operates in local vs remote mode

**Verification Criteria**

- Task creation from dashboard works in both local mode (`ah task create`) and remote mode (REST API)
- Split-pane layout created correctly with editor pane (left) and agent pane (right)
- Multiplexer session management works for both tmux and kitty backends
- Error conditions handled gracefully with user feedback in TUI
- Task windows properly named and identifiable in multiplexer session
- TUI correctly adapts behavior based on backend mode (local SQLite vs remote REST)
- **Testing Strategy 1**: Remote mode task creation validated against Mock API Server endpoints
- **Testing Strategy 2**: Local mode task creation and multiplexer integration tested with Mock Agent execution

### T3.6 Real-Time Session Monitoring (SSE)

**Deliverables**

- Live session status updates via SSE streams integrated into task cards
- Active task cards show real-time streaming of agent activity (thoughts, tool usage, file edits)
- SSE connection management with automatic reconnection and backoff logic
- Event buffering during network interruptions to prevent data loss
- Activity display with 3 fixed-height rows showing most recent events with proper scrolling
- Status updates propagate across all task cards in the dashboard

**Automated Tests**

- `tui_sse_session_updates`: SSE events update task card status and activity display in real-time
- `tui_activity_stream_display`: Active task cards show 3-line activity with proper event formatting and scrolling
- `tui_sse_reconnection_backoff`: Network disconnections trigger proper reconnection with exponential backoff
- `tui_sse_event_buffering`: Events during connection blips are applied when connection restored
- `tui_sse_multiple_sessions`: Multiple active sessions update independently via SSE streams
- `tui_activity_event_types`: All event types (thought, tool_start, tool_last_line, tool_complete, file_edit) display correctly

**Verification Criteria**

- SSE streams provide real-time updates to task cards without manual refresh
- Activity display shows exactly 3 lines with proper event scrolling and formatting
- Network interruptions handled gracefully with reconnection and event replay
- Multiple concurrent sessions update independently via separate SSE streams
- Event types display with correct formatting and visual distinction
- **Testing Strategy 1**: SSE event streams and session updates validated against Mock API Server
- **Testing Strategy 2**: Agent activity display and event formatting tested with Mock Agent execution

### T3.7 Full Multiplexer Support (Multi-Mux Parity) ✅ **COMPLETED** (October 18, 2025)

**Deliverables**

- Complete `ah-mux` backends for all multiplexers listed in [TUI-Multiplexers-Overview.md](../../../specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md):
  - **zellij** - KDL layout-based implementation
  - **GNU screen** - CLI command-based implementation
  - **WezTerm** - `wezterm cli` command-based implementation
  - **Ghostty** (macOS) - Terminal emulator with multiplexer capabilities
  - **Tilix** (Linux) - GTK-based terminal emulator with tiling
  - **Windows Terminal** (Windows) - Microsoft's modern terminal with tabs/panes
  - **Vim/Neovim** - Terminal buffer-based multiplexer integration
  - **Emacs** - vterm/ansi-term based multiplexer integration
- AH adapter support in `ah-tui-multiplexer` for standard layouts (editor|agent|logs) across all backends
- Integration testing with TUI task creation workflow for all supported multiplexer types

**Automated Tests**

- **Zellij Backend Tests**:
  - `ah_mux__zellij__session_lifecycle_ok`: create/focus/list windows/panes; verify via CLI introspection
  - `ah_mux__zellij__layout_creation_ok`: KDL layout file generation and execution
  - `ah_tui_mux__ah_layout__zellij__goldens`: VT100/expectrl snapshots at layout stages
- **GNU Screen Backend Tests**:
  - `ah_mux__screen__pane_split_and_exec_ok`: split h/v, `run_command`, `send_text` parity checks
  - `ah_mux__screen__session_management_ok`: detached session creation and reattachment
  - `ah_tui_mux__ah_layout__screen__goldens`: snapshot strategic points (pre/post split; after commands)
- **WezTerm Backend Tests**:
  - `ah_mux__wezterm__cli_operations_ok`: `wezterm cli` command execution and parsing
  - `ah_mux__wezterm__window_pane_management_ok`: window/pane creation, focusing, and listing
  - `ah_tui_mux__ah_layout__wezterm__goldens`: golden snapshots for WezTerm layouts
- **Cross-Multiplexer Integration Tests**:
  - `tui_task_creation_multiplexer_compatibility`: Task creation works with all multiplexer backends (tmux, kitty, zellij, screen, wezterm, ghostty, tilix, windows-terminal, vim, emacs)
  - `multiplexer_auto_detection_priority`: Default multiplexer selection follows priority order (tmux > wezterm > kitty > zellij > screen > ...)
  - `multiplexer_fallback_handling`: Graceful fallback when preferred multiplexer unavailable

**Verification Criteria**

- All trait methods pass against live binaries when available; CI gracefully skips when unavailable ✅
- Golden snapshots stable across runs; error paths (missing binary/socket) return `NotAvailable` ✅
- TUI task creation workflow functions correctly with all multiplexer implementations ✅
- Multiplexer priority order properly implemented in default selection logic ✅
- Cross-platform compatibility maintained (Linux/macOS/Windows where applicable) ✅

**Implementation Details**:

- **Architecture**: Clean separation between low-level multiplexer traits (`ah-mux-core`) and high-level implementations (`ah-mux`)
- **Backend Coverage**: All 11 terminal multiplexers implemented (tmux, kitty, zellij, screen, wezterm, tilix, windows-terminal, ghostty, vim, neovim, emacs) with feature flags for optional compilation
- **Priority System**: Intelligent multiplexer selection (tmux > wezterm > kitty > zellij > screen) with graceful fallback
- **Testing Strategy**: Comprehensive integration tests using unified test framework that runs against all available multiplexers
- **Cross-Platform**: Nix flake integration provides all multiplexers in development environment (Linux multiplexers like Tilix only available on Linux hosts, automatically excluded on macOS/Windows)

**Key Source Files**:

- `crates/ah-mux-core/src/lib.rs` - Core multiplexer trait definitions
- `crates/ah-mux/src/lib.rs` - Multiplexer implementations and selection logic
- `crates/ah-mux/src/tmux.rs` - tmux backend implementation
- `crates/ah-mux/src/kitty.rs` - kitty backend implementation
- `crates/ah-mux/src/zellij.rs` - zellij backend implementation
- `crates/ah-mux/src/screen.rs` - GNU screen backend implementation
- `crates/ah-mux/src/wezterm.rs` - WezTerm backend implementation
- `crates/ah-mux/src/tilix.rs` - Tilix backend implementation (Linux only, feature gated by `#[cfg(target_os = "linux")]`)
- `crates/ah-mux/src/windows_terminal.rs` - Windows Terminal backend implementation (Windows)
- `crates/ah-mux/src/ghostty.rs` - Ghostty backend implementation (macOS)
- `crates/ah-mux/src/vim.rs` - Vim backend implementation (Linux/macOS/Windows)
- `crates/ah-mux/src/neovim.rs` - Neovim backend implementation (Linux/macOS/Windows)
- `crates/ah-mux/src/emacs.rs` - Emacs backend implementation (Linux/macOS/Windows)
- `crates/ah-mux/tests/integration_tests.rs` - Comprehensive integration tests

**Integration Points**:

- All 11 multiplexer backends ready for integration with T3.6 task creation workflow
- Comprehensive testing framework covers all implemented multiplexers
- Nix flake provides reproducible development environment with available multiplexers

**Test Coverage**: 70 tests passing including 2 comprehensive integration tests that verify real multiplexer functionality across all 11 backends

### T3.8 Error/Status Bar Hardening

**Deliverables**

- Status line shows **backend (local or host)** and **last operation result**.
- Inline validation under selectors (e.g., missing branch/agent) with non-blocking notifications.
- Multiplexer status indication and connection state display.

**Automated Tests**

- `tui_statusbar_backend_indicator_renders`: golden with `local` vs `remote-host`.
- `tui_inline_validation_messages_render`: drive model into invalid state; assert lines in buffer.
- `tui_non_intrusive_notifications_expire`: fake time to verify ephemeral messages disappear.
- `tui_multiplexer_status_display`: Status bar shows multiplexer type and connection state.

**Verification Criteria**

- Golden comparisons prove presence/format of backend, last-op, and multiplexer status text.
- Validation and ephemeral notifications covered with deterministic fake time.
- Multiplexer status updates correctly with connection state changes.

### T3.9 Persistence (Selections & Theme)

**Deliverables**

- Persist last **project/branch/agent** selection and **theme** in config (per repo/user).
- Draft task auto-save functionality with localStorage integration.
- Configuration persistence for multiplexer preferences and TUI settings.

**Automated Tests**

- `persistence_writes_on_selection_change`: config file updated on interaction.
- `persistence_restores_on_startup`: app loads persisted state (no network).
- `theme_persistence_switches_theme`: golden before/after theme toggle.
- `draft_autosave_restores_on_reload`: Draft tasks persist and restore across TUI sessions.
- `multiplexer_prefs_persistence`: Multiplexer settings saved and restored correctly.

**Verification Criteria**

- No I/O flakes: use temp dirs; golden snapshots reflect theme and selection changes.
- Draft auto-save works with debounced saves and proper invalidation logic.
- Multiplexer preferences persist across TUI sessions.

## Testing Strategies for TUI Development

The TUI implementation supports two complementary testing approaches for comprehensive validation:

### Strategy 1: Mock API Server Testing (WebUI Infrastructure)

**Infrastructure**: Use the existing WebUI mock server that implements the complete [REST-Service/API.md](../../../specs/REST-Service/API.md) specification.

**Key Files**:

- `webui/mock-server/README.md` - Setup and usage instructions
- `webui/mock-server/src/` - Mock server implementation
- `milestones/WebUI.status.md` - WebUI testing infrastructure details
- `specs/Scenario-Format.md` - Shared test scenario format for deterministic testing

**Setup**:

```bash
# Terminal 1: Start mock REST API server
just webui-mock-server

# Terminal 2: Run TUI with mock backend
cargo run --bin ah-tui -- --remote-server http://localhost:3001
```

**Use Cases**:

- Task creation and session management workflows
- REST API integration and error handling
- Session listing and status updates
- Multi-tenant scenarios and authentication flows

**Benefits**:

- Complete REST API coverage with realistic data
- Scenario-based testing for complex interactions
- Shared infrastructure with WebUI development
- Deterministic test scenarios with predefined outcomes

### Strategy 2: Mock Agent Testing (MVP Infrastructure)

**Infrastructure**: Use the mock-agent infrastructure for testing actual agent execution in multiplexer windows.

**Key Files**:

- `tests/tools/mock-agent/README.md` - Mock agent setup and capabilities
- `tests/tools/mock-agent/src/` - Agent simulation implementation
- `milestones/MVP.status.md` - MVP agent integration testing details
- `tests/scenarios/mock-agent/` - Predefined test scenarios
- `crates/tui-testing/README.md` - TUI testing framework and scenario runners
- `specs/Scenario-Format.md` - Shared test scenario format for deterministic testing

**Setup**:

```bash
# Use mock agent for task execution testing
# Mock agent simulates Claude Code/Codex behavior with realistic session files
# Integrated with ah agent start command for end-to-end validation
```

**Use Cases**:

- Agent execution in multiplexer panes
- Session recording and `ah agent record` integration
- Real-time activity streaming (thoughts, tool usage, file edits)
- Multiplexer window management and split-pane layouts
- Agent lifecycle management (start, pause, resume, stop)

**Benefits**:

- Realistic agent behavior simulation without external APIs
- Actual multiplexer window creation and management
- End-to-end task execution workflows
- Session file generation and time travel testing

### Combined Testing Approach

For comprehensive TUI validation, **both testing strategies will be used**:

1. **Mock API Server** for dashboard UI and session management - validates REST API integration, task creation workflows, and session monitoring
2. **Mock Agent** for actual task execution and multiplexer integration - validates multiplexer window creation, `ah agent start` command execution, and real-time agent activity streaming

**Test Case Definition**: Both strategies use the shared `tui-testing` crate and [Scenario-Format.md](../../../specs/Scenario-Format.md) for defining deterministic test scenarios with unified timeline events, user inputs, assertions, and screenshots. This ensures consistent testing across all TUI components and enables reuse of test scenarios between different testing approaches.

This dual approach ensures the TUI works correctly both as a user interface (Strategy 1) and as a task execution coordinator (Strategy 2). All TUI milestones will include automated tests using both strategies where applicable.

## New Milestones — Inline Auto-Completion (Ratatui + forked textarea)

### T4.2 Draft Autocomplete (/@)

**Deliverables**

- In-textarea autocomplete: `/` for workflows, `@` for files; telescope-style modal.

**Please read the following research findings document that might help for all T4.2 milestones below**: [TUI-Text-Area-AutoComplete.md](../../research/TUI/TUI-Text-Area-AutoComplete.md)

**Automated Tests**

- `editor_autocomplete_menu_opens_and_filters`: keystrokes → modal; arrow/enter behavior.
- `editor_autocomplete_inserts_tokens`: selection inserts canonical token into textarea.
- `editor_autocomplete_esc_closes_restores_focus`: focus model checks.

**Verification Criteria**

- Goldens for menu open/filtered state; ViewModel assertions confirm token insertion & focus.

### T4.2A Inline Auto-Completion — Fork & Plumbing

**Objective**: Provide exact caret-anchored, _inline_ autocomplete menus inside the editor (no modal), powered by a minimal fork of `tui-textarea`.

**Deliverables**

- Fork of `tui-textarea` exposing read-only viewport & gutter getters:
  - `viewport_origin(&self) -> (top_row: u16, left_col: u16)`
  - `gutter_width(&self) -> u16`
- Feature flag `inline-autocomplete` in our workspace to guard fork use.
- Coordinate mapper `(row,col) -> terminal (x,y)` inside editor `Rect`.
- Non-blocking rendering path: editor first, then inline menu within the editor area using Ratatui `Clear` + `List`.

**Automated Tests**

- `textarea_fork_getters_return_stable_values`: unit tests against controlled scroll/gutter settings.
- `coord_map_exact_anchor_ok_{80x24,120x40}`: property/golden tests ensure menu appears directly below caret and always stays clipped within editor area.
- `intellisense_keystroke_passthrough_ok`: only ↑/↓/PgUp/PgDn/Tab/Enter/Esc intercepted while open.

**Verification Criteria**

- Zero modal behavior; focus remains in editor; popup position tracks caret in both dimensions (including horizontal scroll).
- Goldens stable across CI for 80×24 & 120×40.

### T4.2B Inline Auto-Completion — Providers, Matching & UX

**Objective**: `/` and `@` providers with fast fuzzy matching and highlighted spans; low-latency experience on 10k+ items.

**Deliverables**

- Provider trait with `/` (workflows) and `@` (files/resources) implementations.
- Background matcher service (Tokio task) using `nucleo` (fallback: `fuzzy-matcher`) returning top N results + match indices.
- Debounce (60–100ms) + request IDs to discard stale results.
- Insert-on-Enter/Tab; Esc closes; Tab cycles; PgUp/PgDn scrolls windowed results.

**Automated Tests**

- `provider_route_slash_and_at_ok`: token detection around caret with Unicode & tabs.
- `matcher_topk_order_and_indices_ok`: deterministic corpus → ranked output with spans.
- `insert_completion_restores_focus_ok`: editor buffer mutation + caret position verified.
- `throughput_10k_items_latency_budget`: perf test (CI-sane) ensuring sub-frame draw time.

**Verification Criteria**

- End-to-end golden shows highlighted matches in list rows; latency targets met (render ≤ ~16ms avg on 120×40 in CI).

### T4.2C Inline Auto-Completion — Edge Cases & A11y

**Objective**: Bulletproof behavior under wrap, CJK/wide graphemes, tabs, horizontal scroll; predictable keyboard traversal.

**Deliverables**

- Grapheme-aware column mapping; tab expansion parity with editor.
- Clipping + reflow of popup when near bottom/right edges.
- High-contrast theme coverage for suggestion rows & highlights.

**Automated Tests**

- `grapheme_and_tabs_coord_map_ok`: property tests vs known strings.
- `popup_clipping_near_edges_ok`: golden with caret near bottom-right.
- `a11y_high_contrast_golden`: verify contrast + selection visibility.

**Verification Criteria**

- Popup never overflows editor area; highlight remains visible with high-contrast theme.

### T4.2D Upstream & Maintenance (Stretch / Post-merge)

**Objective**: Track upstream `tui-textarea` and open a PR for getters; keep fork minimal.

**Deliverables**

- Upstream PR draft referencing our getters + minimal docs.
- CI job to alert on upstream releases and rebase fork (non-blocking).

**Automated Tests**

- `fork_api_surface_regression`: ensures only intended public API deltas vs upstream.

**Verification Criteria**

- Rebase script passes locally; no breakage to our public APIs.

### T4.3 Accessibility & Theming

**Deliverables**

- High-contrast theme; ensure contrast ratios; predictable tab order for all interactives.

**Automated Tests**

- `high_contrast_theme_golden`: snapshot under high-contrast palette.
- `tab_order_is_predictable`: synthetic key stream over all interactives, assert traversal order.
- `keyboard_only_all_paths`: scenario covering all interactive elements without mouse.

**Verification Criteria**

- Goldens and state assertions cover theme + focus traversal on 80x24 and 120x40.

### T4.8 Arena Mode ✅ **IMPLEMENTED** (February 2026)

**Deliverables**

- ✅ Side-by-side agent comparison mode with two agents from different providers working on the same task
- ✅ Arena toggle button (`⚔ ARENA`) on draft cards with availability detection
- ✅ Automatic opponent selection with cross-provider preference ordering (Claude↔Codex priority)
- ✅ Opponent model selector UI element for manual override
- ✅ Arena card rendering: split left/right panes with per-side status, output, timing, and token counts
- ✅ Winner selection via "Keep Left"/"Keep Right" clickable hit zones
- ✅ Arena collapse: winner-to-single-card conversion with metrics preservation
- ✅ Force-collapse for immediate cleanup scenarios
- ✅ Non-interactive arena mode (default): agents run to completion on single prompt, both panes persist
- ✅ Interactive arena mode: repromptable agents, winner selection kills loser and collapses arena
- ✅ `arena-non-interactive` configuration key in `[agent]` section with Settings dialog integration
- ✅ Non-interactive arena forces `AgentUiStyle::Native` for visible terminal output
- ✅ Battle-complete detection: `⚔` prefix, primary border on terminal arena cards
- ✅ Token display with `↑in ↓out` format and K/M suffixes on arena side panes
- ✅ Per-side elapsed time tracking
- ✅ Arena event routing via `side_for_session_id()` with late-binding session assignment
- ✅ Combined arena card state derivation via `derive_arena_card_state()`

**Outstanding / Not Yet Implemented**

- ⏳ Arena workspace isolation settings UI (CoW/worktree toggle for arena-specific defaults) — metadata field exists, no settings UI
- ⏳ Direct CLI launch path (`ah task --arena`) for scripted/CI arena comparisons
- ⏳ "Merge" (third-agent) arena mode
- ⏳ Personal leaderboard integration (per-model arena win/loss tracking)

**Key Source Files**

- `crates/ah-tui/src/view_model/arena.rs` — Opponent selection logic (`pick_arena_opponent`, `refresh_arena_state`)
- `crates/ah-tui/src/view_model/task_execution.rs` — `ArenaTaskViewModel`, `ArenaSideViewModel`, `derive_arena_card_state()`, arena event processing, collapse semantics
- `crates/ah-tui/src/view_model/task_entry.rs` — `CardFocusElement::ArenaModeButton`, `ArenaOpponentModelSelector`, `arena_mode_enabled/available/opponent` fields
- `crates/ah-tui/src/view_model/dashboard_model.rs` — `launch_task()` arena path, keep actions
- `crates/ah-tui/src/view/dashboard_view.rs` — `render_arena_task_contents()`, `render_arena_side()`, hit zones
- `crates/ah-tui/src/view/draft_card.rs` — `⚔ ARENA` button rendering and layout
- `crates/ah-tui/src/settings.rs` — `arena_non_interactive()` configuration

**Automated Tests** (60+ tests across multiple files)

- `crates/ah-tui/tests/arena_opponent_defaults_tests.rs` — Opponent selection, cross-provider pairing (DS-024, DS-025, DS-026)
- `crates/ah-tui/tests/dashboard_hit_zones_tests.rs` — Arena keep-left/keep-right hit zones (DS-008)
- `crates/ah-tui/tests/stop_task_tests.rs` — Arena keep marks loser without stop/clear (DS-051)
- `crates/ah-tui/tests/prd_input_tests.rs` — Arena unzoomed pane visibility (DS-013)
- `crates/ah-tui/src/view_model/task_execution.rs` (inline tests) — 40+ arena state machine tests covering collapse, force-collapse, non-interactive terminal states, token accumulation, winner preservation (DS-175 through DS-184)
- `crates/ah-core/src/local_task_manager.rs` (inline tests) — Arena launch sequences, single-after-arena regression (DS-059, DS-061)

**Test Scenarios**: DS-008, DS-013, DS-022, DS-024–DS-026, DS-051, DS-059, DS-061, DS-117–DS-131, DS-175–DS-184

### Exit Criteria for Inline Auto-Completion (Ship-Ready)

1. Exact caret-anchored menu in editor (no modal), verified by goldens on 80×24 & 120×40.
2. `/` and `@` providers fully wired with `nucleo` matching and highlighted spans.
3. Insertion & navigation semantics validated (Enter/Tab/↑/↓/PgUp/PgDn/Esc).
4. Wide-grapheme/tabs/h-scroll correctness and edge clipping proven.
5. High-contrast theme snapshots present; a11y traversal predictable.
6. Fork gated behind `inline-autocomplete` feature; upstream PR prepared.

### T4.4 Devcontainer-Aware Launch

**Deliverables**

- Launch editor/agent/log panes inside devcontainer when configured; local mode.

**Automated Tests**

- `devcontainer_launch_env_wired`: child process receives expected env/CWD.
- `devcontainer_fallback_when_unavailable`: graceful degradation test.

**Verification Criteria**

- Pane commands run in container context; fallbacks produce non-intrusive notifications.

### T4.5 Remote Attachment via SSH

**Deliverables**

- For remote sessions, create/attach panes over SSH per REST-provided details.

**Automated Tests**

- `remote_attach_invokes_ssh_with_args`: command composition unit test.
- `remote_attach_end_to_end_mock`: spawn local ssh-echo shim; verify attach lifecycle & errors.

**Verification Criteria**

- Robust error surfacing; retries and timeouts deterministically tested.

### T4.6 Complete User-Journey E2E & Performance

**Deliverables**

- E2E flow: **Task creation → launch → monitor (SSE) → completion** across muxes.
- Performance baselines for large session lists and frequent updates.

**Automated Tests**

- `journey_local_tmux__ok`, `journey_remote_kitty__ok`: scripted scenarios with goldens.
- `perf_large_session_list__budget_kept`: bounded render time; no panic on 1000+ sessions.
- `perf_high_freq_sse__budget_kept`: sustained updates without missed frames.

**Verification Criteria**

- Budgets defined (e.g., ≤ 16ms average render frame on 120x40 in CI).

### T4.7 Packaging & Docs (Hard-gated)

**Deliverables**

- Reproducible release builds; install scripts; user guide with screenshots.

**Automated Tests**

- `release_build_smoke`: run `--help`, `--version`.
- `doc_examples_compile_and_match`: doctests for CLI/docs snippets.

**Verification Criteria**

- Artifacts produced in CI; docs up to date with current key bindings and flows.

**T3.5 Task Creation and Launch (Local Mode)** (2 weeks)

- **Deliverables**:
  - Task creation workflow from dashboard input in local mode
  - Local SQLite database integration for session management
  - New window creation with split-pane layout (agent right, editor/shell left)
  - Session launch and monitoring integration with local executors
  - Error handling for failed task creation
  - Success feedback and session attachment
  - Local filesystem workspace provisioning

- **Testing Strategy**:
  - Pre-scripted child process testing for deterministic multiplexer behaviors
  - pexpect-based terminal automation for screen content verification
  - Golden file testing for rendered terminal output
  - Local database integration tests
  - Workspace provisioning and cleanup tests
  - Error condition testing (multiplexer unavailable, permission issues)
  - Session lifecycle management tests

- **Verification**:
  - Task creation workflow works end-to-end in local mode
  - Split-pane layouts created correctly for all supported multiplexers
  - Session state properly persisted to local database
  - Workspace isolation maintained between tasks
  - Error conditions handled gracefully with appropriate user feedback
  - Session monitoring and logs work correctly
  - Cleanup happens properly when tasks complete or fail

**T3.6 Task Creation and Launch (Remote Mode)** (2 weeks)

- **Deliverables**:
  - Task creation workflow from dashboard input in remote mode
  - REST service integration for remote task execution
  - Real-time session monitoring via SSE streams
  - Remote session attachment and management
  - Cross-host multiplexer session support
  - Remote workspace provisioning coordination
  - Authentication token management for remote connections

- **Testing Strategy**:
  - Mock REST service integration tests
  - SSE streaming reliability tests
  - Authentication and token management tests
  - Cross-host session coordination tests
  - Remote multiplexer attachment verification
  - Network failure and reconnection scenarios
  - Remote workspace provisioning tests

- **Verification**:
  - Task creation works seamlessly in remote mode
  - SSE streams provide real-time session updates
  - Authentication flows work correctly
  - Remote multiplexer sessions created and attached properly
  - Cross-host coordination works for multi-OS scenarios
  - Network failures handled gracefully with reconnection
  - Remote workspace provisioning integrates correctly
  - UI properly reflects remote vs local execution modes

**Phase 2: Advanced Features** (3-4 weeks total)

**T4. Real-time Session Monitoring** (2 weeks)

- **Deliverables**:
  - Live session status updates via SSE
  - Session list integration with running tasks
  - Real-time log streaming in multiplexer panes
  - Status indicators and progress feedback
  - Connection error handling and reconnection

- **Test Coverage** (Real-time + Integration):
  - [ ] SSE event handling tests: Real-time updates from REST service
  - [ ] Session monitoring tests: Live status display and updates
  - [ ] Log streaming tests: Real-time log display in TUI
  - [ ] Connection resilience tests: Network disconnections handled gracefully

- **Verification** (Automated E2E):
  - Real-time update tests with mock server event streaming
  - Network failure simulation and recovery testing

**T5. Advanced Multiplexer Features** (2 weeks, parallel with T4)

- **Deliverables**:
  - Full multiplexer abstraction layer
  - Devcontainer-aware pane launching
  - Remote session attachment via SSH
  - Cross-multiplexer compatibility (tmux/zellij/screen)
  - Pane layout customization and persistence

- **Test Coverage** (Cross-platform + Integration):
  - [ ] Multiplexer abstraction tests: Unified interface works across all supported multiplexers
  - [ ] Devcontainer integration tests: Pane launching inside container context
  - [ ] Remote attachment tests: SSH-based remote session connections
  - [ ] Layout persistence tests: Custom layouts saved and restored

- **Verification** (Automated E2E):
  - Multi-multiplexer compatibility tests
  - Devcontainer workflow integration testing

**Phase 3: Polish and Production** (2-3 weeks total)

**T6. Comprehensive Testing and UX Polish** (2 weeks)

- **Deliverables**:
  - Full E2E test coverage for all user journeys
  - Accessibility improvements (high-contrast themes, keyboard navigation)
  - Performance optimization for large session lists
  - Error message improvements and user guidance
  - Configuration persistence and restoration

- **Test Coverage** (E2E + Performance):
  - [ ] Complete user journey tests: Task creation → launch → monitoring → completion
  - [ ] Performance regression tests: Large session lists and high-frequency updates
  - [ ] Accessibility tests: Keyboard navigation and screen reader compatibility
  - [ ] Cross-terminal tests: Different terminal emulators and sizes

- **Verification** (Automated E2E + Performance):
  - Comprehensive test suite covering all [TUI-PRD.md](../../../specs/TUI-PRD.md) workflows
  - Performance benchmarks for real-time updates and large datasets

**T7. Production Readiness** (1 week, parallel with T6)

- **Deliverables**:
  - Production build configuration
  - Binary packaging and distribution
  - Documentation and user guides
  - Final integration testing with WebUI workflows

- **Test Coverage** (Release + Integration):
  - [ ] Production build tests: Optimized release builds work correctly
  - [ ] Packaging tests: Binary distribution and installation procedures
  - [ ] Documentation tests: User guides enable successful TUI usage
  - [ ] Integration tests: TUI works alongside WebUI for same sessions

- **Verification** (Automated Release):
  - Release pipeline validation and distribution testing

### Test strategy & tooling

- **Distributed Test Coverage**: Each milestone includes specific tests verifying its deliverables, preventing regressions and ensuring quality incrementally
- **Terminal Automation Testing**: Custom terminal automation framework for E2E TUI testing, similar to Playwright but for terminal UIs
- **Mock Server Development**: Start with full [REST-Service/](../../../specs/REST-Service) mock implementation for isolated TUI development
- **Component Testing**: Unit tests for individual Ratatui widgets and REST client components
- **API Contract Testing**: Verify REST client behavior matches specifications and handles edge cases
- **Integration Testing**: End-to-end workflows testing TUI against real REST service
- **Performance Testing**: Terminal rendering performance and real-time update latency measurements

### Deliverables

- Production-ready TUI application built with Ratatui + Crossterm
- Comprehensive REST client crate for API communication
- Full multiplexer abstraction layer with tmux/zellij/screen support
- Distributed test coverage across all milestones with CI integration
- Terminal automation test suite covering all user journeys
- Performance testing and optimization validation
- Binary packaging and distribution for multiple platforms
- Documentation and integration with broader AH ecosystem

## PRD Compliance Exit Criteria (Ready to Ship)

All rows in the **PRD Compliance — Snapshot** table marked ✅ with corresponding automated tests:

1. Multi-mux parity (tmux, kitty, zellij, screen) with AH layout goldens.
2. SSE monitoring & resilience E2E.
3. Remote attach over SSH with error-handling tests.
4. Persistence (selections & theme) proven via config I/O tests.
5. Autocomplete menus (/@) with modal navigation tests.
6. Status bar & non-intrusive errors with deterministic timers.
7. Themes + high-contrast accessibility and keyboard-only coverage.
8. Packaging & docs doctested.

### Risks & mitigations

- **Terminal Compatibility**: Wide variety of terminal emulators with different capabilities; mitigated by progressive enhancement and fallback to basic functionality
- **Multiplexer Complexity**: Each multiplexer has different APIs and behaviors; mitigated by abstraction layer with comprehensive testing
- **Real-time Performance**: SSE updates and UI rendering could impact responsiveness; mitigated by efficient rendering and update batching
- **Cross-platform Terminal Handling**: Different platforms handle terminals differently; mitigated by Crossterm abstraction and extensive testing
- **REST Client Maturity**: New crate needs thorough testing; mitigated by comprehensive API contract tests and mock server development

### Implementation Notes

- **Architecture Alignment**: TUI follows same patterns as WebUI (REST client, mock-first development, comprehensive testing)
- **Code Reuse**: REST client crate can be shared with other components (CLI tools, future UIs)
- **Testing Strategy**: Terminal automation framework enables reliable E2E testing of TUI interactions
- **User Experience**: Focus on keyboard-driven workflows optimized for terminal users
- **Integration Points**: TUI works seamlessly with WebUI for monitoring same sessions from different interfaces


---

Archived milestone status record. See the [Org successor](../../../milestones/2026-12-09-TUI-Round4-Design.milestones.org) and the [migration inventory](README.md).
