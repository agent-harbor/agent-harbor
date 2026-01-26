# WebUI MVVM Architecture - Correction Based on TUI Pattern

**Date**: 2026-01-26
**Status**: Architecture Redesign

## Executive Summary

This document corrects the WebUI MVVM architecture design based on a thorough analysis of the proven TUI implementation. The initial design (as implemented in M0-M16) misunderstood the TUI's MVVM pattern, leading to an incorrect architecture that mixed reactive primitives with ViewModels and placed I/O operations in the wrong layers.

## What Was Misunderstood

### Incorrect Assumptions (What Was Implemented)

1. **ViewModel as Reactive**: ViewModels were implemented as SolidJS reactive primitives (signals, stores)

   ```typescript
   // WRONG - What was implemented
   function createSessionViewModel() {
     const [state, setState] = createStore({...})  // ViewModel IS a reactive store
     const statusIcon = createMemo(() => ...)      // Derived reactive values

     return { state, statusIcon, actions }
   }
   ```

2. **I/O in ViewModel**: AsyncAPI calls and SSE subscriptions were placed in ViewModel layer

   ```typescript
   // WRONG - Side effects in ViewModel
   onMount(() => {
     const effect = Effect.gen(function* () {
       const sseManager = yield* SSEManager;
       const stream = yield* sseManager.subscribe(sessionId); // I/O!
       // ...
     });
   });
   ```

3. **Effect.ts Integration**: Attempted to integrate Effect.ts reactive primitives with SolidJS
   - Created Effect.ts services (Clock, ApiClient, SSEManager, Storage)
   - Used Effect.ts Layers for dependency injection
   - Mixed Effect.ts Effects with SolidJS signals

4. **Model as Pure Reducers**: Model was designed as pure TypeScript reducers (this part was CORRECT)
   ```typescript
   // CORRECT pattern
   function sessionReducer(state: SessionState, msg: SessionMessage): SessionState {
     // Pure state transitions
   }
   ```

### Correct TUI Pattern (What Should Be Implemented)

1. **ViewModel as Plain TypeScript Classes/Objects**:

   ```rust
   // TUI pattern (Rust)
   pub struct TaskEntryViewModel {
       pub id: String,
       pub description: TextArea,
       pub focus_element: CardFocusElement,
       pub controls: TaskEntryControlsViewModel,
       pub save_state: DraftSaveState,
       // ... plain fields, NOT reactive
   }

   impl TaskEntryViewModel {
       pub fn handle_key_event(&mut self, key: KeyEvent) -> Vec<DomainMessage> {
           // Mutate self.focus_element, self.description, etc.
           // Return messages for Model layer
       }

       pub fn focus_next_control(&mut self) -> bool {
           // Pure state mutation
       }
   }
   ```

   **WebUI equivalent (TypeScript)**:

   ```typescript
   // CORRECT - ViewModel is plain object/class
   class TaskEntryViewModel {
     id: string;
     description: string;
     focus_element: CardFocusElement;
     controls: TaskEntryControlsViewModel;
     save_state: DraftSaveState;

     handleKeyEvent(key: KeyboardEvent): DomainMessage[] {
       // Mutate this.focus_element, this.description, etc.
       // Return messages for Model layer
       const messages: DomainMessage[] = [];

       if (key.key === 'Tab') {
         this.focusNextControl();
       } else if (key.key === 'Enter') {
         messages.push({ type: 'LaunchTask', taskId: this.id });
       }

       return messages;
     }

     focusNextControl(): boolean {
       switch (this.focus_element) {
         case 'TaskDescription':
           this.focus_element = 'RepositorySelector';
           return true;
         case 'RepositorySelector':
           this.focus_element = 'BranchSelector';
           return true;
         // ...
       }
     }
   }
   ```

