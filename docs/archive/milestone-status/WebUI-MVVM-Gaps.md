### Overview

This document tracks the implementation of missing ViewModels and test coverage gaps identified in the WebUI PRD analysis. The goal is to ensure complete MVVM architecture compliance with proper separation between ViewModels (state/logic) and Views (presentation).

**Current Status**: 🟢 **COMPLETE** - All ViewModels and tests implemented
**Last Updated**: February 2, 2026
**Completion Date**: February 2, 2026

**Architecture Principle**: ViewModels expose semantic state as enums, not presentation values (colors, CSS classes, icons). Display mapping belongs in the View layer for i18n support and proper separation of concerns.

### Existing ViewModels (8 total, all with comprehensive tests)

| ViewModel                | File                             | Test File                                 | Status      |
| ------------------------ | -------------------------------- | ----------------------------------------- | ----------- |
| DraftCardVM              | `draft-card-vm.ts`               | `draft-card-vm.test.ts` (23KB)            | ✅ Complete |
| SessionCardVM            | `session-card-vm.ts`             | `session-card-vm.test.ts` (20KB)          | ✅ Complete |
| ContextWindowIndicatorVM | `context-window-indicator-vm.ts` | `context-window-indicator.test.ts` (22KB) | ✅ Complete |
| MessageComposerVM        | `message-composer-vm.ts`         | `message-composer.test.ts` (30KB)         | ✅ Complete |
| FileContextSelectorVM    | `file-context-selector-vm.ts`    | `file-context-selector.test.ts` (24KB)    | ✅ Complete |
| ToolConfigurationVM      | `tool-configuration-vm.ts`       | `tool-configuration.test.ts` (24KB)       | ✅ Complete |
| AgentActivityVM          | `agent-activity-vm.ts`           | `agent-activity-vm.test.ts` (22KB)        | ✅ Complete |
| ResponseStreamingVM      | `response-streaming-vm.ts`       | `response-streaming.test.ts` (19KB)       | ✅ Complete |

### Gap Categories

**Category A**: Missing ViewModels (components described in PRD without dedicated ViewModel)
**Category B**: Missing Test Coverage (existing ViewModels with untested PRD behaviors)
**Category C**: Missing Feature Implementations (PRD features not yet implemented)

---

## Milestones

### M-MVVM-1: Repository Selector ViewModel

**Priority**: High
**PRD Reference**: Lines 273-285 (Repository Management)
**Status**: 🟢 Complete (commit 49bf10ea)

**Rationale**: The PRD describes comprehensive repository selection with enterprise vs local mode, fuzzy search, and validation. Currently uses TOM Select directly without ViewModel abstraction.

**Deliverables**:

- Create `repository-selector-vm.ts` with:
  - `repositories: Repository[]` - filtered list based on mode
  - `filterQuery: string` - current search query
  - `filteredRepositories: Repository[]` - fuzzy-matched results
  - `selectedRepository: Repository | null` - current selection
  - `validationState: 'idle' | 'validating' | 'valid' | 'invalid'` - reachability status
  - `validationError: string | null` - error message if invalid
  - `mode: 'enterprise' | 'local'` - current operation mode
  - `recentRepositories: Repository[]` - for local mode history
- Create `repository-selector-vm.test.ts` with tests for:
  - Enterprise mode: curated list from workspace configuration
  - Local mode: auto-populated from previously used repositories
  - Fuzzy search filtering
  - Repository validation (reachability check)
  - Recent repository tracking
  - Edge cases (empty list, invalid URLs)

**Verification**:

```bash
just webui-test-unit -- --grep "Repository Selector"
```

- [ ] All ViewModel unit tests pass
- [ ] No regressions in existing tests (`just webui-test-unit`)
- [ ] TypeScript compiles without errors (`yarn type-check`)
- [ ] Lint passes (`yarn lint`)

---

### M-MVVM-2: Branch Selector ViewModel

**Priority**: High
**PRD Reference**: Lines 283-285 (Branch suggestions)
**Status**: 🟢 Complete (commit e87ccf90)

**Rationale**: Branch selection requires live autocomplete from git repository, validation, and caching. Currently lacks dedicated ViewModel.

**Deliverables**:

