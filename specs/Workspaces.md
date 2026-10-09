---
title: Workspaces
status: Draft
last_updated: 2026-03-17
---

# Workspaces

## Summary

A workspace is a directory containing one or more VCS repositories. It is the organizational unit for Agent Harbor: tasks, search, memory, and the Manager Agent are scoped to a workspace. Workspaces auto-register with the active server and are the primary navigation entity in the TUI and WebUI.

## Goals

- Provide a clear organizational boundary for multi-repo projects so that agents, tasks, and indexes operate on the right scope.
- Auto-detect workspace boundaries with sensible defaults, while allowing explicit configuration for complex layouts.
- Register workspaces with the AH server so that server-side features (task management, agent coordination, team scoping) operate at the workspace level.
- Serve as the anchor for the Manager Agent's external state (memory, semantic index, configuration).
- Present workspaces as the primary navigation entity in both TUI and WebUI.

## Non-Goals

- Replacing per-repository operations. Single-repo commands (e.g., `ah agent fs init-session`) still resolve to a specific repo within the workspace.
- Supporting workspaces that span multiple unrelated directory trees. A workspace is always a single rooted directory.
- Managing repository cloning or synchronization. Workspace detection works with whatever repositories are already on disk.
- Providing cross-workspace search or task aggregation. Each workspace is an independent unit.

## Definition

A **workspace** is a directory that directly contains one or more VCS repository roots as children. It is the broadest local scope that Agent Harbor uses for resource management.

Key properties:

- **Workspace = directory containing >= 1 VCS repositories as direct children.** The workspace root is the parent directory that groups the repositories.
- **Single-repo workspaces:** When a VCS root has no sibling repositories, the VCS root itself is its own workspace. There is no requirement for a separate parent directory.
- **Workspace-scoped resources:** The following are bound to a workspace rather than to individual repositories:
  - Tasks
  - Sessions
  - Memory files (Agent Memory)
  - Manager Agent instance
- **Repository-scoped resources:** The Semantic Index is maintained per repository (not per workspace). Workspace-level searches fan out to the indexes of all constituent repositories and merge results. This is more efficient when a repository belongs to multiple workspaces, since each repo's index is built once.

## Auto-Detection Algorithm

When Agent Harbor needs to determine the current workspace, it walks up from the current working directory (CWD) using the following ordered rules. The first match wins.

### 1. Explicit marker

If any ancestor of CWD contains an `.ah-workspace` file or directory, that ancestor is the workspace root. This is the strongest signal and overrides all heuristics.

### 2. Implicit AH state

If any ancestor of CWD contains an `.ah/` directory (created by prior AH operations), that ancestor is a candidate workspace root. This handles the common case where a user has already run AH commands in the workspace.

### 3. Heuristic: top-most VCS parent

Starting from CWD, find the highest ancestor directory that directly contains at least one VCS-root child (identified by markers such as `.git/`, `.hg/`, `.bzr/`, `.fossil`). This covers the typical multi-repo layout where several repositories sit side by side under a common parent.

### 4. Single-repo fallback

If only a single VCS root is found (no sibling repositories), the VCS root itself is treated as the workspace. No parent directory is promoted.

### 5. CWD fallback

If none of the above conditions are met, the current VCS root obtained from the standard [CLI-Repository-Selection](CLI-Repository-Selection.md) algorithm is used as the workspace root. If no VCS root is detected at all, AH reports an error.

## Explicit Configuration

A workspace can be explicitly configured by placing an `.ah-workspace` file (TOML format) at the workspace root. This file is optional — auto-detection handles the common case — but it is useful for:

- Overriding the auto-detected workspace name.
- Restricting which repositories are considered part of the workspace.
- Pinning a specific AH server for the workspace.

### `.ah-workspace` format

```toml
name = "my-project"
repos = ["frontend", "backend", "infra"]  # optional, overrides auto-discovery
server = "https://ah.example.com"         # optional, overrides global config
```

| Field    | Type     | Required | Description                                                                 |
| -------- | -------- | -------- | --------------------------------------------------------------------------- |
| `name`   | string   | No       | Human-readable workspace name. Defaults to the directory name.              |
| `repos`  | string[] | No       | Explicit list of repository directory names. When set, only these are used. |
| `server` | string   | No       | AH server URL for this workspace. Overrides the global `server` setting.    |

When `repos` is specified, AH validates that each listed directory exists and contains a recognized VCS root. Missing or non-VCS directories produce a warning at workspace load time.

## Server Registration

