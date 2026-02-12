# Advanced TUI Test Expansion Plan

## Context

The TUI dashboard has a suite of proptest-based ViewModel fuzzing (22 categories in `fuzz_viewmodel_tests.rs`) and rendered soak tests (5 categories in `rendered_soak_tests.rs`). Despite this coverage, users report rendering artifacts (triangles, partial sentences, garbled characters) after **extended use**. The existing tests exercise rapid random input but miss several real-world conditions: terminal resizing, scroll/focus interaction, long-running cache accumulation, concurrent mutation, adversarial Unicode, and extreme task counts.

This plan adds 6 new test categories to `rendered_soak_tests.rs` and one new file for concurrent mutation tests. All new tests reuse the shared infrastructure in `tests/support/` (dashboard_render, buffer_invariants, proptest_strategies).

---

## Unified Priority List (merged from all analyses)

Completed items are marked with checkmarks. The remaining items are ordered by
expected bug-finding impact.

| # | Opportunity | Status | Sources |
|---|------------|--------|---------|
| 1 | **Interleaved Task Events + UI Input** | DONE | 10-list #1 |
| 2 | **Concurrent Task Card Mutation** | DONE | 7-step D, 10-list #1 variant |
| 3 | **Resize Fuzzing + Extreme Viewports + Arena Layout** | Pending | 7-step A, 10-list #3 & #10 |
| 4 | **Long-Running ViewCache Accumulation** | Pending | 7-step C |
| 5 | **Mouse Drag + Click Storm Fuzzing** | Pending | 10-list #2 |
| 6 | **Scroll Position + Focus Interaction** | Pending | 7-step B |
| 7 | **Unicode Stress + Text Rendering Boundary Cases** | Pending | 7-step G, 10-list #5 |
| 8 | **Task Card Count Extremes** | Pending | 7-step H |
| 9 | **Autocomplete Boundary + Debounce Fuzzing** | Pending | 10-list #4 |
| 10 | **Auto-Save Timer Race Conditions** | Pending | 10-list #6 |
| 11 | **Session Viewer / Real Event Replay Fuzzing** | Pending | 7-step E, 10-list #7 |
| 12 | **New Buffer Invariants** | Pending | 10-list #9 |
| 13 | **Settings Dialog Persistence Roundtrip** | Pending | 10-list #8 |
| 14 | **Theme Switching Under Load** | Pending | 7-step F |
| 15 | **Snapshot Diff After Fuzz (Non-Determinism Detection)** | Pending | 7-step I |
| 16 | **View-Layer Unit Tests** | Pending | 7-step K |
| 17 | **tui-testing Framework Activation (Pixel-Level)** | Pending | 7-step J |

### Priority rationale

- **#3 Resize + Viewports**: Most likely to reproduce real user-reported artifacts.
  Merges 7-step A (resize mid-render), 10-list #3 (arena 3-constraint split at edge sizes),
  and 10-list #10 (tiny/extreme aspect ratio viewports). One test file covering all three.
- **#4 ViewCache Accumulation**: Directly targets "artifacts after extended use" bug profile.
  500-1000 events through a single ViewCache with continuous rendering.
- **#5 Mouse Drag + Click Storm**: `handle_mouse_drag()`/`handle_mouse_up()` paths are
  essentially untested. Rapid click/drag/release interleaving could trigger state corruption.
- **#6 Scroll + Focus**: Existing tests set `scroll_offset` manually but never fuzz the
  interaction between MouseScrollUp/Down and keyboard focus navigation.
- **#7 Unicode + Text Rendering**: Adversarial strings (ZWJ, RTL overrides, CJK, combining
  marks) through the full rendering pipeline at exact-boundary viewport widths.
- **#8 Task Card Count Extremes**: Cheap to implement. 0, 1, 50, 200, 500 task cards stress
  grid layout scroll math, column calculation, and memory allocation.
- **#9-13**: Medium-priority items that target specific subsystems (autocomplete, auto-save,
  session viewer, buffer invariants, settings persistence).
- **#14-17**: Lower priority — theme switching, non-determinism detection, view-layer unit
  tests, and pixel-level framework activation are valuable but less likely to find the
  specific rendering artifacts reported by users.

## Step 1: Resize Fuzzing

