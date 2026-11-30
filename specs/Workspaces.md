---
title: Workspaces
status: Draft
last_updated: 2026-11-23
---

# Workspaces

<!-- cspell:words unenroll unenrollment -->

## Summary

A workspace is a directory containing one or more VCS repositories. It is the organizational unit for Agent Harbor: tasks, search, memory, and the Manager Agent are scoped to a workspace. An enrolled workspace has an identity in a team's workspace catalog, and workspaces are the primary navigation entity in the TUI and WebUI.

## Goals

- Provide a clear organizational boundary for multi-repo projects so that agents, tasks, and indexes operate on the right scope.
- Auto-detect workspace boundaries with sensible defaults, while allowing explicit configuration for complex layouts.
- Enroll workspaces in a team's catalog on the AH server so that server-side features (task management, agent coordination, team scoping) operate at the workspace level.
- Serve as the anchor for the Manager Agent's external state (memory, semantic index, configuration).
- Present workspaces as the primary navigation entity in both TUI and WebUI.

## Non-Goals

- Replacing per-repository operations. Single-repo commands (e.g., `ah agent fs init-session`) still resolve to a specific repo within the workspace.
- Supporting workspaces that span multiple unrelated directory trees. A workspace is always a single rooted directory.
- Managing repository cloning or synchronization. Workspace detection works with whatever repositories are already on disk, and Agent Harbor never clones, fetches into or updates the user's checkouts. To model the state of their remotes, the daemon fetches them into bare mirrors of its own, or into the user's Reprobuild clone caches when configured, and never writes a checkout ([Repository-State-Fetcher.md](Repository-State-Fetcher.md), ☐ planned).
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
provisional = true                        # offline enrollment, not yet registered
name = "my-project"
repos = ["frontend", "backend", "infra"]  # optional, overrides auto-discovery
server = "https://ah.example.com"         # optional, overrides global config

