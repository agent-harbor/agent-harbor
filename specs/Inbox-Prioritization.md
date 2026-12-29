<!-- cspell:ignore throught -->
<!-- cspell:words WNOTES -->

# Inbox Prioritization

> **Status:** ☐ Proposed, 2026-10-13; navigation, familiarity and drafts added
> 2026-10-21. Implemented so far: session priority, the
> surface catalog and warmth function, the REST server's warmth estimate, and
> the next-item selector serving `GET /api/v1/inbox` with `SessionCacheExpiring`
> (milestones M0 to M2 and M4 of
> `milestones/2026-10-14-Inbox-Prioritization.milestones.org`). Option names,
> the recency boost, the four priority levels and the no-money UI rule were decided
> on 2026-10-13 (the money rule amended on 2026-11-25, WUI-REQ1); keeping a cache warm through a fork is under investigation
> ([Keeping the cache warm](#keeping-the-cache-warm-experimental)).

## Overview

The Input-Required inbox ([WebUI PRD](WebUI-PRD.md#input-required-modal)) collects
every session that waits for the user: a blocked question, a turn that ended
awaiting instructions, a permission gate, a login request, an async feedback
request. Today it is ordered by urgency class and then by age, so the user works
through it in arrival order.

Two things should change that order:

1. **Session priority.** The user marks some sessions as more important than others,
   and answers them first.
2. **Cache warmth.** A stopped session whose provider prompt cache is still alive
   resumes at a fraction of the cost of one whose cache has expired: 10 to 80 times
   less for the input of the next turn on most token-billed surfaces
   ([Prompt Caching → Cache Lifetime by Surface](3rd-Party-Agents/Prompt-Caching.md#cache-lifetime-by-surface)).
   While the cache is warm, the session's priority is temporarily raised.
3. **Recency.** A session that stopped moments ago is easier to answer, because the
   user's memory of it is fresh. It gets the same temporary raise for a short
   window, whatever its billing.

This document specifies the session priority, the cache-warmth estimate, the
**next-item selector** that combines them, and a cache-aware timing mode for the
existing auto-answer mechanism
([Agent Question Automation](Agent-Question-Automation.md#answering-policy-the---auto-answer-knob)).

☐ Proposed (2026-10-21) on top of that: the inbox is not a separate screen but
**Next and Prev beside the notifications icon** (in the WebUI since 2026-11-19 the
bell and a **Next in inbox** button in the status bar, with Prev on a key) that walk
the selector's order through each item's own page ([Navigation](#navigation-prev-and-next-beside-the-bell));
each item shows how much context the operator needs, from a model of
[the operator's memory of the session](#the-operators-memory-of-a-session); and a
manager's **draft answer** is shown on the item once it exists
([Drafts on the item](#drafts-on-the-item)).

## Goals

- The user can give any session a priority, at creation or later, from every
  surface that creates or shows sessions.
- For every stopped session, Agent Harbor estimates when its prompt cache expires and
  how much re-reading it would cost relative to a warm resume, using one
  implementation shared by the WebUI, the TUI and the Manager.
- The inbox's **Next** action takes the user to the item that should be handled
  first, and says why.
- Auto-answering can be timed against the cache deadline instead of only against the
  time since the question was asked.

## Non-goals

- Scheduling agent work. Priority orders the user's attention; it does not change
  how executors, queues or rate limits treat a session.
- Changing which questions may be auto-answered. That remains the Manager's mandate
  ([Manager-Agent.md → The mandate and the consent rule](Manager-Agent.md#the-mandate-and-the-consent-rule));
  this document only adds a timing mode.
- Extending a cache lifetime by provider configuration, such as asking Claude Code
  for a 1-hour cache. That is the agent's launch configuration, not inbox behavior.
- Showing money on inbox items (operator's decision of 2026-10-13). Provider
  prices are API prices, and what a subscriber pays is not their sum, so the
  inbox shows time left, never a cost, and the stake below is an internal
  ranking weight only. The product-wide rule this became,
  [WebUI-PRD.md § WUI-REQ1](WebUI-PRD.md#wui-req1), was amended by the
  operator on 2026-11-25: where a cost matters, money is shown in
  subscription-equivalent dollars, the estimate of what a subscriber pays that
  the separate plan delivered
  ([Credentials-Management.md § Plan cost](Credentials-Management.md#mas-plan-cost)).
  The inbox's signal stays time.

## Inbox Items

| Item                         | Agent state                | Cache at risk |
| ---------------------------- | -------------------------- | ------------- |
| Blocked question             | stopped, waiting on answer | yes           |
| Ended turn awaiting the user | stopped                    | yes           |
| Permission gate              | stopped                    | yes           |
| Login request                | stopped or degraded        | yes           |
| Expired login                | stopped, rotation runs     | yes           |
| Approval request             | stopped                    | yes           |
| Async feedback request       | still working              | no            |
| Budget approval required     | paused by budget           | yes           |
| Security approval            | stopped on the gate        | yes           |
| requirement approval         | the Manager waits          | no            |
| ☐ Interactive command        | a command waits on a TTY   | yes           |
| Call verdict to confirm      | none (the call has ended)  | no            |
| Unreviewed note              | none (no agent waits)      | no            |

Only a **stopped** session lets its cache age: a running agent keeps refreshing its
prefix with every request. The cache-warmth boost below therefore applies to every
kind but the async feedback request and the requirement approval. The recency boost applies
to the same kinds.

A budget approval is a session (or every session of a campaign, or of a higher
scope) that a hard spend circuit-breaker paused
([Spend-Circuit-Breakers.md](Spend-Circuit-Breakers.md) § "Smart Inbox Escalation
& Notification Routing"). Its item is `high`, or `urgent` when one of its sessions
is, and it says how long the prompt cache stays warm.

An approval request is an irreversible outward step an agent prepared and waits
to take (`Interactive-Login-Requests.md`, APR-REQ1). Its item shows what will
happen, the evidence and the expiry, and the person approves it, edits a text
step and approves it, or rejects it with a reason. Only a person holding the
request's category decides it, so the Manager never answers one on its own
authority (`Organizational-Context.md`).

☐ Proposed (2026-12-03, the operator: "under an active manager, I expect that
pretty much everything will be questions and approvals"; not built): three more
kinds, so that what a person must decide is in the inbox, not only on the
session's page.

- **Security approval** (`security_approval`; a launcher's broker parks the
  request and it travels as an `approval_required` session event of category
  `sudo` or `egress`, see
  [Sandboxing/Sudo-Broker.md § Approval transport](Sandboxing/Sudo-Broker.md#approval-transport)
  and [REST-Service/API.md § Inbox](REST-Service/API.md#inbox)): a sandbox privilege gate (sudo,
  [Sandboxing/Sudo-Broker.md](Sandboxing/Sudo-Broker.md)) or an egress gate
  (a domain, [Sandboxing/Egress-Broker.md](Sandboxing/Egress-Broker.md)) that
  stopped a command. Today these have their own routes
  (`/sessions/{id}/sudo-approvals`, `/sessions/{id}/domain-approvals`) and are
  not inbox items, so a person sees them only on the session's page. The item
  carries `security {gate: 'sudo'|'egress', requestId, summary}`; it is decided
  through the gate's own decision route, as on the task page.
- **requirement approval** (`areq_approval`; listed since 2026-12-05, on the Manager
  session behind the proposal, see
  [REST-Service/API.md § Inbox](REST-Service/API.md#inbox)): a requirement the Manager proposed that needs a
  person's approval ([Manager-Agent.md → FM-REQ40](Manager-Agent.md)), also shown
  under "Needs your approval" in the changes sidebar. The item carries
  `areq {key, title}`; approve, reject and reword use `/api/v1/areqs/{key}/…`.
  It is `normal`, `high` when the session it is listed on is high or urgent. The
  Manager's session keeps running, so no cache ages.
- **Interactive command** (`interactive_command`): a command the agent started
  that waits on a terminal prompt and was handed to a person
  ([Agent-Anti-Halting.md → AAH-REQ5](Agent-Anti-Halting.md#aah-req5-the-agent-hands-a-stuck-interactive-command-to-a-person-through-the-inbox-statusapproved)).
  The item carries `command {id, commandLine, classification, reason,
lastOutput, pty}`; the agent may be working or stopped, and a stopped agent's
  cache ages.

  Agreed 2026-12-04 between the ask-user lane and the inbox lane
  (tmux-ah-buttons): the item is folded from two session events (ICH1 D0).
  - `command_handed_to_person {command, ts}`, with the `command` block
    above, opens the item. Its id is
    `<sessionId>@<enteredAtMs>`, the form of every inbox item id, with
    `enteredAt` the event's `ts`. The id carries no command id, because the
    inbox reads the session back by splitting at the last `@`. One session's
    hand-overs never share a millisecond. When the session's own wait, or
    another of its items, already holds that millisecond, the item takes the
    next free one, so two items of a session never share an id. The
    recorder, its control socket and `ah agent ask-user` quote no item id:
    they name a hand-over by its session id, command id and `ts`, and a
    client takes the item's id from the inbox.
  - `command_returned {commandId, outcome, exitStatus?, lastOutput, ts}`
    closes the item of that command, whatever the `outcome` (`exited`,
    `handed_back` or `killed`). The end of the execution whose terminal
    holds the command (a final status, or a later execution's start; not a
    pause and its resume) closes it too.
  - A command item sits beside the session's own wait. A session that has
    stopped with a question and also has a command with a person has two
    items.

  The wire form is in
  [REST-Service/API.md § Logs and Events](REST-Service/API.md#logs-and-events),
  "Commands handed to a person".

A plan approval has no flow of its own today (an agent's plan is shown, never
approved), so it is not an inbox kind; a plan the agent asks to have approved
reaches the inbox as its blocked question.

A **call verdict to confirm** (`call_verdict`) is the verdict of a call that the
user has not yet confirmed or discarded
([Voice-Channel.md → The Prepared Call](Voice-Channel.md#the-prepared-call),
"How it ends"; [WebUI-PRD.md → WCALL-REQ5](WebUI-PRD.md#wcall-req5-after-the-call-the-verdict-is-reviewed-statusproposed)).

- **It does not await input.** No agent waits on it, so it is not one of the
  kinds that raise the desktop app's "needs input" notification
  ([Agent-Harbor-GUI.md → DAPP-REQ3](Agent-Harbor-GUI.md#dapp-req3-the-app-shows-the-configured-hub-like-the-hubs-own-webui),
  item 4), and it raises no `SessionCacheExpiring`.
- **It is ranked by the existing rules** ([Order](#order)). Its level is the
  priority of the session or conversation that raised the call, and `normal`
  when nothing did. It gets no cache or recency boost: it saves no cache. It
  sorts with the async feedback requests in rule 4, after the items whose
  agent is stopped.
- **Its identity is fixed at its origin**, as FM25's rule is for a wait (an
  id fixed where the item begins and carried by every copy,
  [A fleet's inbox through the local daemon](#a-fleets-inbox-through-the-local-daemon)).
  It is `verdict:<callId>` for a call's one verdict, and `verdict:<callId>/<n>`
  for item `n` of an inbox voice mode call. The server that held the call
  assigns it once, and no copy derives it again. In a fleet's inbox, the pair
  (`server`, `id`) identifies it, and a claim or a decision names one item on
  every server.
- **Only the user acts on it.** The user confirms, edits or discards it, on
  any surface. The Manager's evaluation scheduler neither claims it nor
  answers it; a verdict is a record of what the user said, and relaying it is
  the Manager's only after the user confirms it. A decision the user has
  delegated is recorded as made and never becomes an item.
- **It leaves the inbox** when it is confirmed or discarded, on any surface.
  A second confirm changes nothing.
- **What it shows.** Its explanation is "Call verdict · <the call's title>"
  and how long it has waited ("waiting 2 hours"). The item carries `call`
  (`callId`, `n`, `title`) and, when a session raised the call, `session`.

_Approved 2026-12-05 by ZK (call_verdict inbox kind)._

An **unreviewed note** (`unreviewed_note`) is a rough note the user has
not yet reviewed ([Communication-Channels.md → Rough Notes](Communication-Channels.md#rough-notes),
"Listing").

- **One item per note.** A note's item enters the inbox when the hub stores the note, and
  leaves when the note is reviewed or deleted, on any surface. The hub stores a note once its
  transcription has finished or failed, so an item never shows a transcript still pending, and
  a note's transcript does not change while the note is unreviewed (review edits the proposals
  distilled from it, not the note).
- **Its priority is set at creation.** The item takes the level of
  `[voice.notes] inbox_priority` (`low`, `normal` or `high`; default `low`) when the note is
  stored, and keeps it: changing the setting affects the notes captured afterwards.
- **It does not await input.** No agent waits on it, so it raises neither the desktop app's
  "needs input" notification nor a push, and no `SessionCacheExpiring`.
- **It is ranked by the existing rules** ([Order](#order)), with no cache or recency boost. It
  sorts with the async feedback requests in rule 4, after the items whose agent is stopped,
  and rule 6 puts the older notes first.
- **Many notes.** The items are not grouped. At the default `low`, a busy day of notes sits
  below every `normal` item, oldest first, so Next walks them in the order they were
  captured, after the waits of the agents. The Notes page shows them all at once.
- **Its identity** is `note:<note id>`, fixed by the hub that stores the note. A note id is
  the capturing client's UUID, so the item id contains no `@` and never reads as
  `<session>@<enteredAt>`. The hub keeps the capturing user with the note: an upload repeating
  an id is the same note only from that user, and another user's upload with it is refused
  ([API.md → Voice Input, TTS, and Calls](REST-Service/API.md#voice-input-tts-and-calls),
  `POST /api/v1/voice/notes`). In a fleet's inbox the pair (`server`, `id`) identifies it.
- **It belongs to no session.** Like a call verdict that no session raised, it has no
  `session`, and every client shows an item without one.
- **Only the user acts on it.** Opening it opens the Notes page focused on that note
  (`/notes?note=<note id>`,
  [WebUI-PRD.md → WNOTES-REQ1](WebUI-PRD.md#wnotes-req1-the-notes-page-lists-the-rough-notes)),
  on the hub that holds it. It cannot be claimed and has no Manager to stop: the Manager's
  evaluation scheduler skips it, and distilling runs on the user's request or schedule.
- **Whose inbox.** Notes are the user's own, so the item is in the inbox of the user who
  captured the note, within the organization that holds it. A read filtered to a project or
  scoped to a team does not list it. A fleet's inbox
  ([A fleet's inbox through the local daemon](#a-fleets-inbox-through-the-local-daemon))
  lists it when the daemon's credential for that server (`[servers.<name>]`) is the
  credential of the user who captured the note, and the merge keeps the item although it has
  no session to open.
- **What it shows.** Its explanation is "Note · <the start of its transcript>", or "Note ·
  couldn't transcribe", and how long it has waited ("waiting 2 hours"). The item carries
  `note` (`id`, `capturedAt`, `surface`, `excerpt`).

_Approved 2026-12-07 by ZK (mobile-pwa, unreviewed_note inbox item); the operator's decision:
"one item per note. The priority at creation should be configurable. low by default is
OK")._

## Session Priority

### Levels

A session has one of four priority levels:

| Level    | Meaning                                                                  |
| -------- | ------------------------------------------------------------------------ |
| `urgent` | Always first. Reserved for the user; nothing else raises a session here. |
| `high`   | Ahead of normal work.                                                    |
| `normal` | The default.                                                             |
| `low`    | Handled when nothing else waits.                                         |

Levels are discrete so that the order stays explainable ("high priority, cache
warm") and so that the cache boost can be defined as one step.

### Lifecycle

- A session's priority is set when it is created: from the request, else from the
  configured default, else `normal`.
- A fork, and a child session started by a session, inherits the parent's priority
  at creation and is independent afterwards.
- The priority can be changed at any time. The change is recorded as a
  `SessionEvent::PriorityChanged { from, to, by }` timeline event and broadcast over
  SSE, so every open view updates.
- Priority is stored on the session record and survives daemon restarts and session
  resumes. A local launch writes that record before its agent starts — a detached
  launch before its child, a recorded foreground launch before its recorder — so
  every session a session list or the inbox shows has one. A launch that is not
  recorded (`--no-record`, or `ah agent start`) runs inside a session record
  something else holds, when one exists: its launcher's or a remote server's,
  created with the level, or that of the task manager its recorder reports to.
  Under a recorder that reports to the local daemon, with no row yet, the launch
  registers the row with its own level and settles it when its agent exits or a
  stop signal ends the run
  ([CLI/server.md](CLI/server.md#signals-and-exit-status)). Run on its own it
  creates no session anything can list, so it cannot store a level: it validates
  the level and warns that it is not stored
  ([CLI/session.md](CLI/session.md#ah-session-new)).

### Surfaces

| Surface | Form                                                                                                                                                                   |
| ------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| CLI     | `--priority <urgent\|high\|normal\|low>` on `ah task`, `ah agent start` and `ah session new`; `ah session priority <session-id> <level>`                               |
| Env     | `AH_PRIORITY`                                                                                                                                                          |
| TOML    | `[inbox] default-priority = "normal"`                                                                                                                                  |
| REST    | `priority` on `CreateTaskRequest`; `PATCH /api/v1/sessions/{id}` with `{ "priority": "high" }`; `priority` on every session in list and detail responses               |
| WebUI   | A priority control on the session card menu, the task details header and the inbox item; in the inbox, keys `1`–`4` set `urgent` to `low` when no text field has focus |
| TUI     | On the dashboard, keys `1`–`4` set the focused card's session to `urgent` through `low` ([TUI Dashboard](#tui-dashboard))                                              |

The CLI flag is precedence-participating and follows the standard chain
([Configuration](Configuration.md)): CLI flags, then `AH_*` environment, then the
repo-user, repo, user and system layers. The default is applied after the layers
merge.

Session cards show a priority chip for every level except `normal`.

## Cache Warmth

### What is estimated

For each stopped session Agent Harbor keeps a `CacheWarmth` estimate:

```rust
pub struct CacheWarmth {
    pub state: WarmthState,              // warm | expiring | cold | neutral | unknown
    pub deadline: Option<DateTime<Utc>>, // when the cached prefix is expected to expire
    pub confidence: WarmthConfidence,    // exact | estimated | learned
    pub surface: Option<SurfaceId>,      // catalog row (below); None: no row matches
    pub ttl_secs: Option<u64>,
    pub anchor: Option<DateTime<Utc>>,   // start of the last session-tied request
    pub prefix_tokens: Option<u64>,
    pub stake: Option<Stake>,            // what expiry adds to the next turn (internal)
    pub source: Option<WarmthSource>,    // agent | provider | capture | learned | activity
                                         // (None: nothing to estimate from)
}

pub enum Stake {
    TokenEquivalents(u64), // token-billed surfaces, in base-input tokens
    PrefillSeconds(f64),   // local inference
}
```

- `warm` — the deadline is ahead by more than the reach margin (see
  [Next-Item Selector](#next-item-selector)).
- `expiring` — the deadline is ahead, but by less than the reach margin.
- `cold` — the deadline has passed, or an event invalidated the prefix.
- `neutral` — the surface does not bill by token, so timing changes nothing the user
  pays.
- `unknown` — the surface or the anchor cannot be determined.

The **confidence** comes from the surface's timer class in the
[lifetime table](3rd-Party-Agents/Prompt-Caching.md#cache-lifetime-by-surface).
A `capacity` surface (llama.cpp, vLLM, LM Studio) has no deadline. It is `warm`
while no other session has used the same model on the same server since the anchor,
and `unknown` otherwise.

### Anchor

The lifetime runs from the **start of the last session-tied request**: the
provider refreshes the entry when it processes the prompt, not when the response
finishes. Requests that do not extend the main conversation's prefix are not
anchors: those with `is_session_tied = false` on the `LlmRequest` event
([LLM Request Capture](LLM-Request-Capture.md)), such as titles, summaries, and
Claude Code subagents and forks, which run on their own 5-minute prefixes.

### Sources, in order of precedence

1. **Agent-reported.** Claude Code 2.1.251 and later reports the main
   conversation's cache to its status line: `prompt_cache.warm`, `ttl`,
   `expires_at` and `recache_tokens_if_cold`. Agent Harbor sets a status-line
   command in the settings it launches Claude Code with, and reads these fields.
   - **The command.** The launch puts `ah agent status-line` in the process
     settings (`--settings`), which outrank the user's, the project's and the
     local ones. It sends the fields to the session's recorder, which records
     each change as the session's `agent_cache_report` event. It then runs the
     status line the user configured (the local settings' over the project's
     over the user's) with the same input, and prints that output unchanged.
     The user's `padding` and `refreshInterval` carry over. A managed (policy)
     status line outranks the process settings, so where one is set, Claude
     Code runs it and nothing is reported. Claude Code also runs no status
     line of ours under a user-level `disableAllHooks`, a managed
     `allowManagedHooksOnly`, or in a workspace whose trust dialog was not
     accepted
     (<https://code.claude.com/docs/en/statusline#status-line-not-appearing>).
     An older Claude Code is launched unchanged. A launch with a tool allow-list
     loads no settings file (`--setting-sources ""`), so it chains no user status
     line, though it still reports. The user's status line runs as Claude Code
     would run it: its output is shown only when it exits 0, and one still
     running after 10 seconds is stopped and shows nothing. Claude Code runs a status line only in its interactive
     interface, so a `--print` launch (a non-interactive turn, such as the REST
     executor's) reports nothing, and the next source speaks.
   - **Freshness.** The report's `expires_at` is the deadline, with `exact`
     confidence, while no main-conversation request started after it. A later
     request is one the report does not describe, so the next source speaks
     until the agent reports again. `warm: false`, or no `expires_at` (the last
     response reported no cache tokens), is `cold`. A `neutral` surface stays
     `neutral`.
   - Any status line hides most of Claude Code's footer hints, so a session
     launched this way shows fewer of them than a plain `claude`.
2. **Provider-reported.** An explicit Gemini cache reports its `expireTime`.
3. **Captured traffic.** When the session's traffic passes through the capture
   ([LLM Request Capture](LLM-Request-Capture.md#implementation-status-ep14)),
   each request's `CacheObservation` gives the requested lifetime (Anthropic
   `cache_control.ttl`, OpenAI `prompt_cache_options.ttl`, Kimi
   `prompt_cache_options.ttl`), and its usage confirms whether the request hit,
   wrote or missed. The deadline is the anchor plus the lifetime; when the request
   states none, the surface catalog's default applies.
4. **Learned.** For a `learned` surface, the lifetime is fitted from observed pairs
   of (idle gap before a request, whether that request hit) for the same surface and
   model, across all sessions of the organization (an installation's single
   default organization locally; a hosted deployment never pools one tenant's
   timing into another's). Until 20 such pairs exist the catalog default
   applies, 5 minutes unless the table says otherwise.
5. **Activity only.** Without capture or agent reports, the anchor is the timestamp
   of the last agent activity event before the turn ended. That is later than the
   true anchor, so the deadline is moved earlier by the catalog's
   `activity-margin` and the confidence is at most `estimated`.

### Surface identification

The surface is identified from the provider host, the model, the agent and its
version, and the authentication mode of the session's credentials account
(subscription or API key), together with the account's plan and plan state and what
the anchor request itself asked of the cache (explicit markers or implicit caching,
OpenAI retention). The catalog is versioned data,
`crates/ah-llm-cost/data/cache-surfaces.toml`, beside the price table. Each row
names its match rules, mechanism, default lifetime, expiry semantics (sliding or
fixed), timer class, what a cold resume costs (tokens, latency or nothing), fork
keep-warm status and evidence. The loader refuses a row without evidence, an unknown
timer class, and match rules of two rows that one session could both match, so a
session is on at most one surface; a session no row describes is `unknown`. Its
rows mirror the lifetime table and are updated with it; a unit test keeps the two
in step.

Plan state can change the surface. A Claude Code subscription that starts drawing
on usage credits drops the main conversation to a 5-minute lifetime; Agent Harbor
reads that from the account's `RateLimitInfo` windows and re-evaluates the
estimate. The account draws on credits while a plan window is spent and its
`overage` window (`anthropic-ratelimit-unified-overage-*`, see
[Account Limits Dashboard](Account-Limits-Dashboard.md)) still allows requests.
That is the rule observed in the Claude Code 2.1.300 bundle: unified status
`rejected` with overage status `allowed` or `allowed_warning`. It has not yet been
checked against a live response.

### Invalidation

These make the cache `cold` regardless of the deadline:

- a model switch, an effort or thinking change, a tool-set change, or an agent
  upgrade in the session ([What Breaks Prefix Identity](3rd-Party-Agents/Prompt-Caching.md#what-breaks-prefix-identity));
- compaction. Claude Code 2.1.286 and later compacts an idle main conversation of
  200,000 tokens or more at about 90% of a 1-hour lifetime (about 54 minutes); for
  such a session the deadline is the expected compaction time.

### Stake

The stake is how much expiry adds to the next turn, measured without prices:

```text
stake = prefix_tokens × (cold_multiplier − warm_multiplier)
```

It is a count of **base-input-token equivalents**. `prefix_tokens` is the whole
prompt of the anchor request (cache reads, cache writes and uncached input). The
multipliers come from the price table (`crates/ah-llm-cost/data/price-table.toml`);
the cold multiplier is the write multiplier for the lifetime tier the session
uses. For a 150,000-token Claude Code prefix on a 1-hour cache that is about
292,000; on a request-, task- or seat-billed surface there is no stake and the
state is `neutral`. Local inference uses the expected prefill time instead, from
the observed prefill rate.

The stake only gates the boost and breaks ties. It is never shown. It deliberately
ignores price differences between models: the API price is not what a subscriber
pays, and comparing sessions on different models in dollars would mislead. When the
subscription-value plan exists, the stake can be weighted by it.

### Where it lives

`ah_llm_cost::warmth` computes `CacheWarmth` as a pure function of the session's
observations, the surface catalog, the price table and the current time. The REST
server, the Manager and the TUI all call it.

The REST server keeps the estimate on each session, recomputes it on every
`LlmRequest` event, status change and plan-state change, and publishes it as
`cacheWarmth` on session list and detail responses and as a `cache_warmth` SSE event
whenever the state or deadline changes. Clients count down from `deadline`
locally; the server does not push once a second.

How the REST server does it (`crates/ah-rest-server/src/cache_warmth.rs`):

- **Inputs.** The tracker is told of every event the session store publishes.
  A captured `LlmRequest` adds a request (its timestamp is the request's start,
  where the capture measured it); an agent activity event (thought, tool call or
  result, file edit or read, plan update, turn completion, or the agent parking
  for the user at the end of its turn) moves the activity-only anchor; a
  `model_selected` records the model the session selected at that time; a status
  change recomputes. A session the tracker has
  not seen is rebuilt from its history (the store's events and its recording)
  on its first event or read. A session list does not wait for that
  rebuild `[status:proposed]`: it carries the estimate of each listed session
  the tracker already holds, and lists one it does not hold yet without
  `cacheWarmth` while the tracker rebuilds it in the background, a few
  sessions at a time. A later read shows the estimate, and the session's
  `cache_warmth` SSE frame announces it. A request for the whole list
  (`perPage=0`) starts no rebuilds, so it does not queue one per session in
  the store. A session's detail read still waits for its rebuild, and a live
  event of a session waiting in that queue rebuilds it at once. _Why:_ a rebuild reads the session's whole history, so a
  page of sessions the server had not read since it started cost one history
  per row, read one after another: 7 to 20 s per page of 50 on a hub with
  4,000 sessions
  ([issue](../issues/2026-11-17-a-cold-session-list-page-waits-on-every-listed-sessions-history-for-cache-warmth-and-the-list-has-no-handle-or-manager-filter.org)).
  The list's `cost` is kept so that a page costs no re-reading of a history
  ([REST-Service/API.md § List Sessions](REST-Service/API.md#list-sessions)),
  and an active session is rebuilt by its first live event anyway.
- **Surface identification inputs.** The host is the one the capture reported
  for the session, else the host of the session's own endpoint
  (`llmProvider.baseUrl`), else its agent's provider host. The model is the
  request's. For activity alone it is the model the session ran at its last
  activity: the last `model_selected` at or before it, else the session's
  configured model, else the first `model_selected` after it (a Claude Code
  launch that named no model reports its model from its transcript, once its
  first turn is under way). A `model_selected` the tracker sees after it first
  read the session counts like any other. A selection of another model after
  the anchor is a model switch (§ Invalidation), unless a later one returns to
  the anchor's model before now. Models are compared without a date snapshot,
  a routing prefix, a Bedrock region or a reasoning-effort suffix
  (`gpt-5.2-codex/high`): a change of effort is not a switch. An ACP agent
  acknowledges a selection when it is made, so its switch is seen while the
  session waits. Claude Code writes no transcript record for `/model`, so a
  native session's switch is seen only on its next turn's first answer, stamped
  when the recorder read that record. The auth
  mode is API key when the session names its own endpoint and key, else the mode
  of the request's serving credentials account, else API key when the server
  hands the agent its provider's API-key variable. A direct session (one a
  daemon registers, AD-REQ6) takes its mode from its registration's
  `authMode` (operator decision, 2026-11-10). The registration carries no plan
  or plan state: the server takes those from its account-limits ledger. A
  direct session whose registration names no mode has an unknown mode, and so
  an `unknown` estimate. The server does not infer one from the agent, host or
  model. No account is fixed for a direct session (operator decision,
  2026-11-10): any account may serve it, and the repository and other resource
  access rules govern which accounts take part. Its plan and plan state are
  those of the account that served its latest request, as the proxy's usage
  feed records it (the serving credentials account of the latest captured
  `LlmRequest`), and they follow that account when a later request is served
  by another. Until a request is recorded, the estimate uses the registered
  mode alone, with no plan state. The serving account supplies the plan, not
  the mode: the registration's `authMode` stays the session's mode. The account's mode is its
  limit provider: in the server's own credential registry, else in the account
  limits its database holds. On a hub the second covers the accounts a
  remote proxy host pushed ([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md),
  AL17): a remote-mode fleet session is served by one of those, and the hub's
  registry does not hold it. The plan state is read from the account's
  recorded limit windows and re-read whenever they change, and so is an auth
  mode that was still unknown: the windows can arrive after the first request.
- **Timed transitions.** Each session has exactly one pending wake-up, at the
  instant its state next changes on its own: where the reach margin begins
  while it is `warm`, the deadline while it is `expiring`, none after. The
  server's clock is injectable, so tests move it instead of waiting.
- **Wire shape.** `cacheWarmth` carries `state`, `deadline`, `confidence`,
  `surface`, `ttlSecs`, `anchor`, `prefixTokens` and `source`, never the stake.
  The SSE update is a frame of event type `cache_warmth` on
  `GET /api/v1/sessions/{id}/events`, with data
  `{ "sessionId": ..., "cacheWarmth": { ... } }` and no event id: it is derived
  state, so it is neither persisted on the timeline nor replayed.
- **Activity margin.** The catalog's `activity_margin_secs` is 60 seconds: the
  time an ordinary streamed reply takes, by which the last activity event trails
  the start of the turn's last request.
- **Learned samples.** When a session-tied request on a `learned` surface
  follows another whose prefix the provider stored, the pair (gap between their
  starts, whether the later one read the cache) is recorded per organization
  (`cache_gap_samples`), keyed by the request, so a replayed history records
  nothing twice. The newest 5,000 per organization feed the fit. They are
  recorded by the local daemon and the open server; the real-hosted plane keeps
  them in memory only.

## Next-Item Selector

### Order

The selector runs on the server, which serves the ordered inbox with each item's
priority, boost reasons, deadline and explanation (`GET /api/v1/inbox`). The WebUI
and the TUI render that order rather than computing their own.

An item can be **boosted** for one of three reasons:

- **Cache warm** — its state is `warm` and its stake is at least `boost-threshold`
  (default 25,000 token equivalents, or 10 seconds of prefill for local inference).
  The boost lasts until the cache deadline minus the reach margin.
- **Recent** — it stopped less than `recency-window` ago (default 10 minutes). The
  boost lasts until the stop time plus the window. This applies on every surface,
  including `neutral` and `unknown` ones.
- **Agent asked** — the agent that raised the item asked for it when it created the
  request (`priorityBoost`, with an optional `boostReason`;
  [Agent-Feedback.md → Create the request](Agent-Feedback.md#1-create-the-request)).
  It belongs to that one request, not to its session, holds while the request is
  pending whatever the agent's state, and has no deadline. Whoever triages the
  request before the user (a manager agent) may clear it; only the user can raise a
  session to `urgent`.

The cache and recency reasons apply to a stopped session's item. The three reasons
are one discrete step together, never more: an item with several reasons is raised
one level.

Each boost has an end time, called its **deadline** below; a session with both
reasons uses the later one. The selector orders the inbox as follows:

0. **Live blocking questions first** (IP-REQ-R94 below). A `blocked_question`
   whose agent process is running now (`blockingLive`) comes before every other
   item, whatever its level.
1. **Effective priority.** It starts as the session's priority level. A boost raises
   it one level, from `low` to `normal` or from `normal` to `high`, for an item whose
   agent is stopped (see [Inbox Items](#inbox-items)) or whose request the agent
   asked to boost. The boost never reaches `urgent`, which stays the user's own. A
   `high` session that qualifies keeps its level and is marked boosted; an `urgent`
   one is not marked.
2. Higher effective priority first.
3. Within one level, boosted items first, earliest deadline first, so the cache or
   the memory closest to fading is used first. An item boosted only because its
   agent asked has no deadline and follows the timed ones.
4. Then items whose agent is stopped before async feedback requests (the current
   rule).
5. Then the larger stake first.
6. Then the oldest first.

The **reach margin** is the time a user needs to read an item and answer it. It
defaults to 60 seconds for lifetimes of 10 minutes or less and 3 minutes for longer
ones, and is configurable. An item whose cache has less time left than the reach
margin is `expiring`, loses its cache boost, and is shown as "cache likely to expire
before you finish". The selector stops pushing the user toward a cache that cannot
be saved.

### Live blocking questions

#### IP-REQ-R94: a question a running agent is blocked on leads the inbox [status:approved]

_Approved 2026-12-18 by the operator (Ledger R94): "answering a native question
unblocks the delivery of notifications"._

A `blocked_question` item carries `blockingLive: true` when its session's
status is `running`: the agent's process is alive and stopped on the question,
and an answer unblocks it at once, along with the notifications queued for it.
Every other status (`stopped`, `interrupted`, `paused`, `completed`, `failed`,
`cancelled`, …) gives `false`. A question parked by an agent that has exited
stays in the inbox (it outlives its agent,
[Session-Activity-States.md](Session-Activity-States.md#a-question-outlives-its-agent)),
but below every live one.

- **Order.** Rule 0 of [Order](#order): live blocking questions come first,
  above an `urgent` item and an async feedback request; among themselves the
  other rules order them. The explanation starts "Running agent blocked on it".
  The fleet merge applies the same rule first, by the items' `blockingLive`.
- **The question itself.** The item carries `questionPayload` when the
  server recorded the agent's question event: `kind`, `prompt`, `options`
  (each with the `id` an answer may name in `optionIds`), `multiSelect`, and
  `native` (the agent drew it in its own terminal and the recorder types the
  answer). The server keeps the latest question per session from the live
  events; after a restart it reads a live blocking question's event once.
- **Filtering.** `GET /api/v1/inbox?live_blocking=true` and
  `ah inbox list --live-blocking` list only these items, with their positions
  in the whole order.
- **Answering.** `ah inbox answer <item> <text>` and
  `POST /api/v1/sessions/{id}/feedback/{request}/respond` type the answer;
  the recorder's confirmation resumes the session, which ends the item.
  Through a daemon the answer for a connected server's item goes to that
  server; on a hub, the answer for a session a daemon runs goes to that
  daemon over its reverse stream (`questionAnswer`), which checks the question
  is still held there.

### Stability

The order is recomputed when the user moves to the next item, when an item arrives
or leaves, and when a boost starts or ends. The item on screen is never replaced
while the user is on it. **Next** goes to the top of the recomputed order, excluding
the current item. **Prev** walks back through the items visited in this inbox
session, not through the order.

### Explanation

Every item shows why it is where it is, in one line, for example:

- "High priority · cache warm, 3:12 left"
- "Normal priority, raised · stopped 2 minutes ago"
- "Normal priority · cache cold"
- "Normal priority, raised · agent asked: unblocks three lanes"
- "Low priority · request-billed plan, timing does not matter"

The countdown is shown for `exact` and `estimated` confidence. A `learned` estimate
is shown as "likely warm" without seconds.

The line is the level (", raised" when a boost lifted it), then what places the
item, joined by " · ": the cache's state (nothing for an `unknown` surface or a
working agent), "stopped … ago" while the recency boost holds, and "agent asked"
(with ": " and the request's `boostReason`, at most 160 characters, when it gave
one) while the agent's boost holds. An item with
neither says how long it has waited ("waiting 2 hours"), and an async feedback
request says "agent still working". No line contains a currency, a price, a cost,
a token count or the stake in the selector's own words; a `boostReason` is the
agent's words, shown as given.

### Notifications

When a boosted item's deadline is within `notify-before` (default off) and the inbox
is not open, a `SessionCacheExpiring` event is raised through
[Notification Routing](Notification-Routing.md), so the user can be told on another
channel.

As implemented (M4): the deadline is the **cache** boost's (the cache deadline
minus the reach margin); a recency boost raises nothing, since it saves no cache.
The notice is raised once per wait of a session (an item), to the organization's
`operator` role, with the item's explanation as its body. The server cannot yet
tell whether an inbox is open: that needs the inbox stream and cursors
([CLI and Streaming](#cli-and-streaming)). Until they exist the notice is raised
whether or not one is.

### How the server serves it

A session is a candidate only in the `waiting_on_operator` state of
[Session-Activity-States.md](Session-Activity-States.md) (NI-REQ1 in
[WebUI-PRD.md](WebUI-PRD.md#needs-input-requirements)): a
turn end while sub-agents or background work run is not a wait. The
recorder emits the park only in that state, and a `session.activity.state`
other than `waiting_on_operator` releases a wait (☐ NI-M3), except that an
open question outlives its agent: a published `ended` does not release it
([Session-Activity-States.md § A question outlives its agent](Session-Activity-States.md#a-question-outlives-its-agent),
operator decision, 2026-11-10). On a single-user server the session view
reads the same fold, so a session stopped on a question is an inbox item
when the session view shows it waiting, with the exceptions that section
names.

`GET /api/v1/inbox` ([REST-Service/API.md](REST-Service/API.md#inbox)) is computed
in `crates/ah-rest-server/src/inbox.rs` with the pure selector in `crates/ah-inbox`:

- **Candidates.** Every session the caller may list (the session list's scoping)
  whose work has no final outcome and whose timeline says it waits. That
  includes a session the list shows from its recording alone, with no store
  row (single-user mode, under the list's filter rules): the inbox lists what
  the session list lists. It reads every recording, not the list's page window
  of the newest ones: the inbox has no pages, and a parked session stops writing
  to its recording. For sessions the store does not hold it reads each
  recording's stored summary, never the recording itself
  ([Session-Activity-States.md § Recording summaries are kept as recordings are written](Session-Activity-States.md#recording-summaries-are-kept-as-recordings-are-written)),
  so neither thousands of recordings nor the active sessions' growing ones
  are decoded on each park and release. An agent's exit is not final for an unanswered question: a
  session that stopped, exited or went dormant on one stays in the inbox, as
  [Agent-Question-Automation.md](Agent-Question-Automation.md#human-fallback-inline-card--inbox-on-stop)
  requires, until it is answered, dismissed (`cancelled`, `reclaimed`) or
  the session is deleted. The inbox has no dismiss action and no age limit:
  abandoning a session is deleting it (operator decision NI-OD6,
  2026-11-10;
  [Session-Activity-States.md § Abandoning a session is deleting it](Session-Activity-States.md#abandoning-a-session-is-deleting-it))
  ([Session-Activity-States.md § A question outlives its agent](Session-Activity-States.md#a-question-outlives-its-agent)).
  An ended turn leaves the inbox on any final status but `stopped` and
  `interrupted`, not on the agent's published `ended`: neither a deliberate
  stop nor a lost host, recorder or agent process ends a session, and the
  session view shows the same wait
  ([Session-Activity-States.md § A stop or a lost execution does not end a session](Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session),
  operator decision NI-OD5, 2026-11-10).
  No event marks a wait answered, so a fold
  over the timeline decides it: the agent parks (`session_awaiting_input`, its
  `session_awaiting_input_kind` refinement, `agent_question`, `login_required`) and
  is released by a resume, a `session.activity.state` other than
  `waiting_on_operator` and `ended`, or a final status (for a question, only
  `cancelled` or `reclaimed`; for a turn end, any but `stopped` and
  `interrupted`), and, for a session
  whose recorder publishes no state, by user input or a tool call too
  ([Session-Activity-States.md](Session-Activity-States.md#where-the-state-is-computed-and-how-it-travels)). The fold is
  kept per session, hydrated from the session's history (store and recording) the
  first time the inbox reads it and then fed each live event: the store's, and
  for a recorded session the events the daemon's recording aggregator writes.
  Hydration decodes whole recordings, so the first read after a start is slow
  on a server with many sessions: the hub's (4.6k sessions) took about five
  minutes on 2026-11-17, while the clients showed it as empty
  (`issues/2026-11-17-the-hub-inbox-is-empty-until-its-first-read-hydrates-every-session.org`).
  A session that one read is hydrating is not loaded again for its wait by
  another read, which waits for that load instead. ☐ Replacing the
  replay with a wait state kept per session at ingest, read by the list,
  the detail and the inbox alike, was decided by the operator on 2026-11-17
  ([Session-Activity-States.md § NI-OD8](Session-Activity-States.md#ni-od8-what-is-inbox-worthy-and-where-the-state-is-kept);
  M1 for pin 25). The same decision settles inbox-worthiness. A turn end
  with background work in flight (Monitors, background tasks, sub-agents,
  wakeups, an active /goal) is not an item; an explicit question still is.
  A dead agent's item stays, marked, because a Manager examines it first
  ([Manager-Agent.md § The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler)),
  and the item says whether it is with the Manager or needs the operator.
  So that a slow read is never mistaken for an empty inbox, the clients show
  a pending or failed read as such. The WebUI's bell says "Loading the
  inbox… N s" until the first order arrives (and while a re-read takes
  longer than 3 s), and explains a long wait. A failed read is shown with
  its reason and a Retry button. `ah inbox list` prints
  `still loading the inbox (N s)` on stderr
  ([CLI/inbox.md](CLI/inbox.md)).
- **Kinds.** A question whose options carry ACP permission kinds is a permission
  gate ([Agent-Question-Automation.md → Answering a permission gate](Agent-Question-Automation.md#answering-a-permission-gate));
  any other question or a pending-question refinement is a blocked question; a
  login request is a login request; a park refined as `login_expired` is an
  expired login, handed to credential rotation
  ([Session-Activity-States.md § An expired login](Session-Activity-States.md#an-expired-login));
  any other park is an ended turn. A pending
  question no question event explains is listed as a blocked question, and the
  Manager treats it as a gate. A native agent's tool-approval dialog the recorder
  recognizes is listed as a blocked question until its options are marked.
  ☐ An async feedback request is an item of kind `async_feedback` (approved 2026-11-27 by ZK (ah-manager-questions q2); not built): every `pending` feedback request
  whose task the caller may list. Its agent keeps working, so it gets no cache-warmth
  boost. Its id is `<sessionId>@<createdAt ms>` under the item-identity rules of FM25 S1b,
  and `requestId` names the request. It leaves the inbox when the request is `answered`,
  `expired` or `withdrawn`. It reaches the Manager by the path a blocking question takes
  ([Manager-Agent.md → FM-REQ55](Manager-Agent.md#fm-req55-the-manager-answers-reframes-or-passes-on-a-sub-agents-question-as-the-answering-modes-allow)),
  with the `feedback` category of `auto-answer` and `auto-draft` deciding the mode. The
  operator's words (2026-11-27): "Once the request enters the system, it still goes throught
  the typical manager review and reframing as the standard blocking questions that the
  harnesses support. If the feedback requests ends up reaching the operator, the
  difference in the operator UI is that it is now pointless to display the agent session
  as it's likely moved on to other things." Every feedback request an agent sends names
  its session (operator, 2026-11-27;
  [Agent-Feedback.md → Create the request](Agent-Feedback.md#1-create-the-request)).
  ☐ A request the server raises may name none (a human-response wait's), and is still an
  item (operator, 2026-12-04, q6). It has no `session`, names its task (`taskId`), and
  its id is `feedback:<requestId>`, since no session can carry it. It ranks at the
  default priority, as it has no session whose priority it could take. **Next** opens it
  on its task's page, where the parts that need a session (the activity feed, the
  instructions composer, the terminal) are empty or absent and its form works as usual.
  _Approved 2026-12-10 by ZK (ah-manager-questions q6: sessionless inbox requests)._
  ✓ (ah-manager-questions q8, built with the item; _Approved 2026-12-11 by ZK (q8: async feedback inbox listing)._):
  - **A request the session is held on is listed once.** A blocking question that
    arrived as a feedback request is parked under the request's id
    ([Agent-Question-Automation.md → Delivering to a held question](Agent-Question-Automation.md#delivering-to-a-held-question)),
    so the session's wait already lists it as a `blocked_question` whose `requestId`
    names it. That request is not listed again as an `async_feedback` item.
  - **Two items of one session never share an id.** When a request's
    `<sessionId>@<createdAt ms>` is already the id of another item of that session
    (its wait, or a request created in the same millisecond), the later one's
    milliseconds move forward one at a time until the id is free, as for the session's
    other items. The id keeps its form, so `item_session` still reads the session.
  - **A request past its `expiresAt` is not listed**, even before it is marked
    `expired`: it has expired, and an answer to it is refused.
  - **It is listed where its request is stored.** A server lists the requests it
    holds, and a fleet's inbox carries them as any other item. An item whose agent
    keeps working is not a waiting session, so it does not count as one where the
    server counts its waiting sessions.

  ☐ An item the Manager owns while its reframed question is open is not listed; the
  reframed question takes its place, with its priority and entry time
  ([Manager-Agent.md → A sub-agent's question](Manager-Agent.md#a-sub-agents-question-answer-reframe-or-pass-on-fm-req55)).

- **Entered time.** The first park of the wait; the item's id is the session and
  that time, so it stays the same while the wait is refined.
- **Time.** The server's warmth clock (`CacheWarmthTracker::clock`), so tests move
  it. The response carries `nextChangeAt`, the next instant a boost ends or a cache
  changes state, so clients fetch again then instead of polling.

### A fleet's inbox through the local daemon

✓ Implemented (2026-11-05, Inbox Prioritization M11; the operator's expectation R30, DAPP-REQ3 in
[Agent-Harbor-GUI.md](Agent-Harbor-GUI.md): the desktop app shows the hub's
inbox as its own; the details delegated by the operator through the
agent-upgrades manager). A daemon connected to fleet servers (`[servers.<name>]`, the
connections of [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md)) serves one inbox
on its `GET /api/v1/inbox`: its own items and every connected server's.

- **Reading.** The daemon reads each server's `GET /api/v1/inbox` with the
  credential it already uses for that server's sessions, and nothing else of
  the server's: the merge is computed from the served items.
- **Tagging.** An item from a server carries `server` (the `[servers.<name>]`
  name) and `serverOrigin`
  (that catalog entry's `url`, a base URL that keeps any path prefix, under which a client
  opens an item without a session; _Approved 2026-12-10 by ZK (mobile-pwa: serverOrigin,
  caller-own notes, notes as drafts)._);
  a local item has neither. The pair (`server`, `id`) identifies the item,
  since ids are unique only on their own server.
- **Order.** The stake that ranks items within a level never leaves a server
  (it is not part of the response), so the merged order cannot be recomputed
  from scratch. It is a merge of the servers' lists, each already in its
  server's order: repeatedly take the best of the lists' first items, by rules
  0 to 4 and 6 of [Order](#order) as the items show them (`blockingLive`, `effectivePriority`,
  `boost` and its `deadline`, `kind`: stopped before async feedback,
  `enteredAt`), and on a tie the local item, then servers by name.
  Comparing only the lists' first items keeps each server's order intact and
  makes the merge well defined (a comparator that mixed "the server's order"
  for two items of one server with "the older first" across servers could
  loop). `position` is renumbered over the merged list, and `nextChangeAt` is
  the earliest of the servers'.
- **Only items the daemon can open.** The daemon opens a server's session
  through its index of the fleet's sessions (the lifecycle feed of
  [Remote-Mode.md §3.2](Remote-Mode.md#32-adaptive-traffic-throttling-smart-subscriptions)), while
  the server's inbox reads the server's own database. An item whose session
  the index does not list yet would open as "not found", so it is left out
  until the index lists it. The response does not count such items yet
  (`degraded` names a server that could not be read, which this one was);
  `issues/2026-11-06-the-daemon-inbox-serves-hub-items-whose-session-it-answers-404-for.org`
  records the open question. An item with no `session` (an `unreviewed_note`, or a
  `call_verdict` no session raised) is not checked against the index and is kept
  (_Approved 2026-12-07 by ZK (mobile-pwa, unreviewed_note inbox item)._).
- **An unreachable server.** Its items are left out and the response lists it
  in `degraded` (`{ "server": "<name>", "reason": "..." }`), so a client can
  say that the inbox is incomplete instead of showing the items as answered.
  The daemon's own items are served whatever the servers do.
- **Acting on an item.** Opening it, answering it and changing its priority go
  to its server, as for the server's sessions on the merged session list.
  As implemented: opening works (the merged session list and the session page
  serve fleet sessions), and a priority change (`PATCH /api/v1/sessions/{id}`
  of a fleet session) is the server's own, as is an answer to a held
  question (`POST /api/v1/sessions/{id}/feedback/{request}/respond`, relayed
  with the server's answer body), as is a change of its question's tags
  (`PATCH /api/v1/sessions/{id}/feedback/{request}/tags`, ☐ approved
  2026-12-26, `ah inbox tag`; its answer's tags cleaned as every connected
  server's tags are, [Agent-Feedback.md § Tags](Agent-Feedback.md#tags)),
  sent with the catalog entry's
  credential and answered with the server's session plus its origin labels;
  the daemon refuses an invalid body itself, and relays the server's refusal
  or answers 503 when the server is not reachable. An item with no `session`
  (_Approved 2026-12-07 by ZK (mobile-pwa, unreviewed_note inbox item)._) is opened on
  its `server`'s origin, the item's `serverOrigin` (an `unreviewed_note` at
  `<serverOrigin>/notes?note=<note id>`),
  and its priority cannot be changed: a priority is a session's, and the item
  has none.

(_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ See
[Manager-Agent.md → The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler),
"Sessions on other servers".) The merged inbox is also what the daemon's
evaluation scheduler reads, so that a Manager anywhere sees every fleet
session's waits:

- **What an item carries for the Manager.** Every item, local or merged,
  carries what a scheduler on another server needs to evaluate it:
  - `server`, the item's owning server (above);
  - `requestId`, the request the agent parked under, when it has one;
  - `manager`, the session's `manager` block (`autoAnswerTiming`, and
    `workspaceMandate`, the owner's verdict on what the Manager may decide for the
    session; approval: pending), when the session has one. _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._
    `manager` is optional and may be absent
    although the session has a block, since a polled read does not read the
    sessions for it (Hub Hot-Path Performance HHP-M3). The scheduler reads the
    session's block from its owning server (`GET /api/v1/sessions/{id}`
    there, which carries it) when it evaluates the item;
  - `managerRole`, the `ah.manager.role` label of a Manager's own session.
- **A server's own sessions are not repeated from the hub.** A direct
  session the daemon registered with the hub is listed by the hub too, under
  the same item id (the id is the session and the start of its wait). The
  daemon lists it once, as its own item, and leaves out the hub's copy.
  _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ The start in the id (`<session id>@<ms>`) is the one the session's
  origin recorded, the timestamp of the event that began the wait. The hub,
  which receives the event by upload, takes the start from the event, not
  from when the upload arrived, so its copy and
  the origin's carry one id, and a claim or a decision names one item on
  both.
- **The scheduler reads this inbox.** It evaluates the merged list, and not
  only the daemon's own items.
- **A degraded server's items keep their claims.** Items left out because
  their server could not be read have not left the inbox. The scheduler keeps
  their claims and evaluation records until the server is read again.
  _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ The scheduler keeps its own timer and record of each such item, does
  not release its claim on the server, and evaluates and delivers nothing
  for it. The claim on the server is still a lease with an `expiresAt`, and
  it lapses there on its own when the scheduler cannot renew it. When the
  server is read again, the scheduler claims the item afresh before it
  evaluates it
  ([Manager-Agent.md → The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler),
  "The claim is a lease").

## Navigation: Prev and Next beside the Bell

☐ The Input Required Modal is retired. A modal shrinks the screen the operator
decides on, and the task-details page — with the review record of
[Milestones-Files.md → Review record](Milestones-Files.md#review-record) in its
sidebar — gives more context for a decision than a modal can.

Instead, the WebUI offers two actions beside the notifications icon. On the home,
Manager conversation and task-details pages the bell, with its count, opens the
status bar's left group, followed by a **Next in inbox** button
(`⌥] Next in inbox`, disabled when nothing waits); Prev has no button and is the
Alt+[ key, listed in the shortcut help
([WebUI-Task-Details-Page.md → TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox)).

- **Next** opens the top item of the selector's order (excluding the one on screen)
  on its own page: the task-details page of the waiting session, focused on the
  waiting session and scrolled to the question card in the GUI view (a coding
  session opens on its TUI view, where the agent's own TUI shows the question and
  takes the answer; see
  [TDP-REQ4](WebUI-Task-Details-Page.md#tdp-req4-no-instructions-card-under-the-terminal));
  or, for an async feedback request, its session's page with the request's row
  opened at the top of the central column, where its prepared content
  ([Agent-Feedback.md](Agent-Feedback.md)) is shown
  ([TDP-REQ22](WebUI-Task-Details-Page.md#tdp-req22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column));
  ☐ or, for a request that names no session (q6), its task's page the same way.
  _Approved 2026-12-10 by ZK (ah-manager-questions q6: sessionless inbox requests)._
- **Prev** walks back through the items visited in this inbox session, as before.

The notifications icon keeps its counter and the two urgency levels. Answering an
item on its page does not navigate on its own; the operator presses **Next** when
ready, so a page is never replaced while being read (the [Stability](#stability)
rule). Keyboard in the WebUI: Alt+] for Next and Alt+[ for Prev (⌥] and ⌥[ on
macOS), matched on `KeyboardEvent.code` and working from focused text fields; the
bare bracket keys no longer navigate (☐ amended, operator 2026-11-19; until
then the bare brackets navigated when no text field had focus; the status bar
was first drawn as `⌥[ ‹ Prev 🔔 Next › ⌥]` and rearranged the same day as
above). The TUI
dashboard gets the same two actions.

**Instant Next** (✓ Implemented 2026-11-08: the warm pages and the route change in WebUI-Task-Details-Page M5 and M9, the navigator's answers in Inbox Prioritization M5 and M10; [TDP-REQ1](WebUI-Task-Details-Page.md#tdp-req1-next-is-a-visibility-swap),
stated by the operator on 2026-11-05: "The UI should perform some pre-loading
and off-screen rendering, so when I click the Next button, this is an immediate
change (just something in the DOM gets hidden and another thing gets
unhidden)."; this section approved by the operator on 2026-11-05). The
task-details page owns the warm pages (its `WarmItemCache`);
the inbox owns which items they are:

- The navigator answers, without moving, which item **Next** and **Prev** would
  open now (`peekNext()`, `peekPrev()`): Next's is the selector's top item excluding the one on
  screen, Prev's the previous visited item. The cache warms exactly those and
  re-warms when the answer changes; the inbox never orders the cache, and the
  cache never orders the inbox.
- **Next** and **Prev** do not load a page. They move the navigator, and the
  page shows the entry the cache already holds for that session; the address
  bar follows with `history.pushState`, so reload and the browser's Back still
  open the same item, with the place Prev walks back through. When the cache
  holds no entry for it (the order changed in the same instant), the page opens
  it as any link would. A feedback request would open the same way, on its
  session's page with its row opened (TDP-REQ22); async feedback requests are
  not collected into the inbox yet ([How the server serves it](#how-the-server-serves-it)), so
  every item today is a task page.
- Preloading changes when an item shows, never which item: `peekNext()` is what
  Next would open under [Order](#order) and [Stability](#stability) (priority,
  boosts, the top of the recomputed order excluding the item on screen, so an
  item already visited is offered again when it is on top). The operator
  confirmed on 2026-11-05 that Next follows this spec and no separate rule.

**Auto-switch** (☐ FES-REQ7, stated by the developer on 2026-11-04; off by
default, a per-surface option). As soon as the item on screen leaves its
waiting state because of the operator's own action (an instruction sent, a
question answered, a permission granted, so the session is working again), the
surface moves on to the next item and puts the focus in that item's input box.
The operator keeps typing or speaking to get one session after another out of
its idle state, without pressing Next. Why: the developer wants the most
efficient way to unblock many sessions. Observed: with auto-switch on, sending
an instruction to an idle session brings up the next waiting item with its
input box focused; with it off, nothing moves. Auto-switch never moves while
the operator is typing, never moves for a change the operator did not cause
(the [Stability](#stability) rule still holds), and stops at the end of the
inbox.

An item's page shows the selector's one-line [explanation](#explanation) in a strip
in the status bar
([status-bar.md → STAT-22](Design-System/WebUI/status-bar.md#26-inbox-item-explanation-strip))
while the operator arrived through Next, with the position ("2 of 5").

## Searching the inbox

☐ _Approved 2026-12-26 by ZK (AFB-REQ8, WINBOX-REQ4)._ Serves
[Agent-Feedback.md → AFB-REQ8](Agent-Feedback.md#afb-req8-a-question-carries-free-form-tags-agents-change-at-any-time)
and [WebUI-PRD.md → WINBOX-REQ4](WebUI-PRD.md#winbox-req4-the-inbox-is-searched-by-tag-or-session-and-next-and-back-walk-the-matches).
One grammar, one matcher, every surface: the server's `GET /api/v1/inbox?q=`
([API.md § Inbox](REST-Service/API.md#inbox)), `ah inbox list --search`
([CLI/inbox.md](CLI/inbox.md#ah-inbox-list)), the WebUI's `/inbox` page and the
bell's list. The Rust matcher (`ah_rest_api_contract::inbox_search`) and the
TypeScript one (`webui/shared/src/viewmodel/inbox-search.ts`) are proven to agree by
one table of cases both test suites read
(`crates/ah-rest-api-contract/tests/fixtures/inbox_search_cases.json`).

**The query.** A search is a string of terms separated by whitespace: ASCII TAB
through CR (U+0009..U+000D) and the Unicode space separators (`Zs`), and nothing
else (not U+0085, U+2028, U+2029 or U+FEFF). Tags are trimmed at the same characters
([Agent-Feedback.md § Tags](Agent-Feedback.md#tags)), so the server and the WebUI split
and trim alike. A term is

- `tag:<value>`: the item carries a tag equal to the value;
- `session:<value>`: the value is a whole-token part of the item's originating
  session (below);
- a bare `<value>`: the value is part of one of the item's tags, or of its
  originating session.

A value may be written in double quotes to hold spaces (`tag:"release gate"`,
`"Fix the parser"`); an unterminated quote runs to the end of the query. Inside
quotes `\"` is a literal `"` and `\\` a literal `\` (`tag:"say \"hi\""` is the tag
`say "hi"`); any other backslash is itself. A prefix is read only before the first
quote (`"tag:x"` is the bare value `tag:x`). The prefixes `tag:` and `session:` are
case-insensitive, and a term whose value is empty (`tag:`, `""`) is ignored. A query
with no terms is no search. A surface that writes a term for a value (a tag pill, a
session indicator) writes it bare when it holds no whitespace, quote or backslash,
and otherwise quoted with `\` and `"` escaped, so it parses back as that value.

**Matching.** Comparison ignores case (Unicode lower case). "Part of" is a substring
test. "Whole-token part of" is a substring test at token boundaries: the character
right before the value and the one right after it, where there are any, are outside
`[A-Za-z0-9_-]` (`session:fix` matches a session titled "Fix the parser" but not
one whose only name is `fix-parser`; `session:fix-parser` matches
`host-a:fix-parser`). An item's **originating session** is the session that raised it, named by
its id, its title, its handle's full form (`<qualifier>:<name>`) and name, and its
`label`; an item no session raised is named by its `taskId` and `taskTitle`
instead, and an item with neither (an unreviewed note, a call verdict no session
started) has no originating session and matches no `session:` term. An item
matches the query when it matches every term. Tags are those of the feedback
request behind the item (its `tags`, [Agent-Feedback.md § Tags](Agent-Feedback.md#tags)):
an `async_feedback` item's, and a `blocked_question`'s whose `requestId` names a
feedback request; every other item has none.

**Order and positions.** A search removes items and moves none: the matches keep
the selector's order ([Order](#order), with its priority, boost, cache-warmth and
recency rules) and each keeps its `position` in the whole inbox, as every other
filter does. "k of M matching" counts in the matching set.

**Search scopes Next and Back.** While a search is active and has matches, every
way of stepping through the inbox steps through the matches only:

- **Next** (the button beside the bell, Alt+], the `/inbox` page's Next, `ah inbox
next`) opens the top of the recomputed matching set, excluding the item on
  screen ([Stability](#stability) otherwise unchanged);
- **Back** (Prev, Alt+[, the `/inbox` page's Back, `ah inbox prev`) walks back
  through the visited items that match, skipping those that do not;
- `j` / `k` on the `/inbox` page move through the matching cards, and the move to
  the next card after an answer (and Auto-switch) lands on the next match;
- the position strip says "k of M matching".

While a search has no matches, Next and Back are disabled and the surface says so
("No waiting item matches tag:bios") with a one-click **Clear search**; nothing
falls back to the unsearched order. Clearing the search restores the whole order;
the WebUI's Back skips the visited items that do not match without forgetting them,
so after clearing it walks back through all of them. The server's cursors take the
search on each move ([API.md § Inbox cursors](REST-Service/API.md#inbox-cursors-fes-m0-for-fes-m13)),
where Back past a visited item that is not listed forgets it as it forgets an item
that left.

**Where the search lives.** The WebUI keeps one search per tab, shared by the
`/inbox` page and the bell: the page's `?q=` is the search (a link with `?q=`
opens it), and the bell's list shows it with its clear control, so leaving the
page keeps Next walking the matches until it is cleared. A click on a tag pill or
an originating-session indicator anywhere an item is shown sets the search to
`tag:<tag>` or `session:<session id>` and opens `/inbox?q=…` on it, the first match
focused. The session id is matched as a whole token, so the search finds that
session and no other session whose id or name merely contains the id inside a longer
token (bounded by characters in `[A-Za-z0-9_-]`); it does also find another session
whose title or label holds the id as a whole token (a session titled "follow-up of
<id>"). The bell's list shows the search with **Clear search**, which on `/inbox`
also drops `?q=`.

## CLI and Streaming

☐ Proposed (2026-10-23). The inbox is a server feature other tools build on, not
something each tool re-implements (FM-REQ16): a terminal tool that shows the
operator their waiting sessions, a manager watching its campaign, a status line.
They all read the selector's order and move a shared **cursor**:

- `ah inbox list`, `ah inbox watch` (a stream of `item.added`, `item.updated` and
  `item.resolved`, resumable with `--since`, with a blocking `--until-event` form)
  and `ah inbox next` / `ah inbox prev` ([CLI/inbox.md](CLI/inbox.md)).
- REST: `GET /api/v1/inbox` (the order, as now), `GET /api/v1/inbox/events` (SSE of
  the same events, `Last-Event-ID` resumable), and
  `POST /api/v1/inbox/cursors/{name}/next` and `…/prev`, which return the item
  landed on.
- A **cursor** is server state per user: the item it is on and the items it visited.
  Next in inbox beside the WebUI bell (and Alt+[ back), in the session TUI's status line
  ([Agent-Activity-TUI-PRD.md → Inbox and progress in the status line](Agent-Activity-TUI-PRD.md#inbox-and-progress-in-the-status-line))
  and `ah inbox next` use the user's `default` cursor, one walk shared by all of the
  user's devices and front-ends ([REST-Service/API.md → Inbox cursors](REST-Service/API.md#inbox-cursors-fes-m0-for-fes-m13));
  a tool that keeps its own place names its own cursor.
- A manager follows the items of its own campaign with
  `ah inbox watch --launched-by @<self>`, and is woken by
  `session.awaiting_input` on its notification channel
  ([Agent-Notification-Channel.md → 2](Agent-Notification-Channel.md#2-progress-from-sessions-this-agent-spawned)).

## The Operator's Memory of a Session

☐ How much context an item needs depends on whether the operator still remembers
the session. Agent Harbor models that with one fact per (operator, session): the
time of the operator's **last interaction** — a message or answer they sent to the
session, a terminal they attached to it, or its task-details page in the foreground
for more than `familiarity-dwell` (default 20 seconds).

- **Familiar** — the last interaction is within `familiarity-window` (default 2
  hours). The item is shown in the most vanilla way: the third-party agent's own
  messages since the operator was last there, and the question it raised. No
  summary is put in front of them.
- **Unfamiliar** — otherwise, including a session the operator never interacted
  with. The item leads with the session's **executive summary** — the plan's
  `:executive_summary:` and current milestone, or for a session without a plan its
  stored summary ([CLI/session.md → ah session status](CLI/session.md#ah-session-status))
  — above the same messages.

The summary is made current **when the item enters the inbox**, not when it is
displayed: a stopped session's cache is warmest at that moment, so the refresh is a
cheap maintenance turn
([Keeping the cache warm](#keeping-the-cache-warm-experimental), strategy 1), and the
summary is ready before the operator arrives. It is refreshed only if it is stale:
its last change predates the session's last milestone transition, commit or
question. The refresh writes the durable summary; nothing is generated for the view
itself ([WebUI-PRD.md → No LLM-generated screens](WebUI-PRD.md#no-llm-generated-screens)).
An unfamiliar item whose summary could not be refreshed shows the last one with its
age.

The recency boost below uses the session's stop time, not this fact; the two answer
different questions — whose cache and memory are freshest, and whether this operator
needs reminding.

## Drafts on the Item

☐ Once a manager has prepared a draft
([Agent-Question-Automation.md → The answering timeline](Agent-Question-Automation.md#the-answering-timeline)),
the item's question card shows it pre-selected or pre-filled with its rationale,
confidence, and a **Send draft** button. The explanation line gains
"draft ready". A draft does not change the item's place in the order.

<a id="manager-composing"></a>

## Manager Composing

_Approved 2026-11-26 by ZK (B35)._ The user must see
that a Manager is composing an answer for an item, without that blocking
them from typing their own answer, and has a button to stop the Manager's
activity. The user's send always claims the item at send time and wins,
cancelling the Manager's evaluation of it
([Manager-Agent.md → The user's send wins](Manager-Agent.md#the-users-send-wins)).
The inbox views show "Manager composing" on the item and offer the stop
action.

_Approved 2026-12-04 by ZK (FM25 S7: the user's send wins, managerComposing, stop-manager)._

- **What the server serves.** An item a Manager is composing an answer for
  carries `managerComposing` (`{"manager", "since", "expiresAt"}`) in
  `GET /api/v1/inbox`: from the live claim a Manager holds on it where the
  item's claims are held, with the Manager's name and never the claim's key
  (_Approved 2026-12-28 (routine Design, under the operator's ruling of
  2026-12-21)._)
  ([REST-Service/API.md → Inbox](REST-Service/API.md#inbox)). The inbox
  stream lists the item under `claims` when a Manager starts or stops
  composing it, so a view reads the inbox again then
  ([REST-Service/API.md → The inbox stream](REST-Service/API.md#inbox-stream)).
  On a daemon's merged inbox, a fleet item carries the value its owning
  server serves. A direct session's item on the hub carries none: its
  claims are held at its origin.
- **The badge.** The item's card (WebUI inbox and session pages, TUI
  dashboard card) shows "Manager composing" while `managerComposing` is
  present, beside the explanation line, with how long it has composed
  (from `since`). The composer stays enabled: typing and sending are never
  disabled or delayed by it. Sending ends the badge (the server ends the
  claim).
- **The stop button.** Beside the badge, "Stop Manager" calls
  `POST /api/v1/inbox/items/{itemId}/stop-manager`
  ([REST-Service/API.md → Stop the Manager's activity on an item](REST-Service/API.md#stop-the-managers-activity-on-an-item)).
  The item stays in the inbox, with the operator, until its wait ends; the
  Manager does not take it again.
- The views are not built yet; the request to their owner is
  `issues/2026-11-28-the-inbox-views-show-no-manager-composing-badge-and-no-stop-button.org`.

## WebUI Changes

- **Next in inbox beside the bell**, with Alt+[ for Prev, replaces the Input
  Required Modal ([Navigation](#navigation-prev-and-next-beside-the-bell)); on
  the home, Manager conversation and task-details pages both are in the status
  bar (TDP-REQ21). Each item's page shows
  its priority chip, the warmth chip with the countdown, the explanation line and a
  priority control.
- **Auto-show inbox** is retired with the modal: nothing takes over the screen when
  an item arrives. The counter and, where configured, a desktop notification tell
  the operator; **Next** takes them there.
- **Session cards.** A priority chip (except `normal`), and, on stopped sessions, a
  warmth indicator: "warm 12m", "expiring", "cold", or nothing for `neutral` and
  `unknown`.
- **Dashboard.** A sort option "Inbox order" that applies the selector to the task
  list.

## TUI Dashboard

The TUI dashboard renders the server's order from `GET /api/v1/inbox`, as the
WebUI does, and computes none of its own. It reads the inbox of the server it
shows: the remote server in remote mode, otherwise the local daemon, which
merges its fleet's inboxes into its own
([A fleet's inbox through the local daemon](#a-fleets-inbox-through-the-local-daemon)).

- **Order.** The cards of waiting sessions lead, in the server's order. The other
  cards follow in the dashboard's own order. Only the order shown changes: the
  focused card stays focused wherever it moves, so a card is never replaced while
  it is read ([Stability](#stability)).
- **Cards.** A waiting session's card shows its priority chip (except `normal`)
  and its warmth indicator ("warm 12m", "likely warm", "expiring", "cold", or
  nothing for `neutral` and `unknown`) on its status row. Its explanation line
  is the card's first line, with the countdown kept live from the response's
  `generatedAt`. Chips and countdowns use the WebUI's wording. A card has no
  chips while its session is not in the inbox.
- **Keys** (☐ amended 2026-11-19: Alt+] and Alt+[ in the WebUI, also from text
  fields, [WebUI-Task-Details-Page.md → TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox)), when no text field has focus: `]` focuses the shown card of the top
  item excluding the focused card (Next), and `[` walks back through the cards
  Next left (Prev). Next uses the order last read: the dashboard reads it again
  whenever it can have changed (below), so that order is the recomputed one. On a focused card, `1`–`4` set its session's priority, `urgent`
  to `low`, with `PATCH /api/v1/sessions/{id}`. The order changes when the
  server's does.
- **When it reads.** On start, at the response's `nextChangeAt` (at least a second
  after the read, as a merged `nextChangeAt` can already be past), after a priority
  change, including one made while a read was under way, and when a card's state changes (a session may have entered or left the
  inbox), rather than by polling. After a failed read it tries again within 30
  seconds, keeping the last order it had.
- Items relayed from a connected server (`item.server`) are sessions this
  dashboard has no card for. They take no part in its order yet.

The activity TUI's inbox controls are specified in
[Agent-Activity-TUI-PRD.md → Inbox and Progress in the Status Line](Agent-Activity-TUI-PRD.md#inbox-and-progress-in-the-status-line).

## Cost-Aware Auto-Answer Timing

### Today

The Manager's mandate decides **whether** the Manager may answer a category of question
on the user's behalf. The [autonomy curve](Manager-Agent.md#autonomy-bias) decides
**when**, as a function of the time elapsed since the question was asked. Neither
knows about the cache.

### Deadline-anchored timing

`--auto-answer-timing` selects when the Manager's decision for a waiting item is
evaluated by the server's
[evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler) (operator
decision, 2026-11-10):

| Value            | Evaluated                                                                                                                                                                                                                                       |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `elapsed`        | First at the acting point ([Manager-Agent.md → The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler)); after an evaluation that defers, where the autonomy curve reaches the acting bias, and at its later changes. The default. |
| `cache-deadline` | At `deadline − fire margin` if the user has not answered by then and that is no later than the acting point; otherwise as `elapsed`, and a later deadline is still evaluated if the item still waits.                                           |
| `earliest`       | At whichever of the two comes first.                                                                                                                                                                                                            |

In every mode the item's first evaluation is planned no later than its acting
point, within `manager.acting-lifetime` of its entry on the elapsed schedule (time
held excluded) (operator decision, 2026-11-12;
[Manager-Agent.md → The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler)):
a cache deadline later than that is not waited for.

The cache deadline is used only when the session is `warm`, the confidence is
`exact` or `estimated`, and the stake is at least `boost-threshold`. On other
surfaces `cache-deadline` and `earliest` behave as `elapsed`. The recency boost
plays no part in timing.

What the Manager may do at that moment is still bounded by the mandate and by
the current autonomy bias:

- **Category permitted.** The Manager may answer, as it would at any other
  evaluation.
- **Category not permitted.** The Manager may only take the `continue` action,
  which `ConsentBoundary` always allows: steer the agent toward work that does not
  depend on the open question. That keeps the cache warm without deciding anything
  for the user. If there is no such work, the Manager does nothing and the cache
  expires. A session held on its question (a blocking `request_permission` or
  question RPC the agent is waiting on) has no such work: any message delivered
  to it is taken as the reply, so a steer would answer the question. Such a
  session receives nothing at the deadline evaluation unless the category is
  permitted.

The **fire margin** covers the Manager's own decision time and the request's
latency: the larger of 60 seconds and 10% of the lifetime, plus the observed 90th
percentile of the Manager's decision time. For a 5-minute cache that fires at about
3 minutes 30 seconds; for a 1-hour Claude Code cache at about 53 minutes, or
earlier when idle compaction would come first.

### Keeping the cache warm (experimental)

☐ `--keep-cache-warm <off|auto>` (default `off`) lets Agent Harbor act on a waiting
session so that its cache outlives the user's delay. With `auto` it uses the first
strategy that applies to the session:

1. **A maintenance turn in a fork.** Agent Harbor forks the stopped session and
   runs one useful turn in the fork. The fork's first request reproduces the
   parent's prefix, so it reads the parent's cached entry; on a sliding-lifetime
   surface that read restarts the entry's lifetime, and the parent stays warm
   without a turn of its own. Useful turns include:
   - in a session of an agentic-loop milestones campaign
     ([Long-Horizon Task Execution](Long-Horizon-Task-Execution.md)), updating the
     milestone file's state and its executive summary;
   - summarizing what the session did and what it waits for, for the inbox's context
     panel.

   A fork's file edits reach the parent's workspace only for files the maintenance
   task declares (the milestone file), only while the parent is stopped, and each is
   recorded on the parent's timeline. Whether a fork's read keeps the parent warm
   depends on the agent and the surface: the fork must reproduce the prefix, send
   the parent's cache-routing key where the surface needs one, and read with a
   lifetime at least as long as the parent's. The results per agent and surface are
   in [Fork Keep-Warm](../docs/research/Prompt-Cache-Lifetimes/Fork-Keep-Warm.md);
   the catalog records them, and this strategy is used only where one is confirmed.
   As of 2026-10-14:
   - **Confirmed:** a Claude Code process fork (`--resume <id> --fork-session`) on
     a subscription. A fork turn at 3.5 minutes kept the parent's 5-minute entry
     alive at 7 minutes, and a fork's own writes default to 1 hour like the parent's
     ([experiment](../docs/research/Prompt-Cache-Lifetimes/Claude-Code-Fork-Keep-Warm-Experiment.md)).
   - **Expected from documentation:** Anthropic-backed forks of goose, opencode and
     claude-code-acp, where both sides use the same lifetime.
   - **Unreliable:** Codex 0.159.2 on a ChatGPT plan. An ephemeral fork
     (`codex exec fork --ephemeral`) reads the parent's full prefix; a durable fork
     does not. The fork kept the parent warm in one of two runs, and the plan's cache
     lasted only 3 to 6 minutes
     ([experiment](../docs/research/Prompt-Cache-Lifetimes/Codex-Fork-Keep-Warm-Experiment.md)).
   - **Not possible:** Gemini explicit caches, whose expiry reads do not extend;
     Antigravity on Gemini Flash, whose resumes miss even seconds apart, and which
     has no fork in print mode
     ([experiment](../docs/research/Prompt-Cache-Lifetimes/Antigravity-Cache-Experiment.md)).

   Anthropic's cache is keyed by content, so any request with the same prefix,
   including one by another session, restarts the entry's lifetime. The experiment
   observed this directly.

2. **A maintenance turn in the session.** For a session whose turn ended (not one
   blocked on a question or a permission), driven by the Manager, the same
   maintenance turn can run in the session itself. It always keeps the cache warm,
   but it grows the session's history and changes what the user sees when they
   return, so it is used only where a fork is not confirmed.
3. **A replayed request.** When the session's traffic passes through Agent Harbor's
   proxy, the proxy re-sends the session's last request byte for byte as a
   non-generating request (Anthropic `max_tokens: 0`, OpenAI
   `prompt_cache_options.prewarm`). That reads the prefix at the cache rate and
   restarts its lifetime. No agent turn happens, and nothing useful is produced.

Even when the cache is not kept warm, a long-idle campaign session benefits from
one maintenance turn shortly before its cache expires: the turn is cheap while the
cache is warm, and the milestone file is current when the user returns.

An action is taken only when it is expected to pay:

```text
P(user replies within the next lifetime) × cold_cost > action_cost
```

Both costs are in token equivalents. A maintenance turn's output counts as useful
work and is not charged against it. The probability comes from the user's observed
reply times. On a 5-minute Opus 5.5 cache a replayed request costs about 0.05× of
the prefix and a cold resume 1.25×, so up to about 25 replays still cost less than
one cold resume. Nothing is done on `neutral`, `learned` or `capacity` surfaces, a
per-session cap bounds the actions, and keeping warm stops after `keep-warm-max-idle`
(default 2 hours) without a reply. Whether automated keep-warm traffic is acceptable
on subscription plans has to be checked against each provider's terms before this
ships.

## Configuration

The `inbox.*` keys are in [Configuration](Configuration.md#inbox-section) and
`configuration-keys-inventory.md` (M4, 2026-11-05: `default-priority` and the six
selector keys; the familiarity and navigation keys arrive with their milestones).
The `manager.*` keys are added when their milestones land.

| Key                           | Type                                | Default               | Purpose                                                                                                                                 |
| ----------------------------- | ----------------------------------- | --------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| `inbox.default-priority`      | `urgent\|high\|normal\|low`         | `normal`              | Priority of a session created without one                                                                                               |
| `inbox.cache-boost`           | boolean                             | `true`                | Apply the cache-warm boost                                                                                                              |
| `inbox.boost-threshold`       | integer (token equivalents)         | `25000`               | Minimum stake for a cache-warm boost                                                                                                    |
| `inbox.local-boost-threshold` | duration                            | `10s`                 | Minimum expected prefill time for a cache-warm boost on local inference                                                                 |
| `inbox.recency-window`        | duration or `off`                   | `10m`                 | How long a session that just stopped stays boosted                                                                                      |
| `inbox.reach-margin`          | duration or `auto`                  | `auto` (60 s / 3 min) | Time a user needs to answer an item                                                                                                     |
| `inbox.notify-before`         | duration or `off`                   | `off`                 | Raise `SessionCacheExpiring` this long before a boosted deadline                                                                        |
| `inbox.familiarity-window`    | duration                            | `2h`                  | How long after the operator's last interaction a session counts as familiar                                                             |
| `inbox.familiarity-dwell`     | duration                            | `20s`                 | Foreground time on a task-details page that counts as an interaction                                                                    |
| `inbox.navigation`            | `follow\|open`                      | `follow`              | What Next does in a terminal when no local window shows the session: follow it in the current session TUI, or open a new window or pane |
| `manager.auto-answer-timing`  | `elapsed\|cache-deadline\|earliest` | `elapsed`             | When the Manager's decision is evaluated; CLI `--auto-answer-timing`, env `AH_AUTO_ANSWER_TIMING`                                       |
| `manager.keep-cache-warm`     | `off\|auto`                         | `off`                 | Keep a waiting session's cache warm; CLI `--keep-cache-warm`, env `AH_KEEP_CACHE_WARM`                                                  |
| `manager.keep-warm-max-idle`  | duration                            | `2h`                  | Stop keeping a session warm after this long without a reply                                                                             |

## Testing Strategy

Tests follow
[Designing Automated Tests](../docs/contributors/Designing-Automated-Tests.md):
each behavior is tested at the lowest layer that encodes its rule and again at
the user-facing boundary that reaches it. Only the LLM is mocked, through the
LLM API Proxy scenario mock or `mock-agent`; time is controlled through the
server's injectable clock or paused tokio time. The milestone file names each
test and its harness.

- **Priority.** Domain-type, database and CLI-resolver unit tests; REST tests of
  `PATCH` and its SSE event, with a rejection twin for an unknown level; a fork
  through the REST path inheriting the parent's priority; `ah task --priority`
  reaching the REST session.
- **Warmth function.** Table-driven tests over every catalog row: anchor
  selection (session-tied requests only), lifetime from directives and defaults,
  sliding and fixed expiry, plan-state flip, invalidation, compaction deadline,
  stake, and the `learned` fit against synthetic (gap, hit) samples. Pure
  function, real catalog and price-table files, and the repository's recorded
  Claude Code requests. A test keeps the catalog and the lifetime table in step.
- **Capture to estimate.** Real agent binaries behind the LLM API Proxy, whose
  scenario returns provider-shaped usage with cache fields, with the server clock
  advanced past the deadline. The test asserts the `cacheWarmth` the REST server
  publishes after each turn and the SSE `cache_warmth` events; its twin disables
  capture and asserts the activity-only fallback.
- **Claude Code status line.** Launch-settings unit tests, and a real Claude Code
  in the native TUI harness behind the proxy, asserting that `expires_at` reaches
  the estimate and outranks the capture.
- **Selector.** Unit tests of the ordering rules, including the agent-asked boost
  (one level, never `urgent`, after timed boosts, not stacked with the others, its
  reason in the line); a REST test of
  `GET /api/v1/inbox`; WebUI view-model tests with a test clock, a scenario test,
  and a Playwright test against the mock server asserting the order, the
  explanation lines, the countdown, that no money is shown, and that the visible
  item is not replaced while it is shown; a contract test keeping the mock server's
  responses on the server's OpenAPI schema; a TUI golden snapshot.
- **Navigation.** Playwright against the mock server: Next opens the top item's
  task-details page focused on its question card, or the feedback request's row
  opened at the top of its session's central column;
  Prev walks visit history; answering does not navigate; Alt+[ and Alt+] work
  inside and outside text fields (amended 2026-11-19, TDP-REQ21); no modal exists.
- **Familiarity.** Unit tests of the interaction rules (message, attach, dwell
  threshold) with a test clock; a REST test that an item entering the inbox for an
  unfamiliar session with a stale summary schedules exactly one refresh and a
  familiar one none; a WebUI test that the summary leads only unfamiliar items.
- **Drafts.** A Manager golden-snapshot test of the Draft answer prompt; a REST and WebUI test that a draft appears on the item, Send draft
  delivers it through `Session::deliver`, and a draft arriving after the operator
  answered is discarded; a timer test that `time-to-answer` is held while the
  item is on screen.
- **Auto-answer timing.** Schedule unit tests per mode, and a Manager
  golden-snapshot test in the style of
  [Agent Question Automation, Layer 5](Agent-Question-Automation.md#layer-5--manager-stream-golden-snapshot-e2e-for-auto-answering-the-load-bearing-coverage):
  with the category permitted, the Manager answers before the deadline; with it not
  permitted, it only steers.
- **Keep-warm.** Strategy-selection and expected-pay unit tests; a replay test on
  recorded requests; a real Claude Code fork behind the proxy whose request
  reproduces the parent's prefix and moves the parent's deadline; a twin on a
  request-billed surface where nothing is sent.
- **Live confirmation is manual.** No automated test calls a real provider. The
  experiments in
  [the lifetime dossiers](../docs/research/Prompt-Cache-Lifetimes/README.md) are
  repeated by hand when the catalog's evidence is renewed, and their results
  replace `learned` defaults.

## Open Questions

1. Which agents and surfaces can keep a parent warm through a fork
   ([Fork Keep-Warm](../docs/research/Prompt-Cache-Lifetimes/Fork-Keep-Warm.md)).
2. Do provider terms allow automated keep-warm traffic on subscription plans?
3. Is 10 minutes the right default recency window?
4. Is 2 hours the right familiarity window, and should it grow with how long the
   operator spent on the session?

## Implementation Outline

A `.plan.org` in `milestones/` is written once this spec is approved. The expected
order:

1. Session priority: storage, timeline event, REST, CLI, configuration.
2. Surface catalog and `ah_llm_cost::warmth`, with the table-driven tests.
3. REST `cacheWarmth` and SSE, fed by capture, activity and learned sources.
4. Claude Code status-line source.
5. Next-item selector and WebUI changes.
6. Deadline-anchored auto-answer timing.
7. TUI parity.
   7a. Prev / Next navigation replacing the modal; the familiarity record and
   summary refresh at inbox entry; drafts on the item.
8. Maintenance turns before expiry for campaign sessions.
9. Keep-warm strategies (experimental), gated per agent and surface by the fork
   results.

## Related Specifications

- [WebUI PRD → Input Required Modal](WebUI-PRD.md#input-required-modal)
- [Agent Question Automation](Agent-Question-Automation.md)
- [Manager Agent → Autonomy bias](Manager-Agent.md#autonomy-bias)
- [Prompt Caching](3rd-Party-Agents/Prompt-Caching.md)
- [LLM Request Capture → Cost and Cache Accounting](LLM-Request-Capture.md#planned-changes-cost-and-cache-accounting)
- [Notification Routing](Notification-Routing.md)
- [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md)
- [Persistent Agents → How a fork is made](Persistent-Agents.md#how-a-fork-is-made)
- [Configuration](Configuration.md)
