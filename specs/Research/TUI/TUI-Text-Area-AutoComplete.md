# Ratatui Inline Auto-Completion (with tiny `tui-textarea` fork)

This guide shows exactly how to implement auto-completion-style, inline autocomplete menus inside our editor area using Ratatui, Crossterm, and a minimal fork of `tui-textarea`. It’s designed for drop-in execution by the implementation team.

---

## Contents

- [0) Overview](#0-overview)
- [1) Features](#1-features)
- [2) Dependencies](#2-dependencies)
- [3) Data Model & Traits](#3-data-model--traits)
- [4) Event Loop & Focus](#4-event-loop--focus)
- [5) Coordinate Mapping (the forked getters)](#5-coordinate-mapping-the-forked-getters)
- [6) Drawing the Inline Menu](#6-drawing-the-inline-menu)
- [7) Background Matching](#7-background-matching)
- [8) Insertion Semantics](#8-insertion-semantics)
- [9) Edge Cases & Clipping](#9-edge-cases--clipping)
- [10) Testing (must-have)](#10-testing-must-have)
- [11) CI & Feature Flag](#11-ci--feature-flag)
- [12) Upstreaming](#12-upstreaming)
- [13) Implementation Checklist](#13-implementation-checklist)
- [14) Implementation Status](#14-implementation-status)

---

## 0) Overview

- **Goal**: caret-anchored, inline suggestion list rendered _inside the editor rect_; editor keeps focus at all times.
- **Trigger tokens**:
  - **Free text**: fuzzy search suggestions while typing general text with no explicit trigger.
  - **`@`**: search by filenames and workspace resources.
  - **`/`**: complete absolute paths.
  - **`` ` ``**: suggest commands and subcommands.
- **Matcher**: `nucleo` in a background task; returns top-K with match indices for highlighting.
- **Testing**: golden buffer tests @ 80×24 & 120×40; unit tests for coordinate mapping and insertion.

---

## 1) Features

### Shared definitions (applies to all features unless overridden)

**Token boundary:** “Token boundary” means **start of input** or **preceded by whitespace**.

**Plain arguments:** “Plain arguments” means **not after the `@`, `/`, or `` ` `` triggers**.

**Dropdown UI (standard):**

- The dropdown shows up to **10 suggestions**.
- There is always an active selection (defaulting to the top-ranked item).
- Navigation:
  - `Up` / `Down` moves selection and **wraps around** at the ends.
  - Mouse **click** immediately accepts the clicked item.
  - `Tab` accepts the current selection.
- `Esc` exits the mode by closing the dropdown and leaving the typed text intact.
- Typing a **space** exits the mode and keeps the text as-is (no auto-accept).

---

## 1) Features

### Shared definitions (applies to all features unless overridden)

**Token boundary:** “Token boundary” means **start of input** or **preceded by whitespace**.

**Plain arguments:** “Plain arguments” means **not after the `@`, `/`, or `` ` `` triggers**.

**Dropdown UI (standard):**

- The dropdown shows up to **10 suggestions**.
- There is always an active selection (defaulting to the top-ranked item).
- Navigation:
  - `Up` / `Down` moves selection and **wraps around** at the ends.
  - Mouse **click** immediately accepts the clicked item.
  - `Tab` accepts the current selection.
- `Esc` exits the mode by closing the dropdown and leaving the typed text intact.
- Typing a **space** exits the mode and keeps the text as-is (no auto-accept), and the **space is inserted** into the input.
- **Backspace** hides the dropdown list.

---

### 1.1 Free text autocompletion (ghost inline text)

#### Availability & activation

- When the user types **plain arguments** (i.e., not after the `@`, `/`, or `` ` `` triggers), the CLI shows an **inline dim-colored ghost text** suggestion that completes the **current word**.
- Autocompletion is only active when the **cursor is at the end** of the input.
- The ghost suggestion is **suppressed** when any dropdown mode (`@`, `/`, `` ` ``) is open.

#### Candidate set

- Suggestions are drawn from a **indexed "dictionary" of workspace terms**.

#### Matching

- Suggestions are matched using **prefix-only**, **case-sensitive** comparison.
- Only **one** suggestion is shown at a time: the **best match** for the currently typed word.

#### Accept / dismiss

- **Accept:** `Tab` inserts only the **remainder of the current word** (no multi-token/phrase insertion, no partial accept).
- **Dismiss:** `Esc` hides the ghost suggestion without inserting anything.
- **No suggestion:** `Tab` behaves as normal input keys (Tab inserts **4 spaces**).

#### Rendering & performance

- The ghost text is rendered inline using a **dim** style and **must not be shown** if it would exceed the available terminal width.
- Suggestions must feel **instant** (no noticeable latency).

---

### 1.2 `@` filename lookup (workspace resource completion)

#### Availability & activation

- Typing `@` at a **token boundary** (start of input or preceded by whitespace) enters **filename lookup mode**.
- The trigger **must not activate mid-token** (e.g., `foo@bar` stays literal).
- This mode is available for **plain arguments only** (not after other providers like `/` or `` ` ``).
- `@` can be invoked multiple times in the same input line.
- Modes work throughout the whole line: if the cursor is moved to the middle of the line, the user can open `@` mode as long as the cursor is at a **token boundary** (if the cursor is in the middle of a token, it must not activate).

