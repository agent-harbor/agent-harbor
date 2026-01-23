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

- [x] Add `keep_button: Option<Rect>` to `TaskCardButtons` struct in `dashboard_view.rs`
- [x] Add `KeepButton` variant to `TaskExecutionFocusState` enum in `task_execution.rs`
- [x] Add Keep button rendering in `render_task_card()` function
- [x] Style button with success color (green), highlight on focus
- [x] Register Keep button hit area in hit registry

#### 4.2 Basic "Keep" Behavior

- [x] Add `KeepTask(usize)` variant to `MouseAction` enum
- [x] Add keyboard shortcut for Keep action (`k` when card focused)
- [x] Implement `handle_keep_task()` handler in `dashboard_model.rs`
- [x] Remove all other task cards when Keep is triggered
- [x] Update focus to the kept card
- [x] Mark `needs_redraw` after keeping

#### 4.3 Bonus: PR Creation

- [x] Research PR creation workflow (not in `ah-workflows` - use `gh` CLI directly)
- [x] Add `pending_pr_creation: Option<PendingPrCreation>` state to track in-progress PR
- [x] Create branch with task ID name before PR creation
- [x] Trigger PR creation when Keep button is clicked
- [x] Show status updates in status bar during PR creation
- [x] Update delivery indicators (⇄) when PR is created
- [x] Handle PR creation errors gracefully

#### 4.4 Keep Confirmation Modal

- [x] Create `KeepConfirmationModal` struct with task details
- [x] Design modal layout with task info, branch name, and action buttons
- [x] Add `ModalState::KeepConfirmation` variant
- [x] Show modal when Keep button is clicked (instead of immediate PR creation)
- [x] Display working directory path in modal
- [x] Display branch name that will be created (task ID)
- [x] Explain that a PR will be opened
- [x] Add "Ship It" button (primary action) to confirm and trigger PR creation
- [x] Add "Cancel" button to dismiss modal without action
- [x] Handle keyboard navigation (Tab between buttons, Enter to confirm, Esc to cancel)
- [x] Move PR creation logic to execute after "Ship It" confirmation

#### 4.5 Task Completion with PR Info Display

After the user confirms "Ship It" in the Keep modal, the task card should update to show
that a PR was created and display the PR URL.

- [x] Add `PrInfo` struct to store PR number, URL, and branch name
- [x] Add `pr_info: Option<PrInfo>` field to `TaskExecutionViewModel`
- [x] Update `handle_pr_creation_completed` to:
  - [x] Store PR info in the task card's `pr_info` field
  - [x] Mark task state as `Completed`
  - [x] Change card type to `TaskCardType::Completed`
- [x] Update task card rendering to display PR URL when available:
  - [x] Show "🔗 PR #N: <url>" line below metadata
  - [x] URL is underlined and uses primary color
  - [x] Increase card height when PR info is present

##### Completed Task Card with PR Info

```
╭───────────────────────────────────────────────────────────────────────────────╮
│ ✓ Fix login form validation                                                   │
├───────────────────────────────────────────────────────────────────────────────┤
│ github:owner/repo • main • Claude (x1) • 2m ago • ⇄                           │
│ 🔗 PR #42: https://github.com/owner/repo/pull/42                              │
╰───────────────────────────────────────────────────────────────────────────────╯
```

##### Files Modified

- [src/view_model/task_execution.rs](src/view_model/task_execution.rs) - Add `PrInfo` struct
- [src/view_model/mod.rs](src/view_model/mod.rs) - Export `PrInfo` type
- [src/view_model/agents_selector_model.rs](src/view_model/agents_selector_model.rs) - Update PR completion handler
- [src/view/dashboard_view.rs](src/view/dashboard_view.rs) - Render PR info in completed cards

### Modal Design

```
╭─────────────────────────────────────────────────────────────────────╮
│                        Keep Agent Session?                          │
│                                                                     │
│   You are about to keep this agent session result.                  │
│                                                                     │
│   📦 Repo:                                                          │
│      github:blocksense/agent-harbor                                 │
│                                                                     │
│   📁 Working Directory:                                             │
│      ~/projects/my-project                                          │
│                                                                     │
│   🌿 Branch to Create:                                              │
│      task-abc123                                                    │
│                                                                     │
│   📌 Base Branch:                                                   │
│      main                                                           │
│                                                                     │
│   Pressing 🚀 Ship It will create a Pull Request on GitHub.         │
│                                                                     │
│                   Cancel          🚀 Ship It                        │
│                                                                     │
╰─────────────────────────────────────────────────────────────────────╯
```

### Implementation Details

#### Data Structure

