# AH CLI: Workspace Management

<!-- cspell:words unenroll -->

[← Back to CLI Overview](README.md)

---

## 19) Workspace (`ah workspace`)

Commands for managing [Workspaces](../Workspaces.md). Workspaces are typically auto-detected, but these commands allow explicit management.

Commands that reach the workspace catalog (`list`, `show`, `enroll`,
`register`, `unenroll`, `delete`) use the server when one is configured and this
machine's local catalog otherwise. `enroll`, `register`, `unenroll` and `delete`
refuse a server named only by the checkout's own configuration (its repository
scopes), which could vouch for any revision. `approve-breaker` always asks a
server: the configured one, else this machine's running daemon. They accept the
common REST target options:

```text
  --remote-server <URL>      Server to use (default: the `remote-server` setting,
                             then AH_REMOTE_SERVER)
  --bearer-token <TOKEN>     Bearer credential (default: AH_JWT / AH_BEARER)
  --api-key <KEY>            API-key credential (default: AH_API_KEY)
  --team <TEAM_ID>           Active-team hint (default: AH_TEAM)
```

### ah workspace list

```text
ah workspace list [OPTIONS]

DESCRIPTION
  List the workspace catalog: the caller's team's workspaces on the server,
  or the workspaces enrolled on this machine when no server is configured.
  Text output is one line per workspace: identity, name, enrollment state
  and owning team.

OPTIONS
  --format <text|json>       Output format (default: text)
```

### ah workspace show

```text
ah workspace show [PATH]

DESCRIPTION
  Show details about a workspace: root, ID and whether it is enrolled or
  path-derived, detection method, configuration source (kind, origin,
  repository, revision, path, and the workspace file's load outcome and
  trust tier), the enrollment (state, accepted source and revision, who
  enrolled or revoked it and when), unread legacy .ah/config.toml files,
  the DB workspace layer (where it came from, and the fragments merged),
  repos and memory files. With a server configured and a registered
  identity, this machine's enrollment record is first refreshed from the
  server, so a revocation made elsewhere takes effect here. A server named
  only by the checkout's own configuration is not asked.
```

### ah workspace enroll

```text
ah workspace enroll [PATH] [OPTIONS]

DESCRIPTION
  Give the workspace its ws_<ULID> identity, bind it to the caller's team
  and accept its configuration source at the revision its workspace file
  was loaded from (an uncommitted workspace file is refused). With a
  server, the server enrolls it and requires workspace-administration
  permission on the team. Without one, or with --offline, the enrollment
  is recorded on this machine and the identity is provisional until
  `ah workspace register`. .ah-workspace is written only after the
  enrollment succeeded.

OPTIONS
  --new                      Enroll under a new identity even when
                             .ah-workspace already has one (an independent
                             fork, or a copy whose identity another team holds)
  --offline                  Enroll on this machine only, provisionally
  --name <NAME>              Workspace name (default: .ah-workspace name, else
                             the root directory's name)
  --materializer <ID>        The project materializer that plans the
                             workspace's membership: the id of a materializer
                             the server has registered (plain-git,
                             reprobuild, ...). The workspace feed's sweep and
                             execution profile previews plan the workspace
                             through it. Recorded with the accepted source and
                             revision (Workspace Repositories → Tracked
                             branches). Default: the built-in plain Git one
```

### ah workspace register

```text
ah workspace register [PATH]

DESCRIPTION
  Register an offline enrollment's provisional identity with the server,
  which adopts it unchanged; the provisional flag is cleared. A copy of the
  workspace registering with the same team is the same workspace. An
  identity another team holds is refused with a message to run
  `ah workspace enroll --new`.
```

### ah workspace unenroll

```text
ah workspace unenroll [PATH]

DESCRIPTION
  Revoke the workspace's enrollment (on the server, or on this machine for
  a provisional one). The identity stays in .ah-workspace and the
  workspace's history remains; the accepted revision is untrusted again.
  Needs workspace-administration permission on a server.
```

### ah workspace repos

```text
ah workspace repos [PATH] [OPTIONS]

DESCRIPTION
  List the workspace's repositories with their VCS type, current branch
  and remote URLs.

OPTIONS
  --format <text|json>       Output format (default: text)
```

### ah workspace import-legacy-config

```text
ah workspace import-legacy-config [OPTIONS]

DESCRIPTION
  Import a legacy .ah/config.toml, which is never loaded, into the root
  configuration source's .agents/workspace.toml, then rename it to
  config.toml.imported. A key the workspace file already sets to a different
  value is reported by name and nothing is written. Refused when the
  workspace's configuration source is not the root checkout.

OPTIONS
  --from <PATH>              The legacy file to import (default: the only one)
  --dry-run                  Report what would be imported; write nothing
```

### ah workspace init

