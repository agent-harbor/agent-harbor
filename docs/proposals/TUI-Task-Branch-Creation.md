# TUI Task Branch Creation - Design & Implementation

## Status: Implemented

This document describes the extension to workspace preparation functionality that
automatically creates a git branch named after the Task ID when launching a task
from the TUI. This ensures that each task works on an isolated branch from the
start, enabling easier PR creation and task tracking.

## Implementation Summary

The recommended hybrid approach (Option A + D) has been implemented:

### Changes Made

1. **Extended `WorkspacePrepareOutput`** ([ah-domain-types/src/fs_snapshots.rs](../../crates/ah-domain-types/src/fs_snapshots.rs))
   - Added `task_branch: Option<String>` field to capture the created branch name
   - Uses `#[serde(skip_serializing_if = "Option::is_none")]` for backward compatibility

2. **Added `--task-id` flag to workspace prepare** ([ah-cli/src/agent/workspace.rs](../../crates/ah-cli/src/agent/workspace.rs))
   - New `--task-id <TASK_ID>` CLI argument
   - Added `ensure_task_branch()` helper function that:
     - Checks if the branch already exists
     - Creates and checkouts new branch if it doesn't exist
     - Checkouts existing branch if it does
   - Branch creation happens after workspace preparation, before output

3. **Updated LocalTaskManager** ([ah-core/src/local_task_manager.rs](../../crates/ah-core/src/local_task_manager.rs))
   - Passes `--task-id` to workspace prepare command when task_id is non-empty
   - Logs the task_branch in the success message

4. **Added AgentTasks integration** ([ah-core/src/agent_tasks.rs](../../crates/ah-core/src/agent_tasks.rs))
   - New `create_task_branch()` method that:
     - Creates and checkouts a branch with the task_id as name
     - Optionally records the initial task content
     - Returns whether a new branch was created or an existing one checked out

### New Flow

```
TUI Dashboard (launch_task with task_id)
    ↓
LocalTaskManager::launch_task(params)
    ↓
[If mode != InPlace]
    ↓
ah agent workspace prepare --task-id <task_id>
    ↓
ensure_task_branch() - creates/checkouts git branch  ← NEW
    ↓
WorkspacePrepareOutput (includes task_branch)
    ↓
Agent launched in exec_path on task_id branch
```

### Usage

```bash
# Prepare workspace with task branch
ah agent workspace prepare --task-id my-task-123 --json

# Output includes task_branch field:
# {"exec_path":"/path/to/workspace","working_copy":"worktree","provider":"git","cleanup_token":"...", "task_branch":"my-task-123"}
```

## Current Architecture Summary

### Working Copy Modes

The system supports four working copy modes (defined in [ah-domain-types/src/fs_snapshots.rs](../../crates/ah-domain-types/src/fs_snapshots.rs)):

1. **`Auto`** - Auto-detect the best working copy mode
2. **`CowOverlay`** - Copy-on-Write overlay for path stability (ZFS/Btrfs/AgentHarborFS)
3. **`Worktree`** - Separate git worktree directory (isolated)
4. **`InPlace`** - Execute directly in the original working copy (no isolation)

### Snapshot Providers

Providers implement `FsSnapshotProvider` trait (see [ah-fs-snapshots-traits/src/lib.rs](../../crates/ah-fs-snapshots-traits/src/lib.rs)):

- **ZFS** - Uses clones from snapshots with CoW semantics
- **Btrfs** - Uses subvolume snapshots with CoW semantics
- **AgentHarborFS** - User-space FUSE/interpose filesystem with per-process branches
- **Git** - Uses worktrees and shadow commits for isolation

### Current Task Launch Flow

```
TUI Dashboard (launch_task)
    ↓
TaskLaunchParams (with task_id)
    ↓
LocalTaskManager::launch_task()
    ↓
[If mode != InPlace]
    ↓
ah agent workspace prepare (subprocess)
    ↓
WorkspacePrepareOutput { exec_path, working_copy, provider, cleanup_token }
    ↓
Agent launched in exec_path
```

Key files:

- [ah-tui/src/view_model/dashboard_model.rs#L1240-L1420](../../crates/ah-tui/src/view_model/dashboard_model.rs#L1240-L1420) - TUI launch_task
- [ah-core/src/local_task_manager.rs#L431-L560](../../crates/ah-core/src/local_task_manager.rs#L431-L560) - Workspace preparation call
- [ah-cli/src/agent/workspace.rs](../../crates/ah-cli/src/agent/workspace.rs) - Workspace prepare command

### Existing Branch Creation (PR Creation)

The PR creation module already implements task ID-based branch creation in [ah-tui/src/view_model/pr_creation.rs](../../crates/ah-tui/src/view_model/pr_creation.rs):

```rust
async fn create_branch(working_dir: &Path, branch_name: &str) -> Result<(), PrCreationError> {
    let output = Command::new("git")
        .args(["checkout", "-b", branch_name])
        .current_dir(working_dir)
        .output()
        .await
        // ...
}
```

However, this happens **after** the task completes when the user clicks "Keep".

## Proposed Solution

### Option A: Post-Workspace-Preparation Step (Recommended)

**Add branch creation as a step after workspace preparation, before agent launch.**

This is your suggested approach and aligns well with the existing architecture.

#### Implementation Points

1. **Extend `WorkspacePrepareOutput` to include branch information:**

```rust
// In ah-domain-types/src/fs_snapshots.rs
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspacePrepareOutput {
    pub exec_path: std::path::PathBuf,
    pub working_copy: String,
    pub provider: String,
    pub cleanup_token: Option<String>,
    /// The git branch created for this workspace (if task_id was provided)
    pub task_branch: Option<String>,
}
```

2. **Add `--task-id` flag to `ah agent workspace prepare`:**

```rust
// In ah-cli/src/agent/workspace.rs
#[derive(Args, Clone)]
pub struct WorkspacePrepareArgs {
    #[arg(long, value_enum, default_value = "auto")]
    pub working_copy: WorkingCopyMode,

    #[arg(long, value_enum, default_value = "auto")]
    pub fs_snapshots: FsSnapshotsType,

    #[arg(long)]
    pub cwd: Option<PathBuf>,

    #[arg(long)]
    pub json: bool,

    /// Task ID to use as branch name (creates/checks out branch in prepared workspace)
    #[arg(long)]
    pub task_id: Option<String>,
}
```

3. **Add branch creation logic in `WorkspacePrepareArgs::run()`:**

```rust
// After workspace is prepared, before output
if let Some(task_id) = &self.task_id {
    create_or_checkout_task_branch(&workspace.exec_path, task_id)?;
    task_branch = Some(task_id.clone());
}
```

4. **Update `LocalTaskManager::launch_task()` to pass task_id:**

```rust
// In ah-core/src/local_task_manager.rs around line 480
let mut cmd_args = vec![
    ah_path.clone(),
    "agent".to_string(),
    "workspace".to_string(),
    "prepare".to_string(),
    "--json".to_string(),
    "--working-copy".to_string(),
    working_copy_arg.to_string(),
    "--cwd".to_string(),
    starting_dir.to_string_lossy().to_string(),
];

// Add task_id for branch creation
let task_id = params.task_id();
cmd_args.push("--task-id".to_string());
cmd_args.push(task_id.to_string());
```

#### Advantages

- Clean separation: workspace preparation is enhanced with an optional step
- The branch exists from the moment the agent starts
- Works with all working copy modes
- Minimal changes to existing flow
- Task ID already flows through `TaskLaunchParams`

#### Considerations

- For `Worktree` mode, the Git provider already creates worktrees - need to coordinate branch naming
- For `CowOverlay` mode with AgentHarborFS, the branch is an AgentHarborFS branch, not a git branch - need both

---

### Option B: Integrate into Provider's `prepare_writable_workspace`

**Extend the `FsSnapshotProvider` trait to accept an optional task_id for branch naming.**

#### Implementation Points

1. **Add method to trait:**

```rust
// In ah-fs-snapshots-traits/src/lib.rs
pub trait FsSnapshotProvider: Send + Sync {
    // ... existing methods ...

    /// Prepare workspace with a specific task ID that will be used for branch naming
    fn prepare_writable_workspace_for_task(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
        task_id: &str,
    ) -> Result<PreparedWorkspace> {
        // Default: prepare workspace then create git branch
        let workspace = self.prepare_writable_workspace(repo, mode)?;
        create_git_branch(&workspace.exec_path, task_id)?;
        Ok(workspace)
    }
}
```

2. **Override in Git provider** to use task_id as worktree branch name:

```rust
// In ah-fs-snapshots/src/git.rs
fn prepare_writable_workspace_for_task(
    &self,
    repo: &Path,
    mode: WorkingCopyMode,
    task_id: &str,
) -> Result<PreparedWorkspace> {
    match mode {
        WorkingCopyMode::Worktree => {
            // Use task_id as the branch name instead of random ah-worktree-xxx
            let worktree_path = self.worktree_path_for_task(task_id);
            // Create worktree with task_id as branch name
            // ...
        }
        // ...
    }
}
```

#### Advantages

- Provider can optimize branch creation (e.g., Git worktree uses task_id directly)
- Single call handles both workspace + branch
- Provider-specific branch handling (AgentHarborFS, ZFS, etc.)

#### Disadvantages

- Changes to the core trait
- More complex provider implementations
- May conflate two concerns (isolation vs. task tracking)

---

### Option C: Create Branch in TUI Before Launching Task

**Create the branch in the TUI before calling task_manager.launch_task().**

#### Implementation Points

```rust
// In ah-tui/src/view_model/dashboard_model.rs, in launch_task()

// Create branch in the source repository before workspace preparation
if create_task_branch {
    let repo_path = Path::new(&card_repository);
    create_or_checkout_branch(repo_path, &unique_task_id).await?;
}

// Then proceed with task launch
let launch_result = task_manager.launch_task(agent_params).await;
```

#### Advantages

- Branch exists in the source repo immediately
- Clear ownership of branch creation in TUI

#### Disadvantages

- Branch is in source repo, not prepared workspace (may cause issues with CowOverlay)
- Requires async in launch_task flow
- Mixes TUI concerns with git operations

---

### Option D: Enhance AgentTasks to Create Branch

**Use the existing `AgentTasks` struct to handle branch creation with task recording.**

The `AgentTasks::record_initial_task()` method already creates a commit with branch metadata. We could add a method that also creates the branch.

```rust
// In ah-core/src/agent_tasks.rs
impl AgentTasks {
    /// Create a task branch and record the initial task
    pub fn create_task_branch(
        &self,
        task_id: &str,
        task_content: &str,
    ) -> VcsResult<()> {
        // 1. Create and checkout new branch named task_id
        self.repo.create_branch(task_id)?;
        self.repo.checkout_branch(task_id)?;

        // 2. Record the initial task (creates .agents/tasks/... file and commits)
        self.record_initial_task(task_content, task_id, None)?;

        Ok(())
    }
}
```

This would be called after workspace preparation.

---

## Recommended Approach: Option A + D Hybrid

Combine Option A (post-workspace-preparation step) with Option D (AgentTasks integration):

### Flow

```
TUI Dashboard (launch_task with task_id)
    ↓
LocalTaskManager::launch_task(params)
    ↓
[If mode != InPlace]
    ↓
ah agent workspace prepare --task-id <task_id>
    ↓
ensure_task_branch() in the prepared workspace  ← NEW
    ↓
WorkspacePrepareOutput (includes task_branch)
    ↓
Agent launched in exec_path on task_id branch
```

### Implementation Steps

1. **Add `--task-id` to workspace prepare command** ([workspace.rs](../../crates/ah-cli/src/agent/workspace.rs))

2. **Create helper function for branch creation** (new file or in `ah-core`):

```rust
/// Create or checkout a git branch for a task
pub async fn ensure_task_branch(
    working_dir: &Path,
    task_id: &str,
    base_branch: Option<&str>,
) -> Result<(), BranchError> {
    // Check if branch exists
    let exists = check_branch_exists(working_dir, task_id).await?;

    if exists {
        // Checkout existing branch
        checkout_branch(working_dir, task_id).await?;
    } else {
        // Create and checkout new branch
        create_and_checkout_branch(working_dir, task_id, base_branch).await?;
    }

    Ok(())
}
```

3. **Call from workspace prepare** after the workspace is prepared. Workspace prepare is the
   one place that creates the task branch; nothing after it creates the branch again

4. **Update WorkspacePrepareOutput** to include task_branch field

5. **Handle provider-specific cases**:
   - **Git Worktree**: Use task_id as worktree branch name
   - **CowOverlay (ZFS/Btrfs)**: Create git branch in the prepared clone/subvolume
   - **AgentHarborFS**: Create both AgentHarborFS branch (for isolation) and git branch (for task tracking)
   - **InPlace**: No task branch. Workspace prepare is not run, the agent works on the
     checkout's current branch, and no `task_branch` is reported

### Files to Modify

| File                                                                                      | Changes                                             |
| ----------------------------------------------------------------------------------------- | --------------------------------------------------- |
| [ah-domain-types/src/fs_snapshots.rs](../../crates/ah-domain-types/src/fs_snapshots.rs)   | Add `task_branch` field to `WorkspacePrepareOutput` |
| [ah-cli/src/agent/workspace.rs](../../crates/ah-cli/src/agent/workspace.rs)               | Add `--task-id` flag, branch creation logic         |
| [ah-core/src/local_task_manager.rs](../../crates/ah-core/src/local_task_manager.rs)       | Pass `--task-id` to workspace prepare               |
| [ah-tui/src/view_model/pr_creation.rs](../../crates/ah-tui/src/view_model/pr_creation.rs) | Reuse/extract branch creation helpers               |
| [ah-core/src/agent_tasks.rs](../../crates/ah-core/src/agent_tasks.rs)                     | Optional: Add `create_task_branch` method           |

### Edge Cases

1. **Branch already exists**: The launch resumes the task: it checks out the
   existing branch without asking.
2. **Dirty working directory**: The launch fails with a message naming the
   uncommitted changes; nothing is stashed.
3. **Remote branch exists**: Handle push conflicts gracefully
4. **Branch checked out in another worktree**: The Git provider adds its
   worktrees detached, so only an earlier task workspace can hold the branch.
   The launch fails naming that worktree (git's own refusal, passed through)
   and never attaches a second workspace to the branch; the earlier workspace
   is removed, or the task resumed there, before relaunching.
5. **InPlace mode**: No task branch is created, so the user's own checkout never changes branch

## Testing Strategy

1. **Unit tests** for branch creation helpers
2. **Integration tests** with different working copy modes
3. **E2E test**: Launch task from TUI, verify branch exists in prepared workspace
4. **Edge case tests**: Existing branch, dirty workspace, etc.

## Related Links

- [FS-Snapshots-Overview.md](../../specs/FS-Snapshots/FS-Snapshots-Overview.md)
- [Git-Based-Snapshots.md](../../specs/FS-Snapshots/Git-Based-Snapshots.md)
- [PR Creation Module](../../crates/ah-tui/src/view_model/pr_creation.rs)
- [CLI Specification](../../specs/CLI.md)
