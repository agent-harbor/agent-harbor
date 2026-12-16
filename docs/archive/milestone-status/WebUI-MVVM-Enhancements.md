### Overview

This document tracks the implementation of ViewModels for the WebUI enhancements specified in [WebUI-PRD.md](../../../specs/WebUI-PRD.md). These ViewModels support:

1. **Task Launch Options Dialog**: Sophisticated task configuration
2. **Agent Activity Timeline**: Rich timeline for active task monitoring
3. **Task/Session Model & Feedback**: Multi-session and feedback integration

**Current Status**: Planned
**Last Updated**: February 2, 2026
**Related**: [WebUI-MVVM-Gaps.status.md](WebUI-MVVM-Gaps.md) (completed)

**Architecture Principle**: ViewModels expose semantic state as enums, not presentation values (colors, CSS classes, icons). Display mapping belongs in the View layer for i18n support and proper separation of concerns.

### Prerequisites (Completed)

The following ViewModels from WebUI-MVVM-Gaps.status.md are prerequisites and have been completed:

| ViewModel            | File                        | Status    |
| -------------------- | --------------------------- | --------- |
| RepositorySelectorVM | `repository-selector-vm.ts` | Completed |
| BranchSelectorVM     | `branch-selector-vm.ts`     | Completed |
| ModelSelectorVM      | `model-selector-vm.ts`      | Completed |

---

## Phase 1: Task Launch ViewModels

### M-ENH-1: Task Options Dialog ViewModel

**Priority**: High
**PRD Reference**: WebUI-PRD.md Section 1.2
**Status**: Pending

**Rationale**: Coordinates the task launch dialog, managing form state, validation, and submission across multiple selector components.

**Deliverables**:

- Create `task-options-dialog-vm.ts` with:
  - `isOpen: boolean` - dialog visibility state
  - `description: string` - task description text
  - `descriptionError: string | null` - validation error
  - `saveState: 'unsaved' | 'saving' | 'saved' | 'error'` - auto-save indicator
  - `selectedRepository: Repository | null` - from RepositorySelectorVM
  - `selectedBranch: string | null` - from BranchSelectorVM
  - `selectedModels: Map<string, number>` - from ModelSelectorVM
  - `validationState: 'idle' | 'validating' | 'valid' | 'invalid'`
  - `canLaunch: boolean` - derived from all validations
  - `launchButtonText: string` - "Launch Agent" or "Launch Agents"
  - Methods: `open()`, `close()`, `setDescription()`, `validate()`, `launch()`
- Create `task-options-dialog-vm.test.ts` with tests for:
  - Dialog open/close state transitions
  - Auto-save state machine (unsaved→saving→saved, invalidation)
  - Validation coordination across selectors
  - Launch button text based on model count
  - Form submission with all fields populated
  - Error handling and recovery

**Verification**:

```bash
just webui-test-unit -- --grep "Task Options Dialog"
```

---

### M-ENH-2: Advanced Options ViewModel

**Priority**: High
**PRD Reference**: WebUI-PRD.md Section 1.2.5
**Status**: Pending

**Rationale**: Manages the advanced options modal for task launch configuration including execution strategy, review settings, and delivery options.

**Deliverables**:

- Create `advanced-options-vm.ts` with:
  - `isOpen: boolean` - modal visibility
  - `executionStrategy: 'auto' | 'one-off' | 'planning' | 'research' | 'custom'`
  - `maxIterations: number | null` - for iterative strategies
  - `reviewEnabled: boolean` - code review toggle
  - `reviewMode: 'sequential' | 'parallel'`
  - `sessionTimeout: number | null` - in minutes
  - `targetBranch: string | null` - delivery target
  - `createPR: boolean` - auto-create PR on completion
  - `contextAttachments: string[]` - file paths to include
  - Methods: `open()`, `close()`, `reset()`, `setStrategy()`, `addAttachment()`, `removeAttachment()`
- Create `advanced-options-vm.test.ts` with tests for:
  - Strategy selection and dependent field visibility
  - Max iterations only for iterative strategies
  - Review mode only when review enabled
  - Context attachment add/remove
  - Reset to defaults
  - Validation of numeric fields

**Verification**:

```bash
just webui-test-unit -- --grep "Advanced Options"
```

---

### M-ENH-3: Autocomplete ViewModel

**Priority**: Medium
**PRD Reference**: WebUI-PRD.md Section 1.3
**Status**: Pending

**Rationale**: Manages file/workflow autocomplete state for the task description text area.

**Deliverables**:

- Create `autocomplete-vm.ts` with:
  - `isActive: boolean` - popup visibility
  - `triggerType: 'file' | 'workflow' | 'workspace' | null`
  - `query: string` - current search query (after trigger)
  - `suggestions: Suggestion[]` - ranked results
  - `selectedIndex: number` - highlighted suggestion
  - `ghostText: string | null` - inline completion preview
  - `isLoading: boolean` - background search state
  - `triggerPosition: { line: number, column: number }` - cursor position at trigger
  - Methods: `activate()`, `deactivate()`, `setQuery()`, `selectNext()`, `selectPrevious()`, `acceptSuggestion()`, `acceptGhostText()`
- Create `autocomplete-vm.test.ts` with tests for:
  - Trigger detection (@ for files, / for workflows)
  - Fuzzy search filtering
  - Suggestion ranking
  - Ghost text calculation (shared continuation + shortest completion)
  - Navigation (up/down/enter/escape)
  - Tab behavior (accept shared, then shortest, then full)
  - Deactivation on certain keys

**Verification**:

```bash
just webui-test-unit -- --grep "Autocomplete"
```

---

## Phase 2: Activity Timeline ViewModels

### M-ENH-4: Activity Timeline ViewModel

**Priority**: High
**PRD Reference**: WebUI-PRD.md Section 2.1
**Status**: Pending

**Rationale**: Container ViewModel for the activity timeline, managing scroll behavior, auto-follow, and card list state.

**Deliverables**:

- Create `activity-timeline-vm.ts` with:
  - `cards: ActivityCard[]` - all activity cards
  - `selectedCardId: string | null` - focused card
  - `isAutoFollowing: boolean` - scroll follows new events
  - `scrollPosition: number` - current scroll offset
  - `heroCardDocked: boolean` - hero card stuck to bottom
  - `forkPosition: number | null` - index where instructions card is positioned
  - `dimmedCardIds: Set<string>` - cards after fork point
  - `searchState: TimelineSearchState | null` - active search
  - Methods: `addCard()`, `selectCard()`, `toggleAutoFollow()`, `setForkPosition()`, `scrollToCard()`, `startSearch()`, `endSearch()`
- Create `activity-timeline-vm.test.ts` with tests for:
  - Card addition and ordering
  - Auto-follow behavior (on/off when user scrolls)
  - Hero card docking logic
  - Fork position management and dimmed card calculation
  - Card selection and navigation
  - Search state transitions

**Verification**:

```bash
just webui-test-unit -- --grep "Activity Timeline"
```

---

### M-ENH-5: Activity Card ViewModel

**Priority**: High
**PRD Reference**: WebUI-PRD.md Section 2.2
**Status**: Pending

**Rationale**: Individual activity card state management including type-specific content and control box state.

**Deliverables**:

- Create `activity-card-vm.ts` with:
  - `id: string` - unique card identifier
  - `cardType: 'thought' | 'ran' | 'edited' | 'read' | 'deleted' | 'completed' | 'user'`
  - `timestamp: Date` - event time
  - `isExpanded: boolean` - expanded/collapsed state
  - `isHero: boolean` - currently active card
  - `isDimmed: boolean` - after fork point
  - `elapsedTime: number | null` - for active cards (ms)
  - `content: CardContent` - type-specific content
  - `exitStatus: 'success' | 'failure' | null` - for 'ran' type
  - `outputSize: { bytes: number, tokens: number, lines: number } | null`
  - Methods: `toggleExpanded()`, `setDimmed()`, `updateElapsed()`, `copyContent()`
- Create `activity-card-vm.test.ts` with tests for:
  - Each card type instantiation
  - Expand/collapse state
  - Elapsed time updates (for hero cards)
  - Dimmed state transitions
  - Exit status color mapping (ViewModel returns 'success'/'failure' enum)
  - Content copying (text extraction)

**Verification**:

```bash
just webui-test-unit -- --grep "Activity Card"
```

---

### M-ENH-6: Hero Card ViewModel

**Priority**: Medium
**PRD Reference**: WebUI-PRD.md Section 2.3
**Status**: Pending

**Rationale**: Specialized ViewModel for the currently active action with docking behavior and elapsed time tracking.

**Deliverables**:

- Create `hero-card-vm.ts` with:
  - `cardId: string | null` - ID of current hero card
  - `cardType: ActivityCardType` - type of current action
  - `isDocked: boolean` - stuck to bottom of view
  - `elapsedMs: number` - time since action started
  - `canStop: boolean` - stop button visible
  - `displayTime: string` - formatted elapsed or completion time
  - Methods: `setCard()`, `dock()`, `undock()`, `tick()`, `stop()`, `complete()`
