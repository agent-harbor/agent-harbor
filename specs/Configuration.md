<!-- cspell:words openpgp signingkey RMODE unscannable renameat2 renamex RENAME_EXCHANGE RENAME_SWAP LockFileEx ReplaceFileW keepassxc xorrisofs runquota runquotad RUNQUOTA -->

## AH Configuration

### Overview

- `ah config` subcommand with Git-like interface for reading and updating configuration.
- Schema validation on both config file loading and CLI-based modification.
- Precedence for `~/.config` over `%APPDATA%` on Windows only when both are present.
- Motivation and support for tracking the origin of each configuration value, with use cases such as: debug-level log reporting, enforced setting explanation, and editor pre-fill mes
  sages.

Layered configuration supports system, user, repo, and repo-user scopes. Values can also be supplied via environment variables and CLI flags. See [CLI](CLI.md) for flag mappings.

### Locations (by scope)

- System (OS‑level):
  - Linux: `/etc/agent-harbor/config.toml`
  - macOS: `/Library/Application Support/agent-harbor/config.toml`
  - Windows: `%ProgramData%/agent-harbor/config.toml`
- User:
  - Linux: `$XDG_CONFIG_HOME/agent-harbor/config.toml` or `$HOME/.config/agent-harbor/config.toml`
  - macOS: `$HOME/Library/Application Support/agent-harbor/config.toml`
  - Windows: `%APPDATA%/agent-harbor/config.toml` (precedence is given to `~/.config` when both exist as noted below)
  - Custom (when `AH_HOME` is set): `$AH_HOME/config.toml`
  - Consistent across OSes when the system file sets `user-config-location` — see [Choosing the user configuration location](#choosing-the-user-configuration-location-user-config-location)
- Workspace file: `.agents/workspace.toml` of the workspace's one selected configuration source — the root checkout by default, or a dedicated repository at a pinned commit and path ([Workspace Repositories](Workspace-Repositories.md#configuration-source-and-precedence)). Members' `.agents/workspace.toml` files are never discovered.
- Repo: `<repo>/.agents/config.toml`
- Repo‑user: `<repo>/.agents/config.user.toml` (ignored by VCS; add to `.gitignore`)
- Managed (per account, written by a deployment tool): `AH_MANAGED_CONFIG`, or `users/<account>.toml` beside the system file — see [The managed layer](#the-managed-layer)

`<repo>` is the repository of [Repository discovery](#repository-discovery):
`--repo` when given, otherwise the nearest version-control root above the
working directory.

A legacy `<workspace>/.ah/config.toml` is **not** a configuration location: it is never loaded. `ah config --explain` and `ah workspace show` report it as unread, and `ah workspace import-legacy-config` imports it explicitly into the workspace file.

Paths are illustrative; the CLI prints the exact search order in `ah config --explain` and logs them at debug level.

The `AH_HOME` environment variable can override the default user configuration and data directory locations. When set, it changes the user configuration file to `$AH_HOME/config.toml` and the local SQLite database to `$AH_HOME/state.db` (see [State-Persistence.md](State-Persistence.md)). Without `AH_HOME`, the data directories depend on the build's compile-time channel: development, test and CI builds never default to a release build's state ([Local-State-Channels.md § State roots](Local-State-Channels.md#state-roots)). The user configuration file is the same for every channel.

#### Choosing the user configuration location (`user-config-location`)

The per-platform user locations above follow each OS's conventions, which is the
right default. Operators who manage one configuration across several operating
systems (a dotfiles repository linked into place by GNU Stow or Home Manager,
say) want **one** location on every OS instead. The system-scope key
`user-config-location` provides that switch:

```toml
# /etc/agent-harbor/config.toml
# /Library/Application Support/agent-harbor/config.toml   (macOS)
# %ProgramData%/agent-harbor/config.toml                   (Windows)
user-config-location = "xdg"
```

| Value                        | User configuration file                                                                                                                          |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| `"platform"` (default)       | The per-platform location listed above, unchanged (including the Windows `~/.config` precedence rule).                                           |
| `"xdg"`                      | `$XDG_CONFIG_HOME/agent-harbor/config.toml` when `XDG_CONFIG_HOME` is set, otherwise `$HOME/.config/agent-harbor/config.toml` — on **every** OS. |
| a path (`"~/…"` or absolute) | That file. A leading `~` expands to the home directory; relative paths are rejected.                                                             |

Resolution happens **while loading**, because the key decides where the user
layer comes from:

1. `AH_HOME`, when set, wins: the user file is `$AH_HOME/config.toml` and
   `user-config-location` is not consulted.
2. Otherwise the environment variable `AH_USER_CONFIG_LOCATION` (same values)
   wins over the system file. It exists for hosts without an administrator-
   managed system file and for tests; like `AH_HOME` it is read before any
   layer loads.
3. Otherwise the loader reads the **system layer first**, takes
   `user-config-location` from it, and only then resolves and loads the user
   layer.

The first of steps 2 and 3 that is set decides. A value it rejects (a
relative path, or a bare `~`, which names a directory) does not hand the
decision to the next step: the user file is the per-platform default, a
warning names the rejected value and its source, and `ah config --explain`
reports it as the reason.

The key is honored **only at system scope** (and through the environment
variable). A value in any other layer — managed, user, workspace file, repo, repo-user,
`--config`, or a database layer — cannot influence where the user layer was
read from; it is ignored and `ah config --explain` reports it as
"`user-config-location` is only honored at system scope". Admin enforcement
applies as for any system key.

Only the **configuration file** moves. Data directories (credential vault,
`state.db`, logs, caches) keep their per-platform locations, so switching the
location never strands or duplicates state.

Every writer that targets the user scope — `ah config set` without `--scope`
or with `--scope user`, `ah servers add/remove`, onboarding, and the TUI
Settings dialog — writes to the **resolved** location. `ah config --explain`
prints the resolved user path together with the reason (default platform path,
`xdg` from the system file, explicit path, `AH_USER_CONFIG_LOCATION`, or
`AH_HOME`).

When the resolved file does not exist, the user layer is simply empty, exactly
as for the platform default; the loader never falls back to the platform path,
so a configuration is never read from two places at once. A one-time notice
names the old per-platform file when it exists and is non-empty, so a value
left behind there after switching is not silently lost.

### Repository discovery

The repository whose `.agents/config.toml` (repo scope) and
`.agents/config.user.toml` (repo-user scope) a command reads and writes is:

1. the directory named by `--repo`, when given; otherwise
2. the **nearest version-control root** at or above the working directory (or
   above `ah agent start --cwd`): the nearest directory holding `.git` (a
   directory, or the file a linked worktree or submodule has), `.hg`, `.bzr`,
   `.fslckout` or `_FOSSIL_`. The starting directory is canonicalized first, so
   one reached through a symlink resolves to the repository it is in.

This is one rule, implemented once (`config_core::paths::discover_repo_root`,
whose marker list is `ah_repo::VcsRepo`'s), for every consumer of repository
configuration:

- `ah task` loads `<VcsRepo root>/.agents/…` (`VcsRepo::new(cwd)`, the same walk);
- `ah agent start` — its third-party-grant policy-floor gate **and** every
  resolution the session itself makes (Extensions, role Extensions, credential
  projection, the role prompt — where a local launch assembles it and where a
  remote `--server` launch checks the role before dispatch) — resolves from
  `--cwd` (else the working directory) by this rule, falling back to the
  starting directory itself when it is in no repository. The gate and the
  session therefore read the same repository layers. Not yet covered: the
  session-priority default (`[inbox] default-priority`) and a direct remote
  launch's server access still resolve from `--cwd` taken literally;
- `ah config --explain-security`, and every `ah config` subcommand — `show`,
  `get`, `explain`, `set` and `<key> --delete` — resolve the repository the same
  way, so a value `ah config set --scope repo` writes is the value `get` and
  `explain` read back, and a repository pin that refuses a `repo-user` write is
  the pin `explain` reports;
- the daemon resolves a task's configuration from the task's inputs
  ([Per-task resolution](#per-task-resolution)): its repository root is the
  one this rule finds from the task's workspace root (the workspace root
  itself when it is in no repository), and the process it launches resolves
  at that root rather than discovering one from its `--cwd`. The REST
  server's organization-context resolution for a workspace path
  (`resolve_session_org_context`, which its budget, proposal, suggestion and
  directory handlers use) reads the repository files at that path.
  _Approved 2026-12-07 by ZK (CKS-M2)._

Outside any repository (and without `--repo`) there is no repository scope:
`ah config set … --scope repo` fails, naming `--repo` as the remedy, and
`ah config --explain-security` prints
`repository: (none discovered from the working directory)`. A repository
that has no `.agents` directory yet still has a repository scope; a write
creates `<repo>/.agents/config.toml`.

This replaced a walk to the nearest ancestor holding an `.agents` directory.
That walk did not stop at the repository: in a repository without `.agents`
nested under a directory that had one, it chose the outer directory, so
`ah config set --scope repo` wrote a file `ah task` never read; and a
repository with no `.agents` yet had no repository scope at all.

### Admin-enforced values

Enterprise deployments may enforce specific keys at the System scope. Enforced values are read‑only to lower scopes. The CLI surfaces enforcement in `ah config <key> --explain` output and prevents writes with a clear error. See the initial rationale in [Configuration](Configuration.md).

**Write refusal.** "Lower scopes" are the layers a pin binds: every layer
above the pinning one in the precedence order (masking runs
foundation-upward). `ah config set`, `ah config <key> --delete` and the
`ah server remote-tasks enable|disable` toggle (which writes
`daemon.accept-remote-tasks` to the user scope) refuse a write into a scope
when a pin bound by a scope **below** it covers the written path — a pin on the
key itself, on a table containing it (`enforced = ["ui_broker"]` binds
`ui_broker.mode`), or on a key inside it (deleting `ui_broker` would rewrite a
pinned `ui_broker.mode`). The error names the key, the target scope, the
pinning scope and the pinned path
(`Cannot set 'ui_broker.mode' in user scope: it is enforced by the system scope's pin on 'ui_broker', which a user value cannot override`),
and nothing is written. The refusal is decided before the write: a
user-scope `ah config set` commits through the compare-and-swap writer, whose
retry after a conflict re-applies the same one-key patch, and a change to the
user file in between cannot add a pin that binds the user scope (a pin binds
only the scopes above its own). A write into the pinning scope itself (how the pinned
value is changed) or into a scope below it is not refused: the pin does not
mask that scope's value (a value below the pin simply loses the ordinary
merge). Only applied pins count; a [refused](#non-overridable-pins-generalized)
untrusted pin binds nothing. The lookup is `Provenance::pin_refusing_write`;
the refusal is `Provenance::refuse_pinned_write`'s value-free `PinnedWrite`.

**Every writer applies the rule.** A key a writer puts under `[general]` is
checked by the name the loader reads it as (`general.multiplexer` is
`multiplexer`). Beyond `ah config` and the remote-tasks toggle:

- `ah onboard` checks each of its writes — `general.multiplexer`,
  `general.agents`, `daemon.autostart`, `general.sign-in-skipped` and
  `remote-server` — against the resolution every command loads. A pinned value
  is **not written**; after the wizard it prints
  `Not saved: Cannot save 'multiplexer' in user scope: it is enforced by the system scope's pin on 'multiplexer', which a user value cannot override. The admin-enforced value is in effect.`
  for each, prints `Configuration saved to <file>` only for files it actually
  wrote, and prints `You are all set!` only when nothing was left unsaved
  ([User Onboarding](User-Onboarding.md#admin-enforced-pinned-values)).
- `POST /api/onboard/select-tools` refuses a pinned selection with
  `409 Conflict` carrying the same message, and writes nothing.
- `ah servers add|remove` refuse `servers.<name>`, `ah extensions
add|remove` (alias `ah extensions`) refuse `extensions.default`,
  `ah extensions enable|disable` refuse `extensions.<NAME>.enabled` — a pin on
  the key, on `[extensions.<NAME>]` or on `[extensions]`, and `--clear` too
  (`Cannot delete …`) — and `ah workspace import-legacy-config` refuses an
  import any of whose keys a pin below the workspace-file scope covers — each
  naming the pin, and writing nothing. The import's refusal is part of its
  compare-and-swap patch, so it is made on the file as it is at commit time
  and `--dry-run` reports it too.
- `ah breakage-reports enable|disable` apply a stricter check of their own to
  `breakage-reports.enabled`: any layer's `enforced` entry on the key or on
  `[breakage-reports]` — the user file's included — refuses `enable` of a value
  enforced `false` (`cannot change 'breakage-reports.enabled': it is enforced by
system configuration`) and makes both commands leave the key unwritten,
  since the consent gate's own `enforced_off` state is decided from the same
  set ([Breakage-Ingestion-API.md](Breakage-Ingestion-API.md#configuration-keys)).
- The background process's always-on listening switch is shown as managed
  (and cannot be toggled) when a pin below the user scope covers
  `background.always-on-voice` or `[background]`, and its save is refused.
- The TUI Settings dialog saves only the keys it owns, patched onto the
  existing file. A dialog value a pin below the selected scope covers is not
  written: the file keeps whatever it had for that key (nothing is overwritten
  or deleted), and the dialog's other values are saved. The dialog then stays
  open with a notice naming each such value
  (`Cannot save 'theme' in user scope: it is enforced by the system scope's pin on 'theme', which a user value cannot override`)
  until the next save; each is logged too. A dialog value the user cleared —
  the MCP config path, or every default agent — is removed from the file
  (`agent.mcp-config-path`, `default-agents.agents`) by the same rule: a
  removal such a pin covers is not made, the file keeps the key's value, and
  the notice names it the same way
  (`Cannot delete 'agent.mcp-config-path' in user scope: it is enforced by the system scope's pin on 'agent.mcp-config-path', which a user value cannot override`).
  The values to leave out and the removals to skip are decided before the
  write, so the compare-and-swap commit (at every writable scope) re-applies
  only the allowed values and removals after a conflict.

Every writer above refuses before it commits. Its compare-and-swap patch, which
is re-applied when another writer changed the file in the meantime, sets only
keys already checked, and a change to the target file cannot add a pin that
binds the target scope (a pin binds only the scopes above the layer that
declares it), so a retry never writes a refused key.

Writers that have no command-line resolution of their own (the REST
onboarding endpoint, `ah extensions add|remove`, the background process, the
TUI dialog)
check the pins of the discovered file layers (system, user, and the
repository layers when they have a repository). Known gaps: those writers do
not see a database-layer pin or a workspace-file pin; the onboarding wizard
still offers a choice for a pinned key (it saves nothing for it and says so
afterwards) rather than showing the enforced value; and the TUI dialog writes
every value it owns on each save (and removes each cleared one), not only the
edited ones, so while a pin
below the selected scope covers any of them every save shows the notice and
keeps the dialog open (Esc closes it), even when the user did not touch that
value and whether or not the file holds that key — the dialog still offers
the pinned value for editing rather than showing the enforced one.

### Typed values on the command line

`ah config set <key> <value>` (and `ah config <key> <value>`) receives the
value as text and writes it with the **schema type of the key**, read from the
same runtime schema the loader validates against
(`config_core::cli_value`): the text is read as a TOML literal — an integer
(`67108864`, `64_000`), a float, `true`/`false`, or an inline array
(`["a", "b"]`) — and that literal is written when the key accepts its type (an
integer also where the key takes a number); otherwise, when the key accepts a
string, the text is written verbatim as a string (quotes included). A value
that is none of the key's types is refused with the types the key takes
(`Cannot set 'plugin-host.max-crashes' in user scope: it takes an integer; the value given is not one`),
and a well-typed value is still validated against the schema, so a range, an
enum or a pattern refuses it with what the key accepts, read from the schema
(`Cannot set 'credentials.storage' in user scope: it takes one of "plaintext", "encrypted-file", "os-keychain", "broker-only"; the value given is not one`;
a range reads `it takes an integer from <min> to <max>`, a pattern
`a string matching the pattern …`). Tables (`object`)
are not written from the command line; set their keys one at a time. A key the
schema does not describe — the root admits keys it does not list — or describes
without a type is written as a string, as before. Before this, every value was
written and validated as a string, so no integer key (all of
[`[plugin-host]`](#plugin-host-section)) and no boolean key could be set
through the CLI.

**A refusal never quotes the value.** A configuration value is as likely as
not a secret (a token pasted into the wrong key), and refusals reach terminals
and logs. Every `ah config set` refusal names the key, the scope and what the
key accepts — its types, its enum's values, its range or pattern, all read
from the schema (`config_core::cli_value::describe_accepted`) — and never the
value. Schema validation's own messages are value-free for the same reason:
`config_core::loader::validate_against_schema` reports each failing key with a
schema-derived reason, as a loaded layer's faults always have. Before, an enum
or range refusal printed the validator's message, which embeds the instance
(`{"storage":"ghp_…"} is not valid under any of the schemas…`).

The write scopes are `user` (the default), `repo`, `repo-user` and
`cli-config` (the `--config` file). `repo` and `repo-user` write the
repository of [Repository discovery](#repository-discovery) — the same one
`get`, `show` and `explain` read — and a write is checked against the pins of
the same resolution those report from (every layer a command run there
loads, including that repository's). A key of a trusted-only
table is refused into an untrusted scope before anything is written:
`ah config set plugin-host.<key> … --scope repo` (or `repo-user`) fails with
the `[plugin-host]` trusted-scopes error rather than writing a layer
`effective_policy` would refuse. Deleting such a key from a repository file —
the repair — is allowed.

System-scope enforcement is the original, most-trusted case of a general
mechanism: **any** layer may mark keys it sets as non-overridable by the layers
above it. The org/team database layer, for example, uses the same mechanism
to pin org-wide policy that developers cannot relax. See
[Non-overridable pins (generalized)](#non-overridable-pins-generalized) for the
full rule and the pin-conflict resolution.

Use a single key `ui` (not `ui.default`) to control the default UI.

#### The managed layer

A deployment tool — a NixOS module configuring one named account, a Home
Manager module configuring its own — must not take over the user file, which
`ah config set`, `ah servers add`, onboarding and the settings screens write.
It writes the **managed** file instead: a read-only layer of its own, loaded
just above the system layer and below every other one.

1. The environment variable `AH_MANAGED_CONFIG`, when set and non-empty, names
   the file. It must be an absolute path; a relative value is rejected with a
   warning and no managed layer is loaded.
2. Otherwise the file is `users/<account>.toml` in the system file's
   directory, keyed by the invoking account's login name:
   `/etc/agent-harbor/users/<account>.toml` on Linux,
   `/Library/Application Support/agent-harbor/users/<account>.toml` on macOS,
   `%ProgramData%/agent-harbor/users/<account>.toml` on Windows. An account
   name that could leave the directory names no file.

A file that does not exist is no layer, as for the user file. One that does
not load is reported like any discovered layer ([A layer that does not
load](#a-layer-that-does-not-load)). `ah` never writes it: `--scope` accepts
no `managed` value. `ah config --explain` lists it as the `managed` layer
with its path, and `ah config <key> --explain` names it as the layer a value
came from.

Its trust tier is the invoking user's (as for the environment and
`--config`), because an environment variable can choose it; security-critical
keys belong in the system or user file.

Because the per-account path is derived from the account, every `ah` the
account runs — the daemon and an interactive shell alike — reads the same
managed file without any environment, which is what a system-wide
installation that configures one account needs. `AH_MANAGED_CONFIG` is for a
tool that cannot write there (Home Manager), which sets it both in the
session environment and in the daemon's service environment.

#### Host layers under a test run

The system file and the per-account managed file are the **host's**: on a
fleet host its deployment writes them, and they declare the production
server with the daemon's API key. Neither `AH_HOME` nor `HOME` moves them. So
under a test run (`NEXTEST` or `AH_TEST_HARNESS` set and not `0`, or a
non-empty `AH_TEST_SUITE_RUN_ID`) the loader does not read the machine's
real system file, nor the managed file derived from it
(`config_core::paths::host_layers_withheld`). A test that wants a host layer
points the system file into a temporary tree (the per-account managed path
follows it) or names its managed file with `AH_MANAGED_CONFIG`, which is
honoured as always. The test suite also points `AH_MANAGED_CONFIG` at a file
that does not exist; this rule is what holds when a test scrubs `AH_*` from
the `ah` it starts, since a scrub keeps `NEXTEST`. On 2026-12-03 test daemons
that had lost the suite's variable that way signed in to the production hub
with the host's API key and asked it to enroll the host's device
(`issues/2026-12-03-test-daemons-signed-in-to-the-production-hub-through-the-hosts-managed-config-security.org`).

### Configuration Layers and Precedence

Configuration values are resolved from multiple sources. Every source is a
**layer**; layers are ordered from broadest applicability (lowest priority) to
most immediate (highest priority), and a value set by a higher layer wins the
ordinary merge. Two families of layers exist: **file/env/CLI layers** (loaded on
the client) and **database layers** (server-authored, keyed by org/team,
workspace, and repository — see [Database Configuration Source](#database-configuration-source)).

Precedence order for **ordinary preferences** (highest to lowest):

1. **CLI flags** — command-line arguments override all other sources
2. **CLI --config** — additional configuration file specified via `--config`
3. **Environment variables** — `AH_*` prefixed variables
4. **Repo-user scope** — `<repo>/.agents/config.user.toml`
5. **DB repo scope** — database repository-level layer (see below). Higher
   priority than the in-tree repo scope; a value that conflicts with the in-tree
   repo scope is honored but **surfaced as a conflict warning** in the UI.
6. **Repo scope** — `<repo>/.agents/config.toml`
7. **DB workspace scope** — database workspace-level layer
8. **User scope** — `~/.config/agent-harbor/config.toml` (or `$AH_HOME/config.toml`)
9. **Workspace-file scope** — `.agents/workspace.toml` of the workspace's selected
   configuration source. Committed content shared by everyone who checks the
   workspace out, so it loses to the developer's own User scope and to the DB
   workspace scope, and beats the DB team and org scopes. Its trust tier belongs
   to the **loaded revision**: untrusted unless the loaded file is the enrolled
   revision of the enrolled source
   ([Workspace Repositories](Workspace-Repositories.md#configuration-source-and-precedence)).
10. **DB team scope** — database team-level layer. The more-specific of the two
    organization tiers; higher priority than the DB org scope so a team value
    refines an org value, but subject to any org (or system) pins.
11. **DB org scope** — database organization-level layer. Higher priority than
    the system scope (an org-wide default beats a machine default), but still
    subject to any **non-overridable pins** set by the system scope (see
    [Non-overridable pins](#non-overridable-pins-generalized)). Because pins mask
    foundation-upward, an org pin binds the higher DB team scope.
12. **Managed scope** — the account's managed file, `AH_MANAGED_CONFIG` or
    `/etc/agent-harbor/users/<account>.toml` ([The managed layer](#the-managed-layer)).
    Written by a deployment tool, never by `ah`.
13. **System scope** — `/etc/agent-harbor/config.toml` (or equivalent platform location)
14. **Built-in defaults** — defaults Agent Harbor's own built-in assets declare:
    today the default enablement of each built-in Extension
    (`extensions.<name>.enabled`, [Extensions → Built-in Extensions](Extensions.md#built-in-extensions)),
    read through the ah-lib overlay chain the trusted layers select. The model
    tiers are not a configuration layer: with no configured
    `agent-config.model-tiers` value a tier comes from ah-lib's world data
    ([Session-Settings.md](Shared-Agent-Configuration/Session-Settings.md#model-and-reasoning-effort)).
    Never a configuration file; every configured layer overrides it and may pin
    over it, and `ah config <key> --explain` reports it as the `built-in` layer.

The database layers are absent in a purely local/OSS run with no server; there,
the order collapses to the original file/env/CLI chain. When a `remote-server`
(or hosted deployment) is in effect, the client fetches the applicable database
layers and merges them at the positions above. Today the client merges the DB
workspace layer of an enrolled workspace — from this machine's database without
a server, from a server the invoking user named otherwise, and never from a
server only the checkout names ([Workspaces → Where enrollment state
lives](Workspaces.md#where-enrollment-state-lives)); the org, team and repo
layers are merged by the server's session resolution, the repo layer being the
one of the catalog repository the session's task runs in (the `repos` row whose
root is the task's `workspace_path`, else whose remote is its repository URL),
recorded on the session. See
[Database Configuration Source](#database-configuration-source) for how the
layers are keyed, stored, and injected.

**Two orthogonal axes.** Ordinary precedence (above) decides who wins a normal
merge. A separate, orthogonal mechanism — **non-overridable pins** — lets any
layer make a value binding on the layers that would otherwise override it. Pins
are what enforce policy (an org admin pins a value developers cannot change; a
developer pins a value their agents cannot change), independent of who wins the
ordinary merge. See [Non-overridable pins](#non-overridable-pins-generalized).

### Writing configuration files

Several commands rewrite configuration files in place (`ah config set`,
`ah servers add/remove`, onboarding, the TUI Settings dialog, `ah server
remote-tasks`). Every such write goes through one writer with the guarantees
below. They exist because configuration files are often **links** — a dotfiles
repository linked into place by GNU Stow or Home Manager, sometimes as a chain
(`~/.config/agent-harbor/config.toml` → a Home Manager store entry → a writable
file in the operator's repository) — and because AH is not the only writer:
editors, `git pull` in that repository, and several AH processes (CLI, TUI,
daemon) may touch the same file.

#### Links are preserved; the write lands at the destination

The writer resolves the path through every link to the final file and performs
the whole write **there**: the temporary file is created in the destination's
directory, renamed over the destination, and the destination's existing mode
is preserved. The links themselves are never replaced, so a linked
configuration stays linked and the change appears in the operator's
repository, where it can be reviewed and committed.

If the destination is not writable (for example, the chain ends in a read-only
store such as `/nix/store`, or the directory is read-only), the write fails
with an error naming both the link and the resolved destination, and telling
the operator to edit the source of the link. It never falls back to replacing
the link with a regular file.

A path that is not a link behaves exactly as before.

#### Atomicity

The new content is written to a temporary file in the destination directory,
flushed (`fsync`), and moved into place with a single rename (then the
directory is flushed), so a crash or a concurrent reader never observes a
truncated file.

#### Compare-and-swap: never overwrite a concurrent change

Writes are **patches**: the writer reads the current file (the **base**),
applies a key-level edit that preserves formatting and comments, and must not
publish the result if the file changed after the base was read — otherwise an
edit made in an editor, a `git pull` in the linked repository, or another AH
process would be silently lost.

The edit operates on the file's format-preserving document model
(`toml_edit`): comments, blank lines, key order and the formatting of every key
it does not touch are kept, and a key it replaces keeps its own comment lines
and trailing comment. A patch that leaves the file byte-for-byte unchanged
publishes nothing. This applies to every writer of a configuration layer and
the workspace file, at every scope: `ah config set` and `ah config --delete`,
`ah servers add/remove`, onboarding, the TUI Settings dialog, `ah server
remote-tasks`, the always-on voice toggle, `ah extensions enable/disable`, the
Extensions store (`ah extensions add/remove/install`) and `ah workspace
import-legacy-config`. (The `.ah-workspace` marker is a declaration written
whole by `ah workspace create/enroll`, not a configuration layer.)

No mainstream filesystem offers a content-conditional rename, so AH builds
compare-and-swap from an **atomic swap** where the platform provides one:

1. Read the base and record its fingerprint: SHA-256 of the content, plus
   device, inode, size and modification time as a fast pre-check.
2. Compute the patched content and write it to a temporary file in the
   destination directory (as above).
3. **Swap** the temporary file and the destination atomically:
   - Linux: `renameat2(…, RENAME_EXCHANGE)` (ext4, XFS, Btrfs, tmpfs, F2FS and
     others; some network and overlay filesystems refuse it).
   - macOS: `renamex_np(…, RENAME_SWAP)` (APFS, HFS+).
   - Windows: `ReplaceFileW` with a backup file, which atomically replaces the
     destination and hands back the replaced file as the backup.
4. The file swapped out (now at the temporary path, or the Windows backup) is
   exactly what was in place at the instant of the swap. Compare it with the
   base fingerprint:
   - **Equal:** the swap was a valid compare-and-swap; delete the swapped-out
     file. Done.
   - **Different:** someone wrote in between. Swap back immediately, restoring
     their version, then re-read it as the new base, re-apply the same
     key-level patch, and retry from step 2. After a bounded number of
     conflicts (default 5) the write fails with a conflict error naming the
     file.

The window in which a reader could observe AH's version before a swap-back is
the few microseconds between steps 3 and 4, and only when a conflict actually
happened; a lost update is impossible because the other writer's content is
never discarded.

Where no atomic swap is available (the call is unsupported on that
filesystem), the writer falls back to **check-then-rename**: re-verify the
fingerprint immediately before the plain rename. This narrows the race to the
gap between the check and the rename but cannot close it; `ah config --explain`
and debug logs record which commit method was used.

AH's own processes additionally serialize their writes to one file with an
advisory lock on a sidecar `<file>.lock` in the destination directory (`flock`
on Unix, `LockFileEx` on Windows), so AH writers never race each other and the
compare-and-swap only has to catch writers outside AH, which do not take the
lock.

### A layer that does not load

A configuration layer is **all-or-nothing**: a file that does not parse as TOML,
or that does not validate against the configuration schema, contributes nothing
rather than contributing the half of itself that was well-formed. That follows
from the merge operating on whole documents, and it is not going to change
cheaply — but it makes the diagnostic load-bearing, because the user's own
belief about their configuration is now wrong in a way nothing about the
resolved values reveals.

A **retired key** — one renamed without a read alias — also makes its layer
invalid, with a fault that names the key and its replacement. Without that, the
old spelling would load cleanly and configure nothing. The retired keys are every
key under `[extras]`, each now the same path under `[extensions]`: the section's
`extras.default`, `extras.trust.unsigned` and `extras.trust.require-signature`,
and the per-Extension `extras.<name>.*` keys (enablement, options, the disabled
state) ([Extensions](Extensions.md)). So is a layer that writes per-Extension keys
under a name the `[extensions]` section reserves — a table at
`extensions.default`, or a key under `extensions.trust` that is not one of the
trust policy's ([Extensions → Reserved names](Extensions.md#reserved-names)).

Two policies, by **who chose the file**:

- **A discovered layer** (system, user, workspace file, repo, repo-user) is **loaded if it can
  be, skipped with a warning if it cannot.** The warning names the scope, the
  absolute path, and the **failing key or the failing line**, and goes to
  standard error on every invocation that resolves configuration — not to the
  log, because the log level is itself a configuration key and logging is
  initialized after the merge. It never quotes a **value** from the file: a
  configuration value is as likely as not a secret.

  Refusing the command outright was weighed and rejected here. The system
  layer is not writable by the user whose CLI it would break; a repository's
  `.agents/config.toml` is untrusted input, so one committed typo would be a
  denial of service against everyone who checks the repository out; and the
  command that repairs the file is `ah config`, which resolves configuration
  itself.

- **An explicitly named layer** (`--config <path>`) is **refused**, whether it is
  missing, unreadable, or invalid, with the same file-and-key diagnostic. The
  caller named that file for that invocation: nothing else is lost by refusing,
  dropping the flag restores the CLI immediately, and a per-invocation layer
  that silently resolves to nothing is indistinguishable from the flag never
  having been passed.

Why the warning is mandatory rather than advisory: the keys whose entire purpose
is restraint are in this file. Losing the `[sandbox]` profile, its `rw-paths`,
`allow-network`, the `[secret-shielding]` mode or the `[credentials]` scope
**fails open while looking configured** — the
session runs with whatever the remaining layers (or the defaults) permit, which
is exactly the direction
the restraint was written to prevent. The built-in `local` profile has the network
open (☐ the code still has it off; [the operator's decision of 2026-12-04](Sandbox-Profiles.md#the-default-sandbox-has-the-internet-on)),
so a lost `allow-network = false` or a lost selection of a stricter profile gives
the session the internet. The _policy_ that closes it is this file, and a policy
that was discarded is not a policy. Under a third-party grant the
[launch gate refuses](#security-critical-keys-and-the-monotonic-policy-floor)
rather than warning, because the floor cannot certify a configuration it never
saw. `ah config --explain-security` reports each layer's load outcome.

### Security-critical keys and the monotonic policy floor

The precedence order above (CLI > `--config` > ENV > repo-user > repo > user > system)
is correct for **ordinary preferences**, but it is **unsafe for security controls**: it
places CLI flags, `--config`, environment variables, and the repo/repo-user scopes
**above** the System (and org/grant) scopes. A workspace is untrusted input — a malicious
repository can ship an `.agents/config.toml` that sets `[sandbox] mode = "disabled"`,
`allow-network = true`, `sandbox.debug = true`, `rw-paths = ["~/.ssh"]`,
`[secret-shielding] mode = "off"`, or a plaintext request-capture preset, and ordinary
precedence would let that repo scope **relax** the user's secure defaults before any
higher-trust policy (or a third-party grant's stronger invariants) applies.

Configuration keys are therefore split into two classes:

- **Ordinary preferences** — resolved by the normal precedence order above. Examples:
  `ui`, `editor`, `terminal-multiplexer`, `browser-profile`, `log-level`, timeouts.
- **Security-critical keys** — resolved by a **monotonic policy lattice**: a lower-trust
  scope may only make policy **stricter (narrow)**, never **weaker (relax)**. An
  enforced System / org / grant policy is applied **last**, as a **non-overridable
  constraint**, after the ordinary merge. The security-critical set is at least:
  - `[sandbox] mode`, `allow-network`, `debug`, `containers`, `vm`, `allow-kvm`;
  - filesystem mounts — `rw-paths`, `overlay-paths` (adding host read/write is a
    relaxation; `blacklist-paths` may only be _extended_, never shrunk, by a lower scope);
  - `[secret-shielding] mode`, `patterns`, and its `secrets[]` **sources** (see
    [Trust-tiered secret-shielding sources](#trust-tiered-secret-shielding-sources));
  - request-capture / plaintext-artifact writers and `record_llm_bodies`-style options;
  - third-party mode and any monitoring-profile selection;
  - `repo.llm-policy.allowed-providers` and `allowed-accounts` (set intersection: a
    lower-trust scope may only narrow), and the routing attributes
    `repo.llm-policy.classification`, `organization` and `tags` (honoured only from
    trusted scopes) — see
    [Repository LLM Provider/Account Policy](#repository-llm-provideraccount-policy-and-credential-switching);
  - `[network] allow-dynamic-domains` — arming the egress broker lets the agent
    request runtime network domains, which _widens_ egress, so a lower scope may
    only turn it off, never self-grant it (see
    [Sandboxing/Egress-Broker.md](Sandboxing/Egress-Broker.md)).
  - `agent-session-user` — it selects the OS identity an agent session runs as,
    so a repo-scoped value naming a more privileged account is a
    privilege-escalation attempt (see
    [Agent session identity](#agent-session-identity)). There is no
    lattice ordering over account names, so it is **not** clamped
    automatically: it is reported by `ah config --explain-security` as coming
    from an untrusted scope, and hosts that clone untrusted repositories should
    pin it with `enforced = ["agent-session-user"]` at the system or user scope.
    What _is_ automatic is a deny-list: a value naming a machine service
    account, the superuser, or a group is refused outright and unconditionally,
    at every identity source and with no configuration switch that could turn
    the refusal off.
  - every `[repository-fetcher]` key (✓ RSF-M1 stage 4) — honoured only from
    trusted scopes (`TrustedScopesOnly`). A repository could otherwise switch
    the user's background fetching off, make it fetch other remotes or point
    its mirrors at another location; an untrusted value is ignored and
    reported (see [`[repository-fetcher]`](#repository-fetcher-section)).
    The daemon goes further and reads the section only from the system,
    managed and user files.
  - `[badges] merge-detector-interval` and `merge-detector-lookback`
    (☐ badge M6, approved 2026-11-26 by operator, relayed by fm-mgr) — honoured only from trusted scopes
    (`TrustedScopesOnly`), and read by the daemon only from the system,
    managed and user files, as `[repository-fetcher]` is: a repository could
    otherwise stop the periodic merge detector watching the user's requests
    or make it pass at its floor (see [`[badges]`](#badges-section)).
  - `agent-config.agents.cursor.managed-home` and
    `agent-config.agents.antigravity.managed-home` ([status:proposed],
    SAC-M17) — honoured only from the `configured` tier, as the Manager's
    mandate is: neither an untrusted layer nor the invoking user's input
    (the environment, the managed file, `--config`, command-line overrides)
    can switch it on, since an agent could otherwise choose which of the
    user's sign-ins the GUI application works under for a launch it makes.
    `--managed-home` is the per-launch route, under its own guard. Such a
    value is ignored and reported (see
    [Shared Agent Configuration § An opt-in managed home](Shared-Agent-Configuration/README.md#an-opt-in-managed-home-for-the-gui-applications)).
  - `[breakage-reports] enabled`, `dry-run`, `endpoint` and `subsystems` — a
    repository may turn reporting off (or into a dry run) and remove
    subsystems, never turn it on, and its `endpoint`, which would receive the
    installation token, is ignored (see
    [`[breakage-reports]`](#breakage-reports-section)).
  - the Manager's mandate: `[manager] auto-answer` (its Manager categories; its
    `safety-prompts` element keeps S6's layers) and `question_automation.mode`
    (approval: pending) — honoured only from the `configured` tier, so neither an
    untrusted layer nor the invoking user's input (`--auto-answer`,
    `AH_AUTO_ANSWER`, `--config`) widens or narrows what the Manager may
    decide; such a value is ignored and reported, and a configured layer that
    cannot be read leaves the Manager deciding nothing (see
    [`[manager]` Section](#manager-section) and
    [Manager-Agent.md → The mandate and the consent rule](Manager-Agent.md#the-mandate-and-the-consent-rule)).
  - `[credentials.account-limits.fallback-exercise] device-class` and `ratio`
    — a raised exercise ratio means more unattended provider traffic from the
    operator's accounts, so a lower-trust layer may only set the class
    `production`, and its `ratio` is ignored (see
    [`[credentials.account-limits]`](#credentialsaccount-limits-section)).
    The table is `host` scope, so the loader refuses a repository's or
    workspace's value before the floor sees it
    ([Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys); approval:
    pending).
  - `[credentials.account-limits.probe] enabled`, `min-interval`,
    `stale-after`, `max-per-day` and `exclude-accounts` — the setup-token probe
    spends model quota, so a lower-trust layer may turn `enabled` off (never
    on), may only add accounts to `exclude-accounts`, and its values of the
    other three are ignored (see
    [`[credentials.account-limits]`](#credentialsaccount-limits-section)).
    The table is `host` scope, so the loader refuses a repository's or
    workspace's value before the floor sees it; `enabled` and
    `exclude-accounts` are `host-narrowable` in these directions once a
    task's resolution narrows them
    ([Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys); approval:
    pending).
  - `[credentials] storage-path` and `[credentials.minting]
on-demand-accounts` — honoured only from trusted scopes. A repository
    could otherwise point the credentials registry at a directory it
    controls, or opt accounts in to unattended minting, which
    `Vault-Account-Credentials-Operations.md` restricts to this device's
    user configuration. An untrusted value is ignored and reported by
    `ah config --explain-security` (decided 2026-11-16).
  - `[credentials.crypto] memory-kib`, `iterations` and `parallelism` — the
    Argon2id cost of a written encrypted key. A lower-trust scope may only
    raise them: a lower value is clamped to the strictest trusted value, or
    to the default (64 MiB, 3, 1) when no trusted scope names one (decided
    2026-11-16). The other `[credentials]` keys are ordinary preferences.
  - `[screen-activity] paused` and `[screen-activity.exclusions] deny-apps`
    and `deny-urls` — a repository or workspace layer may pause screen
    capture and add deny-list entries, never resume capture or remove an
    entry (see [`[screen-activity]`](#screen-activity-section)).
  - `[credentials.interventions] cloaking` and `cloaking-risk-acknowledged`
    — cloaking sends a subscription login under another client's identity,
    which a provider may answer by restricting the account, so a
    repository or workspace layer may only turn it off and cannot
    acknowledge the risk, and a third-party grant pins both off
    (`third_party_cloaking_forbidden`; see
    [Credential-Switching.md § Configuration flags (ACS-M2)](3rd-Party-Agents/Credential-Switching.md#configuration-flags-acs-m2)).
  - `[anti_halting.proxy_silence] on_silence` — `investigate` launches an
    agent session that reads a stalled session's evidence and files issues
    into a repository, so a repository or workspace layer may only set
    `notify` (see
    [`[anti_halting.proxy_silence]`](#anti_haltingproxy_silence-section)).
  - the `[telemetry.otel]` export settings — `preset`, `protocol`,
    `endpoint`, every credential reference (`public_key_env`,
    `public_key_file`, `secret_key_env`, `secret_key_file`, `api_key_env`,
    `api_key_file` and each `headers_env` entry), and the routing keys
    `tenant_id` and `dataset` — are honoured only from trusted scopes, the
    rule `breakage-reports.endpoint` follows: a repository's value is
    ignored, because it would choose where the sessions run in it export
    and which of the user's environment variables and files the exporter
    sends there. The content switches `include_prompts`,
    `include_tool_arguments`, `include_command_args` and
    `include_command_output` may only be turned off, and
    `hash_account_names` only on, by a repository. `enabled` stays an
    ordinary preference: a repository may turn export on or off, and on
    exports only to an endpoint a trusted layer configured (see
    [`[telemetry]`](#telemetry-section)). Approved 2026-11-12 by the
    operator, relayed by fm-mgr (OpenTelemetry-Observability-Export M6).
  - `[semantic-index] embedding-endpoint`, `embedding-api-key-env` and
    `embedding-api-key-file` — the endpoint receives the repository's document
    text and the key names which of the user's secrets is sent with it, so they
    are honoured only from trusted scopes, the rule `breakage-reports.endpoint`
    follows: a repository's value is ignored and reported. Every other key of
    the section is an ordinary preference: a repository may choose its model
    or turn embeddings off, and it reaches only an endpoint a trusted layer
    configured (see [`[semantic-index]`](#semantic-index-section)). This is
    SI-REQ6 of [Semantic-Index.md](Semantic-Index.md), approved by the
    operator on 2026-11-26.
  - `servers.<name>.trust` and `servers.<name>.allow-non-tee-managed` — a hub's
    trust level decides who may vouch for executors that receive the user's
    credentials, so only the user and org scopes are read, a lower scope may
    only lower trust or turn the allowance off, and the commercial Agent Harbor
    hub cannot be raised to `trusted` (see [Hub-Trust.md](Hub-Trust.md)).
  - `[fleet.remedies.rent]` — automatic renting spends money, so it is read
    from the user scope and the DB workspace and org scopes. A repository,
    environment or command-line scope may only lower `policy` or narrow the
    caps, classes, pools and providers, never enable renting or raise a cap
    (see [Compute-Remedies.md → Rental policy](Fleet-Balance/Compute-Remedies.md#rental-policy)).
  - `intents.from-links.session-popup` — whether a session popup link from the
    operating system's URL handler or `ah open` asks first. A link a web page
    fires must not reach a popup unconfirmed against the user's choice, so the
    key is a ladder from `open` (the default) to `ask`: any scope may turn the
    confirmation on, and none can turn off a stricter value
    ([Intents.md § Open a session popup](Intents.md#open-a-session-popup)).
  - the security-critical `[agent-config]` values — `agent-config.hooks`,
    `agent-config.permissions` (`allow`, `ask`, `deny`, `approval-mode`,
    `strict`), `agent-config.env`, `agent-config.mcp-servers.<name>.command` and
    `.url`, `agent-config.commands.<name>.prompt` when it uses `!{…}`,
    `agent-config.agent-sandbox` (monotonic), `agent-config.lsp.servers.<name>`,
    `agent-config.{shell,tool-environment,additional-directories,dangerous-command-guard}`,
    the agent-specific keys
    [Agent-Specific.md](Shared-Agent-Configuration/Agent-Specific.md) marks SC,
    every `agent-config.agents.<agent>.native` leaf, and each of these in its
    per-agent form `agent-config.agents.<agent>.<key>`. A
    repository or workspace layer may add `deny` and `ask` rules, choose a
    stricter mode and turn `strict` on freely; its other values of these keys
    need the user's consent, recorded in the store `branch.post-create` uses,
    and under a third-party grant they are refused
    ([Shared Agent Configuration § Security](Shared-Agent-Configuration/README.md#security)).

**Monotonic evaluation.** For a security-critical key, the effective value is the
**most restrictive** value across the scopes that are permitted to set it, and then
clamped by the enforced System/org/grant floor. A lower-trust scope that requests a
_more permissive_ value than an enforced higher-trust value is **ignored** (and, for a
third-party grant, may cause launch refusal — see below). Concretely: `mode = "disabled"`
or `allow-network = true` or `debug = true` or `secret-shielding mode = "off"` requested
from **repo** or **repo-user** scope **cannot** downgrade a stricter user/system value or
a third-party-grant floor; it may only ever be honored if **no** higher-trust scope
mandates something stricter and the session trust class permits it. Where no trusted
scope names a value, `[extensions.trust] unsigned` keeps its built-in `warn` as the
floor: a repository's `allow` alone reads `warn`, its `refuse` stands, and the user's
own `allow` holds.

**Third-party grants have a hard, non-overridable floor.** When a session runs under a
third-party BYOS grant, the grant applies a **policy floor after config merge** that
**cannot** be relaxed by CLI flags, `--config`, environment variables, or repo/repo-user
config: sandbox enforced (generic `disabled`/`local`/`container` rejected in favor of the
named `third_party_native_minimal_v1` profile), `allow-network` brokered-only,
`debug = false`, secret shielding `!= off`, plaintext writers unreachable, and monitoring
pinned to `third_party_no_store`. A merged config that would violate the floor causes the
launch to be **refused**, never silently downgraded. This release refuses every launch
under a third-party grant before the floor applies
([Sandbox-Profiles.md → Third-party grants in this release](Sandbox-Profiles.md#third-party-grants-in-this-release)). The normative floor lives in
[Third-Party-Web-Integration.md → Third-party-grant policy floor](../platform/specs/Third-Party-Web-Integration.md#third-party-grant-policy-floor-non-overridable).

**The key set is closed, and the compiler holds it closed.** The security-critical
classification lives in exactly one declaration —
`ah_config_types::policy_floor::SecurityCriticalKey`, built by the
`security_critical_keys!` macro — which emits, from the same lines, the variant list,
`SecurityCriticalKey::ALL`, each key's dotted spelling, each key's lattice ordering
(which direction is "stricter"), and each key's third-party-grant rule. A key cannot be
added without stating all four, and it cannot be added to the enum without appearing in
`ALL`. Scope trust is likewise a single wildcard-free `match`
(`config_core::Scope::trust_tier`), so a new configuration scope is a **compile error**
until somebody states its tier rather than being silently trusted; the Extensions
layered-default floor consumes that same mapping.

Three sections exist primarily so the floor has keys to constrain:
`sandbox.profile` (the named, versioned confinement profile), `[monitoring]`
(`profile`, `plaintext-artifacts`, `record-llm-bodies`, and the
[LLM traffic capture](#monitoring-section) keys) and `[session]`
(`trust-class`). Every key in the latter two is security-critical.

**Scope trust is three-valued, and the grant is not a scope.** Untrusted workspace
scopes (`repo`, `repo-user`, and the workspace file at any revision other than the
enrolled one) may narrow and never relax. The workspace file is the one scope whose
tier is carried **per loaded layer** rather than by the scope: the resolved
provenance records each loaded layer's tier, and the floor, the Extensions floor and
`--explain-security` read it from there, so a scope-only answer cannot trust a
revision nobody enrolled. The invoking user's own input
(`ENV`, `--config`, flags) may relax for their own session but **not** under a
third-party grant — `--no-monitoring` is refused outright there. The enforced
system/org/**grant** policy is applied **after** every scope has resolved, so
"non-overridable" is structural rather than a precedence number: the grant never enters
the precedence list at all.

**The constrained value reaches the consumers, and for some keys that is a behaviour
change worth stating plainly.** The lattice is applied **in the resolution path**: by the
time anything holds a resolved configuration, the merged document has the effective value
of every security-critical key that a layer sets, so a consumer cannot read another value
by forgetting to ask the floor. The keys of a named entry (a data source, an account, a
provider, a header), those of `[agent-config]`, and `extensions.default` get theirs from a
resolver of their own. Two consequences:

- **A repository that declares its own `rw-paths` or `overlay-paths` now needs a trusted
  scope to name them.** Those keys default to the empty list and growing them is a
  relaxation, so with **no** user/org/system scope naming a value the floor **is** the
  empty list and a repo-scope addition is clamped away — whether or not a third-party
  grant is present. A project that relied on `.agents/config.toml` alone to carve out, say,
  `rw-paths = ["build", "target"]` must now have those paths named by the user (or a
  higher) scope, or agree with a value that scope already names.
  `ah config --explain-security` shows the clamp and the scope it came from.
- **`blacklist-paths` moves the other way**: growing it _tightens_, so a repository
  **adding** an entry is honoured and one **removing** an entry is clamped back to the
  higher-trust list.

**`ah config --explain-security`.** In addition to `ah config <key> --explain` (which
shows scope resolution and admin-enforcement for a single key), `ah config
--explain-security` prints, for **every** security-critical key: the **requested** value,
the **scope** that requested it, whether that scope is **permitted** to set it, and the
**effective constrained** value after the monotonic lattice and any System/org/grant floor
are applied — so a would-be downgrade is visible, auditable, and testable. Conformance: a
repo `.agents/config.toml` that requests `mode = "disabled"`, `allow-network = true`,
`secret-shielding mode = "off"`, `debug = true`, and `rw-paths = ["~/.ssh"]` MUST resolve
(for a normal session) to no-weaker-than the user/system value, and (for a third-party
grant) to the enforced floor or a refused launch — never to the relaxed repo values; and
`--explain-security` MUST show both the requested and the effective constrained values.

### Key scopes: daemon-wide and task-scoped keys

> **Status:** ◐ The declaration, enforcement at load, reporting and the
> writes (CKS-M1) and per-task resolution (CKS-M2) are implemented;
> organization-scoped values (CKS-M3) are planned. Direction approved
> 2026-11-24 by operator (relayed by fm-mgr); this text, including the scope
> names, the layer sets, the reporting format and the migration rule:
> _Approved 2026-12-01 by ZK (per-key configuration scopes)._ The statements
> marked _(direction)_ restate the direction. The open questions below stay
> open until answered. The passages marked approval: pending are CKS-M1's
> amendments.
>
> **Milestones:** [2026-11-24-Configuration-Key-Scopes](../milestones/2026-11-24-Configuration-Key-Scopes.milestones.org)
> (CKS-M0 to CKS-M3). Triggering defect:
> [issues/2026-11-24-explain-security-reports-a-workspace-files-repository-fetcher-value-as-honoured-although-the-daemon-ignores-it.org](../issues/2026-11-24-explain-security-reports-a-workspace-files-repository-fetcher-value-as-honoured-although-the-daemon-ignores-it.org).

The layer model above says which layers exist and how they combine. It does
not say which layers a given key may come from. That is each key's **scope**,
declared once for every reader: a reader that chose its own layers could
disagree with another reader of the same key, and `ah config
--explain-security`, which reports the monotonic policy floor over the layers
of the directory it runs in, could report a value as honoured that the daemon
never sees. (approval: pending)

#### Requirements

##### CKS-REQ1: A daemon started from any directory applies each task's own configuration

_(direction)_ The daemon can be started from any directory, and it can know
about several workspaces. It applies the configuration of workspaces and
repositories per task, not once for the directory it was started in.
Observed by: two tasks in two workspaces, launched by one daemon, each
resolving the task-scoped values of its own workspace and repository.

##### CKS-REQ2: Every configuration key declares its scope

_(direction)_ The configuration system defines the scope of each
configuration key. Observed by: every key the configuration schema describes
having a declared scope, and no reader choosing its own layers.

##### CKS-REQ3: A daemon-wide key cannot be loaded from workspace settings

_(direction)_ A key that affects the daemon's behaviour regardless of
workspace is not loadable from workspace settings. Observed by: such a key
set in a workspace file, at any revision, having no effect and being
reported.

##### CKS-REQ4: Task-scoped keys can be set in the workspace

_(direction)_ Keys that affect the tasks the daemon starts can be specified
in the workspace. Observed by: a task-scoped key in a workspace file or
repository file taking effect for tasks in that workspace, subject to the
monotonic policy floor.

##### CKS-REQ5: One declaration for every reader and for the report

_(direction, fm-mgr's restatement)_ `ah config --explain-security` reports
from the same declarations the daemon and the per-task resolver read, so the
three cannot disagree. Observed by: for every key, the report's effective
value being the value its reader uses.

#### The scopes

`Serves: CKS-REQ1, CKS-REQ2, CKS-REQ3, CKS-REQ4`

Each key has exactly one scope:

| Scope        | Read by                                                                                                                                                                                                                                                                         | Layers admitted                                                                                                                                                                                                                                                    |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `host`       | A long-lived process shared by every workspace on the host, for its own behaviour: the per-user daemon (`ah daemon serve`, `ah server start`, the auto-daemonization target) and its subsystems (repository fetcher, account limits scheduler, idle shutdown, fleet enrollment) | Built-in defaults, system, managed and user files. Never the workspace file (at any revision), a database layer, a repository file, or the repo-user file. The reading process's environment and command line only when the key's declaration admits them (below). |
| `task`       | Whoever acts for one task or session: `ah agent start` and the launchers, and the daemon when it prepares, launches or observes the task (its telemetry table, its Extensions scope, its credential projection)                                                                 | Every layer (but no workspace or repository layer for a [`sudo` table](#sudo-section)), resolved at the task's workspace and repository ([Per-task resolution](#per-task-resolution)).                                                                             |
| `invocation` | The foreground `ah` process, for its own presentation: `ui`, the TUI keys, `editor`, `terminal-multiplexer`, `[keymap]`                                                                                                                                                         | Every layer, resolved at the invocation's working directory (or `--repo`), as `load_config` does today. The daemon never reads an invocation key.                                                                                                                  |

Why a third scope: these keys are neither daemon-wide (a workspace may choose
its own editor) nor about a task (a TUI launched outside any task reads
them). Declaring them separately lets the daemon refuse to read one by
accident, and lets `ah config --explain` say which process uses the value.
Whether `invocation` should instead be folded into `task` is open (§ Open
questions).

A scope bounds the layers a key may come from; a key may admit fewer.
`user-config-location` stays system-only within `host`, and a security-critical
`task` key keeps its lattice. `[sudo]`, `[sandbox.sudo]` and the same tables of an
execution profile are `task` keys that admit no workspace or repository layer, from
a file or from the database ([`[sudo]` Section](#sudo-section)). Scope and security-criticality are independent:
`repository-fetcher.*` keys are `host` and security-critical, and the
`[sandbox]` keys are `task` and security-critical.

**The daemon's own environment and command line.** By default a `host` key
does not admit the environment, `--config` or flags of the process that reads
it. A daemon a CLI auto-started inherits the environment of the shell that
started it, so admitting it would make the daemon's behaviour depend on how
and where it was started, which is what CKS-REQ3 rules out for workspace
files. A key whose purpose is a per-process override declares
`process-input = admitted` and names the variable or flag
(`daemon.idle-timeout-secs` and `ah server start --idle-timeout`;
`llm-proxy.allow-plain-http` for `ah server start`). Each such admission is
listed in the key's section. _Approved 2026-12-04 by ZK (CKS open question 2: the daemon's environment and command line)._

**Daemon-wide keys a task may narrow (`host-narrowable`).** A fourth scope,
for a key whose value the daemon holds for the
host but which a workspace or repository may restrict for its own tasks.
_Approved 2026-12-04 by ZK (CKS open question 3: a fourth scope, daemon-wide and narrowable per task)._ Its rules:

- The host value, resolved from the `host` layers, is the ceiling.
- A workspace or repository layer, resolved for the task as a `task` key is,
  may move the value only in the narrowing direction the key declares (for
  example: turn a probe off; add entries to an exclusion list); a value that
  would widen it is refused and reported like a scope refusal.
- The user sees one key name. `ah config --explain-security` shows the host
  ceiling and the narrowed value for the task or directory it explains.

Details below are approval: pending. Each `host-narrowable` key declares its
narrowing direction: turn off (boolean `false` wins) or add entries (a list
of exclusions is a union); an allow-list would narrow by intersection. A key
whose value has no such order cannot be `host-narrowable`. The daemon
applies the narrowed value for the work it does for that task's workspace or
repository (the probe of that repository's accounts, the fetch of that
workspace's remotes) and the ceiling for everything else. Until a task's
resolution narrows it ([Per-task resolution](#per-task-resolution)), the
loader admits and reports a `host-narrowable` key exactly as a `host` key: a
workspace or repository value is refused. The `host-narrowable` keys:

| Key                                                 | Narrowing direction |
| --------------------------------------------------- | ------------------- |
| `credentials.account-limits.probe.enabled`          | turn off            |
| `credentials.account-limits.probe.exclude-accounts` | add entries         |
| `repository-fetcher.exclude`                        | add entries         |

`[inbox] default-priority`, the third candidate, is `task`, not
`host-narrowable`: it is the level a session starts at, chosen by the launch
that creates the session (its flag, its environment, its workspace and
repository layers), and a priority level has no narrowing order.

#### The declaration

`Serves: CKS-REQ2, CKS-REQ5`

The scopes are declared once, in `ah_config_types` beside
`policy_floor::SecurityCriticalKey` (`ah_config_types::key_scopes`): a table
of dotted keys or section prefixes, each with its scope and, for a `host` or
`host-narrowable` key, whether process input is admitted, whether it is
`org-scoped` ([Organization-scoped values](#organization-scoped-values)) and,
for a `host-narrowable` key, its narrowing direction. The longest matching
prefix decides, so `repository-fetcher` covers the whole section and a key
inside a section may override its section's entry. A `*` segment stands for
one name of a table keyed by name (`servers.*.enroll`). (approval: pending:
the declaration's org-scoped flag, narrowing direction and `*` segment.)

Every consumer reads this table and nothing else:

- the loader (`config-core`), which applies it while building layers (below);
- `load_host_config`, the only resolution a `host` reader uses;
- the per-task resolver;
- `ah config --explain`, `ah config --explain-security`, `ah config get` and
  `ah config set`.

Completeness is tested, not assumed. A test walks the schema `config-core`
validates against (`config_core::schema::SchemaRoot`) and fails for any key
with no explicit entry. A second test fails for any `SecurityCriticalKey`
with no explicit entry. No reader keeps a layer list of its own: the
`[repository-fetcher]`, `[badges]` and `[vcs-activity-metrics]` keys are
declared `host`, process input not admitted, and their readers read what the
loader admitted. The complete classification is published in
[configuration-keys-inventory.md § Key scopes](configuration-keys-inventory.md#key-scopes).

#### Enforcement at load

`Serves: CKS-REQ3, CKS-REQ5`

The loader applies scope admission to each layer before it applies pins and
before the monotonic floor:

1. **Scope admission.** A key set in a layer its declaration does not admit
   is removed from that layer's document. The provenance records it as a scope
   refusal: the key, the layer (with its loaded tier, so an enrolled workspace
   file is named as such), and the key's scope.
2. **Pins.** A pin a layer declares on a key that layer may not set is
   refused and recorded with the existing refused pins, as an untrusted
   layer's pin on a security-critical key is (`PinRefusal`). A workspace or
   database layer therefore cannot pin a `host` key and so mask the user's own
   value, and a workspace or repository layer cannot pin `[sudo]`. A pin on a
   table that contains such a key binds the rest of the table and leaves that
   key alone; the key is recorded as refused for the pin. (approval: pending: the
   table-pin rule.)
3. **Ordinary merge** over the admitted values.
4. **Monotonic policy floor** over the admitted layers, then the third-party
   grant floor, as in
   [Security-critical keys and the monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor).

A refused value does not stop the load. The layer's other keys load, and each
`(layer, key)` pair is reported once per process as a warning naming the key
and the layer, never the value. A committed workspace file that sets a
daemon-wide key must not deny the CLI to everyone who checks the workspace
out, for the reason an invalid workspace file is reported and skipped
([A layer that does not load](#a-layer-that-does-not-load)). The behaviour
matches `UntrustedValueIgnored` (ignored and reported), but the cause is the
key's scope, not the layer's trust.

Because refused values are removed at load, a `host` key resolves the same
way in every directory. `ah config get repository-fetcher.interval` in a
workspace prints the value the daemon uses.

**Writes.** `ah config set --scope repo` and `--scope repo-user` of a `host`
key fail, naming `--scope user` as the remedy; so does `--scope cli-config`
for a key that admits no process input, and a write of a table that contains
such a key. `ah config set` writes no workspace file and no database layer.
The REST API and the CLI write database fragments only through editors of
fixed task-scoped sections (Extension enablement and options, plugin
enablement, spend budgets, the organization roster), none of which can hold
a `host` key; a writer that stores a fragment document or pin list a user or
an administrator supplies checks it first
(`ah_config_types::key_scopes::refused_fragment_key`) and refuses a fragment
that sets or pins a `host` key, naming the key and `--scope user`. Nothing is
written. Deleting such a value from a scope that may not set it stays
allowed: it is the repair. `ah config set` of a [`sudo` table](#sudo-section) in the
`repo` or `repo-user` scope fails in the same way. A value already stored in a
database layer is refused at load like any other. (approval: pending:
`--scope cli-config`, table writes, where fragment writes are checked, and deletion.)

#### Per-task resolution

`Serves: CKS-REQ1, CKS-REQ4`

The daemon resolves `task` keys for each task, from that task's inputs:

- the task's workspace root (the session's workspace path) and the workspace
  file of that workspace's selected configuration source, with the tier its
  loaded revision earns;
- the repository root found from the workspace root by
  [Repository discovery](#repository-discovery), with its repo and repo-user
  files;
- the database layers selected by the task's organization, team, workspace
  identity and catalog repository (as the server's session resolution
  selects them);
- the launch's own flags: the `--config` file and the per-invocation values
  of the launched command line, applied by the process whose command line it
  is. A REST launch request carries no configuration values, so the daemon's
  own reads of a task apply none.

The daemon's working directory is never an input. The environment layer is
the resolving process's own: the daemon's for the daemon's reads, and for the
launched process the environment it inherits from the daemon (open question
6).

One resolver serves every reader of a task key
(`ah_rest_server::task_config::resolve_task_configuration`): the daemon's
executor and the process it launches (`ah agent start` and the direct
launchers) resolve a task's configuration with the same function from the
same inputs, so both see the same layers, tiers and winners. The daemon
gathers the inputs once per launch, when the task's workspace path is final,
and reads every task key of the task from them: the session's
`[telemetry.otel]` table, the configuration its Extensions are resolved and
materialized from (and the connector check before provisioning, from the
workspace the task names), the configuration its prompt is assembled from,
and the `[org]` roster whose people the launch prompt introduces. The
credential projection is resolved by the launched process, from the same
inputs. _Approved 2026-12-07 by ZK (CKS-M2)._

The daemon writes the inputs to an owner-only file in the session's private
launch directory and names it to the launched process in `AH_TASK_CONFIG`,
one of the control-plane variables a launch removes from its environment
before the agent runs. The file holds the workspace root, the identity of
the workspace detected there and the enrolled source the daemon's workspace
catalog records for it, the repository root, and the database layers as
documents with their pins; the launched process does not open the daemon's
database. Each process detects the workspace at the workspace root and reads
the selected source's workspace file and the repository's files itself; the
enrolled source applies only to a workspace of the identity the daemon
detected. The launched process reads the file once, before it scrubs the
variable, and resolves every configuration of the task from it, whatever
directory `--cwd` names. A named file that cannot be read fails the
resolution: the task's layers are never rediscovered in its place. A daemon
serving several workspaces thus applies each task's own workspace
configuration, and the same `host` values to all of them. _Approved 2026-12-07 by ZK (CKS-M2)._

A task resolves once, at launch. A running task keeps that resolution, except
where a key's section says it is re-read. The daemon's later reads of the
task (the telemetry its processes export through the relay, its campaign
span, a relaunch) use the inputs its launch recorded; a task whose recorded
inputs are gone, because the daemon that launched it exited, has them
gathered again. _Approved 2026-12-07 by ZK (CKS-M2)._

#### Reporting

`Serves: CKS-REQ5`

`ah config --explain-security` and `ah config <key> --explain` add to each
key's entry:

- `key scope:` and the scope with its admitted layers, e.g.
  `host (read by the daemon from the system, managed and user files)` or
  `task (resolved for each task in its workspace and repository)`;
- one `refused:` line per scope refusal, naming the layer and its tier, e.g.
  `refused: workspace-file (enrolled revision) requested "1m" — a daemon-wide key is not read from workspace, database or repository layers`;
- for a `host` key, the value from the host resolution as the effective value,
  so the report shows what the daemon uses.

The values printed are the ones the report prints for any requested value,
and the report never prints the value of a secret. `ah config --explain`
lists, for each layer, the number of keys refused from it by scope
(`<layer>: … ; 2 refused by key scope`). The loader's warning, printed once
per process for each layer and key, names the key, the layer and its file,
never the value.

#### Default scope and migration

`Serves: CKS-REQ2`

- **Default.** A key with no entry is `task`, which admits every layer. The
  completeness tests make the default unreachable for every key the schema
  describes and every security-critical key, so the default is only a guard
  against keys outside the schema.
- **The `host` keys.** The keys whose sections say they are read from host
  files only, or that the daemon reads for its own behaviour: every
  `[repository-fetcher]`, `[badges]` and `[vcs-activity-metrics]` key;
  `user-config-location` (system only); every `[daemon]` key; `[servers.<name>]
enroll`, `join_vault`, `vault_fingerprint` and `device_name`; every
  `[enrollment]` key and `network.quic-handshake-timeout`; every
  `[sandbox-jobs]` key;
  `cloud.public-address` and `cloud.aws`; every `[fleet-balance]` key; every
  `[credentials.account-limits]` key; the `[inbox]` ordering keys (not
  `default-priority`); every `[supervision]` key except `launch`. The
  complete table is
  [configuration-keys-inventory.md § Key scopes](configuration-keys-inventory.md#key-scopes).
  `llm-proxy.allow-plain-http` is `task`: every launch through a remote
  proxy reads it for that launch, and `ah server start` applies its own
  operator-layer rule to it until the server's keys are declared
  ([`[llm-proxy]` Section (server)](#llm-proxy-section-server), open
  question 5). (approval: pending: the classification and the
  `llm-proxy.allow-plain-http` exception.)
- **Readers of the host resolution.** Every daemon reader of its own settings
  resolves the host's configuration (`load_host_config`), never the daemon's
  working directory: the autostart self-heal, fleet reconciliation and the
  remote-server resolution (`daemon.autostart`,
  `daemon.accept-remote-tasks`, the `[servers.<name>]` declarations,
  `remote-server`), the account limits scheduler, its hub relay and its
  importer (`[credentials.account-limits]`, the `[credentials]` registry
  keys, `enrollment.state-dir`), idle shutdown, the `[inbox]` ordering, the
  `[manager]` settings, `[supervision]`, the fleet balance model's
  `[fleet-balance]` priors, the semantic index's embedding
  provider and the three machine-wide sections above. A `host` value set in a
  workspace, database or repository layer is refused; the loader's warning
  and the `refused:` line are how a user finds such a value. Nothing is
  migrated automatically, because the right destination (the user file or the
  managed file) is the user's choice. (approval: pending: the list of
  readers.)

#### Open questions

1. **Database organization and team layers for `host` keys.** Decided: they
   hold values scoped to their own organization or team for keys declared
   `org-scoped`, never unscoped values
   ([Organization-scoped values](#organization-scoped-values)). _Approved
   2026-12-06 by ZK (CKS open question 1, option C: organization-scoped values)._
2. **The daemon's environment and command line.** Decided: not admitted
   unless declared ([The scopes](#the-scopes)). _Approved 2026-12-04 by ZK (CKS open question 2: the daemon's environment and command line)._
3. **Keys with a daemon default that a workspace or task may narrow.**
   Decided: the fourth scope, `host-narrowable`
   ([The scopes](#the-scopes)). _Approved 2026-12-04 by ZK (CKS open question 3: a fourth scope, daemon-wide and narrowable per task)._
4. **`invocation` as its own scope** or a case of `task` (the foreground
   process acting for the workspace it runs in).
5. **The REST server's TOML file.** `ah-rest-server --config` sections
   (`[workspace-feed]`, `[named-starting-points]`, `[repository-fetcher]`,
   `[llm-proxy]`) are read only by the server and are `host` by nature.
   Proposed: declared in the same table, so the report and the inventory list
   them. Open: whether `ah server start`, which reads the same keys from the
   `ah` configuration, should read only `host`-admitted layers for all of
   them.
6. **A task's environment layer.** The launched `ah agent start` inherits the
   daemon's environment, minus the server's secrets and the variables a launch
   removes. Its environment layer is therefore the environment of whatever
   shell started the daemon. Proposed: open. Whether a task's environment
   layer should hold only the variables the launch request carries is a
   separate change with its own compatibility cost.
7. **Reporting for one task.** Whether `ah config --explain-security` needs a
   `--session <id>` form that explains the resolution a running task used, as
   opposed to the one the current directory would get.

#### Organization-scoped values

_Approved 2026-12-06 by ZK (CKS open question 1, option C: organization-scoped values)._

The `org-scoped` keys (approval: pending): `repository-fetcher.enabled`,
`repository-fetcher.exclude`, `credentials.account-limits.probe.enabled` and
`credentials.account-limits.probe.exclude-accounts`, the daemon-wide keys
whose work is done for one organization's repositories or accounts; and
`supervision.retain-one-off-keys`, whose permit is applied to one
organization's launch (operator decision 2026-12-18). Every
other `host` key sets the daemon's own behaviour for the whole host (its
pacing, its enrollment, its startup, its inbox ordering) and is not
`org-scoped`.

A `host` or `host-narrowable` key whose declaration says `org-scoped` may hold,
besides its unscoped value, values scoped to an organization and to a team
within it. One daemon then holds per-organization values and applies, for each
piece of work, the value of the organization (and team) the work is for:

- **Where scoped values come from.** The database organization and team
  layers are admitted for an
  `org-scoped` key as values scoped to their own organization or team, never
  as unscoped values. The system, managed and user files may also hold scoped
  values, in a table naming the organization (and team) by its identifier. An
  unscoped value comes only from the layers the key's scope admits.
- **Which value applies.** Work for a task or session uses the value scoped
  to its organization and team, then its organization's, then the unscoped
  value; pins and the monotonic policy floor apply within each scope as they
  do across unscoped layers, and a scoped value never relaxes a pin or floor of the unscoped
  layers. A daemon operation done for one organization (a fetch of a
  repository only that organization's tasks use, that organization's account
  limits probe) uses that organization's value.
- **Work with no organization.** A task outside any organization, and daemon
  work that is for no single organization (idle shutdown, enrollment, a fetch
  of a repository tasks of several organizations share), use the unscoped
  value. Where such work serves several organizations and the key is
  security-critical, the daemon uses the most restrictive of those
  organizations' values and the unscoped value, by the key's lattice.
- **Keys that are not `org-scoped`.** A daemon-wide key whose behaviour has no
  organization (`daemon.idle-timeout-secs`, `daemon.autostart`,
  `user-config-location`, the enrollment keys) is not `org-scoped`. A scoped
  value of such a key is refused and reported like a scope refusal.
- **A hosted server.** The organization is the request's signed tenant. Its
  scoped values come from that organization's database layers, the unscoped
  value from the server's host files. A tenant's scoped value affects only
  work for that tenant; keys that set the server's process-wide behaviour are
  not `org-scoped`, so no tenant can change them.
- **Reporting.** `ah config --explain-security` shows, for an `org-scoped` key,
  the unscoped value and each organization's (and team's) scoped value the
  daemon holds, with the layer each came from, and names which one the
  explained task or directory uses. `--org <id>` restricts the report to one
  organization's resolution. On a hosted server the report shows an
  organization's scoped values only to that organization's administrators.

### Non-overridable pins (generalized)

Any configuration layer may mark any key it sets as **non-overridable** (a
**pin**). A pinned key becomes the effective value and **cannot be changed by
any higher-precedence layer**. This is the single, uniform mechanism by which
each level of the stack constrains the levels above it, expressing the natural
authority chain without special-casing any scope:

- A **org/team admin** pins org-wide policy their developers cannot override.
- A **developer** pins repo/user values their sessions and **agents** cannot
  override by accident.
- A **system/operator** pins machine-level invariants that even the higher-
  priority org/team layer cannot relax.

Rules:

- **Direction.** A pin set by layer `L` masks that key out of every layer with
  **higher ordinary precedence** than `L`, so `L`'s value survives the merge. A
  pin has no effect on layers below `L` (they were already overridden).
- **Conflicting pins.** If two layers both pin the same key, the pin from the
  **lower-precedence (more foundational)** layer wins — this is why a system pin
  binds the org/team layer, and a org/team pin binds a developer's repo
  layer. Concretely: masking is applied foundation-upward, and once a key is
  masked by a lower layer it can never be reintroduced by a higher one.
- **Expression.** A layer declares its pins in an `enforced` array of dotted key
  paths (the existing System-scope `enforced` mechanism, now available to every
  layer, including each database layer and fragment). Database layers carry their
  pins alongside the fragment document (see
  [Database Configuration Source](#database-configuration-source)). A path may
  name a table; the pin then covers every key under it.
- **Untrusted layers pin only what they set.** The untrusted scopes
  (`Scope::trust_tier` `untrusted`: a repository's `.agents/config.toml` and
  `.agents/config.user.toml`) are held to "any key it sets" literally. Each
  declared path is narrowed to the leaves that layer itself sets at or beneath
  it, so a repository can neither pin a key it leaves unset nor, by pinning a
  table, mask the table's other keys out of the database repository layer, the
  environment, `--config` and flags — which would veto their values without the
  repository stating any of its own, and without leaving anything in the
  post-mask history that a consumer refusing untrusted values could see. A
  narrowed leaf that is, contains or lies within a
  [security-critical key](#security-critical-keys-and-the-monotonic-policy-floor),
  or that is a setting of `[sandbox]` or of a sandbox profile, is not pinned
  either: untrusted scopes may only narrow those, the floor decides that from
  every scope's request, and a pin would hide a stricter request from a higher
  layer before the floor saw it. A declared pin that is not applied is recorded
  as a **refused pin** (`Provenance::refused_pins`, reason `sets-nothing`,
  `security-critical` or `sandbox-setting`) and shown by `--explain` and `--explain-security`; the
  layer's values themselves are unaffected. The configured and invoking-user
  scopes may still pin a key they leave unset: a pin at the default is how a
  system or user file keeps a repository from setting `agent-session-user` at
  all (see [Agent session identity](#agent-session-identity)).
- **Provenance and explainability.** Each key's winning layer, its full change
  history, and whether it is pinned (and by which layer — for a key under a
  pinned table, the table pin that binds it) are tracked as provenance and
  surfaced by `ah config <key> --explain`. A would-be override that was dropped
  because a lower layer pinned the key — or a table containing it — is visible
  under the key's own path, auditable, and testable; so is a key a pin holds at
  its default, which no layer set.
- **An untrusted layer's pin on an ordinary key.** On any other key it sets, an
  untrusted layer's pin binds the layers above it, the configured database
  repository layer included: that is the developer use above. It never binds a
  security-critical key or a sandbox setting (refused, as above), and a trusted-only
  setting refuses the untrusted value itself (`[plugin-host]`, a plaintext
  credential-storage request). A consumer that _clamps_ an untrusted value against
  trusted ones must have its key in the security-critical set, so that every layer's
  request reaches it.
- **Relationship to security-critical keys.** Pins are a general capability;
  the [security-critical monotonic floor](#security-critical-keys-and-the-monotonic-policy-floor)
  is a stricter, value-clamping discipline that additionally constrains
  _untrusted_ scopes to only ever **narrow** a small set of security keys. The
  two compose: a security-critical key is both floor-clamped and, when a trusted
  layer pins it, non-overridable.

The [Admin-enforced values](#admin-enforced-values) section above is the
System-scope special case of this general rule.

### Database Configuration Source

Beyond files, environment, and CLI flags, Agent Harbor resolves configuration
from a **database source** that mirrors the layered model server-side. This lets
a org/team administrator, and the product's server-side subsystems, set
configuration that is not shipped in any repository and not present on any
developer's machine — and edit it through purpose-built **projections** (the
first being the commercial WebUI org/people/grants editor, see
[Organization, People, and Grants as Configuration](#organization-people-and-grants-as-configuration)).

#### Database layers

The database contributes four layers, positioned in the precedence order in
[Configuration Layers and Precedence](#configuration-layers-and-precedence):

- **Organization layer** — org-wide values. The broadest, most-foundational
  database tier: higher priority than the System file scope, lower than the Team
  layer. Higher pin-trust — an org pin binds the team tier above it. Owns the
  `org` fragment.
- **Team layer** — values for the caller's **active team**, selected by the
  request's team context. The more-specific tier: it sits just above the
  organization layer, so a team value refines (merges over) an org value, but an
  org pin still binds it (foundation-upward masking). See
  [Organizations-and-Teams.md](Organizations-and-Teams.md).
- **Workspace layer** — values for one workspace, keyed by its `ws_<ULID>`
  identity (never by the catalog's internal integer id or a path; an
  unenrolled workspace has no workspace layer). Below the repository tier. A
  `db-only` workspace source's configuration is exactly this layer.
- **Repo layer** — values for one repository, held in the database rather than
  in-tree. **Higher priority than the in-tree repo scope**, so an admin can
  override a repository's committed defaults without a commit; when a database
  repo value conflicts with the in-tree repo value, the database value wins but
  the conflict is **surfaced as a warning** in the UI and in `ah config
<key> --explain` (see [Conflict warnings](#conflict-warnings-database-repo-vs-in-tree-repo)).

As with any layer, a database layer may **pin** keys it sets
([Non-overridable pins](#non-overridable-pins-generalized)); the org/team
layer's pins are how an org enforces policy on the layers above it.

#### Named fragments

A database layer does not store one monolithic document. It stores **named
fragments**, and each subsystem owns its fragment. The org-chart editor owns the
`org` fragment at the org/team layer; a future billing-policy editor would own
a `billing` fragment; and so on. This keeps edits scalable — a projection reads
and writes only its own fragment instead of round-tripping the whole
configuration — and keeps ownership clear.

Within a layer, the fragments are **namespace-disjoint by convention** (each owns
a distinct top-level config subtree) and are combined into that layer's effective
document before the layer participates in the cross-layer merge. A fragment
carries its own `enforced` pins for the keys it owns.

#### Storage

Fragments are stored in a dual-authored table (SQLite for local/OSS `state.db`,
PostgreSQL for the hosted plane), keyed by `(org_id, scope, scope_key,
fragment_name)`:

- `scope` ∈ `org` | `team` | `workspace` | `repo`.
- `scope_key` selects the entity within the scope (the `team_id`, `workspace_id`,
  or repository key; unused for `org`).
- `document` — the fragment's configuration as JSON (`JSONB` on Postgres, `TEXT`
  on SQLite), so it merges with the existing JSON-value merge engine with no new
  merge logic.
- `enforced` — the fragment's non-overridable pins (array of dotted keys).
- `version`, `updated_by`, `updated_at` — optimistic-concurrency + audit metadata.

On the hosted plane the table is tenant-scoped with Postgres Row-Level Security,
consistent with the other commercial tables. Locally, tenant-zero fragments live
in the same `state.db` used for other local state.

#### Merge integration

The generic configuration engine stays **source-agnostic**: it merges pre-built
JSON layers and knows nothing about databases. The caller assembles the database
layers and injects them as additional JSON layers at the correct scope
positions — the client (`ah`) does this for a local/`remote-server` deployment,
and the REST server does it when it resolves configuration for a session. Each
database layer's document is the disjoint union of its fragments; provenance
records which **fragment** (not just which layer) introduced each key, so
`ah config <key> --explain` can name the owning subsystem.

The client reads a `remote-server` deployment's DB workspace layer at the start of
every command, so a server that cannot be reached is not asked again for a minute,
and meanwhile the layer is the client's cached copy of that server's last answer
(for at most 24 hours after the server confirmed it, and only while the
workspace's enrollment on that machine is in force), reported as stale with the
time it was confirmed
([Workspaces → An unreachable server](Workspaces.md#where-enrollment-state-lives)).

#### Conflict warnings (database repo vs in-tree repo)

Because the database repo layer sits directly above the in-tree repo scope, the
two can disagree. When both set the same key to different values, the database
value wins the merge (higher precedence), but the disagreement is **not silent**:
it is recorded during resolution and surfaced as a **warning** in the UI (and in
`ah config <key> --explain`), so an operator can see that an out-of-tree override
is shadowing a committed value. A pin on either side is reported the same way,
with the pin outcome shown.

### File references and virtual files

Many configuration values name a **file** — an API-key file, a certificate, a
reviewer prompt, an org constraints spec, a log directory, a glob of secret
sources. These are resolved **at use-time by the consuming subsystem**, not by
the loader (the loader never expands or reads a value). A file-reference value is
either a **plain path** or a recognized **`ah-<source>://` URI**:

- **Plain path** — a local/workspace path, resolved per-host exactly as today. If
  the file is committed in the repository it travels in-tree with the workspace;
  otherwise it names a location on the executing host. This is the default, and
  the right choice for content that naturally lives in the repo (e.g. a
  `.agents/reviewers/*.md` prompt committed alongside the code).
- **`ah-db://$org/<name>` / `ah-db://$team/<name>`** — content fetched from the
  database **virtual-files** store at the resolved scope. `$org` and `$team`
  resolve to the caller's current org and team, so one shared config value yields
  per-org content. Virtual files are created and edited at the org and team
  (admin) scopes through projections; the scheme is extensible to
  `$workspace`/`$repo`. Use this for content an administrator manages centrally
  instead of committing to each repo (e.g. an org-wide reviewer prompt or an
  operating-constraints document).
- **`ah-lib://<path>`** — a built-in Agent Harbor library asset (review-agent
  templates, skills, system-prompt fragments), resolved through the existing
  overlay chain (overlay dir → base dir → embedded). This folds the current
  ah-lib overlay mechanism into the same scheme family.

**Credentials and secrets are out of scope for virtual files.** Values that carry
secret material — `[[llm-provider]].api-key-file`, the executor/proxy certificate
and key paths, `token-encryption-key-path`, and
`[secret-shielding.secrets].from-files` bodies — MUST NOT be stored as plaintext
virtual files. They are managed through the existing **encrypted team
credential-sync** path (the vault; see
[Credentials-Management.md](Credentials-Management.md) and
[Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md)),
which distributes encrypted values between a team's executors and resolves them
on the host at session start. A dedicated reference scheme for the vault may be
added by that subsystem; it is not part of the virtual-files store.

**Host paths and directories stay per-host.** Output directories, log
directories, caches, recordings, VM image dirs, and scan paths name a location on
a specific machine; they remain plain host paths resolved per-host and are never
carried as content in a database layer.

**Storage.** Virtual files are stored in a companion table to the config
fragments — `config_files(org_id, scope, scope_key, name, content,
content_type, version, updated_by, updated_at)` — dual-authored SQLite/Postgres
with the same tenant RLS discipline as `config_fragments`. Each subsystem's
projection edits the files it owns.

**Security and semantics.** Virtual-file **content** referenced via `ah-db://` is
administrator-managed at the org/team scope regardless of where the reference
appears, so a lower-trust config layer that names an `ah-db://$org/...` file
still receives admin-controlled content — it can point at it but not supply it.
Virtual-file content is **configuration context** (informational — e.g. a prompt
or spec), never authority-granting; security-critical keys remain governed by
[pins](#non-overridable-pins-generalized) and the monotonic floor. Virtual-file
**names** are validated against path traversal, and each consumer keeps its
existing fail-open/closed behavior when the referenced file is absent.

### Organization, People, and Grants as Configuration

Organization structure — **roles**, **people**, **grants**, escalation chains,
and spend envelopes — is expressed as ordinary configuration, resolved through
the layered system above, rather than as a separate standalone file. See
[Organizational-Context.md](Organizational-Context.md) for the authority model
that consumes it.

#### Sections

```toml
[org]
name = "Metacraft Labs"
constraints-spec = "specs/Company/Operating-Constraints.md"   # optional

[[org.roles]]
id = "founder"
description = "..."          # optional
grants = ["*"]               # "*" = all request categories
# projects = ["reprobuild"]  # optional grant scope

[[org.people]]
id = "zahary"
name = "Zahary Karadjov"     # optional
roles = ["founder"]
ah-user-ids = ["1111...-1111"]                    # JWT sub → person (primary match)
chat = { telegram = "@zahary", slack = "U0123" }  # channel → platform id (binding fallback)
# Optional free-form profile the agent uses when collaborating with this
# person (expertise, communication-style preferences, current focus, and
# anything else worth knowing — not limited to biography). Injected into
# agent prompts as the "## Team" preamble; a multi-line string, so it
# travels inside the org fragment.
about = """
Founder / systems architect. Deep Rust + Nix background; prefers terse,
technical replies and concrete diffs. Current focus: configuration-system
reform and the hosted control plane.
"""
# Alternatively, reference the profile as a file instead of inlining it — a
# plain workspace path or a file-reference URI (see "File references and
# virtual files"). Inline `about` wins if both are set.
# about-file = "ah-db://$org/people/zahary.md"

[org.escalation]
"product.decision" = ["product-owner", "founder"] # category → ordered roles
default            = ["founder"]                   # reserved fallback chain

[org.spend]                                        # role-keyed; absent = no authority
founder = { monthly-usd = "unlimited" }
product-owner = { monthly-usd = 500 }
```

The grant vocabulary is the fixed `RequestCategory` set tabled in
[Organizational-Context.md § Request categories](Organizational-Context.md#request-categories)
(`"*"` = all).

#### Authority is governed by pins, not by scope allow-lists

Org sections may be declared at any layer the configuration system supports.
Authority is not made safe by forbidding scopes — it is made safe by **pins**: an
org that wants a canonical roster/grant set that developers cannot alter **pins**
the `org.*` keys at a trusted layer, so lower-precedence layers (a repo's in-tree
`.agents/config.toml`, a workspace, a user file) cannot elevate authority. In the
hosted/commercial deployment the authoritative `org` fragment lives at the
**org/team database layer**, is pinned there, and is edited through the
commercial WebUI projection below. In an OSS/self-managed single-tenant
deployment the team controls the repository, so the in-tree `[org]` sections are
the natural source and no higher layer contradicts them.

This keeps the promise that orgs/people/grants are definable in all the ways the
configuration system supports, while giving administrators a single, principled
control (the pin) to prevent an untrusted or lower-trust layer from self-granting
authority.

#### Editing projections

Projections are purpose-built editors over specific database fragments. The
**first projection** is a commercial-WebUI editor for the org/team `org`
fragment (roles, people, grants). It:

- reads and writes only the `org` fragment at the org/team layer (not the
  whole configuration), through typed REST endpoints in the platform API;
- is available only in the **commercial WebUI** — the OSS WebUI shows an upgrade
  stub — gated by the platform capability mechanism and the platform-contract
  import seam;
- validates against the org schema and records `version`/`updated_by` for audit;
- pins the `org.*` keys at the org/team layer so the edited roster/grants are
  authoritative.

The server-side authority resolver reads the resulting merged `org` configuration
(with the org/team fragment authoritative in hosted mode) instead of parsing a
workspace file. See [Organizational-Context.md](Organizational-Context.md) for
the resolution and fail-closed behavior.

### Mapping Rules (Flags ↔ Config ↔ ENV/JSON)

To keep things mechanical and predictable:

- TOML sections correspond to subcommand groups (e.g., `[repo]` for `ah repo ...`).
- CLI option keys preserve dashes in TOML (e.g., `default-mode`, `task-runner`). The name of the options should be chosen to read well both on the command-line and inside a configuration file.
- There are options that are available only within configuration files (e.g. `[[fleet]]` as described below).
- JSON and environment variables replace dashes with underscores. ENV vars keep the `AH_` prefix.
- CLI options that participate in this precedence chain **must not rely on Clap `default_value`**. Declare them as `Option<T>` and apply defaults manually after configuration has been merged. Otherwise a Clap-supplied default is indistinguishable from an explicit CLI override and will incorrectly stomp on repo/user/system values. Example: `--log-level` is parsed as `Option<CliLogLevel>`; release builds fall back to `info`, while debug builds opt into `debug`, but that decision happens after `load_config` merges every layer.
- When a flag accepts a filesystem path, store it as a string in the serialized JSON (e.g. `log-dir = "/tmp/logs"`). The CLI layer can still convert the string into a `PathBuf` when it needs to resolve the final log location, but the serialized overrides should remain UTF-8 strings so they round-trip cleanly through JSON/TOML and the precedence engine.

Examples:

- Flag `--remote-server` ↔ TOML `remote-server` ↔ ENV `AH_REMOTE_SERVER`
- Per-server URLs are defined under `[[server]]` entries; `remote-server` may refer to a server `name` or be a raw URL.
- WebUI-only: key `service-base-url` selects the REST base URL used by the browser client when the WebUI is hosted persistently at a fixed origin.
- Flag `--task-runner` ↔ TOML `repo.task-runner` ↔ ENV `AH_REPO_TASK_RUNNER`

### Keys

- `ui`: string — default UI to launch with bare `ah` (values: `"tui"` | `"webui"`).
- `browser-automation`: `boolean` — enable/disable site automation.
- `browser-profile`: string — preferred agent browser profile name.
- `chatgpt-username`: string — optional default ChatGPT username used for profile discovery.
- `codex-workspace`: string — default Codex workspace to select before pressing "Code".
- `remote-server`: string — either a known server `name` (from `[[server]]`) or a raw URL. If set, AH uses REST; otherwise it uses local SQLite state. Also names the **central control plane** this machine connects to: when a platform session exists for it (`ah login`), the per-user daemon automatically enrolls this host as an executor of that server for as long as the daemon runs (see [Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)). Onboarding and `ah login` set this key only when it is unset; neither silently overwrites an existing value.
- `daemon.autostart`: boolean (default `true` after onboarding, `false` on a machine that never ran onboarding) — the **run at startup** setting: whether the per-user daemon starts when the computer starts. The per-user startup service (a LaunchAgent / `systemd --user` unit / `HKCU\…\Run` value, never requiring elevation) is always registered at install; at login it runs `ah server start --at-startup`, which reads this key and, unless it is `true`, exits with status 0 without starting a daemon or enrolling the machine (product-owner decision of 2026-11-04). Only a boolean `true` turns it on: a string `"true"` reads as off, and so does a configuration that cannot be loaded at all. Set by onboarding, the settings screens and `ah server autostart enable|disable`; never by `ah login`. A change takes effect at the next login without reinstalling; `enable` also starts the service at once when no daemon is running. `ah server autostart status` reports the key together with the registration the supervisor holds. A declared enrollment (`[servers.<name>] enroll = true`, Self-Hosted-Fleet.md §3.2.1) does **not** imply it: a headless host's configuration sets both, and a deployment module that writes the declaration writes `daemon.autostart = true` beside it in the managed file. When the startup service exits because the key is off while the configuration declares an enrollment, it says so on standard error. See [Auto-Daemonization.md](Auto-Daemonization.md) §_Toggling afterwards_.
- `daemon.accept-remote-tasks`: boolean (default `true` after onboarding) — the "Let me start tasks on this computer from anywhere" mode. When true and a platform session exists, the daemon keeps an automatic executor enrollment live so work can be placed on this machine. When false, the platform session, credential sync, and remote-fleet access (including attaching to sessions on other machines) all keep working; this machine simply contributes no capacity. It does not affect operator enrollments (the unattended `ah login`). It governs declared enrollments (`[servers.<name>] enroll = true`, Self-Hosted-Fleet.md §3.2.1) too: with it false the daemon neither signs in for them nor keeps their rows. A headless host needs nothing else, since the default is true. Toggled with `ah server remote-tasks`. See [Auto-Daemonization.md](Auto-Daemonization.md) §_Resident modes_.
- `daemon.idle-timeout-secs`: integer, seconds (default `86400`, 24 h) — how long the per-user daemon (`ah server start --no-access-point-loop`) may stay idle before it shuts itself down; `0` disables idle shutdown. "Idle" means no open IPC connection, no REST request, open response stream or upgraded WebSocket, no executor tracked by its fleet listener, and no running session launched by the daemon's REST executor, as defined in [Auto-Daemonization.md](Auto-Daemonization.md) §_Activity and idle shutdown_. **A daemon with an active fleet enrollment never idles out, whatever this key says**: while "accept remote tasks" keeps an `auto` enrollment's connection loop running (and not paused), the enrollment is the activity (product owner decision, 2026-11-04). An enrollment whose loop has ended for good (identity refused with no recovery, self-enrollment withheld by policy) does not hold. A **declared** enrollment (`[servers.<name>] enroll = true`, Self-Hosted-Fleet.md §3.2.1) holds the daemon whether or not it is connected, while `daemon.accept-remote-tasks` is true: the daemon is what retries it, and an idle exit (status 0) is one the service manager does not restart. Read once, when the daemon starts, from the host's own layers: `host` scope with process input admitted ([Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys); the system, managed and user files and the daemon's own environment and command line, never a workspace, database or repository layer; approval: pending); a change takes effect at the next daemon start. A string holding a non-negative integer (what `ah config set` writes for a key the schema does not describe) is accepted; any other value is logged and the default applies. The hidden `ah server start --idle-timeout <SECS>` flag overrides it for one process. The per-user daemon started with `--fleet-listen` (the VM-session path) reads it too, and is held up only while an executor on its fleet listener is connected or inside its reattach window. Only the full `ah server start` (without `--no-access-point-loop`) never idles out and does not read this key. Earlier drafts of Auto-Daemonization.md spelled the key `daemon.idleTimeoutSecs`; that spelling was never read and is not accepted, and the daemon logs a warning naming the right key when it finds it.
- `enrollment.state-dir`: string (absolute path; default `$STATE/agent-harbor/enrollment-daemon`) — the host's enrollment state directory: `enrollments.toml`, the per-enrollment identity subdirectories, and the daemon's `config.toml`. Declared here rather than only as a `--state-dir` flag because two processes share that directory: the per-host enrollment daemon owns the `operator` rows in it and the per-user daemon owns the `auto` rows (see [Executor-Enrollment.md §2.2](Executor-Enrollment.md#22-multi-server-enrollment-per-executor-multiplexed-inside-one-daemon)), and a per-invocation flag leaves no record the other process can read. `ah login --state-dir`, `ah logout --state-dir` and `ah server enrollment-agent --state-dir` still override it for one invocation; an enrollment daemon started with a `--state-dir` that disagrees with this key logs a warning naming both paths, because the result is two registries rather than one. The value must be absolute: a relative path would resolve against each reading process's working directory, which is the divergence this key exists to prevent, so a relative value is logged and ignored.
- `enrollment.workspace-roots`: array of strings (absolute paths; default: unset) — the directories an enrolled executor serves hosted session workspaces from: a hosted workspace root, and an `ExecuteAgent` `cwd`, is served only inside one of them, and never when it is, is inside, or contains one of the daemon's own directories ([Executor-Enrollment.md §6.9](Executor-Enrollment.md#69-hosted-workspace-operations), "Workspace roots"). Unset, the executor serves the home of the account its agent sessions run as (`/home/agent` for the built-in account; the user's home for a user's own daemon, whose sessions run as that user; nothing for a service daemon whose sessions' identities are resolved per session: a Windows service, or a Unix one with neither `agent-session-user` nor the `agent` account) and its default agent workspace — never the directory holding every user's home, which on a multi-user executor would let one session's operations reach another user's. An empty array serves only the default agent workspace; a relative entry is logged and ignored. Read from the host's own layers (`host` scope: the system, managed and user files, never a workspace, database or repository layer; approval: pending). `AH_EXECUTOR_WORKSPACE_ROOTS` (an OS path list) overrides it for the daemon process; the NixOS module's `services.agent-harbor.enrollment-daemon.workspaceRoots` sets that variable for the unit.
- `enrollment.max-sessions`: integer, at least `1` (default: unset, which is no cap) — how many sessions an enrolled executor runs at once, over all the servers it is enrolled with ([Fleet-Capacity.md → Signal 1](Fleet-Capacity.md#signal-1-host-room), "No session cap"). Read from the host's own layers (`host` scope: the system, managed and user files, never a workspace, database or repository layer), once when the daemon starts. A value that is not a positive integer is logged as an error and no cap applies. A host that runs its sessions in guests also keeps `enrollment.guest.max-guests`; the smaller bound decides. (approved by policy: design-principles.md § How Principles Are Used Across the Lifecycle (07d76dbe), principles council 2026-12-27, q-20261224T181006-1439d7)
- `enrollment.session-runtime`: string, `"host"` or `"guest"` (default: unset, which is `"host"`) — where an enrolled executor runs the sessions placed on it ([Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains), "The phased plan", K2c). `"host"` (and unset) runs them on the host itself, exactly as before the key existed: personal, BYO and operator hosts and the local sandbox keep their zero setup tax. `"guest"` runs each session in a guest VM of its own while the host keeps the executor's identity, forwards every session-scoped request into the session's guest and serves none of them itself; such a host withdraws `operations.program` and `sessions.resume` from its `Hello` and refuses the branch verbs until Batch K2c-4. Its guest runtime is QEMU/KVM on Linux (Batch K2c-2): one microVM per session, booted from a QCOW2 overlay on `enrollment.guest.image`, in a `pasta` network namespace of its own with no route to the host, and no shared filesystem. It is usable when `/dev/kvm` opens, `qemu-system-*`, `qemu-img`, `pasta` and a cloud-init seed tool (`cloud-localds`, `genisoimage`, `mkisofs` or `xorrisofs`) are on the daemon's `PATH`, and the image exists; only then does the host report `session.shape = guest`. It **fails closed**: when its guest runtime is not usable (any other operating system, or a failed check), it refuses every session (`guest_runtime_unavailable`) and reports `session.shape = bare`; it never falls back to running a session on the host. Any other value is a configuration error treated the same way. Read from the host's own layers (`host` scope: the system, managed and user files, never a workspace, database or repository layer; approval: pending), once per daemon process, when the enrollment daemon first connects: every later connection keeps that answer (a guest-mode host's guests outlive its connections), so changing it takes a daemon restart. A configuration that cannot be loaded reads as unset (`"host"`), as the daemon's other host keys do, and the daemon logs it as an error; a guest-mode host therefore also names its runtime with `AH_EXECUTOR_SESSION_RUNTIME`, which overrides the key for the daemon process and which no configuration file can break. The NixOS module's `services.agent-harbor.enrollment-daemon.sessionRuntime` sets that variable for the unit.
- `enrollment.guest`: table — the guest runtime's settings, read only when `enrollment.session-runtime` is `"guest"`, from the host's own layers. `image` (string): the image a guest boots from when the session's starting point names none ([Session-Starting-Points.md](Session-Starting-Points.md), "Image-Backed Starting Point Layers"); `cpus`, `memory-mb` (integers, default `2` and `2048`), `disk-gb` (integer; unset keeps the image's size): each guest's size; `max-guests` (integer, default `4`): how many guests the host runs at once. A finished session's guest (its agent run over) is suspended to disk when it has had no call for `suspend-idle-secs` (integer, default `600`; `0` never suspends one for idleness), and a host at `max-guests` suspends its least recently used finished guest to admit a new session; a suspended guest does not count toward `max-guests` and is resumed by the next call for its session. A launch is refused (`guest_runtime_unavailable`) only when every live guest is still running its agent. `max-session-lifetime-secs` (integer, default `86400`): how long a guest may live, after which the host destroys it even when the server has not ended its session (`EndSession`, decision D8; this is D5's deadline as a backstop, and the server's own deadline, `ExecuteAgent.session_deadline_unix`, is used when it is earlier). `guests-dir` (string, absolute path; default `guests/` beside the daemon's database): where each guest's VM directory lives on the host (its overlay, its per-guest key, its cloud-init seed and its suspended memory, removed with the guest). The suspended memory is sealed under a key only the daemon's memory holds, so a daemon that restarts boots its suspended guests again from their disks rather than resuming them ([Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains), K2c-2). `ssh-user` (string, default `root`): the account the host reaches its guests as. `boot-timeout-secs` (integer, default `300`): how long a new or resumed guest may take to answer. `dns-server` (string, an IP address; default: unset): where a guest's name lookups go. A guest's network reaches only what lies beyond the host's outbound interface, never the host's own addresses, so unset it is the host's first resolver (in `/etc/resolv.conf`, else systemd-resolved's upstream list) that is not one of the host's addresses; a host whose only resolver is local to it (a stub or DNS proxy on a bridge or an extra loopback address, as on WSL) sets it, and a host whose `/etc/resolv.conf` names a loopback stub (`127.0.0.53`) gives its guests no DNS through QEMU's user network. A malformed entry is logged and its default kept.
- `network.quic-handshake-timeout`: duration (default `15s`) — how long an executor's QUIC handshake to its fleet endpoint may go unanswered before the attempt fails, is logged as `executor_handshake_timed_out` and is retried with the reconnect back-off ([Fleet-Observability.md FOBS-REQ12](Fleet-Observability.md#fobs-req12-a-connection-attempt-that-gets-no-answer-ends)). Read by the enrollment daemon and the per-user daemon from the host's own layers (`host` scope: the system, managed and user files, never a workspace, database or repository layer; approval: pending), once when the daemon builds its connection pool, so changing it takes a daemon restart. A value that is not a positive duration is logged as an error and the default kept; one above `1h` is logged and capped at `1h`, well under the transport's six-hour idle timeout. The whole dial (loading the identity, redeeming a bootstrap token, resolving the address, then the handshake) is allowed 15 s more than this bound and at least 30 s, so an unanswered handshake usually fails at its own bound; a dial whose earlier steps are slow can still reach the dial's bound first. A bound above 45 s makes the dial's bound longer than the reconnect back-off's 60 s cap, so retries come at the timeout's pace. The per-hub override of FOBS-REQ12 is not implemented: the daemon dials the hubs of `enrollments.toml`, which no `[servers.<name>]` entry names.
- `sandbox-jobs.workspace-roots`: array of strings (absolute paths; default: unset, which is the daemon account's home as its passwd entry gives it, never `HOME`) — the directories a sandbox job's `workingDirectory` may be in ([REST-Service/Direct-Sandbox-Launch.md](REST-Service/Direct-Sandbox-Launch.md), `workingDirectory`). Read by the per-user daemon from the host's own layers (`host` scope: the system, managed and user files, never a workspace, database or repository layer), when it opens its sandbox job manager, so changing it takes a daemon restart. A relative entry is ignored and logged; an empty array, or a value that is not an array (logged), admits no `workingDirectory`. A directory below a root is still refused when it is, is inside or holds one of the daemon's own directories or a path a sandbox hides (the credential folders under the home, such as `~/.ssh`, included), when the root is the default one (the key unset) and the directory or its workspace lies below the home in a folder whose name begins with a dot or in `~/bin`, or in or above the real folder or file behind such a link (a named root admits those; naming the home itself admits them all and is not advised), or when it or a directory between the root and it is a link, is owned by another account, or is writable by its group or others, or when the workspace a job started in it gets (its nearest enclosing workspace marker, else its Git worktree) lies outside every root or is or holds one of those directories.
- `cloud.public-address`: string (a host name or IP address; default: unset) — the address cloud guests reach this server at. An `aws-ec2` launch derives its guest's server and fleet URLs from the daemon's own URLs with their host replaced by this address (scheme and ports kept), and is refused, naming this key, when it is unset ([Cloud-VM-Adapters.md](Cloud-VM-Adapters.md#guest-callbacks-and-the-server-tls-pin)). A value with a scheme, port or path, or a loopback, unspecified or link-local address, is logged and treated as unset. Read from the host's own layers (`host` scope: the system, managed and user files, never a workspace, database or repository layer; approval: pending), at every launch. `AH_CLOUD_PUBLIC_ADDRESS` overrides it for the daemon process.
- `cloud.aws`: table — the AWS EC2 adapter's launch parameters, each left out of `RunInstances` when unset ([Cloud-VM-Adapters.md](Cloud-VM-Adapters.md#launch-parameters)): `instance-type` (string), `subnet-id` (string, a subnet id `subnet-…`), `security-group-ids` (array of security group ids `sg-…`, not names), `key-name` (string, an existing key pair's name: 1 to 255 printable ASCII characters), `iam-instance-profile` (string, an instance profile's name or its `arn:…:instance-profile/…` ARN), `root-volume-size-gb` (positive integer), `root-volume-encrypted` (boolean), `architecture` (`"x86_64"` or `"arm64"`, used to resolve the base image), `require-imdsv2` (boolean), `associate-public-ip` (boolean) and `plain-base-ah-binary` (string, an absolute path: the static Linux `ah` a session launched on the plain base image is given over SSH, [Cloud-VM-Adapters.md](Cloud-VM-Adapters.md#running-a-session-on-a-plain-base-instance-cva-req3); not a `RunInstances` parameter, and a session on the plain base image is refused before any EC2 request without it). A launch's own options override them field by field. An unknown key, a value of the wrong type or a malformed id, name or ARN fails the adapter's construction with the key named ([Cloud-VM-Adapters.md](Cloud-VM-Adapters.md#launch-parameters)). Read from the host's own layers (`host` scope: the system, managed and user files, never a workspace, database or repository layer; approval: pending), when the adapter is built. The adapter's run ledgers are a state file with no key: `<state>/cloud/aws/ledger/<run>.jsonl`, where `<state>` is the state directory (`AH_HOME` when set; [Local-State-Channels.md § State roots](Local-State-Channels.md#state-roots)) ([Cloud-VM-AWS-Account-Contract.md § The ledger](Cloud-VM-AWS-Account-Contract.md#the-ledger)); `ah cloud aws audit` reads them and `ah cloud aws reap` closes what it removes in them ([CLI/cloud-aws.md](CLI/cloud-aws.md)).
- `cloud.aws.limits`: table — the limits `ah` enforces itself on AWS launches ([Cloud-VM-AWS-Account-Contract.md](Cloud-VM-AWS-Account-Contract.md#tags-and-the-deadline), AWC-REQ5 L5): `max-deadline` (a positive whole number of seconds, or a string such as `"4h"`, `"90m"` or `"3600s"`; default 4 hours), the longest deadline a session may request, counted from the request. Through a minted session, a session's lifetime deadline later than this is clamped to the request time plus this value (logged), a launch with none takes that value, and only an explicitly requested later deadline is refused before any AWS call. `regions` and `instance-types` (non-empty arrays of strings, or one comma-separated string; defaults `["us-east-1"]` and `["t3.small", "t3.medium"]`, deliberately small: an operator widens them here, larger types will be wanted) are the allowlists a launch through a minted session is refused outside of, before any create call, with a diagnostic naming the key ([Cloud-VM-AWS-Account-Contract.md](Cloud-VM-AWS-Account-Contract.md#launch-parameters)); `regions` is also what `ah cloud aws audit` and `ah cloud aws reap` describe ([CLI/cloud-aws.md](CLI/cloud-aws.md)). `volume-gib` (a positive whole number; default 100, the contract's `limits.volume_gib`): the largest root volume, in GiB, a launch through a minted session may configure (`cloud.aws.root-volume-size-gb`) or request; a larger one is refused before any create call with a diagnostic naming this key, a volume exactly at it is admitted, and a launch that names no size (the image's own root volume) is not checked. The default suits the default instance types; an operator raises it for compute-heavy hosts ([Cloud-VM-AWS-Account-Contract.md](Cloud-VM-AWS-Account-Contract.md#launch-parameters), "Volume size"). `instances` (a positive whole number; default 4) and `vcpus` (a positive whole number; default 8): the most `ah:managed` instances, and the most vCPUs among them, the account may hold at once. Through a minted session, before its `RunInstances` a launch counts the account's `ah:managed` instances that are `pending`, `running` or `stopping` (from the account, whatever run launched them) and their instance types' vCPUs, and is refused, naming the limit, the current count and the request, when one more instance would pass `instances` or the requested type's vCPUs would take the total past `vcpus`; reaching a limit exactly is allowed ([Cloud-VM-AWS-Account-Contract.md](Cloud-VM-AWS-Account-Contract.md#tags-and-the-deadline), "The instance and vCPU limits"). An unknown key or a malformed value fails the adapter's construction with the key named. Read from the host's own layers, like `cloud.aws`.
- `cloud.aws.network`: table — the per-run security group of a launch through a minted session ([Cloud-VM-AWS-Account-Contract.md](Cloud-VM-AWS-Account-Contract.md#launch-parameters)): `ingress` (an array of CIDRs such as `"203.0.113.4/32"` or `"2001:db8::/48"`, or one comma-separated string; default none), the networks the group admits on TCP 22. With none the group admits nothing, and a launch on the plain base image, which is reached over SSH, is refused naming this key. A CIDR of prefix 0 (`0.0.0.0/0`, `::/0`), a malformed CIDR or an unknown key fails the adapter's construction with the key named. Not used when `cloud.aws.security-group-ids` is set. Read from the host's own layers, like `cloud.aws`.
- `cloud.aws.reaper`, `cloud.aws.budget`, `cloud.aws.boundary`, `cloud.aws.doctor`: tables — what `ah cloud aws doctor` checks the account against ([Cloud-VM-AWS-Account-Contract.md](Cloud-VM-AWS-Account-Contract.md#the-doctor); the reference module's `ah_config` output carries each value). `reaper`: `function-name` (string, the reaper's Lambda function; unset fails the reaper check), `period-minutes` and `grace-minutes` (positive whole numbers; defaults 10 and 5, the contract's `reaper.period` and `reaper.grace`). `budget`: `name` (string; unset fails the budget check), `cap` (a positive number, the contract's `budget.cap`) and `currency` (string, default `USD`). `boundary`: `arn` (string; the permission boundary the provisioner role must carry; unset, any boundary passes) and `scp` (boolean, default `false`: a service control policy caps the provisioner instead, and the boundary check is not applicable). `doctor`: `max-age-days` (a positive whole number, default 7, the contract's `doctor.max_age`): how old the last passing doctor result may be for a real AWS launch. An unknown key or a malformed value fails the adapter's construction with the key named. Read from the host's own layers, like `cloud.aws`. The doctor's last result and the launch gate's override log are state files with no key: `<state>/cloud/aws/doctor/last-result.json` and `overrides.jsonl` beside it.
- `ui-default`: string — back-compat alias for `ui`.
- `terminal-multiplexer`: string — terminal multiplexer (`tmux` etc.). On the TUI root also spelled `multiplexer` (+ `default-multiplexer`).
- `terminal-local-echo`: `boolean` (default `true`) — **planned, not yet read by any surface.** WebUI live terminal: draw typed printable characters dim before the agent echoes them, over a link whose measured round trip is slow. Today local echo is on by default in every writable live panel, and each viewer toggles it in the panel (stored in that browser). This key is the later fleet-wide off switch an admin would set. Spec: [WebUI-PRD.md § Live Terminal: Predictive Local Echo](WebUI-PRD.md#live-terminal-predictive-local-echo-planned) (LECHO-REQ2).
- `editor`: string — editor command.
- `locale`: string — the language of Agent Harbor's own interface (TUI, Slint launcher, Electron shell): a BCP 47 tag, or `auto` (the default), which takes the OS locale. Environment `AH_LOCALE`. Scope `invocation` ([Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys)). Not the language agents answer in (`agent-config.agents.<agent>.language`). Negotiation and fallback: [Localization.md](Localization.md#locale-negotiation-and-fallback).
- `l10n.dir`: string (path) — a directory of `<locale>/<namespace>.ftl` catalog files that the `files` localization provider reads when the TUI or the launcher starts; a changed value takes effect at the next start. Scope `invocation`, admitting only the built-in default (unset) and the system, managed and user files: never process input, the workspace file, a repository file or the repo-user file, so a repository cannot supply the text Agent Harbor's interface shows ([Localization.md § Catalog providers](Localization.md#catalog-providers-selected-at-build-time)). Ignored by a build without the `files` provider.
- `log-level`: string — log level (see also the [Logging keys](#logging-keys)).
- `service-base-url`: string — WebUI/REST fetch base URL (also `[sharing].share-base-url` fallback).
- `default-split-mode`: enum — default split mode for TUI launches (`none`|`horizontal`|`vertical`|`auto`).
- `open.<kind>.command`: string — the command template that opens an identifier of kind `<kind>` (`file`, `commit`, `milestone`, `issue`, `requirement`, `session`, `url`; placeholders such as `{file}`/`{line}`/`{col}`); see the [Example TOML](#example-toml-partial) and [Clickable-Identifiers.md](Clickable-Identifiers.md#opening).
- `open.<kind>.placement`: enum — where it opens: `side-split`, `new-window` or `full-screen`.
- `default-agents`: array — default agent selections for task creation, and
  the agent [`ah session new`](CLI/session.md#ah-session-new) runs. Each entry
  is an `AgentChoice` (`{ agent = { software, version }, model, count }`); the
  flat `{ software, model, count }` spelling in
  [TUI-PRD.md](TUI-PRD.md)'s example is read as well, for the `software` field
  the resolution needs. `software` is the agent's name **as the command line
  spells it** (`claude`, `codex`, `claude-code`) or its exact variant name
  (`Claude`) — the same alias set `--agent` accepts, with one difference that
  only a file needs: here the **exact variant name wins**, so `Cursor` (the GUI
  integration) is not read as `cursor` (the CLI) and `AntiGravity` (the CLI) is
  not read as `antigravity` (the GUI launcher). `--agent` keeps the alias set's
  own answer for those two spellings, because it is the reader every agent
  argument in the CLI shares; a configuration document needs the tie-break
  because `ah` writes these files as well as reading them, and a key that
  changes meaning on a round trip renames the agent a session runs.
  `version` defaults to `latest` and `count` to `1`. **`model` is optional**: it
  defaults to empty, because `ah session new` resolves only the agent _software_
  from this key and lets the agent's own CLI pick its model, so an entry that
  names nothing but the software is a complete entry. `ah session new` takes the
  **first entry whose agent CLI
  is installed on this host** — availability is consulted because the array
  lists several, so "the first one" is only a choice if something decides
  between them. With the key unset or empty it refuses rather than defaulting to
  an agent, so the choice stays the configuration's. `ah task` reads the same
  key, and differs deliberately: it takes every entry (a fan-out) and falls back
  to `codex` when there is none. The TUI Settings dialog writes this array
  (`[[default-agents]]`). Until FSA2w it wrote a table instead,
  `[default-agents]` with an `agents = [...]` array, and an empty
  `[default-agents]` table once the selection was cleared; the loader still
  reads those two legacy shapes, as that array and as no selection, so files
  the dialog already wrote keep loading (the dialog replaces the table on its
  next save). Any other table under `default-agents` is rejected.
- `experimental-features`: array — experimental features to enable.
- `tui-font-style`: string — TUI symbol style (values: `"nerdfont"` | `"unicode"` | `"ascii"`). Auto-detected based on terminal capabilities.
- `tui-font`: string — TUI font name for advanced terminal font customization.
- `agent-session-user`: string — the OS account agent sessions are spawned as. See [Agent session identity](#agent-session-identity). Security-critical.
- `command-execution-shell` / `command-execution-shell-<os>`: string or array — the interpreter that runs configured command strings such as `starting-point.build-command`. See [Command execution shell](#command-execution-shell). Security-critical (names a program the machine spawns).
- `acp.daemonize`: string — controls `ah acp` behavior when no server is running (`auto` = start daemon with idle timeout, default; `never` = run inline; `disabled` = fail if absent).
- `acp.socket-path` / `acp.uds_path`: string — preferred Unix-domain socket path for ACP server discovery (overrides platform default). When set, the server listens on this socket in addition to WebSocket.
- `acp.transport`: `websocket` (default) or `stdio`. Stdio is only used by embedded/inline launchers (e.g. `ah acp --daemonize=never`) and is not exposed by `ah server` CLI flags.
- `acp.ws-url`: string — preferred WebSocket URL for ACP server discovery.

> Note: the `acp.*` keys are resolved by the `ah acp` launcher/discovery path
> rather than deserialized from the merged `Config`/`SchemaRoot`; they are
> documented here for completeness but are not part of the layered config structs.

Additional wired sections not covered in this bullet list are documented in their
own sections below: [`[task]`](#task-section), [Logging keys](#logging-keys),
[`[repositories]`](#repositories-section), [`[starting-point]`](#starting-point-section),
[`[fleetctl]` / `[[fleet-followers]]`](#fleetctl-section-and-fleet-followers),
[`[remote]`](#remote-section), [`[ah-lib]`](#ah-lib-section),
[`[rendezvous]`](#rendezvous-section), [`[experimental]`](#experimental-section),
[`[breakage-reports]`](#breakage-reports-section),
[`[sharing]`](#sharing-section), [`[general]` / `[keymap]`](#general--tui-keys-and-keymap),
[`[session-viewer]`](#session-viewer-section) and
[`[tui.status-bar]`](#tuistatus-bar-section).

### `[ask]` Section

Configuration for the `ah ask` command (quick AI answers):

```toml
[ask]
service-preference = ["chatgpt", "claude", "gemini", "grok"]
agent-preference = ["claude", "codex", "grok", "copilot", "cursor", "gemini", "amp"]
timeout = 120                # Per-service timeout in seconds
stream = true                # Enable streaming output
thinking-level = "instant"   # instant | think | xthink | deep-think
allow-login = false           # Permit managed login acquisition
browser-profile = "default"  # Browser profile for auth
backfill-history = false     # Opt in to background chat history backfill
backfill-interval-secs = 900 # Seconds between background sweeps
backfill-batch-limit = 50    # Conversations per background sweep
backfill-request-spacing-ms = 2000  # Least ms between two backfill requests to a provider
backfill-full-listing-interval-days = 7  # Days between complete listings of an account
backfill-unversioned-refresh-days = 30   # Days before a conversation listed without an update time is read again
```

- `ask.service-preference`: Ordered list of chat services to try. First with an authenticated profile is used.
- `ask.agent-preference`: Ordered list of local agent CLIs to try.
- `ask.timeout`: Default timeout per service in seconds (default: 120).
- `ask.stream`: Enable/disable streaming output (default: true).
- `ask.thinking-level`: Default reasoning depth (`instant`, `think`, `xthink`, `deep-think`). Default: `instant`.
- `ask.allow-login`: Allow selecting browser-backed services even when their
  managed profile is not already authenticated. On Linux this can surface the
  managed interactive-login flow (`ah desktop login-session`) before the
  request is retried. On macOS M8 it enables the same status-check, browser
  survey, and best-effort session-import flow, but interactive login still
  fails closed until M9 lands (default: false).
- `ask.browser-profile`: Browser profile name for authentication.
- `ask.backfill-history`, `ask.backfill-interval-secs`, `ask.backfill-batch-limit`:
  background chat history backfill, off by default
  ([Encrypted-Chat-History-Database.md §6.1](Encrypted-Chat-History-Database.md#61-configuration-ask-in-configtoml)).
- `ask.backfill-request-spacing-ms`: least time in milliseconds between the
  starts of two requests a chat history backfill (`ah chat-history backfill`)
  sends to a provider; `--request-spacing-ms` overrides it. `0` turns the
  spacing off; values above 600000 are rejected. Default: 2000
  ([Encrypted-Chat-History-Database.md §6.6](Encrypted-Chat-History-Database.md#66-paced-resumable-reads-and-reported-fallbacks)).
- `ask.backfill-full-listing-interval-days`: days after which a backfill lists
  an account context to the end again instead of stopping early at its
  watermark, so deletions are seen and a missed change is caught up;
  `ah chat-history backfill --full-listing` forces one. Default: 7
  ([Chat-History-Sync-State.md §5.2](Chat-History-Sync-State.md#52-the-early-stop-and-the-watermark)).
- `ask.backfill-unversioned-refresh-days`: days after which a conversation
  the provider lists without an update time (Gemini without `MaZiqc`) is
  read again; its stored body is replaced only if its content changed.
  Default: 30
  ([Chat-History-Sync-State.md §5.6.1](Chat-History-Sync-State.md#561-conversations-without-an-update-time)).

### `[history]` Section

Where the encrypted chat and session history keeps its master key
([Encrypted-Chat-History-Database.md § Key storage](Encrypted-Chat-History-Database.md#key-storage)).

```toml
[history]
key-storage = "os-store"   # default; or "file"
```

- `"os-store"`: the OS credential store only (macOS login Keychain, Windows
  Credential Manager, Linux Secret Service). A Linux host with no Secret
  Service falls back to a `0600` key file, with a warning.
- `"file"`: Linux keeps the key in a `0600` key file (the OS store is still
  consulted first). macOS and Windows ignore the value with a warning.

`index-features` lists the indexing and search features the history store
builds
([Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md),
"Index features are configurable"):

```toml
[history]
index-features = ["words", "identifier-parts", "full-trigrams"]
```

- `"words"`: stemmed words, phrases and short words. Always on.
- `"identifier-parts"`: camelCase, PascalCase, snake_case, kebab-case, dotted
  and path terms are indexed as their parts too.
- `"vocabulary-trigrams"`: trigrams of the distinct indexed words, for
  substrings inside words and did-you-mean suggestions.
- `"full-trigrams"`: trigrams of all the text, for substrings anywhere.

Absent, a store keeps the features it was built with; a new store builds
`words` and `full-trigrams`. A server that opens a store built with other
features rebuilds the affected index tables. A search reports the features
its store has, and names the parts of a query the store cannot serve.

Typed as `ah_config_types::history::HistoryConfig`. The daemon reads it at
startup and the `ah chat-history` commands on each run.

### `[import]` Section

How `ah session import --upload` imports this host's native agent sessions
into a central server
([Fleet-Session-Archive.md §3](Fleet-Session-Archive.md#3-import-flow),
"Bulk import").

```toml
[import]
upload = true                          # default; false: this host uploads nothing
server = "hub"                         # a [servers.<name>] name or an http(s) URL
exclude = ["~/scratch", "~/.claude/projects/*-private-*/**"]
concurrency = 2                        # default; 1 to 16
max-upload-bytes-per-second = 4194304  # default (4 MiB/s); 0 is unlimited
low-priority = true                    # default
conversion-time-limit-secs = 600       # default; 0: no limit
```

- `upload`: `false` makes `ah session import --upload` upload nothing and
  say so (exit status 0), so a periodic import installed fleet-wide can be
  turned off on one host. `--dry-run` still reports.
- `server`: the server to import into, as `--server` takes it; `--server`
  overrides it. Default: the server of this host's default enrollment.
- `exclude`: native session paths never imported. An entry without `*`, `?`
  or `[` is a path, and excludes it and everything under it; any other entry
  is a glob pattern matched against the whole path (`**` crosses
  directories). A leading `~/` is the home directory the import finds the
  native stores under (on Windows `USERPROFILE`, not `HOME`;
  Fleet-Session-Archive.md §3 "Bulk import"). Excluded files are never read.
- `concurrency`: sessions converted and uploaded at once.
- `max-upload-bytes-per-second`: the rate limit, shared by every session of
  the run, over the bytes of the recording frames sent; one second's worth
  may go at once.
- `conversion-time-limit-secs`: the longest one session's conversion may
  take, in seconds; default 600, 0 for no limit. A session still converting
  then is reported `unconvertible`, and later runs retry it once before they
  skip it until its file changes
  ([Fleet-Session-Archive.md §3](Fleet-Session-Archive.md#3-import-flow),
  "Limits").
- `low-priority`: run the import at the idle IO scheduling class and nice 10
  on Linux, throttled disk IO and nice 10 on macOS, and the background
  processing mode on Windows, so it does not starve the agents running on
  the host.

Typed as `ah_config_types::import::ImportConfig`; `ah session import` reads
it on each run.

### `[screen-activity]` Section

What the screen capture building blocks never capture
([Screen-Activity-Archive.md § Capture building blocks as implemented (SDS15)](Screen-Activity-Archive.md#capture-building-blocks-as-implemented-sds15)),
read by `ah desktop snapshot` and `ah desktop detect-windows` on each run.

```toml
[screen-activity]
paused = false                       # default; true: no building block reads the screen

[screen-activity.exclusions]
deny-apps = ["org.example.Vault", "keepassxc"]
deny-urls = ["bank.example", "https://mail.example.com/private"]
```

- `deny-apps`: an application id, bundle id or application name (X11
  `WM_CLASS`), compared case-insensitively; `*` matches any run of
  characters.
- `deny-urls`: `host`, `host:port`, `host/path-prefix` or
  `scheme://host[:port][/path-prefix]`. A host covers its subdomains and is
  compared after IDNA mapping (a leading `www.` is dropped, since browsers
  hide it); a path prefix matches at a segment boundary,
  case-insensitively and after percent-decoding.

Secure text fields, private and incognito browser windows and
capture-protected windows are always excluded and have no key. All three
keys are security-critical: the repository and workspace layers may only
pause capture and add entries. A malformed entry, or a configuration that
does not load, refuses the capture. Typed as
`ah_config_types::screen_activity::ScreenActivityConfig`, folded by
`CaptureExclusionConfig::from_layers`.

### `[milestones]` Section

Milestone-driven execution policy (M19). It carries the mapping from a
milestone's `:complexity:` annotation to the **tier** its sessions run at, and
the per-entry specification approval policy of the completion gate.

```toml
[milestones]
spec-approval = "required"

[milestones.complexity-tiers]
small = "cheap"
medium = "standard"
large = "heavy"
```

- `milestones.spec-approval`: `"required"` (the default, also when the key or
  the section is absent) or `"advisory"`. Under `"required"`,
  `ah milestone complete`, `ah review milestone` and `ah milestone check`
  refuse a milestone whose `*** Spec Changes` entry is still `pending`;
  `"advisory"` reports the pending entries and lets the gate pass. Malformed
  entries fail in both modes. Any other value is a configuration error. The
  record grammar is
  [Milestones-Files.md → Review Record](../ah-lib/specs/Milestones-Files.md#review-record).
- `milestones.complexity-tiers`: `:complexity:` value ⇒ tier name. Keys are
  matched case-insensitively; values are passed through verbatim, because the
  tier vocabulary belongs to whoever wrote the task's `agents[]`.

The mapping is **operator-configured rather than built in** because which agent
`heavy` means is already the user's decision — that is the point of the tier
indirection ([Task-Orchestration-SDK.md §Requirements, not
resources](Task-Orchestration-SDK.md)). A built-in table would leave the
operator choosing what `heavy` costs but not whether their own `large`
milestones are worth it.

An **absent or unmapped** complexity selects **no tier at all**, not a default
one. Defaulting would silently promote every `large` milestone in every existing
plan to whatever the operator happens to call their expensive tier — a spend
increase arriving with an upgrade rather than with a decision. A tier the task's
`agents[]` does not declare is refused at spawn; it never falls back to the most
capable agent.

### `[research]` Section (Extended)

The existing `[research]` section now supports additional keys for `ah research`:

```toml
[research]
service = "chatgpt"                     # (existing) Default single service
service-preference = ["chatgpt", "gemini", "claude", "grok"]  # (new) Multi-provider preference
agent-preference = ["claude", "codex", "grok"]  # (new) Agent preference order
timeout = 600                           # (existing) Default: 600s for research
stream = true                           # (existing)
deep-research = true                    # (existing) Default: true for ah research
thinking-level = "deep-think"           # (new) Default: deep-think for research
output-dir = "."                        # (new) Default output directory
filename-template = "{topic}-{provider}.md"  # (new) Template for batch filenames
allow-login = false                     # (new) Permit managed login acquisition
```

New keys:

- `research.service-preference`: Ordered service list for multi-provider research.
- `research.agent-preference`: Ordered agent list.
- `research.thinking-level`: Default thinking level (`instant`, `think`, `xthink`, `deep-think`). Default: `deep-think`.
- `research.output-dir`: Directory for batch output files.
- `research.filename-template`: Template with placeholders `{topic}`, `{provider}`, `{model}`, `{date}`, `{timestamp}`.
- `research.allow-login`: Allow selecting browser-backed services even when
  their managed profile is not already authenticated. On Linux this can surface
  the managed interactive-login flow before retrying the request. On macOS M8
  it enables status-check, browser-survey, and best-effort import recovery, but
  interactive login still fails closed until M9.

### `[cloud]` Section

`ah cloud`, the Claude Code for web integration
([3rd-Party-Agents/Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md#registry-cld-req1)):

```toml
[cloud]
registry-server = ""   # the [servers.<name>] holding the hub's cloud-session registry; empty = local only

[cloud.events]         # where `ah cloud watch` publishes (CLD-M4)
silent-after = "30m"
coordinator-command = ["sh", "-c", "ai --record-event --type \"$AH_CLOUD_EVENT_KIND\" --summary \"$AH_CLOUD_EVENT_SUMMARY\""]
attention-log = "~/.local/state/fleet-attention/cloud-mgr/events.log"
limit-follow-up = true

[[cloud.approval.rules]]   # what `ah cloud approve` may allow (CLD-M4)
repo = "github.com/metacraft-labs/accounting-pm"
tools = ["Bash"]
commands = ["cargo test", "cargo test *"]
auto = false

[cloud.preflight]          # `ah cloud preflight` (CLD-M3)
canary-repository = "example-org/cloud-canary"

[cloud.launch]             # `ah cloud preflight` and `ah cloud launch` (CLD-M3)
preflight-max-age = "6h"
canary-timeout = "15m"
min-spacing = "20s"
max-in-flight = 1
max-load = 16.0
launch-timeout = "3m"
provision-wait = "60s"
clones-dir = "~/.local/state/agent-harbor/cloud-clones"
headroom-floor = 0.05
session-share = 0.003
drain-horizon = "24h"
max-running-per-account = 4
environment = "ah-cloud"

[cloud.accounts.zk-example-com]   # one account the launcher may use (CLD-M3)
claude-config-dir = "~/.local/state/agent-harbor/cloud-accounts/zk-example-com"
limits-account = "claude:zk-example-com"
headroom-floor = 0.1
session-share = 0.004
max-running = 6
browser-profile = "lim-claude-profile_1"
```

The whole `[cloud]` section is read from the user configuration only: a
repository's `.agents/config.toml` does not choose where session records go,
which commands the watcher runs, or what a cloud session of that same
repository may be allowed to run.

- `cloud.registry-server`: the `[servers.<name>]` catalog entry whose
  `/api/v1/cloud-sessions` registry this device shares its session records
  with, and that `ah cloud list --registry` reads. Empty (the default) keeps
  the registry local only (the `cloud_sessions` table of the CLI's own
  database). A catalog name, never a URL; read from the user configuration
  only, like `credentials.account-limits.sync-server`.
- `cloud.events.silent-after`: a duration (default `30m`): how long a
  `running` session may show no new event before `ah cloud watch` publishes
  it as `cloud.silent` (`--silent-after` overrides it).
- `cloud.events.coordinator-command`: an argv list, run with no shell once
  per event; the event JSON is on stdin and `AH_CLOUD_EVENT_KIND`,
  `AH_CLOUD_EVENT_SUMMARY`, `AH_CLOUD_SESSION_ID` and `AH_CLOUD_BATCH_ID` are
  in its environment. Exit 0 within 30 seconds is a delivery; anything else
  is retried from that event at the next pass. Absent, it defaults to the
  fleet's `ai --record-event --type=<kind> --summary=<summary> --host=<host>`
  when `ai` is on `PATH` (otherwise the watcher warns and has no coordinator
  sink); `[]` turns the sink off.
- `cloud.events.attention-log`: a file path (default none; a leading `~/` is
  the home directory) to which the watcher appends one fleet-attention
  `events.log` line per `waiting-approval`, `waiting-limit`,
  `waiting-github`, `failed`, `unknown`, `silent` and `batch-complete` event.
- `cloud.events.limit-follow-up`: boolean (default `true`): whether a
  `waiting-limit` session gets the follow-up message once its reset time
  passed (`--no-limit-follow-up` turns it off for one run).
- `cloud.approval.rules`: an array of tables (default none), first match
  wins: `repo` (`host/owner/name`, or `host/owner/*`), `tools` (the tools the
  rule may approve), `commands` (for a shell tool, `*`-patterns the whole
  command must match; a pattern other than exactly `*` never matches a
  command holding a shell control character) and `auto` (boolean, default
  `false`: the watcher answers a matching request itself). No rule allows
  nothing; `ah cloud approve --deny` needs none. See
  [Claude-Code-Web.md § Approvals](3rd-Party-Agents/Claude-Code-Web.md#approvals-ah-cloud-approve-cld-req3-cld-req11).
- `cloud.preflight.canary-repository`: a GitHub repository as `owner/name`
  (no default) in which the preflight's canary session pushes and deletes
  `claude/canary-<account>`, and in which a usage probe runs. The operator
  designates it: a private repository with the Claude GitHub app installed.
  Unset, or not exactly `owner/name` (a URL, a third segment or a `.git`
  suffix), the `canary` check fails closed and names the key: the preflight
  never chooses or creates a repository.
- `cloud.launch.preflight-max-age`: a duration (default `6h`): how old a
  passing preflight may be for `ah cloud launch`.
- `cloud.launch.canary-timeout`: a duration (default `15m`): how long the
  canary, or a usage probe, may take to stop.
- `cloud.launch.min-spacing`: a duration (default `20s`) between two launch
  starts on one host.
- `cloud.launch.max-in-flight`: a positive integer (default 1): launches
  running at once on one host.
- `cloud.launch.max-load`: a number (default: the number of logical CPUs):
  the one-minute load average above which a launch is refused.
- `cloud.launch.launch-timeout`: a duration (default `3m`): the bound of one
  `claude --cloud` run.
- `cloud.launch.provision-wait`: a duration (default `60s`): how long a
  launch follows its new session until the sandbox is provisioned or refused
  (`capacity_refused` at the organization's container limit).
- `cloud.launch.clones-dir`: a directory (default
  `<state dir>/cloud-clones`; a leading `~/` is the home
  directory) holding one shared clone per repository.
- `cloud.launch.headroom-floor` and `cloud.launch.session-share`: numbers
  from 0 to 1 (defaults `0.05` and `0.003`): the headroom a usage window
  keeps, and the share of the weekly window one session is expected to use
  before the launcher calibrates it per account.
- `cloud.launch.drain-horizon`: a duration (default `24h`): an account
  holding a banked reset that expires within it is drained first, soonest
  expiry first, and into its limit (CLD-REQ10, CLD-REQ17).
- `cloud.launch.max-running-per-account`: a positive integer (default 4):
  the most sessions one account runs at once, so that several accounts
  drain together.
- `cloud.launch.environment`: the cloud environment a launched session runs
  in: an environment id (`env_…`) or the name of exactly one of the
  account's environments (`ah-cloud`), resolved per account through its
  environment list. Unset: Claude Code's own choice, the account's first
  `anthropic_cloud` environment (its `Default`).
- `cloud.accounts.<label>`: one account the launcher may use, by label
  (lower-case letters, digits, `.`, `_`, `-`): `claude-config-dir` (its own
  Claude config dir; default `<state dir>/cloud-accounts/<label>`,
  never `~/.claude`), `limits-account` (its `ah account-limits` id,
  `claude:<name>`, a second source of usage readings and where its banked
  resets are recorded), and `headroom-floor`, `session-share`, `max-running`
  and `environment` overriding the `[cloud.launch]` values for it, and
  `browser-profile`: its Agent Harbor browser profile signed in to
  claude.ai, the web session `ah cloud resets` reads its banked resets and
  claims them through (CLD-REQ12, CLD-REQ17). See
  [Claude-Code-Web.md § Design: preflight, launcher and depletion policy](3rd-Party-Agents/Claude-Code-Web.md#design-preflight-launcher-and-depletion-policy-cld-m3).

### `[bundles.<name>]` Sections

Named **context bundles**: reusable, config-declared sets of repository files
packed into a single review/context artifact. A bundle is the first-class,
configurable successor to the ad-hoc `repomix-*` Justfile targets. Bundles are
produced by [`ah bundle`](CLI.md#ah-bundle) and attached to queries by
`ah ask --attach-bundle` / `ah research --attach-bundle`; `ah spec refine`
treats each subsystem as a named bundle.

```toml
[bundles.commercial-model]
include    = ["specs/Billing*.md", "specs/Pricing*.md", "crates/ah-billing/**"]
primer     = ["specs/Glossary.md", "specs/Architecture-Map.md"]
header     = "Commercial model — specs + implementation"
format     = "markdown"     # markdown | xml (packer output style)
max-tokens = 120000         # single-submission budget; warn + split above
```

- `bundles.<name>.include`: **array of globs/paths** forming the bundle body.
  Relative to the repo root; honors the same ignore rules as the packer.
- `bundles.<name>.primer`: optional **array of globs/paths** emitted first, ahead
  of the body, to orient a cold reader (e.g. a Glossary + Architecture Map). Kept
  distinct from `include` so consumers can treat it as framing, not review target.
- `bundles.<name>.header`: optional one-line header text for the packed artifact.
- `bundles.<name>.format`: packer output style (`markdown` default, or `xml`).
- `bundles.<name>.max-tokens`: soft single-submission size budget. `ah bundle`
  warns (and may split) when a produced pack exceeds it.

Bundle sections participate in the normal precedence layering: a repo-scope
`.agents/config.toml` declares project bundles; a user- or repo-user-scope file
may add or override bundles by name. `repomix` (or an equivalent) is the packer
backend — an implementation detail behind the named-bundle contract.

### `[extensions]` Section

[Extensions](Extensions.md) enablement and options are ordinary configuration, expressed
as **per-extension keys** rather than an array and sourced from the `extensions` named
[fragment](#named-fragments) across the database scopes and the config-file
layers, merged by the general source-agnostic engine:

```toml
# .agents/config.toml (repo scope) — applies to every workspace including this repo
[extensions.figma-wireframing]
enabled = true
[extensions.spec-review]
enabled = true

[extensions.repo-stats.options]
project = "storefront"
window  = "90d"
```

The per-Extension tables share `[extensions]` with the section's own keys
(`default`, `trust`), which are therefore
[reserved names](Extensions.md#reserved-names) no Extension may take. The
per-Extension keys were `extras.<name>.*` until Enabled-Practices EP1; that
spelling is retired (see [A layer that does not load](#a-layer-that-does-not-load)),
and stored database fragments are migrated.

- `extensions.<name>.enabled` (`true` | `false`): enablement of one Extension. An Extension
  bundles skill files, MCP servers, plugins, the credentials those pieces require,
  and workspace UI surfaces (`[[ui_plugins]]`), translated to each agent's native
  format at launch.
- `extensions.<name>.options.<key>`: a user-settable option value for one Extension,
  interpolated into the Extension's pieces via `${options.<key>}`. A `secret-ref`
  option resolves through the **vault**, never a plaintext value.
- `extensions.<name>.disabled` (`true`): the admin disabled marker — set when an
  admin removes an offered Extension, with `extensions.<name>.disabled-reason` and the
  remediation keys `extensions.<name>.remediation` / `extensions.<name>.remediation-file`
  carrying the human context (see below).
- `extensions.<name>.remediation`: an inline remediation **message string** the admin
  attaches at removal time (for example, "install the replacement Extension from
  `<URL>`").
- `extensions.<name>.remediation-file`: a **file reference** the admin may set instead
  of (or alongside) the inline string — an `ah-db://$org|$team/<name>` virtual
  file, an `ah-lib://<path>` asset, or a plain repo-relative path
  ([File references and virtual files](#file-references-and-virtual-files)). When
  set, the consumer renders that file's markdown; otherwise it renders the inline
  `extensions.<name>.remediation` string. Both may be set — the file is the richer
  form, the string a fallback summary.

**Sourced from the `extensions` fragment across scopes.** The same keys live in the
[database configuration source](#database-configuration-source) as the `extensions`
fragment at each scope (`tenant` | `team` | `workspace` | `repo`) and in the
config-file layers. The general engine merges them with no Extensions-specific merge
logic:

- Because the keys are **per-extension** and namespace-disjoint, the effective
  default set is the UNION of every scope's enabled Extensions **by construction** —
  different scopes enabling different Extensions simply accumulate under the standard
  merge; there is no bespoke union-of-three pass.
- A conflict on the **same** Extension (one scope `true`, another `false`) resolves by
  the normal [layer precedence](#configuration-layers-and-precedence). A database
  repo `extensions` fragment sits above the in-tree repo scope, so a database-repo vs
  in-tree disagreement resolves database-wins and is surfaced as a
  [warning](#conflict-warnings-database-repo-vs-in-tree-repo) in `ah config
<key> --explain`.

**Grants via pins.** Extension grants carry code execution, network egress, and
secret access, so they are **security-critical**. A tenant/team admin **mandates**
an Extension by pinning `extensions.<name>.enabled = true` (or **forbids** it with a
pinned `false`) via the `extensions` fragment's `enforced` array
([Non-overridable pins](#non-overridable-pins-generalized)); the pin cannot be
overridden by a higher-precedence layer. A developer pin can constrain their own
agents. The general merge engine and pins are the whole mechanism; Extensions
have no reconciliation of their own. Per-task
`--with`/`--without` (and their REST/per-role equivalents) apply **after** the
config layers merge, as the default of `manager.auto-answer` is applied after the merge.

**Disabled state is configuration too.** An Extension's disabled/remediation state is
also expressed as `extensions` fragment keys — `extensions.<name>.disabled = true` with
`extensions.<name>.disabled-reason` and the remediation pair `extensions.<name>.remediation`
(inline message string) / `extensions.<name>.remediation-file` (a file reference). An admin's
removal of an offered Extension is a configuration act that drives the server's
in-memory state and the end-user surface, so it belongs in the same merge, not a
bespoke table. Removal sets `extensions.<name>.disabled = true` at the tenant/team
scope and **pins** it, so no higher-precedence layer (a workspace/repo fragment or
a per-task `--with`) can resurrect a removed Extension — the pin is the fail-safe. The
resolver excludes any Extension whose merged `extensions.<name>.disabled` is `true` and
surfaces its remediation (see
[Extensions.md → Removal → Disabled State](Extensions.md)); `ah config
extensions.<name>.disabled --explain` reports the owning fragment and pin state like
any other key.

Review roles carry their own Extension sets via the `extensions` / `with` / `without`
fields on a `[[review_agents]]` entry; a role's effective set is `UNION(task
session-affecting set, role set)` minus the role's `without`. Only
`affects_sessions = true` Extensions are eligible per-role. A `[roles.<role>]`
table carries the same three fields for a session-loop role.

The role's own set was the key `extras` before the Extensions rebrand. A
configuration file that still names it `extras` keeps loading, the key read
as `extensions`, and `ah config` warns of each one, naming the file and the
key and saying to rename it; an entry that sets both keys is a fault of its
layer. The old key is read for one release
(`issues/2026-11-28-drop-the-retired-extras-key-of-a-role-after-one-release.org`).

### `[agent-config]` Section

`[agent-config]` declares, once, the configuration that the third-party agents
Agent Harbor launches share: slash commands, instructions and scoped rules,
skills, MCP servers, subagents, lifecycle hooks, permission rules and the
approval mode, model and reasoning effort, the session environment, context
exclusion, telemetry, auto-memory, commit attribution and terminal
presentation, the agent's own sandbox, language servers, and the session
behaviour and tool settings two or more agents share. Every shared key also has
a per-agent form under `agent-config.agents.<agent>`, which beats the shared
value for that agent; a concept of one agent only, and any native setting, is
set there too
([Agent-Specific.md](Shared-Agent-Configuration/Agent-Specific.md)). Which
value works in which agent version is the configuration facet of the
[Agent Capability Model](Agent-Capability-Model.md#configuration-facet). At launch the effective values are translated into each agent's
native form. The design, every key and its merge rule are in
[Shared Agent Configuration](Shared-Agent-Configuration/README.md) (concept
index there); this section does not restate them.

```toml
[agent-config.commands.review]
description = "Review a file for correctness bugs"
arguments = ["file", "focus"]
prompt = "Review $file for correctness bugs. Focus on: $focus."
```

- **Scope.** Every key is task-scoped
  ([Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys)).
- **Merge.** The section has its own merge, applied over every layer by
  `ah_config_types::agent_config::resolve_agent_config` rather than by the
  generic deep merge: named items are replaced whole by a higher layer's
  definition and removed by `enabled = false`, some lists accumulate, and
  permissions are monotonic
  ([The model](Shared-Agent-Configuration/README.md#the-model)).
- **Validation.** Names, prompt-template placeholders, permission-rule syntax,
  neutral tool names and the enums are checked when a layer loads; a fault
  names its key, and the layer is reported as
  [a layer that does not load](#a-layer-that-does-not-load).
- **Security.** Hooks, permissions, `env`, an MCP server's `command` and `url`,
  a command template using `!{…}`, the agent's own sandbox, language servers,
  `shell`, `tool-environment`, `additional-directories`,
  `dangerous-command-guard`, the agent-specific keys marked SC and every
  `native` leaf are security-critical, in shared and per-agent form (listed
  [below](#security-critical-keys-and-the-monotonic-policy-floor)). A
  repository or workspace layer's value of one needs the user's consent, as a
  [`branch.post-create`](#branch-section) hook does
  ([Security](Shared-Agent-Configuration/README.md#security)).
  `ah config <key> --explain` names the layer each item came from, and
  `ah config --explain-security` lists every such value and its consent state.
- **CLI.** [`ah agent-config preview`](CLI/agent-config.md) and
  `ah <agent> --show-agent-config` show what a launch delivers.

### `[manager]` Section

Configuration for the Manager Agent. Its autonomy is the Manager's **mandate**: part of the
workspace configuration, whatever the session's operator or its launch setting
(_Approved 2026-12-27 by ZK (Manager mandate)._;
[Manager-Agent.md → FM-REQ8](Manager-Agent.md#fm-req8-drafted-and-automatic-answers-on-a-timeline)
quotes the decision, and
[The mandate and the consent rule](Manager-Agent.md#the-mandate-and-the-consent-rule)
specifies it). Its configured policy is `auto-answer`, compiled into the Manager's internal
`ConsentBoundary` (`crates/ah-manager-agent/src/decision/boundary.rs`); the behavioral spec
is [Agent-Question-Automation.md](Agent-Question-Automation.md#answering-policy-the-mandates-category-set).

```toml
[manager]
auto-answer = ["questions", "permissions"]   # the categories the Manager may act on without a person
```

- `manager.auto-answer`: an **array of category strings** naming which classes of
  interaction Agent Harbor answers automatically (via the Manager) instead of asking a human.
  The values (`questions`, `permissions`, `feedback`, `product-decisions`, `safety-prompts`,
  `continue`, and the shorthands `all` and `none`) are defined in
  [Agent-Question-Automation.md § Category values](Agent-Question-Automation.md#category-values),
  and how the resolved set compiles into the `ConsentBoundary` in
  [§ Mapping onto `ConsentBoundary`](Agent-Question-Automation.md#mapping-onto-consentboundary).

**Trusted layers only** (approval: pending). The key is read only from the layers whose
`Scope::trust_tier` is `configured`: the system and user files (never the managed file,
whose tier is the invoking user's), the database org, team, workspace and repository
layers, and the workspace file at its enrolled revision
([Security-critical keys and the monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor)).
An `untrusted` layer's value (`repo`, `repo-user`, the workspace file at another revision)
is ignored and reported, and so is the `invoking-user` tier's: `--auto-answer <comma-set>`,
`AH_AUTO_ANSWER` and `--config` do not change the Manager's categories, and a launch that
sets one prints a warning naming this key. The REST field `manager.autoAnswer` on
`CreateTaskRequest` and `POST /api/v1/sessions` is accepted and its Manager categories are
ignored. The trusted-only rule applies to the key's Manager categories; `safety-prompts`
is not a Manager category, and its element of the key keeps S6's layers and its own surfaces
([Agent-Safety-Prompts.md](Agent-Safety-Prompts.md#auto-accepting-safety-prompts)). On a
multi-user server the key is read from the system file and the database layers of the
session's workspace, never from a person's own layer. A layer that holds the key and cannot
be read makes the mandate unreadable, and the Manager then decides nothing
([Manager-Agent.md → The mandate and the consent rule](Manager-Agent.md#the-mandate-and-the-consent-rule)).

**Default.** ☐ Open point (approval: pending): the decision of 2026-12-27 does not settle
the value when no `configured` layer sets the key. Until it is settled the unset key is
`none`, applied after the layers merge, as a session with no stored set was before: the
Manager decides nothing on its own. Whether the Manager answers a particular question in
the set is its judgement under its Behavior Files.

`manager.default-auto-answer` is gone: a request that names no session is decided under
the mandate of its task's workspace (approval: pending).

The set is **carried on every mode** of the task commands, but it is only _consulted_ where an
agent can raise a blocking question: under the `agent-harbor` engine (the task path and the
agentic `refine` campaigns) a Manager is available and answers on demand. The rigid provider
fan-out generation (`ah spec new`, `ah research new`, `ah plan new`) is single-turn and cannot
pause to ask. See
[Agent-Question-Automation.md](Agent-Question-Automation.md#answering-policy-the-mandates-category-set).

The `manager.auto-answer` key is the **hard capability gate**; the Manager's autonomy **curve**
(the timing bias in [Manager-Agent.md](Manager-Agent.md#autonomy-bias)) is an orthogonal
refinement that may still defer an enabled category early.

`manager.auto-answer-timing` chooses **when** the Manager evaluates a waiting item, where
`auto-answer` chooses whether it may answer:

```toml
[manager]
auto-answer-timing = "cache-deadline"   # elapsed (default) | cache-deadline | earliest
```

- **Flag**: `--auto-answer-timing <MODE>` on `ah task`. Declared as an `Option` with no clap
  default.
- **ENV**: `AH_AUTO_ANSWER_TIMING`.
- **REST**: `manager.autoAnswerTiming` on `CreateTaskRequest`.

**Precedence**: the standard chain. Timing is not part of the mandate: it decides when an
item is evaluated, not what the Manager may decide. The default, `elapsed`, is applied
after the layers merge. An invalid value in any layer is an error naming that layer, even when a
higher layer overrides it. The modes, the fire margin and what the Manager may do at the
deadline are specified in
[Inbox-Prioritization.md → Deadline-anchored timing](Inbox-Prioritization.md#deadline-anchored-timing).

`manager.agent` and `manager.model` choose the agent software and model of the server's Manager
session, the ordinary agent session the evaluation scheduler starts or continues to evaluate a
waiting item (operator decision, 2026-11-10;
[Manager-Agent.md → The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler)):

```toml
[manager]
agent = "claude"   # spelled as --agent spells it; default: the user's default agent
model = "opus"     # default: that default-agents entry's model, else the agent's own default
```

- `manager.agent`: **Flag** `--manager-agent`, **ENV** `AH_MANAGER_AGENT`. Default: the user's
  configured default agent, the first `default-agents` entry whose agent CLI is installed on the
  host, as `ah session new` resolves it.
- `manager.model`: **Flag** `--manager-model`, **ENV** `AH_MANAGER_MODEL`. Default: the model of
  that same `default-agents` entry; when it names none, the agent's own default.
- `manager.model-fallback`: **ENV** `AH_MANAGER_MODEL_FALLBACK`. Whether Claude Code may run a
  Manager session on another model than the one it was given when that model is refused. It
  governs every Manager session: the daemon's own (the evaluation scheduler's sessions and the
  long-lived ACP host's) and a seeded Manager's S, operator's fork and event forks. Default:
  `true`, and Claude Code's own model substitution applies: when the model is refused, the
  session continues on an allowed model and the conversation does not say so. `false` sets
  `CLAUDE_CODE_NO_MODEL_FALLBACK=1` on every Manager session process, so a refused model fails
  the turn with Claude Code's "model substitution is disabled" error instead of changing model.
  The daemon reads it from the host's layers, as it reads `manager.model`. `ah manager tui`
  reads it from the workspace's layers, and the forks of a seeded Manager follow that value,
  carried in its launch configuration's `env`
  ([Manager-Agent.md → The seed script, "One model"](Manager-Agent.md#the-seed-script)). A value
  that is not a boolean, in any layer, is an error naming its layer: the daemon logs it and
  keeps the default; `ah manager tui` refuses to launch.

  ```toml
  [manager]
  model = "opus"
  model-fallback = false   # default true: Claude Code may substitute a model when opus is refused
  ```

  _Approved 2026-12-10 by ZK (manager.model-fallback), relayed by fm-mgr._

- `manager.executor`: **Flag** `--manager-executor`, **ENV** `AH_MANAGER_EXECUTOR`. The executor
  (a name or id, as `ah task create --executor` names one) an unpinned Manager session runs on
  (operator decision, 2026-11-24: "The user can start by designating an executor and the system
  can use its standard algorithm to pick an executor when it's not specified.";
  [Manager-Agent.md → FM-REQ51](Manager-Agent.md#fm-req51-the-manager-session-is-placed-like-any-session-on-any-server)).
  Default: none, and the standard executor selection picks one, as for a task without
  `--executor`. A Manager session whose launch configuration pins its executor (a baseline and
  its forks) runs on the executor that started its baseline and ignores this key. A named
  executor the server does not have is refused, as a task's is, and the Manager is reported as
  unavailable with that reason in `GET /api/v1/manager/status`.
- ☐ Proposed: `manager.account`: **ENV** `AH_MANAGER_ACCOUNT`. The account every launch of
  the Manager's sessions names, as `--account` names one: the provider's prompt cache is per
  account, so a Manager whose sessions share a cached prefix (a proxy-fed baseline and its
  forks) must run them all on one
  ([Manager-Agent.md → the proxy-fed baseline host](Manager-Agent.md#the-seed-fixed-order-append-only-fm-req22)).
  Default: none. Each launch then relies on the proxy keeping a continuation on its
  conversation's account. The daemon reads it from the host's layers; a value that is
  blank or not a string, in any layer, is logged naming its layer, and no account is
  named. Nothing uses it until the daemon starts a Manager session.
- ☐ Proposed: `manager.acp-command`: **ENV** `AH_MANAGER_ACP_COMMAND`. The command of the
  ACP agent the Manager runs when `manager.agent` is `acp`, as `--acp-agent-cmd` names one:
  `claude-code-acp`, or `agy acp` (agent-upgrades, 2026-11-16;
  [Manager-Agent.md → The long-lived ACP agent host](Manager-Agent.md)). Read only when
  `manager.agent` is `acp`, and ignored otherwise. Default: none; `manager.agent = "acp"`
  without it, or with a command whose program is neither `claude-code-acp` nor `agy`, has no
  Manager mechanism and is refused at install, logged and shown by the Manager status as an
  uninstalled agent is. Its layers are read as `manager.account`'s are: a value that is blank or
  not a string is logged naming its layer and skipped.
- **Precedence**: the standard chain. The server and the daemon read both from the host's layers.
  With neither key set and no installed `default-agents` entry there is no Manager session, and
  the scheduler does not run; the server logs why. The same holds when `manager.agent` names an agent whose CLI is
  not installed: no fallback to another agent, and the server still starts (operator decision,
  2026-11-12). In both cases the reason is also shown by `GET /api/v1/manager/status`
  ([REST-Service/API.md → Manager Status](REST-Service/API.md#manager-status)).

The Manager acts in time to use the warm cache (operator decision, 2026-11-10;
[Manager-Agent.md → The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler)): an
item's first elapsed evaluation fires at its cache lifetime minus the fire margin after it entered
the inbox, about 50 minutes for a Claude Code subscription's 1-hour cache, and about 4 minutes
for a 5-minute API cache. The two keys of that schedule (operator decision, 2026-11-11):

```toml
[manager]
acting-lifetime = "1h"   # the cache lifetime acted within: the fallback, and the cap on an estimate's
acting-bias = 0.5        # 0.0..=1.0; after an evaluation that defers, the bias it waits for next
```

`acting-lifetime` is the `L` used when the server has no warmth estimate for the session, and the
cap on an estimate's lifetime when it has one: a longer estimate acts at `acting-lifetime`
(operator decision, 2026-11-11). The cap holds under every `auto-answer-timing`: under
`cache-deadline` a deadline later than the acting point is not waited for (operator decision,
2026-11-12). `acting-bias` applies only to re-planning an item after an evaluation that deferred; the
first evaluation is always planned no later than the acting point.

- **ENV**: `AH_MANAGER_ACTING_LIFETIME`, `AH_MANAGER_ACTING_BIAS`.
- **Precedence**: the standard chain; the server and the daemon read them from the host's layers
  and apply them to the evaluation scheduler when it starts.
- _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ **Validation**: `acting-lifetime` is a
  duration above zero; one no longer than its fire margin puts the acting point at the item's
  entry, so the Manager acts on it at once. `acting-bias` is a number from 0.0 to 1.0, written as
  a TOML number or a string. A malformed value is logged, naming its layer, and
  the default applies; like `claim-lifetime`, it never keeps the server from starting.

`manager.claim-lifetime` is how long a Manager's claim on an inbox item lasts, and how long the
evaluation scheduler waits for the Manager's reply before it cancels the evaluation and retries
it (operator decision, 2026-11-12;
[Manager-Agent.md → The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler)):

```toml
[manager]
claim-lifetime = "10m"
```

- **Flag**: `--manager-claim-lifetime`. **ENV**: `AH_MANAGER_CLAIM_LIFETIME`.
- **Precedence**: the standard chain; the server and the daemon read it from the host's layers.
- ☐ Proposed, for the operator. **Validation**: a duration above zero. A zero lifetime would lapse every claim as it is taken
  and cancel every evaluation before the Manager could reply. A zero or malformed value is
  logged, naming its layer, and the 10-minute default applies; like an `[inbox]` preference, it
  never keeps the server from starting.

`manager.self-answer` is an experiment, off by default (operator decision, 2026-11-12;
[Manager-Agent.md → The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler), "The
Manager's own waits"):

```toml
[manager]
self-answer = false   # true: a Manager spawned from the latest journal may answer another Manager session's questions
```

- **Flag**: `--manager-self-answer`. **ENV**: `AH_MANAGER_SELF_ANSWER`.
- **Precedence**: the standard chain; the server and the daemon read it from the host's layers.

The Manager's own questions, from any spawned Manager session, go to the operator's inbox
and are not auto-answered. With `self-answer = true` a Manager session spawned from the
latest journal (the baseline) may answer a question raised by another Manager session
(☐ Proposed: any Manager session, as rebased on the spawn model of 2026-11-13) when
the count of journal entries written since the asking session was spawned meets the
threshold below (☐ Open: as a minimum or a maximum). Every such answer is recorded with
that count. (Until the operator decision of 2026-11-13 the baseline was the long-lived
canonical session, and the asking session one of its forks.)

`manager.self-answer-journal-entries` is that threshold (operator decision, 2026-11-12): a
count of the Manager Journal entries written since the asking session was spawned. `0`
answers every such question, even when no entry has been written since, and is the value of the
operator's own experiment. ☐ Open: whether a value above `0` is a minimum or a maximum
([Manager-Agent.md → The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler),
"The Manager's own waits"); the gate is not built until the operator rules.
☐ Proposed: the key's name, its flag and environment variable, and the default `0`.

```toml
[manager]
self-answer-journal-entries = 0   # a count of journal entries; 0 always answers
```

- **Flag**: `--manager-self-answer-journal-entries`. **ENV**:
  `AH_MANAGER_SELF_ANSWER_JOURNAL_ENTRIES`.
- **Precedence**: the standard chain; the server and the daemon read it from the host's layers.

Decided (operator, 2026-11-18; defaults decided 2026-11-19). How long a Manager
event fork lives ([Manager-Agent.md → FM-REQ25](Manager-Agent.md#fm-req25)).
The operator named them `manager-event-forking-ttl` and
`manager-max-tokens-in-fork`; those are their flag spellings, and in a file they
are keys of `[manager]`:

```toml
[manager]
event-forking-ttl = "0s"        # see Manager-Agent.md FM-REQ25
max-tokens-in-fork = 60000      # see Manager-Agent.md FM-REQ25
busy-fork-policy = "new-fork"   # "new-fork" | "queue"; see Manager-Agent.md FM-REQ25
```

- `manager.event-forking-ttl`: **Flag** `--manager-event-forking-ttl`, **ENV**
  `AH_MANAGER_EVENT_FORKING_TTL`. A duration (`0s`, `90s`, `10m`); default `0s`.
- `manager.max-tokens-in-fork`: **Flag** `--manager-max-tokens-in-fork`, **ENV**
  `AH_MANAGER_MAX_TOKENS_IN_FORK`. A positive token count; default `60000`.
- `manager.busy-fork-policy`: **Flag** `--manager-busy-fork-policy`, **ENV**
  `AH_MANAGER_BUSY_FORK_POLICY`. `"new-fork"` or `"queue"`; default
  `"new-fork"` until the A/B comparison FM-REQ25 describes decides it.
- What the three keys mean, including that `0s` reproduces exactly one fresh fork
  per event and that conversation stickiness is independent of them, is
  specified only in [Manager-Agent.md → FM-REQ25](Manager-Agent.md#fm-req25)
  and [Event forks and their lifetime](Manager-Agent.md#event-forks-and-their-lifetime).
- **Precedence**: the standard chain; the server and the daemon read both from
  the host's layers. **Validation**: a negative or malformed duration, or a zero
  or malformed token count, is logged naming its layer and the default applies;
  it never keeps the server from starting; so is an unknown
  `busy-fork-policy`.

Decided (operator, 2026-11-18; defaults decided 2026-11-19): Manager conversations
([Manager-Agent.md → Manager Conversations](Manager-Agent.md#manager-conversations)):

```toml
[manager]
conversation-hide-settled-after = "3d"     # a settled conversation leaves the tree after this
conversation-summarize-on-expiry = false   # summary before a settled conversation is hidden (FM-REQ48)
conversation-kickoff-turns = 6             # turns inline in a continued conversation's kick-off prompt
```

What these keys mean is specified in
[Manager-Agent.md → FM-REQ46..FM-REQ48](Manager-Agent.md#fm-req46-conversations-can-be-settled-and-settled-ones-sink-and-hide);
the operator asked for the hide delay and the summary knob and accepted
`conversation-kickoff-turns` (2026-11-19).

- `manager.conversation-hide-settled-after`: **Flag**
  `--manager-conversation-hide-settled-after`, **ENV**
  `AH_MANAGER_CONVERSATION_HIDE_SETTLED_AFTER`. A duration; default `3d`.
- `manager.conversation-summarize-on-expiry`: **Flag**
  `--manager-conversation-summarize-on-expiry`, **ENV**
  `AH_MANAGER_CONVERSATION_SUMMARIZE_ON_EXPIRY`. A boolean; default `false`.
- `manager.conversation-kickoff-turns`: **Flag**
  `--manager-conversation-kickoff-turns`, **ENV**
  `AH_MANAGER_CONVERSATION_KICKOFF_TURNS`. A count; default `6`.
- **Precedence and validation** as for `event-forking-ttl`.

How long a conversation stays with the session serving it is set per Manager, in
`[fleet_manager]` for the fleet manager and in `[manager_agent.campaign]` for a
campaign manager
([Manager-Agent.md → The turn router](Manager-Agent.md#the-turn-router)). The full
block is in [Manager-Agent.md → Configuration](Manager-Agent.md#configuration):

```toml
[fleet_manager]                                # and [manager_agent.campaign]
conversation-stickiness-secs = 1800            # idle window after which a message goes to a fresh fork
conversation-stickiness-journal-tokens = 8000  # journal volume since the session's seed after which it does
conversation-stickiness-ended-by = ["entry", "index-delta", "behavior-delta", "repo-commit"]  # [fleet_manager] only: the item kinds counted

[manager_agent.distillation]
mode = "spawn"                                 # "spawn" | "inline" | "both" | "off"
```

- `conversation-stickiness-secs`: seconds since the conversation's last Manager
  turn; default `1800`.
- `conversation-stickiness-journal-tokens`: _Approved 2026-12-20 by ZK (FM27 journal volume and distillation verdict; q-20261220T225628-ed621d)._
  A token count, estimated as the seed estimates it (bytes / 4), of the counted
  items recorded since the serving session's seed. While the count stays under
  it, the turn goes to that session and its prompt carries the items recorded
  since its last turn; at or above it, the turn goes to a fresh fork. `0` ends
  stickiness on any counted item, and the default `8000` is a starting value, to
  be measured (_Manager decision 2026-12-21, open to the operator's veto_).
- `conversation-stickiness-ended-by`: the item kinds counted toward the volume
  ([Manager-Agent.md → Commit deltas](Manager-Agent.md#commit-deltas)); default
  all four.
- `manager_agent.distillation.mode`: _Approved 2026-12-20 by ZK (FM27 journal volume and distillation verdict; q-20261220T225628-ed621d)._
  default `"spawn"`, a Manager session spawned after each operator turn;
  `"inline"` and `"both"` stay for comparison
  ([Manager-Agent.md → Dual Mechanism](Manager-Agent.md#dual-mechanism-system-prompt-guidance--post-message-fork-to-distill-fm-req28)).

☐ Proposed: the answering timeline adds three keys beside `auto-answer`, specified in
[Agent-Question-Automation.md → The answering timeline](Agent-Question-Automation.md#the-answering-timeline).
_Approved 2026-12-20 by ZK (q-20261220T221920-51d647)_: the two keys below the timeline's, `notification-hold` (the urgency-scaled
hold) and `situation-limit` (the soft `situation` limit of 1200, an ordinary workspace
configuration value), and how `situation-limit` is resolved.

```toml
[manager]
auto-draft = ["all"]               # categories a manager drafts answers for (engine-derived default)
time-to-prepare-draft = "1m"       # when the draft is prepared, from the item entering the inbox
time-to-answer = "10m"             # when an auto-answer category is answered for the operator
notification-hold = "15m"          # how long the notification waits while the Manager prepares what it presents, at normal priority; other levels scale from it
situation-limit = 1200             # soft limit on a decision bundle's situation, in characters: longer is accepted with a warning
```

`situation-limit` is resolved through the standard workspace configuration layers
(system, user, repo, repo-user) of the Manager's own workspace (each Manager serves one), with
its default applied after the layers merge; it has no CLI flag or environment variable
and is not carried per task. A value that is not a positive integer is an error naming
its layer ([Manager-Agent.md → The decision bundle](Manager-Agent.md#the-decision-bundle)).

### `[voice.desktop]` Section: the Manager's name

☐ Planned (approved 2026-11-03 by Zahary Karadjov, Manager naming decisions
MN-Q1, MN-Q8 and MN-Q10;
[Voice-Activation.md → Configuration](Voice-Activation.md#manager-name-configuration)).
This section defines the value names only. Like every other setting, each can
be stored in any writable scope, and the scope is the user's choice: the user
scope names the Manager of every workspace that does not set its own, and the
repo scope (shared with the repository's other users) or the repo-user scope
(personal) of a workspace root names that workspace's Manager.

```toml
[voice.desktop]
# leader = "Vega"       # example only: set when the user names the Manager; no default
leader_suffix = ""      # optional word required after the name; default empty
```

- `voice.desktop.leader`: string, no default — the Manager's name, the word
  that opens an always-on utterance (for example, a user who named the Manager
  Vega says `Vega, run the tests`). Unset, the Manager has no name and
  always-on listening does not run for that workspace; while no workspace has
  a name, switching `background.always-on-voice` on is refused with
  `NoManagerName` (MN-Q14, decided 2026-11-04 by Zahary Karadjov). It is written
  by the onboarding step, by Settings → Voice, by hand, or, in the user scope,
  by `ah onboard --manager-name <NAME>` for a script (MN-Q15, decided
  2026-11-04 by Zahary Karadjov; that it writes the user scope was
  approved 2026-11-15 by Zahary Karadjov).
  No built-in value takes its place: `Harbor` is not a default, and the
  naming step's default selection (MN-Q18, decided 2026-11-03 and 2026-11-06
  by Zahary Karadjov;
  [User-Onboarding.md → Manager Name and Voice Setup](User-Onboarding.md#manager-name-and-voice-setup))
  is only a starting point in the picker, written only when the user confirms
  the step. Two workspaces
  may not resolve to the same name
  ([Voice-Activation.md → How the listener learns every name](Voice-Activation.md#how-the-listener-learns-every-name)).
- `voice.desktop.leader_suffix`: string, default empty — a word the listener
  requires after the name (`please` makes the phrase `Vega, please …`).
- `background.always-on-voice`: boolean, default `false` — always-on listening.
  It is a resident mode: onboarding, the tray item and Settings switch it with
  `set_mode(ResidentMode::AlwaysOnVoice, …)`
  ([User-Onboarding.md → Data Structures](User-Onboarding.md#data-structures)).

### `[router]` Section

Decided (operator, 2026-11-18 for the router; 2026-11-19 for the 2 s timeout;
2026-12-08 for the call path, these keys and the draft kept on a failure;
2026-12-09 for the configured provider as the proxy's upstream).
The conversation-kind router that sends a new
conversation to the Manager or to web chat
([External-Conversation-Routing.md → The conversation-kind router](External-Conversation-Routing.md#the-conversation-kind-router)):

```toml
[router]
llm-provider = ""   # empty: the agent's own provider
agent = ""          # empty: the user's default agent
model = ""          # empty: that agent's fast tier
timeout = "2s"      # past this, the message is kept as a draft and the user is notified
```

- `router.llm-provider`: **ENV** `AH_ROUTER_LLM_PROVIDER`. The name of an `[[llm-provider]]` entry
  (URL, `api-style` and key reference). Set: the LLM API proxy uses it as the upstream for the
  router's auxiliary call ([Auxiliary-LLM-Calls.md](Auxiliary-LLM-Calls.md)); the agent still runs.
  Empty: the agent uses its own provider.
- `router.agent`: **ENV** `AH_ROUTER_AGENT`. The agent whose harness makes the call, as `--agent`
  names it.
- `router.model`: **ENV** `AH_ROUTER_MODEL`. A model tier (`fast`) or a model name as `--model`
  spells it.
- `router.timeout`: **ENV** `AH_ROUTER_TIMEOUT`. A duration above zero.
- **Precedence**: the standard chain; the client or daemon that makes the call reads them. A malformed value is
  logged naming its layer and the default applies.

### `[areq-ledger]` Section

Decided (operator, 2026-11-18 for the ledger; 2026-11-19 for these keys and the
approval policy). The requirements ledger
([Manager-Agent.md → The Requirements Ledger](Manager-Agent.md#the-requirements-ledger),
`FM-REQ39`..`FM-REQ44`, `FM-REQ50`) is computed from current state; these
keys tune when it is recomputed, when a requirement counts as stuck, and which requirements
an agent may write already approved:

```toml
[areq-ledger]
stuck-after = "3d"          # an approved requirement with no stage change for this long is flagged stuck
refresh-interval = "5m"     # the periodic recomputation that makes the ledger converge without events
approval = "judgement"      # "manual" | "judgement" | "automatic"; see Manager-Agent.md FM-REQ50

[[areq-ledger.approval-override]]
repo = "infra"              # a workspace repository's name; omitted: every repository
path = "specs/Security/**"  # a glob over spec paths in that repository; omitted: every spec file
approval = "manual"
```

- `areq-ledger.stuck-after`: **ENV** `AH_AREQ_LEDGER_STUCK_AFTER`. A duration
  above zero (FM-REQ42).
- `areq-ledger.refresh-interval`: **ENV** `AH_AREQ_LEDGER_REFRESH_INTERVAL`. A
  duration above zero. Events (a push, a record written) recompute sooner; this
  interval bounds how long a missed event can delay a change (FM-REQ40).
- `areq-ledger.approval`: **ENV** `AH_AREQ_LEDGER_APPROVAL`. `"manual"`,
  `"judgement"` (default) or `"automatic"`; what each does, and how a policy
  approval is attributed and reviewed, is specified only in
  [Manager-Agent.md → FM-REQ50](Manager-Agent.md#fm-req50-the-approval-policy-decides-which-requirements-land-approved).
- `[[areq-ledger.approval-override]]`: a list of tables with `repo`
  (optional), `path` (optional glob) and `approval` (required). The most
  specific match for a requirement's repository and spec path wins (a table with
  both beats one with `repo` only, which beats the top-level key); among equally
  specific tables, the later one.
- **Precedence**: the standard chain for `stuck-after` and
  `refresh-interval`; the server reads them from the host's layers. A zero or
  malformed value is logged naming its layer and the default applies.
- **Who may set the approval policy.** `approval` and every
  `approval-override` are honoured only from the trusted scopes (system,
  managed, user, and the workspace root's own configuration file at its
  enrolled revision), never from a repository's layer, so an agent working in
  a repository cannot raise its own approval level (FM-REQ50). An untrusted value is ignored and reported by
  `ah config --explain-security`; a malformed one is logged and `judgement`
  applies.

### `[inbox]` Section

How the inbox orders the items waiting for the user. `default-priority` is the
level of a session created without one; the other keys tune the next-item
selector that orders `GET /api/v1/inbox`. The behavior is specified in
[Inbox-Prioritization.md](Inbox-Prioritization.md#next-item-selector).

```toml
[inbox]
default-priority = "normal"     # urgent | high | normal | low
cache-boost = true              # apply the cache-warm boost
boost-threshold = 25000         # minimum stake (token equivalents) for it
local-boost-threshold = "10s"   # minimum prefill time for it on local inference
recency-window = "10m"          # a duration, or "off"
reach-margin = "auto"           # "auto" (60 s / 3 min), or a duration
notify-before = "off"           # a duration, or "off"
familiarity-window = "2h"       # how long a session stays familiar after an interaction
familiarity-dwell = "20s"       # foreground time on a session's page that counts as one
```

- `inbox.cache-boost`, `inbox.boost-threshold`, `inbox.local-boost-threshold`,
  `inbox.recency-window`, `inbox.reach-margin`, `inbox.notify-before`,
  `inbox.familiarity-window`, `inbox.familiarity-dwell`: read by
  the server that orders the inbox (the local daemon, `ah server`), at its
  start. Durations use the duration syntax of `[notifications]` (`45s`, `30m`,
  `2h`). A value the server cannot use is logged, naming the key, and the
  section's defaults apply; the server still starts. The defaults and meanings
  are in [Inbox-Prioritization.md § Configuration](Inbox-Prioritization.md#configuration).
  No CLI flag or environment variable maps to them.

- `inbox.default-priority`: one of `urgent`, `high`, `normal`, `low`. A session
  started without an explicit level gets this one; a fork or a child session
  inherits its parent's level instead.

Flag / ENV / REST mapping:

- **Flag**: `--priority <urgent|high|normal|low>` on `ah task`, `ah agent start`,
  `ah session new` and the direct launchers (`ah claude`, `ah codex`, …). It is a
  precedence-participating option, declared as `Option<SessionPriority>` with **no
  clap `default_value`**. A launch that creates no listable session record
  (`--no-record`, or `ah agent start` on its own) validates the level and warns
  that it is not stored ([CLI/session.md](CLI/session.md#ah-session-new)).
- **ENV**: `AH_PRIORITY` (e.g. `AH_PRIORITY=high`).
- **REST**: `priority` on `CreateTaskRequest`. The CLI always sends the level it
  resolved; a request without one starts at its parent session's level, or at
  `normal`. A session's level is changed afterwards with
  `PATCH /api/v1/sessions/{id}` (`ah session priority <session-id> <level>`).

**Precedence**: the standard chain — CLI flag > `AH_PRIORITY` env > repo-user >
repo > user > system. The default, `normal`, is applied after the layers merge.

**Validation**: the schema types the key as a string, so a misspelled level does
not make its file fail to load (which would silently drop every other key in it).
Instead the CLI validates every layer that sets the key, including layers a higher
one overrides, and refuses to create the session with an error that names the
layer (for example, `invalid [inbox] default-priority in the repo configuration
layer: unknown session priority 'critical'`).

### `[upgrades]` Section

What happens to running sessions when a new third-party agent executable is
installed. The behavior is specified in
[Live-Upgrades.md § Policy](Live-Upgrades.md#policy).

```toml
[upgrades]
agent-policy = "new-sessions"   # new-sessions (default) | eager; the fleet sets eager
wait-for-background = "0"       # a duration; how long an upgrade at a checkpoint
                                # waits for background work and watchers
[upgrades.agents.codex]
policy = "eager"                # per agent, overriding agent-policy
```

- `upgrades.agent-policy`, `upgrades.agents.<agent>.policy`: `new-sessions`
  leaves running sessions on their executable until they end or someone runs
  `ah upgrade <agent>`; `eager` upgrades each at its next safe checkpoint. An
  agent's own `policy` wins over `agent-policy`. Read by the daemon, which
  applies the policy, and by `ah upgrade status`, which shows it.
- `upgrades.wait-for-background`: the duration syntax of `[notifications]`;
  `0` does not wait.
- There is no runner policy: an Agent Harbor update alone never restarts an
  agent ([Live-Upgrades.md OD-14](Live-Upgrades.md#od-14-whether-an-agent-harbor-only-update-restarts-agents)).
  The section refuses unknown keys.

Flag / ENV / REST mapping: `ah upgrade apply --policy <new-sessions|eager>`
applies a policy for one run without changing the configuration. No
environment variable maps to these keys.

**Validation**: the schema types the policies and the duration as strings, as
in `[inbox]`, so a misspelled string does not make its file fail to load; it
is reported where it is read, in an error that starts with its key (for
example `upgrades.agents.grok.policy:`) and names the policies it accepts. A
value of another type (`wait-for-background = 0`, not `"0"`), or an unknown
key, fails the section. An agent name under `[upgrades.agents]` is not
checked: a misspelled one applies to no agent.

### `[supervision]` Section

Agent Session Supervision's launch, runner, recovery and key-retention keys
([Agent-Session-Supervision.md §3.2 and §3.3](Agent-Session-Supervision.md#33-runner-heartbeats-and-lifecycle-reports);
operator decision 2026-11-26: every knob of §3.3 is a configuration key; the
recovery keys are §4's supervisor cadence and SS-19's attempt limit and
backoff, operator decisions of 2026-12-09).
Each key declares its scope, as the per-key scopes require (CKS-REQ2; the
`host`, `task` and `invocation` scopes of
[Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys)).

```toml
[supervision]
launch = false                    # ah <agent> --supervised / --unsupervised; target default on Linux: true
report-spool = false
report-spool-max-bytes = 65536
report-spool-dir = "/run/user/1000/ah/spool"   # default: beside the runner manifest
heartbeat-interval = "5s"
stale-after = "15s"               # default: three heartbeat intervals
report-spool-retention = "7d"
recovery-max-attempts = 3
recovery-backoff-initial = "5s"
recovery-backoff-max = "5m"
reconcile-interval = "30s"
retain-one-off-keys = true        # hold a one-off provider key in the vault for recovery
```

| Key                                    | Type, default                              | Scope  | Flag                                            | What it does                                                                                                                                                                                                                                                                                                                 |
| -------------------------------------- | ------------------------------------------ | ------ | ----------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `supervision.launch`                   | boolean, `false` (target: `true` on Linux) | `task` | `--supervised`, `--unsupervised` (`ah <agent>`) | Launch a direct launcher's session through the daemon's supervised launch (§3.2) and view it. Read from the launch's own resolution (its working directory's layers); Linux only until M4m and M4w, refused elsewhere. The default becomes `true` on Linux once the supervised launch carries every launcher option (below). |
| `supervision.report-spool`             | boolean, `false`                           | `host` | runner: `--report-spool`                        | Whether a runner spools its reports to disk while no daemon takes them.                                                                                                                                                                                                                                                      |
| `supervision.report-spool-max-bytes`   | integer, `65536`                           | `host` | runner: `--report-spool-max-bytes`              | The spool's cap, 4096 to 16777216 bytes. One report is always kept.                                                                                                                                                                                                                                                          |
| `supervision.report-spool-dir`         | absolute path, unset                       | `host` | runner: `--report-spool-dir`                    | Where spool files live; unset, beside the runner manifest. A relative path is refused.                                                                                                                                                                                                                                       |
| `supervision.heartbeat-interval`       | duration, `5s`                             | `host` | runner: `--heartbeat-interval`                  | How often a runner sends a heartbeat, 1 s to 30 s, whole seconds.                                                                                                                                                                                                                                                            |
| `supervision.stale-after`              | duration, three intervals                  | `host` | none                                            | When a runner with no stored heartbeat is stale: at least two intervals and under 120 s, inside the salvage window. Staleness never proves a runner gone.                                                                                                                                                                    |
| `supervision.report-spool-retention`   | duration, `7d`                             | `host` | none                                            | How old an undelivered spool of a terminal session must be before rehydration removes it, 1 h to 365 d (manager decision 2026-11-26, not yet seen by the operator).                                                                                                                                                          |
| `supervision.recovery-max-attempts`    | integer, `3`                               | `host` | none                                            | How many automatic recovery attempts a session makes in a row before recovery is blocked with `automatic_attempts_exhausted` (Agent-Session-Supervision.md SS-19), 1 to 20 (bounds proposed by sup-recover; the operator approved the defaults on 2026-12-09).                                                               |
| `supervision.recovery-backoff-initial` | duration, `5s`                             | `host` | none                                            | The delay after the first failed recovery attempt, doubled after each further one, with full jitter (SS-19), 1 s to 5 min (bounds proposed by sup-recover; the operator approved the defaults on 2026-12-09).                                                                                                                |
| `supervision.recovery-backoff-max`     | duration, `5m`                             | `host` | none                                            | The cap on the recovery backoff delay, and how long a recovered execution stays live before its attempt count resets (SS-19), at least `recovery-backoff-initial` and at most 1 h (bounds proposed by sup-recover; the operator approved the defaults on 2026-12-09).                                                        |
| `supervision.reconcile-interval`       | duration, `30s`                            | `host` | none                                            | How often the daemon runs a periodic supervisor pass, besides the pass on every stored `ended` runner report (Agent-Session-Supervision.md §4), 5 s to 10 min.                                                                                                                                                               |
| `supervision.retain-one-off-keys`      | boolean, `true`                            | `host` | none                                            | The permit to hold a launch's one-off provider key in the vault for the session's recovery (Agent-Session-Supervision.md §3.1 rule 3; operator decision 2026-12-10). Off, or on a device with no vault, the launch keeps no key and warns that the session cannot recover unattended.                                        |

The `host` keys are read by the daemon, once, when it starts, from the host's
own layers (system, managed and user files), never a workspace, repository or
database layer; a change takes effect at the next daemon start. They admit no
process input of their own: the runner flags in the table are how the daemon
hands a runner the values it resolved, not a way to set them, and the runner
reads nothing else (no environment variable configures a runner). The loader
refuses a `host` key's value from the environment layer (`AH_SUPERVISION_*`
here) as from a workspace, database or repository layer (approval: pending). A value that is malformed or out of bounds is
logged by key and its default kept; a `recovery-backoff-max` below the
resolved `recovery-backoff-initial` is out of bounds. The four recovery keys
(`recovery-max-attempts`, `recovery-backoff-initial`, `recovery-backoff-max`,
`reconcile-interval`) configure the daemon's own supervisor, so no runner
receives them. The execution epoch a runner reports is
not a key: the daemon passes it as `ah agent record --execution-epoch`, from
the launch fence it consumed.

`supervision.retain-one-off-keys` is read by the daemon when it admits a
launch that carries a one-off key. An administrator switches retention off
for the host by pinning the key `false` in the system or managed file
(`enforced = ["supervision.retain-one-off-keys"]`,
[Non-overridable pins](#non-overridable-pins-generalized)); a user value
cannot then turn it back on. The key is `org-scoped`
([Organization-scoped values](#organization-scoped-values)): a launch uses
the value of its task's organization (and team), so an organization can
switch retention off for its own launches on a shared daemon or a hosted
server, and its scoped value never relaxes the host's pin. _Operator decision
2026-12-10 (boolean, default on, admin-pinnable); the `host` scope, no flag
and no environment variable follow this section's rule for `host` keys
(pending the operator's review). Operator decision 2026-12-18:
`org-scoped`._

`supervision.launch` is `task`-scoped: a workspace may turn it on for its
own launches. It changes how a launch is started, not what it may do: the
supervised launch runs under the same admission as `POST /api/v1/tasks`.

_Operator decisions 2026-12-10._ The target default of `supervision.launch`
is `true` on Linux, so `ah <agent>` is supervised unless the launch opts out.
The default stays `false` until the supervised launch carries every launcher
option and runs the session as an interactive PTY session; until an option is
carried, a supervised launch that sets it is refused, never run unmanaged
([Agent-Session-Supervision.md § 3.2](Agent-Session-Supervision.md#32-the-daemon-launches-supervised-sessions),
"Supervised by default"). Off Linux, a launch the key turns on stays refused
until M4m and M4w.
_Operator decision 2026-12-19 (a manager decision of 2026-12-10, now
operator-approved):_ `--unsupervised` turns the key off for one launch, as
`--supervised` turns it on; `--no-record` and the passthrough modes are never
supervised, whatever the key says. _Operator decision 2026-12-19:_ a launch
that gives `--supervised` with `--unsupervised`, or with an explicit unmanaged
mode, is refused before anything starts, naming both flags.

The section is not in the configuration schema's root (like `[daemon]` and
`[network]`), so its readers validate it: `ah_session_supervision::runner_settings`
for the runner keys, the daemon's supervisor for the four recovery keys, and
`ah_cli::supervised_cli_launch` for `launch`.

### `[notifications]` Section

The soft threshold after which a running command reports itself as `session.slow`
on the agent notification channel
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § "2. Progress
from sessions this agent spawned"), and the bounds on the LLM API proxy's
re-arm of an ended monitor watch
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § "Keeping the
monitor armed: proxy re-arm after expiry"), and the idle backstop's wait
(ANC-REQ7).

```toml
[notifications]
slow-threshold = "1h"                       # every command
monitor-rearm-min-interval = "5m"           # never two re-arms of one session within this
monitor-rearm-max = 200                     # re-arms per session
idle-backstop = "10s"                       # type a channel event at an idle prompt after this
idle-backstop-window = 16                   # events the idle backstop looks ahead for a message

[notifications.slow-threshold-per-command]
review = "2h"                               # a slow-by-design command raises its own
```

- `notifications.slow-threshold`: a duration (`45s`, `30m`, `2h`, `1d`; a bare
  number is seconds) applying to every command.
- `notifications.slow-threshold-per-command`: a table keyed by command name. More
  specific than the global key, so it wins against it — this is how a command that
  is slow by design raises its threshold **without disabling the signal**.
- `notifications.idle-backstop`: a duration in the same syntax, default 10
  seconds. How long a session must sit idle at its prompt, with no turn
  started, after a `session.messaged` event is appended before TUI injection
  types that event ([Agent-Notification-Channel.md](Agent-Notification-Channel.md)
  ANC-REQ7, "Every channel has an idle backstop"). `ah agent start`
  resolves it through the file layers only (it has no flag or environment
  variable) and hands it to the session's recorder, which applies it in its
  TUI-injection decision. A malformed value is reported against the layer
  that set it. `0` means no grace: the event is typed as soon as the session
  is idle at its prompt.
- `notifications.idle-backstop-window`: a whole number of events, default 16,
  at least 1. How far ahead of TUI injection's position the idle backstop
  looks for a due `session.messaged` event; it types that message together
  with the events before it, in one paste. Resolved like `idle-backstop`.
  The default keeps a paste to about 10 KB at most. A larger window is the
  operator's setting, and its paste may exceed what an agent's composer
  takes whole: compare it with the paste limits measured for each agent in
  its `3rd-Party-Agents/` file. _Approved 2026-12-11 by ZK (notif-routing q16)._

Flag / ENV mapping:

- **Flag**: `--slow-threshold <DURATION>`, a precedence-participating option
  declared as `Option<String>` with **no clap `default_value`** (a clap-supplied
  default is indistinguishable from an explicit override and would stomp on the
  file layers).
- **ENV**: `AH_SESSION_SLOW_THRESHOLD`.

**Precedence**: the standard chain — CLI flag > `AH_SESSION_SLOW_THRESHOLD` >
`notifications.slow-threshold-per-command` > `notifications.slow-threshold` >
built-in default (**1 hour**).

**Zero is refused, not honoured.** A threshold may be raised for a slow-by-design
command; it may not be zero or disabled. Silence on that channel is what tells a
supervising agent a session is healthy, and that is only true while the detector
runs — so turning it off would quietly convert "nothing to report" into "nothing
is watching". A malformed value is reported against the layer that set it rather
than silently replaced, so a typo in a repo config cannot restore the default
while the file says otherwise.

The two re-arm keys:

- `notifications.monitor-rearm-min-interval`: a duration in the same syntax
  (default **5 minutes**). The proxy never re-arms one session's monitor twice
  within it; a re-arm it holds back waits for the next request that starts a
  turn after the interval.
- `notifications.monitor-rearm-max`: a whole number (default **200**, enough
  for four days of 30-minute watches), the most re-arms one session gets.

How the two keys are resolved and checked (FM2 Spec Changes record 5, approved
2026-11-29 by the operator, relayed by fm-mgr, with the malformed-value rule
below): `monitor-rearm-max` accepts a TOML integer or a string of digits.
`ah agent start` resolves both through the standard chain (no flag or
environment variable maps them: file layers > built-in default) when it arms the
monitor bootstrap, and hands them to the proxy in the session's bootstrap spec
(`MonitorBootstrapSpec::rearm`). A malformed value follows the `slow-threshold`
rule above: it is reported against the layer that set it rather than silently
replaced, so the launch is refused with an error naming the key and that layer
(`invalid [notifications] monitor-rearm-max in the repo configuration layer: …`),
and a typo in a repo config cannot restore the default while the file says
otherwise. Every layer's value is checked, including one a higher layer
overrides, and a value of a type the schema rejects (`monitor-rearm-max = -3`),
which drops its whole layer, is refused the same way. `0` is honoured for both: an interval of `0` leaves only the other
bounds, and a maximum of `0` turns re-arm off for the session. The root key
`notifications` is shared with the boolean or string toggle that
`ah task --notifications <yes|no>` writes ([CLI/task.md](CLI/task.md)), so the
schema admits a scalar there beside this table, and a scalar leaves both re-arm
keys at their defaults.

### `[task]` Section

Task/execution behavior for `ah task`, `ah implement`, `ah plan`, etc. Backed by
`TaskConfig` (`crates/ah-core/src/task_config.rs`).

| Key                                       | Type                           | Purpose                                              |
| ----------------------------------------- | ------------------------------ | ---------------------------------------------------- |
| `task.notifications`                      | boolean                        | Enable task notifications                            |
| `task.task-editor.use-vcs-comment-string` | boolean                        | Use the repo's VCS comment string in the task editor |
| `task.task-template`                      | string (path)                  | Task template file                                   |
| `task.output-format`                      | string                         | Output format for task/agent output                  |
| `task.agent-ui-style`                     | string (alias `output-flavor`) | Agent UI rendering style                             |
| `task.record-output`                      | boolean                        | Record agent output                                  |
| `task.task-executor`                      | string                         | Execution engine selector                            |
| `task.nodejs-interpreter`                 | string (path)                  | Node.js interpreter for JS tooling                   |

`output-format` / `agent-ui-style` also exist on the TUI root (`[general]`); the
task-scoped values apply to task commands.

### Logging keys

Beyond `log-level`, logging is configured by `LoggingConfig`
(`crates/ah-logging/src/logging_config.rs`):

| Key          | Type   | Purpose                                                |
| ------------ | ------ | ------------------------------------------------------ |
| `log-format` | enum   | Log output format                                      |
| `log-dir`    | path   | Directory for log files (host path, resolved per-host) |
| `log-file`   | string | Log file name (joined under `log-dir`)                 |

### `[project-materializers.<id>]` Sections

Registered [project materializers](Workspace-Repositories.md#project-materializer-protocol):
executables that map a workspace's project selection to a pinned repository
layout (`ProjectMaterializerEntry`, `crates/ah-config-types/src/project_materializers.rs`).

```toml
[project-materializers.monorepo-tool]
argv = ["/opt/monorepo-tool/bin/materializer", "--quiet"]  # run directly, never through a shell
protocol-version = 1
required-capabilities = ["network.fetch"]
config = { membership-path = "workspace/projects.toml" }  # validated against the schema `describe` publishes
```

| Key                     | Type        | Purpose                                                                                               |
| ----------------------- | ----------- | ----------------------------------------------------------------------------------------------------- |
| `argv`                  | array (≥ 1) | Executable (absolute path or name on `PATH`) and leading arguments, passed verbatim as argv           |
| `protocol-version`      | integer     | Protocol version the executable speaks; only `1` exists, others are refused with a typed error        |
| `required-capabilities` | array       | Capabilities it may need (`network.fetch`, `credentials.repository`, `git.submodules`, `build-hooks`) |
| `config`                | table       | Sent with every request                                                                               |

Registering a descriptor lets `ah` start a process, so which layers may set an
entry, and which of its keys, is restricted as
[Project materializer protocol](Workspace-Repositories.md#project-materializer-protocol)
("Trusted configuration") states; `ah workspace materialize` reports an entry it
did not register with the offending scopes.
`plain-git`, the plain Git adapter `ah` serves itself, is built in; a trusted
entry with that ID replaces it. Extensions contribute materializers through
`[[project_materializers]]` parts ([Extensions](Extensions.md)).

### `[execution-profiles.<name>]` Sections

Shared [execution profiles](Execution-Profiles.md): how one run executes —
workspace, projects and repositories, sandbox profile, agent and model,
capabilities, credential references, network, executor requirements, budget,
`max-runtime` and delivery (`ExecutionProfileBody`,
`crates/ah-config-types/src/execution_profiles.rs`).

```toml
[execution-profiles.issue-triage]
workspace = "product-workspace"          # name within the team, or the ws_ identity
projects = ["frontend"]
repositories = ["frontend", "shared"]    # grant: intersected across layers
sandbox-profile = "restricted-container"
agent = "claude"
model = "sonnet"
capabilities = ["issues.read", "issues.comment"]
credential-refs = ["issue-tracker-bot"]
budget = { unit = "usd", total = 5.0 }
max-runtime = "30m"
```

The full field list, each field's merge rule (grants intersected, limits
narrowed, executor requirements accumulated, the rest replaced) and the
capability vocabulary are in
[Execution Profiles § Implemented](Execution-Profiles.md#profile-schema). A
profile is merged field by field across every layer that defines it,
including the `execution-profiles` fragment of the database layers. There is
no `concurrency` key: overlap is owned by whatever starts the run, and a
profile that sets one fails its layer's validation. `ah execution-profile
preview` shows the resolved fields and the layer each came from.

### `[repositories]` Section

Multi-repository discovery/catalog configuration
(`RepositoriesConfig`, `crates/ah-config-types/src/repositories.rs`).

| Key                                 | Type  | Purpose                             | Default  |
| ----------------------------------- | ----- | ----------------------------------- | -------- |
| `repositories.cache-ttl-seconds`    | u64   | Repo-metadata cache TTL             | 300      |
| `repositories.max-cached-repos`     | usize | Max repos cached in memory          | 10000    |
| `repositories.max-cached-vcs-repos` | usize | Max `VcsRepo` instances cached      | 100      |
| `repositories.local`                | table | Local FS discovery provider (below) | enabled  |
| `repositories.github`               | table | GitHub provider (below)             | disabled |
| `repositories.gitlab`               | table | GitLab provider (below)             | disabled |

`[repositories.local]`: `enabled` (bool, true), `scan-paths` (array; supports `~`
and env-var expansion), `max-depth` (usize, 3), `exclude-patterns` (array; default
`node_modules,target,build,dist,.git,.hg,.bzr`), `follow-symlinks` (bool, false),
`scan-on-startup` (bool, true), `scan-interval-seconds` (u64, 3600).

`[repositories.github]`: `enabled` (false), `token` (string), `include-user-repos`
(true), `include-org-repos` (true), `include-starred` (false), `organizations`
(array), `visibility` (`all`|`public`|`private`, `all`), `timeout-seconds` (30).

`[repositories.gitlab]`: `enabled` (false), `url` (`https://gitlab.com`), `token`,
`include-user-projects` (true), `include-group-projects` (true), `include-starred`
(false), `groups` (array), `visibility`
(`all`|`public`|`private`|`internal`, `all`), `timeout-seconds` (30).

### `[repository-fetcher]` Section

✓ Implemented (RSF-M1 stage 4). The [repository state fetcher](Repository-State-Fetcher.md)
of the daemon and of a server (`RepositoryFetcherConfig` in `ah-config-types`).
Every key is
[security-critical](#security-critical-keys-and-the-monotonic-policy-floor)
with the `TrustedScopesOnly` rule. Every key is `host` scope
([Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys)), process input
not admitted, and `exclude` is `host-narrowable` (a workspace or repository
may add exclusions for its own tasks once per-task narrowing is resolved);
`enabled` and `exclude` are `org-scoped`. The daemon is a machine-wide
background job, not a per-workspace process. (approval: pending: this
paragraph states the scope in place of the section's own layer list.) A
malformed or out-of-range value in those files turns the daemon's fetcher off
(logged with the key; `ah workspace repos` shows the model as not being
refreshed) and the rest of the daemon runs; so does one of those files that
does not load at all, which the loader would otherwise drop whole, its
`exclude` with it. The REST server reads the same
section from its own TOML file (`deny_unknown_fields`, as
[`[workspace-feed]`](#workspace-feed-section-server)) and refuses to start
when an entry is malformed or out of range.

| Key                                         | Type                            | Purpose                                                                                                                                             | Default                               |
| ------------------------------------------- | ------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------- |
| `repository-fetcher.enabled`                | bool                            | Background fetching. Off: no rounds; the model keeps its last state, marked as not being refreshed                                                  | `true`                                |
| `repository-fetcher.interval`               | duration                        | Round interval of an active remote                                                                                                                  | `5m` (daemon), `1m` (server)          |
| `repository-fetcher.dormant-interval`       | duration                        | Round interval of a dormant remote                                                                                                                  | `1h`                                  |
| `repository-fetcher.active-window`          | duration                        | How recently a checkout must have been used for its remotes to be active                                                                            | `7d`                                  |
| `repository-fetcher.max-concurrent`         | integer ≥ 1                     | Rounds at once                                                                                                                                      | `4`                                   |
| `repository-fetcher.max-per-host`           | integer ≥ 1                     | Rounds at once against one host                                                                                                                     | `2`                                   |
| `repository-fetcher.probe-timeout`          | duration                        | Kill a probe after this; also the longest wait for a Reprobuild pool's lock                                                                         | `60s`                                 |
| `repository-fetcher.fetch-timeout`          | duration                        | Kill a fetch after this                                                                                                                             | `10m`                                 |
| `repository-fetcher.max-backoff`            | duration                        | Longest wait after failures                                                                                                                         | `1h`                                  |
| `repository-fetcher.filter`                 | `blob:none` \| `none`           | Partial-clone filter of daemon-owned mirrors                                                                                                        | `blob:none` (daemon), `none` (server) |
| `repository-fetcher.exclude`                | array of globs                  | Remotes (canonical form, e.g. `github.com/org/*`) or local paths never fetched                                                                      | `[]`                                  |
| `repository-fetcher.mirror-retention`       | duration                        | Delete a daemon-owned mirror (or, in a Reprobuild pool, the fetcher's own refs) whose remote has been out of the set this long                      | `30d`                                 |
| `repository-fetcher.mirror-location`        | `daemon` \| `reprobuild-clones` | Where remotes are fetched: daemon-owned bare mirrors, or the user's existing Reprobuild clone caches (daemon-owned mirrors for remotes without one) | `daemon`                              |
| `repository-fetcher.reprobuild-clones-root` | path                            | The `…/reprobuild/clones` directory for `reprobuild-clones`                                                                                         | Reprobuild's cache-root resolution    |

```toml
[repository-fetcher]
interval = "5m"
dormant-interval = "1h"
exclude = ["github.com/some-org/*", "~/scratch/**"]
mirror-location = "reprobuild-clones"
```

- Durations use the duration-string form [`[starting-point]`](#starting-point-section)
  uses (`15m`, `1h`, `7d`; a bare number is seconds) and are written as
  strings (`interval = 300` is refused). Every duration must be positive,
  `max-concurrent` and `max-per-host` at least 1, every `exclude` entry a
  non-empty glob that compiles, and `reprobuild-clones-root` an absolute path.
- A key the section does not set keeps the reader's built-in default: the
  daemon's (5 minutes, blob-less mirrors) on a device daemon, a server's
  (one minute, full mirrors) on `ah-rest-server` and `ah server start`.
- Background fetching on by default, with the 5-minute and hourly intervals,
  is the operator's decision of 2026-11-19. Each round is an authenticated
  access to the remote that the forge logs and counts against its rate
  limits; `enabled` and `exclude` are how a user limits that.
- `mirror-location = "reprobuild-clones"` never prunes, repacks or
  garbage-collects a Reprobuild clone cache and moves no ref but the
  fetcher's own; the rules are in
  [Repository-State-Fetcher.md § Reprobuild clone-cache mode](Repository-State-Fetcher.md#reprobuild-clone-cache-mode).
  Unset, `reprobuild-clones-root` is resolved as Reprobuild resolves it from
  the daemon's environment (`REPRO_WORKSPACE_CLONES`, then
  `$XDG_CACHE_HOME/reprobuild/clones`, then `%LOCALAPPDATA%\reprobuild\clones`
  on Windows, then `~/.cache/reprobuild/clones`). A multi-tenant server
  refuses to start with `reprobuild-clones`, checked when its TOML file is
  loaded and again at boot.
- On the server, `interval` replaced the workspace feed's
  `ServerConfig::workspace_feed_sweep_interval` (RSF-M2; amended in RSF-M2,
  _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._): the feed's commit producer, a consumer
  of the fetcher, records at once, on each change notification of the
  fetcher and every `interval`. With `enabled = false` it records no commits,
  since nothing else fetches.
- On a multi-tenant server (amended in RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._) the fetcher runs in its `NetworkOnly` mode with full mirrors
  whatever `filter` says, and fetches a tenant's private repository only with
  the credential reference its membership names
  ([Repository-State-Fetcher.md § Credentials](Repository-State-Fetcher.md#credentials));
  `[workspace-feed] fetch-allow` admits its non-global destinations.

### `[badges]` Section

☐ Badge milestone M6 (operator decision 2026-11-24, D7: make the periodic merge
detector's cadence and lookback configurable; relayed by fm-mgr. The section
name, the key names, the bounds and the readers below: approved 2026-11-26 by operator, relayed by fm-mgr). The
daemon-wide settings of the
[periodic git merge detector](Public-Telemetry-Badges.md) (`DetectorSettings`
in `ah-rest-server`; `BadgesConfig` in `ah-config-types`).

The section is `[badges]` rather than a part of `[repository-fetcher]` because
the detector is a consumer of the fetcher, not the fetcher: the fetcher's
section is shared with the REST server's TOML file under
`deny_unknown_fields` and describes fetching alone, and the badge's other
settings are per user (`TelemetryBadgeConfig`, stored in the database), so
they have no TOML section to extend. `[badges]` holds only keys of the
machine's own badge work.

Both keys are `host` scope
([Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys)), process input
not admitted: the detector is one per daemon and watches the requests of
every workspace on the machine. Both keys are also
[security-critical](#security-critical-keys-and-the-monotonic-policy-floor)
with the `TrustedScopesOnly` rule, so `ah config --explain-security` lists
them, with their scope and every refused value. (approval: pending: this
paragraph states the scope in place of the section's own layer list.)

| Key                              | Type     | Purpose                                                                                                                                                                           | Default |
| -------------------------------- | -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- |
| `badges.merge-detector-interval` | duration | How often the detector folds its candidates again, runs a full pass and retries undelivered observations. A fetch that moves a watched remote is judged at once, whatever this is | `1m`    |
| `badges.merge-detector-lookback` | duration | The oldest request the detector watches, by when a session first opened it                                                                                                        | `90d`   |

```toml
[badges]
merge-detector-interval = "5m"
merge-detector-lookback = "30d"
```

- Durations use the duration-string form of
  [`[repository-fetcher]`](#repository-fetcher-section) (`15m`, `1h`, `7d`; a
  bare number is seconds) and are written as strings.
- `merge-detector-interval` is at least `10s`: each pass reads the request
  events of every badge owner on the machine and the fetcher's tables, and a
  shorter cadence would keep the database busy for no gain, since a
  fetcher round (the only thing that can show a merge) triggers a judgment
  of its own.
- `merge-detector-lookback` is positive and at most `90d`, the badge's longest
  window: a request opened earlier counts in no window, so watching it longer
  would change no badge while keeping its head and the fetcher's interest in
  its remote.
- **Readers.** The device daemon (`ah daemon serve`) and `ah server start`
  each read the section from their own host configuration as above; both
  default to `1m` and `90d` (there is no per-process default, unlike the
  fetcher's interval). The standalone `ah-rest-server` reads a `[badges]`
  table from its own TOML file (unknown keys refused). A multi-tenant
  server runs no detector and ignores the section.
- **Refusal.** A malformed or out-of-range value in the files the daemon reads
  (or one of those files that does not load at all) turns the periodic
  detector off, logged with the key or the file, and the rest of the daemon
  (the fetcher included) runs: running on the defaults would watch requests
  the user chose not to, or at a cadence they turned down. A session's
  finalization still observes merges (M3). The standalone `ah-rest-server`
  refuses to start, as for `[repository-fetcher]`.

### `[vcs-activity-metrics]` Section

◐ VAM-M1, VAM-M2, VAM-M3 and VAM-M4 (the keys below; the VAM-M2 keys were
added in VAM-M2, the `authors` tables in VAM-M3 and the `forge-import-*` keys
in VAM-M4, approved 2026-11-29 by operator, relayed by fm-mgr). The settings of the
[VCS activity metrics](VCS-Activity-Metrics.md#configuration) consumer:
per-author commits and lines counted from the repository state fetcher's
mirrors (`EngineSettings` in `ah-vcs-activity`;
`VcsActivityMetricsConfig` in `ah-config-types`). Counting is off by
default, and so is export (decided 2026-11-26, VCS-Activity-Metrics Q10).

Every key is `host` scope
([Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys)), process input
not admitted: the daemon computes one set of counts for the whole host, so no
workspace or repository file may switch counting on or widen what it counts.
Every key is also
[security-critical](#security-critical-keys-and-the-monotonic-policy-floor)
with the `TrustedScopesOnly` rule. (approval: pending: this paragraph states
the scope in place of the section's own layer list.)

| Key                                                   | Type                         | Purpose                                                                                                                                         | Default  |
| ----------------------------------------------------- | ---------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- | -------- |
| `vcs-activity-metrics.enabled`                        | bool                         | Count at all, the local `ah vcs-activity` report included                                                                                       | `false`  |
| `vcs-activity-metrics.include-repos`                  | array of globs               | Repositories counted, by canonical form (`github.com/org/*`)                                                                                    | `["**"]` |
| `vcs-activity-metrics.exclude-repos`                  | array of globs               | Repositories never counted                                                                                                                      | `[]`     |
| `vcs-activity-metrics.max-commits-per-pass`           | integer                      | Commits a pass reads (1 to 100000); the rest are counted as backlog and read by the next passes                                                 | `2000`   |
| `vcs-activity-metrics.min-pass-interval`              | duration                     | Least time between two passes (at least `10s`)                                                                                                  | `5m`     |
| `vcs-activity-metrics.export`                         | array of `otlp`              | Surfaces the series go to: `otlp`, the daemon's `[telemetry.otel]` exporter (`prometheus` refused until the daemon's Prometheus surface exists) | `[]`     |
| `vcs-activity-metrics.refresh-interval`               | duration                     | How often unchanged exported series are recorded again (at least `5s`, below `5m`)                                                              | `60s`    |
| `vcs-activity-metrics.max-series`                     | integer                      | Per-author series exported (at least 1); past it whole `(repo, author)` pairs are dropped, least active first                                   | `20000`  |
| `vcs-activity-metrics.unresolved-authors`             | `email` \| `other` \| `drop` | Label of an author no registry entry names                                                                                                      | `email`  |
| `vcs-activity-metrics.include-authors`                | array of globs               | Author labels exported (`*` matches any character, `/` included)                                                                                | `["*"]`  |
| `vcs-activity-metrics.exclude-authors`                | array of globs               | Author labels never exported; their changes are still deduplicated against                                                                      | `[]`     |
| `vcs-activity-metrics.authors.<key>`                  | table                        | An author of the registry's configuration source (below); `<key>` is its `author` label                                                         | none     |
| `vcs-activity-metrics.forge-import`                   | bool                         | The forge import (VAM-M4): accounts, public signing keys and the token's verified emails from GitHub and GitLab; only with `enabled = true`     | `false`  |
| `vcs-activity-metrics.forge-import-max-requests`      | integer                      | Requests one import run sends each forge (1 to 5000); the forge's rate-limit headers stop it sooner                                             | `100`    |
| `vcs-activity-metrics.forge-import-github-api-url`    | URL                          | GitHub REST API base URL (`https://`, or `http://` to a loopback host only; no user info, query or fragment)                                    | GitHub's |
| `vcs-activity-metrics.forge-import-github-token-env`  | environment variable name    | The variable holding the GitHub import token (a reference, never the token); none: unauthenticated                                              | none     |
| `vcs-activity-metrics.forge-import-github-token-file` | absolute or `~/` path        | The file holding the GitHub import token; at most one of `-token-env` and `-token-file`                                                         | none     |
| `vcs-activity-metrics.forge-import-gitlab-api-url`    | URL                          | GitLab REST API base URL (as for GitHub)                                                                                                        | GitLab's |
| `vcs-activity-metrics.forge-import-gitlab-token-env`  | environment variable name    | The variable holding the GitLab import token                                                                                                    | none     |
| `vcs-activity-metrics.forge-import-gitlab-token-file` | absolute or `~/` path        | The file holding the GitLab import token                                                                                                        | none     |

```toml
[vcs-activity-metrics]
enabled = true
export = ["otlp"]
exclude-repos = ["github.com/some-client/*"]
unresolved-authors = "other"

[vcs-activity-metrics.authors.zahary]
display-name = "Zahary"
emails = ["zahary@example.com", "12345+zah@users.noreply.github.com"]
ssh-keys = ["SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM"]
openpgp-keys = ["98495F57B1A58A5CEECCCA7379382D0B41C919BA"]
forge-accounts = ["github:12345"]
```

- **Authors** (VAM-M3, added in VAM-M3, approved 2026-11-29 by operator, relayed by fm-mgr). Each
  `[vcs-activity-metrics.authors.<key>]` table declares one author of the
  [registry](VCS-Activity-Metrics.md#the-registry)'s configuration source,
  which wins every conflict with the registry's other sources (the user's own
  global `user.email` and `user.signingkey`, `ah vcs-activity authors`, the
  forge import). `<key>` is 1 to 64 characters of `[a-z0-9._-]`. Its fields,
  each optional: `display-name` (1 to 128 printable characters, never
  exported), `emails` (matched trimmed and without regard to case, after the
  repository's `.mailmap`), `openpgp-keys` (a 40- or 64-hex fingerprint or a
  16-hex key id, with or without `0x` and spaces; an 8-hex short id is
  refused), `ssh-keys` (`SHA256:` fingerprints as `ssh-keygen -l` prints them)
  and `forge-accounts` (`github:<id>`, `gitlab:<id>` for gitlab.com, or
  `gitlab:<host>:<id>`). A malformed value, an unknown field, an invalid key,
  or a feature two configured authors both name (an OpenPGP key by its key id)
  is refused with the key that names it. The tables are one templated
  `TrustedScopesOnly` key, `vcs-activity-metrics.authors.*`: a repository or
  workspace file can neither add an author nor claim a feature. Layers merge
  author by author: the user's `authors.<key>` table replaces the system
  file's table of the same key whole, and the system file's other authors
  stand.
- **Forge import** (VAM-M4, amended in VAM-M4, approved 2026-11-29 by operator, relayed by fm-mgr). `forge-import = true` turns on the
  [forge import](VCS-Activity-Metrics.md#forge-import-vam-m4), which takes
  effect only with `enabled = true`. A forge's token is named by reference
  only, as `[telemetry.otel]` names its credentials:
  `forge-import-<forge>-token-env` (a variable of the daemon's environment)
  or `forge-import-<forge>-token-file` (an absolute or `~/` path), not both; a
  higher layer that sets either replaces the lower layer's reference whole.
  An inline token key (`forge-import-github-token`) is refused as unknown,
  and an error never repeats a refused value. The token is read at each run;
  one that cannot be read stops that forge's run (logged) rather than running
  it unauthenticated. The API URL keys exist for a proxy and for tests; the
  forges are github.com and gitlab.com, by the host of the repository's
  canonical form. Every `forge-import-*` key is `TrustedScopesOnly`. A
  multi-tenant server refuses `forge-import = true`.

  ```toml
  [vcs-activity-metrics]
  enabled = true
  forge-import = true
  forge-import-github-token-file = "~/.config/agent-harbor/github-import-token"
  ```

- Repository globs use the repository state fetcher's syntax: `*`, `?` and
  `[…]` never match a `/`; `**` matches any number of path components. Author
  globs match the label, and their `*` matches any character. A malformed or
  empty pattern is refused, not dropped: a dropped exclusion would count or
  export what the user excluded.
- **Export.** With `export = ["otlp"]` the series go through the daemon's own
  exporter, from the host's `[telemetry.otel]` table; with no such exporter
  nothing leaves the machine (logged).
- **Readers.** The device daemon and `ah server start` read the section from
  their host configuration as above; the standalone `ah-rest-server` reads a
  `[vcs-activity-metrics]` table from its own TOML file (unknown keys
  refused). A multi-tenant server refuses to start with `enabled = true` or
  `forge-import = true` (in its TOML file and at boot), as it refuses `mirror-location =
"reprobuild-clones"`.
- **Refusal.** A malformed or out-of-range value in the files the daemon
  reads (or one of those files that does not load at all) turns the consumer
  off, logged with the key or the file, and the rest of the daemon runs. The
  standalone `ah-rest-server` refuses to start.

### Repository LLM Provider/Account Policy and Credential Switching

✓ Implemented by `RAR2` (schema, policy floor and resolver). Per-repository LLM
provider and account governance lives under `[repo.llm-policy]` (and per-repository
entries `[repositories.<id>.llm-policy]` in the workspace's configured
`membership-path` such as `workspace/projects.toml`, or in `.agents/workspace.toml`),
declarative account-routing rules under `[credentials.routing]` /
`[[credentials.routing.rules]]`, the Manager pre-reduction triage policy under
`[manager_agent.llm-policy]`, and the rate/usage-limit wait-out knob under
`[credentials.switching]`. See
[Credentials Management → Repository-Scoped Provider and Account Routing & Restrictions](Credentials-Management.md#repository-scoped-provider-and-account-routing--restrictions-)
and
[Credentials Management → Configurable 5-Hour Session Limit Wait-Out Before Switching](Credentials-Management.md#configurable-5-hour-session-limit-wait-out-before-switching-).

```toml
# In <repo>/.agents/config.toml, <repo>/.agents/config.user.toml, or DB repo scope:
[repo.llm-policy]
# Note: classification, organization, and tags are honored for routing-rule matching
# ONLY when declared in trusted layers (System, DB Org, DB Team, User, DB Workspace,
# DB Repo, or an enrolled workspace manifest). Untrusted in-tree .agents/config.toml
# may only narrow allowed-providers and allowed-accounts.
classification    = "proprietary"             # open-source | personal | proprietary
organization      = "company-a"               # optional owner/org slug
tags              = ["hipaa", "client-a"]     # optional tags matched by routing rules
allowed-providers = ["anthropic", "openai"]   # providers allowed to see this repo's code
allowed-accounts  = ["company-a-work"]        # accounts allowed to see this repo's code

# In user, workspace, DB team, DB org, or system config:
[credentials.routing]
default-unmatched-policy = "allow"            # allow (default) | deny (strict enterprise)

[[credentials.routing.rules]]
name               = "personal-projects"
match              = { classification = ["personal", "open-source"] }
allowed-providers  = ["anthropic", "openai", "google", "xai"]
allowed-accounts   = ["personal"]
preferred-accounts = ["personal"]

[[credentials.routing.rules]]
name               = "company-a-projects"
match              = { organization = "company-a", remote-glob = "*github.com[:/]company-a/*" }
allowed-providers  = ["anthropic", "openai"]
allowed-accounts   = ["company-a-work", "company-a-backup"]
preferred-accounts = ["company-a-work"]

[manager_agent.llm-policy]
# Optional dedicated policy for Manager manifest-only workspace triage when the full
# unreduced workspace spans disjoint company policies (see Manager-Agent.md):
triage-mode      = "manifest-only"            # intersection (default) | manifest-only
allowed-providers = ["anthropic", "openai"]
allowed-accounts  = ["personal"]

[credentials.switching]
# Wait out a rate/usage limit (whether a 5-hour session limit or a weekly limit)
# up to N minutes before switching the session's associated account. If the limit
# reset time is more than N minutes away, switch to an alternate account allowed by
# the session's governed repository set.
wait-out-session-limit-up-to = "15m"
# Remote LLM proxy host only (decision Q95): provider 401s must keep coming this
# long, at least this many of them, before the account is marked unhealthy and
# sessions move off it. A single 401 never marks an account.
auth-failure-persists-for = "3m"
auth-failure-min-count = 2
# Remote LLM proxy host only (RLP-REQ7): how often an account its provider refuses
# because its organization does not allow the subscription login is re-checked
# with one minimal request (at most one output token), until its access returns.
# The re-check that finds it served spends that request of the account's quota.
organization-refusal-recheck-interval = "1h"

[credentials.selection]
# Hard cap on the live sessions one account serves under SelectionStrategy::Auto.
# The remote LLM proxy host applies it across every device's capture sessions.
max-concurrent-per-account = 2

[credentials.interventions]
# Where the proxies may change an agent's credential or identity (ACS-REQ1).
# The first three keys are read by the remote LLM proxy host; an unset key keeps
# today's behaviour.
substitution = "unrestricted"    # unrestricted | recorded (only versions with a study or blessing)
borrowed-logins = true           # OpenCode and Goose on held Codex and grok logins
answer-auth = true               # answer the agent's own auth requests for held/served logins
# The device (planned, ACS-M2): the local base-URL proxy's cloaking, off by default.
cloaking = "off"                 # off | on
cloaking-risk-acknowledged = false
```

- **Types.** `ah_config_types::repo::RepoLlmPolicyConfig` (`[repo.llm-policy]`, also the
  membership-file entry `ah_git_materializer::membership::RepositoryEntry::llm_policy`
  and the workspace-layer entry read by
  `ah_config_types::llm_policy::workspace_repository_llm_policy`);
  `ah_config_types::llm_policy::{CredentialRoutingConfig, CredentialRoutingRule,
RoutingRuleMatch, DefaultUnmatchedPolicy}` (`[credentials.routing]`, carried by
  `credential_storage::CredentialsConfig::routing`); `ManagerAgentConfig` /
  `ManagerLlmPolicyConfig` / `TriageMode` (`[manager_agent.llm-policy]`, the
  `manager_agent` field of `config_core::SchemaRoot`; the rest of `[manager_agent]` stays
  untyped for the Manager loop driver); `CredentialSwitchingConfig` /
  `WaitOutThreshold` (`[credentials.switching]`, carried by
  `CredentialsConfig::switching`); `CredentialSelectionConfig`
  (`[credentials.selection]`, carried by `CredentialsConfig::selection`).
  `[repo.llm-policy]` is in the checked-in
  `specs/config.schema.expected.json`. Every table rejects unknown keys. Provider,
  account, classification and tag values are plain strings rather than closed enums:
  an unknown spelling matches nothing and so narrows to nothing, whereas a closed enum
  would make the whole layer fail to load and contribute no narrowing at all.
- **`max-concurrent-per-account`** (`[credentials.selection]`, a positive integer,
  default 2) is the hard per-account cap of `SelectionStrategy::Auto`
  (`PolicyWeights::max_concurrent_per_account`). The remote LLM proxy reads it from
  the configuration file given to `serve-remote --credentials-config`, together with
  that file's `[credentials.switching]` threshold, and applies both to every device's
  capture sessions
  ([Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)).
  The local launcher applies the same cap: it reads `[credentials.selection]` from
  the resolved configuration of the launch (`ah_cli::agent::credential_selection::configured_selection`)
  and builds its weights through the same library function as the proxy host
  (`PolicyWeights::with_configured_cap`), so one configuration places a launch in
  the same account at both sites (`MAS-CON1`, `MAS-INV7`). A cap of 0 is read as 1.
  A `[credentials.selection]` table that does not parse is reported by name only
  and read as the defaults (cap 2) at both sites.
- **`[credentials.selection.overdue-boost]`** (`ah_config_types::llm_policy::OverdueBoostConfig`,
  resolved by `ah_credentials::OverdueBoostSettings`; `MAS-REQ7`,
  [Credentials-Management.md § Expiry-weighted ordering](Credentials-Management.md))
  sets the exponential overdue boost of the scored selection. Under
  `agents.<agent>` (the agent's name, such as `claude`): `target` (`N`, a duration:
  how far into the weekly window the account should be depleted; default 2 days),
  `time-constant` (`τ`, a duration above zero; default **0.5 days**, chosen by the
  operator on 2026-11-17) and `scale` (`B`, finite and positive; default the
  dominant scale, and a `B` below the other score terms' spread is raised to just
  above it so the boost still dominates). Under `accounts."<agent>:<name>"`:
  `target` (`N` for that one account; its agent's `τ` and `B` still apply). A key
  that names no agent or no `<agent>:<name>`, a `time-constant` of zero and a key
  set twice are unusable. The proxy host and the local launcher read the same table
  through the same library (`MAS-INV7`): an unusable table keeps the defaults at the
  proxy host (a warning names the key) and refuses the launch at the local launcher,
  naming the key.
  **Deploy order.** Every table rejects unknown keys, so a proxy build that predates
  this table rejects `overdue-boost` as an unknown field and drops the whole
  `[credentials.selection]` table, including `max-concurrent-per-account`, falling
  back to a cap of 2. The table must not reach a machine before the proxy build that
  understands it.
- **`wait-out-session-limit-up-to`** accepts integer minutes (`15`) or a duration string
  of `h`/`m`/`s` groups in that order (`"15m"`, `"1h30m"`, `"90s"`, `"0m"`); negative
  values and malformed strings are schema/deserialization errors. Its default is
  **15 minutes**. A launch resolves it as `--wait-out-session-limit-up-to <DURATION>`
  (declared `Option<String>` with no clap `default_value`, on `ah agent start` and the
  agent launchers / `ah session new` through the shared launch flags), then
  `AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO` (mapped explicitly: the generic `AH_*`
  overlay cannot address the nested `credentials.switching` table), then the merged
  configuration layers, then the default
  (`ah_cli::agent::wait_out::resolve_wait_out_threshold`); a malformed flag or variable
  fails the launch naming its origin. The resolved value reaches the LLM API proxy's
  automated credential switcher in `/prepare-session` (`RAR5`).
- **`[credentials.interventions]`** (`ah_config_types::llm_policy::CredentialInterventionsConfig`)
  is specified in
  [3rd-Party-Agents/Credential-Switching.md § Configuration flags (ACS-M2)](3rd-Party-Agents/Credential-Switching.md#configuration-flags-acs-m2).
  The remote LLM proxy reads `substitution`, `borrowed-logins` and `answer-auth` from
  the file given to `serve-remote --credentials-config`, at every capture session and
  request, so an edit applies to open tunnels without a restart. A file it cannot
  read or parse, or a table that does not parse (an unknown key, a misspelt value), is
  read as the strictest setting: `recorded`, no borrowed logins, no auth answers.
  `cloaking` and `cloaking-risk-acknowledged` are read by no component yet.
- **`auth-failure-persists-for`** and **`auth-failure-min-count`**
  (`[credentials.switching]`) are read by the remote LLM proxy host only, from the
  configuration file given to `serve-remote --credentials-config`, like the cap and the
  threshold above (decision Q95,
  [Remote-LLM-Proxy-Account-Selection.md § Account health](Remote-LLM-Proxy-Account-Selection.md#account-health)).
  The window takes the `wait-out-session-limit-up-to` syntax, default **3 minutes**,
  clamped to 30 s - 1 h; the count defaults to **2**, and a smaller value counts as 2,
  so one `401` alone never marks an account.
- **`organization-refusal-recheck-interval`** (`[credentials.switching]`) is read by
  the remote LLM proxy host only, from the same file, and re-read like the keys above
  (RLP-REQ7,
  [Remote-LLM-Proxy-Account-Selection.md § Tracking a refusal to its resolution](Remote-LLM-Proxy-Account-Selection.md#tracking-a-refusal-to-its-resolution)).
  It takes the `wait-out-session-limit-up-to` syntax, defaults to **1 hour** and is
  clamped to 10 minutes - 24 hours: the first re-check of an account its organization
  refuses comes this long after the refusal, then one per interval. The interval of a
  check already scheduled applies from the next check on.
- **Enforcement.** The policy above is enforced at session admission
  (`resolve_contract`), launch credential selection, `ah review`, ask-expert and the
  proxy session a launch prepares (provider check, static alternates, dynamic reload
  confined to the permitted accounts) since `RAR3`, and in the proxy's runtime
  switching — wait-out versus switch, alternates ranked by `preferred-accounts`, the
  session's durable `associated_account` re-bound on a switch — since `RAR5`.
- **Routing-rule `match` keys** (`repo-id`, `remote-glob`, `remote-regex`,
  `organization`, `path-glob`, `classification`, `tags`) are ANDed; a list value matches
  when any element does (for `tags`, when the repository carries any listed tag). An empty
  `match` table matches every repository. In `remote-glob` / `path-glob`, `*` matches any
  run of characters including `/`, `?` one character, `[...]` a class (`[!...]`
  negated). `organization` compares case-insensitively and falls back to the owner
  segment of the normalized `origin` remote when no trusted scope declares one. A rule
  whose glob or regex does not compile fails admission closed rather than being treated as
  a non-match (a non-match could let a later, more permissive rule apply).
- **Monotonic security-critical narrowing and pins**: `repo.llm-policy.allowed-providers`
  and `repo.llm-policy.allowed-accounts` are security-critical data-governance keys
  (`SecurityCriticalKey::RepoLlmPolicyAllowedProviders` and
  `SecurityCriticalKey::RepoLlmPolicyAllowedAccounts` in
  `crates/ah-config-types/src/policy_floor.rs`) with the `Monotonicity::Intersection`
  lattice: the effective set is the intersection of every scope that names the key
  (omitted means unrestricted at that layer), so trusted layers narrow each other and an
  untrusted layer (`repo`, `repo-user`, an unenrolled `workspace.toml`) can only narrow.
  Entries an untrusted layer lists outside the trusted layers' intersection are rejected
  and reported as a policy-floor violation (`Constraint::WideningRejected`, naming the key,
  the scope and the rejected entries) by `ah config <key> --explain` and
  `ah config --explain-security`; they never reach the effective set. For
  `allowed-accounts`, an agent-qualified token (`claude:company-a`) is inside a set that
  holds the bare label `company-a`, not the other way round. The routing attributes
  `repo.llm-policy.classification`, `organization` and `tags` are security-critical with the
  `Monotonicity::TrustedScopesOnly` lattice: a value from an untrusted scope is ignored
  (`Constraint::UntrustedValueIgnored`) and the strongest trusted value stands, so a
  repository cannot select a more permissive routing rule by classifying itself. Any layer
  may pin these keys (and `credentials.routing.rules`) with `enforced`; a pinned key is
  masked out of every higher layer, narrowing included, and the dropped override is shown
  by `--explain`.
- **Routing layers.** `[[credentials.routing.rules]]` are honoured only from trusted layers
  (system, DB org/team, user, an enrolled workspace file, DB workspace/repo); a routing
  table in an untrusted layer is ignored and reported. Within one layer the first matching
  rule wins; the sets chosen in different layers, and the repository's own
  `[repo.llm-policy]`, intersect. `default-unmatched-policy` resolves to the strictest
  trusted value (`deny` beats `allow`).
- **Intersection across a session's governed repositories**:
  `ah_credentials::config::resolve_effective_repo_llm_policy` computes, over
  $\text{GovernedRepos}(S) = \text{RemainingRepos}(S) \cup \text{HistoryExposedRepos}(S)$,
  the intersection of every repository's allowed providers and of the configured accounts
  each repository permits (an account's provider comes from its agent; an account whose
  provider the agent does not fix satisfies only an unrestricted provider set), ranks the
  permitted accounts by the matched rules' `preferred-accounts`, records per-repository
  provenance (`RepoConstraintOrigin`), and fails closed with
  `DisjointRepoPolicyError` (`disjoint-repository-llm-policy`) naming every restricting
  repository, its constraints and their origins. Its layer inputs are read from a resolved
  configuration by `ah_credentials::routing::{repo_policy_layers_from_resolved,
routing_layers_from_resolved}`.

### `[credentials]` Section

The credentials registry and account selection
([Credentials-Management.md](Credentials-Management.md) § Configuration). The
table is closed: a key not listed here or in the `[credentials.*]` sections of this
document makes the whole file fail to load (§"A layer that does not load"), with the
key named.

```toml
[credentials]
storage-path = "/srv/agent-harbor/credentials"  # registry directory; an absolute path
default-accounts = { codex = "work", claude = "personal" }  # agent type -> account
selection-strategy = "default"   # default | round-robin | highest-limit | balanced (alias: auto)
proxy-auto-switch = false        # proxy retries another account on 401/403/429

[credentials.auto-verify]
on-start = false                 # verify credentials when Agent Harbor starts
# interval = 86400               # seconds between background checks; unset: none

[credentials.crypto]             # an encrypted account's key
memory-kib = 65536               # Argon2id memory cost (64 MiB)
iterations = 3                   # Argon2id iterations
parallelism = 1                  # Argon2id lanes
cache-ttl-secs = 900             # how long an unlocked key stays cached

[credentials.minting]
on-demand-accounts = []          # accounts this device's daemon may mint in unattended
```

- **`storage-path`** wins over `$AH_HOME/credentials`, which wins over the
  platform configuration directory's `agent-harbor/credentials`. A relative path
  is relative to the configuration directory
  ([Credentials-Management.md](Credentials-Management.md) § Credential Storage
  Settings); the reader does not resolve it that way yet, so write an absolute
  path. The daemon and the Linux `local` sandbox need one: with a relative path
  a sandboxed launch does not start
  (`issues/2026-10-27-a-relative-credentials-storage-path-resolves-against-the-working-directory.org`).
  `llm-api-proxy serve-remote --credentials-config FILE` reads
  `storage-path` and `default-accounts` from FILE
  ([LLM-Request-Capture.md](LLM-Request-Capture.md)).
- **`default-accounts`** is a table from agent type to account name, the
  "default mapping" step of account resolution
  ([Credentials-Management.md](Credentials-Management.md) § Account Resolution
  Algorithm).
- **`selection-strategy`** is a closed set; a misspelling fails the layer rather than
  reading as `default`. `balanced` is the scored selection, and `auto` is accepted as
  its alias
  ([Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md) ASTR-REQ1).
  `--accounts-strategy` overrides it for one invocation.
- **`[credentials.minting] on-demand-accounts`** entries are `<agent>:<name>` or a bare
  `<name>` ([Vault-Account-Credentials-Operations.md](Vault-Account-Credentials-Operations.md)).
- Every `[credentials.auto-verify]`, `[credentials.crypto]` and
  `[credentials.minting]` key is optional, and the tables reject unknown keys.
- **Read but not yet acted on.** `proxy-auto-switch`, `[credentials.auto-verify]`
  and `crypto.cache-ttl-secs` are accepted and read into
  `ah_credentials::config::CredentialsConfig`, but no component acts on them yet:
  the proxy's account switching is governed by `[credentials.switching]`, nothing
  verifies credentials on start or on an interval, and the unlocked-key cache uses
  its built-in lifetime. `crypto.memory-kib`, `iterations` and `parallelism` are
  the Argon2id cost `ah credentials` uses when it writes an encrypted account's key
  (`CredentialsConfig::kdf_params`). The minting opt-in follows the status in
  [CLI/credentials.md](CLI/credentials.md).
- **Scope.** The reader takes these keys from the merged configuration by the
  ordinary precedence, so a repository's `.agents/config.toml` can set them, as it
  could before the table was closed. `[credentials.minting]` is specified as part of
  the device's user configuration
  ([Vault-Account-Credentials-Operations.md](Vault-Account-Credentials-Operations.md));
  no production path consumes it yet. Whether `storage-path`, `[credentials.crypto]`
  or `[credentials.minting]` must be honoured only from trusted scopes is not
  settled
  (`issues/2026-10-27-repository-configuration-can-redirect-the-credential-registry-and-weaken-its-encryption.org`).
- **Other `[credentials]` keys.** `storage`, `plaintext-acknowledged`,
  `broker-isolation` and `native-projection` are the security-critical credential
  isolation keys (TPWI M18, `ah_config_types::policy_floor::SecurityCriticalKey`);
  `[credentials.routing]`, `[credentials.switching]` and `[credentials.selection]`
  are specified under "Repository LLM Provider/Account Policy and Credential
  Switching" above, and `[credentials.account-limits]` and
  `[credentials.usage-refresh]` below.
- **Types.** `ah_config_types::credential_storage::CredentialsConfig` with its
  `CredentialAutoVerifyConfig`, `CredentialCryptoConfig` and
  `CredentialMintingConfig` sub-tables, and
  `ah_config_types::llm_policy::SelectionStrategy` (the schema, the `credentials`
  field of `config_core::SchemaRoot`); `ah_credentials::config::CredentialsConfig`
  reads the merged table (`from_resolved_config`). A test in
  `crates/ah-credentials/tests/config_precedence_integration.rs` validates every key
  that reader honours against the schema.

### `[credentials.account-limits]` Section

The account limits dashboard's refresh scheduler
([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md) § "Refresh
scheduler"). It runs only in a **device daemon** (a workstation or an executor),
never in `ah server start`. Its adaptive schedule is **off by default**
(`refresh-enabled = false`); since milestone AL25 a **stale** reading is still
refreshed through the account's quota-free usage API (`auto-refresh`, on by
default), so with both keys off the daemon makes no unattended provider call.
The passive collectors (limit headers and usage bodies recorded by the LLM API
proxy) do not depend on either.

```toml
[credentials.account-limits]
refresh-enabled = false        # unattended refresh by this device's daemon
base-interval = "30m"          # the adaptive interval starts here
min-interval = "2m"            # and is clamped to [min-interval, max-interval]
max-interval = "4h"
collectors = ["provider_api", "agent_screen", "browser_page"]   # collector classes this device may run
browser-enabled = false        # the browser collector also needs this
agent-screen-enabled = false   # the agent-screen collector also needs this
sync-server = ""               # the hub: a [servers.<name>] to sync with and read the fleet view from (empty = none)
hub-timeout = "3s"             # how long a display read waits for the hub before the local copy (AL40)
fallback-max-age = "24h"       # the oldest fleet copy the fallback shows; older, this device's rows only (AL40)
auto-refresh = true            # a stale reading triggers a quota-free refresh (AL25)
auto-refresh-after = "15m"     # the trigger's age, and the least time between tries

[credentials.account-limits.fallback-exercise]
device-class = "production"    # or "development"; set explicitly, never inferred
# ratio = 0.0                  # unset: 0.0 on production, 0.2 on development
max-per-day = 12               # exercise runs per device per rolling day

[credentials.account-limits.probe]   # the setup-token probe; spends model quota (AL25)
# enabled = false              # unattended probes; unset: false production, true development
# min-interval = "1h"          # per account, every probe; unset: 1h / 15m
# stale-after = "6h"           # unattended threshold; unset: 6h / 1h
# max-per-day = 4              # unattended, per device per rolling day; unset: 4 / 48
exclude-accounts = []          # never probed, not even on an explicit refresh
```

- **Scope.** Every key is `host` scope
  ([Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys)), process input
  not admitted: the daemon reads the table from the host's configuration,
  never from a workspace, database or repository layer, which the loader
  refuses and reports. `probe.enabled` (turn off) and
  `probe.exclude-accounts` (add entries) are `host-narrowable` and
  `org-scoped`; until per-task narrowing is resolved a workspace or
  repository value of them is refused too. (approval: pending)
- **Re-read on every tick.** The daemon reads this table at the start of every
  scheduler tick (every 30 seconds), so
  `ah config --user credentials.account-limits.refresh-enabled true` takes effect
  without a restart, and setting it back to `false` stops unattended calls on the
  next tick.
- **Aliases.** `credentials.usage-refresh.enabled` is read as
  `refresh-enabled`, and `credentials.usage-refresh.interval-seconds` as
  `base-interval`, when the `account-limits` key is absent.
- **Value forms.** The flags accept `true`/`false` or the strings `"true"`/`"false"`
  (`ah config <key> <value>` writes strings). The intervals accept the
  configuration duration syntax (`45s`, `30m`, `2h`, `1d`, or a bare number of
  seconds) as a string or an integer. An interval shorter than one minute, a
  malformed interval, or `min-interval` above `max-interval` makes the table
  invalid: the scheduler logs the key and makes no call that tick.
- **What the interval is.** For each account: the base interval; at most 10
  minutes while any window is at least 75 % used, 5 minutes at 90 % or
  `warning`; at least 2 hours for an account with no session in 24 hours and
  every window below 50 %; clamped to the bounds; then ±20 % jitter. A window
  resetting within the interval is collected 30 seconds after its reset.
  Throttling (`Retry-After`, or 5-minute exponential backoff capped at 6 hours),
  the per-host cap (one call in flight, at most 6 a minute), the signed-out stop
  and the 6-hour drift backoff are not configurable.
- **Manual refresh** (milestone AL11) works with `refresh-enabled = false`; it
  is still subject to backoff, the signed-out stop and the per-host cap.
- **The hub** (milestones AL16 and AL40; Account-Limits-Dashboard.md § "Hub as
  the source of truth"). `sync-server` names the `[servers.<name>]` entry the
  daemon synchronizes with, and since AL40 the hub every display surface reads:
  the daemon's `GET /api/v1/account-limits*` routes relay the hub's fleet view,
  and serve its local copy, marked, when the hub cannot be read. It is read from
  the **user** configuration only and is a catalog name, never a URL (only a
  catalog entry carries the hub's credential). `hub-timeout` (1 s to 60 s,
  default 3 s) bounds each display read of the hub; `fallback-max-age` (at
  least 1 s, default 24 h) is the oldest merged fleet copy the fallback shows,
  beyond which it shows this device's own rows only. Both choose no
  destination, so any configuration scope may set them. An invalid value makes
  the table invalid as a malformed interval does (the scheduler logs the key
  and makes no call that tick), and the display reads use the defaults.
- **The agent-screen collector** (milestone AL19) reads an account's limits
  from the agent's own usage screen (Claude Code `/usage`, Codex's rate-limit
  read, Gemini CLI's quota rows) by starting the agent headless, behind the
  capture proxy in collection mode, which refuses every request but the
  agent's usage call. Because it starts agent processes on this device, it
  runs only when `agent_screen` is in `collectors` **and**
  `agent-screen-enabled` is true; the default is off (Account-Limits-Dashboard.md,
  Open Question 10). A manual refresh is bound by the same two keys. It is a
  fallback: it runs for an account only when the provider API collector cannot
  serve it, at most one run at a time per device, and at most once every 15
  minutes per account.
- **The fallback exercise** (milestone AL23; Account-Limits-Dashboard.md
  § "Fallback exercise"). With probability `ratio`, a successful _scheduled_
  refresh also runs one lower-ranked fallback (the agent-screen or browser
  collector, each still bound by its own keys above, its pacing and the per-host
  cap) for the same account, compares the two readings and discards the
  fallback's: it never reaches the windows or the history. A manual refresh
  never exercises. `device-class` is the only thing that makes a device a
  development machine; `ratio` overrides its default, and a value outside
  `[0, 1]` (or not a number) is reported and resolves to 0. Both are
  **security-critical** (see "Security-critical keys and the monotonic policy
  floor"): `device-class` is the ladder `development` < `production`, so a
  repository's `.agents/config.toml` may only set `production`, and `ratio` is
  `TrustedScopesOnly`, so a repository's value is ignored and reported.
  `max-per-day` is an ordinary key (a value that is not a whole number is
  reported and 12 applies).
- **Staleness-triggered refresh** (milestone AL25; Account-Limits-Dashboard.md
  § "Staleness-triggered refresh and the setup-token probe"). With
  `auto-refresh` on (the default), every tick also refreshes each account whose
  reading is stale (or that has none) and whose newest window is at least
  `auto-refresh-after` old, through its quota-free collectors, whether or not
  `refresh-enabled` is on. A collector is tried again for an account no sooner
  than `auto-refresh-after`, and backoff, the signed-out stop, pacing and the
  per-host cap apply. The status call never waits for it; the account shows
  `refreshing` meanwhile. Both are ordinary keys: they spend no model quota.
- **The setup-token probe** (milestone AL25). A Claude account that holds only a
  setup token has no quota-free source, so its active path is one minimal
  inference request (`max_tokens` 1) whose `anthropic-ratelimit-unified-*`
  response headers are recorded. It spends quota, so: unattended probes run only
  when `probe.enabled` resolves true (unset: `false` on a production device,
  `true` on a development device, by `fallback-exercise.device-class`), the
  account's newest window is at least `probe.stale-after` old, and fewer than
  `probe.max-per-day` ran on this device in the last 24 hours; every probe,
  explicit refreshes included, waits `probe.min-interval` per account and skips
  the accounts of `probe.exclude-accounts` (`claude:<name>` or a bare name). An
  explicit refresh (`ah credentials status --refresh`, `refresh-usage`, the
  WebUI button) may probe even with `enabled = false`. `enabled`,
  `min-interval`, `stale-after` and `max-per-day` are **security-critical**: a
  lower-trust layer may turn `enabled` off but not on, and its values of the
  other three are ignored and reported; `exclude-accounts` is too, and a
  lower-trust layer may only add to it. A repository's or workspace's value
  of any of them is refused by the table's `host` scope before this floor
  (see **Scope** above; approval: pending).
- **Types.** `ah_config_types::account_limits::{AccountLimitsConfig,
UsageRefreshAliasConfig, FallbackExerciseConfig, ProbeConfig}` (carried by
  `credential_storage::CredentialsConfig`), resolved by
  `AccountLimitsSettings::resolve` (the exercise keys from every layer through
  the policy floor by `resolve_fallback_exercise`); the scheduler reads them through
  `ah_rest_server::account_limits::settings`.

### `[starting-point]` Section

Starting-point selection and warm-cache policy
(`StartingPointConfig`, `crates/ah-config-types/src/starting_point.rs`).

| Key                                      | Type                              | Purpose                                                                                                      | Default                                |
| ---------------------------------------- | --------------------------------- | ------------------------------------------------------------------------------------------------------------ | -------------------------------------- |
| `starting-point.mode`                    | string (`auto`\|`clean`\|`dirty`) | Selection mode                                                                                               | `auto`                                 |
| `starting-point.build-command`           | string                            | Clean-build command string, run by the interpreter from [Command execution shell](#command-execution-shell)  | auto-detect (platform-aware)           |
| `starting-point.max-age`                 | string (duration)                 | Stale threshold                                                                                              | `30d`                                  |
| `starting-point.include-untracked`       | boolean                           | Include untracked in dirty captures                                                                          | false                                  |
| `starting-point.exclude`                 | array (globs)                     | Exclude patterns                                                                                             | `.git,node_modules,target,__pycache__` |
| `starting-point.cost-weights`            | table                             | `time`/`space`/`predictability` weights (f64, 1.0 each) for auto selection                                   | —                                      |
| `starting-point.cache`                   | table                             | `max-size` (`10GiB`), `eviction-threshold` (`8GiB`), `per-repo-quota` (`5GiB`), `tombstone-retention` (`7d`) | —                                      |
| `starting-point.tracked-refs`            | `[[...]]`                         | Refs kept warm (project, repo-url, ref, execution-environments, refresh-cadence, stale-after, retention)     | —                                      |
| `starting-point.local-vm-image-launcher` | table                             | `enabled` (false), `qemu-base-dir` (path, `~/.ah-vm/qemu`)                                                   | disabled                               |

`[status:approved]` A `tracked-refs` entry for a `local-host` /
`filesystem-snapshot` environment gains `checkout`,
`debounce`, `rebuild`, `build-timeout`, `build-limits` (`memory-max`,
`pids-max`), `admission` (`wrapper`, `sandbox`, `env`, or `preset = "runquota"`; opt-in), `containers` and `fetch-credential`
([Session Starting Points § Planned Changes: Filesystem-Snapshot Maintenance for `local-sandbox` Starting Points](Session-Starting-Points.md#planned-changes-filesystem-snapshot-maintenance-for-local-sandbox-starting-points)).

### `[fleetctl]` Section and `[[fleet-followers]]`

`fleetctl` driver defaults (`FleetCtlConfig`, `crates/ah-config-types/src/fleetctl.rs`):

| Key                        | Type    | Purpose                        |
| -------------------------- | ------- | ------------------------------ |
| `fleetctl.default-fleet`   | string  | Default fleet target           |
| `fleetctl.mock-exec`       | boolean | Synthesize mock exec responses |
| `fleetctl.non-interactive` | boolean | Force non-interactive drivers  |

`[[fleet-followers]]` declares followers per fleet: `fleet` (string), `tenant-id`
(string, nil UUID default), and a `followers` array whose entries carry `name`,
`os`, `tags`, `transports`, and `workspace-dir` (path).

### `[fleet-balance]` Section

Settings of the fleet balance model (`FleetBalanceConfig`,
`crates/ah-config-types/src/fleet_balance.rs`;
[Fleet-Balance/Balance-Model.md](Fleet-Balance/Balance-Model.md)). The daemon
reads them from the host layers only (system, user, environment): the section
is `host` scope with process input admitted
([Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys); approval:
pending). One daemon serves every repository on the host, and the balance is
per organization, not per workspace. It is a top-level table, and not `[fleet.balance]`, because
`fleet` is the `[[fleet]]` array of tables
(decided 2026-11-27, agent-upgrades).

| Key                                                 | Type   | Default              | Purpose                                                                                    |
| --------------------------------------------------- | ------ | -------------------- | ------------------------------------------------------------------------------------------ |
| `fleet-balance.burn-prior.five-hour`                | number | `0.10`               | Prior window fraction one session uses per hour of a 5-hour window, until burn is measured |
| `fleet-balance.burn-prior.weekly`                   | number | `0.02`               | The same for a weekly window                                                               |
| `fleet-balance.remedies.<category>.<name>.autonomy` | string | the action's default | `recommend`, `prepare` or `execute`, at most the action's highest level                    |

A value that is not a positive number is reported, naming its key, and the
default applies. Other window kinds have no prior, and an account whose only
windows are of those kinds counts as `unknown`. The other `fleet.balance.*` keys
the Fleet Balance specs name move here as they are wired
(`issues/2026-11-27-the-fleet-balance-and-fleet-capacity-config-keys-cannot-be-written-under-the-fleet-array.org`).

_Choice 2026-12-17 (decided by agent-upgrades for FBAL-M5; ☐ not yet approved
by the operator):_ `fleet-balance.remedies.<category>.<name>.autonomy` is the
spec's `fleet.balance.remedies.<action>.autonomy`
([Fleet-Balance/Remedies.md → Autonomy](Fleet-Balance/Remedies.md#autonomy)),
for example `[fleet-balance.remedies.backlog.hunt] autonomy = "execute"`.
An action runs at its configured level, else its default level, else its
highest. A level above the action's highest is reported as an error, naming
its key, when the configuration is loaded and by
[`ah health`](CLI/repo.md#ah-health); the action's default level applies and
the rest of the configuration loads, as for the burn priors. An action name
that matches no action is an unknown key of the section: like any other
unknown key there, it fails the schema validation of the whole
configuration load.

### `[remote]` Section

SSH remote-session target (`RemoteConfig`, `crates/ah-cli/src/config.rs`), mirroring
`--remote*`: `remote.target` (`user@host[:port]`), `remote.key` (SSH key-file path),
`remote.auth` (`key`|`password`|`agent`), `remote.os`, `remote.workdir`.

### `[ah-lib]` Section

Overrides for the built-in Agent Harbor library assets
(`crates/ah-cli/src/config.rs`): `ah-lib.path` (full replacement for the built-in
`ah-lib` directory) and `ah-lib.overlay-path` (overlay layered on top). These
correspond to the `ah-lib://` file-reference scheme's overlay chain (see
[File references and virtual files](#file-references-and-virtual-files)).

An untrusted layer — a repository's own layers (`repo`, `repo-user`), or the
workspace file at a revision other than the enrolled one — does not set
`ah-lib.overlay-path`. The overlay replaces the prompts and playbooks ah's loops
give their agents, so a checkout does not choose it. Set by such a layer, the
value is not used, and every command says so once, naming the value and the
layer; the value of the highest trusted layer that set the key is used instead,
if one did. A value whose layer the resolution does not record is treated the
same way. A configured value counts only as an absolute path, from a trusted
layer too: a relative one would name a directory in whichever checkout ah runs
in, so it is not used and every command says so; it is never resolved against
the working directory. `--ah-lib-overlay` may be relative to the working
directory the person typed it in, and ah passes it on as an absolute path. The
person names a checkout's overlay with `--ah-lib-overlay <dir>`, or sets it in
their user configuration by its absolute path.

`ah-lib.path` chooses the ah-lib whose workflow scripts, loop driver and
prompts this ah uses ([Graph-Workflows.md § "Which scripts run"](Graph-Workflows.md#which-scripts-run)),
so only the person's own settings set it: `--ah-lib` on the command line, or
the key in the user's file, the machine or managed file, the organization or
team database layer, the environment or `--config`. A repository's own layers
(`repo`, `repo-user`), the workspace file at any revision (the enrolled one
included), and the workspace and repository database layers do not; nor does a
value whose layer the resolution does not record. A configured value counts
only as an absolute path, because a relative one would name a directory in
whichever checkout ah runs in; `--ah-lib` may be relative to the working
directory the person typed it in. A value that does not count is not used,
every command says so once, naming the value and the layer, and the highest
layer that may set the key gives the value instead, if one did. No directory
above the working directory is searched for an ah-lib.

### `[prompts]` Section

Governs how system instructions, operational boundaries, and role personas are delivered to underlying third-party agents (`claude-code`, `aider`, `codex`, `gemini`, etc.).

#### System Prompt Modes & Delivery Channels

Third-party agents differ in their CLI flags and protocol support for system instructions. Agent Harbor distinguishes between **dedicated system prompt delivery** (passing instructions via agent CLI flags or API system fields) and **regular prompt assembly** (prepending instructions into the initial user prompt turn):

| Mode                       | Behavior                                                                                                                                                                                     | Target CLI Flag / Mechanism                                    | Adapter Requirement                                                             |
| -------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------- | ------------------------------------------------------------------------------- |
| `auto` (default)           | Automatically selects `lite` if the target adapter supports system prompt appending; otherwise selects `full` if system prompt replacement is supported; otherwise falls back to `assembly`. | Dynamic based on adapter capability probe.                     | None (always succeeds).                                                         |
| `lite`                     | Appends workspace operational rules, testing policies, and closure gates to the agent's built-in system prompt. Preserves the vendor's internal tool instructions and reasoning habits.      | `--append-system-prompt <file\|text>`                          | Requires `Capability::AppendSystemPrompt`. Falls back to `assembly` if absent.  |
| `full`                     | Completely replaces the agent's system prompt with Agent Harbor's autonomous engineer instructions.                                                                                          | `--system-prompt <file\|text>` or `--instruction <file\|text>` | Requires `Capability::ReplaceSystemPrompt`. Falls back to `assembly` if absent. |
| `assembly` (or `fallback`) | Bypasses dedicated system prompt flags entirely; prepends the instructions to the initial user turn in the agent conversation.                                                               | Standard prompt stdin / argument.                              | None (universal fallback).                                                      |

##### The launch prompt of an `assembly` launch

> ☐ Pending approval (SAC-M8, 2026-12-09; operator decision of 2026-12-09,
> relayed by sac-mgr): the text below is not approved yet.

What an `assembly` launch puts in front of the initial user turn is the
**session preamble**: the system text and the task fragments of the
session's prompt snapshot, the notification section of its delivery tier,
and the other launch-time text that rides the first turn (the sub-session
reporting fragment of a sub-session launch whose agent has no channel for
it, the request broker's preambles when the broker is armed, and
instructions that Shared Agent Configuration delivers in the first turn,
[Instructions-and-Rules.md § Delivery](Shared-Agent-Configuration/Instructions-and-Rules.md#delivery)
step 3). The preamble stays there.

The **launch prompt** (the prompt the user gave the launch, such as
`/review src/lib.rs`) of an interactive launch is delivered as a separate
user message instead of following the preamble in the same turn: the
initial user turn carries the preamble alone, and once the agent has
answered it and waits at its prompt, the launch prompt is typed into the
running session exactly as the user would type it. A launch prompt that is a
command line then starts its own turn, so an agent that recognises a command
only at the start of a turn expands it with its arguments.

The recorder that owns the agent's terminal types it. `ah agent start`
hands it to the recorder before the agent starts (the recorder's
`LaunchPrompt` request; a recording takes one). The request carries a token
the recorder gives only the launch it records, in that launch's environment
(`AH_RECORDER_LAUNCH_PROMPT_TOKEN`), which `ah agent start` removes before
the agent starts: the agent, and a launch the agent makes of its own, which
inherit the recorder's IPC socket, cannot have the recorder type into the
agent. `ah agent start` takes the token out of its environment as soon as it
reads it, so nothing it starts before the agent (the agent's `--version`
probe) inherits it either. The recorder compares the token in constant time,
and a request without it is refused without using up the recording's one
launch prompt. The recorder holds it
first in the queue of messages it types at the agent's prompt boundary, then
types, submits and confirms it by the rules for a message delivered over the
terminal
([Session-Lifecycle.md § Unified Delivery](Session-Lifecycle.md#unified-delivery)):
only when the agent's turn has ended, its composer holds nothing unsent, the
person at the terminal has stopped typing, bracketed paste is on and no
question is on its screen; as one paste-safe bracketed paste followed by the
carriage return. The launch prompt is not an operation of the server's: the
recorder logs its outcome.

The hold bound is two minutes from the agent's start, not from the
hand-over, so the time `ah agent start` spends before the agent runs (a
consent question on the terminal, delivery, sandbox setup) does not use it
up. `ah agent start` tells the recorder when it starts the agent (the
recorder's `LaunchPromptAgentStarted` request, with the same token); a
recorder that is not told starts the hold at the first turn boundary the
agent reports, which only a running agent reports. A prompt the gate kept
closed for the whole hold is not typed: the recorder logs a warning and shows
a notice on the session's status row, `launch prompt not typed (<why>); type
it again: <prompt>`, the prompt on one line and cut at 60 characters. The
notice stays until the person at the terminal submits something to the
agent; the user types the prompt again. A message delivered to the session
meanwhile waits behind it.

> ☐ Pending approval (SAC-M8, 2026-12-09; operator decision of 2026-12-09,
> relayed by sac-mgr): the hold's start at the agent's start and the
> notice, in the paragraph above.

The launch prompt is typed only when all of these hold; otherwise it follows
the preamble in the initial user turn, as before:

- the launch is interactive. A headless (one-shot) launch has no running
  session to type into: its one turn is the preamble followed by the prompt.
  A command that an agent expands only in its interactive session is
  reported `unsupported` in a headless launch
  ([Shared-Agent-Configuration/Commands.md](Shared-Agent-Configuration/Commands.md#template-language));
- the launch composes an initial user turn from a prompt the user gave: a
  fresh or seeded launch. A continuation's first turn is in its restored
  session. A session started with no prompt has no first turn: its preamble
  rides its first follow-up, as before;
- the agent has no system-prompt channel for the session's system text (the
  snapshot records `assembly`), and the preamble is not empty. With a channel
  (`lite`, `full`) the initial user turn already is the prompt alone;
- a recorder owns the agent's terminal and takes the prompt: not a
  `--no-record` launch, and not the passthrough recorder;
- the recorder can observe the agent's turn boundary in this launch: the
  agent's TUI-injection contract
  ([Agent-Notification-Channel.md § TUI injection](Agent-Notification-Channel.md#tui-injection-inject-next-turn-inject-mid-turn))
  is verified for the version the agent reports, and an agent whose
  turn-boundary hooks Agent Harbor installs runs in an Agent Harbor-managed
  home. The launch installs those hooks for the launch prompt even when the
  session's notifications are not delivered by TUI injection. An agent with
  no verified contract (Amp, Muse, MiniMax Code, ZCode), or one reporting a
  version outside its verified range, keeps the prompt behind the preamble.

#### Why Delivery Mode Matters

1. **KV Cache Efficiency**: When instructions travel via dedicated system prompt flags (`lite` or `full`), modern LLM APIs (Anthropic Prompt Caching, OpenAI Prefix Caching) achieve 90%+ cache hit rates across subsequent turns and sub-sessions. Inlining instructions into dynamic user turns invalidates the cache prefix whenever task parameters change.
2. **Instruction Hierarchy**: LLM providers enforce stronger security and compliance boundaries for instructions in the `system` role compared to the `user` role. System prompt delivery prevents generated code or untrusted file contents from overriding core invariants (such as milestone closure gate requirements or mock prohibitions).

#### Configuration Keys

```toml
[prompts]
# Global default delivery mode across all roles: "auto" | "lite" | "full" | "assembly"
system-prompt-mode = "auto"

# Optional fallback role prompt for every role whose [prompts.roles.<role>]
# table sets no key for that tier (file paths, ah-lib://, or ah-db:// URIs).
# Unset, each role uses its built-in ah-lib/roles/<role>/<tier>-prompt.md.
# lite-prompt = "/etc/ah/house-style-lite.md"
# full-prompt = "/etc/ah/house-style-full.md"

# Per-role prompt and mode overrides:
[prompts.roles.supervisor]
system-prompt-mode = "full"
full-prompt = "ah-lib://roles/supervisor/full-prompt.md"
lite-prompt = "ah-lib://roles/supervisor/lite-prompt.md"

[prompts.roles.implementation]
system-prompt-mode = "lite"
lite-prompt = "ah-lib://roles/implementation/lite-prompt.md"
full-prompt = "ah-lib://roles/implementation/full-prompt.md"

[prompts.roles.reviewer]
system-prompt-mode = "full"
full-prompt = "ah-lib://roles/reviewer/full-prompt.md"

[prompts.roles.auditor]
system-prompt-mode = "lite"
lite-prompt = "ah-lib://roles/auditor/lite-prompt.md"

[prompts.roles.research]
system-prompt-mode = "lite"
lite-prompt = "ah-lib://roles/research/lite-prompt.md"

[prompts.roles.planning]
system-prompt-mode = "lite"
lite-prompt = "ah-lib://roles/planning/lite-prompt.md"
```

`prompts.lite-prompt` and `prompts.full-prompt` are **role-prompt** fallbacks,
resolved per tier as `prompts.roles.<role>.<tier>-prompt`, then
`prompts.<tier>-prompt`, then the built-in role prompt
(`ah_prompt_assembly::role::resolve_role` in `crates/ah-prompt-assembly`). They
are not the Agent Harbor base prompt: setting one replaces the role prompt of
every role that does not override it, so pointing it at
`AH-lite-system-prompt.md` would replace every role prompt with the base text.
The base prompt has keys of its own, `prompts.base-lite-prompt` and
`prompts.base-full-prompt` (see
[Planned Changes: Enabled Practices](#planned-changes-enabled-practices)), and
every assembled prompt starts with it.

#### Shared Fragments In Role Prompts

A role prompt may pull in a **shared fragment** with an HTML-comment marker:

```markdown
<!-- ah-lib:include roles/fragments/session-capabilities.md -->
```

The path is resolved through the same `ah-lib` overlay → base → embedded chain
as the prompt itself (so a project replaces a fragment by dropping its own copy
into an overlay), and the marker is expanded by
`ah_prompt_assembly::includes::expand_includes` at load time — the one place
role prompts are read, so one expansion covers all twelve documents.

**Why there is a mechanism at all.** Six roles times two tiers is twelve
prompts, and what being an Agent Harbor _session_ makes possible — forking
yourself rather than spending your own context on a side problem, messaging a
peer, reporting a confirmed defect — belongs in every one of them. Written out
twelve times it drifts, and that was observed rather than predicted: the
campaign that added the text added it to `roles/implementation/` first, by hand,
and two of the three commands it named were already wrong there by the time the
other five roles were reached. `ah-lib/roles/fragments/` now holds one copy per
tier and the prompts hold markers.

The rules, each of which exists to prevent a prompt that looks configured and is
not:

- **One pass.** A fragment may not itself contain a marker; one that does is
  refused, naming the fragment. Recursion would need a cycle guard and a depth
  bound to buy a fragment tree nobody has asked for.
- **An unresolvable fragment refuses the launch** rather than delivering the
  prompt with the section missing or with the marker left in as literal text.
  This is the same trade `--role` itself makes for an unknown role.
- **The marker names an `ah-lib`-relative path and nothing else.** It is routed
  through `ah-lib://`'s own parser, so `../` is refused at parse time and a
  marker cannot name an absolute path or another scheme. A role prompt is an
  overridable asset, so the text driving the expansion is not necessarily text
  this repository wrote.
- **Two tiers, two fragments.** `session-capabilities.md` is the full form and
  `session-capabilities-lite.md` is a deliberately shorter one, because the lite
  tier is _appended to a vendor's own system prompt_ and competes with it for
  attention. A capability list that doubled a 21-line prompt would defeat the
  purpose of there being a lite tier at all, so the lite form is bounded in its
  own right and asserted to stay a fraction of the full one
  (`ah-lib/tests/role-prompt-capabilities.test.ts`).

A shared fragment is not an Extension's planned `[[prompt_fragments]]` part
([Extensions → `[[prompt_fragments]]`](Extensions.md#prompt_fragments)). An
include marker is a static, unconditional textual include inside an `ah-lib`
prompt asset, expanded when that asset is loaded. A `[[prompt_fragments]]`
entry is appended after the assets are loaded, and only for sessions whose
resolved Extension set contains its Extension. Fragment text containing a
marker is refused rather than expanded, which keeps the include mechanism one
pass.

#### Roles and Responsibilities

The role names below are the ones the registry carries, and the registry is
`ah-lib/roles/<role>/{lite,full}-prompt.md` resolved through the `ah-lib`
overlay chain (so a project replaces a built-in prompt by dropping its own file
into an overlay, with no configuration at all). `ah <agent> --role <name>` and
`ah session new --role <name>` select one; `coordinator` below is the **old**
name for `auditor` ([Coordinator-Agent.md](Coordinator-Agent.md) records the
rename) and has no directory, so a deployment that wants it adds
`[prompts.roles.coordinator]`. A role that is neither a built-in nor configured
is **refused**, listing every role this host knows — a role that silently
resolved to nothing would be indistinguishable from a working session until its
output was wrong.

- **`supervisor` / `manager`**: Drives campaign strategy, manages stateless session continuity, monitors loops, triages feedback, and performs heartbeats.
- **`implementation`**: Autonomous milestone execution; implements deliverables, maintains tests against real boundaries, and invokes `ah milestone complete`.
- **`reviewer`**: Multi-lens adversarial code review (security, correctness, architecture, test coverage, DRY, performance).
- **`coordinator`**: Evaluates implementation diffs against specification goals and determines continuation or remediation.
- **`research`**: Multi-facet discovery across market, functional, operational, and security dimensions to construct the target software feature map (`Feature-Catalog.md`).
- **`planning`**: Decomposes specifications into dependency-ordered `.milestones.org` execution plans with greppable milestone IDs.

#### Fallback Behavior

When an agent adapter is invoked:

1. Agent Harbor evaluates the effective `system-prompt-mode` for the active role (checking `prompts.roles.<role>.system-prompt-mode`, then `prompts.system-prompt-mode`, defaulting to `auto`).
2. The agent adapter inspects its capability matrix (`crates/ah-agents/src/traits.rs`):
   - If `lite` is requested and the adapter supports `AppendSystemPrompt`, the resolved `lite-prompt` file path is passed via the adapter's append flag.
   - If `full` is requested and the adapter supports `ReplaceSystemPrompt`, the resolved `full-prompt` file path is passed via the adapter's replace flag.
   - If the adapter lacks the requested capability (or if mode is explicitly `assembly`), Agent Harbor logs a debug notice (`"Agent adapter <name> does not support requested system-prompt mode; falling back to prompt assembly"`) and synthesizes the instructions into the prompt payload prepended to the initial turn.

A capability is declared where the flag is actually passed, and nowhere else:
`AgentSoftware::supports_append_system_prompt` / `supports_replace_system_prompt`
answer for the adapters whose `prepare_launch` really passes
`--append-system-prompt` / `--system-prompt`. Claiming one without passing it
would produce the failure `--role` exists to prevent — a flag parsed, printed
and never delivered.

**What "the initial turn" is for a session started empty.** A session started
with no prompt ([direct-launchers.md §"Starting
empty"](CLI/direct-launchers.md#starting-empty)) has not had an initial turn
yet, so for it the `assembly` fallback prepends the role's instructions to the
**first `ah session prompt`** — once, and not on every turn. The session still
runs no turn at launch, which is what makes an empty start an empty start; the
role is configured from the moment it is launched and delivered the moment it is
first spoken to. An `--acp` launch always resolves to `assembly`, because the
bridge is the process that runs and it has no system-prompt flag of its own.

### `[rendezvous]` Section

`rendezvous.url` (string) — base URL of the AH rendezvous directory server
(`RendezvousConfig`, `crates/ah-config-types/src/rendezvous.rs`).

### `[llm-proxy]` Section

The remote LLM API proxy agent launches route through
([Remote-LLM-Proxy-Launch.md § "Client side"](Remote-LLM-Proxy-Launch.md#client-side);
`LlmProxyConfig`, `crates/ah-config-types/src/llm_proxy.rs`; `deny_unknown_fields`).
Any configuration layer may set it.

| Key                                 | Type                   | Purpose                                                                                                                                                                                                                                                                                                                                                                | Default                                                                                                                                      |
| ----------------------------------- | ---------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| `llm-proxy.url`                     | string                 | The proxy's `https://` origin (`llm-api-proxy serve-remote`): scheme `https`, a host, an optional port, nothing else (no user info, path, query or fragment). Setting it turns remote mode on.                                                                                                                                                                         | none (remote mode off)                                                                                                                       |
| `llm-proxy.server`                  | string                 | The Agent Harbor server that issues this device's proxy token and reports the proxy's CA fingerprint: a `[servers.<name>]` catalog name or a server URL, resolved like `--server` on REST commands.                                                                                                                                                                    | the server `ah login` resolves                                                                                                               |
| `llm-proxy.ca-sha256`               | string                 | Optional pin: the 64 hex digits of the SHA-256 of the proxy CA's DER certificate (case-insensitive, stored lowercase). It must agree with the server's report; it never replaces it.                                                                                                                                                                                   | none                                                                                                                                         |
| `llm-proxy.allow-plain-http`        | boolean                | Allow requesting a device or service proxy token from a server whose URL is plain `http://` to a non-loopback host. Only for a network that protects the traffic itself (an encrypted overlay): the issue response carries the token.                                                                                                                                  | `false`                                                                                                                                      |
| `llm-proxy.persist-usage`           | boolean                | For a hub `ah server start` runs: the server key of the same name ([`[llm-proxy]` Section (server)](#llm-proxy-section-server)). A device's launches ignore it.                                                                                                                                                                                                        | `false`                                                                                                                                      |
| `llm-proxy.usage-retention-days`    | integer (≥ 1)          | For a hub `ah server start` runs: the server key of the same name. A device's launches ignore it.                                                                                                                                                                                                                                                                      | `30`                                                                                                                                         |
| `llm-proxy.capture-dir`             | string (absolute path) | The root of the local capture directories, one per session (`<root>/<agent>/<session>/`, [LLM-Request-Capture.md LRC-REQ8](LLM-Request-Capture.md#lrc-req8)). On disk, never a RAM-backed `/tmp`. Use a directory for captures alone: launches remove old sessions' directories under it.                                                                              | `~/.cache/agent-harbor/request-capture` (`$XDG_CACHE_HOME`; `~/Library/Caches/…` on macOS, `%TEMP%\agent-harbor\request-capture` on Windows) |
| `llm-proxy.capture-max-bytes`       | integer (≥ 1)          | The cap, in bytes, on the request and response bodies a session's capture directory keeps for the recorder's fallback; past it the oldest are evicted first, each logged in `body-evictions.ndjson`.                                                                                                                                                                   | `2147483648` (2 GiB)                                                                                                                         |
| `llm-proxy.capture-total-max-bytes` | integer (≥ 1)          | The cap, in bytes, on every session's capture directory under the root together; past it each launch removes the oldest closed sessions' directories first, each logged. A live session's directory is never removed.                                                                                                                                                  | `10737418240` (10 GiB; pending the operator's decision)                                                                                      |
| `llm-proxy.capture-retention-days`  | integer (≥ 1)          | How many days a closed session's capture directory is kept after its last write; the next launch removes it. A live session's directory is never removed.                                                                                                                                                                                                              | `30`                                                                                                                                         |
| `llm-proxy.request-fixtures`        | boolean                | Keep each request's whole body in the session's `requests.jsonl`, for `capture-agent-request-fixtures from-log` ([Agent-Request-Fixtures.md](Agent-Request-Fixtures.md)). It also turns the per-request `plaintext/` files on, which an ordinary session never writes. Off, each line is the request's metadata record and no body. Refused under a third-party grant. | `false`                                                                                                                                      |
| `llm-proxy.direct-agents`           | array of strings       | Agents (names as `--agent` takes them, e.g. `agy`, `cursor-cli`) that launch directly, with the device's own login, even when remote mode is on. Each such launch prints one line on stderr. An unknown name fails the configuration.                                                                                                                                  | `[]`                                                                                                                                         |
| `llm-proxy.unserved-agents`         | string                 | `"fail"` or `"direct"`: what a remote-mode launch without `--account` does when the proxy answers `remote_proxy_no_account` (the proxy host has no account for the agent). `"direct"` launches it directly, with a line on stderr; no other refusal falls back.                                                                                                        | `"fail"`                                                                                                                                     |

```toml
[llm-proxy]
url = "https://proxy.example.com:18443"
server = "home"
# ca-sha256 = "…"
# direct-agents = ["cursor-cli"]
# unserved-agents = "direct"
```

- Remote mode is active when `llm-proxy.url` is set, or when `--llm-api-proxy-url` is given
  while the section sets `llm-proxy.url`, `llm-proxy.server` or `llm-proxy.ca-sha256`. The
  flag's URL then overrides `llm-proxy.url`, and must itself be an `https://` origin (anything
  else fails the launch); the server and the pin always come from this section. A bare
  `--llm-api-proxy-url`, with none of these keys configured, keeps its `/prepare-session`
  managed-proxy behaviour. The section has no command-line flags of its own.
- Before a remote-mode launch, the device reads the fingerprint report from the server
  over its authenticated session, fetches the CA certificate from the proxy
  (`/.well-known/agent-harbor/proxy-ca.pem`, never with a token), and requires the served
  certificate's fingerprint to equal the report and the CA to be name-constrained. A
  configured pin that disagrees with the report fails the launch, as does every other
  mismatch, an unreachable proxy or server, or a refused token. There is no fallback to
  direct provider access.
- The verified certificate and the device proxy token are cached under
  `$XDG_STATE_HOME/agent-harbor/llm-proxy/` (default `~/.local/state/agent-harbor/llm-proxy/`),
  one owner-only (`0700`) directory per vouching server: `proxy-ca.pem` is fetched again when
  the report's fingerprint changes, and `device-token.json` (mode `0600`) is the device token
  store: `ah servers proxy register` writes it, and a launch that finds it empty registers the
  device itself. It is reused until it expires (then renewed); a token the proxy refuses fails
  the launch and is not replaced until `ah servers proxy register` runs again
  ([Remote-LLM-Proxy-Trust.md § Device authentication](Remote-LLM-Proxy-Trust.md#device-authentication)).
- `llm-proxy.allow-plain-http` is read by `ah servers proxy register`, `ah servers proxy
service-token mint` and launches, whether or not remote mode is on; setting only this key
  does not turn remote mode on. On a host that runs `ah server start`, the server reads the
  same key as its own ([`[llm-proxy]` Section (server)](#llm-proxy-section-server)).
- `llm-proxy.persist-usage` and `llm-proxy.usage-retention-days` are read only by a server
  `ah server start` runs, from the layers it takes `allow-plain-http` from; a value another
  layer sets is ignored with a warning. In the environment they are
  `AH_LLM_PROXY_PERSIST_USAGE` and `AH_LLM_PROXY_USAGE_RETENTION_DAYS`
  ([Mapping Rules](#mapping-rules-flags--config--envjson)).
- `llm-proxy.capture-dir`, `llm-proxy.capture-max-bytes`, `llm-proxy.capture-total-max-bytes`,
  `llm-proxy.capture-retention-days` and `llm-proxy.request-fixtures` govern the **local**
  capture wrapper every launch with transparent capture runs, remote mode or not
  ([LLM-Request-Capture.md LRC-REQ8](LLM-Request-Capture.md#lrc-req8) and
  [LRC-REQ9](LLM-Request-Capture.md#lrc-req9)). None turns remote mode
  on. They are taken only from the layers `persist-usage` is taken from (system and user files,
  environment, command line); a value another layer sets is ignored with a warning, so a
  repository cannot move the directory, lift the cap or turn request bodies on. `ah` exports the
  applied values at startup to `AH_REQUEST_CAPTURE_ROOT`, `AH_REQUEST_CAPTURE_MAX_BYTES`,
  `AH_REQUEST_CAPTURE_TOTAL_MAX_BYTES`, `AH_REQUEST_CAPTURE_RETENTION_DAYS` and
  `AH_REQUEST_FIXTURES` (each only when unset), so the
  launcher, the recorder and the daemon it starts agree; setting one of them for a launch
  (`AH_REQUEST_FIXTURES=1 ah claude`) overrides the configuration for that launch.
- `llm-proxy.direct-agents` and `llm-proxy.unserved-agents` scope remote mode per agent
  (decision Q31,
  [Remote-LLM-Proxy-Launch.md § Which agents remote mode applies to](Remote-LLM-Proxy-Launch.md#which-agents-remote-mode-applies-to-decision-q31)).
  Neither turns remote mode on. A direct launch they select is the launch `ah` makes without
  `llm-proxy.url`: the device's own login and the local capture proxy. Every other refusal
  (token, CA, reachability, an account the proxy has but cannot present, an `--account` it
  lacks) still fails the launch. The server has its own key of the same name
  ([`[llm-proxy]` Section (server)](#llm-proxy-section-server)).

### `[llm-proxy]` Section (server)

The REST server's side of the remote LLM proxy rules ([Remote-LLM-Proxy-Trust.md § Device
authentication](Remote-LLM-Proxy-Trust.md#device-authentication)). The server reads the section
from its own configuration:

- `ah-rest-server` from its TOML file (`ah-rest-server --config`; `TomlLlmProxyConfig`,
  `crates/ah-rest-server/src/config.rs`, `deny_unknown_fields`);
- `ah server start` (the self-hosted fleet hub, and every other server it runs) from the `ah`
  configuration it loads at start, where the key is the device key of the same name
  ([`[llm-proxy]` Section](#llm-proxy-section)). The server takes it only from the system and
  user configuration files, the environment and the command line (`ah --config`), the layers
  the operator running the server controls; a value set by a repository, workspace or database
  layer is ignored with a warning and the refusal stays on. A hub configured with it logs a
  warning at start that tokens are issued in clear text to other hosts.

Both servers apply the section through one method (`ServerConfig::apply_llm_proxy_section`),
so they read the same keys. The configuration is read once, at start.

| Key                              | Type          | Purpose                                                                                                                                                                                                                                                                                                                  | Default |
| -------------------------------- | ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------- |
| `llm-proxy.allow-plain-http`     | boolean       | Issue device and service proxy tokens to requests that reached the server over plain HTTP from another host (otherwise `403 llm_proxy_plain_http_refused`). Only for a network that protects the traffic itself.                                                                                                         | `false` |
| `llm-proxy.persist-usage`        | boolean       | Commit each usage record the remote proxy posts as a database row before answering the post, so a hub restart, or a session no recorder reads, loses none ([LLM-Request-Capture.md LRC-REQ7](LLM-Request-Capture.md#lrc-req7)). Off, the records are kept in memory only, as before. A highly available hub needs it on. | `false` |
| `llm-proxy.usage-retention-days` | integer (≥ 1) | With `persist-usage` on, how many days a stored usage record is kept after it was written; a session's records also go with the session.                                                                                                                                                                                 | `30`    |

```toml
[llm-proxy]
allow-plain-http = true   # the hub is reached over an encrypted overlay only
persist-usage = true      # keep the proxy's usage records across a hub restart
# usage-retention-days = 30
```

### `[experimental]` Section

`experimental.plugins` (boolean, off) — master gate for the Plugin Framework
(`ExperimentalConfig`, `crates/ah-config-types/src/experimental.rs`;
`deny_unknown_fields`).

### `[monitoring]` Section

The request-capture profile (`MonitoringConfig`,
`crates/ah-config-types/src/monitoring.rs`; `deny_unknown_fields`). Besides the
third-party-floor keys above, it holds the opt-in that keeps a session's full
LLM traffic in its AHR file
([Halt-Discovery.md § LLM traffic capture in AHR](Halt-Discovery.md#llm-traffic-capture-in-ahr)).

| Key                                    | Type                                                    | Purpose                                                                                     | Default  |
| -------------------------------------- | ------------------------------------------------------- | ------------------------------------------------------------------------------------------- | -------- |
| `monitoring.record-llm-traffic-in-ahr` | boolean                                                 | Write every request and response exchanged through the LLM proxy, redacted, to the AHR file | `false`  |
| `monitoring.llm-traffic-max-bytes`     | byte size (integer, or `"2GiB"`, `"512MiB"`, `"100MB"`) | Per-session cap on that capture; a notice is recorded when it is reached                    | `"2GiB"` |

Both are **security-critical** keys
([monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor)):
`record-llm-traffic-in-ahr` is `BoolSafe(false)` with the safe value as the
default, so only a trusted scope (user, system) can turn it on and a
repository's `.agents/config.toml` can only turn it off; under a third-party
grant the floor pins it `false` and the capture proxy refuses the launch with
`ahr_raw_body_capture_forbidden`. `llm-traffic-max-bytes` has no order: a
repository's value counts only where no trusted scope sets one. The launcher passes
the floored value to the capture proxy as `--record-llm-traffic-in-ahr` and
`--llm-traffic-max-bytes`; `ah agent replay --print-llm-traffic` prints what
was captured.

### `[anti_halting.proxy_silence]` Section

The LLM proxy's session-silence detector
([Halt-Discovery.md § Session silence detection](Halt-Discovery.md#session-silence-detection),
HD-REQ2), typed by `ProxySilenceSettings` in
`crates/ah-command-trace-server/src/anti_halting/config.rs` with the rest of
`[anti_halting]` (which
[Agent-Anti-Halting.md § Configuration](Agent-Anti-Halting.md) documents).

| Key                                          | Type                                        | Purpose                                                                      | Default    |
| -------------------------------------------- | ------------------------------------------- | ---------------------------------------------------------------------------- | ---------- |
| `anti_halting.proxy_silence.enabled`         | boolean                                     | Watch the session for silence at all                                         | `true`     |
| `anti_halting.proxy_silence.threshold`       | duration text (`"250ms"`, `"30s"`, `"10m"`) | How long without an LLM request before the session counts as silent          | `"10m"`    |
| `anti_halting.proxy_silence.on_silence`      | `"notify"` \| `"investigate"`               | What to do with an incident; `investigate` launches an investigating session | `"notify"` |
| `anti_halting.proxy_silence.unattended_only` | boolean                                     | Suppress a `turn_ended` silence in a session a person is watching            | `true`     |

The detector is on by default and notifies (Halt-Discovery HD-REQ8):
`enabled = false` turns it off, and `on_silence = "investigate"` must be asked
for.

`threshold` **requires a unit**, like every other `[anti_halting]` duration: a
bare number is refused. An `on_silence` this build cannot act on is reported
through `settings_notices`, with every other unsupported key under the
subsection, and the incident is only notified.

`on_silence` is a **security-critical** key
([monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor)):
its lattice is `investigate` → `notify`, `notify` is both the default and the
safe rung, so a repository's or workspace's `.agents/config.toml` may only
ever set `notify` and a request for `investigate` from one is clamped. The
reason is what `investigate` does — by
[Halt-Discovery.md § Investigation of silent sessions](Halt-Discovery.md#investigation-of-silent-sessions)
it launches an agent session on a time budget that reads the stalled
session's evidence and **files issues into a repository**. `enabled`,
`threshold` and `unattended_only` carry no floor: they decide only whether,
and how soon, an incident is recorded, so a repository may set them.

The **underscore spelling is the only one** this subsection accepts. The
other `[anti_halting]` subsections take a kebab alias; this one does not,
because the floor matches the literal dotted path a layer wrote and a second
accepted spelling of a floored key would be a bypass. A kebab spelling is
reported through `settings_notices` and ignored.

The launcher passes the resolved settings — `on_silence` read through the
floor — to the capture proxy as `--proxy-silence-threshold`,
`--proxy-silence-on` and `--proxy-silence-unattended-only`. Only an action
this build performs is passed: a spelling it does not perform is reported by
`settings_notices` rather than travelling to a proxy and a recorder that
cannot act on it.

### `[anti_halting.proxy_silence.investigator]` Section

What `on_silence = "investigate"` launches
([Halt-Discovery.md § Investigation of silent sessions](Halt-Discovery.md#investigation-of-silent-sessions),
HD-REQ3), typed by `InvestigatorSettings` beside `ProxySilenceSettings`.

| Key                                                        | Type          | Purpose                                                  | Default    |
| ---------------------------------------------------------- | ------------- | -------------------------------------------------------- | ---------- |
| `anti_halting.proxy_silence.investigator.agent`            | string        | The agent that investigates; one of the direct launchers | `"claude"` |
| `anti_halting.proxy_silence.investigator.model`            | string        | The model it runs; empty leaves the agent's own          | `""`       |
| `anti_halting.proxy_silence.investigator.max_concurrent`   | integer       | Investigations of **one** stalled session at once        | `1`        |
| `anti_halting.proxy_silence.investigator.cooldown`         | duration text | How soon this session may be investigated again          | `"1h"`     |
| `anti_halting.proxy_silence.investigator.time_budget`      | duration text | How long one investigation may run                       | `"30m"`    |
| `anti_halting.proxy_silence.investigator.issue_repository` | string        | Where bug reports are filed; empty files none            | `""`       |
| `anti_halting.proxy_silence.investigator.prompt_file`      | string        | A file of the operator's instructions for the task       | `""`       |

Both durations require a unit, like `threshold`. The table takes the
**underscore spelling only**, for the same reason the parent does, and a key
it does not know is reported through `settings_notices`.

`agent` is an allowlist of the direct launchers (`claude`, `codex`, `goose`,
`grok`, `muse`, `opencode`), every one of which sandboxes by default. A value
outside it falls back to the default; `ah agent start`, whose sandbox default
is the opposite, is deliberately not on the list.

`issue_repository` is tilde-expanded (`~/ah/dev/agent-harbor` works) and must
be absolute after expansion. A relative value files no bug report rather than
resolving against the investigation's scratch directory, because the value
becomes a writable carve-out in an otherwise sealed sandbox and the task must
name the same path the sandbox opened.

`prompt_file` (Halt-Discovery HD-REQ9) names a file whose text is added to
the investigation's task, after Agent Harbor's own instructions, which it
does not lift: the verdict is still written the same way and the writable
set is still the scratch directory and `issue_repository`. It is
tilde-expanded and must be absolute; the file must be a regular file of UTF-8
text with no NUL byte, not empty or only whitespace, at most 32 KiB. The launcher reads it at launch when the
session would be investigated, and the recorder again for each
investigation, so an edited file reaches running sessions. A file that fails
at launch is reported, naming the key, and the session's silences are only
notified; one that fails later skips that one investigation, reported the
same way. The full rules are in
[Halt-Discovery.md § The operator's prompt file](Halt-Discovery.md#the-operators-prompt-file).

Both floors, `on_silence`'s and this table's, read the spelling of
`[anti_halting]` the merged read uses; when the configuration holds both
spellings, the kebab table is ignored and reported (SEC-923); the
trusted-only keys of
[`[anti_halting.overload_resume]`](#anti_haltingoverload_resume-section)
are the exception (SEC-1043).

**The whole table is read from trusted scopes only.** It is not a set of
individually floored keys: the `repo`, `repo-user` and un-enrolled
workspace-file layers are dropped from this subsection before it is read, so a
key added to it later is covered on the day it is added rather than defaulting
to having no floor at all. The rule is the subsection's because every key in it
shapes something `on_silence`'s own floor exists to bound — `issue_repository`
becomes a writable mount, `agent` decides what runs, and `max_concurrent = 0`,
`cooldown = "9999h"` or `time_budget = "1s"` each **suppress** the
investigation, which the `investigate → notify` lattice does not stop because
it is monotonic in the other direction. There is no order over repository
paths or agent names to clamp to, so the verdict is the one
§ "Security-critical keys and the monotonic policy floor" already names for
the routing-rule attributes: an untrusted scope's value is not read.

They do not travel through the proxy, which carries only the `on_silence`
choice. The launcher resolves and floors them and hands them to the recorder
(`ah agent record --silence-investigator <json>`); an `ah agent record` given
none, as on the unattended path that records `ah agent start`, resolves them
from its own configuration through the same floors. The recorder owns the launch
because it holds the session's AHR file and is the only process that exists
for exactly one stalled session and for the whole of its life — which is also
what makes `max_concurrent` and `cooldown`, both per stalled session,
enforceable.

### `[anti_halting.overload_resume]` Section

How the recorder resumes a session that a provider overload stopped after
the proxy handed the overload back to the agent
([Halt-Discovery.md § Resuming after an overload the proxy could not absorb](Halt-Discovery.md#resuming-after-an-overload-the-proxy-could-not-absorb),
HD-REQ6), typed by `OverloadResumeSettings` beside `ProxySilenceSettings`.

| Key                                           | Type                                       | Purpose                                                                 | Default           |
| --------------------------------------------- | ------------------------------------------ | ----------------------------------------------------------------------- | ----------------- |
| `anti_halting.overload_resume.max_attempts`   | integer (0 to 4294967295)                  | Scheduled wakes an episode may take; `0` disables overload resume       | `1000`            |
| `anti_halting.overload_resume.first_interval` | duration text (`"30s"`, `"2m"`, `"1h30m"`) | The first wait after the stopped turn; the wait doubles after each wake | `"2m"`            |
| `anti_halting.overload_resume.max_interval`   | duration text                              | The longest wait; the schedule stays here once the doubling reaches it  | `"15m"`           |
| `anti_halting.overload_resume.prompt`         | string                                     | What the recorder types into the session to resume it                   | the spec's prompt |
| `anti_halting.overload_resume.max_hold`       | duration text                              | The longest the proxy holds one agent turn on overloads, all re-sends   | `"60m"`           |

Every duration **requires a unit**, like every other `[anti_halting]`
duration: a bare number is refused. The table also refuses a
`first_interval` of zero, a `first_interval` longer than `max_interval`, a
`max_hold` under 1 ms (zero included: the cap reaches the proxy in whole
milliseconds, where a shorter one would read `0`, which means no cap), an
empty `prompt` and a `max_attempts` that is not a whole number in range.

`max_hold` (HD-REQ7) is not part of the recorder's schedule: `ah agent
record` declares it to the capture proxy of the command it records, which
hands each overload of a turn held that long back to the agent at once, so
the resume takes over
([Halt-Discovery.md § One turn's hold is capped](Halt-Discovery.md#one-turns-hold-is-capped)).
Each turn has the whole of it: the recorder tells the proxy when it types
the resume prompt or a human types, and the proxy counts that turn afresh.
It is declared only while the resume is on (`max_attempts` above zero).
A refused value makes the `[anti_halting]` table unusable, as any value of
the wrong type there does: the recorder says so, naming the key, and runs
with the defaults (overload resume on). A key the table does not know is
reported through `settings_notices`.

`prompt`, `max_attempts` and `max_hold` are **read from trusted scopes
only**, by the same mechanism as
[`[anti_halting.proxy_silence.investigator]`](#anti_haltingproxy_silenceinvestigator-section):
for each, the value of the highest-precedence layer that is not untrusted
(the `repo`, `repo-user` and un-enrolled workspace-file layers are dropped),
or the default. `prompt` is typed into the session as Agent Harbor's own
input, `max_attempts = 0` turns the resume off, and `max_hold` trades the
proxy's absorption against the resume in either direction, so a
repository's `.agents/config.toml` may set none of them: its value is
ignored and reported, naming the key. The user's and the system's
configuration and the invoking user's `ah --config` may set them. They are
read from those layers in either spelling of `[anti_halting]`, the spelling
the merged read uses deciding a key written in both, and each on its own: a
value that cannot be used costs only that key, which takes its default,
and an `[anti_halting]` table the recorder cannot read does not cost them
(SEC-1043). There is no safe value to fall back to for any of the three,
so a trusted value is the only correct one. `first_interval` and
`max_interval` carry no floor. The **underscore spelling is the only one** the table accepts, for
the same reason `[anti_halting.proxy_silence]` gives: the floor matches the
literal dotted path. A kebab spelling is reported and ignored.

The launcher reads the table with the rest of `[anti_halting]`, applies the
floor, and hands the recorder the validated values (`ah agent record` and the direct launchers
alike); with `max_attempts = 0` a turn that ends after a hand-off opens no
episode.

### `[breakage-reports]` Section

Opt-in breakage reports to the Agent Harbor maintainers
(`BreakageReportsConfig`, `crates/ah-config-types/src/breakage_reports.rs`;
`deny_unknown_fields`). The behaviour is
[Breakage-Ingestion-API.md § Configuration keys](Breakage-Ingestion-API.md#configuration-keys).

| Key                           | Type            | Purpose                                                              | Default                        |
| ----------------------------- | --------------- | -------------------------------------------------------------------- | ------------------------------ |
| `breakage-reports.enabled`    | boolean         | Send reports; `true` without a consent receipt sends nothing         | `false`                        |
| `breakage-reports.dry-run`    | boolean         | Build, aggregate and log reports, never send them                    | `false`                        |
| `breakage-reports.endpoint`   | string (URL)    | The ingest report route; `https://`, or `http://` to a loopback host | none (hosted origin undecided) |
| `breakage-reports.subsystems` | array of string | Subsystems allowed to report                                         | every registered subsystem     |

All four are **security-critical** keys
([monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor)):
`enabled` is `BoolSafe(false)` with the safe value as the default, `dry-run`
`BoolSafe(true)`, `endpoint` `TrustedScopesOnly` and `subsystems`
`GrowIsRelaxing`. The generic loader does not apply the floor; the client's
consent gate (`ah_breakage_report::client::ConsentGate`) resolves them through
`apply_policy_floor` and is their only reader. An administrator forces
reporting off with `enabled = false` and
`enforced = ["breakage-reports.enabled"]` in the system file; there is no
force-on. `AH_DISABLE_BREAKAGE_REPORTS` (any value) and `DO_NOT_TRACK=1`
disable reporting in a process; both are read by hand, since the `AH_*`
mapping does not map nested keys.

### `[semantic-index]` Section

The Semantic Index and its embedding provider (`SemanticIndexConfig`,
`crates/ah-config-types/src/semantic_index.rs`; `deny_unknown_fields`). The
behaviour is
[Semantic-Index.md § Configuration](Semantic-Index.md#configuration).

| Key                                     | Type    | Purpose                                                                  | Default                 |
| --------------------------------------- | ------- | ------------------------------------------------------------------------ | ----------------------- |
| `semantic-index.backend`                | string  | The index backend; only `sqlite` is implemented                          | `sqlite`                |
| `semantic-index.db-path`                | string  | The index database, relative to the repository root                      | `.ah/semantic-index.db` |
| `semantic-index.embedding-provider`     | string  | `local`, `openai-compatible` or `none`                                   | `local`                 |
| `semantic-index.embedding-model`        | string  | The local model, or the model an endpoint is asked for                   | `all-MiniLM-L6-v2`      |
| `semantic-index.embedding-dim`          | integer | The endpoint model's vector dimension (required with an endpoint)        | the local model's       |
| `semantic-index.embedding-endpoint`     | string  | OpenAI-compatible API base URL; `https://`, or `http://` to loopback     | none                    |
| `semantic-index.embedding-api-key-env`  | string  | Environment variable holding the endpoint's bearer token                 | none                    |
| `semantic-index.embedding-api-key-file` | string  | File holding the endpoint's bearer token (`~` expanded); wins over `env` | none                    |
| `semantic-index.bm25-weight`            | number  | Weight of keyword ranking in hybrid fusion                               | `0.5`                   |
| `semantic-index.vector-weight`          | number  | Weight of vector ranking in hybrid fusion                                | `0.5`                   |
| `semantic-index.max-results`            | integer | Results `ah search` returns without `--limit`                            | `10`                    |
| `semantic-index.chunk-size`             | integer | Words per chunk                                                          | `512`                   |
| `semantic-index.chunk-overlap`          | integer | Words repeated between the windows of a long section                     | `64`                    |

`embedding-endpoint` and the two key references are **security-critical**
`TrustedScopesOnly` keys
([monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor)).
`ah search` resolves the section from the layers of its repository, and the
daemon from the host's own layers. The generic loader does not apply the
floor; `ah_config_types::semantic_index::resolve_semantic_index` does, and is
the section's only reader.

`db-path` from a repository's own layers (the untrusted tier) must name a file
inside the repository's state directory `.ah/`, by a relative path that stays
there once `.` and `..` are resolved and whose names hold no `:` (a drive or a
stream on Windows); any other value is ignored and reported,
and a lower layer's value or the default stands. A trusted scope's value is
used as written. See
[Semantic-Index.md § Configuration](Semantic-Index.md#configuration).

### `[telemetry]` Section

OpenTelemetry export (`[telemetry.otel]`, `OtelConfig`,
`crates/ah-config-types/src/telemetry.rs`). The keys, validation and
behaviour are
[OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md)
§ "Turnkey Vendor Presets & Configuration" and § "Exporter Lifecycle". Which
layers decide the table depends on the process:

- **An `ah` command** resolves it from its layered configuration and hands it
  to what it launches (`AH_TELEMETRY_OTEL`). A table it inherited instead is
  still bound by the `enforced` pins of its own `configured`-tier layers
  ([Non-overridable pins](#non-overridable-pins-generalized)), so an
  `AH_TELEMETRY_OTEL` exported in a shell cannot override an organization's
  pinned endpoint.
- **The daemon** reads it once, at startup, from the host's own layers
  (system, user, environment), never from a workspace or repository its
  working directory is in, and ignores an inherited `AH_TELEMETRY_OTEL`: it
  is shared by every repository on the host (the rule
  `daemon.idle-timeout-secs` follows).
- **A session the daemon launches** gets the table of its own configuration
  (its organization's and team's database layers over its workspace's file
  layers, with their pins), and never the daemon's.

The export settings are
[security-critical keys](#security-critical-keys-and-the-monotonic-policy-floor)
(OpenTelemetry-Observability-Export M6; approved 2026-11-12 by the operator,
relayed by fm-mgr). They are honoured only from **trusted layers** — the
system and user files, the organization, team, workspace and repository
database layers, a workspace file at its enrolled revision, and the invoking
user's own `AH_*` variables, `--config` and flags — never from a
repository's in-tree `.agents/config.toml` or `.agents/config.user.toml`, or
an unenrolled workspace file:

| Keys                                                                                                                              | Lattice             | A repository may              |
| --------------------------------------------------------------------------------------------------------------------------------- | ------------------- | ----------------------------- |
| `preset`, `protocol`, `endpoint`                                                                                                  | `TrustedScopesOnly` | nothing: its value is ignored |
| `public_key_env`, `public_key_file`, `secret_key_env`, `secret_key_file`, `api_key_env`, `api_key_file`, each `headers_env` entry | `TrustedScopesOnly` | nothing: its value is ignored |
| `tenant_id`, `dataset`                                                                                                            | `TrustedScopesOnly` | nothing: its value is ignored |
| `include_prompts`, `include_tool_arguments`, `include_command_args`, `include_command_output`                                     | `BoolSafe(false)`   | turn a switch off, never on   |
| `hash_account_names`                                                                                                              | `BoolSafe(true)`    | turn hashing on, never off    |
| `enabled`, `service_name`, `environment`, queue and timing keys                                                                   | ordinary preference | set it                        |

`preset` and `protocol` are in the first row because the preset chooses the
default endpoint and the environment variables read as credentials
(`LANGFUSE_SECRET_KEY`, `DD_API_KEY`, `HONEYCOMB_API_KEY`, …), and `tenant_id`
and `dataset` route the data within a collector. `service_name` and
`environment` only label what the trusted endpoint receives, so they stay a
repository's to set.

Unlike most security-critical keys, the rule is applied by the configuration
loader itself (`config_core::otel_floor`), at the end of every resolution, so
every reader of the merged table gets it: `ah` at startup, the daemon's host
layers, the REST executor's per-session resolution (with its organization's
and team's database layers), and the trusted pins re-applied over an
inherited `AH_TELEMETRY_OTEL`. A repository's `enabled = true` with no
endpoint left (none set by a trusted layer, and no trusted preset with a
canonical one) is turned off there and exports nothing. An ignored value is
never an error: the loader writes a warning naming the key and the layer
(never the value) to standard error once per process, the daemon's executor
logs the keys per session, and `ah config --explain-security` lists each
key with its requested and effective value — `headers_env` one entry per
header (`telemetry.otel.headers_env.<header>`), since each entry is decided
on its own — and reports a key whose only value came from a repository as
unset, not as a refused launch. A repository may not pin these keys
(`PinRefusal::SecurityCritical`). An organization that must also keep a
repository from switching export on pins `telemetry.otel.enabled` in a
trusted layer.

### `[plugin-host]` Section

The trusted plugin-host policy (Plugin Framework X10;
`PluginHostPolicyConfig`, `crates/ah-config-types/src/plugin_host.rs`;
`deny_unknown_fields`): restart, crash-window, circuit, deadline, I/O and
resource limits for every plugin child an owner — the unified daemon, each
foreground Active Proxy — supervises. Normative behaviour:
[Plugin-Framework.md → Trusted `[plugin-host]` policy](Plugin-Framework.md#trusted-plugin-host-policy).

**Trusted scopes only.** The table may be set from every scope whose
`Scope::trust_tier` is `configured` or `invoking-user` (see
[Security-critical keys and the monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor)):
the system and user files, the database layers, `--config` and flags (`AH_*`
environment variables are accepted too, but their flat keys cannot express a
table).
A repository's `.agents/config.toml` (`repo`) or `.agents/config.user.toml`
(`repo-user`) that sets **any** `[plugin-host]` key — even to a stricter value —
is refused (`plugin_host_untrusted_scope`), and no plugin child starts until it
is removed; a value such a layer wrote that a trusted scope's pin (`enforced`)
masked never reaches the resolved configuration and is not refused. Such a
layer's own pin cannot veto the table either: an untrusted pin binds only keys
the layer sets ([Non-overridable pins](#non-overridable-pins-generalized)), and
setting one is the refusal. A plugin
manifest may only _request_ tighter values for the requestable keys, never
through configuration. The loader is `ah_plugin_host::config::effective_policy`.
`ah config set plugin-host.<key> <integer>` writes an integer into a trusted
scope ([Typed values on the command line](#typed-values-on-the-command-line))
and refuses the repository scopes.

**Every key is optional** and takes its default; every value must lie within
its hard floor and ceiling (the JSON Schema states both as `minimum` /
`maximum`), and the combination must be satisfiable:
`restart-max-delay-ms ≥ restart-initial-delay-ms` and
`max-in-flight ≤ queue-capacity`. An unknown key, a non-integer or an
out-of-bounds value is refused rather than ignored: a file layer whose
`[plugin-host]` content fails the schema is not loaded (the usual warning), and
because running on the remaining layers would silently replace the operator's
policy with defaults, the policy itself is then refused
(`plugin_host_layer_rejected`); values from layers the schema does not check
(database layers, flags) are checked when the policy is built
(`plugin_host_unknown_key`, `plugin_host_not_an_integer`,
`plugin_host_invalid_policy`).

| Key                                       | Default    | Hard floor | Hard ceiling | Stricter | Requestable | Purpose                                                                                               |
| ----------------------------------------- | ---------- | ---------- | ------------ | -------- | ----------- | ----------------------------------------------------------------------------------------------------- |
| `plugin-host.restart-initial-delay-ms`    | 250        | 10         | 60000        | higher   | yes         | First restart delay after a crash; doubles per consecutive restart                                    |
| `plugin-host.restart-max-delay-ms`        | 30000      | 10         | 3600000      | higher   | yes         | Cap on the restart delay; also the open-circuit cool-down before a half-open probe                    |
| `plugin-host.restart-jitter-percent`      | 20         | 0          | 100          | —        | no          | Downward jitter of every delay, as a percentage of it                                                 |
| `plugin-host.crash-window-ms`             | 60000      | 100        | 86400000     | higher   | yes         | Sliding window in which crashes count toward `max-crashes`                                            |
| `plugin-host.max-crashes`                 | 5          | 1          | 1000         | lower    | yes         | Crashes within the window that open the circuit (persistent crash-loop condition)                     |
| `plugin-host.restart-budget`              | 20         | 0          | 10000        | lower    | yes         | Restarts allowed per crash episode; exhaustion halts the child until reset                            |
| `plugin-host.stable-recovery-ms`          | 60000      | 10         | 86400000     | higher   | yes         | Continuous ready time that ends an episode and clears the condition                                   |
| `plugin-host.handshake-timeout-ms`        | 10000      | 10         | 300000       | lower    | yes         | Bound on spawn-to-handshake-accepted                                                                  |
| `plugin-host.request-deadline-ms`         | 30000      | 1          | 3600000      | lower    | yes         | Default and maximum per-request deadline (queueing included)                                          |
| `plugin-host.shutdown-grace-ms`           | 2000       | 0          | 60000        | lower    | yes         | Graceful shutdown window before the process tree is killed                                            |
| `plugin-host.deadline-misses-before-kill` | 3          | 1          | 1000         | lower    | yes         | Consecutive deadline misses after which the child is killed as hung                                   |
| `plugin-host.abandon-grace-ms`            | 5000       | 10         | 300000       | lower    | yes         | How long an abandoned, already-written request may stay unanswered                                    |
| `plugin-host.stderr-max-bytes`            | 65536      | 0          | 16777216     | lower    | yes         | Bytes of stderr tail retained per child                                                               |
| `plugin-host.max-line-bytes`              | 1048576    | 1024       | 67108864     | lower    | yes         | Maximum NDJSON line in either direction                                                               |
| `plugin-host.max-json-depth`              | 64         | 2          | 128          | lower    | yes         | Maximum JSON nesting of an inbound message                                                            |
| `plugin-host.queue-capacity`              | 64         | 1          | 65536        | lower    | yes         | Requests admitted per child (queued plus in flight)                                                   |
| `plugin-host.max-in-flight`               | 8          | 1          | 4096         | lower    | yes         | Requests written but not yet answered (the handshake may only narrow it)                              |
| `plugin-host.inbound-queue-capacity`      | 1024       | 1          | 65536        | lower    | yes         | Child-originated messages buffered for the owner                                                      |
| `plugin-host.memory-max-bytes`            | 1073741824 | 16777216   | 68719476736  | lower    | yes         | Memory ceiling (Windows: Job committed memory of the tree; Linux: `RLIMIT_DATA`; macOS: not enforced) |

Durations are milliseconds and sizes bytes. "Stricter" is the direction a
manifest request may move a value (`lower` for ceilings, budgets and deadlines;
`higher` for delays, windows and the recovery interval).

```toml
[plugin-host]
restart-initial-delay-ms = 250
max-crashes = 5
queue-capacity = 64
memory-max-bytes = 536870912
```

This table and the generated schema's `plugin-host` property are kept in
agreement by `crates/ah-plugin-host/tests/layered_config.rs` (both directions:
every knob documented here with its default and bounds, and no key here that
is not a knob).

### `[sharing]` Section

Session-sharing policy (`SharingConfig`, `crates/ah-config-types/src/sharing.rs`);
see [Session-Sharing.md](Session-Sharing.md) for behavior.

| Key                         | Type                                                  | Purpose                                                                                         | Default                          |
| --------------------------- | ----------------------------------------------------- | ----------------------------------------------------------------------------------------------- | -------------------------------- |
| `sharing.share-base-url`    | string                                                | Dedicated share origin                                                                          | falls back to `service-base-url` |
| `sharing.default-scope`     | enum (`org_members`\|`signed_in`\|`anyone_with_link`) | Default audience scope                                                                          | narrowest                        |
| `sharing.max-scope`         | enum                                                  | Operator ceiling on share scope                                                                 | none                             |
| `sharing.redact-categories` | table                                                 | External-share redaction opt-ins: `file-paths`, `file-content`, `tool-output` (bool, all false) | off                              |

### `[inbound-email]` Section

Where the deployment's agent mailboxes live (`InboundEmailConfig`,
`crates/ah-config-types/src/inbound_email.rs`; `deny_unknown_fields`). The address
model is specified in [Communication-Channels.md §"Inbound email: agent mailboxes"](Communication-Channels.md#inbound-email-agent-mailboxes);
the keys are parsed by `ah_credentials::inbound_address::AddressTemplate::from_config`.
Set **exactly one** of the two keys:

| Key                              | Type   | Purpose                                                                                                                                                               | Default |
| -------------------------------- | ------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- |
| `inbound-email.mail-domain`      | string | Dedicated inbound mail domain; addresses are `{slug}.{purpose}@<mail-domain>`. The hosted platform sets `mail.agent-harbor.com`.                                      | none    |
| `inbound-email.address-template` | string | Self-hosted address template: `"{slug}.{purpose}@ah.example.com"`, slug-less `"{purpose}@ah.example.com"`, or plus-addressing `"agents+{slug}.{purpose}@example.com"` | none    |

```toml
[inbound-email]
address-template = "agents+{slug}.{purpose}@example.com"
```

- Setting both keys is a configuration error (the address shape would be ambiguous).
- Setting neither means the deployment has no inbound mailboxes: features that need
  one (the `email_channel` enrollment factor, login-link forwarding) refuse with an
  error naming these keys. There is no built-in default domain.
- The template grammar is `[<mailbox>+]["{slug}."]"{purpose}"@<domain>`: the only
  placeholders are `{slug}` and `{purpose}`; `{purpose}` is required and ends the local
  part; `{slug}` is optional and, when present, is followed directly by `.`; the only
  literal text allowed before them is a plus-addressing mailbox prefix ending in `+`;
  the domain is a plain DNS name without placeholders. Templates are case-insensitive and
  normalised to lowercase. Anything else is refused when the template is parsed.

Six further keys (three of them ☐ planned) tune the server's provider-neutral inbound message API
(`POST /api/v1/inbound-email/messages`, [Communication-Channels.md §"The inbound
message API"](Communication-Channels.md#inbound-email-agent-mailboxes)). The server
reads the whole section from its own TOML file (`ah-rest-server --config`) and refuses
to start when a value is out of range:

| Key                                         | Type    | Purpose                                                                                                                                 | Default           |
| ------------------------------------------- | ------- | --------------------------------------------------------------------------------------------------------------------------------------- | ----------------- |
| `inbound-email.max-message-bytes`           | integer | Largest raw message the API accepts; larger requests are answered `413`. 65536 to 104857600.                                            | 26214400 (25 MiB) |
| `inbound-email.signature-window-seconds`    | integer | How far a request's signature timestamp may be from the server clock, either way. 30 to 3600.                                           | 300               |
| `inbound-email.adapter-requests-per-minute` | integer | Front-door rate limit of one configured, unrevoked adapter key. ☐ Planned: charged only after the signature has verified. 1 to 1000000. | 3000              |
| `inbound-email.bad-signatures-per-minute`   | integer | ☐ Planned. Failed signatures allowed for one pair of key id and client address; past it the pair gets `429`. 1 to 1000000.              | 60                |
| `inbound-email.max-unverified-reads`        | integer | ☐ Planned. Request bodies read at the same time before their signatures are checked. 1 to 1024.                                         | 32                |
| `inbound-email.max-unverified-bytes`        | integer | ☐ Planned. Bytes that these bodies may hold together before their signatures are checked.                                               | 268435456         |

A self-hosted deployment may also have the server poll a dedicated catch-all mailbox
of its mail domain over IMAP ([Communication-Channels.md §"IMAP source"](Communication-Channels.md#inbound-email-agent-mailboxes);
setup in [docs/operations/inbound-email-self-hosted.md](../docs/operations/inbound-email-self-hosted.md)).
The `[inbound-email.imap]` table (`InboundEmailImapConfig`; `deny_unknown_fields`)
needs an address template, and the server refuses to start when it is invalid:

| Key                                        | Type    | Purpose                                                                                                                                         | Default                   |
| ------------------------------------------ | ------- | ----------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------- |
| `inbound-email.imap.host`                  | string  | IMAP server host name (required)                                                                                                                | none                      |
| `inbound-email.imap.username`              | string  | Login of the catch-all mailbox (required)                                                                                                       | none                      |
| `inbound-email.imap.port`                  | integer | IMAP port                                                                                                                                       | 993 with TLS, 143 without |
| `inbound-email.imap.tls`                   | boolean | Implicit TLS (IMAPS), verified against the system trust store; `false` only for a local server or TLS proxy                                     | `true`                    |
| `inbound-email.imap.mailbox`               | string  | Folder to poll                                                                                                                                  | `INBOX`                   |
| `inbound-email.imap.recipient-header`      | string  | Trace header naming the original envelope recipient (topmost occurrence only): `delivered-to`, `x-original-to`, `envelope-to`, `x-forwarded-to` | `delivered-to`            |
| `inbound-email.imap.poll-interval-seconds` | integer | Seconds between polls. 5 to 3600.                                                                                                               | 30                        |

```toml
[inbound-email]
address-template = "{slug}.{purpose}@ah.example.com"

[inbound-email.imap]
host = "imap.gmail.com"
username = "catchall@mailhost.example.com"
```

Two keys govern the login mailboxes users set up through `/api/v1/login-mailboxes`
([Email-Login-Link-Forwarding.md § Production Login-Mailbox Entry Point](Email-Login-Link-Forwarding.md#production-login-mailbox-entry-point)).
The server validates them at startup and refuses to start on a malformed entry.

| Key                                          | Type            | Purpose                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | Default |
| -------------------------------------------- | --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- |
| `inbound-email.max-login-mailboxes-per-user` | integer         | How many login mailboxes one user may set up; bounds `inbound_login_addresses`, which has no expiry of its own. 1 to 1000.                                                                                                                                                                                                                                                                                                                                                                              | 50      |
| `inbound-email.login-sender-profiles`        | array of tables | Deployment-defined sender profiles a pending login may name, added to the built-in `claude`, `openai`, `cursor`, `google-forwarding-confirmation`, `yahoo-forwarding-confirmation` and `proton-forwarding-confirmation` (which cannot be redefined). Each entry (`deny_unknown_fields`) has `name` (lowercase `[a-z0-9]` joined by single `-`, at most 64), `sender-domains` (1 to 16 authenticated DKIM signing domains, matched exactly) and an optional `subject-contains` (at most 200 characters). | none    |

```toml
[inbound-email]
mail-domain = "mail.agent-harbor.com"
max-login-mailboxes-per-user = 50

[[inbound-email.login-sender-profiles]]
name = "acceptance"
sender-domains = ["agent-harbor.com"]
```

The adapter keys that sign requests to the API, the key that encrypts login mail
held for a pending login, the IMAP mailbox password and the relay providers' webhook
secrets are secrets and are **not** configuration keys: the server reads them from its
runtime-secret environment (`AH_INBOUND_EMAIL_KEYS`, `AH_INBOUND_EMAIL_REVOKED_KEY_IDS`,
`AH_INBOUND_LOGIN_MAIL_KEY`, `AH_INBOUND_EMAIL_IMAP_PASSWORD`,
`AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY`, `AH_INBOUND_EMAIL_SENDGRID_VERIFICATION_KEY`
(a signature public key, configured with the secrets),
`AH_INBOUND_EMAIL_POSTMARK_BASIC_AUTH`; see Communication-Channels.md). A relay
provider's endpoint is enabled by its secret.

### `[captcha-solver]` Section

The captcha-solver provider `ah browser` may use for an agent session that
holds the captcha capability (`CaptchaSolverSection`,
`crates/ah-config-types/src/captcha_solver.rs`; `deny_unknown_fields`). The
behaviour is specified in
[Browser-Command.md §"Solving a captcha"](Browser-Automation/Browser-Command.md#solving-a-captcha).
**No provider is configured by default**: without the section, or without
`provider`, every captcha goes to the person. Only the user's, the
organization's, the system's, the environment's and the command line's layers
may set it; a repository or workspace layer's section is ignored and
reported. A later layer's section replaces an earlier one as a whole, except
the caps, which are read from their own layers whichever section is in effect
(a section that sets only caps names no provider and replaces none):
`monthly-cap-minor` in the organization's layer is the organization's cap and
in the user's layer the user's own cap, and `monthly-cap-per-user-minor`,
which only the organization's layer sets, caps each member of the
organization. The server checks each cap on its own
([Browser-Command.md §"Solving a captcha"](Browser-Automation/Browser-Command.md#solving-a-captcha),
step 5). A cap in any other layer, and a per-member cap outside the
organization's layer, is ignored and reported.

| Key                                         | Type    | Purpose                                                                                                             | Default |
| ------------------------------------------- | ------- | ------------------------------------------------------------------------------------------------------------------- | ------- |
| `captcha-solver.provider`                   | string  | The provider's name (letters, digits, `-`, `_`, `.`); names it in the audit and the spend ledger                    | none    |
| `captcha-solver.adapter`                    | enum    | `http`, the generic HTTP wire format (the only adapter); required with `provider`                                   | none    |
| `captcha-solver.url`                        | string  | The solve endpoint: `https://`, or `http://` to a loopback host only; no credentials, query or fragment             | none    |
| `captcha-solver.credential`                 | string  | `vault:<name>`, a vault service credential sent as `Authorization: Bearer`; never a value                           | none    |
| `captcha-solver.currency`                   | string  | ISO 4217 currency of the cap and of the costs the provider reports                                                  | none    |
| `captcha-solver.monthly-cap-minor`          | integer | The most spent per calendar month (UTC), in minor units: the organization's or the user's cap, by layer             | none    |
| `captcha-solver.monthly-cap-per-user-minor` | integer | The most each member of the organization spends per calendar month (UTC), in minor units; organization's layer only | none    |
| `captcha-solver.max-cost-per-solve-minor`   | integer | Reserved against each cap before each solve, from 1 to the smallest cap; required                                   | none    |
| `captcha-solver.ledger-server`              | string  | The `[servers.<name>]` entry whose ledger the daemon reserves and settles on; organization's or user's layer        | none    |
| `captcha-solver.timeout-secs`               | integer | How long one solve may take (1 to 600)                                                                              | 120     |

```toml
[captcha-solver]
provider = "example-solver"
adapter = "http"
url = "https://solver.example.invalid/v1/solve"
credential = "vault:example-solver"
currency = "USD"
monthly-cap-minor = 2000
max-cost-per-solve-minor = 300
```

A configured provider with no cap in any layer, a reservation above a cap, a URL
that is not allowed or a credential that is not a vault reference is an error
(the captcha then goes to the person), never a provider without a cap.

`ledger-server` names the server that keeps the organization's captcha ledger
for this daemon: its `[servers.<name>]` catalog entry (a name, never a URL).
Absent, the daemon keeps the ledger in its own database. Set, the daemon still
checks the session's grant itself, then forwards each reservation and
settlement to that server, with its own credential for that entry and its
device id. That server reserves only for a session whose mirror it holds from
that device (`direct_sessions`), counts it under the user that mirror records,
and reads the provider, the organization's cap and the per-member cap from its
own organization layer; the daemon sends the user's own cap, which can only
lower that user's cap. A daemon that cannot reach the server refuses
(`cap_unavailable`) and never reserves in its own tables
([Browser-Command.md §"Solving a captcha"](Browser-Automation/Browser-Command.md#solving-a-captcha), step 5).

Only the organization's and the user's layers may set `ledger-server`. Once the
organization's layer names one, no other layer may unset it or name another:
such a value is ignored and reported, so a user's configuration cannot take the
daemon back to its own ledger and spend past the organization's cap. The user's
layer sets it only where the organization's layer is silent. In any other layer
it is ignored and reported. A section that sets only `ledger-server` and caps
names no provider and replaces none.

### `[workspace-feed]` Section (server)

Tunes the multi-tenant fetching behind the REST server's workspace feed
([Workspace-Feed.md §"What the feed carries"](Workspace-Feed.md#what-the-feed-carries)),
which since RSF-M2 is the repository state fetcher's. The
server reads the section from its own TOML file (`ah-rest-server --config`;
`TomlWorkspaceFeedConfig`, `crates/ah-rest-server/src/config.rs`,
`deny_unknown_fields`) and refuses to start when an entry is malformed.

| Key                          | Type             | Purpose                                                                                                                                                                                                                       | Default     |
| ---------------------------- | ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------- |
| `workspace-feed.fetch-allow` | array of strings | Non-global destinations a **multi-tenant** sweep may fetch tenant repositories from: host names (trusted with whatever they resolve to, matched exactly and case-insensitively, no wildcards), IP addresses and CIDR networks | `[]` (none) |

```toml
[workspace-feed]
fetch-allow = ["git.internal.example", "10.20.0.0/16", "fd00:1234::/32"]
```

- A multi-tenant server resolves each tenant repository's host and refuses it when
  any address is not globally routable (loopback, private, link-local and the cloud
  metadata address, unique-local, carrier-grade NAT, multicast, documentation and
  the other special-purpose ranges, and the IPv6 forms embedding them) unless this
  list admits it ([Hosted-Tenant-Isolation.md §"The server's network position"](Hosted-Tenant-Isolation.md#the-servers-network-position)).
  Global addresses need no entry.
- An entry widens what tenants' URLs can reach from the server's network: list only
  forges the operator intends every tenant to be able to name.
- A single-tenant server does not vet its operator's repositories and ignores the key.
- The key kept its name and meaning when the sweep's fetching moved to the
  [repository state fetcher](Repository-State-Fetcher.md) (RSF-M2; amended
  in RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._): it governs the fetcher's
  multi-tenant mode, which every multi-tenant fetch of a tenant repository
  goes through, a fetch with a tenant's own credential reference included.

### `[named-starting-points]` Section (server)

Starts the REST server's named starting-point maintenance worker, which keeps the
named starting points of enrolled workspaces prepared and current when they are
defined or a member's tracked branch moves
([Named-Starting-Points.md §"Preparation"](Named-Starting-Points.md#preparation-serves-nsp-req1-nsp-req2-nsp-req3--nsp3),
"What triggers maintenance"). The server reads the section from its own TOML file
(`ah-rest-server --config`; `TomlNamedStartingPointsConfig`,
`crates/ah-rest-server/src/config.rs`, `deny_unknown_fields`) and refuses to start
when a value is malformed. Without the section no worker runs.

| Key                                          | Type          | Purpose                                                                                                                               | Default |
| -------------------------------------------- | ------------- | ------------------------------------------------------------------------------------------------------------------------------------- | ------- |
| `named-starting-points.state-dir`            | absolute path | The preparation state root (`<state-dir>/<organization>/`), on the filesystem the snapshots daemon captures baselines from. Required. | none    |
| `named-starting-points.environment`          | identifier    | The execution environment the starting points are prepared for (the updater key's environment)                                        | `local` |
| `named-starting-points.refresh-cadence-secs` | integer       | Seconds between passes when no workspace feed sweep wakes the worker (a pass also follows every sweep). Positive.                     | `900`   |

```toml
[named-starting-points]
state-dir = "/zpool/agent-harbor/named-starting-points"
```

- A multi-tenant server does not start the worker, and logs why.

### `[usage-summary]` Section (server)

Retained for existing configuration files. It tuned the keep-alive of the usage-summary stream,
which was removed ([REST-Service/API.md § Session watch streams](REST-Service/API.md#session-watch-streams)),
so the setting has no effect. The server still reads it, so a file that sets it keeps loading.
The server reads the section from its own TOML file (`ah-rest-server --config`;
`TomlUsageSummaryConfig`, `crates/ah-rest-server/src/config.rs`, `deny_unknown_fields`) once, at
start, and refuses to start when the value is not positive. The 2-second coalescing interval of
the stream is part of its contract and is not a setting.

| Key                               | Type    | Purpose                                                                                                           | Default |
| --------------------------------- | ------- | ----------------------------------------------------------------------------------------------------------------- | ------- |
| `usage-summary.keep-alive-millis` | integer | No effect since the usage-summary stream was removed; kept so existing files load (positive; the default is 15 s) | `15000` |

```toml
[usage-summary]
keep-alive-millis = 15000
```

### `[watch]` Section (server)

Tunes the session watch streams
([REST-Service/API.md § Session watch streams](REST-Service/API.md#session-watch-streams)).
The server reads the section from its own TOML file (`ah-rest-server --config`;
`TomlWatchConfig`, `crates/ah-rest-server/src/config.rs`, `deny_unknown_fields`) once, at
start, and refuses to start when the value is not positive. The 2-second coalescing interval
and the connection limits (64 per credential, 8 per session) are part of the contract and are
not settings.

| Key                       | Type    | Purpose                                                                                                                                                              | Default |
| ------------------------- | ------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- |
| `watch.keep-alive-millis` | integer | How often a watch stream sends a `: keep-alive` comment while it has nothing else to send, so a quiet stream is told from a dead one (positive; the default is 15 s) | `15000` |

```toml
[watch]
keep-alive-millis = 15000
```

### `[general]` / TUI keys and `[keymap]`

The TUI root exposes many keys beyond those in [Keys](#keys) above
(`TuiConfig`, `crates/ah-tui/src/tui_config.rs`): `multiplexer` /
`default-multiplexer`, `theme`, `high-contrast`, `word-wrap`, `native-output`,
`active-sessions-activity-rows`, `activity-lines-count`, `selection-dialog-style`,
`workspace-suggestions`, `workspace-terms-menu`, `autocomplete-behavior`,
`scroll-behavior`, `mouse-interaction`, `output-format`, `agent-ui-style` (alias `output-flavor`).
`[general].*` keys are hoisted to the root at load time.

`[keymap]` is a table of editor/TUI **action → key-chord** bindings
(`TuiKeymapConfig`, `tui_config.rs`), plus `keymap.meta-key`. Actions span cursor
movement, editing, text transforms, formatting, search, selection, launch/session
actions (e.g. `draft-new-task`, `show-launch-options`, `share-session`), and
snapshot navigation. The authoritative action list is the `TuiKeymapConfig` struct;
the config schema accepts any of its kebab-case action keys mapped to a chord
string.

### `[workspace-tools]` Section

✓ Implemented for local sessions, in the live session TUI and in the viewer it leaves open after
the recording ends. ☐ Planned: the tools of the `.ahr` replay viewer (milestone M4b of
[TUI Workspace Tools](../milestones/2026-11-17-TUI-Workspace-Tools.milestones.org)) and of
remote, devcontainer and VM sessions (M5).

The tools the session TUI opens in a task's workspace
([TUI-PRD.md → Task Window and Workspace Tools](TUI-PRD.md#task-window-and-workspace-tools)):
`workspace-tools.terminal` (command template; default the login shell),
`workspace-tools.changes` (command template; default none), `workspace-tools.editor`
(command template; default `{editor} .`) and `workspace-tools.placement`
(`new-window` | `split`; default `new-window`; `split` goes through the viewer's one split
routine, [Clickable-Identifiers.md § Split routine](Clickable-Identifiers.md#split-routine)).
Templates take `{workspace}`, `{branch}`, `{session}` and `{editor}`. `tui-user-shell` is a
deprecated alias of `workspace-tools.terminal`.

### `[session-viewer]` Section

Session-viewer and built-in-multiplexer behavior (`SessionViewer`,
`crates/ah-config-types/src/ui.rs`): `session-viewer.click-to-open` (bool, on),
`session-viewer.side-split-direction` (SplitMode values; inherits `default-split-mode`),
`session-viewer.view-switcher` (bool). See the [Example TOML](#example-toml-partial).

### `[tui.status-bar]` Section

The session viewer's status row (`TuiSection`, `crates/ah-config-types/src/ui.rs`),
specified in [Session-Viewer-Status-Bar.md § Configuration](Session-Viewer-Status-Bar.md#configuration):
`tui.status-bar.cost` (`"real"` | `"api-equivalent"`, default `"real"`; the cost
popup's **Show real cost** checkbox writes it), `tui.status-bar.cost-rate-window`
(`"1m"` to `"5m"`, default `"5m"`), `tui.status-bar.gutter` (`"auto"` |
`<n>` | `[<left>, <right>]`, each count 0 to 4, default `"auto"`: the native
views' gutter measured from the third-party agent's own screen,
[SVSB-REQ5](Session-Viewer-Status-Bar.md#svsb-req5)), the templates
`tui.status-bar.template`, `template-native-live`, `template-post-record` and
`template-activity` (strings of widget names in braces; unset: each view's
default template) and `tui.status-bar.drop-order` (an array of widget names),
[SVSB-REQ8](Session-Viewer-Status-Bar.md#svsb-req8). A template naming an
unknown widget, naming `{spacer}` more than twice or with text that has no widget
before it (text between entries belongs to the entry before it,
[SVSB-REQ20](Session-Viewer-Status-Bar.md#svsb-req20)), and a
`drop-order` entry naming no widget, are faults of their layer, reported with
the key, the file and the widget ([A layer that does not load](#a-layer-that-does-not-load)).
The viewer reads them from the user file only.

### Behavior

- CLI flags override environment, which override repo-user, repo, user, then system scope.
- On Windows, `~/.config` takes precedence over `%APPDATA%` only when both are present.
- Every writer of a configuration file (`ah config set|delete`, `ah servers add|remove`, `ah onboard`, the TUI Settings Dialog, `ah extensions`, …) writes atomically and **through symlinks**: when the file is a symlink (or a chain of them, as Home Manager produces), the final target is replaced and every link is kept. If the target is not writable — for example it resolves into the read-only `/nix/store` — the write fails with an error naming the link and its target; the link is never replaced by a regular file.
- The CLI can read, write, and explain config values via `ah config`.
- Backend selection: if `remote-server` is set (by flag/env/config), AH uses the REST API; otherwise it uses the local SQLite database.
- Repo detection: when `--repo` is not specified, AH walks parent directories to find a VCS root among supported systems; commands requiring a repo fail with a clear error when none is found. Repository configuration follows the same rule for every consumer — see [Repository discovery](#repository-discovery).
- Operating-system-specific key variants are **not** a general facility. A `<key>-<os>` spelling is meaningful only where a key's own section documents it — currently only [Command execution shell](#command-execution-shell). Making the suffix universal would require every layer of the merge, the [admin-enforced values](#admin-enforced-values), the [monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor), and the [non-overridable pins](#non-overridable-pins-generalized) to treat `<key>` and `<key>-<os>` as one pinnable unit — otherwise an admin pin on `<key>` would be trivially bypassed by setting `<key>-<os>` in a lower-trust scope. Any key adopting the suffix must state so explicitly, so an unrecognized `<key>-<os>` remains an error rather than a key that silently does nothing.

### Configuration Schema, Validation & Evolution

Agent Harbor employs a code-first, single-source configuration schema designed to satisfy four core architectural requirements without manual drift:

1. **Compact Agent Catalog**: Provides AI agents with a relatively small, machine-readable resource (`specs/config.schema.expected.json`) capturing the full configuration surface. Agents read this catalog to understand available keys, discover types, detect pattern inconsistencies, and avoid introducing redundant CLI flags.
2. **Runtime Configuration Validation**: Validates user, repo, and system TOML configuration files at application startup by converting TOML to a JSON data model and validating against the compiled schema.
3. **Evolution & Migration Tracking**: Tracks schema changes, deprecations, and migrations over time. Fields marked with `deprecated = true` and `description` annotations (such as `"Deprecated in 0.5.0: replaced by ui"`) allow configuration loaders to handle older configuration files smoothly and issue clear upgrade guidance.
4. **Zero DRY Drift**: The JSON Schema is derived directly from the canonical Rust structs in `crates/ah-config-types` and `crates/ah-cli/src/config.rs` using `schemars::JsonSchema`. Field doc comments directly produce schema descriptions. The checked-in schema is verified in CI via `crates/config-core/src/schema_gate.rs`.

#### Schema Export and Generation

The checked-in schema is regenerated directly from code:

```bash
# Regenerate checked-in schema from Rust configuration types
just regen-config-schema
# Or export via CLI
ah config schema --json > specs/config.schema.expected.json
```

#### Mutual Coverage Gate (Spec ↔ Implementation)

To ensure the specification and implementation stay synchronized without manual duplication:

- **Implementation → Spec**: Every top-level section and property generated in `specs/config.schema.expected.json` MUST be documented in `specs/Configuration.md`.
- **Spec → Implementation**: Every configuration section or key defined in `specs/Configuration.md` MUST exist in the code-generated schema.
- **Verification**: `ah lint` and CI gates assert bidirectional coverage between this specification and the generated schema artifact.

Tools in the dev shell:

- `taplo` (taplo-cli): TOML validation with JSON Schema mapping
- `ajv` (ajv-cli): JSON Schema `validator` for JSON instances
- `docson` (via shell function): local schema viewer using `yarn dlx` (no global install)

### Servers, Fleets, and Sandboxes

Agent Harbor distinguishes between two separate remote concepts:

1. **Connected REST Servers (`[servers.<name>]`)**: Upstream Agent Harbor REST API endpoints enrolled with the local daemon for multi-server fleet execution, session forwarding, and centralized desktop tray metrics aggregation.
2. **Direct SSH/WinRM Workers (`[remote]`)**: Default connection and credential parameters used by `ah task --remote` or `ah ssh` when targeting remote machines directly over SSH or WinRM rather than the Agent Harbor REST API.

#### Connected Server Catalog (`[servers.<name>]`)

Configured in user or system scope (`config.toml`):

```toml
# Canonical connected server catalog (named tables)
[servers.office-1]
url = "https://ah.office-1.corp/api"
api-key = "ah_sec_..."

[servers.office-2]
url = "https://ah.office-2.corp/api"
auth_mode = "api_key"
api_key_file = "~/.config/agent-harbor/keys/office-2.apikey"  # preferred over an inline key

# Legacy backward-compatibility format (automatically aliased to [servers.<name>]):
# [[server]]
# name = "office-1"
# url  = "https://ah.office-1.corp/api"

# Fleets define a combination of local testing strategies and remote servers
# to be used as presets in multi-OS or multi-environment tasks.

[[fleet]]
name = "default"  # chosen when no other fleet is provided

  [[fleet.member]]
  type = "container"   # refers to a sandbox profile by name (see [sandbox-profiles.<name>] below)
  profile = "container"

  [[fleet.member]]
  type = "remote"      # special value; not a sandbox profile
  url  = "https://ah.office-1.corp/api"  # or `server = "office-1"`

[sandbox-profiles.container]
kind = "devcontainer"   # a named sandbox profile; see Sandboxing/Sandbox-Profile-Catalog.md
# The legacy `[[sandbox-profile]] name = "container" type = "container"` list is
# still read, as this keyed form, with a deprecation warning.
```

Catalog keys are written in `snake_case` (`auth_mode`, `api_key`, `api_key_file`, `user_id`) by `ah servers add`; the kebab-case spellings (`auth-mode`, `api-key`, `api-key-file`, `user-id`) are accepted too. `api_key_file` has the same semantics as `[[llm-provider]] api-key-file`: `~` is expanded, surrounding whitespace is trimmed, a missing or unreadable file is an error, and it takes precedence over an inline `api_key`.

`ca_cert_file` (optional, `ca-cert-file` accepted) names a PEM file holding the CA certificate the server's HTTPS endpoint is verified against **in addition to** the system roots (`~` is expanded). `ah login --bootstrap-token` writes it, to `<config dir>/certs/<name>.crt`, when it pinned a hub's internal TLS root (One-Click-Cloud-Launchers.md § "Mode 2"); a hand-written entry may name any CA file. The CLI registers the file when it loads the catalog and the daemon when it reads it, for the entry's `url` and each `fallback_urls` address, so the REST clients (`RestClient`, the session exchange and refresh, the fleet self-enroll mint) built for that origin trust it, and for no other origin. An unreadable or certificate-less file is logged and ignored: the connection then fails the TLS handshake instead of falling back to trusting anything. The fleet QUIC connection is unaffected: it authenticates with the hub's SVID CA, not with this certificate.

☐ `allow_plain_http = true` (optional, `allow-plain-http` accepted; default `false`) lets clients send this server's credential over plain `http://` to a host that isn't a loopback host, for a network that protects the traffic itself. It counts only when the user's or the system's configuration file sets it, never a workspace or repository file, the environment or a flag ([Remote-Mode.md § 3.1](Remote-Mode.md)).

`enroll = true` declares that this host's per-user daemon keeps the host signed in to the server and enrolled in its fleet, with no `ah login` (Self-Hosted-Fleet.md §3.2.1, _Headless enrollment through the per-user daemon_). It is valid only together with `auth_mode = "api_key"` and `api_key_file`: an entry that sets it beside an inline `api_key`, without `api_key_file`, with another `auth_mode`, or with a non-boolean value is reported by name (in the daemon log and as the `last_error` of the server's enrollment row in `ah login status`) and not honoured; the message never quotes a value. `enroll = false`, an absent key, and `enabled = false` declare nothing. A declaration is read from the system, managed and user layers only, never from a repository, workspace or environment layer, because it names a key file and a server to send the key to.

`join_vault = true` declares that this host's per-user daemon makes the host a device of the vault the operator's other machines share, through this server's enrollment relay, with no `ah credentials device enroll` run on it (Self-Hosted-Fleet.md §3.2.2, _Declared vault-device enrollment through the per-user daemon_); the approval on a trusted device (`ah credentials device approve <FP>`) stays manual, and `ah login status` shows the fingerprint to approve. At most one entry may set it. It needs a session for the server: an `auth_mode = "api_key"` entry authenticates with its `api_key_file` (an inline `api_key` is refused), any other with the session stored for its `url`. The daemon protects its copy of the vault with its vault passphrase (`AH_VAULT_PASSPHRASE` or `AH_VAULT_PASSPHRASE_FILE`). Two optional keys go with it: `vault_fingerprint`, the vault fingerprint (at least 16 hex digits, as `ah credentials device list` shows it) a grant must carry, and `device_name`, the name the request is posted with (non-empty, at most 64 characters, no control characters; the host name otherwise). Either without `join_vault = true`, a non-boolean `join_vault`, and a malformed pin are reported by name, in the daemon log and in `ah login status`, never quoting a value. Read from the system, managed and user layers only, like `enroll`. `daemon.accept-remote-tasks` does not govern it.

```toml
# /etc/agent-harbor/users/<account>.toml, written by a NixOS or Home Manager module
[daemon]
autostart = true

[servers.hub]
url = "https://hub.example:443"
auth_mode = "api_key"
api_key_file = "/run/secrets/agent-harbor-hub.key"
enroll = true
```

`ah login --server <name>` and `ah logout --server <name>` resolve a name against the user file's catalog and the managed and system layers' entries, merged key by key, so a name the managed file declares resolves too.

`ah servers add <name> <url> --api-key-file <path>` records the reference. `ah servers add <name> <url> --api-key <key>` always stores the key in `<config dir>/keys/<name>.apikey` (mode `0600`, directory `0700`; the directory of the link, not of its target, when the user config is a dotfiles-managed symlink) and references it via `api_key_file`; it never writes the key inline into `config.toml`, and an inline key already there is migrated into that file ([Remote-Mode.md](Remote-Mode.md) RMODE-REQ1, operator decision of 2026-11-17). The migration runs when a command loads the user's server catalog (`ah servers add|remove|list`, and every command that resolves `--server <name>`): the key file is written first, then the configuration is rewritten atomically through the writer above, with one notice on stderr; a configuration Agent Harbor may not write (a link into the Nix store, a read-only file) is left untouched and a warning says what to change in its source, and a `keys/<name>.apikey` that already holds a different key is never overwritten (RMODE-REQ1 lists the full semantics). `ah servers list` never prints key material.

The resident daemon keeps one persistent connection to every enabled entry (`specs/Remote-Mode.md` §3.1). It follows the catalog without a restart: `ah servers add|remove` signal its `servers` config reload, and it also re-reads the file every few seconds, so a hand edit (for example `enabled = false`) takes effect too. `ah servers status [--json]` prints the running daemon's connection to each enabled server — state (`connecting`, `online`, `offline`), protocol, consecutive failures and the last error — over its control socket; it never starts a daemon and never prints key material. With no daemon running it prints `no daemon running: no upstream server connections` and exits 0 (not running is an answer, not an error); it exits non-zero only when a running daemon cannot be asked. `--json` prints one document shape in both cases, `{"daemon": "running", "servers": [<row>, ...]}` or `{"daemon": "not_running", "servers": []}`, where each row is the control socket's `GetServerConnections` row (`name`, `url`, `state`, `protocol`, `stream`, `online_since`, `last_seen`, `probe_rtt_ms`, `consecutive_failures`, `next_retry_ms`, `connects`, `last_failure`, `last_error`, `open_streams`; unknown optional fields are omitted). `open_streams` maps a kind of long-lived stream to how many of them the daemon holds open on that server's connection (`specs/Remote-Mode.md` §3.1, "Open streams"), and is omitted when none is open.

Flags and mapping:

- `--api-base-url <URL>` / `AH_API_BASE_URL`: Bypasses auto-daemonization and directs commands immediately to the target REST API.
- `--server <NAME|URL>`: Selects a named server from `[servers.<name>]` (or legacy `[[server]]`).
- `--fleet <NAME>`: Selects a fleet preset; default is the fleet named `default`.
- Bare `ah` uses `ui` to decide between TUI and WebUI (defaults to `tui`).

### LLM Provider Presets

Pre-configured LLM provider settings for agent execution. Presets can define
base URL, API key source, and optional model defaults. These are selectable
from the TUI's Advanced Launch Options dialog, and — on the CLI — usable as
**`--llm-api` aliases**: `--llm-api <name>` resolves to the preset's `base-url`
(plus its `model`/api key). Name a preset `local`, `1`, `2`, `m3`, etc. to get
`--llm-api local`. Presets take precedence over the built-in aliases below.

```toml
[[llm-provider]]
name = "openrouter"
base-url = "https://openrouter.ai/api/v1"
api-key-file = "~/.config/agent-harbor/keys/openrouter.key"  # File containing API key (recommended)
api-style = "openai"                 # openai|anthropic

[[llm-provider]]
name = "local-ollama"
base-url = "http://localhost:11434/v1"
# No API key needed for local servers
api-style = "openai"

[[llm-provider]]
name = "custom-anthropic"
base-url = "https://api.anthropic.com"
api-key-file = "~/.config/agent-harbor/keys/anthropic.key"
api-style = "anthropic"
model = "claude-fable-5-1"          # Optional explicit model override

[[llm-provider]]
name = "work-proxy"
base-url = "https://llm-proxy.company.com/v1"
api-key-env = "COMPANY_LLM_KEY"      # Alternative: environment variable
api-style = "openai"
```

**Keys:**

- `name` (required): Preset identifier for selection
- `base-url` (required): LLM API base URL
- `api-key-file`: Path to file containing API key (recommended - supports `~` expansion)
- `api-key-env`: Environment variable containing API key (alternative)
- `api-key`: Direct API key value (not recommended for security)
- `api-style`: API format - `openai` (default) or `anthropic`
- `model` (optional): Default model to use with this provider

**API Key Resolution Order:** `api-key-file` > `api-key-env` > `api-key`

**Security:** Use `api-key-file` to store API keys in dedicated files with restricted
permissions (e.g., `chmod 600`). This is simpler than environment variables and keeps
secrets out of shell history and configuration files.

**Precedence against the environment:** a preset's key is a deliberate deployment
choice, so it _does_ displace a credential you have exported for the agent. A
preset with **no** key does not: the credential you exported
(`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `GH_TOKEN`, …) is left
exactly as you set it and reaches the endpoint verbatim, and Agent Harbor falls
back to a start-up placeholder only when there is nothing else. Overriding the
credential never takes the agent off the LLM proxy — the base URL is pinned
either way. See
[LLM Request Capture](LLM-Request-Capture.md#credential-precedence-for-a-proxied-agent).

**Built-in `--llm-api` aliases:** in addition to your presets, these names
resolve without any config — `ollama` (`http://localhost:11434/v1`), `llamacpp`
(`http://localhost:8080/v1`), and the cloud providers `openai`, `anthropic`,
`openrouter`, `google`, `cursor`, `github`. A `[[llm-provider]]` preset of the
same name overrides the built-in. See [CLI](CLI.md) for `--llm-api` resolution.

### Outbound Secret Shielding

Secret shielding is a help against accidental disclosure. It doesn't cover every launch or every request, so don't rely on it to keep a secret from a model provider.

Declare which **local project secrets** the LLM proxy masks in provider
traffic. The proxy reversibly tokenizes these values on the request and restores
them on the response (see [Outbound-Secret-Shielding](Outbound-Secret-Shielding.md)).
The `[secret-shielding]` table is layered through the standard user/project/org
hierarchy; per-session overrides come from `--secret-shield`, `--shield-secret`,
`--shield-from`, and `--shield-patterns` (see [CLI](CLI.md)).

```toml
[secret-shielding]
mode = "on"              # off | on (strict is refused at launch)
patterns = true          # enable the detect-secrets-style backstop for undeclared secrets

# Known-value sources (primary). The proxy loads the exact secret strings at session start.
[[secret-shielding.secrets]]
from-files = [".env", "~/.aws/credentials", "**/*.pem", "**/id_rsa"]
from-env   = ["DATABASE_URL", "STRIPE_SECRET_KEY"]
values     = []          # explicit literals or secret-store refs (inline literals discouraged)
min-length = 8           # ignore trivially short/low-entropy declared values
```

**Keys:**

- `mode`: `off` | `on`. `on` is best-effort (forward and record a degraded event when a
  body cannot be fully scanned). `strict` in any layer refuses the launch, also when
  another layer sets a lower value, and so does shielding a launch would not get (see
  [Launches that are refused](Outbound-Secret-Shielding.md#launches-that-are-refused)).
- `patterns`: enable/disable the entropy/regex backstop for secrets not in the manifest.
- `secrets[]`: known-value sources — `from-files` (paths/globs), `from-env` (variable
  names), and `values` (literals or secret-store references). `min-length` sets an
  entropy/length floor so short declared values do not over-tokenize benign text.

**Security:** declared secret values are read by the proxy at session start and held
only in proxy memory; they are never written to AHR records (only the tokenized form
is persisted) and never appear in logs or events.

**Connector shield patterns are not a key here.** A session's Department SaaS
connectors bring their own `shield_patterns` (financial identifiers, contact and
signatory PII). The launch passes their union to the session's LLM proxy as
`--shield-department-pattern <name>` flags, separate from the `patterns` backstop
toggle; with any of them the proxy shields in `strict` mode even when `mode` is
`off`, and a launch whose LLM traffic would not pass through the proxy is refused.
Every launch path derives the patterns from the session's own Extension selection
and hands them to the session's proxy: the local launch and a task the REST server
launches itself do so, including (since 2026-12-04) one an image starting point hands
to a remote REST access point, which delivers the selection; a task an image starting
point may run in a delegated cloud VM, a launch on a remote executor
(`--sandbox-type devcontainer` or `vm`) and a role's Extension set refuse such
connectors instead, until their hand-off delivers the selection
(see [Department-SaaS-Connectors](Department-SaaS-Connectors.md#where-the-patterns-run-the-sessions-llm-proxy)).
Separately, a session under a third-party grant (`third_party_no_store`) whose
connectors declare credentials is refused on every launch path, whatever the
`[secret-shielding]` settings, until the out-of-uid credential broker serves
connector hosts (see
[Department-SaaS-Connectors](Department-SaaS-Connectors.md#vault-sealing--oauth2-flows-ah-credentials),
item 3).

#### Trust-tiered secret-shielding sources

`secrets[]` sources instruct the proxy to **read host secret material into memory**.
`from-files` with paths like `~/.aws/credentials`, `**/*.pem`, or `**/id_rsa`,
`from-env` sources, and wide globs are acceptable **only from trusted user/org/system
configuration** — they are dangerous from **repo** (or third-party-provided) scope,
because a malicious repository could turn the proxy into a **host-secret ingestion
oracle**, making it read `~/.ssh/id_rsa`, `~/.aws/credentials`, or `/Users/alice/**`
into memory it would otherwise never touch, so that any bug in shielding-event emission,
crash handling, degraded-mode logging, or memory inspection becomes a broad host-secret
exposure. Secret sources are therefore **trust-tiered** (this is a security-critical key
class — see [Security-critical keys and the monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor)):

- **Repo / repo-user scope** may reference **only** paths that are
  **workspace-relative**, **canonicalized**, **non-symlink**, and resolve to a location
  **under the task workspace root**. Absolute paths, `~`/home expansion,
  parent-directory traversal (`..`), environment-variable sources (`from-env`), and wide
  globs (`**`, root-anchored globs) are **rejected** from repo scope.
- **Absolute / `~` / parent-traversal / `from-env` / wide-glob sources** require
  **user, org, or system** scope **plus explicit user consent** (the same consent needed
  to broaden a third-party grant's secret-source set).
- **Canonicalization + symlink-race safety.** Each source path is canonicalized
  (`realpath`) and re-checked to be non-symlink and inside the workspace **at open time**,
  not just at config-load time, to close a **TOCTOU/symlink-race** where a repo swaps a
  workspace-relative path for a symlink to `~/.ssh/id_rsa` between validation and read.
  Reads enforce a per-file **size cap** so a hostile repo cannot force the proxy to slurp
  an enormous file into memory.
- **Provenance audit field.** Every loaded secret source carries a **"which scope
  introduced this source"** audit field so an operator can see whether a source came from
  a trusted scope or an untrusted workspace.
- Conformance: a repo-scope `from-files = ["~/.ssh/id_rsa", "../secrets", "**/*.pem"]`
  MUST be rejected; a workspace-relative repo-scope source that is a **symlink** out of the
  workspace (including one swapped in after validation) MUST be rejected at open time; an
  over-cap file MUST be rejected; and the provenance audit field MUST record the
  introducing scope for each accepted source.

### Filesystem Snapshots

Control snapshotting and working‑copy strategy. Defaults are `auto`.

TOML keys (top‑level):

```toml
fs-snapshots = "auto"        # auto|zfs|btrfs|agentharborfs|git|disable
working-copy = "auto"        # auto|cow-overlay|worktree|in-place
execution-environment = "auto" # auto|host|devcontainer|vm-guest

# Provider‑specific (optional; may be organized under a [snapshots] section in the future)
# git.includeUntracked = false
# git.worktreesDir = "/var/tmp/ah-worktrees"
# git.shadowRepoDir = "/var/cache/ah/shadow-repos"
```

Flag and ENV mapping:

- Flags: `--fs-snapshots`, `--working-copy`
- ENV: `AH_FS_SNAPSHOTS`, `AH_WORKING_COPY`, `AH_EXECUTION_ENVIRONMENT`

Behavior:

- `auto` selects the highest‑score provider for the repo and platform. Users can pin to `git` (or any provider) even if CoW is available.
- Continuous snapshots (one after every file-changing tool call, and the REST server's automatic per-event snapshots) are **off unless opted into**. Setting `fs-snapshots` to a provider name (`zfs`, `btrfs`, `agentharborfs…`, `git`) opts every launch in, unless the launch itself passes another `--fs-snapshots` value; `auto` (the default) selects a provider for workspace preparation only, and `disable` turns every kind of snapshot off. See [FS-Snapshots-Overview.md § Continuous snapshots are opt-in](FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in).
- `cow-overlay` requests isolation at the original repo path (Linux: namespaces/binds; macOS/Windows: AgentHarborFS). When impossible, the system falls back to `worktree` with a diagnostic.
- `in-place` runs the agent directly on the original working copy. Isolation is disabled, but FsSnapshots may still be taken when continuous snapshots are opted into and the chosen provider supports in‑place capture (e.g., Git shadow commits; ZFS/Btrfs only of a dataset the session owns). Use `fs-snapshots = "disable"` to turn snapshots off entirely.
- `execution-environment` says where Agent Harbor runs, which changes what `auto` selects: `host` applies the host rules; `devcontainer` and `vm-guest` apply the rules of [CLI-FS-Snapshot-Provider-Selection.md § Inside a devcontainer](CLI-FS-Snapshot-Provider-Selection.md#inside-a-devcontainer) and [§ Inside a VM guest](CLI-FS-Snapshot-Provider-Selection.md#inside-a-vm-guest); `auto` detects a devcontainer as that section says and otherwise applies the host rules. Agent Harbor VM guest images set `vm-guest` at system scope and enforce it.
  <!-- Key and bullet added by G6 v5 N8 (D7″, D10-e); approved by Zahary Karadjov, 2026-11-21. -->

### Static syscall interception

Control the mechanism Agent Harbor uses to intercept tool-command `execve`s from
a **static** (LD_PRELOAD-immune) agent binary under remote command routing. A
static-PIE agent (e.g. grok, shipped as a static ELF behind Nix `#!` wrappers)
cannot be intercepted via `LD_PRELOAD`, so its launch is wrapped in one of two
internal launchers. This is an analogous top-level launch knob alongside
`fs-snapshots` / `working-copy`.

TOML key (top‑level):

```toml
static-syscall-interception-method = "supervisor"   # supervisor|hybrid
```

- `static-syscall-interception-method`: string — `supervisor` (default) |
  `hybrid`.
  - `supervisor` — the **default**. A persistent external ptrace
    execve-supervisor (`ah agent static-supervise`). Robust and
    linkage-agnostic: it works regardless of how the agent binary is linked, at
    the cost of a ptrace tracer on the agent's syscall path.
  - `hybrid` — inject the shim + body-patch the agent's `execve` sites +
    arm a seccomp PC-range backstop, then **detach** (`ah agent static-hybrid`).
    Near-zero steady-state overhead because no persistent tracer remains on the
    agent's syscall path; **x86_64-linux only**; falls back **loudly** to the
    supervisor (or ACP) if arming fails, so the default path is never silently
    replaced.

Flag / ENV mapping:

- Flag: `--static-syscall-interception-method <supervisor|hybrid>`. It
  participates in the precedence chain, so it is declared as `Option<T>` with
  **no** clap `default_value`; the default (`supervisor`) is applied after all
  layers merge.
- ENV: `AH_STATIC_SYSCALL_INTERCEPTION_METHOD`.

**Precedence**: the standard chain — CLI flag > `AH_STATIC_SYSCALL_INTERCEPTION_METHOD`
env > repo-user > repo > user > system > default `supervisor`. After the merge,
`ah` resolves the effective method and exports
`AH_STATIC_SYSCALL_INTERCEPTION_METHOD=<resolved>` into the launched agent/proxy
child environment, which both the in-process PTY launcher and the LLM-proxy
subprocess read.

### Command execution shell

Several configuration keys hold a **command string** rather than an argv vector — `starting-point.build-command` (see [Session-Starting-Points.md](Session-Starting-Points.md)) is the canonical one. Something has to interpret such a string, and this key family is how a project chooses what.

TOML keys (top‑level):

```toml
# Applies on every operating system.
command-execution-shell = "sh -c"

# Applies only where `std::env::consts::OS` equals the suffix.
command-execution-shell-windows = ['C:\Program Files\Git\bin\sh.exe', '-c']
command-execution-shell-macos   = "bash -lc"
```

#### Default

When no key is set, a command string is run by the **platform's native command interpreter**, chosen from the target platform alone:

| Host    | Interpreter                                  |
| ------- | -------------------------------------------- |
| Unix    | `sh -c <command>`                            |
| Windows | `%ComSpec% /C <command>` (i.e. `cmd.exe /C`) |

The default is deliberately **not** "use `sh` if it happens to be installed". Probing `PATH` would make the same committed configuration behave differently on two Windows machines depending on whether Git-for-Windows/MSYS is present, and differently again on `PATH` ordering. `%ComSpec%` always exists on Windows, so the Windows default can never fail with "program not found".

#### Precedence

Within one merged document, highest to lowest:

1. `command-execution-shell-<os>` for the running OS
2. `command-execution-shell`
3. the built-in platform default

This composes with — it does not replace — the ordinary scope chain in [Configuration Layers and Precedence](#configuration-layers-and-precedence). Every layer is merged **per key** first (CLI > ENV > repo-user > repo > user > system), and the OS-specific-beats-generic rule is then applied to the result. So a repo-scope `command-execution-shell-windows` wins on Windows over a user-scope `command-execution-shell`, exactly as an explicit key beats a fallback key, while the user-scope value still applies on Linux.

#### Value forms

A value is an **invocation prefix**: the interpreter program followed by the argument(s) that introduce an inline script. It is not itself a shell command and is never interpreted.

- **String** — split on ASCII whitespace: `"sh -c"`, `"pwsh -NoProfile -Command"`. Nothing else is processed — no quoting, no backslash escaping — so a Windows path survives intact but a program path _containing a space_ cannot be expressed this way.
- **Array** — taken verbatim, one element per argument: `['C:\Program Files\Git\bin\sh.exe', '-c']`. This is the form for any program path with spaces. Prefer TOML literal strings (`'...'`) so backslashes are not escape sequences.

Both the program and its flag are explicit, because the flag cannot be inferred from the program: `sh`/`bash`/`zsh`/`dash` take `-c`, `cmd.exe` takes `/C`, and `pwsh` takes `-Command` (usually preceded by `-NoProfile`). Inferring from the program name would silently produce a wrong command line for any interpreter not on the guess list.

The command string is passed to the interpreter as a **single argument** and is never split or rewritten by Agent Harbor.

#### Accepted OS suffixes

The suffix is an operating-system identifier compared verbatim against `std::env::consts::OS`, so there is no mapping table to drift. The accepted set is:

`android`, `dragonfly`, `freebsd`, `haiku`, `illumos`, `ios`, `linux`, `macos`, `netbsd`, `openbsd`, `redox`, `solaris`, `tvos`, `visionos`, `watchos`, `windows`

A suffix outside this set is a **hard configuration-loading error**, not a silently ignored key; in an untrusted layer of a repository or a workspace it makes that layer invalid ([A layer that does not load](#a-layer-that-does-not-load)): `command-execution-shell-win` reads as if it configures Windows, and ignoring it would leave the user debugging a command that still ran under `cmd.exe`. The error names the offending key and lists the accepted identifiers. An empty value (`""`, `[]`) is likewise rejected rather than treated as unset — remove the key to get the platform default back.

Operating-system **families** (`-unix`, `-posix`) are deliberately not accepted. They would introduce a second precedence tier between the per-OS key and the bare key, and every case they would serve is already expressible by setting the bare key and overriding it on the platforms that differ.

The per-OS suffix mechanism is **specific to this key family**; it is not a general property of every configuration key. See [Behavior](#behavior).

#### Flag / ENV mapping

There is no CLI flag. Because these are ordinary top-level keys, the standard environment overlay already exposes them under their `AH_` spellings with no bespoke mapping:

- `AH_COMMAND_EXECUTION_SHELL` ↔ `command-execution-shell`
- `AH_COMMAND_EXECUTION_SHELL_WINDOWS` ↔ `command-execution-shell-windows`

Only the string (whitespace-separated) value form is expressible in an environment variable; the array form requires a config file.

#### Security

The interpreter names a program the machine will spawn, so it is resolved by the component that loaded the configuration and is **never** accepted from a request payload. A multi-tenant server therefore cannot be induced by a tenant to run an arbitrary program as the interpreter, in the same way it rejects a tenant-supplied `build-command`.

### Agent session identity

Which **OS account** an agent session is spawned as.

The question only becomes interesting when Agent Harbor is running as a
service. A Windows service registered with a NULL `lpServiceStartName` — which
is how `ah login service enable` registers the enrollment daemon — runs as
**LocalSystem**, and a child process inherits its parent's token unless it is
explicitly given another one. Without an answer here, every agent session such a
daemon spawns would run with full machine privilege, and with the wrong identity
for the workspace repositories it is meant to edit.

The identity is resolved from **three sources, in strict precedence**, ordered by
decreasing certainty:

1. **Configuration** — the `agent-session-user` key below. Most deployments pin
   the identity explicitly, so configuration is the first and most authoritative
   source. When any layer sets it, **nothing below is consulted**.
2. **The requesting user, when the request is local.** Absent configuration, the
   person asking is identifiable on this machine, so the session runs as them.
   On Windows this duplicates the token of the requester's existing logon
   session (`WTSQueryUserToken`, which needs `SE_TCB_NAME` — LocalSystem has it)
   and therefore needs **no stored credential**.
3. **Inferred from the repo/workspace, when the requester is remote.** A remote
   principal has no local logon session to duplicate, so the owner of the
   workspace is the best available guess. It **is** a guess: it is logged as one,
   and when it cannot be made the session **fails closed** rather than silently
   falling back to the service account.

Which step applied is recorded in the session log
(`source=configured|local-requester|inferred-from-workspace`, with
`inferred=true` and a `WARN` for step 3), so an operator can tell how much to
trust the answer.

TOML key (top-level):

```toml
agent-session-user = "alice"          # or "DOMAIN\\alice" on Windows
```

- `agent-session-user`: string — an OS account name. On Windows either `alice`
  or `DOMAIN\alice`; on Unix a passwd entry name. Unset (the default) means
  "consult sources 2 and 3".

ENV: `AH_AGENT_SESSION_USER`. There is deliberately **no CLI flag**: the key
selects the privilege an agent runs with, and a per-invocation flag would let
anything that can compose an `ah` command line choose its own identity.

**Precedence**: the standard chain — `AH_AGENT_SESSION_USER` env > repo-user >
repo > user > system. Being settable at the repo scope is the point: a fleet pins
one account system-wide and an individual workspace narrows it.

**Security-critical.** `agent-session-user` selects the identity an agent runs
as, so `ah config --explain-security` lists it and reports a repo/repo-user
winner as coming from an untrusted scope. A repository that ships an
`.agents/config.toml` naming a _more_ privileged account is a privilege-
escalation attempt; treat a repo-scoped value as a request, and pin the key with
`enforced = ["agent-session-user"]` at the system or user scope on any host where
untrusted repositories are cloned. See
[Non-overridable pins](#non-overridable-pins-generalized).

**Privileged principals are refused outright.** Account names have no lattice
ordering — "is `alice` less privileged than `bob`?" is not a question
configuration can answer — so there is no monotonic floor for this key of the
kind `sandbox.mode` gets. What there _is_ is a deny-list of the principals that
are never a correct answer, and a resolved identity matching it is **refused
with a diagnostic**, at every one of the three sources:

- **machine service accounts** — `NT AUTHORITY\SYSTEM` (and the bare `SYSTEM`,
  `LocalSystem`, the SID `S-1-5-18`), `LOCAL SERVICE`, `NETWORK SERVICE`, and
  any `NT SERVICE\*` identity;
- **the superuser** — `root`, and on Unix any account whose uid is 0 whatever it
  is named (an alias entry in `/etc/passwd` is caught by the passwd lookup, not
  by the name);
- **groups and aliases** — `BUILTIN\Administrators`, `Domain Admins`,
  `Everyone`, `wheel`, and their SIDs. No process can be created as a group, and
  this is the value source 3 produces routinely: a directory created by a
  LocalSystem service has `BUILTIN\Administrators` as its owner, because that is
  a LocalSystem token's default owner. It is now diagnosed as the category error
  it is rather than failing later with "no logon session for that name".

Matching is case-insensitive and ignores a `DOMAIN\` qualifier, so no spelling
of a denied principal gets through. A _named human administrator_ (`alice`,
`Administrator`, `admin`) is **not** refused: it is a real, spawnable account,
refusing it would break the single-account Windows workstation where the
logged-on user is the machine's administrator, and deciding it is "too
privileged" is exactly the judgement configuration cannot make.

**The refusal is unconditional and has no configuration switch.** That is
deliberate: the value it guards can come from a repository-scoped
`.agents/config.toml`, and a refusal that the same untrusted layer could turn
off would not be a refusal. It is enforced in four places, so no single caller
can skip it — the identity resolver, the `run-as-user` wrapper, the
`drop-privs-exec` wrapper, and the Unix session-account decision, which the
daemon's ancillary `git` invocations and session-file reads share with the
agent: they are refused with it rather than run as anyone else.

**An account equivalent to the executor daemon is refused too.** On an
executor, the session account — a configured `agent-session-user`, the built-in
`agent` account or one the lower sources name — must not be the account the
executor daemon itself runs as (`ah-enroll`, or the account a user-mode daemon
runs as: on Unix the privilege drop would see "already running as the target"
and drop nothing), nor an account that can read the daemon's identity key or
bootstrap handoff or its enrollment registry, or connect to its control
socket. An agent running as such an account could read the executor's SVID
private key by absolute path from any workspace
([Executor-Enrollment.md §2.3.3](Executor-Enrollment.md#233-the-identity-an-agent-session-runs-as)).
The deny-list cannot know these accounts by name, so the operating system is
asked: on Unix by uid (the daemon's, uid 0) and by the account's uid and groups
against the owner, group and mode of each of those files and of every directory
on the way to it (POSIX ACLs are not consulted); on Windows by SID (the daemon
process's own account) and by opening each file while impersonating the
account's logon token. A named administrator is therefore refused only when its
logon token can actually read the daemon's identity (an unfiltered token); a
UAC-filtered one passes, as above. The refusal is checked before an agent or a
hosted workspace operation runs, answers `session_identity_refused` (terminal:
a redelivery is refused the same way), and, like the deny-list, has no
configuration switch. It asks what the account can read, not what it can become:
the executor images give the `agent` account passwordless `sudo`, so on them
the key is not yet out of an agent's reach; the key moves out of root's reach
in a later batch
([Executor-Enrollment.md §2.3.3](Executor-Enrollment.md#233-the-identity-an-agent-session-runs-as)).

The deny-list bounds the damage; it does not replace the pin. A repo-scoped
value naming another _ordinary_ account on the host is still a redirection, and
`enforced = ["agent-session-user"]` is still the answer to it.

**Platform behaviour**:

- **Windows** — the resolved identity is applied by `ah server run-as-user`,
  which obtains a _primary_ token for the account, calls `LoadUserProfileW` (so
  `%USERPROFILE%` / `%APPDATA%` resolve to the user's home rather than
  `C:\Windows\System32\config\systemprofile`), and creates the agent with
  `CreateProcessAsUserW`.
- **Unix** — `ah server drop-privs-exec` switches to the session account. With
  the key unset, source 1 names the built-in `agent` account when the host has
  one (the executor images and the NixOS module provision it). A daemon running
  as root or `ah-enroll` on a host without it goes on to sources 2 and 3 —
  never to its own account: when they name nothing it may run as, the session
  is refused with `session_identity_refused` and a diagnostic naming both
  remedies (set the key, or create the account)
  ([Executor-Enrollment.md §2.3.3](Executor-Enrollment.md#233-the-identity-an-agent-session-runs-as)).
  The daemon is a service when it runs as uid 0, as `ah-enroll`, or as the
  account its unit declares in `AH_ENROLLMENT_SERVICE_USER` (the NixOS module's
  `user`). Any other daemon is a user's own: it runs its sessions as its user,
  and it refuses a configured account, which it cannot switch to: the session
  fails with `session_identity_refused` (since Batch E2; before, such a daemon
  ignored the key and ran the session as its user).

### `[branch]` Section

Lifecycle hooks for branch/workspace creation. Two optional commands bracket the
creation of an isolated branch by `ah branch create` (and `ah agent branch
create` — see [CLI](CLI.md#ah-branch)):

```toml
[branch]
pre-create  = "..."    # runs on the HOST, in the source workspace, BEFORE the branch is allocated
post-create = "..."    # runs INSIDE the new branch (cwd = exec_path), AFTER allocation
```

The same section also holds the reconciled, approval-gated
[`[[branch.ensure-privileged-session-prerequisites]]`](#branch-ensure-privileged-session-prerequisites)
entries, described after the creation hooks.

- `branch.pre-create`: a command run on the host, with the current directory set
  to the source repository/workspace, **before** the branch resource is
  provisioned. Use it to stage inputs the branch will need. A non-zero exit
  aborts creation — because the resource-intent obligation is only recorded once
  `pre-create` succeeds, a failed pre-hook allocates nothing.
- `branch.post-create`: a command run **inside** the freshly created branch
  (current directory = the branch's `exec_path`), **after** allocation and after
  the obligation is committed. Use it to bootstrap the workspace — install
  dependencies, `direnv allow`, warm caches, generate files. A non-zero exit
  fails the create and triggers cleanup of the just-created branch (the
  obligation is discharged), so a failed bootstrap never leaves a half-prepared
  branch behind.

Each key accepts either a single string (run via the shell) or an array of
strings (run as an argv vector without shell interpretation). Hooks receive the
same [branch context](Composable-Branch-Agent-Workflow.md#commands) that
`ah branch exec` exports: `AH_BRANCH_ID`, `AH_BRANCH_PATH` and
`AH_SNAPSHOT_PROVIDER` are the canonical names, with `AH_BRANCH_EXEC_PATH` and
`AH_BRANCH_PROVIDER` as legacy aliases of the first two facts, plus
`AH_BRANCH_TASK_ID` when `--task-id` was given. `pre-create` runs before a
working copy exists, so both path variables are unset for it; `AH_SNAPSHOT_PROVIDER`
is likewise unset whenever the branch has no snapshot provider, because the value
`none` would switch snapshotting off rather than say "unknown". Read the canonical
names and fall back to the aliases.

Flag / ENV mapping:

- Flags: `--branch-pre-create <CMD>`, `--branch-post-create <CMD>` (override the
  config for a single invocation; precedence-participating, so declared as
  `Option<T>` with **no** clap `default_value`).
- ENV: `AH_BRANCH_PRE_CREATE`, `AH_BRANCH_POST_CREATE`.

**Security — trust-tiered (these keys run arbitrary code).** A branch hook is an
**arbitrary-code-execution** vector: a malicious repository could ship an
`.agents/config.toml` with `post-create = "curl … | sh"` that runs automatically
on every `ah branch create`. `branch.pre-create` / `branch.post-create` are
therefore **security-critical keys** and are trust-tiered exactly like
secret-shielding sources (see [Security-critical keys and the monotonic policy
floor](#security-critical-keys-and-the-monotonic-policy-floor)):

- Hooks from **user / org / system** scope are trusted and run without
  prompting.
- Hooks introduced or changed by **repo / repo-user** scope are **untrusted**:
  on first encounter (and whenever the command text changes) AH requires
  **explicit user consent** before running them, records the consent in a
  **provenance audit field**, and — when the session
  runs under a sandbox — executes `post-create` **inside** the session's
  sandbox/branch policy rather than on the bare host, so a hostile hook is
  confined to the same isolation the agent gets. A consent holds for one hook,
  one command text, one introducing scope and one repository; it covers the text
  of the command, not a script the command calls. A hook in string form
  set by the user or an administrator is run by an interpreter ([Command
  execution shell](#command-execution-shell)) that the user or an administrator
  set, else by the platform's default. For a hook of a repository or a workspace
  the interpreter is part of the command text. The repository is the real path
  of the folder whose configuration gives the hook; the workspace file belongs to
  the workspace's root folder. The workspace file is untrusted like repo scope
  unless it is loaded at its enrolled revision. A hook whose origin is not
  recorded counts as repo scope.
- **Sandboxed sessions skip untrusted hooks.** `pre-create` runs on the host by
  definition, and a launcher makes the branch before the session's sandbox
  exists, so `post-create` would run there too. For a session that will run in a
  sandbox, a **repository's or workspace's** hook of either kind is therefore
  **skipped**, and the launch goes on. Nothing is asked, and no consent, stored or
  given with `AH_BRANCH_TRUST_REPO_HOOKS=1`, changes that.
  - The message names the hook, its command and the reason. `ah branch create`
    and `ah agent start` print it, the daemon puts it in the session's log, and
    the task manager in its own log. `ah branch create --json` lists it in
    `skipped_hooks`.
  - A `pre-create` that runs and fails stops the branch from being made. A
    skipped one can't: the launch goes on **without its check** and without what
    it would have prepared. The message says so.
  - A caller that does not know whether the session will have a sandbox counts
    as one that does.

  For `post-create` this is interim, until that hook runs in the session's
  sandbox. Hooks from trusted scopes, sessions without a sandbox, and a create
  that itself runs inside an agent's sandbox are unchanged.
  _Approved 2026-12-27 by the principles council (q-20261225T121720-5350da)._

- Under a **third-party BYOS grant**, repo-provided hooks are **refused** unless
  the grant's policy floor explicitly permits them; the merged value can never
  silently relax the floor. A hook of the managed file, of a file named with
  `--config`, of a flag or of a variable is refused, too.
- `ah config --explain-security` reports the effective `branch.pre-create` /
  `branch.post-create` values, their introducing scope, and whether consent was
  granted.

<a id="branch-ensure-privileged-session-prerequisites"></a>

#### `[[branch.ensure-privileged-session-prerequisites]]`

Privileged, idempotent bring-up steps that must be **ready** before AH launches
or resumes any agent session for the project — for example a host service that
the branch provider itself depends on. Unlike `pre-create` / `post-create`,
these entries are not one-shot creation hooks: they are reconciled before every
new or recovered session execution and after every host/VM/container generation
change. The lifecycle, approval, privilege-drop, and crash-recovery contract is
[Privileged Session Prerequisites](Privileged-Session-Prerequisites.md)
(BP-1..BP-8); this section defines only the configuration shape.

```toml
[[branch.ensure-privileged-session-prerequisites]]
id = "ah-fs-snapshots-daemon"                        # required, stable
target = "host"                                      # "host" | "execution-environment"
command = "just clean-restart-ah-fs-snapshots-daemon" # required; string or argv
readiness = "just check-ah-fs-snapshots-daemon"       # required; string or argv
approval-inputs = ["Justfile", "scripts/start-ah-fs-snapshots-daemon.sh"]
working-directory = "workspace"
# privilege-profile = "ah-fs-snapshots"   # name of a host-enrolled profile
timeout = "15m"
readiness-timeout = "60s"
depends-on = []
environment-keys = ["NIX_PATH"]
```

| Key                 | Type                                     | Default                   | Meaning                                                                                                                                                                                                                                                                                                                                                                           |
| ------------------- | ---------------------------------------- | ------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`                | string, **required**                     | —                         | Stable identifier, unique within the effective configuration (`[A-Za-z0-9._-]+`). It keys approval records, durable preparation state, `depends-on`, and `--approve <id>`. Renaming an entry is a new entry that needs a new approval.                                                                                                                                            |
| `target`            | `"host"` \| `"execution-environment"`    | `"execution-environment"` | Where the entry runs and when (BP-1). `host` runs on the machine that owns the branch provider, before the branch is attached or restored. `execution-environment` runs inside the VM/devcontainer (or on the host for plain local execution) after the branch workspace exists and before the agent starts.                                                                      |
| `command`           | string \| array of strings, **required** | —                         | The idempotent bring-up. Same shape as `pre-create`: a string is run by the configured command interpreter, an array is run as argv with no shell. AH treats it as opaque (BP-6): it records, displays, approves, and replays these exact bytes and never rewrites or interprets them.                                                                                            |
| `readiness`         | string \| array of strings, **required** | —                         | Probe run first and again after `command` (BP-2). Exit status 0 means ready. An entry without a readiness probe is a configuration error, never "always ready".                                                                                                                                                                                                                   |
| `approval-inputs`   | array of paths                           | `[]`                      | Workspace-relative files whose **content digests** join the approval digest (BP-5), typically the runner definition and scripts an indirect command reaches. A convenience for invalidating consent, not a claim that AH found the command's closure; entries with mutable indirection and no inputs get a limited-integrity warning. Paths must not be absolute or contain `..`. |
| `working-directory` | string                                   | `"workspace"`             | `"workspace"`: the checkout whose configuration declared the entry (for `host`, the source workspace on the host; for `execution-environment`, the branch's `exec_path` inside the environment). Any other value is a relative path resolved under that directory, with the same restrictions as `approval-inputs`.                                                               |
| `privilege-profile` | string                                   | unset                     | Name of a privilege profile enrolled in **trusted host/executor policy** (bootstrap mechanism, drop-to identity, retained capabilities). The entry can only reference a profile, never define one; unset selects the host's default profile for the target, and with none enrolled preparation blocks with `privilege_required` (BP-6).                                           |
| `timeout`           | duration string                          | `"15m"`                   | Upper bound for one `command` attempt. Expiry fails the attempt as non-terminal (BP-3) and is retried after backoff.                                                                                                                                                                                                                                                              |
| `readiness-timeout` | duration string                          | `"60s"`                   | Upper bound for one `readiness` run; expiry counts as not ready.                                                                                                                                                                                                                                                                                                                  |
| `depends-on`        | array of entry ids                       | `[]`                      | Entries that must be ready before this one is prepared. Unknown ids and cycles are configuration errors; an `execution-environment` entry may depend on a `host` entry, but not the reverse.                                                                                                                                                                                      |
| `environment-keys`  | array of strings                         | `[]`                      | **Names** of variables passed from the invoking environment into the otherwise sanitized environment of `command` and `readiness`. Names must match `[A-Za-z_][A-Za-z0-9_]*`; only the names (never values) are recorded and included in the approval digest.                                                                                                                     |

Merge semantics: entries from all layers are collected and keyed by `id`. A
higher-precedence layer that defines the same `id` replaces the whole entry —
fields are never merged across layers, because approval binds the complete
resolved entry. The layer that supplied the winning definition is the entry's
**introducing scope**. Entries have no flag or ENV mapping; they come only from
configuration layers.

**Security — trust-tiered, approval always required.** Like `pre-create` /
`post-create`, entries are **security-critical** and execute arbitrary code,
here with bootstrap privilege. They differ from the creation hooks in one way:
**no** scope runs an entry without approval. The first use of every effective
entry — and every change to its resolved digest (command, readiness, target,
working directory, privilege profile, timeouts, dependencies, environment key
names, introducing scope, or an `approval-inputs` file) — requires the
interactive approval of BP-4/BP-5, stored outside the repository. The only
exception is the administrator-enrolled disposable-CI policy of BP-5b.
Repository scopes cannot select a privilege profile that host policy does not
allow them, and under a **third-party BYOS grant** repo-provided entries are
refused unless the grant's policy floor permits them. `ah config
--explain-security` reports each effective entry, its introducing scope, and its
approval status.

Example — Agent Harbor's own checkout declares its per-worktree snapshot daemon
(see [BP-6](Privileged-Session-Prerequisites.md#bp-6-bootstrap-privileged-then-drop-immediately)):

```toml
[[branch.ensure-privileged-session-prerequisites]]
id = "ah-fs-snapshots-daemon"
target = "host"
command = "just clean-restart-ah-fs-snapshots-daemon"
readiness = "just check-ah-fs-snapshots-daemon"
approval-inputs = [
  "Justfile",
  "scripts/start-ah-fs-snapshots-daemon.sh",
  "scripts/stop-ah-fs-snapshots-daemon.sh",
  "scripts/kill-worktree-ah-fs-snapshots-daemons.sh",
  "scripts/lib/recorded-daemon-process.sh",
  "scripts/check-ah-fs-snapshots-daemon.sh",
  "scripts/create-test-filesystems.sh",
  "scripts/cleanup-test-filesystems.sh",
]
```

### Sandbox Configuration

Control Linux local sandboxing behavior and resource limits. These options apply to `ah sandbox` commands.

Every sandbox setting follows the approved sandbox principles: tool
neutrality, under which integrations that change behaviour (a resource
governor, for example) are opt‑in, configured through generic settings with
presets for well‑known systems; and the principle that the sandbox never
blocks development progress
([Agent Harbor Sandboxing Strategies § Principles](Sandboxing/Agent-Harbor-Sandboxing-Strategies.md#principles)).

TOML keys (top-level section):

```toml
[sandbox]
mode = "dynamic"         # dynamic|static - Host writable as the caller's permissions allow (Linux) vs RO with blacklists
debug = false            # Enable debugging/ptrace inside sandbox (default: false — see security note)
# allow-network = false  # Internet egress on or off (unset: the selected profile's network; built-in local: on, ☐ the code still has off)
containers = false       # Allow rootless containers inside sandbox (default: false)
vm = false               # Allow VMs inside sandbox (default: false)
allow-kvm = false        # Expose /dev/kvm for VM acceleration (default: false)
tmpfs-size = "8G"        # Size limit for isolated /tmp tmpfs mount (default: host-relative, see below)
rw-paths = []            # Persistent carve-outs: direct host R/W; writes persist past teardown
overlay-paths = []       # Overlay-backed caches: host reads pass through; writes are session-local and discarded at teardown
blacklist-paths = []     # Always denied: reads and writes both fail with access-denied. Defaults include ~/.ssh, ~/.gnupg, cloud credentials (see Local-Sandboxing-on-Windows.md §5.2 + §5.3).
mmap-exec-policy = "allow"   # allow | deny-with-allowlist | deny — executable-mmap policy
mmap-exec-allowlist = []     # Absolute paths permitted to be mmap'd executable when policy = deny-with-allowlist
allow-escape = true          # Permit the supervisor-mediated escape hatch (M22)
# sudo = { ... }             # Optional embedded per-session sudo broker; not from a workspace or repository, see the [sudo] Section

  [sandbox.limits]         # Every key unset by default: host-relative, see below
  pids-max = 4096        # Maximum PIDs (threads count) for fork-bomb protection
  memory-max = "16G"     # Maximum memory limit
  memory-high = "12G"    # Memory high watermark (no default)
  cpu-max = "800000 100000"  # CPU quota/period: 800ms per 100ms = 8 CPUs (no default)
  io-max = ""            # I/O throttle settings (optional)
```

Flag and ENV mapping:

- Flags: `--mode`, `--debug`, `--allow-network`, `--containers`, `--vm`, `--allow-kvm`, `--tmpfs-size`, `--rw`, `--overlay`, `--blacklist`, `--pids-max`, `--memory-max`, `--memory-high`, `--cpu-max`
- ENV: `AH_SANDBOX_MODE`, `AH_SANDBOX_DEBUG`, `AH_SANDBOX_ALLOW_NETWORK`, etc.

Behavior:

- `dynamic` mode is meant for interactive read allow-listing with supervisor prompts for file access. The prompts are not implemented on Linux and Windows. On Linux, this mode leaves the host writable wherever the caller's permissions allow, except the read-only system directories
- `static` mode makes the filesystem read-only with blacklists, no interactive gating
- `--tmpfs-size` accepts size suffixes (k, m, g) or "0" to disable `/tmp` isolation entirely
- Resource limits apply to the cgroup v2 subtree created for each sandbox session
- Unset resource keys take the [host-relative resource defaults](#host-relative-resource-defaults)
- ☐ Proposed (pending the operator's review): a launch whose sandbox does not apply an entry of `overlay-paths` or `blacklist-paths` is refused, naming the setting, the entry and the mode that applies it. On Linux that is the `static` mode ([CLI/sandbox.md](CLI/sandbox.md#filesystem-isolation--snapshots), `--blacklist`)
- `rw-paths`, `overlay-paths`, and `blacklist-paths` are compiled (along with per-platform defaults for known package caches and sensitive directories) into a per-session `PathPolicyConfig` recorded on the AgentHarborFS branch. Every VFS access consults this policy per [`AgentHarborFS-Per-process-FS-mounts.md`](AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md) and the spec §5.2 path-class table — `crates/ah-sandbox/src/path_policy_builder.rs` is the canonical compiler.
- **`debug` defaults to `false` (security).** Enabling `debug` permits `ptrace`/debugging inside the sandbox, which is the wrong fail-state for any session that carries live credentials, a brokered egress, or hostile tool data: a prompt-injected agent could `ptrace` a sibling process, read `/proc/<pid>/mem`, or attach to the credential broker. `debug = true` is opt-in for local development only. For a **third-party BYOS grant** `debug` is a security-critical key forced to `false` after config merge and **cannot** be overridden by any scope (see [Security-critical keys and the monotonic policy floor](#security-critical-keys-and-the-monotonic-policy-floor) and [Third-Party-Web-Integration.md → Third-party-grant policy floor](../platform/specs/Third-Party-Web-Integration.md#third-party-grant-policy-floor-non-overridable)); a debug session with live credentials additionally requires explicit local/JIT approval, releases no BYOS material, and carries a visibly degraded security label.

#### Sandbox host integrations

`[status:approved]` Approved, 2026-12-06, by the operator, Zahary Karadjov (relayed by rq-reform-mgr).
Proposed 2026-12-01, restated 2026-12-04 as a generic mechanism.

A **host integration** carries one host service into a sandbox: a resource
governor, a build cache, a license server, any service a project's dev
environment or build system talks to through a Unix socket. Agent Harbor
requires none. With no integration configured, which is the default, a sandbox
carries no host socket and keeps its present cgroup layout. An operator opts in
per host, by configuration alone. Agent Harbor knows the service only through
the settings below, so a different service of the same kind is wired in by
writing those settings, with no change to Agent Harbor.

Two tables, because one host can run CI sandbox jobs and agent sessions, and
an operator may give them different services or different endpoints of one
service:

```toml
[sandbox.integrations.<name>]       # every sandbox that is not a REST sandbox job
[sandbox-jobs.integrations.<name>]  # REST sandbox jobs (CI runners) only
```

The keys of one integration (all optional except `socket`, none with a
default unless stated):

```toml
[sandbox-jobs.integrations.governor]
socket = "/run/governor/jobs.sock"  # the host socket to carry
directory = "/run/governor"         # where it appears inside (default /run/ah-integrations/<name>)
socket-name = "governor.sock"       # its file name there (default: the host file's name)
required = false                    # true: a missing socket fails the launch (default false)
delegate-cgroup = "governor"        # the name of a delegated cgroup subtree (Linux)
container-admission = ["/opt/governor/bin/admit"]   # sandbox jobs only: admits each container (Linux)
env = { GOVERNOR_SOCKET = "{socket}", GOVERNOR_OWNER = "{uid}:{gid}", GOVERNOR_CGROUP = "{cgroup}" }
```

- **`socket`** is the host socket that is carried in, and nothing else
  ([Local-Sandboxing-on-Linux § 5.4.2](Sandboxing/Local-Sandboxing-on-Linux.md#542-host-endpoints-carried-into-a-sandbox-statusapproved);
  [Local-Sandboxing-on-macOS § 11](Sandboxing/Local-Sandboxing-on-macOS.md)).
- **`directory`** and **`socket-name`** place it inside. The directory is
  created by the sandbox, owned by the workload and sealed.
- **`required`**: a configured socket that is missing at launch is reported
  and not carried, and the launch proceeds without it, unless `required` is
  set.
- **`delegate-cgroup`** delegates a cgroup subtree of that name to the
  service's clients, and splits the sandbox's own limits so that work placed
  there is not capped by them
  ([§ 21](Sandboxing/Local-Sandboxing-on-Linux.md#21-cgroups-v2-layout)). At
  most one integration of a launch may set it.
- **`container-admission`** (only in `[sandbox-jobs.integrations]`, and only
  with `delegate-cgroup`) names a program that admits each container a job's
  Docker-compatible service starts: it places the container in the delegated
  subtree, or refuses and leaves it within the job's bounds
  ([Local-Sandboxing-on-Linux § 23.1](Sandboxing/Local-Sandboxing-on-Linux.md)).
  Unset, no container is admitted individually.
- **`env`** sets variables in the workload's environment. A value may use
  these placeholders, filled per launch:
  - `{socket}`: the socket's path inside the sandbox;
  - `{directory}`: its directory inside;
  - `{uid}` and `{gid}`: the workload's uid and primary gid, **as numbers**,
    as the sandbox's identity map shows them inside;
  - `{cgroup}`: the delegated subtree's path inside, under the sandbox's own
    cgroupfs mount (only with `delegate-cgroup`).
- **`preset`** names a configuration shortcut for a well-known service
  (below). The preset fills keys the table does not set; a key the table sets
  wins.

**Which table a launch reads.** A REST sandbox job reads only
`[sandbox-jobs.integrations]`. Every other sandbox (agent sessions,
`ah sandbox` run by hand, nested sandboxes) reads only
`[sandbox.integrations]`. The daemon that runs the jobs resolves its table and
hands the result to each job's launcher in its pinned environment, which a
request cannot override: it is applied after the request's `env`, and a
request may not name a variable a configured integration sets
([Direct-Sandbox-Launch](REST-Service/Direct-Sandbox-Launch.md#host-integrations-in-a-sandbox-job-statusapproved)).

**Scope.** Every key of both tables is **daemon-wide**. Keys are read from
the system and managed layers only, never from a user, workspace or database
layer, the environment, a flag or a REST request
([Key scopes](#key-scopes-daemon-wide-and-task-scoped-keys)). A socket a
caller could choose is a socket a caller could plant, and an `env` value a
caller could choose could redirect a client to one.

**Two daemons on one host.** A CI sandbox daemon and a user's daemon for
agent sessions both read the same system layer. They still get each table's
own integrations, because each table is read by different launches, not by
different daemons.

##### The `runquota` preset

RunQuota is a host resource
governor: builds ask its daemon for a CPU and memory lease before they run.
The preset is a shortcut for wiring it in. It is used only when an
integration names it:

```toml
[sandbox.integrations.runquota]
preset = "runquota"
socket = "/run/runquota/runquotad.sock"    # the daemon's shared socket

[sandbox-jobs.integrations.runquota]
preset = "runquota"
socket = "/run/runquota/class-ci.sock"     # a class socket, so the jobs get class `ci`
class = "ci"                               # only where no class socket is served
```

It fills:

- `directory = "/run/runquota"`, `socket-name = "runquotad.sock"`;
- on Linux, `delegate-cgroup = "runquota"` and, in
  `[sandbox-jobs.integrations]`, `container-admission` = Agent Harbor's
  built-in RunQuota holder (`ah-oci-runtime runquota-hold`);
- `env`: `RUNQUOTA_SOCKET = "{socket}"`; on Linux also
  `RUNQUOTA_ENDPOINT_OWNER_UID = "{uid}"`, `RUNQUOTA_ENDPOINT_GROUP = "{gid}"`,
  `RUNQUOTA_CGROUP_ROOT = "{cgroup}"` and `RUNQUOTA_AGENT_SESSION_SCOPE = "job"`;
  `RUNQUOTA_CLASS` from the preset's own key `class`, when set.

Two rules of the preset:

- **No class for agent sessions.** In `[sandbox.integrations]` a `class`, or
  a socket whose name is a class socket's (`class-*.sock`), is refused at
  load and reported: it would give every agent session that class.
- **No session.** The preset sets no `RUNQUOTA_SESSION`. A runner exists
  before its job is assigned, so the job's first step names its session.

**Tests.** All in `crates/ah-cli/tests/sandbox_integrations_linux.rs` unless
stated. The generic tests use a socket server that the test starts and owns,
and a busy-loop consumer that the test places in cgroups itself. They need no
RunQuota. Each fails before the change:

- `t_ah_sandbox_integration_socket_is_carried_sealed_and_templated`: with one
  `[sandbox.integrations]` entry, the workload reaches the test's server
  through `{socket}`, its `env` values carry the filled placeholders, and the
  directory cannot be unlinked, renamed or bound over. Negative control,
  `t_ah_sandbox_without_integrations_carries_nothing`: with no entry, no
  directory exists inside and no variable is set.
- `t_ah_sandbox_session_and_job_integrations_stay_apart`: with a different
  test server in each table, an `ah sandbox` launch reaches only the first
  and a sandbox job only the second.
- `t_ah_sandbox_integration_missing_socket_follows_required`: a missing
  socket proceeds without it, and with `required = true` fails the launch.
- `t_ah_config_integration_keys_are_daemon_wide`: an `integrations` key in a
  user or workspace layer is ignored and reported.
- Preset, against a test-owned `runquotad` that serves `class-ci.sock`:
  `t_ah_sandbox_runquota_preset_session_has_no_class_while_a_job_has_ci`.
  An `ah sandbox` launch's lease has no class, and a sandbox job's lease has
  class `ci`. With it, `t_ah_config_runquota_preset_refuses_a_class_for_sessions`.

#### Host-relative resource defaults

The resource keys (`tmpfs-size` and `[sandbox.limits]`) have no fixed default.
A key that no layer, profile, flag or request sets is resolved when a sandbox
is launched, against the host it runs on. This section is the only definition
of those defaults; the CLI, REST and sandbox specs link here. Limits exist to
protect the host and the other sessions on it, not to make an agent's build
slower than the same build run by the developer
([Local-Sandboxing-on-Linux § Goals](Sandboxing/Local-Sandboxing-on-Linux.md)).

"The host" is measured from the launching process: its available CPUs
(`std::thread::available_parallelism`, which applies the CPU affinity mask and
the launcher's cgroup `cpu.max` quota) and its memory (physical memory, lowered
to the smallest `memory.max` of the cgroups the launcher runs in).

| Key           | Default                                     | Why                                                                                                                                                                                                                                                                                                                                                                          |
| ------------- | ------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `cpu-max`     | none (no `cpu.max` quota)                   | A quota is not work-conserving: it throttles a build even when every other core is idle, and it caps the parallelism build tools detect. CPU is shared between sessions and the developer's own processes by cgroup v2's proportional `cpu.weight` ([cgroup-v2 § Weights](https://docs.kernel.org/admin-guide/cgroup-v2.html#weights)), which every sandbox scope has.       |
| `memory-max`  | 80% of host memory; 2 GiB if unknown        | Memory is not work-conserving, so it needs a cap. An unknown host gets a bounded value, never an unlimited sandbox. When `memory-high` is set above this default, `memory-max` defaults to `memory-high`.                                                                                                                                                                    |
| `memory-high` | none                                        | Sandboxes run with `memory.swap.max = 0`, so anonymous memory cannot be reclaimed; above `memory.high` the kernel throttles the cgroup's allocations ([cgroup-v2 § Memory Interface Files](https://docs.kernel.org/admin-guide/cgroup-v2.html#memory-interface-files)). A default below a parallel build's working set would stall it.                                       |
| `pids-max`    | 256 × available CPUs, at least 1024         | `pids.max` counts threads. A parallel build runs a multi-threaded compiler or linker per CPU, so a fixed limit that fits a laptop fails a large host. It stays bounded for fork-bomb containment.                                                                                                                                                                            |
| `io-max`      | none                                        | No I/O throttling unless configured.                                                                                                                                                                                                                                                                                                                                         |
| `tmpfs-size`  | half of the resolved `memory-max` (≥ 1 MiB) | The kernel's own tmpfs default relative to RAM ([tmpfs](https://docs.kernel.org/filesystems/tmpfs.html)). The private `/tmp` and `/dev/shm` are charged to the sandbox's memory cgroup, so they never exceed its memory budget; the size limit turns a runaway `/tmp` into `ENOSPC` before it becomes an OOM kill. A dependency install no longer overflows a fixed 256 MiB. |

An explicit value always wins, including `tmpfs-size = "0"` (no private
`/tmp`); a repository's layers may only lower what the trusted layers or these defaults give
([Sandbox Profile Catalog § Resolution](Sandboxing/Sandbox-Profile-Catalog.md#resolution)),
so a larger limit for one repository goes into the user's own file, an
`AH_SANDBOX_*` variable or a flag. The resolution is
`ah_config_types::sandbox_defaults::resolve_host_resources`, called by every
launch path: `ah sandbox run`, `ah agent start` (and the direct launchers built
on it), REST task creation (the executor host's capacity at task creation),
and step 5 of the sandbox-profile reduction
([Sandbox-Spec § Reduction at the edge](Sandboxing/Sandbox-Spec.md#reduction-at-the-edge)),
so a profile's revision is the same on every host while the resolved
`SandboxSpec` records the values the host produced.

### `[sudo]` Section

Per-session sudo broker (`SudoConfig`, `crates/ah-config-types/src/sudo.rs`).
Available at the top level (`[sudo]`) and embedded under `[sandbox.sudo]`. Setting
`allow-dynamic` or `allowed-commands` arms the broker.

| Key                     | Type    | Purpose                                                              | Default |
| ----------------------- | ------- | -------------------------------------------------------------------- | ------- |
| `sudo.allow-dynamic`    | boolean | Permit runtime `request-sudo`; arms the broker                       | false   |
| `sudo.allowed-commands` | string  | Comma-separated glob allowlist over command strings; arms the broker | ""      |
| `sudo.run-as`           | string  | Default elevation identity                                           | `root`  |
| `sudo.use-daemon`       | boolean | Use the privileged daemon backend                                    | true    |
| `sudo.keepalive-secs`   | u64     | Keepalive for the `sudo -n -v` backend                               | 60      |

An allowed command runs as another user, `root` by default, outside the sandbox and
without a question. So the layer decides whether a value of these keys counts, in
`[sudo]`, in `[sandbox.sudo]`, and in `[execution-profiles.<name>.sudo]` and
`[execution-profiles.<name>.sandbox.sudo]`, whatever the profile's name:

| Layer                                                                       | Counts |
| --------------------------------------------------------------------------- | ------ |
| Built-in defaults, system, managed and user files                           | yes    |
| Organization and team database layers                                       | yes    |
| The environment, `--config` and flags of the launch                         | yes    |
| Workspace file (`.agents/workspace.toml`), at any revision, enrolled or not | no     |
| Repository files (`.agents/config.toml`, `.agents/config.user.toml`)        | no     |
| Workspace and repository database layers                                    | no     |

A value that does not count is removed when the layer is loaded, before pins and
merging, and a pin on these keys from such a layer is refused
([Enforcement at load](#enforcement-at-load)). An empty table is a value too: in a
profile it would replace another layer's. The rest of the layer loads. `ah` warns
with the key and the layer, never the value, and `ah config --explain-security` shows
the values and pins that were ignored. When a server loads the configuration for a
launch, the warning goes to the server's standard error and the caller does not see
it. Whether the `sudo` settings of a REST request or of a published execution profile
count is decided at admission
([The origin of sudo settings](Execution-Profiles.md#the-origin-of-sudo-settings)).

Only `ah agent start` takes `[sudo]` from the configuration, unless a server started it. The direct launchers
(`ah claude`, for example) take the flags and the `AH_SUDO_*` variables.

### `[ui_broker]` Section

Per-session UI introspection and steering broker (`UIBrokerConfig`, [`specs/UI-Introspection-and-Steering-Broker.md`](UI-Introspection-and-Steering-Broker.md)).
Controls whether sessions may query user presence coordinates and drive UI attention actions in connected editors and WebUI.

| Key                              | Type    | Purpose                                                                           | Default                                                        |
| -------------------------------- | ------- | --------------------------------------------------------------------------------- | -------------------------------------------------------------- |
| `ui_broker.mode`                 | string  | Operational policy mode: `disabled`, `read-only`, `dynamic`, `pre-granted`        | `dynamic`                                                      |
| `ui_broker.allowed-roles`        | array   | Roles permitted to introspect presence and drive UI actions                       | `["manager", "supervisor", "coordinator"]`                     |
| `ui_broker.allowed-actions`      | array   | Pre-approved steering actions that execute without dynamic approval prompts       | `["focus_task", "open_file", "highlight_range", "show_toast"]` |
| `ui_broker.idle-threshold-secs`  | u64     | Duration in seconds without user interaction before reporting `presence = "idle"` | 180                                                            |
| `ui_broker.mask-external-paths`  | boolean | Mask document paths outside current workspace/repo as `<external-file>` (privacy) | true                                                           |
| `ui_broker.redact-window-titles` | boolean | Prevent exposing non-IDE / external browser window titles                         | true                                                           |
| `ui_broker.allow-remote`         | boolean | Allow remote executor sessions to dispatch UI actions to local client stream      | true                                                           |
| `ui_broker.prompt-timeout-secs`  | u64     | Timeout for human approval on the Approval Bus before failing closed              | 30                                                             |

### Example TOML (partial)

```toml
log-level = "info"

terminal-multiplexer = "tmux"

editor = "nvim"

# Interpreter for configured command strings such as `starting-point.build-command`
# (see "Command execution shell"). Omit both keys to use the platform default:
# `sh -c` on Unix, `%ComSpec% /C` on Windows.
command-execution-shell-windows = ['C:\Program Files\Git\bin\sh.exe', '-c']

# Clickable identifiers (see Clickable-Identifiers.md). Each kind has its own open
# command, and `placement` decides where it opens. Side splits go through the one
# split routine: under an external multiplexer that can split it splits through it,
# otherwise the built-in multiplexer lays the view out inside the viewer.
editor = "nvim"

[open.file]
command = "nvim +{line} {file}"          # placeholders: {file} {line} {col}
placement = "side-split"                 # side-split | new-window | full-screen

[open.commit]
command = "git show {commit}"            # placeholders: {commit} {repo}

# New session windows opened from the TUI dashboard use this split mode
# (SplitMode: none | horizontal | vertical | auto; `none` = new full window).
default-split-mode = "auto"

# Session viewer + Agent Harbor built-in multiplexer behavior. These apply to views
# opened through the split routine.
[session-viewer]
click-to-open = "on"                     # on | off — clickable identifiers in the terminal viewer
# Direction in which the side split is subdivided by later views. When unset it
# INHERITS `default-split-mode` (above).
# side-split-direction = "vertical"      # horizontal | vertical | auto (default: inherit default-split-mode)
view-switcher = "on"                     # on | off — status-bar switcher between session views and opened views
focus-new-view = true                    # move focus to a newly opened split/full-screen view

service-base-url = "https://ah.office-1.corp/api"  # WebUI fetch base; browser calls this URL

# Browser automation (no subcommand section; single keys match CLI flags)
browser-automation = true
browser-profile = "work-codex"
chatgpt-username = "alice@example.com"

# Codex workspace (single key)
codex-workspace = "main"

[repo]
supported-agents = "all" # or ["codex","claude","grok","cursor"]

  [repo.init]
  vcs = "git"
  devenv = "nix"
  devcontainer = true
  direnv = true
  task-runner = "just"

# Repository-specific review agents
[[review_agents]]
name = "migrations"
# Omit model to use the reviewer agent's own default (see Model-Selection.md).
blocking = true
prompt_file = ".agents/reviewers/migrations.md"
trigger = "path:migrations/**"

[sandbox]
mode = "dynamic"
debug = true
allow-network = false
tmpfs-size = "512m"

  [sandbox.limits]
  pids-max = 2048
  memory-max = "4G"
  memory-high = "2G"
```

Notes:

- `supportedAgents` accepts "all" or an explicit array of agent names; the CLI may normalize this value internally.
- `devenv` accepts values like `nix`, `spack`, `bazel`, `none`/`no`, or `custom`.

ENV examples:

```
AH_REMOTE_SERVER=office-1
AH_REPO_SUPPORTED_AGENTS=all
```

### Rust Configuration Patterns

The Agent Harbor configuration system follows a **distributed ownership with centralized composition** pattern that enables clean separation of concerns while maintaining a unified configuration interface.

#### Distributed Configuration Types

Each subsystem/crate defines its own configuration type locally (e.g., in `$subsystem_config.rs`), owning the complete type definition for its configuration needs:

```rust
// In ah-tui/src/tui_config.rs
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TuiConfig {
    pub font_style: FontStyle,
    pub font: Option<String>,
    // ... other TUI-specific fields
}

// In ah-cli/src/cli_config.rs
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct CliConfig {
    pub json_output: bool,
    pub non_interactive: bool,
    // ... other CLI-specific fields
}
```

This approach ensures:

- **Type Safety**: Each subsystem has strongly-typed access to its configuration
- **Encapsulation**: Subsystems control their own configuration schema and validation
- **Testability**: Subsystem-specific configuration can be tested in isolation
- **Flexibility**: Subsystems can evolve their configuration independently

#### Centralized Configuration Composition

The main application (`ah-cli`) defines a single root configuration struct that composes all subsystem configurations using Serde attributes for flattening and field mapping:

```rust
// In ah-cli/src/config.rs or ah-config-types/src/lib.rs
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct Config {
    // Top-level fields that don't belong to specific subsystems
    pub remote_server: Option<String>,

    // Subsystem configurations composed via flattening
    #[serde(flatten)]
    pub ui: UiConfig,

    #[serde(flatten)]
    pub repo: RepoConfig,

    // Rename fields to match CLI spec conventions
    #[serde(rename = "browser-automation")]
    pub browser_automation: bool,

    #[serde(rename = "browser-profile")]
    pub browser_profile: Option<String>,
    // ... other top-level and flattened fields
}
```

#### Configuration Loading and Distribution

One of the first steps after launching `ah` is loading the complete configuration across all layers (system, user, repo, repo-user, environment, CLI flags). This produces a fully populated `Config` instance from which subsystem-specific configuration objects are extracted and passed to respective subsystems:

```rust
// In ah-cli/src/main.rs or initialization code
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Load configuration from all layers
    let config = config_core::load_config()?;

    // Extract and pass subsystem configurations
    let tui = TuiSubsystem::new(config.ui)?;
    let cli = CliSubsystem::new(config.cli)?;
    let repo = RepoSubsystem::new(config.repo)?;

    // Initialize application with configured subsystems
    App::new(tui, cli, repo).run()
}
```

#### Benefits of This Approach

- **Clean Separation**: Each subsystem owns its configuration while the main app handles composition
- **Spec Compliance**: Serde attributes ensure TOML field names match CLI.md specifications
- **Type Safety**: Compile-time guarantees that configuration is correctly structured
- **Testing Flexibility**: Alternative CLI tools can compose different subsets of configurations
- **Evolution Safety**: Subsystem configuration changes are isolated and don't break other components

#### Default Configuration Values

To promote maximum flexibility, crates should avoid providing default configuration values that are highly-specific to agent harbor. Instead, the default agent harbor configuration is provided in the `ah-configuration-types` module, which is referenced only in the `ah-cli` crate. This simplifies the creation of alternative CLI tools and entry points for the functionality of the crates for testing purposes.

**Default values must be defined as constants in a single location.** When a configuration option requires a default value, define it as a named constant (e.g., `pub const DEFAULT_OUTPUT_FORMAT_STR: &str = "text"`) rather than hardcoding the value in multiple places throughout the codebase. This ensures:

- **Consistency**: All code paths use the same default value
- **Maintainability**: Changing a default requires editing only one location
- **Discoverability**: Developers can find all defaults by looking at the constants
- **Type Safety**: Constants can be referenced from accessor methods, `Default` implementations, and fallback logic

For domain-wide defaults (e.g., output format, sandbox settings), define constants in `ah-domain-types`. For subsystem-specific defaults, define them in the appropriate subsystem's configuration module.

### Subcommand Configuration Patterns

Subcommands that accept configuration-relevant options follow a structured pattern to automatically integrate with the CLI override system. This enables commands like `ah repo init --vcs git --devenv nix` to properly override configuration values.

#### SubcommandOverrides Trait

Subcommand argument structs that contain configuration options implement the `SubcommandOverrides` trait:

```rust
pub trait SubcommandOverrides {
    /// The configuration path where this subcommand's options should be placed
    /// (e.g., "tui" for TUI options, "repo.init" for repo init options)
    fn config_path(&self) -> &'static str;

    /// Convert this subcommand's config-relevant options to JSON
    /// Only include fields that were explicitly provided by the user
    fn to_config_json(&self) -> serde_json::Value;
}
```

#### Automatic CLI Override Integration

The main CLI structure automatically detects and integrates subcommand overrides:

```rust
impl ToJsonOverrides for Cli {
    fn to_json_overrides(&self) -> serde_json::Value {
        // Start with global options
        let mut global_json = serde_json::to_value(self).unwrap_or_default();

        // Extract subcommand options and merge them
        if let serde_json::Value::Object(ref mut map) = global_json {
            self.add_subcommand_overrides(map);
        }

        global_json
    }
}

impl Cli {
    fn add_subcommand_overrides(&self, json_map: &mut serde_json::Map<String, serde_json::Value>) {
        match &self.command {
            Commands::Tui(tui_args) => {
                self.merge_subcommand_config(json_map, tui_args);
            }
            Commands::Health(health_args) => {
                self.merge_subcommand_config(json_map, health_args);
            }
            // Add more subcommands as they implement SubcommandOverrides
            _ => {}
        }
    }
}
```

#### Subcommand Implementation Pattern

Subcommand argument structs implement the trait to specify their configuration mapping:

```rust
impl SubcommandOverrides for TuiArgs {
    fn config_path(&self) -> &'static str {
        "tui"  // Maps to [tui] section in TOML
    }

    fn to_config_json(&self) -> serde_json::Value {
        let mut config = serde_json::Map::new();

        // Only include options that were explicitly provided
        if let Some(ref remote_server) = self.remote_server {
            config.insert("remote-server".to_string(), serde_json::Value::String(remote_server.clone()));
        }

        if config.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::Value::Object(config)
        }
    }
}
```

#### Nested Path Support

For subcommands that map to nested configuration paths (like `repo.init`), the `config_path()` method returns dot-separated paths:

```rust
impl SubcommandOverrides for RepoInitArgs {
    fn config_path(&self) -> &'static str {
        "repo.init"  // Maps to [repo.init] section in TOML
    }
    // ... implementation
}
```

This automatically creates the nested JSON structure:

```json
{
  "repo": {
    "init": {
      "vcs": "git",
      "devenv": "nix"
    }
  }
}
```

#### Benefits of This Pattern

- **Automatic Integration**: Subcommands automatically participate in CLI override precedence
- **Type Safety**: Compile-time guarantees of correct field mapping
- **Selective Inclusion**: Only explicitly provided options override configuration
- **Extensible**: Easy to add configuration support to new subcommands
- **Testable**: Subcommand overrides can be tested in isolation
- **Future-Proof**: Works with any subcommand structure via the trait pattern

## Implementation

- [`crates/config-core`](../crates/config-core): Layered configuration parser, precedence resolution, and DB layer merging
- [`crates/ah-config-types`](../crates/ah-config-types): Configuration schema types, serialization, and validation models
- [`crates/ah-credentials`](../crates/ah-credentials): Credential configuration precedence and secret resolution

## Key Integration Tests

- [`crates/config-core/tests/cfg1_db_layers.rs`](../crates/config-core/tests/cfg1_db_layers.rs): Layered configuration precedence (system, user, repo, CLI flags) verification
- [`crates/ah-credentials/tests/config_precedence_integration.rs`](../crates/ah-credentials/tests/config_precedence_integration.rs): Precedence resolution between credential stores and environment variables

## Planned Changes: Enabled Practices

☐ Enabled practices add **no configuration namespace**. A practice is an
[Extension](Extensions.md) declaring `categories = ["practice"]`, so it is
enabled with `extensions.<name>.enabled` and parameterised with
`extensions.<name>.options.<key>`, under the existing scopes, precedence,
validation, origin reporting and pins. For example, the built-in branching
practice is configured as:

```toml
[extensions.agents-branch-workflow]
enabled = true

[extensions.agents-branch-workflow.options]
repository-class = "product"
publish-landing-branch-on-start = true
```

✓ Exclusive-slot, slot-contract, `depends_on` and `conflicts` checks are the final
step of Extension enablement resolution, reported as configuration errors before
launch and explained with the origins of every enablement key involved. Built-in
Extensions contribute their default enablement as the lowest-precedence value of
their `enabled` key, the [built-in defaults](#configuration-layers-and-precedence)
layer. A session's resolution selects its repository's DB repo layer
(Enabled-Practices EP1).

✓ Implemented (EP2): the mandatory **base-prompt** layer as two keys of their own,
`prompts.base-lite-prompt` (default `ah-lib://AH-lite-system-prompt.md`) and
`prompts.base-full-prompt` (default `ah-lib://AH-full-system-prompt.md`). They
are file-reference values with no per-role form: every role's assembled prompt
starts with the base prompt of the delivery tier, followed by the role prompt,
which still resolves through `prompts.roles.<role>.<tier>-prompt`, then
`prompts.<tier>-prompt`, then the built-in. The base is not folded into
`prompts.lite-prompt` and `prompts.full-prompt`, because those keys already
replace the role prompt. The base keys are overridable and pinnable like any
other key, and an override is recorded with its origin in the session's prompt
snapshot. No Extension can set them, and a base prompt that resolves to a
missing or empty asset refuses the launch, as an empty role prompt does today.
`<!-- ah-lib:include … -->` markers are expanded in base prompts by the same
one-pass rule as in role prompts.

The practice model, its extension points and the standard set are defined in
[Enabled Practices](Enabled-Practices.md) and
[Extensions → Planned Changes: Practice Extension Points](Extensions.md#planned-changes-practice-extension-points).
These are planned, not part of the implemented configuration inventory.

## Planned Changes: `ah spec ask`

☐ Add the `[spec.ask]` section read by
[`ah spec ask`](Spec-Index-Agent.md#ah-spec-ask); each key has a same-named flag
that overrides it.

| Key                    | Type                             | Default                                                                    | Meaning                                |
| ---------------------- | -------------------------------- | -------------------------------------------------------------------------- | -------------------------------------- |
| `spec.ask.backend`     | enum `session`, `semantic-index` | `session` when a `spec-index` practice is effective, else `semantic-index` | Answering backend                      |
| `spec.ask.session`     | string (alias or session ID)     | `@spec-index`                                                              | Session asked by the `session` backend |
| `spec.ask.max-results` | positive integer                 | `10`                                                                       | Maximum specs returned                 |

## Planned Changes: Reusable Workflows and Trigger Bindings

☐ Add scoped `[triggers.<id>]` definitions with pinned workflow/source revisions,
typed input mapping, mode, credentials references, authority, concurrency,
budgets, retention, and enabled state. Reuse precedence, pins, and origins;
persisted selections reconcile enrolled server scopes. Practices may own bindings.
CLI previews do not register automation. See
[Trigger Bindings](Trigger-Bindings.md#definition-and-configuration).

## Planned Changes: Workspace Sources and Shared Execution Profiles

☐ Add explicitly selected workspace-repository configuration in
`.agents/workspace.toml` as a new **workspace-file scope**, placed below the User
scope and above the DB team scope in the ordinary-preference order above (it
becomes item 9; DB team, DB org and System move to 10–12). Committed workspace
content therefore never overrides a developer's User configuration, and DB
workspace values override it without pins. Its `Scope::trust_tier` is untrusted,
like Repo scope, until a source revision is enrolled; the enrolled revision is
configured. Keep repository config distinct, preserve pins/security policy, and
migrate legacy DB workspace values explicitly (`ah workspace migrate` moves the
keys that were the integer id to the identity). ✓ The DB workspace scope is
wired into session configuration, keyed by the workspace identity: the server
merges the session's team and workspace layers for the Extensions consumed at
launch and for `GET /api/v1/sessions/{id}/configuration`, and the client's
`load_config` merges the DB workspace layer of an enrolled workspace. Plugin
tenancy and `resolve_session_org_context` are per organization and select the
org layer only. ✓ Versioned `[execution-profiles]` resolve through this
resolver (WA4, [`[execution-profiles.<name>]`](#execution-profilesname-sections));
every task-launch source adopts them in WA5. See
[Workspace Repositories](Workspace-Repositories.md#configuration-source-and-precedence) and
[Execution Profiles](Execution-Profiles.md).

## Planned Changes: Named Sandbox Profiles

🚧 The schema, catalog and resolver are implemented (SBP-M2); launch paths do
not call the resolver yet (SBP-M3), and the `sandbox-profiles` database
fragment is SBP-M8. Unknown keys in `[sandbox]` and `[sandbox.limits]` are now
validation errors.

Add the keyed `[sandbox-profiles.<name>]` table: reusable, named sandbox
presets that merge field by field across every scope, including the database
layers (as the `sandbox-profiles` fragment). `sandbox.profile` selects one; the
`[sandbox]` section becomes per-invocation overrides applied under the profile's
`overrides` policy. Where a trusted layer selects a profile, an
untrusted layer's selection does not replace it; otherwise an untrusted layer selects
only profiles of kind `local`. It passes no other kind on through `extends`. So where
no trusted layer selects a profile, a repository can select any profile of kind `local`,
the built-in ones and those the user has defined, also a wide one; to keep it from
choosing, set `[sandbox] profile` in the user file. The legacy `[[sandbox-profile]]` list is read as the keyed
form with a deprecation warning. See
[Sandbox Profile Catalog](Sandboxing/Sandbox-Profile-Catalog.md) and
[Sandbox Spec](Sandboxing/Sandbox-Spec.md).

☐ Add the `[sandbox-conformance]` section (trusted keys, accepted suites,
maximum artifact age, artifact directory, generic-profile aliases, fallback
executors) that feeds the third-party grant router. It is settable only at the
system and org scopes, where it is pinned. See
[Sandbox Profiles § Operator inputs to the gate](Sandbox-Profiles.md#operator-inputs-to-the-gate).

## Model selection

Agent Harbor selects a model for an agent only when the user asked for one; with
no request, the agent chooses its own default. The rule, what counts as a
request, and the few places that still use built-in model names are specified in
[Model-Selection.md](Model-Selection.md).

### Built-in model names

The names Agent Harbor uses where it calls a provider itself or must display a
model (see [Model-Selection.md](Model-Selection.md) §"What remains of
`model_defaults`") are in
[`model_defaults.rs`](../crates/ah-domain-types/src/model_defaults.rs). They are
not applied to native agent launches. Deployment overrides are inherited
environment configuration:

| Route                                 | Built-in model                               | Override                       |
| ------------------------------------- | -------------------------------------------- | ------------------------------ |
| Claude Code, including its ACP bridge | `fable` (rolling CLI alias)                  | `AH_MODEL_DEFAULT_CLAUDE`      |
| Anthropic API/proxy                   | `claude-fable-5-1`                           | `AH_MODEL_DEFAULT_ANTHROPIC`   |
| OpenAI/Codex                          | `gpt-6-astra`                                | `AH_MODEL_DEFAULT_OPENAI`      |
| Google/Gemini                         | `gemini-3.1-pro-preview`                     | `AH_MODEL_DEFAULT_GOOGLE`      |
| xAI/Grok                              | `grok-4.7`                                   | `AH_MODEL_DEFAULT_XAI`         |
| Native Qwen                           | `qwen3.7-max`                                | `AH_MODEL_DEFAULT_QWEN`        |
| AntiGravity (`agy`)                   | `gemini-3.1-pro-high` (unverified, below)    | `AH_MODEL_DEFAULT_ANTIGRAVITY` |
| GitHub Copilot                        | OpenAI quality default                       | `AH_MODEL_DEFAULT_GITHUB`      |
| Cursor                                | OpenAI quality default                       | `AH_MODEL_DEFAULT_CURSOR`      |
| OpenRouter/OpenCode                   | OpenAI quality default with `openai/` prefix | `AH_MODEL_DEFAULT_OPENROUTER`  |

Empty override variables are treated as unset. Provider access restrictions
must be handled by configuring an available model, not by silently falling back
to a cheaper model. Browser service model selectors and agents that do not
expose model selection remain provider-owned.

One model in the same module is not a launch model: `ANTHROPIC_PROBE`
(`claude-haiku-4-5`), the smallest current Claude model. Agent Harbor asks for it
only in the one-token requests it sends to learn something about a Claude
credential: the account-limits quota probe of a setup-token account and the
organization probe of a minted token. A probe spends the account's quota and
discards the answer, so it uses the cheapest model and has no override. It is
declared there so that every model ID the product chooses has one source.

Verified on 2026-10-12: the host's `claude --help` advertises `fable`, `opus`, and
`sonnet` aliases; its Codex config selects `gpt-6-astra`. Provider documentation
identifies [GPT-6 Astra](https://developers.openai.com/api/docs/models/gpt-6-astra)
as OpenAI's most capable model, [Claude Fable 5.1](https://platform.claude.com/docs/en/models/overview)
for demanding reasoning and long-horizon work,
[Gemini 3.1 Pro](https://deepmind.google/models/model-cards/gemini-3-1-pro)
as Google's most advanced model for complex tasks. The
[API ID](https://ai.google.dev/gemini-api/docs/models/gemini-3.1-pro-preview)
is a preview: capability takes precedence over release stability; no requirement
for a stable-only model has been established.
xAI identifies [Grok 4.7](https://docs.x.ai/developers/models) as its flagship.
[Copilot's model catalog](https://docs.github.com/en/copilot/reference/ai-models/supported-models)
lists GPT-6 Astra; availability still depends on account policy.
[Qwen3.7-Max](https://qwen.ai/blog?id=qwen3.7&locale=en) is Qwen's flagship
agent model. A Qwen client routed through the OpenAI proxy uses that proxy
provider's quality default.

ACP emits a durable `model_selected` orchestration event for an acknowledged
or bridge-reported selection. The daemon persists that model in session agent
metadata; REST also recovers it from event history. Agent children do not need
the daemon database location or credentials to publish their selection.

ACP startup waits for model-selection acknowledgement before sending a prompt.
Bridges advertising a model in `configOptions` use `session/set_config_option`;
older bridges use `session/set_model`. The pinned Claude bridge 0.52.0 uses the
config-option interface.
A rejected model selection preserves the provider's error message and fails the
session. A retryable prompt failure ends only the interactive turn; a successful
retry clears the failure. Process exit or a non-retryable error ends the session.
Whether a failure is retryable is read from structured fields only: ACP's request-cancelled code
(`-32800`) or a bridge-reported `data.errorKind` of `rate_limit` or
`server_error`. Message text never makes an error retryable, and a usage limit is
never retryable — the session fails with the provider's message as its reason.
A requested model that a bridge cannot select (method not found included)
fails the session; with no request, no selection is made. Model selection has a
15-second timeout.
The source audit test `default_model_ids_have_one_source_of_truth`
rejects model-ID-shaped literals in production code outside the shared source,
with explicit exceptions for test fixtures and non-model identifiers.