```text
ah workspace init [OPTIONS] [PATH]

DESCRIPTION
  Initialize a workspace at PATH (default: the current directory; created when
  it does not exist), optionally from a workspace template
  (Workspace-Templates.md): the enabled practices, [[org.roles]] /
  [org.escalation] / [org.spend], [schedules.<id>] / [triggers.<id>], directory
  skeleton and starter READMEs of an operating model. Without --template only
  the .ah-workspace marker is created, if the workspace has none.

  The whole plan is validated before the first byte is written, so a refused
  --set, an unknown template, a key an admin pinned below the workspace-file
  scope, or a merged organization that is not valid changes nothing.
  Re-running is idempotent: an existing .ah-workspace (and the ws_<ULID>
  identity it carries) is never rewritten, a README.md that exists is never
  overwritten, and .agents/workspace.toml is merged as a format-preserving
  patch that keeps every key and comment the template does not manage. A
  [[org.roles]] entry is matched by id; a role of the same id is updated and
  the user's other roles stay. Applying a template other than the one the
  workspace records is refused unless --replace is given; a replacement also
  removes what the recorded template manages and the new one does not
  (Workspace-Templates.md, "Replacing a template").

  A practice or connector whose Extension is not installed is not enabled
  (a launch refuses a missing Extension). It is recorded in
  workspace_template.enabled_practices / .connectors, reported as a setup
  hint, and enabled when the command is re-run once it exists.

OPTIONS
  --template <NAME>          Apply this workspace template
  --list-templates           List the available templates and exit (same as
                             `ah workspace templates list`)
  --dry-run                  Print the plan (configuration keys with
                             add/update/remove marks, roles, schedules,
                             directories, setup hints); write nothing
  --replace                  Replace the template the workspace records with
                             --template, removing what only the old one
                             manages
  --set <KEY=VALUE>          Override a template option, or a
                             <practice>.<option> value. Validated against the
                             option schema (int, bool, enum, duration, string)
                             and interpolated into the role spend envelopes,
                             schedule cron expressions and practice options.
                             An unknown key fails closed. Repeatable; needs
                             --template.
  --with <CONNECTOR>         Enable a department SaaS connector Extension and
                             report the vault credentials it still needs
                             (`ah credentials add --service <svc>
                             --credential <cred> --kind <kind>`); never fails
                             on a missing credential. A department preset
                             (`finance-suite`, `marketing-suite`,
                             `legal-suite`) or connector also enables its
                             transitive `depends_on` Extensions, as on
                             `ah <agent> --with`. Repeatable; needs
                             --template.
  --name <NAME>              Name for a newly created .ah-workspace (an
                             existing one is kept as is)
  --json                     Print JSON instead of text

ARGUMENTS
  [PATH]                     Workspace root (default: current directory)
```

### ah workspace templates

```text
ah workspace templates list [--json]
ah workspace templates show <NAME> [--json]

DESCRIPTION
  list: the installed and built-in Extensions that carry
  categories = ["workspace-template"] (an installed Extension shadows a
  built-in of the same name). Text output is one line per template: name,
  autonomy mode (department-owner or zero-human), source (built-in or
  installed) and title. JSON is an array of objects with name, title,
  version, autonomy_mode, enabled_practices, recommended_connectors,
  description and source. Extensions whose manifest cannot be read are
  reported on stderr, never dropped.

  show: one template's declared options (type, default, allowed values),
  enabled practices and practice options, directory skeleton, roles with
  grants and spend envelopes, escalation chains, schedules, triggers and
  recommended --with connectors, with ${options.*} resolved to the defaults.
```

### ah workspace org-chart

```text
ah workspace org-chart [OPTIONS] [PATH]

DESCRIPTION
  Show the workspace's org-chart and heartbeats (Workspace-Templates.md →
  "WebUI Org-Chart and Heartbeat View"), built from the workspace's merged
  configuration: [[org.roles]] grouped by department, the people holding them
  and the chat channels they are bound on, the escalation chain of every
  request category (and the default chain), the persistent agents the
  workspace declares (@coordinator, @spec-index, the Manager Agent), the
  [schedules.<id>] and [triggers.<id>] heartbeats with their cadence, target
  and owner role, and the spend circuit-breaker (ceilings, the
  independent-reviewer count and who is paged).

  The projection is deterministic and offline: it is the function the server
  runs for `GET /api/v1/workspaces/{id}/org-chart`, over the configuration this
  machine resolves (workspace file, DB workspace layer when this machine has one,
  and the layers above). A newly initialized workspace whose template sets no
  spend ceiling therefore shows its complete structure and declared cadences.
  A template that sets one declares roles but no people, so the chart of a
  workspace newly initialized from it is refused (below) until a person bound
  to an account (ah-user-ids) holds a role of its spend.approve (or default)
  escalation chain. No live data is read: the last-run and next-run columns
  are "-", agent status is "status unknown", and a circuit-breaker with
  configured ceilings reads "unobserved" (spend is not read, so tripped or not
  is not known), never "armed". The server endpoint
  reports run state from the scheduler where it has it.

  A role's department comes from the applied template's manifest
  (workspace_template.name), because [[org.roles]] has no department field. A
  template that is recorded but not installed here is reported in a trailing
  note and the roles are listed without departments.

  A configuration the authority decisions would refuse (a dangling role, an
  unknown mode, a spend ceiling with nobody reachable on the spend.approve
  chain, a schedule without a cron) is an error, not a partial chart.
  Chat handles are never printed, only the channel names.

OPTIONS
  --json                     Print the projection as JSON: the camelCase
                             WorkspaceOrgChartResponse document the REST
                             endpoint answers (notes are text-only)

ARGUMENTS
  [PATH]                     Workspace path (default: the workspace of the
                             current directory)
```