- Create `hero-card-vm.test.ts` with tests for:
  - Card assignment and type tracking
  - Docking state transitions
  - Elapsed time formatting (mm:ss while active)
  - Time freeze on completion
  - Stop button visibility based on card type
  - Transition from hero to regular card on completion

**Verification**:

```bash
just webui-test-unit -- --grep "Hero Card"
```

---

### M-ENH-7: Instructions Card ViewModel

**Priority**: High
**PRD Reference**: WebUI-PRD.md Section 2.4
**Status**: Pending

**Rationale**: Manages user input card state including text, forking position, and submission.

**Deliverables**:

- Create `instructions-card-vm.ts` with:
  - `text: string` - user input text
  - `position: 'bottom' | 'forked'` - normal or fork position
  - `forkIndex: number | null` - where in timeline (if forked)
  - `selectedAgents: Map<string, number>` - agent override
  - `isSubmitting: boolean` - submission in progress
  - `submissionState: 'idle' | 'submitting' | 'unconfirmed' | 'confirmed' | 'error'`
  - Methods: `setText()`, `moveToFork()`, `moveToBottom()`, `setAgents()`, `submit()`, `cancel()`
- Create `instructions-card-vm.test.ts` with tests for:
  - Text input management
  - Position state (bottom vs forked)
  - Fork index tracking
  - Agent selection override
  - Submission state machine
  - Optimistic UI (unconfirmed → confirmed)
  - Error handling on submission failure

**Verification**:

```bash
just webui-test-unit -- --grep "Instructions Card"
```

---

### M-ENH-8: Timeline Search ViewModel

**Priority**: Low
**PRD Reference**: WebUI-PRD.md Section 2.7
**Status**: Pending

**Rationale**: Manages incremental search state within the activity timeline.

**Deliverables**:

- Create `timeline-search-vm.ts` with:
  - `isActive: boolean` - search mode active
  - `query: string` - search text
  - `matches: SearchMatch[]` - matching cards/positions
  - `currentMatchIndex: number` - highlighted match
  - `originalScrollPosition: number` - to restore on cancel
  - Methods: `activate()`, `deactivate()`, `setQuery()`, `nextMatch()`, `previousMatch()`, `selectMatch()`, `cancel()`
- Create `timeline-search-vm.test.ts` with tests for:
  - Activation/deactivation
  - Query updates and match finding
  - Match navigation (next/previous with wrap)
  - Selection and deactivation
  - Cancel restores original position
  - Empty query handling

**Verification**:

```bash
just webui-test-unit -- --grep "Timeline Search"
```

---

## Phase 3: Task/Session & Feedback ViewModels

### M-ENH-9: Task Header ViewModel

**Priority**: High
**PRD Reference**: WebUI-PRD.md Section 3.2
**Status**: Pending

**Rationale**: Task-level status display with session summary and feedback indicator.

**Deliverables**:

- Create `task-header-vm.ts` with:
  - `taskId: string` - task identifier
  - `taskName: string` - task title/prompt (truncated)
  - `taskStatus: 'pending' | 'running' | 'paused' | 'completed' | 'failed' | 'cancelled'`
  - `sessionCount: number` - total sessions
  - `currentSessionIndex: number` - active session (1-based)
  - `elapsedTime: number` - total task duration (ms)
  - `pendingFeedbackCount: number` - feedback badge
  - `canPause: boolean` - pause button visible
  - `canResume: boolean` - resume button visible
  - `canCancel: boolean` - cancel button visible
  - Methods: `pause()`, `resume()`, `cancel()`, `formatElapsed()`
- Create `task-header-vm.test.ts` with tests for:
  - Status-based button visibility
  - Session count display
  - Elapsed time formatting
  - Feedback badge count
  - Action methods trigger appropriate callbacks

**Verification**:

```bash
just webui-test-unit -- --grep "Task Header"
```

---

### M-ENH-10: Session Tabs ViewModel

**Priority**: Medium
**PRD Reference**: WebUI-PRD.md Section 3.3
**Status**: Pending

**Rationale**: Manages session list navigation for multi-session tasks.

**Deliverables**:

- Create `session-tabs-vm.ts` with:
  - `sessions: SessionTab[]` - all sessions for task
  - `selectedSessionId: string` - active tab
  - `sessionStates: Map<string, 'completed' | 'active' | 'failed' | 'queued'>`
  - Methods: `selectSession()`, `addSession()`, `updateSessionState()`