- Create `branch-selector-vm.ts` with:
  - `branches: string[]` - available branches for selected repo
  - `filterQuery: string` - current search query
  - `filteredBranches: string[]` - fuzzy-matched results
  - `selectedBranch: string | null` - current selection
  - `isLoading: boolean` - loading state
  - `validationState: 'idle' | 'validating' | 'valid' | 'invalid'`
  - `validationError: string | null`
  - `repositoryUrl: string | null` - linked repository
  - `cachedBranches: Map<string, string[]>` - per-repo branch cache
- Create `branch-selector-vm.test.ts` with tests for:
  - Branch list fetching and caching
  - Fuzzy search filtering
  - Branch existence validation
  - Cache invalidation on repository change
  - Loading and error states
  - Edge cases (no branches, network failure)

**Verification**:

```bash
just webui-test-unit -- --grep "Branch Selector"
```

- [ ] All ViewModel unit tests pass
- [ ] No regressions in existing tests
- [ ] TypeScript compiles without errors
- [ ] Lint passes

---

### M-MVVM-3: Model Selector ViewModel

**Priority**: Medium
**PRD Reference**: Lines 126-130, 200-204 (Model Management)
**Status**: 🟢 Complete (commit 815db2fa)

**Rationale**: Model selection with instance counters is currently embedded in ModelMultiSelect component. Needs dedicated ViewModel for testability and separation of concerns.

**Deliverables**:

- Create `model-selector-vm.ts` with:
  - `availableModels: Model[]` - all available models
  - `selectedModels: Map<string, number>` - model ID → instance count
  - `totalInstances: number` - sum of all instance counts
  - `modelAvailability: Map<string, 'available' | 'unavailable' | 'degraded'>`
  - Methods: `incrementModel()`, `decrementModel()`, `removeModel()`, `setInstanceCount()`
  - `canAddMore: boolean` - based on limits
  - `modelCapabilities: Map<string, ModelCapabilities>` - context window, pricing
- Create `model-selector-vm.test.ts` with tests for:
  - Model selection with instance counters
  - Increment/decrement instance counts
  - Remove model when count reaches zero
  - Model availability status tracking
  - Instance limits enforcement
  - Edge cases (max instances, no models available)

**Verification**:

```bash
just webui-test-unit -- --grep "Model Selector"
```

- [ ] All ViewModel unit tests pass
- [ ] No regressions in existing tests
- [ ] TypeScript compiles without errors
- [ ] Lint passes

---

### M-MVVM-4: Footer Shortcuts ViewModel

**Priority**: Medium
**PRD Reference**: Lines 314-329 (Keyboard Shortcuts Footer)
**Status**: 🟢 Complete (commit a024197e)

**Rationale**: Footer shortcuts are currently managed in `live-store.ts`. Should be extracted into a dedicated ViewModel for better testability and MVVM compliance.

**Deliverables**:

- Create `footer-shortcuts-vm.ts` with:
  - `shortcuts: Shortcut[]` - current context shortcuts
  - `context: 'task-feed' | 'draft-textarea' | 'session-card' | 'modal' | 'default'`
  - `selectedAgentCount: number` - for singular/plural "Agent(s)"
  - `platformModifier: 'Ctrl' | 'Cmd'` - based on OS detection
  - `newTaskShortcut: string` - formatted shortcut (Ctrl+N or Cmd+N)
  - Methods: `setContext()`, `getShortcutsForContext()`
- Create `footer-shortcuts-vm.test.ts` with tests for:
  - Context-sensitive shortcut changes
  - Draft textarea context shortcuts
  - Session card context shortcuts
  - Modal/dialog context shortcuts
  - Platform detection (Mac vs Windows/Linux)
  - Singular/plural "Agent(s)" based on count

**Verification**:

```bash
just webui-test-unit -- --grep "Footer Shortcuts"
```

- [ ] All ViewModel unit tests pass
- [ ] No regressions in existing tests (including `footer-shortcuts.test.ts`)
- [ ] TypeScript compiles without errors
- [ ] Lint passes

---

### M-MVVM-5: Context Window Indicator - Missing Test Coverage

**Priority**: Medium
**PRD Reference**: Lines 174-180 (Model Performance Metrics)
**Status**: 🟢 Complete (68 tests)

**Rationale**: The ContextWindowIndicatorVM exists but lacks tests for PRD-specified real-time metrics features.