When a workspace is detected and an AH server is active, the workspace registers itself with the server automatically.

### Registration flow

1. AH computes a stable workspace ID from the list of repository remote URLs (order-independent hash).
2. A `PUT /api/v1/workspaces/{id}` request sends workspace metadata to the server:
   - **Name**: Human-readable workspace name.
   - **Repos**: For each repository, the relative path from the workspace root and the list of VCS remote URLs (e.g., `{"path": "backend", "remotes": [{"name": "origin", "url": "git@github.com:org/backend.git"}]}`).
   - This is the minimum information the server needs to recreate the local directory layout on any executor: clone each repo at its relative path.
3. The server creates or updates the workspace record.
4. Subsequent commands include the workspace ID in API calls so that tasks, sessions, and events are associated with the correct workspace.

### Workspace reproduction on executors

When the server dispatches a task to an executor, it sends the workspace's repo-layout descriptor. The executor recreates the directory structure by cloning (or updating) each repository at its declared relative path under a local workspace root. This ensures the executor's filesystem matches the originating user's layout, so that cross-repo references, build scripts, and workspace-relative paths work identically.

The REST API endpoints (`POST /api/v1/tasks`, executor task-assignment messages) include the workspace repo-layout in the task payload so that executors can set up the workspace before starting agent sessions. See [REST-Service/API.md](REST-Service/API.md) and [Executor-Enrollment.md](Executor-Enrollment.md) for the message schemas.

### Multi-tenant scoping

On multi-tenant servers, workspaces and executors are team resources. A team is a group of users with shared access to a set of workspaces and executors. The team is determined by the authenticated user's membership.

- Each workspace belongs to exactly one team.
- Each executor can be shared across multiple teams and runs tasks for any team's workspaces it is authorized to serve.
- Two users on different teams can have workspaces with the same name without conflict.
- Workspace IDs are globally unique regardless of team.

Agent Harbor maintains a public multi-tenant server where users can create teams, register workspaces, and configure Manager Agents connected to third-party communication services (Slack, Telegram, email) without running their own server infrastructure.

### Offline behavior

If the server is unreachable, registration is deferred. AH stores the pending registration locally in `.ah/pending-sync.json` and retries on the next command that contacts the server.

## Manager Binding

Each workspace on a server has exactly one Manager Agent. The Manager Agent is the meta-agent responsible for task routing, heartbeat check-ins, and maintaining workspace-wide context (see [Manager-Agent](Manager-Agent.md)).

### State location

The Manager Agent's external state lives within the workspace's `.ah/` directory:

- `.ah/memory/` — Agent Memory files (Markdown documents capturing decisions, preferences, and project context).
- `.ah/config.toml` — workspace-level configuration overrides.

