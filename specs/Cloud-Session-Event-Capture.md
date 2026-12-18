# Cloud Session Event Capture

<!-- cspell:words CACP CENV -->

> Status: Approved 2026-12-18 (`q-20261217T213650-75a65d`).

## Overview

Agent Harbor captures real-time, structured activity events from remote cloud coding sessions
(`claude`, `codex`, `cursor` / Grok Build, `copilot`, `antigravity`) and web-chat automation
sessions (`ah ask`), normalizes them into the canonical `ah-rest-api-contract::SessionEvent`
stream, persists them into the session's `events.ahr` recording, and delivers them over
`GET /api/v1/sessions/{id}/events` (SSE) and `GET /api/v1/sessions/{id}/events/history`. Every UI
surface (WebUI task details, TUI session viewer, hub activity feed, and ACP clients) renders
cloud sessions through the same timeline, tool-call, diff, approval, and status views used for
local AHR-fused sessions.

Both cloud coding adapters and `ah ask` web-chat automations support two entry modes:

1. **Start new session (`session/new` / `launch`):** create a remote session and begin capturing
   its event stream immediately.
2. **Attach to existing session (`session/load` / `attach`):** bind to an already-running or
   completed remote session by provider session ID or URL, replay prior activity in causal order,
   and transition seamlessly into the live event stream without duplicating events or disturbing
   the remote session.

## Authoritative Requirements

### CACP-AREQ1: Canonical real-time event stream across all cloud coding providers `[status:approved]`

_Source: operator, 2026-12-17, R90._ ☐ Not implemented.

Every cloud coding service Agent Harbor drives (`claude`, `codex`, `cursor` / Grok Build,
`copilot`, `antigravity`) and every web-chat automation provider (`ah ask`) produces structured,
real-time activity events — assistant text and streaming deltas, thinking/reasoning, tool calls
and tool results, file reads/edits/diffs, plans, approval requests, status and rate-limit
transitions, commit and pull-request attributions, turn completion, and errors — normalized into
the canonical `ah-rest-api-contract::SessionEvent` stream, written to `events.ahr`, and delivered
live over `GET /api/v1/sessions/{id}/events` (SSE) and `GET /api/v1/sessions/{id}/events/history`.

The operator's words: "Are we able to produce events from the online session, so we can feed them
in the agent harbor UI surfaces (the same events produced by AHR fusion and delivered as SSE events
to the agent harbor WebUI)? Ideally, we would have something like this working across all LLM cloud
sessions providers."

_Why:_ coarse status polling (`Running`, `Idle`, `Finished`) leaves the operator blind while a
cloud session works; feeding the same canonical event stream into `events.ahr` and WebUI SSE lets
every Agent Harbor surface observe local and cloud sessions uniformly.

_Observed by:_ for each provider, a live (or fixture-replayed) cloud session emits typed
`SessionEvent` records into `{recordings_dir}/{session_id}/events.ahr` and delivers them over
`GET /api/v1/sessions/{id}/events` SSE; the WebUI task details view renders tool calls, assistant
text, diffs, and terminal status from those SSE events with no provider-specific frontend branch.

### CACP-AREQ2: Start new sessions and attach to existing sessions `[status:approved]`

_Source: operator, 2026-12-17, R90._ ☐ Not implemented.

Both cloud coding integrations (`CloudService`, `ah cloud`, `ah acp agent <provider>`) and web-chat
automations (`ah ask`, `ah acp agent chat`) support starting a new remote session (`session/new`)
and attaching to an already-running or completed remote session by external session ID or URL
(`session/load`, `ah cloud attach`, `ah ask --attach`). Attaching replays available prior history
in chronological order before streaming new live events, never duplicates already-captured events,
and does not interrupt or alter the remote session's execution.

The operator's words: "I was assuming that we'll be building something similar to the existing
`ah ask` automations to get a real-time stream of the cloud session activity. In both, it should be
possible to start new sessions, but also attach to existing sessions."

