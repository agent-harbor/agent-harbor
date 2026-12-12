# Workspace Repositories and Project Materialization

<!-- cspell:words materializers materializer ULID ULIDs unenroll unenrollment -->

> **Status:** ☐ Proposed workspace source, project-materializer protocol, and full-workspace starting points.

## Overview

A workspace repository authors shared configuration and project membership. Its
checkout normally occupies the workspace root; an explicitly selected dedicated
repository may supply configuration instead. A project materializer maps project
selections to a reproducible repository layout. Reprobuild is one implementation.

Existing workspace detection, per-repository configuration, and starting-point
providers remain the foundation. [Current State](#current-state) records what is
implemented today, because several parts of [Workspaces](Workspaces.md) describe
behaviour that was specified but never built, and the migration has to start from
the code, not from that description.

## Goals [status:proposed]

- Support an explicit workspace repository and portable shared configuration.
- Materialize projects through a versioned CLI protocol independent of build tool.
- Prepare full workspace starting points and derive session subsets of them quickly.
- Preserve workspace identity, dependency closure, and reproducibility across selections.

## Current State

Measured against `agents` on 2026-10-09; the Workspace ID, Server registration, What references workspaces, `.ah-workspace`, `.ah/config.toml` and Detection rows updated 2026-10-11, and the Server registration, What references workspaces and DB workspace scope rows on 2026-10-12.

| Area                       | Specified in [Workspaces](Workspaces.md)                    | Implemented                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| -------------------------- | ----------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Workspace ID               | Order-independent hash of the repositories' remote URLs     | An `.ah-workspace` `id` (`ws_<ULID>`) is read and used as the workspace ID; it survives moving the checkout. Without one the ID is the first 16 hex characters of the SHA-256 of the canonical root **path** (`ah_core::workspace::workspace_id`), which changes whenever the checkout moves. Nothing derives an ID from remotes; `ah workspace enroll` writes the `id` (see Identity below).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| Server registration        | `PUT /api/v1/workspaces/{id}`, deferred `pending-sync.json` | Replaced by explicit enrollment into the workspace catalog: `GET`/`POST /api/v1/workspaces`, `GET`/`DELETE /api/v1/workspaces/{id}`, `PUT`/`DELETE /api/v1/workspaces/{id}/enrollment` (`ah-rest-server/src/handlers/workspaces.rs`), one team per workspace, authorized by live team roles. Deleting a workspace emits a workspace-deleted event to the server's in-process subscribers. `workspace.auto_register` and `pending-sync.json` are retired from [Workspaces](Workspaces.md).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| What references workspaces | Workspace ID in every task, session and event               | Three incompatible families: paths (`tasks.workspace_path`, `sessions.workspace_path`, `channels.workspace_path`, a scheduled task payload's `workspace_path`); the integer `sessions.workspace_id` (a foreign key into `workspaces`, which the CLI sets to `None`); free-form strings in chat project/room bindings, chat RBAC mappings and delegated agents (user-supplied, e.g. `ah manager bind`). Each of those tables now also has a `workspace_uid` holding the `ws_<ULID>` identity (migration `20261012000001_workspace_references`, no foreign key, so it outlives a deleted catalog row): a task created with `workspace.id` records it on the task and its sessions, and `ah workspace migrate` fills it for older rows. The `workspaces` table (integer `id`, `external_id`, `org_id`, `team_id`) has the `uid` identity and the enrollment columns, its name is unique per owning team (`20261011000001_workspace_catalog`), and its id is never reused (AUTOINCREMENT, with the high-water mark the rebuild reset restored by `20261012000001`). |
| `.ah-workspace`            | TOML `name`, `repos`, `server`                              | Parsed, with `id` and the `[source]` declaration below; a declaration that does not parse is reported, not ignored. `ah workspace create` writes a new one (refusing to overwrite an existing one), `ah workspace enroll`/`register` write `id` and `provisional`, and `repos`/`server` are only printed: `enumerate_repos` ignores the `repos` filter.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `.ah/config.toml`          | Workspace-level configuration overrides                     | Never loaded. Reported as unread by `ah workspace show` and `ah config --explain`, and imported explicitly by `ah workspace import-legacy-config`. Repository scope is `<repo>/.agents/config.toml`; workspace scope is the selected source's `.agents/workspace.toml` ([Configuration](Configuration.md)).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| DB workspace scope         | Merged between User and Repo                                | Keyed by the `ws_<ULID>` identity. The server merges it into each session's configuration (the session's workspace, recorded at task creation) for the Extensions materialized at launch and `GET /api/v1/sessions/{id}/configuration`; the extras-defaults endpoint selects it by identity. The client merges it into every resolution in an enrolled workspace, from this machine's database or from the server the user named, and a `db-only` source's configuration is exactly this layer. Legacy keys (the integer id as a string) are moved by `ah workspace migrate`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| Detection                  | Highest ancestor with ≥ 1 VCS child; `.ah/` marks a root    | `.ah-workspace`, then the highest ancestor that groups repositories, then the nearest repository. `.ah/` is not a marker, so a member repository's own `.ah/` no longer makes it a workspace ([Workspaces](Workspaces.md#auto-detection-algorithm)).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |

Multi-repo checkouts created by Reprobuild do not use the legacy `.repo/` layout:
each member repository has a real `.git` whose `objects/info/alternates` holds an
**absolute** path into the host-wide clones cache
(`~/.cache/reprobuild/clones/<host>/<org>/<repo>.git/objects`). That cache is shared
by every workspace on the host and also holds other workspaces' branches under
`refs/cache/<workspace>/<branch>`. Older checkouts made by the retired `repo` tool
still symlink each `.git` into `.repo/projects/`. Session preparation must handle
both, and must never delete, move or prune either object store.

## Planned Changes

### Identity

Extend `.ah-workspace` with an `id` and an explicit workspace source declaration.

- **Format.** A workspace ID is a [ULID](https://github.com/ulid/spec), written
  `ws_<ULID>` (e.g. `ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6`). It is opaque: no part of it is
  derived from paths, remotes, or names, so moving a checkout, changing membership
  or selecting a session subset never changes it.
- **Enrollment.** `ah workspace enroll` (or the WebUI) creates the identity and binds
  it to exactly one tenant/team. A copy of the same workspace (another clone, an
  executor's prepared baseline) carries the same `id` and is the same workspace. An
  intentional independent fork runs `ah workspace enroll --new` and gets a new ID.
- **Offline enrollment.** Without a server, enrollment writes the ULID with
  `provisional = true`. ULIDs are collision-resistant, so registration normally
  adopts the provisional ID unchanged and clears the flag. If the server already
  binds that ID to a different team, registration refuses and requires
  `ah workspace enroll --new`; it never silently merges two teams' workspaces. Two
  offline copies of one workspace that register with the same team are the same
  workspace.
- **Trusted enrollment.** Enrollment is performed by an authenticated principal
  with workspace-administration permission on the owning team. It records the
  workspace source (below), the accepted source revision, the project
  materializer the workspace names (below, "Tracked branches"), and the
  enrolling principal. Only an enrolled workspace's accepted revision may install
  server-side contributions (trigger listeners, owned schedules, persistent agents).
  `ah workspace unenroll` revokes that authority without deleting history.
  Checking out a repository, or fetching a new revision of it, never enrolls it.
- **Where enrollment state lives.** On a server, in the workspace catalog
  (`workspaces`), which only its REST API writes and which checks
  workspace-administration permission (the `AdministerWorkspaces` team
  permission, held by team administrators). On a developer machine, in the
  same catalog table of the local database: offline enrollments, and the
  server's answer for enrollments made through it, written by
  `ah workspace enroll`/`register`/`unenroll` and refreshed by
  `ah workspace show`, never through a server the checkout's own
  configuration names. Configuration resolution reads that local record by the
  `.ah-workspace` identity; when the invoking user named a server, the answer
  it gives with the workspace's DB workspace layer refreshes the record first,
  so an unenrollment made elsewhere reaches the next resolution. It never asks
  a server the checkout names
  ([Workspaces → Enrollment and the Workspace Catalog](Workspaces.md#enrollment-and-the-workspace-catalog)).
- **Unenrolled workspaces.** A workspace found by auto-detection, without an
  enrolled `.ah-workspace`, has no `ws_` ID and no server identity. Local tools
  identify it by the path-derived ID of today (`Workspace::id`), which changes
  when the checkout moves.

**Migration** reconciles the three reference families, not a registration that does
not exist:

1. ✓ Give each `workspaces` row a `uid` holding the ULID; existing integer IDs remain
   internal keys so `sessions.workspace_id` and the extras-defaults DB scope keep
   working. Replace **both** name-uniqueness constraints — the global `UNIQUE(name)`
   (the named constraint `workspaces_name_key` on PostgreSQL) and the
   per-organization `idx_workspaces_tenant_unique_name` — with uniqueness per owning
   team, so two teams of one organization may use the same name
   ([Workspaces](Workspaces.md#multi-tenant-scoping)). The replacement keys on
   `COALESCE(team_id, '')`, because `team_id` is NULL for an organization-level
   workspace and NULLs are distinct in a plain unique index, which would exempt
   those rows from the constraint entirely.
   Done by `20261011000001_workspace_catalog`; rows that predate it get random
   identities in ULID form.
2. ✓ Map `tasks.workspace_path` and `sessions.workspace_path` values to workspace IDs
   by detecting the workspace at each recorded path that still exists; unresolvable
   paths keep their path and are reported, never guessed. `channels.workspace_path`
   and the `workspace_path` of a scheduled task's task payload are paths too and map
   the same way. A path maps only to an enrolled identity: a workspace detected there
   without one is reported, because its path-derived ID changes when it moves. The
   identity is the one the checkout's `.ah-workspace` declares, which anyone who can
   write the checkout can set, so it counts only when this machine's catalog holds it,
   in the reference's organization and, when the row records an owning team, that
   team, with its enrollment in force (provisional or enrolled); an identity the
   catalog does not hold, of another team, or whose enrollment was revoked, is
   reported as unresolved. A row that records no owning team maps only when exactly
   one team of its organization could own it; otherwise it is reported for review,
   as step 3 does for names.
3. ✓ Map free-form string workspace references (chat bindings, RBAC, delegated
   agents) by exact name match within the owning team, or by an exact `ws_` identity
   of the catalog; report every unmatched or ambiguous reference instead of creating
   workspaces. A row that records no owning team (the chat tables) may belong to any
   team of its organization, so its name is matched across all of them and more than
   one match is ambiguous. (The scheduled-task payload names its workspace by path,
   so it follows step 2.)

The integer `sessions.workspace_id` maps exactly through the catalog, and the keys of
the DB workspace configuration scope that are the integer id move to the identity,
which is how the scope is keyed. Because that mapping needs no judgement (the integer is
the catalog row's key), the schema migration `20261012000003_workspace_config_keys`
also makes it, on SQLite and on PostgreSQL alike, so hosted databases — where nobody
runs `ah workspace migrate` — are migrated too: a key moves only when it is exactly the
decimal id of a workspace of the same organization whose identity has no entry of that
name yet. Every other key (an id no workspace has, another organization's id, a
non-canonical spelling, an entry whose identity already has one of that name) is left
unchanged and unread; `ah workspace migrate` reports each with its reason, and the
PostgreSQL migration reports their count as a warning in the migration log. A row whose references map to different
identities, or elsewhere than the identity it already records, is a conflict:
reported, not written. `delegated_agent_sessions.workspace_path` is not a reference:
it is the working directory a delegated agent session was materialized into.

`ah workspace migrate --dry-run` prints the full mapping and conflict report before
anything is written. Task and session history keep their original rows: the mapping
is stored in each table's new `workspace_uid` column (migration
`20261012000001_workspace_references`), next to the original value, which is never
rewritten. The command reconciles this machine's database.

### Configuration source and precedence

The workspace repository is normally the root checkout containing membership
metadata and `.agents/workspace.toml`. Configuration may instead come from a named
dedicated repository with a pinned commit and path. Select exactly one source; no
implicit discovery of every sibling's workspace file. Record source repository,
revision, relative path, and origin.

The source is declared by the `[source]` table of `.ah-workspace`:

```toml
[source]
kind = "root"        # the default when no [source] table is present
```

```toml
[source]
kind = "dedicated"
repo = "workspace-config"            # repository directory, relative to the workspace root
rev = "<full 40- or 64-hex commit>"  # pinned; a branch or abbreviated id is refused
path = "agents/workspace.toml"       # file, relative to that repository
```

```toml
[source]
kind = "db-only"     # no workspace file; the DB workspace scope holds the configuration
```

- **root** reads the root checkout's working-tree `.agents/workspace.toml`. Its
  revision is `HEAD` when the file is byte-for-byte its content at `HEAD`, and
  _uncommitted_ otherwise (an edit, an untracked file, a root outside version
  control). An absent file is not an error.
- **dedicated** reads `path` from the pinned commit's tree in the object store of
  `repo`, never from its working tree. A missing commit or path is reported and
  no file is loaded. `repo` and `path` must be relative paths inside the workspace.
- **db-only** reads no file.

A source that cannot be read loads nothing and is reported; no other source is
substituted for it. `ah config --explain` and `ah workspace show` report the
selected source's kind, origin (declared, or the default), repository, revision,
path, and the workspace file's load outcome and trust tier. Distinguish root-repo scope
`.agents/config.toml` from workspace scope `.agents/workspace.toml`, including in
single-repo workspaces, where both files live in the one repository. In a
multi-repo workspace, "repo scope" means the repository selected by
[CLI Repository Selection](CLI-Repository-Selection.md), not the workspace root. A
configuration source outside a session's selected repositories is resolved by the
trusted preparer; it is not thereby exposed to the agent.

Committed configuration holds practice selections (Extensions enablement),
execution profiles, workflow sources/assets, and trigger declarations. It contains
credential references, not secrets, OAuth tokens, grants, receipts, cursors, or
process state. `.ah/` remains untracked local/runtime state.
`.repro/workspace.toml` remains Reprobuild's local active-project state and
`.repro/records/` its mechanically written record store; neither becomes the AH
authored configuration source.

The workspace file is a new **workspace-file scope** placed **below the User scope
and above DB team scope** (highest to lowest):

```text
… 7. DB workspace   8. User   9. Workspace file   10. DB team   11. DB org   12. System
```

Rationale: committed content is shared by everyone who checks the repository out,
so it must not override a developer's own User configuration, and server-side DB
workspace values must be able to override it without pins. That makes DB overrides
visible as ordinary higher-layer values with origins, never silent rewrites of Git.

Its trust tier is **untrusted**, like Repo scope. Enrolling a source revision
(above) raises that revision to the configured tier, so the tier belongs to the
loaded revision rather than to the scope; a later revision fetched from
the remote is untrusted again until it is activated. Concretely, a loaded
workspace file carries the configured tier only when its bytes are the content
of the enrolled commit of the enrolled source (the same repository and path);
an uncommitted edit, another commit, or another file of the enrolled commit is
untrusted. The enrolled source and revision come from the enrollment record,
never from a file inside the checkout. Pins and the security policy
floor apply unchanged. Hosted users may use DB workspace configuration without any
Git repository.

Legacy settings are reported during migration and explicitly imported into the
appropriate file or DB scope, preserving effective values. In practice the only
legacy source with content is the DB workspace scope keyed by integer ID, because
no loader ever read `.ah/config.toml`; a `.ah/config.toml` found on disk is reported
as unread and offered for import, never loaded implicitly. CLI show/preview reports
source selection and migration conflicts.

### Project materializer protocol

✓ Implemented by WA2: the protocol, the preparer and its shared checks
(`crates/ah-project-materializer`), the plain Git adapter
(`crates/ah-git-materializer`), the conformance suite and `ah workspace materialize`.

A registered, versioned materializer descriptor contains an executable argv,
protocol version, configuration, and required capabilities; the configuration
is validated against the configuration schema the materializer's `describe`
publishes. Selection of a materializer uses normal trusted configuration/extension
activation; a downloaded workspace cannot cause arbitrary host script execution
through discovery. A descriptor is registered from exactly three places:

- **Built in:** `plain-git`, the plain Git adapter, which `ah` serves itself
  (`ah __project-materializer plain-git`, an internal mode dispatched before
  anything else runs), so it exists wherever `ah` is installed. The same adapter
  is also the standalone `ah-git-materializer` executable.
- **Trusted configuration:** `[project-materializers.<id>]`
  ([Configuration](Configuration.md#project-materializersid-sections)), honoured only
  when every key of the entry comes from a layer of the configured trust tier
  (System, User, the database layers, or the workspace file at its enrolled
  revision). An entry a repository scope, an unenrolled workspace file, the
  environment, `--config` or a flag declared or changed is refused as a whole and
  reported with the offending scopes. ☐ Planned (WA9 in the
  [implementation campaign](../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org)):
  installing an executable is not the same
  authority as selecting one: on a multi-tenant server the keys that decide what
  runs and what it may reach (`argv`, `protocol-version`,
  `required-capabilities`) are honoured only from the deployment's own layers
  (System, User). The organization, team and workspace database layers and the
  workspace file may select an installed id and set its `config`, which is data
  validated against the schema `describe` publishes, never an executable or an
  argument template; an entry whose executable keys come from them is refused.
  On a single-user installation the database layers are the operator's own and
  hold the full entry. Not built: the registry does not yet restrict executable
  keys to the deployment's layers.
- **Extension activation:** a `[[project_materializers]]` part (`id`, an
  Extension-relative `executable`, `args`, `protocol_version`,
  `required_capabilities`) of an installed Extension whose enablement
  (`extensions.<name>.enabled`) only configured-tier
  layers set ([Extensions](Extensions.md)).

The registry never reads a checkout's files. Capabilities form a closed vocabulary:
`network.fetch`, `credentials.repository`, `git.submodules` and `build-hooks`; the
preparer grants the first three, narrowed to what the descriptor declares, and
refuses `build-hooks` until build hooks get their explicit authorization.

Rust types for the protocol are named `ProjectMaterializer*`. The existing
`ah_delegated_agent_workspace::Materializer`, which builds a delegated agent's
workspace from its template, is unrelated and keeps its name.

The process protocol consumes one JSON request on stdin and emits one JSON response
on stdout; diagnostics go to stderr. Every request and response is defined by
[`Schemas/project-materializer.v1.schema.json`](Schemas/project-materializer.v1.schema.json),
with golden documents in `Schemas/project-materializer.v1.golden/`. A request
carries `protocol_version` (1), `operation`, optional `config` and `params`; a
response carries `protocol_version`, `operation` and either `result` or `error`
(`{code, message}`). A request in a version the materializer does not speak is
answered with the error code `unsupported-protocol-version` and the
`supported_versions`; the client surfaces it, a response in another version, and
a descriptor declaring another version as one typed error
(`ProjectMaterializerError::UnsupportedProtocolVersion`).

✓ No error `message` carries the user information of a URL (SEC-664): a
request, a membership file, a Reprobuild repo fragment or a plan may write a
repository URL with a credential in it (`https://user:token@host/…`), and a
refusal or a fetch diagnostic may quote it. Every error response of the
adapter side (`serve`) passes through one redaction
(`ah_project_materializer::redact::redact_userinfo`), given every URL of the
request, which removes a URL's user information wherever the message quotes
the URL, cuts it at a space in its password, or repeats it without its scheme
as ssh does (`user:token@host: Permission denied`); `https://user:token@host/repo`
is reported as `https://host/repo`. The Reprobuild adapter's errors pass
through it too, given also the fetch URLs its projects declared, and so does
the credential broker's log line for a grant it holds no HTTP credential for.

Resolution is split from planning so that planning can be pure:

| Operation     | Network and writes                                                       | Request/result contract                                                                                                                                                                                                                                    |
| ------------- | ------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `describe`    | None                                                                     | Protocol/schema versions, supported platforms, and capabilities.                                                                                                                                                                                           |
| `resolve`     | Network allowed; writes only to a preparer-owned cache path              | Given a workspace source and revision, fetch the membership metadata at that revision and resolve every remote ref the selection could need to a commit. Returns a content-addressed resolution snapshot.                                                  |
| `plan`        | None (verified by running it with no network and a read-only filesystem) | Given a resolution snapshot, projects and optional repository selection: the project catalog, dependency closure with the reason each repository was added, stable repo IDs, relative paths, URLs, pinned commits, build inputs, and required credentials. |
| `materialize` | Network and destination writes                                           | Given the authorized plan and destination, create repositories and prepared assets; return actual commits, layout, dependency links, and verification evidence.                                                                                            |

A resolution snapshot is content-addressed: its `id` is `sha256:` of the canonical
JSON (keys sorted, no insignificant whitespace) of its other fields, and the
preparer recomputes it before `plan` sees the snapshot. A plan lists the requested
projects, the catalog, the closure (each repository's ID, path, URL, ref, pinned
commit, `depends_on`, credential reference and reasons — `project`, `selected`, or
`dependency` of another; and the branches the workspace event feed
tracks, `track`), build inputs, required credentials and required
capabilities. `materialize` returns each repository's path and commit, the
dependency links, and `git-head` evidence (`HEAD` and its tree) per repository.
A `plan` that selects no project answers the catalog alone, with an empty
closure: that is how a server learns a workspace's projects before it plans
them all (the workspace event feed's sweep, below).

✓ The preparer records every snapshot it resolves under its state directory
(`snapshots/`, indexed by materializer and source repository and revision, and
by materializer and the commit the source resolved to). ☐ Planned (WA9):
every index key also
carries the digest of the materializer's resolved descriptor and configuration
(its executable identity and its settings, such as `plain-git`'s
`membership-path`), and on a server the workspace the resolution was made for
(organization, team and `ws_<ULID>`), so a lookup finds only a snapshot resolved
for that workspace under the configuration it has now; identical snapshot bytes
are still stored once. Not built: index keys carry neither the workspace nor the
configuration digest, and a server keeps one index for all organizations. A pure
[execution profile preview](Execution-Profiles.md#pure-preview) plans from the
latest recorded snapshot instead of calling `resolve`, which fetches: locally by
the checkout and `HEAD` (what `ah workspace materialize` resolves), on a server
by the enrolled commit. A recorded snapshot is verified against its content
address when it is read. Recording is the preparer's own write, so the
conformance suite's "`resolve` writes only to the cache" check excludes it.

**Path-prefix selections (schema version 2).** ✓ Implemented by NSP1 of the
[Named Starting Points campaign](../milestones/2026-11-13-Named-Starting-Points.milestones.org)
([Named Starting Points](Named-Starting-Points.md#definition-serves-nsp-areq1-nsp-areq2-nsp-areq5)).
Within protocol version 1 the schema has a revision, `schema_version`, which
`describe` reports (an integer; absent means 1). Schema version 2 adds
path-prefix selections of a monorepo:

- A `plan` request may carry `paths`: `{repository, prefixes}`, path prefixes of
  **one** repository of the selection (the `repositories` subset when one is
  given, else a member of a selected project). A prefix is relative to the
  repository's root and `/`-separated, with no empty, `.`, `..` or `.git`
  component.
- The materializer answers `unknown-path` for a prefix that names no directory
  of that repository at its pinned commit, and `unknown-repository` for a
  repository outside the selection.
- The closure is exactly the closure without `paths`: the whole repository is
  materialized. The plan reports `path_selection` — the repository, the
  prefixes and `isolation`, whose only value is `focus-only`. A path subset
  focuses but does not isolate (Named Starting Points, NSP-AREQ11): the excluded
  paths stay in the repository and readable, and enforced isolation applies to
  whole repositories only.
- The plan's `path_selection` also reports the prefixes' **build inputs**
  (`inputs`, added by NSP6; absent when there are none): the other directories
  of the repository the selected paths need to build, sorted and unique, none
  equal to or below a prefix. A sparse session subset of the subset holds the
  prefixes and these, and Git's cone rule adds the files directly in the
  repository's root and in each directory leading to one (manifests, lock
  files), which therefore need no declaration. The plain Git adapter reads
  them from the membership file: a repository's
  `[repositories.<id>.path-inputs]` table maps a directory to the directories
  it needs (`"apps/web" = ["libs/ui"]`), and the inputs of a selection are
  those of every declared directory that holds a prefix or lies below one,
  transitively over the inputs added. An input the repository lacks at the pinned commit is refused
  with `unknown-path`, naming it as a declared input.
- The preparer (`ProjectMaterializerPreparer::plan_with_paths`) refuses to send
  `paths` to a materializer whose `describe` reports a schema version below 2
  (`ProjectMaterializerError::UnsupportedSchemaVersion`, naming the version it
  reported and the version needed), and refuses a plan whose `path_selection`
  does not answer the request, or that reports one when none was asked for,
  and one whose `inputs` are not sorted, unique paths inside the repository
  outside every prefix.
- The plain Git adapter reports schema version 2. Its `resolve` records each
  repository's directories at the pinned commit in the snapshot
  (`directories`), so `plan` checks the prefixes as a pure function of the
  snapshot; a snapshot recorded before (without `directories`) is refused for
  a path-prefix plan with a reason asking for it to be resolved again. A
  snapshot of a repository with very many directories grows accordingly.
- The conformance suite's `path-prefix-plan` check: with a materializer that
  reports schema version 2 or more, it plans the fixture's path selection and
  checks the focus-only `path_selection` and the unchanged closure, and that a
  prefix the repository lacks is refused with `unknown-path`; with one that
  reports schema version 1 (or no `schema_version`), it checks that the
  preparer refuses to send it `paths` with `UnsupportedSchemaVersion` naming
  version 1, before invoking it, and that the materializer itself refuses a
  `plan` carrying `paths` when one is sent to it directly (a schema-version-1
  materializer must refuse the field, never plan the whole selection and
  ignore it). The check passes only when both refusals happen.
- The Reprobuild adapter (WA2b) reports schema version 1 and refuses `paths`:
  path-prefix selections of a Reprobuild-defined workspace wait for a later
  milestone.

**Isolation of each operation.** `describe` and `plan` run in the Linux session
sandbox (`sandbox_core::SessionSandbox`): an isolated network in which only
`localhost` resolves, a read-only host view, and an empty scratch directory as the
only writable path, which must still be empty afterwards; the request reaches
stdin from a file the sandbox cannot see. Where no sandbox is available (other
platforms, or a host without unprivileged user namespaces), the preparer refuses
to run them unless its caller opted into the fallback. Only the interactive
`ah workspace materialize` opts in: it runs them unconfined, warns on stderr and
reports `Plan isolation: unconfined` (`plan_isolation` in JSON). Nothing a
checkout contains selects the fallback; hosted and other unattended preparation
never opts in, and the conformance suite fails `plan-is-pure` when `plan` did not
run in the sandbox.

✓ (WA5) `resolve` and `materialize` run confined by default
(`PreparerOptions::fetch_isolation`), in the same session sandbox:

- **Writes.** `resolve`'s only writable path is the materializer's cache
  directory (also its working directory and `HOME`); `materialize`'s is its
  staging directory, with the cache readable but not writable. A write anywhere
  else fails (`EROFS`, or `ENOENT` for a host path the sandbox does not show).
- **Reads.** The system paths, the materializer's own directory, the workspace
  source when it is a local path or `file://` URL, the cache (for
  `materialize`) and the local remotes the caller declares it trusts
  (`PreparerOptions::readable_paths`; a server or test names the directories
  of its `file://` remotes and their alternates). The home directory, `~/.ssh`,
  the SSH agent socket and the host's Git configuration are not visible; Git
  runs with no system or global configuration and never prompts. The sandbox
  replaces `/tmp` and `/dev/shm` with private mounts, so a readable path below
  either is refused rather than silently missing.
- **Network.** Network access only when the descriptor declares
  `network.fetch` and the preparer grants it; otherwise a private network with
  only loopback. ☐ Planned (WA9): on a multi-tenant server a granted fetch
  leaves only through an egress proxy of the preparer, which applies the
  server's rule for tenant-supplied destinations
  ([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#the-servers-network-position)):
  every connection, including a redirect's and a submodule's, goes to a vetted,
  pinned global address unless the deployment allow-lists the host or network
  (a private mirror). Not built: a granted fetch shares the server host's
  network with no destination check. Until WA9 lands, an operator of a
  multi-tenant server must block, at the host, every destination a tenant must
  not reach (instance metadata, internal services). A developer machine grants the host network.
- **Credentials.** Only through the preparer's credential broker (below), for
  the repositories whose credential reference the caller releases.

Where no sandbox is available the fetch fails: there is no automatic fallback.
Only a caller acting for its own user may choose to run them unconfined
(`Isolation::Unconfined`), as the interactive `ah workspace materialize` does;
it reports `Fetch isolation: unconfined` (`fetch_isolation` in JSON). Confined,
the sandbox's PID namespace ends with the operation, so a timeout, a
cancellation or the materializer's exit kills everything it started;
unconfined, each operation runs in its own process group, which those events
kill. The conformance suite runs fetches unconfined on purpose: its filesystem
diff must see what a materializer would write on its own, and confinement is
the preparer's policy, checked by `e2e_wa5_materializer_fetches_are_confined`.

**Scoped repository credentials.** The caller passes the credential references
the admitted execution contract releases (`CredentialRelease`: the references
and a `CredentialSource` that holds their secrets). The preparer scopes each
reference to the URLs of the repositories that need it — for `materialize`, the
authorized plan's repositories naming it; for `resolve`, which reads the
membership itself, the caller's `ResolveScope`, never a URL the materializer
names. (A server does not resolve at dispatch: it materializes the snapshot the
admitted contract recorded; see "Server-side preparation under the admitted
contract".) When `credentials.repository` is granted and something is
in scope, a broker serves the confined Git's credential requests over a Unix
socket in a private `0700` directory that the sandbox reaches read-only (a
socket on a read-only mount can be connected to, not bound, replaced or
unlinked). It speaks the protocol of Git's own
[`git-credential-cache--daemon`](https://git-scm.com/docs/git-credential-cache),
so Git uses its stock client (`credential.helper = cache --socket <path>` and
`credential.useHttpPath = true`, passed through `GIT_CONFIG_COUNT`). A request
for a URL in scope gets that repository's credential; any other request gets
nothing and is logged. Secrets never appear in the sandbox's files, argv or
environment. HTTP(S) Basic credentials are what the broker serves; SSH remotes
get no credential in a confined fetch.

**Checks shared by every adapter**, applied by the preparer:

- `resolve` writes only to the preparer-owned cache (enforced by its sandbox,
  and verified unconfined by the conformance suite's filesystem diff) and
  returns a content-addressed snapshot.
- Before anything is written, the plan is judged: final materialization must
  match the authorized plan, so reject unknown projects, path traversal, absolute
  or overlapping roots (and empty, `.` or `.git` components), symlinked
  destinations, unsupported capabilities, dependencies, reasons or credentials
  outside the closure, an incomplete closure, a plan of another snapshot, and
  dependencies outside the grant (when a grant is given; WA4's profiles give
  one).
- An existing non-empty destination is refused right before `materialize` would
  be invoked, unless the invocation key already published it there.
- The result must match the authorized plan: the same repositories at the same
  paths and commits, the plan's dependency links, `git-head` evidence for each;
  and on disk every planned repository is a real directory (no symlink on the
  way) that is the top level of its own Git repository at the pinned commit with
  the reported tree, and nothing else exists outside the repositories. ☐ Planned
  (WA9): its working files match that tree in content and mode (no modified,
  deleted or untracked file inside it, and no repository-local Git
  configuration, hook or alternate the plan did not produce). Not built: the
  check does not yet look inside a repository beyond its top level, `HEAD` and
  tree. Prepared assets and a dirty delta are
  published only through their own verified manifests, never as differences the
  adapter left behind.

**Durable invocation keys and publication.** Materialization writes into a fresh
staging directory beside the destination (`.<name>.ah-materialize-<key>-…`),
which is renamed onto the destination only after the result is verified, so a
failure leaves nothing to resume and never launches an agent into a partial
workspace. Every materialization runs under an invocation key (by default derived
from the plan's content address and the destination). The preparer records the
key's state durably in its state directory — started (with the staging
directory), verified, published or failed — so a retry with the same key and
plan, also after a preparer restart, returns the published result without
invoking the materializer, finishes a publication interrupted after
verification, or discards a killed attempt's staging directory and starts again.
A key reused for another plan or destination is refused. A cancelled or killed
`materialize` publishes nothing.

Invoke argv directly, never through a shell; a configured `argv[0]` is an
absolute path or a bare program name looked up on `PATH`, never a path relative
to the working directory, which a checkout could supply.

**Trust model.** A registered materializer is trusted code (on a multi-tenant
server, once WA9 restricts executable keys): registration (above) is the gate, and a checkout cannot pass it. Every operation still runs confined
(✓ WA5 for the fetching half): `describe` and `plan` purely, `resolve` and
`materialize` with destination-only writes (`resolve` confined to the cache,
`materialize` to its staging directory with a read-only view of the cache),
network only with `network.fetch`, and only the scoped repository credentials the
admitted contract releases for the plan ("Isolation of each operation" above).
On top of that, nothing is _published_ unless its layout, commits and trees
match the plan:
`materialize` is pointed at the staging directory, which is inspected before it
is renamed onto the destination. Remaining limits: the broker serves HTTP(S)
credentials only, the interactive `ah workspace materialize` runs fetches
unconfined with its user's own rights, which it reports, the inspection does
not yet look inside a repository beyond its `HEAD` and tree (☐ WA9, "Checks
shared by every adapter" above), and on a multi-tenant
server the three multi-tenant safeguards marked ☐ (WA9) above are not built: the egress
proxy, executable keys from the deployment's layers only, and snapshot index
keys per workspace and configuration.

A multi-tenant server's repository state fetcher, which fetches the URLs a
membership declares for the workspace feed, never fetches with the server
account's own credentials
([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#the-servers-own-credentials)).
As amended in RSF-M2 (_Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._), it fetches a
repository whose membership names a credential reference with the secret of
that reference from the same repository credential store, for that
organization's remote alone, served by the same broker scoped to the
repository's URLs
([Repository-State-Fetcher.md § Credentials](Repository-State-Fetcher.md#credentials),
"Per-tenant credentials"); a repository naming none is fetched anonymously.
Build hooks require the same explicit authorization as other executable
workspace assets.

CLI ([`ah workspace materialize`](CLI/workspace.md#ah-workspace-materialize)):

```text
ah workspace materialize [OPTIONS] <DESTINATION>

OPTIONS:
  --source <REPO@REV>      Workspace repository and source revision (default:
                           the workspace root checkout at HEAD).
  --project <NAME>         Project selection; repeatable.
  --repo <ID>              Optional repository subset; repeatable.
  --materializer <ID>      Registered materializer implementation (default plain-git).
  --invocation-key <KEY>   Durable invocation key (default: derived from the plan
                           and the destination).
  --dry-run                Run describe/resolve/plan; print the plan and required
                           grants; write nothing.
  --format <text|json>     Output format.

ARGUMENTS:
  DESTINATION           Prepared workspace root. Must not exist or must be empty.
```

**Plain Git adapter.** Membership is a TOML list of repositories with paths, URLs
and refs; no build hooks. It ships first and is the reference implementation that
the conformance suite is developed against. The membership file lives in the
workspace source repository (`.agents/projects.toml` unless the descriptor's
`config` sets `membership-path`):

```toml
[repositories.lib]
path = "libs/lib"
url = "https://git.example.invalid/acme/lib.git"
ref = "v2.1.0"                # branch, tag or commit; default HEAD
track = ["main", "release"]   # branches the workspace event feed follows (optional)

[repositories.app]
path = "app"
url = "https://git.example.invalid/acme/app.git"
depends-on = ["lib"]
credential = "acme-git"       # a credential reference, never a secret

[projects.web]
description = "The web application"
repositories = ["app"]
```

The keys of a repository are `path`, `url`, `ref`, `depends-on`, `credential` and
`track`; a project's are `description` and `repositories`. Any other key is an
error, so a build hook cannot be declared. `resolve` fetches
the source revision and every repository's ref into bare repositories of the
cache and pins each to a commit; `plan` computes the closure under `depends-on`;
`materialize` makes self-contained clones (no alternates, no hard links) checked
out, detached, at the pinned commits.

**Tracked branches.** ✓ Implemented by WA2. `track` declares the branches of the
repository that the workspace event feed follows
([Workspace Feed → What the feed carries](Workspace-Feed.md#what-the-feed-carries)). It
affects neither the closure nor what is materialized. Each entry is a branch
name, written without `refs/heads/` and valid under
[`git check-ref-format --branch`](https://git-scm.com/docs/git-check-ref-format);
an entry that is empty, carries a `refs/` prefix, contains a glob character
(`*`, `?`, `[`) or repeats another entry is an error of the membership file.
`track = []` declares that the repository is not followed. When `track` is
absent, the repository's `ref` is followed if `resolve` finds it to be a branch
of the remote (`refs/heads/<ref>`); an absent `ref` follows the branch the
remote's `HEAD` names. A `ref` that is a tag or a commit follows nothing. A
listed branch that the remote lacks is not an error: the feed records it when it
appears. `resolve` records the tracked branches of every repository in the
snapshot, and `plan` reports them as each repository's `track` (an array of
branch names, possibly empty) for each repository of the closure; the schema
makes the field optional, so a materializer that predates it reports nothing
tracked. Consumers check the entries with the same rules
(`ah_project_materializer::track`). A server builds the feed's sweep list from
the enrolled workspace's membership: it plans every project of the catalog at
the accepted source revision through the workspace's materializer, and each
repository's URL and non-empty `track` become one tracked repository; a
repository that no project reaches is not followed. The catalog records the
accepted revision as a commit and not the source's location, so the server
plans from the resolution snapshot its preparer recorded for that commit (as a
[pure preview](Execution-Profiles.md#pure-preview) does) rather than resolving
it; a workspace whose accepted commit was never resolved into the server's
project materializer directory has nothing to sweep yet. The workspace
names its materializer: the enrollment records its `id` (`plain-git`,
`reprobuild`, …) beside the accepted source and revision
(`AcceptedSource::materializer`, the `workspaces.source_materializer` column,
`materializer` of the enrollment request and of the catalog's source, `ah
workspace enroll --materializer`), and an enrollment that names none uses the
built-in plain Git materializer. The id is only a name: the server looks it up in
its **own** registry (the built-in adapter and the trusted
`[project-materializers.<id>]` entries, whose executable keys on a multi-tenant
server are to come only from the deployment's layers, above; ☐ WA9, today the
tenant's database layers can supply them too), so, once WA9 lands, a workspace never
chooses what runs on the server. The sweep plans each
workspace from the snapshot _its_ materializer recorded for the accepted commit,
and execution profile previews plan through the same one
(`ah_rest_server::workspace_materializers`). A workspace that names a
materializer the server cannot run (not registered, or registered but unable to
start) is logged and is part of the sweep's report
(`TrackedDeclarations::unswept`, returned by
`CommitProducer::sweep_declarations`) with the reason, and is never planned through
another materializer: planning a Reprobuild workspace with the plain Git adapter
would read the wrong membership file and silently follow nothing. ✓ Implemented by
WA2b. The server's contract preparation selects the workspace's materializer the
same way (☐ WA3; see "Server-side preparation under the admitted contract").

**Reprobuild adapter.** ✓ Implemented by WA2b (all twelve conformance checks pass on
Linux, `plan-is-pure` included; on macOS, which has no session sandbox, eleven pass and
`plan-is-pure` is reported as not verified)
(`crates/ah-reprobuild-materializer`, the standalone `ah-reprobuild-materializer`
executable, registered like any materializer and named `reprobuild`). It maps
Reprobuild's projects, repo-sets, repo fragments and lock records onto the
protocol through Reprobuild commands, without a parser of Reprobuild's metadata in
AH and without mutating the user's active project set or the host-wide clones
cache. The workspace source is the workspace's **metadata repository**
(`projects/`, `repo-sets/`, `repos/`, `url-prefixes/`, `snapshots/`). The
commands it runs (`reprobuild-pm/spec/CLI/workspace.md`), and the upstream
requirements they close (reprobuild-pm issues, deleted when fixed):

| Need                                                                                   | Command                                                                                                                                   |
| -------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| the projects a metadata revision defines (the protocol's catalog)                      | `repro ws projects list --json` in a checkout of the revision the adapter makes in its cache                                              |
| the repositories of one project, in union order, with `fetchUrl`, `revision`, `branch` | `repro ws projects resolve --at=<commit> --json <name>` in the bare metadata repository of the cache (no working tree)                    |
| a project at recorded pins                                                             | `repro ws restore <metadata checkout> <scratch> --projects=<name> --at=<commit> (--snapshot=<name> \| --record=<key> [--record-store=…])` |

Registered through trusted configuration
([`[project-materializers.<id>]`](Configuration.md#project-materializersid-sections)),
for a user's `ah workspace materialize --materializer reprobuild` and, in an
organization, team or workspace database layer, for a server's workspaces that
name it:

```toml
[project-materializers.reprobuild]
argv = ["/opt/agent-harbor/bin/ah-reprobuild-materializer"]
protocol-version = 1
required-capabilities = ["network.fetch"]
config = { repro = "/opt/reprobuild/bin/repro", pins = { web = { snapshot = "release" } } }
```

- **Closure and reasons.** A project and a repo-set are one namespace in
  Reprobuild (`sets list`), so the catalog lists both. Resolving each name gives
  its closure; the plan's reasons are the projects that reach a repository (a
  repo-set shared by two projects puts each of its repositories in the closure
  once, with a reason per project). A repo fragment declares identity and
  placement, never dependencies (`reprobuild-pm/spec/Workspace-Manifests.md`
  §"`repos/<repo>.toml`"), so no repository `depends_on` another.
- **Pins.** A repository is pinned to the tip of the branch its fragment declares
  (or the commit its fragment pins), fetched into the cache like the plain Git
  adapter does. The descriptor's configuration (`describe` publishes its schema)
  may instead name, per project, a lock source: `pins = { web = { snapshot =
"rel" } }` or `{ record = "PROJECT/REPO@SHA", record-store = …,
record-store-at = … }`. `resolve` then runs `repro ws restore` into a scratch
  directory of the cache and pins each repository to the commit `repro` checked
  out and verified; a source `repro` refuses (a missing snapshot, a record that
  does not pin a member) fails `resolve`. `materialize` clones each planned
  repository at its pinned commit, as the plain Git adapter does: the plan, which
  the preparer has authorized, already carries Reprobuild's answer.
- **No host state.** Every `repro` runs with a clone pool the preparer owns
  (`REPRO_WORKSPACE_CLONES` set under the cache), never the host's, argv only and
  without terminal prompts. The commands used create no workspace membership:
  `ws projects list|resolve` only read, and `ws restore` writes its membership
  into the scratch destination. The user's `.repro/`, the clones cache's refs and
  its borrower list are unchanged by `resolve`, `plan` and `materialize`
  (`e2e_wa2b_reprobuild_preparation_leaves_host_state_untouched`).
- **Tracked branches.** A repository's `track` is the one branch its fragment
  declares (`branch` in the resolve report: the fragment's `mainline`, directly or
  through its profile) and is empty when the report carries none. Reprobuild
  resolves a mainline for every valid fragment, so today every repository has one
  (the older notion of a fragment with no branch does not exist; recorded in
  reprobuild-pm issue `2026-11-17-mainline-false-is-accepted-and-reported-as-the-branch-false`).
- **Reprobuild version.** The adapter needs Reprobuild 0.2.13 or newer (the first
  release with `ws projects resolve --at` and `ws restore`); the dev shell pins
  the `repro` its tests use (the organisation's pin, metacraft-github-actions
  `pins/reprobuild.json`) and the tests refuse an older one.
- **Remaining upstream gap.** Reprobuild cannot list the projects of a metadata
  revision without a working tree
  (reprobuild-pm issue `2026-11-17-projects-list-cannot-read-the-projects-of-a-metadata-revision`),
  so `resolve` runs `projects list` in a content-addressed checkout of the
  revision it makes in its cache and switches to `--at` when that exists.

AH owns the protocol and authorization; materializers own their membership and
build conventions. A conformance suite, runnable against any materializer
executable, checks the protocol contract (schemas, version refusal, purity of
`plan`, refusals, retry idempotence) so the two adapters and third-party
materializers are held to the same rules. It is the library
`ah_project_materializer::conformance` and the `ah-materializer-conformance`
binary (`--source REPO@REV --project NAME … -- <materializer argv>`), and runs
through the production preparer: `describe` conforms, an unknown protocol version
is refused, `resolve` writes only to its cache and is repeatable, `plan` is pure
(sandboxed) and deterministic and passes the shared checks with the expected
closure, an unknown project is refused with `unknown-project`, a non-empty
destination is refused before invocation, `materialize` matches the plan, a retry
with the same key after a preparer restart is idempotent, a killed
`materialize` publishes nothing, and path-prefix selections behave as
"Path-prefix selections" above states (`path-prefix-plan`).

### Full workspace starting points and session subsets

Extend starting-point descriptors from one repository/commit to a workspace source
revision, resolved repository commit map, dependency closure, materializer/version,
build recipe, and platform/toolchain. Preserve existing clean, dirty, delta, image,
and filesystem-provider semantics; dirty state is captured per repo under the
existing cross-environment rules. Cache keys exclude incidental paths but include
semantic preparation inputs and the tenant.

The descriptor is `WorkspaceStartingPointDescriptor`
(`crates/ah-domain-types/src/workspace_starting_point.rs`). Its cache key is
`wsp1-` and the SHA-256 of the canonical JSON of a derivation version, the tenant
and the semantic inputs: the workspace source (`ws_<ULID>` or canonical URL) and
its commit, each repository's commit and path, the closure as a set, the
materializer id, version and protocol version, the recipe's commands and
environment, the OS, architecture and toolchain identities, and, for each
repository whose captured state is not its clean commit, a versioned digest of
that state: tracked modifications and modes, deletions, and the admitted
untracked content. Two preparations at the same commits with
different dirty trees therefore never share a key. Incidental locations (the
checkout, the preparer cache, the materializer executable) are stored beside the
inputs and never hashed.

This extends the single-repository starting-point layer, whose own launch
integration is still partial (M7, M8, M15, M23 and M52 in
[the Session Starting Points plan](../milestones/Session-Starting-Points.plan.org)).
WA3 depends on that integration rather than redefining it.

**Preparing a session subset.** A session subset is the workspace a session
works in when it may see only part of a full workspace baseline: a branch of the
baseline in which the repositories outside the selection are parked and hidden.
It is not the session viewer, the UI that shows and steers a running session
([`ah session view`](CLI/session.md#ah-session-view)). The goal is speed: a
session must not pay for copying or scanning the repositories it does not use.

1. Prepare a full workspace baseline under its own preparation principal, and
   keep it immutable.
2. Create the session instance as a **branch** of the baseline, so warm build
   artifacts of every repository are present at their original relative paths.
   The baseline is captured with
   [`ah snapshot create`](CLI/snapshot.md#ah-snapshot). It uses the provider
   that the shared selection picks for the host and the baseline's root
   ([CLI FS Snapshot Provider Selection](CLI-FS-Snapshot-Provider-Selection.md),
   `ah_fs_snapshots::provider_for_kind`), honouring the deployment's
   `fs-snapshots` setting. The instance is made by the branch-creation
   operation every launch path composes,
   [`ah branch create --from-snapshot`](CLI/snapshot.md#ah-branch)
   ([Composable Branch + Agent Workflow](Composable-Branch-Agent-Workflow.md)).
   That operation branches with the provider that captured the snapshot, and
   only that provider. The instance is a root branch: the baseline snapshot
   is of a directory, not of a branch. It is removed with `ah branch delete`.
   Every later step that reads or writes the instance runs **inside the
   branch**, through [`ah branch exec`](CLI/snapshot.md#ah-branch-exec):
   parking (step 3), verification (step 5) and the cache delivery a named
   starting point adds. Each step therefore sees the branch where every
   command launched in it does. Session subsets have no provider selection,
   provider code or launcher of their own. The provider is one of:

   | Platform | Copy-on-write providers for session subsets                                                           |
   | -------- | ----------------------------------------------------------------------------------------------------- |
   | Linux    | ZFS clone (through the snapshots daemon), Btrfs snapshot, AgentHarborFS branch (FUSE)                 |
   | macOS    | AgentHarborFS branch (FSKit); ZFS clone is experimental and hidden: used only when explicitly enabled |
   | Windows  | AgentHarborFS branch (WinFsp)                                                                         |

   AgentHarborFS's interpose mode is experimental on all three platforms. It
   is used when the deployment names it
   (`fs-snapshots = agentharborfs-interpose`), and on macOS as the transport
   when FSKit is unavailable
   ([FS Snapshots Overview](FS-Snapshots/FS-Snapshots-Overview.md#providers-by-platform)).
   An interpose branch is visible only to the processes bound to it.
   `ah branch exec` binds the processes it starts, and their descendants
   inherit the binding
   ([snapshot.md § Branches isolated by process interposition](CLI/snapshot.md#branches-isolated-by-process-interposition)).
   An interpose branch therefore serves a session subset as any other branch
   does. On Windows an interpose branch needs the long-lived interpose daemon
   other platforms have. Until Windows has one, naming interpose there is a
   reason to fall back (see the fallback paragraph below), not a WinFsp
   branch.

   The instance is the root of the session's own branch tree. A process in
   the session may create branches. Each one is a child of the branch it was
   created in, with a lifetime of its own: deleting the instance does not
   delete it
   ([snapshot.md § Branches inside branches](CLI/snapshot.md#branches-inside-branches)).
   Such a branch records the session that created it and its parent, and
   after the instance is gone `ah branch list` shows it as a root marked
   `parent <id> (deleted)`. It is a cleanup obligation of its own
   ([Task-Resource-Management.md § 1](Task-Resource-Management.md#1-model-tasks-branches-resources-providers)),
   not reclaimed with the session: like any branch it is closed by the user
   or a managing agent acting on the level-triggered cleanup candidates
   ([§ 6](Task-Resource-Management.md#6-branch-lifetime-and-user-facing-management), "Cleanup candidates as
   level-triggered inbox notifications";
   [Agent-Session-Supervision.md § Relationship to resource and session lifetime](Agent-Session-Supervision.md#relationship-to-resource-and-session-lifetime)).
   A session that runs in such a branch is supervised like any other: its
   obligation stays open until an authorized terminal action, whatever became
   of the branch's parent or of the session that created the branch
   ([SS-2](Agent-Session-Supervision.md#ss-2-remain-open-until-proven-terminal),
   [SS-6](Agent-Session-Supervision.md#ss-6-a-lost-or-stopped-execution-does-not-close-the-obligation)),
   and after a crash or restart the supervisor reconciles it with every other
   open obligation ([§ 4](Agent-Session-Supervision.md#4-reconciliation-and-exclusive-recovery)).
   Approved by Zahary Karadjov, 2026-11-25 (HC1).
   It sees what its parent saw at the same paths, including the parking
   directory. The session's sandbox, and so its hidden paths, cover every
   process in the tree. Under hosted placement the session reaches only its
   own subtree: no branch or snapshot operation reaches the baseline, a
   sibling instance or anything above the instance
   ([AgentHarborFS Control Messages § Bound control channels](AgentHarborFS/AgentHarborFS-Control-Messages.md#bound-control-channels)).

3. Rename each repository outside the selection and its dependency closure into
   the instance's **parking directory**, `<session-root>/.ah-parked/<repo-id>`.
   The parking directory is on the same filesystem, so each move is one `rename(2)`
   regardless of repository size.
   On ZFS and Btrfs a move is one `rename(2)` of metadata. On AgentHarborFS a
   renamed directory takes its lower-layer contents with it, copied up into the
   branch first: a clone where the backstore can make one, bytes otherwise
   ([AgentHarborFS.md](AgentHarborFS/AgentHarborFS.md) § "Copy-up Triggers & Whiteouts", Renames).
   The session reports the parking time it took.
4. Add the parking directory to the session sandbox's `hidden_paths`
   ([Sandbox Spec](Sandboxing/Sandbox-Spec.md) `FilesystemPolicy`), which covers it
   with an empty mount on Linux and denies it on macOS and Windows. On Linux the
   parked directory's hiding is met through the session sandbox the executor
   launches the session in (`e2e_wa3_hosted_selection_hides_every_copy` and the
   other session-sandbox tests in `crates/ah-session-subset/tests/`). The
   standalone `ah sandbox` path-class cell for Linux is a measured gap (measured
   2026-11-16): `ah sandbox` without `--static` does not enforce the path classes
   there, so `test_parked_directory_is_hidden_on_every_platform` in
   `crates/ah-cli/tests/sandbox_path_classes.rs` fails for it, as do four other
   path-class tests of that file (issue
   `issues/2026-11-16-ah-sandbox-on-linux-does-not-enforce-the-path-classes-sandbox-path-classes-tests.org`,
   owned by the Sandbox Profiles track). macOS and Windows are not yet measured
   for this test.
5. Verify the layout and publish the session root before the first sandboxed
   command starts. Hidden paths are applied by path each time a sandboxed command
   starts, and a path that does not exist then is skipped. A command started
   before parking would therefore see the excluded repositories at their original
   paths and, after the renames, in an uncovered parking directory inside its
   writable workspace. Parking renames only children of the session root, so the
   root's device/inode pin does not detect a late rename.

**Path subsets of a repository (NSP6).** A session subset may hold only a path
subset of one selected repository: the request names the repository and its
**sparse directories** (the prefixes and the build inputs `plan` reports for
them; [Named Starting Points](Named-Starting-Points.md#monorepo-path-subsets-nsp6)).
After parking and before verification and publication, the repository's working
tree is restricted with Git's sparse checkout in cone mode (`git sparse-checkout
set --cone`, <https://git-scm.com/docs/git-sparse-checkout>): files outside the
cone are marked `skip-worktree`, not deleted, so Git's index and working tree
stay coherent and `git status` reports nothing. Git leaves the untracked content
(build outputs) of directories outside the cone where it is; each such directory
is renamed into the focus parking directory
`<session-root>/.ah-unfocused/<repo-id>/<its path>`, one `rename(2)` each, and
that directory is one of the session sandbox's hidden paths like the parking
directory. Verification checks that Git's sparse checkout lists exactly the
sparse directories, that Git reports no change to a tracked file, that each
sparse directory is present and that no directory outside the cone remains. The
instance record keeps the focus. A path subset is focus-only (Named Starting
Points, NSP-AREQ11): the repository's object store holds every path, so a
request whose placement needs `enforced` isolation is refused before an instance
is recorded (`SessionSubsetError::EnforcedPathIsolation`), and the session records
`selection_isolation = "focus"`.

No move journal is kept. The instance is private and disposable: a crash before
publication deletes the instance's branch (`ah branch delete`) and branches the
baseline again, which is cheap by construction. Cleanup respects active references. Never move files in a
developer's live checkout or mutate a shared baseline.

Publication is a record, not a path (`crates/ah-session-subset`). Each instance is
recorded as `preparing`, with the name of the branch it will be (a `--name`
unique among live branches, which `ah branch exec`, `ah branch show` and
`ah branch delete` accept in place of the id), before the branch is created;
`ah branch create` commits the branch's cleanup obligation before it
allocates, and the record gains the branch's id once `ah branch create`
reports it. A crashed preparation's branch is therefore deleted by its id,
or by its name when the crash came before the id was reported. (An
`ah branch create --branch-id` names a branch a session's own obligation
reserved, and a session has one, its workspace; a subset instance is a
branch of its own.) It is rewritten as `published` (atomically) only after parking and
verification, and as `ended` at teardown. A preparation holds an exclusive lock on
its instance while it runs, so cleanup discards exactly the ended instances and the
`preparing` ones whose lock is free (a crashed preparation). A baseline is released
only when no published or still-preparing instance references it. Test builds stop
preparation at three abort points (after the clone, after parking, after
verification); a build without debug assertions contains no abort point and ignores
the control variable.

Publishing a baseline has two halves (`SessionSubsetStore::build_baseline`, which
checks every repository's layout and commit and runs the recipe, and
`publish_built_baseline`, which captures the built root and writes the baseline
record last); only the first half's result reaches the second, so a baseline is
never captured from a root whose recipe did not finish. The preparation of a named
starting point runs its cache backend and records its artifacts between them, and
adds four abort points of its own with the same control and the same release-build
guarantee ([Named Starting Points](Named-Starting-Points.md#preparation-serves-nsp-areq1-nsp-areq2-nsp-areq3--nsp3),
"Crash recovery").

When the selection finds no copy-on-write provider for the baseline's root,
fall back to materializing only the selected closure into a fresh
directory, and report the slower path. That happens when only Git
qualifies, or when the platform's providers are present but cannot serve
that path: no ZFS dataset or Btrfs subvolume holds it, and the
AgentHarborFS host cannot be started. Never copy and then delete excluded
repositories. A provider that cannot serve the root is a reason to fall
back, not a preparation failure. The session reports the path it took:
`clone` with the provider, or `fallback` with the reason, including the
probed providers' capability notes. The fallback is not a platform's
design: every supported platform has a copy-on-write provider (step 2).

**Server-side preparation under the admitted contract.** A server prepares a
session's workspace from its admitted execution contract at dispatch: after the
contract's grants are re-checked and before the working copy is provisioned
(`ah_rest_server::contract_preparation`, called from the executor's dispatch). It
applies to a top-level session whose contract pins a dependency closure; a contract
without a closure launches as before, and a sub-session works where its spawner
placed it (its parent's workspace, or a sub-session workspace derived from it).
A session is a sub-session here when the contract it launches under was narrowed
from a parent contract — its stored caller kind is `sub-session` (an SDK
`spawnSession` or a task-graph node) or `operation` (a GW1 durable operation's
session), or it records a `parent_contract_id` — whether or not its spawn named
`parentSessionIds`, or when it names parent sessions
(`ah_rest_server::executor::is_sub_session_for_preparation`). Only a positive
record counts: any other caller kind, including one the server cannot read, is a
top-level session, and a session whose contract cannot be read is refused at
dispatch rather than taken for a sub-session. (Decided 2026-11-15 for WA3: the
first implementation recognised sub-sessions by `parentSessionIds` alone, so a
sub-session spawned without them was prepared into a closure directory of its
own instead of working where its spawner placed it. A task admitted with a
contract of its own and a `parent_session_id` for event fan-out still counts as a
sub-session by its parent; whether it should be prepared from its own contract is
open.)
A session is bound to its task, and so to the task's contract, from the moment it
becomes runnable: the task handler creates it with the task's identity in its first
durable row and in the session store's task binding
(`SessionStore::create_task_sessions`), never by associating it afterwards. A
session the executor could claim before that association would find no task and no
contract, and would launch unprepared and without the grant re-check.

- The closure is materialized through the confined preparer of the trust model
  above: `materialize` runs in the session sandbox, never unconfined. It runs the
  materializer the workspace names, selected from the server's own registry as
  admission selected it (`ah_rest_server::workspace_materializers::select_named`;
  ☐ WA3), so the closure the contract admitted and the preparer's materializer
  agree; a closure planned by a materializer other than the workspace's is
  refused.
- The server does not resolve the workspace again. It materializes the snapshot
  the contract recorded (`ContractClosure::snapshot_id`, read from the preparer's
  snapshot record and verified against its content address; a missing or
  changed record refuses the launch). The snapshot's source commit must be the
  contract's, and the plan of the contract's projects from it must be exactly
  the contract's closure, each repository at its pinned commit; otherwise the
  launch is refused. `materialize` fetches only the closure's repositories, each
  at its pinned commit, and the result is verified against the plan (each
  repository's `HEAD` at its pinned commit), so a pinned commit the remote no
  longer serves refuses the launch rather than materializing anything else. A
  repository outside the closure is never fetched, so it needs no credential:
  a contract admitted as complete (every credential its closure needs released,
  `credential-not-released` otherwise; [Execution
  Profiles](Execution-Profiles.md) § "Admission") can be prepared whatever
  the other repositories of the membership require. (Decided 2026-11-14 for WA3: the
  earlier design re-resolved the whole membership with `resolve_scoped`, which
  fetches every member repository, so a credentialed repository outside the
  closure failed the launch.)
- The preparer's `CredentialRelease` holds exactly the contract's
  materialization credentials, and the broker scopes each released reference to
  the authorized plan's repositories that name it. A closure repository whose
  reference the contract does not release gets no credential: the broker refuses
  the request, and the launch's error reports the refusal.
- The secrets behind the released references come from the server's
  **repository credential store**: one directory per organization,
  `<project-materializer-dir>/credentials/<org-id>/`, holding
  `<reference>.json` files (`{"username": "...", "secret": "..."}`) that the
  operator provisions. A reference must be a plain name
  (`[A-Za-z0-9][A-Za-z0-9._:-]*`, at most 128 bytes). The files and the directory
  must belong to the server's user and grant no group or other permissions, and a
  symbolic link is refused (`DirectoryCredentialSource`). The store is read only
  for a released reference, when the broker answers a request in scope.
- A single-tenant server lets the confined fetch read the closure's local
  remotes (absolute paths and `file://` URLs of the closure's repositories in the
  recorded plan, with the absolute object directories their alternates name). A
  multi-tenant server never does: a tenant's `file://` URL would read the
  server's own files.
- The workspace is materialized at
  `<project-materializer-dir>/sessions/<org-id>/<session-id>/` and becomes the
  session's workspace path; the working-copy mode applies to it. A failed
  preparation refuses the launch with the reason in the session's events and
  publishes nothing.
- **Reclaiming a prepared directory.** It is released with the session's
  workspace, at the points where the server releases a provisioned workspace: a
  launch that fails or is withdrawn before its agent starts, and the task owner's
  stop or cancel (a session that ended on its own keeps its workspace for
  inspection until then, as a provisioned one does). The release removes exactly
  `<project-materializer-dir>/sessions/<org-id>/<session-id>/` (a real directory,
  never followed through a symbolic link). ☐ Planned (WA9): every session that
  works inside it
  (the one it was prepared for, and each continuation that inherited it) holds a
  durable claim on it in the organization's records, taken in the transaction
  that makes the session runnable and dropped only when that session's own
  resources are released ([Task-Resource-Management.md](Task-Resource-Management.md)
  §6): a session that ended but keeps its workspace for inspection or resume
  (`finished`, `stopped`, `interrupted`) still holds it. The directory is
  removed only by the release that drops the last claim, decided in one
  transaction, whichever server replica runs each session. Not built: there is
  no claim record. The release lists the organization's sessions and keeps the
  directory only while another session whose status is not terminal works
  inside it (`release_prepared_workspace` and `active_session_in`,
  `crates/ah-rest-server/src/executor.rs`); `finished`, `stopped` and
  `interrupted` count as terminal, so the owner's stop or cancel of the session
  a directory was prepared for removes it under a continuation that ended but
  keeps it, and the listing and the removal are separate steps outside any
  transaction. The materializer's cache, its state
  (snapshot and invocation records) and the credential store are never removed,
  and a prepared clone is self-contained, so no shared object store is reached.

**What a narrowed selection guarantees** depends on where the session runs. The
sandbox model is that the filesystem is readable by default and sensitive paths are
hidden, so the parking directory is not the only place excluded code exists:

- **Hosted and shared executors — an access boundary.** The session's
  `hidden_paths` also covers the baseline, the provider's snapshot directories
  (`.zfs/snapshot` for ZFS, the snapshot subvolume directory for Btrfs, and
  the mount's `branches/` tree for AgentHarborFS, apart from the session's
  own branch directory), AgentHarborFS's `snapshots/` directory, its
  `.agentharborfs/` control directory (`control`, `aliases/`) and every
  per-branch `.agentharborfs/control` endpoint, the one inside the session's
  own branch directory included
  ([Branch Directory Architecture](AgentHarborFS/Branch-Directory-Architecture.md),
  "Control Plane"), and the clones-cache directory of every excluded
  repository. A reachable unscoped AgentHarborFS control plane could branch the
  baseline, so it is hidden like the baseline itself. Under interpose the
  session must reach its daemon, because every file operation goes there. It
  reaches only the scoped endpoint its launcher was given for the instance's
  branch. The daemon's unbound endpoint, every other scoped endpoint and the
  daemon's backstore root are hidden. On the scoped endpoint the daemon
  confines the session to its own branch subtree
  ([AgentHarborFS Control Messages § Bound control channels](AgentHarborFS/AgentHarborFS-Control-Messages.md#bound-control-channels)).
  The session may create branches inside its instance. No branch or snapshot
  operation reaches the baseline, a sibling instance or anything above its
  own branch. (Amends the F2 text for interpose only; approved by Zahary
  Karadjov, 2026-11-25, WA3b v5 D2. Hosted sessions on the kernel transports,
  ZFS and Btrfs create branches once WA3n lands; until then they cannot.) The executor's clones cache is per tenant, so even a readable cache
  never spans tenants. Full baseline preparation does not authorize a narrower
  session to read every repository. This needs a sandbox backend whose path-class
  cell in the [Sandbox Spec](Sandboxing/Sandbox-Spec.md) capability matrix is
  measured; until SBP-M4 measures `devcontainer` and `vm`, they refuse it, before
  anything is prepared, with a diagnostic naming the backend and its unmeasured
  path-class cell. The hidden paths also cover the directory that holds the other
  sessions' instances (fallback instances included), since another session's
  instance may hold this session's excluded repositories not parked; the session's own
  root, a writable path below it, stays reachable.
  A copy-on-write clone may hold more than the baseline's directory: a ZFS
  clone is a clone of the whole dataset the baseline was captured from, so the
  rest of the clone (other baselines, other preparations' state) is hidden as
  well, the session's root below it staying reachable
  (`CowProvider::instance_private_paths`; amended 2026-11-19 for NSP4). Today
  the snapshots daemon mounts clones below `/tmp`, which the session sandbox
  replaces with a private mount, so this is defense in depth that keeps the
  guarantee independent of where a provider mounts its clones. An executor whose
  preparation keeps other state beside the baselines registers it with the
  store (`SessionSubsetStore::with_private_paths`), and hosted sessions hide it
  too: the named starting-point preparer registers its whole state directory
  and its materializer's cache and state ([Named Starting
  Points](Named-Starting-Points.md#a-contracted-session-nsp4)).
- **A developer's own machine — a focus and speed aid, not a boundary.** Only the
  parking directory is hidden. The developer's live checkout and the shared clones
  cache stay readable, as everything else on the machine does. The session records
  `selection_isolation = "focus"` and the UI says so; `"enforced"` is reserved for
  the hosted case.

**Git metadata.** Selected repositories keep their alternates into the clones
cache; that cache stays readable so Git works inside the session. This exposes
other branches of repositories the session may already see, which is accepted.
Under `selection_isolation = "enforced"` every object database a selected
repository can read, through any chain of alternates, holds only objects of
repositories the session may see: a cache bare that also holds objects of an
excluded repository (one shared by several repositories, such as a fork network)
is never an alternate of the view, and the repository is cloned self-contained
instead. In
the legacy `.repo/` layout, the selected repositories' `.repo/projects/<name>.git`
directories stay readable; others are hidden on hosted executors. A self-contained
repository (a `.git` directory without alternates, as the plain Git materializer
produces) borrows no shared store and is supported as well. Unsupported layouts —
a `.git` file (a worktree or submodule link), a relative alternates entry, a `.git`
symlink that leaves `.repo/projects/`, and on a hosted executor an alternates entry
outside the tenant's clones cache — are refused rather than repaired, before the
recipe runs or anything is written.

Use logical workspace identity plus an explicit session subset/commit map in task,
search, notification, and Coordinator routing. Local discovery and indexing use
only the visible view. An agent cannot restore a parked repository; expanding the
selection is a new preparation with a new recorded contract. Placement refuses
dependencies/capabilities unavailable on the chosen executor.

**Per-repository LLM provider and account restrictions over the reduced session subset ✓**
(`RAR3`: `ah_execution_profiles::session_policy` reads `.ah-parked/`, parks members with
`park_repositories` and refuses in-place restoration)
(_Serves: `RAR-AREQ1`, `RAR-AREQ2`, `RAR-AREQ3`, `RAR-AREQ5`_).
Each repository in a workspace may carry metadata restricting which LLM providers
(`allowed-providers`) and which specific named LLM credential accounts
(`allowed-accounts`) are allowed to see its code, plus classification
attributes (`classification` ∈ `open-source` | `personal` | `proprietary`,
`organization`, `tags`) matched from trusted sources by declarative routing rules
([Credentials Management → Repository-Scoped Provider and Account Routing & Restrictions](Credentials-Management.md#repository-scoped-provider-and-account-routing--restrictions)).
This metadata may be declared in `<repo>/.agents/config.toml` under
`[repo.llm-policy]` (monotonic narrowing only), on the repository's entry in the
workspace's configured `membership-path` (e.g. `workspace/projects.toml`) or
`.agents/workspace.toml`, in the DB repo configuration layer, or via trusted
`[[credentials.routing.rules]]`.

When a [Manager session](Manager-Agent.md) receives a task and reduces the set of
repositories in the workspace for an implementation sub-session (parking excluded
repositories in `<session-root>/.ah-parked/<repo-id>`), only the **remaining list
of repositories** in the session's active view (together with any
$\text{HistoryExposedRepos}(S)$ carried in inherited transcript history)
participates in LLM provider and account selection:

- The session's effective allowed providers and allowed accounts are the
  **intersection** across $\text{GovernedRepos}(S) = \text{RemainingRepos}(S) \cup \text{HistoryExposedRepos}(S)$:
  $\bigcap_{r \in \text{GovernedRepos}(S)} \text{AllowedProviders}(r)$ and
  $\bigcap_{r \in \text{GovernedRepos}(S)} \text{AllowedAccounts}(r)$.
- For a newly spawned implementation sub-session with a clean history
  ($\text{HistoryExposedRepos}(S) = \emptyset$), parked repositories in `.ah-parked/`
  are hidden by the sandbox and **excluded** from the intersection, so a workspace
  that mixes personal, open-source, and company-governed repositories can run
  implementation sessions on a coherent subset whose allowed accounts intersect
  non-emptily.
- Because an agent cannot restore a parked repository in place, expanding the
  repository selection creates a **new preparation with a new recorded contract**.
  If the expanded preparation carries parent transcript history (e.g. via fork or
  `--seed-from`), the intersection covers the union of the parent's governed
  repositories and the expanded set; if the parent's `associated_account` is
  not permitted by that combined intersection, transcript-carrying continuation is
  refused (`disjoint-repository-llm-policy`) and a fresh session without inherited
  history must be started.

### Graph WebUI

The [Graph Workflows](Graph-Workflows.md) inspector (GW10) shows projects/repos and
preparation evidence by embedding the shared execution panel from
[Execution Profiles](Execution-Profiles.md#api-and-webui): the selected set, closure
additions and their reasons, source and commits, `selection_isolation`,
unavailable permissions, and starting-point reuse. Preview is pure; edits produce
configuration drafts and never move files in a developer checkout.

## Key Integration Tests

The campaign file lists each test with its assurance fields and status; items
marked ✓ are covered by passing tests (WA1, WA2), the rest are planned.

- Source resolution from any working directory inside root, member, and nested
  repositories, with a member repository that has its own `.ah/`, for both an
  enrolled and an unenrolled workspace.
- Precedence property test: for random layer contents, the workspace-file value
  wins over DB team and loses to User and DB workspace, and pins still bind.
- Migration dry run over a database seeded with all three reference families,
  including unresolvable paths and ambiguous names.
- Materializer conformance suite run against the plain Git adapter (✓), the Reprobuild
  adapter (WA2b), and a deliberately broken fixture materializer (the negative control, ✓).
- ✓ `plan` run under a sandbox with no network and a read-only filesystem.
- Two sessions derived from one baseline with different selections; parked
  repositories unreadable from inside each, through direct paths, symlinks,
  alternates and `/proc`; baseline checksum unchanged afterwards.
- Hosted-mode probes of baseline, snapshot and clones-cache paths, against a
  focus-mode control where the same paths are readable.

## Open Questions

- Should `selection_isolation = "enforced"` be offered on developer machines that
  run delegated sessions, whose Linux sandbox already hides `/home` and the cache?
- What is the retention policy for prepared baselines, and is it per workspace or
  per executor?

## Acceptance Criteria

- Root/dedicated/DB workspace sources resolve consistently from any working directory.
- Project selection retains identity/history and produces a pinned reproducible layout.
- Reprobuild and plain Git adapters pass the same conformance suite without
  duplicating resolvers.
- Two isolated sessions derive different subsets from one immutable warm baseline.
- Hosted sessions cannot read excluded repositories through any probed path; developer
  sessions report `selection_isolation = "focus"`.

## Related Specifications

- [Workspaces](Workspaces.md)
- [Configuration](Configuration.md)
- [Execution Profiles](Execution-Profiles.md)
- [Session Starting Points](Session-Starting-Points.md)
- [Sandbox Spec](Sandboxing/Sandbox-Spec.md)
- [Implementation campaign](../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org)
