# RAW LLM view: research and recommendation

<!-- cspell:words Braintrust colouring Gantt konghq mitmweb neighbours screenful seeked Timi wireshark Wireshark zoomable llmt taskdetails -->

Date: 2026-11-19. Scope: the task page's RAW LLM centre view (`raw-llm`,
TDP-AREQ24) and the `/traffic/{id}` page, which both render
`webui/app/src/components/llm-traffic/LlmTrafficView.tsx` through
`LlmTrafficPanel` and `createLlmTrafficPageVM`.

Sources read: `LlmTrafficView.tsx`, `LlmTrafficPanel.tsx`,
`llm-traffic-services.ts`, `routes/(app)/traffic/[id].tsx`,
`pages/task-details/LlmTrafficTab.tsx`, `TaskDetailsPageView.tsx` (RAW LLM
wiring), `viewmodel/llm-traffic-vm.ts`, the shared filter language
(`webui/shared/src/lib/filter-language.ts`, `changes-query.ts`), and the specs
`LLM-Request-Capture.md` (captured data model, cost/cache accounting,
LRC-AREQ1..4) and `LLM-Traffic-Visualizer.md` (the view's own spec: data
model, threads and lanes, WebUI page, TUI keys, "What is left").

Screenshots (Storybook, 1400x900 and 1920x1000):
`story-pages-taskdetails--recorded-{claude-code,codex,feed-coverage}-raw-llm.png`,
`llmt-conv.png`, `llmt-Request.png`, `llmt-Response.png`, `llmt-Timing.png`
in `~/wt/.tmp-ux-home/`.

---

## 1. Critique of the current view

What it gets right, and should keep:

- The data model is good. Threads (main, sub-agent N, aux N), fork/join,
  per-exchange usage incl. cache read/write and reasoning, `stopReason`,
  `toolCalls`/`toolResults`, `requestBytes`/`responseBytes`, `redactions`,
  `state` (complete / incomplete / error / partial), ms timing with a
  precision flag, `api` kind, the parsed conversation and the rebuilt
  streamed response. Most weaknesses below are presentation, not data.
- The lane gutter (git-graph style) is a genuinely good idea for sub-agents and
  is shared with the TUI.
- URL-held filters and selection (`?x=`), HAR/JSONL export (opens in Chrome
  DevTools, mitmweb, claude-trace), the honest empty/availability wording
  (LTS-AREQ1), the cap and metadata-only banners.

What is weak (observed in the screenshots, at the real centre-column width):

1. **Layout does not fit its container.** The view was designed as a full
   page and is dropped unchanged into the centre column (about 550 px at
   1400 px, 800 px at 1920 px). The list and the detail split 50/50 with
   `flex-1` each, so at 1400 px every row is cut after the model column
   ("claude-"), and status, duration, tokens, tools and the preview, the
   columns that make a row worth scanning, are never visible. At 1920 px the
   status column is cut at "200". The detail's tab strip clips "Timing" to
   "Timi", and the "Show in session timeline" link wraps into four lines.
2. **Hierarchy.** An `<h1>LLM traffic</h1>` plus the raw session id repeat
   what the page header and the RAW LLM tab already say. The toolbar takes
   two lines: a body search, three native `<select>`s, two checkboxes and two
   underlined links. That is five unlabeled controls of equal weight above
   the content.
3. **Inconsistent with the WebUI.** Native `<select>`s and checkboxes (OS
   popups, not the shared `.popup-surface`), underlined text links for
   export, underline-and-bold tabs that look like no other tab strip on the
   page, `bg-surface-card` inputs and a `bg-surface-elevated` selected row
   on a page that otherwise uses one background.
4. **Filtering is a second, different language.** The sidebars have one
   filter language (`key:value`, `#`/`@`/`!` sigils, `-` negation, `?` key
   menu, chips, completion: `filter-language.ts`, `HistorySearch`). RAW LLM
   has a free-text box that searches bodies server side plus five ad hoc
   controls. The spec's `tool` filter has no control at all. There is no
   filter on duration, tokens, size, status code, stop reason, or "has
   thinking"/"has error result".
5. **Scanning.** Rows are 28 px with the time as the first visible text, then
   the thread label in bold, which repeats on every row ("main main main").
   Tokens are shown as `in/out` with no cache split, which is the dominant
   number for Anthropic (a 100-token "input" can sit on a 90 K cached prompt).
   No cost, no context size, no size bar, no per-row prompt growth, no
   aggregate (total tokens/cost/time for the visible set). Nothing ever
   distinguishes the main agent's "big" turns from aux probes except the
   label.
6. **Request/response inspection is a text dump.** Request and Response are
   a header table plus one `<pre>` of pretty JSON (88 KB for an ordinary
   Claude Code request) or the raw SSE text. No JSON tree, no folding, no
   pretty/raw toggle, no copy, no find-in-body, no line numbers, no
   word-wrap toggle. Headers and body share one scroll, so the body starts
   below a screenful of headers on some providers.
7. **Streaming.** The SSE response is shown only as raw `event:/data:` text
   with long JSON lines wrapped. There is no event table (type, index, time,
   delta) like Chrome's EventStream tab, no "assembled" vs "events" split, no
   per-event timing (time to first token, inter-token gaps), and the
   `eventCount` is a footnote.