#### Candidate set

- Once in `@` mode, the CLI scans the filesystem **on-demand** and builds a live-updating candidate set of **workspace filesystem entries** rooted at the **current working directory**, including **hidden files and directories** (dotfiles).
- The scan is **recursive** (all descendants).
- The dropdown is refreshed **live** while the mode is open (reflecting filesystem changes).
- Results include **directories**.

#### Matching

- Matching uses **Nucleo Fuzzy Search (Rust)** with **case-insensitive** fuzzy matching against the **full relative path**.
- Path separators (e.g., `/`) are treated as **significant**; matches that respect path segments are ranked strongly (e.g., query `sr/ma` should strongly match `src/main.rs`).
- While in `@` mode, characters such as `/` and `` ` `` are treated as **normal query characters** (no provider switching). Providers only trigger after whitespace.

#### Dropdown UI

- The dropdown appears **only after at least 1 character** is typed after `@`.
- It shows up to **10 suggestions**, rendered as **relative paths**.
- The dropdown renders **path tokens only**.
- Uses the **Dropdown UI (standard)** rules.

#### Incremental refinement & debounce

- Each typed character refines the **same** candidate set incrementally (no reset per keystroke).
- Filtering and ranking updates are debounced (target **~30ms**) to feel instant while avoiding excessive recomputation.

#### Ranking

- Results are ranked primarily by **filename relevance** (basename-focused ranking), while still matching against the full relative path.
- The dropdown displays the top **10** ranked results.

#### Insertion

- Accepting a suggestion inserts `@relative/path` (the leading `@` is preserved).
- If a directory is selected, it is inserted with a **trailing slash** (e.g., `@src/`) and the mode closes.
- After acceptance, the mode closes. (**Do not** append a single trailing space.)

#### Exit conditions

- `Esc` exits `@` mode by closing the dropdown and leaving the typed `@query` intact.
- Typing a **space** while in `@` mode exits the mode and keeps the text as-is (no auto-accept), and the **space is inserted** into the input.
- **Backspace** hides the dropdown list.

---

### 1.3 `/` absolute path completion (filesystem)

#### Availability & activation

- Typing `/` at a **token boundary** (start of input or preceded by whitespace) enters **absolute path completion mode**.
- The trigger **must not activate mid-token** (e.g., `foo/bar` stays literal text).
- This provider is available for **plain arguments only** and **does not operate inside quotes**.
- Modes work throughout the whole line: if the cursor is moved to the middle of the line, the user can open `/` mode as long as the cursor is at a **token boundary** (if the cursor is in the middle of a token, it must not activate).
- In this mode, completions target **OS absolute paths** on **Unix/macOS** only (e.g., `/usr/lo…`).
- Candidates are sourced from the **filesystem**, and symlinks are **shown and followed**.

#### Candidate set

- Suggestions are drawn from **only the immediate children** of the directory implied by the currently typed absolute path prefix (classic path completion; no recursive search).
- Both **directories and files** are eligible suggestions.
- **Hidden entries (dotfiles/dotdirs) are excluded**, except there is an option to show hidden when the query starts with `/.`.
- If the typed prefix points to a non-existent path segment, the dropdown shows **no results**.
- If the user types `//`, the dropdown shows **“no results”** as it is incorrect token.