_Why:_ sessions are often launched outside Agent Harbor (via a web UI, GitHub PR assignment, or
standalone CLI such as `grok cloud send` or `agy --remote-agent`) or survive daemon restarts;
attaching brings any existing online session into Agent Harbor's live views and history.

_Observed by:_ starting a session via `session/new` streams events from turn 0; attaching via
`session/load` or `ah cloud attach` / `ah ask --attach` to an existing session replays its prior
messages and tool events in order, emits newly arriving live events without duplicates, and leaves
the remote session running undisturbed.

### CACP-AREQ3: API-first capture with Electron/CDP browser automation fallback `[status:approved]`

_Source: operator, 2026-12-17, R90._ ☐ Not implemented.

Each provider captures events through its native API or CLI event stream whenever one exposes
full-fidelity session activity, and falls back to the shared Electron/CDP browser-automation host
(`electron-app/src/main/automation-rpc.ts`, profile-bound `agent-browser-profiles`, site adapters)
whenever a provider lacks a streaming API or keeps activity WebUI-only. Browser capture reuses the
existing managed login profiles, headless hidden `BrowserWindow` lifecycle, and CDP screencast
handoff for interactive login or UI-drift recovery.

_Why:_ native APIs and CLIs are faster, lighter, and resilient to DOM changes, while Electron/CDP
automation guarantees every provider — including WebUI-only surfaces — still produces a live
activity stream using infrastructure Agent Harbor already operates for `ah ask`.

_Observed by:_ Claude Code Web and Codex stream through their native APIs without launching a
browser; a provider configured for or falling back to Electron/CDP attaches a hidden profile-bound
page via `automation-rpc.ts`, streams typed activity events over JSON-RPC notifications, and hands
off via CDP remote view when login expires.

### CACP-AREQ4: Append-only wire compatibility and explicit fidelity reporting `[status:approved]`

_Source: operator, 2026-12-17, R90._ ☐ Not implemented.

Cloud event normalization maps into existing `ah-rest-api-contract::SessionEvent` variants first
and appends any new variants only at the end of the SSZ union so existing recordings and older
clients remain wire-compatible. Every captured session records its active capture transport tier
(`native_api`, `browser_cdp`, `pty_screen`, or `coarse_poll`) on observation metadata. When a
higher-fidelity transport fails (for example, DOM selector drift, expired browser cookies, or API
rate limiting) and capture falls back to a lower tier, Agent Harbor emits an explicit degraded
observation (`SessionActivityObservation` and, on auth loss, `LoginRequired`) rather than silently
dropping activity or fabricating synthetic tool calls.

_Why:_ operators and managers rely on the event timeline to judge whether a cloud session is making
progress or stalled; silent gaps or fabricated events mislead supervision, while SSZ union
reordering breaks existing `.ahr` recordings.

_Observed by:_ SSZ round-trip compatibility tests pass for all pre-existing `SessionEvent` union
indices; injecting a browser selector failure or HTTP 401 into a capture adapter emits an explicit
degraded-fidelity `SessionActivityObservation` (or `LoginRequired`), falls back cleanly to the next
available tier without crashing the session, and emits zero synthetic `ToolUse`/`FileEdit` events.

### CACP-AREQ5: Resumable cursor, idempotent deduplication, and single-observer fanout `[status:approved]`

_Source: operator, 2026-12-17, R90._ ☐ Not implemented.

Each captured cloud session persists its provider cursor and seen provider event IDs alongside
`events.ahr`. Reconnecting an observer (after daemon restart, network drop, or repeated attach)
resumes from the persisted cursor and drops duplicate provider events idempotently using
`(provider, external_session_id, provider_event_id)`. At most one active capture loop or browser
observer page runs per `(provider, external_session_id)` inside a daemon; multiple WebUI SSE
clients, TUI viewers, and ACP subscribers fan out from the shared `events.ahr` / broadcast channel.

_Why:_ opening a second browser tab or reloading the WebUI must never spawn duplicate Electron
pages, double-poll provider rate limits, or duplicate tool cards in the timeline.