8. **Conversation tab.** Sections are flat, each a bold line with a `▸`.
   Roles are distinguished only by a text prefix ("user · text"), all
   previous messages collapse into one text blob of first lines, tool calls
   and their results are not paired, and the response is visually identical
   to the request. Most importantly, it does not answer the question an
   operator asks of turn N: **what is new since turn N-1?** In a coding agent
   every request resends the whole history, so the useful view is the delta.
   (The Storybook fixtures have no parsed `conversation`, so all three
   stories show "The request has no parsable body" and the most important tab
   is never seen in review; see `stories/fixtures/recorded/README.md`.)
9. **Timing.** A definition list of clock times. No bar showing wait vs
   receive (TTFB vs streaming), no position relative to neighbours, no
   waterfall of concurrency even though the data (ms precision, threads) is
   there.
10. **Tokens and cost.** No cost anywhere in the view, although the session
    already computes it (`ah_llm_cost`, LRC-AREQ1/2) and the status row shows
    `$` and `ctx %`. No cache hit indicator per row, no context-window
    occupancy per main request (LRC-AREQ3).
11. **Long bodies.** Everything is rendered into the DOM at once
    (`max-h-[32rem]` per section, unbounded `<pre>` for Request/Response). A
    session of hundreds of exchanges with 100 KB+ requests will be slow, and
    the list itself is not virtualized.
12. **Keyboard.** None in the WebUI view, while the TUI has `j/k`, `/`, `1-5`,
    `e`, `a`, `t`, `f`, `o`. The RAW LLM view should share those.
13. **Cross-linking.** "Show in session timeline" navigates to
    `/tasks/{id}?at=` (leaving RAW LLM for GUI) rather than being a peer
    switch; there is no "this moment in TUI" (the Terminal tab is a static
    grid snapshot), and the GUI feed's LLM request card has no "open in RAW
    LLM" back-link.