**File**: `crates/ah-tui/tests/rendered_soak_tests.rs` (append)

Add test `soak_rendered_resize_sequence` that alternates between applying random key events and rendering at **different viewport sizes** within a single test case.

Approach:
- Generate a sequence of 20-60 `(event_or_resize, key_event, viewport)` tuples
- On `event_or_resize = 0`: apply the key event at current viewport
- On `event_or_resize = 1`: switch to a new random viewport (from `arb_viewport()`) and render
- After every viewport switch, render and check buffer invariants
- Use a single `ViewCache` across all renders (matches real behavior — cache survives resize)

The real event loop handles resize via `Event::Resize` which calls `terminal.autoresize()` then re-renders. In TestBackend, we simulate this by creating a new Terminal with different dimensions. However, the `ViewCache` and `ViewModel` state persist across the resize — that's the key invariant to test.

Implementation detail: since `Terminal::new(TestBackend::new(w, h))` creates a fresh backend, we need a helper that renders with a given terminal size while reusing the same ViewCache. The existing `render_dashboard_buffer_with_cache` already does this — each call creates a fresh Terminal internally.

Key invariants to check:
- Buffer invariants pass at every viewport size
- `vm.task_grid_columns` is recalculated (should be 1 for width < ~100, 2 for wider)
- Focus remains valid after resize
- `scroll_offset` is clamped to `task_list_max_row_offset` (which changes with viewport height)

Proptest config: 128 cases, 4096 shrink iterations.

```
soak_rendered_resize_sequence(
    viewports in proptest::collection::vec(arb_viewport(), 20..60),
    keys in proptest::collection::vec(arb_key_event(), 20..60),
    resize_points in proptest::collection::vec(0u8..5u8, 20..60),
)
```

On each step: if `resize_points[i] == 0` (1 in 5 chance), switch viewport and render. Otherwise, apply key event. Always render + check invariants at the end.

## Step 2: Scroll + Focus Interaction Fuzzing

**File**: `crates/ah-tui/tests/rendered_soak_tests.rs` (append)

Add test `soak_rendered_scroll_focus` that populates many task cards and fuzzes scrolling interleaved with focus navigation.

Approach:
- Create a ViewModel with 20-50 task cards (use the same `make_task_vm` helper from `dashboard_grid_render.rs` — extract it to a shared location or inline a minimal version)
- Focus on `ExistingTask(0)` to enter the task grid
- Generate a sequence of 30-100 actions: `ScrollDown`, `ScrollUp`, `Down`, `Up`, `Tab`, `BackTab`, `Enter`, `Esc`
- Render every 5 events and check buffer invariants
- After scrolling, verify `scroll_offset <= task_list_max_row_offset`
- After focus navigation, verify focus index is within bounds

To create task cards without duplicating `make_task_vm`, add a minimal helper to `common.rs`:

```rust
pub fn make_minimal_task_cards(count: usize) -> Vec<Arc<Mutex<TaskExecutionViewModel>>> {
    // creates count task cards with Running state and minimal fields
}
```

For the scroll events, use `vm.update(Msg::MouseScrollDown { column: 0, row: 0 })` and `vm.update(Msg::MouseScrollUp { column: 0, row: 0 })`. Note that `update()` returns `Result<bool, ...>` — unwrap it in the test.

Key invariants:
- `scroll_offset <= task_list_max_row_offset` after every scroll
- Focus is valid after every navigation
- Buffer invariants pass at every render checkpoint
- No panic when scrolling past all tasks then navigating back

## Step 3: Long-Running ViewCache Accumulation

**File**: `crates/ah-tui/tests/rendered_soak_tests.rs` (append)

Add test `soak_rendered_long_session` that simulates extended use: 500-1000 events with continuous rendering through a single ViewCache.

This directly targets the "artifacts after extended use" bug report. The hypothesis is that ViewCache accumulates stale state over many renders.

Approach:
- Single proptest case (not randomized — use `#[test]` not `proptest!`)
- Fixed viewport 80x24
- Create a ViewModel, then loop 1000 iterations:
  - Apply a deterministic cycling pattern of events (Tab, type "a", Down, Esc, Ctrl+N, Delete, scroll, etc.)
  - Render every iteration through the same ViewCache
  - Check buffer invariants every 50 iterations (checking every iteration would be too slow)
  - Check focus validity every iteration