### ah workspace approve-breaker

```text
ah workspace approve-breaker <WORKSPACE_ID> --window <daily|monthly>
                             --approve-budget <DELTA>
                             [--top-up org=<DELTA>] [--reason <NOTE>] [--json]

DESCRIPTION
  Approve a top-up of a window of the workspace's tripped spend circuit
  breaker (POST /api/v1/workspaces/{id}/breaker/approve;
  Spend-Circuit-Breakers.md § "Workspace-Template Circuit Breaker", item
  11). It is the approval a breaker's trip page offers: the page names the
  workspace and the window, and quotes no amount. The approval raises the
  organization's window, which raises the breaker's ceiling for it, and the
  breaker is then measured again, so the window reads armed and dispatch
  into the workspace is admitted again.

  DELTA is the --approve-budget grammar of `ah session resume`, in USD:
  `+$50`, `+$12.50` or `+50usd` add to the ceiling, `$3000` or `3000usd` set
  it (above what the window spent and above the ceiling in force; never a
  lowering). When the breaker's other window is tripped too, raising this
  one alone would leave the breaker tripped: the approval is refused naming
  the other window's minimum, and --top-up org=<DELTA> raises it with this
  one (an addition, or a new ceiling). Nothing is written by a refused
  approval. A window that is not tripped is refused as breaker_not_tripped.

  The approver needs `spend.approve` in the workspace's organization
  context within their `[org.spend]` monthly envelope, which is charged the
  approval's largest single top-up, as for any budget approval. Sessions
  paused by budget on the organization's [spend] cap of the same window are
  resumed. --reason is kept in the override's audit row. On this machine's
  daemon the local approver credential is presented, as
  `ah session resume --approve-budget` does.

ARGUMENTS
  <WORKSPACE_ID>             The workspace's identity (ws_<ULID>), the trip
                             page's workspaceId

OPTIONS
  --server <NAME|URL>        The server (see ah login --server)
  --window <WINDOW>          The tripped window: daily or monthly
  --approve-budget <DELTA>   The top-up of the window's ceiling
  --top-up <LEVEL=DELTA>     The top-up of the breaker's other window, as the
                             org level (org=+$50 or org=$3000)
  --reason <NOTE>            The approval's note, kept in the
                             `spend_budget_overrides` audit row
  --json                     Print the server's answer as JSON
```

### ah workspace create

```text
ah workspace create <PATH> [OPTIONS]

DESCRIPTION
  Explicitly create a workspace at the given directory path by placing an
  .ah-workspace marker. Refused when the directory already has one: it may
  carry an enrolled identity.

OPTIONS
  --name <NAME>              Friendly name for the workspace
```

### ah workspace dataset

☐ _Planned in [Task-Resource-Management M23](../../milestones/Task-Resource-Management.milestones.org); not implemented yet._

```text
ah workspace dataset create <PATH> [--cache <DIR>]... [--no-cache <DIR>]... [--yes] [--json]
ah workspace dataset show   <PATH> [--json]
ah workspace dataset finish <PATH> [--yes] [--json]
ah workspace dataset undo   <PATH> [--yes] [--json]
```