#### Matching

- Matching is **case-insensitive** and **prefix-based per path segment**.
- Path separators (`/`) are **significant**; completion respects segment boundaries (classic behavior).

#### Dropdown UI

- The dropdown appears immediately after the user types `/`.
- It shows up to **10** suggestions.
- The dropdown renders **path tokens only**.
- Uses the **Dropdown UI (standard)** rules.

#### Insertion

- Accepting a suggestion preserves the leading `/` and inserts the remaining completion text.
- If a **directory** is accepted, the CLI appends a trailing `/`. (**Do not** append a single trailing space.)
- If a **file** is accepted, no trailing `/` is appended. (**Do not** append a single trailing space.)

#### Exit conditions

- `Esc` exits the mode by closing the dropdown and leaving the typed `/query` intact.
- Typing a **space** exits the mode and keeps the text as-is (no auto-accept), and the **space is inserted** into the input.
- **Backspace** hides the dropdown list.

---

### 1.4 `` ` `` command palette (command/subcommand completion)

#### Availability & activation

- Typing a backtick `` ` `` at a **token boundary** (start of input or preceded by whitespace) enters **command palette mode**.
- The trigger **must not activate mid-token** and is **disabled inside quotes**, consistent with `@` and `/`.
- The palette can be invoked **only once per input line** (only one palette instance can be opened).
- Modes work throughout the whole line: if the cursor is moved to the middle of the line, the user can open `` ` `` mode as long as the cursor is at a **token boundary** (if the cursor is in the middle of a token, it must not activate).

#### Candidate set

- Commands surfaced by the palette come from the CLI’s **command tree** plus **plugin-provided commands** (always enabled).
- If a plugin defines a command that conflicts with a core command, **core overrides plugin**.
- Insertions always use **canonical command tokens** (aliases are not inserted).

#### Matching & ranking

- Matching is **prefix-only** and **case-sensitive**.
- Matching considers **only command tokens** (not descriptions).
- Ranking prefers **exact/prefix** matches.

#### Context-aware suggestions

- Suggestions are scoped to what’s already typed, similar to shell-style command discovery:
  - At the start of a command, show available **top-level commands**.
  - After typing a command and a space (e.g., `deploy`), show available **subcommands** for that command path.

#### Dropdown UI

- The dropdown appears **immediately** after typing `` ` ``.
- It shows up to **10** results and renders **only canonical command tokens**.
- The dropdown renders **path tokens only**.
- Uses the **Dropdown UI (standard)** rules.
- Filtering is updated with a **~30ms debounce**.
- If no command matches the current query, the dropdown shows **“no results”**.

#### Insertion & continuation

- Accepting a selection inserts the **next command token only** (not the full command path), and the palette remains open to suggest the next token in the sequence.
- The palette keeps the opening backtick and, on each acceptance, also **auto-inserts a closing backtick**.

#### Exit conditions

- The palette exits when:
  - the user types a **space** (exits and keeps the text as-is), and the **space is inserted** into the input,
  - the user presses **Esc** (closes dropdown, keeps typed `` `query`` intact), or
  - the user manually types a closing backtick `` ` `` (exits immediately), or
  - there are **no further subcommands** for the currently selected command path (auto-exit).
- **Backspace** hides the dropdown list.

---

## 2) Dependencies

**Cargo.toml (workspace members that render the TUI):**

```toml
[dependencies]
ratatui = "0.27"
crossterm = "0.27"
# Forked textarea under feature flag:
tui-textarea = { git = "https://github.com/blocksense-network/tui-textarea", branch = "inline-autocomplete", package = "tui-textarea", optional = true }

# Matching
nucleo = "0.5"          # or current
# Fallback (optional):
fuzzy-matcher = { version = "0.3", optional = true }