14. **States.** Loading is one centred grey line; the detail's error is a raw
    `String(error)`; no in-flight rows (a hung request is invisible: "What
    is left"); "live" is a small pill with no follow toggle.

---

## 2. Findings per tool

Collected by web research on 2026-11-19. Where no official page could be
fetched, the finding is marked _(unverified)_.

### 2.1 Chrome DevTools Network panel

Sources: <https://developer.chrome.com/docs/devtools/network/reference> ,
<https://developer.chrome.com/docs/devtools/network>

- **Table.** The default columns are Name, Status, Type, Initiator, Size, Time
  and Waterfall. You right-click the header to add columns, including any
  response header as a column, and click a header to sort. _Why it works:_
  the user decides how dense the table is, and provider headers such as
  request-id or rate-limit can become columns.
- **Filter.** Terms are `property:value` and are ANDed: `status-code:`,
  `method:`, `domain:` (with a `*` wildcard), `mime-type:`, `larger-than:1k`,
  `has-response-header:` and `is:running`. A leading `-` negates a term and
  an Invert box negates the whole filter. Values autocomplete from captured
  traffic, and type chips (Fetch/XHR, WS, …) sit beside the box.
  _Why it works:_ the grammar is small and you discover it by typing. The
  chips cover coarse filtering and the text covers precise filtering.
- **Waterfall** can be sorted by start, response, end, duration or latency.
  A light segment shows waiting (TTFB) and a dark one shows download, with a
  phase breakdown on hover. Dragging across the overview filters by time.
- **Detail tabs:** Headers (with "view source"), Payload, Preview, Response
  (with a Format button), Timing, and EventStream for SSE (a table of
  events, filterable by regex).
- **Search is separate from filter** (Ctrl+F). It searches headers and
  bodies, highlights matches in the list and in the body, and has case and
  regex toggles.
- **Copy and export:** Copy as cURL or fetch, for one request or for all
  _filtered_ requests. HAR export strips Cookie and Authorization by
  default. A status bar shows the count and size of what is visible, and an
  optional "big request rows" mode shows two lines per row.

### 2.2 Firefox Network Monitor

- **Filter keywords** are like Chrome's, plus `size:` and `regexp:`, with `-`
  negation and keyword autocomplete. Right-click toggles columns, and
  double-clicking a divider auto-fits the column. A **"turtle" badge** marks
  responses that waited longer than 500 ms, so an outlier is visible
  without sorting. A search sidebar searches headers and bodies.
  <https://firefox-source-docs.mozilla.org/devtools-user/network_monitor/request_list/index.html>
- **Detail:** every section has a Raw toggle (formatted vs plain), and JSON
  shows as a collapsible tree by default. **JSON Lines shows one collapsible
  entry per line, and a bad line gets an inline error without breaking the
  others.** That is the right model for SSE `data:` lines. Tabs appear only
  when they apply. There is also Copy all and Edit-and-Resend.
  <https://firefox-source-docs.mozilla.org/devtools-user/network_monitor/request_details/index.html>
- **SSE:** the Response tab becomes a message table. Data and Time show by
  default, and Size, Event Name, Last Event ID and Retry can be toggled on.
  It has a text filter, and the selected message shows below as JSON or raw.
  <https://firefox-source-docs.mozilla.org/devtools-user/network_monitor/inspecting_server-sent_events/index.html>

### 2.3 Wireshark

- **Three panes:** the packet list, the details tree and the bytes pane.
  Arrows navigate the list, and Ctrl+Up/Down works from anywhere.
  <https://www.wireshark.org/docs/wsug_html_chunked/ChUsePacketListPaneSection.html>
- **Related-packet glyphs** in the first column mark the request, the
  response and the other members of the selected conversation, with a
  dashed line linking members that are not adjacent. This maps directly to
  "this tool_use is answered in exchange #15". Same page.
- **Intelligent scrollbar:** a minimap of row colours over the whole capture.
  The **No.** column keeps the original number under a filter, so a packet
  can be cited by number. Same page.
- **Computed values are bracketed** (`[Time since request: 0.21s]`) and link
  to the related packet, which separates analysis from wire data.
  <https://www.wireshark.org/docs/wsug_html_chunked/ChUsePacketDetailsPaneSection.html>
- **Display filters** support `== != contains matches`, `and/or/not`,
  `in {…}` and `len()`. They hide rows and never change the capture.
  <https://www.wireshark.org/docs/wsug_html_chunked/ChWorkBuildDisplayFilterSection.html>
- **Coloring rules** are filters mapped to colours, where the first match
  wins. Ctrl+1..9 temporarily colours a conversation.
  <https://www.wireshark.org/docs/wsug_html_chunked/ChCustColorizationSection.html>
- **Follow Stream** rebuilds a conversation as one transcript, with client
  and server in two colours. It has direction and encoding selectors,
  "Filter out this stream", and Back, which restores the previous filter.
  <https://www.wireshark.org/docs/wsug_html_chunked/ChAdvFollowStreamSection.html>

### 2.4 Postman, Insomnia, Bruno

- **Postman:** a body type selector (JSON/XML/HTML/Raw/Hex/Base64) and a
  Preview tab. **The time and size are badges whose hover shows a per-stage
  timing graph or the headers vs body split**, so the numbers stay compact
  and the detail is on demand. A JSONPath filter on the body shows its state
  by colour (no result, invalid, active). SSE events stream into a list you
  can search. <https://learning.postman.com/docs/sending-requests/response-data/responses/>
- **Bruno:** an Editor (formatted) vs Preview toggle, a JSONPath funnel that
  appears only for JSON bodies, and Copy, Download, Clear and Change layout.
  <https://docs.usebruno.com/send-requests/res-data-cookies/res-data>
  Its **Timeline tab** lists every HTTP call a run made, with context badges
  (`main`, `sendRequest`), and colours request and response sections
  differently. <https://docs.usebruno.com/send-requests/res-data-cookies/debugging/timeline>
- **Insomnia:** a JSONPath/XPath response filter and "Save raw response"
  _(unverified: the docs redirect to developer.konghq.com)_.

### 2.5 Charles, Proxyman, mitmproxy, HTTP Toolkit

- **Charles:** a Structure view (a tree by host and path) and a Sequence view
  (chronological). Body viewers are Text, Hex, JSON, XML tree and the
  original compressed bytes.
  <https://www.charlesproxy.com/documentation/using-charles/requests-responses/>
- **Proxyman:** multi-row filters combined with AND/OR over URL, header,
  body, status, duration and size.
  <https://proxyman.com/docs/advanced-features/multiple-filters>
  **Diff:** ⌘Y adds a request to a "Diff pool", then you pick left and right.
  It shows side-by-side or unified, and exports a unified diff.
  <https://proxyman.com/docs/advanced-features/diff>
  **jq filters** work on JSON bodies, and **a jq expression can define a
  list column** (for example `.usage.output_tokens`).
  <https://proxyman.com/docs/basic-features/jq>
- **mitmproxy:** filter expressions `~u ~m ~c ~d ~b ~bq ~bs ~h ~t`, `~q` (no
  response yet) and `~e` (error), with `! & |` and parentheses.
  <https://docs.mitmproxy.org/stable/concepts/filters/>
  The console is keyboard-only: `>>` marks the focused flow, Enter opens it,
  ←/→ switch panes, `q` backs out, `?` shows help everywhere, and `:` opens a
  command bar. <https://docs.mitmproxy.org/stable/mitmproxytutorial-userinterface/>
  Its options include `content_view_lines_cutoff` (512 lines by default, then
  "show all"), `console_focus_follow` (follow new flows), `view_order` and
  `console_layout` (single, horizontal or vertical split).
  <https://docs.mitmproxy.org/stable/concepts/options/>
- **HTTP Toolkit:** a list and a detail of **collapsible cards**, where an
  expanded body card fills the pane. Each row has a category colour bar, a
  coloured method, and a spinner while pending. The filter grammar includes
  `status!=200`, `bodySize>=1000`, `header[...]^=`, `not()` and `or()`. Plain
  text skips bodies for speed, and `contains()` searches bodies explicitly.
  Pinned rows survive Clear, and multi-select turns the pane into a summary
  with bulk actions. The body viewer is a read-only Monaco editor with
  folding and search. <https://httptoolkit.com/docs/reference/view-page/>

### 2.6 LLM observability

- **Langfuse:**
  - A Tree/Timeline toggle with the same metrics in both.
    <https://langfuse.com/changelog/2025-03-19-new-trace-view>
  - **The available tools are listed and numbered at the top of a
    generation. The tools it called show their arguments and call ids under
    matching numbers, and each expands to its schema.** A Log view joins all
    steps into one page, so the browser's find works across the trace.
    <https://langfuse.com/changelog/2025-11-05-langfuse-for-agents>
  - The timeline fits the trace to the screen, with scroll to pan, ⌘-scroll
    to zoom, double-click to zoom to a span, and labels that appear as you
    zoom in. <https://langfuse.com/changelog/2026-08-28-responsive-timeline>
  - An agent graph collapses repeated steps into one node with a count.
    <https://langfuse.com/docs/observability/features/agent-graphs>
- **LangSmith:**
  - Trajectory (`T`) and Details (`D`) views. Trajectory groups each turn
    into the model's response, its tool calls and their results, with a
    metadata row (tokens, cost, model).
  - Thinking shows as a collapsed "Thought". Parallel tool calls are grouped.
  - A per-provider message parser (`anthropic`, `completions`, `responses`).
  - Selecting text offers "Add filter" or "Exclude".
  - <https://docs.langchain.com/langsmith/view-traces>
- **Helicone:**
  - A request table with model, status, cost, prompt, completion and total
    tokens. Custom properties become columns and filters, and requests can
    be queried with SQL.
    <https://docs.helicone.ai/features/hql> ,
    <https://docs.helicone.ai/features/advanced-usage/custom-properties>
  - Session paths (`/task/research/web_search`) build a hierarchy, and a
    duration chart is coloured by path.
    <https://docs.helicone.ai/features/sessions>
- **Braintrust:**
  - Spans, Thread and Timeline views. **Timeline bars can be scaled by
    duration, tokens or cost**, and the view shows cached tokens and the
    cache hit rate per span.
  - Field formats are Pretty, JSON, YAML, Tree and LLM / LLM Raw, remembered
    per field type.
  - Find can be scoped to the span or to the whole trace. `W` expands or
    collapses every turn. A parent's cost is the sum of its children's.
    <https://docs.braintrust.dev/observe/examine-traces>
  - **Diff mode:** a base→comparison toggle, an inline character-level diff
    (side-by-side optional), and deltas coloured green or red that filter
    when clicked. <https://docs.braintrust.dev/evaluate/compare-experiments>
- **Arize Phoenix:**
  - Tool call and result ids sit in collapsible, copyable headers.
    <https://arize.com/docs/phoenix/release-notes/04-2025/04-15-2025-display-tool-call-and-result-ids-in-span-details>
  - Kind icons (LLM, tool, agent), and latency, tokens and cost in the
    details. An Attributes tab shows the raw JSON, and tool spans link to
    their parent LLM span.
    <https://arize.com/docs/phoenix/cookbook/tracing/openinference-best-practices>
  - Panels load lazily.
    <https://arize.com/docs/phoenix/release-notes/03-2025/03-27-2025-span-view-improvements>
- **W&B Weave:**
  - A trace tree with cost, latency and status per call.
  - **Scrubbers** step to the next call in time order, the next call of the
    same operation ("Peers"), the next sibling, or along the stack.
    <https://docs.coreweave.com/weave/guides/tracking/trace-tree>
  - **Compare** checked calls. The views are Summary, side-by-side and
    unified. A **"Diff only"** toggle hides unchanged rows, and numeric
    deltas can be shown as an absolute number, a percentage or a multiple.
    "Compare with previous" and "Compare with baseline".
    <https://docs.coreweave.com/weave/guides/tools/comparison>
- **OpenAI platform logs** _(unverified, community reports)_: separate tabs
  for Responses and Chat Completions, a list plus a chat-style detail, and
  Chat Completions are logged only with `store: true`.
  <https://community.openai.com/t/new-chat-completions-logs-feature-in-api-platform-data-retention-policy/1142319>
- **Anthropic Console Workbench** _(UI not covered by the fetched docs)_: a
  prompt editor with side-by-side output comparison, a test-case grid with
  `{{variables}}`, and versioned re-runs.
  <https://www.anthropic.com/news/evaluate-prompts> ,
  <https://platform.claude.com/docs/en/test-and-evaluate/eval-tool>

### 2.7 Cross-cutting lessons

1. A list and a detail pane with a draggable divider, and a "fill the pane"
   toggle for bodies.
2. A small `key:value` grammar with `-` negation and completion from the
   captured values. Next to it, a few chips for coarse filters. Body search
   is explicit, because it is slow.
3. Configurable columns, including ones derived from the body (Proxyman jq,
   Helicone properties), and a status bar that totals the visible set.
4. Badges and row colours for anomalies (Firefox turtle, Wireshark colouring,
   HTTP Toolkit spinner), so the problem rows show without sorting.
5. Visible request/response and call/result links (Wireshark glyphs,
   Phoenix parent links, Langfuse numbered calls).
6. Three renderings of a body: chat, pretty/tree and raw, with the choice
   remembered per viewer.
7. In the chat view, the system prompt and tool list are collapsed and
   numbered, and thinking is collapsed. Tool calls carry their arguments and
   a copyable id.
8. SSE as an event table next to the assembled message, with one bad event
   never breaking the rest (Firefox, Chrome).
9. A per-row waterfall that separates TTFB from streaming, and a zoomable
   timeline that can be scaled by tokens or cost.
10. Search is separate from filter.
11. Diff against the previous request ("Diff only", deltas shown as absolute
    and as a percentage). This matters most for agent loops.
12. Truncate on the first render and offer "show all", fold JSON by default,
    and load panes lazily.
13. Mark computed values (cost, reconstructed text) as computed, apart from
    wire data.
14. Safe export (cURL, HAR, a Markdown transcript) with secrets stripped by
    default.
15. Keyboard first: arrows, Enter and `q`/Esc, `?` for help, a follow toggle
    for live traffic, and pins.

---

## 3. Recommendation

### 3.1 Principles (what the tools teach, applied to us)

1. **One dense, sortable table is the spine; the detail is a pane, not a
   page** (Chrome, Firefox, Wireshark, Proxyman, Helicone, OpenAI logs). The
   list must keep its scanning columns visible at the centre column's
   width, so the detail cannot take a fixed half of it.
2. **The default reading of an LLM call is a chat transcript, not JSON**
   (Langfuse, LangSmith, Weave, Phoenix, OpenAI logs, Workbench); raw is one
   click away with a pretty/raw toggle (Postman, Chrome Preview vs
   Response).
3. **For agent loops the question is "what changed since the previous
   turn"** (Braintrust diff mode, Weave "compare with previous" and "Diff
   only", Proxyman's diff pool). Show the delta first and the full prompt on demand.
4. **Timing is drawn, not listed** (Chrome waterfall and Timing tab, Langfuse
   and LangSmith timelines, Phoenix span bars): a per-row duration bar with
   the TTFB part shaded is enough in the list; a full waterfall is a mode.
5. **One filter language, typed, with completion and chips** (Chrome's
   `key:value` and `-` negation, Wireshark display filters, mitmproxy `~`
   expressions); quick toggles are just pre-filled terms of it.
6. **Keyboard first** (Wireshark, mitmproxy, our own TUI).
7. **Never render a huge body eagerly** (mitmproxy's 512-line cutoff, Phoenix's lazy
   panels, Braintrust's diff cap, HTTP Toolkit's Monaco viewer).

### 3.2 Layout

The centre column is narrow (550-800 px) and is the only place this view
lives on the task page. Use a **responsive master/detail**:

- **Wide (container >= ~900 px, or the `/traffic/{id}` page):** list on the
  left, detail on the right, a draggable splitter, list default 45%,
  min 360 px. Width stored per viewer (localStorage).
- **Narrow (the usual centre column):** **stacked**: list on top, detail
  below with a horizontal splitter (default 40/60), like Chrome DevTools when
  docked narrow ("Use large request rows" off, details below). A
  `maximize detail` toggle (`z`) hides the list, leaving a one-line
  "◀ #7 of 23 ▶" strip so `j/k` still walks the exchanges.
- Decide by a `ResizeObserver` on the container, not the viewport, because
  the centre column changes with the sidebars.

Waterfall/timeline: **a column, not a mode, first.** Each row gets a 60-120
px "time" cell drawn as a bar on the session's time axis (or on the visible
window), with the waiting part (start to `respondedAtMs`) darker and the
streaming part lighter, like Chrome's Waterfall column. Overlap between
threads then shows up as stacked bars beside the lane gutter, which is
exactly what concurrency looks like. A full-height **Timeline mode**
(Langfuse/LangSmith-style horizontal Gantt grouped by thread lane, zoomable)
is worth adding later for sessions with many sub-agents; the trade-off is that
a Gantt wastes rows for a mostly sequential main thread, and the operator's
common question ("what did turn N send") is answered by the table.