**Deliverables**:

- Extend `context-window-indicator-vm.ts` with:
  - `responseTime: number` - average response time for current model
  - `tokensPerSecond: number` - running average TPS
  - `successRate: number` - successful vs failed responses (0-100)
  - `costAccumulated: number` - real-time cost tracking
  - `budgetWarning: 'none' | 'approaching' | 'exceeded'` - budget state
  - `modelComparison: ModelMetrics[]` - side-by-side comparison data
- Add tests to `context-window-indicator.test.ts` for:
  - Response time tracking and averaging
  - Tokens per second calculation
  - Success rate computation
  - Cost accumulation over time
  - Budget warning thresholds
  - Model comparison data structure

**Verification**:

```bash
just webui-test-unit -- --grep "Context Window Indicator"
```

- [ ] All new metric tests pass
- [ ] Existing tests still pass
- [ ] No regressions in full test suite
- [ ] TypeScript compiles without errors

---

### M-MVVM-6: Message Composer - Missing Test Coverage

**Priority**: Medium
**PRD Reference**: Lines 205-224 (Message Composer features)
**Status**: 🟢 Complete (commit 6a12fe5f, 76 tests)

**Rationale**: MessageComposerVM exists with autocomplete tests but lacks coverage for attachment handling and advanced features.

**Deliverables**:

- Extend `message-composer-vm.ts` tests for:
  - Drag-and-drop attachment handling state
  - Image paste support state
  - File preview state management
  - Attachment size/token limit validation
  - Multiple attachment management
  - Screenshot capture state (if applicable)
- Add tests to `message-composer.test.ts` for:
  - `addAttachment()` with file validation
  - `removeAttachment()` with index handling
  - Attachment token count calculation
  - Size limit enforcement
  - Multiple attachment ordering
  - Edge cases (duplicate files, oversized attachments)

**Verification**:

```bash
just webui-test-unit -- --grep "Message Composer"
```

- [ ] All new attachment tests pass
- [ ] Existing autocomplete tests still pass
- [ ] No regressions in full test suite
- [ ] TypeScript compiles without errors

---

### M-MVVM-7: Agent Activity - Time Travel Tests

**Priority**: Medium
**PRD Reference**: Lines 163-168 (Time-travel and branching)
**Status**: 🟢 Complete (commit 9f1f5239, 78 tests)

**Rationale**: AgentActivityVM handles event display but lacks tests for time-travel and branching features described in PRD.

**Deliverables**:

- Extend `agent-activity-vm.ts` with:
  - `isAutoScrollPaused: boolean` - time-travel pause state
  - `selectedEventIndex: number | null` - for click-to-branch
  - `branchPoint: number | null` - where branching would occur
  - Methods: `pauseAutoScroll()`, `resumeAutoScroll()`, `selectEventForBranch()`
- Add tests to `agent-activity-vm.test.ts` for:
  - Auto-scroll pause/resume state
  - Event selection for branching
  - Branch point tracking
  - Time-travel navigation
  - Edge cases (empty timeline, single event)

**Verification**:

```bash
just webui-test-unit -- --grep "Agent Activity"
```

- [ ] All time-travel tests pass
- [ ] Existing event display tests still pass
- [ ] No regressions in full test suite
- [ ] TypeScript compiles without errors

---

### M-MVVM-8: Activity Rows - Animation and Constraint Tests

**Priority**: Low
**PRD Reference**: Lines 340-415 (Activity Row requirements)
**Status**: 🟢 Complete (commit e3f51239, 34 tests)

**Rationale**: Activity row logic exists in `activity-rows.ts` but lacks tests for visual constraints.

**Deliverables**:

- Add tests to `activity-rows.test.ts` for:
  - Fixed three-row constraint validation
  - Row height consistency (state-level, not DOM)
  - Scroll direction (newest at bottom)
  - Tool `last_line` in-place update (no new row)
  - Tool completion replaces `last_line` row
  - Event type formatting consistency

**Verification**:

```bash
just webui-test-unit -- --grep "Activity Rows"
```

- [ ] All constraint tests pass
- [ ] Existing row management tests still pass
- [ ] No regressions in full test suite

---

### M-MVVM-9: Diff Viewer ViewModel