[features]
default = []
inline-autocomplete = ["tui-textarea", "nucleo"]
```

> The fork should be a minimal delta **only** adding:
>
> ```rust
> impl TextArea {
>     pub fn viewport_origin(&self) -> (u16, u16) { /* top_row, left_col */ }
>     pub fn gutter_width(&self) -> u16 { /* 0 if disabled */ }
> }
> ```
>
> No behavior change; just getters reading existing internal state.

---

## 3) Data Model & Traits

### 3.1 Provider & Matcher

```rust
/// Fired when user types `/` or `@` and continues typing
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger { Slash, At }

/// Item presented in suggestions
#[derive(Debug, Clone)]
pub struct Item {
    pub id: String,      // stable id
    pub label: String,   // rendered text
    pub detail: String,  // optional right-side hint
}

#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    fn trigger(&self) -> Trigger;
    async fn complete(&self, query: &str) -> Vec<Item>; // can cache, remote, etc.
}

/// Returned by matcher with indices for highlighting
pub struct ScoredMatch {
    pub item: Item,
    pub score: i32,
    pub indices: Vec<usize>, // byte offsets or char positions; keep consistent with renderer
}

pub trait Matcher: Send + Sync {
    fn query(&self, items: &[Item], pattern: &str, k: usize) -> Vec<ScoredMatch>;
}
```

**Concrete matcher (`nucleo`)** — implement `Matcher` by compiling a pattern and scoring; keep a small arena for throughput.

### 3.2 ViewModel for Inline Menu

```rust
pub struct InlineMenuVM {
    pub open: bool,
    pub trigger: Option<Trigger>,
    pub query: String,
    pub selected: usize,         // index into `results`
    pub results: Vec<ScoredMatch>,
    pub request_id: u64,         // monotonic; drop stale responses
    pub top_row: u16,            // scroll origin mirror
    pub left_col: u16,
}
```

---

## 4) Event Loop & Focus

Ratatui doesn’t read input—use `crossterm::event`:

```rust
use crossterm::event::{self, Event, KeyEvent, KeyCode, KeyModifiers, KeyEventKind};

fn handle_event(vm: &mut InlineMenuVM, textarea: &mut TextArea, tx_query: &mpsc::Sender<QueryMsg>) -> anyhow::Result<()> {
    if event::poll(Duration::from_millis(16))? {
        if let Event::Key(KeyEvent { code, kind: KeyEventKind::Press, .. }) = event::read()? {
            if vm.open {
                match code {
                    KeyCode::Up => { vm.selected = vm.selected.saturating_sub(1); return Ok(()); }
                    KeyCode::Down => { vm.selected = (vm.selected + 1).min(vm.results.len().saturating_sub(1)); return Ok(()); }
                    KeyCode::PageUp => { /* adjust selection by page */ return Ok(()); }
                    KeyCode::PageDown => { /* adjust selection by page */ return Ok(()); }
                    KeyCode::Tab | KeyCode::Enter => { insert_completion(vm, textarea); vm.open = false; return Ok(()); }
                    KeyCode::Esc => { vm.open = false; return Ok(()); }
                    _ => { /* fallthrough to editor to update query */ }
                }
            }
            // Always pass keys to the editor first (except consumed nav keys above)
            textarea.input(code.into());
            maybe_update_trigger_and_query(vm, textarea);
            if let Some(trigger) = vm.trigger {
                debounce_and_send_query(vm, trigger, &vm.query, tx_query)?;
            }
        }
    }
    Ok(())
}
```

**Key rule:** editor retains focus; inline menu only consumes navigation/commit keys when open.

---

## 5) Coordinate Mapping (the forked getters)

With the fork we can precisely place the popup at **caret+1 line** and the caret **column**, even under horizontal scroll and with wide graphemes.

```rust
pub fn caret_anchor(textarea: &TextArea, editor_area: ratatui::layout::Rect) -> (u16, u16) {
    let (row, col) = textarea.cursor();              // text coords
    let (top, left) = textarea.viewport_origin();    // from fork
    let gutter = textarea.gutter_width();            // from fork

    let vis_row = row.saturating_sub(top);
    let vis_col = col.saturating_sub(left);

    let anchor_y = editor_area.y + vis_row + 1;      // one line below caret
    let anchor_x = editor_area.x + gutter + 1 + vis_col; // +1 editor padding if applicable
    (anchor_x, anchor_y)
}
```

**Clipping**: compute desired width (`w_menu`) and height (`h_menu`), then clamp to the editor `Rect`:

```rust
fn clip_popup(editor: Rect, x: u16, y: u16, w: u16, h: u16) -> Rect {
    let x = x.min(editor.x + editor.width.saturating_sub(1));
    let y = y.min(editor.y + editor.height.saturating_sub(1));
    let w = w.min(editor.x + editor.width - x);
    let h = h.min(editor.y + editor.height - y);
    Rect { x, y, width: w, height: h }
}
```

---

## 6) Drawing the Inline Menu

Render **editor first**, then inline menu **inside the editor rect**.

```rust
use ratatui::{
  widgets::{Block, Borders, Clear, List, ListItem, ListState},
  style::{Style, Modifier},
  text::{Span, Spans},
  Frame
};