### 3.3 The list

Row height 24 px, monospace numbers right-aligned, one line. Columns, in
order of priority (low-priority ones drop first as the container narrows;
a column chooser in a `.popup-surface` menu on the header, as in Chrome's
right-click on the header):

| col     | content                                                                                | notes                                   |
| ------- | -------------------------------------------------------------------------------------- | --------------------------------------- |
| lane    | the existing gutter                                                                    | keep; compact to 10 px per lane         |
| #       | `seq`                                                                                  | stable, citeable ("turn 14")            |
| time    | `+12.3s` relative to session start by default; absolute `HH:MM:SS.mmm` on hover/toggle | Wireshark's time-format choice          |
| thread  | coloured chip only when it changes from the previous row, or when not `main`           | stops "main main main"                  |
| model   | short name (`sonnet-4.5`, `gpt-5.1-codex`), full on hover                              | reuse the feed card's short model names |
| status  | `200`, `529`, `ERR`, `⋯` in flight; colour by `state`                                  | Chrome's red rows for errors            |
| prompt  | total prompt tokens (`input + cacheRead + cacheWrite`) with a small cache-hit bar      | the number that matters for Anthropic   |
| Δ       | prompt growth vs the previous exchange of the same thread (`+2.1k`)                    | the agent-loop signal                   |
| out     | output tokens (+ reasoning, in a muted suffix)                                         |                                         |
| cost    | `$0.012` API-equivalent, from `ah_llm_cost`                                            | Helicone/Langfuse column                |
| dur     | duration, with the bar (TTFB shaded)                                                   | Chrome waterfall in a cell              |
| summary | tool chips (`Read`, `Bash ×3`, `Task`) then the preview text, muted                    |                                         |

