# Session Routing: Which Server Gets a Session

<!-- cspell:ignore omnibox -->

> **Status:** ☐ Planned. Operator decision of 2026-11-04. Implementation plan:
> [2026-11-04-Session-Routing.milestones.org](../milestones/2026-11-04-Session-Routing.milestones.org).
> It replaces "each upstream server this machine is connected to" in
> [Auto-Daemonization.md](Auto-Daemonization.md) AD-AREQ1 and AD-AREQ5.

## Scope

A machine's daemon may be connected to several servers ([Configuration.md](Configuration.md)
`[servers.<name>]`). This specification says which of them receives a session
that starts on the machine, who decides, and what the machine shows of the
others. How a session reaches the server it is routed to (registration,
upload, the reverse stream) stays
[Auto-Daemonization.md](Auto-Daemonization.md)'s.

## Authoritative requirements

Decided by the operator on 2026-11-04, verbatim: "Servers typically contribute
workspaces. The automated machinery tries to figure out which team/workspace
the user is trying to interact with and this is the server that gets the
session. This may need to have a very small routing agent in front of the
workspace manager agents when multiple servers are used. The router agent
sees the opening prompt and its only job is to select the server. Then the
prompt is sent verbatim to the server." And: "The local daemon uploads
sessions to specific servers. It doesn't broadcast them to all servers. It
pulls sessions from all servers to present aggregate stats locally."

### SR-AREQ1: A session goes to the server of the workspace it belongs to

☐ Planned.

A session that starts on this machine is uploaded to one server: the one
that contributes the workspace or team the user is working with. It is not
sent to the other connected servers.

- _Rationale:_ a server is where a team's workspaces live; a session belongs
  with its workspace, and broadcasting it gives every other server work it
  has no use for.
- _Observed:_ with two connected servers, a session started in a workspace
  enrolled with one of them is registered with that one only.

### SR-AREQ2: With several servers, a small routing agent selects the server

☐ Planned.

When the machine is connected to more than one server, a small routing agent
can read the session's opening prompt and select the server. Selecting is its
only job. The prompt is then sent verbatim to the server.

- _Rationale:_ the user states the work in the prompt; a person should not
  have to name a server for every session.
- _Observed:_ two prompts that name two different teams' work, typed with
  the same launch command, are routed to the two teams' servers, and each
  session's first prompt equals what was typed.

### SR-AREQ3: The machine shows the sessions of every server

⚠ Partial: the daemon already pulls each connected server's sessions
(`GetRemoteSessions`); listing them together with its own is planned
(FOBS-M5 of the Fleet Observability plan).

The daemon pulls the sessions of every connected server and presents them
together with its own, so `ah sessions` (and the GUI and TUI that read the
same list) shows every session the user can see, whichever server holds it.

- _Rationale:_ routing sends each session to one place; seeing them all
  stays one command ([Fleet-Observability.md](Fleet-Observability.md)
  FOBS-AREQ6).
- _Observed:_ a session routed to server A is listed on a machine whose
  daemon is connected to A and B, with A named as where it is.

## Design

### Choosing the server

Serves SR-AREQ1 and SR-AREQ2. This order is this spec's design, proposed for
review; the requirements above are the operator's. The daemon decides once,
when the session's opening prompt is known; the first rule that applies
decides:

1. **An explicit choice.** A launch that names a server goes there (the
   launch option is an open question below).
2. **One server.** A machine connected to one server routes every session to
   it.
3. **The workspace.** The launch's working directory is in a workspace
   ([Workspaces.md](Workspaces.md)) enrolled with a server in this machine's
   catalog (`.ah-workspace` identity, accepted by that server): that server.
   The working directory is read on this machine and never sent anywhere
   (AD-AREQ6).
4. **The routing agent**, with the opening prompt and the list of candidate
   servers, each described by what it contributes (how is an open question
   below). It answers one server, or that it cannot tell.
5. **Nobody can tell.** An interactive launch asks the user to choose; a
   non-interactive one stays on this machine only, and the daemon reports it
   as not routed (proposed).

The routing agent runs on this machine, on the cheapest tier the operator
configures ([Task-Orchestration-SDK.md](Task-Orchestration-SDK.md) tiers),
and sees only the opening prompt and the candidates. It is a one-shot
selection, not a session of its own, and is not recorded as one.

### Before and after routing

Serves SR-AREQ1.

- A session is recorded locally from its first event. Until it is routed it
  is owed to no server; once routed, its registration and every event
  recorded so far go to the chosen server, as for a session created while
  its server was unreachable (AD-AREQ2).
- A server added to the catalog later is not sent sessions already routed
  elsewhere.
- The route is part of the session's local record and is shown by
  `ah sessions show` (`Routed: <server> (<rule>)`).

### Events

Serves SR-AREQ1 and SR-AREQ2. Key events in the conventions of
[Fleet-Observability.md](Fleet-Observability.md) § 3.1:

| Event                  | Level | Fields                                                                                    | When                                        |
| ---------------------- | ----- | ----------------------------------------------------------------------------------------- | ------------------------------------------- |
| `session_routed`       | INFO  | `session_id`, `server`, `rule` (`explicit`, `only_server`, `workspace`, `router`, `user`) | A session is routed.                        |
| `session_route_failed` | WARN  | `session_id`, `reason` (`no_server`, `router_undecided`, `router_failed`), `candidates`   | Nobody could tell; the session stays local. |

The routing agent's prompt and answer are never logged (the prompt is the
user's free text).

## Relation to the CodeTracer composer

CodeTracer specifies a routing agent of the same shape for its omnibox
(`codetracer-pm` `spec/DeepReview/Agentic-Coding-Integration.md` ACI-AREQ3 and
§ 8.1): it enriches an instruction with a short description of what is on
screen, picks one of three local targets (a UI-action agent, the window's
active session, or Agent Harbor's manager agent), cites on-screen context only
when relevant, and shows its decision so the operator can redirect it. When
it hands work to Agent Harbor's manager agent, server selection is this
specification's.

## Open questions

**Decision Needed:** How does a server describe what it contributes to the
routing agent? Options: (a) the server reports its teams and workspaces
(names and one-line descriptions) to each connected daemon on connect;
(b) the catalog entry carries an operator-written description; (c) both,
the catalog's overriding.

**Decision Needed:** A launch with no opening prompt (an interactive
`ah claude` started empty). Options: (a) route on the first prompt the
user types; (b) route by rules 1-3 only, and stay local when they do not
decide.

**Decision Needed:** Does Agent Harbor's routing agent, like CodeTracer's,
show its choice and let the user redirect it before the upload starts, and
may a routed session be moved to another server later?

**Decision Needed:** May the routing agent's own input include context
beyond the opening prompt (the launch's repository, or what is on screen,
as CodeTracer's does) to choose better? The forwarded prompt stays verbatim
either way.

**Decision Needed:** How does a launch name its server explicitly (rule 1)?
Options: (a) a `--server <NAME>` option on the launchers and `ah sessions
new`, naming a catalog entry; (b) reuse `--remote-server <URL>` of

> `ah task`; (c) no explicit choice, only rules 2 to 5.