- After the loop, render one final time and do a thorough check

The deterministic pattern should cycle through states that exercise different rendering paths: draft card editing, filter bar, task grid with scroll, modal open/close.

Implementation: use a fixed seed for reproducibility. The cycling pattern:
```
iteration % 20:
  0: Ctrl+N (create draft)
  1-3: type "abc"
  4: Tab (move to next field)
  5: Tab
  6: Tab (reach Go button)
  7: Esc (back to draft)
  8: Down (to filter bar)
  9: Down (to task grid, if any)
  10: ScrollDown
  11: ScrollDown
  12: Up
  13: Tab
  14: open RepositorySearch modal
  15: type "a"
  16: Esc (dismiss modal)
  17: Delete current task
  18: Down
  19: Up
```

## Step 4: Unicode Stress in Draft Cards

**File**: `crates/ah-tui/tests/rendered_soak_tests.rs` (append)

Add test `soak_rendered_unicode_stress` that types adversarial Unicode into draft card textareas and renders.

Approach:
- Generate a sequence of "difficult" characters using a proptest strategy
- Focus on draft textarea
- Type each character via `handle_char_input()`
- Render every 10 characters and check buffer invariants

The adversarial character strategy (`arb_adversarial_char`) should include:

```rust
prop_oneof![
    // CJK characters (width 2)
    (0x4E00u32..=0x9FFFu32).prop_map(|c| char::from_u32(c).unwrap()),
    // Emoji (various widths)
    Just('\u{1F600}'),  // grinning face
    Just('\u{1F1FA}'),  // regional indicator U (half of flag)
    Just('\u{200D}'),   // zero-width joiner
    Just('\u{FE0F}'),   // variation selector-16
    Just('\u{200B}'),   // zero-width space
    Just('\u{200C}'),   // zero-width non-joiner
    Just('\u{200E}'),   // left-to-right mark
    Just('\u{200F}'),   // right-to-left mark
    Just('\u{202A}'),   // left-to-right embedding
    Just('\u{202B}'),   // right-to-left embedding
    Just('\u{FEFF}'),   // BOM / zero-width no-break space
    // Korean (width 2)
    (0xAC00u32..=0xD7AFu32).prop_map(|c| char::from_u32(c).unwrap()),
    // Japanese katakana (width 2)
    (0x30A0u32..=0x30FFu32).prop_map(|c| char::from_u32(c).unwrap()),
    // Combining diacritical marks (width 0)
    (0x0300u32..=0x036Fu32).prop_map(|c| char::from_u32(c).unwrap()),
    // Normal ASCII (baseline)
    (0x20u32..=0x7Eu32).prop_map(|c| char::from_u32(c).unwrap()),
    // Tab and newline
    Just('\t'),
    Just('\n'),
]
```

Add `arb_adversarial_char()` to `support/proptest_strategies.rs`.

Key invariants:
- Buffer invariants pass (especially wide char consistency and control character checks)
- No panic from the textarea widget
- Focus remains valid

## Step 5: Task Card Count Extremes

**File**: `crates/ah-tui/tests/rendered_soak_tests.rs` (append)

Add test `soak_rendered_extreme_task_counts` that renders with 0, 1, 50, 200 task cards and navigates through them.

Approach:
- Parameterized test (use `proptest` with `prop_oneof![Just(0usize), Just(1), Just(50), Just(200)]`)
- For each count:
  - Build ViewModel, populate `task_cards` with N minimal task cards
  - If N > 0, focus on `ExistingTask(0)`
  - Apply 20 navigation events (Down, Up, Tab, ScrollDown, ScrollUp)
  - Render at each of the 3 standard viewports
  - Check buffer invariants
  - Verify `scroll_offset <= task_list_max_row_offset`

This requires the `make_minimal_task_cards(count)` helper from Step 2.

Key invariants:
- No panic with 0 task cards (empty grid)
- No panic with 200 task cards (grid overflow, heavy scrolling)
- Buffer invariants pass at all counts and viewports
- Scroll offset stays within bounds

## Step 6: Concurrent Task Card Mutation

