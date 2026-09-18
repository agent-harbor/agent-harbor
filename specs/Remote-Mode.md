---
status: Early-Draft, Needs-Expansion
---

When `ah` is launched in remote mode, it issues commands to a remote server that carries out the work (the server executes the tasks in the same way they would work in [Local-Mode](Local-Mode.md)).

Refer to [REST-Service/API.md](REST-Service/API.md).

Remote mode does not bypass the local daemon. The daemon proxies TaskManager
calls to the remote server and aggregates locally produced recording events for
upstream streaming (see [Auto-Daemonization](Auto-Daemonization.md)).

Connecting to a remote server is an act of **signing in**, not of configuring a
fleet. `ah login` stores a platform session; the daemon then enrolls this host
as an executor of that server automatically, for as long as it runs
([Executor-Enrollment §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)).
Two consequences follow for a machine in remote mode:

- Its own sessions are visible and controllable from the server's WebUI, and
  `ah session attach` reaches sessions on **any** machine in the fleet — the
  server mediates the terminal stream over each executor's enrollment channel.
- Local status surfaces widen from "this host" to "this fleet": the tray icon
  reports the aggregate across every machine the user is running agents on
  ([Agent-Harbor-GUI](Agent-Harbor-GUI.md) §_Fleet scope_).

How much of that a given machine participates in is two user-facing switches,
both on by default: "Start Agent Harbor automatically when this computer
starts" (`ah daemon autostart`) and "Let me start tasks on this computer from
anywhere" (`ah daemon remote-tasks`). Neither installs anything — see
[Auto-Daemonization](Auto-Daemonization.md) §_Resident modes_.

The majority of the subsystems described in [Local-Mode](Local-Mode.md)—database-backed TaskManager implementations, snapshot orchestration, and the task lifecycle executor—also run inside the access-point server. Remote mode therefore reuses the same core crates (`ah-core`, `ah-local-db`, and the TaskExecutor stack) but exposes them over the REST interface so the TUI/WebUI can drive workspaces from another machine.
