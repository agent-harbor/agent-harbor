# Fleet Observability: Key Events, Introspection and Metrics

<!-- cspell:ignore outbox outboxes SVID SVIDs ahpx ahps ahct QUIC jsonl wchans reregistrations notAfter -->

> **Status:** ☐ Planned, except the parts marked ✓. Every product choice was
> decided by the operator on 2026-11-04 ([§2](#2-authoritative-requirements),
> decision record in [§7](#7-decision-record)). Implementation plan:
> [2026-11-04-Fleet-Observability.milestones.org](../milestones/2026-11-04-Fleet-Observability.milestones.org).
> The audit this spec started from is
> [docs/research/2026-11-03-Fleet-Observability-Audit.md](../docs/research/2026-11-03-Fleet-Observability-Audit.md).

## 1. Scope

This specification covers the four long-lived processes of a fleet: the
per-user **daemon** on each machine, the **hub**, the **relay and tunnel**
layer, and the **LLM proxy**. It makes three things hold for each of them:

1. Every transition an operator must reason about is a **key event** in the
   process's log, with a stable name and fields
   ([§3](#3-key-events-each-process-logs)).
2. The current state of a running process can be **asked** through the `ah`
   CLI, over the control socket or REST surface it already uses
   ([§4](#4-introspection-and-the-ah-commands-that-read-it)).
3. Counts and backlogs are **metrics** with bounded labels. They are rendered
   from the same state documents as the introspection answers, so the two
   cannot disagree, and they can be read from whatever observability setup
   the operator runs ([§5](#5-metrics)).

It refines [Logging-Guidelines.md](Logging-Guidelines.md) (levels, fields,
redaction) for these processes. Exporting telemetry to third-party collectors
is [OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md)'s;
this spec only names it as one of the ways metrics are read. The upstream
behaviour it observes is specified in
[Auto-Daemonization.md](Auto-Daemonization.md) (AD-AREQ1 to AD-AREQ6),
[Session-Routing.md](Session-Routing.md) (which server a session goes to) and
[Remote-Mode.md](Remote-Mode.md) §3.1.

## 2. Authoritative requirements

Decided by the operator. The direction that started this spec, 2026-11-03:
"key events should be logged, debug RPCs and metrics should be able to peek
into the state of running processes, so you can diagnose what the issues
are." The choices below were decided on 2026-11-04.

### FOBS-AREQ1: Key transitions are named events

☐ Planned (✓ for the rows marked in [§3](#3-key-events-each-process-logs)).

Every transition an operator must reason about to explain what a process did,
skipped or is waiting for is logged as a key event with a stable name and
documented fields. A silent skip, a fallback that loses information and a
retry loop are transitions too.

- _Rationale:_ the past week's incidents were all investigated by reading
  code or sampling `/proc`, because the process stayed silent where it
  skipped work or fell back (audit).
- _Observed:_ each event of [§3](#3-key-events-each-process-logs) appears
  once per transition, at its level, with its fields, in a test that drives
  the real process boundary.

### FOBS-AREQ2: A running process's state can be asked

☐ Planned.

The state an operator needs to explain a fleet (which sessions a daemon
knows and where each was sent, which connections are up and why not, what
the hub last heard from each machine) is answered by an `ah` command,
without a debugger, `/proc` or reading files on the host.

- _Rationale:_ the 2026-11-03 comparison of 41 running sessions against 12 on
  the hub took SSH to every host and reading outbox files.
- _Observed:_ [§4](#4-introspection-and-the-ah-commands-that-read-it)'s
  commands answer the questions the audit lists, each in one command.

### FOBS-AREQ3: Metrics fit every common observability setup

☐ Planned. Operator decision, 2026-11-04 (D3): "We need to serve users who
might have different needs here. Make it a configurable knob and implement
surfaces that will enable easy integration of agent harbor into all the
typical observability setups."

Which surfaces expose the metrics of [§5](#5-metrics) is a setting. The
surfaces cover reading them with `ah` alone, scraping them with Prometheus,
and pushing them to an OpenTelemetry collector.

- _Rationale:_ operators run different stacks, from none to a full
  collector pipeline.
- _Observed:_ the same metric reads the same value through each enabled
  surface, and a disabled surface opens no listener.

### FOBS-AREQ4: No credential in a log, a status document or a metric

⚠ Partial: logs and the status documents are scrubbed ([§8](#8-implementation)); the metrics of [§5](#5-metrics) are not implemented yet.
Non-negotiable constraint, from the operator's task rules: "Logs must never
contain them; the spec must say so and tests must check it." Operator
decision, 2026-11-04 (D8): text another process sent is kept and scrubbed.

No log record, introspection answer or metric of the four processes carries
a token, API key, password, cookie, `Authorization` or `Cookie` header, or
any value starting `ahpx_`, `ahps_` or `ahct_`. Every error text that came
from another process passes through
`ah_rest_api_contract::redaction::redact_secrets` before it is stored or
reported; the text is kept, so a hub's explanation of a refusal still
reaches the operator. Every log record, whatever its call site, passes
`ah_rest_api_contract::redaction::redact_secret_tokens` on its way to the
log: that scrub replaces only secrets recognised by their own shape, because
the key/value patterns of `redact_secrets` would run past a field to the end
of a JSON record and corrupt it.

- _Rationale:_ logs and status are copied into issues, chats and agent
  context; a credential there is disclosed.
- _Observed:_ the canary tests of [§6](#6-tests).

### FOBS-AREQ5: The hub knows which daemon records each session

✓ Implemented ([§8](#8-implementation)). Operator decision, 2026-11-04 (D6
(a) and (i)); the `isolated` value was confirmed by the operator on the same
day.

Every session registration names the daemon that sends it: its version, its
commit when the build embeds one, and its instance (`primary`, `isolated`,
or the `<dirname>-<hash>` worktree suffix, never a path). The hub logs and
shows it, so a session recorded by an old or isolated daemon is visible from
the hub. The wire rules are in [REST-Service/API.md](REST-Service/API.md)
`PUT /api/v1/sessions/{id}/direct`.

- _Rationale:_ the no-host sessions of 2026-11-03 were recorded by worktree
  daemons on old builds, found only through `/proc` (issue
  `2026-11-04-a-session-launched-inside-an-agent-harbor-dev-shell-is-recorded-by-a-stale-worktree-daemon`).
- _Observed:_ `ah sessions show <id> --hub <NAME>` prints a `Daemon:` line.

Fleet builds are told apart by their version: the operator decided that
every fleet build bumps the build number (issue
`2026-11-04-a-release-build-embeds-no-commit-so-a-hub-cannot-tell-fleet-pins-apart`,
[Versioning-Strategy.md](Versioning-Strategy.md)).

### FOBS-AREQ6: Sessions are listed by `ah sessions`, connections by `ah hubs`

☐ Planned. Operator decision, 2026-11-04 (D1): "`ah servers` … should not be
concerned with sessions in particular. The sessions related surfaces go under
`ah sessions` (renaming to plural is intentional here, for consistency)", and
"`ah sessions` should list all sessions by default (local and upstream). It
may feature flags for filtering the list based on specific criteria (e.g.
upstream servers, executors, repositories, etc)".

The command group `ah session` is renamed `ah sessions`, and the singular
form is removed. `ah sessions` with no subcommand lists every session this
machine can see: those its daemon records and those on the servers it is
connected to. Where each local session was sent, and why it was not, is part
of the session's own view. `ah hubs` shows connections to hubs, never
per-session state. The command syntax is
[CLI/session.md](CLI/session.md)'s.

- _Rationale:_ one place to look for a session, whichever machine runs it.
- _Observed:_ `ah sessions` on a host lists its own sessions and the
  connected hub's, and `ah sessions show <id>` names the session's upload
  state per server.

### FOBS-AREQ7: `ah daemon` is this machine's daemon, `ah hub` runs a hub

☐ Planned. Operator decision, 2026-11-04 (D4 follow-up): `ah daemon` for the
local daemon, `ah server` only for running a hub.

Everything about this machine's own per-user daemon (starting it, its
status, its log, its resident modes, its installed-version hooks) is under
`ah daemon`. `ah hub` starts and manages a hub. No subcommand exists
under both. This resolves issue
`2026-11-02-resident-mode-commands-exist-as-ah-daemon-and-ah-server-but-specs-name-only-ah-server`.
The command syntax is [CLI/server.md](CLI/server.md)'s.

- _Rationale:_ two spellings of one switch made the specs and `--help`
  disagree; the role of the machine, not the history of the code, decides
  the name.
- _Observed:_ `ah --help` lists each daemon command once, under `ah daemon`.

### FOBS-AREQ8: A daemon's log reaches the service manager and one command

☐ Planned. Operator decision, 2026-11-04 (D4).

A daemon started by a service manager or by hand logs to stderr, so the
journal or launchd log holds it, as [Logging-Guidelines.md](Logging-Guidelines.md)
§ "Non-TUI Binaries" already requires. The daemon `ah` starts on demand,
whose stderr nobody reads, keeps its log file. `ah daemon logs` reads
whichever applies, and `ah daemon status` names it.

- _Rationale:_ the journal saw nothing (issue
  `2026-11-02-ah-server-sends-every-log-line-to-a-file-so-a-service-managers-journal-sees-none`),
  and an isolated daemon's log path had to be guessed.
- _Observed:_ `ah daemon logs --since 10m` prints the daemon's recent key
  events on Linux and macOS, for a service-managed and an on-demand daemon.

### FOBS-AREQ9: Privileged views are admin surfaces

☐ Planned. Operator decision, 2026-11-04 (D2): extend the existing
resources, "but if something feels like crossing into privileged territory,
you can create separate admin surfaces"; (D10): the fleet-wide view relayed
through the hub, admin only.

What the hub knows of a session and the machine that registered it is shown
on the existing session and executor resources, to whoever can read the
session. A view that reveals more than the hub stores (such as each
machine's sessions the hub never received, asked of every connected daemon
through the hub) is a separate admin surface behind an admin credential.
It covers only the sessions owed to that hub or routed nowhere, never a
session routed to another server ([Session-Routing.md](Session-Routing.md)
SR-AREQ1).

- _Rationale:_ one command per side should answer the fleet question
  without widening what an ordinary reader of the hub learns.
- _Observed:_ the fleet view answers for an admin credential and refuses an
  ordinary one.

### FOBS-AREQ10: "Last heard" reflects any sign of life

☐ Planned. Operator decision, 2026-11-04 (D11).

The hub's "last heard" for a direct session is the latest of its last
registration, its last accepted upload, and its origin's reverse stream being
connected now. The hub keeps the last upload time and acknowledged sequence
of each direct session for this.

- "Last heard" is kept **per origin device** (the daemon instance that registers and
  uploads), not per session, so one answer serves every session of that device. It is
  also the source from which a direct daemon's `executor.unreachable` and
  `executor.recovered` transitions are derived by the fleet monitor
  ([Fleet-Monitoring.md](Fleet-Monitoring.md) § Events, D16): the transition is the
  moment the "last heard" of that device crosses the threshold below, in either
  direction. The threshold is the `degraded` threshold defined under FOBS-AREQ11: a
  count of missed heartbeats, applied to the device's "last heard" age. The fleet
  monitor adds none of its own where this one exists.
- _Rationale:_ a healthy quiet session re-registers rarely, so its last
  registration alone looks stale.
- _Observed:_ a session that uploads but does not re-register shows a
  current "last heard".

### FOBS-AREQ11: Executor health is its real presence

☐ Planned. Operator decision, 2026-11-04 (D12).

`GET /api/v1/executors` reports, as `health`, the presence state the hub
holds for each executor (`available`, `stale`, `degraded`, `lost`, …), and
`healthy=true` matches `available` only. Each executor also carries
`lastHeartbeatAt` and `connectedAt`. The states, and the missed-heartbeat counts
that separate them, are those of
[Executor-Enrollment.md](Executor-Enrollment.md) § 6.7.1, which is the one
presence state machine; this requirement adds no states of its own.

- Entering `degraded` (3 missed heartbeats by default) is the source of the fleet
  monitor's `executor.unreachable` for an enrolled executor, and leaving it is the
  source of `executor.recovered`
  ([Fleet-Monitoring.md](Fleet-Monitoring.md) § Events, D16), so the two notions of an
  executor being gone cannot disagree. `stale` (1 missed heartbeat) is a display state
  for `ah hubs` and `GET /api/v1/executors` and raises nothing; `lost` (6 missed
  heartbeats) starts the `reattach_window` and raises no further event.
- **The thresholds are counted in missed heartbeats, not seconds**, at the executor's
  configured heartbeat interval: `stale_after_missed` 1, `degraded_after_missed` 3 and
  `lost_after_missed` 6, fleet-wide hub settings kept next to the interval. At the 5 s
  default interval that is 5 s, 15 s and 30 s; at a 30 s interval, 30 s, 90 s and 180 s.
  _This is a manager decision (relayed 2026-11-06), not an operator one, and the
  operator can override the counts._ The same `degraded_after_missed` count applies to
  FOBS-AREQ10 for a direct daemon, as the age of its "last heard" divided by the
  heartbeat interval of its reverse stream.
- _Rationale:_ every executor reads `healthy` today, so the filter filters
  nothing.
- _Observed:_ an executor whose heartbeats stopped reads `degraded`, then `lost`.

### FOBS-AREQ12: A connection attempt that gets no answer ends

⚠ Partial: the bound is implemented for the executor's dial to the fleet endpoint, 15 s unless `network.quic-handshake-timeout` sets it machine-wide ([Configuration.md](Configuration.md#keys)); the per-hub override of §7 is not implemented, because the daemon dials the hubs of `enrollments.toml` and no `[servers.<name>]` (later `[hubs.<name>]`) entry names them. Operator decision, 2026-11-04 (D9): configurable, 15 s by default.

A QUIC handshake to a server that does not answer gives up after a bounded
time and is retried with the existing back-off. The bound is a setting,
15 seconds unless configured.

- _Rationale:_ an executor dialing an unreachable URL hung for six hours.
- _Observed:_ `executor_handshake_timed_out` after the bound, then a retry.

### FOBS-AREQ13: The LLM proxy is diagnosable without flooding its log

☐ Planned. Operator decisions, 2026-11-04: D5 (per-request lines at DEBUG),
D13 (a refusal names who), D14 (`ah proxy status`).

A request the proxy serves is logged at DEBUG by default; a refusal or upstream failure
is a WARN. A refused client is named by the device id its credential
resolved to, or, for a credential the proxy does not know, by an
8-character prefix of its digest, so repeated attempts can be grouped; this
amends [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md)'s rule for its log. `ah proxy status` reads the proxy's state.

- _Rationale:_ the journal must stay readable, and a refusal that names
  nobody cannot be acted on.
- _Observed:_ two refused attempts with one unknown credential log the same
  prefix; `ah proxy status` shows recent refusals by code.

### FOBS-AREQ14: A server that stays unreachable keeps being reported

✓ Implemented. Operator decision, 2026-11-04 (D15).

While a server stays unreachable, the daemon repeats
`upstream_server_reconnect_failed` at WARN at least every 10 minutes (at the
next failed attempt), so a long
outage is in the log as long as it lasts.

- _Rationale:_ 192 failed reconnects were logged at DEBUG after one WARN.
- _Observed:_ a test with a stopped server and a shortened period logs the
  repeat.

### FOBS-AREQ15: Non-goal: an in-memory history of events

Operator decision, 2026-11-04 (D7). The daemon keeps no ring of recent
events; its log is the record, read with `ah daemon logs`.

- _Rationale:_ one record, the log, rather than a second one that can disagree
  with it; [FOBS-AREQ8](#fobs-areq8-a-daemons-log-reaches-the-service-manager-and-one-command)
  makes the log readable with one command.
- _Observed:_ the daemon's control socket answers no event-history request.

### FOBS-AREQ16: The central side is a hub, everywhere

☐ Planned. Operator decision, 2026-11-04, on the author's recommendation:
"hub" everywhere.

The central Agent Harbor server that machines connect to is called a **hub**
in every command, option and setting: `ah hub` runs one (the hub role
FOBS-AREQ7 gave `ah server`), `ah hubs` manages the hubs this machine connects
to (what `ah servers` does), the catalog is `[hubs.<name>]` (what
`[servers.<name>]` is), and `--hub <NAME>` names a target hub on every
command. A configuration that still has `[servers.<name>]` entries is migrated
to `[hubs.<name>]` when it is loaded, never dropped. This machine's own
process is its daemon (FOBS-AREQ7).

- _Rationale:_ "server" also names MCP servers, the LLM proxy and the
  daemon's own REST listener; "hub" names one thing, the role machines
  connect to, and pairs with "daemon".
- _Observed:_ `ah --help` names no `server` group or option, and an old
  configuration's catalog entries reappear under `ah hubs list` after an
  upgrade.

## 3. Key events each process logs

Serves [FOBS-AREQ1](#fobs-areq1-key-transitions-are-named-events) and
[FOBS-AREQ4](#fobs-areq4-no-credential-in-a-log-a-status-document-or-a-metric).

### 3.1 Common rules

- **Every key event has a stable `event` field** in `snake_case`, so
  `grep event=<name>` or a JSON filter finds it across versions. The message
  text may change; the name and the listed fields do not without a spec
  change.
- **Levels** follow [Logging-Guidelines.md](Logging-Guidelines.md) § Log
  Levels: a lifecycle transition is INFO; a failure that is retried, a
  fallback that loses information, and a refusal are WARN; a failure that
  stops the operation is ERROR. Logging-Guidelines.md makes "network timeouts
  with automatic retry" a WARN, and its frequency criterion keeps INFO and
  WARN "occasional"; this spec reconciles the two for a loop: a failure
  retried in a loop is logged at WARN **once per streak** (the first failure
  after a success; a reconnect does not end a streak) and at DEBUG on
  every repeat, and the success that ends a streak carries `recovered=true`.
  A failure that persists for long is repeated at WARN on a fixed period
  (`upstream_server_reconnect_failed`).
- **Fields** use the conventions of Logging-Guidelines.md § Field Naming,
  plus: `session_id` (that document's `task_id`; the daemon and hub code
  already name a session this way; this spec amends that list),
  `agent` (its `agent_type`), `server` (the catalog name), `origin_device_id`
  (the 32-hex device id a daemon names in `X-AH-Device-Id`), `reason` (a
  closed `snake_case` set listed per event), `error` (the whole cause chain).
  A value that is not known is logged as `not reported`, never omitted
  silently and never a placeholder (AD-AREQ6). A URL is logged through
  `redact_url`. Another machine's network address (`remote`, `peer`,
  `dialed_address`) may be logged: it is what an operator needs to find it.
- **Targets.** Hub events about direct sessions keep the `ah_audit` target
  of the existing `direct_session_registered` and
  `direct_session_upload_refused`; the others use their module's target.
- **Each process logs its version and commit** once at start, and
  `ah daemon status --json` carries them.
- **Never logged:** a token, API key, password, cookie, `Authorization` or
  `Cookie` header, or any value starting `ahpx_`, `ahps_` or `ahct_`; a session's
  description, prompt or working directory (the hub never receives the last
  two, and the operator's description is free text that may hold anything).
  A credential is identified only by its digest prefix, and only where a
  refusal must name which one. Error text another process sent, in any of the
  four processes, is stored and reported only after
  `ah_rest_api_contract::redaction::redact_secrets`, and every log record
  passes `redact_secret_tokens` at the log's writer
  ([FOBS-AREQ4](#fobs-areq4-no-credential-in-a-log-a-status-document-or-a-metric)).
  Tests check this ([§6](#6-tests)).

### 3.2 Daemon

| Event                                  | Level                                                                                                                                                                                           | Fields                                                                                                                                                                                                                                      | When                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| -------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `daemon_started`                       | INFO                                                                                                                                                                                            | `version`, `commit`, `exe`, `pid`, `parent_pid`, `log_file`, `isolated`                                                                                                                                                                     | Once, after startup. ✓                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `daemon_startup_session_marked_stale`  | INFO                                                                                                                                                                                            | `session_id`, `pass` (`persisted_rows`, `recordings`), `reason`                                                                                                                                                                             | Each session the startup reconciliation stops. ✓                                                                                                                                                                                                                                                                                                                                                                                         |
| `local_session_registered`             | INFO                                                                                                                                                                                            | `session_id`, `kind`, `reconnect` (a recorder reconnecting to a restarted daemon; "connected before" is tracked per connection kind, so a control link's registration does not make the event producer's a reconnection), `previous_daemon` | A recorder registers a session. ✓                                                                                                                                                                                                                                                                                                                                                                                                        |
| `recorder_reconnected`                 | INFO                                                                                                                                                                                            | `session_id`, `kind`, `reconnect`, `previous_daemon`                                                                                                                                                                                        | A running session's recorder reconnects to a restarted daemon and is adopted; logged in place of `local_session_registered` for that registration. ✓                                                                                                                                                                                                                                                                                     |
| `daemon_restart_session_adopted`       | INFO                                                                                                                                                                                            | `session_id`, `stopped_ms_ago` (milliseconds since the startup reconciliation stopped it)                                                                                                                                                   | A returning recorder makes a session the startup reconciliation stopped run again. ✓                                                                                                                                                                                                                                                                                                                                                     |
| `upstream_server_reconnect_failed`     | WARN once per streak, then at the first failed attempt at least 10 minutes after the last WARN while offline ([FOBS-AREQ14](#fobs-areq14-a-server-that-stays-unreachable-keeps-being-reported)) | `server`, `failures`, `failure`, `error` (redacted), and `outage_ms` on a repeat                                                                                                                                                            | A reconnect fails (DEBUG on repeats). ✓                                                                                                                                                                                                                                                                                                                                                                                                  |
| `upstream_server_online`               | INFO                                                                                                                                                                                            | `server`, `protocol`, `stream`, `recovered`, `outage_ms`, `failures`                                                                                                                                                                        | A server comes online. ✓                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `local_session_status_changed`         | INFO                                                                                                                                                                                            | `session_id`, `status`, `previous_status`                                                                                                                                                                                                   | A session's status changes. ✓                                                                                                                                                                                                                                                                                                                                                                                                            |
| `upstream_device_name_missing`         | WARN                                                                                                                                                                                            | `reason` (`unset`, `invalid`)                                                                                                                                                                                                               | Once at start, when every registration will lack a host. ✓                                                                                                                                                                                                                                                                                                                                                                               |
| `upstream_session_owed`                | INFO                                                                                                                                                                                            | `session_id`, `servers` (comma-separated; empty when no server is configured)                                                                                                                                                               | A session starts. ✓ [§8](#8-implementation)                                                                                                                                                                                                                                                                                                                                                                                              |
| `upstream_session_owed_late`           | INFO                                                                                                                                                                                            | `session_id`, `server`                                                                                                                                                                                                                      | A live session has no outbox for a server (the server joined later, or it could not be written at session start): the worker creates it on every pass, online or not (if it cannot, `upstream_session_outbox_unwritable`). Once per session and server. ✓                                                                                                                                                                                |
| `upstream_session_not_owed`            | WARN                                                                                                                                                                                            | `session_id`, `server`                                                                                                                                                                                                                      | A server has no outbox for an ended session (it joined later). Once per session and server. ✓ An outbox that exists and cannot be read is `upstream_session_outbox_unreadable`; one that cannot be written at session start is `upstream_session_outbox_unwritable`, and that server is left out of `upstream_session_owed`. ✓                                                                                                           |
| `upstream_session_registered`          | INFO; WARN when `local_record=false`                                                                                                                                                            | `session_id`, `server`, `status`, `ended`, `host`, `agent`, `agent_version`, `daemon_version`, `daemon_commit`, `daemon_instance`, `local_record`, `recovered`                                                                              | The hub accepted a registration (first on a connection, or after the status or identity changed). ✓                                                                                                                                                                                                                                                                                                                                      |
| `upstream_session_registration_failed` | WARN once per streak                                                                                                                                                                            | `session_id`, `server`, `acked`, `error`                                                                                                                                                                                                    | A registration is retried. ✓                                                                                                                                                                                                                                                                                                                                                                                                             |
| `upstream_session_upload_failed`       | WARN once per streak                                                                                                                                                                            | `session_id`, `server`, `acked`, `error`                                                                                                                                                                                                    | An append or finalize is retried. ✓                                                                                                                                                                                                                                                                                                                                                                                                      |
| `upstream_session_upload_recovered`    | INFO                                                                                                                                                                                            | `session_id`, `server`, `acked`                                                                                                                                                                                                             | The append that ends a failure streak. ✓                                                                                                                                                                                                                                                                                                                                                                                                 |
| `upstream_session_reregistering`       | INFO                                                                                                                                                                                            | `session_id`, `server`, `reregistrations`, `bytes_resent` (the recording it resends), `next_in_ms`                                                                                                                                          | The hub answered that it does not know the session (an append or a finalize): it is registered again and its whole recording resent, as often as the cutover window (`[hub] cutover-buffer`) lets it, each time after a per-session backoff doubling from 1 s to 5 minutes (from 1 s again after a window without a loss); past the window, `upstream_session_upload_stopped`. ✓                                                         |
| `upstream_session_already_finalized`   | INFO                                                                                                                                                                                            | `session_id`, `server`                                                                                                                                                                                                                      | The hub answered `409` to an append. ✓                                                                                                                                                                                                                                                                                                                                                                                                   |
| `upstream_session_finalized`           | INFO                                                                                                                                                                                            | `session_id`, `server`, `records`                                                                                                                                                                                                           | The recording is complete on the hub. ✓                                                                                                                                                                                                                                                                                                                                                                                                  |
| `upstream_session_abandoned`           | WARN                                                                                                                                                                                            | `session_id`, `server`, `reason`                                                                                                                                                                                                            | A deletion (on this machine, or `410 Gone` from the server) ends the session's upload. ✓                                                                                                                                                                                                                                                                                                                                                 |
| `upstream_session_refused_for_now`     | WARN on the first refusal of a run, DEBUG for its retries                                                                                                                                       | `session_id`, `server`, `status`, `request`, `window_secs`, `error`; `refused_for_secs` on a retry                                                                                                                                          | The server answered `403` or `404` (a hub in a cutover), retried within `[hub] cutover-buffer`. `upstream_session_accepted_again` or `upstream_session_upload_stopped` closes the run. ✓                                                                                                                                                                                                                                                 |
| `upstream_session_accepted_again`      | INFO                                                                                                                                                                                            | `session_id`, `server`                                                                                                                                                                                                                      | A registration ended a run of such refusals with nothing left to upload. ✓                                                                                                                                                                                                                                                                                                                                                               |
| `upstream_session_upload_stopped`      | ERROR                                                                                                                                                                                           | `session_id`, `server`, `status`, `acked`, `reason`                                                                                                                                                                                         | A refusal stops the session's upload until the daemon starts again: another `4xx`, or a run of `403`/`404` longer than `[hub] cutover-buffer`; with the `<events.ahr>.upload-stopped` marker, and counted in the server's `stopped_uploads` (`ah servers status --json`). The marker survives a restart; the restarted daemon tries the session again and removes it only when the server accepts (`upstream_session_upload_resumed`). ✓ |
| `upstream_session_unauthorized`        | WARN at most once per 10 minutes per server, DEBUG between                                                                                                                                      | `session_id`, `server`, `sessions` (how many sessions the server answers `401` now), `request`, `acked`, `error`                                                                                                                            | The server answered `401`: this device's credential; retried without a limit. ✓                                                                                                                                                                                                                                                                                                                                                          |
| `upstream_session_upload_resumed`      | INFO                                                                                                                                                                                            | `session_id`, `server`, `acked`, `stopped_at`                                                                                                                                                                                               | The server accepted a session whose upload had stopped; its upload-stopped marker is removed. ✓                                                                                                                                                                                                                                                                                                                                          |
| `upstream_reverse_stream_opened`       | INFO for the first open and the 2nd, 4th, 8th … reopening; DEBUG otherwise                                                                                                                      | `server`, `reopens`                                                                                                                                                                                                                         | The reverse stream opens. A stream that keeps being reopened is reported at a falling rate, never on every reopening. ✓                                                                                                                                                                                                                                                                                                                  |
| `upstream_reverse_stream_closed`       | DEBUG                                                                                                                                                                                           | `server`, `lived_ms`, `reason` (`eof`, `error`, `idle_timeout`, `shared`)                                                                                                                                                                   | The reverse stream closes. ✓                                                                                                                                                                                                                                                                                                                                                                                                             |
| `upstream_reverse_stream_shared`       | INFO, once each time the entry starts standing by                                                                                                                                               | `server`, `holder`                                                                                                                                                                                                                          | This catalog entry reaches the same hub as another (the `hubId` of the stream's `hello`), which holds the one stream; this entry opens none while it does. ✓                                                                                                                                                                                                                                                                             |
| `upstream_server_offline`              | WARN                                                                                                                                                                                            | `server`, `error` through `redact_secrets` ([FOBS-AREQ4](#fobs-areq4-no-credential-in-a-log-a-status-document-or-a-metric))                                                                                                                 | Folded into `upstream_server_reconnect_failed`, whose first WARN of a streak is this transition with the same fields; a second WARN for it would repeat that line (amended 2026-11-07). ✓                                                                                                                                                                                                                                                |

☐ Planned change with [Session-Routing.md](Session-Routing.md) (SR-M2): a
session is owed only to the server it is routed to. `upstream_session_owed` is
then logged when the session is routed, not when it starts, and `servers`
names that one server. `upstream_session_owed_late` applies only to a routed
session whose outbox could not be written when it was routed.
`upstream_session_not_owed` keeps its meaning, a server that joined later,
and drops to INFO, since not sending such a server the session is then the
intended behaviour. A session routed nowhere is reported by
`session_route_failed` (Session-Routing.md § Events), once, with no server.

### 3.3 Hub

| Event                                 | Level                                                                | Fields                                                                                                                                                                                                                                                                                                           | When                                                                                                                                                                                                                                                                                                                                                                                     |
| ------------------------------------- | -------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `direct_session_registered`           | INFO                                                                 | `session_id`, `origin_device_id`, `host`, `agent`, `status`, `daemon_version`, `daemon_commit`, `daemon_instance`                                                                                                                                                                                                | First registration. ✓                                                                                                                                                                                                                                                                                                                                                                    |
| `direct_session_updated`              | INFO when the status, host, agent or daemon changed; DEBUG otherwise | `session_id`, `origin_device_id`, `status`, `previous_status`, `host`, `previous_host`, `agent`, `previous_agent`, `daemon_version`, `previous_daemon_version`, `daemon_commit`, `previous_daemon_commit`, `daemon_instance`, `previous_daemon_instance`                                                         | A re-registration. ✓                                                                                                                                                                                                                                                                                                                                                                     |
| `direct_session_host_dropped`         | WARN                                                                 | `session_id`, `origin_device_id`, `previous_host`                                                                                                                                                                                                                                                                | A re-registration names no host where an earlier one did. ✓                                                                                                                                                                                                                                                                                                                              |
| `direct_session_registration_refused` | WARN                                                                 | `session_id` (when it is a safe id), `origin_device_id` (when valid), `reason` (`missing_origin`, `invalid_session_id`, `invalid_registration`, `origin_mismatch`, `not_a_direct_session`), `registered_origin` (for `origin_mismatch`), `detail` (for `invalid_registration`: the rule broken, never the value) | Every refusal the handler makes. ✓ A body that is not JSON is refused by the extractor before the handler runs, and a multi-tenant hub answers `404` as for any route it does not serve; neither is logged yet.                                                                                                                                                                          |
| `daemon_channel_opened` / `_closed`   | INFO                                                                 | `origin_device_id`, `generation` (a newer stream of the origin has a larger one, so a replaced stream is told from a disconnect), `lived_ms` (close)                                                                                                                                                             | A daemon's reverse stream opens, or ends. ✓                                                                                                                                                                                                                                                                                                                                              |
| `daemon_channel_replaced`             | INFO                                                                 | `origin_device_id`                                                                                                                                                                                                                                                                                               | A newer stream of one origin replaces the older. ✓                                                                                                                                                                                                                                                                                                                                       |
| `daemon_channel_request_failed`       | WARN                                                                 | `origin_device_id`, `session_id`, `request_id`, `kind`, `reason` (`origin_unreachable`, `no_answer`, `malformed_answer`)                                                                                                                                                                                         | A relayed request is answered `503`. ✓                                                                                                                                                                                                                                                                                                                                                   |
| `daemon_channel_late_reply`           | INFO                                                                 | `origin_device_id`, `request_id`, `session_id`, `kind`, `operation_id` (a prompt), `status`, `timed_out`, `late_ms`                                                                                                                                                                                              | A daemon answered after the server stopped waiting (2026-12-09). ✓                                                                                                                                                                                                                                                                                                                       |
| `recording_append_refused`            | WARN                                                                 | `session_id`, `status`, `reason` (`token_scope`, `token_session`, `unknown_session`, `framing`, `finalized`, `stale_generation`, `not_configured`)                                                                                                                                                               | Every refused append not already logged; the existing `direct_session_upload_refused` (wrong origin) and `recording_upload_refused` (not placed on the token's executor) keep their names. A finalize refused for its token is logged under this name too; an unsupported content type (`415`) is `framing`; the session id is logged only when it is safe to echo, else as `invalid`. ✓ |
| `executor_accepted`                   | INFO                                                                 | `executor_id`, `remote`                                                                                                                                                                                                                                                                                          | The gateway accepts an executor connection: after its ownership claim and HelloAck, so a refused connection is never logged as accepted. ✓                                                                                                                                                                                                                                               |
| `executor_heartbeat_rejected`         | WARN                                                                 | `executor_id`, `reason`                                                                                                                                                                                                                                                                                          | A heartbeat fails validation (`reason`: `tenant_mismatch`, `tenant_missing`); WARN once per streak, DEBUG on repeats; an accepted heartbeat ends the streak without an event of its own. ✓                                                                                                                                                                                               |
| `executor_svid_issued`                | INFO                                                                 | `executor_id`, `not_after`                                                                                                                                                                                                                                                                                       | An SVID is issued; `how` (`enrollment`, `rotation`, `renewal`), `org_id` and `serial` are logged too. ✓                                                                                                                                                                                                                                                                                  |

### 3.4 Relay and tunnel

| Event                               | Level                                                       | Fields                                                                                                                        | When                                                                                                                                                                                                                                                 |
| ----------------------------------- | ----------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `executor_connect_attempt`          | INFO on the first attempt of a streak, DEBUG after          | `enrollment`, `dialed_address`, `attempt`                                                                                     | The executor dials the hub; the field names the address dialed, without the URL's credentials, query or fragment. A streak ends when a connection stays up for the backoff's stability window, so a hub that drops every connection is one streak. ✓ |
| `executor_handshake_timed_out`      | WARN                                                        | `enrollment`, `dialed_address`, `timeout_ms`                                                                                  | A QUIC handshake gets no answer within a bounded time ([FOBS-AREQ12](#fobs-areq12-a-connection-attempt-that-gets-no-answer-ends); 15 s unless configured). ✓                                                                                         |
| `enrollment_identity_expired`       | WARN the first time an outage finds it expired, DEBUG after | `enrollment`, `not_after`                                                                                                     | An install or reconnect finds the SVID expired. ⚠ Reconnect only: the pool logs it when a connect attempt finds its own SVID expired; the install path does not yet.                                                                                |
| `live_relay_stalled` / `_resumed`   | WARN / INFO                                                 | `session_id`, `stalled_ms`, `input_held`, `input_refused`                                                                     | The live recorder misses its heartbeat, and recovers. WARN once when the stall starts (DEBUG each further second); `stalled_ms` on `_resumed` is the longest gap the watchdog saw. ✓                                                                 |
| `session_tunnel_opened` / `_closed` | INFO                                                        | `executor_id`, `peer`, `reason` (the tunnel's purpose); `outcome` (`ended`, `failed`), `error` and `duration_ms` on `_closed` | A tunnel the hub's HTTP CONNECT relay opens to an executor: opened once the executor has connected it, closed however it ends. The tunnel carries no session, so the executor it reaches names it (amended 2026-11-22; was `session_id`). ✓          |

### 3.5 LLM proxy

| Event                         | Level                                                                                     | Fields                                                                                                                                                                                                                          | When                                                                                                                                                                                                                                                                                                                                                                                     |
| ----------------------------- | ----------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `llm_proxy_started`           | INFO                                                                                      | `version`, `commit`, `listen`, `mode`, `admin_enabled`                                                                                                                                                                          | Start; WARN `llm_proxy_exposed` when it listens beyond loopback with a provider key and no client authentication. ✓ (`proxy`, `serve-remote`, `raw-tls-mitm`; only `proxy` can be exposed: `serve-remote` always authenticates and the MITM holds no key)                                                                                                                                |
| `llm_proxy_request_completed` | DEBUG ([FOBS-AREQ13](#fobs-areq13-the-llm-proxy-is-diagnosable-without-flooding-its-log)) | `request_id`, `provider`, `model`, `client_status`, `upstream_status`, `duration_ms`, `wait_ms`                                                                                                                                 | Every request. ✓ for the forwarding proxy: logged once its handler has answered, so `client_status` is what the client got; a request with no HTTP answer of its own (a Responses WebSocket turn, a Cursor stream) or whose client went away before it was answered logs it "not reported". `provider` is the provider or local backend. ⚠ `serve-remote` does not log it yet.          |
| `llm_proxy_upstream_failed`   | WARN                                                                                      | `request_id`, `provider`, `upstream_status`, `client_status`, `error`                                                                                                                                                           | An upstream failure, with the status the client was given: the provider or local backend could not be reached or read, refused the request, or answered with an error status (4xx or 5xx). A refusal the proxy makes itself (a spend limit, a parked session) is not one. `error` is scrubbed with `redact_secrets` and cut to 1 KiB. ✓ for the forwarding proxy; ⚠ not `serve-remote`. |
| `llm_proxy_request_refused`   | WARN                                                                                      | `peer`, `reason`, `device_id` when the credential resolved to one, otherwise `credential_digest` (the first 8 hex characters of its digest) ([FOBS-AREQ13](#fobs-areq13-the-llm-proxy-is-diagnosable-without-flooding-its-log)) | An unauthenticated or unauthorized client. ⚠ Partial: `serve-remote`'s unauthenticated refusals; its refusals of an authenticated device (no capture session, unusable capture session) are still INFO without `peer`, and the forwarding proxy authenticates no client.                                                                                                                |
| `llm_proxy_fell_through`      | WARN                                                                                      | `model`, `provider`                                                                                                                                                                                                             | A local-model request is routed to a cloud provider: a local backend advertises the model and none is available. Also carries `request_id`. ✓                                                                                                                                                                                                                                            |
| device relay refusals         | WARN                                                                                      | the fields of `relay_log.rs`                                                                                                                                                                                                    | Unchanged.                                                                                                                                                                                                                                                                                                                                                                               |

## 4. Introspection and the `ah` commands that read it

All read-only. Each command's `--json` output is its RPC's or route's answer,
unchanged, and none of them returns a credential
([FOBS-AREQ4](#fobs-areq4-no-credential-in-a-log-a-status-document-or-a-metric)).
The daemon's answers are control-socket RPCs beside the existing
`GetServerConnections`; the hub's are REST routes. Command syntax is the CLI
specs' ([CLI/session.md](CLI/session.md), [CLI/server.md](CLI/server.md),
[CLI/login.md](CLI/login.md)); this section names what each one answers.

### 4.1 Sessions (`ah sessions`)

Serves [FOBS-AREQ2](#fobs-areq2-a-running-processs-state-can-be-asked) and
[FOBS-AREQ6](#fobs-areq6-sessions-are-listed-by-ah-sessions-connections-by-ah-hubs).

- **`ah sessions`** lists every session this machine can see: the sessions
  its daemon records, and the sessions of every server it is connected to
  (the daemon already pulls them, `GetRemoteSessions`). A session that is
  both local and on a server is one row, which names both. Filters narrow
  the list: by server, by executor, by repository, and by upload state.
- **`ah sessions show <id>`** adds, for a session this machine records, one
  `Upstream:` line per server it is routed to: its upload state, records
  acknowledged of records recorded, the last attempt, how long it has been
  failing, and the last error. A session routed nowhere says why
  ([Session-Routing.md](Session-Routing.md)). With `--hub <NAME>`, it shows
  the hub's view, including the `Origin:`, `Last heard:` and `Daemon:` lines
  of [§4.3](#43-hub).
- **`GetUpstreamSessions`** is the daemon RPC behind both. One row per
  session and server it is owed to (the one server it is routed to, once
  [Session-Routing.md](Session-Routing.md) applies), and one row with no
  server for a session routed nowhere: `session_id`, `server`, `owed` (and `not_owed_reason`),
  `registered` (with `registered_at` and the identity last accepted: status,
  host present, agent, version), `acked` and `local_records`, `finalized`,
  `abandoned`, `reregistrations`, `last_attempt_at`, `failing_since`,
  `last_error`. The upload states the filters and the metrics use are
  `owed`, `registered`, `failing`, `finalized`, `abandoned` and `not_owed`,
  and `unrouted` for a session owed to no server.
- The live recorder's watchdog state (stalled, input held, input refused) is
  part of the session's state in `ah sessions show --json`, as `relay`.

### 4.2 This machine's daemon (`ah daemon`) and its connections (`ah hubs`)

Serves [FOBS-AREQ6](#fobs-areq6-sessions-are-listed-by-ah-sessions-connections-by-ah-hubs),
[FOBS-AREQ7](#fobs-areq7-ah-daemon-is-this-machines-daemon-ah-hub-runs-a-hub) and
[FOBS-AREQ8](#fobs-areq8-a-daemons-log-reaches-the-service-manager-and-one-command).

- **`ah daemon status`** prints the daemon's `version`, `commit` and
  `log_file` beside its pid, sockets and uptime. ✓ (from the PID file; `not reported` for
  what it lacks: the commit of a build given no `GIT_SHA`, such as a local or
  packaged build, and both fields of an older daemon's file)
- **`ah daemon logs [--follow] [--since <duration>]`** reads the daemon's
  log: its log file for the on-demand daemon, its stderr through the service
  manager (the journal, or launchd's log) for a service-managed one.
- **`ah hubs status`** stays connection-level. `GetServerConnections`
  gains, per server, the reverse stream (`open`, `opened_at`,
  `last_close_reason`), the number of sessions owed to it and failing on
  it, and the lifecycle sync status `GetRemoteSessions` already computes
  (`live`, `cursor`, `full_resyncs`, `last_error`). It names no session.
- **`ah login status`** reports each enrollment of this machine, with
  `connection`, `dialed_address`, `connecting_since`, `attempt`, and its
  identity's `not_after` and `expired`. Automatic enrollments are answered by the
  daemon that owns them: the per-user daemon answers `GetFleetEnrollments`
  on its control socket, beside `GetServerConnections`, and
  `ah server enrollment-agent` answers its `status` verb for the operator
  ones. (`ah enroll` was folded into `ah login`;
  [CLI/login.md](CLI/login.md) § Unattended enrollment and enrollment
  management.) ✓

### 4.3 Hub

Serves [FOBS-AREQ9](#fobs-areq9-privileged-views-are-admin-surfaces) to
[FOBS-AREQ11](#fobs-areq11-executor-health-is-its-real-presence).

- **`GET /api/v1/sessions/{id}`** carries, for a direct session, an `origin`
  object, under the same authentication as the session itself: `deviceId`,
  `registeredAt`, `lastRegisteredAt`, `lastUploadAt`, `acknowledgedSeq`,
  `channelConnected`, `lastHeardAt`, and the daemon fields `daemonVersion`,
  `daemonCommit` and `daemonInstance` (✓ those three). Showing `deviceId`
  amends AD-AREQ6's list of what the hub's record shows: it is a 128-bit
  identifier that groups a machine's sessions without naming the machine.
  `lastHeardAt` is the latest of the three signals of
  [FOBS-AREQ10](#fobs-areq10-last-heard-reflects-any-sign-of-life).
- **`GET /api/v1/direct-origins`**, read by `ah hubs origins <NAME>`:
  each machine that registered a session, with `deviceId`,
  `channelConnected`, `channelOpenedAt`, `requestsServed`, `lastRequestAt`,
  `lastHeardAt`, and how many direct sessions it registered and how many are
  running. Same authentication as the sessions. Served by single-user hubs,
  as the daemon channel is.
- **`GET /api/v1/executors`** reports presence as `health`, with
  `lastHeartbeatAt` and `connectedAt`
  ([FOBS-AREQ11](#fobs-areq11-executor-health-is-its-real-presence)).
- **Admin: the fleet view.** `GET /api/v1/admin/fleet/upstream-sessions`
  asks every daemon connected to the hub for its `GetUpstreamSessions`
  answer, over the reverse stream the hub already holds, and merges them,
  marking each origin that did not answer in time. Each daemon answers only
  with the sessions owed to the asking hub and those routed nowhere, never
  one routed to another server. It answers an admin credential only; the
  credential is [§4.5](#45-the-admin-credential-and-the-handshake-setting)'s. `ah sessions --hub <NAME> --all-origins` reads it, so
  one command lists every session of every connected machine, the ones the
  hub holds and the ones it does not, with the reason.

### 4.4 LLM proxy (`ah proxy status`)

Serves [FOBS-AREQ13](#fobs-areq13-the-llm-proxy-is-diagnosable-without-flooding-its-log).

- **`ah proxy status [--hub <NAME>]`** reads the proxy's `/status`
  document. Without `--hub` it reads the proxy `ah login` resolves, as
  `ah hubs proxy` does for the CA report.
- `/status` gains `recent_refusals` (code, count and last time; the refused
  client is named in the log only, as Remote-LLM-Proxy.md keeps device ids
  and digests out of its documents) and `open_tunnels` (a count, never
  broken down by target host, which would disclose what sites agents visit).
- `requests_total` gains the labels `provider` and `client_status_class`,
  amending [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md) § Metrics.

### 4.5 The admin credential and the handshake setting

Operator decisions, 2026-11-04.

- **Admin credential.** An admin surface of
  [FOBS-AREQ9](#fobs-areq9-privileged-views-are-admin-surfaces) answers the
  hub owner's credential carrying an `admin` scope, which the credential must
  have been issued with explicitly; the owner's ordinary credential is
  refused. On a multi-tenant hub it answers the organization administrator
  role of [Organizations-and-Teams.md](Organizations-and-Teams.md).
- **Handshake bound.** The bound of
  [FOBS-AREQ12](#fobs-areq12-a-connection-attempt-that-gets-no-answer-ends)
  is set machine-wide as `network.quic-handshake-timeout` (default 15 s) and
  can be overridden per hub in its catalog entry,
  `[hubs.<name>] quic-handshake-timeout`.

The command names, flags, settings, defaults and routes in §§ 4 and 5 that
the decisions of [§7](#7-decision-record) do not name are this spec's
proposal. The decisions name the groups (`ah sessions`, `ah hubs`,
`ah daemon`, `ah hub`, `ah proxy status`), the `--hub` option, the
configurable choice of metrics surfaces, the 15-second handshake default, the
admin credential and the admin-only fleet view.

## 5. Metrics

Serves [FOBS-AREQ3](#fobs-areq3-metrics-fit-every-common-observability-setup).

Names, units and `_total` suffixes follow
<https://prometheus.io/docs/practices/naming/>. Each metric is rendered from
the status documents of [§4](#4-introspection-and-the-ah-commands-that-read-it),
as [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md) § Observability does, so a
metric and its answer cannot disagree. **No label carries a session id,
another machine's host name, or any free text**; per-session state is the
introspection's. `server` is the catalog name (bounded by the catalog), and
`reason` and `outcome` are the closed sets of
[§3](#3-key-events-each-process-logs).
`route` is the route template the request matched, never its path, so a
session id never reaches it. `ah_hub_cutover_refusals_total` counts the
`503` `hub_cutover` answers a hub in a cutover window gives
([Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md)
§ 10, FHA-AREQ5, "The cutover window"); the access log line of each carries
the code.

| Metric                                         | Type        | Labels                                                                                    | Process   |
| ---------------------------------------------- | ----------- | ----------------------------------------------------------------------------------------- | --------- |
| `ah_build_info`                                | gauge (1)   | `version`, `commit`, `process`                                                            | all       |
| `ah_log_records_dropped_total`                 | counter     | `process`                                                                                 | all       |
| `ah_daemon_sessions`                           | gauge       | `state` (`live`, `ended`)                                                                 | daemon    |
| `ah_daemon_upstream_sessions`                  | gauge       | `server`, `state` (`owed`, `registered`, `failing`, `finalized`, `abandoned`, `not_owed`) | daemon    |
| `ah_daemon_unrouted_sessions`                  | gauge       | —                                                                                         | daemon    |
| `ah_daemon_upstream_registrations_total`       | counter     | `server`, `outcome` (`accepted`, `failed`, `refused`)                                     | daemon    |
| `ah_daemon_upstream_records_uploaded_total`    | counter     | `server`                                                                                  | daemon    |
| `ah_daemon_upstream_records_owed`              | gauge       | `server`                                                                                  | daemon    |
| `ah_daemon_upstream_connection_up`             | gauge (0/1) | `server`, `stream` (`pool`, `reverse`)                                                    | daemon    |
| `ah_daemon_upstream_connects_total`            | counter     | `server`                                                                                  | daemon    |
| `ah_daemon_upstream_offline_seconds`           | gauge       | `server`                                                                                  | daemon    |
| `ah_hub_direct_sessions`                       | gauge       | `status`                                                                                  | hub       |
| `ah_hub_direct_registrations_total`            | counter     | `outcome`, `reason`                                                                       | hub       |
| `ah_hub_recording_appends_total`               | counter     | `outcome`, `reason`                                                                       | hub       |
| `ah_hub_recording_seq_gaps_total`              | counter     | —                                                                                         | hub       |
| `ah_hub_recording_seq_gap_frames_total`        | counter     | —                                                                                         | hub       |
| `ah_hub_cutover_refusals_total`                | counter     | `route` (the matched route template)                                                      | hub       |
| `ah_hub_daemon_channels`                       | gauge       | —                                                                                         | hub       |
| `ah_hub_daemon_channel_late_replies_total`     | counter     | `kind` (the request kind: `prompt`, `files`, `logs`, …)                                   | hub       |
| `ah_hub_executors`                             | gauge       | `presence`                                                                                | hub       |
| `ah_hub_executor_connections_total`            | counter     | `outcome`, `reason`                                                                       | hub       |
| `ah_executor_svid_not_after_timestamp_seconds` | gauge       | `enrollment`                                                                              | executor  |
| `ah_executor_handshakes_in_flight`             | gauge       | `enrollment`                                                                              | executor  |
| `ah_executor_connect_attempts_total`           | counter     | `enrollment`, `outcome`                                                                   | executor  |
| `ah_llm_proxy_refusals_total`                  | counter     | `code`                                                                                    | LLM proxy |
| `ah_llm_proxy_relay_tunnels_total`             | counter     | `outcome`, `code`                                                                         | LLM proxy |
| `ah_llm_proxy_fallthrough_total`               | counter     | `provider`                                                                                | LLM proxy |
| `ah_llm_proxy_requests_total` (exists)         | counter     | `outcome`, `provider`, `client_status_class`                                              | LLM proxy |

☐ Planned: the daemon's per-author VCS activity series (`ah_vcs_author_*`)
are user data, not process health, and are not in this table; they use this
section's naming and §5.1's surfaces ([VCS-Activity-Metrics.md](VCS-Activity-Metrics.md),
proposed, VAM-M5 after FOBS-M8).

### 5.1 Where metrics are read

Each process exposes its metrics through the surfaces its configuration
enables, in the `[observability.metrics]` table
([Configuration.md](Configuration.md) conventions, settable per process):

| Surface       | Setting                                  | Default | What it is                                                                                                                                                                                                                                                              |
| ------------- | ---------------------------------------- | ------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah`          | always on                                | on      | `ah daemon metrics` prints the daemon's exposition over its control socket. `ah hubs metrics <NAME>` prints a connected hub's from `GET /api/v1/observability/metrics`, under the hub's authentication (not `/api/v1/metrics`, whose `/tokens` child is the tray feed). |
| Prometheus    | `prometheus.listen = "<address>:<port>"` | off     | An HTTP `/metrics` endpoint in Prometheus text exposition, for a Prometheus or any compatible scraper. A loopback address unless the operator names another; a non-loopback address also requires `prometheus.auth`, a bearer token file.                               |
| OpenTelemetry | `otlp = true`                            | off     | The same metrics pushed over OTLP through the exporter of [OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md), to whichever collector `[telemetry.otel]` names (Grafana, Datadog, Honeycomb and others).                                     |

A disabled surface opens no listener and starts no exporter.

### 5.2 Fleet balance and operator capacity metrics

☐ Planned (proposed 2026-11-24, awaiting the operator). Serves
[FBAL-AREQ14](Fleet-Balance/Fleet-Balance.md#fbal-areq14-the-capacity-metrics-are-ready-for-prometheus-and-grafana).
The metrics of the [balance](Fleet-Balance/Balance-Model.md) (the four
capacities: inference, compute, backlog and operator) and of
[operator capacity](Fleet-Balance/Operator-Capacity.md). They follow §5's
rules: rendered from the balance snapshot and the operator signals that the
REST reads serve, so a metric and the fleet summary cannot disagree; no label
carries a session id, a person's name or free text. `pool` is the pool
identifier of the snapshot (bounded by the workspace's requirement classes).

**Where.** The hub renders the balance and the response metrics for the
fleet it serves; a daemon that computes the balance of its machine alone (no
server, [Fleet-Popup.md → Data feed](Fleet-Balance/Fleet-Popup.md#data-feed))
renders them for that machine. The **attention metrics** are rendered only by
the operator's own daemon, from its local store, and appear on a hub only if
that operator set `operator_signals.share = "hub"`, and then only to them
([Operator-Capacity.md → Privacy](Fleet-Balance/Operator-Capacity.md#privacy-and-consent)).
They are served on the surfaces of §5.1: `ah daemon metrics`, the Prometheus
`/metrics` endpoint (`prometheus.listen`), and OTLP (`otlp = true`). Over
OTLP each metric is an instrument of the same name with its UCUM unit (`s`,
`{session}`, `h`, `{char}`, `{word}`, `1`): a gauge is an OTLP `Gauge`, a
counter a monotonic `Sum`, a histogram an explicit-bucket `Histogram` with
the buckets below. Because the names already carry their unit and `_total`,
a collector's Prometheus exporter or remote write yields the names below
unchanged.

**Balance** (hub; daemon without a server):

| Metric                                       | Type      | Unit          | Labels                                                                      | HELP                                                                                                        |
| -------------------------------------------- | --------- | ------------- | --------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| `ah_fleet_balance_sessions`                  | gauge     | sessions      | `pool`, `resource` (`inference`, `compute`, `backlog`, `operator`)          | Sustainable sessions the resource supplies over the balance horizon.                                        |
| `ah_fleet_balance_throughput_sessions`       | gauge     | sessions      | `pool`                                                                      | Throughput of the pool: the smallest of the four supplies.                                                  |
| `ah_fleet_balance_binding`                   | gauge 0/1 | —             | `pool`, `resource`                                                          | 1 when the reported balance state names the resource as binding.                                            |
| `ah_fleet_balance_state`                     | gauge 0/1 | —             | `pool`, `state` (`balanced`, a resource or `+`-joined resources, `unknown`) | 1 for the pool's reported balance state.                                                                    |
| `ah_fleet_balance_deficit_sessions`          | gauge     | sessions      | `pool`                                                                      | Sessions the binding resource must grow by before the next resource binds; absent when balanced or unknown. |
| `ah_fleet_balance_waiting_on_operator`       | gauge     | items         | `pool`, `kind` (`specs`, `plans`, `initiatives`, `inbox`, `issues`)         | Work waiting on the operator's decision, not counted in the backlog supply.                                 |
| `ah_fleet_balance_loss_session_hours_total`  | counter   | session-hours | `pool`, `resource`                                                          | Session-hours the other resources could have run while this resource bound.                                 |
| `ah_fleet_quota_expired_session_hours_total` | counter   | session-hours | `provider`, `plan`                                                          | Session-hours of quota that reset unused (exists in Balance-Model.md).                                      |
| `ah_executor_idle_seconds_total`             | counter   | seconds       | `executor`, `ownership`                                                     | Seconds an executor ran no session (exists in Balance-Model.md).                                            |

**Operator: response and waiting** (hub; S1 and S2):

| Metric                                             | Type      | Unit                     | Labels                                                                                                          | HELP                                                                                 |
| -------------------------------------------------- | --------- | ------------------------ | --------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| `ah_operator_response_seconds`                     | histogram | seconds                  | `kind`, `channel`                                                                                               | Wall-clock time from an operator item entering the inbox to the operator's response. |
| `ah_operator_response_present_seconds`             | histogram | seconds                  | `kind`                                                                                                          | The same wait, counted only while the operator was present.                          |
| `ah_operator_responses_total`                      | counter   | items                    | `kind`, `exit` (`answered`, `withdrawn`, `snoozed`), `responder` (`operator`, `manager`, `auto_answer`, `none`) | Operator items that left the inbox, by how they left and who answered.               |
| `ah_operator_waiting_sessions`                     | gauge     | sessions                 | `kind`                                                                                                          | Sessions waiting on the operator now.                                                |
| `ah_operator_oldest_wait_seconds`                  | gauge     | seconds                  | `clock` (`wall`, `present`)                                                                                     | Age of the oldest item waiting on the operator.                                      |
| `ah_operator_wait_session_seconds_total`           | counter   | session-seconds          | `kind`                                                                                                          | Session-seconds spent waiting on the operator.                                       |
| `ah_operator_target_response_seconds`              | gauge     | seconds                  | —                                                                                                               | The configured target response time (fleet.balance.operator.target-response).        |
| `ah_operator_present`                              | gauge 0/1 | —                        | —                                                                                                               | 1 while the operator is present.                                                     |
| `ah_operator_verdict`                              | gauge 0/1 | —                        | `verdict` (`room`, `ok`, `overwhelmed`, `away`, `unknown`)                                                      | 1 for the current operator-capacity verdict.                                         |
| `ah_operator_attention_seconds_per_session_hour`   | gauge     | seconds per session-hour | `basis` (`measured`, `responses_only`, `priors`)                                                                | Operator attention one session needs per hour of running (a).                        |
| `ah_operator_attention_available_seconds_per_hour` | gauge     | seconds per hour         | `basis`                                                                                                         | Operator attention available per hour over the balance horizon (A_H).                |

**Operator: attention signals** (the operator's own daemon; S3 to S6):

| Metric                                     | Type      | Unit    | Labels                                                                                                                                                                          | HELP                                                                         |
| ------------------------------------------ | --------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| `ah_operator_handling_seconds`             | histogram | seconds | `kind`, `channel`                                                                                                                                                               | Active time from the operator opening an operator item to their response.    |
| `ah_operator_surface_active_seconds_total` | counter   | seconds | `surface` (`inbox`, `session`, `review`, `spec`, `manager`, `fleet`, `launcher`, `settings`, `voice`, `other`), `front_end` (`webui`, `desktop`, `tray`, `tui`, `ide`, `voice`) | Seconds the operator was active in an Agent Harbor surface.                  |
| `ah_operator_input_characters_total`       | counter   | chars   | `surface`, `mode` (`typed`, `dictated`, `pasted`)                                                                                                                               | Characters the operator entered into Agent Harbor, by how they were entered. |
| `ah_operator_input_events_total`           | counter   | events  | `surface`, `action` (`answer`, `approve`, `reject`, `message`, `review_comment`, `interrupt`, `dismiss`, `remedy_accept`, `other`)                                              | Input actions the operator took.                                             |
| `ah_operator_voice_seconds_total`          | counter   | seconds | `direction` (`spoken`, `listened`)                                                                                                                                              | Seconds the operator spoke to, or listened to, a voice channel.              |
| `ah_operator_read_words_estimated_total`   | counter   | words   | `surface`, `method` (`viewport`, `gaze`)                                                                                                                                        | Estimated words of shown content the operator read; an estimate, by method.  |

**Operator remedies** (hub):

| Metric                                  | Type    | Unit      | Labels                                                                                                    | HELP                                                        |
| --------------------------------------- | ------- | --------- | --------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------- |
| `ah_operator_dreaming_sessions_total`   | counter | sessions  | `outcome` (`completed`, `failed`, `skipped`)                                                              | Dreaming sessions run over past sessions.                   |
| `ah_operator_interview_questions_total` | counter | questions | `source` (`dreaming`, `first_principles`), `answer` (`accept`, `edit`, `reject`, `ask_each_time`, `skip`) | Operator interview questions asked, by source and answer.   |
| `ah_operator_policies_codified_total`   | counter | policies  | `destination` (`behavior_file`, `spec`, `knowledge_base`)                                                 | Policies codified from operator interviews, by destination. |

**Away hours** (hub; daemon without a server; ☐ proposed 2026-11-25,
[Away-Hours.md](Fleet-Balance/Away-Hours.md#metrics)):

| Metric                                       | Type      | Unit          | Labels                                                                          | HELP                                                                                         |
| -------------------------------------------- | --------- | ------------- | ------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| `ah_operator_away_seconds_total`             | counter   | seconds       | —                                                                               | Seconds in away windows.                                                                     |
| `ah_fleet_away_capacity_session_hours_total` | counter   | session-hours | `resource` (`compute`, `inference`, `combined`)                                 | Sustainable session-hours the resource offered during away windows (`I_away` for inference). |
| `ah_fleet_away_unused_session_hours_total`   | counter   | session-hours | `resource`                                                                      | Of those, session-hours no session used.                                                     |
| `ah_fleet_away_worked_session_hours_total`   | counter   | session-hours | `origin` (`trigger_binding`, `scheduled_task`, `manager`, `remedy`, `operator`) | Session-hours run during away windows, by the origin of the session's task.                  |
| `ah_fleet_away_unused_share`                 | gauge     | ratio         | `resource`                                                                      | Unused share over `fleet.balance.away.span`, as evaluated for `away-capacity-unused`.        |
| `ah_fleet_away_capacity_unused`              | gauge 0/1 | —             | —                                                                               | 1 while the `away-capacity-unused` evidence holds.                                           |
| `ah_fleet_away_spare`                        | gauge 0/1 | —             | —                                                                               | 1 while the `fleet.away_spare` condition holds.                                              |
| `ah_fleet_away_spare_sessions`               | gauge     | sessions      | `resource`                                                                      | Spare sustainable sessions now, while the operator is away; absent while present.            |

**Low backlog** (hub; ☐ proposed 2026-11-26,
[Backlog-Remedies.md](Fleet-Balance/Backlog-Remedies.md#the-low-backlog-condition-fleetbacklog_low)):

| Metric                   | Type      | Unit  | Labels | HELP                                                                                       |
| ------------------------ | --------- | ----- | ------ | ------------------------------------------------------------------------------------------ |
| `ah_fleet_backlog_cover` | gauge     | ratio | `pool` | Ready work (the backlog supply) over the sessions compute and inference could run.         |
| `ah_fleet_backlog_low`   | gauge 0/1 | —     | —      | 1 while the `fleet.backlog_low` condition holds (ready work low after a period of plenty). |

**Label values.** `kind` (operator item kinds, the inbox's and the
balance's): `question`, `turn_end`, `permission`, `login`, `approval`,
`feedback`, `budget`, `spec_review`, `plan_review`, `initiative`,
`issue_decision`. `channel`: `webui`, `desktop`, `tray`, `tui`, `ide`,
`voice`, `messaging`, `email`, `cli`, `unknown`.

**Buckets.** `ah_operator_response_seconds` and
`ah_operator_response_present_seconds`: 15, 30, 60, 120, 300, 600, 900,
1800, 3600, 7200, 14400, 28800, 86400. `ah_operator_handling_seconds`: 5,
10, 30, 60, 120, 300, 600, 1800.

#### Reference Grafana dashboard

☐ Planned, shipped as `ah-lib/observability/grafana/fleet-balance.json` for
import. "Agent Harbor: fleet balance", a `pool` variable (default `any`):

| Panel                      | Visualization  | Query (PromQL)                                                                                                                                                                                                                          | Reading                                                                                                                                                   |
| -------------------------- | -------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Four capacities            | Time series    | `ah_fleet_balance_sessions{pool="$pool"}` by `resource`; `ah_fleet_balance_throughput_sessions{pool="$pool"}` dashed                                                                                                                    | One unit, one axis; the lowest line is the throughput                                                                                                     |
| Balance against throughput | Bar gauge      | `ah_fleet_balance_sessions{pool="$pool"} / on(pool) group_left ah_fleet_balance_throughput_sessions{pool="$pool"}`, max 2.5, thresholds 1 and 1.25                                                                                      | The fleet dialog's capacity bars against the throughput rule, as ratios                                                                                   |
| Binding resource           | State timeline | `max by (resource) (ah_fleet_balance_binding{pool="$pool"})`                                                                                                                                                                            | Which resource bound, and for how long                                                                                                                    |
| Operator response latency  | Time series    | `histogram_quantile(0.5, sum by (le) (rate(ah_operator_response_present_seconds_bucket[1h])))`, the same at 0.9, threshold `ah_operator_target_response_seconds`                                                                        | Median and p90 present latency against the target                                                                                                         |
| Waiting on you             | Stat           | `sum(ah_operator_waiting_sessions)`, `ah_operator_oldest_wait_seconds{clock="present"}`                                                                                                                                                 | The queue now                                                                                                                                             |
| Who answers                | Bar chart      | `sum by (responder) (increase(ah_operator_responses_total{exit="answered"}[1d]))`                                                                                                                                                       | The share the manager absorbs; rises as policies are codified                                                                                             |
| Capacity lost by factor    | Bar chart      | `sum by (resource) (increase(ah_fleet_balance_loss_session_hours_total{pool="$pool"}[1d]))`                                                                                                                                             | Session-hours lost to each limit per day                                                                                                                  |
| Attention by surface       | Time series    | `sum by (surface) (increase(ah_operator_surface_active_seconds_total[1h])) / 60`                                                                                                                                                        | Minutes per hour in each surface (the operator's own daemon only)                                                                                         |
| Input and reading          | Time series    | `sum by (mode) (increase(ah_operator_input_characters_total[1h]))`; `sum by (method) (increase(ah_operator_read_words_estimated_total[1h]))`                                                                                            | What the operator puts in and takes out (their own daemon only)                                                                                           |
| Policies codified          | Stat           | `sum by (destination) (increase(ah_operator_policies_codified_total[7d]))`                                                                                                                                                              | The remedy's output, beside the latency it should lower                                                                                                   |
| Resolved without you       | Stat           | `sum(increase(ah_operator_responses_total{exit="answered",responder=~"manager\|auto_answer"}[7d])) / sum(increase(ah_operator_responses_total{exit="answered"}[7d]))`                                                                   | The share of blocked items the fleet resolved without the operator; the fleet dialog's "Resolved without you" (Fleet-Summary.md § The operator's numbers) |
| Away hours                 | Bar chart      | `sum by (resource) (increase(ah_fleet_away_unused_session_hours_total[7d])) / sum by (resource) (increase(ah_fleet_away_capacity_session_hours_total[7d]))`; `sum by (origin) (increase(ah_fleet_away_worked_session_hours_total[7d]))` | Capacity unused while the operator was away, and what used it; falls as an away-hours policy works                                                        |

The two attention panels are empty on a hub unless the operator shares their
signals; the dashboard says so in their descriptions.

**Proposed for the fleet dialog's details** (2026-11-25, to reconcile with the
metrics collection the operator has another session implementing;
[Fleet-Summary.md → Data sources and gaps](Fleet-Balance/Fleet-Summary.md#data-sources-and-gaps),
G10 to G13). _Amended 2026-11-26:_ G10 proposes no metric of its own. Its
tokens and API-rate dollars are the proxy's existing families
([Remote-LLM-Proxy-Usage-Metrics.md](Remote-LLM-Proxy-Usage-Metrics.md)):
`ah_llm_proxy_usage_tokens_total{agent,provider,account,model,type}` and
`ah_llm_proxy_usage_list_price_cost_usd_total{agent,provider,account,model,source}`,
summed by `model`. Subscription or API billing is not a label there: it
comes from `account`, whose stored credential is either a subscription
(OAuth or session) or an API key. How that join is exported for dashboards
(an account info series, or the hub's join only) is the one point left to
reconcile.

| Metric                       | Type    | Unit     | Labels                                                            | Meaning                                  |
| ---------------------------- | ------- | -------- | ----------------------------------------------------------------- | ---------------------------------------- |
| `ah_sessions`                | gauge   | sessions | `project`, `agent`, `state` (`working`, `waiting`)                | Sessions now, per project and agent      |
| `ah_git_commits_total`       | counter | commits  | `repository`                                                      | Commits made in the fleet's repositories |
| `ah_git_lines_changed_total` | counter | lines    | `repository`, `language`, `change` (`added`, `edited`, `removed`) | Lines changed by those commits           |

## 6. Tests

Each event, answer and metric ships with a test that drives the real process
boundary it describes, captures the log to its own file and asserts on it
(the pattern of `crates/ah-server/tests/direct_upstream_m20.rs`):

- **Events.** For each row of [§3](#3-key-events-each-process-logs): the
  transition happens once and the event is logged once, at its level, with
  its fields; a retried failure logs one WARN per streak, not one per retry;
  an unchanged re-registration is not logged at INFO.
- **No credentials.** For each process: a canary `ahpx_…` API key in the
  catalog, a canary `Authorization: Bearer ahpx_…` header, a canary `ahps_…`
  in a session description, and a canary token in a remote server's error
  body never appear in the captured log, the introspection answers of
  [§4](#4-introspection-and-the-ah-commands-that-read-it) or the metrics.
  (The description itself is served by `GET /api/v1/sessions/{id}` by
  design, AD-AREQ6; the canary checks what this spec adds.)
- **Agreement.** The introspection answer and the metric rendered from it
  agree for each upload state, through each enabled surface of
  [§5.1](#51-where-metrics-are-read).
- **Surfaces.** With every surface off but `ah`, no port is open; with
  Prometheus on, a scrape returns the exposition; with OTLP on, a test
  collector receives the same values.
- **The fleet question.** An integration test with a real hub and two host
  daemons: `ah sessions` on each host, and the hub's admin fleet view with
  an admin credential, together name every session owed to the hub, which
  ones it holds, and why the others are missing; a session routed to another
  server is not in the view; the same view refuses an ordinary credential.
- **Cardinality.** No metric label value is a session id or free text
  (checked over the exposition of a daemon with 50 sessions).

## 7. Decision record

Each decision was put to the operator with its options on 2026-11-03 and
decided on 2026-11-04. The requirement it became is in
[§2](#2-authoritative-requirements).

| Decision | Question                                   | Decided                                                                                                                                                                                                       | Requirement                                                       |
| -------- | ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| D1       | Where daemon introspection lives           | Session surfaces under `ah sessions` (renamed, singular removed), listing local and upstream sessions with filters; `ah hubs` for connections only (named `ah servers` when decided; renamed by FOBS-AREQ16). | FOBS-AREQ6                                                        |
| D2       | Where hub introspection lives              | Extend the existing resources; separate admin surfaces for anything privileged.                                                                                                                               | FOBS-AREQ9                                                        |
| D3       | How metrics are read                       | A configurable knob, with surfaces for the typical observability setups.                                                                                                                                      | FOBS-AREQ3                                                        |
| D4       | Where logs go; `ah daemon` vs `ah server`  | Comply with stderr logging; `ah daemon logs`; `ah daemon` for this machine's daemon, `ah server` only for a hub.                                                                                              | FOBS-AREQ7, FOBS-AREQ8                                            |
| D5       | A per-request LLM proxy log at INFO        | DEBUG by default.                                                                                                                                                                                             | FOBS-AREQ13                                                       |
| D6       | The daemon in a registration               | Version and commit (a), and the instance (i); `isolated` confirmed. Fleet builds bump the build number.                                                                                                       | FOBS-AREQ5                                                        |
| D7       | A recent-events ring                       | No ring.                                                                                                                                                                                                      | FOBS-AREQ15                                                       |
| D8       | Scrubbing remote error text                | Every remote error text, in all four processes, passes `redact_secrets`; the text is kept.                                                                                                                    | FOBS-AREQ4                                                        |
| D9       | A bounded QUIC handshake                   | Configurable, 15 s by default.                                                                                                                                                                                | FOBS-AREQ12                                                       |
| D10      | A fleet-wide view through the hub          | Relay through the reverse streams, admin only.                                                                                                                                                                | FOBS-AREQ9                                                        |
| D11      | What "last heard" means                    | The latest of last registration, last accepted upload and reverse stream connected now.                                                                                                                       | FOBS-AREQ10                                                       |
| D12      | What executor health means                 | `health` becomes the real presence state.                                                                                                                                                                     | FOBS-AREQ11                                                       |
| D13      | Naming a refused LLM proxy client          | The device id when known, and an 8-character digest prefix for an unknown credential.                                                                                                                         | FOBS-AREQ13                                                       |
| D14      | Reading the LLM proxy's state              | A new `ah proxy status`.                                                                                                                                                                                      | FOBS-AREQ13                                                       |
| D15      | Smaller choices                            | The 10-minute offline repeat; version, commit and log file in `ah daemon status`; the recorder's relay state in `ah sessions show --json`. `ah enroll` is retired into `ah login`.                            | FOBS-AREQ14, FOBS-AREQ8, FOBS-AREQ6, [CLI/login.md](CLI/login.md) |
| D16      | Sessions that ended before a server joined | Superseded: a session goes to the server of the workspace it belongs to, chosen by a routing agent when there are several, not to every connected server.                                                     | [Session-Routing.md](Session-Routing.md)                          |
| D17      | The name of the central side               | "Hub" everywhere: `ah hub`, `ah hubs`, `[hubs.<name>]`, `--hub`; old `[servers.*]` entries migrated on load.                                                                                                  | FOBS-AREQ16                                                       |

Two decisions about the stale worktree daemon were taken in its issue: the
installed `ah` uses the primary daemon even from a shell that loaded an
agent-harbor dev environment, and a worktree daemon that holds live sessions
falls under the [Live-Upgrades.md](Live-Upgrades.md) policy
([Local-State-Channels.md](Local-State-Channels.md), decisions of
2026-11-04).

## 8. Implementation

What is implemented: the rows marked ✓ in [§3](#3-key-events-each-process-logs),
and the parts of [§4](#4-introspection-and-the-ah-commands-that-read-it)
marked ✓:

- **Daemon** ([direct_upstream.rs](../crates/ah-server/src/direct_upstream.rs)):
  `upstream_session_owed`, `upstream_session_owed_late`,
  `upstream_session_not_owed`, `upstream_session_registered` (WARN without
  the local record), `upstream_session_registration_failed` and
  `upstream_session_upload_failed` once per streak (two separate streaks),
  `upstream_session_upload_recovered`, `upstream_session_reregistering`,
  `upstream_session_already_finalized`, `upstream_session_finalized`,
  `upstream_session_abandoned`, `upstream_session_refused_for_now`,
  `upstream_session_accepted_again`, `upstream_session_upload_stopped`,
  `upstream_session_unauthorized`, `upstream_session_upload_resumed`,
  `upstream_device_name_missing`,
  `upstream_session_outbox_unwritable`, `upstream_session_outbox_unreadable`;
  error text with its whole cause chain. The restart work
  ([recorder.rs](../crates/ah-server/src/recorder.rs),
  [runtime.rs](../crates/ah-cli/src/daemon/runtime.rs)):
  `daemon_startup_session_marked_stale`, `local_session_registered`,
  `recorder_reconnected`, `daemon_restart_session_adopted`,
  `upstream_server_reconnect_failed` (once per streak) and the extended
  `upstream_server_online`; `daemon_started` once the daemon serves
  (`log_daemon_started` in runtime.rs) and `local_session_status_changed` on
  each change the recorder records (`record_session_status` in recorder.rs);
  `upstream_reverse_stream_closed` with its lifetime and reason
  ([direct_upstream.rs](../crates/ah-server/src/direct_upstream.rs)).
- **Hub** ([direct_sessions.rs](../crates/ah-rest-server/src/handlers/direct_sessions.rs)):
  `direct_session_registered`, `direct_session_updated`,
  `direct_session_host_dropped`, `direct_session_registration_refused`,
  `daemon_channel_opened` and `daemon_channel_closed`; a session id that
  could forge a log line is logged as `invalid`. `daemon_channel_replaced` and
  `daemon_channel_request_failed`
  ([daemon_channel.rs](../crates/ah-rest-server/src/daemon_channel.rs)), and
  `recording_append_refused` for each refused append not logged under another
  name ([recording.rs](../crates/ah-rest-server/src/handlers/recording.rs),
  `recording_upload_auth.rs` for the token refusals).
- **Executor gateway and enrollment:** `executor_accepted` and
  `executor_heartbeat_rejected` (once per streak, `HeartbeatRejections`) in
  [access_point.rs](../crates/ah-cli/src/agent/access_point.rs);
  `executor_svid_issued` for an enrollment and for every rotation, renewals
  included ([executor_enrollment.rs](../crates/ah-rest-server/src/handlers/executor_enrollment.rs)
  `log_svid_issued`).
- **Redaction:** `ah_server::server_pool::redact_url` drops an unparseable
  URL's credential and a parseable one's query and fragment;
  `ah_rest_api_contract::redaction::redact_secrets` matches `ahpx_`, `ahps_`
  and `ahct_` tokens, which also masks them in what an external viewer of a
  shared session sees.
- **[FOBS-AREQ4](#fobs-areq4-no-credential-in-a-log-a-status-document-or-a-metric):**
  every record a process writes through `ah_logging` passes
  `redact_secret_tokens` at its writer (`ah_logging::RedactingMakeWriter`, installed
  by `init_with_writer`, which every `ah_logging` entry point uses); the LLM
  proxy, which installs its own subscriber, wraps its writer in the same
  type. So the daemon, the hub and the executor (the `ah` and `ah-rest-server`
  binaries) and the proxy log no token of a recognised shape, whichever call
  site logs it. The status
  documents keep a remote error scrubbed too: `last_error` of an upstream
  server (`ah_server::server_pool`), of an enrollment
  (`EnrollmentRuntimeStatus::record_error`) and of a fleet's registry row
  (`ah_cli::fleet`), and every description `describe_error` and the session
  router's `describe_failure` give of a server's answer.
- **[FOBS-AREQ5](#fobs-areq5-the-hub-knows-which-daemon-records-each-session):**
  `ah_rest_api_contract::DirectSessionDaemon` in every registration, filled
  by `registered_daemon` in [runtime.rs](../crates/ah-cli/src/daemon/runtime.rs);
  logged by the daemon and the hub, stored in the session record, shown as
  `origin` in `GET /api/v1/sessions/{id}` and as `Daemon:` in the session's
  show output ([session_cmd.rs](../crates/ah-cli/src/session_cmd.rs)
  `format_session_origin`).

## Key Integration Tests

- [direct_upstream_m20.rs](../crates/ah-server/tests/direct_upstream_m20.rs):
  the daemon's upstream events against stand-in servers, once per streak,
  recovery, a server added late, a finalize the server answers `404`, the
  daemon named in every registration, and no credential in the log.
- [direct_session_registration_logs.rs](../crates/ah-rest-server/tests/direct_session_registration_logs.rs):
  the hub's registration events against its real state: first registration,
  status and daemon changes, a dropped host, every refusal, a forged id, the
  reverse stream's open and close, the `origin` view, and no credential or
  description in the log.
- The contract's unit tests in
  [direct_sessions.rs](../crates/ah-rest-api-contract/src/direct_sessions.rs):
  the daemon fields' wire names, bounds and instance derivation.