```rust
/// State for the Keep confirmation modal
#[derive(Debug, Clone)]
pub struct KeepConfirmationModalState {
    /// Index of the task card being kept
    pub task_index: usize,
    /// Task ID (will be used as branch name)
    pub task_id: String,
    /// Working directory path
    pub working_dir: PathBuf,
    /// Original branch name (base for PR)
    pub base_branch: String,
    /// Task description (for context)
    pub description: Option<String>,
    /// Currently focused button (0 = Cancel, 1 = Ship It)
    pub focused_button: usize,
}
```

#### Modal Behavior

1. **Opening the Modal**:
   - When user clicks Keep button or presses `k`, show the modal instead of immediately creating PR
   - Extract task info (working_dir, task_id, base_branch, description) to populate modal
   - Focus defaults to "Ship It" button

2. **Navigation**:
   - `Tab` / `Shift+Tab`: Move between Cancel and Ship It buttons
   - `Left` / `Right` arrows: Alternative navigation between buttons
   - `Enter` / `Space`: Activate focused button
   - `Esc`: Close modal (same as Cancel)

3. **Actions**:
   - **Cancel**: Close modal, return to task view, no changes made
   - **Ship It**: Close modal, trigger PR creation workflow (existing logic)

4. **Visual Design**:
   - Modal appears centered over the dashboard
   - Semi-transparent overlay dims background
   - Clear visual hierarchy with section headers
   - "Ship It" button styled with success/primary color (green)
   - "Cancel" button styled with secondary/muted color

### Files to Modify

- [src/view_model/mod.rs](src/view_model/mod.rs) - Add `KeepConfirmationModalState` struct
- [src/view_model/agents_selector_model.rs](src/view_model/agents_selector_model.rs):
  - Add modal state field
  - Modify `handle_keep_task()` to show modal instead of immediate PR creation
  - Add `handle_keep_confirmation()` to process Ship It action
  - Add `handle_keep_cancel()` to dismiss modal
- [src/view/dashboard_view.rs](src/view/dashboard_view.rs) - Add modal rendering
- [src/view_model/dashboard_model.rs](src/view_model/dashboard_model.rs) - Mirror changes for dashboard model

### Current State