2. **SolidJS Wraps ViewModel, Not IS ViewModel**:

   ```typescript
   // CORRECT - Reactivity layer wraps ViewModel
   function createTaskEntryVM(initialData) {
     const [vm, setVm] = createSignal(new TaskEntryViewModel(initialData));

     // User input handler
     function onKeyPress(e: KeyboardEvent) {
       const messages = vm().handleKeyEvent(e);

       // Send messages to Model layer
       messages.forEach(msg => model.update(msg));

       // Trigger re-render by creating new signal value
       setVm({ ...vm() }); // Shallow clone for reactivity
     }

     return { vm, onKeyPress };
   }
   ```

3. **No I/O in ViewModel - Use Messages**:

   ```typescript
   // ViewModel returns messages for Model to handle I/O
   handleStopButton(): DomainMessage[] {
       this.controls.stop_button.is_loading = true;
       return [{ type: 'StopSession', sessionId: this.session_id }];
   }

   // Model layer handles I/O
   async function modelUpdate(msg: DomainMessage) {
       if (msg.type === 'StopSession') {
           await apiClient.stopSession(msg.sessionId);
           // Update model state
       }
   }
   ```

4. **View as Pure Function**: View takes ViewModel and renders JSX
   ```typescript
   // CORRECT - Pure rendering function
   function TaskEntryCard(props: { vm: TaskEntryViewModel; onKeyPress: (e: KeyboardEvent) => void }) {
       return (
           <div class="task-entry-card">
               <textarea
                   value={props.vm.description}
                   onKeyDown={props.vm.onKeyPress}
                   class={props.vm.focus_element === 'TaskDescription' ? 'focused' : ''}
               />
               <button
                   class={props.vm.focus_element === 'RepositorySelector' ? 'focused' : ''}
                   disabled={!props.vm.controls.repository_button.is_enabled}
               >
                   {props.vm.controls.repository_button.text}
               </button>
               {/* ... */}
           </div>
       );
   }
   ```

## Architecture Comparison

### TUI Message Flow (CORRECT Pattern)

```
┌──────────────────────────────────────────────────────┐
│              Terminal UI Event                       │
│           (keyboard/mouse input)                     │
└─────────────────────┬────────────────────────────────┘
                      │
                      ▼
         ┌────────────────────────────┐
         │  ViewModel.handle_key_event│
         │  (mutates ViewModel state) │
         │  Returns Vec<DomainMessage>│
         └────────────┬───────────────┘
                      │
          ┌───────────┴──────────────┐
          │  DomainMessage[]         │
          │  - LaunchTask            │
          │  - StopSession           │
          │  - SaveDraft             │
          └───────────┬──────────────┘
                      │
                      ▼
         ┌────────────────────────────┐
         │  Model.update(DomainMsg)   │
         │  - Async I/O operations    │
         │  - Business logic          │
         │  - Updates domain state    │
         └────────────┬───────────────┘
                      │
          ┌───────────┴──────────────┐
          │  Model notifies ViewModel│
          │  of state changes        │
          └───────────┬──────────────┘
                      │
                      ▼
         ┌────────────────────────────┐
         │  ViewModel updates from    │
         │  Model (reactive binding)  │
         └────────────┬───────────────┘
                      │
                      ▼
         ┌────────────────────────────┐
         │  View.render(ViewModel)    │
         │  Pure ViewModel → Ratatui  │
         │  transformation            │
         └────────────┬───────────────┘
                      │
                      ▼
         ┌────────────────────────────┐
         │  Terminal.draw()           │
         └────────────────────────────┘
```

### Incorrect WebUI Flow (What Was Implemented)