_Observed by:_ restarting the capture observer mid-session and replaying overlapping provider pages
writes each event once into `events.ahr`; connecting three concurrent SSE clients to
`GET /api/v1/sessions/{id}/events` spawns exactly one upstream capture loop and delivers the exact
same ordered event sequence to all three clients.

### CACP-AREQ6: Uniform bidirectional control alongside live capture `[status:approved]`

_Source: operator, 2026-12-17, R90._ ☐ Not implemented.

An attached or newly started cloud session exposes the same `RunningAgent` / ACP control operations
the provider supports — follow-up input (`send_input` / `session/prompt`), approval answers
(`answer` / `session/request_permission`), and cancellation — on the same Agent Harbor session ID
that serves its SSE event stream. Capabilities a provider does not support report explicit
unsupported errors without disrupting event capture.

_Why:_ seeing a live event stream is only half of unified supervision; when a cloud session asks
for permission or needs steering, the operator acts in the same WebUI/TUI pane without switching
tools.

_Observed by:_ on a live or mock cloud session attached via `session/load`, posting follow-up input
or an approval answer through the session REST/ACP route reaches the provider adapter, and the
provider's resulting response streams back on the same session's SSE feed.

---

## Architecture & Data Flow

```
  Provider Native Stream                Electron/CDP Automation Host
  (Claude events_since,                 (electron-app/src/main/automation-rpc.ts,
   Codex gRPC ListItems,                 agent-browser-profiles, site adapters:
   Cursor/Copilot/Agy APIs)              attachSession / observeSessionEvents)
             │                                           │
             └───────────────┬───────────────────────────┘
                             ▼
             ┌───────────────────────────────────────────┐
             │  CloudEventCapture (single observer per   │
             │  provider + external_session_id; cursor   │
             │  persistence + idempotent dedup + tier    │
             │  fallback: native_api -> browser_cdp ->   │
             │  pty_screen -> coarse_poll)               │
             └───────────────────┬───────────────────────┘
                                 ▼
             ┌───────────────────────────────────────────┐
             │  CloudEventNormalizer                     │
             │  -> canonical ah_rest_api_contract::      │
             │     SessionEvent (append-only SSZ union)  │
             └──────────┬─────────────────────┬──────────┘
                        │                     │
                        ▼                     ▼
      AhrEventWriterRegistry            ACP session/update
      ({recordings_dir}/{id}/           (ah acp agent <provider>
       events.ahr + broadcast)           & ah acp agent chat)
                        │
                        ▼
      GET /api/v1/sessions/{id}/events (live SSE)
      GET /api/v1/sessions/{id}/events/history
      (WebUI Task Details, TUI Viewer, Fleet Hub)
```

### Single Observer & Attach Registry

`ah-cloud-sessions` adds an optional streaming capture interface alongside `CloudService`:

- **`CloudEventStream` / `CloudCaptureDriver`**: accepts a `CaptureTarget` — either a newly
  launched `SessionRef` or an external attach target (`AttachSpec { service, external_id_or_url,
account }`) plus a `CaptureCursor` — and yields typed `CapturedCloudEvent` items tagged with
  `provider_event_id`, `seq`, `timestamp_ms`, `transport_tier`, and a structured payload enum
  (`AssistantDelta`, `AssistantMessage`, `Thought`, `ToolStart`, `ToolResult`, `FileRead`,
  `FileEdit`, `Diff`, `Plan`, `ApprovalRequested`, `ApprovalResolved`, `StatusChanged`,
  `RateLimit`, `CommitAttributed`, `PullRequestAttributed`, `TurnComplete`, `UserInput`, `Error`,
  `FidelityDegraded`).
- **`CloudCaptureRegistry`** (hosted in `ah-rest-server`): maps `(ServiceId, external_session_id)`
  to a single running capture task and its bound Agent Harbor `session_id`. Calling
  `attach` twice for the same external session returns the existing `session_id` and joins its
  shared broadcast stream.
