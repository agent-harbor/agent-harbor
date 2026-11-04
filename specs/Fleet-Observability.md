# Fleet Observability: Key Events, Introspection RPCs and Metrics

<!-- cspell:ignore outbox outboxes SVID SVIDs ahpx ahps ahct QUIC jsonl wchans reregistrations notAfter -->

> **Status:** Draft, awaiting operator approval, except D6, which the operator
> decided on 2026-11-04 ([§7](#d6-the-daemons-version-in-a-registration)). Nothing in
> [§3](#3-key-events-each-process-logs) beyond what
> [Logging-Guidelines.md](Logging-Guidelines.md) already requires, and nothing
> in [§4](#4-introspection-rpcs-and-the-ah-commands-that-read-them) or
> [§5](#5-metrics), is implemented before the operator approves it. Every
> product choice is an open decision in [§7](#7-open-decisions).
>
> Written 2026-11-03 at the operator's direction: "key events should be
> logged, debug RPCs and metrics should be able to peek into the state of
> running processes, so you can diagnose what the issues are."

## 1. Why

On 2026-11-03 tmux showed 41 running `ai --ah-lite` sessions across the
fleet, while `ah session list --server macbook-2012` showed 12 running: about
one per host, 4 with no host, stale running entries on two hosts and empty
task and workspace fields. Nobody could tell from the outside why a host's
daemon had or had not registered a session with the hub. The investigation
of each incident of the previous week
([§2.3](#23-the-past-weeks-incidents)) had the same shape: when a process
fails with an error, the error is usually logged; when it stays silent,
skips work, or falls back, nothing records it, and the investigator guesses,
reads code, or samples `/proc`.

This specification makes three properties hold for the four long-lived
processes of a fleet (the per-user **daemon**, the **hub**, the
**relay and tunnel** layer, and the **LLM proxy**):

1. Every transition an operator must reason about is a **key event** in the
   process's log, with a stable name and fields ([§3](#3-key-events-each-process-logs)).
2. The current state of a running process can be **asked**, without a
   debugger, through the same control socket or REST surface the `ah` CLI
   already uses ([§4](#4-introspection-rpcs-and-the-ah-commands-that-read-them)).
3. Counts and backlogs are **metrics** with bounded labels, rendered from the
   same state documents as the RPCs so the two cannot disagree
   ([§5](#5-metrics)).

It refines [Logging-Guidelines.md](Logging-Guidelines.md) (levels, fields,
redaction) for these processes, and is the local, always-on counterpart of
[OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md),
which exports telemetry to third-party collectors. The upstream behaviour it
observes is specified in [Auto-Daemonization.md](Auto-Daemonization.md)
(AD-AREQ1 to AD-AREQ6) and [Remote-Mode.md](Remote-Mode.md) §3.1.

## 2. Audit (agent-harbor at `2abe089055`, 2026-11-03)

### 2.1 What each process exposes today

| Process                                                             | Log destination                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Key events logged                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | Introspection                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | Metrics                                                                                                                                                                                   |
| ------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Daemon (`ah daemon serve`)                                          | File only. A daemon `ah` spawns on demand is passed `--log-file` for `~/.local/share/agent-harbor/daemon.log` (Linux) or `~/Library/Logs/daemon.log` (macOS); one started by hand or by a service unit writes the shared `agent-harbor.log` every other `ah` command writes (`crates/ah-cli/src/main.rs`). Both contradict Logging-Guidelines.md § "Non-TUI Binaries" (stderr by default). `AH_LOG_FILE` overrides; ignores `AH_HOME` (issue `2026-10-25-the-daemon-log-ignores-the-daemons-isolated-state`); journal sees nothing (issue `2026-11-02-ah-server-sends-every-log-line-to-a-file-so-a-service-managers-journal-sees-none`). Lossy 8192-line queue. No `ah` command shows it. | Pool: server joined/left, online, offline (first failure only; retries at debug). Upstream: re-registration on `404`, upload given up, recording finalized, reverse stream opened. **Not logged:** a registration the hub accepted; every retried registration, upload and finalize failure (debug only); every skip (server offline, device id unresolved, empty pool, session not owed to a server); the registration sent without the daemon's own record of the session; local session registration (debug only); session status changes.                                                                                                                                                                                                           | `ah daemon status [--json]` (PID file only: pid, sockets, uptime; the PID file records the daemon's `version` but the command **does not print it**). `ah servers status [--json]` (`GetServerConnections`: per server state, protocol, `last_seen`, failures, `connects`, `last_error`). `GetRemoteSessions` (per server sync status) has **no CLI**. Per-session upstream state exists only as outbox files `<recordings>/<session>/upstream/<server>.json` (acked, finalized, abandoned, reregistrations; no registered flag, no time, no last error). | None. Pool counters live only in status rows.                                                                                                                                             |
| Hub (`ah server start`)                                             | File only: `~/.local/share/agent-harbor/acp-access-point.log`; journal sees only the port line.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Direct session **first** registration (`ah_audit` `direct_session_registered`, session id only); upload refused for a wrong origin; executor enrolled, disconnected, presence transitions, SVID renewed, connection closed for an inactive SVID; per-request `auth_success`/`auth_failure`. **Not logged:** every re-registration and status change; every registration refusal (missing origin, invalid id, invalid body, both `409` conflicts); most recording-append refusals (wrong token scope, unknown session `404`, framing, post-finalize `409`); the daemon channel's origin, its close and its replacement; `503 origin_unreachable`; SVID issue (debug); a heartbeat failing tenant validation (dropped silently); `ServerError::Database`. | `GET /api/v1/sessions[/{id}]` (`ah session list/show --server`): status, host, agent, description. `DirectSessionRecord.origin_device_id`, `registered_at` and `updated_at` are **not exposed**; for database-backed sessions `updatedAt` is `ended_at` or `started_at` (`crates/ah-rest-server/src/models.rs`), not when the hub last heard. `GET /api/v1/executors`: `health` is the constant `"healthy"`. No listing of daemon channels. `/healthz`, `/readyz`, `/version`.                                                                            | None.                                                                                                                                                                                     |
| Relay and tunnel                                                    | Each process's own file.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Executor QUIC link: attempt (names `remote_server`, not the address dialed), up, refused SVID, closed, back-off with `last_error`. Hub gateway: executor accepted (debug), tunnel open, close, reject. Command relay, remote session: connection lifecycle. Live recorder relay: watchdog warn "missed its heartbeat". **Not logged:** a QUIC handshake that never answers (bounded only by the 6-hour idle timeout).                                                                                                                                                                                                                                                                                                                                   | `ah enroll status` (state, `last_error`; `auto` rows always "daemon offline", issue `2026-11-02-ah-enroll-status-reports-every-automatic-enrollment-as-daemon-offline`; no SVID expiry, no dialed address). `ah executor list`. Nothing lists command-relay, session-tunnel or remote-session connections.                                                                                                                                                                                                                                                | None.                                                                                                                                                                                     |
| LLM proxy (`llm-api-proxy proxy`, `serve-remote`, per-launch relay) | Own stdout/journal (`agent-harbor-llm-proxy`), or the agent's terminal for a per-launch relay, plus `<launch>/relay-tunnels.jsonl`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | Routing decisions, credential health, `serve-remote` refusals (peer and static reason; no device or token digest), capture sessions, every relay `CONNECT` refusal. **Not logged:** an info-level per-request completion (status, latency); the client-facing status of a failed request (answered `200`, issue `2026-11-02-llm-api-proxy-proxy-answers-a-failed-request-with-http-200`); `ah-active-proxy` has no tracing at all.                                                                                                                                                                                                                                                                                                                      | `GET /status` and `/.well-known/agent-harbor/status` (off unless `--admin-auth`). No `ah` command reads them. No list of open tunnels.                                                                                                                                                                                                                                                                                                                                                                                                                    | Prometheus `/metrics` from `MetricsSnapshot` (requests by outcome, durations, waits, tokens, backends); no provider, host, status or refusal-code labels. `metrics::export()` is a no-op. |

Redaction today: no log macro in the four processes records a header,
`Authorization`, or a token value; credentials are identified only by
digest. Nothing scans for `ahpx_`/`ahps_` tokens, and error strings a server
echoes back are logged as received (for example `upstream server offline`
logs the server's raw error text, which `ah servers status` also shows as
`last_error`). `ah_server::server_pool::redact_url` returned the credential
part of an unparseable URL instead of dropping it, which contradicts its own
documentation and Logging-Guidelines.md § Field Naming (`url`: redact
credentials); fixed together with the logging below
([§8](#8-landed-before-approval)).

### 2.2 The fleet's questions, answered today or not

| Question                                                                                                              | Answered today by                                                                                                                                                                                                                                                                                                                | Gap                                                                                                                                                                                                                                                                                                                |
| --------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Which sessions does this daemon know?                                                                                 | `ah session list` on the host.                                                                                                                                                                                                                                                                                                   | —                                                                                                                                                                                                                                                                                                                  |
| Which did it register with the hub, when, with what host, task and workspace?                                         | Nothing. The outbox file says how many records the hub acknowledged, not whether or when it accepted the registration or what it was told. After [§8](#8-landed-before-approval): `grep upstream_session_registered ~/.local/share/agent-harbor/daemon.log`.                                                                     | An RPC listing each session's state per server ([§4.1](#41-daemon)). The registration's identity is by design host, agent, version, model and description, never workspace or prompt (AD-AREQ6).                                                                                                                   |
| Why did registration fail or get skipped?                                                                             | Connection-level only: `ah servers status` (`last_error`). Session-level failures are debug lines; skips are silent. After [§8](#8-landed-before-approval): WARN `upstream_session_registration_failed`, `upstream_session_not_owed`, `upstream_session_abandoned`; INFO `upstream_session_owed` with "no server is configured". | Same RPC, with `last_error`, the skip reason, and `last_attempt_at` per session and server: one session's retried upload ends the worker's pass, so the sessions after it are not attempted at all and log nothing (issue `2026-10-31-one-sessions-retried-upload-holds-back-every-later-session-to-that-server`). |
| What does the hub believe about each session, and when did it last hear from it?                                      | `ah session show <id> --server <hub> --json`: status, host, agent, version, description. After [§8](#8-landed-before-approval): the hub log's `direct_session_registered`, `direct_session_updated`, `direct_session_host_dropped`.                                                                                              | The origin device id, first and last registration time, last upload time and acknowledged sequence, and whether the origin's reverse stream is connected ([§4.2](#42-hub)).                                                                                                                                        |
| Which relay and tunnel connections are up, and their last error?                                                      | Daemon to hub: `ah servers status --json`. Executor to hub: `ah enroll status` for `system` rows only. LLM relay: the launch's `relay-tunnels.jsonl`.                                                                                                                                                                            | The daemon's reverse stream state; executor connections from the hub's side with last heartbeat; the dialed address and in-flight handshake; command-relay and session tunnels; hub's list of daemon channels.                                                                                                     |
| What is a session waiting on right now?                                                                               | `ah session show <id>`: `Input: awaiting input`, with its signal.                                                                                                                                                                                                                                                                | Waiting on the LLM proxy (credential rotation, rate limit), on a stalled relay, or on a tool command; [Agent-Session-Supervision.md](Agent-Session-Supervision.md) §10's "blocking reason" is planned, not exposed.                                                                                                |
| Which sessions did a daemon restart's startup reconciliation mark stopped, and why?                                   | A count only (`runtime.rs` "marked stale persisted running sessions", `recorder.rs` "marked stale non-terminal recording sessions"); issue `2026-10-31-a-daemon-restart-marks-a-running-interactive-session-stopped`.                                                                                                            | One event per session with the pass and the reason ([§3.2](#32-daemon)).                                                                                                                                                                                                                                           |
| Did a running session's recorder reconnect to a restarted daemon, and was it adopted (events opened, outbox created)? | Only "recorder control link established" at launch.                                                                                                                                                                                                                                                                              | `local_session_registered` with `reconnect=true` and `recorder_reconnected`, then `upstream_session_owed` at adoption.                                                                                                                                                                                             |
| Is the daemon still failing to reach a server it marked offline hours ago?                                            | `ah servers status` (`consecutive_failures`); after the first WARN every retry is DEBUG (192 silent failures observed; issue `2026-11-03-a-macos-daemon-loses-its-hub-with-no-route-to-host-while-the-host-reaches-it`).                                                                                                         | A periodic WARN while offline, and `ah_daemon_upstream_offline_seconds` ([§5](#5-metrics)).                                                                                                                                                                                                                        |
| Which binary is this daemon or recorder, and who spawned it?                                                          | Nothing; recorders keep their launch binary, and repeated `ah daemon serve` spawns failing a migration check do not name their parent.                                                                                                                                                                                           | `version`, `commit`, `exe` and `parent_pid` in `daemon_started`; the registration carries the daemon's version ([decision D6](#d6-the-daemons-version-in-a-registration)).                                                                                                                                         |
| The 41 vs 12 comparison                                                                                               | Not answerable from either side; the investigation required SSH to every host and reading outbox files and timestamps.                                                                                                                                                                                                           | The daemon RPC on each host, the hub's per-origin view, and the daemon's version in each registration ([decision D6](#d6-the-daemons-version-in-a-registration)) together answer it in one command per side.                                                                                                       |

### 2.3 The past week's incidents

| Incident                                                                                                                                                                                                                                                                                                                                                            | What the investigator had to use                                                                       | What would have answered it directly                                                                                                                                                                                           |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| A sandboxed agent cannot tunnel through the LLM proxy (`ERR_PROXY_TUNNEL`, resolved: a deploy lag)                                                                                                                                                                                                                                                                  | A/B runs with and without the sandbox, three hypotheses, a red-herring daemon line, then git ancestry. | The per-launch `relay-tunnels.jsonl` refusal (exists since Q104); the running build's commit in `ah daemon status` and in the relay's first log line ([§3.1](#31-common-rules)); a refusal counter by code ([§5](#5-metrics)). |
| An executor dialing an unreachable fleet URL hangs for six hours                                                                                                                                                                                                                                                                                                    | `daemon.log` silence, `ping`, `ssh`, reading infra configuration and code.                             | `executor_connect_attempt` naming the dialed address, `executor_handshake_timed_out`, and `ah enroll status` showing state `connecting`, address, attempt count and time since the attempt began.                              |
| `--unless-enrolled` treats an expired SVID as a live identity                                                                                                                                                                                                                                                                                                       | Code reading.                                                                                          | The SVID's expiry and `expired` in `ah enroll status`; `enrollment_identity_expired` at install.                                                                                                                               |
| The stale relay: a live recorder stops forwarding output and input while its agent keeps working (closed by `2abe089055`)                                                                                                                                                                                                                                           | `/proc` wchans sampled over 5 s, socket queues, a disproved deadlock guess, decoding `recording.ahr`.  | The stall heartbeat and held or refused input counts (now in the footer) as structured events and in an RPC ([§4.3](#43-relay-and-tunnel)).                                                                                    |
| A daemon restart marks running sessions stopped and finalizes them on the hub (issue `2026-10-31-a-daemon-restart-marks-a-running-interactive-session-stopped`)                                                                                                                                                                                                     | Outbox files, file timestamps and count-only log lines on each host over SSH.                          | `daemon_startup_session_marked_stale` per session; `local_session_registered` on adoption; `GetUpstreamSessions`.                                                                                                              |
| Watching a direct session through the hub gets `503` (issue `2026-11-02-direct-sessions-reach-hub-m20-watching-through-the-hub-gets-503`)                                                                                                                                                                                                                           | The test's `503` answer and code reading.                                                              | `daemon_channel_request_failed` with its reason, and `channelConnected` in the session's `origin`.                                                                                                                             |
| Silent skips and loops in background work (issues `2026-10-30-daemon-background-sync-never-starts-for-a-self-hosted-api-key-server`, `2026-10-31-a-daemon-whose-sync-server-names-itself-relays-its-account-limits-reads-to-itself-until-the-hub-timeout`, `2026-10-31-remote-mode-connect-retry-misses-credential-refresh-hanging-connects-and-recorded-launches`) | Code reading.                                                                                          | The same rule as [§3.1](#31-common-rules) applied there: a skipped start is an INFO naming why, a relay names its target, a retry streak warns once. Their events are left to the owning specs.                                |
| The hub's direct sessions without a host (issue `2026-11-03-a-direct-session-registered-without-a-host-stays-unidentifiable-for-its-whole-life`)                                                                                                                                                                                                                    | Counting `--json` records by hand; the older-daemon explanation is inferred from timing.               | `upstream_session_registered … local_record=false host=not reported` on the host, `direct_session_host_dropped` on the hub, and the daemon version in the registration.                                                        |
| Sessions launched from an agent-harbor dev shell are recorded by a worktree daemon (`agent-harbor-<hash>`) on an old build that pin rollouts never replace, so the hub gets them without a host (issue `2026-11-04-a-session-launched-inside-an-agent-harbor-dev-shell-is-recorded-by-a-stale-worktree-daemon`)                                                     | `/proc/<pid>/environ` of each daemon and `find` over every data directory on the host.                 | `daemon_started` with `isolated` on the host; from the hub, the daemon build and instance in the registration ([D6](#d6-the-daemons-version-in-a-registration)).                                                               |

## 3. Key events each process logs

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
  already name a session this way, and approval amends the field list),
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
  `Cookie` header, or any value starting `ahpx_` or `ahps_`; a session's
  description, prompt or working directory (the hub never receives the last
  two, and the operator's description is free text that may hold anything).
  A credential is identified only by its digest prefix, and only where a
  refusal must name which one. Error text a remote server sent is logged only
  after `ah_rest_api_contract::redaction::redact_secrets`
  ([decision D8](#d8-scrubbing-error-text-from-other-servers) settles how
  widely). Tests check this ([§6](#6-tests)).

### 3.2 Daemon

| Event                                        | Level                                                       | Fields                                                                                                                                                                                                                                      | When                                                                                                                                                                                                                                                                                                                           |
| -------------------------------------------- | ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `daemon_started`                             | INFO                                                        | `version`, `commit`, `exe`, `pid`, `parent_pid`, `log_file`, `isolated`                                                                                                                                                                     | Once, after startup.                                                                                                                                                                                                                                                                                                           |
| `daemon_startup_session_marked_stale`        | INFO                                                        | `session_id`, `pass` (`persisted_rows`, `recordings`), `reason`                                                                                                                                                                             | Each session the startup reconciliation stops (until b3f0262e33 a count only). ✓                                                                                                                                                                                                                                               |
| `local_session_registered`                   | INFO                                                        | `session_id`, `kind`, `reconnect` (a recorder reconnecting to a restarted daemon; "connected before" is tracked per connection kind, so a control link's registration does not make the event producer's a reconnection), `previous_daemon` | A recorder registers a session (until b3f0262e33 a debug line). ✓                                                                                                                                                                                                                                                              |
| `recorder_reconnected`                       | INFO                                                        | `session_id`, `kind`, `reconnect`, `previous_daemon`                                                                                                                                                                                        | A running session's recorder reconnects to a restarted daemon and is adopted; logged in place of `local_session_registered` for that registration. ✓                                                                                                                                                                           |
| `daemon_restart_session_adopted`             | INFO                                                        | `session_id`, `stopped_ms_ago` (milliseconds since the startup reconciliation stopped it)                                                                                                                                                   | A returning recorder makes a session the startup reconciliation stopped run again. ✓                                                                                                                                                                                                                                           |
| `upstream_server_reconnect_failed`           | WARN once per streak (a repeat while offline waits for D15) | `server`, `failures`, `failure`, `error` (redacted)                                                                                                                                                                                         | A reconnect fails (DEBUG on repeats). ✓                                                                                                                                                                                                                                                                                        |
| `upstream_server_online`                     | INFO                                                        | `server`, `protocol`, `stream`, `recovered`, `outage_ms`, `failures`                                                                                                                                                                        | A server comes online. ✓                                                                                                                                                                                                                                                                                                       |
| `local_session_status_changed`               | INFO                                                        | `session_id`, `status`, `previous_status`                                                                                                                                                                                                   | A session's status changes.                                                                                                                                                                                                                                                                                                    |
| `upstream_device_name_missing`               | WARN                                                        | `reason` (`unset`, `invalid`)                                                                                                                                                                                                               | Once at start, when every registration will lack a host. ✓                                                                                                                                                                                                                                                                     |
| `upstream_session_owed`                      | INFO                                                        | `session_id`, `servers` (comma-separated; empty when no server is configured)                                                                                                                                                               | A session starts. ✓ [§8](#8-landed-before-approval)                                                                                                                                                                                                                                                                            |
| `upstream_session_owed_late`                 | INFO                                                        | `session_id`, `server`                                                                                                                                                                                                                      | A live session has no outbox for a server (the server joined later, or it could not be written at session start): the worker creates it on every pass, online or not (if it cannot, `upstream_session_outbox_unwritable`). Once per session and server. ✓                                                                      |
| `upstream_session_not_owed`                  | WARN                                                        | `session_id`, `server`                                                                                                                                                                                                                      | A server has no outbox for an ended session (it joined later). Once per session and server. ✓ An outbox that exists and cannot be read is `upstream_session_outbox_unreadable`; one that cannot be written at session start is `upstream_session_outbox_unwritable`, and that server is left out of `upstream_session_owed`. ✓ |
| `upstream_session_registered`                | INFO; WARN when `local_record=false`                        | `session_id`, `server`, `status`, `ended`, `host`, `agent`, `agent_version`, `daemon_version`, `daemon_commit`, `daemon_instance`, `local_record`, `recovered`                                                                              | The hub accepted a registration (first on a connection, or after the status or identity changed). ✓                                                                                                                                                                                                                            |
| `upstream_session_registration_failed`       | WARN once per streak                                        | `session_id`, `server`, `acked`, `error`                                                                                                                                                                                                    | A registration is retried. ✓                                                                                                                                                                                                                                                                                                   |
| `upstream_session_upload_failed`             | WARN once per streak                                        | `session_id`, `server`, `acked`, `error`                                                                                                                                                                                                    | An append or finalize is retried. ✓                                                                                                                                                                                                                                                                                            |
| `upstream_session_upload_recovered`          | INFO                                                        | `session_id`, `server`, `acked`                                                                                                                                                                                                             | The append that ends a failure streak. ✓                                                                                                                                                                                                                                                                                       |
| `upstream_session_reregistering`             | INFO                                                        | `session_id`, `server`, `reregistrations`                                                                                                                                                                                                   | The hub answered that it does not know the session (an append or a finalize): it is registered again and every record resent, at most `max_reregistrations` times for the session, after which `upstream_session_abandoned`. ✓                                                                                                 |
| `upstream_session_already_finalized`         | INFO                                                        | `session_id`, `server`                                                                                                                                                                                                                      | The hub answered `409` to an append. ✓                                                                                                                                                                                                                                                                                         |
| `upstream_session_finalized`                 | INFO                                                        | `session_id`, `server`, `records`                                                                                                                                                                                                           | The recording is complete on the hub. ✓                                                                                                                                                                                                                                                                                        |
| `upstream_session_abandoned`                 | WARN                                                        | `session_id`, `server`, `reason`                                                                                                                                                                                                            | A refusal ends the session's upload. ✓                                                                                                                                                                                                                                                                                         |
| `upstream_reverse_stream_opened` / `_closed` | INFO                                                        | `server`, `lived_ms`, `reason` (`eof`, `error`, `idle_timeout`)                                                                                                                                                                             | The reverse stream opens, or closes after being healthy (a quick close is DEBUG until it becomes a streak).                                                                                                                                                                                                                    |
| `upstream_server_offline`                    | WARN                                                        | as today, with `error` through `redact_secrets` ([decision D8](#d8-scrubbing-error-text-from-other-servers))                                                                                                                                | The first failure.                                                                                                                                                                                                                                                                                                             |

The rows of §2.2 on startup reconciliation, recorder adoption and a server still offline (`daemon_startup_session_marked_stale`,
`local_session_registered`, `recorder_reconnected`,
`upstream_server_reconnect_failed`, `upstream_server_online`) were landed
as missing logging by the session that owns the restart and registration
issues, under the same conventions (`b3f0262e33`), and
`daemon_restart_session_adopted` with its restart fix (`bfac0ed935`).

### 3.3 Hub

| Event                                 | Level                                                                | Fields                                                                                                                                                                                                                                                                                                           | When                                                                                                                                                                                                            |
| ------------------------------------- | -------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `direct_session_registered`           | INFO                                                                 | `session_id`, `origin_device_id`, `host`, `agent`, `status`, `daemon_version`, `daemon_commit`, `daemon_instance`                                                                                                                                                                                                | First registration. ✓                                                                                                                                                                                           |
| `direct_session_updated`              | INFO when the status, host, agent or daemon changed; DEBUG otherwise | `session_id`, `origin_device_id`, `status`, `previous_status`, `host`, `previous_host`, `agent`, `previous_agent`, `daemon_version`, `previous_daemon_version`, `daemon_commit`, `previous_daemon_commit`, `daemon_instance`, `previous_daemon_instance`                                                         | A re-registration. ✓                                                                                                                                                                                            |
| `direct_session_host_dropped`         | WARN                                                                 | `session_id`, `origin_device_id`, `previous_host`                                                                                                                                                                                                                                                                | A re-registration names no host where an earlier one did. ✓                                                                                                                                                     |
| `direct_session_registration_refused` | WARN                                                                 | `session_id` (when it is a safe id), `origin_device_id` (when valid), `reason` (`missing_origin`, `invalid_session_id`, `invalid_registration`, `origin_mismatch`, `not_a_direct_session`), `registered_origin` (for `origin_mismatch`), `detail` (for `invalid_registration`: the rule broken, never the value) | Every refusal the handler makes. ✓ A body that is not JSON is refused by the extractor before the handler runs, and a multi-tenant hub answers `404` as for any route it does not serve; neither is logged yet. |
| `daemon_channel_opened` / `_closed`   | INFO                                                                 | `origin_device_id`, `generation` (a newer stream of the origin has a larger one, so a replaced stream is told from a disconnect), `lived_ms` (close)                                                                                                                                                             | A daemon's reverse stream opens, or ends. ✓                                                                                                                                                                     |
| `daemon_channel_replaced`             | INFO                                                                 | `origin_device_id`                                                                                                                                                                                                                                                                                               | A newer stream of one origin replaces the older.                                                                                                                                                                |
| `daemon_channel_request_failed`       | WARN                                                                 | `origin_device_id`, `session_id`, `reason` (`origin_unreachable`, `no_answer`, `malformed_answer`)                                                                                                                                                                                                               | A relayed request is answered `503`.                                                                                                                                                                            |
| `recording_append_refused`            | WARN                                                                 | `session_id`, `status`, `reason` (`token_scope`, `token_session`, `unknown_session`, `framing`, `finalized`, `stale_generation`, `not_configured`)                                                                                                                                                               | Every refused append not already logged; the existing `direct_session_upload_refused` (wrong origin) and `recording_upload_refused` (not placed on the token's executor) keep their names.                      |
| `executor_accepted`                   | INFO                                                                 | `executor_id`, `remote`                                                                                                                                                                                                                                                                                          | The gateway accepts an executor connection (today debug).                                                                                                                                                       |
| `executor_heartbeat_rejected`         | WARN                                                                 | `executor_id`, `reason`                                                                                                                                                                                                                                                                                          | A heartbeat fails validation (today dropped silently).                                                                                                                                                          |
| `executor_svid_issued`                | INFO                                                                 | `executor_id`, `not_after`                                                                                                                                                                                                                                                                                       | An SVID is issued (today debug).                                                                                                                                                                                |

### 3.4 Relay and tunnel

| Event                               | Level                                              | Fields                                                    | When                                                                                                 |
| ----------------------------------- | -------------------------------------------------- | --------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| `executor_connect_attempt`          | INFO on the first attempt of a streak, DEBUG after | `enrollment`, `dialed_address`, `attempt`                 | The executor dials the hub (fixes the field naming `remote_server` instead of the address dialed).   |
| `executor_handshake_timed_out`      | WARN                                               | `enrollment`, `dialed_address`, `timeout_ms`              | A QUIC handshake gets no answer within a bounded time ([decision D9](#d9-a-bounded-quic-handshake)). |
| `enrollment_identity_expired`       | WARN                                               | `enrollment`, `not_after`                                 | An install or reconnect finds the SVID expired.                                                      |
| `live_relay_stalled` / `_resumed`   | WARN / INFO                                        | `session_id`, `stalled_ms`, `input_held`, `input_refused` | The live recorder misses its heartbeat, and recovers.                                                |
| `session_tunnel_opened` / `_closed` | INFO                                               | `session_id`, `peer`, `reason`                            | A cross-machine session tunnel.                                                                      |

### 3.5 LLM proxy

| Event                         | Level                                                                  | Fields                                                                                                                           | When                                                                                                              |
| ----------------------------- | ---------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `llm_proxy_started`           | INFO                                                                   | `version`, `commit`, `listen`, `mode`, `admin_enabled`                                                                           | Start; WARN `llm_proxy_exposed` when it listens beyond loopback with a provider key and no client authentication. |
| `llm_proxy_request_completed` | DEBUG or INFO ([decision D5](#d5-a-per-request-llm-proxy-log-at-info)) | `request_id`, `provider`, `model`, `client_status`, `upstream_status`, `duration_ms`, `wait_ms`                                  | Every request.                                                                                                    |
| `llm_proxy_upstream_failed`   | WARN                                                                   | `request_id`, `provider`, `upstream_status`, `client_status`, `error`                                                            | An upstream failure, with the status the client was given.                                                        |
| `llm_proxy_request_refused`   | WARN                                                                   | `peer`, `reason`, and `device_id` when the credential resolved to one ([decision D13](#d13-naming-the-refused-llm-proxy-client)) | An unauthenticated or unauthorized client.                                                                        |
| `llm_proxy_fell_through`      | WARN                                                                   | `model`, `provider`                                                                                                              | A local-model request is routed to a cloud provider.                                                              |
| device relay refusals         | WARN                                                                   | as today (`relay_log.rs`)                                                                                                        | Unchanged.                                                                                                        |

## 4. Introspection RPCs and the `ah` commands that read them

All read-only, all returning a document whose `--json` form is the RPC's
answer unchanged, all credential-free. The daemon's are control-socket RPCs
alongside `GetServerConnections`; the hub's are REST routes whose
authentication [decision D2](#d2-where-hub-introspection-lives) settles.
Command names below are the recommended options of
[decision D1](#d1-where-daemon-introspection-lives) and D2, under one rule
for the `ah servers` group: without `--server` a command shows this
machine's daemon's view; with `--server <name>` it asks that server.
(`ah servers proxy` differs: without `--server` it asks the server `ah login`
resolves. Whether it is brought under the rule is part of D1.)

### 4.1 Daemon

- **`GetUpstreamSessions`**, read by `ah servers sessions [<name>] [--session <id>] [--json]` (`<name>` filters by catalog entry). One row
  per session and server: `session_id`, `server`, `owed` (and
  `not_owed_reason`), `registered` (with `registered_at` and the identity
  last accepted: status, host present, agent, version), `acked` and
  `local_records`, `finalized`, `abandoned`, `reregistrations`,
  `last_attempt_at`, `failing_since`, `last_error`. Answers "which sessions
  did this daemon register, and why not".
- **`GetServerConnections`** (exists), extended with the reverse stream
  (`open`, `opened_at`, `last_close_reason`), `owed_sessions`,
  `failing_sessions`, and the lifecycle sync status `GetRemoteSessions`
  already computes (`live`, `cursor`, `full_resyncs`, `last_error`); read by
  `ah servers status` (exists).
- **`ah daemon status`** (exists) gains `version`, `commit` and `log_file`.
- **`GetRecentEvents`**, read by `ah daemon events [--session <id>] [--since <dur>] [--json]`: the key events of [§3.2](#32-daemon) kept in a
  bounded in-memory ring (the last 1000), so an agent can ask "what happened
  to this session's upload" without the log file ([decision D7](#d7-a-recent-events-ring)).

### 4.2 Hub

- **`GET /api/v1/sessions/{id}`** gains, for a direct session, an `origin`
  object: `deviceId`, `registeredAt`, `lastRegisteredAt`, `lastUploadAt`,
  `acknowledgedSeq`, `channelConnected`, `daemonVersion`, `daemonCommit` and
  `daemonInstance`
  ([decisions D6](#d6-the-daemons-version-in-a-registration) and
  [D11](#d11-what-the-hub-records-of-an-origin-and-what-last-heard-means)).
  The three daemon fields are decided (D6) and implemented: `origin` exists
  with them alone until D11 settles the rest. `ah session show --server
<hub>` prints them as a `Daemon:` line; its `Origin:` and `Last heard:`
  lines wait for D11 too.
  (That it omits the `Host:` line instead of printing `not reported` is an
  existing AD-AREQ6 defect, recorded in issue
  `2026-11-03-a-direct-session-registered-without-a-host-stays-unidentifiable-for-its-whole-life`.)
- **`GET /api/v1/direct-origins`**, read by `ah servers origins --server
<hub> [--json]`: each origin that registered a session, with `deviceId`,
  `channelConnected`, `channelOpenedAt`, `requestsServed`, `lastRequestAt`,
  and the number of direct sessions it registered and how many are running.
  Served by single-user hubs only, as the daemon channel is.
- **`GET /api/v1/executors`** reports the presence state, `lastHeartbeatAt`
  and `connectedAt` the hub holds, in place of the constant `"healthy"`
  ([decision D12](#d12-what-executor-health-means)).

### 4.3 Relay and tunnel

- `ah enroll status` reports, per enrollment, `dialed_address`,
  `connecting_since`, `attempt`, and the SVID's `not_after` and `expired`;
  `auto` rows are answered by the daemon that owns them.
- The live recorder's watchdog state (stall, input held and refused) is part
  of the session's state in `ah session show --json` as `relay` (a new
  field, [decision D11](#d11-what-the-hub-records-of-an-origin-and-what-last-heard-means)
  lists it with the other new state).

### 4.4 LLM proxy

- The proxy's existing `/status` document gains `recent_refusals` (code,
  count, last time) and `open_tunnels` (a count, never broken down by
  target host, which would disclose what sites agents visit). Which `ah`
  command reads it is [decision D14](#d14-reading-the-llm-proxys-state);
  `ah servers proxy status` today prints the proxy CA report the hub vouches
  for, not the proxy's `/status`.

## 5. Metrics

Prometheus text exposition, with names, units and `_total` suffixes per
<https://prometheus.io/docs/practices/naming/>, rendered from the
status documents of [§4](#4-introspection-rpcs-and-the-ah-commands-that-read-them)
as [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md) § Observability does, so a
metric and its RPC cannot disagree. **No label carries a session id, a host
name of another machine, or any free text**; per-session state is the RPC's.
`server` is the catalog name (bounded by the catalog), `reason` and
`outcome` are the closed sets of [§3](#3-key-events-each-process-logs).

| Metric                                         | Type        | Labels                                                                                                                                         | Process                                                |
| ---------------------------------------------- | ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| `ah_build_info`                                | gauge (1)   | `version`, `commit`, `process`                                                                                                                 | all                                                    |
| `ah_log_records_dropped_total`                 | counter     | `process`                                                                                                                                      | all                                                    |
| `ah_daemon_sessions`                           | gauge       | `state` (`live`, `ended`)                                                                                                                      | daemon                                                 |
| `ah_daemon_upstream_sessions`                  | gauge       | `server`, `state` (`owed`, `registered`, `failing`, `finalized`, `abandoned`, `not_owed`)                                                      | daemon                                                 |
| `ah_daemon_upstream_registrations_total`       | counter     | `server`, `outcome` (`accepted`, `failed`, `refused`)                                                                                          | daemon                                                 |
| `ah_daemon_upstream_records_uploaded_total`    | counter     | `server`                                                                                                                                       | daemon                                                 |
| `ah_daemon_upstream_records_owed`              | gauge       | `server`                                                                                                                                       | daemon                                                 |
| `ah_daemon_upstream_connection_up`             | gauge (0/1) | `server`, `stream` (`pool`, `reverse`)                                                                                                         | daemon                                                 |
| `ah_daemon_upstream_connects_total`            | counter     | `server`                                                                                                                                       | daemon                                                 |
| `ah_daemon_upstream_offline_seconds`           | gauge       | `server`                                                                                                                                       | daemon                                                 |
| `ah_hub_direct_sessions`                       | gauge       | `status`                                                                                                                                       | hub                                                    |
| `ah_hub_direct_registrations_total`            | counter     | `outcome`, `reason`                                                                                                                            | hub                                                    |
| `ah_hub_recording_appends_total`               | counter     | `outcome`, `reason`                                                                                                                            | hub                                                    |
| `ah_hub_daemon_channels`                       | gauge       | —                                                                                                                                              | hub                                                    |
| `ah_hub_executors`                             | gauge       | `presence`                                                                                                                                     | hub                                                    |
| `ah_hub_executor_connections_total`            | counter     | `outcome`, `reason`                                                                                                                            | hub                                                    |
| `ah_executor_svid_not_after_timestamp_seconds` | gauge       | `enrollment`                                                                                                                                   | executor (the expired-SVID incident was executor-side) |
| `ah_executor_handshakes_in_flight`             | gauge       | `enrollment`                                                                                                                                   | executor                                               |
| `ah_executor_connect_attempts_total`           | counter     | `enrollment`, `outcome`                                                                                                                        | executor                                               |
| `ah_llm_proxy_refusals_total`                  | counter     | `code`                                                                                                                                         | LLM proxy                                              |
| `ah_llm_proxy_relay_tunnels_total`             | counter     | `outcome`, `code`                                                                                                                              | LLM proxy                                              |
| `ah_llm_proxy_fallthrough_total`               | counter     | `provider`                                                                                                                                     | LLM proxy                                              |
| `ah_llm_proxy_requests_total` (exists)         | counter     | `outcome`, plus `provider` and `client_status_class` if [decision D14](#d14-reading-the-llm-proxys-state) amends Remote-LLM-Proxy.md § Metrics | LLM proxy                                              |

**Reading them** ([decision D3](#d3-how-metrics-are-read)):
`ah daemon metrics` prints the daemon's exposition from the control socket;
`ah servers metrics --server <hub>` prints the hub's from
`GET /api/v1/observability/metrics` (not `/api/v1/metrics`, whose
`/tokens` child is the tray feed), under the authentication D2 settles. Export to a collector is
[OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md)'s.

## 6. Tests

Each event, RPC and metric ships with a test that drives the real process
boundary it describes, captures the log to its own file, and asserts on it
(the pattern of `crates/ah-server/tests/direct_upstream_m20.rs`):

- **Events.** For each row of [§3](#3-key-events-each-process-logs): the
  transition happens once and the event is logged once, at its level, with
  its fields; a retried failure logs one WARN per streak, not one per retry;
  an unchanged re-registration is not logged at INFO.
- **No credentials.** For each process: a canary `ahpx_…` API key in the
  catalog, a canary `Authorization: Bearer ahpx_…` header, a canary `ahps_…`
  in a session description, and a canary token in a remote server's error
  body never appear in the captured log, the new RPC fields of
  [§4](#4-introspection-rpcs-and-the-ah-commands-that-read-them) or the
  metrics. (The description itself is served by `GET /api/v1/sessions/{id}`
  by design, AD-AREQ6; the canary checks what this spec adds.)
- **RPC agreement.** The RPC answer and the metric rendered from it agree for
  each state of a session's upload (owed, registered, failing, finalized,
  abandoned, not owed).
- **The fleet question.** An integration test with a real hub and two host
  daemons, one of them a server added after a session started: `ah servers sessions` on each host and the hub's `origin` view together name every
  session, which ones the hub has, and why the others are missing.
- **Cardinality.** No metric label value is a session id or free text
  (checked over the exposition of a daemon with 50 sessions).

## 7. Open decisions

### D1. Where daemon introspection lives

- (a) Under `ah servers …` (`ah servers sessions`, `ah servers status`):
  upstream state is per server, and `ah servers status` already reads the
  pool. **Recommended.**
- (b) Under `ah daemon …` (`ah daemon upstream`): groups everything the
  daemon knows; but `ah daemon` and `ah server` naming is itself unresolved
  (issue `2026-11-02-resident-mode-commands-exist-as-ah-daemon-and-ah-server-but-specs-name-only-ah-server`).
- (c) As columns of `ah session list --upstream`: one familiar command, but
  one row per session cannot show several servers.

### D2. Where hub introspection lives

- (a) Extend the existing session and executor resources (`origin` on
  `Session`, real presence on `Executor`) and add `GET /api/v1/direct-origins` read by `ah servers origins --server <hub>`,
  under the same authentication as `GET /api/v1/sessions`: whoever can read
  the sessions can read where they come from. **Recommended.**
- (b) One admin route `GET /api/v1/admin/introspection/{topic}` gated by an
  operator credential (a role the hub does not define yet), read by
  `ah servers inspect <hub> <topic>`.

Either way the origin device id becomes visible to callers who can read the
session: it is a 128-bit identifier that groups sessions by machine without
naming it (issue
`2026-11-03-a-direct-session-registered-without-a-host-stays-unidentifiable-for-its-whole-life`).
AD-AREQ6 lists what the hub's record of a session carries (device name,
agent with version and model, description); showing the device id amends
that operator decision. Recommended: show it.

### D3. How metrics are read

- (a) Control socket for the daemon (`ah daemon metrics`), an authenticated
  REST route for the hub; no new listener. **Recommended.**
- (b) A loopback `/metrics` HTTP listener on each process for a local
  Prometheus to scrape.
- (c) No local metrics; OTLP export only.

### D4. Where logs go

Logging-Guidelines.md § "Non-TUI Binaries" already requires a daemon to log
to stderr unless given `--log-file`/`--log-dir`; today's file-only logging
is an existing defect (issue
`2026-11-02-ah-server-sends-every-log-line-to-a-file-so-a-service-managers-journal-sees-none`),
not an option. The decision is what serves the on-demand daemon, whose
stderr no one reads:

- (a) Comply for every daemon started by a service manager or by hand
  (stderr, so the journal sees it); keep the spawner's `--log-file` for the
  on-demand daemon; add `ah daemon logs [--follow] [--since]`, which reads
  whichever applies, and print the path in `ah daemon status`.
  **Recommended.**
- (b) Comply only; no `ah daemon logs`.

### D5. A per-request LLM proxy log at INFO

- (a) DEBUG by default; the metrics and the refusal and failure WARNs carry
  the operator's signal. **Recommended.**
- (b) INFO: every request in the journal, at the cost of volume.

### D6. The daemon's version in a registration

**Decided by the operator, 2026-11-04: (a) and (i).** Implemented; see
[§8](#8-landed-before-approval).

- (a) A registration carries the daemon's `version` and `commit`; the hub
  shows them in `origin`. Settles "is this host on an older daemon" from the
  hub. A version is not a secret. This amends AD-AREQ6, whose operator
  decision lists what the hub's record carries. **Chosen.**
- (b) No: the hub learns only what AD-AREQ6 lists today.

The second question: does a registration also say **which daemon** on the
host sent it? A shell that has loaded an agent-harbor dev environment gives
the installed `ah` its own worktree-suffixed daemon (`agent-harbor-<hash>`).
That daemon keeps its own data directory and outlives every pin rollout,
which replaces only the primary daemon. The hub then receives a session with
only what that old build sends. Nothing on either side names that daemon
(issue
`2026-11-04-a-session-launched-inside-an-agent-harbor-dev-shell-is-recorded-by-a-stale-worktree-daemon`).

- (i) The registration carries `daemon_instance`: `primary`, or the worktree
  suffix. **Chosen.** The suffix is the checkout's directory name and a short
  hash of its path (`<dirname>-<hash>`, from
  `ah_domain_types::workspace::workspace_identifier`). It never contains the
  full path. `upstream_session_registered` and the hub's
  `direct_session_registered` log it next to the build from (a), and the hub
  shows it in `origin`.
- (ii) Only the host says so. Seeing it means a log or RPC on each host.

What the decision means in detail, as implemented:

- `daemonVersion` is what `ah --version` prints for the daemon's binary,
  which includes the branch a development build came from
  (`0.6.16-dev+<sha>.<branch>`). A character outside ASCII letters, digits,
  `.`, `+`, `-` and `_` is sent as `-`, and the value is cut to 128
  characters. `daemonCommit` is the commit the binary was built from, 7 to 64
  lowercase hexadecimal characters, sent only when the build embeds one; a
  build that does not sends none, and the hub shows it as not reported.
  Release builds embed none today (issue
  `2026-11-04-a-release-build-embeds-no-commit-so-a-hub-cannot-tell-fleet-pins-apart`).
- `daemonInstance` is `primary` for the daemon that holds the machine's
  reverse stream, the worktree suffix of a daemon a dev shell started, or
  `isolated` for any other daemon (an `AH_HOME`, an `AH_SOCKET_DIR` or a
  custom `--acp-uds`). `isolated` is not in the operator's wording: without
  it such a daemon would have to call itself `primary`, which is false. A
  character of the directory name outside ASCII letters, digits, `-`, `_` and
  `.` is sent as `_`, and the value is at most 128 characters.
- A daemon from before this change sends none of the three. The hub then
  shows an empty `origin`, every field not reported, which marks the
  session's daemon as older than this change. A session the hub recorded
  before it kept the daemon has no `origin` until its daemon registers it
  again (on its next connection or status change), and that re-registration
  is not logged as a change of daemon.

Whether such a launch should use the isolated daemon at all, and who
upgrades one that holds live sessions, are product decisions recorded in
that issue, not in this spec.

### D7. A recent-events ring

- (a) The daemon keeps its last 1000 key events in memory and serves them
  (`ah daemon events`). **Recommended**: agents can diagnose without file
  access, and an isolated daemon's log path is not guessed.
- (b) No ring; the log file is the only record.

### D8. Scrubbing error text from other servers

The events landed in [§8](#8-landed-before-approval) already pass an error a
remote server answered through
`ah_rest_api_contract::redaction::redact_secrets` (which now also matches
`ahpx_`, `ahps_` and `ahct_` tokens), because Logging-Guidelines.md forbids a
token in any log. The decision is how far that goes:

- (a) Every `error` field whose text came from another process, in all four
  processes, passes through `redact_secrets`. **Recommended.**
- (b) Such fields log only the status code and a static reason, dropping the
  remote text: safer, but loses the hub's explanation of a refusal.

### D9. A bounded QUIC handshake

The handshake timeout's value (recommended: 15 s, retried with the existing
back-off) is a product choice, since a slow satellite link may need more.

### D10. A fleet-wide view relayed through the hub

Answering the 41 vs 12 question took SSH to every host. The hub already
holds each daemon's reverse stream (`GET /api/v1/daemon-channel`), which
carries attach, diff and logs requests today.

- (a) The hub relays `GetUpstreamSessions` to every connected origin over
  its reverse stream and merges the answers:
  `ah servers sessions --server <hub> --all-origins`. One command answers the
  fleet question. **Recommended**, for operator credentials only. It is
  more than the hub stores today: its point is to reveal the sessions the
  hub never received (not owed, failing), so it amends AD-AREQ6 and the
  "daemon as local proxy" rule of what the hub learns; and it needs the
  operator role D2(b) notes the hub does not define. It also adds a flag,
  `--all-origins`.
- (b) No relay; each host is asked on its own (`ssh <host> ah servers sessions`).

### D11. What the hub records of an origin, and what "last heard" means

`DirectSessionRecord` stores `origin_device_id`, `registered_at` and
`updated_at` only. `lastUploadAt` and `acknowledgedSeq` need a schema change.
And a registration is not a heartbeat: a healthy daemon re-registers only
when a session's status or identity changes or its connection is new, so
`lastRegisteredAt` goes stale on a quiet, healthy session.

- (a) "Last heard" is the latest of the last registration, the last
  accepted upload and the origin's reverse stream being connected now; the
  hub stores the last upload time and acknowledged sequence per direct
  session. **Recommended.**
- (b) The daemon also re-registers every running session on a fixed period
  (a heartbeat), and "last heard" is the last registration.

The new `relay` field of `ah session show --json` ([§4.3](#43-relay-and-tunnel))
is new local state of the same kind and is approved with this decision.

### D12. What executor health means

`GET /api/v1/executors` returns `health: "healthy"` for every executor, and
the `healthy=true` filter therefore matches all of them.

- (a) `health` becomes the presence state the hub holds (`available`,
  `degraded`, `offline`, …), `healthy=true` matches `available` only, and
  `lastHeartbeatAt` and `connectedAt` are added. **Recommended.**
- (b) Keep `health` for compatibility; add `presence`, `lastHeartbeatAt`,
  `connectedAt` beside it.

### D13. Naming the refused LLM proxy client

`serve-remote` logs a refusal with only the peer address and a static
reason. [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md) keeps tokens and their
digests out of logs, status and metrics.

- (a) Log the `device_id` the credential resolved to, when it did; nothing
  for an unknown credential. **Recommended.**
- (b) Also log an 8-character digest prefix of an unknown credential, to
  group repeated attempts: amends Remote-LLM-Proxy.md.

### D14. Reading the LLM proxy's state

- (a) `ah servers proxy status --admin` reads the `/status` of the proxy the
  existing `ah servers proxy` resolution names, beside the CA report it
  prints today; `requests_total` gains `provider` and `client_status_class`
  labels, amending Remote-LLM-Proxy.md § Metrics. **Recommended**: no new
  command group.
- (b) A new top-level `ah llm-proxy status [--server <name>]`.
- (c) No `ah` command; operators `curl` the admin routes as today.

### D15. Smaller choices this spec would otherwise make in passing

Each with the recommendation in the text above; listed so approval is
explicit:

- `upstream_server_reconnect_failed` repeats at WARN every 10 minutes while a
  server stays offline (recommended period; any fixed period works).
- `ah daemon status` prints `version`, `commit` and `log_file`.
- `auto` rows of `ah enroll status` are answered by the daemon that owns
  them, not reported as "daemon offline".
- The live recorder's watchdog state as a `relay` object in
  `ah session show --json`.

### D16. Sessions that ended before a server joined

Since `cb956baf6a` a server added to the catalog is sent every session that
is still live when it joins (`upstream_session_owed_late`). A session that
had already ended is not sent, and the daemon reports it once per session and
server as `upstream_session_not_owed`. Auto-Daemonization.md AD-AREQ1 and
AD-AREQ5 say nothing about a server added after a session ended.

- (a) Do not send ended sessions. Their absence shows as `not_owed` (and
  `not_owed_reason`) in `GetUpstreamSessions`. **Recommended**: adding a
  server should not replay the host's history into it without being asked.
- (b) Send every ended session the daemon still tracks, as for a live one.
- (c) Send ended sessions only when the operator asks (for example
  `ah servers add --backfill`). This is a new CLI flag, so it would amend
  Auto-Daemonization.md.

If (a) is chosen, `upstream_session_not_owed` drops from WARN to INFO,
because it then reports intended behaviour.

## 8. Landed before approval

Logging that [Logging-Guidelines.md](Logging-Guidelines.md) already required
and was missing, landed as bug fixes with a failing test first (the rows
marked ✓ in [§3](#3-key-events-each-process-logs)). The clauses that require
them: § Log Levels, INFO ("task launch/completion", "significant application
lifecycle events and state changes") for a session becoming known to, or
changing on, a server; WARN ("network timeouts with automatic retry",
"recoverable issues") for retried failures, refusals and the lossy fallback;
§ Sensitive Data Handling and § Field Naming (`url`: redact credentials) for
the redaction fixes. The `event` names and the once-per-streak rule are this
spec's proposal; landing them early fixes their spelling, and approval may
still rename them.

- Daemon (`crates/ah-server/src/direct_upstream.rs`): `upstream_session_owed`,
  `upstream_session_owed_late`, `upstream_session_not_owed`,
  `upstream_session_registered` (WARN without the local record),
  `upstream_session_registration_failed` and
  `upstream_session_upload_failed` once per streak (two separate streaks),
  `upstream_session_upload_recovered`, `upstream_session_reregistering`,
  `upstream_session_already_finalized`, `upstream_session_finalized`,
  `upstream_session_abandoned`, `upstream_device_name_missing`,
  `upstream_session_outbox_unwritable`, `upstream_session_outbox_unreadable`;
  error text with its whole cause chain. Tests in
  `crates/ah-server/tests/direct_upstream_m20.rs` and the module's unit
  tests.
- Hub (`crates/ah-rest-server/src/handlers/direct_sessions.rs`):
  `direct_session_registered` with origin, host, agent and status;
  `direct_session_updated`; `direct_session_host_dropped`;
  `direct_session_registration_refused` with its reason;
  `daemon_channel_opened` and `daemon_channel_closed` with the origin and
  generation; a session id that could forge a log line is logged as
  `invalid`. Tests
  in `crates/ah-rest-server/tests/direct_session_registration_logs.rs`.
- `ah_server::server_pool::redact_url` no longer returns the credential of
  an unparseable URL, and drops a parseable URL's query and fragment.
- Landed in `b3f0262e33` by the session that owns the daemon-restart issue, under the
  same clauses (§ Log Levels INFO for lifecycle and state changes; WARN for
  retried network failures): `daemon_startup_session_marked_stale`,
  `local_session_registered`, `recorder_reconnected`,
  `upstream_server_reconnect_failed` (once per streak; the 10-minute repeat
  waits for D15) and the extended `upstream_server_online`. The same
  session's restart fix, `bfac0ed935`, adds
  `daemon_restart_session_adopted` (INFO, `session_id`, `stopped_ms_ago`;
  test `recorder::logging_tests::a_revival_after_a_restart_is_logged`) and
  tracks an event producer's earlier connections apart from its control
  link's (test
  `a_control_link_registered_first_does_not_make_the_producer_a_reconnection`).
- `ah_rest_api_contract::redaction::redact_secrets` matches Agent Harbor's
  own `ahpx_`, `ahps_` and `ahct_` tokens; the daemon's new failure events and
  the abandon reason it persists pass the server's error text through it.
  The same function scrubs what an external viewer of a shared session sees,
  so those views now also mask Agent Harbor tokens: strictly more redaction,
  never less.

No CLI flag, RPC or metric was added.

Landed after the operator decided D6 (2026-11-04):

- Every registration carries `daemonVersion`, `daemonCommit` (when the build
  embeds a commit) and `daemonInstance`
  (`ah_rest_api_contract::DirectSessionDaemon`; the daemon fills it from
  `ah --version`, `GIT_SHA` and its worktree suffix or isolation). The daemon
  logs them in `upstream_session_registered`. The hub logs them in
  `direct_session_registered`, logs a change of daemon at INFO in
  `direct_session_updated` with the daemon it replaced, keeps them in the
  session's record, and shows them as `origin` in `GET
/api/v1/sessions/{id}`. `ah session show` prints a `Daemon:` line. Tests:
  `direct_registration_names_the_daemon_that_sends_it`,
  `direct_registration_daemon_fields_are_bounded`,
  `a_daemon_instance_is_primary_isolated_or_its_worktree_suffix`,
  `a_daemon_version_keeps_what_a_registration_can_carry` (contract);
  `a_registration_names_this_daemon_and_only_the_primary_claims_primary`
  (daemon runtime); `a_registration_names_the_daemon_that_sends_it`,
  `a_daemon_without_a_commit_registers_it_as_not_reported` (daemon);
  `a_registration_logs_and_shows_the_daemon_that_sent_it`,
  `a_change_of_daemon_is_logged_with_the_daemon_it_replaced`,
  `a_daemon_that_names_nothing_is_shown_as_not_reported`,
  `an_invalid_daemon_field_is_refused_without_echoing_it`,
  `a_change_of_commit_alone_is_logged_with_both_commits`,
  `a_record_from_before_the_hub_kept_the_daemon_is_not_a_change`,
  `a_stored_origin_is_shown_only_when_it_still_validates` (hub);
  `a_direct_sessions_daemon_is_shown_with_what_it_did_not_report` (CLI).
- Not delivered for the fleet yet: release builds embed no commit, and
  `ah --version` prints the same `0.6.16-dev` across fleet pins, so a hub
  cannot tell two pins apart by `daemonVersion` or `daemonCommit` (issue
  `2026-11-04-a-release-build-embeds-no-commit-so-a-hub-cannot-tell-fleet-pins-apart`).
  What the hub can tell today is the instance (a stale worktree daemon is
  named), and a daemon from before D6, which sends nothing. The operator
  decided (2026-11-04) that fleet builds bump the build number, so the
  version tells pins apart once that is done.