```
┌──────────────────────────────────────────────────────┐
│              User Event                              │
└─────────────────────┬────────────────────────────────┘
                      │
                      ▼
         ┌────────────────────────────┐
         │  ViewModel (SolidJS store) │  ← WRONG: ViewModel IS reactive
         │  - Contains Effect.ts I/O  │  ← WRONG: I/O in ViewModel
         │  - SSE subscriptions       │  ← WRONG: Side effects here
         └────────────┬───────────────┘
                      │
                      ▼
         ┌────────────────────────────┐
         │  Model.update(ModelMsg)    │
         │  Pure reducers only        │
         └────────────┬───────────────┘
                      │
                      ▼
         ┌────────────────────────────┐
         │  View(reactive ViewModel)  │
         └────────────────────────────┘
```

### Correct WebUI Flow (Should Be Implemented)

```
┌──────────────────────────────────────────────────────┐
│              User Event                              │
│           (onClick, onKeyPress)                      │
└─────────────────────┬────────────────────────────────┘
                      │
                      ▼
         ┌────────────────────────────────┐
         │  SolidJS Event Handler         │
         │  vm().handleKeyEvent(e)        │
         └────────────┬───────────────────┘
                      │
                      ▼
         ┌────────────────────────────────┐
         │  TaskEntryViewModel            │ ← Plain TS class
         │  .handleKeyEvent()             │
         │  - Mutates: focus, description │
         │  - Returns: DomainMessage[]    │
         └────────────┬───────────────────┘
                      │
          ┌───────────┴──────────────┐
          │  DomainMessage[]         │
          │  { type: 'LaunchTask' }  │
          └───────────┬──────────────┘
                      │
                      ▼
         ┌────────────────────────────────┐
         │  Model.update(DomainMsg)       │
         │  - Async API calls             │
         │  - SSE subscriptions           │
         │  - Updates domain state        │
         └────────────┬───────────────────┘
                      │
          ┌───────────┴──────────────┐
          │  Model → ViewModel sync  │
          │  vm.updateFromModel()    │
          └───────────┬──────────────┘
                      │
                      ▼
         ┌────────────────────────────────┐
         │  setVm({...vm()})              │ ← Trigger SolidJS reactivity
         └────────────┬───────────────────┘
                      │
                      ▼
         ┌────────────────────────────────┐
         │  View(props.vm)                │
         │  Pure ViewModel → JSX          │
         │  transformation                │
         └────────────┬───────────────────┘
                      │
                      ▼
         ┌────────────────────────────────┐
         │  Browser renders DOM           │
         └────────────────────────────────┘
```

## Testing Strategy Comparison

### TUI Testing (CORRECT Pattern)

**1. ViewModel State Transition Tests** (model_viewmodel_tests.rs):

```rust
#[test]
fn viewmodel_tab_navigation_cycles_through_controls() {
    let mut vm = create_test_view_model();

    // Initial state
    assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
    let card = &vm.draft_cards[0];
    assert_eq!(card.focus_element, CardFocusElement::TaskDescription);

    // Simulate user input: Tab key
    assert!(vm.focus_next_control());

    // Verify state transition
    assert_eq!(card.focus_element, CardFocusElement::RepositorySelector);

    // Continue cycle
    assert!(vm.focus_next_control());
    assert_eq!(card.focus_element, CardFocusElement::BranchSelector);
}
```

**2. Golden Snapshot Tests** (dashboard_view_render.rs):

```rust
#[test]
fn render_draft_card_snapshot() {
    // Create hard-coded ViewModel
    let card = TaskEntryViewModel {
        id: "draft-1".to_string(),
        description: "Implement auth".to_string(),
        focus_element: CardFocusElement::TaskDescription,
        save_state: DraftSaveState::Unsaved,
        // ... hard-coded values
    };

    // Render across themes and viewport sizes
    for &(theme_name, theme_fn) in STANDARD_THEMES {
        for &(w, h) in STANDARD_VIEWPORTS {
            let buffer = render_draft_card(&card, w, h, &theme, true);
            insta::assert_snapshot!(format!("draft_card_{theme_name}_{w}x{h}"), buffer);
        }
    }
}
```

### Incorrect WebUI Testing (What Was Planned)

**1. ViewModel Tests with Mocking** (WRONG):

