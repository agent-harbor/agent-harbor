---
title: Halt Discovery
status: Draft
last_updated: 2026-12-18
---

<!-- cspell:words humantime promt -->

# Halt Discovery

## Overview

[Agent-Anti-Halting.md](Agent-Anti-Halting.md) covers the halting mechanisms
we already know about: hung commands, interactive prompts, safety
confirmations, stalls the command-trace shim can see. Sessions still halt for
reasons none of those detectors cover, and we usually learn about each new one
only when someone notices a fleet session sitting idle.

This spec adds four things:

1. The LLM proxy absorbs a provider overload that would otherwise make Codex
   end its turn with "Selected model is at capacity".
2. A detector that does not care _why_ a session halted. It notices that the
   proxy has seen no LLM request from a session for a configured time. Every
   halt, whatever its cause, eventually looks like this. It is on by default
   and notifies.
3. An opt-in investigation step: when the detector fires, Agent Harbor starts
   a separate agent session that works out why the stalled session stopped,
   and files a bug report when the cause is a halting mechanism we have no
   coverage for yet. Optional full capture of the session's LLM traffic in its
   AHR file gives the investigator the evidence it needs.
4. When the proxy cannot absorb an overload in time and the agent ends its
   turn on it, Agent Harbor resumes the session by itself once the provider
   answers again, retrying at growing intervals.

Together these turn halts we have never seen into issue files, so coverage
grows from what actually happens on real machines.

## Authoritative Requirements

These are the operator's requirements (2026-10-23). The design below serves
them; refinement never edits them.

### HD-AREQ1: Codex does not stop on a provider overload that a retry would get past

When the provider is briefly overloaded, a Codex session behind the proxy
carries on with its turn instead of stopping with "the current model is at
capacity". The proxy retries with backoff before Codex sees the failure.
Failures that retrying cannot fix (usage limits, quota, context length,
policy rejections) still reach Codex unchanged.

### HD-AREQ2: A session that stops making LLM requests is noticed, whatever the cause

When the proxy sees no LLM request from a session for a configured length of
time, Agent Harbor records that the session has gone silent. This detector
must not depend on knowing the halting mechanism in advance.

### HD-AREQ3: A silent session can be investigated automatically

With a configuration option enabled, Agent Harbor responds to a silent
session by launching a new agent session whose task is to find out why the
silent session stopped.

### HD-AREQ4: Novel halting mechanisms become bug reports

When the investigating session confirms that the session stalled because of a
halting mechanism Agent Harbor has no coverage for yet, it files a bug report.
It does not file one for a mechanism that is already covered.

### HD-AREQ5: The full LLM traffic of a session can be kept in its AHR file

With a configuration option enabled, the session's AHR file holds the full LLM
proxy traffic: every request and every response the agent exchanged through
the proxy.

### HD-AREQ6: A session stopped by a provider overload resumes on its own

(operator, 2026-12-02) When the proxy's retries cannot get past a provider
overload, the proxy gives up before the agent's own timeout would end the
request, and Agent Harbor later resumes the stopped session by itself with a
prompt such as "The session was interrupted due to Codex server overload.
Please resume all work". It retries at growing intervals up to a cap (on the
order of 15 minutes). A maximum number of resume attempts bounds it: `0`
disables the feature, and the default is very high, so it is on unless
switched off.

### HD-AREQ7: The overload hold of one turn is bounded, and Codex's timers are measured per version

(operator, 2026-12-07) Asked whether the hold of one turn should be bounded
(Codex re-sends a handed-back request up to about 30 times, each with a
fresh proxy budget of about 4.5 minutes, so one turn can be held for about
90 minutes), the operator answered: 'Configurable, 60m default. We also
need to measure this for each codex version in the future. You should
become part of the capability model'.

### HD-AREQ8: The silence detector is on by default, and notifies

(operator, 2026-12-07) Asked "Make it on by default?", the operator
answered: "On by default, notify". (On 2026-12-02 they had said the detector
"deserves to be turned on".)

Why: a halt nobody opted in to watching is the halt nobody learns about.
Observed as: a session launched with no `[anti_halting.proxy_silence]`
configuration is watched and its silences are notified, not investigated.

### HD-AREQ9: The investigator is given a configurable prompt file

(operator, 2026-12-07) Asked to turn the investigator on and where it should
file, the operator answered: "The investigator should be given a
configurable prompt file. In my own fleet (managed by my dotfiles, we should
set a promt that files the issues in the agent-harbor repo)".

Why: where and how a fleet files its halts is the fleet owner's policy, not
Agent Harbor's. Observed as: the text of the configured file reaches the
investigating session's task; a file that cannot be read is reported and no
investigation starts.

## Agent-proposed additions (pending operator confirmation)

- **Silence is classified, not just timed.** The proxy knows how the last
  exchange ended, so it can tell "the agent is waiting for its human" from "the
  agent should have sent another request by now". This is what lets the
  detector avoid the false alarms that made the existing `complete_stall`
  signal unpublishable (see
  [Agent-Anti-Halting.md § Stall detection](Agent-Anti-Halting.md)).
- **The investigator never acts on the stalled session.** It reads; it does not
  type into it, resume it, or kill it. Recovery stays with whoever owns the
  session.
- **Duplicates are folded, not refiled.** A second occurrence of a known novel
  mechanism is appended to the existing issue.
- **Captured traffic is redacted and size-bounded**, and refused under the same
  policy that already refuses raw body capture for third-party grants.

## Provider overload absorption

Serves: HD-AREQ1.

[Fault-Injection-and-Credential-Switching.md](3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md)
already requires the proxy to retry Codex's `server_is_overloaded`, because
Codex does not retry it itself. This section states what that means for the
OpenAI Responses API.

### What Codex receives today

Codex (`codex-rs`, Responses API only) stops its turn with `ServerOverloaded`
("Selected model is at capacity. Please try a different model.") on either of
two signals. It sends Responses requests as `POST {base_url}/responses`, or,
with its built-in `openai` provider, over a Responses WebSocket on the same
path; there each event is one text frame, and an error status arrives as a
wrapped `{"type":"error","status":503,"error":{…}}` frame.

| Signal                                                                     | Arrives                                           | Codex retries?                                                                                     |
| -------------------------------------------------------------------------- | ------------------------------------------------- | -------------------------------------------------------------------------------------------------- |
| HTTP 503 with body `{"error":{"code":"server_is_overloaded",…}}`           | before any stream                                 | 4 quick HTTP retries (200 ms doubling); then, at the turn level, only if a `Retry-After` was given |
| SSE `response.failed` with `response.error.code == "server_is_overloaded"` | inside a 200 stream, possibly after output events | only if the event carries `error.headers` with a retry-after value                                 |