- Interface `SessionTab`:
  - `id: string`
  - `index: number` (1-based)
  - `status: SessionTabStatus`
  - `label: string` (e.g., "Session 1", "Planning", "Review")
- Create `session-tabs-vm.test.ts` with tests for:
  - Session list management
  - Selection state
  - Status updates
  - Tab indicators (completed, active, failed, queued)
  - Adding new sessions

**Verification**:

```bash
just webui-test-unit -- --grep "Session Tabs"
```

---

### M-ENH-11: Feedback Panel ViewModel

**Priority**: High
**PRD Reference**: WebUI-PRD.md Section 3.4
**Status**: Pending

**Rationale**: Handles active feedback request display and response submission.

**Deliverables**:

- Create `feedback-panel-vm.ts` with:
  - `isOpen: boolean` - panel visibility
  - `feedbackId: string | null` - current request ID
  - `feedbackType: 'question' | 'options' | 'confirmation' | 'information'`
  - `question: string` - question text
  - `options: FeedbackOption[]` - for 'options' type
  - `selectedOptionIds: Set<string>` - selected options
  - `textResponse: string` - for 'question' type
  - `comment: string` - optional comment
  - `hasRichContent: boolean` - HTML content available
  - `contentUrl: string | null` - URL to rich content
  - `expiresAt: Date | null` - timeout
  - `timeRemaining: number` - ms until expiry
  - `isSubmitting: boolean` - submission in progress
  - Methods: `open()`, `close()`, `selectOption()`, `deselectOption()`, `setTextResponse()`, `setComment()`, `submit()`, `viewRichContent()`
- Create `feedback-panel-vm.test.ts` with tests for:
  - Panel open/close with feedback data
  - Each feedback type rendering
  - Option selection (single for confirmation, multi for options)
  - Text response input
  - Expiry countdown
  - Submission state machine
  - Rich content URL generation

**Verification**:

```bash
just webui-test-unit -- --grep "Feedback Panel"
```

---

### M-ENH-12: Feedback Queue ViewModel

**Priority**: Medium
**PRD Reference**: WebUI-PRD.md Section 3.4.4
**Status**: Pending

**Rationale**: Manages list of pending feedback requests across tasks.

**Deliverables**:

- Create `feedback-queue-vm.ts` with:
  - `requests: FeedbackQueueItem[]` - pending requests
  - `totalCount: number` - badge count
  - `isExpanded: boolean` - dropdown expanded
  - Methods: `addRequest()`, `removeRequest()`, `openRequest()`, `toggle()`, `sortByExpiry()`
- Interface `FeedbackQueueItem`:
  - `id: string`
  - `taskId: string`
  - `taskName: string`
  - `question: string` (truncated)
  - `type: FeedbackType`
  - `expiresAt: Date | null`
  - `timeRemaining: number`
- Create `feedback-queue-vm.test.ts` with tests for:
  - Queue population from API
  - Item addition/removal
  - Sorting by expiry (urgent first)
  - Expand/collapse state
  - Badge count updates
  - Opening specific request

**Verification**:

```bash
just webui-test-unit -- --grep "Feedback Queue"
```

---

## Implementation Order

**Phase 1 - Task Launch (enables sophisticated task creation)**

1. M-ENH-1: Task Options Dialog ViewModel
2. M-ENH-2: Advanced Options ViewModel
3. M-ENH-3: Autocomplete ViewModel

**Phase 2 - Activity Timeline (enables rich task monitoring)** 4. M-ENH-4: Activity Timeline ViewModel 5. M-ENH-5: Activity Card ViewModel 6. M-ENH-6: Hero Card ViewModel 7. M-ENH-7: Instructions Card ViewModel 8. M-ENH-8: Timeline Search ViewModel

**Phase 3 - Task/Session & Feedback (enables long-horizon support)** 9. M-ENH-9: Task Header ViewModel 10. M-ENH-10: Session Tabs ViewModel 11. M-ENH-11: Feedback Panel ViewModel 12. M-ENH-12: Feedback Queue ViewModel

---

## Verification Commands

**Run all enhancement ViewModel tests**:

```bash
just webui-test-unit -- --grep "ENH"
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
3. No regressions in the full test suite (`just webui-test-unit`)
4. TypeScript compiles without errors
5. Lint passes with no warnings
6. Code follows MVVM architecture guidelines (ViewModels expose enums, not presentation values)


---

Archived milestone status record. See the [Org successor](../../../milestones/WebUI-E2E-Testing.plan.org) and the [migration inventory](README.md).
