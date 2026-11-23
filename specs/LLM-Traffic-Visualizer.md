---
title: LLM Traffic Visualizer
status: Draft — details decided under delegation
last_updated: 2026-11-19
---

# LLM Traffic Visualizer

<!-- cspell:words Braintrust colouring Gantt konghq mitmweb neighbours screenful seeked Timi wireshark Wireshark zoomable llmt taskdetails -->

## Status and authority

The operator asked for this feature on 2026-11-04 and delegated the details:
"Something else that I'd like to have in agent harbor is a visualizer for the
session LLM traffic … My input is likely not needed for the details." Every
decision below marked **Decided** was taken by the implementing agent under
that delegation. None of it has been reviewed by a human. Where a decision
changes another spec, the change is listed in
[Amendments to other specs](#amendments-to-other-specs).

## Purpose

A session's LLM traffic is the conversation between the agent (the client)
and its provider (the server). The visualizer shows that conversation:

- in time order;
- with concurrent requests, such as sub-agents, branching off and rejoining;
- with each request and response open for inspection.

It sits beside the native terminal UI and the Agent Harbor UI, so the operator
can debug three ways at once. The terminal shows what the agent printed. The
activity timeline shows what Agent Harbor observed. The visualizer shows what
went over the wire.

## Non-goals

- **Capturing more traffic.** The visualizer reads what
  [LLM request capture](LLM-Request-Capture.md) already records. It adds no
  capture path.
- **Editing or replaying requests.** The view is read-only.
- **Cross-session views.** One view shows one session. A fleet-wide traffic
  search belongs to [Federated Session Search](Federated-Session-Search.md).
- **Showing third-party-grant sessions' bodies.** Those sessions store no
  bodies at all (`ahr_raw_body_capture_forbidden`), so there is nothing to
  show.

## The record it reads

**Decided: the session's AHR event stream is the only source.** Three
records exist, and this is the authoritative one.

| Record                                                                                                       | What it holds                                                                                                                                              | Why it is or is not the source                                                                                                                                                                                                                |
| ------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| AHR `LlmRequest` events                                                                                      | one per inference call: model, usage, serving account, attribution, cache facts                                                                            | **Source.** Always recorded when capture runs.                                                                                                                                                                                                |
| AHR `LlmTraffic` events                                                                                      | every exchange's redacted request and response, in chunks ([Halt-Discovery.md § LLM traffic capture in AHR](Halt-Discovery.md#llm-traffic-capture-in-ahr)) | **Source.** Present when `[monitoring] record-llm-traffic-in-ahr` is on. Redacted twice before it is written. Bounded per session. Joined to its `LlmRequest` by `exchangeId`.                                                                |
| MITM capture directories (`/tmp/agent-harbor/request-capture/<agent>/<session>/`) and proxy capture sessions | the proxy's diagnostic and fixture files                                                                                                                   | **Not a source.** They are not redacted by the traffic rules, they are not bounded, and they live only on the proxy's host. The WebUI and a remote daemon cannot reach them. A view that read them would show secrets the AHR record removed. |

**Amended 2026-11-06 by [LLM-Traffic-Sources.md](LLM-Traffic-Sources.md)
(operator decisions).** The remote proxy's capture-session request log and
the device relay's tunnel log are sources as well. The device records them in
the session's events (`llm_proxy_requests`, `relay_tunnels`), so they arrive
redacted and bounded wherever the session's events go. The MITM capture
directories stay out, for the reasons in the table. Every list carries an
`availability` report, and the surfaces say "no traffic" only when it is
`none`.

With traffic capture off, the view still lists every inference call from its
`LlmRequest`: time, model, tokens, account and tool-call flag. It has no
bodies. It says so and names the setting that adds them.

The server reads a session's events the way every other reader of its history
does. It merges the session store's events with the AHR recording
(`load_session_events_with_ahr`). The terminal UI can instead read an AHR file
directly (`--ahr`), with no server.

## Data model

The model lives in the `ah-llm-traffic` crate. The REST server, the CLI and
the terminal UI share it, so the three surfaces cannot disagree about what an
exchange is.

### Assembly

An incremental assembler consumes session events in order, each with its
cursor. The cursor is the event's 1-based position in the session's merged
event list, which is the `id` of the event on `GET /sessions/{id}/events`. The
assembler:

- joins each part's chunks by `chunkIndex`;
- reports missing chunks rather than hiding them;
- links each exchange to its `LlmRequest` by `exchangeId`.

An `LlmRequest` with no `exchangeId` becomes an exchange of its own, with no
bodies (`bodies: "absent"`). This covers sessions without traffic capture.

The assembler is incremental: a live event updates one exchange and the
threads, with no re-read of the history. The chunks themselves are joined by
one piece of code, `ah_rest_api_contract::llm_traffic_chunks`. Both this view
and `ah_recorder::llm_traffic`, the report that `ah agent replay
--print-llm-traffic` prints and the halt investigator reads, use it. It sits
beside the event types because a dependency on the visualizer would pull
`ah-credentials` into every user of the recorder.

### Exchange summary

One summary per exchange, sent in lists and live updates (JSON, camelCase):

| Field                                         | Meaning                                                                                                                                                                                                   |
| --------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`                                          | the `exchangeId`, or `llm-<16 hex digits>`, a hash of the event, for an `LlmRequest` with no captured traffic. The hash is stable however the history is merged, so a bookmark keeps naming the same call |
| `seq`                                         | 1-based order of first appearance                                                                                                                                                                         |
| `eventCursor`                                 | cursor of the exchange's first event; the link to the timeline                                                                                                                                            |
| `startedAtMs`, `endedAtMs`, `durationMs`      | wall-clock times ([Timing](#timing))                                                                                                                                                                      |
| `timingPrecision`                             | `ms` when the capture recorded millisecond times, else `s`                                                                                                                                                |
| `transport`, `method`, `host`, `path`         | from the captured head                                                                                                                                                                                    |
| `status`                                      | response status; absent when there was no response                                                                                                                                                        |
| `state`                                       | `complete`, `incomplete` (the stream broke off), `error` (status ≥ 400 or an error event in the stream), `partial` (chunks missing)                                                                       |
| `inference`                                   | whether the proxy classed it as an inference call                                                                                                                                                         |
| `api`                                         | `anthropic-messages`, `openai-responses`, `openai-chat`, `gemini`, or `other`                                                                                                                             |
| `model`, `stream`                             | requested model; whether the response was streamed                                                                                                                                                        |
| `usage`                                       | `inputTokens`, `outputTokens`, `cacheReadTokens`, `cacheWriteTokens`, `reasoningTokens`: the `LlmRequest`'s usage, else what the response reported                                                        |
| `account`                                     | the serving credentials account (`servingCredentialAccount`)                                                                                                                                              |
| `route`                                       | `host` + `path`, the route the proxy served                                                                                                                                                               |
| `threadId`                                    | the conversation thread ([Threads and lanes](#threads-and-lanes))                                                                                                                                         |
| `messageCount`, `toolCalls`, `toolResults`    | request message count; tool calls the response made (`{id, name}`); tool results the request carried                                                                                                      |
| `stopReason`                                  | the provider's stop or finish reason                                                                                                                                                                      |
| `preview`                                     | at most 200 characters, whitespace collapsed: the response's text, else its tool-call names, else the request's last user text, else the error, else the `LlmRequest`'s response summary                  |
| `requestBytes`, `responseBytes`, `redactions` | sizes of the stored bodies; how many values redaction replaced                                                                                                                                            |
| `bodies`                                      | `captured`, `omitted` (not text, see the head's `bodyOmitted`), or `absent` (no traffic capture)                                                                                                          |

### Exchange detail

The summary, plus:

- each part's headers (values already redacted) and raw body;
- the request **parsed** into a conversation:
  - `system` blocks;
  - `tools` (name and description);
  - `messages`, each with a role and content blocks;
  - the remaining request parameters as JSON;
- the response **parsed** into content blocks, `stopReason`, `usage` and any
  error. A streamed response is rebuilt from its event sequence: Anthropic
  `content_block_*` deltas, OpenAI Responses `response.output_item.done` and
  `response.completed`, and Chat Completions `choices[].delta`.

A content block is one of:

- `text`;
- `thinking`;
- `tool_use`, with `toolId`, `toolName` and `input` as JSON text;
- `tool_result`, with `toolId`, `isError` and `text`;
- `image`, as a placeholder that carries no data;
- `other`, with the raw JSON.

A body that does not parse is shown raw, with a `parseError`. It is never
dropped.

### Timing

The chunk `timestamp` has whole-second resolution, which is too coarse to show
concurrency. **Decided:** the captured head ([`LlmTrafficHead`]) gains three
optional fields:

- `startedAtMs`, when the proxy opened the exchange;
- `respondedAtMs`, when the response head arrived;
- `endedAtMs`, when the exchange finished or broke off.

The proxy fills them on both parts. They are optional, so older recordings
still read: their times come from the chunk timestamps, and
`timingPrecision` is `s`. An `LlmRequest` with no traffic has only its own
timestamp, so its duration is unknown.

### Threads and lanes

Concurrent calls come from sub-agents, from auxiliary calls (title
generation, quota probes, summaries), and from agents that fan out. The view
groups inference exchanges into **threads** (conversations). It then lays the
threads out in **lanes**, the way a git graph lays out branches.

**Decided: the thread key.** An exchange's thread key is a stable 64-bit
FNV-1a hash of its API kind, its system prompt text, and the text of its first
user message. It does not depend on the model, because a session that changes
model mid-thread stays one conversation. Before hashing, volatile spans are
masked: `<system-reminder>` blocks and ISO timestamps. This is the grouping
that claude-trace uses (system prompt plus first message), and for the same
reason: every turn of one conversation resends the same prefix, and a
sub-agent's conversation starts from a different one.

Some requests carry no history. An OpenAI Responses request with
`previous_response_id` joins the thread of the exchange whose response had
that id.

Exchanges that are not inference calls (model lists, telemetry, quota checks
with no messages) go into one `other` thread. The views hide it by default.

The **main** thread is the one with the most exchanges. A tie goes to the one
that started first. Every other thread is either:

- a `subagent`, when it has more than one exchange, makes tool calls, or was
  launched by a tool call (an exact fork, below); or
- `auxiliary`, otherwise.

Labels are `main`, `sub-agent N` and `aux N`, numbered in order of first
appearance.

**Fork and join.** Each non-main thread records the exchange it forked from
and the exchange where it rejoined:

1. **Exact.** A tool call in another thread's response can launch the
   thread: a `Task` or `Agent` tool call whose `prompt` or `description` input
   equals the thread's first user message text. That call's exchange is the
   fork. The first later request that carries the matching `tool_result` is
   the join.
2. **Temporal**, otherwise:
   - the fork is the latest exchange of the main thread that ended before the
     thread's first exchange started. The launching call ends before the
     sub-agent starts, so this is the exchange most likely to have started it.
     When no main-thread exchange ended that early, the fork is the latest one
     that started before;
   - the join is the first exchange of the main thread that started after the
     thread's last exchange ended.

**Lanes.** Lane 0 is the main thread. Other threads are assigned greedily in
order of first start. Each gets the lowest lane that is free over the
thread's span, from its fork to its join, or to its last end when it never
rejoins. Lanes are recomputed as exchanges arrive. Clients key exchanges by
`threadId` and take lanes from the thread list, so a recomputation never
reorders the history.

### Search and filters

A filter has:

- `q`: case-insensitive substring search over the summary fields and, on the
  server and in the terminal UI, the redacted bodies;
- `model`;
- `thread`;
- `state`;
- `tool`: an exchange that called or answered a named tool;
- `inference`: default `true`, which hides the `other` thread;
- `errors`: only `error` and `incomplete` exchanges.

The library evaluates filters, so every surface filters the same way.

## Surfaces

### REST API

All four routes:

- are owner-only: they need tenant access to the session (`require_tenant_session`);
- are refused under a share-link or `?view=shared` scope. The answer is
  `403 {"code": "llm_traffic_owner_only", "detail": …}`, and it names no part
  of the traffic. **Decided:** the share redaction policy scrubs session event
  text, but it was never designed for raw provider bodies, so a shared viewer
  gets no bodies at all. The routes do not accept a share token (`?st=`) at
  all; they are not among the share-aware session routes;
- run every body and header value through
  `ah_credentials::traffic_redaction` once more before serving.

**Decided: they are not data endpoints** in the sense of
[Sensitive-Data-Sources.md](Sensitive-Data-Sources.md). `GET
/sessions/{id}/events` and `GET /sessions/{id}/conversation` already serve
the same `LlmTraffic` events under the ordinary session ownership rule. A
stricter rule on these routes alone would protect nothing those routes leave
open. It would also keep the terminal view from reading a local daemon.

| Route                                                            | Returns                                                                                                                                                                                                                                                                                                                      |
| ---------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /api/v1/sessions/{id}/llm-traffic`                          | `{ sessionId, captured, capReached, exchanges: [summary], threads: [thread], links }`. Query: the [filter](#search-and-filters) fields. `captured` is false when the session has no `LlmTraffic` events. `links.web` is the WebUI page and `links.timeline` the task page, both absolute against the server's public origin. |
| `GET /api/v1/sessions/{id}/llm-traffic/exchanges/{exchangeId}`   | the [exchange detail](#exchange-detail); `404` for an unknown exchange                                                                                                                                                                                                                                                       |
| `GET /api/v1/sessions/{id}/llm-traffic/stream`                   | SSE, described below                                                                                                                                                                                                                                                                                                         |
| `GET /api/v1/sessions/{id}/llm-traffic/export?format=har\|jsonl` | a download ([Export](#export))                                                                                                                                                                                                                                                                                               |

A thread is `{ id, label, kind, lane, firstSeq, lastSeq, exchangeCount, forkFrom?, joinAt?, forkExact }`.

The routes, their parameters and every response type are in the server's
OpenAPI document (`/api/v1/openapi.json`, tag `llm-traffic`). The schemas are
generated from the `ah-llm-traffic` model behind its `utoipa` feature, so the
document and the wire cannot drift apart.

**Live updates (SSE).** The stream opens with one `snapshot` event, which
carries the list response with no filter: non-inference traffic is included,
and each client filters for itself. After that, each change sends:

- `exchange`, carrying the updated summary;
- `threads`, carrying the full thread list, whenever it changed;
- `cap_reached`, once;
- `end`, when the session has ended (at once, for a session that had already
  ended). Nothing follows it, and a client closes rather than reconnecting.

A client applies `exchange` as an upsert by `id`. Events carry no id. A
reconnecting client gets a fresh snapshot, so a resume needs no cursor.

The live sources, merged:

- the session store's broadcaster, subscribed before the history is read. It
  carries what the executor stores;
- while the session runs, a poll of its AHR recording. The poll re-reads the
  file only when its size changes, and at most once a second. This is needed
  even when there is a broadcaster: the recorder writes `LlmTraffic` chunks,
  and the `LlmRequest`s it builds from proxy calls, to the recording only.

The sources overlap each other and the history, so every traffic event is
deduplicated by the hash of its JSON before it reaches the view.

**Decided:** an exchange appears when the proxy publishes it, which is when
it ends. In-flight requests are not shown, because the capture publishes
nothing before the exchange finishes ([What is left](#what-is-left)).

### Export

- **HAR 1.2** ([spec](http://www.softwareishard.com/blog/har-12-spec/)) opens
  in browser developer tools, in HAR viewers and in mitmproxy's web interface. Each
  entry carries:
  - `startedDateTime`, `time`, and `timings` (`send` 0, `wait` until the
    response head, `receive` the rest);
  - the request, with `postData`;
  - the response, with `content.text`;
  - custom fields `_exchangeId`, `_threadId`, `_model` and `_usage`. HAR
    allows custom fields when they start with an underscore.

  **Decided:** a WebSocket exchange is exported as its upgrade request, with
  the turn's frames as the response text. HAR has no standard frame list.

- **JSONL** writes one line per exchange, in the request and response pair
  shape of claude-trace's raw log:
  - `request`: `timestamp` in seconds, `method`, `url`, `headers`, `body`;
  - `response`: `timestamp`, `status_code`, `headers`, and `body` (parsed
    JSON) or `body_raw` (an event stream);
  - `logged_at`;
  - an `ah` object with the summary.

  `claude-trace --generate-html <file>` therefore renders an Anthropic
  session's export with no conversion
  ([claude-trace](https://github.com/badlogic/lemmy/tree/main/apps/claude-trace), MIT).

Exports contain only redacted bodies, and the same serve-time pass is
applied to them.

### WebUI page

`/traffic/{sessionId}` (route `routes/(app)/traffic/[id].tsx`). The task page
header links to it, labelled "LLM traffic".

- **Layout.** A split view:
  - On the left, the conversation list in time order. A lane gutter draws one
    vertical rail per lane, a dot per exchange on its thread's lane, and fork
    and join connectors. Each row shows:
    - its time;
    - its thread label;
    - its model;
    - its status or state;
    - its duration;
    - its tokens (in and out);
    - its tool-call names;
    - its preview.
  - On the right, the selected exchange's detail.
- **Detail.** It has five tabs:
  - **Conversation**: the parsed request and the parsed response. System
    prompt, each tool definition, each tool call, each tool result and each
    thinking block are collapsible. System prompts and tool definitions start
    collapsed. Messages before the last two start collapsed behind an
    "N earlier messages" toggle.
  - **Request** and **Response**: the headers, then the raw body,
    pretty-printed when it is JSON.
  - **Timing**: started, responded and ended times, and the account and route.
  - **Terminal**: the session's terminal as it was when the exchange started
    ([Terminal at an exchange](#terminal-at-an-exchange)).

  A "Show in session timeline" link opens `/tasks/{id}?at=<startedAtMs>`. The
  task page focuses the first activity card at or after that time, which
  scrolls to it and outlines it. Event times have whole-second resolution, so
  the comparison is made to the second. The focus is applied once, when such
  a card has arrived, so later live events do not pull the view back.

- **Search and filters.** The toolbar has a search box (`q`, sent to the
  server, debounced), plus model, thread and state selects and toggles for
  errors only and for showing non-inference traffic. The filters live in the
  URL query, and so does the selected exchange (`?x=<exchangeId>`), so a view
  can be bookmarked.
- **Live.** The page subscribes to the stream while the session runs. It
  follows the newest exchange unless the user has selected another.
- **Export.** HAR and JSONL buttons.
- **No capture.** When `captured` is false, a banner explains that only call
  metadata is shown, and names `[monitoring] record-llm-traffic-in-ahr`.

### WebUI redesign: the RAW LLM view (2026-11-19)

☐ Proposed (operator, 2026-11-19): "The LLM traffic design is not
particularly good. You need to research the common ways to build this sort
of designs. The browser dev tools, wireshark, postman, etc are all relevant
tools from which we can draw lessons from." The research and its sources:
[docs/research/2026-11-19-LLM-Traffic-View-Design-Research.md](../docs/research/2026-11-19-LLM-Traffic-View-Design-Research.md).
This replaces the [WebUI page](#webui-page) layout above wherever they
differ. The view is the task page's RAW LLM centre view
([WebUI-Task-Details-Page.md → TDP-AREQ24](WebUI-Task-Details-Page.md#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons))
and the `/traffic/{id}` page, one component.

- **LTV-AREQ1: Master/detail sized by its container.** The view lays itself
  out by its container's width, measured with a `ResizeObserver`:
  - narrow (under about 900 px, the usual centre column): the list on top
    and the detail below, with a splitter;
  - wide: side by side.

  `z` maximizes the detail and leaves a `◀ #7 of 23 ▶` strip, so `j`/`k`
  still step through the exchanges. The list's scanning columns stay
  visible at every width.

- **LTV-AREQ2: A dense list that answers the agent-loop questions.**
  - One line of 24 px per row.
  - Columns, highest priority first:
    1. the lane gutter;
    2. `#`;
    3. relative time (absolute on toggle);
    4. thread, shown only when it changes or is not `main`;
    5. model, short name;
    6. status;
    7. prompt tokens with a cache-hit bar;
    8. **Δ**, the prompt growth since the previous exchange of the same
       thread;
    9. output tokens;
    10. cost, API-equivalent, from `ah_llm_cost`;
    11. duration, drawn as a bar with the wait before the first byte
        shaded;
    12. a summary of tool chips and the preview.
  - Low-priority columns drop first as the view narrows. A column chooser is
    available.
  - Click a header to sort.
  - A sticky footer gives the totals of the visible rows, so a filter is
    also an aggregation.
  - Rows are tinted: errors in the danger tint, partial or incomplete
    exchanges in the warning tint.
  - Badges mark:
    - a slow first byte;
    - a `max_tokens` stop;
    - a cache miss on the main thread;
    - a retried call.
  - Selecting a row marks the related rows: the exchange that carries this
    row's tool results, and the one whose tools it answers.
- **LTV-AREQ3: One filter box in the sidebars' filter language**
  ([Encrypted-Chat-History-Database.md → filter language](Encrypted-Chat-History-Database.md#filter-language-shortcuts)).
  It replaces the search box, the selects and the checkboxes.
  - Sigils: `#thread`, `@model` and `!state`. The model, not the account,
    takes `@`, so account names stay out of the box.
  - Keys: `tool:`, `status:`, `stop:`, `api:`, `has:`, `kind:` and `body:`
    (a server-side body search). Numeric comparisons: `prompt:>100k`,
    `dur:>10s`, `cost:>0.05`. A leading `-` negates a term.
  - Two quick chips toggle terms of the same query: `!error` and
    `kind:other`.
  - Export (HAR, JSONL) and the columns live in an overflow menu on the
    shared popup surface.
  - The query is kept in the URL.
- **LTV-AREQ4: The detail answers "what did this turn do" first.**
  - A header line shows the number, thread, model, status, duration and the
    wait before the first byte, prompt tokens with the cached share and Δ,
    output tokens and cost.
  - The header's button: **Copy** (cURL with redacted headers, request,
    response, id, link). It has no GUI or TUI buttons (operator amendment,
    2026-11-21: "There are two buttons for switching back to GUI and TUI
    appearing within the header of the details view itself. I don't
    understand their purpose. They seem redundant with the controls that
    already appear at the bottom of the central column."). The feed or the
    terminal at an exchange's moment is the row's context menu (right click,
    or the menu key / `Shift+F10` on the selected row: **Show in GUI feed**,
    **Show in TUI at this moment**) and the `g` / `T` keys (LTV-AREQ6).
  - `◀ ▶` step within the same thread (as `K` / `J`); their tooltips name
    the exchange they open. At the thread's first or last exchange the
    arrow is disabled and looks it (faint, no hover). The operator,
    2026-11-21: "The details view also have some buttons for prev/next which
    doesn't seem to be working" — they must work wherever the view is shown
    (the task page keeps the selection in its URL, LTV-AREQ7).
  - Every cell of a row selects it on click, the lane gutter included; rows
    show a pointer and a hover tint (the operator, 2026-11-21: "It's
    surprising that I cannot click on the rows within the list").
  - The tabs, keyed `1`–`7`:
    1. **Turn** (the default) shows only what was added to the prompt
       since the previous request of the thread, then the response as
       chat blocks. A tool call links to the exchange carrying its result,
       and a result links back to its call. When the prompt was
       **rewritten** rather than grown (system prompt, tools or earlier
       messages changed), a banner says so: this is the cache-miss
       explanation.
    2. **Conversation** is the full transcript:
       - a role-coloured rule marks each message;
       - the system prompt and tools start collapsed, with their sizes;
       - each call is paired with its result;
       - earlier messages collapse in groups that expand in place;
       - long blocks are clamped, with "show all".
    3. **Request** and 4. **Response** each show a JSON tree with a
       Tree | Pretty | Raw toggle and find-in-body. The headers are
       collapsed above the body, with redacted values marked. A streamed
       response has an **Assembled | Events** toggle. Events is an SSE
       table (`# · +ms · type · index · data`) in which runs of deltas
       collapse and `ping` can be hidden.
    4. **Timing** shows a bar running from sent to waiting to streaming to
       end, a mini waterfall of the neighbouring exchanges, and the usage
       and cost table.
    5. **Diff** compares the request with the previous request of the
       thread, or with any exchange picked with "Compare with…". It is a
       structural diff over messages, with a text diff inside a changed
       block.
    6. ☐ **Events** (key `7`; operator, 2026-11-23) lists the session
       events between this exchange and the next of its thread, each with
       its facts and its raw event as JSON. It is the only place the feed's
       former details and raw-event steps are shown, and with no captured
       traffic the view lists the events alone
       ([Activity-Feed-Presentation.md → AFP-AREQ1](Activity-Feed-Presentation.md#afp-areq1-nothing-is-lost-everything-collapsed-or-hidden-can-be-expanded)).
  - The Terminal tab is gone: the TUI button is the live seek.
- **LTV-AREQ5: Huge bodies never render eagerly.**
  - The list is virtualized past about 200 rows.
  - The detail is fetched on selection, with an LRU cache and neighbour
    prefetch.
  - The JSON tree builds its children on expand. Strings over 2 KB are
    clamped, and arrays are paged by 100.
  - Text is shown in a virtualized line viewer past 200 KB. Past 5 MB the
    viewer offers "Download / Open raw" instead (default limits).
- **LTV-AREQ6: Keyboard first, shared with the TUI** ([Terminal UI and
  command](#terminal-ui-and-command)):
  - `j`/`k` and `J`/`K` step through all exchanges and through the same
    thread;
  - `n`/`N` step through errors;
  - `Enter` and `Esc` move between list and detail;
  - `1`–`6` pick a tab;
  - `/` opens the filter;
  - `e`, `a` and `t` toggle the quick filters;
  - `f` follows the live session;
  - `g` and `T` jump to the GUI and the TUI;
  - the menu key or `Shift+F10` opens the selected row's context menu;
  - `c` opens the copy menu;
  - `z` maximizes the detail.

  They are listed in All shortcuts.

- **LTV-AREQ7: Linked to the other views.**
  - RAW LLM to GUI or TUI switches the centre view and focuses or seeks the
    moment, without navigating.
  - The feed's LLM-request card offers "Open in RAW LLM".
  - From the TUI's playback time, the view selects the last exchange started
    at or before it.
  - The view, the exchange and the query are kept in the URL
    (`?view=raw-llm&x=…&q=…`).
- **LTV-AREQ8: States.**
  - First load shows skeleton rows. A detail that is loading keeps the
    previous detail, dimmed, under a progress line.
  - An empty capture keeps today's explanation, with the config line as a
    copyable chip.
  - An empty filter result says which filter matched nothing and offers
    "Clear filter".
  - A metadata-only capture shows a slim strip.
  - Errors show Retry.
  - Live sessions show `● live`, a Follow toggle and an "N new" pill.
- **LTV-AREQ9: One look with the rest of the WebUI.** No native selects,
  checkboxes or underlined links. The tab strip is the page's own, every menu
  uses the shared popup surface, and the background is the one shared
  background.
- **LTV-AREQ10: The provider's prompt cache is visible.** The operator,
  2026-11-21: "It would be nice to visualize somehow what was cached and
  what wasn't (I mean the caching used by the LLM providers which affects the
  pricing)". Each place shows what the provider served from its prompt cache
  (cache read), what it wrote to it (cache write) and what it billed
  uncached:
  - the list's prompt column draws the prompt as a stacked bar, cache read /
    cache write / uncached, in theme colours that stay apart for colour-blind
    viewers (read: the brand colour, solid; write: the active colour,
    hatched; uncached: neutral, lighter); its tooltip gives each part's
    tokens, share and cost;
  - the footer's totals add the cached share as a bar and the money the
    cache saved over the visible rows (their cost had nothing been cached,
    less their cost);
  - the detail's Timing tab has a **Cost** section: tokens × rate per
    category (from the `ah_llm_cost` rates the cost uses), the total, the
    cost without the cache and what the cache saved;
  - the Conversation tab marks the cached prefix: the messages the cache
    served ride a quiet rail, and a divider `— cached above (12.3k tokens)
—` sits where the cache stopped matching. For Anthropic it is the
    `cache_control` breakpoint whose prefix matches the cache read; for
    OpenAI the leading `cached_tokens` of the prompt, estimated from the
    messages' sizes (`≈`);
  - the Turn tab's "prompt rewritten" banner says how many prompt tokens
    were billed uncached (and their cost).

  The server sends `costBreakdown` on each priced exchange summary:
  `uncachedInput`, `cacheRead`, `cacheWrite` and `output`, each with its
  tokens, its rate (USD per million tokens) and their cost, and
  `withoutCacheUsd`. The recorded scenarios' mock
  LLM reports no cached tokens; the stories `ProviderCacheAnthropic` and
  `ProviderCacheOpenAI` give a recording realistic cache usage.

- **Server support.** For the TUI to share the Turn view, `ah-llm-traffic`
  computes `promptDelta {addedFromMessage, changedPrefix}` and `costUsd`
  per exchange. The recorded Storybook fixtures carry the parsed
  `conversation` and `responseContent`, produced by the real assembler at
  record time, so the Turn and Conversation tabs can be reviewed in
  Storybook.
- _Observed by:_
  - stories at container widths of 550 and 1100 px, with an error row, a
    partial row, a 500 KB body and a live session;
  - unit tests of `turnDelta`, `messageDiff`, `sseEvents`,
    `visibleTotals` and the traffic filter spec;
  - a keyboard test.

### Terminal UI and command

```text
ah session traffic <SESSION_ID> [OPTIONS]

DESCRIPTION: Show a session's LLM traffic: a live terminal view, a list,
             an export, or the WebUI address.

OPTIONS:
  --ahr <PATH>               Read this AHR recording instead of the server
  --list                     Print the exchange list and exit
  --export <har|jsonl>       Write the export to stdout and exit
  --url                      Print the WebUI page address and exit
  --open                     Open the WebUI page in the browser and exit
  --query <TEXT>             Search the requests and responses first
  --all                      Include non-inference traffic
  --json                     (global) With --list: print JSON
  --server, --remote-server  (REST target, as for other session commands)

ARGUMENTS:
  SESSION_ID                 The session; ignored with --ahr
```

With no mode flag, the command opens the terminal view. The view:

- reads the REST API, the same routes as the WebUI, and follows the live
  stream while the session runs;
- reads the file once with `--ahr`.

With no server named, the command uses the local daemon and starts it if it
is not running, like the other session commands.

The screen has an exchange list with a lane column: `●` for an exchange on its
thread's lane, `│` while a thread is active, `╮` at its fork and `╯` at its
join. Lanes take colors in the same order as the WebUI's. Beside the list is
a detail pane with the same collapsible sections as the WebUI.

| Key                  | Action                                                             |
| -------------------- | ------------------------------------------------------------------ |
| `j` / `k`, `↑` / `↓` | move in the list                                                   |
| `Enter`, `Tab`       | focus the detail pane                                              |
| `Space`              | collapse or expand the section under the cursor in the detail pane |
| `1` – `5`            | switch detail tabs (5 is the terminal at the exchange)             |
| `/`                  | search                                                             |
| `e`                  | errors only                                                        |
| `a`                  | show non-inference traffic                                         |
| `t`                  | cycle the thread filter                                            |
| `f`                  | follow newest                                                      |
| `o`                  | open this exchange's timeline moment in the WebUI                  |
| `r`                  | in the Terminal tab: read the terminal again                       |
| `q`                  | quit                                                               |

**The tmux side-by-side button runs `ah session traffic <SESSION_ID>`.**

### Terminal at an exchange

What the agent printed when it made a call is the third view of a three-way
debug, so each surface can show the terminal recording at an exchange's
start (`startedAtMs`). It is the terminal with recorded output and resizes
applied in replay order up to the first record later than that moment: the
same replay as `ah agent replay --fast`, stopped early. Locally the replay is
`ah_recorder::terminal_state_at`. The REST server's seek RPC stops at the same
record, so a clock that stepped back mid-recording gives both the same screen.

In the terminal view the tab is anchored at its newest line: `k` scrolls up
toward older lines and `j` scrolls back down. `r` reads the terminal again,
which helps after a failed read, or when a live session's recording had not
caught up when it was first read.

- **WebUI and the terminal view over REST:** the Terminal tab asks the
  existing follower seek RPC, `POST /api/v1/sessions/{id}/recording/seek`,
  with `tsNs` set to the moment and `includeGrid` set to true. The server
  answers from the session's `recording.ahr`. A server that does not hold the
  recording answers `404`, and the tab says so.
- **The terminal view with `--ahr`:** the tab replays the given recording
  locally.
- **The command line:** `ah agent replay <recording> --fast --at <TIME>`
  prints the terminal as it was at `TIME`. `TIME` is Unix milliseconds, as
  the traffic views show it, or an RFC 3339 time.

The grid is plain text: colors are dropped, so a terminal tab and a copy
and paste agree.

## Redaction

Credentials and tokens are never shown. The view adds no rule of its own; it
relies on the proxy's:

- The bodies were redacted by `ah_credentials::traffic_redaction` in the proxy
  and again in the recorder. That covers:
  - the exchange's own credential headers;
  - `Bearer` and `Basic` tokens;
  - the secret-shielding detectors;
  - every header whose name marks credential material.
- Each serve path runs the same redactor once more: the REST routes, the
  export, and the terminal UI's `--ahr` reader. This covers recordings written
  before a detector existed. The redactor is idempotent on its own markers.
- The sensitive-header rule (`is_sensitive_header_name`) is applied to header
  values a second time, so an `Authorization` or `x-api-key` value is replaced
  whatever its form.
- The request target is redacted too, since it can carry a credential in its
  query string (a Gemini `?key=`). The same name rule replaces the whole value
  of a parameter like `key` or `token`. The text detectors then run over the
  rest of the path, the host, and the `LlmRequest`'s response summary.
- The surfaces never log bodies.
- An address that came from a server is opened only when it is an absolute
  `http` or `https` URL (`ah session traffic --open`, the `o` key).

## Tests

Test traffic comes from mock-LLM traffic only: provider-shaped bodies written
by the tests. No real credentials are used, and no live provider is called.

- **`ah-llm-traffic` unit tests:**
  - chunk reassembly and missing chunks;
  - parsing of each API's request and its streamed and non-streamed responses;
  - the thread key's masking;
  - exact fork and join through a `Task` tool call, and temporal fork and
    join;
  - lane reuse;
  - filters;
  - HAR 1.2 and JSONL shape;
  - legacy recordings with second-precision timing;
  - an `LlmRequest` without traffic.
- **Redaction:** a planted bearer token and an `sk-ant-…`-shaped key in a
  header and in a body never appear in any surface's output: the list,
  the detail, both exports, the terminal rendering and the WebUI view model.
- **REST server integration:** the routes are exercised over a real session
  store and a real AHR file written by `AhrEventWriterRegistry`. The tests
  cover the owner-only refusal, the `404`, the stream's snapshot followed by a
  live `exchange` for an event the session store receives, reading a session
  from its recording alone, the search, and both export formats.
- **Proxy:** the timing fields are present and ordered on both parts.
- **Terminal UI:** rendering with ratatui's `TestBackend`
  ([Testing-TUI-with-Ratatui-TestBackend.md](Testing-TUI-with-Ratatui-TestBackend.md))
  covers lanes, the detail tabs, collapsing, search and the no-capture note.
  A CLI test runs `ah session traffic --ahr <fixture>` with `--list --json`
  and `--export har`.
- **WebUI (vitest):**
  - the view model: lanes, filters, URL state, and the live upsert;
  - the page renders a fixture list and detail;
  - the task page's `?at=` focus.

## Amendments to other specs

- [Halt-Discovery.md § LLM traffic capture in AHR](Halt-Discovery.md#llm-traffic-capture-in-ahr):
  the head carries `startedAtMs`, `respondedAtMs` and `endedAtMs`.
- [REST-Service/API.md](REST-Service/API.md): the four `llm-traffic` routes.
- [CLI/session.md](CLI/session.md): `ah session traffic`.

## What is left

- **In-flight exchanges.** The proxy publishes an exchange only when it
  finishes. Showing a hung request live needs an early publish of the request
  part, with a separate redaction pass, in
  `llm-api-proxy/src/traffic_capture.rs`.
- **Incremental AHR reads.** The no-broadcaster poll re-reads the whole
  recording when it grows.
- **One model per session on the server.** Every list, detail, search and
  export call rebuilds the session's view from its events, which re-parses and
  re-redacts every body, and each open stream keeps a view of its own. For a
  session holding hundreds of megabytes of traffic, that costs seconds of CPU
  per call. The fix is to cache one view per session, kept up to date
  incrementally.
- **Terminal reads replay the whole recording.** Each seek over REST reads and
  replays the session's recording from its start, and the terminal view waits
  for the answer. On a long live session with the Terminal tab open, each new
  exchange pauses the view briefly.
- **Live cursors.** A live exchange's `eventCursor` counts the events the
  stream has applied, so it can differ from the event's position in a
  history read later. The timeline link uses `startedAtMs`, not the cursor.
