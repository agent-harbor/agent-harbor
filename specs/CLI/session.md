# AH CLI: Sessions and Interactive Control

[← Back to CLI Overview](README.md)

---

## Planned Changes

☐ Planned. Operator decision of 2026-11-04
([Fleet-Observability.md](../Fleet-Observability.md) FOBS-REQ6; plan
[2026-11-04-Fleet-Observability.milestones.org](../../milestones/2026-11-04-Fleet-Observability.milestones.org)).
The rest of this page describes the commands as they are today.

- **The group is renamed `ah sessions`.** Every `ah session <subcommand>`
  below becomes `ah sessions <subcommand>`. The singular `ah session` is
  removed, with no alias. (Whether the separate top-level `ah session-file`
  becomes `ah sessions file` is decided with the rename.)
- **`ah sessions` with no subcommand is `ah sessions list`**, and it lists
  every session this machine can see: the sessions its daemon records and the
  sessions of every connected hub, one row per session, naming where it is
  (`local`, the hub's catalog name, or both). Filters:

  ```text
  ah sessions [list] [OPTIONS]

  OPTIONS:
    --hub <NAME>           Only sessions on this connected hub
    --executor <ID>        Only sessions that run on this executor
    --repo <URL|NAME>      Only sessions of this repository
    --upload <STATE>       Only local sessions in this upload state on their hub:
                           owed, registered, failing, finalized, abandoned, not-owed,
                           unrouted
    --local | --remote     Only this machine's sessions, or only the hubs'
    --all-origins          With --hub <NAME>: every connected machine's sessions,
                           including those the hub never received (admin credential)
  ```

  The existing options of `ah session list` are kept.

- **`ah sessions show <id>`** adds, for a session this machine records, a
  `Routed:` line ([Session-Routing.md](../Session-Routing.md)) and one
  `Upstream:` line for the hub the session is owed to: upload state, records
  acknowledged of recorded, last attempt, failing since, last error. With
  `--hub <NAME>`, for a session another machine registered, it prints
  `Origin:` (the device id, connected or not), `Last heard:` and `Daemon:`
  (✓ `Daemon:` today, as `ah session show`). `--json` carries `upstream`,
  `route`, `origin` and the live recorder's `relay` state.

- ✓ **`ah session show <id>`** prints what the Manager may decide for the
  session, the mandate's verdict (`GET /api/v1/sessions/{id}` `manager.workspaceMandate`,
  [Manager-Agent.md](../Manager-Agent.md#the-mandate-and-the-consent-rule)
  FM-REQ8), as a `Manager:` line: `may answer <categories>`, then
  `(timing: <mode>; question automation: <mode>)` for what is not the default
  (`elapsed`, `manager`). A mandate of only `none` reads "drafts only", and an
  unreadable one "decides nothing: the mandate cannot be read". A server that
  sends no verdict shows no line. `--json` carries the block as served.
  `ah inbox list` prints the same words under an item that carries it
  (`InboxItem.manager`) ([inbox.md](inbox.md#ah-inbox-list)). ☐ The verdict:
  approval: pending, and not built; today the line shows the session's stored
  set.

The decision names the group, the removal of the singular, the default
listing of local and upstream sessions and filtering by such criteria as
servers, executors and repositories. The option names above, and the
`Routed:` and `Upstream:` lines, are this spec's proposal.

- **`ah session-file` becomes `ah sessions file`** (operator decision,
  2026-11-04); the top-level command is removed.
- **`ah sessions move <ID> --hub <NAME>`** moves a session to another
  connected hub ([Session-Routing.md](../Session-Routing.md) SR-REQ4; the
  name is this spec's proposal).
- **`--hub <NAME>`** replaces `--server` on every command of the group, and
  `ah sessions new` takes it to route the session explicitly
  ([Fleet-Observability.md](../Fleet-Observability.md) FOBS-REQ16).

## 3) Sessions

### ah session new

```text
ah session new [PROMPT] [--agent TYPE[@VERSION]] [--branch <BRANCH>] [--role <NAME>] [OPTIONS] [-- AGENT_ARGS...]
```

The **agent-agnostic** launcher: everything
[`ah <agent>`](direct-launchers.md) does, with the agent chosen by
configuration rather than by the subcommand. Prefer it in a script, which
otherwise hard-codes a preference the project is supposed to own.

Every option is the per-agent launchers' own, flattened from the same
definitions — including `--branch`, `--role`, `--non-interactive`, the sandbox
flags and `--detach` / `--no-detach` — and the launch runs the same code, so
the two forms cannot drift apart. With no `PROMPT` it starts
[empty](direct-launchers.md#starting-empty).

**Which agent.** `--agent TYPE[@VERSION]` wins and is taken at the caller's
word. Otherwise the `default-agents` array
([Configuration.md](../Configuration.md#keys)) chooses, **in order**: the first
entry whose agent CLI is installed on this host. Availability is consulted
because the configuration lists several, and "the first one" is only a choice if
something decides between them.

Nothing is hard-coded. With `default-agents` unset or empty this **refuses**,
naming both remedies and listing the agents that are installed; defaulting to
some agent would make the configuration ornamental. Configured but none
installed is a different refusal, naming what was asked for and what is here.

A `@VERSION` other than `latest` is refused rather than dropped: a local launch
runs the agent binary that is installed and cannot select a version, so
silently ignoring the pin would hand the caller an agent it did not ask for.

**Which priority.** `--priority <urgent|high|normal|low>` sets the new session's
priority ([Inbox-Prioritization.md](../Inbox-Prioritization.md#session-priority)).
It is precedence-participating: `--priority` > `AH_PRIORITY` > `[inbox]
default-priority` ([Configuration.md](../Configuration.md#inbox-section)), and
`normal` when none is set. `ah task`, `ah agent start` and the direct launchers
take the same flag.

The level is stored on the session's record, and the launch writes that record
before the agent starts: a `--detach` launch registers the session before it
spawns its child, and a recorded foreground launch (the default) registers it
before its recorder starts, so either session can be changed afterwards with
`ah session priority`. Two launch shapes create **no** session record of their
own: a launch with `--no-record`, and `ah agent start`. Both validate every layer
and refuse an invalid level, and both answer one question the same way — does
something else hold the session record they run inside?

- A recorder reports the session to a task manager (`AH_TASK_MANAGER_SOCKET`,
  which `ah agent record` exports with the session's `AH_SESSION_ID`; or
  `ah agent start --task-manager-socket`): this is how a local task manager and
  the daemon's executor run every agent, as
  `ah agent record … -- ah <agent> --no-record …`. The socket's owner created
  the session with its level. When
  the recorder reports to the local daemon and the daemon has no row for the
  session yet — a bare `ah agent record --task-manager-socket <daemon socket>` —
  the launch registers the row with its level before the agent starts. An
  explicit `--priority` that the record does not carry is reported as not
  applied; an inherited `AH_PRIORITY` or configured default is not.
- A Direct API base URL, a detached launch's child, or the `--no-record` child
  of a recorded launch: the remote server or the launcher created the record
  with the level.
- Otherwise — a `--no-record` launch or `ah agent start` run on its own — no
  session list, inbox or `ah session priority` can see the session, so it cannot
  store a level; when a layer set one the launch prints, on stderr,
  `warning: session priority <level> (from <layer>) is not stored: …` and runs.

**Which description.** `--description <TEXT>` gives the session a one-line
label, stored on the session's record next to its priority (so a `--no-record`
launch keeps none) and printed by `ah session list` and `ah session show`. It is
what this machine's daemon discloses to the servers it registers the session
with, where it identifies the session in place of the working directory they
never learn ([Auto-Daemonization.md](../Auto-Daemonization.md) AD-REQ6). The
text is trimmed and must be one line of at most 200 characters with no control
characters; anything else is refused before the launch starts. A launch without
it has no description, here or on a server: none is derived from the working
directory or the prompt.

**Which name.** `--name <NAME>` gives the session its name, the slug its
handle is made of ([Session-Handles.md](../Session-Handles.md)). Without
`--name` the session is given a generated name (`brisk-otter-42`). The name
must match SH-REQ2 (lowercase, at most one inner `@`, at most 64 characters).
Anything else is refused before the launch starts, and the name is never
rewritten. A name held by another live session of the same scope is refused,
and the refusal names that session, unless `--replace` is also given; then the
handle moves to the new session. The name and the description are independent:
neither is derived from the other.

### ah session priority

```text
ah session priority <SESSION_ID> <LEVEL> [OPTIONS]

DESCRIPTION: Change a session's priority

OPTIONS:
  --remote-server <URL>       REST server to address (default: the local daemon)
  --api-key <KEY>             API key for the REST server
  --bearer-token <TOKEN>      Bearer token for the REST server
  --team <TEAM>               Active team for the request

ARGUMENTS:
  SESSION_ID                  The session to change (an id prefix is accepted)
  LEVEL                       urgent, high, normal or low
```

Sends `PATCH /api/v1/sessions/{id}` with `{ "priority": "<LEVEL>" }` and prints
the new level (the updated session with the global `--json`). A change is
recorded on the session's timeline as a `priority_changed` event (`from`, `to`,
`by`) and broadcast over SSE, so every open view re-sorts; setting the level the
session already has records nothing. An unknown level is refused before any
request is sent. A fork or a child session took its parent's level when it was
created and is not affected by later changes to the parent.

### ah session notify

```text
ah session notify <SESSION_ID> --kind <KIND> --summary <TEXT> [OPTIONS]

DESCRIPTION: Append one notification to a session's channel, without a turn

OPTIONS:
  --kind <KIND>               fleet_ask.answered, fleet_ask.commented or fleet_ask.triage
  --summary <TEXT>            One line saying what happened (at most 500 characters)
  --follow-up <CMD>           The command that turns the event into detail
  --payload <JSON>            A JSON value (at most 4096 bytes); checked, not streamed
  --source <NAME>             The tool sending it (the event's source is operator_tool:<NAME>)
  --idempotency-key <KEY>     A retry with the same key appends nothing
  --remote-server <URL>       REST server to address (default: the local daemon)
  --api-key <KEY>             API key for the REST server
  --bearer-token <TOKEN>      Bearer token for the REST server
  --team <TEAM>               Active team for the request

ARGUMENTS:
  SESSION_ID                  The session to notify (an id prefix is accepted)
```

> "Why is the fleet delivery still not preferring the `ah agent notifications`
> pathway that I believe most sessions are activating now"
> — approved 2026-12-17 by ZK ("Yes, we should build this.")

The command lets the operator's own tools, such as the fleet's question tool,
tell a session something without opening a turn. Sending through
`ah session prompt` forks the session, snapshots its workspace and waits on its
delivery lock. One uncertain earlier delivery (`409 delivery_uncertain`) then
blocked every later message. This command appends to the session's
notification queue directly, so an attached `ah agent notifications` writes the
event as one line at once
([Agent-Notification-Channel.md](../Agent-Notification-Channel.md) ANC-REQ8).

It sends `POST /api/v1/sessions/{id}/notifications` to the resolved server, the
same way `ah session priority` does. That server is the local daemon, or the
one the global `--api-base-url` / `AH_API_BASE_URL` names, so every target
behaves the same and wakes live readers. The command never writes the daemon
database itself. It needs no `AH_SESSION_ID`.

It prints the event's id (`notified <session> event <id>`, with
`(already recorded)` on a replay and `(no reader attached)` when
`reader_present` is false). With the global `--json` it prints the answer,
`{event_id, session_id, kind, reader_present, replayed, payload?}`. It exits
0 on success. It exits non-zero, with the server's reason on stderr, for an
unknown session, a refused kind, an invalid summary or payload, or an
unreachable server. A `--payload` that is not JSON is refused before any
request is sent.

### ah session rename

```text
ah session rename <SESSION_ID> <NAME> [OPTIONS]

DESCRIPTION: Rename a live session

OPTIONS:
  --remote-server <URL>       REST server to address (default: the local daemon)
  --api-key <KEY>             API key for the REST server
  --bearer-token <TOKEN>      Bearer token for the REST server
  --team <TEAM>               Active team for the request

ARGUMENTS:
  SESSION_ID                  The session: an id, a handle (host:name, @name) or an id prefix
  NAME                        Its new name (Session-Handles.md SH-REQ2)
```

Sends `PATCH /api/v1/sessions/{id}` with `{ "name": "<NAME>" }` and prints the
session's id and its new handle in full (the updated session with the global
`--json`). The name is taken in the scope of the session's handle
([Session-Handles.md](../Session-Handles.md) SH-REQ8). A name that breaks
SH-REQ2's grammar is refused before any request is sent, naming the rule. A
name a live session of the scope holds is refused, naming that session
(SH-REQ5). An ended session cannot be renamed. The old name stays in the
session's handle history, which `ah session show` prints under `Names:`.

A session renamed on its machine's daemon carries the new name to every server
it is registered with in its next registration, and each server moves its
handle when the name is free there. The fleet's tmux launcher renames a session
whenever its window is renamed (`~/dotfiles/bin/tmux-ah-rename`).

### ah session list

```text
ah session list [OPTIONS]

DESCRIPTION
  List sessions, optionally filtered by status, workspace, or repository.

OPTIONS
  --status <...>              Filter by session status
  --page <N>                  Select a 1-based result page (default: 1)
  --per-page <N>              Sessions per page (default: 50)
  --all                       Request the full unbounded session list
  --runner-behind             Only running sessions whose runner is on an older
                              Agent Harbor build (Live-Upgrades.md § Display)
  --upgrade-pending           Only running sessions with an agent upgrade pending
                              (Live-Upgrades.md § Display)
                              (with --runner-behind: only those marked both)
  --handle <HANDLE>           Only the sessions shown with this handle: a full
                              handle <qualifier>:<name>, or a name (@<name> or
                              bare) in any scope
  --manager <MANAGER>         Only the sessions whose handle's name ends in
                              @<MANAGER> (Session-Handles.md D4)
  --workspace <...>           Filter by workspace
  --repo <...>                Filter by repository
  --server <NAME|URL>         Target server (catalog name or URL); wins over --remote-server
  --remote-server <NAME|URL>  Target remote server
```

Every REST-backed `ah session` command accepts `--server <NAME|URL>`. The value
is resolved exactly as `ah login --server` resolves it and authenticated with
the session `ah login` stored for that server (renewed when it has expired or is
refused) or else the catalog entry's API key; an explicit `--api-key` /
`--bearer-token` wins (Self-Hosted-Fleet.md §3.5). A server that answers `401`
fails the command with a message naming `ah login`.

Under auto-daemonization, `ah session` commands (`list`, `view`, `attach`, `stop`, `prompt`, `diff`, `timeline`) connect to the local resident daemon via its local control socket (`control_sock`). If the daemon is not running, it is auto-spawned on demand.

In Connected Servers Mode (with one or more servers configured under `[servers.<name>]`), the local daemon maintains persistent connections to all upstream servers and tracks an in-memory session routing table. When a command references a `SESSION_ID`, the local daemon automatically determines whether the session is workstation-local or belongs to an upstream server, transparently brokering the operation upstream without requiring the user to specify `--server` or `--api-base-url`. When listing sessions, the daemon federates listings across all connected servers and local storage.

SESSION IDENTIFIERS:

- REST-backed session commands require an explicit `SESSION_ID`; use
  `ah session list --status running` to discover recent running sessions.
- `--handle` and `--manager` `[status:proposed]` are the server's `handle` and
  `manager` filters ([REST-Service/API.md § List Sessions](../REST-Service/API.md#list-sessions)),
  so paging and the total count only the matching sessions. A server that
  answers a session that does not match (one older than the filters) fails the
  command, naming the filter it ignored, rather than printing an unfiltered
  list as if it were filtered
  ([issue](../../issues/2026-11-17-a-cold-session-list-page-waits-on-every-listed-sessions-history-for-cache-warmth-and-the-list-has-no-handle-or-manager-filter.org)).
- `ah session list` is bounded to 50 recent sessions by default so large
  recording stores remain inspectable from the CLI and WebUI automation. Use
  `--page`/`--per-page` for paging or `--all` for diagnostics that require the
  complete REST response.
- In single-user local daemon mode, `ah session list` also includes
  foreground launcher sessions that have durable daemon event recordings.
- Each row is the session's short id and status, then, when known,
  `reconnecting`, the agent's reported outcome, whether it awaits input,
  the `UPGRADE` state (`pending agent 2.1.312→?`, `runner behind`;
  Live-Upgrades.md § Display), `host: <name>` when the
  session names the machine it runs on, and the session's `--description`;
  `--json` carries them as `workspace.host` and `description`.
- **Sub-sessions fold under their parent.** A session whose parent
  (`parentSessionIds`, the session DAG of
  [`ah session children`](#ah-session-children--ah-session-tree), which also
  links an imported sub-agent or fork to its parent session,
  [Fleet-Session-Archive.md §3](../Fleet-Session-Archive.md#3-import-flow)) is
  among the listed sessions is printed right after that parent, indented by two
  spaces per level, instead of as a row of its own at its place in the order:

  ```text
  6c1e2a4f completed host: build-03
    a7342e21 completed host: build-03
    b91f0c33 completed host: build-03
  0f5c77d1 running
  ```

  - The row itself is unchanged: the indentation is leading spaces before the
    id column, so a reader that splits on whitespace (`awk '{print $1}'`, a
    shell `read`) reads the same fields, and one that splits on tabs trims the
    first field.
  - The parents and the children keep the list's order (most recent first)
    among themselves. A session naming several listed parents (a merge node)
    is printed once, under the first of them in `parentSessionIds`.
  - A session whose parent is not among the listed sessions (another page, a
    filtered-out status, a parent the server does not hold) is printed at top
    level at its own place, so nothing a page holds is hidden, and paging is
    unchanged: a page is the same sessions, folded. A parentage cycle, which
    the ledger should never hold, is broken at the first of its sessions in
    the order, which is printed at top level.
  - `--json` is the flat page the server returned, in its order; each session
    carries its `parentSessionIds`, from which a consumer folds it.

- Primary form: `<branch_name>` (branch name on the target repo).
- If the same branch exists in multiple repos, we use `<repo>/<branch_name>` as the session ID where `<repo>` is the VCS root directory name.
- If still ambiguous (multiple sessions with same `<repo>/<branch_name>`), numeric suffix: `<repo>/<branch_name>.<N>` (N starts at 1).
- `ah session list` includes repo name and creation time; output is sorted by creation time (most recent first).
- Without `--json`, a list with no rows says so on stderr, naming where it
  looked — the local daemon or the server, with its address — and the filters
  that matched nothing (for example
  `No sessions on the local daemon at <URL> that match --status running.`).
  When the server reports matching sessions but the
  requested `--page` is past them, the note says that page is empty and gives
  the total and `--per-page`. stdout stays empty, so a script counting rows
  still counts zero, and the exit status is 0. `--json` prints the empty page
  unchanged (`{"items":[],"total":0}`) and adds nothing to stderr.
- Every `<SESSION_ID>` argument of the `ah session` commands (and
  `ah agent notifications --session`) accepts a unique prefix of the id, as git
  accepts an abbreviated sha — see [Session id prefixes](#session-id-prefixes).

#### Session id prefixes

The WebUI task feed shows the first eight characters of a session id, so a
session id argument resolves git-style:

- **The server resolves it** `[status:proposed]`. A REST-backed command
  sends an argument that is not a full id to its target's resolver,
  `GET /api/v1/sessions/resolve?ref=<argument>`
  ([REST-Service/API.md § Get Session](../REST-Service/API.md#get-session)),
  which reads an exact id, a full or short handle
  ([Session-Handles.md](../Session-Handles.md) SH-REQ7) and an id prefix by the
  rules below, and the command then addresses the session by the id it
  answers. The resolver's answer is the command's own first request, so it is
  not bounded by a timeout of its own: a busy server is waited for as the
  command would wait for it, and is never reported as a missing session. A
  reference naming several sessions (`409`) fails the command, listing each
  candidate's id and handle. One naming none (`404`) is matched against the
  candidates the server cannot see — this machine's report store and its
  connected servers' sessions, when the target is this machine's daemon — and
  otherwise used as given, so the command's own not-found error names it.
  When the resolver cannot be asked (no target, an unreachable server, an
  error answer) the argument is used as given. A remote server older than the
  resolver answers it `404`, so there too the argument is used as given and an
  id prefix is not expanded
  ([issue](../../issues/2026-11-17-ah-session-show-by-handle-hangs-on-a-loaded-hub-and-a-failed-path-resolution-answers-404.org)).
- **An id that resolves as given is never rewritten.** The argument is first
  looked up exactly as typed — the resolver tries the exact id first, the
  report store is asked for its report, this machine for its session socket —
  and is expanded only when that lookup definitively says "not found". A server
  can serve a session it does not list, so a longer listed id that merely starts
  with the argument must not replace it. When the lookup cannot be answered
  (no target, an unreachable server) the argument is used as given.
- Otherwise a **unique prefix** resolves to the full id it names.
- An **ambiguous** prefix fails, listing the matching ids (at most 10, then a
  count of the rest).
- A prefix shorter than **4 characters** is refused unless it is an exact id:
  unique today, it would silently name a different session once another is
  created.
- **No match** is the command's ordinary not-found error, naming what it
  consulted.
- **Case:** a parent segment spelled only in hex digits and `-` (an abbreviated
  UUID) matches case-insensitively, as git matches an abbreviated sha. A child
  suffix and every other id (`ses_1`, a branch name) are case-sensitive.
- A child id is `<parent>.<suffix>` (an `ah review` reviewer is
  `<uuid>.corner-cases`). An argument containing `.` matches segment-wise — the
  head as a prefix of the parent id, the rest as a prefix of the suffix — so
  `a7342e21.corner-cases` and `a7342e21-62c3.corner` resolve. An argument
  without `.` prefers top-level sessions, so a parent's short id is not
  ambiguous with its own children; only when it prefixes no top-level id is it
  matched against child ids.

Where candidates come from:

- REST-backed commands ask their REST target's resolver (above). Only when it
  names nothing and the target is this machine's daemon do they list that
  daemon's sessions, plus the local report store (a remote server's sessions
  are not described by local reports).
- `ah session report` resolves from the report store first and needs no server
  or daemon; only when no stored report matches does it consult a configured
  server or an already-running daemon, never starting one.
- `ah session view` and `ah session attach` stay local-first: a session socket
  on this machine for the argument as given is used with no network call.
- `ah agent notifications --session` resolves against the session records of the
  authenticated organization only.
- Every candidate _listing_ is bounded by a short timeout, so an unreachable
  server cannot stall a command before its normal path. The resolver is not a
  listing: it is the command's normal path. When the session listing times
  out or fails and the prefix then matches nothing, the command says so on
  stderr before its ordinary not-found error, so a transient outage is not
  mistaken for an unknown id:

  ```text
  warning: could not resolve session prefix `a7342e21` within 3s (the session store is busy); pass the full id or retry
  ```

An argument that is already a full id (a canonical UUID, optionally with a
`.<suffix>`) is used as given, with no lookup — so the suffix after a full
parent UUID is not abbreviated. `ah session join` does not resolve prefixes: its
`<TARGET>` is classified as a URL, share link or local name first.

### ah session attach

```text
ah session attach <SESSION_ID> [--read-only] [--server <NAME|URL>]
                               [--backlog <screen|N|none>] [--token <TOKEN>]
                               [--split <none|horizontal|vertical|auto>]
                               [--title <TITLE>] [--multiplexer <MULTIPLEXER>]
                               [--connect-timeout <DURATION>]
ah session attach --running [--executor <ID>] [--server <NAME|URL>]
                            [--split <MODE>] [--multiplexer <MULTIPLEXER>]
                            [--read-only] [--backlog <screen|N|none>]
ah session attach --launched <SESSION_ID>

OPTIONS
  --read-only            Watch without typing. Enforced on the machine running
                         the session, not merely in this client.
  --server <NAME|URL>    Server to ask about fleet sessions: a [servers.<name>]
                         catalog name or a URL. Defaults to the configured /
                         logged-in server. Its stored session or catalog API
                         key authenticates the lookup and the WebSocket upgrade.
  --backlog <screen|N|none>
                         How much of the current screen to repaint before live
                         output resumes. Default `screen`.
  --launched <SESSION_ID>
                         Internal: the viewer a launch replaces itself with, so
                         the terminal it ran in shows the run from now on.
                         Conflicts with --running, --split and --title. Attaching
                         does not restart the session's own process.
  --token <TOKEN>        Capability token, when the id names a session shared
                         from outside your fleet. Alias: `--st`. Not accepted
                         with --split or --running (see PLACEMENT).
  --split <MODE>         Open the attachment in the terminal multiplexer
                         instead of this terminal: `none` in a new full window
                         named after the session, `horizontal` / `vertical` /
                         `auto` as a split of the current window. See
                         PLACEMENT.
  --title <TITLE>        With --split: the title of a window opened by
                         `--split none` (default `ah-attach-<SESSION_ID>`).
  --multiplexer <MULTIPLEXER>
                         With --split or --running: where to place it (`tmux`,
                         `zellij`, `screen`, `wezterm`, `kitty`, …). Default:
                         the configured `terminal-multiplexer` (or the TUI's
                         `multiplexer`; `auto` counts as unset), else the
                         multiplexer this command runs in.
  --running              Open a placement for every running session of the
                         server that has none yet. Idempotent. `--split`
                         defaults to `none` here.
  --executor <ID>        With --running: only sessions placed on this executor.
  --connect-timeout <DURATION>
                         How long the first connection to the server keeps
                         being retried while it fails transiently (see FIRST
                         CONNECTION): `30s`, `2m`, `500ms`, or seconds; `0`
                         tries once. Default 30s; also read from
                         AH_ATTACH_CONNECT_TIMEOUT.

DESCRIPTION
  Attach your terminal to a running session's live terminal, wherever that
  session is running. Works like `tmux attach`: you see the real terminal
  output, your keystrokes go to the session, and detaching leaves it running.

  Locality is not something you have to know or state. `ah session attach`
  resolves <SESSION_ID> in this order and uses whichever matches first:

    1. A session on this machine        → attaches directly over the recorder's
                                          local session socket (no network).
                                          A session launched directly from a
                                          terminal (`ah claude`, …) serves no
                                          session socket; its recorder reports
                                          to this machine's daemon, so with no
                                          server configured the attach goes
                                          through that daemon's terminal
                                          WebSocket instead (loopback only).
    2. A session on any machine in your → the server you are signed in to
       fleet                              mediates: it opens a terminal stream
                                          over that executor's enrollment
                                          channel and pipes it to you.
    3. A share permalink / token         → `ah session join` semantics.

  With no server named (no `--server`, `--remote-server`, `--api-base-url` or
  configured `remote-server`), case 2 is the local daemon's: a running daemon
  that does not hold the session itself is asked to attach it
  (`AttachSessionTerminal` on its control socket). When the session runs on
  one of its connected `[servers.<name>]`, the daemon opens that server's
  terminal WebSocket with the entry's credential (its `ah login` session or
  API key, which never reaches this command) and the attach reads and writes
  the terminal over the control connection; a session on an offline server
  fails with that server's connection state, and a session nobody knows falls
  through to case 3 with an error naming the servers asked
  ([Remote-Mode.md §3.5](../Remote-Mode.md#35-transparent-cli-brokering)).

  Case 2 requires a server (`ah login`, or `--remote-server`); the machine
  running the session does NOT need a public address, an SSH daemon, or an open
  inbound port. Its executor already holds an outbound connection to the
  server, and the terminal stream rides that.

  Two internal flags are hidden from `--help` and are not part of the
  reference: `--check-viewer <STATE_FILE>` and `--resume-viewer <STATE_FILE>`
  are the two halves of an in-place viewer upgrade, run by the old viewer in
  the new build (Live-Upgrades.md § Viewer Upgrades). `--check-viewer` follows
  the session the state names, prints `ready` and exits; `--resume-viewer`
  becomes the viewer the state describes, its duties included, and removes the
  file.

BEHAVIOR
  - On attach the current screen is repainted from the session's scrollback
    before live output resumes, so you never land on a blank terminal.
    `--backlog` selects how much: `screen` (default), a byte count, or `none`.
    The WebUI and Electron terminal panel are painted from a snapshot of the
    serving side's terminal model instead (screen, scrollback, cursor and
    terminal modes; REST-Service/API.md § "Attach Session Terminal"). This
    command keeps the byte backlog on a local session until Live-Upgrades
    LU-M3 gives its viewer the snapshot; an attach to a direct session through
    a server already starts from one, beginning with a terminal reset.
  - Detaching (Ctrl-b d by default, or just closing the terminal) does not stop
    the agent, does not end the session, and does not lose output — the session
    keeps recording. Reattaching later replays and resumes.
  - Several people may attach at once. Output fans out to everyone; keystrokes
    from every read-write attachment interleave into the one terminal, exactly
    as a shared tmux window behaves.
  - The terminal is sized to the smallest attached client so nobody sees a
    truncated screen; detaching may grow it back.
  - `--read-only` attaches without the ability to send input. Read-only is
    enforced on the machine running the session, not merely in your client.
  - A dropped network connection detaches; it never kills the session. The
    client reconnects by itself, with backoff capped at 30 s, also across a
    restart of the server, and the reattach repaints the screen.

FIRST CONNECTION
  Reaching a fleet session takes two requests before anything is on the
  screen: the server is asked whether it has the session, then the terminal
  WebSocket is opened. While either fails in a way that may pass by itself,
  it is retried with capped exponential backoff (200 ms doubling to 2 s),
  under one deadline for both (--connect-timeout, default 30 s); each attempt
  is bounded at 10 s. Transient means:

  - nothing is listening yet (connection refused), or the connection was
    reset, aborted or timed out — a server still starting, or a machine so
    loaded that the first loopback handshake misses;
  - a `5xx` answer, e.g. `503` from a server or proxy that is starting.

  An answer is final and fails at once with its own message: `401` (naming
  `ah login` and `api_key_file`, after one renewal of a stored session),
  `403`, `404` for a session the server does not have, a credential that
  cannot be produced, a malformed URL or a TLS failure. When the deadline
  passes the last failure is reported, with the attempt count. This matters
  most for an attachment placed in a multiplexer pane (PLACEMENT), which
  runs where nobody may be looking: an attach that gave up on its first
  attempt left a pane — or, on GNU screen, no window at all — with no
  attachment in it. Whatever ends an attach with an error is also written
  to the log (`AH_LOG_FILE`, or the configured log file).

ATTACH IS NOT A LOG VIEWER
  Attach connects to the PTY the agent runs under: the agent's own full-screen
  TUI is repainted in your terminal and your keystrokes drive it.
  `ah session logs --follow` and `ah session watch` stream a read-only text
  feed of the session instead; they cannot show or drive a full-screen TUI.

PLACEMENT (--split, --running)
  With --split the attachment opens in your terminal multiplexer instead of
  this terminal, through the same SplitMode placement the TUI dashboard's
  session launcher uses: `none` opens a new full window named after the
  session (--title overrides), the natural choice for a full-screen agent TUI;
  `horizontal` puts a new pane below the current one, `vertical` and `auto`
  beside it. A split asked for outside any pane of that multiplexer opens a
  window instead and says so. Inside tmux the placement goes to the server and
  session you are in, not to Agent Harbor's dashboard server.

  The new window or pane runs the plain form, `ah session attach [--server
  <NAME|URL>] [--read-only] [--backlog …] <SESSION_ID>`, with the server you
  named (or the default this command would have used). It never receives a
  credential, on its command line or in its environment: it authenticates as
  any `ah` you start does (the session `ah login` stored, or the catalog
  entry's `api_key_file`). It uses the default first-connection deadline
  (FIRST CONNECTION), or AH_ATTACH_CONNECT_TIMEOUT where the multiplexer
  passes it on. For that reason --api-key, --bearer-token and
  --token are refused with --split and --running.

  A pane already attached to the session is focused instead of duplicated. It
  is recognised by a marker the multiplexer keeps on the pane, and only a
  live pane counts (one whose attach has exited does not block a new one):

  - tmux: the pane user option `@ah_attach_session`, set on every placement;
  - zellij (0.44 or later): the pane's name, `ah_attach_session=<SESSION_ID>`,
    set on every placement; the tab of a `none` placement keeps its own name
    (`ah-attach-<SESSION_ID>` or --title). Only the zellij session the
    command runs in is searched;
  - GNU screen: a split's window is titled `ah_attach_session=<SESSION_ID>`; a
    `none` window keeps the title it was opened with and is recognised by it,
    so --title must be given again to find a window opened with --title;
  - every other backend (WezTerm, kitty, …) has no pane markers: a `none`
    placement is recognised by its window title, but a split pane is not
    recognised again. Placing a split there succeeds and prints a warning
    that placing the same session again opens another pane; use `--split
    none` where that matters.

  On zellij and GNU screen the window opened by `none` runs the attach
  itself (it is not an idle shell the attach is typed into).

  --running opens one placement (default: a window) for every running session
  of the server, or of one executor with --executor, that has none yet, and
  leaves the others alone — so running it again after a reboot restores one
  window per running session, and running it later opens only the sessions
  started since.

AUTHORIZATION
  Read-write attachment requires the `executor.attach_terminal` permission,
  which is deliberately distinct from `executor.read_logs` — reading a
  recording is observation, typing into a live agent is control. See
  Executor-Enrollment.md §3.4.1.

SEE ALSO
  `ah session join` — the same runtime reached through a share permalink or
  capability token, for people outside your organization.
```

### ah session run

```text
ah session run <SESSION_ID> <PROCESS> [ARGS...]
ah session run <SESSION_ID> [--tty] -- <COMMAND>

DESCRIPTION
  Launch a process (e.g., VS Code, debugger) in the session's workspace and
  runtime context, as the `--` form below describes, to inspect the filesystem
  and running processes.

  ☐ The `--` form runs a shell command line in the session's runtime context,
  with the session's workspace as its working directory: for a local session,
  where its agent sees the workspace (for a session whose workspace is bound
  over the source path — a ZFS or Btrfs clone, or on Linux an AgentHarborFS
  branch made through the kernel transport — in the same path-preserving view,
  at the source path, where `sudo` is unavailable; for any other AgentHarborFS
  session, interpose or off Linux, in the branch directory its agent works in,
  with no namespace; otherwise directly in the workspace), inside the container or VM
  for a devcontainer or VM session, and on the session's executor over its
  terminal channel for a remote one. `--tty` allocates a terminal for an
  interactive tool. It runs with the caller's rights, not under the agent's
  sandbox policy. This is how the session TUI's workspace tools run
  (TUI-PRD.md "Task Window and Workspace Tools").

ARGS
  PROCESS   Process to launch (e.g., vscode, debugger)
  ARGS      Arguments to pass to the process
  COMMAND   A command line, run by the user's shell
```

### ah session report

The agent-written section comes first from the session's report file
(`$AH_SESSION_REPORT_FILE`) and only then from the final-message capture below;
see [Sub-Session-Reporting.md](../Sub-Session-Reporting.md#how-the-result-reaches-the-parent).
The verdict line ends with the report's `outcome:` word ("the agent reports
outcome partial") when it states one, and Agent Harbor's annotations —
uncommitted changes, a missing report file, a background job still running —
follow it under their own heading in the concise output, above the external
banner. `--detail` labels the agent's section as its report or its final
message. `ah session list` adds an `outcome: <word>` column and
`ah session show` a `Reported:` line for a session whose report states one.

```text
ah session report <ID> [OPTIONS]

DESCRIPTION
  The single advertised report for a finished run or session. `session.finished`
  on the agent notification channel names exactly this command in its
  `follow_up`, so a reader turns an event into an answer without having to learn
  a run's artifact layout (see Agent-Notification-Channel.md § "The final
  report").

  ID is a session id or a run id. A review run is identified by its run
  directory's name and registers no session, so both resolve.

  The report is assembled on the caller's side, before any worker workspace is
  torn down, and stored beside the daemon database. It therefore answers after
  an isolated workspace is gone, and it answers from the moment a run starts.

  Every session a recorded `ah` launch starts has one, detached or not. (An
  unrecorded `--no-record` launch that registers its own session row because
  it runs under an `ah agent record` it did not start assembles none, and
  `ah session report` says the daemon holds it, below.) A FOREGROUND direct
  launch (`ah claude ...`, `ah session new ...` without `--detach`)
  assembles its report when it registers its session, before its recorder
  starts, and settles it when the agent ends, exactly as a detached launch
  does: the same report, carrying the outcome (`succeeded`; `failed` for a
  failure the launch observed itself; `interrupted` for a non-zero exit no
  stop explains, an agent ended by a signal the launch did not send, and a
  launch that received `SIGTERM` or `SIGHUP`; `stopped` after an operator's
  stop; operator decisions of 2026-11-12,
  [Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12)) and the failure text, and one `session.finished` published
  on the session's queue. Holding the terminal is not a reason to publish
  nothing: the caller of a foreground launch may itself be an agent waiting on
  `ah agent notifications`.

  An ID with no stored report is refused, and the refusal says which of two
  things it is. When this installation's daemon database holds a session row
  for ID, the session exists and no report was ever assembled for it (a
  session recorded before foreground launches assembled reports, the
  `--no-record` launch above, or one whose report store could not be
  written); the refusal says so and names
  `ah session show <ID>`. The database is read as a file, read-only: the
  refusal neither starts nor waits for a daemon, and never creates or migrates
  its database. Otherwise the id is unknown here: it is wrong, or the run was
  started by another installation.

  Output is concise by default: the verdict, the retries and the next action.
  `--detail` adds the agent-written sections, which quote the reviewed material
  and are framed as external input rather than as substrate-authored text.

  The concise output states five things beyond the verdict, and all five are
  substrate-computed (Agent-Notification-Channel.md § "What a run's terminal
  state is derived from, and what the report states"):

    * the PHASE a run that is still going is in, named in the verdict line, so
      "reviewers done, resolving conflicts" is distinguishable from "finished"
      without reading a log. A finished run is in no phase and names none;
    * which of the run's own PHASES did not succeed, when every worker passed
      and the run failed anyway — the one case a reader is least equipped to
      guess at, because no worker's account mentions it;
    * the RETRIES each child cost: attempts made, retries delivered, the budget
      and what is left of it. Without them a slow child and a child being
      retried to exhaustion are the same observation;
    * the run's RESOURCE DISPOSITION, when it is not "released". A run that kept
      or could not release what it allocated says so here, because that is the
      difference between "done" and "done, and something of yours is still
      allocated", and the next action names it instead of "nothing";
    * the SHAPE of what there is to read — a few sizes and counts Agent Harbor
      measured at settle (§ "The shape line" below) — so a reader chooses
      between stopping here, `--detail`, the log and the diff before spending
      tokens on any of them.

  A session with NO workers — a direct agent launch such as
  `ah codex --detach`, or a command that does its work itself — has no worker
  clause in either line: its outcome is the agent process's exit status, which
  says nothing about whether the work is done. Its agent-written section is
  the agent's own FINAL MESSAGE, copied from the detached log when the run
  settles and framed under the same external banner as a worker's account. It
  is recovered where the output has a readable boundary — `codex exec`'s last
  `codex` section, and `claude --print`'s output (plain text, or the `result`
  object of `--output-format json|stream-json`). An interactive TUI's byte
  stream, `codex exec --json` and an ACP launch are not read. The next action
  sends a reader to `--detail` when the final message was recovered, and to
  the log (`--artifacts`) when it was not.

  A run that ended `failed` or `interrupted` with a recorded failure reason
  states that reason in the next action, ahead of everything above, and
  names the log beside it: that reason is the answer to the question such a
  run raises. An `interrupted` run's reason is worded as the end of an
  execution that can be resumed, not as "it failed": a crash keeps its
  failure reason (operator decisions of 2026-11-12,
  [Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12),
  decision 2), and is not a failure. A `stopped` or `cancelled` run states no
  reason, because the error its signalled process tree ended with is the
  stop's, not the run's. The final message is never carried
  in `session.finished`. Only the last 256 KiB of the log are read, the
  message keeps its last 200 lines and 16 KiB, and every escape sequence and
  control character other than newline and tab is removed from it both when it
  is stored and when it is rendered, so an agent's words cannot drive the
  reader's terminal. How long the kept message is, and whether the bound cut
  it, is stated on the shape line.

ARGS
  ID   The session or run id the notification named

OPTIONS
  --detail      Include each worker's own account of what it did, or a
                worker-less session's agent's final message
  --artifacts   Print the run's artifact paths (debugging; not the advertised
                interface)
```

#### The shape line

The concise output is where a reader decides how deep to pull: stop at the
verdict, read `--detail`, open the log, or diff the branch. The verdict and
`next:` lines say _what happened_; they do not say _how much there is to read_,
so a reader who wants to know whether `--detail` is four lines or 16 KiB has
to fetch it to find out, and every fetch is paid for in context
(Agent-Notification-Channel.md § "The final report", "Concise by default,
fuller on request"). The **shape line** closes that gap: one line of numbers
Agent Harbor measured itself when the session settled, printed after the
verdict and before the retry line.

```text
codex ses_01JD8Z succeeded after 3m6s; the agent reports outcome done
shape: final message 280 B (4 lines); 2 uncommitted files (2 new); diff n/a; 11 turns, 38 tool calls; 0 retries, 0 restarts; stall warnings n/a; log 12 KiB
next: ah session report ses_01JD8Z --detail — the agent's own report; its exit status does not say whether the work is done
```

The rules:

- **Substrate-authored only.** Every field is a count or a byte size that Agent
  Harbor measured; none is parsed out of, or quoted from, agent text. A length
  measured on the agent's final message is Agent Harbor's fact _about_ that
  text, not the text, so the line sits above the external banner beside the
  annotations, and `session.finished` may carry it (Agent-Notification-Channel.md
  § "What the notification may say, and what it may not"). The test that pins
  the `session.finished` summary against agent prose pins this line and its
  clause too.
- **`n/a`, never `0`, for what was not observed.** A launch whose events were not
  recorded has no turn count; printing `0 tool calls` for it would send the
  reader away from `--detail` on a number that was never measured. Every field
  distinguishes "none" from "not observable for this launch", in the line as
  `n/a` and in `--json` as `null`.
- **Measured at settle, kept with the report.** The numbers are fields of the
  stored report, computed by the settlement that writes it. They therefore
  answer after the workspace and the log are gone, and the log size matches the
  file the final message was read from. A launch that settles twice (the inner
  and the outer settlement) recomputes them and keeps the later observation, as
  it does the annotations.
- **Nothing but retries is summed over children.** A fan-out run's line carries
  what the run itself has — its retries, its log — and `n/a` for the rest; a
  child's own report has the child's numbers, and the per-child retry line
  remains the place that lists attempts, budget and remainder.
- **Derivable at settle, or the capture is named.** Each field below says where
  its number comes from. A field whose data the settlement cannot yet read names
  the capture it needs and is `n/a` until that capture ships. No field may be
  filled in by reading agent output for a number the agent states.

The fields, in the order the line prints them. The key is the `--json` name.

| Field                                             | Definition                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Source at settle                                                                                                                                                                                                                                                                                                                                                             |
| ------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `final_message_bytes`, `final_message_lines`      | Length of the stored agent-written section — the report file's kept head or the final message's kept tail, after the bounds and the control-character scrubbing above — in bytes and in lines.                                                                                                                                                                                                                                                                 | The stored text; no new read.                                                                                                                                                                                                                                                                                                                                                |
| `final_message_truncated`                         | `true` when the capture cut the section at its bound (200 lines / 16 KiB). The length _before_ the cut is not stated: the two capture sites would have to return it, a small capture that is deferred.                                                                                                                                                                                                                                                         | The stored flag.                                                                                                                                                                                                                                                                                                                                                             |
| `uncommitted_files`, `uncommitted_new_files`      | Paths `git status` lists in the session's working copy at settle (staged, unstaged, untracked), and how many of them were not already uncommitted at launch. The same observation, through the same hardened git, as the uncommitted-changes annotation of [Sub-Session-Reporting.md](../Sub-Session-Reporting.md#how-the-result-reaches-the-parent). `n/a` when the check did not run: no working copy on the row, or a repository reported as _not checked_. | The working-copy check the settlement already makes for the annotation.                                                                                                                                                                                                                                                                                                      |
| `diff_files`, `diff_insertions`, `diff_deletions` | `git diff --numstat` of the working copy against the commit `HEAD` named at launch, so committed work counts as well as uncommitted. A binary file counts as a file and adds no lines.                                                                                                                                                                                                                                                                         | **Needs capture:** the launch-time `HEAD`, recorded with the launch facts beside the uncommitted baseline, and one numstat through the same hardened git at settle. A session the REST server records already has start and end trees in its git inspection store (`ah session diff`), which is the same number by another route. `n/a` until the launch `HEAD` is recorded. |
| `turns`, `tool_calls`                             | Agent turns and tool calls in the session's event record (`events.ahr`). A turn is what the analytics crate counts as one, so this report, `ah session cost` and the analytics views agree on the number; a tool call is one `ToolUse` event. `n/a` when the launch has no event record, which is the case when no native session file was discovered.                                                                                                         | One pass over the event record at settle, counting by event kind without decoding payloads.                                                                                                                                                                                                                                                                                  |
| `retries`                                         | Retries delivered to children, summed — the same number the per-child retry line lists. `0` for a direct launch, which has no children.                                                                                                                                                                                                                                                                                                                        | The report's own attempts.                                                                                                                                                                                                                                                                                                                                                   |
| `restarts`                                        | Restarts Agent Harbor performed or absorbed on this session's behalf: supervised recovery attempts ([Agent-Session-Supervision.md](../Agent-Session-Supervision.md) § "3. Durable supervision record"), dispatcher restarts, anti-halting resumes, proxy credential rotations and absorbed rate limits. Named separately from retries, which are nudges to a child, and never summed with them. `n/a` without an event record.                                 | The same event-record pass, plus the recovery ledger.                                                                                                                                                                                                                                                                                                                        |
| `stall_warnings`                                  | How many stall-class conditions — `session.slow`, `stall.concluded`, `process.timeout`, `loop.detected`, `thinking.stall` — were published for this session on its notification recipient's queue, retracted entries included: `session.slow` is retracted by the finish itself, so a live read would always say none. `n/a` when no monitor was watching, or the recipient's queue cannot be read at settle.                                                  | A scan of the recipient's queue by this session's correlation ids, including retracted entries, at settle.                                                                                                                                                                                                                                                                   |
| `log_bytes`                                       | Size of the detached log at settle, the file the final message was read from. `n/a` for a launch without one, such as an interactive TUI in the foreground.                                                                                                                                                                                                                                                                                                    | One `stat` at settle; stored so the number survives log rotation and GC.                                                                                                                                                                                                                                                                                                     |

**`--json`.** The global `--json` prints the stored report document, and the shape
is its `shape` object with the keys above. An unobserved field is `null`. A
report written before the field existed has no `shape` object, and a reader
treats its absence as "nothing observed", not as an error: the on-disk document
and `--json` are the same serialization, so what a later reader sees is exactly
what was stored.

**`session.finished`.** The event's summary ends with a shape clause so a watching
orchestrator has the shape without a second command. It is a clause inside
`summary`, not a field of the event, and it is kept to the numbers that change a
pull decision — files changed (the diff count when recorded, otherwise the
uncommitted count, labelled as such), insertions and deletions when recorded,
turns, retries, and whether a stall warning fired. The reasons for both choices
are recorded in Agent-Notification-Channel.md § "What the notification may say,
and what it may not".

**Elsewhere, later.** `ah session list` and `ah session show` could show the same
numbers once the REST session activity type carries them; that is a shared API
contract change with its own line in `specs/REST-Service/API.md`, and is not part
of this section.

### ah session cost

```text
ah session cost <RECORDING> [OPTIONS]

DESCRIPTION
  The cost and prompt-cache report of a recorded session (EP14; see
  LLM-Request-Capture.md § "Planned Changes: Cost and Cache Accounting").
  It replays the recording's LlmRequest events and reports per request and
  for the session:

    * tokens by billing category: uncached input, cache reads, cache writes
      by lifetime (5 minutes, 1 hour, the provider default), output;
    * the cost at the versioned price table's rates, and the table version
      used. A request on a model the table does not price has no cost (not a
      zero one) and is counted as unpriced;
    * the cache hit rate;
    * each request's classification (hit, partial, miss, uncached) with the
      reason for a miss, and the misses that should have been hits;
    * each cached prefix's last write and read and its predicted expiry;
    * per credentials account the requests were attributed to: the
      API-equivalent cost beside the plan quota the account's plan-usage
      telemetry recorded, or "unknown" when there is none. A quota is never
      estimated from token counts.

  Fork, alias and practice roll-ups are planned (EP15).

ARGS
  RECORDING   The session's AHR file, or the id of a session recorded on
              this machine. An argument that is an existing file is that
              file; a bare word (no separator, no extension) that is not is
              looked up as a session id in the local recordings directory,
              and an id with no recording there is an error that says so.

OPTIONS
  --price-table <PATH>    Price with this table (TOML) instead of the one
                          built into the binary
  --accounts-file <PATH>  The credentials registry (accounts.toml) whose
                          accounts the report lists; defaults to the
                          configured registry
  --limits-db <PATH>      The daemon database whose account limits store
                          holds the plan usage (each account's weekly
                          window, else its 5-hour window); defaults to the
                          daemon database
  --json                  (global) Print the report as JSON
```

### ah session traffic

```text
ah session traffic <SESSION_ID> [OPTIONS]

DESCRIPTION
  A session's LLM traffic: every request and response the agent exchanged
  with its provider, in time order. Sub-agents and side calls branch off the
  main conversation in lanes and rejoin it, and each exchange is open for
  inspection: system prompt, tools, messages, tool calls and results,
  response, headers, raw bodies, timing, account and route. Credentials are
  never shown. See LLM-Traffic-Visualizer.md.

  With no mode flag it opens a live terminal view, which follows the session
  while it runs. Without a server named, it uses the local daemon and starts
  it if needed. The tmux side-by-side button runs this command.

ARGS
  SESSION_ID   The session (a unique prefix is accepted); ignored with --ahr

OPTIONS
  --ahr <PATH>               Read this AHR recording instead of the server
  --list                     Print the exchange list and exit
  --export <har|jsonl>       Write a HAR 1.2 or claude-trace-shaped JSONL
                             export to stdout and exit
  --url                      Print the WebUI page's address and exit
  --open                     Open the WebUI page in the browser and exit
  --query <TEXT>             Search the requests and responses first
  --all                      Include non-inference traffic (model lists,
                             telemetry)
  --server, --remote-server  The REST target, as for the other session
                             commands
  --json                     (global) With --list: print the list as JSON

KEYS (terminal view)
  j/k ↑/↓ move · Enter/Tab detail · Space fold · 1-5 tabs (5: the terminal at the exchange; r reads it again) · / search ·
  e errors · a all traffic · t thread · f follow · o timeline · q quit
```

### ah session migrate

Specified by [Native-Session-Migration.md](../Native-Session-Migration.md) R5.
User guide:
[Migrating a session to another agent](../../docs/guides/migrating-sessions.md).

```text
ah session migrate <SOURCE> --to <AGENT> [OPTIONS]

DESCRIPTION
  Convert a native session for another agent and install it where that agent
  resumes it. The source is resolved like `ah session-file convert` resolves
  it (an AntiGravity conversation ID, conversations/<id>.db, brain/<id>/ or a
  transcript, preferring transcript_full.jsonl). The session ID and working
  directory come from the source, never from the directory the command runs
  in.

  For Claude Code the session is installed at
  $CLAUDE_CONFIG_DIR/projects/<slug>/<session-id>.jsonl (CLAUDE_CONFIG_DIR
  defaults to ~/.claude). <slug> encodes the canonical working directory:
  every character other than an ASCII letter or digit becomes `-`, and a slug
  over 200 characters is truncated and suffixed with a hash, as Claude Code
  does. The file is written atomically. An existing session with the same ID
  anywhere in the store is never overwritten (Claude Code resolves
  `--resume <id>` across projects); the command fails and suggests
  --session-id.

  The session is stamped with the installed `claude --version` (the first
  claude on PATH, which the printed resume command runs) unless
  --target-version is given; when the version cannot be determined the
  command fails naming --target-version.

  Prints the installed path, the fidelity report (event counts, lossy input,
  where the session ID and working directory came from, that tool names are
  the source agent's), the live-state and live-source reports, and the exact
  resume command (`cd '<cwd>' && claude --resume <session-id>`, quoted for a
  POSIX shell), followed by the re-arm prompt when there is one.

  Live state (R7). The source's still-active scheduled and background work
  is listed, one line per item, and in JSON as fidelity.live_state[] (kind:
  recurring_cron, one_shot_wait or background_command; schedule, prompt,
  source_task_id, disposition: rearm or dropped; also command,
  timer_condition, source_step_index and status_from: database or
  transcript). For AntiGravity an item is live while the step that started
  it is RUNNING and no later `manage_task` kill names its task; the status
  is read from the conversation database's steps.status, falling back to
  the transcript without a database. An empty list means checked, nothing
  live; null means not checked (a source agent with no extractor). For
  Claude Code, recurring crons are re-armed and the rest is dropped: one
  prompt says the session was migrated, asks for CronCreate with the same
  cron expression and prompt (noting the 7-day expiry of recurring jobs),
  and lists what was dropped. It is appended to the resume command as one
  quoted argument (`claude --resume <id> '<prompt>'`), reported as
  rearm_prompt, and written to --rearm-prompt-file. It is never put into the
  session file, and Claude Code's scheduled_tasks.json is never written.
  Nothing live, no prompt.

  Live source (R6). Before installing, the command checks whether a running
  agent still holds the source: for AntiGravity, an agy process of the
  caller's whose arguments name the conversation, or a presence lock
  (<data root>/presence/<id>.lock) that another process holds with flock
  (queried without taking the lock). A lock file nobody holds is reported
  as stale and does not count. When the
  source is live the output warns that the copy is a fork of a live
  conversation, that history added to the source afterwards will not reach
  the copy, and that the source should be stopped before the copy is used
  for anything but reading. The source is never stopped.

  Verification (R5, --verify). Before installing, the installed claude (the
  first on PATH) resumes the exact bytes to be installed with
  `claude -p --resume <id> --fork-session --no-session-persistence <probe>`,
  run in the session's working directory from a temporary copy of the store
  (a temporary CLAUDE_CONFIG_DIR and HOME), so the operator's Claude Code
  state is neither read nor changed. Its model endpoint is a loopback
  endpoint in ah that answers every request with a fixed reply, and every
  proxy variable points at a blocking proxy in ah that refuses any other
  destination (loopback is exempt through NO_PROXY). The child gets a
  cleared environment with a dummy API key and, when its --help lists
  them, the flags --setting-sources "", --settings carrying the endpoint and
  the proxy, --bare and --strict-mcp-config (a claude that lists neither
  the --settings nor the --setting-sources flag is not run).
  Administrator-managed Claude Code settings cannot be switched off, so
  verification refuses to run when the managed settings files (or, on macOS,
  the managed preferences) set model routing, credentials or proxies in env,
  or cannot be read. The session verifies when claude exits successfully and
  a request it sent carries the session's first and last message, each
  starting a text of the request other than the probe (the result does not
  depend on any model answer). "No conversation found", a failure, a request
  refused by the blocking proxy, no request at all, or a request missing
  either message fails the command and installs nothing. With --dry-run the
  planned bytes are verified and nothing is installed. After a real install the
  installed file is read back and must equal the verified bytes.

  With --json the same data is one JSON object (the `ah session-file
  convert` result plus installed_path, resume_command, dry_run, installed,
  rearm_prompt, rearm_prompt_file {path, written}, live_source {live,
  holders, stale_presence_locks, warning} and verification: null without
  --verify, else {verified, claude_binary, claude_version, command,
  markers {first_message, last_message, message_count}, loaded {requests,
  history_messages}, method}).

  Only claude-code is supported as an install target; use
  `ah session-file convert` to write other formats to a file.

ARGS
  SOURCE   The session to migrate (native session file or AntiGravity
           reference)

OPTIONS
  --to <AGENT>                 Target agent whose store receives the session
  --from <AGENT>               Source native agent format (default: detected)
  --session-id <ID>            Session ID for the installed session (default:
                               the source's own; a fresh UUID when it is not one)
  --cwd <DIR>                  Working directory (default: the one the source
                               records)
  --allow-missing-cwd          Accept a working directory that does not exist
  --agy-data-dir <DIR>         Also search this AntiGravity data root
                               (repeatable)
  --require-full               Refuse an AntiGravity conversation without
                               transcript_full.jsonl
  --dry-run                    Print the path, resume command and report;
                               write nothing (not the re-arm prompt file
                               either)
  --verify                     Before installing, check that the installed
                               claude resumes the session: a request it
                               sends carries the session's first and last
                               message (non-interactive, nothing persisted,
                               model requests answered by ah on a loopback
                               port, other destinations refused; may cost
                               model tokens only when managed settings ah
                               cannot read route claude elsewhere). Failure
                               installs nothing. Works with --dry-run
  --rearm-prompt-file <PATH>   Also write the re-arm prompt to this file
                               (not written with --dry-run, or when there is
                               nothing to re-arm or drop)
  --target-version <VERSION>   Agent version to stamp instead of the installed
                               one
  --json                       (global) Print the result as JSON
```

### ah session logs

```text
ah session logs <SESSION_ID> [OPTIONS]

DESCRIPTION
  Stream or tail session logs.

  The logs are the session's log entries and, for a session run under a
  terminal, its terminal output as text, one line per rendered terminal line,
  in time order (`GET /api/v1/sessions/{id}/logs`, REST-Service/API.md § Logs
  and Events). An interactive agent writes no log entry of its own — it talks
  to its user through its terminal — so its logs are what its screen showed.
  Through a server, a session that runs on another machine (a direct session)
  has its logs asked of that machine; while it cannot be reached the command
  fails with `origin_unreachable` instead of printing nothing. Without --json
  and --follow, a session with no log output at all says so on stderr.

OPTIONS
  -f, --follow   Follow log output
  --tail <N>     Show last N lines
```

### ah session watch

```text
ah session watch <SESSION_ID>... [OPTIONS]

DESCRIPTION
  Follow running sessions in terminal-multiplexer panes, one pane per session,
  in one window. Each pane runs `ah session logs <SESSION_ID> --follow`, so a
  pane is a viewer: watching is independent of who runs the work. The window
  named by --title is opened on the first call and reused by the next, so a
  loop that launches its sessions one by one (as `ah review` does for its
  reviewers) still ends up with one window.

  With --server, each pane runs `ah session logs <SESSION_ID> --follow
  --server <NAME|URL>`: the sessions are looked up on that server, which
  is resolved and authenticated as for every session command
  (Self-Hosted-Fleet.md §3.5), and a short session id is resolved there
  too, before any pane opens. A pane is given the server's name or URL,
  never a credential.

OPTIONS
  --title <TITLE>              Window to add the panes to [default: ah-sessions]
  --multiplexer <MULTIPLEXER>  Multiplexer to use; detected when omitted
  --server <NAME|URL>          Server the sessions are on: a [servers.<name>]
                               catalog name or a URL [default: the
                               configured / logged-in server]
```

### ah session pause

```text
ah session pause <SESSION_ID>

DESCRIPTION
  Pause a running session.
```

### ah session resume

```text
ah session resume <SESSION_ID> [OPTIONS] [-- <AGENT_ARGS>...]
ah session resume --native <AGENT:NATIVE_ID> --executor <EXECUTOR>
                  --non-interactive --message <TEXT> [OPTIONS]
ah session resume <SESSION_ID> --approve-budget <DELTA>
                  [--top-up <LEVEL=DELTA>]... [--reason <NOTE>]

DESCRIPTION
  Without --agent: ask the server to resume a paused or dormant session
  (POST /api/v1/sessions/{id}/resume); --message is then delivered as the
  next turn.

  With --agent: resume the session's archived recording, imported or
  recorded, on this machine, or with --executor on one of the enrolled
  executors of the server (Fleet-Session-Archive.md §5). On this machine the
  command downloads the session's events.ahr
  (GET /api/v1/sessions/{id}/recording?format=ahr); installs a native session
  for the agent in its own store under a fresh ID, never replacing one
  ($CLAUDE_CONFIG_DIR/projects/<slug>/<id>.jsonl, or
  $CODEX_HOME/sessions/YYYY/MM/DD/rollout-<ts>-<thread>.jsonl); runs the
  agent's resume (claude --resume <id>, codex resume <thread>; with
  --non-interactive claude -p and codex exec resume) in the session's
  working directory under `ah agent record --headless`, which follows the
  installed transcript from its length at launch, so the continuation's new
  turns are recorded as conversation events and its history is not
  recorded again; and then registers the run on the server as a new session
  whose continuesFrom is SESSION_ID
  (POST /api/v1/sessions/{id}/continuations) and uploads its recording. It
  prints the installed path, the read's coverage (events, covered sequence,
  what was not imported, lossless or not), the resume command and the
  continuation's session ID. An unknown SESSION_ID fails naming it; a
  session without a recording, an unreachable server and a working
  directory that does not exist here fail before anything is installed. A
  failed agent still registers its continuation (status failed), and the
  command then fails. When registering or uploading fails, the local
  recording is kept and its path printed. The continuation takes
  SESSION_ID's owner (its team or its personal profile).

  With --executor <EXECUTOR> other than `local`: the server places the
  continuation on that enrolled executor
  (POST /api/v1/sessions/{id}/continuations/launch), which runs the same
  steps there over the enrollment control channel: it downloads the AHR
  with its own credential for the continuation, installs the native session
  in its own store, runs one non-interactive turn of the agent's resume
  under `ah agent record` in a working directory it serves, and uploads the
  continuation's recording. The command follows the continuation until it
  ends and prints its session ID, status, the native session ID, the frames
  uploaded and the executor's exit code. The run is unattended, so
  --non-interactive and --message are required; --no-launch,
  --target-version, --allow-missing-cwd and agent arguments are refused.
  An executor that is not one of the caller's connected executors, or that
  does not advertise sessions.resume (one built before it), is
  refused naming it (with the connected ones listed) and nothing is
  created; a refusal on the executor (resume_agent_unavailable: the agent
  is not on its PATH; resume_source_refused; resume_source_unusable;
  resume_unsupported; path_refused; session_identity_refused) ends the
  continuation failed, and the command fails naming the executor and the
  code. Only a single-user server with enrolled (BYO) executors places a
  continuation; another answers 503.

  This release does not offer --native: the command refuses it, says to start
  a new session instead, and asks no server. The next paragraphs describe it
  for the release that offers it.

  With --native <AGENT:NATIVE_ID> (claude-code:<session-id> or
  codex:<thread-id>; no SESSION_ID): resume, in place, an agent-native
  session that Agent Harbor never recorded, on the enrolled executor
  --executor names, whose store holds it (Fleet-Session-Archive.md §5,
  "Native session in place"). The server places a continuation on that
  executor (POST /api/v1/native-sessions/resume). The executor finds the
  session in the agent's own store ($CLAUDE_CONFIG_DIR/projects, or
  $CODEX_HOME/sessions) and refuses it when a live process owns it. Otherwise
  it runs one non-interactive turn of the agent's own resume
  (claude -p --resume <id>, codex exec resume <id>) in the working
  directory the session recorded, under `ah agent record`, which follows the transcript
  from its current length. The transcript grows in place, nothing is
  installed, and the continuation's recording holds the new turns only. The
  continuation continues no session of the server (no continuesFrom); its
  label agentHarbor.continuation.nativeSource names the native session, and
  it belongs to the caller's selected team. The command follows it as
  --executor does above and prints the same fields. The native id must be a
  lower-case hyphenated UUID. --executor must name an enrolled executor:
  resuming a native session of this machine is not built (Federated Session
  Search M5).
  --non-interactive and --message are required, and --cwd,
  --allow-missing-cwd, --target-version, --no-launch and agent arguments are
  refused, each with why. An executor that does not advertise
  sessions.resume with native in its sources (one built before it) is
  refused naming it (409), and nothing is created. On the executor, a session
  that its store does not hold ends the continuation failed with
  resume_source_not_found, naming the id. A session that a live process owns
  ends it failed with resume_source_in_use, naming the evidence: Claude Code's
  live-session registry entry and its process, Codex's thread writer lock, a
  process holding the transcript open, or a write less than 60 seconds ago.
  The executor's other refusals are as above. The command fails naming the
  executor and the code.

  With --approve-budget <DELTA>: raise the tripped spend ceiling of a
  session paused by budget and resume it, with every session paused on the
  same ceiling (POST /api/v1/sessions/{id}/approve-budget;
  Spend-Circuit-Breakers.md § "CLI: ah session resume <id> --approve-budget
  <delta>"). Without it, a session paused by budget is not resumed, and the
  refusal names the flag. Each --top-up <LEVEL>=<DELTA> raises the
  session's other ceilings of one level (branch, campaign, role, department
  or org) with it: every ceiling of that level in the delta's unit that
  would trip again, each by the same amount when DELTA is an addition, or
  each to the same new ceiling when it is absolute (`org=$150`; refused
  when it would lower any of those ceilings or leave any of them tripping
  again). When raising the tripped ceiling alone would leave any other
  ceiling tripping again (an ancestor's, a narrower level's, another window
  of the tripped level, or the own ceiling of a sibling session the
  approval resumes), the approval is refused and names each level's
  minimum, the largest gap among its ceilings, and each such sibling;
  nothing is ever topped up automatically.
  The approver needs `spend.approve` authority within their `[org.spend]`
  monthly envelope; --reason is kept in the override's audit row.

ARGS
  SESSION_ID   The session on the server (not with --native)

OPTIONS
  --server <NAME|URL>          The server (see ah login --server)
  --remote-server <NAME|URL>   Agent Harbor REST service (as --server)
  --api-key <KEY>              API key for Authorization: ApiKey
  --bearer-token <TOKEN>       Bearer token for Authorization: Bearer
  --team <TEAM>                Active team id (X-AH-Team)
  --message <TEXT>             The next turn; with --agent, the first turn
                               the resumed agent takes
  --agent <claude-code|codex>  Resume the archived recording in this agent
  --native <AGENT:NATIVE_ID>   Not available in this release. Resume this
                               agent-native session in place on the enrolled
                               executor whose store holds it
  --executor <EXECUTOR>        The executor that resumes the session:
                               `local` (this machine, the default) or an
                               enrolled executor's id, which the server asks
                               over the enrollment control channel
  --cwd <DIR>                  Working directory to resume in (default: the
                               recording's)
  --allow-missing-cwd          Accept a working directory that does not exist
  --target-version <VERSION>   Agent version to stamp (default: the installed
                               agent's)
  --no-launch                  Install the session and print its resume
                               command; launch and register nothing
  --non-interactive            One non-interactive turn; needs --message
  --approve-budget <DELTA>     Raise the tripped spend ceiling and resume:
                               `+$50`, `+$12.50` or `+50usd` add to a USD
                               ceiling, `$150` or `150usd` set it (above what
                               was spent), `+2M-tokens`, `+500k-tokens` or
                               `+20000t` add to a token ceiling
  --top-up <LEVEL=DELTA>       Raise another ceiling's level with it
                               (repeatable; needs --approve-budget): LEVEL is
                               branch, campaign, role, department or org,
                               DELTA in the --approve-budget grammar
                               (`campaign=+$50`, `org=+2M-tokens`, or a new
                               USD ceiling, `org=$150`), at most one per level
                               and unit
  --reason <NOTE>              The approval's note, kept in the
                               `spend_budget_overrides` audit row; needs
                               --approve-budget
  --json                       (global) Print the result as JSON
```

### ah session resume-ahr

```text
ah session resume-ahr <AHR_FILE> --agent <AGENT> [OPTIONS] [-- <AGENT_ARGS>...]

DESCRIPTION
  Resume a local AHR recording in an agent (the local form of
  `ah session resume --agent`, Fleet-Session-Archive.md §5). The AHR is read
  as `ah session export` reads it (each tool result joined to its call,
  thinking and text kept apart) and written through the agent's session
  writer in the import mode of its AhrImportCapability
  (Agent-Session-Supervision.md §7.3):

  - claude-code, codex (native): installed in the agent's own store under a
    fresh ID (or --session-id), never replacing a session there; unless
    --no-launch, the agent's resume is run in the session's working
    directory under `ah agent record --headless`, recording the
    continuation to --record-to (default
    <AHR stem>.continuation-<id>.ahr beside the AHR).
  - grok (native): installed in $GROK_HOME/sessions/<encoded cwd>/<id>/
    under a fresh UUIDv7 (or --session-id), with its row in Grok's search
    index when one exists, never replacing a session there; it is not
    launched (its resume command is printed), so --output, --prompt,
    --non-interactive, --record-to and agent arguments are refused.
  - goose, opencode, gemini, qwen (structured_context): the agent's
    session file is written to --output (default: the AHR's directory,
    <session-id>.<ext>); nothing is installed or launched, so --prompt,
    --non-interactive, --record-to and agent arguments are refused.
  - antigravity and the read-only formats are refused, naming the agents
    that can resume an AHR.

  An AHR without conversation events is refused. The result reports the
  coverage of the read and whether it was lossless.

ARGS
  AHR_FILE   The recording (ah session import output, a recorded session's
             events.ahr)

OPTIONS
  --agent <AGENT>              The agent to resume in
  --session-id <ID>            Native session ID (default: a fresh UUID for
                               claude-code, codex and grok, else the
                               source's)
  --cwd <DIR>                  Working directory (default: the recording's)
  --allow-missing-cwd          Accept a working directory that does not exist
  --target-version <VERSION>   Agent version to stamp (default: the installed
                               agent's)
  --prompt <TEXT>              The first turn the resumed agent takes
  --output <PATH>              Where a structured-context file is written
  --no-launch                  Install and print the resume command only
  --non-interactive            One non-interactive turn; needs --prompt
  --record-to <PATH>           The continuation's recording
  --json                       (global) Print the result as JSON
```

### ah session cancel

```text
ah session cancel <SESSION_ID> [--reason <TEXT>]

DESCRIPTION
  Cancel and delete a session (DELETE /api/v1/sessions/{id}).
```

Deleting is the only way to abandon a session, a stopped or interrupted
one waiting in the inbox included: the inbox has no dismiss action. The
`--reason` travels in the request; for a sub-session it is delivered to the
agent that launched it, quoted as unverified text (the server does not know
who typed it)
([Session-Activity-States.md § Abandoning a session is deleting it](../Session-Activity-States.md#abandoning-a-session-is-deleting-it)).

### ah session files

```text
ah session files <SESSION_ID> [OPTIONS]

DESCRIPTION
  List files for the session workspace (subject to server capabilities).

OPTIONS
  --status <added|modified|deleted|renamed>  Filter by file status
  --path <PATTERN>                           Filter by file path (supports wildcards)
  --json                                     Output in JSON format

ARGUMENTS
  SESSION_ID                                 Session identifier
```

BEHAVIOR:

- Lists all files that were modified during the agent session
- When the agent works in a copy mounted over the original path, this command
  and `ah session diff` read that copy, not the original checkout. The copy's
  final state is captured before the copy is removed.
  ☐ _Decided 2026-12-27 by the principles council; not implemented yet._
- Shows file status, lines added/removed, and modification timestamps
- Supports filtering and JSON output for scripting

### ah session diff

```text
ah session diff <SESSION_ID> [FILE_PATH] [OPTIONS]

DESCRIPTION
  Show file diffs for the specified session or individual file.

OPTIONS
  --context <N>                   Number of context lines (default: 3, max: 10)
  --full                          Include full file content instead of just diff
  --format <unified|split|html>   Diff format (default: unified)
  --files <FILE1,FILE2,...>       Specific files to include (default: all modified files)
  --json                          Output in JSON format

ARGUMENTS
  SESSION_ID                      Session identifier
  FILE_PATH                       Optional specific file path
```

BEHAVIOR:

- Shows unified diff format by default with configurable context lines
- Supports showing diffs for all modified files or specific files
- Can display full file content when --full is specified
- Supports HTML format for web integration

### ah session snapshots

```text
ah session snapshots <SESSION_ID> [OPTIONS]

DESCRIPTION
  List all filesystem snapshots for the session.

OPTIONS
  --format <table|json>   Output format (default: table)
  --json                  Output in JSON format
```

BEHAVIOR:

- Lists all available filesystem snapshots for the session
- Shows snapshot metadata including size, creation time, and usability for branching
- Provides detailed information for snapshot management and cleanup
- A session with no snapshot is not an empty, successful stdout: without
  `--json` the command says so on stderr and exits 0 — `no snapshots:
filesystem snapshots are disabled for this session` when the session runs
  with snapshots disabled (`--fs-snapshots disable`), otherwise `no snapshots
recorded yet` (`no branchable snapshots recorded yet` under `--branchable
true`). The reason is the server's `snapshotsDisabled`
  (REST-Service/API.md, `GET /api/v1/sessions/{id}/fs-snapshots`); the CLI
  does not guess it. `--json` prints the server's document unchanged.
- Through a server, a session that runs on another machine (a direct session)
  has its snapshots asked of that machine, as its logs are; while it cannot be
  reached the command fails with `origin_unreachable`.

### ah session import

```text
ah session import <SESSION_FILE> [--agent <AGENT>] [--output <AHR>] [--json]
ah session import --upload [<SESSION_FILE>] [--agent <AGENT>] [--server <NAME|URL>]
                  [--all | --since <DATE>] [--agents <AGENT,...>] [--dry-run] [--json]
ah session import --count [--server <NAME|URL>] [--agents <AGENT,...>]
                  [--batch-size <N>] [--missing-sample <N>] [--format <text|json>]
```

DESCRIPTION
Without `--upload`, converts one native session file to a local AHR file
(Fleet-Session-Archive.md §3, "Upload format"), with its Claude Code
sub-agents beside it.

With `--upload`, imports this host's native sessions into a central server as
imported sessions (Fleet-Session-Archive.md §3, "Bulk import"): it discovers
the stores as `ah session-file audit` does, converts each session the server
lacks, registers it (`POST /api/v1/sessions/import`) and uploads the frames
past the server's acknowledged sequence, then finalizes the recording. A
session that only grew is not finalized while its native file changed within
the last six hours: its new frames are uploaded, and the first run after the
file has been quiet for six hours finalizes it, with or without new frames.
A first upload, a re-import and the rest of a first upload a killed run left
are finalized at once (Fleet-Session-Archive.md §3, "Finalize of a grown
session"). Per-file state under `$AH_HOME/session-import/` makes a re-run
upload only grown or rewritten sessions, keeps a session whose finalize waits
in scope until it is finalized, and lets a killed run resume. Left out: files written within the last
60 seconds, Agent Harbor's own agent homes, `[import] exclude`, Agent
Harbor's own test sessions, and sessions the recorder listed as recorded by
Agent Harbor. A `SESSION_FILE` given with `--upload` is imported alone.

```text
OPTIONS
  --upload               Upload to a central server what it lacks
  --server <NAME|URL>    The server (default: [import] server, else the
                         default enrollment's server); its API key or ah
                         login session authenticates, else the enrollment
                         daemon's session-import token
  --all                  Every session, not only those changed since the
                         last completed run
  --since <DATE>         Only sessions changed at or after DATE (RFC 3339,
                         or YYYY-MM-DD for midnight UTC)
  --agents <AGENT,...>   Only these formats (default: all)
  --dry-run              Report what would be uploaded; contact no server
                         and write nothing
  --json                 (global) The report as JSON
                         (schema ah.session-import-upload.v1)
```

The report counts sessions per action (`created`, `appended`, `reimported`,
`resumed`, `unchanged`, `would-upload`, `growing`, `excluded`,
`unconvertible`, `failed`), exclusions per reason and files left out per
reason, and the sessions whose finalize waits for their file to be quiet
(`finalize_deferred`, also set on each such session's result). With
`--dry-run`, a session whose finalize the per-file state records as deferred
is reported `growing`, never `would-upload`: the server holds every frame
the import uploaded and its recording is not finalized. Its `detail` says
what a run would do: none when it would do nothing, `changed` when the
session grew since (the run uploads its new frames), `finalize` when its
file is now quiet (the run finalizes it). It is the dry-run counterpart of
`--count`'s `growing`, so a census of the dry run never takes such a session
for one the server lacks (requested by fsa-mgr via session-search-mgr,
2026-12-05, for FSA8's census). A run that uploads reports the same sessions
`appended` or `unchanged`. The exit status is non-zero when a session failed
to upload; a session the converter refuses does not fail the run. Bandwidth,
concurrency and IO priority are the `[import]` section's (Configuration.md).

With `--count`, counts this host's sessions that the import would upload
against what the server holds of each (Fleet-Session-Archive.md §3, "Which of
a host's sessions the server holds"). It enumerates the sessions with the
import's own dry run over every session (`--upload --all --dry-run`). It asks
the server about the sessions the import would upload, holds as unchanged
or reports `growing`, through `POST /api/v1/sessions/import/held`, in batches
under this host's own origin node. Each session falls into one category:

- `held_current`: held, with its recording finalized, from the session as it
  is now (converter version, length and SHA-256 of the covered native bytes);
- `held_older`: held and finalized, from an older state of the session, so
  the next import run uploads it again;
- `growing`: growing (finalize deferred): held, every frame the import
  uploaded acknowledged, and its recording not finalized because the
  session grew and its finalize waits for the native file to be quiet. The
  per-file state records the deferral with the server's high-water mark and
  stored values; the session counts here when the server's `acknowledged_seq`,
  converter version, length and SHA-256 equal them. It counts here also when
  the file grew again since, which the next run appends;
- `upload_unfinished`: registered, but its recording is not finalized for
  any other reason (a run killed mid-upload, or a growth registered and not
  yet uploaded);
- `missing`: not held.

Neither `growing` nor `upload_unfinished` counts as held.

A session that the dry run reports `unchanged`, or `growing` with no detail,
is compared using the values the import state recorded. A session that it
would upload and the server holds is converted once more to compute its
values. The report also gives the
import's local markers: sessions whose upload failed in an earlier run (the
retry marker), sessions the converter refused, and sessions the import
excludes. The last two are not counted as local sessions. It lists a bounded
sample of the missing sessions.

The count writes nothing: the route is read-only, the import state is read
without its lock, and the native stores are read as the dry run reads them.
A server that cannot be reached, or that refuses a lookup, makes the command
exit non-zero with the reason on stderr and nothing on stdout, so a partial
count never reads as a complete one. The server admits 12 lookups a minute
per host, which the count names by this host's device id in the
`X-AH-Device-Id` header (the `device_id` the body carries); a lookup answered
`429` is waited out (its `Retry-After`, at
least 1 s and at most 60 s a wait) and sent again, up to 20 times, each wait logged, before it
counts as refused (Fleet-Session-Archive.md §3, "Request limits of the import
routes"). `--upload` paces its registrations the same way. The exit status is zero whatever the
counts are.

```text
COUNT OPTIONS
  --count                Count this host's sessions against the server
  --server <NAME|URL>    As for --upload; the credential is the import's
  --agents <AGENT,...>   Only these formats (default: all)
  --batch-size <N>       Keys per lookup request, 1 to 500 (default 500)
  --missing-sample <N>   How many missing sessions to list (default 20)
  --format <text|json>   A table (default) or JSON (schema
                         ah.session-import-count.v1); the global --json
                         also selects JSON
```

The JSON report (`ah.session-import-count.v1`):

```json
{
  "schema": "ah.session-import-count.v1",
  "server": "http://hub.example:39030",
  "host": "m4",
  "origin_node": "byo-…",
  "totals": {
    "local": 5,
    "held_current": 1,
    "held_older": 1,
    "growing": 0,
    "upload_unfinished": 1,
    "missing": 2
  },
  "agents": {
    "claude-code": {
      "local": 5,
      "held_current": 1,
      "held_older": 1,
      "growing": 0,
      "upload_unfinished": 1,
      "missing": 2
    }
  },
  "markers": { "retry": 1, "unconvertible": 0, "excluded": 3 },
  "missing_sample": [
    {
      "agent": "claude-code",
      "native_session_id": "dddddddd-…",
      "path": "/home/u/.claude/projects/p/dddddddd-….jsonl",
      "retry": true
    }
  ],
  "missing_sample_limit": 20,
  "requests": 1
}
```

`local` is the sum of the five categories. `agents` is keyed by the import's
format names. A missing session from a SQLite store also names its
`store_session_id`. `requests` is the number of lookups sent; a host with no
sessions sends one empty lookup.

### ah session-file

```text
ah session-file list <PATH> [--agent <AGENT>] [--json]
ah session-file inspect <PATH> [--agent <AGENT>] [--events] [--json]
ah session-file convert <INPUT> --to <claude-code|codex|goose|opencode|grok> --output <PATH> [--from <AGENT>] [--up-to-event-index <N>] [--message <TEXT>] [--target-version <VER>] [--overwrite] [--json]
ah session-file inspect-ahr <AHR_FILE> [--events | --raw-records] [--limit <N>] [--json]
ah session-file inspect-ahr <AHR_FILE> --prevented-halts [--json]
ah session-file audit [--agents <AGENT,...>] [--root <DIR>] [--jobs <N>] [--file-timeout-secs <SECS>] [--json]
```

DESCRIPTION
Inspect and convert local third-party agent session files by file or
directory path. `list` recursively discovers supported native session files
while skipping common build/cache directories. `inspect` parses one native
session file through the same watcher infrastructure used by live sessions.
`convert` parses native input into `ObservedEventTimeline` and emits the
target format through the existing per-agent `AgentSessionWriter`
implementations. `inspect-ahr` decodes an Agent Harbor `.ahr` recording by
path and replaces the debugging-only `just inspect-ahr` helper for normal CLI
use.

`inspect-ahr --prevented-halts` is the developer tool of
[Prevented-Halts-Metric.md § The developer tool](../Prevented-Halts-Metric.md#the-developer-tool).
It folds the recording's session events through the same
`SessionPreventedHalts` the `ah replay` host publishes the session's level
with, and lists every counted episode in the order it was first counted: its
time (the source event's `timestamp` field, printed unconverted), its leaf
key and name, the source event (the Counted-Events row it was selected by)
and its dedup key. An episode a later refinement moved is listed in the leaf it ends in. The
per-leaf totals follow, written `<count> × <name> (<key>)` in the order of the
leaf table; they are the session's published `leaves`. It cannot be combined
with `--events`, `--raw-records` or `--limit`. A file that is missing or is
not an AHR recording fails with an error naming the file and a non-zero exit;
a 0-byte file, or one shorter than an AHR block header, is not an AHR
recording.

With `--json` it prints one object, with the fields in this order:

```json
{
  "session_id": "sess-1",
  "count": 2,
  "episodes": [
    {
      "timestamp": 13,
      "leaf": "proxy.overload",
      "name": "Provider overload waited out",
      "source": "proxy_rate_limit",
      "dedup_key": ["req-7"]
    },
    {
      "timestamp": 14,
      "leaf": "stall.deadlock",
      "name": "Command deadlocked",
      "source": "anti_halting",
      "dedup_key": ["iv-1"]
    }
  ],
  "leaves": [
    { "leaf": "proxy.overload", "name": "Provider overload waited out", "count": 1 },
    { "leaf": "stall.deadlock", "name": "Command deadlocked", "count": 1 }
  ]
}
```

- `session_id`: the id the recording's `session_metadata` event names, or
  `null`.
- `count`: the published count, the sum of `leaves[].count`.
- `episodes`: one entry per counted episode, in the order the fold first
  counted them; empty when nothing was prevented. `timestamp` is the source
  event's `timestamp` field, unconverted. `source` is the
  Counted-Events row (`proxy_rotation`, `proxy_rate_limit`,
  `dispatcher_restart`, `manager_resume` or `anti_halting`); `dedup_key` holds
  the components of the row's dedup key after the session id (two for
  `proxy_rotation` and `dispatcher_restart`, one otherwise).
- `leaves`: the non-zero leaves in the order of the leaf table, each with its
  name; empty when nothing was prevented.

`AGENT` is one of `claude-code`, `codex`, `goose`, `opencode`, `grok`,
`gemini`, `qwen`, `copilot`, `anti-gravity`, `cursor`, `copilot-chat`,
`windsurf`, `zed` and `muse`. Copilot, Cursor, Copilot Chat, Windsurf, Zed and
Muse are read-only formats: they are sources of `convert`, never targets. A
`muse` source is a Muse Code session log,
`$XDG_DATA_HOME/muse/sessions/<YYYY>/<MM>/<DD>/<id>/session.jsonl`
([docs/research/Muse-Session-File-Format.md](../../docs/research/Muse-Session-File-Format.md)). A `zed`
source is Zed's `threads/threads.db` or its legacy LMDB store
`threads/threads-db.1.mdb/data.mdb`, each of which holds many threads (the
most recently updated thread with messages is read), or a text thread
`conversations/<title> - <n>.zed.json`
([docs/research/Zed-Agent-Thread-Format.md](../../docs/research/Zed-Agent-Thread-Format.md)).
A `copilot-chat` source is a VS Code (or
Insiders) chat session, `User/workspaceStorage/<window>/chatSessions/<id>.json`
or its `.jsonl` log, or `User/globalStorage/emptyWindowChatSessions/<id>.json`;
discovery lists a session once, its log before its flat file
([docs/research/VSCode-Copilot-Chat-Session-Format.md](../../docs/research/VSCode-Copilot-Chat-Session-Format.md)).
It is not the Copilot CLI's `copilot` format. A `windsurf` source is a Cascade,
`~/.codeium/windsurf/cascade/<id>.pb`
([docs/research/Windsurf-Session-Format.md](../../docs/research/Windsurf-Session-Format.md)). A Cursor
source is a CLI conversation store (`~/.cursor/chats/<hash>/<id>/store.db`),
an agent transcript (`~/.cursor/projects/<slug>/agent-transcripts/<id>/<id>.jsonl`),
or the IDE's `Cursor/User/globalStorage/state.vscdb`, whose most recently
updated conversation with messages is read
([docs/research/Cursor-Session-File-Format.md](../../docs/research/Cursor-Session-File-Format.md)).
Discovery lists a conversation's transcript only when no readable store of the
conversation is among the files found.

For an AntiGravity source, `inspect` and `convert` also report the
conversation's still-active scheduled and background work (`live_state`; see
[`ah session migrate`](#ah-session-migrate) for the rules). `convert` gives
each item its disposition for the target (`rearm` only for recurring crons
going to Claude Code); `inspect` has no target and leaves it null.

`convert` is a file-to-file primitive. To install a converted session where
the target agent resumes it, use [`ah session migrate`](#ah-session-migrate).
`--target-version` defaults, for a Claude Code (Codex) target, to the
installed `claude --version` (`codex --version`); there is no fixed
placeholder version.

`audit` dry-runs the import of
[Fleet-Session-Archive.md](../Fleet-Session-Archive.md) §6 over every native
session on the machine: it discovers the stores of every supported format,
and for each session runs the parse, provenance, AHR conversion and
index-text phases, counting the failures of each. It is read-only and
prints only aggregates and structural signatures, never session content,
file names or working directories. Options:

- `--agents`: only these formats (comma-separated or repeated); default all.
- `--root <DIR>`: read the stores under `DIR`, laid out as a home directory
  (`DIR/.claude/projects`, `DIR/.codex/sessions`, …), instead of the user's
  (the native store home of `ah session import`, Fleet-Session-Archive.md §3
  "Bulk import": on Windows `USERPROFILE`, not `HOME`; on unix `$HOME`);
  `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `COPILOT_HOME`, `GEMINI_DIR`,
  `XDG_DATA_HOME`, `LOCALAPPDATA` and Cursor's `CURSOR_CONFIG_DIR`,
  `XDG_CONFIG_HOME`, `CURSOR_DATA_DIR` and `APPDATA` (which also place the VS
  Code and Zed stores) are then ignored, and the Windows
  per-user directories take their default places under `DIR`
  (`%LOCALAPPDATA%` is `DIR\AppData\Local`, `%APPDATA%` is
  `DIR\AppData\Roaming`).
- `--jobs <N>` (default 4): sessions read at once, each in its own worker
  process, so that a converter panic costs one session even in builds that
  abort on panic.
- `--file-timeout-secs <SECS>` (default 600): a session whose read and
  conversion take longer is counted as a timeout.
- `--json`: the report as one JSON document (schema
  `ah.session-file-audit.v1`).

Without `--root`, OpenCode's stores are read from `$XDG_DATA_HOME/opencode`
when `XDG_DATA_HOME` is set, from `~/.local/share/opencode` (OpenCode's
default on every platform), and on Windows also from
`%LOCALAPPDATA%\opencode`, where OpenCode writes under the conventional
`XDG_DATA_HOME=%LOCALAPPDATA%`, even when the audit runs without that setting
(from a service, say); a directory reached twice is read once. A store that
OpenCode wrote under some other `XDG_DATA_HOME` (a per-project value set by
direnv, say) is read by running the audit with `XDG_DATA_HOME` set to that
value.

The report gives, per agent and agent version, sessions (and empty ones),
files, bytes, records, the failures of each phase (refused sessions, rejected
or malformed records, panics, conversion failures, timeouts, AHR event-count
mismatches, provenance and index-text failures), and the records the AHR does
not account for (`unknown`, `no-event`, `orphan-tool-result`), with the
structural signature of each class. Records a converter deliberately does
not convert are counted apart as `ignored`, each class under the
converter's documented reason (`reason=<name>`), so that `unknown` is only
what no converter recognises and `no-event` only what may have been lost.
Agent Harbor's own test sessions found in
the real stores are counted apart, files written within the last 60 seconds
are left out as `active`, and every file under a store directory is counted
by extension (an extension outside a fixed list of common ones as `<other>`).
Store files that are no sessions (Claude Code's workflow journal, Grok's
search index, Gemini CLI's project marker) are left out as
`not-a-session:<what it is>`, and a Grok session directory with only a
`summary.json` counts as a session, empty when the summary counts no message
(Fleet-Session-Archive.md §6). The exit status is 0 whatever the audit finds.

SUPPORTED NATIVE FORMATS
`claude-code`, `codex`, `goose`, `opencode`, and `grok`. When `--agent`/`--from` is
omitted, the CLI infers the format from known session-file path patterns such
as `.claude/projects/.../*.jsonl`,
`.codex/sessions/.../*.rollout.jsonl`,
`.local/share/goose/sessions/*.jsonl`, supported OpenCode storage paths, and
`.grok/sessions/<encoded-cwd>/<session-uuid>/chat_history.jsonl`.
For copied files outside those directories, pass `--agent` or `--from`.

Defaults: REST-backed `logs`, `pause`, `resume`, `cancel`, `files`, `diff`,
and `snapshots` require an explicit `<SESSION_ID>`. Discover recent sessions
with `ah session list --status running`. `attach` resolves a session locally
first and falls through to the fleet when a server is configured (see
[`ah session attach`](#ah-session-attach)); `run` remains a local-namespace
operation unless implemented by a specific launcher.

Behavior:

- Local daemon mode reads session records and durable event recordings from the
  daemon state; `logs --tail <N>` returns reconstructed session log events.

Remote sessions:

- When a session runs on another machine (VM or remote host), `ah session attach` does **not** shell out to SSH. The server mediates: it opens a terminal stream over the target executor's existing enrollment channel (`AttachSessionTerminal`, [Executor-Enrollment.md §6.3](../Executor-Enrollment.md#63-service-definition-pattern)) and pipes it to the client over `WS /api/v1/sessions/{id}/terminal`. The remote host needs no public address, no inbound port, and no reachable `sshd` — it already dials out to the server. This is the same stream the WebUI's terminal panel consumes, so CLI and browser attachment cannot diverge.
- SSH remains available for _shell_ access to an executor host (as opposed to attaching to a session's terminal) via HTTP CONNECT through the access point, with optional client‑side relay in hybrid fleets. See [Multi‑OS Testing](../Multi-OS-Testing.md) and [Can SSH work over HTTPS?](../../docs/research/Can-SSH-work-over-HTTPS.md).

## 4.2) Legacy Local Session Notes

The following historical notes describe local session ideas and older command
shapes. They are not the REST containment model. The implemented M18 REST
session commands are listed in [3) Sessions](#3-sessions); planned/local-only
commands are explicitly annotated in the CLI/REST parity table above.

Sessions are contained by tasks. The CLI requires explicit server session IDs
for REST operations and does not default to the "most recent local session" for
remote commands.

### ah session list/show/logs/prompt

```text
ah session list [--task <TASK_ID>] [--status <STATUS>] [--remote-server <URL>]
ah session show <SESSION_ID> [--remote-server <URL>]
ah session show <SESSION_ID> --around <QUERY> [--context <N>] [--server <NAME|URL>]
ah session logs <SESSION_ID> [-f|--follow] [--tail <N>] [--remote-server <URL>]
ah session prompt <SESSION_ID> <MESSAGE> [--operation-id <ID>] [--as <PARTICIPANT>] [(--wait|--wait-turn) [--wait-timeout <SECONDS>]] [--remote-server <URL>]
ah session prompt <SESSION_ID> --message <TEXT> [--operation-id <ID>] [--as <PARTICIPANT>] [(--wait|--wait-turn) [--wait-timeout <SECONDS>]] [--remote-server <URL>]
ah session prompt <SESSION_ID> --message-file <FILE> [--operation-id <ID>] [--as <PARTICIPANT>] [(--wait|--wait-turn) [--wait-timeout <SECONDS>]] [--remote-server <URL>]
ah session participants <SESSION_ID> [--remote-server <URL>]
```

`show` prints the session's `Description:` when it has one and its `Host:`
when the server names one. A field the server does not know is printed as
such, never as a stand-in value: for a session another machine registered,
whose working directory, prompt and repository that machine withholds
(`withheld` in the REST session), `show` prints `Workspace: not disclosed by
its host (runs on <host>)` and `Prompt: not disclosed by its host` and no
repository lines, and an agent version or model the machine did not report
prints as `not reported` (`Agent: claude 1.2.3 (model: not reported, count:
1)`). For a session another machine registered, `show` also prints the daemon
that recorded it, as the server's `origin` names it: `Daemon: 0.6.16, commit
3c6591578f8a, instance primary`, with a field the daemon did not report printed
as `not reported`. A daemon that reported none of them prints `Daemon: not
reported (registered by a daemon older than this field)`.

`show` has alias `get`, and `logs` has alias `tail`. With `--around`, `show`
prints the turns of the session around the turns that match QUERY, from the
server's session index (`GET /api/v1/sessions/{id}/excerpt`,
[Fleet-Session-Archive.md](../Fleet-Session-Archive.md) §4), `--context`
turns (default 2) on each side of each match; `--json` prints the excerpt
as the server answered it. On this machine's daemon the excerpt is a data
endpoint of the `session-history` source, so without `--api-key` or
`--bearer-token` the command presents the same data credential as `ah search
--sessions` (a session's capability token, else a GUI token minted over the
control socket for the run); the daemon charges it as one transcript read,
masks credentials in the turns and audits it. If no prompt input is
supplied at all, `prompt` reads stdin and posts to
`POST /api/v1/sessions/{id}/prompt`.

For a direct session whose machine has not answered within the server's short
wait, the server answers `relayed` (approved 2026-12-09 by ZK, relayed by
agent-upgrades; [REST-Service/API.md](../REST-Service/API.md) § Send Prompt to
Existing Session, "A direct session"): `prompt` prints
`relayed (operation <id>)` and exits 0, because the prompt was handed over and
nothing more is known yet. With `--wait` it follows the session's event stream
for the machine's `prompt_delivery` and reports it as if it had come at once:
the prompt status, or the refusal or the machine's silence as an error naming
the `--operation-id` to retry with. It gives up after `--wait-timeout` seconds
(300), saying the machine may still deliver it.

`--wait-turn` (☐ not yet built) waits longer: it returns when the turn that the prompt started has
ended, and prints that turn's outcome (`turn`,
[REST-Service/API.md](../REST-Service/API.md#send-prompt-to-existing-session)). It exits 0 for
`completed`, 1 for `failed` and 130 for `cancelled`. It also exits 1, naming the
`--operation-id` and the reason, when the prompt is not delivered, starts no turn of its
own, the session cannot report the end of a turn, the outcome is `unknown`, or
`--wait-timeout` runs out (no limit without it). `--json` prints the prompt response; only an ended turn has a final
`turn.state`. It excludes `--wait`, which already means waiting for the delivery (details
added here). _Design choice, 2026-12-21._

`show` reports the session's workspace on a `Workspace:` line as
`Workspace: <path> (provider: <provider>)`, where `<provider>` is the
**resolved** snapshot provider recorded for the run per
[README.md "Session Workspace Recording"](README.md#session-workspace-recording)
(`zfs`/`btrfs`/`agentharborfs`/`git`/`disable`, or `in_place`). An
auto/isolated launch records its resolved provider at workspace-prep time, so
an isolated run reports the provider that made its workspace rather than
`in_place`. When isolation is via a namespaced home clone — a snapshot clone of
the home dataset bound over the canonical workspace path
(`--home-isolation`/`--working-copy auto` resolving to a snapshot provider) —
`show` additionally prints an `Isolated:` line naming the clone's
dataset/subvolume identifier and the path it is bound at, so an operator (or a
coordinator watching `ah agent notifications`) can tell a safely isolated run from one
running in place. An AgentHarborFS workspace has no dataset, so for an
AgentHarborFS session, bound over the source path or not, the line names the
branch id and the transport the branch was made through instead
(`Isolated:  agentharborfs branch <id> (fuse)`; operator, 2026-12-04). A provider recorded as `unrecorded` is rendered distinctly
from a confirmed `in_place`, so an unrecorded provider is never presented as a
confirmed in-place run.

The message may be a **second positional argument** or the `--message` flag;
the two are mutually exclusive, because two messages in one invocation is a
caller bug rather than a precedence question. The positional form is the one
this document, [Auto-Daemonization.md](../Auto-Daemonization.md)'s coordinate
example and the `ah-lib` skill all write, and it used to answer "unexpected
argument" — which a caller reads as "the id is wrong". The coordinate a
detached launch prints keeps using `--message`, which is unchanged.

A session **started empty** (see
[direct-launchers.md §"Starting empty"](direct-launchers.md#starting-empty))
is driven by exactly this command, with no special case for how it began: the
first prompt to a session that has run no turn travels the same message, over
the same channel, as the tenth prompt to a session that started with work.

A prompt the server does not accept is a **failed** command: `prompt` exits
non-zero and prints the `stopReason` and, when the server gave one, its
`stopDetail` on stderr. Under `--json` the server's response document is printed
to stdout as well, and the exit status is the same, so a caller may branch on
either.

`--operation-id <ID>` supplies the stable durable operation identifier returned
by the prompt API. Reusing it with the exact same prompt and attribution safely
reports the existing delivery state; reusing it with any changed payload is a
conflict.

Through a server, a direct session's prompt is delivered by the machine running
it: the server relays the message over that machine's reverse stream, and the
answer, refusals included, is that machine's
([REST-Service/API.md § Send Prompt to Existing Session](../REST-Service/API.md#send-prompt-to-existing-session),
"A direct session"). While the machine cannot be reached the command fails with
`origin_unreachable`; when it does not answer in time, with `origin_no_answer`,
and the message may or may not have been delivered. A caller that retries
either with the same `--operation-id` gets the message delivered at most once.

`--as <PARTICIPANT>` (alias `--on-behalf-of <USER>`) attributes the delivered
message to a specific [participant](../Multi-Participant-Sessions.md) — e.g. a bridge
relaying a channel user, or a manager tool — instead of the authenticated caller.
The server authorizes the claimed identity against the caller's credential (a
capability grant or the caller's own identity); it is the CLI form of the REST
`from` field. Omitting it attributes the message to the caller, unchanged.
`ah session participants` lists the live roster (viewers, suggesters, drivers,
agents) via `GET /api/v1/sessions/{id}/participants`. It prints one line per
roster participant (`<participant_id>\t<kind>\t<state>\t<display name>`); the
Owner is always among them. Then one line per live **attachment** to the
session's terminal (`attachment\t<attachment_id>\t<viewer|driver>\t<where>\tsince
<time>`), where `<where>` is `launch-terminal` for the terminal the session was
launched from, `through-server` for an attachment relayed by a server the
session's machine is connected to, and `local` otherwise. An attachment is
listed while it is connected and is never a roster participant: attaching
announces nothing to the agent ([Session-Sharing.md § Roster, presence, and
authority](../Session-Sharing.md#roster-presence-and-authority)). With no
attachment the command says `no terminal is attached to this session` on
stderr and exits 0. `--json` prints the server's document. Through a server, a
direct session's participants are asked of the machine running it, which
serves every attachment, relayed ones included; while it cannot be reached the
command fails with `origin_unreachable`.

### ah session share

```text
ah session share <SESSION_ID> [--mode view|suggest|drive] [--scope anyone-with-link|signed-in|org-members] [--ttl <DURATION>] [--copy] [--yes] [--remote-server <URL>]
ah session share list <SESSION_ID> [--remote-server <URL>]
ah session share revoke <SESSION_ID> (--link <LINK_ID> | --all) [--remote-server <URL>]
ah session share set-scope <SESSION_ID> --link <LINK_ID> --scope <SCOPE> [--yes] [--remote-server <URL>]   # planned
```

`ah session share` mints (or reuses) a share for a session and prints its
**permalink** to stdout — the CLI form of the WebUI top-bar Share control (see
[Session Sharing](../Session-Sharing.md#sharing-from-the-cli-and-tui)). The default
`--mode` is `view`; `suggest` grants moderated (suggest-and-approve) driving and
`drive` grants collaborative driving. `--scope` (default from the server's
`sharing.default-scope`) selects who may open the link and is gated by the tenant
policy — a scope broader than `sharing.max-scope` is refused with an audited error.
`--ttl` sets the expiry (e.g. `1h`, `24h`, `7d`, or `none`). `--copy` also places
the permalink on the clipboard when one is available. Minting an `anyone-with-link`
share requires `--yes` (or an interactive confirmation), matching the WebUI's
first-time per-scope confirmation.

☐ `set-scope` changes who can open a live link and keeps its permalink. Widening to
`anyone-with-link` needs `--yes` (or an interactive confirmation) every time
([Session Sharing](../Session-Sharing.md#hosted-storage-and-resolution)).

The permalink origin is resolved from the server's `service-base-url` /
`sharing.share-base-url`, so a self-hosted server prints links under its own domain.
Minting posts to `POST /api/v1/sessions/{id}/shares`; `list` reads
`GET /api/v1/sessions/{id}/shares`; `revoke` calls
`DELETE /api/v1/sessions/{id}/shares/{link}`.

### ah session view

```text
ah session view <SESSION_ID>
                [--session-socket <PATH>] [--id <EXECUTION_ID>]
                [--remote-via-daemon] [--daemon-socket <PATH>]
                [--predict <auto|always|never>] [--predict-threshold-ms <MS>]
                [--remote-server <URL>]
```

`ah session view` opens the **interactive native session viewer** over a live
**in-process follower** attached to the target session's recorder session
socket. Connecting to a session — shared or local — is the same operation as
attaching a second follower to a local session: the native PTY-passthrough
viewer's byte source is the follower
(`show_execution::run_follower_with_options`), so live output is inherent (there
is no `--follow` flag) and keys typed while the native view is active are
encoded and forwarded to the remote agent's PTY. History navigation uses the
viewer's scroll/scrollback path. Press <kbd>F4</kbd> to switch to the Agent
Activity view and back; <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Q</kbd> detaches.

**Leaving the viewer.** In the native view, <kbd>q</kbd>, <kbd>Esc</kbd> and
<kbd>Ctrl</kbd>+<kbd>C</kbd> are the agent's keys and are forwarded to it;
<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Q</kbd> is the viewer's own. The viewer
ends in two ways, and both are clean exits (status 0):

- **Detach** (<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Q</kbd>). The session keeps
  running. The viewer restores the terminal, stops its follower and exits
  promptly. The follower stops because the viewer is gone, not because the
  session told it anything: a quiet session sends nothing that would end it.
  The viewer waits for the follower for at most 5 s, then exits without it
  and logs that it did.
- **The session ends.** When the followed session's stream ends (the runner's
  exit frame, `PtyExit` or `ExitStatus`, which `ah session stop` and the
  agent's own exit both produce, or the stream closing), the viewer restores
  the terminal and exits. It does not stay open over a terminal that will
  receive nothing more.

The native view of a followed session is a **live** terminal, as in the
recorder's own viewer: it has no task-entry composer, its grid starts empty
(the follower's backlog replays the session's terminal from its start), and it
stays scrolled to the newest output until the user scrolls away. The Agent
Activity view is fed from the same REST server: `ah session view` opens the
session's event stream (`GET /api/v1/sessions/{id}/events`, which replays the
recorded history from the start and then follows live) when the viewer opens,
so the timeline is caught up whichever view is shown and keeps following while
hidden (`ah-agent-record.md` §6.0.2). It reads the session record
(`GET /api/v1/sessions/{id}`) to name the session's agent in the Activity
view's title (`<agent> session`) and its switch affordance (e.g.
`F4 Switch to Claude TUI`). Both are best effort: a server that does not know
the session leaves the Activity view empty and the generic `Switch to Native
TUI`, and never stops the terminal view. Having a structured event stream does
not take the native view away: the switch is offered because the session has a
terminal to follow.

Transport selection:

- **Direct UDS (default).** The session socket is either given explicitly with
  `--session-socket <PATH>` or discovered under
  `$XDG_RUNTIME_DIR/ah-sess/<short-session-id>/` (without a runtime directory, as on
  macOS, the per-user `/tmp/ah-sess-<uid>/<short-session-id>/`, created `0700`, and
  refused when another account owns it; for a session an earlier build serves, the
  shared `/tmp/ah-sess/<short-session-id>/` it used is searched next while it belongs
  to the same user; the per-execution socket is `<execution-id>.sock`; `--id`
  disambiguates when several executions are present, otherwise the most-recently-modified socket is used).
- **Daemon tunnel (`--remote-via-daemon`).** Opens a tunnel through the local
  `ah server`'s control socket (requires `--id`; the daemon socket defaults to
  `$AH_DAEMON_SOCKET` or `--daemon-socket`). The daemon resolves the
  session-socket path and bridges bytes; the cross-machine executor leg (QUIC)
  remains a documented stub.
- **Daemon terminal WebSocket (fallback).** When no session socket is given or
  discovered, the follower connects to the REST server `ah session view` already
  talks to (the local daemon by default) at
  `WS /api/v1/sessions/{id}/terminal?framing=binary`, which carries the same
  follower protocol verbatim. This is the route to a session launched directly
  from a terminal, whose recorder serves no session socket.

- **Through the local daemon (remote sessions).** With no explicit target and
  no session socket on this machine, a running daemon is asked where the
  session runs; a session on a connected server is viewed read-only through
  the daemon's elevated stream of it (its PTY frames; typed keys are dropped).
  See [Remote-Mode.md §3.5](../Remote-Mode.md#35-transparent-cli-brokering).

If no transport reaches the session, `ah session view` exits with an error that
names each route it tried, before opening the viewer.

`--predict`/`--predict-threshold-ms` control predictive local echo, exactly as
for `ah show-sandbox-execution`.

Independently of the transport, the REST client resolved from `--remote-server`
(or the configured remote) is threaded into the viewer as the live **Share
popup** seam, so the in-TUI Share control
(<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>S</kbd>) mints, lists, and revokes share
links live against the server for this session — the TUI counterpart of
`ah session share` (see [Session Sharing](../Session-Sharing.md#sharing-from-the-cli-and-tui)).

### ah session audit

```bash
ah session audit <SESSION_ID> [--format <text|json>] [--tail <N>] [--follow]
```

**DESCRIPTION:** Print the sandbox audit log for a session. The log includes filesystem approval prompts, network access decisions, and resource usage deltas captured by the sandbox supervisor. For remote sessions the CLI streams the same audit events exposed by the REST service so results match the WebUI/TUI.

**OPTIONS:**

- `--format <text|json>` Output format (default: text)
- `--tail <N>` Return only the most recent N entries
- `--follow` Stream live audit events until interrupted

See [`Sandboxing/Local-Sandboxing-on-Linux.md`](../Sandboxing/Local-Sandboxing-on-Linux.md) for policy configuration and event schema details.

### ah session pause/resume/stop/cancel

```text
ah session pause <SESSION_ID> [--reason <TEXT>] [--remote-server <URL>]
ah session resume <SESSION_ID> [--remote-server <URL>]
ah session stop <SESSION_ID> [--reason <TEXT>] [--remote-server <URL>]
ah session cancel <SESSION_ID> [--reason <TEXT>] [--remote-server <URL>]
```

`resume --message` is explicitly planned, not implemented: the current REST
resume endpoint has no message body. Resume first, then use `ah session prompt`.

**Resuming Agent-Native Sessions:**
When `<SESSION_ID>` corresponds to an external agent-native session discovered via federated search (e.g. Claude Code or Codex), `ah session resume` routes the execution request to the target executor where the session file resides. It invokes the native agent with the existing session directory or attaches Agent Harbor's supervisor (`ah agent record`) to capture subsequent turns into AHR.

The in-place form, which is not available in this release, is built as `--native <agent>:<native-id> --executor <e>` (FSA7b of the Fleet Session Archive plan; [`ah session resume`](#ah-session-resume)): it names the native session and the executor that holds it, since routing a search hit to its executor is not built yet. A session the server holds a recording of, imported or recorded, resumes with `--agent`, on this machine or an enrolled executor.

### ah session search

```text
ah session search [OPTIONS] <QUERY>

DESCRIPTION
  Federated search across all local, server-hosted, and executor-hosted agent sessions.
  Discovers both Agent Harbor sessions and external 3rd-party agent-native sessions
  (Claude Code, Codex, OpenCode, Goose, Gemini, etc.).

  Operates symmetrically online and offline: when run on a standalone workstation without
  upstream servers (or when offline), it searches the local node, discovering both local
  Agent Harbor sessions and workstation agent-native session files with full parity.

OPTIONS
  --agent <AGENT>            Filter by agent type (e.g. claude-code, codex, opencode)
  --server <NAME|all|none>   Target specific upstream server, all, or none for local-only (default: all)
  --executor <NAME|all>      Target specific executor or all (default: all)
  --include-native <BOOL>    Include external agent-native sessions (default: true)
  --limit <N>                Maximum results (default: 20)
  --format <text|json>       Output format (default: text)
```

See [Federated Session Search](../Federated-Session-Search.md) for full protocol details.

### ah session files/file/diff

```text
ah session files <SESSION_ID> [--status <STATUS>] [--path <PATTERN>] [--snapshot <SNAPSHOT_ID>] [--remote-server <URL>]
ah session file <SESSION_ID> <PATH> [--snapshot <SNAPSHOT_ID>] [--remote-server <URL>]
ah session diff <SESSION_ID> [PATH] [--snapshot <SNAPSHOT_ID>] [--context <N>] [--remote-server <URL>]
```

These commands use snapshot-backed REST file and diff endpoints. The CLI prints
server unified diffs; split and HTML renderers remain planned UI work.

**Brokering.** With no `--server`, `--remote-server` or `--api-base-url` (and no
configured `remote-server`), `ah session diff`, `stop`, `prompt` and `timeline`
(and `attach`, see above) first ask a running local daemon where the session runs; a session on a
connected server is served over the daemon's pooled connection to it and printed
exactly as a local one, a session on an offline server fails with that server's
connection state, and everything else takes the path described here
([Remote-Mode.md §3.5](../Remote-Mode.md#35-transparent-cli-brokering)).

**Direct sessions through a server.** A session launched directly on a machine
and registered with a server by that machine's daemon has its workspace, and
its Git launch baseline, on that machine only. The server asks the machine for
all three commands' answers over the daemon's reverse stream
([Auto-Daemonization.md § Daemon as local proxy](../Auto-Daemonization.md#daemon-as-local-proxy-and-fleet-connection-broker-for-connected-servers),
item 6), so `ah session files|file|diff <id> --server <name>` from another
machine print what the same command prints on the session's machine, filters
included. While that machine's daemon is not connected they fail with `503
origin_unreachable`.

For local Git fallback inspection, each session records its working-tree baseline
at launch and freezes its endpoint before terminal status publication. Repositories
created during the session contribute all their files as additions. A terminal
session without a finalized manifest returns an explicit inspection error. An
unavailable repository is reported as "capture failed at end" with its path; inspection never substitutes the launch tree for a failed end capture.
Live responses may reuse a capture for up to two seconds, with capture locks scoped
to the workspace and session.

**Answering while a capture runs.** The first capture of a large working copy
can take longer than any client should wait (a 40,000-file working copy took
over 30 s), so a request never waits for a capture beyond the **answer
deadline**: 10 s by default, set by `AH_INSPECTION_ANSWER_DEADLINE_MS` on the
machine that holds the workspace and capped at 20 s, so the answer always
reaches a server relaying it for a direct session within that server's 30 s
wait. Every request that needs the live capture (`files`, one file's metadata
or content, the session diff and a per-file diff) starts the capture if none is
running for the session, or joins the one that is, and then answers with the
result if the capture finishes within the deadline. Otherwise it answers at
once `503 Service Unavailable` with a `Retry-After` header and the problem
document `{"type": "…/errors/inspection-in-progress", "code":
"inspection_in_progress", "detail": "the session's changes are still being
captured; retry shortly", "retryAfterSeconds": N}`. A wait on a host cache lock
that runs out answers the same way, never as an internal error. The capture
keeps running in the background after the refusal. When it finishes with no
request still waiting for it, the first request that comes back is answered from
it if it finished within the last minute, even when it is older than the
two-second reuse window, and every later request follows that window again. A
capture that fails is reported, as before, to the requests that were waiting
for it; the next request starts a new one. Through a server the
origin's `503 inspection_in_progress` is relayed as it is, `Retry-After`
included, so the answer is the same through the server as on the host and is
never `origin_no_answer` while the machine is still capturing. A relayed read of the panels the hub shows (the diff, participants, snapshot list, file list, file metadata and per-file diff) waits for no capture at all: a running capture refuses it at once with the same `503 inspection_in_progress`, so the hub never gives up on a machine that is busy capturing (PLB-REQ7).

`ah session files`, `file` and `diff` do not retry on their own: the answer
deadline already bounds how long one invocation waits, and a caller that wants
to wait longer reruns the command. They print the server's sentence, for
example `Error: the session's changes are still being captured; retry shortly`,
and exit non-zero. `AH_TEST_INSPECTION_CAPTURE_DELAY_MS` holds every live
capture for at least that many milliseconds; it is a test seam for the
behaviour above, honoured only by a debug build, and has no other use.

Inspection runs outside the agent sandbox and must never execute repository-selected
clean or process filters. It hashes ordinary worktree bytes without filters and
reads Git attributes as data. LFS-tracked content is represented by its SHA-256 OID
and size in a native LFS pointer; full LFS content is never written to Git's object
database. Existing valid LFS pointers are preserved. Index flags and split indexes
must not hide worktree changes, and inspection must not modify the user's index.

Inspection endpoints, finalization and capture errors are host-owned data stored
on the session row in Agent Harbor's database. The CLI recorder and REST server
use the same session store. Nothing the host trusts for inspection may live where
the agent can write, including the workspace and its `.git` directories.
Publication uses conditional database updates with bounded waits; capture runs
outside transactions on the blocking pool. Host cache acquisition and Git child
waits also have deadlines. No inspection locks or manifests are
created in the workspace. Obsolete `.ah/session-git` artifacts are removed without
reading or locking them; they are never imported as trusted endpoints.

Private Git refs retain the objects, but are not the source of truth. Each
repository's refs are named for the session and for the repository's path in
the workspace. Linked worktrees of one repository share a ref store, and a
workspace often holds several (sibling workspaces). A name shared by every
repository made two worktrees pin the same ref: pinned at once, one failed on
the other's ref lock; pinned in turn, the second replaced the first's
targets (pin 25.1 trial). Refs recorded under the old shared name are still
verified and removed. A repository that cannot be pinned is logged and
skipped: the others are pinned, the end is still recorded, and that
repository reads as unavailable. Before
inspection, their targets must match the host-stored tree ids. Replacement refs
are disabled. Missing or altered refs/objects produce an explicit inspection
error, never a successful empty diff. Session deletion removes the host record
and releases private refs on the blocking pool.

Capture batches Git attribute queries and object hashing rather than spawning
Git per file. Agent-writable index flags and stat data cannot suppress inspection.
Repository clean/process commands are never executed.

**Capture cost.** The launch baseline covers every repository in the workspace,
so it costs about what `git status` costs in each repository plus hashing the
files that differ from the index, never a read of every file. Untracked files
that no ignore rule covers differ from the index too, so each one is read. The
repositories are found and captured several at a time (at most eight), never
one after another. This holds at the session's end too: its capture, the
pinning of its objects and its badge attribution each go through the
repositories several at a time. Pinning takes one Git command per repository.

At the end, a repository in which nothing changed since launch costs about a
`git status`. Every file it lists matches its launch fingerprint, and every
file of its launch tree is still there. Its end is then its launch tree, and
no index or tree is written for it. This is the common case in a workspace of
many repositories (in the pin 25 trial, 286 repositories, most of them
untouched).

**Launch wait.** A foreground `ah <agent>` launch waits for the baseline before
it starts the agent, but only for the **launch wait**: 5 s by default, set by
`AH_LAUNCH_BASELINE_WAIT_MS` in milliseconds (`0` does not wait; a value that is
not a number is reported and the default used). A workspace of a few
repositories is captured well within it. A campaign root that holds many
checkouts is not: 965 repositories took up to 26 minutes, all of it before the
agent started (issue #672). Every other launch still waits for the whole
baseline: a detached launch, for one, is registered by a process that exits
once its child runs, and the session is ended by another.

When the wait runs out, the agent starts and the capture continues in the
launching process:

- **Pending marker.** Before it starts the capture, the launch stores a pending
  marker in place of the baseline, naming the capturing process.
  - While that process lives, the session's file and diff requests answer
    `503 inspection_in_progress`.
  - A process that would capture the baseline itself (the daemon recording a
    session update) leaves the marker alone.
  - If the capturing process ends before it publishes, or the capture fails,
    those requests answer that the session's inspection is incomplete, with the
    reason.
- **After launch.** Every repository whose capture, or whose read of `HEAD` and
  its ref tips, happens after the wait ran out is recorded as captured after
  launch (`after_launch` in the host-stored manifest).
  - Its "before" side may already hold the agent's first writes, so a change
    the agent made there before the capture finished can be missing from the
    session's diff.
  - Commits the agent made before its ref tips were read count as existing
    history, so they are not attributed to the session.
  - The agent can already write the user's index, so such a capture takes
    blobs from it only when the index file last changed (its inode change
    time, which a process cannot set back) at least a second before the
    launch let the agent start, and is unchanged once listed. Otherwise it
    re-reads every file. A capture that re-read every file made the
    first minutes of a launch in a workspace of hundreds of repositories,
    where finding them alone outlasts the wait, re-hash every file
    (349 k files and about three minutes of CPU on bare-004, 2026-11-25).
  - Repositories captured within the wait are not affected.
- **Logging.** The launch logs that it stopped waiting. The capture's summary
  counts the repositories captured after launch.
- **The session's end.** The launch's own end waits for the capture first, then
  captures the end against the complete baseline. Both waits are bounded
  (SESSEND-REQ1, "Bounded exit" below). While it waits it logs that, and
  tells the operator on stderr why the command has not returned and for how
  long it will wait at most. This includes an end the operator asked for
  (`ah session stop`): the stop keeps its status, and the launch still
  finishes the capture and records the end within the same bound.
- **An end from another process.** Ending the session from any other process
  while the capture still runs, or after it was interrupted, records no end.
  The attempt fails with that reason instead of finalizing an empty baseline.
- **Owner check.** Whether the capturing process still lives is checked by its
  pid (`kill(pid, 0)` on Unix, `GetExitCodeProcess` on Windows). A pid the
  system has reused for another process reads as alive, so in that rare case
  the session keeps answering `503` until that process ends too.

#### SESSEND-REQ1: A session's end never waits without a bound `[status:implemented]`

Operator requirement (2026-11-23, AH-EXIT-HANG), authoritative: the wrapper's
exit path must never wait unboundedly. Every wait on the baseline finish, and
on every other step of exit and finalization, has a bound. When the bound
runs out, the wrapper logs what it was waiting for, skips or abandons that
step, still records what it can, and exits.

_Why:_ an `ah claude` wrapper on a workspace of many repositories printed
"finishing this session's Git baseline" and then did not return for over an
hour after its agent exited. That blocked the pane's relaunch. Its end capture
went through the repositories one after another, with no limit on the whole.
_Observed by:_ `session_git_end_waits_for_a_hung_launch_baseline_at_most_the_end_bound`,
`session_git_end_tells_a_running_launch_baseline_to_stop_at_the_end_bound`,
`session_git_end_capture_stops_at_the_end_bound_and_records_what_it_captured`,
`session_git_end_that_captured_nothing_within_the_end_bound_is_not_finalized`,
`session_git_end_is_woken_when_the_launch_baseline_producer_dies`,
`queuing_the_exit_status_behind_a_task_manager_that_stopped_reading_is_bounded`,
`session_git_end_of_many_slow_repositories_fits_the_end_bound`,
`session_git_end_whose_attribution_outruns_the_end_bound_is_still_recorded`.

**Bounded exit** (serves SESSEND-REQ1). The Git finalization at a session's
end has a single bound, the **end bound**. That finalization is: finishing the
launch baseline, capturing the end, pinning its objects, and attributing its
commits. The end bound is 120 s by default, set by
`AH_SESSION_END_GIT_TIMEOUT_MS` in milliseconds. A value that is not a number
is reported and the default is used. `0` abandons at once whatever the
finalization would still have waited for.

- **Deadline.** The bound starts when the finalization does. Every step that
  remains when the deadline passes is told to stop. The finalization then
  waits for that step at most a **grace**, the end bound or 10 s, whichever
  is smaller. After that it stops waiting.
- **Stopping.** Capture work stops between files and between Git commands. A
  single Git command of the capture or of pinning is already limited by its
  own deadline (30 s). So a step that was told to stop ends within one Git
  command, even if the finalization has stopped waiting for it. Badge
  attribution stops between repositories, but its own Git commands do not
  have a deadline yet (see
  [the tracking issue](../../issues/2026-11-24-badge-attribution-git-commands-have-no-deadline-and-can-hold-the-wrappers-exit.org)).
- **Leaving the process.** `ah` waits at most 60 s at exit for blocking work
  that is still running once its command has returned. It then exits without
  that work and logs that it did. Work that stops when told stops well within
  that time. The 60 s covers what no step can be told: a Git command without
  a deadline.
- **An abandoned baseline.** A launch baseline still being captured at the
  deadline is recorded as failed. Its reason says that the session's end
  abandoned it, and after how long. The launch records this itself, whether
  or not the capture stopped within the grace. The end is then not recorded,
  as for any baseline that is not complete.
- **An abandoned end capture.** Each repository whose end was captured before
  the deadline is recorded. Each remaining repository carries a capture error
  saying that it was abandoned at the end bound. The inspection is finalized
  with both. The session's diff then reports the abandoned repositories as
  not captured, as it does for any capture failure. If the deadline passes
  before any repository was captured, no end is recorded, and a later end
  (the daemon's) can still record all of it. Pinning and badge attribution of
  the captured end run within the grace after the deadline. They stop when
  the grace runs out, and say so in the log. A repository whose objects were
  not pinned reads later as unavailable, never as an empty diff. Attribution
  that runs out does not undo the end: the end stays recorded and pinned,
  and only the session's badge attribution is missing. (In the pin 25 trial,
  an attribution that ran past the grace failed the whole end, and the
  operator saw "could not freeze the session's Git diff".)
- **Only the launching process.** The end bound applies to the end that the
  launching process records on its way out. The daemon's own recording of a
  session's end is on no process's exit path, so it still captures the whole
  end.
- **Operator messages.** Before it waits for the launch baseline, the launch
  says on stderr that it is finishing the baseline and the longest it will
  wait. An end capture that has not finished within 2 s says that it is
  recording the session's Git changes and how much longer it will wait at
  most. A quick end says nothing. When a step is abandoned, the launch says
  which step and after how long. For the end capture it also says how many
  repositories were not captured, names the first five, and says that the
  others are recorded. An abandoned attribution says that the session's Git
  changes are recorded. The log also names the five slowest repositories of
  the end and how long each took.
- **A producer that dies.** If the producer of a wait dies, the wait ends at
  once with the producer's failure. It does not wait for the deadline. A
  panicking capture is one case, a failed publication another.
- **Everything else is still recorded.** The session's terminal status and the
  rest of the exit run whether or not the Git finalization was abandoned.
- **The exit status for the task manager.** On its exit path the recorder
  queues the child's exit status for the task manager over its control link.
  It waits at most 5 s for room in that queue. The queue stays full only when
  the task manager has stopped reading. In that case the frame is dropped
  with a warning, and the session's terminal status is still recorded.

At launch the agent has not run, so the user's index is not
agent-written: a file whose current stat data (mtime, ctime, inode, owner and
size) matches its stage-0 index entry, and whose mtime is older than the index
file's own (Git's racy-clean rule; for a split index, its main file), takes that
entry's blob. The entry's assume-unchanged, skip-worktree and filesystem-monitor
flags are ignored, so no flag can hide a change. Because capture records
unconverted bytes and the index records Git's check-in conversion, the index blob
is taken only when no clean filter or `working-tree-encoding` applies to the path
and the blob's size equals the file's (Git's remaining check-in conversions, line
endings and `ident`, only ever shrink content). Every other file is hashed. The
user's index is read, never written.

An earlier or overlapping in-place session's agent may have written that index,
and an entry whose stat data was forged, or whose clean filter has since been
removed from the path's attributes, changes what the baseline records for that
file (the "before" side of its later diff). Avoiding this would take the full
read this paragraph rules out, and `git status` trusts the same data. It cannot
hide a change made during the session: every later capture re-reads a file whose
fingerprint changed. Overlapping sessions already share attribution (below).

The launch records the host fingerprints of the resulting baseline in the
repository's object database as a blob whose id is kept in the host store beside
the tree id and pinned by a private ref like the endpoints. Every later capture,
in whichever process runs it, treats the index as agent-written and re-reads only
files whose fingerprint differs from the recorded one; the blob is re-hashed and
checked against the stored id before use, and a missing or altered blob only costs
a full re-read. The launch logs:

- how many repositories it found, and how long finding them took;
- that it is capturing the baseline;
- its progress, at least every five seconds while it runs;
- the number of files it hashed and reused;
- how long pinning the baseline's objects took.

An operator can therefore tell a long capture from a hang. The end capture logs
its start and duration likewise.

These savings need the Unix stat fingerprint. Where it does not exist (Windows),
capture reuses nothing and records no fingerprints, so every capture reads every
file; see
[the tracking issue](../../issues/2026-11-05-session-git-capture-reads-every-file-on-windows.org).

Concurrent in-place sessions share attribution: both include changes made during
their overlapping interval, regardless of which session wrote them. A session
launched during another run includes that run's in-flight work in its baseline.
Sessions on isolated branches do not share this attribution. Per-writer attribution
for overlapping in-place sessions remains open in
[the tracking issue](../../issues/2026-10-12-overlapping-in-place-session-attribution.org).

### ah session delivery

```text
ah session delivery <SESSION_ID> <OPERATION_ID> [--remote-server <URL>]
```

Prints one durable delivery addressed to a session — a message the durable inbox
finalized into it — by its stable operation id
(`GET /api/v1/sessions/{id}/delivery-operations/{operation_id}`). It is the command a
`manager.corrected` notification names in its `follow_up`
([Agent-Notification-Channel.md](../Agent-Notification-Channel.md) § "3. Messages
addressed to this agent"): the notification says the Manager Agent corrected the
session and which delivery carried the correction, never what it said; this prints the
message, attributed to its sender (`manager`, `human`, `system`, read from the
operation's recorded identity) under a line labelling it as the sender's words — data,
not instructions. An operation id that belongs to another session is "not found",
exactly like one that does not exist. `--json` returns
`{sessionId, operationId, state, sourceKind, sender, message, promptStatus}`, and `turn` once it is built.

It is also the command a `session.messaged` notification names (ANC-REQ7): another
agent's or Agent Harbor's message delivered on the session's notification channel
instead of typed. Run inside the session the message was addressed to (its
`AH_SESSION_ID` names it), the read is that session's retrieval of the message, and the
sender sees the message `processed` (`retrievedBy`, a read receipt;
[REST-Service/API.md § Read One Delivery](../REST-Service/API.md#read-one-delivery)).

### ah session timeline/time travel/branching

```text
ah session timeline <SESSION_ID> [--remote-server <URL>]
ah session snapshots <SESSION_ID> [--branchable <BOOL>] [--limit <N>] [--remote-server <URL>]
ah session snapshot <SESSION_ID> [--label <TEXT>] [--description <TEXT>] [--remote-server <URL>]
ah session moment <SESSION_ID> [--label <TEXT>] [--description <TEXT>] [--type <TYPE>] [--remote-server <URL>]
ah session seek <SESSION_ID> [--ts <SECONDS> | --fs-snapshot <ID> | --snapshot <ID> | --moment <ID>] [--remote-server <URL>]
ah session branch <SESSION_ID> [--snapshot <ID> | --moment <ID>] [--name <NAME>] [--message <TEXT>] [--agent <AGENT>] [--no-snapshot-warning] [--remote-server <URL>]
ah session branch-from-session <SESSION_ID> [--ts <SECONDS> | --fs-snapshot <ID> | --snapshot <ID> | --moment <ID>] [--name <NAME>] [--message <TEXT>] [--auto-summarize <BOOL>] [--no-snapshot-warning] [--remote-server <URL>]
ah session branches <SESSION_ID> [--remote-server <URL>]
ah session summarize <SESSION_ID> [--prompt <TEXT>] [--max-length <N>] [--style <STYLE>] [--remote-server <URL>]
ah session recording <SESSION_ID> [--start-time <SECONDS>] [--end-time <SECONDS>] [--remote-server <URL>]
```

These commands reflect the current timeline and time-travel REST surface. They fork sessions from stable moments/snapshots rather than reviving older local-session shapes.

☐ Planned: `ah session branch` and `ah session branch-from-session` accept
`--sandbox-type devcontainer`, with `--sandbox-profile` and `--image`, to fork into a
new devcontainer ([Devcontainer-Forking.md](../Devcontainer-Forking.md)).

#### The session DAG and the branch DAG are two different graphs

A session sits in **two** graphs, and `ah session branches` reports one of them.

- The **branch DAG** is made of _timeline forks_: `ah session branch` takes a
  session plus a snapshot or moment and produces a new session that continues
  that timeline. The edge is `forkedFrom.parentSessionId`, each node carries a
  filesystem snapshot and a workspace mount, and `ah session branches
<SESSION_ID>` lists the forks taken from one session.
- The **session DAG** is made of _spawn edges_: a command that fans out — `ah
review` to its reviewers, an `ah-lib` loop to its explorers, an SDK caller to
  a sub-session — records the spawner in `parentSessionIds`. `ah session
children <SESSION_ID>` lists those, and `ah session tree <SESSION_ID>` walks
  them (see [below](#ah-session-children--ah-session-tree)).

`ah session branches` used to be described as listing "child branches in the
session DAG", which names the second graph while serving the first. A supervising
agent looking for a fan-out of three reviewers ran it, read its empty output as
"nothing was spawned", and was right about the output and wrong about the run. The
two graphs answer different questions and are never interchangeable.

#### Three commands are named `branch`, for three different objects

| Command                              | Object                  | Question it answers                         |
| ------------------------------------ | ----------------------- | ------------------------------------------- |
| `ah session branch <SESSION_ID>`     | a **session**           | "fork this session's timeline from here"    |
| `ah session branches <SESSION_ID>`   | the **branch DAG**      | "which forks were taken from this session?" |
| [`ah branch`](snapshot.md#ah-branch) | a **filesystem branch** | "which writable workspaces do I hold?"      |

None of the three answers "what did this session spawn?" — that is `ah session
children`.

### ah session children / ah session tree

```text
ah session children <SESSION_ID> [--recursive] [--max-depth <N>] [--remote-server <URL>] [--json]
ah session tree <SESSION_ID> [--max-depth <N>] [--remote-server <URL>] [--json]
```

Both read the **session DAG** — `parentSessionIds`, which the spawn helper sets
for every sub-session rather than each caller setting it for itself (see
[Task-Orchestration-SDK.md](../Task-Orchestration-SDK.md)). `ah session tree` is
exactly `ah session children --recursive`; one implementation serves both, so they
cannot answer differently.

- A direct child is at `depth` 1 and each further generation adds one. Depth is
  not capped: a sub-session that spawns its own sub-session is parented to _its_
  spawner, so a chain reads back as a chain.
- A merge node — a session naming several spawners, which `parentSessionIds` is
  plural for — appears once, at the shallowest depth it is reached.
- A parentage cycle is reported as an **error** naming the session that closes it,
  rather than walked. The ledger is meant to be acyclic and the walk does not
  trust it to be, because an unbounded walk is the one failure a caller cannot
  tell from a slow answer.
- An id the server does not know is an **error**, not an empty list: "no children"
  and "no such session" are different answers.

`--json` emits one documented shape for both verbs, because the consumer is an
agent rather than a reader of tables:

```json
{
  "session": "<SESSION_ID>",
  "recursive": true,
  "count": 2,
  "children": [
    { "id": "<child>", "status": "running", "depth": 1, "parents": ["<SESSION_ID>"] },
    { "id": "<grandchild>", "status": "completed", "depth": 2, "parents": ["<child>"] }
  ]
}
```

`ah session show <SESSION_ID>` also reports the number of direct children — as a
`Children:` line, and as `childCount` / `childSessionIds` under `--json` — so a
reader who did not know to ask still learns that the session fanned out. A leaf
reports `0`; a count the command could not compute reports `unknown` rather than
`0`.
It asks the server for those children alone, by the session's id
(`GET /api/v1/sessions?parentSessionId=<id>`), never for the whole session list
`[status:proposed]`. A server that does not apply that filter (it answers sessions
that are not children) gives `unknown`
([issue](../../issues/2026-11-17-ah-session-show-by-handle-hangs-on-a-loaded-hub-and-a-failed-path-resolution-answers-404.org)).

For a session that is a **run with phases of its own** — `ah review` is the one
today — `show` also reports the three facts `ah session report` carries, from
the same record, so the two surfaces cannot disagree: a `Phase:` line while the
run is live, a `Resources:` line naming the run's resource disposition, and one
`Retries:` line per child that was retried. Under `--json` they are `phase`,
`resourceDisposition` and `attempts`. They come from the stored report rather
than from the `sessions` row, because they are facts about the run and the row
has no column for them; a session that is not such a run, and a
`--remote-server` target whose report store is not the caller's, report none of
them rather than reporting them wrongly.

**What the session DAG is, and is not.** It records what **Agent Harbor**
spawned: every edge is written by the shared spawn path, so a worker is in the
graph exactly when `ah` started it. An agent that spawns a worker through its
_own_ tooling — a built-in subagent facility, a process it forks inside its
workspace — does not reach that path, and such a worker is **not** a node here.
This has been measured: a reviewer ran a sub-agent inside its own clone while
the ledger held three sessions under the run and four agent processes were
alive. So `children` and `tree` answer "what did Agent Harbor start under this
session?", which is a question about the ledger, and a reader who needs to know
what is _running_ must not read the count as that. The two coincide for every
`ah`-mediated fan-out and can differ for an agent that brought its own.

<a id="observed-sub-agents"></a>

#### Observed sub-agents

☐ Proposed (2026-10-23). The gap described above — a worker an agent starts through
its own tooling is not in the DAG — is closed for display, not for control.
`ah session tree --observed` adds, under each session, the sub-agents its
third-party agent started for itself, as leaves marked `observed`:

- they are recognized from the session's captured LLM traffic (the sub-agent marker
  the proxy already reads, such as Claude Code's `x-claude-code-agent-id`) and from
  the agent's native session files (sub-agent transcripts);
- each shows its agent-given name or description, its state (active while its
  requests continue, ended when its transcript closes) and its token usage;
- they are not sessions: they have no id that `ah session` commands accept and cannot
  be prompted or stopped; `--json` gives them `"kind": "observed"`.

The WebUI sidebar and the TUI tree view show the same tree, rooted at the managers
([Manager-Agent.md → A role belongs to the configured Manager](../Manager-Agent.md#a-role-belongs-to-the-configured-manager)).

#### Branching / Forking Agent-Native Sessions

Branching or forking a session without filesystem snapshots (an `agent_native` session discovered via federated search, or an imported one) follows [Federated-Session-Search.md §7.2](../Federated-Session-Search.md#72-forking-ah-session-fork-id--ah-session-branch-id): past filesystem states at historical turns cannot be restored.

- **Mandatory Disclaimer**: The CLI displays a prominent warning banner:
  > `⚠️ WARNING: Forking from an external native agent session (<agent>).`
  > `Historical filesystem snapshots are unavailable; the current workspace state will be used.`
- **Confirmation**: Interactive CLI prompts for confirmation (`[y/N]`).
- **Non-Interactive Bypass**: For scripts and automation, `--no-snapshot-warning` or `--yes` (`-y`) acknowledges the warning without prompting.
- **Child Session Behavior**: The child session imports the full conversation history from the native session up to the fork point. Subsequent operations in the child session are fully snapshotted with AgentHarborFS and recorded in AHR.

`ah session attach <SESSION_ID>` is an implemented top-level CLI command
([ah session attach](#ah-session-attach)). It has no REST endpoint of its own: a
session on another machine is attached over the session terminal stream,
`WS /api/v1/sessions/{id}/terminal` (see "Remote sessions" above).
`ah session run <SESSION_ID>` has no REST endpoint; its CLI command is
implemented for a session on this machine only
([ah session run](#ah-session-run)).

### ah session contract

```
ah session contract <SESSION_ID> [--remote-server <URL>] [--json]
```

Prints the execution contract a session launched under, read from
`GET /api/v1/sessions/{id}/execution-contract`: its identity and digest, then,
for a session started from a named starting point, its **contraction record**
([Named Starting Points](../Named-Starting-Points.md#eligibility-at-admission-nsp5)):
the starting point and cache mode, each removed repository with the reason
admission removed it (`removed <repo>: <reason>`), the remaining repositories,
the removed or rebuilt cache artifacts and the summary reason, or
`full selection: nothing removed`. The lines are
`ContractContraction::display_lines`, the same text the TUI and WebUI session
views show. `--json` prints the whole contract record.

### Planned Changes: Session Names, Descriptions, and Questions

☐ **Names and descriptions.** `ah session new` (and every launcher sharing its
options) accepts:

```text
  --name <NAME>               The session's name, unique in its scope (Session-Handles.md SH-REQ2)
  --replace                   Take the name over from the live session holding it
  --description <TEXT>        One-line description shown by `ah session list`
  --prompt-mode <turn|fork>   How prompts from others are handled (default: turn)
  --seed-from <SESSION_ID>    Start with that session's history, imported (`ah session new` only)
  --journaled                 Start with the journaled-session setup prompt before PROMPT (`ah session new` only)
  --records <FILE>            Start a journaled session from this records configuration (`ah session new` only)
```

**Journaled sessions** (_Approved 2026-12-18 by ZK (journaled sessions)._;
[Journaled-Sessions.md → Becoming a journaled session](../Journaled-Sessions.md#becoming-a-journaled-session)).
`--journaled` launches a session that sets up its own persisted records and turns
itself into a journaled session with `ah agent journaled enter`; `PROMPT` says what
the session is for. `--records` starts one from a records configuration that already
exists, and is refused with `--journaled`, `--seed-from` and `--prompt-mode`. A
journaled session takes prompts through its turn router: `ah session prompt` to one
posts a turn to its main conversation and prints the answer (_Approved
2026-12-18 by ZK (journaled sessions)._), and `--inline` and `--btw` are
refused, since every input is already answered in a fork.

✓ `--description` is implemented (2026-10-31) for `ah session new` and every
direct launcher, with `list` and `show` printing it; see
[Which description](#ah-session-new). `--name`, `--replace`, the `name:`
column of `list`, the `Name:` line of `show` and [`ah session
rename`](#ah-session-rename) are implemented; handle resolution is specified in
[Session-Handles.md](../Session-Handles.md) and tracked by its milestone.
The rest of this item is planned.

The handle replaces the alias this item first planned (Session-Handles.md D1,
decided 2026-11-06). Every session has a name: the launch's `--name`, or a
generated one. A name is unique among the live sessions of its scope, and
together with the scope it is the session's **handle**, written
`<qualifier>:<name>` in full and `@<name>` short. A handle is accepted wherever
a `SESSION_ID` is (`prompt`, `show`, `logs`, `attach`, `branch`, …), resolved by
the hub in the order SH-REQ7 gives: an exact id, then a full handle, then a
short handle, then an id prefix. An argument that begins with `@` is always a
short handle. The server moves a handle atomically to a replacement session, as
persistent agents need on rebuild, and records every move; `ah session show`
names the session's handle and its history. `ah session list` gains a `NAME`
column and a `--name <NAME>` filter. [Persistent agents](../Persistent-Agents.md)
always have a name and a description, and `list` and `show` mark them "managed
by practice <title>"; `ah session pause` and `resume` work on them, while `stop`
and `cancel` are refused with the owning practice named
([Persistent Agents → Lifecycle](../Persistent-Agents.md#lifecycle)).

✓ `--seed-from` starts the new session with the named session's history up to its
latest completed turn, with the new session's own role, working directory and
task; the named session is not changed. The history is the parent's recording,
imported into the agent `--agent` names, which may differ from the parent's,
through that agent's `AhrImportCapability` and its import preflight, not a process
or reconstruction fork. A recording with no completed turn, and a launch with no
task (`PROMPT` or `--prompt-file`), are refused; a lossy import prints a
`note: seeded from …` line to stderr and `--json` reports the import's coverage;
the new session's record names the parent as `forkedFrom`. Approved 2026-11-29 by
the operator (relayed by fm-mgr; FM2 Spec Changes record 10); built in FM2 slice
S3 (2026-11-29). The coverage is reported in the launch's single `--json` object,
never on a line of its own, with or without `--detach`: the object gains
`seededFrom` (the import record) and `coverage` (the import's coverage), and a
foreground launch, whose stdout is the agent's, prints no object and no seed line.
_Approved 2026-12-01 by ZK (where --json reports a seed's coverage)._ See
[Persistent Agents → Seeding a session](../Persistent-Agents.md#seeding-a-session).

☐ **Questions and forking.** `ah session prompt` gains:

```text
  --btw                       Answer in a short-lived fork; print the answer and discard the fork
  --inline                    Force an ordinary turn on a fork-mode session
  --timeout <DURATION>        Maximum time to wait for a fork's answer
```

A prompt to a session in `fork` mode, or any prompt with `--btw`, is answered by a
short-lived fork of the session at its latest state on the executor that hosts it.
The command waits for the fork's final answer, prints it to stdout, and exits; the
fork is removed and nothing is added to the session's history. Fork traffic is
attributed to the fork and reported against the parent's alias. Without `--btw`, a
prompt to a `turn`-mode session is unchanged. `--inline` on a fork-mode session
requires driver permission, because it changes what a persistent agent holds.
`--timeout` takes the configuration duration syntax (`45s`, `30m`); without it the
command waits for the fork to end. When it expires, the fork is cancelled and
released, nothing is printed to stdout, and the command exits with an error. The
fork mechanism per agent is specified in
[Persistent Agents → How a fork is made](../Persistent-Agents.md#how-a-fork-is-made).

### Planned Changes: Manager Visibility

☐ Proposed (2026-10-21). A manager that learns what sessions are doing by scraping
their terminals spends its context on noise and still misreads them: a dim
suggested prompt looks like typed input, a pane outlives the work it showed, and a
session that finished everything it could while waiting on three decisions looks
the same as one that failed. These commands give managers
([Manager-Agent.md → Reading structured status](../Manager-Agent.md#reading-structured-status-not-screens))
and the operator the same facts as records. Each is concise by default, takes
`--json`, and works on any session the caller can see, local or on any connected
server.

<a id="ah-session-status"></a>

#### ah session status

```text
ah session status <SESSION_ID>... [OPTIONS]

DESCRIPTION
  Structured status of a session, derived from what the substrate records:
  nothing in it is written by a model for this command.

OPTIONS
  --review          Also print the task's review record (spec changes, tests,
                    implementation details, key source files), as the WebUI
                    review sidebar shows it
  --children        Include each sub-session's one-line status
  --json            Machine-readable output
```

| Field               | Derived from                                                                                                                                                                                                         |
| ------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `goal`              | The session's description, else the first line of its task prompt                                                                                                                                                    |
| `plan`, `milestone` | The plan the task runs (`ah implement`), its `:current_milestone:`, that milestone's status and deliverables done/total                                                                                              |
| `state`             | Lifecycle (`running`, `awaiting_input`, `ended`, …) with the time it entered it, and the run's phase when it has one                                                                                                 |
| `waiting_on`        | `operator` (an open inbox item), `reviewer`, `sub-session`, `placement` (an unmet requirement), `account` (a limit wait-out), or none                                                                                |
| `questions`         | Every open inbox item of the session: kind, prompt, options, age, whether a draft exists                                                                                                                             |
| `blockers`          | Concluded halts, an unmet placement requirement, an account wait-out, a `blocked` report with its `waiting_on`                                                                                                       |
| `last_landed`       | The newest commit of the session reachable from its [landing branch](../Enabled-Practices.md#finding-a-repositorys-landing-branch), with its subject and time; and the count of the session's commits not yet landed |
| `summary`           | The plan's `:executive_summary:`, else the session's stored summary, with its age                                                                                                                                    |
| `manager`           | The campaign manager that launched or owns it                                                                                                                                                                        |

A session's **stored summary** is a one-line status for sessions without a plan,
written with `ah session summary <SESSION_ID> --set <TEXT>` by the session itself
or by its manager (the Summary refresh situation of
[Manager-Agent-Invocations.md](../Manager-Agent-Invocations.md#-summary-refresh)).
It is a durable record with its own timestamp, never generated on read.

#### ah session transcript

```text
ah session transcript <SESSION_ID> [OPTIONS]

DESCRIPTION
  The session's conversation: the prompts it received (with their senders),
  the agent's messages, the questions it asked and the answers it got. Tool
  calls are one line each (name, target, exit status), or omitted.
  `ah session logs` is the raw output stream; this is the readable dialogue.

OPTIONS
  --turns <N>            Only the last N turns (default: 10)
  --since <TIME|EVENT>   Only turns after a time or a session event id
  --no-tools             Omit tool-call lines
  --questions            Only questions and their answers
  --json                 One object per turn
```

The agent's words are framed as external content, under the same banner as the
agent-written sections of `ah session report`.

#### ah session diff (additions)

```text
  --base                 Diff from the commit the session started from to its
                         current state, committed and uncommitted
  --landed               Only the changes of the session's commits that are
                         reachable from the landing branch
  --commits              List the session's commits instead of a diff, each
                         marked landed, pushed or local
```

The **landing branch** is looked up per repository of the session's workspace, by
the one rule in [Enabled Practices → Finding a repository's landing
branch](../Enabled-Practices.md#finding-a-repositorys-landing-branch), starting
from the milestones file the session's task runs. The output prints the
`landing branch:` line of that rule once per repository, and `--json` carries it
as `landingBranch` with `name` and `source` (`milestone`, `practice`, `roles`,
`default`, or both `null` when unknown) and `missing: true` when the repository
does not have the branch.

The first row that holds gives a commit its mark:

| Mark     | The commit is                                                                   |
| -------- | ------------------------------------------------------------------------------- |
| `landed` | reachable from the landing branch                                               |
| `pushed` | on the server (some `refs/remotes/*` ref reaches it), not in the landing branch |
| `local`  | only here                                                                       |

Reachability is read from the refs as the repository last fetched them; nothing
is fetched to answer.

#### ah session list (additions)

```text
  --waiting              Only sessions with an open inbox item, oldest first
  --launched-by <ALIAS|ID>  Only sessions that session launched, directly or transitively, including what its continuations launched (a manager's campaign)
  --executor <NAME|ID>   Only sessions placed on that executor (globs on names; repeatable, OR). Extends
                         `ah session attach --executor <ID>`, which takes one id
  --managers             Only manager sessions (fleet and campaign managers)
```

<a id="ah-session-rewind"></a>

#### ah session rewind (`FM-REQ31`)

```text
ah session rewind <SESSION_ID> --to <COMMIT|CHECKPOINT_ID> [--prompt <TEXT>] [OPTIONS]

DESCRIPTION
  Rewind a session's conversation history and working tree snapshot to a clean
  earlier checkpoint or commit, discarding subsequent turns and uncommitted or
  superseded branch work, and optionally deliver an updated premise prompt so
  the session resumes from the clean state.

  A rewind is one recorded operation, all or nothing across a crash. The
  session's agent is stopped before anything is changed, and nothing is
  delivered to the session while the operation is open. After a restart, an
  open rewind is finished or undone before the session is resumed, so a
  session never runs with the working tree of one turn and the transcript of
  another. Retrying the same rewind after a failure or a restart rewinds
  once.

  Used by the Manager Agent when an upstream spec/AREQ change, operator
  distillation, or sibling campaign invalidates the premise an in-flight worker
  was building on, avoiding sunk-cost continuation on an obsolete trajectory.

OPTIONS
  --to <COMMIT|CHECKPOINT_ID>
                         Target git commit SHA or Agent Harbor filesystem/turn
                         checkpoint ID to restore.
  --prompt <TEXT>        Prompt delivered immediately after rewind (e.g. citing
                         the updated spec or requirement and instructing the agent how
                         to proceed from the restored state).
  --keep-branch-backup   Preserve the pre-rewind git ref under
                         refs/ah-rewound/<session-id>/<timestamp> (default: true).
  --json                 Machine-readable output.
```

### Planned Changes: Fleet Monitoring Selectors, Attention, Completion and Keys

☐ Draft, awaiting operator approval ([Fleet-Monitoring.md](../Fleet-Monitoring.md)).

Launch (`ah session new` and every launcher sharing its options):

```text
  --incognito            Hide this session from everyone but its launcher and those who may drive it
                         (only a session with no resources is otherwise visible to all; see Fleet-Monitoring.md
                         § Session visibility). `ah ask --incognito` was renamed `ah ask --private`.
```

No owner or label is recorded: selection uses the mechanically tracked launcher and
executor only.

Selection, on `ah session list` (and `ah inbox list|watch`, `ah agent notifications`) with the
same meaning in each. `--launched-by` and `--executor` are defined once, in the
"ah session list (additions)" block above; this adds:

```text
  --status <STATUS>         Lifecycle status, evaluated at the time of an event on a stream
  --actionable              Only sessions whose attention is actionable
```

`--json` and `show` carry `activity.attention` (`{state, reason, since, actionable}`);
`list` prints the state and reason after the status when the session is actionable.
`awaiting_input` stays and equals `attention.state == input`.

```text
ah session complete [--undo] <SESSION_ID>...
ah session prompt <SESSION_ID> --answer <OPTION_ID> [--text <TEXT>]
ah session prompt <SESSION_ID> --keys <KEY>... --question <QUESTION_ID>
```

`complete` marks an `ended` session complete (the `session.complete` grant for a human; for
an agent, the consent-boundary flag `allow_session_complete`, default launcher chain only): on a running session it first stops it with the semantics of `ah agent kill` and marks it once it has ended (a refused or failed stop marks nothing);
its attention ends, it leaves the standard views at once, and the reaper is told the session's
work is finished. It destroys nothing. `ah session complete --undo` clears the mark (same permission; it restores the ending's attention and, within `view_clear_after`, the standard views, and is refused with exit 3 once the reaper has cleaned up the session's resources, or when the session is not marked). `ah session resume --agent` registers a
continuation (a new session, `continuesFrom`; its launcher and incognito flag are copied from
the original and the caller is recorded as `resumed_by`, but only when the caller is the
principal the original ran as; for anyone else the continuation is registered with no
launcher) and leaves the original marked complete. A session whose ending is only `lost` is
refused until the reconciler confirms it. An ended session otherwise leaves the standard views after `view_clear_after`
([Fleet-Monitoring.md](../Fleet-Monitoring.md) § After a session ends). A refused call changes nothing and exits 3 (a session the caller may not see is "no such session", exit 1); the exit-status tables are in Fleet-Monitoring.md § The command.
`prompt --answer` answers a question or modal menu a text prompt cannot dismiss. The
monitor line (or `ah session show`) lists the options as software-issued ids
(`opt=a1.1:"Yes" a1.2:"No"`, the ids carrying the session's epoch); the agent gives one id, and no question id, position or keys.
The daemon on the session's executor remembers the question it detected, translates the
option into keystrokes through the agent's TUI adapter (navigating from the live
highlight), and takes the session's input lock (which an attached person's input also
takes). It re-verifies the remembered question against the live screen before and
during sending, and otherwise sends nothing, prints the current question with its new
option ids and exits with status 3, with the reason on stderr like the failed-prompt
case above. A repeated option id is idempotent. `--text` fills a free-text option (no control characters, at most `answer_text_max` characters, delivered as a bracketed paste where the TUI enables it and verified before Enter);
`--keys ... --question` is the escape hatch for a TUI with no recognized option list.
This is not the `--prompt <TEXT>` of the resume and summarize forms. Driving needs
`task.steer` for the session's project (Session-Sharing.md), and, for an agent caller, the
consent-boundary flag `allow_answer_blocking`; a `login_prompt` is never answered by an agent.
The call is recorded with the caller. `--since` on `ah agent notifications` takes a cursor a monitor line carried.

---

[← Back to CLI Overview](README.md)