```typescript
// WRONG - Testing reactive ViewModel with Effect.ts mocks
describe('createSessionViewModel', () => {
  it('updates state when SSE event received', async () => {
    const testRuntime = Layer.toRuntime(
      Layer.mergeAll(TestClock, MockApiClient, MockSSEManager), // Complex mocking!
    );

    const vm = createSessionViewModel('s1', initialState, testRuntime);

    await emitSSEEvent(testRuntime, { type: 'thinking', thought: 'test' });

    expect(vm.state.events).toHaveLength(1);
  });
});
```

### Correct WebUI Testing (Should Be Implemented)

**1. ViewModel State Transition Tests** (No Mocking):

```typescript
describe('TaskEntryViewModel', () => {
  it('tab key cycles through controls', () => {
    // Create plain ViewModel with hard-coded values
    const vm = new TaskEntryViewModel({
      id: 'draft-1',
      description: 'Test task',
      focus_element: 'TaskDescription',
      // ...
    });

    // Initial state
    expect(vm.focus_element).toBe('TaskDescription');

    // Simulate user input
    const messages = vm.handleKeyEvent(new KeyboardEvent('keydown', { key: 'Tab' }));

    // Verify state transition
    expect(vm.focus_element).toBe('RepositorySelector');
    expect(messages).toEqual([]); // No domain messages for internal navigation
  });

  it('enter key launches task when valid', () => {
    const vm = new TaskEntryViewModel({
      id: 'draft-1',
      description: 'Test task',
      repository: 'agent-harbor',
      branch: 'main',
      selected_agents: [{ type: 'claude-sonnet-4-5', version: '1.0.0' }],
      // ... valid state
    });

    // Simulate Enter key
    const messages = vm.handleKeyEvent(new KeyboardEvent('keydown', { key: 'Enter' }));

    // Verify domain message returned
    expect(messages).toContainEqual({
      type: 'LaunchTask',
      taskId: 'draft-1',
      description: 'Test task',
      repository: 'agent-harbor',
      branch: 'main',
      agents: [{ type: 'claude-sonnet-4-5', version: '1.0.0' }],
    });
  });
});
```

**2. StoryBook Visual Tests** (Instead of Playwright E2E):

```typescript
// TaskEntryCard.stories.tsx
export default {
    title: 'Task Feed/TaskEntryCard',
    component: TaskEntryCard,
};

// Hard-coded ViewModel for visual testing
const sampleVM = new TaskEntryViewModel({
    id: 'draft-1',
    description: 'Implement user authentication with JWT tokens',
    repository: 'agent-harbor',
    branch: 'feature/auth',
    selected_agents: [{
        type: 'claude-sonnet-4-5',
        version: '1.0.0',
        instances: 1
    }],
    focus_element: 'TaskDescription',
    save_state: 'Unsaved',
    controls: {
        repository_button: {
            text: 'agent-harbor',
            is_focused: false,
            is_enabled: true
        },
        branch_button: {
            text: 'feature/auth',
            is_focused: false,
            is_enabled: true
        },
        // ...
    }
});

export const Default = () => (
    <TaskEntryCard vm={sampleVM} onKeyPress={() => {}} />
);

export const RepositoryFocused = () => (
    <TaskEntryCard
        vm={new TaskEntryViewModel({
            ...sampleVM,
            focus_element: 'RepositorySelector'
        })}
        onKeyPress={() => {}}
    />
);

export const Saving = () => (
    <TaskEntryCard
        vm={new TaskEntryViewModel({
            ...sampleVM,
            save_state: 'Saving'
        })}
        onKeyPress={() => {}}
    />
);

// StoryBook automatically creates snapshots for visual regression testing
```

## Key Benefits of Correct Pattern

### 1. **Testability**

- ViewModel tests are pure unit tests (no mocking, no async, instant execution)
- Visual tests use hard-coded ViewModels in StoryBook (deterministic snapshots)
- Model tests can use real or mock I/O (separate concern)