**Priority**: Low
**PRD Reference**: Lines 239-262 (Diff Viewer features)
**Status**: 🟢 Complete (commit 7ede53a7, 56 tests)

**Rationale**: Diff viewer component exists but lacks ViewModel for complex state management.

**Deliverables**:

- Create `diff-viewer-vm.ts` with:
  - `files: DiffFile[]` - all modified files
  - `expandedFiles: Set<string>` - files with full content shown
  - `contextLines: number` - lines of context (default 3)
  - `currentFileIndex: number` - for navigation
  - `scrollPosition: Map<string, number>` - per-file scroll
  - Methods: `expandFile()`, `collapseFile()`, `navigateToFile()`, `setContextLines()`
  - `virtualScrollState` - for large diff performance
- Create `diff-viewer-vm.test.ts` with tests for:
  - File expansion/collapse state
  - Context line adjustment
  - File navigation (previous/next)
  - Scroll position tracking
  - Virtual scroll state management
  - Edge cases (empty diff, single file, large files)

**Verification**:

```bash
just webui-test-unit -- --grep "Diff Viewer"
```

- [ ] All ViewModel unit tests pass
- [ ] No regressions in existing tests
- [ ] TypeScript compiles without errors
- [ ] Lint passes

---

### M-MVVM-10: Modified Files Panel ViewModel

**Priority**: Low
**PRD Reference**: Lines 154-158 (Modified Files Panel)
**Status**: 🟢 Complete (commit 0c48f5c4, 64 tests)

**Rationale**: Modified files panel exists but lacks ViewModel for state management.

**Deliverables**:

- Create `modified-files-vm.ts` with:
  - `files: ModifiedFile[]` - all modified files
  - `filterQuery: string` - search filter
  - `filteredFiles: ModifiedFile[]` - filtered results
  - `sortOrder: 'alphabetical' | 'status' | 'modified'`
  - `statusFilter: 'all' | 'added' | 'modified' | 'deleted' | 'renamed'`
  - `selectedFile: string | null` - for diff navigation
  - Methods: `setFilter()`, `setSortOrder()`, `setStatusFilter()`, `selectFile()`
- Create `modified-files-vm.test.ts` with tests for:
  - File filtering by name
  - Sorting by different criteria
  - Status filtering
  - File selection state
  - Edge cases (empty list, all same status)

**Verification**:

```bash
just webui-test-unit -- --grep "Modified Files"
```

- [ ] All ViewModel unit tests pass
- [ ] No regressions in existing tests
- [ ] TypeScript compiles without errors
- [ ] Lint passes

---

## Implementation Order

**Phase 1 - High Priority (enables core functionality)**

1. M-MVVM-1: Repository Selector ViewModel
2. M-MVVM-2: Branch Selector ViewModel

**Phase 2 - Medium Priority (enhances existing features)** 3. M-MVVM-3: Model Selector ViewModel 4. M-MVVM-4: Footer Shortcuts ViewModel 5. M-MVVM-5: Context Window Indicator Tests 6. M-MVVM-6: Message Composer Tests 7. M-MVVM-7: Agent Activity Tests

**Phase 3 - Low Priority (polish and completeness)** 8. M-MVVM-8: Activity Rows Tests 9. M-MVVM-9: Diff Viewer ViewModel 10. M-MVVM-10: Modified Files Panel ViewModel

---

## Verification Commands

**Run all ViewModel tests**:

```bash
just webui-test-unit
```

**Run specific ViewModel tests**:

```bash
just webui-test-unit -- --grep "ViewModel_Name"
```

**Type check**:

```bash
cd webui/app && yarn type-check
```

**Lint**:

```bash
cd webui/app && yarn lint
```

**Full verification before commit**:

```bash
just webui-test-unit && cd webui/app && yarn type-check && yarn lint
```

---

## Completion Criteria

A milestone is considered complete when:

1. All specified ViewModel properties and methods are implemented
2. All specified tests are written and passing
3. No regressions in the full test suite (`just webui-test-unit` - all 768+ tests pass)
4. TypeScript compiles without errors
5. Lint passes with no warnings
6. Code follows MVVM architecture guidelines (ViewModels expose enums, not presentation values)


---

Archived milestone status record. See the [Org successor](../../../milestones/WebUI-E2E-Testing.plan.org) and the [migration inventory](README.md).