- **Persistence**: `CloudEventNormalizer` converts each `CapturedCloudEvent` into canonical
  `ah_rest_api_contract::SessionEvent` records and writes them through `AhrEventWriterRegistry`
  into `{recordings_dir}/{session_id}/events.ahr`, reusing the exact same persistence and SSE
  replay pipeline documented in [AHR-Event-Fusion.md](AHR-Event-Fusion.md) and
  [REST-Service/API.md](REST-Service/API.md).

---

## Provider Capture Matrix

| Provider                                                      | Primary Capture Transport                                                                                                      | Attach (`session/load` / CLI)                                                                                                           | Browser Automation Fallback (`automation-rpc.ts`)                                                                                                   | Captured Canonical `SessionEvent` Coverage                                                                                                                                                                 |
| ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Claude Code Web** (`claude`)                                | `native_api`: `events_since(id, after)` stream-json (`ah-claude-cloud`)                                                        | API pagination from event 0 or saved cursor (`ah acp agent claude-web`, `ah cloud attach --service claude <id>`)                        | Profile-bound `claude.ai/code` page for login refresh or web-only UI actions                                                                        | `Thought`, `Log`/`Status`, `ToolUse`, `ToolResult`, `FileRead`, `FileEdit`, `Diff`, `Plan`, `ApprovalRequired`, `SessionWaitingForRateLimitReset`, `TurnComplete`, `SessionPullRequestAttributed`, `Error` |
| **OpenAI Codex Cloud** (`codex`)                              | `native_api`: gRPC `ThreadService/ReadThread` + `ListTurns` + `ListItems` (`ah-codex-cloud`)                                   | Load thread by ID via `ReadThread`/`ListTurns`/`ListItems`                                                                              | Profile-bound `chatgpt.com/codex` observer via `automation-rpc.ts` when API omits live deltas or token requires browser refresh                     | `UserInput`, `Thought`, `Log`, `ToolUse`, `ToolResult`, `FileEdit`, `Diff`, `TurnComplete`, `SessionPullRequestAttributed`, `Status`, `Error`                                                              |
| **Cursor / Grok Build** (`cursor`)                            | `native_api`: `api.cursor.com` agent conversation/steps endpoint (probed in `CACP-M0`)                                         | Attach by Cursor agent ID (`bc-...`) or `https://cursor.com/agents/<id>` URL                                                            | `browser_cdp`: Electron/CDP adapter on `cursor.com/agents/<id>` intercepting network SSE/WebSocket/XHR frames and DOM mutations                     | `UserInput`, `Thought`, `ToolUse`, `ToolResult`, `FileEdit`, `Diff`, `Log`, `Status`, `SessionGitCommitAttributed`, `SessionPullRequestAttributed`, `TurnComplete`, `Error`                                |
| **GitHub Copilot Coding Agent** (`copilot`)                   | `native_api`: GitHub agent-task / Actions workflow job steps & streaming logs (`gh` / GitHub REST API)                         | Attach by agent-task ID or PR/session URL                                                                                               | `browser_cdp`: Electron/CDP observer on the Copilot agent session view when Actions log streaming lags or omits step detail                         | `Status`, `Log`, `ToolUse`, `ToolResult`, `Plan`, `SessionGitCommitAttributed`, `SessionPullRequestAttributed`, `TurnComplete`, `Error`                                                                    |
| **Antigravity Remote Agents** (`antigravity`)                 | `native_api` / `pty_screen`: remote conversation stream (or structured `agy --remote-agent` follow diffs when API unavailable) | Attach by remote conversation ID or Antigravity session URL                                                                             | `browser_cdp`: Electron/CDP observer on the Antigravity web session view for live thought/tool/diff streaming without holding the `agy` CLI `flock` | `UserInput`, `Thought`, `ToolUse`, `ToolResult`, `FileEdit`, `Diff`, `Status`, `TurnComplete`, `Error`                                                                                                     |
| **`ah ask` Web Chat** (`chatgpt`, `claude`, `gemini`, `grok`) | `browser_cdp`: Electron site adapters emitting `ChatStreamEventJson` (`automation-rpc.ts`)                                     | `session/load` / `ah ask --attach <url-or-thread-id>` via `attachSession` + `getThread` history replay + live mutation/network observer | n/a (browser automation is primary; CDP remote view for login handoff)                                                                              | `UserInput`, `Thought`, `Log`, `ToolUse`, `ToolResult`, `Plan` (research steps), `TurnComplete`, `Error`                                                                                                   |

