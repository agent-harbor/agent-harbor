---
title: Live Upgrades — Upgrading Agent Harbor and Third-Party Agents Without Interrupting Sessions
status: Approved by the operator (2026-11-03)
last_updated: 2026-11-03
---

<!-- cspell:words AUTOSPAWN ptmx setsid subreaper respawn reattach checkpointed ahlite agnostically TEMPFAIL -->

# Live Upgrades

> **Status:** Approved by the operator on 2026-11-03, together with the
> decisions of the same day: LU-AREQ1 to LU-AREQ10, and OD-1 to OD-20 in
> [§ Decisions](#decisions). The milestones are in
> `milestones/Live-Upgrades.milestones.org`.
>
> LU-AREQ12 to LU-AREQ17 and § Canary Rollout (added 2026-11-18) record the
> operator's decision of that day, that new pins reach a canary first, and
> the operator's answers of the same day: the parameters this spec
> recommended (rings, order, soak, gate, pin files) are decided, the
> operator adopting the recommendation; the fleet-stable rule (LU-AREQ16) is
> the operator's own; the user-fleet rings (LU-AREQ17) are decided in
> principle, with their details ☐ Proposed (agent-upgrades /
> pin-canary-spec, not the operator).
>
> | Component                                                                 | Status                                                                                                                                                                                       |
> | ------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
> | Daemon hot hand-over (`ah server activate-installed-version`)             | ✓ signal-based hand-over ([Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md#current-implementation-signal-based-hand-over)); ⚠ the next launch replaced the successor until LU-M1 (§ Defects) |
> | Sessions surviving a daemon restart                                       | ⚠ the agents survive and reconnect, but a non-hand-over restart marks them `stopped` (§ Defects)                                                                                            |
> | Viewer restart without ending the session                                 | ⚠ only for `ah <agent> --detach` + `ah session attach`; the default `ah <agent>` launch hosts the agent PTY in the viewer process                                                           |
> | Viewer upgrade in the same pane with an "upgrading" placeholder           | ☐ LU-M4                                                                                                                                                                                      |
> | Windows (runner, viewer host, agent upgrades)                             | ☐ LU-W1 to LU-W3                                                                                                                                                                             |
> | Agent upgrade policies and safe-checkpoint restart                        | ☐ LU-M5, LU-M6                                                                                                                                                                               |
> | `ah upgrade` (status, apply, per agent) and the fleet procedure           | ☐ LU-M7                                                                                                                                                                                      |
> | Canary rollout of pins, hub/client compatibility (LU-AREQ12 to LU-AREQ17) | ☐ decided 2026-11-18, not implemented; LU-M9 to LU-M16                                                                                                                                       |

## Summary

An Agent Harbor installation must be upgradable while agents work. Upgrades
reach a running installation in four layers, and each layer has its own path:

| Layer                                                     | Long-lived?                 | How it is upgraded                                                                                                                           |
| --------------------------------------------------------- | --------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| Per-user daemon (REST, WebUI, control, hub connection)    | no                          | hot hand-over to a successor ([Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md)), runners reconnect; on macOS in place (§ Daemon replacement) |
| Viewer TUI (`ah session attach`, the pane you look at)    | no                          | re-executed in place, in the same pane, behind an "upgrading" placeholder                                                                    |
| Session runner (the recorder that owns the agent PTY)     | **yes — the only survivor** | replaced together with the agent at a safe checkpoint                                                                                        |
| Third-party agent (claude, codex, agy, grok, opencode, …) | yes, inside the runner      | stopped at a safe checkpoint and resumed with the new executable, by policy                                                                  |

The design rule is the operator's: the process that must stay alive has as
few duties as possible, and talks to everything else through stable,
versioned protocols with hand-off. Everything above the runner can be
restarted at any time; the runner and the agent are replaced only at a point
where the agent's conversation can be resumed without loss.

## Related Specs

- [Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md): the daemon hand-over, the
  runner manifest, runner registration and frame sequencing. This spec does
  not repeat them; it adds the viewer and agent layers and the process model
  that makes them possible.
- [Daemon-Hot-Upgrade-Integration-Test-Design.md](Daemon-Hot-Upgrade-Integration-Test-Design.md):
  production-like upgrade tests. § Tests below extends it.
- [Packaging.md](Packaging.md#packaged-component-upgrade-stance): payload
  layout, activation store, live references.
- [Auto-Daemonization.md](Auto-Daemonization.md): daemon discovery, spawn and
  version policy.
- [CLI/session.md](CLI/session.md#ah-session-attach): `ah session attach`, the
  viewer every interactive launch uses.
- [3rd-Party-Agents/](3rd-Party-Agents/README.md): per-agent resume and
  idle signals (§ Safe Checkpoints).
- [Agent-Anti-Halting.md](Agent-Anti-Halting.md): the takeover socket, which
  moves _tool commands_ (not the agent PTY) between processes.

## Authoritative Requirements

Decided by the operator on 2026-11-03 (direction relayed by the fleet manager
`agent-upgrades`).

### LU-AREQ1: Minimal survivors

The only per-session process that must stay alive across an upgrade is the
session runner. It has as few duties as possible. The viewer TUI, the daemon,
the hub connection and, where possible, the proxy relay can be restarted or
upgraded while the session runs, and the runner reaches them through stable,
versioned protocols that include the hand-off.
_Rationale:_ the fewer duties the survivor has, the less of the system is
frozen at the version a session started with.
_Observed by:_ every component but the runner restarts, with the session
listed `running` throughout and no lost or duplicated events (§ Tests).

### LU-AREQ2: Viewer restarts never disrupt a session

A viewer exit, crash, multiplexer pane loss or upgrade never ends the
session. Under a multiplexer (tmux, zellij, screen, … and Agent Harbor's
native multiplexer), the upgraded viewer restarts **in the same pane or
window it ran in**, and an "upgrading" placeholder screen holds the pane
during the restart, so the layout never rearranges. The restarted viewer
shows the full screen state, cursor included, and takes input.
_Rationale:_ operator decision (3), 2026-11-03.
_Observed by:_ the pane id, its geometry and the window layout are unchanged
across a viewer upgrade; the first frame after the placeholder equals the
runner's screen; the agent's PID is unchanged.

### LU-AREQ3: Agent upgrades are governed by configuration

Which sessions move to a newly installed third-party agent executable is set
by configuration, with at least two policies:

- **`new-sessions`** — only sessions started after the install use the new
  executable; running sessions keep theirs until they end.
- **`eager`** — each running session is upgraded at its next safe
  checkpoint: the agent is stopped there and its conversation is resumed with
  the new executable.

_Rationale:_ operator decision (1), 2026-11-03.
_Observed by:_ with `new-sessions`, a running session's agent PID and
executable survive the install; with `eager`, the agent is restarted only at
a safe checkpoint and resumes the same conversation (§ Tests).

### LU-AREQ4: A manual "upgrade now"

An operator (or a manager agent on the operator's behalf) can upgrade a
session, or every session, now, whatever the policy says.
_Rationale:_ operator decision (2), 2026-11-03.
_Observed by:_ `ah upgrade <agent>…` (§ CLI) upgrades the sessions of the
named agents whatever their policy: with `--asap` (the default) at each
session's next safe checkpoint, with `--now` at once ([OD-13](#od-13-what-upgrade-now-waits-for)).

### LU-AREQ5: Sessions of `ah <agent>` in a tmux pane upgrade smoothly

Sessions launched as `ah <agent>` in a tmux pane
upgrade through every layer of the table above. The fleet runs no other
launch shape, so this is the shape every test in § Tests uses first.
_Rationale:_ operator direction, 2026-11-03: "architecturally nothing
prevents [the pane's launcher] and the `ah <agent>` under it from upgrading
smoothly".
_Observed by:_ the fleet test plan (§ Fleet Test Plan) on a real pin rollout.

### LU-AREQ6: One documented fleet procedure per pin rollout

After `home-switch` installs a new pin, one documented command (or the
switch itself) brings every running session on the host to the state the
policy asks for, and reports what it did to each.
_Rationale:_ operator direction (d), 2026-11-03.
_Observed by:_ § Fleet Procedure, run on every pin rollout.

### LU-AREQ7: The daemon upgrade loses nothing

A daemon upgrade with sessions running keeps every session running and
controllable (input, resize, stop, attach) and loses or duplicates no event.
This is [Daemon-Hot-Upgrades.md § Goals](Daemon-Hot-Upgrades.md#goals),
restated here because every other layer relies on it.

It holds across builds: a recorder of an older build keeps running through
the hand-over (and, under `new-sessions`, for days), so the successor must
decode every event an older runner sends. The wire types a runner sends the
daemon (`SessionEventSeq` and the `SessionEvent` union inside it) change only
by appending, never by changing an existing variant or field layout, and
each is pinned by golden bytes from the oldest build a fleet may still run.
_Observed 2026-11-04 on gpu-server-001:_ after a hand-over to a build with a
changed layout, the successor logged `Failed to decode inner SessionEvent
from SessionEventSeq ... OffsetSkipsVariableBytes(13)` for an older
recorder's session, and those events were lost.

Compatibility spans one fleet pin in both directions, because a failed
hand-over hands the daemon back to the previous pin's build while the new
pin's runners keep recording:

- **Wire.** A build of pin N+1 decodes every event a build of pin N writes,
  and writes every event pin N knows in the bytes pin N wrote. A new field is
  a new variant appended to the union, emitted after the event it refines
  ([Session-Events.md § Wire compatibility of the SSZ union](Session-Events.md#wire-compatibility-of-the-ssz-union)).
  The golden bytes cover every variant: `session_event_wire_golden.rs` holds
  the bytes of every pin build for one sample of each, checks both
  directions, and is extended (never edited) from each pin's own commit when
  that pin is cut.
- **Database.** A build of pin N opens a database that pin N+1's build
  migrated: the extra migrations are all newer than its own, so the store is
  class `ahead` ([Local-State-Classes.md § Classes](Local-State-Classes.md#classes))
  and opens read-write with nothing applied. A pin's migrations are therefore
  backward compatible with the previous pin's build (new tables, new nullable
  or defaulted columns; no drops, renames or rewrites of what the previous
  build reads). No down migration runs on a rollback; the previous build uses
  the database as the newer one left it.
- **Builds before this rule.** Pin 11 (efe2c0ec9c0) and earlier refuse a
  migration they do not know. A hand-over from such a build to one that adds a
  migration cannot be rolled back until the fleet runs a build that classifies
  `ahead`; see § Fleet Procedure.
- **Checked per pin.** `just test-pin-compatibility` runs the golden bytes,
  the decoders of older layouts and the `ahead` tests. It is part of cutting
  every pin.

Decided (operator, 2026-11-18, adopting the recommendation):
with canary rings (LU-AREQ12) the span above becomes the hub/client window of
[REST-Service/API.md HCC-AREQ1](REST-Service/API.md#hcc-areq1-a-supported-version-window-in-both-directions),
because a canary ring runs pins the rest of the fleet has not reached yet
(LU-AREQ13): every pin the fleet still runs, until the whole fleet has run a
newer one stable for 3 days (LU-AREQ16).

_Observed 2026-11-06 in pin 12's review:_ candidate 9825f3f6 inserted
`patch_id_sha256` into `SessionGitCommitAttributedEvent`, so commit events
were lost between that build and pin 11 in both directions. It also added
the telemetry-badge migration, after which a rollback to pin 11's daemon
would refuse its own `daemon.sqlite`.

### LU-AREQ8: A safe checkpoint is the end of a turn

A safe checkpoint is the end of a turn with no sub-agents running and no
pending tool executions. Monitors and similar long-lived watchers do not by
themselves block a checkpoint.
_Rationale:_ operator decision, 2026-11-03; watchers are often started with
no clear expectation of a result, and waiting for them could postpone an
upgrade forever.
_Observed by:_ an upgrade waits while a tool call or sub-agent runs, and
proceeds at the turn's end with a watcher running (§ Tests).

### LU-AREQ9: Every restart captures what was running and tells the agent

Before every restart (upgrade, supervisor restart, recovery), Agent Harbor
captures what is running: background shells and their commands, monitors
and watches, scheduled wakeups and crons, open menus, queued prompts, and
what the agent's integration can report. After the resume, a short
machine-generated summary of that capture goes into the first prompt, so the
agent can re-arm or restart what it needs. This applies to the restarts of
[Agent-Session-Supervision.md](Agent-Session-Supervision.md) as well.
_Rationale:_ operator decision, 2026-11-03.
_Observed by:_ the capture event and the summary in the first prompt after a
restart (§ Tests).

### LU-AREQ10: Generic detection, small declared per-agent part

Checkpoint and capture are detected agent-agnostically wherever Agent Harbor
already observes the agent (the LLM proxy's view of the API stream, the
command-trace shim and process tree, the PTY screen). What is specific to
an agent is declared in one place per agent (its spec and its versioned
`RecoveryCapability`) with a version probe and tests per version. A
disagreement between the generic signals and an agent's own report is
logged as an event.
_Rationale:_ operator direction, 2026-11-03.
_Observed by:_ every agent spec has one Live-upgrade declaration; the
discrepancy test (§ Tests).

### LU-AREQ12: A new pin reaches a canary ring first, never every host at once

☐ Not met. Decided by the operator on 2026-11-18:

> Another things it may be wise to adopt is a process with canary deployments
> where new pins don't reach all hosts right away. Admittedly, this may be a
> bit tricky with hub updates that also require client updates and vice versa

A new Agent Harbor pin is deployed to a small canary ring of hosts first. It
reaches the hub and the remaining hosts only after it has been promoted
(LU-AREQ14), and the order in which the hub and the clients move follows the
hub/client compatibility rules
([REST-Service/API.md § Hub/client version compatibility](REST-Service/API.md#hubclient-version-compatibility)).
The rings, the order and the promotion criteria are in § Canary Rollout,
recommended by agent-upgrades and adopted by the operator on 2026-11-18
("Happy to take your recommendation on everything else").

_Rationale:_ on 2026-11-18 pin 22 reached the hub and every host at once; its
hub slowed pin 21's proxy usage posts to about 10 s each, and pin 21's recorder
wrappers on m4 spun reconnecting to the hub's event stream on 6 to 7 cores.
Nothing limited how many hosts saw it before anyone did.
_Observed by:_ the rollout record of every pin shows the canary stage, its
soak and its gate report before any other host received the pin.

### LU-AREQ13: The hub and its clients move in an order the compatibility window allows

☐ Not met. Decided: the operator's "tricky with hub updates that also require
client updates and vice versa", answered by the compatibility decision of the
same message.

No pin requires its hub and its clients to move together. Every pin's hub
serves the previous stable pin's clients, and every pin's clients work
against the previous stable pin's hub (HCC-AREQ1, checked by HCC-AREQ5 before
the pin is cut). A change that cannot meet that is split into an additive pin
that ships first and a later pin that relies on it, in the way a bridge pin
precedes a migration the previous pin cannot open (§ Fleet Procedure, "Cutting
a pin").

The rollback rules follow from the same window: LU-AREQ7's compatibility "one
fleet pin in both directions" becomes, for the daemon, its runners and the
hub's database, the window of HCC-AREQ1, because during a canary rollout the
canary ring runs pins the stable ring has not reached. This widens LU-AREQ7
(operator, 2026-11-18, adopting the recommendation).

_Observed by:_ the matrix of HCC-AREQ5 for every pin; § Canary Rollout's
stages never need two rings to move at once.

### LU-AREQ14: A pin is promoted only on health signals and a soak time

☐ Not met. Decided: canary deployments (LU-AREQ12), and "ah in general should
note have high CPU usage" (the alerts are Fleet-Observability's, owned by
observability-mgr).

A pin moves from one ring to the next only when the hosts already on it have
run it for the soak time with every gate signal healthy (§ Canary Rollout,
"Promotion gate"). The gate is evaluated by a tool, not by reading logs, and
its report is attached to the promotion.

_Observed by:_ a promotion without a passing report is refused (§ Canary
Rollout, "Pin files").

### LU-AREQ15: Any stage of a rollout is undone by one step

☐ Not met. Decided: implied by canary deployments, whose point is that a bad
pin stops at the canary.

Rolling a ring back to the pin it ran before is one change (the ring's pin
file, § Canary Rollout), deployed by the same path as a promotion, and loses
no session (LU-AREQ7 in the window of LU-AREQ13). That includes the hub: a
hub of the previous pin opens the database the new hub migrated, as the
daemon does (`ahead`, [Local-State-Classes.md § Classes](Local-State-Classes.md#classes)),
instead of refusing a database newer than its newest migration as infra's hub
unit does today (dotfiles `docs/agent-harbor-deployment.md` § 7,
`hubSchemaHead`).

_Observed by:_ the canary stage of the Fleet Test Plan rolls one canary host
back and forward again; a hub rollback test on the fleet end-to-end harness.

### LU-AREQ16: Support for an older pin ends only after the whole fleet has run a newer one stable for 3 days

☐ Not met. Decided by the operator on 2026-11-18:

> We can drop the support for internal pins as soon as the entire fleet is
> upgraded and demonstrated to run stable for 3 days.

A pin's clients and server stay inside the window of every later pin
([REST-Service/API.md HCC-AREQ1](REST-Service/API.md#hcc-areq1-a-supported-version-window-in-both-directions))
until every host of every ring (§ Canary Rollout), the hub among them, runs a
newer pin, and the fleet has then run stable for 72 consecutive hours.
"Stable" is the promotion gate of § Canary Rollout, with the same signals and
thresholds, holding on every fleet host and the hub for the whole 72 hours;
the evidence is a passing `ah fleet rollout check --stage fleet --hours 72`
report in the rollout record. Only after that may a later pin raise its fleet
floor past the older pin, and an older pin's host that reappears is then
refused clearly (HCC-AREQ4), never served wrongly.
_Rationale:_ the operator's rule; internal pins have no users outside the
fleet, so their support can end as soon as no fleet host needs it.
_Observed by:_ the actions repository's CI refusing a pin whose fleet floor
is above a pin the record does not show as dropped (§ Pin files).

### LU-AREQ17: A user's fleet with automatic updates can roll out in rings

☐ Not met. Decided by the operator on 2026-11-18:

> I guess we can indeed allow our users to apply similar canary updates when
> they have configured their agent harbor fleets for automatic updates. Our
> release publishing channels need to provide any necessary metadata that
> might be relevant for this.

A user who runs their own Agent Harbor fleet
([Self-Hosted-Fleet.md](Self-Hosted-Fleet.md)) and has configured it to update
automatically can assign its hosts to rings and have a new release reach them
in the order, soaks and gate of § Canary Rollout, with the same
`ah fleet rollout check`. Everything the rollout needs to know about a
release (its API revision and window, its breaking changes, its urgency and
soak hints) comes from the release channels' metadata
([Packaging.md § Release Metadata](Packaging.md#release-metadata)), never
from the user's own reading of the release notes. The details are in
§ Canary Rollout, "User fleets", and are ☐ Proposed (agent-upgrades / pin-canary-spec, not the operator).
_Rationale:_ users in the wild meet the same hub/client skew as our fleet
(HCC-AREQ6), and a user fleet that updates every host at once repeats
2026-11-18.
_Observed by:_ a self-hosted fleet on the fleet end-to-end harness, with two
rings and automatic updates, taking a release from a recorded channel
fixture through both rings, and stopping at the canary on a fixture release
whose gate fails.

## Process Model Today (measured 2026-11-03)

Measured with the fleet pin (agent-harbor `7521d7f30`, ah 0.6.16) and the
`agents` tip (`2abe08905`) on nixos-ci-bare-003, with sessions started in an
isolated `AH_HOME`, and matched against the fleet session
`ai:ahlite-default@agent-upgrades` on nixos-ci-bare-001 (pid 980269).

### `ah <agent>` in the foreground (in a tmux pane)

```text
tmux pane (pts/A)
└─ ah claude …                      ← ONE process: viewer + recorder
   │   draws the viewer on pts/A
   │   holds the agent PTY masters (3 × ptmx, pts/B)
   │   listens: rec-*/s (recorder IPC), takeover-*/takeover.sock,
   │            trace-*/cmdtrace.sock, ahrc-*.sock (notifications)
   │   serves NO session (follower) socket
   ├─ ah server start …             ← daemon, setsid (own session), no tty, no ptmx;
   │                                   a child only because this launch spawned it
   └─ __ah-supervise-command-tree    ← subreaper for the agent's tree (pts/B)
      └─ ah claude --no-record …     ← inner launcher
         └─ llm-api-proxy raw-tls-mitm-launch …
            └─ claude …              ← the agent, on pts/B
```

Consequences, each observed:

- The pane process is **not** only a viewer. The recorder lives in it, and
  nothing can hand its PTY over: the takeover socket moves hung _tool
  commands_ the agent spawned to the recorder
  ([Agent-Anti-Halting.md](Agent-Anti-Halting.md) § Interactive Process
  Background Management), never the agent's own PTY. Killing the pane ended
  the agent at once and recorded the session `failed`
  (issue `2026-11-03-closing-the-viewer-of-an-ah-agent-launch-ends-its-agent`).
- `ah session attach` to such a session works while the pane process lives
  (through the daemon's terminal WebSocket), but cannot outlive it.
- The daemon survives the launcher's exit (it is reparented to the nearest
  subreaper). A daemon spawned by an `ah` command **inside** the agent's
  supervised tree is retired with that tree when the session ends (issue
  `2026-11-03-a-daemon-auto-spawned-inside-an-agent-session-dies-when-that-session-ends`).

### `ah <agent> --detach`

```text
ah claude --detach …   (setsid, no tty)   ← the recorder, headless: owns the PTY,
│                                            rec-*/s, takeover socket
└─ __ah-supervise-command-tree → … → claude
ah session attach <id>  (in any pane)     ← a follower; closing it leaves the agent running
```

Killing the viewer left the agent running. A newer build's
`ah session attach` reattached with the full screen (draft input and cursor
included), and input and resize went through. **This is already the target
shape**; the work is to make it the default and to add the in-place viewer
upgrade.

### Daemon hand-over

`ah server activate-installed-version` from the fleet pin to the `agents`
tip, with two `ah claude` sessions running: the successor served after
1.5 s; both agents kept running; their next turns reached the successor; their
timelines grew with no duplicate or missing index. Then the first strict `ah`
launch replaced the successor, and the replacement marked both sessions
`stopped` (§ Defects).

## Target Process Model

Serves: LU-AREQ1, LU-AREQ2, LU-AREQ5.

```text
per-user service manager (systemd --user / launchd / the daemon's own setsid)
├─ ah server start                 ← daemon: REST, WebUI, control, hub link, aggregation
├─ session runner  <id-1>          ← `ah agent record --headless` (setsid, own session)
│  └─ agent tree (supervised)      ← llm-api-proxy relay → claude
└─ session runner  <id-2> …

tmux pane / native pane
└─ ah session attach <id-1>        ← the viewer: a follower, restartable at will
```

### The runner's duties, and nothing more

The runner owns only what cannot be rebuilt by another process:

1. the agent's process tree and its termination policy;
2. the agent PTY (or stdio) and the input writer;
3. the follower (session) socket and its screen backlog, including the
   cursor and terminal modes, so a new viewer repaints exactly (the
   snapshot format is `ah_recorder::screen_snapshot`, which the server's
   terminal hub already serves to browser and CLI followers:
   REST-Service/API.md § "Attach Session Terminal", added 2026-11-04 by the
   WebUI terminal bridge);
4. the recorder IPC socket, the takeover socket and the command-trace socket
   the agent's children were told about at spawn, which cannot be renamed
   later;
5. the local `.ahr` writer and the sequenced daemon uplink
   ([Daemon-Hot-Upgrades.md § Frame Sequencing](Daemon-Hot-Upgrades.md#frame-sequencing));
6. the safe-checkpoint detector and the stop-for-upgrade action (§ Agent
   Upgrades), because only the runner sees the agent's state first-hand.

Everything else moves out: drawing (viewer), session rows, listing, REST,
WebUI, hub upload (daemon), credential refresh (daemon), upgrade decisions
(daemon, by policy). A runner reaches the daemon only through its uplink and
control socket, and keeps working when no daemon is reachable.

### Who starts the runner

Serves: LU-AREQ1.

A runner is never a descendant of the viewer, of a multiplexer pane, or of
another session's supervised tree. One parenting model serves the runner,
the daemon and a runner's successor (§ Stop and resume step 4), and is
chosen per platform:

| Platform                          | How a runner (or the daemon) is started                                                                                                                                                                                                                                                                 | Why                                                                                                                                                                                                                                    |
| --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Linux with a systemd user manager | a transient **service** per runner, started by the user manager (`systemd-run --user --unit=ah-runner-<id> --collect`, not `--scope`, which would leave the runner the caller's child), and the daemon as its user service                                                                              | the user manager is the parent, so no viewer, pane or command-tree subreaper is an ancestor; a daemon restart with `KillMode=control-group` cannot reach runners in their own units                                                    |
| Linux without one, macOS          | the **daemon** forks runners on request (`SpawnRunner` on its control socket), with a double fork + `setsid`; the daemon itself is started by `ah server autostart`'s registration where one exists, and on macOS always by launchd (§ Daemon replacement, "Which binary a supervisor starts on macOS") | the daemon is the one process that is outside every session by construction; a double fork from inside a supervised tree would reparent to that tree's subreaper and be retired with it; on macOS a double fork reparents to `launchd` |
| Windows                           | a separate track, LU-W1 onward (§ Windows); see [OD-16](#od-16-windows)                                                                                                                                                                                                                                 |                                                                                                                                                                                                                                        |

`ah <agent>` in the foreground asks for a runner this way and then becomes
the viewer: it execs `ah session attach --launched <id>` in the same
terminal.

For a **supervised** launch, the daemon is the one that asks: the front-end
asks the daemon to launch the session (reaching or starting the daemon through
auto-daemonization), the daemon commits the launch obligation, starts the
runner in the parenting model of the table above (on Linux with a user
manager, the transient unit of rule 1 below, which the daemon now starts; the
daemon's own double fork otherwise), owns it from then on, and answers once
the agent has a verified process identity
([Agent-Session-Supervision.md §3.2](Agent-Session-Supervision.md#32-the-daemon-launches-supervised-sessions),
operator decision 2026-11-25). The front-end starts no runner itself, and the
launcher of rules 2 and 3 below is then the daemon. The runner's lifetime is
still independent of the daemon's: a unit of the user manager, or a double
fork, is not the daemon's child for long. _Amendment (Agent Session
Supervision M4 P3, 2026-11-25)._ The daemon passes the runner its execution epoch (`--execution-epoch`) and
its `[supervision]` settings as arguments. _Amendment (Agent Session
Supervision M4 P3b, 2026-11-26)._ As built (M4, 2026-12-03), on Linux with a
reachable user manager the per-user daemon's task executor starts every
runner it launches as the transient unit of rule 1, generation 1
(`ah-runner-<session-id>-1`: a launch adopts no predecessor), `Type=exec`
with `Delegate=yes` and `--collect`, its output appended to the session's
runner log in the runners directory. The environment goes through the file
of rule 2 (`<unit>.env` in the runners directory): the unit's command is
`ah __ah-runner-environment <file> <runner command>`, a private mode of `ah`
that, before anything else in `main`, refuses a file that is not a regular
file of this user readable only by it, reads it, deletes it and executes the
runner in place under exactly its entries plus the variables the user manager
set for the unit, so the unit's main process is the runner; a file it cannot
take starts nothing. The launch's secrets, which a child of the daemon gets on
an inherited descriptor, are served once on the launch-secrets socket instead,
whose address is in the file (approved by the operator on 2026-12-03: a new decision,
see [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md)). The daemon keeps `systemd-run --wait` as its
child to learn the runner's exit status; that watch ending by a signal (the
daemon's own unit stopping) leaves the runner running. A stop or cancel of the
session stops the unit through the user manager and waits until it is no
longer active. A unit of that name that already exists is never adopted or
stopped: the launch fails (approved by the operator on 2026-12-03: until a daemon adopts
a runner that outlived it, deliverable 7 of the M4 plan, a relaunch of a
session whose runner still runs is refused rather than replacing it). Without a user manager, or for a session id that
cannot be part of a unit's name, or where the user manager does not see the
daemon's files, the runner stays the daemon's child in the
daemon's unit (the shape
[Agent-Session-Supervision.md §5](Agent-Session-Supervision.md#5-recovery-classification-and-continuation-input)
"Implementation" describes for a daemon-forked runner, not yet the double fork
of rule 3), and the daemon logs why. _Amendment (Agent Session Supervision M4,
2026-12-03)._ The user manager starts a unit in its own mount namespace. A
daemon hosted in a sandboxed system service (`PrivateTmp=`,
`ProtectHome=tmpfs`, as a CI runner's service is) sees another filesystem, so
a unit started from it would not find the runners directory its output goes
to, or the `ah` it executes, and would fail before it runs
(`status=209/STDOUT`). Before it chooses a unit the daemon therefore asks the
user manager to start a probe service whose working directory is the socket
directory the runners directory is in and which tests that the daemon's own
executable exists; when the probe fails, the runner is the daemon's child.
The probe is bounded: its unit carries `RuntimeMaxSec=`, the daemon kills
`systemd-run` and stops the probe unit when its own wait runs out, and the
launch waits no longer than a fixed bound above that. A probe that does not
answer in time counts as a failed one.
_Amendment (proposed, pending review)._ An `ah <agent>` started by an agent (a sub-session) and a daemon
spawned from inside an agent's tree (issue
`2026-11-03-a-daemon-auto-spawned-inside-an-agent-session-dies-when-that-session-ends`)
go through the same path, so no session's command-tree supervisor adopts
them.

The runner's start, agreed with LU-M3 on 2026-11-04:

1. **One unit per runner generation.** On Linux with a reachable systemd
   user manager, each runner is a transient service of its own:
   `systemd-run --user --unit=ah-runner-<session-id>-<runner_generation> --collect`.
   The generation is part of the name because the old and the new runner of
   one session run side by side during an agent upgrade (§ Stop and resume
   step 4). The unit is started with `--property=Delegate=yes`: the runner
   creates the session cgroup its agent runs in, inside its own unit
   ([Agent-Session-Supervision.md §5](Agent-Session-Supervision.md#5-recovery-classification-and-continuation-input),
   "Implementation"). _Amendment (Agent Session Supervision M4 P2,
   2026-11-24), approved by the operator on 2026-11-25._
2. **The environment goes through a file, not the command line.** The
   launcher writes the runner's environment to a file in the session's run
   directory, created `0600` and exclusively (`O_EXCL`). The runner reads it
   and deletes it before it starts the agent. It is never passed with
   `systemd-run --setenv`: a unit's properties are readable by every process
   of the user through `systemctl --user show`, so values such as tokens
   would leak. The file holds NUL-separated `NAME=value` entries, the format
   of `/proc/<pid>/environ`, so any value fits, a line break included. A
   name that cannot be an environment variable name is left out and logged
   by name, never with its value.
3. **The fallback is never a bare child of a supervised tree.** Without a
   reachable user manager the launcher starts the runner with a double fork
   and `setsid`, but only outside every supervised agent tree. Inside one (a
   sub-session started by an agent), it asks its session's runner to start
   it, over the route of OD-6 (`crates/ah-server/src/daemon_spawn_route.rs`).
   It fails with an error naming the cause if that route is unreachable;
   until the daemon's `SpawnRunner` exists, that is the only alternative. A
   double fork there would be adopted by the tree's subreaper and retired
   with it.
4. **No spawn variables reach the runner.** The runner's environment drops
   `AH_DAEMON_SPAWN_SOCKET`, `AH_DAEMON_SPAWN_OWNER_PID` and
   `AH_DAEMON_SPAWN_PID_FILE`, the recorder-scoped variables
   (`AH_RECORDER_IPC_SOCKET`, `AH_CMDTRACE_*`) and the preload variables,
   as a daemon's environment does. The runner then advertises its own route
   to its agent (`advertise_recorder`).
5. **The unit is recorded.** The runner's unit name (or, for the fallback,
   its pid and start time) is written into the session's runner manifest, so
   the daemon, `ah session stop` and a session-restoring script can find and stop
   it without walking a pane's process tree.

The bootstrap is the one case the daemon cannot cover: the first `ah` on a
host with no daemon running, no systemd user manager and no autostart
registration. If that first `ah` is outside every supervised tree, it
starts the daemon with a double fork, as today. If it is inside one (an
agent's command), a daemon it started would be retired with that tree, so
it does not start one. It asks its own session's runner to start the
daemon instead ([OD-6](#od-6-daemon-spawn-from-inside-an-agent-tree)),
implemented in LU-M2 (`crates/ah-server/src/daemon_spawn_route.rs`):

- **The route.** The first recorder of a chain of nested sessions
  advertises, in the environment its agent inherits, its IPC socket
  (`AH_DAEMON_SPAWN_SOCKET`), its pid (`AH_DAEMON_SPAWN_OWNER_PID`) and the
  PID file of the daemon it starts (`AH_DAEMON_SPAWN_PID_FILE`). Nested
  recorders keep the outer route. A daemon spawn in any other process of
  the tree, for that same PID file, sends `EnsureDaemon` on the socket.
  The recorder is the supervisor's parent, outside the tree, so the daemon
  it double-forks is adopted by the recorder's ancestors and not by the
  subreaper.
- **What runs.** The recorder starts the daemon it would start for itself,
  from the current build (§ Daemon replacement); the request names nothing
  to run, so a process in a sandboxed session chooses when a daemon starts
  but not what runs outside the sandbox.
- **Locking.** The asking client holds the per-PID-file spawn lock and
  polls the PID file for readiness; the recorder spawns without the lock.
- **Legacy sessions.** The foreground `ah <agent>` launch of today hosts its
  recorder in the pane process (§ Process Model Today), which is also
  outside the supervised tree, so legacy sessions get the route too. A
  spawn whose route is advertised but unreachable fails with an error
  naming `ah server autostart` as the fix, instead of starting a daemon
  that would end with the session.
- **Scope.** A spawn of any other daemon (a test's, an isolated
  `AH_HOME`'s) is not routed, and the daemon's own environment drops the
  three variables, so sessions it launches advertise their own route. A
  nested session of another daemon advertises its own route for its
  subtree.
- **Limits.** The recorder starts nothing while a daemon holds the instance
  lock, and runs one spawn at a time. `AH_DAEMON_CLIENT_NO_AUTOSPAWN` is
  honoured by the asking client, which then never asks. A daemon that dies during start-up is seen by the asking client
  only when its discovery budget runs out (the routed spawn has no
  readiness channel); recorded as a known limitation.

### What the foreground viewer still owes the person who launched it

Serves: LU-AREQ2, LU-AREQ5.

The launcher that runs `ah <agent>` in a pane, and its callers, read `ah <agent>`'s exit status, and a
person expects the pane to behave as if the agent ran in it:

- **Exit status.** The viewer of a launch (`--launched`) exits when the
  session ends, with the agent's exit status, which the runner reports on
  the session socket before it closes. An agent exit announced by
  `RunnerReplacing` (§ Stop and resume) is not the session's end.
- **Signals.** Ctrl-C and other keys are bytes the viewer forwards; `SIGWINCH`
  becomes a resize frame. `SIGHUP` (pane closed) ends only the viewer: the
  session keeps running detached, and `ah session attach --running` reopens
  a window for it ([OD-1](#od-1-what-closing-the-pane-of-a-foreground-launch-means); today it ends the session).
- **Closing the session.** The live viewer's close command (the `Ctrl+6`
  leader, then `F10`) stops the session: the agent is asked to exit, then
  signalled.
- **The same commands.** The attach viewer offers everything the in-process
  viewer of today offers (the overlay, the Agent Activity view, the leader
  commands), so the change of process is invisible.
- **Pane marker.** The launch tags its pane the way placements already do
  (`@ah_attach_session=<id>` on tmux, the pane name on zellij,
  [CLI/session.md § PLACEMENT](CLI/session.md#ah-session-attach)) and adds
  `@ah_agent_pid`, so crash respawn (§ Viewer Upgrades) and
  a session-restoring script, which today walks `pane_pid`'s process tree to find
  the agent, can find the session without the agent being the pane's
  descendant. _Amended in LU-M3:_ `@ah_agent_pid` holds the pid of the
  runner's main process, whose descendant the agent is, not the agent's
  own pid: the runner is what a restore or a respawn has to find, and the
  agent's pid changes at every agent restart (§ Stop and resume).
- **Environment.** The agent's environment is the launcher's, captured
  before the runner forks, so a launch behaves exactly as today.

## Viewer Upgrades

Serves: LU-AREQ2.

### Trigger

A viewer upgrades when its build is no longer the **current build**, as
§ Daemon replacement (LU-M2) defines it: the activation store's `current.json`
([Packaging.md](Packaging.md#upgrade-compatible-runtime-layout)) where there
is one, else the build the user's stable launcher resolves (on the fleet,
`~/.nix-profile/bin/ah`, which `home-switch` moves). The build it `execve`s is
that same resolution. It also upgrades when the daemon tells it to (`ViewerUpgradeRequested` on its control
connection, sent by `ah upgrade apply`; see the LU-M7 amendment below, proposed, which replaces the frame with a request file). It upgrades only
when it is not in the middle of an interaction of its own (a dialog, a
selection, a pending chord); otherwise it waits for that to end. It needs no
agent checkpoint: the runner keeps the agent running throughout.

_Amended in LU-M4:_

- A viewer knows its own build by `AH_RUNTIME_ROOT`, which every installed
  launcher exports (`nix/lib/agent-harbor-wrapper.nix`), and compares it with
  the current build's runtime root about once a second. A viewer without it
  was started from a build tree (`target/debug/ah`), not an installed build,
  and never upgrades: a developer's viewer must not jump to the installed
  build because the host's environment names an activation store. A known
  limitation: the wrapper keeps an inherited `AH_RUNTIME_ROOT`, so a build-tree
  viewer started inside a session of an installed build takes that build's root
  for its own.
- The stable launcher, where no activation store names the current build, is
  the first `ah` on `PATH` whose directory is reached through a link (as
  `~/.nix-profile/bin` is), resolved to the runtime root it lies in; a fixed
  directory, such as the store path a launcher prepends for itself, pins one
  build and is passed over. A current pointer that exists but cannot be read
  upgrades nothing.
- Only a viewer that follows the runner's own session socket (the local
  route, which every `ah <agent>` launch and every attach on the runner's
  host takes) upgrades in place. A viewer that reaches its session through a
  daemon or a server would have to resolve the route again in the new build,
  and does not upgrade yet.
- A build whose upgrade failed (§ Failure) is not tried again by that viewer;
  the next current build is. (A request of `ah upgrade apply` overrides this:
  LU-M7 amendment below, proposed.)
- Not yet: `ViewerUpgradeRequested` (viewers have no daemon control
  connection, and its sender is `ah upgrade apply`, LU-M7) and the wait while
  the session reports `RunnerReplacing` (the message arrives with LU-M6).
  Until then a check that overlaps an agent upgrade can fail, and that viewer
  keeps its build until the next current build. _Amendment (LU-M6 viewer gap,
  approved by the operator (Zahary) on 2026-11-14, via the manager agent-upgrades):_ the wait is built for a
  viewer that sees the frame: while the placeholder of an agent upgrade
  stands, the viewer starts no upgrade of its own. A check that began before
  the frame can still fail, and then the rule above applies.
- `--check-viewer` answers `ready` only for a live session: its screen, or
  the backlog floor that precedes it. A session that answers with its exit
  status has ended, and the check fails.
- _Amendment (LU-M7, proposed, awaiting approval):_ `ViewerUpgradeRequested`
  is not a frame. No new message can go to a viewer or a runner while old and
  new builds mix:
  - an older viewer that reads a frame whose union selector it does not know
    fails to decode it and ends its reader, losing its stream
    (`ServerToFollower::read_from`, the `show_execution` reader loop);
  - an older runner that reads such a follower frame stops reading that
    follower, so its keys are lost (`passthrough_recorder`);
  - an older runner that reads such a control frame drops its control link,
    reconnects with backoff, and loses the request
    (`recorder_control_link::read_inbound`).

  The recorder-control opener carries no version to negotiate with. So the
  request travels outside the session socket, as files in the session's run
  directory: the directory of the runner's session socket, the one the
  viewer's restart state names (mode 0700, owned by the user).

  **The request.** `ah upgrade apply` step (2) takes the running sessions
  from the daemon and the session socket each one's runner registered. It
  writes `viewer-upgrade-request.json` (`{schema, generation, requested_at}`,
  mode 0600) into the run directory of each session whose socket is on this
  host.
  - A session with no registered socket has no local viewer to ask, and its
    line says so.
  - The file is written to a temporary name and renamed into place, under the
    activation-store lock that issues its generation, taken once per file so
    that a concurrent activation never waits long for it.
  - An `apply` that finds a higher generation already on disk leaves the file
    alone and reports `superseded by a later apply`.

  **The generation** is a counter kept in the activation store and
  incremented under its lock, so it is monotonic across processes. A host with
  no activation store has no counter, and step (2) reports
  `not available (no activation store)`.

  **What a viewer does.** A viewer that follows the session's socket on the
  same host reads the request in its once-a-second check. It opens it without
  following links and accepts only a regular file owned by its own uid. It
  acts on a generation greater than the highest it has seen, which its restart
  state carries.
  - A viewer started after the request was written does not act on it: its
    highest generation starts at the one on disk when it starts. So does a
    resumed viewer whose restart state has no generation (written by an older
    build).
  - Acting lets it retry a build that failed before (the rule above that a
    failed build is not tried again yields to the request), and starts the
    usual check and `execve` at once.
  - It still waits for the user's interaction to end and for a
    `RunnerReplacing` to clear. Meanwhile it answers `deferred` and keeps the
    generation pending, even if `apply` removes the request at its deadline.
    Its final outcome replaces that answer, and a later `apply` removes it with
    the older generations.
  - A viewer already upgrading from the pointer carries the generation into
    its restart state rather than checking twice.

  Each answer is `viewer-upgrade-answer-<pid>.json`
  (`{generation, outcome, version, reason}`, `outcome` one of `upgraded`,
  `current`, `failed` or `deferred`), written to a temporary name and renamed
  into place. The resumed viewer writes `upgraded`. The generation is an
  optional field of the restart state (`#[serde(default)]`), so
  `RESTART_STATE_SCHEMA` stays 1 and an older build still reads the file.

  **What `apply` reports.** One deadline for every session: the check budget
  plus 5 s from the last request written. At the deadline `apply` prints, per
  session, a `viewers` line with the last answer of each viewer that answered
  this generation:
  - `failed` answers make step (2) fail, for the exit status of § CLI;
  - `deferred` ones are reported as such, not as failures.

  It cannot count viewers that never answer: an older build ignores the
  request and follows the current pointer, so the line reads
  `<n> answered; others unknown`. Viewers that reach the session through a
  daemon, a server, a share or another host follow their own host's pointer and
  `apply`, and are not asked (`remote, not asked`, when the daemon knows of
  them).

  **Cleanup.** After it reports, `apply` removes its request and the answers
  of its generation, unless a later generation has replaced the request.
  Answers of older generations are removed by any `apply`.

  Old viewers ignore the files, and old runners see nothing. The viewer's side
  is built by worker session lu-m3 as a follow-up to LU-M4, which built viewer
  upgrades. The field names are agreed with it before either side lands.

### Restart in place

The viewer never asks the multiplexer to move it. It restarts **in its own
process slot**:

1. It draws the placeholder over its whole area: the session title, a line
   `Upgrading the viewer to <version> — the agent keeps running`, and the
   previous frame dimmed beneath, so the pane never flashes empty.
2. It writes its restart state to a private file (session id, follower
   cursor, scroll position, viewer mode, `--launched` and the exit-status
   duty) and `execve`s the new build's `ah` with
   `session attach --resume-viewer <state file>`. The file is the viewer's
   own: `viewer-restart-<pid>.json` in the session's run directory (one per
   viewer, since a session may have several), written 0600 and removed by
   the viewer that resumes from it.
   _Amended in LU-M4:_ the attach viewer keeps no scroll position and no
   follower cursor of its own (it repaints from the runner's screen
   snapshot, which replaces both), so the state is the session id, the
   session socket it follows, its mode (read-only or not), its `--backlog`,
   and the `--launched` duty with the exit-status duty. The file carries a
   layout version; a build that does not read that version fails the check
   below, so it is never `execve`d.
   The PID, the controlling terminal and the pane are unchanged, so tmux,
   zellij, screen, WezTerm, kitty and the native multiplexer see nothing, and
   the layout cannot rearrange.
3. The new viewer reconnects to the session socket, takes the screen
   snapshot (cursor and modes included) and replaces the placeholder with
   it in one frame.

A viewer that is gone (crashed, or the pane's process was killed) is not an
upgrade: the session runs on. Reopening it in the same pane needs an
in-place respawn (`run_command` is no substitute: it types into the pane's
shell on tmux, zellij and screen, and is `NotAvailable` on the native
multiplexer). The `Multiplexer` trait (`crates/ah-mux-core`) has it as
`respawn_pane` ([OD-3](#od-3-in-place-respawn-on-multiplexers-without-one)), `NotAvailable` by default and implemented on every
backend that can replace a pane's process in place: `tmux respawn-pane -k`
([tmux.md § Replacing a Pane's Process](Terminal-Multiplexers/tmux.md#replacing-a-panes-process-respawn)), and kill-then-spawn in the same
`AhPane` on the native multiplexer (`AhMultiplexer::respawn_pane`, whose
trait method cannot mutate it). Zellij, screen, WezTerm and kitty implement
it where their control interface allows, and each backend's spec records the
primitive it uses or why it has none. A backend without one reopens a crashed viewer in a new window with
`ah session attach --running`. Upgrades use `execve` in place on every
backend, and the respawn is the crash path, because `execve` keeps the
process, the terminal and the pane, and is the faster and smoother of the
two. The pane is found by the marker the launch sets (§ What the foreground
viewer still owes).

_Amended in LU-M4:_ how a crashed viewer is found and reopened.

- Only a viewer that is its pane's own process is reopened in place (on
  tmux, `#{pane_pid}` is the viewer's pid, as for the viewer of an
  `ah <agent>` started by the pane's launcher or by a placement): respawning the
  pane of a viewer started from an interactive shell would end the shell.
  Such a viewer reopens with `ah session attach --running`, as on a backend
  without a respawn.
- The pane is armed by the viewer itself rather than found by the marker:
  when it starts, it writes a respawn spec (its launcher, arguments and
  environment without the session's variables, and the session socket) to a
  private file in the session's run directory. On tmux it also keeps the
  pane when its process dies (`remain-on-exit on`, set on the pane only when
  the pane would otherwise close, recorded in `@ah_viewer_remain`) and sets a
  pane `pane-died` hook running `ah session viewer-exited`, which calls
  `respawn_pane`. The native multiplexer has no hook a process can set: the
  pane's owner names the spec's path to the viewer in
  `AH_VIEWER_RESPAWN_SPEC` and gives the pane an exit policy that makes the
  same decision. No production path places a viewer in a native pane yet, so
  that wiring arrives with the first one.
- A viewer that ends cleanly (detached, or its session ended) disarms the
  pane first, so the pane ends as it would have unarmed. Any other end,
  an error exit included, is a crash. A crashed viewer is reopened when its
  session's socket is still served, at most 3 times within 60 s; after that
  the dead pane stays with what the viewer printed.
- Zellij, screen, WezTerm and kitty have no primitive: each can keep a dead
  pane, but none can start a new process in it from outside, and replacing
  the pane moves the layout (each backend's spec, § Replacing a Pane's
  Process). A crashed viewer on them is not reopened automatically yet;
  `ah session attach --running` reopens it in a new window.

### Several viewers

Every follower of a session receives `RunnerReplacing` and draws its own
placeholder; every viewer upgrades on its own trigger. The runner keeps the
PTY at the smallest attached size
([CLI/session.md § ah session attach](CLI/session.md#ah-session-attach)), and
a new runner starts at the size the old one last had.

### Failure

The old viewer does not `execve` blind. It first runs the new build as
`ah session attach --check-viewer <state file>`, which loads the state,
connects to the session socket, answers ready and exits. Only then does the
viewer `execve` the new build; if the check fails or takes more than 10 s,
the viewer stays on its build and reports the failed upgrade in its status
line. A new build that passes the check and still fails after the `execve`
is caught by the multiplexer's view of the pane (the process exits), which
is the crash case above. The 10 s budget is suspended while the session
reports `RunnerReplacing`, so a viewer upgrade during an agent upgrade
waits for `RunnerReplaced`. The agent is never touched.

`--check-viewer` connects to the session socket as an ordinary follower and
takes neither the `--launched` duty nor the exit-status duty: it reads the
state file, proves it can follow the session, and disconnects.

### Running an older build

Any path that starts an older build than the one it runs under (the viewer's
fallback, an agent or runner rollback, § Failure and rollback) starts it
without the newer build's command-trace environment. An older `ah` started
from inside a newer session's shim environment inherits both builds' shims,
and its command supervisor spins (observed by nixos-ci-bare-003:viewer-enter).
So none of the variables a session sets for its agent's processes are
passed to it: the preload variables (`LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`,
whatever they name, since a daemon runs no preload of its own), the
command-trace variables (`AH_CMDTRACE_*`, the shim's switches), the session
markers (`AH_SESSION_ID`, `AH_BRANCH_*`), the recorder's socket, endpoints
and daemon-spawn route, and the runner's agent file. A daemon is outside every
session for the same reasons, whichever build it is. The one list is
`ah_core::session_shim_environment`, which says why for each. It is applied
to an auto-spawned daemon, to every activation hand-over (so the rollback to
the previous daemon starts outside the session too) and to the activation's
`--version` probe of the build it hands over to.

_Amended in LU-M4:_ a viewer moving to the current build cannot tell an
older build from a newer one (an activation that rolls back moves the
current pointer back), so it runs the new build, and its `--check-viewer`,
without these variables whatever the direction, as its launcher would start
it (the build's own `AH_RUNTIME_ROOT` and `AH_BIN`). A viewer needs none of
them: it reaches its session through the socket its restart state names.
Withholding the variables is not enough inside a session: the command-trace
shim preloaded into the viewer hooks libc's `execve` and `posix_spawn` and
puts itself back into every child's environment (stackable-hooks
auto-propagation). So on Linux the viewer starts the new build, its check
and a crashed viewer's respawn with the `execve` system call itself, which
the shim cannot hook. The daemon spawn and the activation hand-overs above
still go through libc, so the same propagation reaches them from inside a
session (issue
`2026-11-08-the-command-trace-shim-follows-a-process-started-without-the-session-environment`).

### Legacy panes

A pane whose process is a pre-runner `ah <agent>` (§ Process Model Today)
hosts its agent. Its build has none of this machinery, so it can be neither
upgraded nor migrated in place: such a session keeps its build until it
ends. § Fleet Procedure says how to end one without losing its
conversation.

## Session Activity, Checkpoints and Restart Capture

Serves: LU-AREQ3, LU-AREQ4, LU-AREQ8, LU-AREQ9. Applies to every restart
that resumes an agent's conversation: an upgrade (§ Agent Upgrades), and
every "restore and resume" row of Agent-Session-Supervision.md §5 (crash,
OOM, vanished process, host reboot, maintenance).

This section is the **generic contract**. What differs per agent is
declared, not scattered: each agent's spec in `specs/3rd-Party-Agents/`
carries one **Live-upgrade declaration** (§ Per-agent declarations), and
Agent-Session-Supervision.md §6's versioned `RecoveryCapability` carries the
same fields for each tested version range.

### The activity model

The runner keeps, for its session, one **activity record**: what the agent is
doing now, built from the generic signals below and, where the agent's
declaration provides one, from the agent's own report.

| Field             | Meaning                                                                                              |
| ----------------- | ---------------------------------------------------------------------------------------------------- |
| `turn`            | `running` or `ended` (the agent's last response asked for nothing more and it is back at its prompt) |
| `tool_executions` | tool calls the agent started and is waiting on (foreground commands, pending approvals)              |
| `sub_agents`      | sub-agents or parallel model streams the agent is running                                            |
| `watchers`        | long-lived observers the agent started: monitors, `watch`/`tail -f` loops, file watchers             |
| `background`      | background shells and their commands, taken-over commands, detached processes, servers               |
| `schedules`       | scheduled wakeups and crons the agent registered                                                     |
| `ui`              | what the screen shows: the idle prompt, a menu, a question, a permission prompt, a dialog            |
| `queued_input`    | prompts queued but not yet taken by the agent                                                        |
| `draft`           | the half-typed input line; kept outside the capture (§ Safe checkpoint)                              |

### Safe checkpoint (LU-AREQ8)

The checkpoint and the inbox's "needs input" are two predicates over the
same activity record and session state, defined in
[Session-Activity-States.md § States](Session-Activity-States.md#states);
the sub-agents and background work of Claude Code come from its task
ledger there (☐ NI-M2, NI-M4).

A **safe checkpoint** is the end of a turn with no sub-agents running and no
pending tool executions:

```text
checkpoint  ⇔  turn = ended  ∧  sub_agents = ∅  ∧  tool_executions = ∅
```

`watchers`, `background` and `schedules` **do not** block a checkpoint:
they are captured (below) and re-armed after the resume. An upgrade (never a
recovery, whose agent is already gone) may wait a bounded time for them
first: with `upgrades.wait-for-background` (default `"0"`, for example
`"10m"`), an upgrade at a checkpoint where background work or watchers run
waits up to the bound for them to end, then proceeds and captures what is
left ([OD-15](#od-15-whether-a-policy-may-wait-for-watchers-and-background-work)). The bound applies to `eager` and `--asap` upgrades, not to `--now`. The checkpoint must still hold when the wait ends.

Three readings of the operator's definition, confirmed by the operator
([OD-19](#od-19-readings-of-the-checkpoint-definition)):

- a question or permission prompt the agent is waiting on counts as a
  pending tool execution, and a menu over the idle prompt (a rate-limit or
  model menu) as a turn that has not ended;
- the condition must hold for a quiet period of 5 s before an upgrade acts
  on it (a keystroke arriving later is still handled by the fence rule of
  § Stop and resume, which aborts the transition and records
  `session.upgrade.aborted { reason: "input" }`);
- a field that no signal can observe for this agent's version (for example
  `sub_agents` where the declaration has no `sub_agent_report` and the LLM
  stream is not decoded) counts as **not empty**: such a session reaches no
  `eager` checkpoint and shows `pending (checkpoint unobservable)`; it moves
  only with `ah upgrade <agent> --now` or at a recovery.

A half-typed input line (a **draft**) does not block a checkpoint. It is
carried across the restart ([OD-4](#od-4-a-half-typed-prompt-at-the-checkpoint)):

- **Capture.** The runner reads the draft from the input region of the
  screen, located by the declaration's `idle_prompt` pattern, or from the
  agent's own draft store where the declaration's `draft` field names one.
  A draft the screen shows only in part (taller than the input region,
  collapsed into a paste placeholder, or of more than one row: a row break
  may be the agent's wrapping of a long line and not a newline the person
  typed, so joining the rows could restore a changed draft) is read from
  that store or counts as not readable; the declaration says which, per
  version. A draft of any height never blocks the checkpoint of an agent
  whose composer has edges: the idle prompt is recognized by the composer's own edges (the rules around Claude
  Code's and agy's, grok's box, opencode's `╹▀` edge), so the rows of a
  multi-line draft are not mistaken for a dialog. Cursor CLI draws its
  composer as a block of background colour with no edge glyph, so its input
  row is told from a menu's pointer row only by the block's blank padding
  rows directly above and below it: a Cursor CLI draft of more than one row
  is not readable and leaves the screen unread, which blocks the checkpoint
  (the safe side; ☐ pending approval, SAC-M8, 2026-12-10). codex draws its
  composer with no edge and keeps its draft only in memory (measured on
  0.165.0: no file, database row or app-server method holds it; `specs/evidence/live-upgrades-lu-m5/codex-draft-store.md`),
  so the screen cannot show where the draft ends: the declaration's `draft`
  is `EmptyOnly`, an empty composer (or its placeholder) is an empty draft,
  and every other codex draft is not readable and is reported, never restored
  truncated. A composer is empty only when nothing but the footer follows
  its input row (a draft that starts with a newline has text on the rows
  below an empty first row, which reads as a draft in every agent whose
  composer has an edge to tell it by). The placeholder is matched whole: a
  codex narrower than the placeholder truncates it and reads as a draft
  (a spurious report, the safe side), and a person who types the placeholder
  itself loses nothing but that sentence. Its footer, indented like a draft's rows, can still make a draft
  of more than three extra rows read as unknown and block (an open item,
  LU-M5).
  _Amendment (LU-M6 dim suggestion, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ text the terminal draws dim (faint, SGR 2) in the input row of
  an agent whose declaration's `draft` says so (`ScreenDimSuggestion`: Claude
  Code, which can draw a suggestion after the prompt of an empty input line)
  is that suggestion, not typed text, and is not part of the draft. The
  runner takes the input row's cell attributes from the terminal model it
  already keeps: an empty composer showing a suggestion reads as empty, at
  the checkpoint and when the line is read back after it is cleared for the
  quit (§ Stop and resume), and text typed before a dim tail is the draft
  alone. The prompt and the composer's edges are found from the text
  whatever its attributes, and an input row whose prompt glyph is itself dim
  is not readable. Every other agent's input row is read as text (codex's
  placeholder stays matched by `EmptyOnly`). The suggestion's appearance in a
  real Claude Code is not measured yet; the rule is modelled on dim-SGR
  rendering.
- **Restore.** After the resume is confirmed and before the runner sends
  `RunnerReplaced` (so before viewers flush the keystrokes they buffered,
  step 6 of § Stop and resume), the runner types the draft back into the
  input line **without submitting it**, as one bracketed paste where the
  agent supports it so that a newline in it cannot submit, then compares
  the input region with the captured text. A resume summary sent at once (a
  recovery, or an upgrade with `--now`; § The resume summary) is sent
  first, and the draft is typed after that turn ends.
- **Failure.** A draft whose comparison fails is not lost: every viewer
  shows `Unsent input could not be restored: ah session restart-capture <id>
--draft`, the command that prints the captured text. A draft that could not
  be read whole was never captured, so no command can print it: an upgrade
  leaves it in the running agent (it aborts with `draft-unreadable` before any
  key is typed, § Stop and resume), and a recovery, whose agent is already
  gone, restores none and logs that the draft was not readable.
- **Privacy.** The draft is the person's own text, so it is not redacted
  (that would corrupt it) and not part of the uploaded capture or the
  summary: it is kept in a separate 0600 file in the session's state
  directory and deleted after a successful restore.

### Generic signals

AH derives the activity record agent-agnostically wherever it can, from what
it already observes. "Verified" means observed on real traffic on
2026-11-03 (the session running this work: Claude Code 2.1.312 on ah 0.6.16,
and the lab sessions of § Process Model Today); "assumption" means designed
from the code or the specs but not yet observed.

| Signal                                                        | Feeds                   | Source                                                                                                                                                                | Status                                                                                                                                                                                                                                                                                                                                                                                                     |
| ------------------------------------------------------------- | ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Command relay: the agent's direct `ah-command-relay` children | `tool_executions`       | the command-trace shim rewrites every command the agent spawns into a relay (`ah-command-relay`); a relay that is the agent's child is a tool call the agent waits on | **verified for Claude Code 2.1.312 only**: a foreground Bash tool call is an `ah-command-relay` child of `claude`; other agents are assumptions in their declarations                                                                                                                                                                                                                                      |
| Relay keepers outside the agent's children                    | `background`            | a relay whose keeper outlived its relay (reparented to the session's command-tree supervisor), and the takeover server's registry                                     | **verified**: an auto-backgrounded Bash call's keeper was a child of the supervisor, and outlived Claude Code's own report that the task ended (130) by 8 min                                                                                                                                                                                                                                              |
| Agent children that are not relays                            | `watchers` (candidate)  | the process tree under the agent                                                                                                                                      | **verified** for Claude Code: a Monitor watcher is a direct `zsh` child of `claude`, not relayed; classification per agent (declaration)                                                                                                                                                                                                                                                                   |
| Supervisor children that are not relays                       | `background` (detached) | processes the agent's tree `setsid`-detached, which the subreaper adopted                                                                                             | **verified**: a `setsid nohup` job was a child of the supervisor                                                                                                                                                                                                                                                                                                                                           |
| Listening sockets in the agent's tree                         | `background` (servers)  | `/proc/<pid>/net` and the fd table (Linux), `lsof` (macOS)                                                                                                            | assumption                                                                                                                                                                                                                                                                                                                                                                                                 |
| The agent's hook events                                       | `turn`                  | `Stop`/turn-boundary hooks → `Session awaiting input` (recorder)                                                                                                      | **verified** (lab, Claude Code: `Session awaiting input: claude-stop-hook` after each turn)                                                                                                                                                                                                                                                                                                                |
| The LLM API stream, at the proxy                              | `turn`, `sub_agents`    | a turn has ended when the last response carries no unanswered tool call and no other request of the session is in flight; concurrent requests are sub-agents          | **not available on the fleet's local host**: in remote-proxy mode the local relay sees only `CONNECT` records (657 to `api.anthropic.com` in this session, no bodies, keep-alive connections carry many requests). Available where the stream is decoded: local-proxy mode, or the hub's `serve-remote`, which would publish per-session turn state to the session's daemon (LU-M5). Assumption until then |
| The PTY screen                                                | `ui`, `queued_input`    | the recorder's terminal model: the agent's idle-prompt pattern, menus and dialogs, the input line's contents                                                          | **verified** (lab): the trust dialog, the bypass-permissions dialog and the rate-limit menu were on screen and distinguishable; the native question pipe parked the rate-limit menu as `native-question:1`                                                                                                                                                                                                 |
| AH's own background registry                                  | `background`            | `ah agent list-background` (anti-halting)                                                                                                                             | **verified**: it listed a command AH moved to the background in this session                                                                                                                                                                                                                                                                                                                               |

> **Amended in LU-M5 (2026-11-08): how the runner reads the process tree.**
>
> - The runner lists the command-tree supervisor's descendants once a second
>   (Linux: `/proc`, walked down from the supervisor). It does not know the
>   agent's own pid: the agent runs below the inner launcher and, for some
>   agents, a proxy (§ Process Model Today). So a **tool execution** is an
>   outermost relay (one whose parent is not a relay) anywhere under the
>   supervisor's **main child**: the process the supervisor started, the
>   oldest of its children when first seen, and pinned by identity then; once
>   it has exited there is no main child. A relay is recognised by its argv,
>   the session's own relay path followed by `--exec <program> --`, not by its
>   executable link, which a replaced binary turns into `… (deleted)`. That
>   includes a relay a helper the agent started runs (an MCP server's shell),
>   which the agent waits on as it waits on its own, as the live monitor
>   already treats it (`ah_command_trace_proto::command_relay`).
> - Every **other child of the supervisor** is `background`: a relay keeper
>   left behind by a taken-over or auto-backgrounded command, and a `setsid`
>   job the supervisor adopted. The tree feeds `background` only where the
>   declaration observes it, since it does not see background work that stays
>   the agent's own child (today no declaration other than Claude Code's
>   does). For Claude Code the transcript task ledger owns both
>   `tool_executions` and `background`: what it reads decides the session
>   state (Session-Activity-States.md), and a relay it does not know of, such
>   as a shell an MCP server keeps running, must not hold that state, so the
>   tree feeds neither there.
> - Relays run only where the session has the `auto_background` takeover
>   transport and the shim sees the agent's spawns. Elsewhere a running tool
>   shows no relay, so `tool_executions` is observed only where both the
>   declaration names it and the relays run; otherwise it is **unobservable**
>   and blocks the checkpoint (§ Safe checkpoint), never read as empty. Claude
>   Code's transcript task ledger (Session-Activity-States.md) observes it
>   without relays. Before this, Codex, Grok and OpenCode sessions declared
>   `tool_executions` observable while nothing fed it, so a running tool read
>   as none.
> - A relay that cannot take its command over runs it in its own place
>   (`execve` in the same process: no answer from the recorder within 2 s, a
>   command sharing the controlling terminal, a duplicated standard stream).
>   The process then shows the command's argv, not the relay's, so the relay
>   sets `AH_COMMAND_RELAY_IN_PLACE=1` in the environment it passes to the
>   command (`/proc/<pid>/environ` keeps the exec-time environment), and the
>   tree reader counts the outermost marked process, or a relay, as a tool
>   execution. The marker is inherited by the command's own children, which
>   the "outermost" rule excludes, and a job it leaves for the supervisor to
>   adopt is background. The relay removes an inherited marker before it runs
>   anything, so a relay below an in-place command (Agent Harbor run by an
>   agent's command) starts a fresh scope. A process whose environment cannot
>   be read (another user's, a setuid program) or that rebuilt its own
>   (`env -i`, `sudo`) reads as unmarked and shows no tool execution; only the
>   turn then holds the checkpoint for it.
> - Relays exist only for shell-string commands (`interposes_on`). A tool
>   that execs a program directly or runs in the agent's own process shows no
>   relay, and only the turn, still `running` while it runs, keeps the
>   checkpoint closed for it.
> - Grok has no verified takeover harness, so its commands are never relayed
>   and its sessions reach no `eager` checkpoint until one is verified. Codex
>   and OpenCode reach one only with the takeover transport
>   (`interactive_background` enabled, not `mode = "monitor"`).
>   _Amendment (LU-M6 other agents, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ the takeover transport is necessary, not sufficient. No
>   declaration but Claude Code's has a `sub_agent_report`, so `sub_agents`
>   is unobservable for every other agent (§ Safe checkpoint) and their
>   sessions reach no `eager` checkpoint with it either, until a sub-agent
>   signal is declared and measured
>   (`issues/2026-11-14-live-upgrades-of-agents-other-than-claude-need-lab-measurements-and-a-sub-agent-signal.org`).
> - Only the native recorder runs the agent under the supervisor; the
>   passthrough recorder has no tree to read, and observes neither class
>   through it. macOS has no reader yet (`tool_executions` unobservable there
>   unless the ledger observes it).

The daemon reads the checkpoint from the runner's events, as follows.

> **Amended in LU-M5 (2026-11-08): how the daemon queries the checkpoint.**
>
> - Every runner publishes `session.activity.checkpoint { safe, blockers,
holds_since }` whenever the blockers of its activity record change (at
>   most once a second), for every agent. `blockers` names each reason the
>   record is not a checkpoint: `turn_running`, `tool_execution`, `sub_agent`,
>   `menu`, `dialog`, `question`, `unobservable:<field>`. `holds_since` is
>   when the condition began to hold, in the runner's clock, and null while a
>   blocker stands.
> - The runner does not publish the quiet period: it depends on the reader's
>   clock. The daemon decides a checkpoint is **reached** when the latest
>   report is safe and `holds_since` is 5 s old (`session_checkpoint_reached`).
>   A session with no report (an older runner) has an unknown checkpoint, which
>   an upgrade reads as not reached. The runner repeats an unchanged report
>   every 15 s, and a report older than 45 s (a runner that died, or was
>   replaced by one that publishes none) is not reached either. The runner's
>   and the daemon's clocks are compared, so a runner on another host whose
>   clock runs behind shortens the quiet period by the skew.
>
>   _Amendment (RA-M1a, agreed with the Single-Instance Work plan's verifier
>   ah-redundancy-audit on 2026-11-25, under AD-AREQ9 and
>   [Auto-Daemonization.md § Work that runs once per host](Auto-Daemonization.md#work-that-runs-once-per-host), R1):_
>   the daemon holding the runner's link records a report only when its
>   payload changes. It notes each unchanged repetition in memory
>   (`ah_rest_server::checkpoint_liveness`) and lays that time over the
>   recording's `checkpoint_reported_at` on its own session list and detail
>   responses. It records the latest repetition when the recorder disconnects
>   and when the daemon shuts down, so `holds_since` and a fresh report time
>   survive a daemon restart. Before, every repetition was an append to the
>   recording and a durable commit of the daemon's database, one per session
>   every 15 s on an idle host. **So the report is current only in the daemon
>   that holds the runner's link.** Everything else that reads the recording
>   sees `checkpoint_reported_at` move only on a change, at a disconnect and
>   at a shutdown: a server the session is streamed to (direct upstream reads
>   the recording) and a later reader of the file. 45 s after the last change,
>   such a reader finds an idle session's checkpoint not reached. A remote
>   consumer that needs the checkpoint asks the daemon holding the link. No
>   production path other than that daemon's reads it today. The repetitions
>   still go to the AHR uploader, whose sequence numbers must run on.
>
> - The runner samples its record once a second, so a blocker that appears and
>   ends between two samples does not restart the quiet period. A new runner
>   starts with the turn unobservable and reaches a checkpoint only after its
>   first turn-end hook.
> - `sub_agents` is observable only where something reports them: Claude
>   Code's transcript ledger, or the sub-agent hooks the passthrough recorder
>   receives. The native recorder without a session watcher refuses those
>   hooks, so there the class is unobservable and blocks the checkpoint.
> - The PTY screen feeds `ui` once a second, read between turns. A declaration
>   names the agent's idle prompt and how it frames it: a row that starts with
>   the prompt (`❯` Claude Code, `›` Codex), a `│ ❯ …│` box closed by a `╰…╯`
>   row (Grok), a `┃` block whose last row sits on a `╹▀▀▀` edge (OpenCode), or
>   a `>` row between two rules (agy). The last such row decides, because a
>   submitted message is echoed with the same glyph; a numbered option under
>   the glyph (`❯ 1. Yes`, `› 2) No`) is a dialog; the terminal model drops the
>   blank cells after an empty prompt, so a bare glyph is one. A question the
>   recorder's recognizer sees is a question; anything else is unreadable. An
>   agent whose idle prompt nobody measured (amp) has an empty pattern, so its
>   `ui` is unobservable and its session reaches no `eager` checkpoint (OD-19
>   (c)). The measurements are in
>   `specs/evidence/live-upgrades-lu-m5/idle-prompts.md`. A picker that leaves
>   the composer on screen (Grok's `/model`) reads as the prompt.
> - Listening sockets and the `ah agent list-background` registry add no
>   signal of their own. `background` is observed only where a declaration
>   observes it (today only Claude Code's ledger, which owns it). A listening
>   socket cannot tell a server the agent started from the agent's own (a
>   proxy, an agent's local server), so reading them would list the agent's
>   infrastructure as work to re-arm. The registry's commands are the relay
>   keepers the process tree already lists. Both stay assumptions until a
>   per-agent measurement makes `background` observable for that agent.
> - A turn-end or prompt-resumed hook boundary updates the record's `turn` for
>   every agent, not only for the one whose transcript ledger runs.

### The agent's own report, and discrepancies

Where an agent's declaration names a report (its task list, its hook events,
a status command), the runner reads it too. When the generic signals and the
agent's report disagree, the runner records a
`session.activity.discrepancy { field, generic, agent_report, detail }`
event and uses the **more conservative** value for the checkpoint (a running
tool in either source is running). A verified example: Claude Code reported
an auto-backgrounded task as ended (exit 130) while AH's relay keeper kept
its process running for 8 minutes.

### The restart capture (LU-AREQ9)

Before **every** restart (an upgrade, a supervisor restart, a recovery), the
runner writes a `session.restart.capture` event with the activity record at
the stop:

```json
{
  "kind": "session.restart.capture",
  "cause": "upgrade",
  "captured_at": "2026-11-03T10:15:02Z",
  "runner_generation": 3,
  "agent": { "software": "claude-code", "version": "2.1.312" },
  "background": [
    {
      "source": "relay-keeper",
      "pid": 3349414,
      "started": "…",
      "command": "just test-rust-package-focused ah-cli …",
      "cwd": "~/work"
    }
  ],
  "watchers": [
    {
      "source": "agent-child",
      "agent_kind": "Monitor",
      "command": "until grep -q …; do sleep 5; done",
      "started": "…"
    }
  ],
  "schedules": [{ "source": "agent-report", "kind": "wakeup", "at": "…", "prompt": "…" }],
  "ui": { "screen": "idle-prompt", "menu": null },
  "queued_input": ["…"],
  "agent_report": { "available": true, "detail": "…" },
  "discrepancies": 1
}
```

- **Sources**: the generic signals above, then the fields the agent's
  declaration adds. A field no source can observe for this agent is recorded
  as `"unobservable"`, never as empty.
- **Redaction**: commands, prompts and queued input pass through the
  session's secret shielding (Outbound Secret Shielding) before they are
  written; `ahp*_`-style tokens, environment values and arguments matching
  the shield's patterns are replaced by `[redacted]`. Environments are never
  captured.
- **When a restart is unplanned** (a crash or a reboot), there is no stop to
  capture at. The runner keeps the activity record in its manifest, updated
  on every change, and the recovery uses the last one written, marked
  `"stale": true` with its age.

### The resume summary

The first prompt the agent receives after the resume carries a short,
machine-generated summary of the capture, so it can re-arm or restart what
it needs:

```text
[Agent Harbor] This session was restarted (upgrade: claude 2.1.312 → 2.1.320) at 10:15:02.
Running when it stopped, now gone:
- background shell: just test-rust-package-focused ah-cli … (started 10:01, cwd ~/work)
- watcher (Monitor): until grep -q "^RC=" …; do sleep 5; done (started 10:03)
- scheduled wakeup at 10:40: "check the CI run"
Re-start or re-arm what you still need; do not repeat work already done.
```

- **Format**: plain text, one line per item, grouped as above. It is a
  system-authored instruction attributed to Agent Harbor
  (Agent-Session-Supervision.md §5), never text inside a person's prompt.
- **Size cap**: 2 KiB and 20 items; past the cap the summary says
  `… and N more (ah session restart-capture <id>)`, the command that prints
  the whole capture.
- **Delivery** depends on what the agent does by itself after a resume,
  which differs between agents and between releases of one agent ([OD-17](#od-17-when-the-resume-summary-is-delivered)):
  a release may re-arm its own watchers or schedules, and an agent stopped
  before the end of a turn (a crash, `--now`) may continue that turn
  without a prompt. Agent Harbor therefore measures this per agent and
  version and declares it (`resume_behavior` and `rearm`, § Per-agent
  declarations), and the summary is the generation's one §5 instruction,
  delivered by these rules:
  - It is sent only once the resumed agent is at its idle prompt with the
    turn ended. An agent that continues an interrupted turn by itself does
    so first; the summary never races it. Telling a brief idle prompt
    from a real turn end needs the declaration's `resume_behavior`, or,
    where that is unmeasured, the 5 s quiet period of § Safe checkpoint.
  - It omits the items the declaration says the agent re-arms by itself.
    The capture still lists them, marked `rearmed_by_agent`, and the runner
    checks after the resume that they came back. One that did not is a
    `session.activity.discrepancy` and is named in the summary after all.
  - For a recovery, it is merged with the §5 recovery instruction and sent
    as soon as the first rule allows, because the agent was working. The
    recovery instruction is then always sent when the capture is not empty.
  - For an upgrade at a checkpoint (`eager`, `--asap`), it is sent as its
    own attributed message immediately before the next prompt a person or
    manager sends, so an upgrade at an idle prompt never starts a turn by
    itself. If the input line holds a restored draft (§ Safe checkpoint),
    it is sent when the person submits that line, before it.
  - When the summary of a checkpoint upgrade still names a schedule or a
    watcher after the items the agent re-arms by itself are omitted, it is
    sent as soon as the first rule allows, as a recovery's is: the agent may
    have work due before anyone prompts it. This is the one case in which an
    upgrade at an idle prompt starts a turn. ☐ Not implemented: LU-M6 of
    [the Live Upgrades plan](../milestones/Live-Upgrades.milestones.org).
  - For an upgrade with `--now`, which stops the agent mid-turn, it is
    delivered as a recovery's is.
  - A field the declaration has not measured for this version is read
    conservatively: the agent re-arms nothing by itself, and the summary
    asks it to re-arm each such item only if it is not already running, so
    an agent that did re-arm one does not start it twice. When the agent
    starts a turn the declaration did not predict (or none where it
    predicted one), the runner records a `session.activity.discrepancy`.
  - The person's prompt is never edited. An empty capture sends no
    instruction.
- **Redaction**: the summary is built from the redacted capture only.

### Per-agent declarations

Each agent's spec carries one block, `## Live-upgrade declaration`, with these
fields and nothing else; `RecoveryCapability` (Agent-Session-Supervision.md
§6) carries the same fields for each tested version range, with a version
probe:

| Field              | What it declares                                                                                   |
| ------------------ | -------------------------------------------------------------------------------------------------- |
| `resume`           | the resume argv and where the native session id comes from                                         |
| `quit`             | how to ask the agent to exit at a checkpoint                                                       |
| `idle_prompt`      | the screen pattern of its idle input prompt                                                        |
| `turn_end_report`  | its own turn-finished signal (hook, notify, status event), if any                                  |
| `sub_agent_report` | how it reports sub-agents (hook, task list), if at all                                             |
| `background_store` | where it keeps background tasks, monitors, schedules and crons, and how AH reads them              |
| `watcher_classes`  | how its watchers appear in the process tree (for example "a non-relayed child shell is a Monitor") |
| `rearm`            | which classes the agent re-arms by itself after a resume, and how it re-arms the others when told  |
| `resume_behavior`  | whether a resumed agent starts a turn by itself, after a checkpoint stop and after a mid-turn stop |
| `draft`            | where its unsent input can be read whole (screen region or a draft store), and how to type it back |
| `quirks`           | anything else, with the versions it was seen on                                                    |
| `tested_versions`  | the version range the declaration was verified on, by which test                                   |

_Amendment (LU-M6 slice 2b part 2, approved by the manager agent-upgrades on 2026-11-11, under the operator's delegation):_ `quit` is the line the runner types at the
agent's idle prompt, submitted with Enter, as a single write to the agent's
terminal (Claude Code: `/exit`). An agent whose declaration has no `quit`
cannot be stopped for an upgrade, so its preparation aborts with reason
`quit-unknown` before it fences (§ Stop and resume, step 1).

The current declarations are summarized here; the agent specs are
authoritative:

| Agent       | `turn_end_report`                                                               | `resume`                           | `background_store` (watchers, schedules)                                                                                                                                                                                                                                        | Resume in code today                                                                  |
| ----------- | ------------------------------------------------------------------------------- | ---------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| Claude Code | `Stop` hook; sub-agents from the task ledger                                    | `claude --resume <id>`             | background shells are relay keepers (reparented to the supervisor) and Monitors are non-relayed shell children of `claude` (verified); neither survives a restart; scheduled wakeups and crons are agent state AH cannot see (assumption: readable only through the transcript) | ✓ `ah-core/src/session_forker.rs`, `ah-cli/src/session_resume_archived.rs`            |
| Codex       | `notify` `agent-turn-complete`, rollout `task_complete` (pending tools tracked) | `codex resume <id>`                | assumption: background terminals in the rollout                                                                                                                                                                                                                                 | ✓ same places                                                                         |
| Grok        | `Stop` / `StopFailure` / `StopCancelled` hooks                                  | `grok --resume <id>`               | assumption: none beyond the process tree                                                                                                                                                                                                                                        | ✓ `session_forker.rs`                                                                 |
| OpenCode    | root `session.status` idle (AH plugin)                                          | `opencode --session <id>`          | assumption: none beyond the process tree                                                                                                                                                                                                                                        | ✓ `session_forker.rs`                                                                 |
| AntiGravity | `Stop` hook                                                                     | `agy --conversation=<id>`          | assumption: none beyond the process tree                                                                                                                                                                                                                                        | ☐ restored by prompt replay today; LU-M6 adds the argv                                |
| Cursor CLI  | `stop` hook in `~/.cursor/hooks.json`; only the composer's screen is measured   | `cursor-agent --resume <chatId>`   | unknown                                                                                                                                                                                                                                                                         | ☐ no fork or archived resume (`session_forker.rs` refuses Cursor); no `quit` measured |
| Amp         | none (no hooks; `agent.end` not seen in the TUI)                                | `amp threads continue <thread-id>` | unknown                                                                                                                                                                                                                                                                         | ☐ no integration; Amp sessions use `new-sessions` until it has a turn-finished signal |

Two current behaviors this relies on and must change (LU-M5):

- Every hooked agent's idle event is labelled `claude-stop-hook`, and a native
  question parked by `native_tui_question_pipe` also emits `Session awaiting
input` (`<sid>:native-question:<n>`). The detector reads the event's _kind_
  (turn ended vs question pending), which LU-M5 adds as a field, never the
  label.
- Running tools are tracked only for Codex (`NativeTurnSettle`). LU-M5 makes
  `tool_executions` a runner-wide fact from the command relay for every agent.

A resumed newer agent may fall outside the version range its notification
tier is pinned to ([Agent-Notification-Channel.md § TUI injection](Agent-Notification-Channel.md)),
and so lose its turn-finished signal, after which the session can never
reach another checkpoint.

### Versions no declaration covers

Every agent release is outside its declaration's `tested_versions` until
the declaration is extended, so an upgrade to such a version is **probed**
first ([OD-20](#od-20-upgrading-to-an-agent-version-no-declaration-covers)).

- **What ships.** Agent Harbor ships, with its runtime payload, the scenario
  files of the scenario mock (`llm-api-proxy test-server`) that its own
  per-agent tests use, one set per declared agent.
- **What the probe does.** It runs the new executable in a scratch home and
  workspace against the mock, through those scenarios, and checks every
  declared field it can exercise:
  - `--version` answers;
  - the `turn_end_report` fires at a turn's end;
  - a tool call is a relay child;
  - a sub-agent is reported, where `sub_agent_report` says so;
  - a background command and a watcher appear as `watcher_classes` says;
  - `quit` exits;
  - `resume` resumes the conversation (the mock receives the earlier
    turns), with the `resume_behavior` and `draft` restore declared.
- **Pass.** The upgrade proceeds, and the version is recorded as `probed`
  (not `tested`) in the session's events and in `ah upgrade status`. The
  probe also records the `resume_behavior`, `rearm` and `draft` behavior it
  measured for the new version, which then drive the resume summary and the
  draft restore for that version in place of the declaration's values.
- **Fail.** The session stays on its version and shows `pending agent …
(probe failed: <check>)`, and the failed check is recorded.
  - **Unavailable (amended in LU-M5, 2026-11-08).** A host that cannot run the
    scenario (it has no scenario driver) shows `pending agent …
(probe unavailable)`. That is neither a pass nor a failure of the new
    version: the session stays on its version, and the answer is not cached,
    so a host that gains a driver probes again. The `--version` check always
    runs for real, in a scratch home with the environment dropped and a
    timeout; a build that fails it fails the probe whether or not a driver
    exists.
  - **Unavailable per check (amended in LU-M5, 2026-11-09, decided by the
    manager).** A host with a driver can still be unable to exercise one
    check for one agent: agy's hooks run none against the mock, so it has no
    `turn_end_report` reading, and a declared signal that the scenario does
    not exercise (`background_command` and `watcher_class` for Claude Code)
    has no reading either. Such a check is
    `ProbeUnavailable` **for that check**, and the driver gives the reason. It is
    never `false` (the executable did not fail it) and never skipped (a
    declared signal that nothing observed would otherwise pass). A version
    whose required checks include an unavailable one is treated as
    **untested**: the session stays on its version and shows the probe as
    unavailable for that check, no live upgrade happens on it, and the answer
    is not cached. A check that fails still names itself
    first (`probe failed: <check>`), so one unavailable check does not hide
    a failure of a later one. A `turn_end_report` reading counts only when
    the turn reached the idle prompt; a hook that fires on a turn that
    never ended is not a reading.
  - **The sub-agent check (NI-M5, 2026-11-13).** Claude Code's
    `sub_agent_report` is the task ledger (Session-Activity-States.md
    § The task ledger, T1 and T4), measured against real Claude Code 2.1.312
    in the NI-M5 lab. The driver exercises it with a scenario of its own, in
    a scratch home and against a mock of its own: the agent's main turn
    starts a background sub-agent through its `Agent` tool, and the
    transcripts it writes, replayed through the ledger as the recorder reads
    them, must hold that one sub-agent after its launch, and the line that
    first notifies its end must be the one that ends it. The check gives a
    verdict only on a turn that ran through: the agent answered the launch
    at its idle prompt and a task notified, so the transcripts hold what the
    ledger is judged on. Then a sub-agent the ledger does not count, or does
    not end at its notification, fails the check. A turn that did not get
    that far (an agent that never drew its prompt, a dialog the lab did not
    expect, a mock that answered otherwise) and a lab that cannot run the
    scenario leave the check unavailable, with the reason: neither says
    anything certain about the ledger. An agent the lab drives no sub-agent
    for has no reading.
- **Recoveries**, which must start some executable, use the current one only
  if it passed the probe, else the recorded one. If the current one failed
  and the recorded one was removed (§ When an old version may be
  collected), the recovery stops at
  `recovery_blocked(no_admissible_executable)` and shows why;
  `ah upgrade <agent> --now --no-probe` moves it to the current one.
- **Cost.** A result is cached per executable identity (the canonical
  file's size, modification time, device and inode), so one probe serves every
  session on the host, and the cache is a 0600 file in the host's state so it
  survives a restart. A file that cannot be read is an empty cache.
- **Overrides.** `ah upgrade <agent> --now` does not skip the probe; `--no-probe`
  does, for an operator who accepts the risk.

## Agent Upgrades

Serves: LU-AREQ3, LU-AREQ4.

### Detecting a pending upgrade

At launch the runner records, in its manifest
([Daemon-Hot-Upgrades.md § Session Runner Manifest](Daemon-Hot-Upgrades.md#session-runner-manifest)),
its own build identity, and beside the manifest an `agent` record (the
agent file below):

- `software`: the agent, as its command name (`claude`, `codex`, `agy`, …);
- `executable`: the agent executable the launch resolved, and
  `canonical_executable`, that path with its links resolved;
- `identity`: the canonical file's size and modification time, and on Unix
  its device and inode, so that an install that overwrites the same file
  (`npm i -g` behind a stable `cli.js`, `cargo install` over
  `~/.cargo/bin/<name>`) is told from the file the session started;
- `version`: the version the launcher detected (the `agent_version` the
  recorder already stores), absent when it detected none;
- `resolution`: what the launch resolved the agent from: the agent's
  override variable and its value when set, the real user home, and the
  `PATH`, as the launch had them.

The executable is resolved by the process that **launches the agent**, not
read from the runner's own command, which is often `ah` itself (`ah agent
record … -- ah claude --no-record …`). There the agent is resolved by that
inner `ah <agent>`, through the table the daemon recomputes with, so it
records what it resolved: the runner names the session's agent file in its
child's environment (`AH_RUNNER_AGENT_FILE`: `{session_id}.agent.json` in
the default manifest directory, wherever the manifest is, written 0600 on
Unix), and
the inner launch writes the `agent` object there once its executor has
resolved the agent. The daemon finds it by the session id alone. When the
runner's command is the agent itself (no inner launch: a command not named
`ah` or `agent-harbor`), the runner records the file it spawns, with what a
new launch would resolve from the same environment, before it spawns it.
Either way the resolution inputs are the environment the agent is launched
from: the runner's, with its `--env` overrides applied (the last of a
repeated variable winning, case-insensitively on Windows). The runner creates the file empty, and only
the first launch that finds it so writes it (a launch that resolves nothing
writes a value no reader takes for a record): the agent and everything it
starts inherit the variable, so a nested `ah` launch inside the session, or
a re-run inside a local sandbox, would otherwise overwrite the session's
record. The inner launch may be the runner's child or its grandchild (the
runner's command supervisor forks it), so the claim, not the process tree,
decides. A launch that records nothing (an agent in a devcontainer or VM),
and a runner that spawns something other than `ah` and records nothing,
close the claim the same way. The runners directory and its parent must be
this user's and writable by no one else; under a parent like `/tmp`
(`AH_SOCKET_DIR=/tmp`) the runner writes neither file, and logs why. A devcontainer or VM
launch records nothing: its agent runs an executable this host's resolution
does not see. A runner started inside a runner of the same session (whose
environment already names that session's agent file) leaves the files to the
outer one. A session without
that file (a runner that predates it, or a launch that resolved no local
executable) has no pending upgrade: nothing tells what its agent runs.

Every recorded session's runner writes its manifest, at the default path of
[Daemon-Hot-Upgrades.md § Session Runner Manifest](Daemon-Hot-Upgrades.md#session-runner-manifest)
unless `--runner-manifest` names another, and removes it, with the agent
file, when it exits.

The daemon recomputes what a **new** launch of each running session's agent
would resolve now when it lists or shows the session: at most every 10
minutes per session, and at once after the activation store's current
version changes. (A recheck that runs without a read, which the `eager`
policy needs, comes with it.) _Amendment (LU-M6 slice 3c, approved by the operator (Zahary) on 2026-11-14, via the manager agent-upgrades):_
the `eager` trigger looks at each running
session every 30 s and acts on the judgement the daemon holds. A judgement
stands for 10 minutes, whoever asked for it (a session list or `ah upgrade
status` read judges the session too), so an agent installed after the last
judgement is acted on within 10 minutes and one tick of the install, not at
once; a test that installs an agent must do so before anything reads the
session through the daemon. It uses the resolution every agent launch uses
(`crates/ah-agents/src/binary_resolver.rs`: `launch_resolution`, through
which every executor resolves its binary), fed the recorded `resolution`
rather than the daemon's own environment: the override when one was set,
then `~/.local/bin`, `~/.cargo/bin`, `~/.npm-global/bin`, pnpm's directory
and `~/bin` of the recorded home, then the recorded `PATH`. Antigravity's
launch reads only its override, as written, and `PATH`; an empty override
resolves to nothing. OpenCode's also tries its dev-shell alias
`opencode-local` on `PATH` when nothing else resolves. Codex's resolution
runs each `codex` on `PATH` with `--version` to pick the newest; the daemon's
recheck does not (the security requirement below), and `ah upgrade status`
runs it once per distinct recorded `resolution`, not once per session. (The agent catalog's resolver,
`crates/ah-core/src/agent_binary.rs`, is not the one launches use.)
A `home-switch` changes the profile directories those name.

A session has an **upgrade pending** when a new launch would run another
file: the canonical path a new launch resolves differs from the recorded
`canonical_executable`, or it is the same path and its `identity` differs.
A path under `/nix/store` never changes in place, so it is the same file
whatever the store's own deduplication with hard links does to its
inode. Elsewhere the inode counts: an npm package keeps a fixed
modification time, so a reinstall of the same size changes only that.
A Nix profile switch changes the store path behind the same profile link,
so canonical paths are compared, not the paths as written. The pending
state reads `claude 2.1.312 → 2.1.320`: the new version is the new
executable's `--version`, probed as the launcher probes it, and a version
that is not known (a probe that fails, a session that reported none) reads
`?` (`pending agent 2.1.312→?`). A resolution that finds nothing (the
agent was uninstalled) is not an upgrade, and leaves the session alone.

**Security requirement: the daemon's recheck runs nothing a record names.**
The agent file lives where the session's own agent can write it (an
unsandboxed agent runs as the user; a sandboxed one may still reach the
runners directory), so its recorded override and `PATH` are the agent's to
choose. The daemon's recheck therefore never executes a path the record
names or that resolving its inputs finds:
_Manager decision (agent-upgrades, 2026-11-06), recorded in
`issues/2026-11-06-the-agent-record-a-daemon-probes-is-writable-by-the-agent.org`._

- It decides pending from the file comparison alone (paths, `stat`, links
  resolved), and shows the new version as `?` (`pending agent 2.1.312→?`).
- For Codex, whose launch runs each `codex` on `PATH` with `--version` to
  pick the newest, it compares the recorded file against the first `codex`
  `PATH` names, without running any. Because the launch may have picked a
  later one, the recorded file still being one of the `codex` on `PATH`,
  unchanged, is no upgrade; an override or a preferred directory still
  decides alone, as it does for a launch. (Refines the manager decision:
  without it a session whose older `codex` comes first on `PATH` would read
  pending for good.) The cost is a miss: a newer `codex` installed in another
  `PATH` directory while the recorded one stays is not marked; only
  `ah upgrade status`, which ranks the candidates, shows it. For Codex the
  recheck may therefore miss an upgrade, because the daemon does not run the
  `PATH` candidates' `--version`. That is a safe false negative: a session
  whose upgrade is missed stays on its agent and is upgraded once the check
  sees it or `ah upgrade codex` is run; the check never reads an upgrade that
  is not there. The `eager` policy acts on a Codex session like any other.
- It reads the agent file without following a link, without blocking (a
  FIFO put in its place is refused), as a regular file of at most 64 KiB;
  and a list or detail read waits at most 2 s for the recheck before it
  answers without the marks, so a stalled filesystem holds up no read. A
  session already being judged is not judged again until that judgement
  returns (it reads unmarked meanwhile), so a judgement that hangs, on a
  filesystem the agent controls, holds one thread rather than one per read.
- The new version is probed only by an explicit `ah upgrade status`, which a
  person runs and reads.
- A test proves it: a recheck over a record whose override and `PATH` name
  executables that leave a mark when run finds the upgrade pending and leaves
  no mark.

What a recheck may trust beyond this, before the `eager` policy relaunches
agents from it, is still open in that issue.

An Agent Harbor update alone never restarts a running agent ([OD-14](#od-14-whether-an-agent-harbor-only-update-restarts-agents)): agents
are restarted only when their own version is upgraded. Because the runner
owns the agent's PTY, replacing it costs an agent restart, so a runner that
is not on the current installed version is replaced only when its agent
restarts anyway: an agent upgrade (by policy or by `ah upgrade <agent>`), or
a crash or reboot recovery. Each of those starts the new runner from the current
build (§ Stop and resume). The daemon and the viewers move to a new Agent
Harbor build at once (§ Daemon replacement, § Viewer Upgrades). `ah upgrade
status` shows such a runner as `runner behind`, which is information, not a
pending upgrade.

### Policy

```toml
[upgrades]
# What happens to running sessions when a new third-party agent executable
# is installed. Serves LU-AREQ3.
agent-policy = "new-sessions"   # "new-sessions" (default) | "eager"; the fleet sets "eager"
# How long an upgrade at a checkpoint may wait for background work and
# watchers to end before it proceeds and captures them (OD-15).
wait-for-background = "0"
# Per agent, overriding agent-policy.
[upgrades.agents.codex]
policy = "eager"
```

`new-sessions` leaves running sessions alone; they show the pending upgrade
(§ Display) and keep their executable until they end or someone runs
`ah upgrade <agent>`. `eager` upgrades each at its next safe checkpoint, and
waits for one indefinitely, showing `waiting for checkpoint`;
`ah upgrade <agent> --now` is the way out ([OD-7](#od-7-how-long-an-eager-upgrade-waits-for-a-checkpoint)). The default is
`new-sessions`, because restarting a person's agent unasked is surprising
outside a managed fleet; the fleet's configuration sets `eager` ([OD-2](#od-2-the-default-agent-policy)).

### Safe checkpoints

Serves: LU-AREQ3. Defined once for every restart in
[§ Session Activity, Checkpoints and Restart Capture](#session-activity-checkpoints-and-restart-capture):
an upgrade waits for a `checkpoint` there, and the capture and resume summary
of that section are part of every stop and resume below.

### Stop and resume

Serves: LU-AREQ3, LU-AREQ4, LU-AREQ7.

The **old runner** drives the replacement, because it is the only process
that holds everything the new one must inherit: the full launch environment
(including secrets and `SSH_AUTH_SOCK`, which the launch capsule keeps only
as an allowlist and secret references, Agent-Session-Supervision.md §3), the
workspace, sandbox and mounts it provisioned, the account and credential
selection of its `llm-api-proxy` relay, and the follower connections.

1. **Prepare.** The daemon asks the runner `PrepareUpgrade { target_agent,
target_runner }`. The runner waits for a safe checkpoint (§ Safe
   checkpoints; with `ah upgrade <agent> --now`, the current tool call is
   interrupted first), captures the native session id, and writes the restart
   capture (§ The restart capture). It **copies the
   agent's native session files** (transcript, rollout, database) into the
   session's state directory, so a rollback can restore what the new
   executable may migrate. _Amendment (LU-M6 slice 2b part 1, approved by the manager agent-upgrades on 2026-11-11, under the operator's delegation): the spec named the
   pieces but not these seams._ The native session id is the one the
   recording's native-session ledger (`recorded-native-sessions.jsonl`) lists
   for this session and agent; a recording whose ledger lists none cannot be
   resumed or rolled back, so the runner **aborts** the preparation with
   reason `native-session-unknown` (it also aborts with `copy-failed` when
   the files cannot be saved) and neither fences nor retries. The session's
   state directory is `{id}.{generation}.upgrade/` beside the runner manifest (0700; `generation` is the preparing runner's, so the directory of an upgrade that has just resumed, which the old runner deletes, is never the one the new runner's own next preparation writes):
   `restart-capture.json`, and under `native/` the copied files (the
   transcript and the directory of the same stem beside it; links are not
   followed) with `native-session.json` listing each original and its copy.
   The runner answers the daemon with `UpgradePrepared { outcome, detail }`
   on the recorder's control connection: `fenced`, or `aborted` with the
   reason. An abort for input is answered at once, and the runner, which
   waits for the next checkpoint, answers again when it fences. The daemon
   sends `PrepareUpgrade` to a session at most once for each pending change
   (the change is the file a new launch would run, with its identity), so a
   repeat of the request never starts a second preparation either.
2. **Fence.** The runner writes `session.upgrade.started { from, to }` and
   sends every follower `RunnerReplacing { generation, reason: "upgrade",
from, to }`. From this frame on, viewers draw the placeholder
   (`Upgrading <agent> <from> → <to> — the conversation resumes`) and buffer
   keystrokes instead of sending them. Input that reaches the runner after
   the checkpoint and **before** the fence aborts the transition: the input
   is delivered to the agent, and the runner waits for the next checkpoint.
   The fence is the epoch advance of Agent-Session-Supervision.md §7.5. _Amendment (LU-M6 slice 2b part 1, approved by the manager agent-upgrades on 2026-11-11, under the operator's delegation):_ "reaches the runner" is a write to the agent's terminal by any
   path (a keystroke at the runner's own terminal, a follower's keystrokes, the
   daemon's injected input), counted where the runner writes to the PTY; the
   checkpoint is the moment the quiet period completes, so keystrokes typed
   during the quiet period do not abort. The comparison and the raising of
   the fence are one step, so a write lands on one side of the fence. Input
   that arrives **after** the fence (from a sender that does not know it) is
   still delivered to the agent, nothing being dropped, and is counted; what
   step 3 does about it is for that step to say. `RunnerReplacing` goes to the
   followers connected at the fence and is not kept in the backlog replayed to
   later attachers.
   _Amendment (LU-M6 viewer gap, approved by the operator (Zahary) on 2026-11-14, via the manager agent-upgrades):_ the viewer's side of the
   fence, for a viewer of the runner's own
   session socket (the local route), is this:
   - **Placeholder.** On `RunnerReplacing` it holds the agent's output off the
     terminal (the screen model keeps following it) and draws the placeholder
     over the dimmed last screen: the session title and `Upgrading the agent
<from> → <to> — the conversation resumes`. The frame carries the versions
     and not the agent's name, so the line says "the agent"; a version the
     runner did not know (`?`) is left out of the line. The viewer's own
     commands that need the screen (the palette, the AH TUI) wait while it
     stands, and a viewer upgrade (§ Viewer Upgrades) does not start.
   - **Keystrokes.** The viewer keeps what the user types in order and sends
     none of it while the placeholder stands: not to the runner being replaced
     (it would be a write after the fence, which step 3's quit may then lose),
     and not to the new runner before the viewer is connected to it. The
     keys go out, in the order typed, when the placeholder is lifted.
   - **A new frame, `RunnerReplacingAborted { generation, reason }`,** appended
     to `TaskManagerMessage` after `UpgradePrepared`, is sent by the runner to
     its connected followers when it aborts a transition after the fence (the
     failures of step 3's first amendment: `handoff-write-failed`, an argv
     that cannot be derived, a composer that is not cleared), together with
     the release of the fence and `session.upgrade.aborted`. Like
     `RunnerReplacing` it goes to the followers connected now and is not
     kept in the backlog. A viewer that holds the placeholder of that
     `generation` lifts it, repaints the agent's screen from its model and
     sends the keys it held, to the runner that stayed. The daemon is not
     sent it: it is told by `UpgradePrepared { aborted }`.
   - **Keystrokes in flight.** The viewer's own queue holds the keys until the
     connection's writer has taken them, and a key that the writer read but could
     not send, or that was still in its pipe when the stream ended, is returned
     to the front of the queue, so none is lost across a gap. What can still be
     lost is a key the runner being replaced had read before the fence and not
     yet written to the agent, and bytes a socket accepted before the runner
     closed it: a write to a socket does not show that its peer read it, and
     nothing before the fence can be told apart from it.
   - **Known gap.** A viewer that attaches after the fence and before the old
     runner closes its connections is not told of the fence (it is not kept in
     the backlog, above), so it takes the close for the session's end. Recorded
     in `issues/2026-11-11-a-viewer-that-attaches-during-the-fence-sees-the-session-end.org`;
     not fixed in LU-M6's viewer gap.
3. **Stop the agent.** The runner asks the agent to exit by its own quit
   command (the declaration's `quit`, § Per-agent declarations), waits up to
   30 s, then lets the command-tree supervisor retire the tree. Everything in
   the agent's tree ends with it: background shells and their relay keepers,
   watchers, detached processes the subreaper adopted, and the commands the
   old runner's takeover server holds (moving these to the new runner instead
   is a later step, [OD-15](#od-15-whether-a-policy-may-wait-for-watchers-and-background-work) (c)). That is why the capture lists them as "now gone". The agent's exit
   after `RunnerReplacing` is **not** the session's exit: a `--launched`
   viewer reports an exit status only on an exit with no `RunnerReplacing`
   since the last `RunnerReplaced`, so the pane and its launcher stay up.
   When a rollback fails and the session ends `interrupted`, the viewer exits
   with status 75 (`EX_TEMPFAIL`) and prints the native resume command.
   _Amendment (LU-M6 viewer gap, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ no `RunnerReplaced` frame exists (step 6), so the viewer reads
   "since the last `RunnerReplaced`" as "since it last connected to a runner
   that served it", and the rule as follows. The runner tells followers the
   session ended only by its exit frame (`PtyExit` or `ExitStatus`), which it
   sends for the exit that is the session's end and not for the exit that is
   the hand-over (the runner closes the connections without one). An exit
   frame always ends the viewer, with that status, also after
   `RunnerReplacing`: a Stop cancels the hand-over, and the runner then reports
   the agent's exit as any session's. A stream that ends with no exit frame
   after `RunnerReplacing` is the hand-over and not the session's end; with no
   `RunnerReplacing` it is a session that ended with no reported status, as
   before. A viewer that cannot reach a new runner within its reconnect window
   (step 6) says that no new runner answered, and ends with status 75, rather
   than reporting the unreported-status failure (1): the session may still
   resume or be recovered, and the viewer cannot tell. _Amendment (LU-M6 viewer
   gap, approved by the operator on 2026-11-12, via the manager
   agent-upgrades):_ this holds for every viewer, `--launched` or not; it
   replaces "ends with status 75 if it is a `--launched` viewer ... a viewer that
   is not `--launched` ... exits 0". The other ends of an attach that is not
   `--launched` still exit 0.
   _Amendment (LU-M6 slice 2b part 2, approved by the manager agent-upgrades on 2026-11-11, under the operator's delegation):_
   - **Order.** At the fence the runner derives the resume argv (step 4) and
     writes the hand-off file, and only then types the quit, so a runner that
     dies during the stop leaves the daemon what its recovery reads (§ Failure
     and rollback).
   - **The stop.** The quit is written as one write to the agent's terminal and
     the 30 s count starts there. When it ends with the agent still running,
     the runner retires the tree with the termination its own Stop uses
     (`SIGTERM`, then `SIGKILL` after that termination's grace).
   - **Late input** (a turn ended after 30 s; approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades). Input that reached the agent after the fence (the gate's
     late writes) was delivered, so the agent may be mid-turn or have text in
     its composer. The quit is typed anyway; if the agent has not exited in 30 s
     the retirement ends the turn, which resumes from the transcript like any
     other mid-turn stop (`resume_behavior`). The count is written to the log.
   - **The exit is the hand-over.** The agent's exit while the stop is under way
     sends the followers no `PtyExit`, the daemon no `ExitStatus` or terminal
     status, and records no exit state: the followers keep the placeholder.
     _Amendment (LU-M6 slice 3c, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_
     the launch that hosts the old runner (`ah <agent> --detach`, or a recorded
     `ah <agent>`) settles the session when its recorder returns: the row's
     status, the stored report, `session.finished` and the release of the run
     directory. A recorder whose agent's exit was the hand-over leaves the
     launch **nothing to settle**, whether the runner ends 0 (the new runner
     confirmed its resume) or 75 (the rollback's runner did, § Failure and
     rollback): the session did not end, and its row stays `running` for the
     runner that carries it on. A rollback that failed leaves the launch the
     terminal status `interrupted`, which it keeps as it keeps any recorder's.
     Found by `eager_upgrade_resumes_conversation_claude`, where the old runner's
     exit ended the row `completed`: `ah upgrade status` and `ah session list
--running` lost the session, and `ah session prompt` tried to resume it by
     forking its workspace. The runner that ends the session settles it
     instead: a runner that adopted a session (the new runner, or the rollback
     runner) takes over the launch's settlement. It writes the run directory's
     owner marker with its own pid, so the marker names a runner that lives, and
     when its agent ends the session it finishes the launch's report, publishes
     `session.finished` and ends the row; a runner that stands down, or hands
     over again, settles nothing. What is not built: the agent's final message
     of a detached run is recovered from the launch's log, which the adopting
     runner does not write, and a run whose adopting runner dies leaves its
     report `running` (the daemon still ends the row `interrupted`):
     `issues/2026-11-12-the-final-runner-of-an-upgraded-detached-launch-settles-no-report-or-finished-notification.org`.
   - **Runners that cannot be replaced** answer the daemon `aborted`, before
     the fence, with a reason: `quit-unknown` (the declaration names no quit),
     `resume-unsupported` (the runner's command is not an `ah <agent>
--no-record` launch the resume argv can be derived from),
     `embedded-viewer` (the recorder draws its viewer in its own process: it
     is the viewer, and a viewer is not replaced) and `private-session-socket` (the
     recorder is nested in another and serves a socket of its own).
     _Amendment (LU-M6 unit-hosted runners, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ the reason `unit-hosted-runner` (the runner is a
     transient `ah-runner-*` user service, which would stop a successor that
     is its child) is withdrawn: such a runner starts its successor as a unit
     of its own (step 4, "Where the program comes from"), so it is replaced.
     _Amendment (LU-M6 hand-off fields, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ and `sandbox-not-adoptable` (the launch runs its
     agent in a sandbox, or whether it does cannot be told from the runner's
     command). The sandbox and its mounts are provisioned by the runner's
     command, the inner `ah <agent>` launch, and die with the agent, so the
     resume argv of step 4 would provision a new sandbox rather than adopt
     the old one, losing what only the old one held (an overlay's upper
     layer). Until a backend's sandbox can be adopted (§ Open questions,
     "Sandboxed sessions") the hand-over is refused for every sandboxed
     launch, and the hand-off's sandbox and mount identities stay empty.
     Agent launchers sandbox by default, so this leaves only `--no-sandbox`
     launches (and those whose native bypass flag turns the sandbox off)
     replaceable until then.
     _Amendment (LU-M6 slice 2b part 2 review fixes, approved by the manager agent-upgrades on 2026-11-11, under the operator's delegation):_
   - **The composer is emptied first.** The quit is a line typed at the idle
     prompt, so text already in the composer would become part of it
     (`<draft>/exit` submitted as a prompt). After the fence, and before the
     quit, the runner writes the declaration's `clear_input` keystrokes (the
     quit's `clear_input`: the keys that empty the agent's input line) and
     waits up to 3 s for the input line to read empty with the declaration's
     `draft` method. A draft read at the checkpoint is already kept (step 6),
     so nothing is lost; text typed later, or a draft that was not readable, is
     cleared too. When the line does not read empty the transition aborts:
     `session.upgrade.aborted { reason: "composer-not-cleared" }`, and the quit
     is never typed.
     _Amendment (second review, a product-level choice: an upgrade that aborts for a long draft; approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ the keys are
     written only to a line the runner reads whole (empty, or one row of text).
     A line the screen shows only in part (more than one row, a collapsed
     paste) aborts with `draft-unreadable` **before any key is typed**, since
     clearing it could destroy text that was never kept. The line must read
     empty on two samples at least 200 ms apart before the quit is typed (a
     redraw in progress is not an empty line). When the transition aborts after
     keys were written, the text the runner cleared is typed back as one
     bracketed paste before the state directory is deleted; when the line does
     not then read as that text (it was altered, or cannot be read), the draft
     is kept in the state directory (`{id}.{generation}.upgrade/draft/`) and the
     log says where.
   - **A failure after the fence and before the quit aborts the transition.**
     When the hand-off cannot be written (`handoff-write-failed`), the resume
     argv cannot be derived or the composer is not cleared, the runner deletes
     the hand-off file and the upgrade state directory, releases the fence
     (a later `PrepareUpgrade` runs), records `session.upgrade.aborted
{ reason }` and answers the daemon `UpgradePrepared { aborted, reason }`
     again. _Amendment (LU-M6 viewer gap, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ the followers' placeholder is lifted by
     `RunnerReplacingAborted`, which the runner sends to its followers at the
     abort (step 2), so the viewer needs no other frame. (This replaces "the
     viewer-side handling of `RunnerReplacing`, which is an open issue".)
   - **Every exit deletes what was not handed over.** A runner whose session
     ends in any way other than the hand-over (the agent exits on its own while
     the stop is under way, a Stop, a signal) deletes the hand-off file and the
     upgrade state directory it wrote: the hand-off carries the launch
     environment, secrets included.
   - **A stop request cancels the hand-over.** A `Stop`, a termination signal
     or the daemon's shutdown reaching the runner after the fence ends the
     session normally: the agent's exit is then the session's exit, the
     hand-off file is deleted and no new runner is started. Only the exit that
     the runner's own quit, or its own retirement after the 30 s, causes is the
     hand-over.
4. **Start the new runner.** The old runner spawns the new runner from the
   current build with `ah agent record --adopt <handoff file>`, outside its
   own process group, in the parenting model of § Who starts the runner. The
   0600 hand-off file carries the environment, the session id, the next
   `runner_generation`, the workspace, sandbox and mount identities to
   **adopt** (not provision again), the PTY size, the account selection, and
   the resume argv. The resume argv is the agent's resume command plus the
   launch's agent flags with **initial-prompt arguments removed** (a
   positional prompt or `-p`), so nothing is submitted twice. The runner's
   command is usually an inner `ah <agent>` launch, which injects the
   agent's identity flag itself (Claude Code's `--session-id`, pinned for the
   proxy's session correlation), so the runner's argv never holds it. The
   resume therefore passes the agent's own resume option to that launch
   (`ah claude … -- --resume <id>`), and a launch that resumes the
   conversation it pins adds neither `--session-id` nor `--fork-session`:
   Claude Code continues the session under its own id, and the launch's
   monitor bootstrap names that id. The new runner takes the session the
   resume continues from that argv (`-- --resume <id>`, as the `ah claude`
   launcher does) and has its recorder follow it (`--resume-native-session`):
   its transcript exists before the new runner starts, so the session watcher
   follows it only when told to (AHR-Event-Fusion, "Native Session Ownership
   Invariant"), and while it follows no transcript the task ledger's classes
   are unobservable (Session-Activity-States.md T0), so the resume of an
   agent that writes nothing on resume would never be confirmed. Reading it
   from the argv, not from a new hand-off field, serves a hand-off written by
   the build before.
   _Amendment (LU-M6, proposed 2026-11-13, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades; it follows from rule T0 and
   changes no behaviour a person sees)._ _Amendment (LU-M6 slice 2): the original
   text had the runner remove the identity flag from its own argv, which does
   not hold for the inner-launch shape. Approved by the manager agent-upgrades
   on 2026-11-10, under the operator's delegation._
   _Amendment (LU-M6 slice 2b part 2, approved by the manager agent-upgrades on 2026-11-11, under the operator's delegation):_
   - **Where the program comes from.** The new runner, and the program of the
     resume command, are the `target_runner` of `PrepareUpgrade`: the **`ah`
     launcher executable of the current build** (`<runtime root>/bin/ah`), an
     executable file, not the build's runtime root. The daemon sends it only
     for a build that has one; a request that names none uses the old runner's
     own executable. A `target_runner` that is not an executable file aborts
     the preparation before it fences, with reason `target-runner-unusable`.
     The successor is started with the detached-spawn primitive the daemon
     uses (`setsid`, no terminal, its log appended to the run directory), so it
     is in a process group of its own.
     _Amendment (LU-M6 unit-hosted runners, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ a runner that is itself a transient `ah-runner-*`
     user service (§ Who starts the runner) starts its successor, and a
     rollback runner, as a unit of its own instead, named for the new
     runner's generation (`ah-runner-<session-id>-<runner_generation>`, rule
     1 there), with its log appended to the same file. A child of the old
     runner would be in the old runner's unit, and the user manager stops
     everything in a unit when its main process exits
     (`KillMode=control-group`), which the old runner does once the new one
     has resumed. The unit is `Type=exec`, so `systemd-run` returns once the
     new runner is executed. Its environment is the old runner's, without
     the variables a detached spawn drops and without those the user manager
     sets for the old unit (`INVOCATION_ID`, `JOURNAL_STREAM`, …). It is
     passed as rule 2 of § Who starts the runner says, for the first launch
     and for a successor alike: the NUL-separated file in the session's run
     directory, which the new runner reads and deletes, so a value with a
     line break, or one that is not UTF-8, arrives unchanged. systemd's
     `EnvironmentFile` format cannot carry such values and is not used. The
     unit's name is recorded in the new runner's manifest (rule 5).
     The old runner knows the new one by its unit and its main process's
     start time, and stops it through the user manager (`systemctl --user
kill`), never by pid or process group: the manager reaps a unit's main
     process at once, so its pid can name another process.
   - **What is removed from the argv.** The launch is parsed with the `ah
<agent>` command's own definition: its positional prompt and
     `--prompt-file <path>` are removed; every argument after `--` stays; the
     agent's own resume of the native session id, rendered from its entry in
     the recovery capability registry
     ([Agent-Session-Supervision.md §6](Agent-Session-Supervision.md#6-versioned-recovery-capability-contract);
     the `resume` of its declaration, § Per-agent declarations), is appended after the `--`
     (`-- --resume <id>` for Claude Code, `-- resume <id>` for Codex), after
     any `--` arguments the launch already had,
     except an earlier selection of a conversation among them: the launch of
     a runner that a hand-over started carries a `--resume`, and it is replaced,
     not repeated. _Amendment (review fixes, approved by the manager agent-upgrades on 2026-11-11, under the operator's delegation):_
     every option that selects which conversation the agent continues is
     removed, not only `--resume`: `--resume [id]` and `-r [id]` (the id is
     optional, so a following word that starts with `-` is the agent's own
     option and stays), `--continue` and `-c`, `--session-id <id>`,
     `--fork-session` and `--from-pr [value]`. Of all of them only the resume this step adds remains.
   - **The recorder.** The hand-off also carries `recorder`, the old runner's
     recorder settings (passthrough or not, headless, the task manager socket,
     the agent's software, model and monitoring flags, and whether it delivers
     its events on the task manager's socket directly, which the successor's
     spawn would otherwise lose with the session's other variables), so the
     successor is the same kind of recorder with the same daemon link. It also
     names where the successor writes its generation manifest. `ah agent record --adopt
<file>` applies them before it builds its monitor, so a flag the file
     carries needs no command line.
   - **Its ledger** (operator decision, 2026-11-13). Before it takes a
     transcript line of its own, the successor rebuilds Claude Code's task
     ledger from the ledger projections its predecessors recorded in the
     `.ahr` (Session-Activity-States.md T10). The ledger's classes are
     unobservable until the rebuild is complete and the watcher follows the
     resumed transcript (above), and they block the next checkpoint until
     then. A rebuild that cannot be read keeps them unobservable until the
     first quiescent turn end of the resumed transcript (T10).
5. **Hand over the files.** The old runner flushes and closes the `.ahr`,
   writes its manifest's final state, and releases the session socket by
   closing its listener without unlinking the path (the
   `ScopedSocketPath` guard is disarmed for this exit). The new runner then
   binds the session socket (`claim_session_socket` sees no live server),
   opens the `.ahr` for append as `runner_generation + 1`, and writes
   `runners/{session_id}.{generation}.json`. Only one generation writes at a
   time: the new runner refuses to start while the old one's PID is alive and
   its manifest is not final. The old runner does **not** exit yet: holding
   nothing but its final manifest and the copied native session files, it
   waits for `RunnerReplaced` (then exits) or the resume deadline (then rolls
   back, § Failure and rollback).
   _Amendment (LU-M6 slice 2b part 2, approved by the manager agent-upgrades on 2026-11-11, under the operator's delegation):_
   - **The final manifest** says `state: "final"` and `last_emitted_frame_seq`
     (the highest sequence the runner's uplink to the daemon assigned: the
     `SessionEventSeq` counter of its daemon client; a runner that delivers
     events on the task manager's socket directly, which has no counter, writes
     the number of events it delivered). The new runner's daemon client
     continues from it, so the daemon, which drops a sequence it has seen,
     does not drop the new generation's events.
   - **Liveness is a process, not a number.** Every manifest carries
     `process_start_ticks` (`/proc/<pid>/stat` field 22, where the platform has
     it) beside `pid`, and "the old one's PID is alive" means that process:
     a pid that a different process now holds is a runner that is gone.
   - **What stays.** The old runner leaves its final manifest, the agent file
     and the hand-off file where they are on this exit. The new runner does not
     delete the hand-off file after adopting it (a daemon completing a failed
     hand-off reads it); the old runner deletes it when it sees `resumed`. The
     previous generation's final manifest goes when the session's last runner
     exits, with that runner's own.
     _Amendment (review fixes, approved by the manager agent-upgrades on 2026-11-11, under the operator's delegation):_ on seeing
     `resumed` the old runner also deletes the upgrade state directory
     (`{id}.{generation}.upgrade/`: the capture, the copied native session files and the
     draft), which only a rollback needs and the rollback of § Failure and
     rollback reads until then; its own gen-N claim file goes with it, and the
     manifest of the generation before it. The `.upgrade/` directory of an
     abort is deleted at the abort. The hand-off file stays only where recovery
     may still need it (a failure).
6. **Resume.** Followers reconnect with backoff, with their reconnect window
   covering the stop and resume budgets (30 s + 120 s). When the resume is
   **confirmed** (the agent runs the resumed native session and is back at
   its idle prompt, or, where its `resume_behavior` says it continues an
   interrupted turn by itself, has started that turn), the runner restores
   the draft, if any (§ Safe checkpoint), and only then writes
   `session.upgrade.completed { from, to }` and sends `RunnerReplaced`.
   `RunnerReplaced` reaches the old runner **through the new runner's
   generation manifest** (`runners/{session_id}.{generation}.json`): the new
   runner moves its manifest's `state` from `running` to `resumed`, and the
   old runner, which watches for that file while it waits (step 5), exits on
   seeing it. No new socket or wire frame carries it, because the old runner
   has released the session socket and holds nothing else the new one could
   reach. _Amendment (LU-M6 slice 3, approved by the manager agent-upgrades on
   2026-11-10, under the operator's delegation):
   the spec named the message but not its channel._
   The resume summary is delivered as § The resume summary says.
   Viewers drop the placeholder and flush the keystrokes they buffered on the
   new runner's first frame, and draw its screen snapshot as it arrives.
   The new runner does not write that input to the agent yet: input that
   reaches it by any path (a follower's keystrokes, the daemon's injected
   input) before the resume is confirmed and the draft restored is held, and
   written after the draft, in the order received. Input therefore never
   reaches an agent that is still resuming, and never lands before or inside
   the restored draft.
   _Amendment (LU-M6 viewer gap, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ no frame announces the new runner to the followers (the old runner
   has released the socket, and `RunnerReplaced` reaches the old runner through
   the manifest alone), so the viewer learns of it by connecting. After
   `RunnerReplacing`, when its connection closes, a viewer of the runner's own
   session socket connects to the same path again with a capped backoff (100
   ms, doubling to 2 s) until its reconnect window of 150 s (30 s of step 3 and
   120 s of this step) has passed since the connection closed. It keeps its
   placeholder, its keystroke buffer, its input and resize paths across the
   connections. On a new connection it sends its size and the screen request
   first, as at an attach; **the first frame of the connection** is what lifts
   the placeholder and releases the buffered keys, which then go to the new
   runner in the order typed. The viewer does not wait for the snapshot
   itself: the runner may send retained frames first, and the first frame
   already shows a runner that serves the session; the snapshot, which the
   runner sends in answer to the request, is drawn as it arrives. A
   connection that reaches a listener that closes without a frame does not lift
   it, and the attempts after it are paced by the same backoff (the backoff
   starts again only after a connection that delivered a frame). **The window
   is per gap**: it starts when a connection that delivered a frame closes
   after `RunnerReplacing`, so a second replacement of one session has a window
   of its own. A connection whose first frame is itself `RunnerReplacing` (a
   runner that fences at once) keeps the placeholder up without a moment of
   lifting. Only the local route reconnects;
   a viewer that reaches its session through a daemon or a server (a brokered
   or fleet attach) ends with its stream, as before.
   _Amendment (LU-M6 slice 2b part 2, approved by the manager agent-upgrades on 2026-11-11, under the operator's delegation):_
   - **Confirmed** is read from the activity record, with the checkpoint's
     predicate: the idle prompt is on the screen, no tool call or sub-agent
     runs, no menu, dialog or question is open, and that has held for the quiet
     period. A `turn` that is unobservable does not count against it: a
     resumed agent has had no turn end yet. Where the agent's `resume_behavior`
     says it starts a turn after a stop, confirmed is that turn running.
   - **The draft** is read from the screen at the checkpoint with the
     declaration's `draft` method and kept in the upgrade state directory
     (`{id}.{generation}.upgrade/draft/`, 0600). After the confirmation the new runner types
     it back as one bracketed paste, without submitting it, and deletes the
     file. A draft that was not readable whole is not restored; the log says so.
   - **At the resume deadline** (120 s without `resumed`) the old runner
     records `session.upgrade.failed { reason: "resume-not-confirmed" }`, and
     takes the session back (§ Failure and rollback). _Amendment (LU-M6 slice
     3b, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ this replaces
     "until the rollback is built, deletes nothing and exits with status 75":
     the old runner still ends with status 75 (`EX_TEMPFAIL`; the choice
     between 75 and 0 for a rolled-back upgrade is not made here), but only
     after the rollback has been tried.
   - **Failure reasons.** `session.upgrade.failed { reason }` carries a code,
     from both recorders (the headless runner and the native one):
     `resume-not-confirmed` (the deadline), `successor-spawn-failed` (the new
     runner could not be started) and `successor-exited` (it ended before it
     said `resumed`). At the deadline the old runner first stops the new runner
     it started (`SIGTERM`, then `SIGKILL`), so no two runners hold the session;
     rolling back is § Failure and rollback's. _Amendment (LU-M6 slice 3b,
     approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ the stop of a new
     runner that still runs is the stand-down of § Failure and rollback (a
     `SIGUSR1` and, after 10 s, `SIGKILL` of its process group), not `SIGTERM`,
     which a runner reads as a request to end the session.
   - **Reading `resumed`.** The old runner accepts the new runner's manifest
     only when its `session_id`, `runner_generation` and `pid` are the ones it
     expects and the file is owned by the user running the old runner; the
     runner directory is created owner-only (0700). The pid may be a
     descendant of the one started, which a launcher that does not `exec` the
     runner needs; where the platform offers no process parentage to read
     (anything but Linux for now) only a launcher that `exec`s the runner is
     accepted. The Windows hand-over is LU-W3.
   - **A successor that ended leaves nothing behind.** When the new runner ends
     before `resumed`, the old runner also stops what is left of its process
     group (the agent it started), as at the deadline: the group is checked
     as a whole, so a member that ignores `SIGTERM` is killed even when the
     group leader has already gone.
   - **The daemon connection stays** in the old native runner, as in the
     headless one, until the new runner says `resumed`, so the daemon's
     disconnected-recorder grace does not end the session while the new runner
     starts.

The session keeps its id, row, recording (one `.ahr` continues across runner generations, with the
upgrade events between them), hub identity and priority. On a server the hand-off is a segment
boundary: the daemon finalizes the segment holding the old runner's records and uploads the new
runner's into the session's next segment ([Auto-Daemonization.md § AHR streaming
upstream](Auto-Daemonization.md#ahr-streaming-upstream) item 3). Event sequence numbers continue
across generations: the new runner starts at the old runner's last emitted frame sequence plus one,
read from the final manifest.
_Amendment (LU-M6 slice 3a, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_
the last emitted frame sequence is **exact**, not a reading taken after a
pause: an event is numbered when the uplink queues it, before any attempt to
send it, and the runner reads the number only after every event it handed to
the uplink has been numbered (the hand-over waits for that, not for a fixed
time). A number read earlier than that undercounts when an event is in flight
(a daemon that is slow to read): the successor's first event then takes the
number of the one still in flight, and the daemon, which drops a sequence it has
seen, loses one of the two.

**What the daemon does with the runner's frames.**
_Amendment (LU-M6 slice 3a, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_
the daemon is the authority of the session's execution epoch
(Agent-Session-Supervision.md §7.5; the durable per-session epoch store the
daemon's database holds, `session_execution_epochs`), and the runner, which has
no database and cannot know whether its successor is adopted, is not. So the
daemon reads `RunnerReplacing` and `UpgradePrepared` (it only noted them
before) and does the following; the runner's own `session.upgrade.*`
observations stay what they are, the runner's evidence, and the daemon's
records are written into the same recording, between them.

- **The fence advances the epoch, once.** On `RunnerReplacing` from runner
  generation `g` the daemon advances the durable epoch by one, `e` to `e+1`,
  and records `session.upgrade.fenced { generation, epoch, from, to }` in the
  session's recording. The record is written **before** the advance and names
  the epoch the advance will give, so a daemon that goes away between the two
  leaves a record the next one makes good (below): the epoch is brought up to the
  record at the adoption, never past it. A `RunnerReplacing` for a generation whose fence is
  still open (a frame delivered twice) changes nothing. The epoch is not the
  runner generation: `runner_generation` counts runner processes (a hand-over
  adds one, a rollback's runner adds two), the epoch counts fences (each fence
  adds one, each rollback adds one), and neither is derived from the other.
  The event carries the epoch, the manifest carries the generation.
- **The daemon appends the profile change, at the adoption.** The event is the
  daemon's decision to adopt the successor (§7.5 step 6), not the runner's
  report, so it is the daemon that appends it, when the new runner's
  `session.upgrade.completed` (written only once the resume is confirmed,
  step 6) reaches it. It is appended under the epoch of the fence it closes
  (`SessionEventStore::append_session_fenced`'s admission), so that a
  `completed` that arrives after a newer epoch exists (the transition was
  rolled back, or fenced again) appends nothing: a successor that was
  superseded cannot adopt itself.
- **The replaced runner's own writes stay.** The runner's recording events, its
  `session.upgrade.*` observations and its terminal bytes are the hand-over's
  record and the one recording's content, so they are accepted after the fence,
  as step 5 needs (the old runner's last events are why the final manifest
  carries a sequence). What the epoch fences is what the daemon decides: the
  profile change above, and the session's end. A runner's registration
  (`RegisterSession`, `RegisterRunner`, `RegisterRecorderControl`) names its
  `runner_generation` as well as the session, and the daemon stamps the
  connection with the epoch of that generation. Once a successor is adopted,
  a terminal status (or `ExitStatus`) on a connection below the current epoch
  is refused: the replaced runner's exit is not the session's. Until a
  successor is adopted, the replaced runner's exit stays the session's exit
  (a stop after the fence ends the session).
- **An abort after the fence withdraws it.** `UpgradePrepared { aborted }`
  while a fence is open (the failures of step 3's amendment: the runner
  releases the fence and stays) closes the fence: the source was never stopped,
  so the epoch the fence granted is the source's again, and the epoch is not
  advanced a second time (§7.5 has no abort between the fence and the stop; this
  reads it as the degenerate rollback to the same checkpoint). No profile change
  is appended, since no version changed. The next `RunnerReplacing` is a new
  fence and advances the epoch again. Epochs therefore count fences, and
  `SessionExecutionProfileChanged` events count completed transitions and
  rollbacks: an upgrade that aborted twice and then completed leaves three
  epochs and one event.
- **`UpgradePrepared { aborted, reason }` is shown on the session** (product-level, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades: that an aborted preparation reads
  `failed (<reason>)` until the pending change changes, and that `input` does
  not). The daemon
  keeps the latest answer of each session's runner and carries a reason that is
  not the retried `input` on the session's detail and list responses as
  `agent_upgrade_failed: "<reason>"` (additive, absent when none), so the
  `UPGRADE` column and `ah upgrade status` print `failed (<reason>)` over
  `pending agent …`. `input` is not a failure: the runner waits for its next
  checkpoint and answers again, so the session reads `pending` as before. The
  mark is cleared by a new `PrepareUpgrade`, by a fence, and when the session
  ends. The clearing is done where the daemon sends the request
  (`VersionTransitions::note_requested`), so every sender clears it: the eager
  trigger, which sends only when the pending change changed, and `ah upgrade
<agent>` when it is built (it is not yet: it must send through that path, and
  it is not held back by the trigger's once-per-change rule). The eager trigger already asks once per
  pending change, so an aborted change is not asked again; nothing else needs
  de-duplicating. The mark lives in the daemon's memory: after a daemon restart
  it is rebuilt by the single request the trigger sends again for each pending
  change, which the runner answers with the same reason.
- **A daemon that restarts between the fence and `resumed`.** The epoch is
  durable and the fence is recorded in the recording, so the new daemon needs no
  memory of the old one: when `completed` arrives and the daemon holds no fence
  for the session it reads the last `session.upgrade.fenced` of the recording
  that no later record closed, and appends the profile change under its epoch,
  advancing the durable epoch only if it is behind the record. What closes a
  fence is `session.upgrade.aborted`, `session.upgrade.rolled_back` or the
  daemon's own `session.execution_profile_changed`; the runner's
  `session.upgrade.completed` closes nothing by itself (it is what the daemon
  adopts on), and `session.upgrade.failed` leaves the fence open for the rollback
  that follows it. A recording the daemon cannot read leaves the session's fence
  unknown: it decides nothing about it until the recording reads, and does not
  read it as "never fenced". When there is none (the `RunnerReplacing` frame went while no daemon was there, and is
  not resent), the `completed` itself fences and adopts: one advance and one
  event.
- **A resume that is not confirmed** (`session.upgrade.failed`) appends no
  profile change, and nothing is adopted under that fence any more (a later
  `completed` of the failed successor appends nothing); the fence stays open only
  for the rollback that follows it (`session.upgrade.rolled_back`: § Failure and
  rollback), which is accepted once. The epoch stays advanced.

**Known behaviour: concurrent resumes of one conversation.** Because the
resume goes through the inner launch with the agent's own resume option
(step 4), the launch pins nothing and forks nothing, and the agent continues
the native session **under its own id**. An operator who runs `ah claude --
--resume <id>` by hand against the same conversation while a session is
proxied therefore continues it under that id too, and the two resumes share
one transcript. Agent Harbor neither prevents nor reconciles this: it cannot
tell the operator's resume from its own, and forking the conversation would
break the identity the proxy correlates the session by. A rollback restores
the native session files copied at step 1, so it discards whatever the other
resume appended after that copy.

### Failure and rollback

Both upgrade policies authorize an automatic rollback ([OD-11](#od-11-automatic-rollback-of-a-version-transition)):

- **The new executable or runner fails to start, or the resume is not
  confirmed (step 6) within 120 s:** the old runner, still waiting from step 5,
  first takes the session back: it asks the new runner to stop its agent
  and release the session socket and the `.ahr` (or, if it does not answer
  within 10 s, kills its tree), then restores the native session files it
  copied at step 1 and starts a runner from the **previous** build, as
  generation `+2`, with the
  **previous** agent executable and the same resume argv. Both stay
  installed because the session's live references pin them (§ When an old
  version may be collected). The session records
  `session.upgrade.rolled_back { reason }`, shows `upgrade failed` (§ Display)
  and is not retried automatically until the pending upgrade changes or
  someone runs `ah upgrade <agent>` again.
- **The rollback fails too:** the session ends `interrupted` (not `failed`),
  with the native resume command in its report, so a person can resume it by
  hand. The hub and the WebUI show it as needing attention.
- **The runner dies mid-upgrade:** the daemon finds the final or last
  manifest and the hand-off file, and performs step 4 itself with the
  capsule's environment (allowlist plus secret references), recording that
  the environment was reconstructed.

_Amendment (LU-M6 slice 3b, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_
the rollback as built, which the first two bullets above leave open. It is the
old runner's, in both recorders, and it runs after the old runner has recorded
`session.upgrade.failed { reason }` (the reasons of step 6, "Failure reasons").

- **Stand down.** The old runner asks a new runner that still runs to stand
  down with `SIGUSR1`. A new runner reads that only until its resume is
  confirmed (afterwards the signal is ignored, as nothing may take a confirmed
  session back). It retires its agent's tree, tells no follower and no daemon
  that the session ended, closes the `.ahr`, releases the session socket
  without removing it, writes its manifest `final` with
  `last_emitted_frame_seq`, and exits. The same stand-down is what a new runner
  does **by itself** when the resumed agent exits before `resumed` and nothing
  asked it to (a Stop, a termination signal or the daemon's shutdown still end
  the session normally): the exit of an agent that never reached its idle
  prompt is a failed resume and not the session's end, so a new agent that dies
  at once sends no terminal status. After 10 s the old runner kills the new
  runner's tree. _Amendment (LU-M6 slice 3b review fixes, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ the tree is **not** the new runner's process
  group: the recorder starts the agent on a pseudo-terminal as the leader of a
  session of its own, so a `SIGKILL` of the runner's group leaves a live agent
  behind. The old runner therefore keeps the descendants of the new runner it
  has seen (their pid with start time, read from `/proc` while it waits and
  again before it kills), and after the kill checks that every one of them, and
  the group, is gone (for up to 3 s). Processes that are still there fail the
  rollback with `new-agent-still-running` **before** any file is restored, so no
  second agent is ever started beside a live one. Where the platform offers no
  process tree to read (anything but Linux for now), only the group is known.
  The manifest of a new runner is read again before every signal that kills:
  one that says `resumed` by then confirmed in time, is not killed, and the
  upgrade has succeeded (the same for the rollback runner). A new runner that
  has ended, or was never started, is not asked to stand down.
- **Restore.** The old runner copies every file saved at step 1 back over its
  original, each through a temporary file in the original's directory and a
  rename, and never over a link; the temporary file is created exclusively, so
  a link planted at its name is not followed. A session file that the store
  names through a link (a Stow or Nix-linked store) is resolved when it is
  saved, and the file it leads to is what is saved and restored (the link stays
  a link). A new runner that was never started never ran the new executable, so
  nothing is restored for it. Files the new executable added are not
  deleted. A file that cannot be restored fails the rollback
  (`native-files-not-restored`): starting the previous executable on a
  half-restored session would be worse than stopping.
- **Start.** The previous agent is the executable the old runner's agent file
  recorded; the old runner reads the record when it plans the stop, before a
  new runner can overwrite the file. The rollback pins the recorded canonical
  path through the agent's override variable (for Claude Code
  `AH_CLAUDE_BINARY`, the record's `override_env_var`), which the new runner's
  inner launch resolves before anything else, so the resume runs that file and
  not what a new launch would resolve. A previous executable that is gone, or
  that is not the file the record identified (an install overwrote it in
  place), or a record that names no override variable to pin it through, fails
  the rollback (`previous-executable-unusable`); a Nix store
  path never changes in place, so it is always the recorded one. The runner is
  the old runner's own executable, the previous build. The hand-off is the
  step-4 hand-off rewritten for the rollback: generation `+2` (the failed
  new runner held `+1`), the old runner's final manifest as predecessor (whose
  generation is two behind, which the adoption accepts for a hand-off that
  names a rollback reason), the same resume argv, and `rollback_reason`. The
  rollback runner's frame numbering continues after the highest number the old
  runner (which sent `failed` first) or the stood-down new runner (its final
  manifest) used; when the new runner had to be killed and so could not say,
  the numbering skips 1,000,000 (also when this runner has used no number of
  its own), so the daemon, which drops a number it has
  seen, loses none of the rollback runner's events.
- **Confirm.** The rollback runner confirms its resume as step 6 says (the same
  120 s), restores the draft the old runner kept (§ Safe checkpoint), moves its
  manifest to `resumed`, and then records `session.upgrade.rolled_back {
reason }`, where `reason` is the code of the failure that led to the rollback.
  It writes no `session.upgrade.completed`, so the daemon never reads a
  rollback as an adoption. On `resumed` the old runner deletes what the
  transition left (the hand-off, the upgrade state directory, the failed new
  runner's manifest and claim) and ends.
- **The rollback fails too.** A rollback that cannot restore the files, whose
  previous executable is unusable, whose runner cannot be started, ends before
  `resumed` or is not confirmed in time (`native-files-not-restored`,
  `previous-executable-unusable`, `rollback-spawn-failed`, `rollback-exited`,
  `rollback-not-confirmed`, `new-agent-still-running`) ends the session `interrupted`: after the rollback
  runner (if any) has been stood down, the old runner records
  `session.upgrade.rollback_failed { reason, resume_command }` (the command is
  the agent's own, for Claude Code `claude --resume <native id>`, and is
  written to the runner's log too), sends the daemon the terminal status
  `interrupted`, and ends with status 75. The viewers that were waiting see no
  runner and end as step 3's viewer amendment says.
- **No retry.** The pending upgrade that failed is not asked again: the trigger
  asks once for each pending change. _(Product-level, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades: that a rolled-back session reads `failed (<reason>)` in the
  `UPGRADE` column and in `ah upgrade status`, as an aborted preparation does,
  until a new `PrepareUpgrade` or a fence clears it.)_ The daemon sets the
  mark when it reads `session.upgrade.rolled_back`, with the reason the event
  carries.
- **Not built in this slice.** The pin of the previous executable (the launch
  override and its note of the original) is in the environment of the rollback
  runner's resume launch and is inherited by what the agent starts, so a nested
  `ah <agent>` inside the session resolves the pinned executable; scoping it to
  the resume launch needs a launcher-level pin parameter, because the agents
  re-resolve their executable from the override in several places. The viewer does not print the native resume
  command (it learns of the rollback's failure only as a runner that never
  answers); the hub and the WebUI carry neither `failed (<reason>)` nor the
  `interrupted` attention; the runner-dies-mid-upgrade recovery by the daemon.

## Which Binaries a Restart Uses

Serves: LU-AREQ3, LU-AREQ4, LU-AREQ7. Amends
[Agent-Session-Supervision.md](Agent-Session-Supervision.md) §3, §5, §7.5 and
§9.2, which record the agent's version and executable identity in the launch
capsule but did not say which binary a restart runs.

### Terms

- **Recorded agent executable**: the canonical agent executable and version
  in the current epoch's launch capsule (Agent-Session-Supervision.md §3),
  the one the session's agent last ran. Capsules are kept one per profile
  generation and epoch, immutable, and the obligation names the current one
  (§3 "Launch capsules", manager decision 2026-12-10, approved by the
  operator on 2026-12-18); a target launch consumes it as its `ContinuationLaunchSpec`.
- **Current agent executable**: what a new launch of the same agent with
  the same launch environment resolves now (§ Detecting a pending upgrade).
- **Recorded runner payload** and **current runner payload**: the same pair
  for Agent Harbor's own installed version (the activation store's version
  the runner ran, and its `current.json`).

### The rule

A restart that keeps the agent's conversation picks binaries by **cause**
and **policy**. The `new-sessions` recovery rows and the resume row follow
[OD-10](#od-10-the-runner-a-new-sessions-recovery-uses) and [OD-9](#od-9-resuming-an-ended-session):

| Cause                                                                                     | `new-sessions`                                 | `eager`                                                                     | Recorded as                                                                                                          |
| ----------------------------------------------------------------------------------------- | ---------------------------------------------- | --------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------- |
| Planned daemon upgrade, execution survives (§5 "adopt")                                   | nothing restarts                               | nothing restarts; an old runner shows `runner behind`                       | —                                                                                                                    |
| Viewer upgrade                                                                            | nothing restarts in the runner                 | same                                                                        | —                                                                                                                    |
| Safe checkpoint reached with an upgrade pending (`eager`)                                 | —                                              | **current** agent, **current** runner                                       | version transition (below)                                                                                           |
| `ah upgrade <agent>`, the agent's version changed (either policy)                         | **current** agent, **current** runner          | **current** agent, **current** runner                                       | version transition                                                                                                   |
| Crash, confirmed OOM, process vanished (§5 crash rows)                                    | **recorded** agent, current runner¹            | **current** agent, current runner                                           | recovery epoch; with `eager` and a changed agent, also a version transition                                          |
| Host reboot (§5 boot-identity row)                                                        | same as crash                                  | same as crash                                                               | same                                                                                                                 |
| Unplanned daemon restart (crash, `systemctl --user restart`), runners survive             | nothing restarts; runners re-register          | nothing restarts; an old runner shows `runner behind`                       | —                                                                                                                    |
| Runner died, the execution survived (ACP, remote thread)²                                 | a **current** runner adopts the recorded agent | a **current** runner adopts, then upgrades the agent at its next checkpoint | adoption, no new agent epoch                                                                                         |
| Resuming a dormant or paused session (`ah session resume`, no `--agent`), execution alive | nothing restarts                               | nothing restarts; `pending` if an upgrade is                                | —                                                                                                                    |
| Resuming a dormant or paused session whose execution is gone                              | as crash                                       | as crash                                                                    | as crash                                                                                                             |
| Planned maintenance checkpoint (§5 maintenance row)                                       | **recorded** agent, current runner¹            | **current** agent, current runner                                           | as crash                                                                                                             |
| `ah session resume` of a terminal or archived session                                     | **current** agent, current runner              | **current** agent, current runner                                           | a new execution of an ended session, which is a new session for the policy ([OD-9](#od-9-resuming-an-ended-session)) |
| Rollback of a failed version transition                                                   | the transition's **source** agent and runner   | same                                                                        | rollback epoch from the same checkpoint                                                                              |

¹ Agent Harbor's own runner is upgraded at any restart that happens anyway:
`new-sessions` governs the third-party agent's executable (LU-AREQ3), and
the current runner runs every agent version the previous one did. When the
current runner's recovery-capability revision
(Agent-Session-Supervision.md §6) does not admit the recorded agent version
(for example, it is outside a notification tier's version range), the
restart uses the recorded runner payload instead and records why
([OD-10](#od-10-the-runner-a-new-sessions-recovery-uses)).

² Under the target process model the agent's PTY master is the runner's, so
the agent cannot outlive its runner. The row exists for the legacy shape and
for agents reached over a protocol (ACP, remote threads), where the
execution can survive its runner and is adopted, not restarted.

Under `eager`, a crash recovery moves to the current executable because the
agent is already stopped. A newer executable may migrate the native session
files, so before any recovery that changes the version the recovering
process copies them (the manifest records their paths, so this does not
need the dead runner), and a failed resume rolls back to the recorded
executable from that copy, exactly as a version transition does. The crash
replaces the safe checkpoint: whatever ran is in the last activity record
(§ The restart capture). Under `new-sessions` the recorded version is kept, so a session
never changes agent version without a decision (its own policy or
`ah upgrade <agent>`).

### Version transitions are a light profile transition

A move to a new agent executable of the **same agent software, model and
provider** is a `version_transition`: the restart-backed path of
Agent-Session-Supervision.md §7.5 with three differences.

1. Its checkpoint is the safe checkpoint (§ Safe checkpoints), or for a
   recovery the crash itself, which is also
   the AHR continuation checkpoint at the current durable head; no context
   is materialized, because the target resumes the **same native session**
   (`claude --resume <id>`), not a new one.
2. Preflight checks only that the current executable runs (`--version`), that
   its version is admitted by the current recovery-capability revision, and
   that the agent's native session store is readable by it.
3. `SessionExecutionProfileChanged` is appended with
   `kind: "version"`, `from` and `to` (executable identity and version for
   the agent, installed version for the runner).

   _Amendment (LU-M6 slice 3a, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_
   the event is the activity observation `session.execution_profile_changed`
   in the session's recording, appended by the daemon at the adoption (§ Stop
   and resume, "What the daemon does with the runner's frames"), with this JSON
   payload:

   ```json
   { "kind": "version", "subject": "agent" | "runner",
     "from": { "version": "2.1.312" | null, "executable": "/…/claude" | null },
     "to":   { "version": "2.1.320" | null, "executable": "/…/claude" | null },
     "epoch": 1, "rollback": true, "reason": "resume-not-confirmed" }
   ```

   `rollback` and `reason` are present only on a rollback. A version the
   daemon does not know is `null`, never a guess (the daemon judges a pending
   upgrade without running the new executable, and the runner reports `?` when
   it has no version). One transition appends one event with `subject: "agent"`,
   and a second with `subject: "runner"` when the runner's installed build
   (its runtime root, `version`) is not the one the new runner starts from
   (`executable`: its `ah` launcher); both carry the epoch of the fence they
   close. A runner that was never asked for a runner move appends none.

Everything else is §7.5: the epoch advances at the fence, the source's
runtime references are retired only after their cleanup predicates are
proven, and a failure after the fence leaves the obligation open.

§7.5 forbids a silent revert after the fence. Under [OD-11](#od-11-automatic-rollback-of-a-version-transition), a version
transition's rollback
(§ Failure and rollback) is therefore not a revert: it is the
"explicit rollback operation that creates yet another epoch from the same
checkpoint" §7.5 allows, authorized in advance by the session's upgrade
policy, and it appends `SessionExecutionProfileChanged { kind: "version",
rollback: true }`. Both policies authorize it.

_Amendment (LU-M6 slice 3a, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_
the rollback adds, on the daemon, one epoch and one event. When the runner that
rolled the session back reports `session.upgrade.rolled_back { reason }`
(LU-M6 slice 3b builds the rollback; the daemon's half is built now), the daemon
advances the epoch again (`e+1` to `e+2`: the rollback is "yet another epoch
from the same checkpoint") and appends `session.execution_profile_changed` with
`rollback: true`, `reason`, `from` the version the failed transition moved to
and `to` the version of the source it restored, under the new epoch. The
successor that failed is thereby stale: a `completed` of it that arrives later
appends nothing (§ Stop and resume).

### When an old version may be collected

An agent executable or an Agent Harbor installed version may be removed
(activation cleanup, a Nix GC, a package manager's removal) only when **all**
of these hold:

1. no open obligation's current-epoch launch capsule names it (this is the
   live reference of Agent-Session-Supervision.md §3, which already covers the
   Agent Harbor payload, extended to the agent executable);
2. no version transition in progress names it as its source (its rollback
   target);
3. no live process maps it (runner manifests and the process inventory,
   [Packaging.md](Packaging.md#packaged-component-upgrade-stance)).

So under `new-sessions` a version stays installed while any session that
recorded it is open, dormant and `awaiting input` sessions included; under
`eager` it stays only until each such session has passed a checkpoint or
ended. A terminal session does not hold a version, because resuming it uses
the current one (table above).

A runner on an older Agent Harbor build holds that installed version until
its agent restarts (§ Detecting a pending upgrade). On a fleet that pins
daily, old versions therefore accumulate while long sessions run;
`ah upgrade status` lists the versions held and the sessions holding them.
The daemon and the viewers must accept runners from every installed version
still held.

Agent executables are often not Agent Harbor's to keep. Agent Harbor holds
them as follows:

- **In the Nix store** (the fleet: agents from the home profile): an indirect
  GC root per recorded store path in `AH_NIX_GC_ROOTS_DIR`, created at launch
  and removed once all of conditions 1–3 hold, as the daemon's own root is.
- **Agent Harbor's bundled tools**: the activation store's live references
  (Packaging.md), as today.
- **Self-updating or package-manager installs Agent Harbor cannot pin**
  (`npm -g`, an agent's own updater in `~/.local`): nothing holds them. If
  the recorded executable is gone when a `new-sessions` restart needs it,
  the restart uses the current executable,
  records `version_transition`
  with `reason: "recorded executable no longer installed"`, and shows it
  ([OD-12](#od-12-a-recorded-executable-that-was-removed)).

## Windows

Windows is in scope, in milestones of its own (LU-W1 onward) that are kept
separate from LU-M1 to LU-M7, so that they can be developed and tested on a
Windows host ([OD-16](#od-16-windows)). It has no `execve` (a viewer restart is a new
process, and a console pane closes when its process exits), no `setsid`, and
ConPTY instead of a PTY. The starting design, which each LU-W milestone
specifies in full before it is implemented:

- **Runner.** The agent's ConPTY is owned by a headless runner started by the
  daemon, outside the console's process tree, and the console runs a
  follower (the counterpart of LU-M3).
- **Viewer.** A small, stable viewer host process owns the console and runs
  viewer builds as its children, so a viewer upgrade replaces the child
  behind the placeholder while the console stays open (the counterpart of
  LU-M4).
- **Containment.** A Job object takes the place of the command-tree
  subreaper. The checkpoint, capture and agent upgrade rules of this spec
  apply unchanged (the counterpart of LU-M5 and LU-M6).

## Display

Serves: LU-AREQ3, LU-AREQ6.

- `ah session list` gains an `UPGRADE` column: empty, `pending agent
2.1.312→2.1.320`, `pending agent … (untested, probing)`, `pending agent …
  (probe failed: <check>)`, `waiting for checkpoint`, `upgrading`,
  `failed (<reason>)`, `pending (checkpoint unobservable)`, and `runner
  behind` (information only, not pending). `--upgrade-pending` and
  `--runner-behind` filter.
  - `runner behind` is judged by the daemon, as `ah upgrade status` judges a
    runner build (below), and carried on the session list and detail
    responses as `runner_behind: true`, beside
    `reconnecting`. It is an additive field, absent when false and from
    daemons that predate it, so older clients and servers read the row
    unchanged. It is a separate flag rather than one more column value
    because a session can have an agent upgrade pending and an old runner at
    once; `--runner-behind` finds both. The column shows the agent upgrade
    state when there is one, else `runner behind`.
  - An agent upgrade pending is carried the same way, as
    `agent_upgrade_pending: true`, judged by the daemon's recheck (§
    Detecting a pending upgrade), which runs nothing, so it carries no new
    version: the column reads `pending agent <reported>→?`, with the version
    the session reported (`?` when it reported none). `ah upgrade status`
    probes the new version on request. `--upgrade-pending` lists these
    sessions; with `--runner-behind` too, only the sessions marked both.
  - A read that cannot judge a session keeps the session's last judgment of
    each mark rather than clearing it: the daemon's marks source past its 2 s
    deadline or failing, an activation store whose current pointer cannot be
    read (an activation replacing it), or an agent recheck under way (one is
    due every 10 minutes and whenever the installed version changes). The
    marks go on to every hub the session is registered with (below), where a
    mark cleared for one read would be withdrawn and sent again. A session
    never judged reads unmarked until it is.
  - `ah session list` prints the column the way it prints `reconnecting`: the
    value after the status columns, nothing when it is empty. The filters are
    applied by the client to every `running` session (they imply
    `--status running` and the whole list, not one page), so they work against a server
    that has no such query parameter; such a server marks no session, and the
    filtered list is empty.
- `ah upgrade status` prints the installed version, the daemon's version,
  and one line per running session with its runner build, agent version,
  policy and upgrade state.
  - The installed version is the runtime root the activation store's current
    pointer names, for the daemon that store governs (§ Daemon replacement:
    the one its activation recorded). An environment that names no store, or
    a store that governs another daemon (an isolated `AH_HOME`), has none,
    and then no build is `behind`.
  - The daemon's version is the executable its PID file's payload identity
    names: `current` when it lies under the installed root, `behind` when it
    does not, `unknown` when there is no installed version or the identity
    names no executable.
  - A session's runner build is the runtime root of the runner live reference
    that names the session (the reference the recorder writes in the
    activation store, `session_id` in its metadata) and whose process still
    runs: `current` under the installed root, `runner behind` otherwise, and
    `unknown` when no such reference exists (a runner whose environment pins
    no root). Should two live references name one session (a leftover whose
    death cannot be told, § Stale runner references), the newer one counts.
    Sessions that are not `running` are not listed, and neither is a
    reference that names no listed session.
  - Builds are judged by path, as the daemon replacement rule judges them:
    one installed version reached through a root outside the current one (a
    profile wrapper's store path, while the current pointer names a version
    directory) reads `behind`.
  - The agent version is the one the recorder reported, blank when it
    reported none.
  - It never starts a daemon: it reads the PID file, and with no daemon
    running it says so and lists no sessions. It reads the store without
    opening it, so it neither creates nor locks anything there. A source it
    cannot read (the current pointer, the daemon's session list, a reference
    file) is reported on its own line, and the rest is still printed.
  - The policy is the one `[upgrades]` gives the session's agent (§ Policy),
    and the upgrade state is `pending agent <from>→<to>` (§ Detecting a
    pending upgrade), read from the agent file the session's runner keeps;
    `-` when there is none. A configuration it cannot read is reported on a
    `policy` line, and the policy reads `-`. The states that follow from a
    policy acting (`waiting for checkpoint`, `upgrading`, `failed`) come with
    the version transitions.
    _Amendment (LU-M6 slice 3a, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_
    `failed (<reason>)` is built: the daemon carries a session's aborted
    preparation as `agent_upgrade_failed` (§ Stop and resume, "What the daemon
    does with the runner's frames"), and the `UPGRADE` column and this line print
    it before `pending agent …`. `waiting for checkpoint` and `upgrading` are
    not shown yet.
- The WebUI's session list and session page show the same state as a badge;
  during `upgrading` the terminal panel shows the placeholder the viewers
  show.
- The daemon uploads the upgrade state with the session row, so the hub lists
  it: a session's registration with each connected server carries
  `runnerBehind` and `agentUpgradePending` as the daemon judges them, and the
  daemon registers the session again when either changes
  ([REST-Service/API.md](REST-Service/API.md) `PUT /api/v1/sessions/{id}/direct`).
  The hub shows what the session's daemon reported and judges nothing itself:
  it has neither the origin's installed version nor its runners. It lists the
  marks for as long as the session is `running`, and a manager can find every
  session with an agent upgrade pending with
  `ah session list --server <hub> --upgrade-pending`, and every session whose
  runner is on an old build with `--runner-behind`.
- During a viewer or agent upgrade the session stays `running`. It is never
  shown `stopped`, `failed` or `paused` because of an upgrade.
- `reconnecting` ([OD-5](#od-5-the-status-of-a-session-during-the-reconnect-window)):
  a `running` session whose recorder has not registered with the daemon since
  the daemon started, and whose recorder process, as recorded by the previous
  daemon (§ Daemon replacement), still runs. The session list and detail
  responses carry it as `reconnecting: true` beside the status, which stays
  `running`: a new `SessionStatus` would be rejected by older clients and by
  the hub. It is set at the daemon's start for each session it found recorded
  whose recorder process lives, and cleared when one of the session's
  recorder connections (its control link or its event producer) registers,
  or when that process exits. This holds whether or not the start reconciles
  its sessions (a hot hand-over's successor does not): a session whose
  recorder is gone will never reconnect, so it is never shown as if it would.
  A direct session's recorder runs on another machine and is never awaited.
  A session that is not `running` is never `reconnecting`.
  `ah session list` prints it as a `reconnecting` column right after the
  status, the way it prints `awaiting input`, so the status column stays the
  word `--status` takes; `ah session show` prints a `Recorder:` line. It is
  this daemon's view of its own links: it lives in the daemon's memory, is
  not uploaded with the session row, and a hub lists such a session as
  `running`.

## CLI

Serves: LU-AREQ4, LU-AREQ6.

```text
ah upgrade status [--json]
ah upgrade apply  [--policy <new-sessions|eager>] [--json]
ah upgrade (<AGENT>… | --all | --session <SESSION_ID>…) [--asap | --now]
           [--no-probe] [--json]
```

- `status`: § Display.
- `apply`: what a host runs after a new pin is installed. It (1) hands the
  per-user daemon over to the installed version with
  `activate-installed-version` when the running daemon is older, (2) asks
  every viewer to upgrade in place (every local viewer, through a request
  file: § Viewer Upgrades, LU-M7 amendment, proposed), and (3) applies the agent policy (the
  configured one, or `--policy` for this run) to every running session. It
  reports one line per session and exits non-zero if any step failed.
  - Step (1) judges the daemon as `ah upgrade status` does (§ Display). A
    daemon that is `behind`, or `unknown` while there is an installed
    version, is handed over by repeating the activation that installed the
    current version: the same installed-version directory, storage mode,
    version id, runtime channel, daemon executable and runtime pin, read from
    the current pointer's metadata, where the activation records them. A
    managed activation records them as an external one does; before this
    step it recorded nothing, not even the daemon it handed over, so its
    pointer governed only the default daemon.
    - The runtime pin is recorded since this step. A pointer that predates it
      is repeated without one, and the successor then has no GC root rather
      than the one of whichever build ran `apply`; the line says so. A `nix`
      installation is never repeated without its pin, because its daemon
      cannot launch sessions without one: the step fails and names the
      activation (`home-switch`) to run instead.
    - Only the pointer's own version runs: an installed-version directory
      that is not the pointer's root, or a daemon executable outside it,
      fails the step.
    - `unknown` is a daemon whose identity names no executable, which
      predates LU-M1, so it is restarted. The activation keeps a daemon whose
      executable is the installed daemon executable reached through a link
      outside the root, and the line says `kept by the activation`.
    - A `current` daemon is left alone. With no daemon running there is
      nothing to hand over (the next client starts the current build), and
      with no installed version there is nothing to hand over to: both are
      reported, not failures. A daemon that exits before the activation
      reaches it is reported as not running.
    - A current pointer that cannot be read, or a hand-over that fails (it
      rolls back, § Daemon replacement), fails the step.
    - The step is the activation, so like every activation it then stops the
      user's idle isolated daemons of older builds (§ Daemon replacement).
  - It prints `daemon\t<what it did>`, then a line per later step. Until
    LU-M4 and LU-M6 land, steps (2) and (3) print
    `viewers\tnot available in this build` and
    `agents\tnot available in this build` and do not fail the command.
    (Step (3)'s lines are now those of the amendment below.)
- _Amendment (LU-M7, Approved by the operator (Zahary) on 2026-11-26 ("Approve as written"), via the manager agent-upgrades):_ both forms reach the daemon
  through `POST /api/v1/upgrades/agents`
  ([REST-Service/API.md](REST-Service/API.md)).
  - **Step (3) of `apply`** sends, under the policy in force for each session
    (`--policy`, else `[upgrades]`), a request for the sessions whose agent
    upgrade is pending and whose policy is `eager`. A pending session under
    `new-sessions` is reported as `kept (new-sessions)` and not asked. The step
    prints one `agents` line per pending session, with the outcome. It fails
    only on `not_delivered`.
    - A `404` from a server without the route (a hub, or a daemon that
      predates it) prints `not available on this daemon` for each session, and
      is not a failure.
    - The step reads the sessions from the daemon step (1) left running,
      through the REST endpoint its PID file advertises. After a hand-over,
      the successor step (1) waited for may advertise the endpoint a moment
      after it takes over the PID file, so the step waits for it, for at most
      10 s. A daemon that advertises none by then prints one line,
      `agents\tnot available on this daemon (<why>)`, as one without the route
      does (its sessions cannot be listed, so there is no line per session),
      and is not a failure.
      _Amendment (review of lu-m7-step3, 2026-11-26, reported to the operator; not part of the approved text):_ so
      does a PID file that cannot be read, and a daemon seen running that
      exits during the wait. With no daemon running the step prints
      `agents\tnot judged (no daemon runs)`: runners outlive their daemon, so
      that is not "no session".
    - A session whose upgrade is already under way prints its state
      (`waiting for checkpoint`, `upgrading <from>→<to>`, § Display) in place
      of a plan, whatever the policy, and is not asked again.
      _Amendment (review of lu-m7-step3, 2026-11-26, reported to the operator; not part of the approved text):_ this
      needs the daemon to carry the state (LU-M6 item 8); until then the plan
      is printed.
    - With `--json`, each session's entry names the policy in force
      (`policy`; absent when it cannot be read) and where it came from
      (`policy_source`: `flag` for `--policy`, `config` for `[upgrades]`).
    - Until the route is built, an `eager` session prints
      `eager: not asked (not available in this build)`, and a session whose
      policy cannot be read prints `not asked (policy unreadable: <reason>)`.
      With no pending session the step prints
      `agents\tno agent upgrade pending`, and when the daemon's sessions cannot
      be read, `agents\tnot judged (<why>)`. None of these fails the command.
      _Amendment (review of lu-m7-step3, 2026-11-26, reported to the operator; not part of the approved text):_ the
      `<why>` of that line reads
      `the daemon's sessions could not be read: <reason>`.
    - `apply`'s exit status speaks only for the steps that ran.
  - **`ah upgrade <AGENT>…`** sends the named agents (or `--all`, or
    `--session`) with `mode` `asap` or `now`. It prints one line per session.
    With `now` it also prints the stop deadline and the outcome deadline
    (`notify_wait_secs + fallback_wait_secs` plus 30 s, then plus 120 s; 180 s
    and 300 s by default, § Stop and resume).

- `ah upgrade <AGENT>…` (for example `ah upgrade claude codex`): LU-AREQ4
  ([OD-13](#od-13-what-upgrade-now-waits-for)). It upgrades every running session of the named agents (`--all`:
  of every agent), or the sessions given with `--session`, to the
  current executable, whatever the policy.
  - `--asap`, the default, upgrades a session at once if it is already at a
    safe checkpoint, else at its next one. The wait may be long; the session
    shows `waiting for checkpoint` meanwhile.
  - `--now` does not wait for a checkpoint: the agent's current tool call is
    interrupted, what was running is captured and summarized (§ The restart
    capture), and the conversation is resumed. It still waits for the probe
    of an untested version; if the probe fails, the session is not touched
    and the command exits non-zero, naming the failed check.
  - `--no-probe` skips the probe of an untested version (§ Versions no
    declaration covers).
  - A session already on the current executable is reported and left
    alone.
  - The arguments name agents (`claude`, `codex`, `agy`, `grok`,
    `opencode`, …). `status` and `apply` are subcommands, and `daemon`,
    `viewer` and `runner` are reserved, so that a later revision can accept
    other components in the same position.

## Fleet Procedure

Serves: LU-AREQ6. Until LU-M7 lands, the procedure is the interim one below.

☐ Planned: a pin is cut at a commit whose version no earlier pin had, since a
fleet build bumps the build number ([Versioning-Strategy.md § Fleet Builds](Versioning-Strategy.md#fleet-builds)).

**Cutting a pin.** The candidate passes `just test-pin-compatibility`
(LU-AREQ7) before the pin is cut, and the golden bytes are extended from the
pin's own commit. A candidate whose migrations the current pin cannot open is
preceded by a **bridge pin**: the current pin's commit plus only the change
that lets it open them, rolled out first, so that a failed hand-over to the
candidate can always fall back. This applies whenever a pin carries a
migration that the build it replaces would refuse; since `ahead`, that is
only a migration the previous pin cannot read (a flatten, or a
backward-incompatible change).
_Manager decision (agent-upgrades, 2026-11-06), under LU-AREQ7 and the
operator's rule that upgrades never disrupt work:_ bridge pins are used
because a hand-over must always be able to fall back, and a bridge that hands
over cleanly costs nothing visible. Pin 12 adds the telemetry-badge migration
over pin 11 (efe2c0ec9c0), which predates `ahead`. Its bridge, pin 11b, is
6222559f486 on branch `pin11b-bridge`: efe2c0ec9c0 plus only the `ahead`
runner change of f278fb110 (`crates/ah-db-migrations` and its tests).

☐ Planned: `just test-pin-compatibility` also holds the golden bytes of every
`TaskManagerMessage` frame that a follower can receive, as it does for
`SessionEvent`, so that a new or changed frame can't be added unseen.

**Rings (after LU-M13).** A pin reaches the hosts in the stages of
§ Canary Rollout, never every host in one pass (LU-AREQ12); each stage runs
the procedure below on its own hosts. Decided (operator, 2026-11-18, adopting the recommendation).

**Cutting a pin, compatibility.** Decided (operator, 2026-11-18, adopting the recommendation): `just test-pin-compatibility` also runs the hub/client skew
matrix (`just test-hub-client-skew`,
[REST-Service/API.md HCC-AREQ5](REST-Service/API.md#hcc-areq5-every-pin-and-every-release-is-tested-against-the-windows-edges)),
and a candidate whose server or clients fail it is not cut.

**Target (after LU-M7).** `home-switch` runs `ah upgrade apply` as the user
([OD-8](#od-8-who-runs-ah-upgrade-apply-on-the-fleet))
(the agent-harbor Home Manager module's activation, which the dotfiles must
use instead of installing the bare package; dotfiles issue
`2026-11-03-home-switch-never-hands-the-per-user-daemon-over`). A fleet Mac
is the exception once BPP-M4 lands (AQ7's code is on `agents`): its pin then
arrives as the
signed bundle through the PKG-AREQ8 deploy, and its daemon upgrades in place
(§ Daemon replacement, "Which binary a supervisor starts on macOS"). The manager then runs, on each
host:

```sh
ah upgrade status            # every session: runner, agent, state
ah upgrade --all --now       # only if the operator wants "upgrade now"; without --now it waits for checkpoints
```

What it does to running sessions: nothing visible but the "upgrading"
placeholder for a second in each pane whose viewer was upgraded; agents are
restarted only at safe checkpoints, under `eager`, and keep their
conversations.

_Amendment (LU-M7, proposed, awaiting approval):_ OD-8 names `home-switch`,
through the Home Manager module, and so covers only the hosts whose user
daemon Home Manager hands over. Some hosts hand it over from a NixOS system
activation instead: the `system.userActivationScripts` entry of
`nix/nixos-modules/ah-user-daemon.nix`, which infra's executor hosts import
from its `agent-harbor-fleet` pin. That script runs only for users whose
systemd user manager is running (lingering or logged in).

On such a host the activation runs `ah upgrade apply` as each such user
**after** its `activate-installed-version`, the same way (under
`systemd-run --user --scope` when the user bus exists, so its children are not
tied to the activation unit). It is not a replacement:
`apply`'s step (1) repeats the activation the current pointer records, so
without the explicit activation the pointer would never move to the new
package. Each of the two commands takes the Home Manager module's rule: a
failed step is reported and does not abort the switch.

Under `eager`, step (3) may then restart agents at their checkpoints during a
system switch, as it does during a `home-switch`. Until this is built, those
hosts get step (1) only, and the manager runs `apply` there by hand (infra
`issues/2026-11-24-the-hybrid-executor-hosts-user-daemon-hand-over-never-runs-ah-upgrade-apply.md`).

**Interim (fleet pin 7521d7f30 and anything before LU-M1).** Do not run a new
build's `ah <agent>` or `ah session attach` on a host whose daemon is older
than the new build: the strict version check replaces the daemon, and the
replacement marks every running session `stopped` (they keep working, but
the listing and the hub lie about them). Running sessions cannot be
upgraded in place at all; they upgrade when they end.

To move a legacy session to the new build without losing its conversation,
by hand: when its agent is idle (turn finished, no tool running, no menu
open), quit the agent from its own prompt (`/exit` in Claude Code), note the
resume id it prints (`claude --resume <id>`), and in the same pane relaunch
it the way the pane's launcher started it, with `--resume <id>` as the
agent's arguments (for a host-home launch, `ah claude --no-sandbox
--working-copy in-place --fs-snapshots disable --home-isolation host --
--resume <id>`), or with the agent's `resume` from § Per-agent
declarations. This is the manual form of § Stop and resume, and it starts a
new Agent Harbor session id.

## Canary Rollout

Serves: LU-AREQ12 to LU-AREQ17, LU-AREQ6. Recommended by agent-upgrades
(pin-canary-spec) and decided by the operator on 2026-11-18, who adopted the
recommendation and added the fleet-stable rule (LU-AREQ16) and user fleets
(LU-AREQ17):

> I think we need to go for at least 3 months of supporting users in the
> wild. We can drop the support for internal pins as soon as the entire fleet
> is upgraded and demonstrated to run stable for 3 days. […] What is ah fleet
> rollout check? I guess we can indeed allow our users to apply similar
> canary updates when they have configured their agent harbor fleets for
> automatic updates. Our release publishing channels need to provide any
> necessary metadata that might be relevant for this. Happy to take your
> recommendation on everything else.

What is still ☐ Proposed (agent-upgrades / pin-canary-spec, not the operator) is
marked where it appears: the details of user fleets, below.

### Rings

A ring is a set of hosts that run the same Agent Harbor pin. There are three,
in rollout order:

| Ring     | Hosts                                                                                                                                                    | Why these                                                                                                                                                                                                                                                                        |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `canary` | nixos-ci-bare-001 (NixOS executor) and m4 (Mac)                                                                                                          | One host per client platform, each with real agent sessions every day. nixos-ci-bare-001 is already the operator's canary for the user-daemon hand-over (2026-11-14), and m4 the darwin module's (dotfiles guide, design step 6). Neither hosts the hub or the remote LLM proxy. |
| `hub`    | macbook-2012: the fleet hub, the remote LLM proxy and that host's own CLI and daemon; any other host that runs a fleet hub for the fleet joins this ring | The hub is a ring of its own because every client talks to it: moving it is the stage where the new server meets the old clients.                                                                                                                                                |
| `stable` | every other host: the other NixOS hosts, the other Macs, the self-managed hosts (home-pc, m1-mini) and eli-pc (Windows)                                  | The rest of the fleet.                                                                                                                                                                                                                                                           |

The hosted control plane is not a fleet host: its releases have their own
staged rollout in infra and are outside this section.

A host's ring is configuration of the host, in infra for the hosts infra
manages and in the dotfiles for the self-managed ones and eli-pc; a host with
no ring is `stable`. The ring of a host never lives in the public actions
repository, so the host list is not published.

### Order of the stages

Each stage moves one ring to the candidate pin C, from the stable pin S:

1. **`canary`.** The canary clients run C against the hub of S: the
   new-client, old-server direction, which is also the direction of a user in
   the wild who upgrades their client first. Soak: 24 hours.
2. **`hub`.** The hub runs C against the stable clients of S: the
   new-server, old-client direction, the configuration of 2026-11-18, now
   reached only after HCC-AREQ5 has tested it and the canary has soaked.
   Soak: 6 hours.
3. **`stable`.** The remaining hosts move to C. The rollout ends when every
   host reports C and the Fleet Test Plan's stage 3 holds.

The order is the same for every pin. A pin whose delta touches only the hub
(no crate any client links, checked from the dependency graph of the diff)
may skip the canary soak, not the canary stage; a pin that touches only
clients still passes through the hub stage, which then changes nothing on the
hub's side but its host's own clients. No stage moves two rings at once, and
at any time the rings span at most the window of HCC-AREQ1 (LU-AREQ13).

A new candidate may enter `canary` while the previous one is still in a later
stage, as long as the window holds; the earlier candidate's later stages then
take the newer one directly once it has passed the canary stage, which skips
the earlier pin on the hub and stable rings.

**An urgent pin** (a fix for a live incident, or a security fix) goes through
the same stages with the soaks shortened to 1 hour, on the operator's word,
recorded in the rollout record.

### Promotion gate

A stage passes when, over its whole soak, on the ring's hosts and on the hub:

| Signal           | Healthy when                                                                                                                                                                                                                                   | Source                                                           |
| ---------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------- |
| Alerts           | none of Fleet-Observability's alerts fired for the ring's hosts or the hub (the alerts observability-mgr is adding, the CPU alert among them)                                                                                                  | Fleet-Observability.md, as observability-mgr specifies it        |
| CPU              | no Agent Harbor process (hub, daemon, recorder, follower, viewer, LLM proxy) used more than half of one core averaged over 5 minutes, unless the alerts define it                                                                              | the alerts, or `ah daemon status` and the process table          |
| Hub errors       | the hub's `5xx` and timeout ratio, and the p95 latency of each route, no worse than in the 24 hours before the stage, beyond noise (2× ratio, 1.5× latency)                                                                                    | the hub's metrics (Fleet-Observability.md § 5)                   |
| Compatibility    | no client listed `incompatible`; every ring host's daemon and proxy report C to the hub; every recorder reports C, or is a `runner behind` that OD-14 keeps on its build and reports a pin the compatibility window (LU-AREQ13) still supports | the hub's client table (HCC-AREQ2)                               |
| Session survival | every session running on a ring host before its switch is running after it or ended by its own agent; none `stopped`, `failed` or `interrupted` by the rollout                                                                                 | `ah upgrade status` before and after, Fleet Test Plan stage 3    |
| Executors        | every executor in the ring reconnected within 2 minutes of its switch and did not reconnect more than 3 times an hour afterwards; the hub's count is unchanged                                                                                 | the hub's executor presence (Fleet-Observability.md FOBS-AREQ11) |
| Use              | each canary host ran at least one real session for 2 hours of the soak, with a daemon hand-over and a recorder reconnect                                                                                                                       | the session list                                                 |

### `ah fleet rollout check`

The operator asked what it is. It is a new, read-only `ah` command (LU-M14)
that answers one question: "may this pin move to the next ring?" It reads
what the hub and the hosts already publish (alerts, metrics, the hub's client
table, the session list), evaluates the promotion gate above for one ring and
one pin over the soak that just ended, and prints each signal with its
value, its threshold and pass or fail; it changes nothing on any host. Its
`--json` report is what a promotion attaches, and the pin files' CI refuses a
promotion without a passing one, so no pin moves on a person's or an agent's
impression of the logs.

```sh
ah fleet rollout check --stage canary --pin <rev>    # after the canary soak
ah fleet rollout check --stage hub --pin <rev>       # after the hub soak
ah fleet rollout check --stage fleet --hours 72      # LU-AREQ16: whole fleet stable for 3 days
```

`--stage fleet` evaluates the same signals on every host of every ring for
the given hours, and is the evidence LU-AREQ16 asks for before support for
older pins is dropped. A user fleet (below) runs the same command against its
own hub.

**Promotion is manual and gated.** The manager (agent-upgrades) or the
operator promotes, and only with a passing report; a promotion request
without one is refused (§ Pin files). Rollback of the `canary` ring is also a
manual step, one command. Making either automatic waits until the alerts have
run for a month without false alarms.

### Pin files

The pin moves to `metacraft-labs/metacraft-github-actions` `pins/` (operator
decision, 2026-11-17; schema agreed: one JSON file per tool, `schema: 1`,
`tool` equal to the file name, unknown fields refused). Rings fit that schema
without changing it: **one file per ring**, each a complete schema-1 pin.

```
pins/agent-harbor-canary.json   tool "agent-harbor-canary"   ring canary
pins/agent-harbor-hub.json      tool "agent-harbor-hub"      ring hub
pins/agent-harbor.json          tool "agent-harbor"          ring stable (the agreed file, unchanged meaning)
```

- **A new candidate** is a change to `agent-harbor-canary.json` only
  (`tools/update-pin.sh agent-harbor-canary <rev>`).
- **A promotion** copies `rev`, `narHash` and `attrs` from one ring's file to
  the next (`tools/promote-pin.sh agent-harbor canary hub`, then
  `… hub stable`) and refuses any other change. Its pull request carries the
  gate report.
- **A rollback** sets a ring's file back to the pin of the ring after it
  (`tools/promote-pin.sh agent-harbor hub canary --rollback`), or the hub's
  to the stable pin.
- **The actions repository's CI** adds two checks to the agreed four: the
  ring files of one tool are ordered (each later ring's `rev` is an ancestor
  of, or equal to, the earlier ring's, through the GitHub compare API), and
  the rings span at most the window (the `apiRevision` of each ring's tree,
  read from the tree). A third check refuses a pin whose fleet floor
  (`minPinRevision`) is above a pin the fleet still runs or has not run a
  newer pin over for a passing `--stage fleet --hours 72` report
  (LU-AREQ16). Between rollouts all three files are equal.
- **Readers.** A reader that knows nothing of rings reads `agent-harbor.json`
  and gets the stable pin, as agreed. infra's `lib/agent-harbor-pin.nix`
  takes `{ system, ring }` and reads `agent-harbor-<ring>.json`, or
  `agent-harbor.json` for `stable`.

Rejected: a `ring` field in one file per ring (a schema change after the
schema was agreed, and two files with one `tool`), and one file holding every
ring (a schema change, and every promotion edits the file every reader
reads).

### Deployment

- **infra.** Each host declares `mcl.agentHarbor.ring` (default `stable`);
  its system `ah`, user-daemon hand-over, hub and LLM proxy take the ring's
  pin. infra's `agent-harbor-system-pin` check compares each host with its
  ring's file. A promotion reaches infra as a lock bump of its
  `metacraft-actions` input; the system closures of only that ring's hosts change, so
  the live CI deploy gate publishes new manifests
  (`cache.metacraft-labs.com/mcl-deployments/<host>/latest.json`) for those
  hosts only, and `mcl-deploy-agent` on every other host has nothing to
  activate. The merge stays the deploy (dotfiles guide § 7).
- **dotfiles.** home-pc, m1-mini and eli-pc declare their ring in the
  dotfiles (default `stable`); `home-switch` (and `home-switch.ps1
-UpdatePins` on eli-pc) takes the ring's file. A self-managed host follows
  its ring at its next switch after the promotion, as it follows a pin today.
- **Each stage, on its hosts:** the switch runs `ah upgrade apply` (LU-M7);
  the manager reads `ah upgrade status` before and after, as the Fleet
  Procedure says.

### Rollout record

Each rollout keeps one record, in the pin's pull requests: the candidate, its
HCC-AREQ5 report, each stage's start, soak end, gate report and promotion,
any rollback with its cause, and the fleet-stable report of LU-AREQ16 once
the whole fleet has run the pin for 3 days.

### User fleets

Serves LU-AREQ17. ☐ Proposed (agent-upgrades / pin-canary-spec, not the operator).

A user's fleet is a self-hosted hub with its executors and clients
([Self-Hosted-Fleet.md](Self-Hosted-Fleet.md)); "automatic updates" is the
hub's update policy, `[fleet.updates] mode = "automatic"` (the other modes are
`notify`, which only reports a new release, and `off`). With automatic
updates on:

- **Rings.** The fleet's administrator names a ring per host in the hub's
  fleet configuration (`[fleet.updates.rings] canary = ["host-a"]`); hosts
  not named are `stable`, and the hub itself is the `hub` ring, as in our
  fleet. A fleet with no canary host named updates in two stages: hub, then
  the rest.
- **What starts a rollout.** The hub reads the release metadata of the channel
  its hosts install from (Packaging.md § Release Metadata). A release enters
  the canary ring when it is published and its metadata says the fleet's
  current release is inside its window; a release whose window would refuse
  a host the fleet still runs is not taken automatically, and the hub says
  why (HCC-AREQ6).
- **Soaks and urgency.** The soaks are the ones above unless the release
  metadata carries other hints (a security release's shorter soak); the
  administrator may lengthen them, not shorten them below the metadata's.
- **Promotion is automatic** for a user fleet, since automatic updates are what
  the user asked for: the hub promotes a ring when `ah fleet rollout check`
  passes for its soak. **A failing check stops the rollout** at that ring,
  leaves the earlier rings on the release, and notifies the administrator
  (the hub's notification channels); rollback is the administrator's command,
  `ah fleet rollout rollback --stage <ring>`.
- **Each host updates itself** through the channel it was installed from (the
  package manager or the app's updater), at the time its ring is promoted; the
  hub hands it the version to take, so a host never takes a release its ring
  has not reached.

The signals a user fleet lacks (it may run none of Fleet-Observability's
alerts) count as passing only when the administrator has said so in the
configuration; by default a missing signal fails the check, and the report
says which one is missing.

## Defects Found (2026-11-03)

| Issue                                                                                  | Effect on upgrades                                                                                                             | Fixed by         |
| -------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ | ---------------- |
| `2026-11-03-first-launch-after-a-hot-upgrade-replaces-the-upgraded-daemon`             | the successor (and any recorder-respawned daemon) publishes a payload identity no client computes; the next launch replaces it | LU-M1            |
| `2026-10-31-a-daemon-restart-marks-a-running-interactive-session-stopped`              | every non-hand-over restart marks live sessions `stopped` for good                                                             | LU-M2            |
| `2026-11-02-an-agent-session-keeps-calling-the-ah-it-was-launched-with-…`              | an old `ah` replaces a newer daemon with its own build (downgrade)                                                             | LU-M2            |
| `2026-11-03-a-daemon-auto-spawned-inside-an-agent-session-dies-when-that-session-ends` | the shared daemon dies with one session                                                                                        | LU-M2            |
| `2026-11-03-closing-the-viewer-of-an-ah-agent-launch-ends-its-agent`                   | viewer and recorder are one process                                                                                            | LU-M3            |
| dotfiles `issues/2026-11-03-home-switch-never-hands-the-per-user-daemon-over.md`       | the fleet's per-user daemons are never handed over                                                                             | LU-M7 (dotfiles) |

### Daemon identity (LU-M1)

Serves: LU-AREQ7.

A daemon's PID-file `version` is the payload identity
(`payload_version_for_executable`) of its **identity executable**, chosen by the
rule every strict client applies to itself: `AH_BIN` when set, else the
running executable (`identity_executable`, shared by both sides). The two
differ under the Nix packages, whose wrapper exports `AH_BIN=<pkg>/bin/ah`, a
script that execs `.ah-wrapped`. A spawner may pass the identity in
`AH_DAEMON_PAYLOAD_VERSION` (the CLI does); a daemon given none computes its
own. The hand-over successor (and the rollback daemon, which is spawned the
same way) is given `AH_BIN=<its daemon binary>` instead of inheriting the
coordinator's, and no longer the installed-version directory's name; the
activation store's version id stays in `AH_RUNTIME_VERSION` and
`AH_RUNNER_VERSION`, where live references read it. This describes a
spawned successor; a macOS daemon is not spawned but execs in place
(§ Daemon replacement, "Which binary a supervisor starts on macOS"). The
exec'd image keeps the daemon's own environment: `AH_RUNTIME_ROOT` and
`AH_ACTIVATION_STORE` are replaced with the values the activation publishes,
the payload stamp is dropped, and `AH_BIN`, when set, names the program
exec'd. A fallback or restart image keeps the old environment as it was
([Daemon-Hot-Upgrades.md § In-place hand-over (macOS)](Daemon-Hot-Upgrades.md#in-place-hand-over-macos)).

A process that runs an app bundle's daemon binary
(`<App>.app/Contents/Resources/cli/ah`) is the exception: its identity
executable is that binary, whatever `AH_BIN` says, on the daemon's side and
on a client's alike. The bundle's `ah` is the binary itself, not a launcher
of its package, so an `AH_BIN` that names another file there was inherited
from another install's environment (a session's, or a wrapper on the
person's `PATH`) and does not lead to the running image. A daemon that
published it would not be recognised as the bundle's daemon by the rule
"never displace the bundle" (§ Daemon replacement), and a client would
replace it. _Approved 2026-12-12 by ZK (daemon identity on macOS)._

Such a process also computes its identity itself when a spawner passed
`AH_DAEMON_PAYLOAD_VERSION`: the stamp is the identity of the program the
spawner started as the spawner identified it, and a wrapper that execs the
bundle's binary stamps the wrapper. A launchd start passes no stamp either
way, because the registration never carries one and launchd starts the job
with the registration's environment. A process reaches the bundle's binary
through a symbolic link too (an `ah` on `PATH` linking into the bundle); its
identity executable is then the binary's canonical path.

The identity also fingerprints the host tools on `PATH` (QEMU, Docker,
Podman, SSH, …). A successor started by an activation hook with a different
`PATH` from the person's shells (the Home Manager activation environment, a
systemd unit's minimal `PATH`) is still replaced by the first strict launch.
LU-M2 closes that gap in two ways ([OD-18](#od-18-the-path-part-of-the-daemon-identity)):

- on Linux the successor inherits the predecessor daemon's `PATH` (read
  from `/proc/<pid>/environ`, or, when the kernel refuses that for a
  non-dumpable predecessor, from the `path_env` its PID file publishes), so a
  hand-over never changes the fingerprint by itself. macOS has no `/proc`: there the Home Manager module's
  activation runs the hand-over command, and only that command, with the
  user's ordinary `PATH`. That is the Nix profile directories, then
  `/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin`, then Homebrew's
  `/opt/homebrew/bin:/opt/homebrew/sbin`, instead of the minimal activation
  `PATH` that every session the successor launches would otherwise inherit.
  The next rule covers the fingerprint difference that may remain. That
  activation route is superseded on macOS: with AQ7's in-place hand-over
  (on `agents` since 2026-11-25), the daemon execs the new build in place
  under launchd, and no activation starts a successor (§ Daemon replacement,
  "Which binary a supervisor starts on macOS"). The exec'd image runs with
  the daemon's own environment, `PATH` included, so the hand-over alone does
  not change the fingerprint on macOS either
  ([Daemon-Hot-Upgrades.md § In-place hand-over (macOS)](Daemon-Hot-Upgrades.md#in-place-hand-over-macos));
- a strict client never replaces a daemon of the current build (§ Daemon
  replacement), whatever its host tools, and logs the difference instead.

**One package, whichever side of the wrapper.** The identity names a path,
so a wrapper and the binary it execs publish two identities for one package:
a daemon started through `<pkg>/bin/ah` names the wrapper, and a client that
identifies by its own running executable (`ah review`, which spawns from
`current_exe`, or any client without `AH_BIN`) names `.ah-wrapped`. On Linux,
when no build is current (§ Daemon replacement), a strict client keeps a
daemon of the package it would start and logs why (`KeepSamePackage`). That
is a daemon for which all of these hold:

- a daemon holds the instance lock;
- the PID file's process runs the client's own binary file:
  `/proc/<pid>/exe` has the same device and inode as the client's;
- it runs under the runtime root the client's spawn would pass:
  `AH_RUNTIME_ROOT` in its `/proc/<pid>/environ` names the same directory
  as the one in the client's spawn environment (compared by canonical
  parent and final name);
- where the kernel refuses `/proc/<pid>/exe` or `/proc/<pid>/environ`
  (`EACCES`: a non-dumpable daemon, APR-AREQ6), the `executable` and
  `runtime_root` the daemon published in its PID file
  ([Auto-Daemonization.md](Auto-Daemonization.md) § _PID file_) stand in for
  the refused entry, for a process whose real uid is the client's. A PID file
  without `executable` predates them, and such a daemon is not kept by this
  rule;
- the two identities agree apart from the `bin:` part. That is the release
  version, and the host tools unless the client's policy lets them drift.

The binary alone does not name the package. Two packages may wrap one
unchanged binary with different libraries and sandbox tools, and the
runtime root tells them apart. A client whose spawn environment names no
runtime root never matches; one that inherited a root (a session's
environment, Home Manager's session variables) is compared by it. A rebuilt binary is a new file, so a stale
development daemon is still replaced. When a build is current, the
current-build rules decide alone. Other platforms keep the identity and
current-build rules unchanged.

_Amended in LU-M2 (2026-11-04): on nixos-ci-bare-001 such a client replaced
the activation's hand-over successor with a daemon of the very same package,
ending its sessions. The successor was the current build, which a client
that reads the activation store keeps, so that client cannot have read the
store (its environment named none, or the store did not govern its PID file)
and the identity rule applied. Two alternatives were rejected:_

- _Mapping `.<name>-wrapped` to a sibling wrapper in the identity. The
  installed package nests several wrappers in different store paths, so no
  sibling names the package's `bin/ah`, and the mapping would fingerprint a
  script instead of the binary._
- _Matching the binary file alone. It would keep a daemon of an older
  package that shares the binary._

### Daemon replacement (LU-M2)

Serves: LU-AREQ1, LU-AREQ7.

The payload identity of LU-M1 says only whether two builds are the same; it
cannot be ordered. "Current" is a separate fact, implemented in LU-M2
(`crates/ah-server/src/current_build.rs`):

- **What is current.** The runtime root named by the current pointer
  (`current.json`) of the activation store in `AH_ACTIVATION_STORE`, which
  the Home Manager module exports and moves on every switch. A build is
  current when its executable's canonical path lies under that root, or in
  the very directory the root's `bin/ah` resolves to; for
  a daemon, the executable its payload identity names. The second case is a
  package that only links another one's `bin`, as the fleet servers' does.
  For such a package the activation records as the root the sibling package
  the launcher lives in, so that clients that know only the first case agree;
  the pointer's `installed_version_dir` keeps the activated directory, which
  the runtime pin links to and the successor runs with. A host whose
  environment names no activation store has no current build, and the
  identity policy of LU-M1 applies unchanged. The fleet gets a store from
  the Home Manager module (LU-M2's dotfiles deliverable). _Amended in
  LU-M2: the draft read "current" from a new `activation_version` PID-file
  field, and without a store from the canonical target of `command -v ah`
  in a login environment. The identity executable already names the build,
  so no field is needed. A `PATH` lookup is unreliable here: sessions
  prepend their own store path, dev shells and tests have their own `ah`,
  and the lookup would make an isolated test daemon depend on the host's
  install._
- **Which daemon it governs.** The activation records the PID file of the
  daemon it handed over in the pointer's metadata (`daemon_pid_file`), and
  the rules below apply only to that daemon. A process that inherited the
  user's `AH_ACTIVATION_STORE` but runs a daemon of its own (a dev-build
  test, an isolated `AH_HOME`) is not governed by it. That is a statement
  about these replacement rules, not about which daemons the upgrade policy
  covers. Isolated daemons are for explicit dev-build tests only, and an
  operator's session never runs on one: `ah <agent>` sessions the fleet launches always use
  the user's primary daemon, which rollouts upgrade, and an installed
  (`release`-channel) `ah` ignores a dev shell's worktree suffix. An
  isolated daemon that nonetheless holds live sessions falls under this
  spec's upgrade policy like the primary one; a rollout's activation
  reaches it as "A rollout's activation and isolated daemons" below says.
  _Amended 2026-11-04 per the
  operator's decisions of that day (issue
  `2026-11-04-a-session-launched-inside-an-agent-harbor-dev-shell-is-recorded-by-a-stale-worktree-daemon`,
  § Decisions, 1 and 2; agent-harbor d9e4d8c446, dotfiles 617be7d). The
  sentence read as if isolated daemons were outside the rollout hand-over
  altogether._ A pointer without the record
  (an older activation) governs only the user's default daemon. Clients read
  the pointer without the store's lock (a sandbox may see it read-only); a
  store that exists but cannot be read keeps whatever daemon runs.
- **A client never replaces the current daemon.** A strict client whose own
  build is not current uses the current daemon and logs why. So does a
  client of the current build whose host tools differ (OD-18). A client
  replaces a daemon of another build only when what it would start is
  current (its own executable is, or the current build has a launcher, to
  which every spawn is rewritten), or when the daemon is unreachable. When neither the daemon nor
  the client is current, the daemon is kept: replacing it would not move
  the host forward.
- **A displaced daemon leaves.** A daemon owns its PID file, its instance
  lock and its socket paths for its whole life, and only its own shutdown
  releases them. If another process takes them over while it runs, it
  notices and leaves. That happens when another process holds the lock on
  the file that replaced its instance-lock file, or when its PID file names
  another live process (a writer that takes no lock, such as an older
  build).
  - Every 30 s (`AH_DAEMON_DISPLACEMENT_CHECK_SECS`; `0` disables it) it
    checks both.
  - A lock file that is only removed, or replaced by one nobody locks, is
    not a displacement. The daemon takes the lock again and stays.
  - A displaced daemon logs why (the PID-file case names the process), and
    waits until it has no live child process left: a session it started
    itself is not cut off. Then it runs its ordinary shutdown. That shutdown
    releases only what it still owns: the PID file only while it names this
    daemon, the socket files only while they are the inodes it bound.
  - It waits for its children rather than for adoption: a child of a
    process cannot be handed to another, so a runner it started ends with
    its session or is replaced by the successor's.
  - Linux only, where `/proc` lists its children. Elsewhere a displaced
    daemon logs that it cannot count its children and keeps running until
    it is stopped, as before.

  Known limits:
  - Sessions it did not start are cut off when it leaves. Recorders of
    sessions launched with `--detach` by a CLI, and TUI or GUI
    connections, connect to it rather than being its children.
  - While it waits it still accepts work (its fleet enrollment and REST port
    stay open).
  - A daemon with a permanent helper child, such as the plugin host under
    `experimental.plugins`, never reaches zero children and so does not
    leave.

  _Added in LU-M2 (2026-11-05): on nixos-ci-bare-001 three replaced
  primaries ran for hours on the primary's socket paths beside their
  successor, without children, until someone sent them SIGTERM (issue
  `2026-11-04-replaced-primary-daemons-keep-running-for-hours`). How their
  coordinates were taken over is not proven. The rule makes a daemon
  leave however it happened._

- **A rollout's activation and isolated daemons.** After it hands the
  primary over, the activation looks at the user's isolated daemons. A dev
  shell gave each one a state directory of its own. Its name is the
  worktree suffix (`<worktree dir name>-<hash>`), and it sits under the
  default state directory: on Linux,
  `~/.local/state/agent-harbor/<suffix>/server.pid` with its database at
  `~/.local/share/agent-harbor/<suffix>/daemon.sqlite`. Every subdirectory
  whose `server.pid` instance lock is held is looked at. For each one:
  - It is left alone when it runs a dev build: its PID file's build channel
    is not `release`, as a dev-build test's daemon has. It is also left
    alone when it runs the current build, or when its PID file does not
    name the process that holds its lock (on Linux, from `/proc/locks`, and
    owned by this user).
  - Otherwise it is stopped with SIGTERM, its ordinary shutdown, only when
    it provably holds no session. That means its database (the one the
    process has open, else the derived path) lists no session in a status
    other than `stopped`, `completed`, `failed`, `cancelled` or `reclaimed`,
    and it has no live child process. A `finished` session still holds its
    resources and counts.
  - Every doubt leaves it running and reported: a database not found or not
    readable, children that cannot be counted, a lock holder that cannot be
    confirmed. Off Linux the last two are always so, and nothing is stopped.
  - One that holds sessions is reported on standard error with the host,
    the daemon's pid and its session ids, and left running. The next rollout
    looks again.

  Isolated daemons are not handed over. A successor would need that
  daemon's state paths, which a release build no longer derives from a dev
  shell (`d9e4d8c446`). Their sessions need no hand-over: no operator
  session starts on one any more, so they end where they run.

  Known limits:
  - A foreground session's recorder started by a build from before
    2026-11-17 may be registered with the primary rather than the isolated
    daemon: such builds put an `AH_HOME`-scoped daemon's task-manager socket
    at the per-user path, so the isolated daemon's database can omit a
    session whose client still talks to it. Since then an `AH_HOME` without
    `AH_SOCKET_DIR` scopes that socket too, and since 2026-11-18 so does a
    dev-mode worktree (`ah-dev/<checkout>/`,
    [Auto-Daemonization.md](Auto-Daemonization.md) § Sockets and ports).
    A successor takes the task-manager socket its predecessor's PID file
    names, so a dev daemon of an older build that holds the per-user socket
    keeps it across a hot upgrade; only a restart moves it. An `AH_HOME`
    daemon's socket moved to `$AH_HOME/run/task-manager/` on 2026-11-25
    (AD-AREQ10): a successor handed the transition path
    `$AH_HOME/task-manager.sock` serves it and binds the
    `run/task-manager/` socket too, and keeps the transition path in its
    PID file's `task_manager_sock`, so a rollback successor of an older
    build is handed the path it serves.
  - A stale row (a session whose recorder died) keeps its daemon running
    and reported on every rollout. No release build starts that daemon
    again, so an operator stops it.

  The activation's result and exit status are those of the primary's
  hand-over; this step only reports. _Decided 2026-11-05 by the fleet
  manager (option A of three), applying the operator's decision 2b._

- **Which binary a supervisor starts on macOS.** _Aligned on 2026-11-24, at
  agent-upgrades' request, with the operator's decisions on the macOS
  daemon:
  [Computer-Use.md DMI-AREQ1, decision D6](Computer-Use/Computer-Use.md#dmi-areq1-one-grant-to-agent-harbor-makes-ah-desktop-work-from-anywhere)
  of 2026-11-12, the three decisions beside it ("Activation on macOS hands
  over in place", 2026-11-20; "Never displace the bundle", 2026-11-21; "The
  bundle wins on fleet Macs too", 2026-11-23), and
  [Packaging.md PKG-AREQ8](Packaging.md#pkg-areq8-a-fleet-macs-deploy-installs-the-full-end-user-app-activates-every-part-of-it-and-checks-it-statusapproved)
  of 2026-11-21. The three later decisions are recorded and built by the
  Agent-Driven Acquisition Gaps milestone AQ7. AQ7's code is on `agents`
  since 2026-11-25 (merge 143a9c86ff), and its live checks on a Mac are
  still pending. The decisions are authoritative; this item only states what
  they mean for live upgrades, and marks its own inferences._
  - **launchd starts the daemon, always.** On macOS no `ah` starts the
    daemon as its own child, and no activation starts an overlapping
    successor: launchd runs one instance per label, and a forked successor
    would be neither launchd's job nor the code identity the macOS grants
    follow. `ensure_daemon_running` asks launchd to start the registered
    LaunchAgent, registering it first if needed, and a daemon still running
    as a CLI's child (an older build) is handed over to a launchd-started
    one before it serves a desktop request (D6).
  - **Host tools alone never replace a macOS daemon.** A strict client on
    macOS keeps a live daemon whose payload identity differs from its own
    only in the host tools (the `runtime-tools` part), and logs the
    difference. launchd starts the replacement with the LaunchAgent's
    environment, not the client's, so the replacement would resolve the
    same tools as the daemon it replaced, and every launch from a shell with
    other tools on its `PATH` would restart the daemon again. _Approved
    2026-12-12 by ZK (daemon identity on macOS)._
  - **An upgrade execs in place.** An activation
    (`ah server activate-installed-version`, `ah upgrade apply` step (1))
    has the running daemon drain its in-flight requests and exec the new
    build under its own pid, passing its listening sockets across the exec.
    It stays launchd's job with the same identity, and no client is refused
    meanwhile. A new build that cannot become ready is replaced in place by
    the previous one, once (decision of 2026-11-20). The mechanism, including
    the environment the exec'd daemon runs with, is
    [Daemon-Hot-Upgrades.md § In-place hand-over (macOS)](Daemon-Hot-Upgrades.md#in-place-hand-over-macos).
    Runners are not the daemon's children after their double fork
    (§ Who starts the runner), so the exec leaves them running. Their
    control links and event uplinks end at the exec and are made again to
    the new image, from the listen queue: the control link re-registers and
    resends its output from the offset it announces, and the uplink resumes
    from the last event the daemon confirmed. REST/SSE and ACP clients
    reconnect from their cursors.
  - **Where the signed bundle is installed, the bundle is the daemon**
    (decision of 2026-11-21). The daemon that runs is the bundle's daemon
    binary (`<App>.app/Contents/Resources/cli/ah`), not a Nix-store or
    activation-store build:
    - an activation refuses a non-bundle build only when it would hand over
      a daemon running the bundle's binary, naming the operator action;
    - a client never replaces a bundle daemon with a non-bundle build;
    - the LaunchAgent registration is never pointed at another program
      while the bundle is installed, neither by its program nor by the
      `AH_BIN` its environment carries, which names the bundle's daemon
      binary when it is set;
    - a daemon that is not the bundle's binary, on a Mac where the bundle is
      installed, execs the bundle's binary in place as the first step of a
      fresh start (for example one started by nix-darwin's
      `com.agent-harbor.daemon`, which runs the Nix profile's `ah`), with
      the exceptions that decision states (no loop, no known-bad build).

    These rules take precedence over "A client never replaces the current
    daemon" (above) and "Daemons are started from the current build"
    (below) wherever the bundle is installed.

  - **Fleet Macs get the pin as that bundle** (decision of 2026-11-23). A
    fleet Mac's deploy installs the CI-signed full end-user app and
    activates every part of it (PKG-AREQ8, planned as BPP-M4), so the
    fleet's pinned build reaches the Mac as the bundle, and the bundle's
    daemon is the one that runs, not the Nix-pinned `ah`. The same CI step
    signs the standalone `ah`, which fleet Macs install next to the app
    ([PKG-AREQ9](Packaging.md#pkg-areq9-a-dispatched-workflow-in-this-repository-signs-a-pinned-revisions-app-and-standalone-ah-and-publishes-them-to-the-fleet-store-statusapproved)).
  - **With no bundle installed** (a Nix-only Mac, a developer's), the
    daemon is still started through launchd (D6), its registration may name
    the Nix-store or activation-store build, and an upgrade still execs in
    place. Such a daemon cannot hold the macOS grants, so desktop requests
    are refused with an actionable error (decision of 2026-11-21).

  _Superseded._ Until 2026-11-24 this item described, from 2026-11-05, a
  different route for the fleet's Macs: the Nix-pinned `ah` from the
  `agent-harbor` flake input supplied the CLI, the daemon and the hub; the
  Home Manager module installed no LaunchAgent, and its activation handed
  the daemon over to an overlapping successor that was the activation's
  child, not launchd's, so nothing restarted it when it exited; a
  LaunchAgent that `ah server autostart` registered (`KeepAlive` false)
  started, at login only, the path its plist named, which a daemon rewrote
  at its start when `daemon.autostart` was on and a stale registration named
  this daemon's own profile; and the app bundle's own LaunchAgent was the
  product path for users without Nix, outside the fleet's module. The
  decisions above replace that route, and the bundle is now the fleet's
  path too. Until BPP-M4 lands and a pin carrying AQ7 reaches them, fleet
  Macs still run the old route, so the Local Network defect below still
  applies to them.
  - **macOS Local Network access.** macOS lets a process reach hosts on
    the local network only with the Local Network permission of the
    process it is charged to (its "responsible" process, inherited from
    whoever started it), and a background process cannot ask for it.
    _Observed 2026-11-05 on m3_ (issue
    `2026-11-05-a-mac-daemon-handed-over-over-ssh-loses-the-lan-hub-when-the-session-ends`):
    the pin-8 successor, started by an activation that ran over SSH, was
    charged to that SSH session (`com.apple.sshd-keygen-wrapper`). It reached
    the hub for 105 s. About 4 s after the session exited, the kernel's
    network policy (NECP) cut its open connections and has refused every new
    one to the LAN hub with `EHOSTUNREACH`, while a shell on the Mac still
    reaches the hub. Inferred from that one trace, not yet tested
    separately: access follows the live responsible process, so a daemon
    started from a terminal window keeps it while that terminal app runs,
    and one handed over from SSH keeps it only while the session lasts. The
    daemon keeps retrying with new connections. The server pool reports the
    refusal once per outage at ERROR (`upstream_server_local_network_refused`)
    and in the server's `last_error`, naming the remedy: run the hand-over
    again from a terminal window in the Mac's GUI session. How the decisions
    above settle it is
    [OD-21](#od-21-local-network-access-of-a-mac-daemon-across-upgrades).

  _Recorded 2026-11-05 at the operator's request, after the pin6 rollout
  left every Mac on its old daemon (the module's activation was
  Linux-only)._

- **Daemons are started from the current build.** Every spawn of a governed
  daemon runs the current root's `bin/ah`, whatever the spawning process
  runs, with nothing of the spawning build's runtime environment: `AH_BIN`
  and `AH_RUNTIME_ROOT` name the current build, the installed-version names
  follow its root, the variables a launcher derives from its own install
  (`AH_LIB_DIR`, `AH_RUNTIME_GC_ROOT`, `AH_SANDBOX_TOOLS_DIR`, the payload
  stamp, …) are dropped so the current launcher derives them, and `PATH`
  loses the fixed (store) directories whose `ah` is another build's. The
  hand-over successor's inherited `PATH` is cleaned the same way. The spawning process may be a recorder of an old session, or a
  client of an old build that finds no daemon. Under `new-sessions`,
  runners on old builds live for days, and spawning from their own build
  was the main source of downgrades. In builds with AQ7, no spawn starts
  the daemon on macOS. launchd starts it, an upgrade execs in place, and where
  the bundle is installed its daemon binary runs (§ "Which binary a
  supervisor starts on macOS", above).
- **Restarts keep live sessions running.** A daemon starting outside a
  hand-over does not mark a `running` session stopped while its runner is
  alive. Only a session whose runner has not re-registered within the grace
  window **and** whose runner process is gone becomes `stopped`. The status
  the reconciler writes is preceded by its own mark
  (`daemon_restart_stopped`), so a runner that re-registers later restores
  `running` without undoing an operator's stop.
  - _Implemented:_ the grace, the mark and the revival landed with issue
    `2026-10-31-a-daemon-restart-marks-a-running-interactive-session-stopped`
    (`crates/ah-server/src/session_adoption.rs`). LU-M2 adds the runner
    process: a daemon records the pid (and on Linux the start time) of each
    session's attested recorder when its control link registers
    (`recordings/<id>/recorder-process.json`). The next daemon's start
    leaves a session whose recorded process still runs `running` past the
    grace, and stops it only when that process exits before reconnecting.
    Foreground launches write no runner manifest, so the manifest the draft
    named could not serve here. The runner's `Runner` live reference in the
    activation store, which names its session and pid, spares that session
    the same way (`crates/ah-cli/src/daemon/live_runners.rs`); it spares no
    other session. _Amended 2026-11-05: a start skipped reconciliation for
    every session while any runner lived (issue
    `2026-11-05-a-daemon-started-while-any-runner-lives-never-stops-the-sessions-its-predecessor-left-so-the-hub-keeps-them-running`)._
  - _Display:_ the visible `reconnecting` state of
    [OD-5](#od-5-the-status-of-a-session-during-the-reconnect-window)
    (shown as such, never as `stopped`) is part of LU-M7 (§ Display). It
    cannot be a new `SessionStatus`: older clients, and the hub, reject an
    unknown status, so it is an additive field of the session view.
    _Implemented_ in LU-M7: the daemon's recording aggregator keeps the set
    of sessions it awaits (`ah_rest_server::reconnect_window`) and the REST
    session list and detail report it
    (`crates/ah-server/tests/daemon_restart_adoption.rs`,
    `a_session_awaiting_its_live_recorder_reads_reconnecting`).

### Stale runner references

A recorder that pins its runtime root records a `Runner` live reference in the
activation store and removes it when it exits. A recorder killed outright (an
OOM kill, a host crash) leaves the reference behind. Until 2026-11-05 the
successor's pre-drain validation refused any runner reference whose pid was
dead, so one such leftover blocked every later hand-over on the host: the
pin-7 rollout failed on nixos-ci-bare-002 with "live runner reference … points
at dead pid 563153", left from a crash hours earlier (issue
`2026-11-05-a-runner-reference-left-by-a-crash-blocks-every-hand-over`). The
same leftover also made every later daemon start skip its stale-session
reconciliation, which counts live runner references the same way.

The rule now: neither the hand-over nor the start's reconciliation counts a
runner reference whose process is gone, and the hand-over removes it once the
live references have passed validation, so a hand-over that fails leaves the
store as it found it. Nothing is signalled. The process is gone when its pid
is dead (or a zombie), or when the pid belongs to another process, one whose
start time differs from the start time the reference records
(`process_start_ticks`, the Linux `/proc/<pid>/stat` start time, written by
recorders from this change on). When the start times cannot be compared (an
older reference records none; off Linux there is none to read), a live pid
counts as the runner: wall-clock times cannot stand in, since a process's
start time is derived from the boot time and moves with every clock step, and
such a pid never blocked a hand-over. A reference whose runner is alive is
validated and adopted as before, and its unsupported protocol version still
aborts the hand-over. A reference whose removal fails is logged and does not
block the hand-over. Known limit: a recorder running in another pid namespace
records a pid this rule reads in the daemon's; no production path writes one.
Test: `e2e_public_activation_reaps_runner_references_whose_process_is_gone`
(`crates/ah-cli/tests/daemon_hot_upgrade_m3.rs`).

## Tests

Serves: every LU-AREQ. Each test writes its own evidence directory and prints
only its path on failure; the LLM is the scenario mock (`llm-api-proxy
test-server`), and every agent, runner, viewer and daemon is the real binary.

| Test                                                                                               | Proves                                                                                                                                                                                                                                                                                                                                                                                                                          | Milestone |
| -------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------- |
| `unstamped_daemon_publishes_its_executable_identity`                                               | a recorder-respawned daemon is accepted by its build's clients                                                                                                                                                                                                                                                                                                                                                                  | LU-M1     |
| hand-over tests assert `assert_publishes_this_builds_identity`                                     | a successor is accepted by its build's clients                                                                                                                                                                                                                                                                                                                                                                                  | LU-M1     |
| `successor_behind_a_wrapper_publishes_the_identity_its_clients_compute` (LU-M1)                    | `ah <agent>` after a hand-over keeps the successor: it publishes the identity its build's clients compute                                                                                                                                                                                                                                                                                                                       | LU-M1     |
| `daemon_restart_keeps_live_sessions_running`                                                       | a restart leaves a session whose recorder process lives `running`, and stops it once that process exits                                                                                                                                                                                                                                                                                                                         | LU-M2     |
| `older_client_does_not_downgrade_the_current_daemon`                                               | an old build's launch uses the current daemon                                                                                                                                                                                                                                                                                                                                                                                   | LU-M2     |
| `current_client_replaces_an_older_daemon`                                                          | a client of the current build still replaces a daemon of an older one, and starts the current build                                                                                                                                                                                                                                                                                                                             | LU-M2     |
| `daemon_spawned_in_an_agent_tree_outlives_the_session`                                             | the shared daemon, started through the session's runner, survives the end of the session whose agent asked for it (OD-6)                                                                                                                                                                                                                                                                                                        | LU-M2     |
| `foreground_launch_survives_pane_kill`                                                             | `ah claude` in tmux; `kill-pane`; the agent keeps running and `ah session attach` repaints it (OD-1)                                                                                                                                                                                                                                                                                                                            | LU-M3     |
| `foreground_launch_exit_status_is_the_agents`                                                      | the viewer of a launch exits with the agent's status                                                                                                                                                                                                                                                                                                                                                                            | LU-M3     |
| `viewer_upgrade_in_place_tmux` / `_native`                                                         | the pane id, geometry and layout are unchanged; the placeholder shows; the repaint matches the runner's screen                                                                                                                                                                                                                                                                                                                  | LU-M4     |
| `viewer_upgrade_falls_back_to_previous_build`                                                      | a broken new build leaves the previous viewer running                                                                                                                                                                                                                                                                                                                                                                           | LU-M4     |
| `checkpoint_waits_for_running_tool` / `_open_menu`                                                 | no checkpoint while a tool runs or awaits approval, or a menu is open                                                                                                                                                                                                                                                                                                                                                           | LU-M5     |
| `checkpoint_waits_for_sub_agent`                                                                   | a running sub-agent (Claude Code `Task`) postpones the checkpoint until `SubagentStop` and the end of the turn                                                                                                                                                                                                                                                                                                                  | LU-M5     |
| `checkpoint_not_blocked_by_watcher`                                                                | a Monitor watcher and a background shell do not postpone the checkpoint; both appear in the capture (LU-AREQ8)                                                                                                                                                                                                                                                                                                                  | LU-M5     |
| `capture_lists_background_watchers_schedules_menus_queue_<agent>`                                  | per agent and tested version: each item class the declaration says is observable is in `session.restart.capture`; the others are `"unobservable"`                                                                                                                                                                                                                                                                               | LU-M5     |
| `capture_is_redacted`                                                                              | a background command with a token-shaped argument and a queued prompt with a secret are `[redacted]` in the capture and the summary                                                                                                                                                                                                                                                                                             | LU-M5     |
| `resume_summary_in_first_prompt`                                                                   | after an upgrade and after a crash recovery, the mock LLM receives the summary in the first request after the resume, under the 2 KiB / 20-item cap, with the overflow line when past it, delivered by the rules of § The resume summary (OD-17)                                                                                                                                                                                | LU-M6     |
| `checkpoint_upgrade_sends_summary_at_once_for_a_schedule_the_agent_does_not_rearm`                 | after an `eager` upgrade at an idle prompt, a captured scheduled wakeup the declaration does not mark `rearm` makes the summary go out at once (one turn, no prompt from a person); with every captured item marked `rearm`, nothing is sent until the next prompt (OD-17)                                                                                                                                                      | LU-M6     |
| `unplanned_restart_uses_the_last_activity_record`                                                  | after `kill -9` of the runner, the recovery's summary is built from the manifest's last activity record, marked stale                                                                                                                                                                                                                                                                                                           | LU-M6     |
| `discrepancy_is_logged`                                                                            | a background task the agent reports ended while its keeper still runs produces `session.activity.discrepancy` and is treated as running                                                                                                                                                                                                                                                                                         | LU-M5     |
| `declaration_version_probe_<agent>`                                                                | the shipped probe passes for every version in `tested_versions`, and fails, naming the check, for a build of the agent that breaks a declared signal (its turn-end hook disabled); a passing untested version is recorded `probed` (OD-20)                                                                                                                                                                                      | LU-M5     |
| `eager_upgrade_resumes_conversation_<agent>`                                                       | per agent, between two genuinely different installed versions: the mock LLM receives the earlier turns in the request body of the first turn after the upgrade                                                                                                                                                                                                                                                                  | LU-M6     |
| `restart_binary_matrix`                                                                            | for each cause × policy row of § Which Binaries a Restart Uses: the agent executable and runner payload the restarted execution runs, from the runner manifest and the canonicalized `argv[0]` (a host reboot is simulated by killing the runner tree and changing the recorded host boot identity through the supervision test hook) (not `/proc/<pid>/exe`, which names `node` for npm agents and is Linux-only; OD-9, OD-10) | LU-M6     |
| `crash_recovery_new_sessions_keeps_recorded_agent`                                                 | `kill -9` of the agent under `new-sessions` after an install: the recovery runs the recorded executable and resumes the conversation                                                                                                                                                                                                                                                                                            | LU-M6     |
| `crash_recovery_eager_moves_to_current_agent`                                                      | the same under `eager`: the current executable, with `SessionExecutionProfileChanged { kind: "version" }`                                                                                                                                                                                                                                                                                                                       | LU-M6     |
| `version_transition_appends_profile_change_and_new_epoch`                                          | an eager checkpoint upgrade advances the epoch once, keeps the native session id, and appends the event                                                                                                                                                                                                                                                                                                                         | LU-M6     |
| `old_version_is_kept_while_an_open_session_records_it`                                             | activation cleanup and the Nix GC root keep a version while an open (or dormant) session records it, and release it after the session ends or transitions                                                                                                                                                                                                                                                                       | LU-M6     |
| `removed_recorded_executable_falls_forward`                                                        | a `new-sessions` restart whose recorded executable was deleted moves to the current one and records why (OD-12)                                                                                                                                                                                                                                                                                                                 | LU-M6     |
| `new_sessions_policy_leaves_running_sessions`                                                      | an install, then a safe checkpoint with the upgrade pending: no restart (agent PID and executable unchanged) and `ah session list` shows `pending agent`                                                                                                                                                                                                                                                                        | LU-M6     |
| `upgrade_rollback_to_previous_executable`                                                          | a failing new executable leaves the session on the old one, `running`, with its native session files restored (OD-11)                                                                                                                                                                                                                                                                                                           | LU-M6     |
| `agent_upgrade_keeps_the_pane_and_exit_status`                                                     | an eager upgrade of an `ah <agent>`-in-a-tmux-pane session: the pane, its launcher and the viewer process survive; a later final exit reports the agent's status                                                                                                                                                                                                                                                                | LU-M6     |
| `old_runner_events_decode_in_the_successor`                                                        | an event stream recorded from the fleet's previous pin (golden bytes of every `SessionEvent` variant it sends inside `SessionEventSeq`) decodes in the current daemon with nothing dropped (LU-AREQ7)                                                                                                                                                                                                                           | LU-M5     |
| `events_continue_across_runner_generations`                                                        | sequence numbers continue across a runner replacement with no gap or duplicate (LU-AREQ7)                                                                                                                                                                                                                                                                                                                                       | LU-M6     |
| `input_before_the_fence_aborts_the_transition`                                                     | a keystroke between the checkpoint and the fence reaches the agent and postpones the upgrade                                                                                                                                                                                                                                                                                                                                    | LU-M6     |
| `upgrade_with_two_viewers`                                                                         | two attached viewers both show the placeholder and both repaint after the resume                                                                                                                                                                                                                                                                                                                                                | LU-M6     |
| `viewer_and_agent_upgrade_at_once`                                                                 | a viewer upgrade requested during `RunnerReplacing` waits for `RunnerReplaced` and succeeds                                                                                                                                                                                                                                                                                                                                     | LU-M6     |
| `successor_inherits_the_predecessors_path`                                                         | a hand-over started with a different `PATH` publishes the predecessor's fingerprint (OD-18)                                                                                                                                                                                                                                                                                                                                     | LU-M2     |
| `an_older_client_never_replaces_the_current_daemon` (unit, `ah-server` `current_build`)            | the replacement decision keeps the current daemon for an older client and for host-tool drift (OD-18)                                                                                                                                                                                                                                                                                                                           | LU-M2     |
| `a_bundle_process_identifies_by_the_bundle_binary_whatever_ah_bin_says` (unit, `ah-cli` `daemon`)  | a process running an app bundle's daemon binary (directly or through a symlink) identifies by that binary whatever `AH_BIN` or a payload stamp names, on the daemon's side and a client's alike                                                                                                                                                                                                                                 | LU-M1     |
| `host_tools_alone_never_replace_a_macos_daemon` (unit, `ah-server` `client`)                       | a strict macOS client keeps a live daemon whose identity differs from its own only in the host tools and logs the differing tools; off macOS the decision is unchanged                                                                                                                                                                                                                                                          | LU-M2     |
| `crashed_viewer_is_respawned_in_place_<backend>`                                                   | a killed viewer is respawned in the same pane on every backend with a respawn primitive, and reopened in a new window on the others (OD-3)                                                                                                                                                                                                                                                                                      | LU-M4     |
| `resume_behavior_<agent>`                                                                          | per agent and version, measured: after a checkpoint stop and after a mid-turn stop, whether the resumed agent starts a turn by itself and which watcher classes it re-arms; the result must match the declaration's `resume_behavior` and `rearm` (OD-17)                                                                                                                                                                       | LU-M5     |
| `draft_survives_the_restart_<agent>`                                                               | a half-typed prompt at the checkpoint is typed back after the resume, not submitted; one that cannot be read whole is reported with the command that prints it (OD-4)                                                                                                                                                                                                                                                           | LU-M6     |
| `upgrade_waits_for_background_up_to_the_bound`                                                     | with `wait-for-background = "10s"`, an upgrade waits for a background shell that ends in 5 s and not for one that runs on, which is captured (OD-15)                                                                                                                                                                                                                                                                            | LU-M6     |
| `upgrade_asap_waits_and_now_interrupts`                                                            | `ah upgrade claude` waits for the checkpoint while a tool runs; `--now` interrupts it, and the summary names the interrupted command (OD-13)                                                                                                                                                                                                                                                                                    | LU-M7     |
| `foreground_launch_survives_console_close_windows`                                                 | Windows: closing the console leaves the session running; the launch's viewer exits with the agent's status (with `foreground_launch_exit_status_is_the_agents_windows`)                                                                                                                                                                                                                                                         | LU-W1     |
| `viewer_upgrade_in_place_windows` / `viewer_upgrade_falls_back_to_previous_build_windows`          | Windows: the viewer host replaces its child behind the placeholder; a broken build leaves the previous viewer                                                                                                                                                                                                                                                                                                                   | LU-W2     |
| `eager_upgrade_resumes_conversation_<agent>_windows` / `checkpoint_not_blocked_by_watcher_windows` | Windows: the agent upgrade and checkpoint rules hold under a Job object                                                                                                                                                                                                                                                                                                                                                         | LU-W3     |
| `upgrade_apply_end_to_end`                                                                         | fleet pin N → N+1 with three `ah <agent>`-in-a-tmux-pane sessions, `ah upgrade apply`: the daemon and every viewer upgraded, an agent restarted only where its own version changed, the other runners `runner behind`                                                                                                                                                                                                           | LU-M7     |

_Amendment (LU-M6 slice 3c, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_
`eager_upgrade_resumes_conversation_claude` is built end to end against the
real daemon (`crates/ah-cli/tests/eager_upgrade_real_daemon_lu_m6.rs`): the
daemon's own eager trigger asks the runner of a session started by a real `ah
claude --detach`, and the test reads the result where a consumer reads it (the
runner manifests, the agent's launches, the native session file, the daemon's
recording and durable epoch, `ah upgrade status`, an attached viewer, `ah
session prompt`). It differs from the row above in one respect: the agent is a
stand-in whose transcript plays the model's request body (no provider is
reachable from the test world), so "the earlier turns reach the first request
after the upgrade" is read from what the stand-in sends in place of a request;
the scenario mock of the row arrives with the real agents. Its companion
`eager_upgrade_rolls_back_when_the_new_agent_cannot_resume` is the same world
with a new agent that migrates the native session file and exits: the
session stays on the agent it had, running, with the file restored, the epoch
advanced twice and the profile change in its rollback form.

## Fleet Test Plan

Serves: LU-AREQ5, LU-AREQ6.

1. **Canary host, test sessions only.** On one host, in an isolated
   `AH_HOME` with its own daemon, start three `ah <agent>`-in-a-tmux-pane sessions
   (claude, codex, opencode) against the scenario mock, on build N. Install
   N+1 the way `home-switch` does (a new store path; the profile link moves),
   together with a newer version of one agent (claude). Run the procedure.
   Check: every session `running` throughout; the codex and opencode agents'
   PIDs unchanged and their runners shown `runner behind` (an Agent Harbor
   update alone restarts no agent, OD-14); the claude agent's PID unchanged
   under `new-sessions`, and replaced exactly once at a checkpoint under
   `eager`; every pane's id and geometry unchanged; timelines with no gap or
   duplicate; the WebUI and `ah session list` showing the upgrade states.
2. **Canary host, the real daemon.** The same with the host's real daemon
   and one real low-stakes session, after telling its owner. Passes when the
   stage-1 checks hold and the session's owner reports no interruption.
3. **One pin rollout fleet-wide** (☐ Proposed, agent-upgrades /
   pin-canary-spec: in the stages of § Canary Rollout, each stage's hosts
   checked as below before the next starts), with `ah upgrade status` captured on every
   host before and after, attached to the rollout's record. Passes when every
   session listed before is listed after, `running` or ended by its own
   agent, with no `stopped`, `failed` or `interrupted` caused by the rollout,
   and every upgrade-pending session either moved or shows why not.

## Decisions

The operator decided each of these on 2026-11-03. Each keeps the options it
was decided from, so the record shows what was set aside; the body of this
spec follows the decision. Where the body elaborates a decision beyond the
operator's answer (flag names, file locations, the probe's checks, where the
draft is kept), the elaboration is design within the decision, open to
review like the rest of this spec. For OD-13 the operator offered two names
for the default flag, `--soon` and `--asap`; this spec uses `--asap`.

### OD-1: What closing the pane of a foreground launch means

- (a) The session keeps running detached; `ah session attach --running`
  reopens a window for it. _(recommended: it is what LU-AREQ2 asks of pane
  loss, and a closed pane is indistinguishable from a lost one.)_
- (b) Closing the pane stops the session, as it does today.
- (c) (a), plus a notification after 10 minutes with no viewer.

**Decided (2026-11-03):** (a). Closing the pane leaves the session running detached.

### OD-2: The default agent policy

- (a) `eager` everywhere. _(recommended for the fleet, where pins move daily
  and sessions run for days.)_
- (b) `new-sessions` by default, `eager` set in the fleet's config.
  _(recommended for the product default, because restarting a person's agent
  unasked is surprising outside a managed fleet.)_

**Decided (2026-11-03):** (b). The product default is `new-sessions`; the fleet's configuration sets `eager`.

### OD-3: In-place respawn on multiplexers without one

- (a) Viewers restart by `execve` only (no multiplexer operation), and a
  crashed viewer on zellij, screen, WezTerm or kitty is reopened by
  `ah session attach --running` (a new window). _(recommended: exec in place
  covers every upgrade; respawn is only for crashes.)_
- (b) Implement a respawn primitive per backend.

**Decided (2026-11-03):** (b), keeping (a)'s upgrade path. Every backend that can replace a pane's process in place gets a respawn primitive, used for crashed viewers. Upgrades still restart viewers by `execve`, which is faster and smoother. A backend with no such primitive reopens a crashed viewer in a new window (§ Restart in place).

### OD-4: A half-typed prompt at the checkpoint

- (a) Not a checkpoint until the input line is empty. _(recommended:
  simple, never loses text; the upgrade waits.)_
- (b) Capture the line from the screen and type it back after the resume.
- (c) Ignore it.

**Decided (2026-11-03):** (b). The draft is read at the capture and typed back after the resume without being submitted (§ Safe checkpoint).

### OD-5: The status of a session during the reconnect window

- (a) A new `reconnecting` state, shown as such, never `stopped`.
  _(recommended.)_
- (b) Keep `running` and only correct afterwards.

**Decided (2026-11-03):** (a).

### OD-6: Daemon spawn from inside an agent tree

The bootstrap case of § Who starts the runner: no daemon, no service manager,
no autostart registration, and the first `ah` runs inside an agent's tree.

- (a) It asks its own session's runner (reachable through the recorder IPC
  socket the agent inherited) to start the daemon; the runner is outside the
  agent's tree (it is the tree's parent), so the daemon it double-forks is
  adopted by the runner's ancestor, not by the subreaper. A legacy session
  (whose recorder is the pane process) has no such runner: then (b).
  _(recommended.)_
- (b) It fails with an error naming `ah server autostart` as the fix.
- (c) The command-tree supervisor exempts a process that publishes a daemon
  PID file from retirement.

**Decided (2026-11-03):** (a).

### OD-7: How long an `eager` upgrade waits for a checkpoint

- (a) Indefinitely, showing `waiting for checkpoint`; `ah upgrade now
--force` is the escape. _(recommended: an agent that never idles is busy,
  and interrupting it is the operator's call.)_
- (b) A deadline after which it is forced.

**Decided (2026-11-03):** (a), with `--now` as the way out (OD-13).

### OD-8: Who runs `ah upgrade apply` on the fleet

- (a) `home-switch`, through the Home Manager module. _(recommended.)_
- (b) The manager, after each `home-switch`.

**Decided (2026-11-03):** (a). Once BPP-M4 lands (AQ7's code is on
`agents`), the pin reaches a
fleet Mac through the PKG-AREQ8 deploy of the signed bundle, not through
`home-switch`'s activation of the Nix build, which the decision of
2026-11-21 refuses while the bundle's daemon runs (§ Daemon replacement, "Which binary a supervisor
starts on macOS"). Hosts whose user daemon a NixOS system activation hands
over are covered by the § Fleet Procedure amendment of LU-M7 (proposed).

### OD-9: Resuming an ended session

- (a) `ah session resume` of a terminal or archived session uses the current
  executables, as a new session would. _(recommended: an ended session holds
  no version (§ When an old version may be collected), so the recorded one
  may be gone.)_
- (b) It uses the recorded executables when they are still installed.

**Decided (2026-11-03):** (a).

### OD-10: The runner a `new-sessions` recovery uses

- (a) The current runner, falling back to the recorded one when the current
  recovery-capability revision does not admit the recorded agent version.
  _(recommended: the policy is about the third-party agent; Agent Harbor's
  own fixes reach recovering sessions.)_
- (b) The recorded runner always, so `new-sessions` freezes the whole
  session.

**Decided (2026-11-03):** (a).

### OD-11: Automatic rollback of a version transition

- (a) The upgrade policy authorizes an automatic rollback to the source
  executable from the same checkpoint. _(recommended: an upgrade that fails
  should cost the session nothing.)_
- (b) No automatic rollback: the session stays
  `recovery_blocked(version_transition_<reason>)` until someone acts.

**Decided (2026-11-03):** (a).

### OD-12: A recorded executable that was removed

- (a) A `new-sessions` restart moves to the current executable and records
  why. _(recommended: the alternative leaves a session unrecoverable over a
  file Agent Harbor could not have kept.)_
- (b) The restart stops at `recovery_blocked(recorded_executable_missing)`.

**Decided (2026-11-03):** (a).

### OD-13: What "upgrade now" waits for

Operator decision (2) asks for an action with the effect "upgrade now".

- (a) `ah upgrade now` upgrades at once a session that is already at a safe
  checkpoint, and otherwise at its next one; `--force` interrupts the
  current tool call and upgrades at once. _(recommended: "now" without
  `--force` never costs work in flight.)_
- (b) `ah upgrade now` always upgrades at once (it implies `--force`), and
  `ah upgrade next` waits for the checkpoint.

**Decided (2026-11-03):** neither option as written. The command is `ah upgrade <agent>… [--asap | --now]`. `--asap`, the default, upgrades at the session's next safe checkpoint (at once if it is at one), a wait that may be long. `--now` upgrades at once, interrupting a tool call in flight. The arguments name agents today and may name other components later (§ CLI).

### OD-14: Whether an Agent-Harbor-only update restarts agents

- (a) `runner-policy = "with-agent"`: a new Agent Harbor build reaches a
  running session's runner only when its agent restarts anyway (an agent
  upgrade, a crash recovery, `ah upgrade now`). The daemon and viewers still
  upgrade at once. _(recommended: the fleet pins Agent Harbor daily, and an
  agent restart per pin is a cost the runner's few duties rarely justify.)_
- (b) `runner-policy = "eager"`: every new build restarts every agent at its
  next checkpoint.

**Decided (2026-11-03):** (a), in the operator's words: running agents are not restarted when Agent Harbor is updated; they are restarted only when their own version is upgraded. There is no `runner-policy`; the runner moves to the current build whenever its agent restarts anyway (§ Detecting a pending upgrade).

### OD-15: Whether a policy may wait for watchers and background work

LU-AREQ8 settles that watchers and background processes do not block a
checkpoint. Open is only whether a policy may choose to wait for them:

- (a) An optional bound, `upgrades.wait-for-background = "10m"` (default
  `0`): at a checkpoint with background work or watchers, an upgrade waits
  up to the bound for them to end, then proceeds and captures what is left.
  Recoveries never wait (the agent is already gone). _(recommended.)_
- (b) Never wait: proceed at the checkpoint and rely on the capture and
  resume summary.

Independently of (a) or (b):

- (c) The old runner hands the commands its takeover server holds (and
  their pseudo-terminals) to the new runner's takeover server instead of
  letting them end, so taken-over background work survives an upgrade.
  Other background processes still end with the agent's tree. _(recommended
  as a later step: it needs descriptor passing between runner generations.)_

**Decided (2026-11-03):** (a) now, and (c) as a later step.

### OD-16: Windows

There is no `execve` (a viewer restart is a new process, and a console pane
closes when its process exits), no `setsid`, and ConPTY instead of a PTY.

- (a) LU-M1 to LU-M7 target Linux and macOS; Windows keeps today's
  behavior, and a later milestone adds a small, stable viewer host process
  that owns the console and runs viewer builds as its children.
  _(recommended.)_
- (b) Windows in scope from LU-M3.

**Decided (2026-11-03):** Windows is in scope, in milestones of its own, separate from LU-M1 to LU-M7 so that they can be developed on a Windows host (§ Windows). Option (a)'s viewer host process is their starting design.

### OD-17: When the resume summary is delivered

- (a) For a recovery, merged into the one §5 recovery instruction and sent
  at once (the agent was working). For an upgrade, sent as its own
  AH-attributed message immediately before the next prompt a person or
  manager sends, so an upgrade at an idle prompt never starts a turn by
  itself; the person's prompt is never edited. _(recommended.)_
- (b) Always sent at once as a system-attributed instruction, so watchers
  and schedules are re-armed without waiting for the next prompt (it costs
  one model turn per restart).
- (c) (a), but sent at once when the capture names watchers or schedules.

**Decided (2026-11-03):** neither option as written. What an agent does by itself after a resume must be measured per agent and version and taken into the algorithm: a release may re-arm its own watchers, and an agent stopped before the end of a turn may continue it without a prompt. § The resume summary gives the delivery rules, built on the declaration fields `resume_behavior` and `rearm` and the `resume_behavior_<agent>` measurements. Under those rules an upgrade at an idle prompt never starts a turn by itself, except that a checkpoint upgrade whose resume summary still names a schedule or a watcher the agent does not re-arm itself sends it at once (decided 2026-12-02).

### OD-18: The PATH part of the daemon identity

The payload identity includes the resolved host tools so that a daemon whose
`PATH` cannot boot a VM is replaced. That also replaces a correct successor
whose activation hook ran with a different `PATH`.

- (a) The successor inherits the predecessor daemon's `PATH` (read from
  `/proc/<pid>/environ` on Linux, recorded in the PID file elsewhere), so a
  hand-over never changes the fingerprint by itself. _(recommended.)_
- (b) Strict clients accept runtime-tool drift
  (`PayloadVersionMatch::AllowRuntimeToolDrift`) for a daemon that is the
  current activation, and only log the drift.
- (c) Both.

**Decided (2026-11-03):** (c), both.

### OD-19: Readings of the checkpoint definition

§ Safe checkpoint lists three readings of the operator's definition (open
menus and pending questions, the 5 s quiet period, unobservable fields
counting as not empty).

- (a) All three as written. _(recommended: each errs toward waiting rather
  than stopping an agent mid-interaction.)_
- (b) Unobservable fields count as empty, so agents without a sub-agent
  report still upgrade eagerly.
- (c) No quiet period; the fence rule alone handles a late keystroke.

**Decided (2026-11-03):** (a).

### OD-20: Upgrading to an agent version no declaration covers

Every new release of an agent is outside its declaration's
`tested_versions` until someone extends it.

- (a) Before the transition, run the declaration's version probe against the
  new executable (it answers `--version`, its hooks fire in a scratch turn
  against the scenario mock); upgrade if the probe passes, and record the
  version as `probed` (not `tested`). Recoveries, which must start some
  executable, use the current one only if it passes the probe, else the
  recorded one. `ah upgrade now --force` skips the probe. _(recommended.)_
- (b) Refuse until the declaration is extended (`pending agent …
(untested version)`); `eager` then does nothing for daily agent releases.
- (c) Upgrade without a probe and warn.

**Decided (2026-11-03):** (a), with a fuller probe: Agent Harbor ships the scenario mock's scenario files with its payload, and the probe runs the new executable through them (§ Versions no declaration covers). The probe skip that (a) gave the forced upgrade is a separate `--no-probe` flag; `--now` does not skip it.

### OD-21: Local Network access of a Mac daemon across upgrades

A Mac's daemon reaches a LAN hub only while the process it is charged to
holds, or is exempt from, the Local Network permission (§ Daemon replacement,
"macOS Local Network access"). A successor started over SSH loses it when
the session ends.

- (a) The predecessor starts its successor, which then inherits the
  predecessor's attribution (normally the terminal app the first daemon was
  started from); the activation only asks for the hand-over. This holds
  while that chain began in a permitted app, and inherits a lost permission
  as well (m3's current daemon would pass its broken attribution on).
- (b) The daemon is its own responsible process with a stable code-signing
  identity (a stably signed `ah`, or a signed helper app holding the
  permission), approved once in System Settings › Privacy & Security ›
  Local Network; an upgrade keeps the identity, so the approval holds.
  Needs a signing identity in the Nix build.
- (c) Keep the hand-over as it is, and make the fleet procedure run the Mac
  rollouts' activation from a terminal window in the GUI session; the ERROR
  alert catches a rollout that does not.

**Settled by the operator's macOS daemon decisions** (D6 of 2026-11-12 and
the decisions of 2026-11-20, 2026-11-21 and 2026-11-23 beside it in
[Computer-Use.md DMI-AREQ1](Computer-Use/Computer-Use.md#dmi-areq1-one-grant-to-agent-harbor-makes-ah-desktop-work-from-anywhere),
with
[Packaging.md PKG-AREQ8](Packaging.md#pkg-areq8-a-fleet-macs-deploy-installs-the-full-end-user-app-activates-every-part-of-it-and-checks-it-statusapproved);
§ Daemon replacement, "Which binary a supervisor starts on macOS"). This
entry was aligned with them on 2026-11-24; it records no choice of its own.
Those decisions take neither (a) nor (c) and give the substance of (b):

- No successor is ever started by an activation, over SSH or otherwise:
  launchd starts the daemon, and an upgrade execs the new build under the
  same pid, so the daemon is launchd's job across every upgrade and, if
  macOS charges a launchd job to itself (to verify, below), is never
  charged to the session that ran the activation.
- Where the bundle is installed, including every fleet Mac once PKG-AREQ8's
  deploy (BPP-M4) lands, the daemon is the CI-signed bundle's daemon binary,
  whose code identity is the same on every CI-signed release, so a
  permission approved once for it holds across those upgrades. An
  emergency-lane build is signed with development keys (PKG-AREQ8 item 3),
  so its identity differs. The signing identity comes from CI's signing of
  the bundle (PKG-AREQ7, PKG-AREQ9), not from the Nix build.

Still to verify on a Mac, not decided here: that macOS charges a
launchd-started daemon to itself for Local Network (the point D6 leaves
unverified for the TCC grants as M7; step 5 of AQ7's live check on m3
observes it, still pending on 2026-11-25:
[AQ7](../milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org)),
and whether the permission must be
approved again after an upgrade on a Mac without the bundle (whose daemon's
identity changes with each build) or after an emergency-lane build. Until
BPP-M4 lands and a pin carrying AQ7 reaches them, fleet Macs run the
superseded route, and the alert and
the remedy it names stay as they are.

## Remote LLM Proxy Upgrades (proposed, awaiting operator approval)

Recorded on 2026-11-03 at the fleet manager's request. This section widens
the approved spec, so nothing in it is decided until the operator approves
it. The milestone is LU-M8.

**Observed.** On 2026-11-03 at 21:25:02 a `home-switch` on the hub host
restarted the Home Manager user unit `agent-harbor-llm-proxy`
(`llm-api-proxy serve-remote`). The unit has `Restart=always` and no
`X-RestartIfChanged=false`, so Home Manager restarts it on every switch that
changes it. Every fleet session's in-flight LLM requests failed, and the
agents retried them. A pin rollout is therefore a fleet-wide interruption of
model traffic, whatever the daemon and runners do.

**Proposed requirement (LU-AREQ11).** Upgrading the remote LLM proxy loses
no in-flight request and refuses no new one. A stream in progress completes
on the build that started it. New connections reach the new build. The
relays in the sessions reconnect without the agent seeing an error.

**Design, with the choices to decide.**

- **Listener hand-over.** Options:
  - (a) A successor started with `--upgrade-from <pid>` receives the
    listening sockets over a Unix socket (`SCM_RIGHTS`), as the daemon's
    hand-over does (Daemon-Hot-Upgrades.md).
  - (b) systemd socket activation: the unit's sockets stay open across a
    restart. This alone does not keep in-flight streams, so it would still
    need (c).
  - (c) The predecessor stops accepting once the successor serves, and
    drains its in-flight streams before it exits.

  _Recommended:_ (a) with (c), so the same command works without systemd.

- **Drain bound.** Streams can run for many minutes. _Recommended:_ a
  configurable bound (default 15 min), after which the predecessor closes
  what is left and logs each request it cut.
- **Relays.** The session-side relay (`llm-api-proxy` in the agent's tree)
  retries a request that failed before its first response byte on a new
  connection. A response cut mid-stream cannot be resumed (the provider APIs
  have no resume), which is why the drain must cover it.
- **State.** Account selection, admission and credential custody live in
  the proxy's store (Remote-LLM-Proxy.md), which the successor reads. No
  in-memory decision may be lost by the hand-over, so any in-memory
  admission state is either persisted at prepare or rebuilt from the store.
- **The account cache ledger** (`cold-cache-ledger.jsonl` and its checkpoint,
  [Loss-Metrics.md](Loss-Metrics.md) § Design) has one writer at a time. The
  predecessor hands it over at prepare: it writes its checkpoint and stops
  appending to the shared file, and the successor loads that checkpoint and
  becomes its only writer, the only process that rotates it. Exchanges the
  predecessor completes while it drains go to a segment of its own in the
  state directory, which it closes when it exits; the successor replays that
  segment into the ledger once the predecessor has exited, keyed by each
  exchange's id so a replay never counts one twice. A crash of either during
  the overlap loses no entry: the successor replays a closed or abandoned
  predecessor segment at its next start.
- **Deployment.** The dotfiles unit gets `X-RestartIfChanged=false`, and an
  activation step runs the upgrade command explicitly. This lands only once
  the hand-over exists, because without it the unit would stay on the old
  build until a manual restart.

**Tests (proposed).**

| Test                                                | Proves                                                                                                                                                                    |
| --------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `proxy_upgrade_keeps_an_inflight_stream`            | a slow streaming response from a mock upstream completes across a hand-over, on the old build                                                                             |
| `proxy_upgrade_refuses_no_connection`               | connections opened throughout the hand-over all reach a build that serves them                                                                                            |
| `relay_retries_a_request_cut_before_its_first_byte` | the session relay retries on a new connection, and the agent sees one success                                                                                             |
| `proxy_drain_bound_cuts_and_logs`                   | a stream outliving the bound is closed and logged                                                                                                                         |
| `proxy_upgrade_keeps_one_ledger_writer`             | turns completed by the draining predecessor and by the successor are each counted once in the cold-cache series, with a rotation and a crash of either during the overlap |

## Not Yet Covered

Recorded so that no milestone claims them silently:

- **Moving an isolated daemon's sessions to the current build.** A rollout
  stops idle isolated daemons and reports busy ones (§ Daemon replacement,
  "A rollout's activation and isolated daemons"). Handing one over would
  need an explicit, channel-independent name for a daemon's state root,
  which specs/Local-State-Channels.md does not have.

- **Remote, VM and devcontainer sessions.** The executor's own daemon applies
  the policy to the runners on its machine, and the hub shows the states it
  uploads. How a manager's `ah upgrade … --server <hub>` reaches another
  executor (over the enrollment channel) is not specified yet.
- **The in-tree `llm-api-proxy` relay** is restarted with the agent. The new
  runner reuses the session's recorded account selection (the hand-off
  file), so a restart does not switch accounts; whether it should re-run
  account selection when the recorded account is exhausted is not specified.
- **Sandboxed sessions.** The new runner adopts the existing sandbox (step 4
  of § Stop and resume). Whether every sandbox backend can be adopted by a
  second process, and what happens when one cannot, needs a per-backend
  answer before LU-M6 enables `eager` for sandboxed sessions.
  _Amendment (LU-M6 hand-off fields, approved by the operator (Zahary) on 2026-11-15, via the manager agent-upgrades):_ until then a sandboxed session refuses the
  hand-over with `sandbox-not-adoptable` (§ Stop and resume, "Runners that
  cannot be replaced"): no backend is adopted yet.
