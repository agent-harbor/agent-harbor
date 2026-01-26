# Plan: Consolidate `ah-repo` into `ah-repo-providers`

## Objective

Remove the `ah-repo` crate and consolidate all VCS functionality into `ah-repo-providers`, creating a single crate that handles both low-level VCS operations and high-level repository discovery.

## ⚠️ BLOCKING ISSUE: Circular Dependencies

**Direct consolidation is NOT possible with the current architecture.**

### The Problem

A circular dependency exists between these three crates:

```
ah-repo-providers → ah-core → ah-repo
       ↑                         │
       └─────────────────────────┘
```

Specifically:

1. `ah-repo-providers` depends on `ah-core` (for `RepositoryProvider` trait, `RepositoryInfo`, `RepositoryState`)
2. `ah-core/src/repository.rs` uses `VcsRepo` from `ah-repo` for its VCS cache in `RepositoryRegistry`
3. If we move `VcsRepo` to `ah-repo-providers`, `ah-core` would need to depend on `ah-repo-providers`
4. This creates a cycle: `ah-repo-providers` → `ah-core` → `ah-repo-providers`

### Current State

#### `ah-repo` (cannot be removed without restructuring)

- **Location**: `crates/ah-repo/`
- **Exports**:
  - `VcsRepo` - Core VCS repository abstraction for Git/Hg/Bzr/Fossil operations
  - `VcsType` - Enum for VCS type detection
  - `VcsError`, `VcsResult` - Error types
  - `test_helpers` - Test utilities for creating mock repositories
  - `FileStream` - Streaming interface for file content
- **Used by**: ah-core (blocking!), ah-cli, ah-tui, ah-rest-server, ah-agents, ah-workflows, ah-fs-snapshots, tests

#### `ah-repo-providers` (current implementation)

- **Location**: `crates/ah-repo-providers/`
- **Exports**:
  - `LocalProvider` - Filesystem repository discovery
  - Re-exports from `ah-repo`: `VcsRepo`, `VcsType`, `VcsError`, `VcsResult`, `FileStream`, `test_helpers`
  - Re-exports from `ah-core`: `RepositoryInfo`, `RepositoryProvider`, `RepositoryState`
- **Depends on**: `ah-repo`, `ah-core`

---

## Alternative Approaches

### Option A: Keep `ah-repo` as Minimal Types Crate (RECOMMENDED)

Keep the current architecture where `ah-repo` provides the low-level VCS types that don't depend on higher-level abstractions. This is the simplest solution.

**Pros:**

- No changes needed
- Clear separation: `ah-repo` = VCS operations, `ah-repo-providers` = discovery
- `ah-repo-providers` can re-export `ah-repo` types for convenience

**Cons:**

- Two crates instead of one
- Original goal of consolidation not achieved

**Status:** This is the current implementation. `ah-repo-providers` re-exports all `ah-repo` types.

---

### Option B: Create New `ah-repo-types` Crate

Extract just the type definitions (`VcsType`, `VcsError`, `VcsResult`) to a new minimal crate that has no dependencies on `ah-core`.

```
ah-repo-types (new, minimal, no dependencies)
    │
    ├── VcsType
    ├── VcsError
    └── VcsResult

ah-repo (depends on ah-repo-types)
    │
    ├── VcsRepo (implementation)
    └── Re-exports from ah-repo-types

ah-core (depends on ah-repo-types, NOT ah-repo)
    │
    └── Uses VcsType for type identification

ah-repo-providers (depends on ah-repo, ah-core)
    │
    ├── LocalProvider
    └── Re-exports everything
```

**Pros:**

- Breaks the cycle cleanly
- `ah-core` only needs the types, not the implementation
- Future-proof: types crate can be versioned independently

**Cons:**

- Adds a third crate
- More complex dependency graph
- Requires changes to both `ah-repo` and `ah-core`

**Migration Steps:**

1. Create `crates/ah-repo-types/` with `VcsType`, `VcsError`, `VcsResult`
2. Update `ah-repo` to depend on and re-export `ah-repo-types`
3. Update `ah-core/repository.rs` to use `ah-repo-types` instead of `ah-repo`
4. `ah-repo-providers` remains unchanged (re-exports from `ah-repo`)

---

### Option C: Restructure `ah-core` to Remove VCS Dependency

The `RepositoryRegistry` in `ah-core` caches `VcsRepo` instances. This could be redesigned to:

1. Use a trait object or generic parameter instead of concrete `VcsRepo`
2. Move the VCS caching out of `ah-core` entirely
3. Use `PathBuf` as keys and let callers create `VcsRepo` on demand

**Pros:**

- Enables full consolidation into `ah-repo-providers`
- Cleaner architecture with less coupling

**Cons:**

- Significant refactoring required
- May impact performance (no VCS caching)
- Higher risk of regressions

**Migration Steps:**

1. Analyze all usages of `vcs_cache` in `RepositoryRegistry`
2. Design new caching strategy or remove caching
3. Update `ah-core` to not depend on `VcsRepo`
4. Move `VcsRepo` to `ah-repo-providers`
5. Update all dependent crates

---

## Recommendation

**Use Option A (current state) for now.**

The current architecture where `ah-repo-providers` re-exports `ah-repo` types provides a clean API for consumers while maintaining the separation needed to avoid circular dependencies.

If the crate proliferation becomes a concern in the future, Option B provides a clean path forward without requiring significant refactoring.

## Current Implementation Status

✅ `ah-repo-providers` now re-exports all VCS types from `ah-repo`:

- `VcsRepo`, `VcsType`, `VcsError`, `VcsResult`, `FileStream`, `test_helpers`

✅ `ah-repo-providers` also re-exports core types from `ah-core`:

- `RepositoryInfo`, `RepositoryProvider`, `RepositoryState`

✅ Consumers can use `ah-repo-providers` as a single dependency for all repository operations:

```rust
use ah_repo_providers::{
    // VCS operations
    VcsRepo, VcsType, VcsError,
    // Repository discovery
    LocalProvider, RepositoryProvider, RepositoryInfo,
};
```

---

## References

- `crates/ah-repo/src/lib.rs` - Current ah-repo exports
- `crates/ah-repo-providers/src/lib.rs` - Current ah-repo-providers exports
- `crates/ah-core/src/repository.rs` - Uses VcsRepo (blocking dependency)
- `specs/Multi-Repository-Support.md` - Multi-repo support specification
