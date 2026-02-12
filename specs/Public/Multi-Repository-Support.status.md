# Multi-Repository Support Implementation Status

**Last Updated:** 2026-02-03

## Overview

Implementation of multi-repository support for Agent Harbor CLI, including:

- Multi-repo discovery for `get-task` and `get-setup-env` commands
- Jujutsu (jj) VCS support
- Complete test coverage for all VCS types (Git, Jj, Hg, Bzr, Fossil)
- Local `--workspace` mode for repository enumeration

## Tasks

### Specification & Documentation

- [x] **Create Multi-Repository-Support.md specification**
  - Define multi-repo discovery algorithm
  - Document repository enumeration behavior
  - Specify output prefixing format
  - Define workspace configuration format
  - Status: **Complete** - Created specs/Public/Multi-Repository-Support.md

- [x] **Create Multi-Repository-Support.status.md tracking file**
  - Status file created and being maintained
  - Status: Complete

- [x] **Update CLI-Repository-Selection.md with jujutsu**
  - Add Jujutsu to supported VCS list
  - Add `.jj/` as VCS root marker
  - Document jj branch behavior
  - Status: **Complete** - Added Jujutsu to VCS markers and multi-repo section

### VCS Support

- [x] **Add Jujutsu (jj) VCS support to ah-repo crate**
  - Add `Jj` variant to `VcsType` enum
  - Implement `.jj/` directory detection
  - Implement all VCS commands for jj:
    - [x] `current_branch()` - `jj bookmark list --tracked`
    - [x] `start_branch()` - `jj bookmark create`
    - [x] `checkout_branch()` - `jj edit`
    - [x] `commit_file()` - `jj file track` + `jj describe` + `jj new`
    - [x] `push_current_branch()` - `jj git push --remote --bookmark`
    - [x] `working_copy_status()` - `jj status`
    - [x] `branches()` - `jj bookmark list`
    - [x] `default_remote_http_url()` - `jj git remote list`
    - [x] `stream_tracked_files()` - `jj file list`
  - Add tests (pending)
  - Status: **Complete** (implementation done, tests pending)

- [ ] **Add Hg/Bzr/Fossil/Jj VCS tests**
  - Create test helpers for each VCS type
  - Parameterize existing tests
  - Add CI support for VCS tools
  - Status: Not started

### Multi-Repo Implementation

- [x] **Implement multi-repo discovery in ah-cli**
  - Port `discover_repos()` from legacy Ruby
  - Scan subdirectories for VCS markers:
    - `.jj/` for Jujutsu (checked first)
    - `.git/` for Git
    - `.hg/` for Mercurial
    - `.bzr/` for Bazaar
    - `_FOSSIL_` or `.fslckout` for Fossil
  - When not in a repo root, enumerate all subdir repos
  - Execute task processing for each discovered repo
  - Prefix output per repository:
    - `get-task`: Section headers like `=== REPO_NAME ===`
    - `get-setup-env`: Prefix like `REPO_NAME: KEY=VALUE`
  - Handle mixed VCS types gracefully
  - Add `--single-repo` flag to force single mode
  - Status: **Complete** - Implemented in crates/ah-cli/src/task.rs

- [x] **Implement --workspace local multi-repo mode**
  - Support `.ah-workspace.toml` workspace definition
  - Auto-detect workspace roots:
    - `Cargo.toml` with `[workspace]` for Rust
    - `package.json` with workspaces for JS
  - Enumerate member repositories
  - Error handling for single-repo commands (--single-repo and --workspace conflict)
  - Integrate with `CLI-Repository-Selection.md` spec
  - Status: **Complete** - Implemented in crates/ah-cli/src/task.rs

## Implementation Notes

### Jujutsu Command Mapping

| Operation      | Git                         | Jujutsu (jj)                         |
| -------------- | --------------------------- | ------------------------------------ |
| Current branch | `git branch --show-current` | `jj bookmark list --template 'name'` |
| Create branch  | `git checkout -b NAME`      | `jj bookmark create NAME`            |
| Checkout       | `git checkout NAME`         | `jj bookmark set NAME`               |
| Add file       | `git add FILE`              | `jj file track FILE`                 |
| Commit         | `git commit -m MSG`         | `jj describe -m MSG`                 |
| Push           | `git push REMOTE BRANCH`    | `jj git push --remote REMOTE`        |
| Status         | `git status`                | `jj status`                          |
| List files     | `git ls-files`              | `jj file list`                       |

### Multi-Repo Discovery Algorithm

```rust
fn discover_repos(cwd: &Path) -> Vec<(Option<String>, VcsRepo)> {
    // First try current directory
    if let Ok(repo) = VcsRepo::new(cwd) {
        return vec![(None, repo)];
    }

    // Scan subdirectories for VCS roots
    let mut repos = Vec::new();
    for entry in fs::read_dir(cwd)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() { continue; }

        if let Ok(repo) = VcsRepo::new(&path) {
            let name = path.file_name()
                .map(|n| n.to_string_lossy().to_string());
            repos.push((name, repo));
        }
    }
    repos
}
```

### Output Format

**get-task multi-repo:**

```
=== repo-a ===
Task content for repo-a...

=== repo-b ===
Task content for repo-b...
```

**get-setup-env multi-repo:**

```
repo-a: KEY1=value1
repo-a: KEY2=value2
repo-b: KEY1=value1
repo-b: KEY3=value3
```

## Dependencies

- Task 20 (Jujutsu support) blocks Task 21 (multi-repo discovery)
- Task 21 blocks Task 22 (--workspace mode)
- Task 19 (this status file) created first to track all work

## Verification Criteria

- [x] `ah agent get-task` works in directory with multiple repos
- [x] `ah agent get-setup-env` outputs prefixed env vars per repo
- [x] Jujutsu repos are detected and processed correctly (implementation complete, tests pending)
- [ ] All VCS types have passing tests
- [x] `--workspace` flag enumerates workspace members
- [x] `--single-repo` flag forces single-repo mode
- [x] Legacy Ruby multi-repo behavior is matched or improved
