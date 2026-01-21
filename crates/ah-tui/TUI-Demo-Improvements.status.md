# TUI Demo Improvements - Status Document

**Created**: 2026-01-21
**Goal**: Improve TUI presentation for demo recording

---

## Overview

This document outlines the changes needed to make the TUI more user-friendly and suitable for a demo recording. The changes focus on improving task card presentation, time display, and adding a "Keep" button feature.

---

## 1. Task Title More User-Friendly

### Checklist

- [x] Update `format_title_from_execution()` in `dashboard_model.rs` to use task description
- [x] Update `format_title_from_execution()` in `agents_selector_model.rs` (duplicate function)
- [x] Handle truncation to ~50 chars with ellipsis
- [x] Add fallback to repo/branch when no description available
- [x] Add unit tests for `format_title_from_execution()`
- [x] Verify title box width calculations still work with new titles

### Current State

- **Location**: [view_model/dashboard_model.rs](src/view_model/dashboard_model.rs#L6509-L6513)
- The `format_title_from_execution()` function currently generates generic titles like `"Task {task.id}"` (e.g., "Task abc123")
- This is not user-friendly and provides no context about what the task does

### Current Code

```rust
fn format_title_from_execution(task: &TaskExecution) -> String {
    // For executed tasks, we might want to generate a title from the repository/branch
    // or use some other logic. For now, use a generic title.
    format!("Task {}", task.id)
}
```

### Required Changes

1. **Use task description as title** - Extract a meaningful title from `task.description` if available
2. **Truncate intelligently** - First line or first N characters of the description
3. **Fallback strategy** - If no description, use repository name + branch + action hint
4. **Character limit** - Limit to ~50-60 chars for clean display in the title box

### Proposed Implementation

```rust
fn format_title_from_execution(task: &TaskExecution) -> String {
    // Try to use the task description as the title
    if let Some(description) = &task.description {
        let clean = description.trim();
        // Take first line only
        let first_line = clean.lines().next().unwrap_or(clean);
        // Truncate to reasonable length for title box
        if first_line.len() > 50 {
            format!("{}...", &first_line[..47])
        } else {
            first_line.to_string()
        }
    } else {
        // Fallback: use repo/branch info
        format!("{}/{}", task.repository, task.branch)
    }
}
```

### Files to Modify

- [src/view_model/dashboard_model.rs](src/view_model/dashboard_model.rs) - `format_title_from_execution()`
- [src/view_model/agents_selector_model.rs](src/view_model/agents_selector_model.rs) - duplicate function exists here

---

## 2. Replace Timestamp with "Time Since Creation"

### Checklist

- [x] Add `format_relative_time()` helper function
- [x] Add `created_at: Instant` field to `TaskExecutionViewModel` struct
- [x] Update `TaskMetadataViewModel.timestamp` to store relative time string
- [x] Update `create_task_card_from_execution()` in `dashboard_model.rs` to compute relative time
- [x] Update `create_task_card_from_execution()` in `agents_selector_model.rs` (duplicate)
- [x] Add periodic refresh mechanism to update relative time during card lifecycle
- [x] Add unit tests for `format_relative_time()` covering all time ranges
- [x] Verify display in active, completed, and merged task cards

### Current State

- **Location**: [view_model/task_execution.rs](src/view_model/task_execution.rs#L54-L62)
- `TaskMetadataViewModel.timestamp` is a `String` containing a formatted timestamp (e.g., "2026-01-21 15:30:00")
- This timestamp is displayed in task cards in multiple places:
  - Active task cards: [dashboard_view.rs#L1003](src/view/dashboard_view.rs#L1003)
  - Completed task cards: [dashboard_view.rs#L1124](src/view/dashboard_view.rs#L1124)
  - Other card types: [dashboard_view.rs#L1441](src/view/dashboard_view.rs#L1441)

### Current Code Structure

```rust
pub struct TaskMetadataViewModel {
    pub repository: String,
    pub branch: String,
    pub models: Vec<AgentChoice>,
    pub state: TaskState,
    pub timestamp: String,  // <-- This is the field to change
    pub delivery_indicators: String,
}
```

### Required Changes

1. **Rename field** - `timestamp` → `time_since_creation` (or keep name but change content)
2. **Store creation time** - Add `created_at: std::time::Instant` or use existing task creation time
3. **Format as relative time** - Display as "5m ago", "1h 23m ago", "2d ago", etc.
4. **Update dynamically** - Refresh the display periodically (already have `needs_redraw` mechanism)

### Proposed Implementation

Add a helper function for relative time formatting:

```rust
/// Format a duration as a human-readable relative time string
fn format_relative_time(duration: std::time::Duration) -> String {
    let secs = duration.as_secs();
    if secs < 60 {
        format!("{}s ago", secs)
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        if mins > 0 {
            format!("{}h {}m ago", hours, mins)
        } else {
            format!("{}h ago", hours)
        }
    } else {
        let days = secs / 86400;
        format!("{}d ago", days)
    }
}
```

### Files to Modify

- [src/view_model/task_execution.rs](src/view_model/task_execution.rs) - Add `created_at` field, update struct
- [src/view_model/dashboard_model.rs](src/view_model/dashboard_model.rs) - `create_task_card_from_execution()` around line 6273
- [src/view/dashboard_view.rs](src/view/dashboard_view.rs) - Update rendering to compute relative time at render time

---

## 3. Shorten Repository/Project Path Display

### Checklist

- [x] Add `shorten_repository_path()` helper function
- [x] Handle GitHub URLs (<https://github.com/user/repo> → repo)
- [x] Handle file paths (/home/user/projects/repo → repo)
- [x] Handle trailing slashes and `.git` suffix
- [x] Update `create_task_card_from_execution()` in `dashboard_model.rs` to use shortened path
- [x] Update `create_task_card_from_execution()` in `agents_selector_model.rs` (duplicate)
- [x] Add unit tests for `shorten_repository_path()` with various path formats
- [x] Verify display in task card metadata line

### Current State

- **Location**: [view_model/dashboard_model.rs](src/view_model/dashboard_model.rs#L6274-L6275)
- Repository paths are stored and displayed as full paths (e.g., `/home/user/projects/my-awesome-project`)
- This takes up valuable screen space and is hard to read

### Current Code

```rust
let metadata = TaskMetadataViewModel {
    repository: task.repository.clone(),  // Full path stored here
    branch: task.branch.clone(),
    ...
};
```

### Required Changes

1. **Extract project name** - Show only the last component of the path (e.g., `my-awesome-project`)
2. **Handle edge cases** - URLs (github.com/user/repo), relative paths, trailing slashes
3. **Tooltip support** (optional) - Show full path on hover if needed later

### Proposed Implementation

```rust
/// Extract a short display name from a repository path
fn shorten_repository_path(full_path: &str) -> String {
    // Handle GitHub URLs: "https://github.com/user/repo" -> "repo"
    // Handle file paths: "/home/user/projects/repo" -> "repo"
    // Handle trailing slashes
    let trimmed = full_path.trim_end_matches('/');

    // Try to get the last path component
    if let Some(last_component) = trimmed.rsplit('/').next() {
        // Handle ".git" suffix
        let name = last_component.trim_end_matches(".git");
        if !name.is_empty() {
            return name.to_string();
        }
    }

    // Fallback to the original (shouldn't happen normally)
    full_path.to_string()
}
```

### Files to Modify

- [src/view_model/dashboard_model.rs](src/view_model/dashboard_model.rs) - Add helper, use in `create_task_card_from_execution()`
- [src/view_model/agents_selector_model.rs](src/view_model/agents_selector_model.rs) - Same change in duplicate location

---

## 4. Add "Keep" Button to Task Cards

### Checklist

#### 4.1 Button UI

- [ ] Add `keep_button: Option<Rect>` to `TaskCardButtons` struct in `dashboard_view.rs`
- [ ] Add `KeepButton` variant to `TaskExecutionFocusState` enum in `task_execution.rs`
- [ ] Add Keep button rendering in `render_task_card()` function
- [ ] Style button with primary color, highlight on focus
- [ ] Register Keep button hit area in hit registry

#### 4.2 Basic "Keep" Behavior

- [ ] Add `KeepTask(usize)` variant to `MouseAction` enum
- [ ] Add keyboard shortcut for Keep action (e.g., `k` when card focused)
- [ ] Implement `handle_keep_task()` handler in `dashboard_model.rs`
- [ ] Remove all other task cards when Keep is triggered
- [ ] Update focus to the kept card
- [ ] Mark `needs_redraw` after keeping

#### 4.3 Bonus: PR Creation

- [ ] Research PR creation workflow in `ah-workflows` crate
- [ ] Add `pending_pr_creation: Option<String>` state to track in-progress PR
- [ ] Trigger PR creation when Keep button is clicked
- [ ] Show spinner/progress indicator during PR creation
- [ ] Update delivery indicators (⇄) when PR is created
- [ ] Handle PR creation errors gracefully

### Current State

- Task cards currently have **Copy** and **Stop** buttons for active tasks
- **Location**: [view/dashboard_view.rs](src/view/dashboard_view.rs#L763-L894)
- No mechanism exists to "keep" one card while removing others
- No PR creation functionality tied to buttons

### Current Button Structure

```rust
// From render_task_card() around line 800-890
// Copy button box (3 lines)
let copy_label = " Copy ";
// Stop button box (3 lines)
let stop_label = " Stop ";
```

### Required Changes

#### 4.1 Add "Keep" Button UI

1. **Add button rendering** - New button alongside Copy/Stop in the title bar
2. **Register hit area** - Add to `TaskCardButtons` struct and hit registry
3. **Add focus state** - Extend `TaskExecutionFocusState` enum
4. **Style the button** - Use primary color, highlight on focus

#### 4.2 Implement "Keep" Behavior

1. **Define new message/action** - `MouseAction::KeepTask(usize)`
2. **Handle the action** - Remove all other task cards, keep only the selected one
3. **Update focus** - Move focus to the kept card

#### 4.3 Bonus: Create PR on Keep

1. **Trigger PR creation workflow** - Call into `ah-workflows` or `ah-client-api`
2. **Show progress indicator** - While PR is being created
3. **Update delivery indicators** - Show ⇄ when PR is created

### Proposed Changes to Structures

```rust
// In view/dashboard_view.rs - add to TaskCardButtons
#[derive(Debug, Default)]
struct TaskCardButtons {
    pub copy_button: Option<Rect>,
    pub stop_button: Option<Rect>,
    pub keep_button: Option<Rect>,  // NEW
}

// In view_model/task_execution.rs - extend focus state
pub enum TaskExecutionFocusState {
    None,
    StopButton,
    CopyButton,
    KeepButton,  // NEW
}

// In view/hit_test.rs or view_model/mod.rs - add action
pub enum MouseAction {
    // ... existing actions ...
    KeepTask(usize),  // NEW - index of task to keep
}
```

### Proposed "Keep" Handler Logic

```rust
fn handle_keep_task(&mut self, task_index: usize) {
    // 1. Get the task card to keep
    if task_index >= self.task_cards.len() {
        return;
    }

    // 2. Keep only this task card, remove all others
    let kept_card = self.task_cards.remove(task_index);
    self.task_cards.clear();
    self.task_cards.push(kept_card);

    // 3. Update focus to the kept card
    self.focus_element = DashboardFocusState::ExistingTask(0);
    self.needs_redraw = true;

    // 4. (Bonus) Trigger PR creation
    // This would need async handling via message passing
    // self.pending_pr_creation = Some(task_id);
}
```

### Files to Modify

- [src/view/dashboard_view.rs](src/view/dashboard_view.rs) - Add Keep button rendering
- [src/view_model/task_execution.rs](src/view_model/task_execution.rs) - Add `KeepButton` focus state
- [src/view_model/dashboard_model.rs](src/view_model/dashboard_model.rs) - Add `KeepTask` action handling
- [src/view/hit_test.rs](src/view/hit_test.rs) - Add `KeepTask` mouse action
- [src/view_model/mod.rs](src/view_model/mod.rs) - Export new types

---

## Implementation Priority

| Priority | Feature                   | Complexity | Impact |
| -------- | ------------------------- | ---------- | ------ |
| 1        | User-friendly task title  | Low        | High   |
| 2        | Shorten repository path   | Low        | Medium |
| 3        | Time since creation       | Medium     | Medium |
| 4        | Keep button (basic)       | Medium     | High   |
| 5        | Keep button (PR creation) | High       | High   |

---

## Testing Considerations

1. **Unit tests for helper functions**:
   - `format_title_from_execution()` with various description formats
   - `shorten_repository_path()` with URLs, paths, edge cases
   - `format_relative_time()` for all time ranges

2. **Visual testing**:
   - Verify title box width calculations still work
   - Check button alignment with new Keep button
   - Test relative time updates during card lifecycle

3. **Integration tests**:
   - Verify Keep button removes correct cards
   - Test PR creation flow (if implemented)

---

## Verification Criteria

- [ ] Task cards display meaningful titles based on task description
- [ ] Repository shows only project name, not full path
- [ ] Time displayed as "Xm ago" or "Xh Ym ago" format
- [ ] Keep button visible on active task cards
- [ ] Clicking Keep removes all other task cards
- [ ] (Bonus) Keep button triggers PR creation workflow

---

## Notes

- The TUI uses MVVM architecture - ensure changes maintain separation:
  - **Model**: Domain data (TaskExecution, DraftTask)
  - **ViewModel**: Presentation logic (TaskExecutionViewModel, formatting)
  - **View**: Pure rendering (dashboard_view.rs)

- There is code duplication between `dashboard_model.rs` and `agents_selector_model.rs` - changes need to be made in both files

- The relative time feature will require periodic refresh - consider adding this to the existing thought cycling timer mechanism
