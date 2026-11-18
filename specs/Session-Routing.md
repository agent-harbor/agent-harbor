# Session Routing: Which Hub Gets a Session

<!-- cspell:ignore omnibox -->

> **Status:** ☐ Planned. Operator decisions of 2026-11-04. Implementation plan:
> [2026-11-04-Session-Routing.milestones.org](../milestones/2026-11-04-Session-Routing.milestones.org).
> It replaces "each upstream server this machine is connected to" in
> [Auto-Daemonization.md](Auto-Daemonization.md) AD-AREQ1 and AD-AREQ5.
>
> **Terms.** A **hub** is a central Agent Harbor server that machines connect
> to; this machine's own process is its **daemon**
> ([Fleet-Observability.md](Fleet-Observability.md) FOBS-AREQ16). The
> operator's words below say "server" for a hub.

## Scope

A machine's daemon may be connected to several hubs (the catalog,
[Configuration.md](Configuration.md) `[hubs.<name>]`). This specification
says which of them receives a session that starts on the machine, who decides,
and what the machine shows of the others. How a session reaches the hub it is
routed to (registration, upload, the reverse stream) stays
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

### SR-AREQ1: A session goes to the hub of the workspace it belongs to

☐ Planned.

A session that starts on this machine is uploaded to one hub: the one that
contributes the workspace or team the user is working with. It is not sent to
the other connected hubs.

- _Rationale:_ a hub is where a team's workspaces live; a session belongs
  with its workspace, and broadcasting it gives every other hub work it has no
  use for.
- _Observed:_ with two connected hubs, a session started in a workspace
  enrolled with one of them is registered with that one only.

### SR-AREQ2: With several hubs, a small routing agent can select the hub

☐ Planned.

When the machine is connected to more than one hub, a small routing agent can
read a session's opening prompt and select the hub. Selecting is its only
job. The prompt is then sent verbatim to the hub.

Operator decision, 2026-11-04: a direct launcher (`ah claude` and the other
[`ah <agent>`](CLI/direct-launchers.md) commands) launches the third-party
agent directly and does none of this "manager" machinery unless it is
launched with a manager role. The routing agent serves the composers that
hand work to a manager: the GUI and TUI launchers, the CodeTracer omnibox,
and launches with a manager role.

- _Rationale:_ the user states the work in the prompt; a person should not
  have to name a hub for every session, while a direct launch stays as direct
  as its name says.
- _Observed:_ two prompts that name two different teams' work, sent from the
  same composer, are routed to the two teams' hubs, and each session's first
  prompt equals what was typed.

### SR-AREQ3: The machine shows the sessions of every hub

⚠ Partial: the daemon already pulls each connected hub's sessions
(`GetRemoteSessions`); listing them together with its own is planned (FOBS-M5
of the Fleet Observability plan).

The daemon pulls the sessions of every connected hub and presents them
together with its own, so `ah sessions` (and the GUI and TUI that read the
same list) shows every session the user can see, whichever hub holds it.

- _Rationale:_ routing sends each session to one place; seeing them all
  stays one command ([Fleet-Observability.md](Fleet-Observability.md)
  FOBS-AREQ6).
- _Observed:_ a session routed to hub A is listed on a machine whose daemon
  is connected to A and B, with A named as where it is.

### SR-AREQ4: The route is shown, and a session can move

☐ Planned. Operator decision, 2026-11-04: show the choice, and allow moving
at any time.

The hub a session was routed to, and why, is shown wherever the session is.
The user can move a session to another connected hub at any time; the hub it
moves to receives the whole recording, and the hub it leaves is told the
session moved.

- _Rationale:_ an automatic choice must be visible and correctable.
- _Observed:_ `ah sessions show` names the hub and the rule; after a move,
  the new hub holds every record and the old one lists the session as moved.

### SR-AREQ5: A secondary hub also receives a session's recording