### 2. **Simplicity**

- No complex Effect.ts/SolidJS integration
- Clear separation: ViewModels manage UI state, Model manages domain state
- SolidJS is just the reactive glue, not part of ViewModel architecture

### 3. **Performance**

- ViewModel state transitions are synchronous mutations (no Effect overhead)
- Minimal reactivity: Only trigger re-renders when necessary (manual setVm calls)
- Tests run at maximum speed (like TUI's Tokio fake time)

### 4. **Maintainability**

- ViewModels are self-contained (no external dependencies)
- Easy to understand: ViewModel.method() → mutates state → returns messages
- StoryBook stories serve as living documentation

## What Needs to Change

### 1. Remove Effect.ts Integration

- Delete `src/services/` (Clock, ApiClient, SSEManager, Storage)
- Remove `src/test/TestRuntime.ts` and Effect.ts test infrastructure
- Remove Effect.ts dependencies from package.json

### 2. Redesign ViewModel Layer

- Convert ViewModel functions to classes with mutable state
- Remove SolidJS signals/stores from ViewModel definitions
- Add `handleKeyEvent`, `handleClick`, `focusNext`, etc. methods
- Make ViewModels return `DomainMessage[]` for I/O operations

### 3. Add SolidJS Reactive Wrapper

- Create `src/reactive/` for SolidJS integration layer
- Wrap ViewModels in signals: `const [vm, setVm] = createSignal(new VM())`
- Event handlers call VM methods, send messages to Model, trigger re-renders

### 4. Move I/O to Model Layer

- Model handles all async operations (API calls, SSE subscriptions, localStorage)
- Model exposes simple async methods: `model.launchTask(taskId)`
- Model updates its state and notifies ViewModels via callbacks

### 5. Rewrite Tests

- ViewModel tests: Pure unit tests with hard-coded instances
- View tests: StoryBook stories with hard-coded ViewModels
- Integration tests: Model tests with real or mock I/O

### 6. Expand StoryBook

- Create stories for all major components
- Use chromatic or similar for visual regression testing
- Stories serve as documentation and visual test suite

## Migration Strategy

### Phase 1: Create Correct ViewModel Types

1. Define ViewModel classes in `src/view_model/` (match TUI structure)
2. Add state transition methods (handleKeyEvent, focusNext, etc.)
3. Write pure unit tests for ViewModel state transitions

### Phase 2: Create SolidJS Integration Layer

1. Create reactive wrappers in `src/reactive/`
2. Integrate ViewModels with existing components
3. Verify rendering works with new ViewModel instances

### Phase 3: Move I/O to Model

1. Create Model layer in `src/model/`
2. Move API calls, SSE subscriptions from ViewModel to Model
3. Implement message passing: ViewModel → Model → ViewModel

### Phase 4: Visual Testing with StoryBook

1. Create `.stories.tsx` for each major component
2. Use hard-coded ViewModel instances
3. Set up visual regression testing (chromatic or Playwright screenshots)

### Phase 5: Remove Old Code

1. Delete Effect.ts service layer
2. Remove old test infrastructure
3. Update documentation

## Conclusion

The TUI's MVVM pattern is fundamentally different from typical reactive web frameworks. ViewModels are **not reactive stores** - they are **plain objects with methods** that mutate state and return messages for the Model layer. SolidJS provides the reactivity glue, but ViewModels themselves are framework-agnostic.

This architecture enables:

- **Pure unit tests** for UI logic (no mocking, no async)
- **Visual regression tests** via StoryBook (hard-coded ViewModels)
- **Fast execution** (synchronous state mutations)
- **Clear separation** (ViewModel = UI state, Model = domain state)

The initial implementation missed these key insights and created a complex, over-engineered solution. This document provides the correct path forward based on the proven TUI architecture.
