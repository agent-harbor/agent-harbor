# Testing TUI with Ratatui TestBackend

This guide covers testing terminal UI components that we control using Ratatui's `TestBackend`. This approach enables fast, deterministic, fully headless testing without spawning actual terminal processes.

## When to Use This Approach

Use Ratatui TestBackend when:

- Testing ViewModel logic and state transitions
- Verifying rendering output for components you own
- Testing keyboard navigation and focus management
- Validating mouse hit zones
- Capturing golden snapshots of rendered buffers

## Architecture Overview

The MVVM architecture enables layered testing:

```
                    ┌─────────────────────────┐
                    │    Unit Tests (pure)    │ ← Test Model logic
                    └────────────┬────────────┘
                                 │
                    ┌────────────▼────────────┐
                    │   ViewModel Tests       │ ← Test state + presentation
                    │   (with TestBackend)    │
                    └────────────┬────────────┘
                                 │
                    ┌────────────▼────────────┐
                    │  Snapshot Tests         │ ← Verify rendered output
                    │  (insta golden files)   │
                    └─────────────────────────┘
```

Key files:

- `crates/ah-tui/src/view_model/` - ViewModel implementations
- `crates/ah-tui/tests/support/mod.rs` - Test helpers
- `crates/ah-tui/tests/__goldens__/` - Golden snapshots

## Setting Up TestBackend

Create a test terminal with controlled dimensions:

```rust
use ratatui::{backend::TestBackend, Terminal};

fn render_buffer(vm: &AgentSessionViewModel, width: u16, height: u16, theme: &Theme) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| render_agent_session(f, vm, theme, None))
        .unwrap();
    terminal.backend().buffer().clone()
}
```

See `crates/ah-tui/tests/support/mod.rs:40-46` for the canonical implementation.

## Building Test ViewModels

### Injecting Events

Build ViewModel state by injecting `TaskEvent` objects:

```rust
pub fn vm_with_events(
    title: &str,
    events: Vec<TaskEvent>,
    viewport_rows: usize,
) -> AgentSessionViewModel {
    let mut vm = AgentSessionViewModel::new(
        title.to_string(),
        Vec::new(),
        viewport_rows,
        test_settings(),
        None,
        Theme::default(),
    );
    for event in events {
        vm.handle_task_event(&event);
    }
    vm
}
```

See `crates/ah-tui/tests/support/mod.rs:253-270`.

### Mock Dependencies

For ViewModels with external dependencies, use mock implementations:

```rust
let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
    Arc::new(TestWorkspaceFilesEnumerator::new(vec![
        "src/main.rs".to_string(),
        "Cargo.toml".to_string(),
    ]));

let task_manager = Arc::new(MockRestClient::new());
```

See `crates/ah-tui/tests/common.rs:107-158` for complete mock setup.

## Testing Patterns

### 1. State Assertions

Verify ViewModel state changes from events and key input:

```rust
#[test]
fn test_auto_follow_toggle() {
    let mut vm = vm_with_timeline_focus("test", vec![], 3);

    // Inject events
    vm.handle_task_event(&TaskEvent::Thought {
        thought: "a".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    });

    // Verify state
    assert!(vm.auto_follow());

    // Inject key event
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Up));

    // Verify state changed
    assert!(!vm.auto_follow());
}
```

See `crates/ah-tui/tests/agent_session_view_model.rs:82-125`.

### 2. Snapshot Assertions

Use `insta` to capture and compare rendered output:

```rust
#[test]
fn renders_basic_cards_snapshot() {
    let events = vec![
        TaskEvent::Thought { thought: "Thinking...".into(), ... },
        TaskEvent::ToolUse { tool_name: "Bash".into(), ... },
    ];
    let vm = vm_with_events("test-session", events, 5);

    // Assert across multiple viewport sizes and themes
    for &(theme_name, theme_fn) in STANDARD_THEMES {
        let theme = theme_fn();
        for &(w, h) in STANDARD_VIEWPORTS {
            let name = format!("basic_cards__{theme_name}__{w}x{h}");
            let snapshot = render_snapshot_with_theme(&name, &vm, w, h, &theme);
            insta::assert_snapshot!(name, snapshot);
        }
    }
}
```

Standard test dimensions (`crates/ah-tui/tests/support/mod.rs:341-349`):

- Viewports: `(80, 24)`, `(100, 28)`, `(120, 32)`
- Themes: `default`, `high_contrast`

### 3. Focus Navigation Testing

Verify Tab/Shift-Tab cycles through focus areas:

```rust
#[test]
fn test_focus_cycle() {
    let mut vm = vm_with_timeline_focus("focus-cycle", events, 2);

    // Timeline -> Copy
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab));
    assert!(matches!(vm.focus(), FocusArea::Control(ControlFocus::Copy)));

    // Copy -> Expand
    vm.handle_key_with_minor_modes(mk_key(KeyCode::Tab));
    assert!(matches!(vm.focus(), FocusArea::Control(ControlFocus::Expand)));
}
```

See `crates/ah-tui/tests/agent_session_view_model.rs:328-356`.

### 4. Mouse Hit Zone Testing

Verify clickable regions are registered:

```rust
#[test]
fn registers_copy_and_expand_hit_zones() {
    let vm = vm_with_events("hit-session", events, 4);
    let hits = render_hits(&vm, 80, 24);

    let copy_hits: Vec<_> = hits.zones().iter()
        .filter(|z| matches!(z.action, AgentSessionMouseAction::Copy(_)))
        .collect();

    assert!(!copy_hits.is_empty(), "expected copy hit zones");
}
```

The `render_hits()` helper renders with hit zone tracking enabled. See `crates/ah-tui/tests/support/mod.rs:272-291`.

### 5. Buffer Content Search

Find rendered text and verify styling:

```rust
pub fn find_text(buffer: &Buffer, needle: &str) -> Option<(u16, u16)> {
    for y in 0..buffer.area().height {
        let mut line = String::with_capacity(buffer.area().width as usize);
        for x in 0..buffer.area().width {
            let symbol = buffer.cell((x, y)).unwrap().symbol();
            line.push(symbol.chars().next().unwrap_or(' '));
        }
        if let Some(idx) = line.find(needle) {
            return Some((idx as u16, y));
        }
    }
    None
}

pub fn style_at(buffer: &Buffer, x: u16, y: u16) -> Style {
    buffer.cell((x, y)).unwrap().style()
}
```

See `crates/ah-tui/tests/support/mod.rs:294-313`.

### 6. Modal State Testing

Verify modal lifecycle and keyboard dismissal:

```rust
#[test]
fn test_modal_closes_before_quit() {
    let mut vm = vm_with_events_and_settings("modal-state", events, 2);

    vm.open_output_modal(OutputModalKind::Text, "Log", "body");
    assert!(vm.output_modal().is_some());

    // First ESC closes modal
    let first = vm.handle_key_with_minor_modes(mk_key(KeyCode::Esc));
    assert_eq!(first, Some(AgentSessionMsg::RedrawRequested));
    assert!(vm.output_modal().is_none());

    // Second ESC requests quit
    let second = vm.handle_key_with_minor_modes(mk_key(KeyCode::Esc));
    assert_eq!(second, Some(AgentSessionMsg::QuitRequested));
}
```

See `crates/ah-tui/tests/agent_session_view_model.rs:559-596`.

## Key Helpers

From `crates/ah-tui/tests/support/mod.rs`:

| Helper                         | Purpose                              |
| ------------------------------ | ------------------------------------ |
| `render_snapshot_with_theme()` | Render and get ASCII snapshot        |
| `render_buffer()`              | Get raw Buffer for assertions        |
| `vm_with_events()`             | Build ViewModel with injected events |
| `render_hits()`                | Render with hit zone tracking        |
| `find_text()`                  | Search text in buffer                |
| `style_at()`                   | Get cell style for color assertions  |
| `key()` / `key_with()`         | Create KeyEvent objects              |
| `apply_keys()`                 | Apply key sequence to ViewModel      |

## Golden File Management

```bash
# Review pending snapshot changes interactively
just insta-review

# Accept all pending changes
just insta-accept

# Run snapshot tests (fail on mismatch)
just insta-test
```

Golden files are stored in `crates/ah-tui/tests/__goldens__/`.

## Test Organization

| File                            | Focus                              |
| ------------------------------- | ---------------------------------- |
| `agent_session_event_driven.rs` | Event injection, state transitions |
| `agent_session_view_model.rs`   | Keyboard navigation, focus         |
| `agent_session_view_render.rs`  | Multi-theme/viewport snapshots     |
| `agent_session_hit_tests.rs`    | Mouse interaction zones            |
| `autocomplete_tests.rs`         | Autocomplete menu behavior         |
| `activity_feed_sanitization.rs` | Text sanitization                  |

## Best Practices

1. **Two-tier assertions**: Use state assertions for logic, snapshot assertions for rendering
2. **Test across viewports**: Use `STANDARD_VIEWPORTS` to catch layout issues
3. **Test across themes**: Use `STANDARD_THEMES` to verify color accessibility
4. **Deterministic setup**: Use `test_settings()` for consistent keyboard config
5. **Avoid async when possible**: Most ViewModel tests can be synchronous