Gives a directory on ZFS a dataset of its own at the same path, so that a
branch of it pins only its own files. The steps, the safeguards and the failure
cases are in
[FS-Snapshots-Overview.md § Giving a directory its own dataset](../FS-Snapshots/FS-Snapshots-Overview.md#giving-a-directory-its-own-dataset).

- `create` copies the directory, verifies the copy and switches to it. The
  original stays beside it. It also lists the tool-cache directories outside
  the workspace that exist and asks which ones the workspace uses. Each of
  those is moved into a dataset of its own in the same way and is recorded for
  the workspace's branches. One that is a dataset already is only recorded.
  `--cache` and `--no-cache` answer for one directory. One that is left out is
  empty in the workspace's branches, and the question says so. The build output
  directory (`CARGO_TARGET_DIR`) is always asked about, and `XDG_CACHE_HOME` is
  asked about one directory at a time. With `--yes` or
  `--json`, a directory without an answer is an error that names it.
- `show` prints the workspace's dataset, its recorded caches, and any original
  that is still kept, with sizes. An unknown size is shown as unknown.
- `finish` deletes the kept originals after a check that nothing was written to
  them since the switch.
- `undo` puts the originals back, or removes an unfinished copy.

Running `create` again on a workspace that has its dataset changes which caches
are recorded. It works on this host only and needs the snapshots daemon.

### ah workspace delete

```text
ah workspace delete [PATH] [OPTIONS]

DESCRIPTION
  Delete the workspace from the server's catalog (DELETE
  /api/v1/workspaces/{id}; needs workspace-administration permission, and
  the server emits a workspace-deleted event) and this machine's record of
  it. A provisional identity was never registered, so only this machine's
  record is deleted. Tasks and sessions that referenced the workspace
  remain. No file on disk is touched unless --clean is given.

OPTIONS
  --clean                    Also remove the workspace's .ah/ directory and
                             its .ah-workspace marker
```

### ah workspace migrate

```text
ah workspace migrate [OPTIONS]

DESCRIPTION
  Reconcile the workspace references stored in this machine's database with
  workspace identities: paths (tasks, sessions, manager channels, scheduled
  task payloads) map to the identity of the enrolled workspace detected at
  the path; sessions' integer workspace ids map through the catalog; free-form
  names (chat bindings, chat RBAC mappings, delegated agents) map by an exact
  identity, or by an exact name within the owning team; DB workspace
  configuration keys that are integer ids move to the identity. Unresolvable
  and ambiguous references, and rows whose references disagree, are reported
  and never written; no workspace is created. Rows keep their original
  values: the identity is recorded in their workspace_uid column.

OPTIONS
  --dry-run                  Print the full mapping and conflict report;
                             write nothing
  --format <text|json>       Report format (default: text)
```

### ah workspace materialize

```text
ah workspace materialize [OPTIONS] <DESTINATION>

DESCRIPTION
  Prepare projects of the workspace at pinned commits through a registered
  project materializer (Workspace-Repositories.md, "Project materializer
  protocol"). Runs describe, resolve and plan, prints the source commit, the
  snapshot, how plan was isolated, the dependency closure with the reason each
  repository was added, and the grants the materialization needs
  (repositories, credential references, capabilities). Without --dry-run it
  then materializes the plan into a staging directory beside DESTINATION,
  verifies the result against the plan, and renames it onto DESTINATION. The
  invocation is recorded under a durable key in this machine's data
  directory: repeating the command (or a retry after a crash) returns the
  published result without running the materializer again. Where no sandbox
  is available, describe and plan run unconfined; a warning on stderr and the
  plan isolation in the report say so. resolve and materialize run as the
  user who runs the command, with the user's network, Git configuration and
  credentials, because they fetch the user's own repositories; the report
  says so (Fetch isolation: unconfined, fetch_isolation in JSON). Unattended
  preparation confines them instead (Workspace-Repositories.md, "Trust
  model").

  Materializers come from the registry only: the built-in plain-git adapter
  (served by ah itself), [project-materializers.<id>] from trusted
  configuration, and [[project_materializers]] parts of Extensions that
  trusted configuration enables. A descriptor in the checkout's own
  configuration (repository scopes, an unenrolled workspace file) is reported
  as not registered and never runs. argv is run directly, never through a
  shell.

ARGUMENTS
  DESTINATION                Prepared workspace root. Must not exist or must be
                             an empty directory (unless the same invocation
                             already published it there).

OPTIONS
  --source <REPO@REV>        Workspace source repository (URL or path) and
                             revision (default: the workspace root checkout
                             at HEAD)
  --project <NAME>           Project to select; repeatable (at least one)
  --repo <ID>                Repository subset; repeatable. The closure adds
                             their dependencies.
  --materializer <ID>        Registered materializer (default: plain-git)
  --invocation-key <KEY>     Durable invocation key (default: derived from the
                             plan and the destination)
  --dry-run                  Run describe/resolve/plan with a temporary cache;
                             print the plan and required grants; write nothing
  --format <text|json>       Output format (default: text)
```

### ah workspace delta apply

```text
ah workspace delta apply --workspace <PATH> --file <DELTA_JSON>

DESCRIPTION
  Apply a serialized `ah-workspace-delta` payload to a git workspace.
  This is used by VM/devcontainer Layer-4 dirty starting-point stages
  and is also useful for debugging cross-environment workspace
  provisioning.
```

---

[← Back to CLI Overview](README.md)
