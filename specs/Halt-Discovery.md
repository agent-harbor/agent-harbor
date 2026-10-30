---
title: Halt Discovery
status: Draft
last_updated: 2026-10-23
---

<!-- cspell:words humantime -->

# Halt Discovery

## Overview

[Agent-Anti-Halting.md](Agent-Anti-Halting.md) covers the halting mechanisms
we already know about: hung commands, interactive prompts, safety
confirmations, stalls the command-trace shim can see. Sessions still halt for
reasons none of those detectors cover, and we usually learn about each new one
only when someone notices a fleet session sitting idle.

This spec adds three things:

1. The LLM proxy absorbs a provider overload that would otherwise make Codex
   end its turn with "Selected model is at capacity".
2. A detector that does not care _why_ a session halted. It notices that the
   proxy has seen no LLM request from a session for a configured time. Every
   halt, whatever its cause, eventually looks like this.
3. An opt-in investigation step: when the detector fires, Agent Harbor starts
   a separate agent session that works out why the stalled session stopped,
   and files a bug report when the cause is a halting mechanism we have no
   coverage for yet. Optional full capture of the session's LLM traffic in its
   AHR file gives the investigator the evidence it needs.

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
  file as a `ProxyRateLimitAbsorbed` event. A transparent retry and a
  rewrite after output each count; a hand-off at the end of the budget does
  not, because the overload then reaches the agent, and neither do the
  retries of a request (or WebSocket turn) that then fails or is abandoned.

### Coverage notes

- The MITM path absorbs overloads of Responses inference requests only
  (`POST …/responses` and the Responses WebSocket); other Codex traffic passes
  through as before.
- The overload tests run on Linux. macOS is H5's
  ([Halt-Discovery milestones](../milestones/2026-10-23-Halt-Discovery.milestones.org)).

## Session silence detection

Serves: HD-AREQ2.

### Classifying silence

The proxy tracks each session's last LLM exchange. When no new request has
arrived for `threshold`, it classifies the silence by how that exchange ended:

| Class               | Last exchange                                         | Usual meaning                                                                    |
| ------------------- | ----------------------------------------------------- | -------------------------------------------------------------------------------- |
| `awaiting_upstream` | a request is still in flight, with no response bytes  | the provider or the network hung                                                 |
| `awaiting_tool`     | the response ended by asking for a tool call          | the agent is running a tool, or is stuck in one, or behind a confirmation screen |
| `error_returned`    | the proxy returned an error status or a failed stream | the agent gave up after an error (Codex's "at capacity" is one)                  |
| `turn_ended`        | the response ended the turn normally                  | the agent is waiting for input                                                   |

`turn_ended` is a halt only in an unattended session: one started with a task
or `/goal` (for example by `ah agent start`, or a fleet driver), or one marked
non-interactive. It is not a halt when a human has typed into the session
after that turn ended. For that, the recorder's input stream is the source of
truth.

### Configuration

```toml
[anti_halting.proxy_silence]
enabled = false            # opt-in
threshold = "10m"          # humantime; a bare number is refused
on_silence = "notify"      # "notify" | "investigate"
unattended_only = true     # suppress turn_ended in attended sessions
```

### What happens on silence

A silence incident is written to the session's AHR and delivered through the
[notification channel](Agent-Notification-Channel.md). When the
`AntiHaltingMonitor` already has an open incident that explains the silence (a
hang it diagnosed, a process timeout it is tracking), the silence incident
links to it instead of raising a second alarm. One incident is raised per
silent period; new LLM traffic closes it.

## Investigation of silent sessions

Serves: HD-AREQ3, HD-AREQ4.

### Launch

With `on_silence = "investigate"`, a silence incident starts an investigating
agent session:

```toml
[anti_halting.proxy_silence.investigator]
agent = "claude"              # any agent `ah agent start` can launch
model = ""                    # empty: the agent's default
max_concurrent = 1
cooldown = "1h"               # per stalled session
time_budget = "30m"
issue_repository = "~/ah/dev/agent-harbor"   # where bug reports are filed
```

### What it can see

The investigator gets read access to:

- the stalled session's AHR file, including captured LLM traffic when
  [capture](#llm-traffic-capture-in-ahr) is on;
- a snapshot of its terminal screen (`ah agent pty-snapshot`);
- its process tree and the hang diagnosis
  ([Agent-Anti-Halting.md § Hang diagnosis](Agent-Anti-Halting.md));
- the silence incident and its class;
- the [halt mechanism catalogue](#halt-mechanism-catalogue) and the
  repository's open issues.

It runs sandboxed. It has no write access to the stalled session's workspace,
and none of that session's credentials. It cannot send input to the stalled
session, resume it or end it.

### Verdict

The investigator ends with one verdict, recorded in the stalled session's AHR
and delivered with the incident:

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
against that detector, not as a new mechanism.

### Halt mechanism catalogue

The investigator judges "novel" against a single list of the mechanisms Agent
Harbor covers. Each entry has an ID, a one-line signature, and a link to the
spec section of the detector that covers it. The list is assembled from
[Agent-Anti-Halting.md § Detection Mechanisms](Agent-Anti-Halting.md),
[Agent-Safety-Prompts.md](Agent-Safety-Prompts.md) and its prompt catalogue,
and this spec. It lives in `specs/Halt-Mechanisms.md`, and an accepted
`novel` issue adds an entry when its fix lands.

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
  the part's head on chunk 0, the body chunk). The `LlmRequest` of every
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

#### Coverage notes

- Redaction is defence in depth: an undeclared secret that matches no
  signature, is too short for the entropy heuristic and is not assigned to a
  secret-naming key can survive. That is why the capture is opt-in, trusted
  scopes only, and refused for third-party grants.
- The capture tests run on Linux. macOS is H5's.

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
- **Silence classification**: scenario sessions end in each of the four
  classes with a short threshold, and each produces exactly one incident with
  the right class. An attended session whose human types after `turn_ended`
  produces none.
- **Investigation**: a scripted investigator stands in for the real agent. The
  tests prove that launch, the read-only boundary (an attempt to send input to
  the stalled session is refused), verdict recording, issue filing into a
  temporary git repository, and duplicate folding all work.
  - One gated end-to-end run uses a real agent as the investigator. It
    investigates a synthetic halt that is not in the catalogue and must file
    one issue.
- **Capture**: bodies round-trip through the AHR file, secrets are absent, the
  size cap records its notice, and a third-party-grant session is refused.
