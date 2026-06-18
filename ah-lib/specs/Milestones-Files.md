---
title: Milestone Files Specification
status: Draft
last_updated: 2026-03-17
---

# Milestone Files Specification

## Overview

Milestone files track the implementation progress of Agent Harbor initiatives. They serve as the primary coordination mechanism between AI agents, the Manager Agent, and human reviewers. This specification defines the structure, mandatory properties, update patterns, and linting requirements for milestone files.

Milestone files use **Emacs Org-mode format** (`.milestones.org`) instead of Markdown to enforce stricter structure and enable richer property-based metadata.

## Goals

- Provide a machine-parseable format for tracking implementation progress
- Enable automated verification of cited test names and file paths
- Establish clear patterns for agent session workflows
- Support the [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) orchestration
- Eliminate superfluous sections through strict linting

## File Naming and Location

- Milestone files use the extension `.milestones.org`
- They are placed in `specs/Public/` or subdirectories alongside related specification files
- Naming convention: `<InitiativeName>.milestones.org` (e.g., `MVP.milestones.org`, `TUI.milestones.org`)

## Property Syntax

**IMPORTANT:** All properties MUST use the `:PROPERTIES:` drawer block syntax, not the single-line `#+PROPERTY:` syntax. This ensures consistent, machine-parseable structure and improves readability.

**Correct (required):**

```org
* Document
  :PROPERTIES:
  :next_steps: Implement feature X; fix test Y
  :last_updated: 2025-12-15
  :current_milestone: M1
  :END:
```

**Incorrect (will fail linting):**

```org
#+PROPERTY: next_steps Implement feature X
#+PROPERTY: last_updated 2025-12-15
```

The linter enforces this requirement and will reject files using the single-line property syntax.

## Document Structure

Milestone files have a strict structure with **exactly these sections** in order:

```org
#+TITLE: <Initiative Name> Milestones

* Document
  :PROPERTIES:
  :next_steps: <current next steps - MANDATORY>
  :last_updated: <date YYYY-MM-DD>
  :current_milestone: <milestone ID>
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: <broad goals>
  :related_specs: <links to related specification files>
  :END:

  Brief context and scope of the initiative.

* Milestones

** M0: <Milestone Name>
   :PROPERTIES:
   :status: planned|in_progress|partially_completed|completed|blocked
   :depends_on:
   :END:

*** Deliverables
    - [ ] Deliverable 1
    - [ ] Deliverable 2

*** Verification
    - test_name: <greppable_test_name>
      description: <what the test verifies>
      status: pending|passing|failing

*** Implementation Details
    (Populated when milestone work begins)

*** Key Source Files
    - path/to/file.rs - Description of what this file does

*** Outstanding Tasks
    - [ ] Task 1
    - [ ] Task 2

** M1: <Next Milestone>
   ...
```

## Mandatory Properties

### Document-Level Properties

Document-level properties are placed in a `* Document` section at the top of the file (after `#+TITLE`):

| Property              | Required | Description                                                                                                                         |
| --------------------- | -------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `#+TITLE`             | Yes      | Initiative name followed by "Milestones"                                                                                            |
| `:next_steps:`        | Yes      | Current actionable next steps (updated each session)                                                                                |
| `:last_updated:`      | Yes      | Date of last update (YYYY-MM-DD)                                                                                                    |
| `:current_milestone:` | Yes      | ID of milestone currently being worked on                                                                                           |
| `:executive_summary:` | Yes      | One-line (~120 chars) high-level status for dashboard display. Updated by the Manager Agent. Includes any compromises or deviations |

### Introduction Section Properties

| Property             | Required | Description                          |
| -------------------- | -------- | ------------------------------------ |
| `:initiative_goals:` | Yes      | Broad goals of the initiative        |
| `:related_specs:`    | Yes      | Links to related specification files |

### Milestone Properties

| Property             | Required | Description                                                                                                                       |
| -------------------- | -------- | --------------------------------------------------------------------------------------------------------------------------------- |
| `:status:`           | Yes      | One of: `planned`, `in_progress`, `partially_completed`, `completed`, `blocked` (the alias `done` ≡ `completed` is also accepted) |
| `:depends_on:`       | Yes      | Space-separated milestone IDs that must already be completed (empty string if no dependencies)                                    |
| `:external_prereqs:` | No       | Space-separated references to external specs or initiatives that must already be green                                            |