---

## Electron/CDP Attach & Live Observation Protocol

The Electron automation host (`electron-app/src/main/automation-rpc.ts`) extends its existing
JSON-RPC interface (`submitResearchBrief`, `continueResearchBrief`, `getThread`, `sessionOpen`)
with three additive methods shared by web-chat (`ah ask`) and cloud-coding adapters:

1. **`attachSession({ service, targetUrlOrId, profileId, cursor? }) -> { automationSessionId, resolvedUrl, initialHistory }`**:
   opens (or reuses an existing hidden `BrowserWindow` already attached to `resolvedUrl` under
   `profileId`), verifies login state (returning a structured `login_required` error plus remote
   CDP handoff handle if expired), extracts already-rendered conversation history / API responses
   after `cursor`, and begins observing live updates.
2. **`observeSessionEvents` (JSON-RPC server notification, sibling of `researchBriefEvent`)**:
   streams normalized `ChatStreamEventJson` / `CloudActivityEventJson` payloads in real time. Site
   adapters prefer intercepting structured network frames (CDP `Network` / page fetch/SSE/WebSocket
   responses) over fragile DOM scraping, falling back to MutationObserver extraction only where no
   structured wire payload exists.
3. **`detachSession({ automationSessionId, closePage })`**: stops forwarding events and optionally
   closes the hidden `BrowserWindow` without cancelling or closing the remote cloud session.

`ah acp agent chat --service <service>` advertises `loadSession: true` and implements
`session/load` on top of `attachSession`, replaying `initialHistory` as `session/update`
notifications before returning the `session/load` result and continuing to stream live
`observeSessionEvents` notifications.

---

## Normalization, Deduplication & Fidelity Tiers

### Canonical `SessionEvent` Mapping

`CloudEventNormalizer` maps `CapturedCloudEvent` into existing `ah_rest_api_contract::SessionEvent`
variants:

| `CapturedCloudEvent`                  | Canonical `SessionEvent` Variant                                                                         |
| ------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| `AssistantDelta` / `AssistantMessage` | `Log` (or existing text-stream variant used by ACP bridge)                                               |
| `Thought`                             | `Thought`                                                                                                |
| `ToolStart`                           | `ToolUse`                                                                                                |
| `ToolResult`                          | `ToolResult`                                                                                             |
| `FileRead`                            | `FileRead`                                                                                               |
| `FileEdit`                            | `FileEdit`                                                                                               |
| `Diff`                                | `Diff`                                                                                                   |
| `Plan`                                | `Plan`                                                                                                   |
| `UserInput`                           | `UserInput`                                                                                              |
| `ApprovalRequested`                   | `ApprovalRequired` + `SessionAwaitingInput`                                                              |
| `RateLimit`                           | `SessionWaitingForRateLimitReset` / `SessionRateLimitWaitCompleted`                                      |
| `CommitAttributed`                    | `SessionGitCommitAttributed`                                                                             |
| `PullRequestAttributed`               | `SessionPullRequestAttributed`                                                                           |
| `StatusChanged`                       | `Status` + `SessionActivityObservation` (carries `transport_tier`)                                       |
| `FidelityDegraded`                    | `SessionActivityObservation` (degraded reason + previous/new tier) and `LoginRequired` when auth expired |
| `TurnComplete`                        | `TurnComplete`                                                                                           |
| `Error`                               | `Error`                                                                                                  |

No existing `SessionEvent` SSZ union index is modified or removed. Any new metadata fields needed
for cloud capture are carried in existing extensible observation fields or appended strictly at the
end of the SSZ union.

### Transport Tier Hierarchy & Fallback