☐ Proposed 2026-11-13; waits for the operator's approval; its placement was decided on 2026-11-18
(HA-Q3 in [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md#open-questions)): the
secondary hub runs on macbook-2009 under the bounded design of
[Remote-LLM-Proxy-Launch.md § The standby host](Remote-LLM-Proxy-Launch.md#the-standby-host-macbook-2009). Operator request,
2026-11-13: "Since our federated hub design allows for sessions to be
synchronized with eventual consistency (right?), we can potentially also
introduce a fallback hub logic for the session recording aspects as well."

A machine can name a hub as the **secondary** of another. The daemon uploads
each session routed to the primary hub to the secondary as well, and the two
uploads are independent (AD-AREQ5): the secondary being down delays nothing,
and with the primary down the recording still reaches the secondary while the
daemon owes the primary. This is the one stated exception to SR-AREQ1's "not
sent to the other connected hubs".

- _The premise, checked._ The federated design does **not** replicate
  sessions between hubs: federation is search and fan-out query
  ([Federated-Session-Search.md](Federated-Session-Search.md)), and
  cross-region active-active operation is a non-goal
  ([Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md)
  § Non-goals). No hub-to-hub sync is specified or built. What gives two hubs
  the same recording is that the machine's daemon uploads to both, each hub
  being the sole recipient from a single writer, which is eventual
  consistency without a replication protocol, and exactly as strong as the
  daemon's own buffering (AD-AREQ2 to AD-AREQ4).
- _Rationale:_ a hub outage must not lose or hide recordings, and nothing new
  has to be kept consistent between the hubs.
- _Observed:_ two real hubs, the primary killed while a session runs: the
  secondary holds the recording as it grows; the primary restarted later
  receives what it owed; both recordings equal the local one.

**Limits, stated so they are not mistaken for gaps.** The secondary holds the
recording and the trimmed metadata the daemon sends
([Auto-Daemonization.md](Auto-Daemonization.md) AD-AREQ6); live attach, diffs,
files and logs go through the origin machine's channel and answer
`503 origin_unreachable` when it is down, on either hub. The local copy is
kept until _both_ hubs acknowledge it. A session that began before the
secondary was named is copied by `ah sessions copy <ID> --hub <NAME>`, the
move of SR-AREQ4 without the "moved" mark on the source hub.

**Implementation note.** The daemon today registers each session with every
connected hub (`crates/ah-server/src/direct_upstream.rs`), tested by
`sessions_reach_every_hub_across_outages_and_restarts`
(`crates/ah-cli/tests/direct_sessions_reach_hub_m20.rs`), while AD-AREQ1 to
AD-AREQ5 are still marked not met. SR-M2 narrows that to the routed hub. The
secondary must land with SR-M2, so the narrowing keeps the one copy this
requirement wants and the test above becomes the secondary's scenario.

## Design

### Choosing the hub

Serves SR-AREQ1 and SR-AREQ2. The order of the rules is this spec's design;
the requirements above are the operator's. The daemon decides once, when the
session starts (for a composer, when its opening prompt is known); the first
rule that applies decides:

1. **An explicit choice.** A launch with `--hub <NAME>` (a catalog entry)
   goes there. Operator decision, 2026-11-04: the target option is `--hub`
   everywhere.
2. **One hub.** A machine connected to one hub routes every session to it.
3. **The workspace.** The launch's working directory is in a workspace
   ([Workspaces.md](Workspaces.md)) enrolled with a hub in this machine's
   catalog (`.ah-workspace` identity, accepted by that hub): that hub. The
   working directory is read on this machine and never sent anywhere
   (AD-AREQ6).
4. **The routing agent**, for a composer or a manager-role launch only: it
   gets the opening prompt and the candidate hubs, each with the teams and
   workspaces it contributes as the hub reported them (below). It answers one
   hub, or that it cannot tell.
5. **Nobody can tell.** A composer asks the user to choose. A direct launch,
   or a non-interactive one, stays on this machine only, and the daemon
   reports it as not routed (proposed).

The routing agent runs on this machine, on the cheapest tier the operator
configures ([Task-Orchestration-SDK.md](Task-Orchestration-SDK.md) tiers),
as a one-shot selection, not a session of its own. What context besides the
opening prompt it is given is each composer's: there is no general rule
(operator decision, 2026-11-04). The CodeTracer omnibox, for one, adds a short
description of what is on screen. Whatever it is given, the prompt that
reaches the hub and the session's agent is the one the user typed.

### What a hub contributes

Serves SR-AREQ2. Operator decision, 2026-11-04: each hub reports it. When a
daemon connects, the hub answers with the teams and workspaces the
connecting user can reach on it: each one's name and one-line description.
The daemon keeps the latest answer per hub and gives it to the routing agent.
Nothing is configured per machine.

### Showing and moving a route

Serves SR-AREQ4.

- The route is part of the session's local record: `ah sessions show` prints
  `Routed: <hub> (<rule>)`, and a composer shows its choice when it sends the
  prompt.
- `ah sessions move <ID> --hub <NAME>` moves a session (the command name is
  this spec's proposal). The daemon registers the session with the new hub
  and uploads every record from the first, as for a session created while its
  hub was unreachable (AD-AREQ2); it then tells the old hub the session moved,
  which keeps its copy marked moved and accepts no more uploads for it.

### Before and after routing

Serves SR-AREQ1.

- A session is recorded locally from its first event. Until it is routed it
  is owed to no hub; once routed, its registration and every event recorded
  so far go to the chosen hub (AD-AREQ2).
- A hub added to the catalog later is not sent sessions already routed
  elsewhere.

### Events

Serves SR-AREQ1, SR-AREQ2 and SR-AREQ4. Key events in the conventions of
[Fleet-Observability.md](Fleet-Observability.md) § 3.1:

| Event                  | Level | Fields                                                                               | When                                        |
| ---------------------- | ----- | ------------------------------------------------------------------------------------ | ------------------------------------------- |
| `session_routed`       | INFO  | `session_id`, `hub`, `rule` (`explicit`, `only_hub`, `workspace`, `router`, `user`)  | A session is routed.                        |
| `session_route_failed` | WARN  | `session_id`, `reason` (`no_hub`, `router_undecided`, `router_failed`), `candidates` | Nobody could tell; the session stays local. |
| `session_moved`        | INFO  | `session_id`, `hub`, `previous_hub`                                                  | A session is moved to another hub.          |

The routing agent's input and answer are never logged (the prompt is the
user's free text).

## Relation to the CodeTracer composer

CodeTracer specifies a routing agent of the same shape for its omnibox
(`codetracer-pm` `spec/DeepReview/Agentic-Coding-Integration.md` ACI-AREQ3 and
§ 8.1): it enriches an instruction with a short description of what is on
screen, picks one of three local targets (a UI-action agent, the window's
active session, or Agent Harbor's manager agent), cites on-screen context only
when relevant, and shows its decision so the operator can redirect it. When
it hands work to Agent Harbor's manager agent, hub selection is this
specification's.