#### No time/effort estimates (policy)

Milestone files **MUST NOT** contain time or effort estimates — no
`:estimated_effort:` / `:estimate:` / `:duration:` property, and no
"~N days/weeks" prose in deliverables or descriptions. Agent-driven
development invalidates human-calendar estimates: the work completes on a
different curve, so an estimate is noise that ages into a misleading promise.
Sequencing is expressed through `:depends_on:` (ordering) and milestone
`:status:` (evidence-derived progress) — **not** durations. Readiness is
derived from passing verification tests, never from an estimate.

#### Dependency Validation Rules

1. Every ID in `:depends_on:` MUST refer to an earlier milestone in the same file.
2. A milestone MUST NOT be marked `in_progress` until all `:depends_on:` milestones are `completed`.
3. `:external_prereqs:` entries MUST be mentioned in the `Introduction/:related_specs:` property.
4. These constraints are authoring requirements; cross-milestone dependency validation is not yet enforced by the linter (planned follow-up).

### Milestone ID Format

Milestone headings and the `:current_milestone:` property use a phase-letter ID:
one or more uppercase letters, an optional `.`, digits, and an optional lowercase
suffix — e.g. `M0`, `M0b`, `F.13`, `S.2`, `A.1`, `E.4`. An optional workflow prefix
such as `IP-` is also accepted (e.g. `IP-M1`). The `:current_milestone:` value may
carry a trailing annotation after the ID (e.g. `M7 (completed)`).

### Verification Entry Properties

Each verification entry MUST have:

| Property      | Required    | Description                                                                                                                                                                                                                                                                                                                   |
| ------------- | ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `test_name`   | Yes         | Test function name (must exist in `file` when status is not `pending`)                                                                                                                                                                                                                                                        |
| `file`        | Conditional | Path to file containing the test. **Required** when `status` is non-`pending` _and_ test-existence checking is enabled (`ah lint` without `--skip-test-check`); the fast pre-commit hook runs with `--skip-test-check` and validates structure/vocabulary only. Optional when `status` is `pending` (test may not exist yet). |
| `description` | Yes         | Human-readable description of what is verified                                                                                                                                                                                                                                                                                |
| `status`      | Yes         | Leading token must be one of `pending`, `passing`, `failing`. The past-tense aliases `passed` ≡ `passing` and `failed` ≡ `failing`, and `completed`/`done` ≡ `passing`, are also accepted. A trailing annotation after the verb (e.g. `passed 2026-05-23; 13397 passed, 0 failed`) is allowed and ignored by the linter.      |

## Test Name Requirements

Test names must be:

1. **Exist in specified file**: When `file` is provided, the linter verifies the test name exists in that file
2. **Unique**: No two tests should have the same name within a milestone file
3. **Descriptive**: Indicate what is being tested
4. **Prefixed**: Use consistent prefixes by category:
   - `test_` for Rust unit tests
   - `e2e_` for end-to-end integration tests
   - `smoke_` for smoke tests
   - `verify_` for verification scripts
   - `just` for Justfile targets (e.g., `just test-fuse-basic-ops`)

**Examples:**

```org
*** Verification
    ;; Passing test - file is REQUIRED
    - test_name: test_zfs_snapshot_creation
      file: crates/ah-fs-snapshots-zfs/src/lib.rs
      description: Verifies ZFS snapshots are created with correct naming
      status: passing

    ;; Pending test - file is OPTIONAL (test may not exist yet)
    - test_name: e2e_session_branching_workflow
      description: End-to-end test of session branching from timeline
      status: pending

    ;; Failing test - file is REQUIRED
    - test_name: just test-fuse-basic-ops
      file: Justfile
      description: Runs FUSE basic filesystem operations test harness
      status: failing
```

## Section Lifecycle

### Initial State (Planning Phase)

When a milestone file is first created, it contains:

1. **Introduction**: Context, goals, and links to specs
2. **Milestones**: Each with:
   - Deliverables (checkbox items)
   - Verification (test specifications with `pending` status)
   - Empty Implementation Details, Key Source Files, and Outstanding Tasks

### Active Development Phase

