---
title: Workspaces
status: Draft
last_updated: 2026-10-11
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

When Agent Harbor needs to determine the current workspace, it walks up from the current working directory (CWD) using the following ordered rules. The first match wins. Every working directory inside one workspace — its root, any member repository, a member's `.ah/` directory, a submodule nested in a member — resolves to the same root and the same ID.

The upward walk never considers the filesystem root or its direct children, the user's home directory, or the system temporary directory, so unrelated repositories beside them never join a workspace.

### 1. Explicit marker

If any ancestor of CWD contains an `.ah-workspace` file or directory, the nearest such ancestor is the workspace root. This is the strongest signal and overrides all heuristics.

### 2. Repository grouping: the highest grouping ancestor

Otherwise, the workspace root is the **highest** ancestor of CWD (CWD included) that groups repositories: it directly contains at least one VCS-root child (identified by markers such as `.git`, `.hg`, `.bzr`, `.fossil`) and either

- is itself a VCS root — a workspace repository whose members are checked out inside it, or
- directly contains at least two VCS roots side by side.

Taking the highest grouping ancestor is what keeps a member repository from becoming its own workspace when it contains a nested repository (a submodule), and keeps every working directory in the workspace on one root. The same rule groups a workspace repository that sits beside other repositories (for example `~/code/project` next to `~/code/other`) into their common parent; an `.ah-workspace` marker at the intended root (rule 1) keeps it separate.

### 3. Single-repo fallback

If no ancestor groups repositories, the nearest VCS root is the workspace. A lone repository inside an ordinary directory is its own workspace; that directory is not promoted.

### 4. No workspace

If no VCS root is found at all, there is no workspace and AH reports an error where one is required.

### `.ah/` is not a marker

An `.ah/` directory never selects a workspace root. It is untracked local and runtime state, and every repository that has run AH commands has one (its semantic index, and in some repositories committed recipes), so it marks a member as often as a root. Earlier revisions of this document treated any ancestor containing `.ah/` as a root, which made a member repository with its own `.ah/` resolve as a separate workspace.

### Workspace identity

- An **enrolled** workspace is identified by the `id` its `.ah-workspace` carries: `ws_` followed by a [ULID](https://github.com/ulid/spec) (see [Workspace Repositories → Identity](Workspace-Repositories.md#identity)). It is opaque and does not change when the checkout moves.
- An **unenrolled** workspace — found by the rules above without an `.ah-workspace` `id` — has no `ws_` ID and no server identity. Local tools identify it by a **path-derived ID**: the first 16 hexadecimal characters of the SHA-256 of the canonical root path. It changes when the checkout moves.

An `.ah-workspace` that does not parse, or whose `id` is not a valid `ws_<ULID>`, is reported by `ah workspace show` and `ah config --explain`; the workspace then falls back to the path-derived ID and selects no configuration source.

## Explicit Configuration

A workspace can be explicitly configured by placing an `.ah-workspace` file (TOML format) at the workspace root. This file is optional — auto-detection handles the common case — but it is useful for:

- Overriding the auto-detected workspace name.
- Restricting which repositories are considered part of the workspace.
- Pinning a specific AH server for the workspace.

### `.ah-workspace` format

```toml
id = "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6"      # enrolled identity (optional)
name = "my-project"
repos = ["frontend", "backend", "infra"]  # optional, overrides auto-discovery
server = "https://ah.example.com"         # optional, overrides global config

[source]                                  # optional; default: the root checkout
kind = "root"                             # "root" | "dedicated" | "db-only"
```

| Field    | Type     | Required | Description                                                                                                                                                              |
| -------- | -------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `id`     | string   | No       | Enrolled workspace identity, `ws_<ULID>`. Absent for an unenrolled workspace.                                                                                            |
| `name`   | string   | No       | Human-readable workspace name. Defaults to the directory name.                                                                                                           |
| `repos`  | string[] | No       | Explicit list of repository directory names. When set, only these are used.                                                                                              |
| `server` | string   | No       | AH server URL for this workspace. Overrides the global `server` setting.                                                                                                 |
| `source` | table    | No       | The workspace's configuration source; see [Workspace Repositories → Configuration source and precedence](Workspace-Repositories.md#configuration-source-and-precedence). |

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

Workspace-level configuration does not live in `.ah/`. It is the committed `.agents/workspace.toml` of the workspace's selected configuration source (the workspace-file scope; see [Configuration](Configuration.md)). A legacy `.ah/config.toml` is never loaded: `ah workspace show` and `ah config --explain` report it as unread, and `ah workspace import-legacy-config` imports it explicitly.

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
├── .ah-workspace           # explicit marker and identity (optional)
├── .agents/
│   └── workspace.toml      # workspace configuration (root source; committed)
├── .ah/
│   ├── memory/             # Agent Memory files (markdown)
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
├── .agents/
│   ├── config.toml         # repo scope
│   └── workspace.toml      # workspace-file scope (same repo = workspace)
├── .ah/
│   ├── memory/
│   └── semantic-index.db   # per-repo index (same repo = workspace)
└── src/
```

In both cases, the `.ah/` directory is the home for all workspace-scoped AH runtime state, and the member repositories' own `.ah/` directories do not affect detection. It is safe to add `.ah/` to `.gitignore`; AH never requires it to be version-controlled. In a single-repo workspace `.agents/config.toml` (repo scope) and `.agents/workspace.toml` (workspace-file scope) live in the one repository and remain two distinct layers.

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

Displays details for the current workspace (resolved via auto-detection or `--workspace`). Output includes the root path, the workspace ID and whether it is enrolled or path-derived, the detection method, the configuration source (kind, origin, repository, revision, path, and the workspace file's load outcome and trust tier), any unread legacy `.ah/config.toml`, the name, the list of repositories, and Manager Agent state.

```bash
ah workspace show
```

### `ah workspace repos`

Lists all repositories within the current workspace, including their VCS type, current branch, and remote URLs.

```bash
ah workspace repos
```

### `ah workspace import-legacy-config`

Imports a legacy `.ah/config.toml` — which no loader reads — into the root configuration source's `.agents/workspace.toml`, then renames the legacy file to `config.toml.imported`. A key the workspace file already sets to a different value is reported by name and nothing is written. Refused when the workspace's configuration source is not the root checkout.

```bash
ah workspace import-legacy-config [--from <PATH>] [--dry-run]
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

The auto-detection algorithm, workspace identity, `.ah-workspace` format and the
`.ah/config.toml` treatment above already reflect the implemented part of the
proposal.
