---
title: LLM Traffic Sources
status: Draft — operator decisions of 2026-11-06; details decided under delegation
last_updated: 2026-11-06
---

# LLM Traffic Sources: every place a session's traffic is held

> **Status:** ☐ Planned. Operator decisions of 2026-11-06 (below). Implementation
> plan:
> [2026-11-06-LLM-Traffic-Sources.milestones.org](../milestones/2026-11-06-LLM-Traffic-Sources.milestones.org).
> This spec amends [LLM-Traffic-Visualizer.md](LLM-Traffic-Visualizer.md)
> § "The record it reads", which made the session's AHR event stream the only
> source and ruled the proxy capture sessions out. See
> [Amendments to other specs](#amendments-to-other-specs).
>
> **Terms.** The **device** is the machine the agent runs on. Its relay
> (`llm-api-proxy` in remote-relay mode) tunnels the agent's provider
> connections to the **proxy host**, which runs the remote LLM proxy
> (`llm-api-proxy serve-remote`, [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md)).
> The **hub** is the Agent Harbor server whose WebUI shows the session
> ([Session-Routing.md](Session-Routing.md)). They can be three machines, or
> one.

## The report

On 2026-11-06 the operator opened a session's "LLM traffic" link on the hub.
The page said "No LLM traffic recorded for this session yet." That was false:

- The session ran on one fleet machine, with its provider traffic served by
  the remote LLM proxy on another. The proxy had logged every request of the
  session in its capture session for it
  (`capture-sessions/<capture-session-id>/requests.jsonl`, with
  `session.json` naming the AH session id).
- The device's relay had logged 418 tunnel records in the launch directory
  (`relay-tunnels.jsonl`).

The page read neither. In remote mode the device sees only TLS tunnels, so the
recording holds no `LlmRequest` and no `LlmTraffic`. The hub held no copy of
the proxy's log or the device's tunnel log. The page counted what it had and
called the result "none".

## Authoritative requirements

The operator's decision, 2026-11-06, verbatim: "If there is no traffic, the
button should have been made gray and a click on it should have produced a
tooltip with the explanation."

The rest of the operator's task, as the manager session `agent-upgrades`
relayed it on 2026-11-06: proxy-side captures are indexed by session and
reach the hub's traffic endpoint and viewer; "The hub runs on the proxy host
today, but don't assume that"; the device's tunnel records are merged in; the
button is disabled only "when there's truly nothing", with a tooltip saying
why; "The page never claims 'none' without having looked in every source";
"Redaction applies to everything shown."

### LTS-AREQ1: The page never claims "none" without having looked in every source

☐ Planned.

A session's traffic is held in up to three places. The traffic routes and
every surface built on them report, for each source, whether it was read and
what it held. "No traffic" is said only when every source the session used
was read and held nothing, or the session recorded none by design (recording
off). When any source could not be read, the surfaces say which one and why,
and do not say "none".

- _Rationale:_ the report above. An empty list is not evidence of no traffic
  when a source was never consulted.
- _Observed:_ a session whose traffic is held only by the remote proxy shows
  its requests on the hub. A session whose proxy log could not be read shows
  "could not read the proxy's log", not "none".

### LTS-AREQ2: No traffic: the button is gray, and a click explains why

☐ Planned.

When the session truly has no traffic (LTS-AREQ1), the task page's "LLM
traffic" button is shown disabled (gray). Hovering or focusing it, or
clicking it, shows a tooltip with the reason, such as "Request capture was off
for this session" or "This session made no LLM requests". In every other case
the button is enabled, including when a source could not be read; the page
then explains what is missing.

- _Rationale:_ the operator's decision, verbatim above.
- _Observed:_ a recording with monitoring disabled renders a disabled button
  whose tooltip names the reason; a click does not navigate.

### LTS-AREQ3: Proxy captures are indexed by session and reach the hub wherever it runs

☐ Planned.

The remote proxy's record of a session's requests is found from the AH
session id. It reaches the hub that shows the session without the hub reading
the proxy host's files. The hub need not run on the proxy host.

- _Rationale:_ the operator's task. Today the hub happens to run on the proxy
  host, which is not a property of the design.
- _Observed:_ a hub with no access to the proxy's state directory lists the
  session's proxy-served requests.

### LTS-AREQ4: The device's tunnel records are merged in

☐ Planned.

The relay's tunnel log (every `CONNECT` it answered, opened or refused) is
part of the session's traffic view. It is shown beside the exchanges, and
it counts as a source for LTS-AREQ1.

- _Rationale:_ the operator's task. A session whose only traffic was refused
  tunnels did have traffic, and the refusals explain why it had nothing else.

### LTS-AREQ5: Redaction applies to everything shown

☐ Planned.

Every field from every source passes the serve-time redaction of
[LLM-Traffic-Visualizer.md § Redaction](LLM-Traffic-Visualizer.md#redaction)
before any surface shows or exports it. That covers proxy records, tunnel
records and the availability report's own text, not only the bodies.

## Sources

| Source           | Where it is written                                                                             | What it holds                                                                                                     | How the hub gets it                                        |
| ---------------- | ----------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- |
| `session-events` | the device's recorder: `LlmRequest`, `LlmTraffic` (local MITM capture)                          | per-call metadata; redacted bodies when `[monitoring] record-llm-traffic-in-ahr` is on                            | the session's events, as today                             |
| `proxy-capture`  | the proxy host: `capture-sessions/<id>/requests.jsonl` ([capture logs](#proxy-capture-records)) | one metadata line per served request: time, method, host, path without its query, status, sizes, latency, account | the device reads it and records it in the session's events |
| `relay-tunnels`  | the device: `relay-tunnels.jsonl` in the launch directory                                       | one line per `CONNECT` the relay answered: target, route, outcome, status, refusal code and cause                 | the device records it in the session's events              |

**Decided: the device delivers both remote sources, as session events.** The
alternative was the proxy pushing its records to the hub. It was rejected for
two reasons:

- The proxy would need a credential for the hub, which is a new trust
  relationship. The device already holds the device token the proxy issued
  the capture session under, and the proxy already binds the session to it.
- The proxy cannot tell which hub a session goes to. The device decides that
  (SR-AREQ1), and may move the session (SR-AREQ4). Records in the session's
  events go wherever the session goes, with nothing to route.

The cost: records reach the hub only while the device can read the proxy. The
device reads them while the agent runs and once more after it exits. A read
that fails is itself recorded, so the hub can say so (LTS-AREQ1).

The one exception is the usage record of
[LLM-Request-Capture.md LRC-AREQ1](LLM-Request-Capture.md#lrc-areq1) (approved by
the operator on 2026-11-05, which says it reaches the device "through the hub's
session event stream"): the proxy that verifies tokens with a server posts it to
that server with its service token (scope `llm-usage:write`), and the device reads
it from the session's event stream there. It carries no body and no path, only
usage, and it does not replace the `proxy-capture` source above.

### The sources declaration

Every launch records which sources the session uses, once, at launch. It is
a `SessionEvent::Orchestration` with `kind` `llm_traffic_sources` and this
JSON `payload`:

```json
{
  "schema": 1,
  "recording": "on",
  "sessionEvents": { "capture": "local-mitm", "bodies": false },
  "proxyCapture": { "origin": "https://proxy.example:8443", "captureSessionId": "01a1ab48-…" },
  "relayTunnels": { "declared": true }
}
```

- `recording`: `on`, or `off` when monitoring or request capture was turned
  off for the session (`--no-monitoring`, capture not requested), with
  `offReason` naming which.
- `sessionEvents.capture`: `local-mitm` (a capture wrapper runs the agent),
  `remote-relay` (the device sees only tunnels), or `none` (no capture
  wrapper ran). `bodies` says whether `LlmTraffic` bodies are recorded.
- `proxyCapture`: present for a remote-relay launch. The capture session id is
  the index into the proxy's log. It is not a secret: the proxy refuses it
  from any other device or token.
- `relayTunnels`: present for a remote-relay launch.

**Which sessions run uncaptured.** Every supported agent runs with its model
traffic captured, through the route its integration names (an environment
proxy, the local TLS endpoint, trust injection or the interpose shim). An
agent no route can capture is not supported. A launch that points the agent
at an endpoint of its own is captured too, and its traffic is forwarded to that
endpoint
([LLM-Request-Capture.md § When capture runs](LLM-Request-Capture.md#when-capture-runs-the-default-and-the-opt-outs)).
A session runs uncaptured only in a diagnostics mode: `--no-monitoring`
(`monitoring_disabled`) or request capture turned off (`capture_not_requested`).
Its feed rows show what the session's events hold, and the facts the LLM
view would hold (tool input JSON, model id, tokens) are not available
([activity-feed-gui.md](Design-System/WebUI/activity-feed-gui.md) FST-B-12).

**Who declares.** The wrapper that runs the agent declares the sources it
knows, and the recorder declares a launch that no wrapper runs:

| Launch                                                                                | Declared by                      | When                              | Declaration                                     |
| ------------------------------------------------------------------------------------- | -------------------------------- | --------------------------------- | ----------------------------------------------- |
| remote relay                                                                          | the relay wrapper                | its first message                 | `remote-relay`, with `proxyCapture` and tunnels |
| local capture                                                                         | the local capture wrapper (MITM) | first on each recorder connection | `local-mitm`, `bodies` as it records them       |
| `--no-monitoring` (the recorder's or the recorded launch's)                           | the recorder                     | at start                          | `off`, `monitoring_disabled`                    |
| request capture turned off (`AH_REQUEST_CAPTURE` disabled), route resolved local      | the recorder                     | at start                          | `off`, `capture_not_requested`                  |
| a command no capture wraps, or whose wrapper's helpers are gone, route resolved local | the recorder                     | at start                          | `on`, capture `none`                            |
| a notification socket offered and never attached to, route resolved local             | the recorder                     | at session end                    | `on`, capture `none`                            |
| anything else (the route not resolved, a nested launch)                               | nobody                           |                                   | none: the session is `sources_not_declared`     |

**Decided (M3): the local capture wrapper declares `local-mitm`, not the
recorder.** Only the wrapper is given `--record-llm-traffic-in-ahr`, so only
it can say whether bodies are recorded, and attaching to the notification
socket does not tell the recorder which wrapper attached: the relay binds the
same socket. The wrapper sends the declaration as a `TrafficSourceRecords`
notification, the message the relay already uses, so no wire message is
added. It sends it first on every connection to its notification socket (and
on its connection to the recorder's sink), so a recorder that connects late
still receives it, before any request. A wrapper too old to declare leaves
the launch undeclared (`sources_not_declared`), never wrongly declared.

**Decided (M3): the recorder never declares over a launch that may be a
remote-relay launch.** A reader applies a session's last declaration, so a
recorder declaring `none` after the relay declared, or for a relay that never
reached it, would report "none" for traffic the proxy holds. A recorded
`ah agent start` can resolve remote mode and open its capture session by
itself, out of the recorder's sight. So the recorder declares a monitored
launch uncaptured only when its launcher resolved the route before starting
it and found it local. A direct launcher (`ah claude`, …) does
(`AH_RECORD_LLM_PROXY` for a remote route, the route-resolved marker either
way); a recorder started any other way, such as the REST executor's, is left
undeclared until its launcher resolves the route too. Disabled monitoring is
the one exception: it records nothing by design, whatever the route. A
recorder nested inside another capture (`AH_REQUEST_CAPTURE_ACTIVE`) declares
nothing: the enclosing capture records the traffic.

**Decided: an Orchestration event, not a new `SessionEvent` variant.** The
payload is JSON and versioned by `schema`, so it changes no SSZ layout and
needs none of the cross-pin compatibility work of
[Live-Upgrades.md](Live-Upgrades.md) LU-AREQ7. The monitoring capability
record already travels this way.

### Proxy capture records

**Indexing.** A capture session is opened for one AH session
(`ah_session_id` in `session.json`), and the device records its id in the
declaration. So the session's events name every capture session that holds
its requests. A session that restarts its agent opens a new capture session
and records a new declaration. The proxy keeps its affinity record per AH
session (`session-affinity/`) as before.

**The read route.** The proxy answers its capture session's owner:

```text
GET /.well-known/agent-harbor/capture-sessions/{id}/requests?after=<seq>
Proxy-Authorization: <the device's credential: Bearer <device token>, or the relay's Basic <capture-session id>:<token>>

200 {"captureSessionId": "...", "records": [{"seq": 1, "at": "...", "method": "POST",
     "host": "api.anthropic.com", "path": "/v1/messages", "status": 200,
     "requestBytes": 1234, "responseBytes": 5678, "latencyMs": 900,
     "account": "work"}], "next": 1, "closed": false}
```

- `seq` is the record's 1-based line number in `requests.jsonl`, so a reader
  resumes with `after` and a record is never counted twice.
- `loginRejected: true` marks a record whose answer, passed on to the agent,
  was the provider refusing the agent's login: a provider `401` that was not
  the proxy's own answer (a switch coordinator's `401` included) nor the
  organization refusal. It is absent on every other record, and from a proxy
  that predates it. The session's recorder applies each such record to the
  session's activity as a passed-on login refusal
  ([Session-Activity-States.md § An expired login](Session-Activity-States.md#an-expired-login)).
  _Approved 2026-12-11 by ZK (loginRejected capture records)._ Relayed by
  fm-mgr.
- At most 1000 records are returned per call. A full page means the reader
  should ask again.
- Only the device and token the session was issued under are answered. Any
  other caller gets the same `403 remote_proxy_capture_session_rejected` as a
  use of the id would, so the route reveals no other device's sessions.
  A closed (expired or evicted) session is still answered to its owner; its
  log is kept.
- The proxy re-applies its log rule to each record as it serves it: a path is
  served without its query, even when an older line held one.
- The log is read off the proxy's async workers, and a line longer than
  64 KiB is skipped (it keeps its number) without being held in memory.
- **One connection per reader.** A read that sends `Connection: keep-alive`
  gets its `200` page with `connection: keep-alive` and a `content-length`,
  and the connection then carries the reader's next request. The proxy closes
  it when the next request has not arrived in full within 60 seconds of the
  answer. It keeps at most 1024 such connections at once, over every device;
  past that, a read is answered and closed as before, so a slow or stuck
  client holds no more than one slot for 60 seconds. Each request on it is authenticated and
  routed like a request on a new connection, so keeping it grants nothing a
  new connection would not. Every other answer (a refusal, any other route, a
  read without the header) closes the connection, as before. The relay
  wrapper reads every 15 seconds, so it holds one connection for the whole
  session instead of a TCP and TLS handshake per read, which cost each session
  about 240 handshakes an hour on both ends
  ([Auto-Daemonization.md § Work that runs once per host](Auto-Daemonization.md#work-that-runs-once-per-host), R7).
  A wrapper whose kept connection was closed dials again on its next read, and
  one talking to a proxy that predates this (`connection: close` answers)
  dials per read as before.

**Delivery.** The relay wrapper reads new records while the agent runs (every
15 seconds), and once more after it exits. It sends each batch to the
recorder (the notification socket's `TrafficSourceRecords` message, appended
last to `ExpectedEventRequest`). The recorder writes the batch as an
Orchestration event of `kind` `llm_proxy_requests`:
`{"captureSessionId", "records": [...], "final": false}`. When a read fails,
the wrapper sends a status instead (`kind` `llm_traffic_source_status`:
`{"source": "proxy-capture", "captureSessionId", "state": "unreachable",
"reason": <code>, "detail": <text>}`). A later batch of the same capture
session supersedes it. A status still standing beside records is reported
with them (`read`, with its reason), so a partial list is not shown as
complete. The relay
wrapper sends the [declaration](#the-sources-declaration) the same way, as
its first message.

**To the hub.** The hub receives the events that the recorder sends to its
daemon (the task-manager socket's `SessionEvent`). The daemon writes them to
the session's `events.ahr` and uploads that, record by record and live, to
the hub's `POST /api/v1/sessions/{id}/recording/append`. The hub does not
receive the recorder's own `recording.ahr`. So the recorder writes each of
the four traffic kinds (`llm_traffic_sources`, `llm_proxy_requests`,
`relay_tunnels`, `llm_traffic_source_status`) and the monitoring capability
record into its recording **and** sends them to the daemon. **Decided:**
before this, the monitoring capability record went to the recording only, and
so did the foreground recorder's `LlmRequest`s. A hub could therefore never
tell an uncaptured session from one whose capture it had not received. Both
are now also sent to the daemon. `LlmTraffic` bodies stay in the recording
only: they are large, and the fleet recording setting that would send them
belongs to [LLM-Request-Capture.md](LLM-Request-Capture.md). The recorder's
other notification-derived events (rate-limit episodes, shielding records)
are unchanged by this spec.

### Relay tunnel records

The relay keeps each tunnel record it logs, in memory and bounded, and sends
the new ones to the recorder in the same message. The recorder writes them as
`kind` `relay_tunnels`: `{"captureSessionId", "records": [{"seq", "time",
"method", "target", "host", "route", "outcome", "status", "code", "cause",
"detail"}], "final": false}`, the fields of the tunnel log line. `seq` restarts
at 1 in each relay launch, so a record is named by its capture session and
its `seq`. The file is unchanged and stays the operator's on-device record
([Remote-LLM-Proxy-Launch.md § The relay's tunnel log](Remote-LLM-Proxy-Launch.md#the-relays-tunnel-log-decision-q104)).
What is sent is bounded the way the file is, by counts rather than bytes:
past 2,000 opened tunnels only refusals are sent, and past 10,000 records
nothing more is; the file and the end-of-session tally still see every
request.

**Transport.** The relay binds the notification socket the launcher names
(`--notification-socket`, the recorder's when it offers one) and, inside the
Linux sandbox, also delivers to the recorder's sink (`--notification-sink`),
as the capture wrapper does. It waits up to five seconds for the recorder to
connect before it declares the sources, since a notification with no reader
is dropped. A notification carries at most 500 records, so none reaches the
recorder's 1 MiB message bound; the `final` flag is on the last chunk only.
The recorder accepts the `TrafficSourceRecords` message from M2 on, and
records it from M3.

After the agent exits, the wrapper sends one final batch for each remote
source, empty when nothing is new. So a reader can tell a source that was
read and held nothing (`empty`) from one that never reported (`pending`
while the session runs, `unreachable` with `not_delivered` once it ended).

## Availability

`ah-llm-traffic` computes a session's availability from its events alone, in
one pass that parses no bodies. Every server computes it the same way.

```json
{
  "state": "metadata",
  "reason": "proxy_metadata_only",
  "detail": "The remote LLM proxy logged 42 requests; it records no bodies.",
  "sources": [
    { "kind": "session-events", "state": "empty", "records": 0 },
    { "kind": "proxy-capture", "state": "read", "records": 42 },
    { "kind": "relay-tunnels", "state": "read", "records": 418 }
  ]
}
```

A source's `state`:

| State            | Meaning                                                                                |
| ---------------- | -------------------------------------------------------------------------------------- |
| `read`           | records were found                                                                     |
| `empty`          | the source was in use and read, and held nothing                                       |
| `off`            | recording was off for the session, so the source recorded nothing by design            |
| `unreachable`    | the source was in use and could not be read; `reason` and `detail` say why             |
| `pending`        | the source is in use and the session is still running; nothing has arrived from it yet |
| `not-applicable` | the session did not use this source                                                    |

The overall `state`:

- `bodies`: some exchange has captured bodies.
- `metadata`: there are records, but no bodies.
- `none`: no records, and every source is `empty`, `off` or `not-applicable`.
  This is the only state in which a surface may say there is no traffic, and
  the only one in which the button is disabled (LTS-AREQ2).
- `unknown`: no records, and some source is `unreachable` or `pending`, or the
  recording predates the declaration and its monitoring record does not settle
  it.

`reason` is a stable code and `detail` one sentence for a person. The codes:

| Reason                 | State      | When                                                                                        |
| ---------------------- | ---------- | ------------------------------------------------------------------------------------------- |
| `captured`             | `bodies`   | bodies are present                                                                          |
| `metadata_only`        | `metadata` | per-call metadata from the session's own capture, bodies not recorded                       |
| `proxy_metadata_only`  | `metadata` | only the proxy's (or the tunnel log's) metadata records exist                               |
| `recording_off`        | `none`     | monitoring was disabled for the session                                                     |
| `capture_off`          | `none`     | the declaration says request capture did not run (not requested, or no capture route)       |
| `no_requests`          | `none`     | every source in use was read and held nothing                                               |
| `source_unreachable`   | `unknown`  | a source could not be read (its own `reason` says why, for example `proxy_log_unreachable`) |
| `source_pending`       | `unknown`  | the session runs and a remote source has not reported yet                                   |
| `sources_not_declared` | `unknown`  | a recording older than the declaration, with nothing to settle it                           |

**Per launch.** The remote sources are tracked per capture session: an agent
that restarts opens a new capture session and a new relay. A launch's source
is `empty` only once its final batch arrived with nothing in it. Before
that it is `pending`, and `unreachable` (`not_delivered`) once the session
ended without it. Empty periodic batches never make a source `empty`, since
an idle agent sends them too. Over several launches, any launch's records
make the source `read`, then any failure makes it `unreachable`, then any
launch still reporting makes it `pending`.

**Without a declaration** only the monitoring capability record's
`enabled: false` settles anything (`recording_off`). A record that claims or
denies request capture does not: a remote-relay launch writes one too, and
only the proxy holds its traffic. Such a recording is `unknown`
(`sources_not_declared`). **Decided** after the adversarial review of
2026-11-06: an earlier draft read `llm_request_capture: false` as
`capture_off`, which would have reported "none" for exactly the session in
the operator's report.

**Routes.**

- `GET /api/v1/sessions/{id}/llm-traffic` gains `availability` and
  `tunnels`, the redacted tunnel records in time order.
- `GET /api/v1/sessions/{id}/llm-traffic/availability` returns the
  availability alone. It runs the cheap pass, so the task page can call it on
  load. The ownership rule and the shared-scope refusal are those of the other
  traffic routes.

## The view

- Each proxy record becomes an exchange: `origin` `remote-proxy`, `bodies`
  `absent`, its host, path, status and account, `startedAtMs` = `at` −
  `latencyMs`, and `endedAtMs` = `at`. Its id is
  `proxy-<captureSessionId>-<seq>`, which is stable however the events are
  merged. The path decides `inference`: the provider inference routes
  (`/v1/messages`, `/v1/responses`, `/v1/chat/completions`, Gemini
  `:generateContent` and `:streamGenerateContent`) are inference calls, and
  the rest go to the `other` thread.
- Exchanges from the session's own capture carry `origin` `session`.
- Tunnel records are not exchanges, because a tunnel is a connection and not
  a request. The page shows them in a "Connections" panel below the list:
  opened and refused counts, then the refused ones first.

## Surfaces

- **Task page button.** It asks the availability route on load. When the
  state is `none` it is rendered gray with `aria-disabled="true"`. Its tooltip
  (`title`, and a popover shown on click and on keyboard focus) is the
  `detail`, and a click does not navigate. Otherwise it is a link, as
  today. Until the answer arrives, or when the route fails, the button stays
  enabled, so a failed check never hides traffic.
- **Traffic page.** An empty list shows the availability `detail` and each
  source that is not `read`, with its state and reason. "No LLM traffic" is
  shown only for `none`. A `metadata` state with proxy records explains that
  the proxy records no bodies.
- **Terminal view** (`ah session traffic`). The same availability text in its
  empty state, and `--list --json` prints the list with `availability`.

## Redaction

LTS-AREQ5. On every serve path:

- a proxy record's path goes through the request-target redaction
  (`redact_path`), and its host and account through the text detectors;
- a tunnel record's target, host, code, cause and detail go through the text
  detectors;
- the availability `detail`, and each source's `detail`, are composed from
  counts and codes, and any text taken from a record is redacted first.

Nothing from these sources is logged by the surfaces.

## Related issue: capture claims and the sandboxed launch

`issues/2026-11-06-two-request-capture-e2e-tests-fail-on-agents-amp-claims-capture-and-sandboxed-capture-does-not-launch.org`
(filed by ux-hunt) is taken with this work, because the availability report
reads the claim it is about.

- **amp claims capture with no requests.** The recording's capability record
  must claim `llm_request_capture: true` only when a capture wrapper runs the
  agent ([LLM-Request-Capture.md § Monitoring Capability Model](LLM-Request-Capture.md)).
  A false claim would make an amp session read as `unknown`, where the truth
  is `capture_off`.
- **A sandboxed-capture launch does not start.** `ah claude` with sandboxed
  capture must launch the agent when request capture is unavailable, and the
  capture must reach the recorder through the notification sink.

## Tests

Test traffic is written by the tests: provider-shaped records and tunnel
lines. No real provider is called and no real fleet session is read.

- `ah-llm-traffic` unit tests: availability for every reason code, including
  a recording with no declaration; proxy records as exchanges, with stable ids
  and path classification; tunnel records; the redaction of a planted key in
  a proxy path's query, in a tunnel detail and in a host.
- The proxy's read route: the owner reads its records page by page with
  `after`; another device's token is refused with the use refusal; a closed
  session is still served to its owner; a query in a stored path is not
  served.
- The relay wrapper: a recorder listening on a test notification socket
  receives the proxy records and the tunnel records of a stand-in agent's
  launch against a test proxy; a proxy that cannot be reached yields an
  `unreachable` status.
- REST: a session whose events hold only proxy and tunnel records is listed,
  with `availability` `metadata`, by a server that has no access to any proxy
  files. The availability route answers `none` with `recording_off` for a
  recording whose monitoring was disabled.
- WebUI (vitest): the button is disabled, with its tooltip, for `none`;
  enabled for `unknown`, `metadata` and `bodies`, and while the check is in
  flight; the page's empty state never says "No LLM traffic" unless the state
  is `none`.

## Amendments to other specs

- [LLM-Traffic-Visualizer.md § The record it reads](LLM-Traffic-Visualizer.md#the-record-it-reads):
  the proxy capture sessions and the relay tunnel log are sources, delivered
  as session events by the device. The MITM capture directories stay out,
  because their diagnostic files are neither redacted nor bounded.
- [LLM-Traffic-Visualizer.md § REST API](LLM-Traffic-Visualizer.md#rest-api):
  `availability` and `tunnels` on the list, and the availability route.
- [Remote-LLM-Proxy-Launch.md](Remote-LLM-Proxy-Launch.md): the capture
  session read route, and the relay sending its records to the recorder.

## What is left

- **Live availability and tunnels.** The stream (`.../llm-traffic/stream`)
  sends proxy records as ordinary `exchange` upserts, but `availability` and
  `tunnels` only in its `snapshot`. A new SSE event for them changes the
  `TrafficUpdate` enum, which the terminal view matches on; it is left until
  that view's in-viewer integration (llm-traffic-viz) has landed.
- **The terminal view's empty state** reads `availability` once it is on
  `agents` (llm-traffic-viz).