As work progresses on a milestone:

1. **Deliverables**: Checkboxes are marked as completed `[x]`
2. **Verification**: Test statuses are updated to `passing` or `failing`
3. **Implementation Details**: Populated with architectural decisions and technical insights
4. **Key Source Files**: Populated with paths and descriptions of key files
5. **Outstanding Tasks**: Populated with remaining work items

### Partial Completion Phase

When a milestone has significant implementation work done but has remaining tasks
(e.g., CI verification pending, platform-specific testing needed, manual steps remain):

1. Some deliverable checkboxes are marked `[x]`, others remain `[ ]`
2. Some verification tests have status `passing`, others may be `pending`
3. Implementation Details document what has been built
4. Key Source Files are populated for implemented components
5. Outstanding Tasks lists the remaining work
6. Milestone `:status:` property is set to `partially_completed`

This status is appropriate when:

- The core implementation is done but cross-platform verification is pending
- Automated infrastructure is in place but manual steps (e.g., Apple entitlement approval) remain
- The milestone depends on external processes or different build environments (e.g., Linux CI)

### Completion Phase

When a milestone is completed:

1. All deliverable checkboxes are marked `[x]`
2. All verification tests have status `passing`
3. Implementation Details are comprehensive
4. Key Source Files are fully documented
5. Outstanding Tasks are either completed or moved to a new milestone
6. Milestone `:status:` property is set to `completed`

## Session Update Pattern

Every agent session working on a milestone file MUST follow this pattern:

### 1. Session Start

1. Read the current `next_steps` property
2. Identify the `current_milestone`
3. Review the milestone's deliverables and outstanding tasks
4. Begin work on the immediate next task

### 2. During Session

1. Update deliverable checkboxes as items are completed
2. Run verification tests and update their status
3. Add implementation details as decisions are made
4. Add key source files as code is written

### 3. Session End (MANDATORY)

Every session MUST end with a milestone file update that includes:

1. **Update `next_steps`**: What should be done next
2. **Update `last_updated`**: Current date
3. **Update verification statuses**: Run tests and record results
4. **Add any new outstanding tasks**: Issues discovered during session
5. **Update milestone status**: If blocked or completed

**Example session-end commit:**

```org
* Document
  :PROPERTIES:
  :next_steps: Implement CommandChunk IPC message handling; fix flaky e2e_spawn_tree test
  :last_updated: 2025-12-13
  :current_milestone: M2
  :END:

** M2: Stdout/Stderr Chunk Capture
   :PROPERTIES:
   :status: in_progress
   :depends_on: M1
   :END:

*** Deliverables
    - [x] Helper program with mixed output patterns
    - [x] FD tracker for dup/dup2/dup3
    - [ ] CommandChunk IPC message implementation
    - [ ] Integration with recorder pipeline

*** Verification
    - test_name: test_fd_tracker_dup_chain
      description: Verifies FD tracking across dup/dup2/dup3 calls
      status: passing

    - test_name: e2e_mixed_output_capture
      description: End-to-end capture of interleaved stdout/stderr
      status: pending

*** Outstanding Tasks
    - [ ] Fix race condition in e2e_spawn_tree when process exits quickly
    - [ ] Add timeout handling for blocking write syscalls
```

## Allowed Sections

The linter enforces that **only these sections** are present:

### Top-Level Sections

- `* Document` (required) - Contains document-level properties
- `* Introduction` (required)
- `* Milestones` (required)
- `* References` (optional) - Links to related documentation

### Milestone Subsections (under each `** M<N>: <Name>`)

- `*** Deliverables` (required)
- `*** Verification` (required)
- `*** Implementation Details` (optional, required when milestone started)
- `*** Key Source Files` (optional, required when milestone has implementation)
- `*** Outstanding Tasks` (optional)

The following additional subsections are also permitted (matched by title
prefix, so parenthetical qualifiers like `Verification (E.3)` or
`Out of scope (later milestones)` are accepted): `Goal`, `Current Reality`,
`Out of scope`, `References`, `Notes`, `Follow-up Tasks`, `Deferred work`,
`Deferred`, `Deviations`, `Manual steps required`, `Supplementary verification`.

**Prohibited sections** (will cause linter failure):