**New file**: `crates/ah-tui/tests/concurrent_render_tests.rs`

This tests the `Arc<Mutex<TaskExecutionViewModel>>` pattern under concurrent access. In production, background threads mutate task cards while the render loop reads them.

Approach:
- Create a ViewModel with 5 task cards
- Spawn 5 threads, each holding an `Arc<Mutex<TaskExecutionViewModel>>` clone
- Each thread loops 100 times:
  - Lock the mutex
  - Call `process_task_event()` with a random SessionEvent (Status change, Log message)
  - Unlock
  - Sleep 1ms
- Meanwhile, the main thread renders 50 times with 10ms sleeps between renders
- Check buffer invariants on each render
- After all threads join, do one final render + invariant check

This is NOT a proptest — it's a `#[test]` with `std::thread::spawn`. Use `SessionEvent::Log` and `SessionEvent::Status` variants for mutation (they don't require network or tmux).

```rust
mod common;
mod support;

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

// ... build ViewModel, spawn mutator threads, render in main thread ...
```

Key invariants:
- No deadlock (test completes within 10 seconds)
- No panic from poisoned mutex
- Buffer invariants pass on every render
- Final state is consistent (all task cards accessible)

Dependencies: `ah_core::SessionEvent`, `ah_domain_types::TaskState`, `chrono::Utc`.

Since `process_task_event` on `TaskExecutionViewModel` requires `&Settings`, the mutator threads will need access to `Settings::default()`. Each thread creates its own.

## Step 7: Shared Test Helpers

### `common.rs` addition: `make_minimal_task_cards`

```rust
pub fn make_minimal_task_cards(count: usize) -> Vec<Arc<Mutex<TaskExecutionViewModel>>> {
    (0..count)
        .map(|i| {
            // Minimal TaskExecutionViewModel with Running state
            // Use same pattern as dashboard_grid_render.rs::make_task_vm
        })
        .collect()
}
```

This requires the same imports as `dashboard_grid_render.rs` (`TaskExecution`, `AgentChoice`, etc.). Add them to `common.rs`.

### `support/proptest_strategies.rs` addition: `arb_adversarial_char`

Add the strategy described in Step 4.

## Files Changed

| File | Action |
|------|--------|
| `tests/rendered_soak_tests.rs` | Modify — add 5 new test categories |
| `tests/concurrent_render_tests.rs` | Create — concurrent mutation test |
| `tests/common.rs` | Modify — add `make_minimal_task_cards` helper |
| `tests/support/proptest_strategies.rs` | Modify — add `arb_adversarial_char` strategy |

## Verification

1. `just test-rust-single soak_rendered_resize_sequence` — passes
2. `just test-rust-single soak_rendered_scroll_focus` — passes
3. `just test-rust-single soak_rendered_long_session` — passes
4. `just test-rust-single soak_rendered_unicode_stress` — passes
5. `just test-rust-single soak_rendered_extreme_task_counts` — passes
6. `just test-rust-single concurrent_render_no_corruption` — passes
7. `just lint-rust` — clean
8. `just test-rust` — full suite passes (no regressions)
9. `prek run` — pre-commit checks pass (modulo pre-existing `cargo fmt` drift in unrelated files)

## Implementation Notes

- All new soak tests in `rendered_soak_tests.rs` use the existing `soak_config()` (128 cases, 4096 shrink iters). The long session test is a single `#[test]`, not proptest.
- The concurrent test uses `std::thread`, not `tokio` — no async runtime needed.
- `make_minimal_task_cards` should use `TaskState::Running` for all cards and include minimal metadata (just enough for the renderer to not panic).
- The `ViewCache` separator cache key is `last_separator_width: Option<u16>`. Changing terminal width forces recalculation. The resize test specifically targets this path.
- `scroll_offset` is `u16`, clamped to `task_list_max_row_offset` which is set by the View layer during render. After a viewport change, `task_list_max_row_offset` may decrease — the test should verify `scroll_offset` is clamped accordingly.
- `Msg::MouseScrollDown/Up` are dispatched via `vm.update(msg)` which returns `Result<bool, AppError>`. Unwrap in tests.
- Keep the handoff document `HANDOFF-rendered-soak-tests.md` — it documents the first phase of soak test infrastructure.