The Semantic Index database is stored per repository (in each repo's `.ah/semantic-index.db`), not at the workspace level. Workspace-scoped searches aggregate results from all constituent repository indexes.

### Manager operations

- `ah manager join <channel>` operates on the current workspace's Manager Agent and adds the specified communication channel.
- The server triggers periodic heartbeats for each workspace's Manager Agent automatically.
- `ah manager heartbeat` triggers an on-demand heartbeat (primarily a scripting and debugging tool).
- Heartbeat runs query the Semantic Index across all workspace repositories and consult memory files before producing status updates.

### Manager lifecycle

The Manager Agent is created the first time `ah manager` is invoked within a workspace. It is destroyed when the workspace is deleted from the server or when `ah workspace delete` is run locally.

## Relationship to Repository Selection

Workspace detection and repository selection are two layers of the same resolution pipeline.

1. **Workspace detection** runs first, establishing the workspace root and the set of repositories in scope.
2. **Repository selection** runs second, within the workspace, using the algorithm defined in [CLI-Repository-Selection](CLI-Repository-Selection.md). This determines which single repository a command operates on.

The `--workspace` flag allows any command to explicitly specify a workspace root, bypassing auto-detection. This is useful for scripts, CI environments, and cloud agents that operate outside of a normal interactive shell.

```bash
ah task list --workspace /home/user/projects/my-workspace
```

When `--workspace` is provided, CWD-based auto-detection is skipped entirely. Repository selection within the specified workspace still follows the standard algorithm.

## Workspace Directory Structure

A typical multi-repo workspace looks like this:

```
my-workspace/
├── .ah-workspace           # explicit marker (optional)
├── .ah/
│   ├── memory/             # Agent Memory files (markdown)
│   ├── config.toml         # workspace-level config
│   └── pending-sync.json   # deferred server registrations (transient)
├── frontend/
│   ├── .git/
│   └── .ah/
│       └── semantic-index.db   # per-repo Semantic Index
├── backend/
│   ├── .git/
│   └── .ah/
│       └── semantic-index.db
└── shared-lib/
    ├── .git/
    └── .ah/
        └── semantic-index.db
```

A single-repo workspace collapses to:

```
my-app/
├── .git/
├── .ah/
│   ├── memory/
│   ├── semantic-index.db   # per-repo index (same repo = workspace)
│   └── config.toml
└── src/
```

In both cases, the `.ah/` directory is the home for all workspace-scoped AH state. It is safe to add `.ah/` to `.gitignore`; AH never requires it to be version-controlled.

## CLI Commands

### `ah workspace list`

Lists all workspaces known to the local AH state database. Output includes name, root path, number of repositories, and server registration status.

```bash
ah workspace list
```

### `ah workspace create <DIR>`

Explicitly creates a workspace at `<DIR>`. This places an `.ah-workspace` marker and initializes the `.ah/` directory. If `<DIR>` already contains repositories, they are auto-discovered.

```bash
ah workspace create /home/user/projects/my-workspace
```

### `ah workspace show`

Displays details for the current workspace (resolved via auto-detection or `--workspace`). Output includes name, root path, list of repositories, server registration status, and Manager Agent state.

```bash
ah workspace show
```

### `ah workspace repos`

Lists all repositories within the current workspace, including their VCS type, current branch, and remote URLs.

```bash
ah workspace repos
```

### `ah workspace delete`

Removes the workspace from the local state database and, if registered, from the server. Does not delete any files on disk. The `.ah/` directory and `.ah-workspace` marker are left in place; pass `--clean` to remove them.

```bash
ah workspace delete
ah workspace delete --clean
```

## Configuration

Workspace behavior is controlled by settings in the AH configuration hierarchy (see [Configuration](Configuration.md)).

```toml
[workspace]
auto_detect = true       # enable auto-detection algorithm (default: true)
auto_register = true     # register with server on detection (default: true)
```

| Key                       | Type | Default | Description                                             |
| ------------------------- | ---- | ------- | ------------------------------------------------------- |
| `workspace.auto_detect`   | bool | `true`  | Enable workspace auto-detection from CWD.               |
| `workspace.auto_register` | bool | `true`  | Automatically register detected workspaces with server. |

When `auto_detect` is `false`, AH only recognizes workspaces that have an explicit `.ah-workspace` marker or are specified via `--workspace`.

When `auto_register` is `false`, workspaces are tracked locally but not sent to the server until `ah workspace register` is run manually.

## Cross-References

- [CLI-Repository-Selection](CLI-Repository-Selection.md) — repo detection within a workspace
- [Manager-Agent](Manager-Agent.md) — manager bound to workspace
- [Agent-Memory](Agent-Memory.md) — memory files stored in workspace `.ah/memory/`
- [Semantic-Index](Semantic-Index.md) — per-repo search index; workspace searches fan out to all repos
- [Repository-Layout](Repository-Layout.md) — crate architecture
- [Configuration](Configuration.md) — config scoping

## Planned Changes: Workspace Repositories and Project Materialization

☐ Support explicitly enrolled root/dedicated workspace repositories and DB-only
workspace configuration, with an opaque `ws_<ULID>` identity that stays stable
across moves and project selections. Add a standard project-materializer CLI
protocol with Reprobuild and plain Git adapters; cloning and preparation become
explicit operations. See [Workspace Repositories](Workspace-Repositories.md) for
source selection, configuration precedence, protocol, and session views.

Parts of this document describe behaviour that was specified but never
implemented, and the proposal replaces them; see
[Workspace Repositories → Current State](Workspace-Repositories.md#current-state):

- **Server Registration.** The remote-URL-derived ID, `PUT /api/v1/workspaces/{id}`
  and `pending-sync.json` were never built; the implemented ID hashes the root
  path. The enrolled `ws_<ULID>` identity replaces both.
- **Non-Goals.** "Managing repository cloning" and "a single rooted directory" no
  longer hold once project materialization and dedicated configuration repositories exist.
- **`.ah/config.toml`.** Never loaded. Shared workspace configuration moves to the
  committed `.agents/workspace.toml`; `.ah/` stays untracked runtime state.
- **Auto-detection step 2** selects a member repository that has its own `.ah/`;
  see [the recorded issue](../issues/2026-10-09-workspace-detection-treats-a-member-repos-ah-directory-as-a-workspace-root.org).