- Task cards now have **Copy**, **Keep**, and **Stop** buttons for active tasks
- **Location**: [view/dashboard_view.rs](src/view/dashboard_view.rs#L763-L894)
- Keep button removes all other task cards, focuses on the kept task, and triggers PR creation
- PR creation is implemented via the `gh` CLI in non-interactive mode

### Research Findings

**Note**: The `ah-workflows` crate is NOT for PR creation. It handles dynamic task content expansion
(processing `/command` directives and `@agents-setup` environment variables). PR creation should
use the GitHub CLI (`gh`) directly.

### PR Creation Implementation Plan

#### Step 1: Create Branch with Task ID

Before creating a PR, we need to create and push a branch named after the task ID:

```bash
# In the repository working directory
git checkout -b <task_id>
git push -u origin <task_id>
```

#### Step 2: Create PR with `gh pr create`

Use non-interactive mode with explicit title and body:

```bash
gh pr create \
  --title "<task_description_first_line>" \
  --body "## Summary

<task_description>

---
🤖 Created by Agent Harbor" \
  --head <task_id> \
  --base <original_branch>
```

**Key flags for non-interactive mode:**

- `--title "..."` - PR title (use first line of task description)
- `--body "..."` - PR body/description
- `--head <branch>` - The branch containing changes (task ID branch)
- `--base <branch>` - The branch to merge into (original branch from task)

#### Step 3: Parse PR Number from Output

The `gh pr create` command outputs the PR URL on success:

```
https://github.com/owner/repo/pull/123
```

Parse the PR number from this URL to update `DeliveryStatus::PullRequestCreated`.

### Proposed Implementation

#### Data Structures

```rust
// In dashboard_model.rs or a new pr_creation.rs module

/// State for tracking an in-progress PR creation
#[derive(Debug, Clone)]
pub struct PrCreationState {
    pub task_id: String,
    pub repository_path: PathBuf,
    pub task_branch: String,      // The task ID used as branch name
    pub base_branch: String,      // Original branch to merge into
    pub title: String,            // PR title from task description
    pub description: String,      // Full task description for PR body
    pub status: PrCreationStatus,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PrCreationStatus {
    CreatingBranch,
    PushingBranch,
    CreatingPr,
    Completed { pr_number: u32, pr_url: String },
    Failed { error: String },
}
```

#### Handler Implementation

```rust
/// Trigger PR creation for a kept task
async fn create_pr_for_task(
    task: &TaskExecution,
    working_dir: &Path,
) -> Result<(u32, String), PrCreationError> {
    let task_id = &task.id;
    let base_branch = &task.branch;
    let title = format_pr_title(&task.description);
    let body = format_pr_body(&task.description);

    // Step 1: Create and checkout branch
    let branch_output = tokio::process::Command::new("git")
        .args(["checkout", "-b", task_id])
        .current_dir(working_dir)
        .output()
        .await?;

    if !branch_output.status.success() {
        return Err(PrCreationError::BranchCreationFailed(
            String::from_utf8_lossy(&branch_output.stderr).to_string()
        ));
    }

    // Step 2: Push branch to remote
    let push_output = tokio::process::Command::new("git")
        .args(["push", "-u", "origin", task_id])
        .current_dir(working_dir)
        .output()
        .await?;

    if !push_output.status.success() {
        return Err(PrCreationError::PushFailed(
            String::from_utf8_lossy(&push_output.stderr).to_string()
        ));
    }

    // Step 3: Create PR using gh CLI
    let pr_output = tokio::process::Command::new("gh")
        .args([
            "pr", "create",
            "--title", &title,
            "--body", &body,
            "--head", task_id,
            "--base", base_branch,
        ])
        .current_dir(working_dir)
        .output()
        .await?;

    if !pr_output.status.success() {
        return Err(PrCreationError::GhCommandFailed(
            String::from_utf8_lossy(&pr_output.stderr).to_string()
        ));
    }

    // Step 4: Parse PR URL from output
    let pr_url = String::from_utf8_lossy(&pr_output.stdout).trim().to_string();
    let pr_number = parse_pr_number_from_url(&pr_url)?;

    Ok((pr_number, pr_url))
}

fn parse_pr_number_from_url(url: &str) -> Result<u32, PrCreationError> {
    // URL format: https://github.com/owner/repo/pull/123
    url.rsplit('/')
        .next()
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| PrCreationError::InvalidPrUrl(url.to_string()))
}
```

#### Integration with Keep Button

Modify `handle_keep_task()` to optionally trigger PR creation:

```rust
fn handle_keep_task(&mut self, task_index: usize) {
    // ... existing keep logic ...

    // Trigger async PR creation
    if let Some(working_dir) = &kept_task.working_dir {
        let task = kept_task.clone();
        let working_dir = working_dir.clone();

        // Set pending state for spinner display
        self.pending_pr_creation = Some(task.id.clone());

        tokio::spawn(async move {
            match create_pr_for_task(&task, &working_dir).await {
                Ok((pr_number, pr_url)) => {
                    // Send message back to update delivery status
                    // (requires message channel setup)
                }
                Err(e) => {
                    // Send error message
                }
            }
        });
    }
}
```

### Files to Modify

- [src/view_model/dashboard_model.rs](src/view_model/dashboard_model.rs) - Add PR creation logic to `handle_keep_task()`
- [src/view_model/task_execution.rs](src/view_model/task_execution.rs) - Add `PrCreationState` tracking
- [src/view/dashboard_view.rs](src/view/dashboard_view.rs) - Add spinner rendering during PR creation

### Prerequisites

1. **`gh` CLI must be installed and authenticated** - The GitHub CLI needs to be available in PATH
2. **Repository must have a remote** - `git push` requires a configured remote
3. **User must have push permissions** - Need write access to the repository
4. **Working directory must be available** - `task.working_dir` must be set

### Error Handling

| Error                 | User-Visible Message                                       |
| --------------------- | ---------------------------------------------------------- |
| `gh` not found        | "GitHub CLI not installed. Run `gh auth login` to set up." |
| Not authenticated     | "Not authenticated with GitHub. Run `gh auth login`."      |
| Branch already exists | "Branch already exists. PR may already be created."        |
| Push failed           | "Failed to push branch. Check your permissions."           |
| PR creation failed    | "Failed to create PR: <error details>"                     |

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
| 6        | Keep confirmation modal   | Medium     | High   |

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
   - Verify modal centering and overlay appearance
   - Test modal button focus states

3. **Integration tests**:
   - Verify Keep button removes correct cards
   - Test PR creation flow (if implemented)
   - Test modal keyboard navigation (Tab, Enter, Esc)
   - Test modal Cancel closes without side effects
   - Test modal Ship It triggers PR creation

---

## Verification Criteria

- [x] Task cards display meaningful titles based on task description
- [x] Repository shows only project name, not full path
- [x] Time displayed as "Xm ago" or "Xh Ym ago" format
- [x] Keep button visible on active task cards
- [x] Clicking Keep removes all other task cards
- [ ] Keep button shows confirmation modal before PR creation
- [ ] Modal displays working directory and branch name
- [ ] Modal Cancel button dismisses without action
- [ ] Modal Ship It button triggers PR creation workflow

- There is code duplication between `dashboard_model.rs` and `agents_selector_model.rs` - changes need to be made in both files

- The relative time feature will require periodic refresh - consider adding this to the existing thought cycling timer mechanism