- `Overview` (use Introduction instead)
- `Approach` (belongs in specification files, not milestone files)
- `Timeline` (we don't estimate timelines)
- `Dependencies` (document in Introduction's related_specs)
- `Future Work` (use Outstanding Tasks or new milestones)

## Milestone File Linter

The `ah lint` command validates milestone files (dispatched by the `.milestones.org` extension). It is also run automatically by the pre-commit hook.

### Validation Rules

#### Property Syntax Validation

1. All properties MUST use `:PROPERTIES:` drawer blocks, not `#+PROPERTY:` syntax
2. Document-level properties MUST be in a `* Document` section
3. Section properties (e.g., milestone `:status:`) MUST be in property drawers
4. No `#+PROPERTY:` lines are allowed anywhere in the file (except in code blocks)

#### Structure Validation

1. `* Document` section exists with required properties (`:next_steps:`, `:last_updated:`, `:current_milestone:`)
2. `* Introduction` section exists with required properties (`:initiative_goals:`, `:related_specs:`)
3. `* Milestones` section exists
4. Each milestone has required subsections (Deliverables, Verification)
5. No superfluous sections exist

#### Test Name Validation

1. For tests with `status: passing` or `status: failing`:
   - `file` property MUST be present
   - `file` path MUST exist in the repository
   - `test_name` MUST exist within the specified `file`
2. For tests with `status: pending`:
   - `file` property is optional
   - If `file` is provided, it is validated (path exists, test name found)
3. Test names follow naming conventions (prefixes)
4. No duplicate test names within the document

#### Path Validation

1. Each path in Key Source Files exists in the repository
2. Paths use correct relative format from repository root

#### Property Validation

1. `status` properties use valid values
2. `test_name` entries have all required fields
3. `last_updated` is a valid date

### Creating Milestone Files

```bash
# Create a new milestone file with standard structure
ah milestone create My-Feature

# Create with custom location and milestone count
ah milestone create --dir specs/Public/AgentFS --milestones 5 Branch-Support
```

The `ah milestone create` command generates a new `.milestones.org` file with the correct structure: `#+TITLE`, `* Document` with required properties, `* Introduction`, and `* Milestones` with the specified number of milestone stubs.

### Linter Commands

```bash
# Lint all AH-specific files (discovers .milestones.org files automatically)
ah lint

# Lint a specific milestone file
ah lint specs/Public/MVP.milestones.org

# Lint with auto-fix (where possible)
ah lint --fix specs/Public/MVP.milestones.org

# Check test existence only
ah lint --check-tests specs/Public/MVP.milestones.org
```

### Linter Output

```
$ ah lint specs/Public/R9.milestones.org

specs/Public/R9.milestones.org:
  [ERROR] Line 45: Test 'test_nonexistent_function' not found in codebase
  [ERROR] Line 67: Path 'crates/missing/src/lib.rs' does not exist
  [WARN]  Line 23: Section 'Future Work' is not allowed; use Outstanding Tasks
  [ERROR] Line 1: Missing required property 'next_steps'

3 errors, 1 warning
```

## Example Complete Milestone File

```org
#+TITLE: Command Tracing Milestones

* Document
  :PROPERTIES:
  :next_steps: Implement CommandChunk message handling in ah-recorder
  :last_updated: 2025-12-13
  :current_milestone: M2
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Surface shell/tool commands executed by recorded agent sessions
  :related_specs: [[file:ah-agent-record.md][ah-agent-record.md]], [[file:Command-Execution-Tracing.md][Command-Execution-Tracing.md]]
  :END:

  Task R9 requires command output capture for debugging agent sessions.
  The implementation uses a cross-platform interpose shim to observe
  process launches and stdout/stderr writes.

* Milestones

** M0: Shim Bootstrap & Injection Smoke Tests
   :PROPERTIES:
   :status: completed
   :depends_on:
   :END:

*** Deliverables
    - [x] Scaffold ah-command-trace-shim crate with platform modules
    - [x] macOS DYLD_INSERT_LIBRARIES loader
    - [x] Linux LD_PRELOAD loader
    - [x] Integration test suite for injection

*** Verification
    - test_name: e2e_shim_injection_smoke
      file: crates/ah-command-trace-e2e-tests/tests/shim_injection_smoke.rs
      description: Verifies shim loads and performs handshake on both platforms
      status: passing

    - test_name: test_shim_disabled_dormant
      file: crates/ah-command-trace-e2e-tests/tests/shim_injection_smoke.rs
      description: Verifies shim stays dormant when AH_CMDTRACE_SOCKET is unset
      status: passing

*** Implementation Details
    The shim uses a layered architecture with platform-agnostic core logic
    and platform-specific adapters. Communication uses SSZ over Unix sockets.

*** Key Source Files
    - crates/ah-command-trace-shim/src/lib.rs - Core initialization
    - crates/ah-command-trace-shim/src/platform/linux.rs - Linux LD_PRELOAD
    - crates/ah-command-trace-shim/src/platform/macos.rs - macOS DYLD hooks
    - crates/ah-command-trace-e2e-tests/tests/shim_injection_smoke.rs - E2E tests

** M1: Sub-Process Detection Harness
   :PROPERTIES:
   :status: completed
   :depends_on: M0
   :END:

*** Deliverables
    - [x] spawn_tree test helper binary
    - [x] Intercept fork/vfork/clone/posix_spawn/exec*
    - [x] CommandStart IPC frames

*** Verification
    - test_name: e2e_shim_records_spawn_tree
      file: crates/ah-command-trace-e2e-tests/tests/subprocess_detection.rs
      description: Verifies subprocess detection and CommandStart IPC
      status: passing

    - test_name: e2e_shim_stress_burst
      file: crates/ah-command-trace-e2e-tests/tests/stress.rs
      description: Stress test with 200 rapid subprocess creations
      status: passing

*** Implementation Details
    Extended shim to intercept all process creation syscalls. Added
    deterministic CommandStart IPC frames with PID, PPID, argv, env hash.

*** Key Source Files
    - crates/ah-command-trace-e2e-tests/src/bin/spawn_tree.rs - Test helper
    - crates/ah-command-trace-shim/src/posix.rs - POSIX hook implementations

** M2: Stdout/Stderr Chunk Capture
   :PROPERTIES:
   :status: in_progress
   :depends_on: M1
   :END:

*** Deliverables
    - [x] mixed_output test helper binary
    - [x] FD tracker for dup/dup2/dup3/fcntl
    - [ ] CommandChunk IPC message implementation
    - [ ] Recorder pipeline integration

*** Verification
    - test_name: test_fd_tracker_dup_chain
      file: crates/ah-command-trace-shim/src/fd_tracker.rs
      description: Verifies FD tracking across dup operations
      status: passing

    - test_name: e2e_mixed_output_capture
      description: End-to-end capture of interleaved stdout/stderr
      status: pending

    - test_name: e2e_large_burst_chunks
      description: Verifies chunking behavior for large output bursts
      status: pending

*** Implementation Details
    FD tracker observes dup/dup2/dup3/fcntl(F_DUPFD*) to maintain mapping
    of which FDs correspond to stdout/stderr.

*** Key Source Files
    - crates/ah-command-trace-shim/src/fd_tracker.rs - FD tracking logic
    - crates/ah-command-trace-e2e-tests/src/bin/mixed_output.rs - Test helper

*** Outstanding Tasks
    - [ ] Implement CommandChunk message in ah-command-trace-proto
    - [ ] Add chunk sequence numbering for ordering
    - [ ] Handle non-blocking writes without busy loops
    - [ ] Integrate with ah-recorder pipeline
```

## Integration with Long-Horizon Task Execution

Milestone files are the primary artifact consumed by the [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) orchestration:

1. **Manager Agent reads milestone file** to understand current milestone and next steps
2. **Implementation agent works** on tasks from current milestone
3. **Session ends with mandatory milestone file update** including next_steps
4. **Manager Agent reviews update** and decides whether to:
   - Continue on current milestone
   - Launch code review agents
   - Request revisions
   - Advance to next milestone

See [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) for full workflow details.

## Cross-References

- [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) — the execution framework that consumes milestone files
- [Manager Agent](Manager-Agent.md) — reads milestone files for task context and milestone tracking
- [Semantic Index](Semantic-Index.md) — indexes milestone files as `doc_type: "milestone"` for semantic search
- [Repository Layout](Repository-Layout.md) — crate placement within the workspace