Without a server-supplied retry delay, the turn ends. Measured with the real
CLI (`crates/llm-api-proxy/tests/codex_overload_absorption.rs`): six 503s end
the turn after five requests, and a `response.failed` overload ends it after
one request, before or after output. Codex `0.162.1` behaves as the table
says; Codex `0.154.0` (the version this repository's development shell pins)
ends the turn on `server_is_overloaded` even when a retry delay accompanies
it. Both versions re-send a retryable server error (`code: server_error`), and
`0.162.1` waits out its retry delay first.

### Required behaviour

- **Recognise the signal.** A 503 whose body names `server_is_overloaded` is an
  overload whether or not it carries `Retry-After`. The proxy holds and retries
  it with exponential backoff, within the existing overload-hold budget: a
  request has one budget, which these retries and the 429/529 capacity hold
  both draw on.
- **Hold back the start of a stream.** The proxy withholds a Responses stream
  until the first event that carries model output (a text or reasoning delta,
  or a tool call), or a byte budget, whichever comes first. A
  `response.failed` overload that arrives while the stream is held back is
  retried transparently, exactly like the 503.
- **After output has been forwarded,** a transparent retry is impossible. The
  proxy rewrites the overload `response.failed` into a retryable server error
  (`code: server_error`, the provider's message kept) whose `error.headers`
  carry a retry-after delay. Codex's turn loop then re-sends the request
  itself.
- **When the proxy's own budget runs out,** it returns the overload to Codex
  the same way, as a retryable server error with a `Retry-After`, so Codex's
  bounded turn-level retries still apply before the turn ends.
- **Never retry the non-transient classes:** `context_length_exceeded`; the
  quota codes (`insufficient_quota`, `credit_balance_exhausted`,
  `organization_spend_limit_exceeded`, `project_spend_limit_exceeded`);
  `usage_not_included`; 429 `usage_limit_reached`; the policy codes; and 400
  `invalid_request`. Those go to Codex unchanged, or to credential switching
  where that already applies.
- **Both proxy paths.** The request-rewriting path and the MITM path behave the
  same, and the MITM path does so on both Codex transports: HTTP, and the
  Responses WebSocket, where a held-back overload is retried by re-sending the
  turn's `response.create`.
- **Count it.** Each absorbed overload is recorded as a prevented halt
  ([Prevented-Halts-Metric.md](Prevented-Halts-Metric.md), "Rate-limit
  absorbed"): the proxy publishes one episode per request (or WebSocket turn)
  on its notification socket, and the recorder writes it to the session's AHR
  file as a `ProxyRateLimitAbsorbed` event, followed by the
  `ProxyRateLimitAbsorbedReason` that records the held answer as an overload,
  so the metric counts it as `proxy.overload`. A transparent retry and a
  rewrite after output each count; a hand-off at the end of the budget does
  not, because the overload then reaches the agent, and neither do the
  retries of a request (or WebSocket turn) that then fails or is abandoned.

### Coverage notes

- The MITM path absorbs overloads of Responses inference requests only
  (`POST …/responses` and the Responses WebSocket); other Codex traffic passes
  through as before.
- The overload tests run on **Linux and macOS**, on all four transports
  (no-proxy baseline, request rewriting, MITM over HTTP, MITM over the
  Responses WebSocket). Measured on `m4` (macOS 25.5.0, arm64) with Codex
  0.154.0: `crates/llm-api-proxy/tests/codex_overload_absorption.rs`, 25
  passed, 0 failed, 0 skipped in 95.9s — the same count and the same
  assertions as the Linux run
  ([Halt-Discovery milestones](../milestones/2026-10-23-Halt-Discovery.milestones.org),
  H5).
- The end-to-end prevented-halt count
  (`crates/ah-command-trace-e2e-tests/tests/codex_overload_prevented_halt.rs`)
  holds on macOS over all three proxy paths, under the test harness as well as
  by direct invocation. Its `rewriting` cell was one of the cells the
  now-closed macOS harness gap affected; see "The macOS harness gap, and what
  closed it" under
  [LLM traffic capture in AHR](#llm-traffic-capture-in-ahr).
- **The interposition shim is on the macOS MITM paths and off the Linux ones,
  and that changes the mechanism only.** With no `--node-connect-shim`,
  `raw-tls-mitm-launch` builds `Redirector::Native`, which injects the
  command-trace cdylib into the agent — `LD_PRELOAD` on Linux,
  `DYLD_INSERT_LIBRARIES` on macOS. The Linux Codex binary is statically
  linked and therefore preload-immune, so the shim never loads there. The
  macOS Codex 0.154.0 is a dynamically linked Mach-O (`DYLDLINK`, against
  `libSystem`) behind a Nix sibling wrapper, so it does load: measured over
  both MITM paths, the shim's constructor ran in all 32 Codex launches, twice
  each — once in the 50 KB wrapper `bin/codex` (skip count 1, so the dylib is
  deliberately carried through the wrapper's `exec`) and once in the real
  `bin/.codex-wrapped` (skip count 0, which hides
  `DYLD_INSERT_LIBRARIES` so it propagates no further; no third executable
  ever reported the shim, so nothing leaks into the system `arm64e` tools).
  Both constructor runs entered connect-redirection-only mode. Every TCP
  `connect(2)` Codex made then passed through the shim's hook — 77 of them —
  and **every one was `no-match`, none redirected**: the addresses requested
  were the MITM listener on loopback, which Codex got from `HTTPS_PROXY`,
  never the dummy redirect origin the flag requires. Redirection on this path
  is `HTTPS_PROXY`'s on both platforms; the shim's presence is a difference in
  what is loaded, not in what is absorbed, and the per-transport assertions
  hold identically. One consequence worth naming: the shim's injection, the
  bounded wrapper-chain skip count and the preload-hide step are exercised
  inside a real agent **only** on macOS, because on Linux the preload cannot
  take — so macOS coverage of this path is a superset of Linux's rather than
  a gap in it.

## Resuming after an overload the proxy could not absorb

Serves: HD-AREQ6. Codex first; the mechanism is not specific to one agent.

### The proxy gives up before the agent does

The overload hold has a fixed budget today (`OverloadPolicy` in
`crates/llm-api-proxy/src/overload.rs`: 300 s, and at most 10 retries backing
off from 1 s, doubling, capped at 30 s), set without reference to the agent's
own limits. Codex has its own timeouts and retry counts
(`stream_idle_timeout_ms`, `websocket_connect_timeout_ms`,
`request_max_retries`, `stream_max_retries` in its provider configuration;
Agent Harbor sets none of them, so Codex's defaults apply). When Codex's timer
fires first, Codex sees a timeout instead of the proxy's retryable hand-off.
As measured below, only the Responses WebSocket gives Codex such a timer.

**Measured** with the real binary, not taken from documentation: Codex
`0.154.0` (this repository's development shell) and `0.167.1` (the newest
installed), on `gpu-server-002` (Linux x86_64), 2026-12-02. The two versions
behave the same except where the table says otherwise. Each measured version
is a row of the agent capability record, `VERIFIED_OVERLOAD_TIMINGS` in
`crates/ah-agents/src/overload_timing.rs` (HD-AREQ7): its stream-idle,
response-header and WebSocket-connect timers, its stream and request retry
counts, the re-sends of one turn, and whether it waits out `Retry-After`,
each citing the test below that measured it. A Codex release gets a row by
being measured with those tests, never by widening a range.

| Codex waits for                                                                  | Transport                                | Timeout at Codex's defaults                                              | Re-sends before the turn ends                                                                                                                                      |
| -------------------------------------------------------------------------------- | ---------------------------------------- | ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| response headers                                                                 | HTTP                                     | none: one request still waited on after 998 s (0.154.0), 996 s (0.167.1) | none                                                                                                                                                               |
| the `101` answering a WebSocket upgrade                                          | WebSocket                                | 15.0 s (`websocket_connect_timeout_ms`)                                  | 5 (after a start-up prewarm upgrade), then the turn falls back to HTTP                                                                                             |
| the next stream event, before the first or after output                          | HTTP                                     | 300.0 s (`stream_idle_timeout_ms`)                                       | 5 (`stream_max_retries`), about 0.2 s doubling between them; the turn then fails with "idle timeout waiting for SSE"                                               |
| the next event after a `response.create`                                         | WebSocket (built-in `openai` and custom) | 300.0 s                                                                  | 5, each on a new socket; the turn then falls back to HTTP, which sends it 6 more times                                                                             |
| (an answer) the proxy's hand-off: `503`, retryable `server_error`, `Retry-After` | HTTP                                     | —                                                                        | 4 (`request_max_retries`) within each of the 6 stream attempts: 30 requests. 0.154.0 ignores `Retry-After` (about 0.2 s doubling); 0.167.1 waits it out every time |

Codex's start-up prewarm on the WebSocket (`generate: false`) is abandoned
after 15 s and is not an attempt of the turn.

- **What a hold looks like to Codex.** On the request-rewriting path and on
  the MITM over HTTP the proxy holds a request before any response header,
  so no Codex timer runs: Codex waits for as long as the proxy holds, and the
  hold never meets an agent timeout. On the MITM Responses WebSocket the
  upgrade is already answered, so the hold is a wait for the next event, and
  the 300 s stream-idle timeout governs it. The default policy ends the hold
  at its retry cap, 181 s of backoff: measured on the MITM WebSocket with the
  built-in provider and a provider overloaded throughout, the first overload
  to the hand-off took 181.4 s (0.154.0) and 181.3 s (0.167.1), so Codex saw
  the hand-off.
  Codex's timer would fire first only if the policy were configured to hold
  past 300 s on that path; the deadline below ends such a hold first.
- **Each re-send opens a fresh budget.** The budget belongs to one HTTP
  request, or to one `response.create` on the WebSocket. A request Codex
  re-sends, whether after its own stream-idle timeout (on a new socket) or
  after a hand-off, starts a new budget at the first backoff. One turn can
  therefore be held for many budgets: on HTTP up to 30, one per request in
  the row above (30 × 181 s, about 90 minutes, at the default policy); on the
  WebSocket one per re-sent `response.create`. HD-AREQ7 caps that total
  (§ "One turn's hold is capped" below). 0.167.1 also waits the
  hand-off's `Retry-After` (30 s at the default policy) before each re-send;
  0.154.0 re-sent 0.3 s after it. A `response.create` Codex abandoned is
  still re-sent upstream once, when the backoff it was waiting out ends.
- **Reproduce.** `crates/llm-api-proxy/tests/codex_overload_absorption.rs`
  measures the Codex on `PATH`, or `AH_CODEX_BINARY`: the `codex_*` timeout
  tests (`codex_stream_idle_timeout_*`,
  `codex_waits_for_http_response_headers_without_a_timeout`,
  `codex_websocket_upgrade_timeout_then_http_fallback`,
  `codex_resends_a_retryable_handoff_thirty_times`) run against a stalling
  server with the timeouts scaled to 1.5 s through Codex's own settings; with
  `AH_CODEX_TIMEOUTS_AT_DEFAULTS=1` they set nothing and assert the defaults
  above (up to an hour each, so this is a one-off, not part of the regular
  suite). The `proxy_hold_against_codex_idle_timeout_*` and
  `handoff_resends_open_fresh_budgets_*` cells measure the hold and the fresh
  budget through each proxy path.
- **The hold ends before the agent's timeout,** with a margin, and the proxy
  then hands the overload back exactly as § Provider overload absorption
  says: a retryable `server_error` with a retry-after delay, never a bare
  `server_is_overloaded`.

**The deadline.** Per transport, the hold ends at the shortest agent timer
that runs during it, minus a margin. Where no agent timer runs, the
configured budget stands:

| Proxy path               | Where the hold sits                                                                                                    | Codex timer running during the hold (0.154.0, 0.167.1) | The hold ends at                                                                   |
| ------------------------ | ---------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------ | ---------------------------------------------------------------------------------- |
| Request rewriting (HTTP) | before any response header: the provider's answer is buffered whole                                                    | none                                                   | the budget (300 s, 10 retries: 181 s of backoff at the defaults)                   |
| MITM over HTTP           | before any response header: a held-back stream start is withheld together with its `200` status line and headers       | none                                                   | the budget                                                                         |
| MITM Responses WebSocket | after the upgrade, between `response.create` and the turn's first forwarded frame: the turn's frames are all held back | stream idle, 300 s, from `response.create`             | the budget or 270 s after `response.create` (300 s − 30 s margin), whichever first |

- **Measured from when the timer starts.** Codex starts its stream-idle
  timer as it sends `response.create`, and each event frame it receives
  restarts it. While a turn is held back no frame of it reaches Codex, so the proxy
  measures the deadline from the moment it relays that `response.create`.
  Every re-send opens a fresh budget and a fresh deadline, because Codex
  starts a fresh timer for it.
- **Enforced at each retry decision and on the re-send in flight.** A
  backoff wait that would end past the deadline is not started; the overload
  in hand is handed back at once with the `Retry-After` that wait would have
  been. The deadline counts wall time since the timer started, so time spent
  waiting for the provider's answers counts as well as the backoff. A
  re-sent `response.create` whose answer has not arrived by the deadline is
  abandoned: the proxy hands back the overload that re-send answered, with
  the same `Retry-After`, and closes the socket (upstream and to Codex), so
  the abandoned attempt's answer can never reach Codex as part of a later
  turn and the provider stops generating it. Codex retires a socket on a
  stream error in any case and re-sends on a new one. Without this bound a
  backoff ending just inside the deadline leaves only the margin for the
  provider's answer, and a slow answer would carry the hold past Codex's
  timer.
- **The margin, 30 s,** covers what the proxy does not control: the
  delivery of the hand-off, and the gap between Codex starting its timer and
  the proxy relaying `response.create`. It is the margin the
  rate-limit wait-out keeps below a measured client timeout
  (`CLIENT_HOLD_SAFETY_MARGIN` in `crates/llm-api-proxy/src/rate_limit_wait.rs`).
  At the defaults the deadline never binds (the retry cap ends the hold at
  181 s); it binds when the budget, the attempt cap or the backoff is
  configured to hold longer.
- **The agent's timer comes from the capability record, per version.**
  The stream-idle timer the deadline counts down is the one the agent
  capability record measured for the session's agent version
  (`VERIFIED_OVERLOAD_TIMINGS` in `crates/ah-agents/src/overload_timing.rs`,
  HD-AREQ7). The launcher, which probes the agent's `--version`, resolves the
  record into an `AgentOverloadTimingSpec`
  (`crates/ah-domain-types/src/overload_timing.rs`) and hands it to the
  capture proxy as `raw-tls-mitm-launch --agent-overload-timing <json>`, as
  it hands over the monitor bootstrap; the proxy keeps no copy of the
  record. On each Responses WebSocket the proxy re-checks the version the
  upgrade's `User-Agent` names (Codex's product token is its originator:
  `codex_cli_rs`, `codex_exec` under `codex exec`, `codex-tui` in the TUI)
  against the row's verified range, and takes the row's timer when it is
  inside. Outside it, with no version in the header, or with no record for
  the session (an agent or version nobody measured, a proxy started without
  the launcher), the deadline **fails closed** to the configured timer
  below, Codex 0.154.0's and 0.167.1's 300 s by default, and the proxy logs
  why the record did not apply.
- **Configuration.** `OverloadPolicy` in
  `crates/llm-api-proxy/src/overload.rs`, set on the proxy's command line
  like the rest of the policy: `agent_stream_idle_ms`
  (`--overload-agent-stream-idle-ms`, default 300000, Codex's measured
  `stream_idle_timeout_ms`; `0` means the agent runs no such timer and only
  the budget applies), the timer used when the capability record does not
  apply, and `agent_deadline_margin_ms`
  (`--overload-agent-deadline-margin-ms`, default 30000). A margin not
  smaller than the timer hands the first overload back at once. The proxy
  is told the agent's timer; it does not read Codex's configuration. Agent
  Harbor sets no `stream_idle_timeout_ms`, so Codex's default applies; a
  user who lowers it in their own Codex configuration below the proxy's
  `agent_stream_idle_ms` makes the deadline late by the difference.
- **HTTP has no held-back stream with a running timer.** On both HTTP paths
  the proxy sends Codex nothing, not even the `200`, until the hold-back
  ends; after it ends a later overload is rewritten as it is forwarded, with
  no hold. So no HTTP hold meets Codex's stream-idle timer, and the deadline
  applies to the WebSocket alone. A change that forwarded the status line
  before the hold-back ends would put that hold under the 300 s timer and
  must take the WebSocket's deadline.
- **Reproduce.** `proxy_deadline_hands_off_before_codex_idle_timeout_mitm_websocket`
  in `codex_overload_absorption.rs`, scaled: Codex's stream idle and the
  proxy's `agent_stream_idle_ms` both 1.5 s, a 0.5 s margin, and a policy
  that alone would hold for 0.4 s, 0.8 s, 1.6 s … within 60 s. Without the
  deadline Codex reports "idle timeout waiting for websocket"; with it the
  proxy retries once, hands the second overload back, and Codex re-sends.
  Measured on 0.154.0 and 0.167.1 alike. A release Codex does not report
  its first retry on the WebSocket as an `error` event, so
  the test gives the provider enough overloads that Codex retries more than
  once either way.
  `proxy_deadline_bounds_the_resend_in_flight_mitm_websocket` covers the
  re-send in flight: Codex's stream idle and `agent_stream_idle_ms` 4 s, a
  1 s margin, a provider that takes 2 s to answer anything and a 0.4 s
  backoff, so the re-send leaves at 2.4 s, within the deadline, and its
  answer would arrive at 4.4 s. Bounded only at the retry decision, Codex
  reports "idle timeout waiting for websocket"; bounded in flight, the
  proxy hands the overload back at 3 s and Codex re-sends.

### One turn's hold is capped

Serves: HD-AREQ7. Each re-send opens a fresh budget, so without a bound one
turn is held for as long as the agent keeps re-sending: about 90 minutes
against Codex's 30 re-sends at the default policy.

- **The cap.** `[anti_halting.overload_resume] max_hold` (default 60
  minutes, the operator's) bounds the total time the proxy holds one agent
  turn on provider overloads. The turn's hold is counted on the wall clock
  from the first overload of its held sequence (§ "The recorder resumes
  the session" → "What the proxy publishes": the sequence opens with the
  first overload of the first request handed back, and carries on through
  the agent's re-sends), or,
  before any hand-off, from the request's own first overload. A new turn
  starts the count again (below). Time spent
  waiting for the provider's answers and between the agent's re-sends
  counts as well as the backoff. Only the main conversation's requests
  count from the sequence: a sub-agent's or a side call's request is held
  under its own budget alone, as it takes no part in the sequence.
- **Enforced at each retry decision, on every path.** A backoff that would
  carry the turn's hold past the cap is not started, exactly as for the
  agent's deadline: the overload in hand is handed back at once with the
  `Retry-After` that wait would have been. A request the agent re-sends
  after the cap is handed back at its first overload, with no retry, so
  the agent's own re-sends run out within seconds and its turn ends; the
  recorder's resume schedule then takes over (§ "The recorder resumes the
  session"). The request-rewriting proxy (HTTP and WebSocket) and the MITM
  (HTTP and the Responses WebSocket) all decide it where they decide a
  retry. A re-send already in flight when the cap passes is not abandoned
  for it: its answer is awaited, and the next decision hands back, so the
  cap is overrun by at most one provider answer (the agent's deadline still
  bounds that answer on the WebSocket).
- **Each turn has the whole cap** (the operator's ruling is per turn;
  the manager's design, anti-halting-mgr, 2026-12-09). The held sequence
  stays open until an answer ends it, so it outlives the turn the cap
  ended: the turn the recorder's resume prompt starts, or one a human
  types, meets a sequence that is already past the cap. The recorder
  therefore tells the proxy when it begins a new turn while a held
  sequence is open: when it pastes the resume prompt (before the submit
  key sends the turn's request) and whenever a human's input moves the
  session's attended clock (§ "Stop" → "A human types"). It sends an
  `OverloadTurnStarted` frame naming the sequence on its notification
  connection, as it sends a probe, and the proxy restarts that sequence's
  turn hold: the new turn's first request is held from its own first
  overload, and once that request is handed back the agent's re-sends of
  the turn count from there, together, as before. The sequence itself, and
  the `heldMs` its notices report, run on from its first overload. The
  agent's own re-sends are not new turns and stay capped together. A
  request already held when the frame arrives keeps the count it started
  with, and the turn's count then runs from that request's first overload;
  so a human typing while a turn is held moves that turn's count forward
  only to the first overload of the request then held, not to the input. The proxy cannot tell a new turn by itself on every path
  without the agent's own turn id, which was not measured on both Codex
  versions and transports, so it takes the recorder's word. The frame is
  sent only for a sequence the proxy published, and every proxy that
  publishes held sequences reads it (both were introduced with this
  milestone); a proxy that could not decode it would stop reading that
  connection's frames, as for the probe.
- **Who sets it.** The recorder that resumes the session declares the cap
  to the command it records (`AH_OVERLOAD_MAX_TURN_HOLD_MS`, whole
  milliseconds; `ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV`),
  and the capture proxy that command starts (`raw-tls-mitm-launch`,
  directly or through `ah agent start`, whose Linux sandbox passes the
  variable on) reads it. `--overload-max-turn-hold-ms` on the proxy's
  command line sets it for a proxy started otherwise, and wins over the
  declaration. Without either the proxy applies no cap. Only `ah agent
record` (interactive or `--headless`) declares it, and only while the
  resume is on (`max_attempts` above zero), the capture can reach it (it
  has a notification socket or sink) and it is not nested in an enclosing
  capture: a turn the cap ended is resumed only by that recorder, so with
  no such recorder (the headless passthrough recorder of a REST-launched
  session, a proxy started on its own, `max_attempts = 0`) the cap would
  only stop the session sooner, and the turn is held as before. Whether
  REST-launched sessions get the cap waits on the operator's decision about
  them.
- **Trusted scopes only.** `max_hold` is read from trusted scopes only, like
  `prompt` and `max_attempts` (§ Configuration below): it trades HD-AREQ1's
  absorption against HD-AREQ6's resume, and neither direction only
  tightens. A short cap hands every overload back at once, turning the
  absorption off for everyone who runs a repository; a long one keeps a
  stopped turn held instead of resumed. A key with no safe direction to
  clamp toward is not listened to from an untrusted scope, as the
  investigator's keys are not (agent-proposed, pending operator
  confirmation).
- **Reproduce.** `turn_hold_cap_hands_back_and_opens_an_episode_*` in
  `crates/ah-command-trace-e2e-tests/tests/codex_overload_resume_episode.rs`,
  on every path with the real Codex: `max_hold` scaled to 2.5 s against a
  policy that alone holds each request 12.6 s; the first request is handed
  back at the cap, a re-send after it at its first overload, Codex's turn
  ends and the resume episode opens. On the MITM paths the cap travels from
  the recorder's configuration through its declaration to the proxy; the
  request-rewriting proxy, which the test starts outside the recorder, takes
  the flag. The rule itself: `max_turn_hold_*` in
  `crates/llm-api-proxy/src/overload.rs` and
  `held_since_is_the_open_sequence_start_of_the_main_conversation` in
  `overload_sequence.rs`. The per-turn restart:
  `turn_hold_cap_restarts_for_the_resumed_turn_*` in the same e2e file
  (after the cap fires and the resume prompt is typed, the resumed turn's
  overload is held again, not handed back at once),
  `a_new_turn_restarts_the_turn_hold_of_its_sequence` and
  `a_new_turn_frame_restarts_the_sequences_turn_hold` in `llm-api-proxy`,
  and the driver's `a_typed_prompt_tells_the_capture_its_turn_began` and
  `a_human_input_tells_the_capture_a_new_turn_began`.

### The recorder resumes the session

- **Trigger.** The proxy publishes, on its notification socket, that a
  session's turn reached the agent as an overload: the hold ended (the
  budget, the attempt cap or the agent's deadline) and the hand-off was
  delivered. When the agent's turn then ends with no answer since, the
  recorder opens one overload-resume episode for the session.
  - **What the proxy publishes.** One notice per delivered hand-off, on
    every path and transport: when, the path and transport, the overloads
    it retried for that request, the backoff it waited, and the retry delay
    it handed over. A hand-off is delivered once the MITM has written it to
    the agent (the HTTP answer, or every frame of the WebSocket batch); the
    request-rewriting proxy publishes it as its handler hands the answer to
    its HTTP server, or after sending it on the WebSocket. The hand-offs of
    one turn form a held sequence (below), and the proxy also publishes
    another error that answers one of its requests and the sequence's end.
    None is a prevented halt: the overload reached the agent. Only the session's main conversation takes part: a request the
    agent marks as a sub-agent's or a side call's, read from its headers
    as **How a request's role is decided** in
    [LLM-Request-Capture.md](LLM-Request-Capture.md) reads them (a
    compaction is the main conversation's), neither opens, extends nor
    ends a sequence, because the turn whose end the recorder reads is the
    main conversation's, and a sub-agent or side call that answers while
    that turn is handed back says nothing about it. Codex marks a
    sub-agent's request with `x-openai-subagent`, but some of its side
    calls only with the `thread_source` of its `x-codex-turn-metadata`
    header: its interactive TUI's title call, sent beside the first turn,
    carries `thread_source` `system` on 0.154.0 and `thread_title` on
    0.167.1, its own `session-id`, and no `x-openai-subagent` (captured
    from both versions' TUI on `gpu-server-002`, 2026-12-06). Read as
    the main conversation's, its answer ended the held sequence as
    `answered` within milliseconds of the hand-off, so the stopped turn
    opened no episode (0.154.0) or one that closed at once (0.167.1). On
    the Responses WebSocket the handshake carries the same headers for
    every turn of the socket, and both proxies keep them for the role.
  - **Who is sent the notices.** A recorder of an older build ends its
    notification connection on a frame it cannot decode, so the proxy sends
    the notices only on an endpoint whose reader declared that it reads them,
    as it sends a call's usage timing: the recorder exports the endpoints it
    reads as `AH_NOTIFICATION_OVERLOAD_HOLD` (a platform path list) to the
    command it records, and a capture that command starts reads it. A
    recorder that declared usage timing may still predate the notices, so
    each has its own declaration.
  - **What cancels it.** An answer of the session's main conversation that
    is not a hand-off ends the held sequence, and the recorder disarms the trigger when it
    reads that end. This is how "no further successful LLM traffic" is
    observed: only the proxy can tell a hand-off from a success (a hand-off
    inside a `200` stream is a `response.failed`), and the recorder's LLM
    request records carry no status. An answer that is another error does
    not end the sequence: the proxy publishes it as a `failed` notice of
    the sequence, and the recorder disarms the trigger when it reads it,
    because that turn was not stopped by the overload, so it is not
    resumed as one. The sequence stays open until an answer ends it: an
    episode the failure leaves open (**Stop**, below) is closed by the
    resumed turn's answer, which ends that same sequence, and a later
    hand-off counts in it. An overload rewritten after output (an
    absorbed overload the agent re-sends itself) neither ends nor extends
    the sequence, and Codex's WebSocket warm-up is not an answer.
  - **What "the turn ends" is.** The recorder's `TurnEnded` wait, whatever
    produced it: for Codex, its `task_complete` in its session file, which
    the recorder reads when it records the session as a Codex session
    (`--agent-software codex`, as `ah agent start codex` does); for other
    agents, their hooks or the activity channel. A session whose agent
    process exits has ended rather than stopped: the exit is not a turn end,
    so it opens nothing, and an episode that its last turn end opened closes
    with the session (**Stop**, below).
  - **Once per stop.** The trigger is spent when the turn's end is read, so
    a turn end reported twice opens one episode. While an episode is open, a
    further stop belongs to it and opens nothing. The episode's id is its
    held sequence's id and its ordinal in the recording
    (`<sequence id>#<n>`).
  - **A hand-off read after the turn's end.** The notice and the turn's
    end reach the recorder by different routes (the notification socket;
    the agent's session file, hooks or activity channel), so the turn's
    end can be read first although the hand-off came before it (seen with
    Codex 0.167.1 through the request-rewriting proxy: the hand-off sent at
    701 ms on the proxy's clock, Codex's `task_complete` read at 729 ms and
    the notice at 730 ms). A turn end that finds nothing armed and no
    episode open is therefore remembered, and a hand-off read after it
    opens the episode at once when it can only be that turn's: its request
    waited a backoff (the notice's `waitedMs`) longer than the time since
    the turn end was read, so the request was already held when the turn's
    end was read, and no new turn began in between (a human's input or the resume
    prompt, as in § "One turn's hold is capped"). Only intervals on the
    recorder's clock and the notice's own interval are compared, never the
    proxy's clock with the recorder's. A hand-off that cannot be shown to
    precede the turn end only arms the trigger, as before; one handed back
    at its first overload (no backoff) is such a hand-off. The bound is
    the moment the turn's end was read, not the moment it happened: a
    request the agent sent in between (an input queued during the turn
    and sent as it ends) cannot be told from one held before the end, so
    the rule trusts the recorder to read a turn's end promptly.
- **Held time is visible** (the manager's call, anti-halting-mgr,
  2026-12-02, pending the operator's confirmation). No turn is bounded
  beyond the per-request budget for now: each re-send of the agent's is a
  free resume, and the session is not halted. One turn can still be held
  for many budgets (about 90 minutes against Codex's 30 re-sends at the
  default policy), so the proxy reports the turn's hold as a **held
  sequence**: it begins with the first overload of the first request the
  proxy hands back, goes on through the agent's re-sends and through any
  other error that answers one of them, and ends when an answer that is not
  an error reaches the agent. Every notice names the sequence and how long
  it has held the turn,
  measured on the proxy's clock from that first overload. A silence
  incident raised while a sequence is open links to the sequence by its id
  instead of raising a separate alarm (**The silence detector**, below).
- **The AHR record.** The recorder writes each notice as a
  `ProxyOverloadHold` event and each episode transition as an
  `OverloadResume` event:

  | Event               | Field            | Meaning                                                                                                                                                            |
  | ------------------- | ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
  | `ProxyOverloadHold` | `sequenceId`     | the held sequence                                                                                                                                                  |
  |                     | `phase`          | `handed_off` (one per delivered hand-off), `failed` (another error answered; the sequence goes on) or `ended`                                                      |
  |                     | `outcome`        | `answered` for `ended` (an answer reached the agent); empty otherwise                                                                                              |
  |                     | `transport`      | `rewriting-http`, `rewriting-websocket`, `mitm-http` or `mitm-websocket`                                                                                           |
  |                     | `attempts`       | `handed_off`: the overloads retried for that request before it                                                                                                     |
  |                     | `waitedMs`       | `handed_off`: the backoff that request waited                                                                                                                      |
  |                     | `retryAfterSecs` | `handed_off`: the retry delay handed to the agent                                                                                                                  |
  |                     | `handoffs`       | hand-offs in the sequence so far                                                                                                                                   |
  |                     | `heldMs`         | how long the sequence has held the turn, to this event                                                                                                             |
  | `OverloadResume`    | `episodeId`      | the episode                                                                                                                                                        |
  |                     | `state`          | `opened`, `wake` (one per scheduled wake, once the wake's provider probe has an outcome) or `closed`                                                               |
  |                     | `reason`         | `turn_ended_after_handoff` when opened; `llm_traffic_succeeded`, `human_input`, `session_ended`, `attempts_exhausted` or `abandoned` when closed; empty for `wake` |
  |                     | `sequenceId`     | the held sequence whose hand-off stopped the turn                                                                                                                  |
  |                     | `handoffs`       | the sequence's hand-offs when the turn ended                                                                                                                       |
  |                     | `heldMs`         | how long the sequence had held the turn at its last hand-off                                                                                                       |
  |                     | `attempt`        | `wake`: which wake of the episode it is, from 1                                                                                                                    |
  |                     | `probe`          | `wake`: what the probe found: `recovered`, `overloaded`, `failed`, `unanswered` (no answer in time) or `no_sequence`                                               |
  |                     | `prompted`       | `wake`: whether the probe's outcome has the recorder type `prompt` next (only `recovered`); written before it is typed                                             |
  |                     | `attempts`       | `closed`: the scheduled wakes the episode took                                                                                                                     |

- **Schedule.** The recorder waits `first_interval`, then doubles the wait
  after each attempt up to `max_interval`, and keeps retrying at
  `max_interval`. Every scheduled wake is one attempt; `max_attempts` bounds
  them, so it also bounds how long the session is retried.
- **Probe before prompting.** At each wake, the proxy first checks that the
  provider answers (one minimal request with the session's own credentials
  and model). While it is still overloaded, the wake counts as an attempt and
  no prompt is sent: a resume prompt re-sends the conversation, and one that
  fails at once wastes it. A probe that fails for another reason (an
  authentication error, a transport failure), finds no held sequence, or
  gets no answer from the proxy in time likewise counts as an attempt and
  sends no prompt: only a probe that finds the provider answering does (the
  manager's design (anti-halting-mgr, 2026-12-05)).
  - **The probe request.** At each hand-off of the session's main
    conversation the proxy keeps a reduced copy of the handed-back request,
    in memory only, until the sequence ends: its `model`, `instructions`,
    `store`, `stream` (set to `true` when it named none) and `reasoning`,
    with the input replaced by one user message, `ping`. The conversation,
    `tools`, `tool_choice`, `previous_response_id`, `prompt_cache_key`,
    `include` and every other member are dropped. The probe is sent where
    that request went, with the headers it went with (the session's
    credential among them): on the request-rewriting path to the provider
    the request was sent to, as the proxy mapped it; on the MITM to the
    upstream URL with the forwarded headers, through the credential broker
    when the session has one. A Responses WebSocket turn is probed with an
    HTTPS `POST` to the socket's URL, without the headers that describe
    only the socket: the WebSocket handshake's own (`Sec-WebSocket-*`,
    `Upgrade`, `Connection`) and the Responses WebSocket's beta in
    `OpenAI-Beta` (Codex sends `responses_websockets=2026-02-06`), any other
    beta it names staying. A provider path the proxy does not
    probe (a browser backend, OpenRouter, a subscription login that may
    not be cloaked or is not the ChatGPT backend) keeps no copy, and its
    probe fails.
  - **No output limit; the probe stops reading instead.** The probe sends
    no `max_output_tokens`: a reasoning model spends its reasoning against
    that limit, and the ChatGPT Codex backend refuses an integer below 16
    with `invalid_request_error` (CLIProxyAPI's Codex executor,
    `codexMinOutputTokens`; read, not measured here). The proxy reads the
    answer only until it decides the probe, then drops the connection.
  - **What it found.** A non-`2xx` answer that is the overload signal (a
    `503` naming `server_is_overloaded`) is `overloaded`; any other is
    `failed`, with its status and a description from its body. In a `2xx`
    stream the first output event, or the end of the turn without an error
    (`response.completed`, `response.incomplete`), is `recovered`; an
    overload `response.failed` (or wrapped overload `error`) is
    `overloaded`; another `response.failed` or `error` is `failed`. A
    lifecycle event such as `response.created` decides nothing: the
    provider's in-stream overload is a `response.failed` that follows it,
    before any output (the case the stream hold-back retries). A transport
    failure, a stream that ends undecided and a probe the provider does not
    decide within 60 s are `failed`; a sequence id with no open sequence is
    `no_sequence`. The probe is never retried.
  - **Not the session's traffic.** The probe goes straight to the provider
    with the proxy's HTTP client: not through the overload absorption, the
    credential switching or the limit recording. It is not captured or
    published as an LLM request, not counted for usage or cost, not seen by
    the silence detector, and it neither extends nor ends the held
    sequence.
  - **On the notification socket.** The recorder sends an
    `OverloadProbe` (the sequence id and its own probe id) on its
    notification connection, and the proxy answers with an
    `OverloadProbeResult` (the two ids, the outcome, the provider's status
    and the description) on that connection alone, never broadcast: a
    recorder of an older build, which ends its connection on a frame it
    cannot decode, never probes and so is never sent one. A proxy of an
    older build cannot decode the probe and stops reading that
    connection's client frames, its notifications going on, so the probe
    goes unanswered.
  - **Unanswered.** The recorder waits for the answer for
    `first_interval`, at most 60 s, so a probe never overlaps the next
    wake; with no answer by then the wake's probe is `unanswered`.
- **Resume.** When the probe succeeds, the recorder types `prompt` into the
  session as input, the way Agent Harbor's own input replay does (it does not
  count as a human keystroke for the attendance rule, and it does not end
  the episode as a human's input does): it pastes the prompt, inside
  bracketed-paste markers when the agent has turned bracketed paste on,
  and presses Enter (a carriage return) after the recorder's submit delay
  (`--initial-input-submit-delay-ms`, 500 ms), as the replay does. The
  Enter is not pressed when the episode closed in between (a human typed),
  since the composer then holds the human's text too. The wake's event
  is written before the paste.
- **Where the schedule runs.** The recorder that relays the agent's
  terminal (`ah agent record`, interactive or `--headless`) runs the
  schedule, the probe and the prompt in its own loop, never blocking it:
  the probe runs aside and its answer comes back to the loop. The headless
  passthrough recorder (`--passthrough --headless`, which a REST-launched
  session with a session socket runs) has no way to type into the agent:
  it opens and closes episodes by the same rule, but takes no wakes, sends
  no probe and types no prompt, and its episodes close only when the
  agent's LLM traffic succeeds again, or as `abandoned` once they outlive
  their schedule's span (**Stop**, below), which it checks every 100 ms;
  when its session ends, the recording ends
  with the episode still open, without a `session_ended` close.
- **Stop.** The episode ends when the agent's LLM traffic succeeds again (a
  resumed session, counted as below), when a human types into the session,
  when the session ends, or when `max_attempts` is reached. In the last case
  a Class 1 line is published on the
  [notification channel](Agent-Notification-Channel.md) and the session is
  left as it is. These four are the only stop conditions, with the
  `abandoned` close below for an episode none of them can reach: a
  non-overload error that ends the held turn (a `failed` notice) leaves
  the episode open, and the next wake's probe decides (the manager's design
  (anti-halting-mgr, 2026-12-05)); the sequence stays open too, so the
  resumed turn's answer still ends it and closes the episode.
  The Class 1 line is one `overload.resume.exhausted` event
  ([Agent-Notification-Channel.md § "1. Halting and stall detection"](Agent-Notification-Channel.md#1-halting-and-stall-detection)),
  published once per episode by the recorder that ran its schedule, on the
  session's own queue: `trust: substrate`, correlated by the session and
  the episode, its summary naming the session, the episode, the wakes taken
  and how long the proxy had held the turn. It is published whichever way
  the last attempt failed (its probe, or the turn its prompt resumed ending
  without an answer), and never retracted: Agent Harbor has stopped
  resuming the session. A session with no notification queue (none named,
  or its server keeps none) has the episode's `closed` event as its only
  record, and the recorder logs that. `ah agent record` hands its recorder
  the session's queue as the direct launchers do, for this line and for
  the silence incidents it records.
  `max_attempts` is reached as soon as the episode cannot take another
  attempt: when the probe of its `max_attempts`-th wake does not find the
  provider answering, or when the turn that wake's prompt resumed ends
  without an answer. The episode then closes at once, after exactly
  `max_attempts` wakes, rather than at a further wake one interval
  later.
  - **A human types** is the recorder's input stream as the attendance rule
    reads it (§ "Session silence detection"): keys and pastes at the
    recorder's terminal, a forwarded Ctrl-C, input on the session socket
    (a follower's terminal, the WebUI's), the dashboard's Stop, and a
    human's answer to a question the session parked. Agent Harbor's own
    input (its `--initial-input` replay, its injected notices, the resume
    prompt) is not. The recorder reads it from the attended clock that
    input stamps, so a keystroke from before the episode opened does not
    end it.
  - **The session ends** when the agent exits or the recorder closes the
    session (a stop request, `SIGTERM`). The close is written after the
    proxy's notices that were queued when the session ended, so an answer
    among them closes the episode as `llm_traffic_succeeded` instead. An
    upgrade's hand-over to a new recorder process is not the session's
    end: the old recorder writes no close.
  - **An episode nothing will close is `abandoned`** (the manager's
    design, anti-halting-mgr, 2026-12-09). Two cases:
    - **The recorder that takes the recording over finds it open.** A
      runner that adopts a session in a live upgrade continues its
      recording ([Live-Upgrades.md](Live-Upgrades.md) § Stop and resume,
      step 5), and its tracker never saw the episodes the runner before it
      opened. Before it continues the recording it reads it, and as it
      starts it closes each episode opened there and not closed as `abandoned`,
      naming the episode's sequence, hand-offs, held time and the wakes it
      took. The episode is not resumed across the hand-over: the new
      recorder's own rule opens a new episode at the turn's next stop.
    - **It outlives its schedule's span.** An open episode closes as
      `abandoned` once it has been open longer than its schedule could
      take: the waits before `max_attempts` wakes (the schedule above),
      plus, for each wake, the longest its probe is awaited
      (`first_interval`, at most 60 s) and the longest the proxy holds the
      turn its prompt resumes (`max_hold`), plus one `max_interval` of
      margin. All of it is the configuration's; at the defaults it is
      about 53 days. Only an episode stuck where nothing moves it reaches
      it: a probe that never comes back, a resumed turn that never ends, a
      recorder that takes no wakes (the headless passthrough recorder).
      An `abandoned` episode is no resumed session and is not counted
      (**Count it**), and its close ends the window in which the resumed
      turn's absorbed overload folds into it, so the session's absorbed
      overloads count again after it.
- **Count it.** A resumed session is a prevented halt
  ([Prevented-Halts-Metric.md](Prevented-Halts-Metric.md), source "Resumed
  after an overload"), one count per episode: an episode that closed
  `llm_traffic_succeeded` after its prompt was typed. An episode closed for
  a human, the session's end, exhaustion or as `abandoned` is not counted,
  nor one whose
  traffic succeeded with no prompt typed. The resumed turn's request may
  meet an overload the proxy absorbs; that absorbed overload is the
  answer that closes the episode, so it is not counted a second time under
  "Rate-limit absorbed".
- **The silence detector.** A silence the overload explains links to it
  instead of raising a second alarm: the incident is written to the AHR
  with the link in `linkedInterventionId`, and nothing is published for it
  on the notification channel, as for a silence an open Anti-Halting
  Monitor incident explains (§ "Session silence detection"). The link
  names its kind: `overload-resume:<episode id>` or
  `overload-sequence:<sequence id>`.
  - **An open episode** explains every class but `awaiting_tool`: the
    session is stopped on the overload and the episode is resuming it,
    while a resumed turn that stops inside a tool is a halt of its own and
    is raised.
  - **A held sequence with no open episode** (a hand-off was delivered and
    no answer has followed: before the turn ends, with the resume off, or
    after an episode closed without the answer) explains only
    `awaiting_upstream`: the proxy is holding the agent's request. Another
    class there is raised, since nothing is resuming that session.
    Linking to the held sequence is the manager's call (anti-halting-mgr,
    2026-12-02, pending the operator's confirmation).
    The sequence is followed whether or not the resume is on, since the
    proxy holds the turn either way.
  - **Only while the proxy can still be holding it** (the manager's
    design, anti-halting-mgr, 2026-12-09). A held sequence explains a
    silence only while its turn is within `max_hold` of its start, or until
    the proxy reports the sequence `ended`, whichever comes first. The
    proxy holds no turn past `max_hold` (§ "One turn's hold is capped"), so
    an `awaiting_upstream` silence after it is a provider hang, not the
    hold, and stands on its own: it raises its alarm. The sequence stays
    open after a `failed` notice, after exhaustion or after a human took
    over, and without this bound its link would hide such a hang for as
    long as the session lives. The turn's start is the recorder's, on its
    own clock: when it read the sequence's first notice, less the time the
    notice says the sequence had held the turn by then, and again at each
    new turn it tells the proxy about (the resume prompt, a human's input).
    The proxy's own count of the new turn begins at that turn's first
    overload, a little later, so the link can end a little before the
    proxy's cap (by the submit delay and the provider's first answer after
    a typed prompt). A human's input while a request is held runs the
    other way: the proxy keeps that request's count, so the link can
    outlast the proxy's cap by up to the time from that request's first
    overload to the input. With the resume off (`max_attempts = 0`) the recorder
    declares no cap and the proxy holds the turn for as long as the agent
    re-sends, so the link lasts until the sequence ends, as before.
  - An Anti-Halting Monitor incident that explains the silence takes
    precedence; with neither, the incident is raised as before.

### Configuration

```toml
[anti_halting.overload_resume]
max_attempts = 1000        # 0 disables; at the cap this is about 10 days
first_interval = "2m"      # humantime; a bare number is refused
max_interval = "15m"
max_hold = "60m"           # HD-AREQ7: one turn's total overload hold; under 1ms is refused
prompt = "The session was interrupted due to Codex server overload. Please resume all work. (Sent automatically by Agent Harbor.)"
```

The defaults are agent-proposed apart from those HD-AREQ6 states (a very
high `max_attempts`, a cap of about 15 minutes) and HD-AREQ7 states
(`max_hold`, 60 minutes). The table also refuses a
zero `first_interval`, a `first_interval` longer than `max_interval`, a
`max_hold` under 1 ms (zero included: the cap reaches the proxy in whole
milliseconds, where a shorter one would read `0`, which is no cap) and an
empty `prompt`; a refused value is reported, naming the key, and the
defaults apply, as for any unusable `[anti_halting]` value
([Configuration.md](Configuration.md#anti_haltingoverload_resume-section)).
`prompt` and `max_attempts` are read from trusted scopes only (the user's
and the system's configuration, and the invoking user's `ah --config`), the
way `[anti_halting.proxy_silence.investigator]` is: `prompt` is typed into
the session as Agent Harbor's own input and `max_attempts = 0` turns the
resume off, so a repository's `.agents/config.toml` may set neither; its
value is ignored and reported, naming the key (the manager's design
(anti-halting-mgr, 2026-12-05)). `max_hold` is read from trusted scopes only
too, for the reason § "One turn's hold is capped" gives. The table takes the underscore spelling only,
because the floor matches the literal key. It applies to every session
whose LLM traffic goes through the proxy, attended or not: a human who types
ends the episode.

## Session silence detection

Serves: HD-AREQ2.

### Classifying silence

The proxy tracks each session's last LLM exchange. When nothing has passed for
`threshold` (no new request, and no response byte of a request in flight), it
classifies the silence by how that exchange ended. A session that has sent no
request yet is measured from the opening of its capture session:

| Class                    | Last exchange                                                | Usual meaning                                                                    |
| ------------------------ | ------------------------------------------------------------ | -------------------------------------------------------------------------------- |
| `awaiting_first_request` | none: the capture session was opened and no request followed | the agent is stuck at startup (a prompt, a login, a crash loop)                  |
| `awaiting_upstream`      | a request is still in flight, its response unfinished        | the provider or the network hung                                                 |
| `awaiting_tool`          | the response ended by asking for a tool call                 | the agent is running a tool, or is stuck in one, or behind a confirmation screen |
| `error_returned`         | the proxy returned an error status or a failed stream        | the agent gave up after an error (Codex's "at capacity" is one)                  |
| `turn_ended`             | the response ended the turn normally                         | the agent is waiting for input                                                   |

`turn_ended` is a halt only in an unattended session: one started with a task
or `/goal` (for example by `ah agent start`, or a fleet driver), or one marked
non-interactive. It is not a halt when a human has typed into the session
after that turn ended. For that, the recorder's input stream is the source of
truth. `awaiting_first_request`, like `turn_ended`, is a halt only in an
unattended session.

☐ Not implemented: `awaiting_first_request`
([Halt-Discovery milestones](../milestones/2026-10-23-Halt-Discovery.milestones.org), H6).

### Configuration

```toml
[anti_halting.proxy_silence]
enabled = true             # HD-AREQ8: on by default
threshold = "10m"          # humantime; a bare number is refused
on_silence = "notify"      # HD-AREQ8: "notify" | "investigate"
unattended_only = true     # suppress turn_ended and awaiting_first_request in attended sessions
```

The detector watches every session whose LLM traffic goes through the proxy
unless `enabled = false` turns it off (HD-AREQ8). `on_silence` stays
`notify` by default: an investigation launches an agent session and is
asked for explicitly (HD-AREQ3).

### What happens on silence

A silence incident is written to the session's AHR and delivered through the
[notification channel](Agent-Notification-Channel.md). When the
`AntiHaltingMonitor` already has an open incident that explains the silence (a
hang it diagnosed, a process timeout it is tracking), the silence incident
links to it instead of raising a second alarm. So does a silence a provider
overload explains: the session's open overload-resume episode, or the held
sequence of a request the proxy is still holding (§ "Resuming after an
overload the proxy could not absorb" → "The silence detector"). One incident
is raised per silent period; new LLM traffic closes it.

## Investigation of silent sessions

Serves: HD-AREQ3, HD-AREQ4.

### Launch

With `on_silence = "investigate"`, a silence incident starts an investigating
agent session:

```toml
[anti_halting.proxy_silence.investigator]
agent = "claude"              # any agent a direct launcher can start
model = ""                    # empty: the agent's default
max_concurrent = 1            # per stalled session, like `cooldown`
cooldown = "1h"               # per stalled session
time_budget = "30m"
issue_repository = ""         # where bug reports are filed; empty files none
prompt_file = ""              # HD-AREQ9: the operator's instructions; empty adds none
```

The table is read by the **recorder**, which owns the launch, and is passed to
it by the launcher — the layer that applies the policy floor.

**A scope that may not ask for an investigation may not shape one either.**
Two rules, and the guarantee needs both:

1. `on_silence` is a security-critical key on the lattice
   `investigate → notify`. A repository that asks for `investigate` is
   clamped to `notify`, and therefore gets no investigator settings at all.
2. The `investigator` subsection is rebuilt from the layers that are **not**
   untrusted — the `repo`, `repo-user` and un-enrolled workspace-file layers
   are dropped — before it is passed on. The rule is the subsection's rather
   than any single key's, so a key added to it later is covered on the day it
   is added.

The second rule is not a refinement of the first; without it the first is a
statement about who may ask that says nothing about who may answer. Every key
here decides something the floor exists to bound: `issue_repository` becomes a
writable carve-out in an otherwise sealed static sandbox, `agent` decides what
runs, and `max_concurrent = 0`, `cooldown = "9999h"` or `time_budget = "1s"`
each **suppress** the investigation — the monotonic floor stops a repository
turning protection up, and these turn it off.

There is no clamping vocabulary for these keys because there is nothing to
clamp _to_: repository paths and agent names carry no order. The honest
lattice answer is the one `Configuration.md` already names for the
routing-rule attributes — an untrusted scope's value is not read.

`agent` is additionally an allowlist of the direct launchers, each of which is
sandboxed by default; `ah agent start`, whose default is the opposite, is not
on it.

Both limits are the stalled session's. The recorder is the only process that
exists for exactly one stalled session and for the whole of its life, which is
what makes them enforceable at all; a fleet-wide cap would need a registry
Agent Harbor does not keep, and a limit nothing enforces is worse than one
whose scope is written down.

`issue_repository` has no default path. An unset repository files no bug
report — the verdict is still recorded and delivered — rather than guessing a
repository to write into. A leading `~` is expanded, and a value that is not
absolute after expansion is refused rather than resolved against the
investigation's scratch directory: the task names the same path the sandbox
opened for writing, or it names none.

#### The operator's prompt file

`prompt_file` (HD-AREQ9) names a file whose text is added to the
investigation's task, after everything Agent Harbor writes there, under a
heading that names it the operator's instructions. It is where a fleet says
how its halts are filed: which repository and branch, how to search, whether
to commit and push. It **adds to** the task rather than replacing it: the
evidence paths, the read-only boundary and the verdict command are what make
the verdict usable, and the task says that the operator's instructions do
not lift them. Nor can the file widen the sandbox: the writable set is still
the scratch directory and `issue_repository`, so a prompt that files issues
needs `issue_repository` set to the same checkout.

The path is tilde-expanded and must be absolute after expansion. The file
must be a regular file of UTF-8 text with no NUL byte (the task travels as
a command-line argument), not empty or only whitespace, and at most 32 KiB.
It is read twice, with the same rules:

- **By the launcher, at launch**, when the session would be investigated
  (`[anti_halting] enabled`, `[anti_halting.proxy_silence] enabled` and
  `on_silence = "investigate"`, after the floor). A file that fails any rule
  is reported, naming the key and why, and the session's silences are only
  notified: the proxy is told `notify` and the recorder is given no
  investigator. On the unattended path, where `ah agent record` runs
  `ah agent start` as its child, the child's launcher decides the proxy's
  flags and `ah agent record` resolves the recorder's investigator itself,
  through the same floors and the same check. A typo in the path costs the investigation, visibly, rather
  than launching one that does not say what the operator meant it to.
- **By the recorder, for each investigation**, so an edited file reaches
  sessions that are already running. A file that fails a rule then is
  reported the same way and that incident is not investigated; it stays the
  notified incident it already is.

`prompt_file` is read from trusted scopes only, by the subsection rule above:
what it says is what an agent with a writable carve-out is told to do.

### What it can see

The investigator gets read access to:

- the stalled session's AHR file, including captured LLM traffic when
  [capture](#llm-traffic-capture-in-ahr) is on
  (`ah agent replay <file.ahr> --print-llm-traffic`);
- a snapshot of its terminal screen, **rendered from that recording**
  (`ah agent replay <file.ahr> --fast`), not read from the live session: the
  AHR file is already in this list, so the screen costs no new read path into
  a session the investigator must not reach;
- its process tree and the hang diagnosis
  ([Agent-Anti-Halting.md § Hang diagnosis](Agent-Anti-Halting.md));
- the silence incident and its class;
- the [halt mechanism catalogue](#halt-mechanism-catalogue) and the
  repository's open issues.

It runs sandboxed. It has no write access to the stalled session's workspace,
and none of that session's credentials: it gets its own managed home and its
own credential selection, inherits none of the stalled session's credential
environment, and the stalled session's managed home and the credential store
are hidden from its sandbox, not merely read-only. A launcher that cannot hide
them refuses the investigation. It cannot send input to the stalled session,
resume it or end it.

That last sentence is **enforced, not asserted**, in three independent places:

- the launch is built by one function that emits no `--no-sandbox` and no
  native-bypass flag, so an unsandboxed investigator has no code path — which
  matters because an unsandboxed process running as this user holds the user's
  own authority and no endpoint can refuse it
  ([recorder_control's threat model](Sandboxing/Local-Sandboxing-on-Linux.md));
- every endpoint that acts on a session that **already exists** refuses a peer
  the **kernel** attests to be sandboxed: the recorder's follower socket
  (`InjectInput`, `Signal`, `PtyResize`, `DeliverQuestionAnswer`), the
  daemon's control plane (`StopTask`, `ClearTask`, `SendPrompt`,
  `OpenSessionSocketTunnel`, `AttachSessionTerminal`, the routed `StopSession`
  and `SendSessionPrompt`, and the workspace-lifecycle
  `RegisterExternalSession`, `PrepareSession`, `CleanupArenaWorkspace` and
  `CleanupWorkspace`) and the recorder's background-process control endpoint
  (`SendKeys`, `Kill`). Reading over those endpoints is not refused:
  `list-background` and `pty-snapshot` of a backgrounded command are
  evidence, and the boundary is about acting.

  The last four of those do not type into a session, which is why successive
  readings of the boundary missed them. Each takes a **caller-chosen key**
  and mutates state belonging to an existing session:
  `CleanupArenaWorkspace` runs the real workspace teardown against it (a
  running session's clone, overlay or worktree, removed underneath the agent,
  and the cleanup record lost with it), `PrepareSession` overwrites its arena
  entry, and `RegisterExternalSession` overwrites its record and then
  publishes `Status { Running }` on that session's own event channel — a
  forged signal to exactly the readers silence detection consumes.

  `CleanupWorkspace` is the same teardown as the first of those, reached by a
  different key, and it is the reason the key matters more than the name. Its
  `cleanup_token` is **not** a secret the daemon issued and checks: nothing
  verifies it beyond "not empty", and a ZFS token is a deterministic function
  of the base dataset and the branch id — both of which a sandboxed peer can
  read off this same socket, which it is meant to be able to do. Worse, the
  harm does not need the destroy to succeed, because the resource intent is
  marked `terminating` _before_ the teardown runs and that mark is read
  elsewhere as "deletion already requested, finish it later". So a live
  session's workspace is condemned even when the unmount fails.

  All four are gated rather than authorized per session, because no sandboxed
  caller needs any of them: they are sent by the launcher, the dashboard and
  the CLI — the processes that _create_ sandboxes. Authorizing per session
  would be a redesign rather than a gate; nothing tells the daemon which
  session a peer belongs to.

  What a sandboxed agent is handed this socket for — its own events, its
  prompt subscription, and the reads — is untouched. Requests that **start**
  work, or write state no session depends on, are a separate boundary, the
  **launch boundary**, decided on 2026-11-25 (manager ruling on
  `issues/2026-10-31-a-sandboxed-peer-can-ask-the-daemon-to-start-a-session`
  and `2026-11-25-a-sandboxed-workload-sees-all-of-a-visible-ah-home-daemon-sock-included-and-may-repoint-the-next-agents-mcp-config`,
  both removed with the change). The same gate, on the same kernel
  attestation, refuses four of them to a peer that does not attest
  unsandboxed, with a refusal of its own that names the launch boundary:
  - `SetMcpConfigPath` replaces the daemon-wide MCP configuration path,
    which every session the daemon prepares afterwards is started with
    (`--mcp-config`). An MCP configuration names programs the next agent
    starts, outside the sandbox the request came from.
  - `LaunchTask` starts work. Locally it fails today, but a launch whose
    `fleet` names a connected server is created on that server through the
    daemon's credentialed connection (Self-Hosted-Fleet M14), before the
    task manager is consulted.
  - `SaveDraftTask` upserts a draft under a caller-chosen id, defacing
    someone's unsent composition.
  - `PrepareWorkspace` creates a workspace at a caller-chosen path; the
    daemon is unsandboxed, so it would let a sandboxed workload create files
    outside its sandbox (manager ruling of 2026-11-26).

  No sandboxed caller needs any of them: they are sent by the dashboard,
  the TUI and the CLI, which create sandboxes. Their refusals use each
  request's own response shape (`SetMcpConfigPath`'s acknowledgement
  carries no result, so it is refused as a control-plane error).

  One request of the same kind stays answered, with its reason written
  beside the gate: `LaunchCommands` computes the argv a launch would use
  from the caller's own parameters and mutates nothing.

  The filesystem half of the same path is closed by the sandbox: on Linux
  and macOS the daemon's control socket in a state root, `$AH_HOME`
  included, is hidden from the workload
  ([Sensitive-Data-Sources.md](Sensitive-Data-Sources.md) SDS1, note of
  2026-11-25), so the gate holds for a peer that reaches the socket by
  another route.

  Each of those verdicts is written out per request beside the gate's own
  classification, rather than implied by a request's position in a list.
  Three review rounds each found one misclassification here, and every one
  was made by reading a request's name instead of following its handler into
  the task manager; an exhaustive match proves each variant is classified, not
  that any classification is right.

  The tunnel belongs on that list for a reason worth stating, because it is
  the one route that defeats the attestation everywhere else: the **daemon**
  connects to the session's follower socket and bridges raw bytes, so the
  recorder attests the daemon rather than the caller, and whoever holds the
  bridged stream can write an `InjectInput` down it. It also survives
  `--home-isolation isolated` remapping the sandbox's `XDG_RUNTIME_DIR`,
  because the daemon resolves the socket with its own environment. The gate
  is therefore the **first** thing in the daemon's connection loop, ahead of
  every handler, and its classification is exhaustive over the request union
  — a request type added later does not compile until somebody states
  whether it can reach a session.

  ☐ Planned: a sandbox profile may allow its agent to start and steer sessions
  ([SBP-AREQ8](Sandbox-Profiles.md#sbp-areq8-whether-a-sandboxed-agent-may-start-or-steer-sessions-is-a-permission-of-its-profile)).
  The investigation's launch sets both permissions to `refused`, whatever its
  profile says, so the sentence above holds unchanged;

- the sandbox runs in static mode, which seals the mount tree read-only and
  re-opens only the investigation's own scratch directory and the issue
  repository. The stalled session's workspace is in neither.

### Verdict

The investigator ends with one verdict, written as a single file —
`verdict.json` in its scratch directory, which is its working directory and
the only place it may write — and recorded by the recorder in the stalled
session's AHR and delivered with the incident. `ah agent silence-verdict`
composes and validates that file.

A file rather than a channel for the same reason as everything above: the
investigator must hold no connection into the stalled session, and a verdict
written just after the time budget expired is still readable. An investigation
that leaves no usable verdict is recorded as `inconclusive`, because a silence
that was investigated must reach an answer rather than leave a standing
incident with nothing after it.

The verdict is delivered on the **same** notification-channel correlation id
as the incident it answers, so the reader's standing line is updated rather
than joined by a second one.

Everything recorded is from a closed vocabulary or a **bounded** shape. The
verdict word, the mechanism id (checked against the catalogue) and what an
`inconclusive` verdict was missing are closed vocabularies; the last is also
deduplicated and capped at the vocabulary's own size, because a per-element
check with no cardinality bound is not a bound. Two fields are chosen by the
agent — it owns its scratch directory and can write `verdict.json` itself —
and each is bounded rather than trusted: the issue it filed, as a bare
`YYYY-MM-DD-<slug>.org` name of limited length and never a path; and the
investigating session's own id, as at most 128 bytes of lower-case ASCII,
digits, `-` and `_`. Neither can carry a path, prose or a control sequence.

The investigator's reasoning is deliberately not among them: it is an agent's
prose, assembled from the stalled session's own content, and it belongs in the
issue file and in the investigating session's own recording rather than in a
field the channel labels `trust: substrate`.

The four verdicts:

- `known:<mechanism-id>`: a catalogued mechanism. It names the detector that
  should have caught it and says why that detector did not.
- `novel`: no catalogued mechanism explains the evidence.
- `not_a_stall`: the session was legitimately idle, for example a human paused
  it.
- `inconclusive`: the evidence does not settle it. The verdict says what
  evidence was missing.

### Bug reports

On `novel`, the investigator files an issue in `issue_repository` following
[Recording-Issues.md](../ah-lib/guides/Recording-Issues.md): search for an
existing issue first, cite the evidence (AHR excerpts, the screen snapshot,
the traffic around the last exchange), and propose a catalogue entry. If an
open issue already describes the mechanism, it appends this occurrence there
instead. A `known:` verdict whose detector failed to fire is filed as a defect
against that detector, not as a new mechanism. The operator's prompt file
(§ "The operator's prompt file") adds the fleet's own filing rules to these.

### Halt mechanism catalogue

The investigator judges "novel" against a single list of the mechanisms Agent
Harbor covers. Each entry has an ID, a one-line signature, and a link to the
spec section of the detector that covers it. The list is assembled from
[Agent-Anti-Halting.md § Detection Mechanisms](Agent-Anti-Halting.md),
[Agent-Safety-Prompts.md](Agent-Safety-Prompts.md) and its prompt catalogue,
and this spec. It lives in [Halt-Mechanisms.md](Halt-Mechanisms.md), and an
accepted `novel` issue adds an entry when its fix lands.

The silence classes above are **not** entries: a class is what the
cause-agnostic detector could see before anyone knew the cause — the
investigation's input — and every entry can present as more than one class.
`Halt-Mechanisms.md` says so, and a verdict naming a `silence.*` id is
refused with that reason rather than as an unknown id.

### Coverage notes

- The investigation tests run on **Linux and macOS**. Measured on `m4`
  (macOS 25.5.0, arm64) at 2026-11-02, every count equal to the Linux one:
  `ah-tui` `silence_investigation.rs` 18 passed (its two `#[cfg(unix)]`
  production sites — the investigation's own process group, and the
  `libc::kill` of that group when the time budget runs out — are compiled in
  on macOS, so the budget-overrun cell exercises the same code);
  `crates/ah-cli/tests/silence_investigation.rs` 5 passed (four scripted
  cells, and the real-agent cell recording itself skipped through
  `ci_skip_tracker` because `AH_TEST_REQUIRE_REAL_AGENTS` was unset — a cost
  gate, not a platform one, and it behaves the same on both);
  `ah-cli` `silence_verdict.rs` 2 passed; the launcher's policy floor 2 + 1
  passed; the `investigator` configuration table 1 passed; the halt-mechanism
  catalogue 5 passed.

## LLM traffic capture in AHR

Serves: HD-AREQ5.

```toml
[monitoring]
record-llm-traffic-in-ahr = false   # opt-in
llm-traffic-max-bytes = "2GiB"      # per session; a notice is recorded when reached
```

When enabled, every request body and every response (a streamed response is
stored as its event sequence) is written to the session's AHR file, linked to
the existing `LlmRequest` event. Authorization headers, API keys and
credential material are redacted before writing, as
[LLM-Request-Capture.md](LLM-Request-Capture.md) requires for long-lived
records. Sessions under a third-party grant are refused, with the same rule
and error that already refuse raw body capture (`ahr_raw_body_capture_forbidden`).
The captured traffic is readable with the AHR tooling, which the investigator
uses.

### How the capture works

- **Where the decision is made.** Both keys are security-critical
  ([Configuration.md § `[monitoring]`](Configuration.md#monitoring-section)):
  `record-llm-traffic-in-ahr` is `BoolSafe(false)`, so a repository cannot turn
  it on by itself. The launcher reads the floored value and passes
  `--record-llm-traffic-in-ahr` / `--llm-traffic-max-bytes` to the capture
  proxy it starts (`raw-tls-mitm-launch`); the forwarding proxy
  (`llm-api-proxy proxy`) takes the same flags from whoever starts it. Each
  resolves them against the session trust class before any side effect:
  under a third-party grant the launch is refused with
  `ahr_raw_body_capture_forbidden` (`AhrTrafficCapture::resolve`). The
  recorder also drops any traffic it receives in a granted session.
- **What is captured.** Every exchange on the proxy's routes: one HTTP request
  and its response, or one Responses-WebSocket turn (its `response.create`
  frame and the server frames up to the turn's terminal event, one per line).
  Requests are captured as they go upstream, after the proxy's own request
  stages, so a shielded body is stored shielded. Bodies are copied as they
  stream past, never held back, so the capture changes no timing the agent
  sees. An exchange that breaks off (the stream fails, the agent disconnects,
  a turn never ends) is stored with `incomplete: true`, since an interrupted
  exchange is the evidence a halt investigation most needs. A body that is
  not text after decoding its `Content-Encoding` (gzip, deflate) is not
  stored, only noted, because it cannot be scanned for credentials.
- **Redaction** (`ah_credentials::traffic_redaction`), in the proxy before the
  exchange leaves the process and again in the recorder: the values of the
  exchange's own credential headers wherever they occur, `Bearer`/`Basic`
  tokens, the secret-shielding detectors (credential-format signatures, the
  entropy heuristic, `password = …` assignments), and the whole value of any
  header whose name marks credential material. Each value becomes a
  `[REDACTED:<detector>]` marker that carries no part of it. JSON bodies are
  redacted string by string, decoded, so an escaped line break cannot hide a
  secret from a line-anchored detector. The entropy heuristic alone spares a
  provider's object ids (`resp_…`, `msg_…`, `call_…`, `toolu_…`): they are
  random by design and are what a reader follows a conversation by; a
  signature, a known credential value or an assignment still redacts them.
- **AHR events.** The proxy publishes each part (request, response) in chunks
  of at most 256 KiB on the notification socket; the recorder writes each as an
  `LlmTraffic` session event (`exchangeId`, `part`, `chunkIndex`/`chunkCount`,
  the part's head on chunk 0, the body chunk). Both heads carry the
  exchange's times in Unix milliseconds: `startedAtMs` (the proxy opened it),
  `respondedAtMs` (the response head arrived; absent without a response) and
  `endedAtMs` (it finished or broke off). The chunk timestamps have whole-second
  resolution, too coarse to tell overlapping calls apart
  ([LLM-Traffic-Visualizer.md § Timing](LLM-Traffic-Visualizer.md#timing)).
  Recordings made before these fields existed lack them. The `LlmRequest` of every
  captured inference call carries the same `exchangeId` in its `capture`.
  Where the proxy path emits no `LlmRequest` of its own for a call (the
  forwarding proxy's Responses API, over HTTP and WebSocket), the captured
  exchange emits it, read from the exchange the way the MITM reads its own.
- **The cap** counts the redacted bytes stored per recorded session. The
  exchange that would pass it is not stored; one `LlmTrafficCapReached` event
  records the bytes captured, the cap and the first dropped exchange, and
  nothing more is captured. The session itself is unaffected. The proxy
  enforces the cap over its own lifetime, which also bounds what it buffers;
  every chunk carries the cap and its exchange's size, and the recorder, which
  lives for the whole session, enforces it again over the session, so a proxy
  that restarts mid-session does not start the count over.
- **Tooling.** `ah agent replay <file.ahr> --print-llm-traffic [--json]`
  reassembles the exchanges, joins each to its `LlmRequest`, reports missing
  chunks and the cap notice (`ah_recorder::llm_traffic`, the library the
  investigator uses).
  `ah session traffic` shows the same traffic as a conversation, with
  sub-agents in lanes, in the terminal and in the WebUI
  ([LLM-Traffic-Visualizer.md](LLM-Traffic-Visualizer.md)).

#### Coverage notes

- Redaction is defence in depth: an undeclared secret that matches no
  signature, is too short for the entropy heuristic and is not assigned to a
  secret-naming key can survive. That is why the capture is opt-in, trusted
  scopes only, and refused for third-party grants.
- The capture tests run and pass on **Linux and macOS**, over all four
  paths, under the test harness as well as by direct invocation. The
  qualification this note used to carry — macOS only by direct invocation — was
  lifted on 2026-11-02 by the hermeticity fix in the next note. Measured
  on `m4` (macOS 25.5.0, arm64) at 2026-11-02 with Codex 0.154.0:
  `crates/ah-command-trace-e2e-tests/tests/llm_traffic_capture_ahr.rs`,
  13 passed, 0 failed. The two macOS hazards in this path are handled and
  were confirmed in the run: the notification socket is created under a short
  `/tmp` prefix, because a `sun_path` is limited to ~104 bytes and the
  `$TMPDIR` under `/var/folders/…` that `tempfile` would otherwise pick
  overruns it; and the recorder runs without the interposition shim, so the
  macOS `DYLD_INSERT_LIBRARIES` preload path of the recorder is not in play
  here.
- **The macOS harness gap, and what closed it: the recorded Codex must not
  reach the network except through the proxy under test.** Where `ah agent
record` supervises Codex directly — the `rewriting` and
  `rewriting_websocket` paths, not the MITM ones, whose direct child is the
  MITM launcher — these cells used to time out at their own 120s record budget
  on every harness run, three for three, even though the turn itself takes
  ~3.4s, while passing every time when the libtest binaries were run directly
  (zero of eight direct attempts failed). Which `rewriting*` cells failed
  varied between runs (5 of 7, then 6 of 7), so the per-cell symptom was never
  deterministic. Host load, free disk, the dev shell, the ephemeral
  PostgreSQL, the harness's export set, `TMPDIR`, stdio and session shape, and
  nextest's whole invocation shape were each eliminated by measurement, and so
  was the first shape the tree suggested — a `setsid()` Codex descendant that
  macOS cannot contain in a cgroup the way Linux does (the
  snapshot-containment limitation of `ah-proc-contain`'s command supervisor,
  and the escapable-group caveat in
  [Agent-Anti-Halting](Agent-Anti-Halting.md#guaranteed-minimum-contract)).
  `sample(1)` of the hung tree named the real blocker: `codex exec` itself did
  not exit after `task_complete`, because its own `plugins-curated-repo-sync`
  thread was waiting on a `git ls-remote` of a hard-coded
  `github.com/openai/plugins.git` — an outbound call these cells were never
  meant to make, and pure Codex startup work unrelated to the proxy path under
  test.
  **The cells are hermetic as of 2026-11-02**, and the harness command passes:
  `crates/ah-command-trace-e2e-tests/tests/support/codex_proxy_record.rs`
  writes `[features] plugins = false` into each run's already-isolated
  `CODEX_HOME`, which is Codex's only gate on that thread, and asserts per
  cell that the sync left no trace. Disabling the feature removes a network
  call and nothing else: with a fresh `CODEX_HOME` and API-key auth the
  recorded upstream traffic is identical with it on and off — same request
  count, same tool list, same headers, same token accounting — so no
  assertion the cells make is weakened by it. The budget was **not** raised;
  it is what made the hang visible at all.
  Two robustness items the episode exposed remain open in the issue file: the
  test's `Command::output()` wait needs the child's exit _and_ EOF on both
  pipes, so any future surviving descendant reproduces the same symptom; and
  inside Codex, `run_git_command_with_timeout` kills its `git` child at 30s and
  then calls `wait_with_output()`, which reads both pipes to EOF before it
  waits — while `git ls-remote`'s own `git-remote-https` grandchild inherits
  those pipes and is not killed. That second one is upstream Codex, not an
  Agent Harbor defect, and it is a plausible path from a slow github to the
  full 116s that was observed.

## Testing

- **Overload absorption** drives the real Codex binary against the scenario
  LLM server, through both proxy paths:
  - 503 `server_is_overloaded` without `Retry-After`, N times, then success:
    the turn completes and a prevented halt is recorded.
  - `response.failed` overload before any output: a transparent retry, and
    Codex sees one clean stream.
  - `response.failed` overload after output: rewritten with a retry delay,
    Codex re-sends, and the turn completes.
  - The overload retry budget spent: the overload is handed to Codex as a
    retryable error with `Retry-After`, and Codex's own retries complete the
    turn that the same overloads end without the proxy.
  - Each non-transient class reaches Codex unchanged and is never retried.
- **Silence classification**: scenario sessions end in each of the five
  classes with a short threshold, and each produces exactly one incident with
  the right class. An attended session whose human types after `turn_ended`
  produces none, and neither does an attended session nobody has typed into
  before its first request.
- **Investigation**: a scripted investigator stands in for the real agent. The
  tests prove that launch, the read-only boundary (an attempt to send input to
  the stalled session is refused), verdict recording, issue filing into a
  temporary git repository, and duplicate folding all work.
  - The **refusals** are proved where they live, against a real process in a
    new user and PID namespace rather than a stand-in: `send-keys` and `kill`
    at the recorder's background-process control endpoint, and `StopTask`,
    `ClearTask` and `SendPrompt` at the daemon's control plane. Each cell
    also proves that a **read** over the same connection is still answered,
    so a gate that refused everything could not pass.
  - The **launch** is proved by its argument vector: no shape of the
    investigator settings — including one that tries to smuggle a flag
    through a value — produces a launch carrying `--no-sandbox` or a
    native-bypass flag, and the writable carve-outs are exactly the scratch
    directory and the issue repository.
  - The **catalogue** cannot drift from the detectors: the `hang.`, `prompt.`
    and `behaviour.` families are generated from the closed Rust enums that
    produce them, and `specs/Halt-Mechanisms.md` is read out of the source
    tree and compared with the list in the binary, in both directions.
  - One gated end-to-end run uses a real agent as the investigator. It
    investigates a synthetic halt that is not in the catalogue and must file
    one issue.
  - The **prompt file** is proved at both readers: its text reaches the
    task after the verdict instructions, and a missing, relative, non-UTF-8,
    empty or oversized file is refused with the key named. At launch, such a
    file sends `notify` to the proxy and no investigator to the recorder,
    while a readable one sends `investigate`; a repository's `prompt_file`
    is not read.
- **Defaults**: a launch with no `[anti_halting.proxy_silence]`
  configuration passes the proxy the detector's flags with `notify`
  (HD-AREQ8), and `enabled = false` passes none.
- **Capture**: bodies round-trip through the AHR file, secrets are absent, the
  size cap records its notice, and a third-party-grant session is refused.
