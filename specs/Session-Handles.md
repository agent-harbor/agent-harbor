# Session Handles: the Name a Session Is Quoted By

> **Status:** Operator request R32 of 2026-11-06, relayed by the
> `agent-upgrades` manager and quoted verbatim under [Source](#source). The
> manager settled the design choices D1 to D4 under [Decisions](#decisions)
> the same day, under R32; the operator may revisit D4. The requirements were
> drafted by the implementing agent and carry `[status:proposed]` until a
> human confirms their wording. The operator approved SH-AREQ3, SH-AREQ6 and
> SH-AREQ8 on 2026-11-30, with the goal that the session names on every Agent
> Harbor surface match the fleet's tmux window names.
> Milestones: [`2026-11-06-Session-Handles.milestones.org`](../milestones/2026-11-06-Session-Handles.milestones.org).
> Related: [CLI/session.md § Session id prefixes](CLI/session.md#session-id-prefixes),
> [CLI/session.md § Which description](CLI/session.md#ah-session-new),
> [Auto-Daemonization.md](Auto-Daemonization.md) AD-AREQ6,
> [WebUI-Terminal-Links.md](WebUI-Terminal-Links.md) TLINK-AREQ1 and TLINK-AREQ2,
> [Persistent-Agents.md § Session Identity](Persistent-Agents.md#session-identity-aliases-and-descriptions).

A session has a UUID, which nobody quotes, and an optional one-line
description, which is free text. Neither is the name people use. On a home
fleet that name is the tmux window's, qualified by the host it runs on:
`nixos-ci-bare-002:webui-term-links@agent-upgrades`. Agents print it,
managers address sessions by it, and the operator types it. This spec makes
that name a first-class field of the session, the **handle**. Every surface
that names a session shows the handle, and every command and route that takes
a session id accepts it.

## Source

Operator, 2026-11-06: "Read the specs that govern how tasks and sessions are
to be given names in agent harbor. Perhaps we need to update the ~/dotfiles
manager guide (and agent harbor and ah-lib potentially), so we end up in a
state where the tmux host:window slugs are also the session identifiers I see
in the agent harbor webui. These are the identifiers that are quoted by agents
in the output text and which I requested to be transferred in the agent
harbor's terminal rendered to clickable links that switch sessions."

Refinement, the same day: "the host:name identifier will work great for
anyone who is carefully managing their home fleet ... It would work less well
for someone creating hundreds of sessions on the kind of server-side substrate
that the agent harbor commercial platform offers itself (the server name will
be meaningless there)."

## Terms

- **Name**: a slug a session is given at launch or generated for it.
- **Scope**: the set of sessions within which a name is unique. It has a
  **kind** (`host`, `workspace`, `project` or `org`) and a **qualifier** that
  names the instance: the device name for `host`, the slug of the workspace,
  project or organization otherwise.
- **Handle**: the name together with its scope. It is written in full as
  `<qualifier>:<name>` and in short as `@<name>`.
- **Description**: the existing free-text label (`--description`). It is a
  separate field and is unchanged by this spec.

## Authoritative Requirements

Namespace `SH`.

### SH-AREQ1: Every session has a handle `[status:proposed]`

A session's handle is fixed when it is registered: the launch's `--name`
when one is given, otherwise a generated name (SH-AREQ3). The handle is
stored on the session's record next to its description. It travels in the
daemon's registration with every server (AD-AREQ6), and the server stores
the same handle. The description stays an optional free-text field. Nothing
derives the handle from it or the description from the handle.

A child session (`<parent>.<suffix>`, such as an `ah review` reviewer) has no
handle of its own. It is named and addressed as its parent's handle followed
by its suffix (`nixos-ci-bare-002:review-2.corner-cases`). Generating a name
for every reviewer would fill the scope with names nobody chose.

_Why:_ the operator wants "the tmux host:window slugs" to be "the session
identifiers I see in the agent harbor webui". A field that only some
sessions carry would leave the rest unnamed on the same pages.
_Observed by:_ `sh_areq1_named_launch_registers_its_handle`,
`sh_areq1_unnamed_launch_registers_a_generated_handle`.

A journaled session's handle names the journaled session, not any of its
answering forks, which are its child sessions under this rule
([Journaled-Sessions.md → Identity and handles](Journaled-Sessions.md#identity-and-handles);
_Approved 2026-12-18 by ZK (journaled sessions)._). So a session that serves through several
live forks at once still holds one handle, which no fork contends for.

### SH-AREQ2: A name is a slug `[status:proposed]`

A name is 1 to 64 characters. It starts with `[a-z0-9]`, continues with
`[a-z0-9._-]`, and may contain one `@` that is neither its first nor its
last character. `webui-term-links@agent-upgrades` and `review-2` are
names. `@x`, `Foo`, `a b`, `a:b` and `a/b` are not. `ah` refuses an
invalid `--name` before the launch starts and names the rule it broke. It
never rewrites the name. Callers that derive a name from other text, such as
a launcher naming the session after its tmux window, normalize the text themselves.

_Why:_ `:` separates the qualifier, `/` and `~` would collide with paths in
terminal output (TLINK-AREQ1), and a leading `@` is the short spelling. The
inner `@` keeps the fleet's `<base>@<manager>` window names whole (D3, D4).
_Observed by:_ `sh_areq2_name_grammar_accepts_and_refuses`.

### SH-AREQ3: An unnamed session is given a memorable name `[status:approved]`

Approved by the operator, 2026-11-30.

A launch without `--name` is given a name of the form
`<adjective>-<noun>-<nn>` (for example `brisk-otter-42`), drawn from fixed
word lists. The draw is retried until the name is free in its scope. The
server that owns the scope checks the name and may replace a colliding
proposal. The daemon then adopts the name the server returns.

_Why:_ the refinement asks for a scheme that works for "hundreds of
sessions" where a server name means nothing.
_Observed by:_ `sh_areq3_generated_names_are_unique_in_scope`.

### SH-AREQ4: Configuration picks the scope `[status:proposed]`

The configuration key `session.handle-scope` takes `host`, `workspace`,
`project` or `org`. It defaults to `host` on a daemon and on a single-user
hub, and to `project` on a multi-tenant server. The server that registers a
session decides its scope, so every session it stores has exactly one.

_Why:_ the refinement: host:name "will work great" for a home fleet and
"less well" on the hosted platform.
_Observed by:_ `sh_areq4_scope_follows_configuration`.

### SH-AREQ5: A name is unique among the live sessions of its scope `[status:proposed]`

Two sessions that have not ended never share a handle. A launch whose
`--name` is held by a live session in the same scope is refused, and the
refusal names that session, unless the launch passes `--replace`. With
`--replace` the server ends nothing. The handle moves to the new session,
and the old one keeps it in its record marked **superseded**. A session
that has ended releases its handle in the same way. Every move of a handle
is recorded with its time, and `ah session show` prints it.

A session's own store (the daemon of the machine it runs on) applies this
rule at launch. A server that a daemon registers the session with applies it
again in its own scope, so it never refuses a registration over a name:

- The registration may carry the launch's `--replace`. The server then moves
  the handle to the registered session.
- Without `--replace`, a name that a live session of the same scope holds
  is not taken over. The registered session gets a generated name instead.

The registration's answer carries the name the server gave the session.
Two daemons on one machine (an isolated daemon beside the primary one) can
each choose the same name, and this rule is what keeps their sessions apart.

_Why:_ a tmux window outlives the sessions run in it, and the window's name
must reach its current session. Persistent agents re-point their identity
in the same way when they are rebuilt (Persistent-Agents.md).
_Observed by:_ `sh_areq5_live_duplicate_is_refused`,
`sh_areq5_handle_moves_to_the_replacement_session`.

### SH-AREQ6: The handle is shown wherever a session is named `[status:approved]`

Approved by the operator, 2026-11-30.

The following show the handle. Each shows it in full when the viewer can
see sessions of more than one scope, and in short otherwise:

- the WebUI dashboard session cards, the task page header, and the inbox;
- `ah session list` (a `NAME` column) and `ah session show` (`Name:`);
- the TUI dashboard.

The REST `Session` and `InboxSessionSummary` carry it as
`handle: { scope, qualifier, name, display }`, where `display` is the full
form.

_Observed by:_ `sh_areq6_list_and_show_print_the_handle`,
`sh_areq6_rest_session_carries_the_handle`, plus the WebUI and TUI tests
named in the milestone.

### SH-AREQ7: A handle is accepted wherever a session id is `[status:proposed]`

Every `SESSION_ID` argument (CLI/session.md) and every `{id}` path parameter
of the REST session routes accepts, in this order:

1. an exact session id;
2. a responsibility, `responsibility:<label>` (SH-AREQ9; proposed). The
   prefix is reserved, so this step comes before full handles and is never
   read as one;
3. a full handle `<qualifier>:<name>`;
4. a short handle `@<name>`, or a bare name that contains `@`, matched
   against the scopes the caller can see;
5. an id prefix, as § Session id prefixes already specifies.

The hub resolves the reference, through
`GET /api/v1/sessions/resolve?ref=<reference>`, and the `{id}` routes resolve
it in the same way. The CLI asks that route for every argument that is not a
full id, waits for its answer as it waits for the command's own request, and
then addresses the session by the id it returns
([CLI/session.md § Session id prefixes](CLI/session.md#session-id-prefixes)).
An `{id}` route whose reference the store failed to read answers `503`
where it would have answered `404`; the resolve route answers the store's
failure (`500`). A reference that names more than one live session is
**ambiguous**. The route answers `409` with every candidate's full handle and
id, and the CLI prints that list and exits with an error. A handle with no
live holder resolves to the session that held it last, flagged as
superseded. A responsibility is the exception: it names whoever holds the
duty now, so one whose bound handle has no live holder answers `410` with the
last holder's id and handle, and never resolves to that ended session
(SH-AREQ9).

_Why:_ these are "the identifiers that are quoted by agents in the output
text"; a link or a command given one must reach the same session.
_Observed by:_ `sh_areq7_cli_resolves_full_and_short_handles`,
`sh_areq7_ambiguous_short_handle_lists_candidates`,
`sh_areq7_rest_routes_accept_a_handle`.

### SH-AREQ8: A session can be renamed `[status:approved]`

Approved by the operator, 2026-11-30.

`ah session rename <SESSION_ID> <NAME>` and `PATCH /api/v1/sessions/{id}`
with `name` change a live session's name under the rules of SH-AREQ2 and
SH-AREQ5. The old name is kept in the record's history. The fleet's launcher renames its
session when its tmux window is renamed.

_Observed by:_ `sh_areq8_rename_moves_the_handle`.

### SH-AREQ9: A responsibility names the session that holds it `[status:proposed]`

A **responsibility** is a slug (SH-AREQ2's grammar, without `@`) that the
operator binds to a handle on the hub, such as `main-manager` bound to
`m4:main-manager`. The binding is to the handle, not to a session id, so it
follows the handle to each session that takes it over (SH-AREQ5): a manager
relaunched in the same window with `--replace` is still the holder, and
nobody rebinds anything.

- The binding is made with `ah session responsibility bind <LABEL> <HANDLE>`
  and removed with `ah session responsibility unbind <LABEL>`, by the hub's
  operator (a tenant administrator on a multi-tenant server). It can also be
  declared in the hub's configuration, under
  `[session-directory.responsibilities]` (`main-manager = "m4:main-manager"`).
  Bindings are per tenant.
- **One handle per label.** A label is bound to at most one handle in a
  tenant, so it names at most one live session. A rota, or a pool of holders
  among which one is chosen, is out of scope.
- **Resolution.** `responsibility:<LABEL>` is accepted wherever SH-AREQ7
  accepts a session reference (its step 2), and
  `GET /api/v1/sessions/resolve?ref=responsibility:<LABEL>` answers the
  session that holds the bound handle now. A label with no binding answers
  `404`. A bound handle with no live holder answers `410` with the last
  holder's id and handle (the exception SH-AREQ7 states).
- **The prefix is reserved.** `responsibility` is never a qualifier: a
  workspace, project or organization slug `responsibility` is refused when it
  is created, and a device whose folded name is `responsibility` gets the
  qualifier `host-responsibility`. So `responsibility:<LABEL>` is never read
  as a full handle (SH-AREQ7 step 3).
- **One label, several sources.**
  [Cross-Agent-Messaging.md](Cross-Agent-Messaging.md#the-recipient-directory-and-addressing)
  lists four sources for `by_responsibility { label }`: a Delegated Agent's
  `purpose`, a Scheduled-Task's owner role, `org.toml` for people, and an
  explicit directory entry. This binding is the explicit directory entry.
  When the same label is found in more than one source, resolution answers
  `409` with every candidate (its source, and the session's handle and id or
  the person), as SH-AREQ7 does for an ambiguous handle, and resolves nothing.
  `responsibility:<LABEL>` names a session or nothing: a label that resolves
  only to a person answers `422` ("names a person, not a session"). A kind
  that only a session may receive is refused for it (Agent-Notification-Channel.md
  § 4).
- **The bare label.** `ah agent command message <LABEL>` (Cross-Agent-Messaging)
  keeps its descriptor rules: a bare label is `by_responsibility`, resolved
  across all four sources, and may reach a person. `responsibility:<LABEL>`
  there resolves the same way, then refuses a person as above. Elsewhere,
  only the prefixed form is a session reference; a bare word is resolved by
  the other steps of SH-AREQ7.
- **Display.** `ah session show` prints `Responsible for: <LABEL>, ...` on
  the holder, `ah session responsibility list` prints every binding with its
  handle and its live holder (SH-AREQ10), and the REST `Session` carries
  `responsibilities: [<LABEL>]`.

_Why:_ the operator, 2026-11-17, on delivering alerts to the home fleet's main
manager: "The notification system intended for reaching agents in the
`ah agent notifications` mechanism. It needs to know that a particular session is
the main manager". A handle is a name the window happens to have. A producer
that reaches "the main manager" by a hard-coded handle breaks silently when
the manager moves to another window or host. The binding says which session
it is, in one place the operator controls.
_Observed by:_ `sh_areq9_binding_follows_the_handle_to_its_replacement`,
`sh_areq9_unbound_label_is_404_and_ended_holder_is_410`,
`sh_areq9_prefix_is_never_a_qualifier`,
`sh_areq9_label_in_two_sources_is_409_with_candidates`,
`sh_areq9_label_naming_a_person_is_not_a_session`,
`sh_areq9_show_and_list_print_responsibilities`.

### SH-AREQ10: A binding without a live holder says so `[status:proposed]`

`ah session responsibility list` (and the REST binding listing) shows, for
each binding, its live holder, or `no live holder` with what the hub knows:
the last holder's handle and id, the time it ended, and that no newer session
has registered with the handle since. It never shows an ended holder as the
holder.

Registering the holder is not this requirement's: AD-AREQ6 already requires a
daemon to register every live session with the hub, and a holder that is
missing is a defect in that rule
(`issues/2026-11-14-hub-session-list-omits-ah-lite-sessions-running-on-some-enrolled-hosts.org`).
The hub cannot know why a daemon that never reached it did not register; it
reports only what it has.

_Why:_ on 2026-11-18 the hub's only record named `m4:main-manager` had ended
on 2026-11-17 at 15:07Z (`agent exited with status 129 (SIGHUP)`), while the
main manager kept running in that window on `m4` and was absent from all
6047 sessions the hub listed. A producer addressing the responsibility would
otherwise get no answer it could act on, and the operator nothing to look at.
_Observed by:_ `sh_areq10_binding_without_a_live_holder_names_the_last_one`.

## Interfaces

### CLI

```text
ah session new / ah <agent> ...
  --name <NAME>               The session's name, unique in its scope (SH-AREQ2)
  --replace                   Take the name over from the live session holding it

ah session rename <SESSION_ID> <NAME>

DESCRIPTION: Rename a live session

ah session list --handle <HANDLE>      Sessions shown with a handle (or a name, in any scope)
ah session list --manager <MANAGER>    Sessions whose name ends in @<MANAGER>

ah session responsibility bind <LABEL> <HANDLE>    Bind a responsibility to a handle (SH-AREQ9)
ah session responsibility unbind <LABEL>
ah session responsibility list                     Bindings and their live holders, or the last one (SH-AREQ10)
```

For the home fleet the operator binds `main-manager` to the main manager's
handle (`m4:main-manager` today), and the main manager's window runs
`ah <agent> --name main-manager --replace`, so each relaunch
takes the handle and with it the responsibility.

The fleet's launcher passes the tmux window name, normalized to SH-AREQ2, as
`--name`, and no longer derives `--description` from the session's alias or
tmux window name. A campaign launch passes
`--name=<window>@<manager>` in place of `--description`. The manager guide in `~/dotfiles/docs/main-manager.md`
names the handle as the identifier to quote.

### Changes to other specs

- **WebUI-Terminal-Links.md, TLINK-AREQ1 and TLINK-AREQ2:** a session name
  is the handle, not the description. Resolution goes through the hub
  (SH-AREQ7).
- **Auto-Daemonization.md, AD-AREQ6:** the registration carries the handle.
  The description remains the disclosed label.
- **CLI/session.md:** `--name`, `rename`, the `NAME` column, and the
  resolution order of SH-AREQ7.
- **Persistent-Agents.md, CLI/session.md § Planned aliases:** an alias is the
  handle written in short. `--alias` becomes `--name` (D1).
- **Cross-Agent-Messaging.md, § The Recipient Directory and Addressing:**
  `by_responsibility { label }` resolves an operator's binding (SH-AREQ9).
- **Notification-Routing.md and Agent-Notification-Channel.md:** a
  notification is addressed to `responsibility:<LABEL>`, and the
  `alerts.digest` kind is admitted only for such a recipient
  (Notification-Routing.md § Publish from outside the substrate,
  ANC-AREQ3).

## Implementation status

- **Where handles are stored.** Only SQLite stores claim handles: the
  daemons and the single-user hubs of home fleets. A PostgreSQL store,
  hosted or single-user, has the `session_handles` table but leaves it
  empty until milestone M7 converges the table into the hosted plane's
  tenant posture. Until then its sessions show no handle, and SH-AREQ1 does
  not hold for them.
- **The host qualifier.** A `host` qualifier is the device name, folded to
  lowercase with every character a qualifier cannot hold replaced by `-`.
  Host names compare case-insensitively
  ([RFC 4343](https://www.rfc-editor.org/rfc/rfc4343)). The device name is
  `AH_DEVICE_NAME` when set, else the host name, read by the process that
  writes the session's row, which is the same rule AD-AREQ6 uses. A machine
  whose CLI and daemon see different `AH_DEVICE_NAME` values therefore puts
  its sessions in two scopes. Keep the variable the same for both, or unset.
- **Rewritten rows.** A session's row is written many times, so its name is
  decided by its binding history, not by the write. A row with no binding
  claims one. A requested name replaces an earlier generated one when the
  name is free. Nothing else changes a handle, so a superseded session's
  later writes never take its name back. A generated name is never one that
  has been bound before in its scope, so a name someone quoted keeps naming
  the session it named.
- **Launches that record no session.** `--name` names the session's row,
  so a launch that writes no row drops it, as it drops `--description`.
  Examples are `--no-record` with no recorder holding a row, and `ah code`
  or `ah acp client` outside a recorder.
- **Renames across servers.** `ah session rename` renames the session on the
  server the CLI addresses, normally the daemon of the session's machine. The
  daemon's registration carries the session's name, and a registration whose
  name differs from the one the session holds on a server moves the handle
  there under SH-AREQ8's rules: when no live session of the scope holds the
  name. Otherwise the server keeps the name it gave, and its answer says so.
  A superseded session's registration never takes a name back. A session
  adopts a server's name at most once and never after a rename (SH-AREQ3), so
  a server that kept its name does not undo the rename on the daemon.
- **Launches through `--server`.** The CLI refuses `--name` together with
  `--server` until milestone M5 carries the name in the task request,
  instead of dropping the name silently.

## Decisions

The `agent-upgrades` manager decided these on 2026-11-06, under the
operator's request R32. Each takes the implementing agent's recommendation
("answers to Q1-Q4 (your recommendations, all yes)"). The operator may
revisit D4.

- **D1. The handle replaces the planned `--alias`, in Persistent-Agents.md
  too.** "--name replaces the planned --alias, including
  Persistent-Agents.md." `@NAME` is the handle written short. A persistent
  agent's alias re-pointing becomes the handle moving to its replacement
  (SH-AREQ5), so one naming concept serves both.
- **D2. Every unnamed session gets a generated name, in every scope.**
  "every unnamed session gets a generated slug, in every scope."
  (SH-AREQ3.)
- **D3. Names are lowercase with at most one inner `@`.** "the slug grammar
  is lowercase with one inner @." (SH-AREQ2.)
- **D4. `@<manager>` is part of the name.** "@manager stays in the name (it
  keeps handles unique across managers on one host)." It is also what the
  window is called and what agents quote. Re-parenting a session renames it
  (SH-AREQ8).