- Sortable by clicking a header (default: time). Sorting by cost, prompt or
  duration finds the expensive turn in one click.
- Footer (sticky, one line, like Chrome's status bar): `23 of 41 exchanges
· 1.2M prompt (87% cached) · 18k out · $0.41 · 3m12s in calls` for the
  visible set, so a filter is also an aggregation.
- Errors: the whole row in the danger tint, as Chrome and Proxyman do; a
  `partial` / `incomplete` row has a warning tint. Selected row: the shared
  selection style used by the sidebars, not `bg-surface-elevated`.
- Badges, Firefox-turtle style: slow TTFB, `max_tokens` stop, cache miss
  on a main-thread request (prompt mostly uncached), retried call. Selecting a
  row marks related rows in the first column, Wireshark-style: the exchange
  whose request carries this row's tool results, and the one that called the
  tools this row answers.
- Computed numbers (cost, Δ, cache %) are visually marked as derived (muted,
  tooltip "computed"), as Wireshark brackets computed fields.
- Non-inference traffic hidden by default (as now), shown greyed when
  included.
- Group-by-thread toggle (Langfuse sessions, Helicone sessions): collapse
  each sub-agent's run into one expandable row under the exchange that forked
  it, with its totals. The lane gutter stays for the flat view.

### 3.4 Filters: reuse the sidebar language

Replace the toolbar's search box, three selects and two checkboxes with
**one `HistorySearch`-style filter box** over a `FilterLanguageSpec` for
traffic (`webui/shared/src/lib/filter-language.ts`, the same parser, `?`
key menu, completion and chips). Keys:

| key                                       | sigil | matches                                                                                  |
| ----------------------------------------- | ----- | ---------------------------------------------------------------------------------------- |
| `thread`                                  | `#`   | thread label or kind (`#main`, `#sub-agent-2`, `#aux`)                                   |
| `model`                                   | `@`   | model substring (`@sonnet`)                                                              |
| `state`                                   | `!`   | `!error`, `!incomplete`, `!partial`, `!complete` (enumeration)                           |
| `tool`                                    |       | a tool called or answered (`tool:Bash`)                                                  |
| `status`                                  |       | HTTP status or class (`status:5xx`)                                                      |
| `stop`                                    |       | stop reason (`stop:max_tokens`)                                                          |
| `api`                                     |       | `anthropic-messages`, `openai-responses`, ...                                            |
| `has`                                     |       | `has:thinking`, `has:tool_error`, `has:image`, `has:cache_write`                         |
| `kind`                                    |       | `kind:inference` (default) / `kind:other`                                                |
| `tokens`, `prompt`, `cost`, `dur`, `size` |       | comparisons `>`, `<` (`prompt:>100k`, `dur:>10s`, `cost:>0.05`), Chrome's `larger-than:` |
| `body`                                    |       | server-side body search (today's `q`)                                                    |

`-` negates (`-#aux`, `-tool:Read`), free text matches the summary fields
and preview client-side and becomes a `body:` search on Enter. Mapping `@`
to model rather than account keeps account names out of the box; the
account stays in the detail only. The filter's text lives in `?q=` like the
sidebars. Search stays distinct from filter (Chrome, Firefox): `body:` narrows rows,
while `Ctrl+F` inside the detail finds and highlights within the body.
Next to the box, keep only two **quick chips** that toggle terms of
the same query (`!error`, `kind:other`), and an overflow menu
(`.popup-surface`) for Export HAR / JSONL and column choice. The extended
`!`/`#`/`@` meanings must be added to the language's documented per-surface
mapping (it already lets each surface map sigils to its own keys). Numeric
comparisons are a language extension (`enumerations` exists; a `numeric`
key class does not yet).

### 3.5 The detail pane

Header (always visible, one or two lines): `#14 · main · sonnet-4.5 · 200 ·
1.2 s (TTFB 340 ms) · 98.2k prompt (96% cached) +2.1k · 812 out · $0.014`,
then three icon buttons: **GUI** (focus the feed card at this moment), **TUI**
(switch the centre view to TUI seeked to `startedAtMs`), **Copy** (menu:
copy as cURL with redacted headers, request JSON, response JSON, exchange id,
deep link). `◀ ▶` step to the previous/next exchange **of the same thread**.

Tabs, in a tab strip styled like the page's other tab strips; numbers `1-6`
as in the TUI:

1. **Turn** (default). The delta view, the answer to "what did this turn do":
   - _Added to the prompt since the previous request of this thread_: the new
     messages only (typically the tool results of the last turn and any new
     user text / system reminders), each rendered as a chat block.
   - _Response_: the assistant's thinking (collapsed, with token count), text,
     and tool calls rendered as call cards `Bash  cmd: "cargo test"` with
     arguments as a JSON tree; each call links forward to the exchange that
     carries its result (`→ result in #15`) and each result back to its call.
   - A one-line banner when the prefix **changed** rather than grew (the
     system prompt, tools, or an earlier message differs, e.g. after
     compaction or a cache-busting edit): `Prompt rewritten: system prompt
changed (−1.2k), 14 messages removed. Show diff`. That is the cache-miss
     explanation the cost spec wants.
2. **Conversation**: the full request as a transcript. Role-coloured left
   rule (system / user / assistant / tool), not text prefixes. System prompt
   and tool definitions collapsed with sizes (chars and estimated tokens);
   tool definitions as a list of names, each expandable to its schema.
   Tool use and tool result paired visually (indented result under its call,
   matched by `toolId`). Earlier messages collapsed in groups ("12 earlier
   messages, 41k tokens") that expand **in place** to real blocks, not to a
   text blob. Long blocks clamp to ~12 lines with "show all (3,402 lines)".
3. **Request**: body as a **JSON tree** (collapsible, path on hover, copy
   value/path, expand-to-level `1/2/all`) with a **Tree | Pretty | Raw** toggle
   and a wrap toggle; headers in a collapsible section **above**, collapsed
   by default (Chrome's Headers tab shape) with "redacted" values marked.
   Find-in-body (`Ctrl+F` scoped to the pane) with match count.
4. **Response**: same viewer. For a streamed response, a sub-toggle
   **Assembled | Events**: Assembled is the rebuilt message as JSON; Events is
   Chrome's EventStream table: `# · +ms · type · index · data (one line)`,
   filterable by type (hide `ping`, collapse runs of `*_delta` into one row
   with the concatenated text), click to expand the event's JSON.
5. **Timing**: a horizontal bar like Chrome's Timing tab: queued/sent →
   waiting (TTFB) → streaming → end, with ms labels, precision noted when it
   is `s`; then the neighbours on the same axis (previous/next exchange of the
   thread, overlapping exchanges of other threads) as a mini waterfall; then
   the usage table (input, cache read, cache write by TTL, output, reasoning,
   cost per line) and the facts (route, transport, request/response bytes,
   redactions, provider request id).
6. **Diff**: request vs the previous request of the same thread (or any
   exchange picked with a "Compare with..." action, Braintrust style): a
   structural diff over messages (added / removed / changed blocks) with a
   textual diff inside a changed block; a summary line `+3 messages,
+2,104 tokens, system unchanged, tools unchanged`.

The **Terminal** tab moves out of the detail: the header's TUI button
switches the centre view to TUI at the moment, which is a live seek rather
than a static grid.

### 3.6 Huge bodies

- Virtualize the list (`@tanstack/solid-virtual` or a small windowing
  component) once it passes ~200 rows.
- Do not ship bodies in the list (already true). Fetch the detail on
  selection, cache the last N (LRU), prefetch the neighbours on `j/k`.
- JSON tree renders lazily: children are built on expand; strings over ~2 KB
  are clamped with "show 48 KB"; arrays over 100 items page in 100s.
- Pretty/Raw text uses a virtualized line viewer above ~200 KB, and over a
  hard cap (e.g. 5 MB) shows "Body is 12.4 MB: Download / Open raw" (Chrome,
  Postman and Bruno all bail out to download).
- The delta view usually keeps the rendered size small even when the request
  is 500 KB, which is another reason to make it the default tab.

### 3.7 Keyboard

Shared with the TUI (`LLM-Traffic-Visualizer.md` § "Terminal UI"), active
when focus is inside the view:

| key              | action                                                      |
| ---------------- | ----------------------------------------------------------- |
| `j`/`k`, `↓`/`↑` | next/previous exchange                                      |
| `J`/`K`          | next/previous exchange of the same thread                   |
| `n`/`N`          | next/previous error                                         |
| `Enter` / `Esc`  | focus detail / back to list (and close popups)              |
| `1`-`6`          | detail tabs                                                 |
| `/`              | focus the filter box; `Esc` leaves it                       |
| `e`, `a`, `t`    | toggle `!error`, `kind:other`, cycle thread (as in the TUI) |
| `f`              | follow newest (live)                                        |
| `g` / `T`        | show this moment in GUI / TUI                               |
| `c`              | copy menu                                                   |
| `z`              | maximize detail                                             |
| `[` / `]`        | collapse / expand all sections                              |

Register them with the page's shortcut help (`Ctrl+?`).

### 3.8 Links between views

- RAW LLM → GUI: the header's GUI button calls the page's
  `switchCenterView('activity')` with `focusTimestampMs = startedAtMs`
  (the mechanism `timelineFocusMoment` already uses), not a navigation.
- RAW LLM → TUI: `switchCenterView('terminal')` plus a seek of the recording
  to `startedAtMs` (or, for a live session, a note "live terminal; recording
  seek available after the session ends" until live seek exists).
- GUI → RAW LLM: the feed's `LlmRequestCard` gets an "open in RAW LLM"
  action that switches the centre view and selects the exchange
  (`?x=<exchangeId>`). TUI time → RAW LLM: select the last exchange started
  at or before the terminal's playback time.
- Keep all of it in the URL (`?view=raw-llm&x=...&q=...`) so a moment can be
  shared.

### 3.9 States

- **Loading (first)**: the table header and 8 skeleton rows, toolbar
  enabled; not a centred grey line.
- **Detail loading**: keep the previous detail dimmed with a thin progress
  bar under the header (no flash), as Chrome does.
- **Empty, nothing captured**: keep LTS-AREQ1's wording and sources, in the
  list area, with the config line as a copyable code chip.
- **Empty after filter**: "No exchange matches `!error tool:Bash`" with
  `Clear filter` and the count of hidden ones.
- **Metadata only**: the existing banner, but a single slim info strip; rows
  without bodies get a muted "no body" mark and the body tabs explain why.
- **Errors**: a load error replaces the list with the message and Retry; a
  detail error shows in the pane with Retry and the exchange id; never raw
  `String(error)` of an object.
- **Live**: a `● live` indicator with a **Follow** toggle (`f`), a "N new"
  pill at the bottom when not following (chat-app pattern), and in-flight
  rows (`⋯`, bar growing) once the proxy publishes request heads early
  ("What is left" § In-flight exchanges).
- **Cap reached / partial / redactions**: one-line strips and per-row marks.

### 3.10 Wireframe (centre column, narrow, stacked)

```
┌ RAW LLM ─────────────────────────────────────────────────────────────────┐
│ [ #main -tool:Read prompt:>50k ▾        ] [!error] [kind:other]  ● live ⋮│
├──┬───┬───────┬──────────┬────┬────────────┬──────┬─────┬──────┬─────────┤
│  │ # │ time  │ model    │ st │ prompt     │ Δ    │ out │ cost │ dur     │
├──┼───┼───────┼──────────┼────┼────────────┼──────┼─────┼──────┼─────────┤
│● │ 11│ +41.2s│ sonnet4.5│200 │ 92.1k ▰▰▰▱ │ +1.8k│  640│ .011 │ ▒▒████ 2.1s  Bash  I'll run the tests…
│●╮│ 12│ +44.0s│ sonnet4.5│200 │ 94.0k ▰▰▰▱ │ +1.9k│  210│ .009 │ ▒██ 0.9s     Task  Launching a sub-agent…
││●│ 13│ +44.1s│ haiku4.5 │200 │  8.2k ▱▱▱▱ │  new │  402│ .002 │ ▒███ 1.4s    #sub-agent-1  Grep  Searching…
│▶●│ 14│ +46.0s│ sonnet4.5│529 │ 96.1k ▰▰▰▱ │ +2.1k│    – │   –  │ ▒ 0.3s       overloaded_error          (red row)
│●╯│ 15│ +49.7s│ sonnet4.5│200 │ 97.3k ▰▰▰▱ │ +1.2k│  812│ .014 │ ▒▒███ 1.2s   Edit  Updating src/utils.rs
├──┴───┴───────┴──────────┴────┴────────────┴──────┴─────┴──────┴─────────┤
│ 15 of 15 · 1.21M prompt (87% cached) · 18.4k out · $0.41 · 3m12s        │
╞═════════════════════════════ drag ═══════════════════════════════════════╡
│ ◀ #14 ▶  main · sonnet-4.5 · 529 overloaded · 0.3s · 96.1k (+2.1k)  GUI TUI ⧉ │
│ [1 Turn] 2 Conversation  3 Request  4 Response  5 Timing  6 Diff        │
├──────────────────────────────────────────────────────────────────────────┤
│ ADDED SINCE #11 (+2.1k tokens)                                           │
│ ┃ tool result · Bash (toolu_…9f)                       ↖ call in #11     │
│ ┃   running 12 tests … test result: ok. 12 passed                        │
│ ┃   … show all (214 lines)                                               │
│ ┃ user · <system-reminder> (collapsed, 340 tokens)                       │
│ RESPONSE                                                                 │
│ ┃ error · overloaded_error: Overloaded              retried as #15 →     │
└──────────────────────────────────────────────────────────────────────────┘
```

Wide variant (`/traffic/{id}` or a wide centre column): the same two parts
side by side with a vertical splitter; the list then also shows the absolute
time and the preview column at full width.

### 3.11 Implementation notes (SolidJS, this codebase)

- Split `LlmTrafficView.tsx` (583 lines) into `TrafficToolbar`,
  `TrafficTable` (+ `TrafficRow`, `LaneGutter`, `DurationBar`),
  `TrafficFooter`, `ExchangeDetail` (+ `TurnTab`, `ConversationTab`,
  `BodyViewer` with `JsonTree`, `SseEventsTable`, `TimingTab`, `DiffTab`).
  Keep the view stateless as today; selection, filter text, sort, columns
  and split size go through the VM / URL.
- New pure VM functions beside `conversationSections`: `turnDelta(prev,
detail)` (prefix match over messages, with the "rewritten" case),
  `messageDiff(a, b)`, `sseEvents(body)` (parse `event:/data:` with offsets
  and, when the capture records them, times), `visibleTotals(rows)`,
  `promptTokens(usage)`, `trafficFilterSpec` for the filter language. The
  delta needs the previous exchange's detail: fetch it alongside (cached), or
  better, add a server field `promptDelta {addedFromMessage, changedPrefix}`
  computed by `ah-llm-traffic`, so the TUI gets it too.
- Cost per exchange: add `costUsd` (API-equivalent) to the exchange summary
  from `ah_llm_cost`, not a WebUI price table.
- Use `.popup-surface` for every menu (columns, export, copy, `?` key menu)
  and the page's existing tab-strip classes; no native `<select>`.
- Fix the Storybook fixtures so the stories carry a parsed `conversation`
  and `responseContent` (or serve the detail through the real Rust
  assembler at record time); otherwise the default tab cannot be reviewed.
  Add stories at 550 px and 1100 px container widths, an error row, a
  partial row, a 500 KB body, and a live/in-flight state.