1. `native_api` — structured provider API / gRPC / SSE / JSONL event stream.
2. `browser_cdp` — Electron/CDP network-frame interception or DOM observer on the provider WebUI.
3. `pty_screen` — structured diffing of a provider CLI follow screen (e.g., `agy --remote-agent`).
4. `coarse_poll` — existing `CloudService::poll()` 9-state summary (`Running`, `Idle`, etc.).

When a session cannot sustain its preferred tier, `CloudEventCapture` emits a `FidelityDegraded`
event naming the failing tier, concrete cause (`auth_expired`, `selector_drift`, `rate_limited`,
`endpoint_unavailable`), and the fallback tier, then continues capturing on the fallback tier. When
the higher tier recovers (for example, after interactive login via CDP handoff), capture promotes
back and records the tier restoration.

### Cursor & Deduplication

- Every emitted event carries a deterministic key `(service, external_session_id, provider_event_id)`.
  Where a provider API lacks stable event IDs (such as DOM-scraped deltas), the adapter synthesizes
  a deterministic content+ordinal key from `(turn_index, item_index, event_kind, sha256(payload))`.
- The daemon stores a bounded LRU + high-water cursor file alongside `events.ahr`
  (`{recordings_dir}/{session_id}/cloud-cursor.json`, atomic `0600` write).
- Re-attaching or restarting resumes from the persisted cursor and skips any event whose key is
  already recorded, preserving strict append-only ordering in `events.ahr`.

### Wire Surfaces

- **Attach route:** `POST /api/v1/cloud/sessions/attach` with
  `{"service": "<service>", "externalIdOrUrl": "<id-or-url>", "account"?: "<label>"}` answers
  `{"sessionId", "service", "externalSessionId", "joinedExisting", "eventsUrl", "historyUrl"}`.
  The Agent Harbor session id is derived from `(service, external_session_id)`
  (`cloud-<service>-<first 20 hex of sha256("<service>:<id>")>`), so a re-attach after a daemon
  restart lands in the same recording. A URL is accepted when it is `https` and its last path
  segment is the id; an id is 1–200 of `A-Z a-z 0-9 . _ : -`. `400` for an unusable target, `501`
  for a service with no capture driver yet. `POST /api/v1/cloud/sessions/detach` with the same body
  answers `{"detached", "remoteSessionStopped": false}`.
- **CLI:** `ah cloud attach [--server <NAME|URL>] <ID_OR_URL>` and `ah cloud detach …` call those
  routes for the global `--service` (default `claude`); `ah ask --attach <URL_OR_ID> [--service …]`
  prints a web-chat conversation's history, follows it live until Ctrl-C or `--timeout`, and
  detaches.
- **ACP:** `ah acp agent chat` advertises `loadSession: true`. `session/load` names the
  conversation in `_meta["agent.harbor"].chat.targetUrlOrId` (else the ACP session id is the
  conversation id) and an optional `cursor`; a signed-out profile answers ACP `auth_required`
  (`-32000`) with `data.code: "login_required"` and `data.details` carrying the host's handoff
  (`{"kind": "cdp_remote_view", "method": "awaitLogin", …}`). The extension method
  `_ah/chat/detach` (`{"sessionId"}`) stops observing and answers
  `{"detached": true, "remoteSessionClosed": false, "host": <detachSession result>}`.
- **Observation names** (`SessionActivityObservation.name`, payload JSON always carrying
  `service`, `externalSessionId`, `providerEventId` and `transportTier`):
  `cloud.capture.status` (`status`), `cloud.capture.fidelity_degraded` (`from`, `to` — `null` when
  no tier is left — `cause`, `detail`), `cloud.capture.fidelity_restored` (`from`, `to`),
  `cloud.capture.approval_resolved` (`requestId`, `approved`) and `cloud.capture.unrecognized`
  (`providerKind`, `degraded: true`). An approval request's `ApprovalRequired.category` is
  `cloud.tool_approval`; an auth-loss `LoginRequired.request` is
  `cloud-login:<service>:<external id>`.