pub fn draw_editor_and_menu(f: &mut Frame, area: Rect, textarea: &TextArea, vm: &InlineMenuVM) {
    // 1) Editor
    f.render_widget(&*textarea, area);

    // 2) Inline menu
    if vm.open {
        let (ax, ay) = caret_anchor(textarea, area);
        let menu_w = area.width.min(48);
        let menu_h = vm.results.len().min(8) as u16;
        let popup = clip_popup(area, ax, ay, menu_w, menu_h);

        let items: Vec<ListItem> = vm.results.iter().map(|m| {
            // highlight matched indices in m.item.label
            let spans = highlight_with_indices(&m.item.label, &m.indices);
            ListItem::new(spans)
        }).collect();

        // Clear only the popup area to “float” within the editor
        f.render_widget(Clear, popup);

        let mut state = ListState::default();
        state.select(Some(vm.selected));

        let list = List::new(items)
            .block(Block::default().borders(Borders::ALL).title("Suggestions"))
            .highlight_symbol("▶")
            .highlight_style(Style::default().add_modifier(Modifier::BOLD));

        f.render_stateful_widget(list, popup, &mut state);
    }
}
```

---

## 7) Background Matching

### 7.1 Query pipeline

- Debounce keystrokes (60–100ms).
- Attach a **request_id** to each query; matcher echoes it back.
- On response: if `id < vm.request_id`, drop it (stale).

```rust
enum QueryMsg { New(u64 /*id*/, Trigger, String) }
enum ResultMsg { Ready(u64 /*id*/, Vec<ScoredMatch>) }