[source]                                  # optional; default: the root checkout
kind = "root"                             # "root" | "dedicated" | "db-only"
```

| Field         | Type     | Required | Description                                                                                                                                                              |
| ------------- | -------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `id`          | string   | No       | Enrolled workspace identity, `ws_<ULID>`. Absent for an unenrolled workspace.                                                                                            |
| `provisional` | bool     | No       | `true` while `id` comes from an offline enrollment not yet registered with a server. Written and cleared by `ah workspace enroll` / `register`.                          |
| `name`        | string   | No       | Human-readable workspace name. Defaults to the directory name.                                                                                                           |
| `repos`       | string[] | No       | Explicit list of repository directory names. When set, only these are used.                                                                                              |
| `server`      | string   | No       | AH server URL for this workspace. Reported by `ah workspace show`; enrollment and trust never use it, because a server the checkout names could vouch for any revision.  |
| `source`      | table    | No       | The workspace's configuration source; see [Workspace Repositories → Configuration source and precedence](Workspace-Repositories.md#configuration-source-and-precedence). |

When `repos` is specified, AH validates that each listed directory exists and contains a recognized VCS root. Missing or non-VCS directories produce a warning at workspace load time.

## Enrollment and the Workspace Catalog

Checking out a repository never enrolls it, and nothing registers a workspace
implicitly: an earlier revision of this document had detected workspaces
register themselves under an ID hashed from their remote URLs and queue
registrations in `.ah/pending-sync.json`; none of that was built, and explicit
enrollment replaces it ([Workspace Repositories → Identity](Workspace-Repositories.md#identity)).

### Enrollment

`ah workspace enroll` gives the workspace its `ws_<ULID>` identity (keeping the
one `.ah-workspace` already carries, unless `--new` asks for a fresh one),
binds it to the caller's team, and accepts the workspace's configuration source
at the revision its workspace file was loaded from. Only a committed workspace
file can be accepted: an uncommitted edit has no revision, and enrolling it is
refused. The accepted revision of that source then carries the configured trust
tier ([Configuration](Configuration.md)); any other revision is untrusted.

- **With a server** (`--remote-server`, the `remote-server` setting or
  `AH_REMOTE_SERVER`), the server enrolls it. Enrolling needs
  workspace-administration permission on the owning team (a team
  administrator); a team member is refused. The identity is written to
  `.ah-workspace` only after the server accepted it.
- **Without a server, or with `--offline`**, the enrollment is recorded on the
  local machine and `.ah-workspace` gets the identity with `provisional = true`.
  `ah workspace register` later registers it with a server, which adopts the
  provisional ID unchanged and clears the flag. A copy of the workspace that
  registers with the same team is the same workspace. If another team — in the
  same organization or another one — holds the ID, or ever held it, registration
  is refused and the user is told to run `ah workspace enroll --new`; two teams'
  workspaces are never merged. An ID whose workspace was deleted is never adopted
  by an ordinary registration, by any team: a registration presenting it is
  refused the same way, so no later copy inherits the history, configuration or
  automation bindings that still name it.
- `ah workspace unenroll` revokes the enrollment: the identity stays in
  `.ah-workspace`, the catalog row keeps the accepted source and revision as
  history, and every task and session that references the workspace remains;
  the accepted revision is untrusted again.

### Where enrollment state lives

- **On a server** the workspace catalog (the `workspaces` table) is the
  authority, written only through its REST API
  ([REST API → Workspaces](REST-Service/API.md#workspaces)).
- **On a developer machine** the same catalog table in the local database
  (the daemon database) holds the machine's record of every workspace enrolled
  there: an offline enrollment as `provisional`, and a server enrollment as the
  server answered it. `ah workspace enroll`, `register` and `unenroll` write it
  after the server (when there is one) accepted the change, recording the
  source and revision they asked for (an answer that differs is refused), and
  `ah workspace show` refreshes it from the server, so a revocation made
  elsewhere reaches the machine the next time the workspace is shown.
- A server named by the checkout's own configuration (the untrusted
  `.agents/config.toml` / `config.user.toml` scopes, or a workspace file that is
  not the enrolled revision) is never used for this: `enroll`, `register` and
  `unenroll` refuse it, and `show` does not ask it. The user names the server
  with `--remote-server`, `AH_REMOTE_SERVER` or their own configuration.

Configuration resolution reads the local record, keyed by the identity in
`.ah-workspace`. It also merges the workspace's **DB workspace layer**, keyed by
the same identity, from the one place sessions of this resolution would run:

- with no server configured, this machine's database (which the local server
  shares);
- with a server the invoking user named (`--api-base-url`, `AH_REMOTE_SERVER`,
  their own configuration, or a workspace file at its enrolled revision), that
  server (`GET /api/v1/workspaces/{id}/configuration`). Its answer carries the
  catalog entry too, and the local record is brought in line with it before the
  workspace file's trust is decided, so an unenrollment made from another
  machine reaches this one at its next resolution, not only at its next
  `ah workspace show`;
- with a server named only by the checkout's own configuration, nothing: that
  server is not asked, because it could vouch for any revision and a DB layer
  carries the configured trust tier. A provisional identity is registered with
  no server, so its layer is the local database's.

Which server applies is itself configuration, so resolution runs once without the
DB workspace layer to learn it, then again with the layer. A layer that cannot be
read is reported and contributes nothing. The record lives outside the checkout,
so a repository cannot enroll itself by committing a file.

**An unreachable server.** The layer is read at the start of every command, so a
server that drops packets, or accepts the connection and never answers, must not
stall every command. Connecting is bounded to one second and the whole read to
three. When the server cannot be reached (no connection, no answer in time, or a
5xx), this machine records that and does not ask that server for that workspace
again for 60 seconds; a burst of commands pays the wait once. Meanwhile, and on the
failed read itself, the layer is this machine's cached copy of the last answer that
server gave for the workspace, merged and reported as **stale**: `ah config
--explain` and `ah workspace show` name the server, say `STALE` and give when that
answer was confirmed, and a warning names the failure. With no cached answer,
nothing is merged, as before. The cached answer stands in for an outage, not for
the server: it is used only while this machine's enrollment record of the
workspace is in force (a workspace this machine has since seen unenrolled or
deleted gets nothing from it), and only within 24 hours of the server last
confirming it, after which nothing is merged until the server answers again, so
a machine cut off from the server, by accident or by someone blocking it, does not
keep merging values the server may have withdrawn. A stale answer never changes
the enrollment record (it already holds what the server last said), so the
workspace file's trust stays what it was. The cache, kept beside the local
database (a directory private to the user) and keyed by server, account and
identity, holds only answers of servers the invoking user named, and serves an
answer only to the account the server gave it to; a server named only by the
checkout is neither asked nor served from it. An answer refusing the caller
(401, 403, other 4xx) is not an outage and falls back to nothing. An answer
that refuses the caller access to the workspace (403), or says the server has
no such workspace for the caller's team, also drops that account's cached copy.

### Workspace reproduction on executors

☐ Planned: preparation is the project-materializer protocol of
[Workspace Repositories](Workspace-Repositories.md#project-materializer-protocol).

When the server dispatches a task to an executor, it sends the workspace's repo-layout descriptor. The executor recreates the directory structure by cloning (or updating) each repository at its declared relative path under a local workspace root. This ensures the executor's filesystem matches the originating user's layout, so that cross-repo references, build scripts, and workspace-relative paths work identically.

The REST API endpoints (`POST /api/v1/tasks`, executor task-assignment messages) include the workspace repo-layout in the task payload so that executors can set up the workspace before starting agent sessions. See [REST-Service/API.md](REST-Service/API.md) and [Executor-Enrollment.md](Executor-Enrollment.md) for the message schemas.

### Multi-tenant scoping

On multi-tenant servers, workspaces and executors are team resources. A team is a group of users with shared access to a set of workspaces and executors. The team is determined by the authenticated user's membership.

- Each workspace belongs to exactly one team: the caller's team when it was created or registered. Listing returns the caller's team's workspaces, and another team's workspace is not found.
- Each executor can be shared across multiple teams and runs tasks for any team's workspaces it is authorized to serve.
- Workspace names are unique within a team; two teams can have workspaces with the same name without conflict.
- Workspace IDs are globally unique regardless of team.

Agent Harbor maintains a public multi-tenant server where users can create teams, register workspaces, and configure Manager Agents connected to third-party communication services (Slack, Telegram, email) without running their own server infrastructure.

### Offline behavior

Enrollment without a server is the offline enrollment above: the identity is
provisional until `ah workspace register` registers it. Nothing is queued or
retried implicitly.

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

The Manager Agent is created the first time `ah manager` is invoked within a workspace. When the workspace is deleted from the server's catalog (`ah workspace delete`), the server emits the workspace-deleted event; destroying the Manager Agent on that event is planned.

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
│   └── memory/             # Agent Memory files (markdown)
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

The full synopsis is [CLI → workspace](CLI/workspace.md). Commands that reach
the catalog use the server when one is configured (`--remote-server`, the
`remote-server` setting, `AH_REMOTE_SERVER`), and this machine's local catalog
otherwise.

### `ah workspace list`

Lists the workspace catalog: the caller's team's workspaces on the server, or
the workspaces enrolled on this machine. Each entry shows the identity, name,
enrollment state and owning team; `--format json` prints the catalog entries.

```bash
ah workspace list
```

### `ah workspace create <DIR>`

Explicitly creates a workspace at `<DIR>` by placing an `.ah-workspace` marker.
It refuses a directory that already has one, because overwriting it would
discard the workspace's enrolled identity and configuration-source declaration.

```bash
ah workspace create /home/user/projects/my-workspace
```

### `ah workspace show`

Displays details for the current workspace (resolved via auto-detection or a path argument). Output includes the root path, the workspace ID and whether it is enrolled or path-derived, the detection method, the configuration source (kind, origin, repository, revision, path, and the workspace file's load outcome and trust tier), the DB workspace layer (where it came from and the fragments merged), the enrollment (state, accepted source and revision, who enrolled or revoked it and when — refreshed from the server first when one is configured), any unread legacy `.ah/config.toml`, the name, the list of repositories, and Manager Agent state.

```bash
ah workspace show
```

### `ah workspace repos`

Lists all repositories within the workspace, including their VCS type, current branch, and remote URLs (`--format json` for scripting). A remote URL is the one Git fetches (`insteadOf` applied), shown with its user info removed, so a token or password embedded in it is never printed.

✓ Implemented (RSF-M1 stage 4): each remote also shows its state from the [repository state fetcher](Repository-State-Fetcher.md#reading-and-subscribing): the fetch state with Git's reason for a failure (`ok`, `auth_required`, `not_found`, `unreachable`, `timed_out`, `offline`, …), the default branch and its tip, when that state was last confirmed, and when the next round is due. The model is read from the daemon's database, read-only; a remote is identified as the fetcher identifies it, so one the fetcher models through another checkout is shown too. When background fetching is off in the configuration, the state is marked as not being refreshed. `--format json` carries the same fields in each remote's `fetcher` object (`state`, `error`, `default_branch`, `default_tip`, `confirmed_at`, `last_attempt_at`, `next_due_at`, `tier`, `refreshing`), `null` for a remote the fetcher has no model of; the text form prints one line per modelled remote below its repository.

```bash
ah workspace repos
```

### `ah workspace enroll`, `register`, `unenroll`

See [Enrollment](#enrollment).

```bash
ah workspace enroll [--new] [--offline] [--name <NAME>]
ah workspace register
ah workspace unenroll
```

### `ah workspace import-legacy-config`

Imports a legacy `.ah/config.toml` — which no loader reads — into the root configuration source's `.agents/workspace.toml`, then renames the legacy file to `config.toml.imported`. A key the workspace file already sets to a different value is reported by name and nothing is written. Refused when the workspace's configuration source is not the root checkout.

```bash
ah workspace import-legacy-config [--from <PATH>] [--dry-run]
```

### `ah workspace delete`

Deletes a registered workspace from the server's catalog
(`DELETE /api/v1/workspaces/{id}`, which needs workspace-administration
permission on the owning team and emits a workspace-deleted event), and this
machine's record of it. The catalog keeps a permanent tombstone of the ID (its
organization and owning team) and records the deletion durably, so the
retirement of the workspace's automations survives a restart and the ID is never
registered again (§ "Enrollment"). A provisional identity was never registered,
so only this machine's record is deleted. Every task and session that referenced
the workspace remains, naming it by identity. It does not delete any files on disk;
`--clean` also removes the `.ah/` directory and the `.ah-workspace` marker. A
server named only by the checkout's own configuration is refused, as for
`enroll`.

```bash
ah workspace delete
ah workspace delete --clean
```

### `ah workspace migrate`

Reconciles the workspace references stored in this machine's database with
workspace identities, following
[Workspace Repositories → Identity → Migration](Workspace-Repositories.md#identity):
paths map to the identity of the enrolled workspace detected there (only when
this machine's catalog holds that identity with its enrollment in force: a
checkout's `.ah-workspace` can declare any identity), the integer
`sessions.workspace_id` maps through the catalog, free-form names map by an exact
identity or name within the owning team, and the DB workspace
configuration keys that are integer ids move to the identity. Unresolvable,
ambiguous and conflicting references are reported, never guessed, and no
workspace is created. `--dry-run` prints the full mapping and conflict report
and writes nothing; `--format json` prints it as JSON. Tasks and sessions keep
their rows: only their `workspace_uid` is filled. Integer configuration keys
are also moved by the schema migration `20261012000003_workspace_config_keys` on
every database, hosted included, so on an upgraded machine the command finds only
the keys that migration had to leave, and reports why.

```bash
ah workspace migrate --dry-run
ah workspace migrate
```

## Configuration

Workspace behavior is controlled by settings in the AH configuration hierarchy (see [Configuration](Configuration.md)).

```toml
[workspace]
auto_detect = true       # enable auto-detection algorithm (default: true)
```

| Key                     | Type | Default | Description                               |
| ----------------------- | ---- | ------- | ----------------------------------------- |
| `workspace.auto_detect` | bool | `true`  | Enable workspace auto-detection from CWD. |

When `auto_detect` is `false`, AH only recognizes workspaces that have an explicit `.ah-workspace` marker or are specified via `--workspace`.

There is no `workspace.auto_register`: a workspace enters a server's catalog only through an explicit `ah workspace enroll` or `register` ([Enrollment](#enrollment)).

## Cross-References

- [CLI-Repository-Selection](CLI-Repository-Selection.md) — repo detection within a workspace
- [Manager-Agent](Manager-Agent.md) — manager bound to workspace
- [Agent-Memory](Agent-Memory.md) — memory files stored in workspace `.ah/memory/`
- [Semantic-Index](Semantic-Index.md) — per-repo search index; workspace searches fan out to all repos
- [Repository-Layout](Repository-Layout.md) — crate architecture
- [Configuration](Configuration.md) — config scoping
- [Workspace-Templates](Workspace-Templates.md) — department-owner and zero-human workspace templates & async artifact collaboration

## Planned Changes: Workspace Repositories and Project Materialization

☐ Support explicitly enrolled root/dedicated workspace repositories and DB-only
workspace configuration, with an opaque `ws_<ULID>` identity that stays stable
across moves and project selections. Add a standard project-materializer CLI
protocol with Reprobuild and plain Git adapters; cloning and preparation become
explicit operations. See [Workspace Repositories](Workspace-Repositories.md) for
source selection, configuration precedence, protocol, and session subsets.

Parts of this document describe behaviour that was specified but never
implemented, and the proposal replaces them; see
[Workspace Repositories → Current State](Workspace-Repositories.md#current-state):

- **Server Registration.** The remote-URL-derived ID, `PUT /api/v1/workspaces/{id}`
  and `pending-sync.json` were never built; explicit enrollment into the
  workspace catalog replaced them (see [Enrollment and the Workspace
  Catalog](#enrollment-and-the-workspace-catalog)).
- **Non-Goals.** "Managing repository cloning" and "a single rooted directory" no
  longer hold once project materialization and dedicated configuration repositories exist.

The auto-detection algorithm, workspace identity, `.ah-workspace` format, the
`.ah/config.toml` treatment, enrollment, the workspace catalog (including
deletion), `ah workspace migrate` and the DB workspace layer above already
reflect the implemented part of the proposal.

A workspace is either a named collection of repositories (around which Agent Harbor
may create a synthetic workspace for workspace-level state) or a repository that
declares the collection; Agent Harbor does not assume a Reprobuild workspace. Named
starting points over a workspace or a subset, and the contraction of them by a
session, are in [Named Starting Points](Named-Starting-Points.md).