- **Cursor file** `cloud-cursor.json` (version 1): `service`, `externalSessionId`,
  `cursor.highWaterSeq`, `cursor.providerCursor`, `transportTier` and `seen` (the provider event
  ids already recorded, oldest first, at most 8192). Written after the event's persistence, so a
  crash between the two repeats that one event on restart and never loses it. A server with no
  recordings directory keeps the cursor in memory only.
- **Electron host:** `attachSession` reuses the hidden page of an attachment with the same
  `(profilePath, resolvedUrl)`; every history item and live event carries an `id` (a provider id,
  or `turn:<index>:<role>:<sha256 prefix>` / `turn:<index>:delta:<offset>:<sha256 prefix>`), and
  the CLI delivers each id once. The DOM-observer fallback polls the page's turns and reports a new
  user turn as `user_message`, assistant growth as `text_delta` and an answered turn as
  `completed`; a failing poll is reported once as a `failed` event with code `OBSERVER_ERROR`.

---

## Security & Privacy

- Credentials, browser cookies, `Authorization` headers, and CDP debug URLs are stripped before any
  event enters `CloudEventNormalizer`, `events.ahr`, or SSE broadcasts.
- Network-frame interception inside Electron/CDP captures only the provider's session-activity
  endpoints allowlisted by each site adapter; unrelated domains and auth endpoints are ignored.
- Profile isolation follows [Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md):
  an attached session always binds to the account's managed browser profile and never reads the
  operator's personal desktop browser profile.

---

## Key Design Decisions (For Operator Approval in CACP-M0)

- **CACP-D1 — API-first with Electron/CDP fallback (hybrid, not browser-only):** Use native APIs
  first where full-fidelity streams already exist (Claude `events_since`, Codex gRPC `ListItems`,
  Cursor/Copilot APIs where available) and Electron/CDP automation where APIs lack live streams or
  are WebUI-only. _(Alternative: Electron/CDP everywhere — higher RAM/login maintenance and
  selector fragility on providers that already ship clean event APIs.)_
- **CACP-D2 — Reuse `events.ahr` + `GET /api/v1/sessions/{id}/events` directly:** Normalize cloud
  events into the existing `ah-rest-api-contract::SessionEvent` union and write through
  `AhrEventWriterRegistry`, rather than creating a separate cloud-events SSE endpoint. This gives
  zero-extra-work WebUI/TUI parity while keeping SSZ union compatibility append-only.
- **CACP-D3 — Single observer per external session with attach-by-ID/URL:** `CloudCaptureRegistry`
  enforces one capture loop (or hidden Electron page) per `(provider, external_session_id)` and
  supports both `session/new` and `session/load` (`ah cloud attach`, `ah ask --attach`) across all
  providers.
- **CACP-D4 — Explicit degraded-fidelity observations over silent fallback:** When browser capture
  loses auth or encounters DOM drift, emit `SessionActivityObservation` (degraded) /
  `LoginRequired` and step down to `coarse_poll` rather than hiding the outage or guessing events.

---

## Related Documents

- [Cloud-Environments.md](Cloud-Environments.md) — `CENV-AREQ1..6`, `CloudService` trait and 5-provider setup/launch/poll lifecycle.
- [Session-Events.md](Session-Events.md) — unified `SessionEvent` bus and consumer fanout.
- [AHR-Event-Fusion.md](AHR-Event-Fusion.md) — `events.ahr` binary recording format and local observer fusion.
- [REST-Service/API.md](REST-Service/API.md) — `GET /api/v1/sessions/{id}/events` SSE and history endpoints.
- [ACP.md](ACP.md) — `session/new`, `session/load`, and provider sessions as ACP agents (`CLD-AREQ20`).
- [Browser-Automation/README.md](Browser-Automation/README.md) — Electron-hosted Chromium, `automation-rpc.ts`, and CDP screencast handoff.
- [3rd-Party-Agents/Cloud-Coding-Agents-Summary.md](3rd-Party-Agents/Cloud-Coding-Agents-Summary.md) — 5-provider capability matrix and API-vs-browser division of labor.
- [3rd-Party-Agents/Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md) — `CLD-AREQ20` (`ah acp agent claude-web` and `ah acp agent chat`).