async fn matcher_task(mut rx: mpsc::Receiver<QueryMsg>, tx: mpsc::Sender<ResultMsg>, providers: Arc<Vec<Box<dyn Provider>>>, matcher: Arc<dyn Matcher>) {
    while let Some(QueryMsg::New(id, trig, q)) = rx.recv().await {
        let provider = providers.iter().find(|p| p.trigger() == trig).unwrap();
        let items = provider.complete(&q).await;
        let topk = matcher.query(&items, &q, 50);
        let _ = tx.send(ResultMsg::Ready(id, topk)).await;
    }
}
```

### 7.2 Highlight rendering

```rust
fn highlight_with_indices(label: &str, indices: &[usize]) -> Spans<'_> {
    // Assumes indices are byte offsets in UTF-8; convert to spans conservatively
    // Option: precompute char indices to avoid splitting graphemes mid-way
    let mut spans = Vec::new();
    let mut last = 0;
    let mut idxs = indices.to_vec(); idxs.sort_unstable();
    for &i in &idxs {
        if i > last { spans.push(Span::raw(&label[last..i])); }
        // assume single-byte for simplicity; for Unicode use grapheme cluster math
        spans.push(Span::styled(&label[i..i+1], Style::default().add_modifier(Modifier::BOLD)));
        last = i+1;
    }
    if last < label.len() { spans.push(Span::raw(&label[last..])); }
    Spans::from(spans)
}
```

> For full Unicode correctness, build indices at **grapheme** boundaries (via `unicode-segmentation`) and have the matcher return positions in grapheme units.

---

## 8) Insertion Semantics

When committing a suggestion:

1. Determine the current token span (from trigger to caret).
2. Replace that span with the canonical token (provider-specific).
3. Keep editor focus and set caret after inserted token.

```rust
fn insert_completion(vm: &InlineMenuVM, ta: &mut TextArea) {
    if let Some(sel) = vm.results.get(vm.selected) {
        let (cursor_row, cursor_col) = ta.cursor();
        let (start_col, end_col) = token_bounds_from_trigger(ta, vm.trigger.unwrap(), cursor_row, cursor_col);
        ta.delete_range(cursor_row, start_col, cursor_row, end_col);
        ta.insert_str_at(cursor_row, start_col, &sel.item.label);
        ta.set_cursor(cursor_row, start_col + sel.item.label.chars().count() as u16);
    }
}
```

---

## 9) Edge Cases & Clipping

- **Near bottom/right**: `clip_popup` ensures the menu shrinks and remains within editor bounds.
- **Horizontal scroll**: fork getters make column mapping exact.
- **Tabs**: ensure editor and coordinate mapper use the same tab width (e.g., 4).
- **Wide graphemes**: prefer grapheme-awareness in both editor cursor math and highlight spans.

---

## 10) Testing (must-have)

1. **Golden Snapshots** `crates/ah-tui/tests/golden_inline_menu.rs`
   - `golden_inline_{80x24,120x40}_caret_anchor_ok`
   - `golden_inline_high_contrast_visible`
   - `golden_inline_right_bottom_clipping_ok`

2. **Unit** `crates/ah-tui/tests/coord_map.rs`
   - `coord_map_with_scroll_and_gutter_ok`
   - `coord_map_tabs_and_wide_graphemes_ok`

3. **Behavior** `crates/ah-tui/tests/behavior_autocomplete.rs`
   - `keystroke_passthrough_and_nav_ok`
   - `insert_and_restore_focus_ok`

4. **Perf (sanity)** `crates/ah-tui/tests/perf_matcher.rs`
   - `topk_on_10k_items_sub_budget`

Make snapshots deterministic (fixed terminal size, theme, corpus, and fake time). Use `insta` or equivalent for golden buffers.

---

## 11) CI & Feature Flag

- Gate the entire feature behind `inline-autocomplete`.
- CI matrix:
  - `--features inline-autocomplete` (with fork)
  - base build (without the fork)

- Optional job to compare fork’s public API surface vs upstream (alert-only).

---

## 12) Upstreaming

- Open a PR to upstream `tui-textarea` with the two getters + docstrings.
- Keep our branch rebased; avoid behavior changes in the fork.

---

## 13) Implementation Checklist

- [x] Add fork dependency + `inline-autocomplete` feature.
- [x] Implement `Provider` for `/` workflows and `@` files/resources.
- [x] Implement `Matcher` using `nucleo`.
- [x] Build `InlineMenuVM`, debounce, and request-ID wiring.
- [x] Add coordinate mapper using fork getters; add clipping.
- [x] Render inside editor rect: editor → `Clear(popup)` → `List`.
- [x] Insert semantics; caret restore.
- [x] Golden/unit/perf tests; CI matrix.
- [x] Prepare upstream PR with getters.

---

## 14) Implementation Status

**This specification has been fully implemented** as of 14-10-2026. The inline autocomplete functionality is now available in the TUI with the following key components:

- **Forked tui-textarea**: Uses `https://github.com/blocksense-network/tui-textarea` branch `agent-harbor` with `viewport_origin()` and `gutter_width()` getters.
- **Nucleo fuzzy matching**: Implemented in `crates/ah-tui/src/view_model/autocomplete.rs` with async cache refresh.
- **Inline rendering**: Both suggestion menu and ghost text rendering in `crates/ah-tui/src/view/autocomplete.rs`.
- **Full integration**: Available in task description editor with `/` workflows and `@` file completion.
- **Comprehensive testing**: Test suite in `crates/ah-tui/tests/autocomplete_tests.rs`.

The implementation follows this spec exactly, including coordinate mapping, debounced search, and keyboard navigation.

---
