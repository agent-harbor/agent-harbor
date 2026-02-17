# TUI Rendering Optimization Research

This document captures research into how Agent Harbor's TUI can be optimized for
rendering speed and input responsiveness, along with a comparison of how other AI
coding agent TUIs are architected.

## Table of Contents

- [Comparison: AI Coding Agent TUI Architectures](#comparison-ai-coding-agent-tui-architectures)
  - [Claude Code (TypeScript / React + Ink + Yoga)](#claude-code-typescript--react--ink--yoga)
  - [Codex CLI (Rust / Ratatui + Crossterm)](#codex-cli-rust--ratatui--crossterm)
  - [OpenCode (Go / Bubble Tea + Lip Gloss)](#opencode-go--bubble-tea--lip-gloss)
  - [Agent Harbor (Rust / Ratatui + Crossterm, MVVM)](#agent-harbor-rust--ratatui--crossterm-mvvm)
  - [Cross-Cutting Comparison Table](#cross-cutting-comparison-table)
- [Agent Harbor TUI: Optimization Opportunities](#agent-harbor-tui-optimization-opportunities)
  - [1. Rendering Speed](#1-rendering-speed)
  - [2. Responsiveness (Input + Mouse)](#2-responsiveness-input--mouse)
  - [Allocation Inventory](#allocation-inventory)
  - [Priority-Ordered Optimization Plan](#priority-ordered-optimization-plan)

---

## Comparison: AI Coding Agent TUI Architectures

### Claude Code (TypeScript / React + Ink + Yoga)

**Stack:** TypeScript, React with [Ink](https://github.com/vadimdemedes/ink)
(custom React renderer for the terminal), [Yoga](https://yogalayout.dev/) flexbox
layout engine (same as React Native). Built and bundled with Bun.

**Rationale:** The team wanted an "on distribution" tech stack that Claude was
already good at, since ~90% of Claude Code was written by Claude Code itself.
TypeScript + React are technologies the model excels at.

**Rendering model — retained mode with differential output:**

1. **React scene graph construction** (~11ms): React components produce a virtual
   tree of `<Box>`, `<Text>`, and other Ink host components. React's Fiber
   reconciler diffs changes against the previous tree.
2. **Yoga layout** (~0.9ms): The flexbox engine computes positions and sizes for
   all nodes.
3. **Rasterization** (~2.1ms): The laid-out tree is converted into a 2D grid of
   character cells.
4. **Frame diffing** (~1.2ms): The new character grid is compared against the
   previous frame.
5. **ANSI sequence generation** (~0.8ms): Only the changed cells are emitted as
   ANSI escape codes.

Total budget is roughly ~16ms per frame (~5ms from scene graph to ANSI output,
with ~11ms in React reconciliation). Ink throttles rendering to a maximum of
**30 FPS**.

The team describes this as operating like "a small game engine" rather than a
traditional TUI.

**Flickering and synchronized output:**

A historically major issue was flickering. The old Ink renderer called
`ansiEscapes.clearTerminal` which cleared the entire terminal including
scrollback. Fixes included:

- Custom differential rendering (cell-level diffing)
- TypedArray screen buffers replacing standard JS objects (reducing GC pauses)
- Memoization improvements to reduce excessive React re-renders
- Contributing patches to VSCode's terminal and tmux to support DEC Synchronized
  Output (mode 2026), which buffers all output atomically so the terminal never
  renders a partial frame

Result: ~67% of sessions now see zero flickering, compared to the previous state
where rapid-succession flickers were common.

**Input handling:** Through standard React/Ink patterns: `useInput` hooks and
Ink's built-in stdin event processing. Keyboard events trigger state updates
which trigger re-renders. No dedicated event loop separate from React's rendering
cycle.

**Performance trade-offs:**

- GC pressure: Thousands of short-lived JS objects per frame (virtual DOM tree,
  layout nodes, cell grid). The team acknowledges the differential renderer
  "likely increased the GC pressure, moving the accidental complexity elsewhere."
- Memory: Node.js/Bun runtime overhead (~50-100MB baseline) plus the React
  component tree.
- Startup: Requires Node.js/Bun runtime.
- Layout: Full flexbox support through Yoga is powerful but adds computational
  overhead.

**References:**

- <https://newsletter.pragmaticengineer.com/p/how-claude-code-is-built>
- <https://kotrotsos.medium.com/claude-code-internals-part-11-terminal-ui-542fe17db016>
- <https://news.ycombinator.com/item?id=46699072>
- <https://news.ycombinator.com/item?id=46850188>
- <https://github.com/vadimdemedes/ink>

---

### Codex CLI (Rust / Ratatui + Crossterm)

**Stack:** Rust, [Ratatui](https://ratatui.rs/), [Crossterm](https://github.com/crossterm-rs/crossterm).
52 Rust crates in the workspace.

**History:** Originally written in TypeScript with React/Ink (like Claude Code),
then rewritten entirely in Rust. Motivation: zero-dependency distribution, native
security bindings (Landlock/seccomp on Linux, Seatbelt on macOS), and an
extensible wire protocol.

**Rendering model — immediate mode with double buffering:**

1. Application calls `Terminal::draw()` with a closure.
2. Widgets render into an intermediate `Buffer` (a 2D grid of `Cell` structs,
   each tracking a character symbol and style).
3. After the closure returns, Ratatui compares the new buffer against the
   previous buffer (double buffering).
4. Only the differences are written to the terminal via Crossterm.
5. Buffers are swapped, cycle repeats.

Conceptually similar to Claude Code's differential renderer, but at a lower level
without a virtual DOM or layout engine. The entire view is reconstructed from
scratch on every frame (immediate mode), but output is optimized through buffer
diffing.

**Architecture:** Event-driven with dual event streams:

- Terminal events (keyboard/mouse via Crossterm) arrive as `TuiEvent`
- Protocol events from codex-core (agent message deltas, command execution, turn
  completion) arrive as `EventMsg`

The main loop uses `tokio::select!` to multiplex both streams. There is a dual
TUI implementation (`codex-tui` and `codex-tui2`), where TUI2 introduces a
redesigned viewport model with the in-memory transcript as the single source of
truth.

**Performance characteristics:**

- Zero GC: Rust has no garbage collector. Buffer cells are stack-allocated structs.
- Sub-millisecond rendering: Ratatui claims sub-millisecond rendering with
  zero-cost abstractions.
- Low memory: No runtime overhead.
- Zero-dependency install: No Node.js, Python, or other runtime required.

**References:**

- <https://github.com/openai/codex>
- <https://github.com/openai/codex/discussions/1174>
- <https://www.infoq.com/news/2025/06/codex-cli-rust-native-rewrite/>
- <https://deepwiki.com/oaiagicorp/codex/3.2-tui-implementation>

---

### OpenCode (Go / Bubble Tea + Lip Gloss)

**Stack:** Go, [Bubble Tea](https://github.com/charmbracelet/bubbletea),
[Lip Gloss](https://github.com/charmbracelet/lipgloss).

Bubble Tea is based on The Elm Architecture (TEA) / Model-View-Update (MVU),
inspired by Evan Czaplicki's Elm language.

**Rendering model — declarative with line-level diffing:**

1. The `View()` method returns the entire UI as a **single string** every time.
2. The standard renderer compares the new string output against the previous
   output **line-by-line**.
3. Only changed lines are rewritten to the terminal.
4. Rendering is framerate-based — updates are batched and flushed at a controlled
   rate rather than immediately on every state change.

The Model (application state) is retained, but the View is fully regenerated each
cycle. Analogous to React's virtual DOM concept, but applied to terminal strings.

**Architecture (Elm Architecture / MVU):**

The `appModel` struct is the central orchestrator implementing `tea.Model`:

- `Init()`: Returns initial model and startup commands.
- `Update(msg tea.Msg)`: Receives messages and returns updated model + commands.
- `View()`: Returns a string representation of the entire UI.

Components communicate through message passing. The `Update()` method implements
priority-based routing: active dialogs consume events before pages receive them.

**Performance characteristics:**

- Go's GC: Less aggressive than Node.js but still present. Optimized for low
  latency.
- Framerate-based renderer: Batches updates to prevent excessive terminal output.
- String-based diffing: Comparing full string output line-by-line is less granular
  than cell-level diffing.
- Goroutine model: Concurrent operations are cheap (~2KB per goroutine).

**References:**

- <https://github.com/opencode-ai/opencode>
- <https://deepwiki.com/opencode-ai/opencode/4-terminal-ui-system>
- <https://github.com/charmbracelet/bubbletea>

---

### Agent Harbor (Rust / Ratatui + Crossterm, MVVM)

**Stack:** Rust, Ratatui 0.29, Crossterm. Additional: `tui-textarea` for text
input, `ratatui-image` for inline image rendering, `vt100` for terminal
emulation, `nucleo`/`nucleo-matcher` for fuzzy matching.

**Rendering model — immediate mode with double buffering and synchronized output:**

Same Ratatui double-buffer diffing as Codex CLI, with additional sophistication:

- **DEC Synchronized Output**: Every frame wrapped in `BeginSynchronizedUpdate` /
  `EndSynchronizedUpdate`, making the entire draw atomic from the terminal's
  perspective. Eliminates tearing in tmux and other multiplexers.
- **Full clear via `swap_buffers()`**: Instead of `terminal.clear()` (which sends
  CSI 2J and causes a visible flash), invalidates Ratatui's diff state by
  swapping buffers so the comparison buffer becomes all-default cells. Forces
  full redraw without flicker.
- **Dirty flag optimization**: `needs_redraw` and `needs_full_clear` flags prevent
  unnecessary rendering when no state has changed.
- **Periodic forced full redraws**: Every ~5 seconds (312 ticks at 16ms), a full
  clear+redraw cycle flushes accumulated terminal drift from tmux reattach,
  startup races, or external writes to stdout.

**Architecture — MVVM with headless testing:**

- **View** (`/view/`): Pure rendering functions. `ViewModel -> Ratatui widgets`.
  Zero business logic, zero state mutations. Only output is hit-test rectangles
  for mouse dispatch.
- **ViewModel** (`/view_model/`): All UI state management, input processing, focus
  tracking, navigation. Designed for fully headless testing with simulated time.
- **Model**: Domain logic, task management, API calls.

The ViewModel processes a `Msg` enum (`Key`, `MouseClick`, `MouseDrag`, etc.)
through an `update()` method, producing state changes that the View then renders.

**Event loop:** `crossbeam_channel::select_biased!` multiplexes three sources:

1. `rx_ui`: Background ViewModel messages — prioritized first.
2. `rx_ev`: Keyboard/mouse events from a dedicated reader thread.
3. `rx_tick`: Coalescing 16ms tick channel for periodic updates.

**Unique features among the four:**

- Hit-test registry for spatial mouse dispatch
- `ManuallyDrop<Terminal>` to prevent SIGABRT on stdout close
- MVVM enabling headless testing with simulated time at max CPU speed
- Mouse handoff suspension for tmux pane focus

---

### Cross-Cutting Comparison Table

| Dimension           | Claude Code               | Codex CLI              | OpenCode                | Agent Harbor             |
| ------------------- | ------------------------- | ---------------------- | ----------------------- | ------------------------ |
| Language            | TypeScript                | Rust                   | Go                      | Rust                     |
| TUI Framework       | React + Ink + Yoga        | Ratatui + Crossterm    | Bubble Tea + Lip Gloss  | Ratatui + Crossterm      |
| Rendering Paradigm  | Retained (virtual DOM)    | Immediate + double buf | Declarative MVU + line  | Immediate + double buf   |
| Diff Granularity    | Cell-level (custom)       | Cell-level (Ratatui)   | Line-level (coarser)    | Cell-level (Ratatui)     |
| Layout System       | Flexbox (Yoga)            | Manual constraints     | Manual string compose   | Manual constraints       |
| GC                  | Yes (V8/Bun)              | No                     | Yes (Go, low-latency)   | No                       |
| Frame Budget        | ~16ms (~30 FPS cap)       | Event-driven           | Framerate-based batched | Event-driven + 16ms tick |
| Synchronized Output | Yes (contributed patches) | Not documented         | Not documented          | Yes                      |
| Distribution        | npm / curl install        | Single binary          | Single binary           | Single binary            |
| Runtime Dependency  | Node.js/Bun               | None                   | None                    | None                     |
| Headless Testing    | React testing tools       | Standard Rust tests    | Go test framework       | MVVM + simulated time    |
| Iteration Speed     | Very fast (React+Claude)  | Slower (Rust)          | Fast (Go)               | Slower (Rust)            |
| Memory Overhead     | High (JS runtime + VDOM)  | Low                    | Medium (Go runtime)     | Low                      |

**Design philosophy summary:**

- **Claude Code** prioritizes developer velocity and ecosystem leverage. React/Ink
  lets the team (and the model itself) iterate at extraordinary speed. The cost is
  runtime overhead and the effort to build a custom differential renderer on top
  of a framework not designed for high-performance terminal rendering.

- **Codex CLI** prioritizes distribution and security. The Rust rewrite was driven
  by zero-dependency installation and native sandboxing. Ratatui gives cell-level
  diffing out of the box that Claude Code had to build from scratch.

- **OpenCode** prioritizes simplicity and predictability. The Elm Architecture is
  the cleanest mental model: all state in one struct, all updates through one
  function, all rendering through one function. The trade-off is coarser
  line-level diffing.

- **Agent Harbor** prioritizes testability and correctness. The MVVM architecture
  with a headless-testable ViewModel is the most rigorous approach to preventing
  regressions. The combination of Ratatui's cell-level diffing, DEC synchronized
  output, dirty-flag optimization, and periodic forced redraws is the most
  comprehensive anti-flicker strategy of the four.

---

## Agent Harbor TUI: Optimization Opportunities

Based on a thorough read of the rendering hot path across `dashboard_loop.rs`,
`dashboard_view.rs`, `dashboard_model.rs`, `agent_session_view.rs`,
`text_utils.rs`, `autocomplete.rs`, `draft_card.rs`, and `hit_test.rs`.

### 1. Rendering Speed

#### CRITICAL: No event batching — each event triggers a full render

**Location:** `dashboard_loop.rs`, every arm of `select_biased!`

Every arm of the `select_biased!` macro calls `refresh_ui()` immediately after
processing a single event. If 10 keystrokes queue up while a frame renders, each
triggers its own render cycle. For comparison, Claude Code caps at 30 FPS and
Bubble Tea batches updates at a controlled framerate.

**Fix:** Drain all pending events from `rx_ev` before rendering:

```rust
// Process ALL queued events, then render ONCE
loop {
    match rx_ev.try_recv() {
        Ok(event) => view_model.update(event_to_msg(event))?,
        Err(_) => break,
    }
}
refresh_ui(...);
```

#### CRITICAL: `process_pending_task_events()` locks all task card mutexes twice per frame

**Location:** `dashboard_model.rs:5978-6003`

Two full iterations over all task cards with mutex locks — first to check
`needs_redraw()`, then to clear the flags. Runs unconditionally on every
`refresh_ui()` call, even when nothing changed. With 8 task cards this is 16
mutex lock/unlock operations per frame.

**Fix:** Single-pass with combined check+clear:

```rust
pub fn process_pending_task_events(&mut self) {
    for task_card in &self.task_cards {
        if let Ok(mut card) = task_card.lock() {
            if card.needs_redraw() {
                card.clear_needs_redraw();
                self.needs_redraw = true;
                // Don't break — clear ALL pending flags in one pass.
            }
        }
    }
}
```

Alternatively, use `AtomicBool` flags instead of mutex-guarded state entirely.

#### HIGH: Footer rebuilt every single frame

**Location:** `dashboard_model.rs:5678`

`update_footer()` allocates a new `Vec<KeyboardShortcut>` by querying the keymap
on every `refresh_ui()` call, even if focus hasn't changed. This involves
iterating active minor modes, calling `mode.prominent_operations()`, querying
`self.settings.keymap().get_matchers(operation)`, and building fresh collections.

**Fix:** Cache the footer and only rebuild when focus/minor-mode changes:

```rust
pub fn update_footer_if_needed(&mut self) {
    let current_mode = self.active_minor_mode();
    if current_mode != self.cached_footer_mode {
        self.footer = self.create_footer_from_minor_modes();
        self.cached_footer_mode = current_mode;
    }
}
```

#### HIGH: Hero card formatted twice per frame

**Location:** `agent_session_view.rs`, lines 954 and 1080

`format_activity_row()` is called at line 954 to measure the hero card's height,
then again at line 1080 to render it. Each call builds a full `Card` struct with
dozens of String allocations.

**Fix:** Format once, store the result, use for both measurement and rendering.

#### HIGH: ~50-100 transient String allocations per frame

The render hot path allocates heavily. See the [Allocation Inventory](#allocation-inventory)
below for the full breakdown. Key offenders:

- `truncate_to_width()` always returns a new `String`, even when no truncation
  is needed (fast path calls `text.to_string()`).
- `render_compact_task_card()` creates ~15 Strings per card via `format!`,
  `.to_string()`, `.clone()`.
- `build_control_box()` creates ~10 Strings per call via `"─".repeat()` and
  `format!`.
- `strip_problematic_sequences()` always copies the full input into a new String,
  even for clean text with no escape sequences.

**Fix — `Cow<str>` for common functions:**

```rust
// truncate_to_width: zero-allocation fast path
fn truncate_to_width(text: &str, max_width: usize) -> Cow<str> {
    if UnicodeWidthStr::width(text) <= max_width {
        Cow::Borrowed(text) // zero allocation
    } else {
        Cow::Owned(/* truncated string */)
    }
}

// strip_problematic_sequences: skip copy for clean text
fn strip_problematic_sequences(text: &str) -> Cow<str> {
    if !text.contains('\x1b') && !text.contains('\x00') {
        return Cow::Borrowed(text); // fast path: no allocation
    }
    Cow::Owned(/* stripped string */)
}
```

**Fix — pre-compute border strings in `ViewCache`:**

```rust
// Instead of "─".repeat(width) every frame, cache by width:
cache.horizontal_border(width) // returns &str from pre-allocated pool
```

**Fix — reusable scratch buffers in `ViewCache`:**

Pre-allocate a `RenderScratch` buffer and reuse across frames instead of
allocating fresh `Vec`s and `String`s per card.

#### MEDIUM: Double geometry calculation for draft visibility

**Location:** `dashboard_view.rs`, lines 447 and 589

`render_tasks_grid()` computes `compute_task_grid_geometry()` speculatively to
decide whether drafts stay visible, then computes it again for the actual render.

**Fix:** Compute once, store the result, use for both decisions.

#### MEDIUM: `update_active_task_activities()` is a no-op but locks all mutexes

**Location:** `dashboard_model.rs:6230-6255`

Called on every tick (every 16ms). Locks every task card mutex, iterates them all,
but currently always returns `false` (no actual work done). Pure overhead.

**Fix:** Remove the dead code or gate behind a feature flag until it does real
work.

#### LOW: `check_background_loading()` on every `update()`

**Location:** `dashboard_model.rs:2637`

5 `try_recv()` calls on oneshot channels on every keystroke and tick. While
`try_recv()` is cheap individually, this is unnecessary noise on every event.

**Fix:** Check only on `Msg::Tick`, not on every message.

---

### 2. Responsiveness (Input + Mouse)

#### CRITICAL: Blocking filesystem I/O on UI thread

**Location:** `autocomplete.rs:2944`

`complete_absolute_paths()` calls `std::fs::read_dir()` synchronously during
path completion. For large directories (e.g. `/usr/lib` with thousands of
entries), this stalls the event loop. Each directory entry also performs multiple
syscalls (`file_name()`, `file_type()`) and allocations (`to_string_lossy()`,
`to_lowercase()`, `PathBuf::join()`).

**Fix:** Move to a background thread with a channel:

```rust
std::thread::spawn(move || {
    let results = complete_from_absolute_prefix(&dir, &prefix);
    tx.send(Msg::AutocompleteResults(results)).ok();
});
```

#### CRITICAL: Synchronous fuzzy matching on UI thread

**Location:** `autocomplete.rs:2529-2612`

The `search()` function scores up to 1,500 candidates with `nucleo_matcher`
synchronously on the main thread. Each candidate allocates two `Utf32String`
objects (full path and basename) plus an `Item` struct with multiple string
clones.

**Fix:** Nucleo already has an async API (`nucleo::Nucleo`) designed for exactly
this — it runs matching on a worker thread and notifies when results are ready.
Replace the manual `search()` with the async `nucleo::Nucleo` handle.

#### CRITICAL: Shell command completion blocks for up to 200ms

**Location:** `autocomplete.rs:43`

Backtick completion runs `collect_shell_contextual_completions()` synchronously
with a 200ms timeout (`SHELL_COMMAND_TIMEOUT`). That's 12 dropped frames at
60 FPS.

**Fix:** Run shell completions asynchronously on a background thread. Show a
spinner or "loading..." indicator while results arrive.

#### MEDIUM: Hit test is linear scan over ~57 zones

**Location:** `hit_test.rs:51`

Uses `.iter().rev().find_map()` — O(n) per click. Zones registered per frame:

- Per draft card: ~8 zones (SelectCard, FocusDraftTextarea, ToggleArenaMode,
  ActivateRepositoryModal, ActivateBranchModal, ActivateModelModal,
  ActivateOpponentModelModal, LaunchTask, ActivateAdvancedOptionsModal)
- Per task card in grid: up to 6 zones each (SelectCard, StopTask/DeleteTask,
  OpenTaskInfo, OpenTaskWindow, ArenaKeepLeft, ArenaKeepRight)
- Filter bar: 1 zone
- Total with 1 draft + 8 task cards: ~57 zones

At 57 zones this is fast (nanoseconds). Not urgent.

**Fix (if zone count grows):** Sort zones by Y coordinate and binary-search to
the relevant row band. Or use a simple spatial grid (bucket per terminal row)
for O(1) amortized lookup.

#### MEDIUM: Rendering blocks event processing

The event loop is single-threaded: while `refresh_ui()` runs, no events are
processed. If rendering takes >16ms (possible with many cards + allocations),
input feels laggy.

**Fix:** Event batching (see above) is the primary fix. Reducing per-frame
allocations also reduces render time, directly improving input latency. A more
aggressive approach would be rendering on a separate thread, but that adds
significant complexity.

---

### Allocation Inventory

Detailed per-frame allocation counts in the rendering hot path:

| Function                        | File                        | Allocations per call | Calls per frame            | Notes                                      |
| ------------------------------- | --------------------------- | -------------------- | -------------------------- | ------------------------------------------ |
| `truncate_to_width()`           | `dashboard_view.rs:707`     | 1 String             | 3-6 per card               | Always allocates, even when not truncating |
| `render_compact_task_card()`    | `dashboard_view.rs:749`     | ~15 Strings          | Per visible card (up to 8) | `format!`, `.to_string()`, `.clone()`      |
| `build_control_box()`           | `draft_card.rs:99`          | ~10 Strings          | 2x per draft card          | `"─".repeat()`, `format!` per segment      |
| `build_left_segments()`         | `draft_card.rs:171`         | ~8 Strings           | 1x per draft card          | `format!` for repo, branch, model labels   |
| `build_right_segments()`        | `draft_card.rs:337`         | ~3 Strings           | 1x per draft card          | `ControlSegment::new()` allocates          |
| `format_activity_row()`         | `agent_session_view.rs:637` | ~20 Strings          | Per visible activity row   | Segments, content lines, format calls      |
| `Card::render()`                | `agent_session_view.rs:342` | ~8 Strings           | Per card rendered          | `"─".repeat()` for borders                 |
| `ContentArea::render()`         | `agent_session_view.rs:229` | 1 String per line    | Per content line           | `.clone()` or `format!("{}...", ...)`      |
| `strip_problematic_sequences()` | `text_utils.rs:130`         | 1 String             | Per sanitized string       | Always copies via `String::with_capacity`  |
| `sanitize_display_text()`       | `text_utils.rs:45`          | 1-2 Strings          | Per sanitized string       | Chains strip + truncate                    |
| `strip_common_prefixes()`       | `text_utils.rs:85`          | 1 String             | Per call                   | Always returns `.to_string()`              |
| `truncate_with_ellipsis()`      | `text_utils.rs:228`         | 1 String             | Per call                   | `.to_string()` even when not truncating    |
| `render_filter_bar()`           | `dashboard_view.rs:1387`    | ~10 Strings          | 1x per frame               | Labels, `"─".repeat()`, format strings     |
| `render_footer()`               | `dashboard_view.rs:1538`    | ~8 Strings           | 1x per frame               | `.to_string()`, `.clone()` per shortcut    |
| `update_footer()`               | `dashboard_model.rs:5678`   | 1 Vec + N items      | 1x per frame               | Rebuilds from keymap every frame           |
| `ControlSegment::new()`         | `agent_session_view.rs:100` | 1 String             | Per segment constructed    | `.into()` allocates                        |

**Estimated total per frame:** 50-150 transient heap allocations depending on
visible card count and activity rows.

---

### Priority-Ordered Optimization Plan

| Priority | Issue                                                              | Impact                                             | Effort | Category       |
| -------- | ------------------------------------------------------------------ | -------------------------------------------------- | ------ | -------------- |
| 1        | Event batching (drain queue, render once)                          | Eliminates redundant renders under load            | Low    | Rendering      |
| 2        | Async autocomplete (fs I/O + fuzzy matching + shell)               | Fixes 200ms+ input stalls                          | Medium | Responsiveness |
| 3        | Single-pass `process_pending_task_events`                          | Halves mutex locks per frame                       | Low    | Rendering      |
| 4        | `Cow<str>` for `truncate_to_width` + `strip_problematic_sequences` | Eliminates ~30-50% of per-frame String allocations | Low    | Rendering      |
| 5        | Cache footer until focus/minor-mode changes                        | Eliminates keymap queries + Vec alloc per frame    | Low    | Rendering      |
| 6        | Format hero card once (not twice)                                  | Eliminates ~20 String allocations per frame        | Low    | Rendering      |
| 7        | Pre-compute border strings in `ViewCache`                          | Eliminates `"─".repeat()` allocations              | Low    | Rendering      |
| 8        | Single geometry calculation pass                                   | Eliminates redundant layout math                   | Low    | Rendering      |
| 9        | Remove no-op `update_active_task_activities` mutex iteration       | Eliminates dead-code mutex churn on every tick     | Low    | Rendering      |
| 10       | Move `check_background_loading` to tick-only                       | Reduces per-event overhead                         | Low    | Responsiveness |

Items 1-2 are the highest-leverage changes. Items 3-8 are low-effort cleanups
that compound together to meaningfully reduce per-frame allocation pressure and
mutex contention.
